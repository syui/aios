// USB のストレージ (Linux の drivers/usb/storage の usb-storage と、drivers/scsi の sd): Bulk-Only Transport
// (CBW を出し、中身を運び、CSW を受ける) で SCSI のコマンドを送るディスク。
//   つかむ     usb.rs が数えた装置の、class 8 (Mass Storage)、subclass 6 (SCSI transparent)、protocol 0x50
//              (Bulk-Only) の口 (Linux の usb_stor_probe1: bulk の IN と OUT の端点)。Get Max LUN (しくじれば LUN
//              は 0 だけ)
//   数える     SCSI のホスト (hostN: Linux の scsi_host の番号。いちばん小さい空き) と LUN 0 の装置 (H:0:0:0)。
//              INQUIRY (種類 0 のディスクだけ)、TEST UNIT READY (UNIT ATTENTION のあいだはくり返す)、READ
//              CAPACITY(10) (足りなければ (16))、MODE SENSE(6) (書けないか) で、sd の名前 (sda から。いちばん小さい
//              空き) をつけ、block.rs の add_disk へ
//   読み書き   READ(10) と WRITE(10) を 1 回に max_sectors (240。SuperSpeed は 2048: Linux の device_configure)
//              まで。CSW が失敗なら REQUEST SENSE を読み (Linux の usb_stor_invoke_transport の auto-sense)、UNIT
//              ATTENTION なら出しなおす。端点が止まれば CLEAR_FEATURE (ENDPOINT_HALT) でもどす。書き出しのキャッシュがあれば
//              SYNCHRONIZE CACHE(10) (flush)
//   しくじり   答えがない (時間切れ: /sys の device/timeout) か、転送がしくじったか、CSW がおかしければ、ポートをリセットして
//              (usb.rs の reset_start。Linux の usb_stor_port_reset)、1 秒待ってもできなければ (ハブの thread がほかの装置を
//              数えている) Bulk-Only Mass Storage Reset で、もどす (recover)。それから同じコマンドを、あわせて 6 回まで (retry: Linux の scsi_decide_disposition と
//              SD_MAX_RETRIES)。リセットしてももどらない装置は、usb.rs が外して数えなおす
//   コマンド   1 つのディスクに 1 度に 1 つ (Cmd: いま CBW、中身、CSW のどれを待っているか)。次へ進めるのは、見に来た
//              ものならだれでもよい (step): root のディスクなので、眠って待つもの (大きなロックを放す) と、眠れずに
//              回って待つもの (extfs の読み書きの一部と、起動のとき) が同じディスクを使う。回るものは、眠っている人の
//              コマンドを終わりまで進めてから、自分のを出す (nvme.rs と同じ)。中身は写さずに (そろっていないメモリだけ、
//              ディスクごとに持っているページを通して): メモリの足りないときの書き出しも、ページを取らずに進む
//   順番       読みを書きより先に (Linux の mq-deadline と bfq)。書き出しはたくさんたまっていて待つ人がいないが、読みは
//              1 つずつ、だれかが待っている: USB メモリへの書き (5 MB/s で、1 MiB に 200 ms) のあいだの読みが、来た順では
//              いつまでも割りこめなかった。眠って待つ書きは、読みが待っているあいだと、読みが終わってすぐ (READ_IDLE_NS:
//              同じ人が次の読みを出すまで。bfq の slice_idle) は待つ。ただし、書きの 1 回ぶんの 2 倍 (STARVED_NS まで) 待てば
//              出す。読みのあったばかりのあいだは、書きの 1 回を WRITE_NS ほどに小さくする (それが読みの待つ長さになる)
// 転送は usb.rs の submit (終わると done に。番号は usbfs と分けて 1 << 62 から)。
// モジュール usb_storage (modprobe usb-storage)。/sys の SCSI の木と sdX は
// sysscsi.rs (slots と stor で読む)。ディスクを見るのは、別の thread (scanner: Linux の usb_stor_scan_dwork): つないだとたんに
// 答えないディスクは、区画表を読むだけで何分も待つので、usb-hub (ほかの装置をつないだり外したり) と modprobe を待たせない。
// あとからつないだ装置は usb-hub が数えたあと added で、外した装置は remove で
// (Linux の usb_stor_disconnect: ディスクを block.rs の del_disk で外す。開いているあいだはホストと sd の番号を
// とっておき、みな閉じたら release で空ける)。まだ: 512 バイトでないセクタ、LUN が 2 つ以上。
// コマンドを並べて出す UAS は uas.rs (aios.uas=1 のとき。Stor の uas: 数えかたと block.rs への口は、ここのもの)
use super::uas::{self, Uas};
use crate::block::{self, Gendisk, SD_MAJOR, SECTOR, Unflushed};
use crate::cell::Bkl;
use crate::usb::{self, Seg, Urb};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

const EIO: i64 = 5;
const ENOMEM: i64 = 12;
const ENODEV: i64 = 19;
const EPIPE: i64 = 32;
const EOPNOTSUPP: i64 = 95;
const ETIMEDOUT: i64 = 110;

const PAGE: usize = crate::memlayout::PGSIZE;
/// 1 回のコマンドで運ぶセクタの上限 (Linux の usb_stor_host_template の max_sectors。SuperSpeed からは 2048:
/// usb-storage の device_configure)
const MAX_SECTORS: usize = 240;
const MAX_SECTORS_SS: usize = 2048;
/// コマンドの時間切れ (Linux の SD_TIMEOUT: 30 秒。ディスクになったあとは /sys の device/timeout と queue/io_timeout)
const TIMEOUT_MS: u32 = 30_000;
/// 読み書きと flush を出しなおす回数 (Linux の SD_MAX_RETRIES) と、数えるとき (scsi_probe_lun) の回数
const MAX_RETRIES: u32 = 5;
const PROBE_RETRIES: u32 = 3;
/// UAS の 1 回のかたまりの数の上限 (Linux の SG_CHUNK_SIZE)。Bulk-Only は 16 ページのリングに入るだけ
const MAX_SEGS: usize = 128;
/// 写して運ぶ大きさ (そろっていないメモリ)
const BOUNCE: usize = 64 << 10;
/// 写さずに運べるそろい方 (SuperSpeed の bulk のパケット)
const ALIGN: usize = 1024;
/// 読みが終わってから、書きが次の読みを待つ長さ (ns。Linux の bfq の slice_idle は 8 ms)
const READ_IDLE_NS: u64 = 4_000_000;
/// 書きが読みにゆずって待つ長さの下限と上限 (ns。前の書きの 1 回の 2 倍を、このあいだに)
const STARVED_NS: (u64, u64) = (10_000_000, 400_000_000);
/// 読みがあったばかり (BUSY_NS のうち) のときの、書きの 1 回の長さ (ns) の目安と、その大きさの下限 (セクタ)
const WRITE_NS: u64 = 50_000_000;
const BUSY_NS: u64 = 1_000_000_000;
const MIN_SECTORS: usize = 128;
/// 端点をもどす制御転送の時間切れ (Linux の usb_stor_clear_halt の 3 秒)
const CTRL_MS: u64 = 3_000;
/// ハブの thread がほかの装置を数えおわるのを待つ長さ (Linux の usb_lock_device_for_reset: 1 秒) と、見る間
const LOCK_NS: u64 = 1_000_000_000;
const LOCK_STEP_NS: u64 = 10_000_000;

