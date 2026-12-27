// ディスクの queue/ のつまみ (Linux の block/blk-sysfs.c の queue_*_store、elevator.c の elv_iosched_store、
// mq-deadline.c と kyber-iosched.c の iosched/ のつまみ、mm/backing-dev.c の bdi の read_ahead_kb、ioctl.c の BLKRASET)。
// ディスクごと (diskseq で引く) に、書きかえたものを覚える。ドライバの決めるもの (Hw) は、見るたびに呼ぶ人がわたす。
//   値の読みかた   queue_var_store (kstrtoul の 10 進で UINT_MAX まで、しくじりはみな EINVAL)、mq-deadline は kstrtoint
//                  (基数 0) で範囲にまるめる、kyber は kstrtoull、bdi の read_ahead_kb は kstrtoul (しくじりはそのまま)。
//                  NUL のあとは見ない。0 バイトの書きこみは何もしない (sysfs_kf_write)
//   limits         max_sectors_kb、discard_max_bytes、write_zeroes_unmap_max_bytes、write_cache と rotational などの bool は
//                  queue_limits を書きかえて確かめるもの (blk_validate_limits)。書けたら先読みを減らさずに max3 (いまのもの、
//                  io_opt の 2 倍か、回るディスクなら max_sectors の 2 倍、128 KiB) にする (blk_apply_bdi_limits)。捨てる
//                  上限が 0 になると discard_granularity も 0 になる (もう 0 しか書けない)
//   scheduler      none、mq-deadline (deadline でも)、kyber。名前は 15 文字まで、前後の空白をとる、none ではじまれば none。
//                  つけかえると nr_requests は 2 * min(タグ, 128) (none はタグの数)、async_depth は mq-deadline は同じ、kyber は
//                  75%、つまみは既定に。iosched/ は none のときない
//   時間           Linux の HZ 250 の jiffies で覚える (ms を 4 ms に切りあげ、見せるときは 32 ビットであふれるまま)
//   ちがい         aios が使うのは write_cache (write through なら flush しない: Linux と同じ)、iostats (0 なら
//                  /proc/diskstats を数えない)、discard_max_bytes (捨てる上限) と rotational (cgroup の iocost の既定)。
//                  ほかは覚えて見せるだけ (先読み、要求の大きさ、つなぎ、エレベーター、タイムアウトのない aios には効かない)
use crate::cell::Bkl;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, Ordering};

const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const ERANGE: i64 = 34;

/// Linux の VM_READAHEAD_PAGES (128 KiB) と、ページの大きさ
const RA_MIN_PAGES: u64 = 32;
const PAGE: u64 = 4096;
/// BLK_DEF_MAX_SECTORS_CAP (4 MiB)、BLK_MIN_SEGMENT_SIZE (4 KiB) のセクタ数、BLKDEV_MIN_RQ、BLKDEV_DEFAULT_RQ、MAX_SCHED_RQ
const DEF_MAX_SECTORS: u32 = 8192;
const MIN_SECTORS: u32 = 8;
const MIN_RQ: u64 = 4;
const DEFAULT_RQ: u32 = 128;
const MAX_SCHED_RQ: u64 = 2048;
/// MAX_JIFFY_OFFSET (64 ビット)
const MAX_JIFFY: u64 = (i64::MAX as u64 >> 1) - 1;

/// ドライバの決めるもの (Linux の queue_limits のうちハードウェアのものと tag_set)
#[derive(Clone, Copy)]
pub struct Hw {
    /// BLK_FEAT_ROTATIONAL、BLK_FEAT_ADD_RANDOM、BLK_FEAT_WRITE_CACHE、BLK_FEAT_FUA の既定
    pub rotational: bool,
    pub add_random: bool,
    pub wc: bool,
    pub fua: bool,
    /// 1 つの要求のセクタ数の上限 (max_hw_sectors)、論理と物理のブロック、io_min と io_opt (バイト)
    pub max_hw_sectors: u32,
    pub logical: u32,
    pub physical: u32,
    pub io_min: u32,
    pub io_opt: u32,
    /// 捨てるかたまり (バイト)、捨てる上限と、unmap して 0 にする上限 (セクタ)
    pub discard_gran: u32,
    pub discard_max: u32,
    pub wzeroes_unmap: u32,
    /// タグの数 (tag_set の queue_depth)
    pub depth: u32,
    /// 要求のタイムアウトがあれば、その既定 (ms: io_timeout が見える)
    pub timeout_ms: Option<u32>,
}

