// hw_random (Linux の drivers/char/hw_random/core.c): 乱数の装置のドライバ (いまは virtio_rng) が名前と読むものを
// 置き (register)、/dev/hwrng (misc 10:183) はえらんでいるもの (current) から読む。えらべるもの (rng_available)、
// えらんでいるもの (rng_current)、人がえらんだか (rng_selected)、質 (rng_quality) は /sys/class/misc/hw_random に
// (sysmisc.rs)。rand の池へも、えらんでいるものから入れる (fill: Linux の hwrng_fillfn と同じく、質が 0 なら入れない)。
// ちがい: Linux はドライバごとに読み置きの入れ物を持ち、待たずに読むとき (O_NONBLOCK) はそこからだけ。aios は
// そのつど装置へ (virtio_rng はすぐ返す)
use crate::file::{self, FileOps, Kind};
use crate::spinlock::SpinLock;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

const EIO: i64 = 5;
const EAGAIN: i64 = 11;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const EINTR: i64 = 4;
pub const MINOR: u32 = 183;

/// ドライバの置いた乱数の装置 (Linux の struct hwrng)
#[derive(Clone, Copy)]
struct Rng {
    name: &'static str,
    /// out に入れて、入れたバイト数 (0 ならいまはない)
    read: fn(&mut [u8]) -> usize,
    /// 1024 で 1 ビットに 1 ビットの乱雑さ (Linux の quality。ドライバが決めなければ 1024)
    quality: u16,
}

struct State {
    list: Vec<Rng>,
    /// えらんでいるもの (Linux の current_rng)
    cur: Option<&'static str>,
    /// 人がえらんだ (rng_current に書いた: Linux の cur_rng_set_by_user)
    by_user: bool,
}

static STATE: SpinLock<State> = SpinLock::new(State {
    list: Vec::new(),
    cur: None,
    by_user: false,
});

impl State {
    fn current(&self) -> Option<Rng> {
        let c = self.cur?;
        self.list.iter().find(|r| r.name == c).copied()
    }

    /// いちばん質のよいものへ (Linux の enable_best_rng: 人がえらんだことは忘れる)
    fn best(&mut self) {
        let mut b: Option<Rng> = None;
        for r in &self.list {
            if b.is_none_or(|b| r.quality > b.quality) {
                b = Some(*r);
            }
        }
        self.cur = b.map(|r| r.name);
        self.by_user = false;
    }
}

/// 起動のとき: /dev/hwrng (装置がなくても置く: Linux も hwrng のモジュールが入っていれば)
pub fn init() {
    file::register_misc(MINOR, open);
    crate::fs::add_dev("hwrng", 0o600, false, 10, MINOR);
}

/// ドライバが乱数の装置を置く (Linux の hwrng_register: 人がえらんでいなければ、いまのものより質がよいときえらぶ)
pub fn register(name: &'static str, read: fn(&mut [u8]) -> usize) {
    let mut s = STATE.lock();
    s.list.retain(|r| r.name != name);
    let r = Rng { name, read, quality: 1024 };
    s.list.push(r);
    if !s.by_user && s.current().is_none_or(|c| r.quality > c.quality) {
        s.cur = Some(name);
    }
}

/// ドライバが外れる (Linux の hwrng_unregister: えらんでいたものなら、のこりのいちばんよいものへ)
pub fn unregister(name: &str) {
    let mut s = STATE.lock();
    s.list.retain(|r| r.name != name);
    if s.cur == Some(name) {
        s.best();
    }
}

/// rand の池へ入れるもの (rand::set_source): えらんでいるものから。ないか質が 0 なら 0
pub fn fill(out: &mut [u8]) -> usize {
    let r = STATE.lock().current().filter(|r| r.quality > 0);
    r.map_or(0, |r| (r.read)(out))
}

// ---- /sys/class/misc/hw_random (sysmisc.rs から) ----

/// rng_available (Linux の rng_available_show: 名前のあとに空白、終わりに none)
pub fn available() -> String {
    let s = STATE.lock();
    s.list.iter().map(|r| format!("{} ", r.name)).collect::<String>() + "none\n"
}

