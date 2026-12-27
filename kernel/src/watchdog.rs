// /dev/watchdog (misc 10:130): ソフトの番犬 (Linux の drivers/watchdog/softdog.c と、口は watchdog_dev.c)。開くと数えはじめ、
// 決めた秒数 (はじめは 60) のあいだ書きこみも WDIOC_KEEPALIVE もなければ、起こしなおす。'V' を書いてから閉じると止まり、
// そうでなければ閉じても数えつづける (使っていたプログラムが死んだとき)。開けるのは 1 人 (EBUSY)
//
// コマンドライン (Linux のモジュールの引数と同じ名前):
//   softdog.soft_active_on_boot=1  だれも開かなくても、起動のときから数える。aios が新しいカーネルを試すときに書く
//                                  (user/src/lib/trial.rs): aiosd が開いて 'V' で閉じれば、起動できたことになる
//   softdog.soft_margin=N          はじめの秒数 (1〜65535)
//   softdog.soft_panic=1           起こしなおすかわりに panic する (わけと、CPU がどこにいたかが出る。そのあとは panic=N)
//   softdog.soft_noboot=1          知らせるだけ
// ちがい: nowayout、soft_reboot_cmd、/dev/watchdog0 と /sys/class/watchdog はない。見るのは cpu0 の 1 秒ごとの tick なので、
// 1 秒までおくれ、cpu0 が割り込みを止めたまま止まると鳴らない (それを見るのは lastwords.rs と、装置の番犬 drivers/watchdog)
use crate::file::{self, FileOps, Kind};
use crate::timer::{self, HZ};
use alloc::rc::Rc;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub const MINOR: u32 = 130;

const EFAULT: i64 = 14;
const EBUSY: i64 = 16;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const EOPNOTSUPP: i64 = 95;

/// 鳴る時刻 (tick)。0 なら数えていない
static DEADLINE: AtomicU64 = AtomicU64::new(0);
/// さいごの知らせ (tick。Linux の last_keepalive)
static LAST: AtomicU64 = AtomicU64::new(0);
/// 秒数 (Linux の wdd->timeout)
static MARGIN: AtomicU32 = AtomicU32::new(60);
static OPEN: AtomicBool = AtomicBool::new(false);
/// 開いた人が始めて、まだ止めていない (Linux の WDOG_ACTIVE)。起動のときから数えているだけなら false
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// さいごに書いたものに 'V' があった (閉じると止まる: Linux の _WDOG_ALLOW_RELEASE)
static MAGIC: AtomicBool = AtomicBool::new(false);
/// さいごの GETSTATUS のあとに知らせがあった (_WDOG_KEEPALIVE)
static PINGED: AtomicBool = AtomicBool::new(false);

const MAX_MARGIN: u32 = 65535;

/// softdog.NAME=N (0 でない数か y か on なら、はい)
fn on(name: &str) -> bool {
    crate::dtb::arg(name).is_some_and(|v| matches!(v, "y" | "Y" | "on") || v.parse::<i32>().is_ok_and(|n| n != 0))
}

/// 起動のとき
pub fn init() {
    if let Some(n) = crate::dtb::arg("softdog.soft_margin").and_then(|s| s.parse().ok()).filter(|n| (1..=MAX_MARGIN).contains(n)) {
        MARGIN.store(n, Ordering::Relaxed);
    }
    file::register_misc(MINOR, open);
    crate::fs::add_dev("watchdog", 0o600, false, 10, MINOR);
    if on("softdog.soft_active_on_boot") {
        run();
        println!("softdog: soft_margin={} sec soft_panic={}, active on boot", MARGIN.load(Ordering::Relaxed), on("softdog.soft_panic") as u8);
    }
    timer::every(HZ, look);
    crate::syscall::before_reboot(rebooting);
}

/// 1 秒ごと (cpu0 の tick): 期限をすぎたか (Linux の softdog_fire)
fn look() {
    let d = DEADLINE.load(Ordering::Relaxed);
    if d == 0 || timer::ticks() < d {
        return;
    }
    DEADLINE.store(0, Ordering::Relaxed);
    if on("softdog.soft_noboot") {
        println!("softdog: Triggered - Reboot ignored");
    } else if on("softdog.soft_panic") {
        println!("softdog: Initiating panic");
        panic!("Software Watchdog Timer expired");
    } else {
        println!("softdog: Initiating system reboot");
        crate::lastwords::save();
        crate::arch::power::restart();
    }
}

/// いまから数えなおす (Linux の softdog_ping)
fn run() {
    let now = timer::ticks();
    LAST.store(now, Ordering::Relaxed);
    DEADLINE.store(now + MARGIN.load(Ordering::Relaxed) as u64 * HZ, Ordering::Relaxed);
}

/// 知らせ (Linux の watchdog_ping: 止まっていれば何もしない)
fn ping() {
    if ACTIVE.load(Ordering::Relaxed) {
        PINGED.store(true, Ordering::Relaxed);
        run();
    }
}

fn start() {
    if !ACTIVE.swap(true, Ordering::Relaxed) {
        PINGED.store(true, Ordering::Relaxed);
        run();
    }
}

fn stop() {
    if ACTIVE.swap(false, Ordering::Relaxed) {
        DEADLINE.store(0, Ordering::Relaxed);
    }
}

/// 機械を起こしなおす・切るとき (Linux の watchdog_stop_on_reboot): 書き出しに時間がかかっても鳴らない。起動のときから数えていて、
/// まだだれも開いていないものも止める
fn rebooting() {
    ACTIVE.store(false, Ordering::Relaxed);
    DEADLINE.store(0, Ordering::Relaxed);
}