impl Hw {
    /// 論理ブロックにそろえた max_hw_sectors (blk_validate_limits)
    fn max_hw(&self) -> u32 {
        let lb = (self.logical / 512).max(1);
        self.max_hw_sectors / lb * lb
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Elv {
    None,
    Deadline,
    Kyber,
}

/// iosched/ のファイル: mq-deadline (deadline_attrs) が 0〜5、kyber (kyber_sched_attrs) が 6 と 7
pub const IOSCHED: [&str; 8] =
    ["fifo_batch", "front_merges", "prio_aging_expire", "read_expire", "write_expire", "writes_starved", "read_lat_nsec", "write_lat_nsec"];

/// 書きかえたもの (Linux の request_queue と queue_limits の user のもの、bdi の ra_pages、エレベーター)
struct Knobs {
    ra_pages: u64,
    rotational: bool,
    add_random: bool,
    iostats: bool,
    stable_writes: bool,
    passthrough: bool,
    wc_off: bool,
    max_user_sectors: u32,
    user_discard: u32,
    discard_gran: u32,
    user_wzeroes: u32,
    nomerges: u8,
    rq_affinity: u8,
    timeout_j: u32,
    elv: Elv,
    nr_requests: u64,
    async_depth: u64,
    /// mq-deadline の fifo_batch、front_merges、prio_aging_expire、read_expire、write_expire (この 3 つは jiffies)、writes_starved
    dd: [i32; 6],
    /// kyber の read と write の目あて (ns)
    kyber: [u64; 2],
}

static KNOBS: Bkl<BTreeMap<u64, Knobs>> = Bkl::new(BTreeMap::new());
/// 根のディスク (diskseq 1) の iostats と write_cache (BKL なしに数える読み書きからも見る)
static ROOT_NOSTATS: AtomicBool = AtomicBool::new(false);
static ROOT_WC_OFF: AtomicBool = AtomicBool::new(false);

fn msecs_to_jiffies(m: u32) -> u64 {
    if (m as i32) < 0 { MAX_JIFFY } else { (m as u64 + 3) / 4 }
}

fn jiffies_to_msecs(j: u64) -> u32 {
    j.wrapping_mul(4) as u32
}

impl Knobs {
    fn new(hw: &Hw) -> Knobs {
        let depth = hw.depth.max(1) as u64;
        let mut k = Knobs {
            ra_pages: RA_MIN_PAGES,
            rotational: hw.rotational,
            add_random: hw.add_random,
            iostats: true,
            stable_writes: false,
            passthrough: false,
            wc_off: false,
            max_user_sectors: 0,
            user_discard: u32::MAX,
            discard_gran: hw.discard_gran,
            user_wzeroes: u32::MAX,
            nomerges: 0,
            rq_affinity: 1,
            timeout_j: msecs_to_jiffies(hw.timeout_ms.unwrap_or(30000)) as u32,
            elv: Elv::None,
            nr_requests: depth,
            async_depth: depth,
            dd: [0; 6],
            kyber: [0; 2],
        };
        // 1 つのハードウェアのキューなら mq-deadline (elevator_get_default)
        k.switch(hw, Elv::Deadline);
        k.commit(hw);
        k
    }

    /// エレベーターをつけかえる (elevator_switch: 前のものを外すとタグの数にもどし、新しいものの既定に)
    fn switch(&mut self, hw: &Hw, to: Elv) {
        let depth = hw.depth.max(1) as u64;
        self.nr_requests = depth;
        self.async_depth = depth;
        self.elv = to;
        if to == Elv::None {
            return;
        }
        self.nr_requests = 2 * depth.min(DEFAULT_RQ as u64);
        match to {
            Elv::Deadline => {
                self.async_depth = self.nr_requests;
                self.dd = [16, 1, msecs_to_jiffies(10000) as i32, msecs_to_jiffies(500) as i32, msecs_to_jiffies(5000) as i32, 2];
            }
            _ => {
                self.async_depth = self.nr_requests * 75 / 100;
                self.kyber = [2_000_000, 10_000_000];
            }
        }
    }

    fn max_sectors(&self, hw: &Hw) -> Option<u32> {
        let max_hw = hw.max_hw();
        let m = if self.max_user_sectors != 0 {
            if self.max_user_sectors < MIN_SECTORS {
                return None;
            }
            max_hw.min(self.max_user_sectors)
        } else if hw.io_opt > DEF_MAX_SECTORS * 512 {
            max_hw.min(hw.io_opt / 512)
        } else if hw.io_min > DEF_MAX_SECTORS * 512 {
            max_hw.min(hw.io_min / 512)
        } else {
            max_hw.min(DEF_MAX_SECTORS)
        };
        let lb = (hw.logical / 512).max(1);
        Some(m / lb * lb)
    }

    fn discard_max(&self, hw: &Hw) -> u32 {
        hw.discard_max.min(self.user_discard)
    }

    /// limits を書いたあと (queue_limits_commit_update: 捨てるかたまりと、先読みの blk_apply_bdi_limits)
    fn commit(&mut self, hw: &Hw) {
        self.discard_gran = if self.discard_max(hw) != 0 { self.discard_gran.max(hw.physical) } else { 0 };
        let mut io_opt = hw.io_opt as u64;
        if io_opt == 0 && self.rotational {
            io_opt = self.max_sectors(hw).unwrap_or(0) as u64 * 512;
        }
        self.ra_pages = self.ra_pages.max(io_opt * 2 / PAGE).max(RA_MIN_PAGES);
    }
}

fn knobs(key: u64, hw: &Hw) -> &'static mut Knobs {
    KNOBS.get().entry(key).or_insert_with(|| Knobs::new(hw))
}

/// ディスクを外したとき (同じ diskseq はもう来ない)
pub fn forget(key: u64) {
    KNOBS.get().remove(&key);
}

// ---- 値の読みかた (Linux の lib/kstrtox.c) ----

/// NUL までのところ
fn cstr(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]
}