/// つかんだ口と、そのディスク
pub struct Stor {
    /// つかむたびに新しい番号 (眠っているあいだに外れて、同じところに別の装置が来たのを見わける)
    pub(super) serial: u64,
    /// バスと装置 (usb.rs の buses の番号)、口の番号
    pub b: u8,
    pub d: u8,
    pub iface: u8,
    /// bulk の IN と OUT の端点 (番地と descriptor の bmAttributes、wMaxPacketSize、bInterval)
    ep_in: (u8, (u8, u16, u8)),
    ep_out: (u8, (u8, u16, u8)),
    /// SCSI のホストの番号 (hostN)
    pub host: u32,
    /// CBW の tag (出すたびに 1 足す)
    tag: u32,
    /// INQUIRY の答え (36 バイト: 種類、取りはずせるか、版、vendor、model、rev)
    pub inquiry: [u8; 36],
    /// 論理ブロックの数と大きさ
    pub blocks: u64,
    pub bsize: u32,
    /// 書けないか (MODE SENSE の WP)
    pub ro: bool,
    /// sd の番号 (0 が sda) と block.rs のディスクの番号 (0 はまだ)
    pub index: u32,
    pub disk: u8,
    /// 1 回に運ぶセクタの上限
    pub max_sectors: usize,
    /// INQUIRY が読めたか (SCSI の装置 H:0:0:0 がある)
    pub sdev: bool,
    /// 書き出しのキャッシュがあるか (MODE SENSE の Caching のページの WCE) と FUA (DPOFUA)
    pub wce: bool,
    pub fua: bool,
    /// 出したコマンド、終わったコマンド、しくじったコマンド、時間切れの数 (Linux の iorequest_cnt、iodone_cnt、ioerr_cnt、
    /// iotmo_cnt)
    pub cnt: [u32; 4],
    /// 外した (ディスクを開いているものがあるあいだ、ホストと sd の番号をとっておく)
    pub gone: bool,
    /// まだディスクを見ている (attach のとちゅう。外しても、場所を放すのは attach が)
    probing: bool,
    /// 出ているコマンド
    cmd: Option<Cmd>,
    /// UAS なら、その札など (uas.rs。cmd は使わない)
    pub uas: Option<Uas>,
    /// CBW と CSW のページ、REQUEST SENSE の答えのページ、写して運ぶページ (BOUNCE)
    pub(super) bufs: Vec<*mut u8>,
    /// まだキャッシュから出していない書きがあるか
    unflushed: Unflushed,
    /// ディスクの中のキャッシュに、終わった書きのコマンドがあるか (Bulk-Only はコマンドが 1 つずつなので、flush が終われば空)、それがなくなった
    /// か (power_lost: 次の flush はしくじる)
    pub(super) cached: bool,
    lost: bool,
    /// 捨てられるか
    pub thin: Thin,
    /// 順番を待っている読みの数と、終わりの読みが終わったとき (uptime_ns)
    readers: u32,
    read_at: u64,
    /// 前の書きの 1 回の長さ (ns) と、書きの速さ (1 セクタの ns。大きな書きから。0 はまだ)
    write_cost: u64,
    sector_ns: u64,
}

/// 捨てること (Linux の sd_read_block_limits と sd_read_block_provisioning): 装置が捨てられると言ったか (READ CAPACITY(16) の LBPME)、
/// 捨てかた (言われていなくても、provisioning_mode に unmap と書けば捨てる)、1 回のブロック数の上限とかたまり
/// (言われていなければ 0)
#[derive(Clone, Copy, Default)]
pub struct Thin {
    pub told: bool,
    pub mode: Lbp,
    max: u32,
    gran: u32,
}

/// Linux の SD_LBP_*
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Lbp {
    #[default]
    Full,
    Unmap,
    Disabled,
}

/// コマンドのどこか (Linux の usb_stor_Bulk_transport の順)
#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Cbw,
    Data,
    /// CSW (止まっていたので、もどして読みなおした)
    Csw(bool),
    /// 端点か装置をもどしている (mend): Cmd の fix の何番目か
    Fix(u8),
    /// ハブの thread がほかの装置を数えおわるのを、いつまで待つか (Linux の usb_lock_device_for_reset)
    Lock(u64),
    /// ポートをリセットしている (usb.rs の reset_poll)
    Reset,
}

/// もどしたあと (mend)
#[derive(Clone, Copy)]
enum Then {
    /// CSW を読む (Phase::Csw)
    Csw(bool),
    /// コマンドを、このエラーで終える
    Fail(i64),
}

/// READ と WRITE の、(10) と、2 TiB より先に届く (16)、SYNCHRONIZE CACHE(10)
pub(super) const READ: u8 = 0x28;
const WRITE: u8 = 0x2a;
pub(super) const READ_16: u8 = 0x88;
const WRITE_16: u8 = 0x8a;
pub(super) const SYNC_CACHE: u8 = 0x35;
pub(super) const UNMAP: u8 = 0x42;

pub(super) fn is_write(op: u8) -> bool {
    matches!(op, WRITE | WRITE_16 | UNMAP)
}

/// もどすもの: 端点の番地。RESET は Bulk-Only Mass Storage Reset (端点 0 への class の要求)
const RESET: u8 = 0;

/// 出ているコマンド (Bulk-Only の 1 つ)
struct Cmd {
    phase: Phase,
    /// 待っている転送の番号と、終わっていれば状態と運んだ長さ
    id: u64,
    st: Option<(i32, usize)>,
    /// いつまで待つか (uptime_ns)。もどしているあいだ (Phase::Fix) は、その制御転送の時間切れで、limit がコマンドのもの
    end: u64,
    limit: u64,
    /// もどすもの (とその数) と、そのあと
    fix: ([u8; 3], u8),
    then: Then,
    tag: u32,
    input: bool,
    len: usize,
    moved: usize,
    segs: Vec<Seg>,
    /// 読んだものを、写して運ぶページから移す先
    back: Option<*mut u8>,
    /// しくじったコマンドのわけを読んでいる (auto-sense)
    sensing: bool,
    /// コマンドの種類 (CDB のはじめのバイト)
    op: u8,
    /// しくじって、装置をもどしはじめた (recover: そのあとは、はじめのしくじりで終える)
    failed: bool,
    /// 出した人のスタックの上: 終わったら答えを入れる
    out: *mut Option<Result<Done, i64>>,
}

/// コマンドの終わり
#[derive(Clone, Copy)]
pub(super) enum Done {
    /// 運んだバイト数 (CSW の residue を引いたもの)
    Ok(usize),
    /// CHECK CONDITION (CSW の status 1): REQUEST SENSE の (sense key, ASC, ASCQ)
    Check(u8, u8, u8),
}

static STORS: Bkl<Vec<Option<Stor>>> = Bkl::new(Vec::new());
/// 終わった制御転送: (番号, 状態, 運んだ長さ)
static DONE: Bkl<Vec<(u64, i32, usize)>> = Bkl::new(Vec::new());
/// 転送の番号 (usbfs のものと分ける)
pub(super) static NEXT: AtomicU64 = AtomicU64::new(1 << 62);

pub(super) fn chan() -> usize {
    &NEXT as *const _ as usize
}

/// 転送が終わった (usb.rs から)
pub fn done(id: u64, status: i32, actual: usize) {
    if uas::done(id, status, actual) {
        return;
    }
    match STORS.get().iter_mut().flatten().filter_map(|s| s.cmd.as_mut()).find(|c| c.id == id) {
        Some(c) => c.st = Some((status, actual)),
        None => {
            DONE.get().push((id, status, actual));
            usb::answered();
        }
    }
    crate::proc::wakeup(chan());
}

/// つかんだ口とディスク (外して、まだ番号をとっておくものも)
pub fn stors() -> impl Iterator<Item = &'static Stor> {
    STORS.get().iter().flatten()
}

/// stor_mut の番号の数
pub(super) fn places() -> usize {
    STORS.get().len()
}

/// つかんでいる口とディスク (番号つき: sysscsi.rs の /sys)
pub fn slots() -> impl Iterator<Item = (u8, &'static Stor)> {
    STORS.get().iter().enumerate().filter_map(|(k, s)| Some((k as u8, s.as_ref().filter(|s| !s.gone)?)))
}

pub fn stor(k: u8) -> Option<&'static Stor> {
    STORS.get().get(k as usize)?.as_ref().filter(|s| !s.gone)
}

/// その口を usb-storage がつかんでいるか (sysusb.rs の口のドライバ)
pub fn claimed(b: u8, d: u8, ifnum: u8) -> bool {
    slots().any(|(_, s)| (s.b, s.d, s.iface) == (b, d, ifnum))
}

/// 外した装置 (バス b の d 番目: usb.rs の disconnect から。Linux の usb_stor_disconnect、scsi_remove_host と
/// sd_remove): ディスクを外し (block.rs の del_disk)、だれも開いていなければ番号も放す
pub fn remove(b: u8, d: u8) {
    let ks: Vec<usize> = slots().filter(|(_, s)| (s.b, s.d) == (b, d)).map(|(k, _)| k as usize).collect();
    for k in ks {
        let Some(s) = STORS.get()[k].as_mut() else { continue };
        s.gone = true;
        // 出ている転送をとりやめてから、ページを放す (コントローラがまだ読み書きしているかもしれない)
        if let Some(id) = s.cmd.as_ref().filter(|c| c.st.is_none()).map(|c| c.id) {
            usb::cancel(id);
            crate::proc::wakeup(chan());
        }
        uas::zap(k, -ENODEV);
        crate::proc::wakeup(chan());
        drop_disk(k);
    }
}

