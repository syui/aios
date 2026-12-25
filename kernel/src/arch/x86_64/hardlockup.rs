// 割り込みを止めたまま止まった CPU を、その CPU 自身が見つける (Linux の hardlockup detector: kernel/watchdog_perf.c)。CPU の計数器 0 に、
// 眠っていないあいだの基準のクロックを数えさせ、あふれたら NMI が来るようにしておく。NMI は、割り込みを止めていても届く。
//
// Linux は 10 秒ごとに NMI を受けて、時計が進んだかを見る。ここでは、tick のたび (1 秒に 1 度まで) に計数器を巻きもどすので、ふだんは 1 度も
// 鳴らず、鳴ったときは SECS 秒のあいだ tick がない: もどらない NMI (trap_fatal) のままでよい。
//   nmi_watchdog=0  使わない (Linux と同じ名前)
// Intel だけ (CPUID の 0xa。QEMU の TCG にはない)。AMD はまだ。hlt で止まっている CPU は数えない (それを見るのは装置の番犬)
use super::cpu::{cpuid, has_leaf, rdmsr, wrmsr};
use super::cpuvuln::wrmsr_safe;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

const PMC0: u32 = 0xc1;
const PERFEVTSEL0: u32 = 0x186;
const GLOBAL_STATUS: u32 = 0x38e;
const GLOBAL_CTRL: u32 = 0x38f;
const GLOBAL_OVF_CTRL: u32 = 0x390;
/// 眠っていないあいだの基準のクロック (0x3c の 0x01)、ユーザーとカーネル、あふれたら割り込み、使う
const REF_CYCLES: u64 = 0x013c | 1 << 16 | 1 << 17 | 1 << 20 | 1 << 22;
/// 計数器に書けるのは、31 ビットまでの負の数 (符号をのばす)
const MAX: u64 = 0x7fff_ffff;

/// tick がこれだけなければ (計数器におさまらなければ、もっと早く。ただし LEAST 秒より早くはしない)
const SECS: u64 = 20;
const LEAST: u64 = 10;

/// あふれるまでの数 (0 なら使わない)
static COUNT: AtomicU64 = AtomicU64::new(0);
/// CPU ごとの、さいごに巻きもどした時刻 (counter。0 なら止めてある)
static WOUND: [AtomicU64; crate::smp::MAXCPU] = [const { AtomicU64::new(0) }; crate::smp::MAXCPU];
/// 用意のできた CPU
static READY: AtomicU32 = AtomicU32::new(0);

/// 起動のとき (cpu0): 数える速さをはかる
pub fn init() {
    if !has_leaf(0xa) || crate::dtb::arg("nmi_watchdog").is_some_and(|v| v == "0") {
        return;
    }
    // 版 (2 から、まとめて動かす・止める MSR がある)、計数器の数。ebx の 1 << 2 は、基準のクロックを数えられない印
    let [a, b, ..] = cpuid(0xa, 0);
    if a & 0xff < 2 || a >> 8 & 0xff == 0 || a >> 24 < 3 || b & 1 << 2 != 0 {
        return;
    }
    if !wrmsr_safe(GLOBAL_CTRL, 0) || !wrmsr_safe(PERFEVTSEL0, REF_CYCLES & !(1 << 20)) || !wrmsr_safe(PMC0, 0) || !wrmsr_safe(GLOBAL_CTRL, 1) {
        return;
    }
    let from = rdmsr(PMC0);
    crate::lastwords::spin_ns(10_000_000);
    let a_sec = (rdmsr(PMC0) - from) * 100;
    wrmsr(GLOBAL_CTRL, 0);
    if a_sec == 0 || MAX / a_sec < LEAST {
        return;
    }
    COUNT.store((a_sec * SECS).min(MAX), Ordering::Relaxed);
    println!("watchdog: hard lockup detector: {} s ({} MHz)", SECS.min(MAX / a_sec), a_sec / 1_000_000);
}

/// この CPU は動いている (on でなければ、見張りを止める)
pub fn hard_beat(on: bool) {
    if COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    let cpu = crate::smp::id();
    let (wound, now) = (&WOUND[cpu], super::counter().max(1));
    let last = wound.load(Ordering::Relaxed);
    if !on {
        if last != 0 {
            wound.store(0, Ordering::Relaxed);
            wrmsr(GLOBAL_CTRL, 0);
        }
        return;
    }
    if last != 0 && now - last < crate::timer::freq() {
        return;
    }
    wound.store(now, Ordering::Relaxed);
    if READY.fetch_or(1 << cpu, Ordering::Relaxed) & 1 << cpu == 0 {
        wrmsr(PERFEVTSEL0, REF_CYCLES);
        super::irq::counter_nmi();
    }
    wrmsr(PMC0, COUNT.load(Ordering::Relaxed).wrapping_neg() & 0xffff_ffff);
    if last == 0 {
        wrmsr(GLOBAL_OVF_CTRL, 1);
        wrmsr(GLOBAL_CTRL, 1);
    }
}

/// いま来た NMI は、計数器があふれたものか
pub fn fired() -> bool {
    COUNT.load(Ordering::Relaxed) != 0 && rdmsr(GLOBAL_STATUS) & 1 != 0
}