/// _kstrtoull: 基数 0 は 0x と 16 進の数字で 16、0 で 8、ほかは 10。16 は 0x をとばす。あふれは ERANGE、数字がなければ
/// EINVAL、終わりに改行 1 つはよい
fn parse_ull(s: &[u8], base: u32) -> Result<u64, i64> {
    let mut base = base;
    let x = |i: usize| s.get(i).map_or(0, |c| c.to_ascii_lowercase());
    if base == 0 {
        base = if x(0) == b'0' { if x(1) == b'x' && x(2).is_ascii_hexdigit() { 16 } else { 8 } } else { 10 };
    }
    let mut s = s;
    if base == 16 && x(0) == b'0' && x(1) == b'x' {
        s = &s[2..];
    }
    let (mut v, mut n, mut over) = (0u64, 0, false);
    for &c in s {
        let d = match c.to_ascii_lowercase() {
            c @ b'0'..=b'9' => c - b'0',
            c @ b'a'..=b'f' => c - b'a' + 10,
            _ => break,
        } as u64;
        if d >= base as u64 {
            break;
        }
        match v.checked_mul(base as u64).and_then(|v| v.checked_add(d)) {
            Some(nv) => v = nv,
            None => over = true,
        }
        n += 1;
    }
    if over {
        return Err(-ERANGE);
    }
    if n == 0 {
        return Err(-EINVAL);
    }
    let rest = &s[n..];
    if !rest.strip_prefix(b"\n").unwrap_or(rest).is_empty() {
        return Err(-EINVAL);
    }
    Ok(v)
}

fn kstrtoull(b: &[u8], base: u32) -> Result<u64, i64> {
    let s = cstr(b);
    parse_ull(s.strip_prefix(b"+").unwrap_or(s), base)
}

fn kstrtoint(b: &[u8], base: u32) -> Result<i32, i64> {
    let s = cstr(b);
    let v = match s.strip_prefix(b"-") {
        Some(t) => {
            let t = parse_ull(t, base)?;
            if (t.wrapping_neg() as i64) > 0 {
                return Err(-ERANGE);
            }
            t.wrapping_neg() as i64
        }
        None => {
            let t = kstrtoull(s, base)?;
            if (t as i64) < 0 {
                return Err(-ERANGE);
            }
            t as i64
        }
    };
    i32::try_from(v).map_err(|_| -ERANGE)
}

