// 装置の番犬に共通のところ: 数えるのは CPU の外の部品なので、CPU がみな割り込みを止めたまま止まっても、機械を起こしなおす。
//
// なでるのはカーネル (lastwords.rs の watch_dog: cpu0 の 1 秒ごとの tick と、落ちたあとの始末)。Linux はだれかが /dev/watchdog を開くまで
// 使わないが、aios は起動のときから自分でなでる。kernel.panic が 0 (落ちても止まったまま) のあいだは止めておく。
//
// 数える速さが思っていたのとちがう機械だと、すぐに鳴って、起動するたびに起こしなおしてしまう。それで、はじめの 1 秒は、いちばん長い
// 時間にして数えさせ、数の減りかたを見る。速すぎれば止めて、もう使わない (Linux にはない)
//
// ドライバ (drivers/watchdog): ACPI の WDAT (wdat.rs)、Intel (itco.rs)、AMD (sp5100.rs)。/dev/watchdog は、ソフトの番犬 (watchdog.rs) のまま
use crate::cell::Early;
use core::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};

pub struct Chip {
    pub name: &'static str,
    /// 数えはじめる、止める
    pub run: fn(bool),
    /// 数を、はじめから
    pub ping: fn(),
    /// つぎにはじめから数えるときの数
    pub set: fn(u32),
    /// いまの残りの数 (読めないものなら None)
    pub left: fn() -> Option<u32>,
    /// 1 つ減るのにかかる時間 (ms)
    pub unit_ms: u32,
    /// 使う数と、入れられるいちばん大きな数
    pub count: u32,
    pub most: u32,
}

static CHIP: Early<Option<Chip>> = Early::new(None);

const OFF: u8 = 0;
const TRYING: u8 = 1;
const ON: u8 = 2;
/// 数えるのが速すぎた
const BAD: u8 = 3;
static STATE: AtomicU8 = AtomicU8::new(OFF);
/// 試しはじめた時刻 (起動からの ns) と、そのときの残り
static SINCE: AtomicU64 = AtomicU64::new(0);
static FIRST: AtomicU32 = AtomicU32::new(0);

/// 起動のときに 1 度、見つけたドライバが (まだ数えさせていないもの)
pub fn register(c: Chip) {
    CHIP.set(Some(c));
    crate::lastwords::register_dog(pet);
}

/// name.key=N の秒数。書いていないか、範囲の外なら or。0 (使わない) なら None
pub fn secs(arg: &str, or: u32, least: u32, most: u32) -> Option<u32> {
    let n = crate::dtb::arg(arg).and_then(|v| v.parse().ok()).filter(|n| *n == 0 || (least..=most).contains(n)).unwrap_or(or.clamp(least, most));
    (n != 0).then_some(n)
}

/// 前の起動の印から: 番犬が起こしなおしていた
pub fn was_restarted(name: &str) {
    println!("{}: the last restart was by the watchdog: the machine had stopped", name);
}

/// なでる (on でなければ止める)
fn pet(on: bool) {
    let Some(c) = CHIP.get() else { return };
    let now = crate::timer::uptime_ns();
    match (STATE.load(Relaxed), on) {
        (BAD, _) | (OFF, false) => {}
        (_, false) => {
            (c.run)(false);
            STATE.store(OFF, Relaxed);
        }
        (OFF, true) => {
            (c.set)(c.most);
            (c.run)(true);
            (c.ping)();
            FIRST.store((c.left)().unwrap_or(0), Relaxed);
            SINCE.store(now, Relaxed);
            STATE.store(TRYING, Relaxed);
        }
        (TRYING, true) => {
            let ms = (now - SINCE.load(Relaxed)) / 1_000_000;
            if ms < 500 {
                return;
            }
            let fell = (c.left)().map_or(0, |n| FIRST.load(Relaxed).saturating_sub(n)) as u64;
            if fell > 2 + 2 * ms / c.unit_ms as u64 {
                (c.run)(false);
                STATE.store(BAD, Relaxed);
                println!("{}: it counted {} in {} ms, not one every {} ms: not used", c.name, fell, ms, c.unit_ms);
                return;
            }
            (c.set)(c.count);
            (c.ping)();
            STATE.store(ON, Relaxed);
        }
        (_, true) => (c.ping)(),
    }
}