/// 装置 (バス b の d 番目) の電気が、いちど切れたかもしれない (つながりが切れて、またつながった: usb.rs の stay)。書きだしの
/// キャッシュにあった書きは、もうディスクに届かない: 次の flush をしくじらせ、root なら、そのあともずっと (block.rs の
/// flush_part)。ジャーナルのコミットは flush が終わらなければ終わらないので、ディスクの上は、さいごのコミットのまま。言わなければ、
/// fsync も、ジャーナルの順も、うそになる
pub fn power_lost(b: u8, d: u8) {
    for s in STORS.get().iter_mut().flatten().filter(|s| (s.b, s.d) == (b, d) && !s.gone && s.wce && s.cached) {
        (s.cached, s.lost) = (false, true);
        println!("usb-storage: host{}: the power was cut with writes in the disk's cache: they are lost", s.host);
        block::writes_lost(s.disk);
    }
}

/// 外した装置のディスクを外す (sd になっていなければ、場所を放すだけ)
fn drop_disk(k: usize) {
    let Some(s) = STORS.get()[k].as_mut().filter(|s| !s.probing) else { return };
    match s.disk {
        0 => release(k),
        disk => block::del_disk(disk),
    }
}

/// 外したディスクをみな閉じた (block.rs の Gendisk の release): ホストと sd の番号を空ける
fn release(key: usize) {
    if let Some(s) = STORS.get().get_mut(key).and_then(Option::take) {
        free_pages(&s.bufs);
        free_pages(s.uas.as_ref().map_or(&[], Uas::pages));
    }
}

/// 起きたか (init)
static ACTIVE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// あとからつないだ装置 (usb.rs の usb-hub が数えたあと。Linux の usb_stor_probe1): mass storage の口ならつかむ
pub fn added(b: u8, d: u8) {
    if active() {
        scan(b, d);
    }
}

/// これから見る装置 (バスと番号)、見ているところの数と、手のあいている scanner の数
static QUEUE: Bkl<Vec<(u8, u8)>> = Bkl::new(Vec::new());
static SCANNING: AtomicU32 = AtomicU32::new(0);
static IDLE: AtomicU32 = AtomicU32::new(0);
/// HDD が回りだすのを待つ長さ (Linux の sd_spinup_disk は 100 秒)
const SPINUP_MS: u64 = 30_000;
/// modprobe が、見おわるのを待つ長さ (答えないディスクは待たない)
const SCAN_MS: u64 = 10_000;

/// 装置を見るのを scanner に (1 つに 1 台: 答えないディスクがあっても、ほかのディスクは出る)。起動のとき (まだプロセスが
/// ない) と、thread が作れないときは、ここで
fn scan(b: u8, d: u8) {
    let Some(bu) = usb::buses().get(b as usize) else { return };
    let Some((iface, ..)) = bu.devs.get(d as usize).and_then(|u| u.as_ref()).and_then(|u| storage(u.cds.first()?)) else { return };
    if claimed(b, d, iface) {
        return;
    }
    if crate::proc::try_current().is_none() {
        return attach(b, d);
    }
    QUEUE.get().push((b, d));
    if QUEUE.get().len() as u32 > IDLE.load(Ordering::Relaxed) && crate::proc::kthread(b"usb-storage", scanner).is_none() && IDLE.load(Ordering::Relaxed) == 0 {
        QUEUE.get().pop();
        return attach(b, d);
    }
    crate::proc::wakeup(QUEUE.get() as *const _ as usize);
}

extern "C" fn scanner() -> ! {
    loop {
        while !QUEUE.get().is_empty() {
            let (b, d) = QUEUE.get().remove(0);
            SCANNING.fetch_add(1, Ordering::Relaxed);
            attach(b, d);
            SCANNING.fetch_sub(1, Ordering::Relaxed);
            crate::proc::wakeup(chan());
        }
        IDLE.fetch_add(1, Ordering::Relaxed);
        let _ = crate::proc::sleep(QUEUE.get() as *const _ as usize);
        IDLE.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) fn now_ns() -> u64 {
    crate::timer::uptime_ns()
}

/// 制御転送を出して、終わりを待つ (数えるとき。時間切れはとりやめて ETIMEDOUT)。状態と運んだ長さ。プロセスの中なら眠って待つ
fn control(b: u8, d: u8, setup: [u8; 8], pages: &[*mut u8], len: usize) -> Result<(i32, usize), i64> {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    usb::submit(b, d, &Urb { id, done, ep: 0, desc: (0, 64, 0), setup: Some(setup), len, zero: false, stream: (0, 0) }, &usb::segs(pages, len))?;
    let end = now_ns() + CTRL_MS * 1_000_000;
    loop {
        usb::kick();
        if let Some(k) = DONE.get().iter().position(|x| x.0 == id) {
            let (_, st, n) = DONE.get().remove(k);
            return Ok((st, n));
        }
        if now_ns() >= end {
            usb::cancel(id);
            DONE.get().retain(|x| x.0 != id);
            return Err(-ETIMEDOUT);
        }
        if crate::proc::try_current().is_some() {
            crate::proc::as_io(|| crate::proc::sleep_nointr_until_ns(chan(), end.min(now_ns() + 10_000_000)));
        } else {
            core::hint::spin_loop();
        }
    }
}

/// ページを len バイトぶん
pub(super) fn alloc_pages(len: usize) -> Result<Vec<*mut u8>, i64> {
    let mut v = Vec::new();
    for _ in 0..len.div_ceil(PAGE).max(1) {
        match crate::kalloc::alloc() {
            Some(p) => v.push(p),
            None => {
                free_pages(&v);
                return Err(-ENOMEM);
            }
        }
    }
    Ok(v)
}

fn free_pages(v: &[*mut u8]) {
    for &p in v {
        crate::kalloc::free(p);
    }
}

/// 端点か装置をもどして (eps を順に)、then へ。制御転送は出すだけで、ここでは待たない (答えない装置だと 1 つ 3 秒かかる):
/// 終わりは、コマンドの転送と同じように step が見る。止まった端点は CLEAR_FEATURE (ENDPOINT_HALT) と端点のリセット (Linux の
/// usb_stor_clear_halt)
fn fix(s: &mut Stor, eps: &[u8], then: Then) -> Result<Option<Done>, i64> {
    let Some(c) = s.cmd.as_mut() else { return Err(-ENODEV) };
    c.fix.0[..eps.len()].copy_from_slice(eps);
    (c.fix.1, c.then) = (eps.len() as u8, then);
    mend(s, 0)
}

/// fix の i 番目から: 出せたら None (次は step から)、みなすんだら then
fn mend(s: &mut Stor, mut i: u8) -> Result<Option<Done>, i64> {
    let (b, d, iface) = (s.b, s.d, s.iface);
    let Some(c) = s.cmd.as_mut() else { return Err(-ENODEV) };
    while i < c.fix.1 {
        let ep = c.fix.0[i as usize];
        let setup = if ep == RESET { [0x21, 0xff, 0, 0, iface, 0, 0, 0] } else { [0x02, 1, 0, 0, ep, 0, 0, 0] };
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        (c.phase, c.id, c.st, c.end) = (Phase::Fix(i), id, None, now_ns() + CTRL_MS * 1_000_000);
        if usb::submit(b, d, &Urb { id, done, ep: 0, desc: (0, 64, 0), setup: Some(setup), len: 0, zero: false, stream: (0, 0) }, &[]).is_ok() {
            return Ok(None);
        }
        mended(b, d, ep);
        i += 1;
    }
    c.end = c.limit;
    match c.then {
        Then::Csw(again) => recv_csw(s, again).map(|_| None),
        Then::Fail(e) => Err(e),
    }
}

/// もどす制御転送が終わった (しくじっても、Linux と同じく先へ)
fn mended(b: u8, d: u8, ep: u8) {
    if ep != RESET {
        usb::reset_ep(b, d, ep);
    }
}

pub(super) fn stor_mut(k: usize) -> Result<&'static mut Stor, i64> {
    STORS.get().get_mut(k).and_then(|s| s.as_mut()).ok_or(-ENODEV)
}

/// block.rs へ答えるもの: 抜いたあとの読み書きは EIO (Linux の、外したディスクへの bio)
fn disk_mut(k: usize) -> Result<&'static mut Stor, i64> {
    stor_mut(k).map_err(|_| -EIO)
}

/// 出ているコマンドの bulk の転送を 1 つ出す (out なら OUT の端点へ)
fn issue(s: &mut Stor, out: bool, segs: &[Seg], len: usize) -> Result<(), i64> {
    let ep = if out { s.ep_out } else { s.ep_in };
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    if let Some(c) = s.cmd.as_mut() {
        (c.id, c.st) = (id, None);
    }
    usb::submit(s.b, s.d, &Urb { id, done, ep: ep.0, desc: ep.1, setup: None, len, zero: false, stream: (0, 0) }, segs)
}