/// queue_var_store: 10 進で UINT_MAX まで、しくじりはみな EINVAL
fn var(b: &[u8]) -> Result<u64, i64> {
    kstrtoull(b, 10).ok().filter(|&v| v <= u32::MAX as u64).ok_or(-EINVAL)
}

// ---- 見せる ----

/// 根のディスクは 1、足したディスクはその diskseq
pub fn key(disk: u8) -> u64 {
    if disk == 0 { 1 } else { crate::block::gendisk(disk).map_or(0, |g| g.seq) }
}

/// queue/ のファイルのうち、ここで決めるものの中身 (改行つき)。ほかは None
pub fn show(key: u64, hw: &Hw, name: &str) -> Option<String> {
    let k = knobs(key, hw);
    let b = |v: bool| format!("{}\n", v as u8);
    Some(match name {
        "read_ahead_kb" => format!("{}\n", k.ra_pages.wrapping_shl(2)),
        "rotational" => b(k.rotational),
        "add_random" => b(k.add_random),
        "iostats" => b(k.iostats),
        "stable_writes" => b(k.stable_writes),
        "iostats_passthrough" => b(k.passthrough),
        "write_cache" => if hw.wc && !k.wc_off { "write back\n" } else { "write through\n" }.into(),
        "fua" => b(hw.fua && hw.wc),
        "max_sectors_kb" => format!("{}\n", k.max_sectors(hw).unwrap_or(0) >> 1),
        "max_hw_sectors_kb" => format!("{}\n", hw.max_hw() >> 1),
        "discard_max_bytes" => format!("{}\n", k.discard_max(hw) as u64 * 512),
        "discard_max_hw_bytes" => format!("{}\n", hw.discard_max as u64 * 512),
        "discard_granularity" => format!("{}\n", k.discard_gran),
        "write_zeroes_unmap_max_bytes" => format!("{}\n", hw.wzeroes_unmap.min(k.user_wzeroes) as u64 * 512),
        "write_zeroes_unmap_max_hw_bytes" => format!("{}\n", hw.wzeroes_unmap as u64 * 512),
        "nomerges" => format!("{}\n", k.nomerges),
        "rq_affinity" => format!("{}\n", k.rq_affinity),
        "io_poll" => "0\n".into(),
        "io_poll_delay" => "-1\n".into(),
        "io_timeout" if hw.timeout_ms.is_some() => format!("{}\n", jiffies_to_msecs(k.timeout_j as u64)),
        "nr_requests" => format!("{}\n", k.nr_requests),
        "async_depth" => format!("{}\n", k.async_depth),
        "scheduler" => {
            let mark = |e: Elv, n: &str| if k.elv == e { format!("[{}] ", n) } else { format!("{} ", n) };
            format!("{}{}{}\n", mark(Elv::None, "none"), mark(Elv::Deadline, "mq-deadline"), mark(Elv::Kyber, "kyber"))
        }
        _ => return None,
    })
}

/// 要求のタイムアウト (ms: io_timeout)
pub fn timeout_ms(key: u64, hw: &Hw) -> u32 {
    jiffies_to_msecs(knobs(key, hw).timeout_j as u64) as u32
}

/// sd の device/timeout に書いた秒 (Linux の sdev_store_timeout)
pub fn set_timeout(key: u64, hw: &Hw, secs: u32) {
    knobs(key, hw).timeout_j = msecs_to_jiffies(secs.saturating_mul(1000)) as u32;
}

/// いまのエレベーター (iosched/ があるか、その中のファイル)
pub fn elevator(key: u64, hw: &Hw) -> Elv {
    knobs(key, hw).elv
}

/// iosched/ の中のファイルの番号 (いまのエレベーターのもの)
pub fn iosched_files(key: u64, hw: &Hw) -> &'static [&'static str] {
    match elevator(key, hw) {
        Elv::None => &[],
        Elv::Deadline => &IOSCHED[..6],
        Elv::Kyber => &IOSCHED[6..],
    }
}

/// iosched/ の中のファイル (f は IOSCHED の番号)。エレベーターがかわって、もうないものは ENODEV (kernfs の外したもの)
pub fn iosched_show(key: u64, hw: &Hw, f: usize) -> Result<String, i64> {
    let k = knobs(key, hw);
    match (k.elv, f) {
        (Elv::Deadline, 2..=4) => Ok(format!("{}\n", jiffies_to_msecs(k.dd[f] as u32 as u64) as i32)),
        (Elv::Deadline, 0..=5) => Ok(format!("{}\n", k.dd[f])),
        (Elv::Kyber, 6 | 7) => Ok(format!("{}\n", k.kyber[f - 6])),
        _ => Err(-ENODEV),
    }
}