/// rng_current
pub fn current() -> String {
    format!("{}\n", STATE.lock().cur.unwrap_or("none"))
}

/// rng_selected
pub fn selected() -> String {
    format!("{}\n", STATE.lock().by_user as u8)
}

/// rng_quality (えらんでいるものがなければ ENODEV)
pub fn quality() -> Result<String, i64> {
    Ok(format!("{}\n", STATE.lock().current().ok_or(-ENODEV)?.quality))
}

/// rng_current に書く (Linux の rng_current_store: 空ならいちばんよいもの、none は外す、名前はそれをえらぶ。ないものは
/// ENODEV)
pub fn set_current(b: &[u8]) -> Result<usize, i64> {
    let v = b.strip_suffix(b"\n").unwrap_or(b);
    let mut s = STATE.lock();
    match v {
        b"" => s.best(),
        b"none" => {
            s.cur = None;
            s.by_user = true;
        }
        _ => {
            let r = s.list.iter().find(|r| r.name.as_bytes() == v).ok_or(-ENODEV)?;
            s.cur = Some(r.name);
            s.by_user = true;
        }
    }
    Ok(b.len())
}

/// rng_quality に書く (Linux の rng_quality_store: 1024 まで。えらんでいるものがなければ ENODEV。人がえらんでいなければ
/// いちばんよいものをえらびなおす)
pub fn set_quality(b: &[u8]) -> Result<usize, i64> {
    if b.len() < 2 {
        return Err(-EINVAL);
    }
    let q = crate::sysfs::kstrtoul(b).filter(|&q| q <= 1024).ok_or(-EINVAL)?;
    let mut s = STATE.lock();
    let c = s.cur.ok_or(-ENODEV)?;
    if let Some(r) = s.list.iter_mut().find(|r| r.name == c) {
        r.quality = q as u16;
    }
    if !s.by_user {
        s.best();
    }
    Ok(b.len())
}

// ---- /dev/hwrng ----

/// 読むだけで開く (Linux の rng_dev_open: 書くためなら EINVAL)
fn open(flags: u32) -> Result<Kind, i64> {
    if flags & file::O_ACCMODE != file::O_RDONLY {
        return Err(-EINVAL);
    }
    Ok(Kind::Ops(Rc::new(Dev)))
}

struct Dev;

impl FileOps for Dev {
    fn describe(&self) -> String {
        "/dev/hwrng".into()
    }
    fn class(&self) -> usize {
        7
    }
    fn opened(&self) -> bool {
        true
    }
    fn stream(&self) -> bool {
        true
    }
    /// Linux の noop_llseek
    fn noop_seek(&self) -> bool {
        true
    }
    fn stat(&self) -> file::Stat {
        file::Stat::dev(crate::vfs::S_IFCHR | 0o600, (10 << 8) | MINOR as u64)
    }
    /// Linux の rng_dev_read: 頼まれた分まで、えらんでいるものから (そのつど見るので、外れたら ENODEV)。待たないなら、
    /// 装置がいま返さなければ EAGAIN (それまでに読めた分があればそれを)。待つなら、シグナルで EINTR
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        let mut n = 0;
        let mut idle = 0;
        while n < dst.len() {
            let Some(r) = STATE.lock().current() else {
                return if n > 0 { Ok(n) } else { Err(-ENODEV) };
            };
            let k = (r.read)(&mut dst[n..]);
            n += k;
            if k == 0 {
                // 装置がいま返さない (ほかの人が読んでいるか、返らなくなった)
                idle += 1;
                if nonblock || idle > 1000 {
                    return if n > 0 { Ok(n) } else { Err(if nonblock { -EAGAIN } else { -EIO }) };
                }
                crate::proc::yield_now();
            }
            let p = crate::proc::current();
            if n < dst.len() && !nonblock && (p.killed || crate::signal::deliverable(p)) {
                return if n > 0 { Ok(n) } else { Err(-EINTR) };
            }
        }
        Ok(n)
    }
}