/// CBW を出す: 'USBC'、tag、長さ、向き、LUN、コマンドの長さとコマンド
fn send_cbw(s: &mut Stor, cdb: &[u8]) -> Result<(), i64> {
    s.tag = s.tag.wrapping_add(1);
    let (tag, page) = (s.tag, s.bufs[0]);
    let Some(c) = s.cmd.as_mut() else { return Err(-ENODEV) };
    (c.phase, c.tag, c.moved) = (Phase::Cbw, tag, 0);
    let cbw = unsafe { core::slice::from_raw_parts_mut(page, 31) };
    cbw.fill(0);
    cbw[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes());
    cbw[4..8].copy_from_slice(&tag.to_le_bytes());
    cbw[8..12].copy_from_slice(&(c.len as u32).to_le_bytes());
    cbw[12] = if c.input && c.len > 0 { 0x80 } else { 0 };
    cbw[14] = cdb.len() as u8;
    cbw[15..15 + cdb.len()].copy_from_slice(cdb);
    issue(s, true, &usb::segs(&[page], 31), 31)
}

/// CSW を受ける (CBW のページの後ろ半分でなく、はじめから: CBW はもう送った)
fn recv_csw(s: &mut Stor, again: bool) -> Result<(), i64> {
    if let Some(c) = s.cmd.as_mut() {
        c.phase = Phase::Csw(again);
    }
    let page = s.bufs[0];
    issue(s, false, &usb::segs(&[page], 13), 13)
}