pub fn iosched_store(key: u64, hw: &Hw, f: usize, b: &[u8]) -> Result<usize, i64> {
    if b.is_empty() {
        return Ok(0);
    }
    let k = knobs(key, hw);
    match (k.elv, f) {
        (Elv::Deadline, 0..=5) => {
            let v = kstrtoint(b, 0)?;
            let (min, max) = match f {
                1 => (0, 1),
                5 => (i32::MIN, i32::MAX),
                _ => (0, i32::MAX),
            };
            let v = v.clamp(min, max);
            k.dd[f] = if (2..=4).contains(&f) { msecs_to_jiffies(v as u32) as i32 } else { v };
        }
        (Elv::Kyber, 6 | 7) => k.kyber[f - 6] = kstrtoull(b, 10)?,
        _ => return Err(-ENODEV),
    }
    Ok(b.len())
}

/// bdi の read_ahead_kb (kstrtoul のしくじりはそのまま)
pub fn bdi_ra_show(key: u64, hw: &Hw) -> String {
    format!("{}\n", knobs(key, hw).ra_pages.wrapping_shl(2) as i64)
}

pub fn bdi_ra_store(key: u64, hw: &Hw, b: &[u8]) -> Result<usize, i64> {
    if b.is_empty() {
        return Ok(0);
    }
    knobs(key, hw).ra_pages = kstrtoull(b, 10)? >> 2;
    Ok(b.len())
}

/// BLKRAGET (先読みのセクタ数) と BLKRASET (セクタ数で)
pub fn ra_sectors(key: u64, hw: &Hw) -> u64 {
    knobs(key, hw).ra_pages.wrapping_mul(PAGE / 512)
}

pub fn set_ra_sectors(key: u64, hw: &Hw, sectors: u64) {
    knobs(key, hw).ra_pages = sectors.wrapping_mul(512) / PAGE;
}

/// ドライバの書きこみのキャッシュが変わったとき (virtio-blk の cache_type: virtblk_update_cache_mode も limits を書く)
pub fn commit(key: u64, hw: &Hw) {
    knobs(key, hw).commit(hw);
}