/// WDIOC_GETTIMELEFT (Linux の watchdog_get_timeleft)
fn left() -> u32 {
    if !ACTIVE.load(Ordering::Relaxed) {
        return 0;
    }
    let gone = (timer::ticks() - LAST.load(Ordering::Relaxed)).div_ceil(HZ);
    (MARGIN.load(Ordering::Relaxed) as u64).saturating_sub(gone) as u32
}

/// 開くと数えはじめる (Linux の watchdog_open)
fn open(_flags: u32) -> Result<Kind, i64> {
    if OPEN.swap(true, Ordering::SeqCst) {
        return Err(-EBUSY);
    }
    start();
    Ok(Kind::Ops(Rc::new(Dev)))
}

struct Dev;

const WDIOC_GETSUPPORT: u64 = 0x8028_5700;
const WDIOC_GETSTATUS: u64 = 0x8004_5701;
const WDIOC_GETBOOTSTATUS: u64 = 0x8004_5702;
const WDIOC_SETOPTIONS: u64 = 0x8004_5704;
const WDIOC_KEEPALIVE: u64 = 0x8004_5705;
const WDIOC_SETTIMEOUT: u64 = 0xc004_5706;
const WDIOC_GETTIMEOUT: u64 = 0x8004_5707;
const WDIOC_SETPRETIMEOUT: u64 = 0xc004_5708;
const WDIOC_GETPRETIMEOUT: u64 = 0x8004_5709;
const WDIOC_GETTIMELEFT: u64 = 0x8004_570a;
const WDIOF_SETTIMEOUT: u32 = 0x80;
const WDIOF_MAGICCLOSE: u32 = 0x100;
const WDIOF_KEEPALIVEPING: u32 = 0x8000;
const WDIOS_DISABLECARD: u32 = 1;
const WDIOS_ENABLECARD: u32 = 2;

fn put(arg: usize, b: &[u8]) -> Result<i64, i64> {
    crate::proc::current().pt().copy_out(arg, b).ok_or(-EFAULT).map(|_| 0)
}

fn get(arg: usize) -> Result<u32, i64> {
    let mut b = [0u8; 4];
    crate::proc::current().pt().copy_in(&mut b, arg).ok_or(-EFAULT)?;
    Ok(u32::from_le_bytes(b))
}

impl FileOps for Dev {
    fn describe(&self) -> String {
        "/dev/watchdog".into()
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
    fn stat(&self) -> file::Stat {
        file::Stat::dev(crate::vfs::S_IFCHR | 0o600, (10 << 8) | MINOR as u64)
    }
    /// 知らせ (Linux の watchdog_write: 中に 'V' があれば、閉じたときに止まる。空なら何もしない)
    fn write(&self, src: &[u8], _nonblock: bool) -> Result<usize, i64> {
        if !src.is_empty() {
            MAGIC.store(src.contains(&b'V'), Ordering::Relaxed);
            ping();
        }
        Ok(src.len())
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        Some(match req {
            // struct watchdog_info: options、firmware_version、identity[32]
            WDIOC_GETSUPPORT => {
                let mut b = [0u8; 40];
                b[..4].copy_from_slice(&(WDIOF_SETTIMEOUT | WDIOF_MAGICCLOSE | WDIOF_KEEPALIVEPING).to_le_bytes());
                b[8..25].copy_from_slice(b"Software Watchdog");
                put(arg, &b)
            }
            WDIOC_GETSTATUS => {
                let magic = if MAGIC.load(Ordering::Relaxed) { WDIOF_MAGICCLOSE } else { 0 };
                let pinged = if PINGED.swap(false, Ordering::Relaxed) { WDIOF_KEEPALIVEPING } else { 0 };
                put(arg, &(magic | pinged).to_le_bytes())
            }
            WDIOC_GETBOOTSTATUS => put(arg, &[0; 4]),
            WDIOC_SETOPTIONS => get(arg).map(|v| {
                if v & WDIOS_DISABLECARD != 0 {
                    stop();
                }
                if v & WDIOS_ENABLECARD != 0 {
                    start();
                }
                0
            }),
            WDIOC_KEEPALIVE => {
                ping();
                Ok(0)
            }
            WDIOC_SETTIMEOUT => get(arg).and_then(|n| {
                if !(1..=MAX_MARGIN).contains(&n) {
                    return Err(-EINVAL);
                }
                MARGIN.store(n, Ordering::Relaxed);
                ping();
                put(arg, &n.to_le_bytes())
            }),
            WDIOC_GETTIMEOUT => put(arg, &MARGIN.load(Ordering::Relaxed).to_le_bytes()),
            WDIOC_GETPRETIMEOUT => put(arg, &[0; 4]),
            WDIOC_GETTIMELEFT => put(arg, &left().to_le_bytes()),
            // pretimeout はない (CONFIG_SOFT_WATCHDOG_PRETIMEOUT のない Linux と同じ)
            WDIOC_SETPRETIMEOUT => get(arg).and(Err(-EOPNOTSUPP)),
            _ => Err(-ENOTTY),
        })
    }
    /// 閉じた (Linux の watchdog_release: 'V' のあとなら止める。そうでなければ、もう 1 回ぶん待つ)
    fn release(&self) {
        if ACTIVE.load(Ordering::Relaxed) {
            if MAGIC.swap(false, Ordering::Relaxed) {
                stop();
            } else {
                println!("watchdog: watchdog0: watchdog did not stop!");
                ping();
            }
        }
        OPEN.store(false, Ordering::Release);
    }
}