/// ディスク k の出ているコマンドを、来ている答えのぶんだけ進める (Linux の usb_stor_Bulk_transport と
/// usb_stor_invoke_transport)。終わったら答えを出した人に渡し、ディスクを空ける。呼ぶ前に usb.rs の kick を
fn step(k: usize, sleep: bool) {
    let Ok(s) = stor_mut(k) else { return };
    let Some(c) = s.cmd.as_mut() else { return };
    let r = match (c.st, c.phase) {
        (_, Phase::Lock(_)) if s.gone => Err(-ENODEV),
        (_, Phase::Lock(_)) if sleep && now_ns() < c.end => return,
        (_, Phase::Lock(until)) => lock(s, if sleep { until } else { 0 }),
        (_, Phase::Reset) => match (usb::reset_poll(s.b, s.d), c.then) {
            (Err(at), _) => {
                c.end = at;
                return;
            }
            (Ok(Ok(())), Then::Fail(e)) => Err(e),
            (Ok(r), _) => Err(r.err().unwrap_or(-EIO)),
        },
        (None, _) if now_ns() < c.end => return,
        // 時間切れ: 転送をとりやめて、装置をもどす。もどすもの自身の時間切れなら、その次へ
        (None, phase) => {
            usb::cancel(c.id);
            match phase {
                Phase::Fix(_) => advance(s, -ETIMEDOUT, 0),
                _ => {
                    s.cnt[3] = s.cnt[3].wrapping_add(1);
                    Err(-ETIMEDOUT)
                }
            }
        }
        (Some((st, n)), _) => advance(s, st as i64, n),
    };
    let r = match r {
        Ok(None) => return,
        Ok(Some(r)) => Ok(r),
        Err(_) if s.gone => Err(-ENODEV),
        Err(e) if s.cmd.as_ref().is_some_and(|c| !c.failed) => match recover(s, e, sleep) {
            Ok(_) => return,
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    };
    // わけ (auto-sense) を読むコマンドを、つづけて出す
    let limit = timeout(s);
    if let Ok(Done::Check(..)) = r
        && let Some(c) = s.cmd.as_mut()
        && !c.sensing
    {
        (c.sensing, c.input, c.len, c.back) = (true, true, 18, None);
        // 短く答える装置の、答えなかったところは 0 に (前の中身を読まないように)
        unsafe { core::ptr::write_bytes(s.bufs[1], 0, 18) };
        c.segs = usb::segs(&s.bufs[1..2], 18);
        c.end = now_ns() + limit;
        c.limit = c.end;
        s.cnt[0] = s.cnt[0].wrapping_add(1);
        if send_cbw(s, &[0x03, 0, 0, 0, 18, 0]).is_ok() {
            return;
        }
    }
    let Some(c) = s.cmd.take() else { return };
    s.cnt[1] = s.cnt[1].wrapping_add(1);
    let r = match (c.sensing, r) {
        (true, Ok(Done::Ok(_))) => {
            let x = unsafe { core::slice::from_raw_parts(s.bufs[1], 18) };
            Ok(Done::Check(x[2] & 0xf, x[12], x[13]))
        }
        (true, _) => Err(-EIO),
        (false, r) => r,
    };
    match r {
        Ok(Done::Ok(_)) if is_write(c.op) => s.cached = true,
        Ok(Done::Ok(_)) if c.op == SYNC_CACHE => s.cached = false,
        Ok(Done::Ok(_)) => {}
        _ => s.cnt[2] = s.cnt[2].wrapping_add(1),
    }
    if let (Some(to), Ok(Done::Ok(n))) = (c.back, r) {
        copy(&s.bufs[2..], to, n, false);
    }
    if let Err(e) = r {
        println!("usb-storage: host{}: {} of {} bytes ended with {} ({:?}, transfer {:?})", s.host, if c.input { "read" } else { "write" }, c.len, e, c.phase, c.st);
    }
    unsafe { *c.out = Some(r) };
    crate::proc::wakeup(chan());
}

/// 時間切れ、しくじった転送、おかしい CSW: ポートをリセットして (Linux の usb_stor_invoke_transport の Handle_Errors:
/// usb_stor_port_reset)、コマンドを e で終える
fn recover(s: &mut Stor, e: i64, sleep: bool) -> Result<Option<Done>, i64> {
    let Some(c) = s.cmd.as_mut() else { return Err(-ENODEV) };
    (c.failed, c.then) = (true, Then::Fail(e));
    lock(s, if sleep { now_ns() + LOCK_NS } else { 0 })
}

/// リセットを始める。始められなければ (ハブの thread がほかの装置を数えている) until まで待ち (眠れない人は待たない: ハブの
/// thread が進めない)、それでもだめなら Bulk-Only Mass Storage Reset と、両方の端点をもどす (usb_stor_Bulk_reset)
fn lock(s: &mut Stor, until: u64) -> Result<Option<Done>, i64> {
    let eps = [RESET, s.ep_in.0, s.ep_out.0];
    let Some(c) = s.cmd.as_mut() else { return Err(-ENODEV) };
    if usb::reset_start(s.b, s.d, chan()) {
        (c.phase, c.end) = (Phase::Reset, 0);
        return Ok(None);
    }
    let now = now_ns();
    if now < until {
        (c.phase, c.end) = (Phase::Lock(until), now + LOCK_STEP_NS);
        return Ok(None);
    }
    let then = c.then;
    fix(s, &eps, then)
}

/// いまの転送が状態 st で n バイト運んで終わったので、次のを出す。コマンドが終わったら Some
fn advance(s: &mut Stor, st: i64, n: usize) -> Result<Option<Done>, i64> {
    let (b, d, ein, eout) = (s.b, s.d, s.ep_in.0, s.ep_out.0);
    let Some(c) = s.cmd.as_mut() else { return Err(-ENODEV) };
    match c.phase {
        Phase::Cbw => {
            if st == -EPIPE {
                return fix(s, &[eout], Then::Fail(-EIO));
            }
            if st < 0 {
                return Err(-EIO);
            }
            if c.len == 0 {
                return recv_csw(s, false).map(|_| None);
            }
            c.phase = Phase::Data;
            let (out, len, segs) = (!c.input, c.len, core::mem::take(&mut c.segs));
            issue(s, out, &segs, len).map(|_| None)
        }
        Phase::Data => {
            c.moved = n;
            // 止まった端点はもどして CSW を読む (Linux と同じ)
            if st == -EPIPE {
                let ep = if c.input { ein } else { eout };
                return fix(s, &[ep], Then::Csw(false));
            }
            if st < 0 {
                return Err(-EIO);
            }
            recv_csw(s, false).map(|_| None)
        }
        // 止まっていたら、もどして 1 度だけ読みなおす。長さ 0 の答えも (Linux の「Received 0-length CSW; retrying」)
        Phase::Csw(false) if st == -EPIPE => fix(s, &[ein], Then::Csw(true)),
        Phase::Csw(false) if st == 0 && n == 0 => recv_csw(s, true).map(|_| None),
        Phase::Reset | Phase::Lock(_) => Ok(None),
        Phase::Fix(i) => {
            mended(b, d, c.fix.0[i as usize]);
            mend(s, i + 1)
        }
        Phase::Csw(_) => {
            if st < 0 || n != 13 {
                return Err(-EIO);
            }
            // 'USBS'、tag、residue、status
            let csw = unsafe { core::slice::from_raw_parts(s.bufs[0], 13) };
            let w = |o: usize| u32::from_le_bytes(csw[o..o + 4].try_into().unwrap());
            if w(0) != 0x5342_5355 || w(4) != c.tag || csw[12] > 1 {
                return Err(-EIO);
            }
            if csw[12] == 1 {
                return Ok(Some(Done::Check(0, 0, 0)));
            }
            // 運んだ長さ (Linux は residue と運んだものの多いほうを残りとする)
            Ok(Some(Done::Ok(c.moved.min(c.len.saturating_sub(w(8) as usize)))))
        }
    }
}

/// 写して運ぶページと p の n バイト (put なら p から)
pub(super) fn copy(pages: &[*mut u8], p: *mut u8, n: usize, put: bool) {
    for (k, &page) in pages.iter().enumerate().take(n.div_ceil(PAGE)) {
        let (at, m) = (unsafe { p.add(k * PAGE) }, (n - k * PAGE).min(PAGE));
        let (from, to) = if put { (at, page) } else { (page, at) };
        unsafe { core::ptr::copy_nonoverlapping(from, to, m) };
    }
}

/// 写さずに運べるか: どのかたまりも ALIGN にそろって始まり、終わりのもののほかは ALIGN の倍数
fn direct(data: &[(*mut u8, usize)]) -> bool {
    data.iter().all(|x| x.0 as usize % ALIGN == 0) && data.iter().rev().skip(1).all(|x| x.1 % ALIGN == 0)
}

/// straight (写さずに運べるか) なら、ページごとのかたまり。写すなら 1 つだけで、BOUNCE まで
pub(super) fn layout(data: &[(*mut u8, usize)], straight: bool) -> Result<Vec<Seg>, i64> {
    let len: usize = data.iter().map(|x| x.1).sum();
    let mut segs: Vec<Seg> = Vec::with_capacity(len.div_ceil(PAGE) + data.len());
    if straight {
        for &(p, n) in data {
            let (mut va, end) = (p as usize, p as usize + n);
            while va < end {
                let m = (PAGE - va % PAGE).min(end - va);
                segs.push((crate::memlayout::v2p(va) as u64, m));
                va += m;
            }
        }
    } else if data.len() != 1 || len > BOUNCE {
        return Err(-EIO);
    }
    Ok(segs)
}

/// コマンドを 1 つ出して、終わりを待つ (UAS の口なら uas.rs で)。中身は data (カーネルのメモリのかたまり。direct でないなら 1 つだけで、
/// BOUNCE まで)。sleep なら眠って
fn exec(k: usize, cdb: &[u8], input: bool, data: &[(*mut u8, usize)], sleep: bool) -> Result<Done, i64> {
    // 起動のとき (まだプロセスがない) は眠れない
    let sleep = sleep && crate::proc::try_current().is_some();
    if stor_mut(k)?.uas.is_some() {
        return uas::exec(k, cdb, input, data, sleep);
    }
    let t0 = now_ns();
    let serial = stor_mut(k)?.serial;
    let mine = || stor_mut(k).and_then(|s| if s.serial == serial { Ok(s) } else { Err(-ENODEV) });
    let wait = |until: u64| {
        if sleep {
            let left = until.saturating_sub(now_ns()) / 1_000_000;
            let end = crate::timer::ticks() + (left * crate::timer::HZ).div_ceil(1000).max(1);
            crate::proc::as_io(|| crate::proc::sleep_nointr_until(chan(), end));
        } else {
            core::hint::spin_loop();
        }
    };
    let look = || {
        usb::kick();
        step(k, sleep);
    };
    let len: usize = data.iter().map(|x| x.1).sum();
    let straight = direct(data);
    let mut segs = layout(data, straight)?;
    // ほかの人のコマンドが終わるまで。眠って待つ書きは、読みにもゆずる (頭の「順番」。回って待つものは大きなロックを
    // 持ったままなので、ゆずっても読む人は来られない)
    let queued = now_ns();
    let reader = input && sleep;
    if reader {
        mine()?.readers += 1;
    }
    loop {
        let s = mine()?;
        if let Some(end) = s.cmd.as_ref().map(|c| c.end) {
            look();
            if mine()?.cmd.is_some() {
                wait(end);
            }
            continue;
        }
        if input || !sleep {
            break;
        }
        let (now, starved) = (now_ns(), queued + (2 * s.write_cost).clamp(STARVED_NS.0, STARVED_NS.1));
        let until = if s.readers > 0 { starved } else { starved.min(s.read_at + READ_IDLE_NS) };
        if now >= until {
            break;
        }
        crate::proc::as_io(|| crate::proc::sleep_nointr_until_ns(chan(), until));
    }
    let mut out: Option<Result<Done, i64>> = None;
    let s = mine()?;
    if reader {
        s.readers -= 1;
    }
    let mut back = None;
    if !straight {
        segs.extend(usb::segs(&s.bufs[2..], len));
        if input {
            back = Some(data[0].0);
        } else {
            copy(&s.bufs[2..], data[0].0, len, true);
        }
    }
    let begun = now_ns();
    let end = begun + timeout(s);
    s.cnt[0] = s.cnt[0].wrapping_add(1);
    s.cmd = Some(Cmd { phase: Phase::Cbw, id: 0, st: None, end, limit: end, fix: ([0; 3], 0), then: Then::Fail(-EIO), tag: 0, input, len, moved: 0, segs, back, sensing: false, op: cdb[0], failed: false, out: &mut out });
    if let Err(e) = send_cbw(s, cdb) {
        s.cmd = None;
        return Err(e);
    }
    loop {
        look();
        if let Some(r) = unsafe { core::ptr::read_volatile(&out) } {
            crate::smp::disk_wait(t0, sleep);
            if let Ok(s) = stor_mut(k) {
                let now = now_ns();
                if input {
                    s.read_at = now;
                } else if len > 0 {
                    s.write_cost = now - begun;
                    if len >= MIN_SECTORS * SECTOR {
                        let one = s.write_cost / (len / SECTOR) as u64;
                        s.sector_ns = if s.sector_ns == 0 { one } else { (3 * s.sector_ns + one) / 4 };
                    }
                }
            }
            return r;
        }
        // 数えている途中で外した
        let end = mine()?.cmd.as_ref().map_or(end, |c| c.end);
        wait(end);
    }
}

/// コマンドの終わりを、運んだバイト数か、CHECK CONDITION の (sense key, ASC, ASCQ) に
fn scsi_segs(k: usize, cdb: &[u8], input: bool, data: &[(*mut u8, usize)], sleep: bool) -> Result<Result<usize, (u8, u8, u8)>, i64> {
    Ok(match exec(k, cdb, input, data, sleep)? {
        Done::Ok(n) => Ok(n),
        Done::Check(a, b, c) => Err((a, b, c)),
    })
}

fn scsi(k: usize, cdb: &[u8], input: bool, data: &mut [u8], sleep: bool) -> Result<Result<usize, (u8, u8, u8)>, i64> {
    if data.is_empty() { scsi_segs(k, cdb, input, &[], sleep) } else { scsi_segs(k, cdb, input, &[(data.as_mut_ptr(), data.len())], sleep) }
}

/// len バイト運ぶはずのコマンドの終わり r を見て、出しなおすか (Linux の scsi_decide_disposition、scsi_check_sense と
/// scsi_io_completion_action)
fn again(r: &Result<Result<usize, (u8, u8, u8)>, i64>, len: usize) -> bool {
    match *r {
        // 転送のしくじり (DID_ERROR) と時間切れ。抜いた装置と、メモリがないものはそのまま
        Err(e) => e != -ENODEV && e != -ENOMEM,
        // 足りない (underflow)
        Ok(Ok(n)) => n < len,
        // ABORTED COMMAND (保護の情報のもの 0x10 のほか) と UNIT ATTENTION、用意をしているところ、読みなおせば読めるかも
        // しれない MEDIUM ERROR (しらべつくしたもの 0x11、0x13、0x14 のほか)
        Ok(Err((key, asc, ascq))) => match key {
            2 => (asc, ascq) == (4, 1),
            3 => !matches!(asc, 0x11 | 0x13 | 0x14),
            6 => true,
            0xb => asc != 0x10,
            _ => false,
        },
    }
}

/// 読み書きと flush: コマンドを MAX_RETRIES 回まで出しなおす。時間切れのほかは、長くても時間切れの 6 回ぶんのあいだだけ
/// (Linux の scsi_cmd_runtime_exceeced)
fn retry(k: usize, len: usize, mut f: impl FnMut() -> Result<Result<usize, (u8, u8, u8)>, i64>) -> Result<Result<usize, (u8, u8, u8)>, i64> {
    let end = now_ns() + timeout(stor_mut(k)?) * (MAX_RETRIES + 1) as u64;
    let mut n = 0;
    loop {
        let r = f();
        n += 1;
        if n > MAX_RETRIES || !again(&r, len) || r != Err(-ETIMEDOUT) && now_ns() >= end {
            return r;
        }
    }
}

/// 数えるときのコマンド: PROBE_RETRIES 回まで。時間切れは出しなおさない (Linux の scsi_noretry_cmd の passthrough)
fn scsi_retry(k: usize, cdb: &[u8], input: bool, data: &mut [u8], sleep: bool) -> Result<Result<usize, (u8, u8, u8)>, i64> {
    let mut n = 0;
    loop {
        let r = scsi(k, cdb, input, data, sleep);
        n += 1;
        if n > PROBE_RETRIES || !again(&r, 0) || r == Err(-ETIMEDOUT) {
            return r;
        }
    }
}

/// コマンドの時間切れ (ns)
pub(super) fn timeout(s: &Stor) -> u64 {
    let ms = if s.disk != 0 { block::timeout_ms(s.disk) } else { TIMEOUT_MS };
    ms as u64 * 1_000_000
}

/// READ と WRITE (ブロックは 512 バイト): data (カーネルのメモリのかたまり) を sector からつづけて。2 TiB より大きなディスクは (16) で
/// (Linux の use_16_for_rw)
fn rw(k: usize, sector: u64, data: &[(*mut u8, usize)], write: bool, sleep: bool) -> Result<(), i64> {
    let n = data.iter().map(|x| x.1).sum::<usize>() / SECTOR;
    if n == 0 {
        return Ok(());
    }
    let mut cdb = [0u8; 16];
    let cdb = if stor_mut(k)?.blocks > u32::MAX as u64 {
        cdb[0] = if write { WRITE_16 } else { READ_16 };
        cdb[2..10].copy_from_slice(&sector.to_be_bytes());
        cdb[10..14].copy_from_slice(&(n as u32).to_be_bytes());
        &cdb[..]
    } else {
        cdb[0] = if write { WRITE } else { READ };
        cdb[2..6].copy_from_slice(&(sector as u32).to_be_bytes());
        cdb[7..9].copy_from_slice(&(n as u16).to_be_bytes());
        &cdb[..10]
    };
    // 途中で外したときも EIO (Linux の filemap_read_folio)
    match retry(k, n * SECTOR, || scsi_segs(k, cdb, !write, data, sleep)).map_err(|_| -EIO)? {
        Ok(m) if m == n * SECTOR => Ok(()),
        r => {
            println!("usb-storage: {} of sector {} + {} failed ({:?})", if write { "write" } else { "read" }, sector, n, r);
            Err(-EIO)
        }
    }
}

/// つづいたメモリ (buf, len) を、1 回のコマンドで運べるぶんずつ
fn rw_buf(k: usize, sector: u64, buf: *mut u8, len: usize, write: bool, sleep: bool) -> Result<(), i64> {
    let mut at = 0;
    while at < len {
        let s = disk_mut(k)?;
        let straight = if s.uas.is_some() { uas::direct(&[(buf, len)]) } else { direct(&[(buf, len)]) };
        let max = match (straight, write) {
            (false, _) => BOUNCE,
            (true, true) => write_sectors(s) * SECTOR,
            (true, false) => s.max_sectors * SECTOR,
        };
        let n = (len - at).min(max);
        rw(k, sector + (at / SECTOR) as u64, &[(unsafe { buf.add(at) }, n)], write, sleep)?;
        at += n;
    }
    Ok(())
}

/// block.rs から: ディスク (key は STORS の番号) の sector から読む
fn read(key: usize, sector: u64, buf: &mut [u8], sleep: bool) -> Result<(), i64> {
    rw_buf(key, sector, buf.as_mut_ptr(), buf.len(), false, sleep)
}

fn write(key: usize, sector: u64, buf: &[u8], sleep: bool) -> Result<(), i64> {
    let r = rw_buf(key, sector, buf.as_ptr() as *mut u8, buf.len(), true, sleep);
    disk_mut(key)?.unflushed.wrote();
    r
}

/// 書きの 1 回のセクタの数: いつもは上限まで。読みがあったばかりなら、WRITE_NS ほどで終わるだけ
fn write_sectors(s: &Stor) -> usize {
    if s.sector_ns == 0 || s.readers == 0 && now_ns() > s.read_at + BUSY_NS {
        return s.max_sectors;
    }
    // 64 KiB の倍数に
    let n = (WRITE_NS / s.sector_ns.max(1)) as usize / MIN_SECTORS * MIN_SECTORS;
    n.clamp(MIN_SECTORS, s.max_sectors)
}

/// pages (each バイトずつ) へ、つづけて読み書きする (ページのキャッシュから、写さずに)
fn rw_pages(key: usize, sector: u64, pages: &[*mut u8], each: usize, write: bool, sleep: bool) -> Result<(), i64> {
    let r = pieces(key, sector, pages, each, write, sleep);
    if write {
        // 分けて書いたものが、みな終わってから (途中で出た flush には、のこりが入らない)
        disk_mut(key)?.unflushed.wrote();
    }
    r
}

fn pieces(key: usize, sector: u64, pages: &[*mut u8], each: usize, write: bool, sleep: bool) -> Result<(), i64> {
    let spp = (each / SECTOR) as u64;
    let (mut at, mut rest) = (sector, pages);
    while !rest.is_empty() {
        let s = disk_mut(key)?;
        let most = if s.uas.is_some() { MAX_SEGS } else { usize::MAX };
        let per = (if write { write_sectors(s) } else { s.max_sectors } * SECTOR / each).clamp(1, most);
        let chunk;
        (chunk, rest) = rest.split_at(per.min(rest.len()));
        let v: Vec<(*mut u8, usize)> = chunk.iter().map(|&p| (p, each)).collect();
        if direct(&v) || s.uas.is_some() && uas::direct(&v) {
            rw(key, at, &v, write, sleep)?;
        } else {
            for (i, x) in v.iter().enumerate() {
                rw_buf(key, at + i as u64 * spp, x.0, x.1, write, sleep)?;
            }
        }
        at += chunk.len() as u64 * spp;
    }
    Ok(())
}

/// 書き出しのキャッシュをディスクへ (Linux の sd_sync_cache)。キャッシュがないか、前の flush から書いていなければ何もしない
fn flush(key: usize, sleep: bool) -> Result<(), i64> {
    if !disk_mut(key)?.wce {
        return Ok(());
    }
    let issue = || match retry(key, 0, || scsi(key, &[SYNC_CACHE, 0, 0, 0, 0, 0, 0, 0, 0, 0], false, &mut [], sleep)) {
        // ILLEGAL REQUEST: このコマンドを知らない装置 (Linux も、しくじりにしない)
        // その前に、キャッシュごと電気が切れていた: 終わったと言った書きが、ディスクにない
        Ok(Ok(_)) | Ok(Err((5, 0x20, _))) if core::mem::take(&mut disk_mut(key)?.lost) => Err(-EIO),
        Ok(Ok(_)) | Ok(Err((5, 0x20, _))) => Ok(()),
        r => Err(r.err().unwrap_or(-EIO)),
    };
    crate::block::flush_cache(|| Ok(&mut disk_mut(key)?.unflushed), sleep, issue).map(|_| ())
}

/// sector から count セクタを捨てる (UNMAP。1 回に 1 つの範囲: Linux の sd_setup_unmap_cmnd)。1 回は max セクタまでで、切れ目は gran
/// セクタにそろえる (nvme.rs の discard と同じ)。眠って待つ。出したコマンドの数を返す
fn discard(key: usize, sector: u64, count: u64, max: u64, gran: u64) -> Result<u64, i64> {
    let (mut s, end, mut cmds, gran) = (sector, sector + count, 0, gran.max(1));
    while s < end {
        let mut n = (end - s).min(max);
        if s + n < end && n > (s + n) % gran {
            n -= (s + n) % gran;
        }
        let mut list = [0u8; 24];
        list[..4].copy_from_slice(&[0, 22, 0, 16]);
        list[8..16].copy_from_slice(&s.to_be_bytes());
        list[16..20].copy_from_slice(&(n as u32).to_be_bytes());
        let r = retry(key, list.len(), || scsi(key, &[UNMAP, 0, 0, 0, 0, 0, 0, 0, 24, 0], false, &mut { list }, true));
        disk_mut(key)?.unflushed.wrote();
        match r {
            Ok(Ok(_)) => {}
            // このコマンドか、その中身を知らない: もう出さない (Linux の sd_disable_discard)
            Ok(Err((5, 0x20 | 0x24, _))) => {
                set_mode(key as u8, Lbp::Disabled);
                return Err(-EOPNOTSUPP);
            }
            r => {
                println!("usb-storage: unmap of sector {} + {} failed ({:?})", s, n, r);
                return Err(-EIO);
            }
        }
        (s, cmds) = (s + n, cmds + 1);
    }
    Ok(cmds)
}

/// 捨てかたを決める (Linux の sd_config_discard): queue/ に見せる上限とかたまりも
pub fn set_mode(k: u8, mode: Lbp) {
    const MOST: u32 = 0x7f_ffff;
    let Ok(s) = stor_mut(k as usize) else { return };
    s.thin.mode = mode;
    let Some(g) = block::gendisk(s.disk) else { return };
    let max = if s.thin.max == 0 { MOST } else { s.thin.max.min(MOST) };
    (g.hw.discard_max, g.hw.discard_gran) = if mode == Lbp::Unmap { (max, s.thin.gran.saturating_mul(s.bsize).max(g.hw.physical)) } else { (0, 0) };
    crate::blkqueue::discard_changed(g.seq, &g.hw);
}

/// mass storage の Bulk-Only の口: (口の番号, bulk IN, bulk OUT)
fn find_iface(cd: &[u8]) -> Option<(u8, (u8, (u8, u16, u8)), (u8, (u8, u16, u8)))> {
    let (mut o, mut cur, mut found) = (0, None, None);
    let (mut ein, mut eout) = (None, None);
    while o + 2 <= cd.len() && cd[o] >= 2 && o + cd[o] as usize <= cd.len() {
        let b = &cd[o..o + cd[o] as usize];
        o += b.len();
        if b[1] == 4 && b.len() >= 9 {
            if found.is_some() {
                break;
            }
            cur = (b[3] == 0 && b[5] == 8 && b[6] == 6 && b[7] == 0x50).then_some(b[2]);
            if cur.is_some() {
                found = cur;
            }
        } else if b[1] == 5 && b.len() >= 7 && cur.is_some() && b[3] & 3 == 2 {
            let e = (b[2], (b[3], u16::from_le_bytes([b[4], b[5]]), b[6]));
            let slot = if b[2] & 0x80 != 0 { &mut ein } else { &mut eout };
            slot.get_or_insert(e);
        }
    }
    Some((found?, ein?, eout?))
}

/// つかむ口と、Bulk-Only の端点 (UAS だけの口なら、0 番のまま)
fn storage(cd: &[u8]) -> Option<(u8, (u8, (u8, u16, u8)), (u8, (u8, u16, u8)))> {
    let none = (0, (0, 0, 0));
    find_iface(cd).or_else(|| Some((uas::only(cd)?, none, none)))
}

/// 口をつかんでディスクを数える (Linux の storage_probe、usb_stor_scan_dwork、scsi_scan_host と sd_probe)
fn attach(b: u8, d: u8) {
    let Some(bu) = usb::buses().get(b as usize) else { return };
    let Some(u) = bu.devs.get(d as usize).and_then(|u| u.as_ref()) else { return };
    let Some((iface, ep_in, ep_out)) = u.cds.first().and_then(|cd| storage(cd)) else { return };
    if claimed(b, d, iface) || crate::usbfs::claimed(b, d, iface) {
        return;
    }
    let Ok(bufs) = alloc_pages(2 * PAGE + BOUNCE) else { return };
    let used = |h: u32| stors().any(|s| s.host == h) || crate::ahci::ports().any(|(_, p)| p.host == h);
    let host = (0..).find(|&h| !used(h)).unwrap_or(0);
    let max_sectors = if u.speed >= 4 { MAX_SECTORS_SS } else { MAX_SECTORS };
    let st = Stor {
        serial: NEXT.fetch_add(1, Ordering::Relaxed),
        b,
        d,
        iface,
        ep_in,
        ep_out,
        host,
        tag: 0,
        inquiry: [0; 36],
        blocks: 0,
        bsize: SECTOR as u32,
        ro: false,
        index: 0,
        disk: 0,
        max_sectors,
        sdev: false,
        wce: false,
        fua: false,
        cnt: [0; 4],
        gone: false,
        probing: true,
        cmd: None,
        uas: None,
        bufs,
        unflushed: Unflushed::new(),
        cached: false,
        lost: false,
        thin: Thin::default(),
        readers: 0,
        read_at: 0,
        write_cost: 0,
        sector_ns: 0,
    };
    let k = match STORS.get().iter().position(Option::is_none) {
        Some(k) => {
            STORS.get()[k] = Some(st);
            k
        }
        None => {
            STORS.get().push(Some(st));
            STORS.get().len() - 1
        }
    };
    let to_uas = to_uas(k, u);
    println!("scsi host{}: {} {}-{}:1.{}", host, if to_uas { "uas" } else { "usb-storage" }, bu.num, u.devpath(), iface);
    let mut r = if to_uas { probe(k) } else { Err(-ENODEV) };
    if r.is_err() && ep_in.0 != 0 {
        if to_uas {
            to_bot(k);
        }
        // Get Max LUN (LUN 0 だけを見る。口は上でつかんだので、usb-hub と modprobe の両方からは来ない)
        if let Ok(page) = alloc_pages(PAGE) {
            let _ = control(b, d, [0xa1, 0xfe, 0, 0, iface, 0, 1, 0], &page, 1);
            free_pages(&page);
        }
        r = probe(k);
    }
    if let Err(e) = r {
        println!("usb-storage: host{}: no disk ({})", host, e);
    }
    // 見ているあいだに外した
    if let Some(s) = STORS.get()[k].as_mut() {
        s.probing = false;
        if s.gone {
            drop_disk(k);
        }
    }
}

/// UAS で動けるなら、その alternate setting へ (Linux の uas_probe)
fn to_uas(k: usize, u: &usb::UsbDev) -> bool {
    let Ok(s) = stor_mut(k) else { return false };
    let (b, d, iface) = (s.b, s.d, s.iface);
    let Some((x, alt, sectors)) = uas::usable(b, d, u, iface) else { return false };
    let r = control(b, d, usb::set_interface(iface, alt), &[], 0);
    match stor_mut(k) {
        Ok(s) if matches!(r, Ok((0, _))) && !s.gone => {
            usb::set_alt(b, d, iface, alt);
            (s.uas, s.max_sectors) = (Some(x), sectors);
            true
        }
        _ => {
            free_pages(x.pages());
            false
        }
    }
}

/// UAS では答えなかった: Bulk-Only (alternate setting の 0) にもどす
fn to_bot(k: usize) {
    uas::zap(k, -EIO);
    let Ok(s) = stor_mut(k) else { return };
    let Some(x) = s.uas.take() else { return };
    let (b, d, iface) = (s.b, s.d, s.iface);
    (s.max_sectors, s.sdev) = (MAX_SECTORS_SS, false);
    println!("uas: host{}: no answer, using usb-storage instead", s.host);
    usb::close_eps(b, d, &x.eps());
    free_pages(x.pages());
    usb::set_alt(b, d, iface, 0);
    let _ = control(b, d, usb::set_interface(iface, 0), &[], 0);
}

/// 回らないディスクか (SSD) と、捨てられるか: VPD の B1 (Block Device Characteristics) の回る速さが 1、READ CAPACITY(16) の LBPME と、
/// VPD の B0 (Block Limits) と B2 (Logical Block Provisioning)。捨てるのは UNMAP だけ (Linux の sd_discard_mode の SD_LBP_UNMAP。WRITE SAME
/// だけのものは、まだ)。UAS だけ: usb-storage では読まない (Linux の skip_vpd_pages と try_rc_10_first。答えられずに止まるものがある)
fn traits(k: usize) -> (bool, Thin) {
    let mut thin = Thin::default();
    let Some(s) = stor_mut(k).ok().filter(|s| s.uas.is_some()) else { return (false, thin) };
    let new = s.inquiry[2] & 7 >= 5;
    let page = |p: u8| {
        let mut v = [0u8; 64];
        let n = scsi_retry(k, &[0x12, 1, p, 0, 64, 0], true, &mut v, true).ok()?.ok()?.min(4 + v[3] as usize);
        (n > 4 && v[1] == p).then_some((v, n))
    };
    let Some((list, n)) = page(0) else { return (false, thin) };
    let page = |p: u8| if list[4..n].contains(&p) { page(p) } else { None };
    let ssd = page(0xb1).is_some_and(|(v, n)| n >= 6 && v[4..6] == [0, 1]);
    let mut c16 = [0u8; 32];
    thin.told = new && matches!(read_capacity_16(k, &mut c16), Some(n) if n >= 15) && c16[14] & 0x80 != 0;
    if thin.told {
        let be = |v: &[u8], o: usize| u32::from_be_bytes(v[o..o + 4].try_into().unwrap());
        // 1 回のブロックの数、範囲の数の上限と、かたまり
        if let Some((v, 64)) = page(0xb0) {
            (thin.max, thin.gran) = (if be(&v, 24) != 0 { be(&v, 20) } else { 0 }, be(&v, 28));
        }
        let can = thin.max != 0 && page(0xb2).is_none_or(|(v, n)| n < 8 || v[5] & 0x80 != 0);
        thin.mode = if can { Lbp::Unmap } else { Lbp::Disabled };
    }
    (ssd, thin)
}

/// READ CAPACITY(16) (SERVICE ACTION IN 0x10)。答えのバイト数
fn read_capacity_16(k: usize, c: &mut [u8; 32]) -> Option<usize> {
    scsi_retry(k, &[0x9e, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 0, 0], true, c, true).ok()?.ok()
}

/// 用意ができるまで待つ (Linux の sd_spinup_disk): 止まっている HDD は START STOP UNIT で回しはじめ、1 秒ごとに見る。取りかえた
/// ばかり (UNIT ATTENTION の 28) なら 5 秒まで、用意をしているところなら SPINUP_MS まで。だめでも続ける (READ CAPACITY がことわる)
fn spin_up(k: usize) {
    let (begun, mut end, mut started) = (now_ns(), 0, false);
    loop {
        // ほかの UNIT ATTENTION (リセットのあとなど) は、すぐ聞きなおす
        let mut r = Err(-EIO);
        for _ in 0..4 {
            r = scsi(k, &[0, 0, 0, 0, 0, 0], false, &mut [], true);
            if !matches!(r, Ok(Err((6, asc, _))) if asc != 0x28) {
                break;
            }
        }
        match r {
            // メディアがない (3a)、人の手がいる、止めてある
            Ok(Err((2, 0x3a, _) | (2, 4, 3 | 0xb | 0xc))) => return,
            Ok(Err((2, asc, ascq))) => {
                if (asc, ascq) != (4, 7) && !core::mem::replace(&mut started, true) {
                    println!("usb-storage: host{}: spinning up the disk", STORS.get()[k].as_ref().map_or(0, |s| s.host));
                    let _ = scsi(k, &[0x1b, 1, 0, 0, 1, 0], false, &mut [], true);
                }
                end = begun + SPINUP_MS * 1_000_000;
            }
            Ok(Err((6, 0x28, _))) if end == 0 => end = begun + 5_000_000_000,
            Ok(Err((6, 0x28, _))) => {}
            _ => return,
        }
        if now_ns() >= end {
            return;
        }
        usb::delay_ms(1000);
    }
}

/// LUN 0 を見て、ディスクなら sd を作る
fn probe(k: usize) -> Result<(), i64> {
    let mut inq = [0u8; 36];
    match scsi_retry(k, &[0x12, 0, 0, 0, 36, 0], true, &mut inq, true)? {
        Ok(n) if n >= 5 => {}
        _ => return Err(-EIO),
    }
    let s = STORS.get()[k].as_mut().ok_or(-ENODEV)?;
    s.inquiry = inq;
    s.sdev = true;
    if inq[0] & 0x1f != 0 {
        return Err(-ENODEV);
    }
    spin_up(k);
    let mut cap = [0u8; 8];
    let (mut blocks, mut bsize) = match scsi_retry(k, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], true, &mut cap, true)? {
        Ok(8) => (u32::from_be_bytes(cap[0..4].try_into().unwrap()) as u64 + 1, u32::from_be_bytes(cap[4..8].try_into().unwrap())),
        _ => return Err(-EIO),
    };
    if blocks == 1 << 32 {
        let mut c16 = [0u8; 32];
        if matches!(read_capacity_16(k, &mut c16), Some(n) if n >= 12) {
            blocks = u64::from_be_bytes(c16[0..8].try_into().unwrap()) + 1;
            bsize = u32::from_be_bytes(c16[8..12].try_into().unwrap());
        }
    }
    // 書けないか (MODE SENSE(6) の device-specific parameter の WP)、書き出しのキャッシュと FUA (Linux の
    // sd_read_write_protect_flag と sd_read_cache_type: usb-storage は skip_ms_page_8 なので、ページ 0x3f を 192
    // バイトで読んで Caching のページ 8 を探す。なければ write through)
    let mut ms = [0u8; 192];
    let (mut ro, mut wce, mut fua) = (false, false, false);
    if let Ok(n) = scsi_retry(k, &[0x1a, 0, 0x3f, 0, 192, 0], true, &mut ms, true)?
        && n >= 4
    {
        ro = ms[2] & 0x80 != 0;
        let mut o = 4 + ms[3] as usize;
        while o + 2 < n {
            if ms[o] & 0x3f == 8 {
                (wce, fua) = (ms[o + 2] & 0x04 != 0 && !ro, ms[2] & 0x10 != 0);
                break;
            }
            o += 2 + ms[o + 1] as usize;
        }
    }
    if bsize as usize != SECTOR {
        println!("usb-storage: host{}: {} byte sectors (not yet)", STORS.get()[k].as_ref().map_or(0, |s| s.host), bsize);
        return Err(-EIO);
    }
    let (ssd, thin) = traits(k);
    let index = block::next_sd();
    let s = STORS.get()[k].as_mut().ok_or(-ENODEV)?;
    (s.blocks, s.bsize, s.ro, s.index, s.wce, s.fua, s.thin) = (blocks, bsize, ro, index, wce, fua, thin);
    let name = block::disk_letters("sd", index);
    // queue/ に見せるもの (Linux の sd: 回るディスク、add_random、1 つの要求は max_sectors まで、タグは can_queue の 1 (UAS は札の数)、
    // タイムアウトは SD_TIMEOUT の 30 秒)。先読みは blkqueue.rs が blk_apply_bdi_limits で (max_sectors の 2 倍、
    // 128 KiB より小さくはしない)
    let hw = crate::blkqueue::Hw {
        rotational: !ssd,
        add_random: !ssd,
        wc: wce,
        fua,
        max_hw_sectors: s.max_sectors as u32,
        logical: bsize,
        physical: bsize,
        io_min: bsize,
        io_opt: 0,
        discard_gran: 0,
        discard_max: 0,
        wzeroes_unmap: 0,
        depth: s.uas.as_ref().map_or(1, Uas::depth) as u32,
        timeout_ms: Some(TIMEOUT_MS),
    };
    let g = Gendisk {
        name: name.clone(),
        major: SD_MAJOR,
        first_minor: index * 16,
        ro,
        parts: Vec::new(),
        key: k,
        read,
        write,
        pages: rw_pages,
        flush,
        discard: Some(discard),
        ro_set: 0,
        wce,
        info: Vec::new(),
        io: Vec::new(),
        hw,
        seq: 0,
        dead: false,
        hidden: None,
        lost: 0,
        opens: 0,
        release,
    };
    let disk = block::add_disk(g, blocks);
    if let Some(s) = STORS.get()[k].as_mut() {
        s.disk = disk;
    }
    set_mode(k as u8, thin.mode);
    println!("sd {}:0:0:0: [{}] {} 512-byte logical blocks{}", STORS.get()[k].as_ref().map_or(0, |s| s.host), name, blocks, if ro { " (ro)" } else { "" });
    Ok(())
}

/// モジュール usb_storage: USB を起こし (まだなら)、mass storage の口をつかむ。コントローラがあれば true (装置がなくても
/// ドライバはいる: Linux の usb_register)
pub fn init() -> bool {
    if !usb::init() {
        return false;
    }
    crate::file::register_blkdev(SD_MAJOR, |mi, fl| {
        block::open_dev(SD_MAJOR, mi, fl)
    });
    ACTIVE.store(true, Ordering::Relaxed);
    let mut list = Vec::new();
    for (b, bu) in usb::buses().iter().enumerate() {
        for (d, u) in bu.devs.iter().enumerate() {
            if u.as_ref().is_some_and(|u| u.port != 0) {
                list.push((b as u8, d as u8));
            }
        }
    }
    for (b, d) in list {
        scan(b, d);
    }
    let end = now_ns() + SCAN_MS * 1_000_000;
    while (!QUEUE.get().is_empty() || SCANNING.load(Ordering::Relaxed) > 0) && now_ns() < end {
        // シグナルが来ていれば眠れない: もう待たない
        if crate::proc::sleep_until_ns(chan(), end).is_err() {
            break;
        }
    }
    true
}