/// queue/ のつまみに書く。ここで決めないものは None
pub fn store(key: u64, hw: &Hw, name: &str, b: &[u8]) -> Option<Result<usize, i64>> {
    const NAMES: [&str; 18] = [
        "read_ahead_kb", "nomerges", "rq_affinity", "io_poll", "io_poll_delay", "io_timeout", "nr_requests", "async_depth", "scheduler",
        "max_sectors_kb", "discard_max_bytes", "write_zeroes_unmap_max_bytes", "write_cache", "rotational", "add_random", "iostats",
        "stable_writes", "iostats_passthrough",
    ];
    if !NAMES.contains(&name) || (name == "io_timeout" && hw.timeout_ms.is_none()) {
        return None;
    }
    let n = b.len();
    if n == 0 {
        return Some(Ok(0));
    }
    let k = knobs(key, hw);
    let r = (|| -> Result<(), i64> {
        match name {
            "read_ahead_kb" => k.ra_pages = var(b)? >> 2,
            "nomerges" => {
                k.nomerges = match var(b)? {
                    0 => 0,
                    2 => 2,
                    _ => 1,
                }
            }
            "rq_affinity" => {
                if let v @ 0..=2 = var(b)? {
                    k.rq_affinity = v as u8;
                }
            }
            "io_poll" => return Err(-EINVAL),
            "io_poll_delay" => {}
            "io_timeout" if hw.timeout_ms.is_some() => {
                let v = kstrtoull(b, 10).ok().filter(|&v| v != 0 && v <= u32::MAX as u64).ok_or(-EINVAL)?;
                k.timeout_j = msecs_to_jiffies(v as u32) as u32;
            }
            "nr_requests" => {
                let mut nr = var(b)?;
                if nr == k.nr_requests {
                    return Ok(());
                }
                nr = nr.max(MIN_RQ);
                if (k.elv != Elv::None && nr > MAX_SCHED_RQ) || (k.elv == Elv::None && nr > hw.depth.max(1) as u64) {
                    return Err(-EINVAL);
                }
                k.async_depth = (k.async_depth * nr / k.nr_requests).max(1);
                k.nr_requests = nr;
            }
            "async_depth" => {
                let v = var(b)?;
                if v == 0 || k.elv == Elv::None {
                    return Err(-EINVAL);
                }
                k.async_depth = k.nr_requests.min(v);
            }
            "scheduler" => {
                // strscpy で 15 文字まで、strstrip
                let s = cstr(b);
                let s = &s[..s.len().min(15)];
                let s = core::str::from_utf8(s).unwrap_or("?").trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
                let to = if s.starts_with("none") {
                    Elv::None
                } else {
                    match s {
                        "mq-deadline" | "deadline" => Elv::Deadline,
                        "kyber" => Elv::Kyber,
                        _ => return Err(-EINVAL),
                    }
                };
                if to == Elv::None || to != k.elv {
                    k.switch(hw, to);
                }
            }
            // ここから下は limits (書けたら commit)
            "max_sectors_kb" => {
                let old = k.max_user_sectors;
                k.max_user_sectors = (var(b)? << 1) as u32;
                if k.max_sectors(hw).is_none() {
                    k.max_user_sectors = old;
                    return Err(-EINVAL);
                }
                k.commit(hw);
            }
            "discard_max_bytes" => {
                let v = var(b)?;
                if v & k.discard_gran.wrapping_sub(1) as u64 != 0 {
                    return Err(-EINVAL);
                }
                k.user_discard = (v >> 9) as u32;
                k.commit(hw);
            }
            "write_zeroes_unmap_max_bytes" => {
                let v = var(b)?;
                if v != 0 && v != hw.wzeroes_unmap as u64 * 512 {
                    return Err(-EINVAL);
                }
                k.user_wzeroes = (v >> 9) as u32;
                k.commit(hw);
            }
            "write_cache" => {
                let s = cstr(b);
                k.wc_off = if s.starts_with(b"write back") {
                    false
                } else if s.starts_with(b"write through") || s.starts_with(b"none") {
                    true
                } else {
                    return Err(-EINVAL);
                };
                k.commit(hw);
            }
            "rotational" | "add_random" | "iostats" | "stable_writes" | "iostats_passthrough" => {
                let v = var(b)? != 0;
                match name {
                    "rotational" => k.rotational = v,
                    "add_random" => k.add_random = v,
                    "iostats" => k.iostats = v,
                    "stable_writes" => k.stable_writes = v,
                    _ => k.passthrough = v,
                }
                k.commit(hw);
            }
            _ => return Err(-EINVAL),
        }
        Ok(())
    })();
    if key == 1 {
        ROOT_NOSTATS.store(!k.iostats, Ordering::Relaxed);
        ROOT_WC_OFF.store(k.wc_off, Ordering::Relaxed);
    }
    Some(r.map(|_| n))
}

// ---- aios が使うもの ----

/// 書きこみのキャッシュを write through にした (flush しない: Linux の blk_queue_write_cache が偽)
pub fn wc_off(key: u64) -> bool {
    if key == 1 {
        return ROOT_WC_OFF.load(Ordering::Relaxed);
    }
    KNOBS.get().get(&key).is_some_and(|k| k.wc_off)
}

/// /proc/diskstats を数えない (iostats 0)
pub fn no_stats(key: u64) -> bool {
    if key == 1 {
        return ROOT_NOSTATS.load(Ordering::Relaxed);
    }
    KNOBS.get().get(&key).is_some_and(|k| !k.iostats)
}

/// 回るディスクか (書きかえたもの。まだなければ None)
pub fn rotational(key: u64) -> Option<bool> {
    KNOBS.get().get(&key).map(|k| k.rotational)
}

/// ドライバの、捨てる上限とかたまりが変わった
pub fn discard_changed(key: u64, hw: &Hw) {
    if let Some(k) = KNOBS.get().get_mut(&key) {
        k.discard_gran = hw.discard_gran;
        k.commit(hw);
    }
}

/// 捨てる上限 (セクタ) と捨てるかたまり (バイト)。まだ書きかえていなければ None
pub fn discard(key: u64, hw: &Hw) -> Option<(u32, u32)> {
    KNOBS.get().get(&key).map(|k| (k.discard_max(hw), k.discard_gran))
}
