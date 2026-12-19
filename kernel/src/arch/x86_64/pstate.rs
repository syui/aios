// CPU の周波数 (Linux の drivers/cpufreq/intel_pstate.c の active mode と、arch/x86/kernel/cpu/aperfmperf.c)。
// ファームウェアがいちばん低いところに置いたままの機械があり、OS が頼まなければ、ずっとそのまま走る。
//
//   CPU ごとに 10 ms おき (tick と、眠りから戻ったとき) に、起きていた時間 (MPERF) を時計 (TSC) でわって忙しさを出し、
//   忙しさ × いちばん高い P-state × 1.25 を頼む (IA32_PERF_CTL)。performance なら、いつもいちばん高いところを。
//   tick を止めて眠る CPU は、頼みが高いままなら、低くなるまで 20 ms おきに起きる (timer.rs の idle)。眠っている CPU の頼みも、
//   同じコアやパッケージの速さを決めるため
//   /sys/devices/system/cpu/cpufreq と intel_pstate は syscpufreq.rs。引数は Linux と同じ intel_pstate=disable と
//   cpufreq.default_governor=performance
//   aios.prochot=ignore (Linux にはない): 外からの「遅くしろ」(PROCHOT#) を聞かない。バッテリーのない MacBook は、ファームウェアが
//   いつもこれでいちばん低いところにおさえる。電気が足りなければ電源が落ちるかもしれないので、ターボは CPU のほうで切る。
//   CPU が自分の熱を守るしくみは、のこる
//   /proc/cpuinfo の cpu MHz は、APERF と MPERF の比 (どの会社の CPU でも)
// まだ: CPU が自分で決めるもの (HWP) をファームウェアが入れているときは、さわらない。Atom。AMD (amd_pstate)。I/O を待ったあとの
// はずみ (iowait_boost)。passive mode (schedutil)
use super::cpuvuln::guest;
use super::{MAXCPU, counter, counter_freq, cpu_id, cpuid, has_leaf, rdmsr, wrmsr};
use crate::cell::Early;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

const MSR_PLATFORM_INFO: u32 = 0xce;
const MSR_MPERF: u32 = 0xe7;
const MSR_APERF: u32 = 0xe8;
const MSR_PERF_STATUS: u32 = 0x198;
const MSR_PERF_CTL: u32 = 0x199;
const MSR_THERM_STATUS: u32 = 0x19c;
const MSR_MISC_ENABLE: u32 = 0x1a0;
const MSR_TURBO_RATIO_LIMIT: u32 = 0x1ad;
const MSR_ENERGY_PERF_BIAS: u32 = 0x1b0;
const MSR_CONFIG_TDP_NOMINAL: u32 = 0x648;
const MSR_CONFIG_TDP_CONTROL: u32 = 0x64b;
const MSR_TURBO_ACTIVATION_RATIO: u32 = 0x64c;
const MSR_PM_ENABLE: u32 = 0x770;
const MSR_POWER_CTL: u32 = 0x1fc;
const POWER_CTL_BIDIR_PROCHOT: u64 = 1;
const MISC_ENABLE_TURBO_DISABLE: u64 = 1 << 38;

/// core_funcs の型 (family 6。Linux の intel_pstate_cpu_ids)
const MODELS: [u32; 24] =
    [0x2a, 0x2d, 0x3a, 0x3c, 0x3d, 0x3e, 0x3f, 0x45, 0x46, 0x47, 0x4e, 0x4f, 0x5e, 0x56, 0x5c, 0x7a, 0x55, 0xa5, 0x6a, 0x8d, 0x8f, 0xcf, 0xae, 0xad];

/// P-state は 100 MHz のいくつか
const KHZ: u32 = 100_000;
/// 見なおす間 (ns)
const SAMPLE: u64 = 10_000_000;

#[derive(Clone, Copy)]
pub struct Hw {
    pub min: u32,
    /// ターボなしでいちばん高いところ (physical は MPERF の進む速さ)
    pub max: u32,
    physical: u32,
    pub turbo: u32,
    /// ファームウェアがターボを切っているか、ない
    pub turbo_disabled: bool,
}

static HW: Early<Option<Hw>> = Early::new(None);
/// APERF と MPERF があるか
static APERF: Early<bool> = Early::new(false);
/// 外からの PROCHOT# を聞かない (aios.prochot=ignore)。そのときはターボも切る
static IGNORE: Early<bool> = Early::new(false);
/// CPU のエネルギーの好み (0 は performance) があるか
static EPB: Early<bool> = Early::new(false);

/// みなのつまみ (/sys/devices/system/cpu/intel_pstate)
pub static NO_TURBO: AtomicBool = AtomicBool::new(false);
pub static MIN_PCT: AtomicU32 = AtomicU32::new(0);
pub static MAX_PCT: AtomicU32 = AtomicU32::new(100);

/// CPU ごと。つまみ (performance、lo、hi) はどの CPU からも書き、のこりは自分だけが書く
#[repr(align(64))]
pub struct Cpu {
    pub performance: AtomicBool,
    /// scaling_min_freq と scaling_max_freq の頼み (kHz)
    pub lo: AtomicU32,
    pub hi: AtomicU32,
    /// いま頼んでいる P-state
    cur: AtomicU32,
    /// 前に見たとき (ns。0 はまだ) と、そのときの数
    at: AtomicU64,
    aperf: AtomicU64,
    mperf: AtomicU64,
    tsc: AtomicU64,
    /// 前の間の、起きていたあいだの速さ (kHz)
    khz: AtomicU32,
}

pub static CPUS: [Cpu; MAXCPU] = [const {
    Cpu {
        performance: AtomicBool::new(false),
        lo: AtomicU32::new(0),
        hi: AtomicU32::new(u32::MAX),
        cur: AtomicU32::new(0),
        at: AtomicU64::new(0),
        aperf: AtomicU64::new(0),
        mperf: AtomicU64::new(0),
        tsc: AtomicU64::new(0),
        khz: AtomicU32::new(0),
    }
}; MAXCPU];

pub fn hw() -> Option<Hw> {
    HW.val()
}

/// 起動のときに 1 度 (cpuvuln::init のあと)
pub fn init() {
    let c6 = if has_leaf(6) { cpuid(6, 0) } else { [0; 4] };
    APERF.set(c6[2] & 1 != 0);
    let v = cpuid(1, 0)[0];
    let intel = cpuid(0, 0)[1] == u32::from_le_bytes(*b"Genu");
    let model = v >> 4 & 0xf | v >> 12 & 0xf0;
    let off = crate::dtb::arg("intel_pstate") == Some("disable");
    if !APERF.val() || !intel || v >> 8 & 0xf != 6 || !MODELS.contains(&model) || guest() || off {
        return;
    }
    if c6[0] & 1 << 7 != 0 && rdmsr(MSR_PM_ENABLE) & 1 != 0 {
        crate::println!("intel_pstate: HWP enabled by the firmware, left alone");
        return;
    }
    let info = rdmsr(MSR_PLATFORM_INFO);
    let (min, physical) = ((info >> 40 & 0xff) as u32, (info >> 8 & 0xff) as u32);
    let max = nominal(info, physical);
    let turbo = ((rdmsr(MSR_TURBO_RATIO_LIMIT) & 0xff) as u32).max(max);
    if min == 0 || max < min {
        return;
    }
    if crate::dtb::arg("aios.prochot") == Some("ignore") {
        IGNORE.set(true);
        wrmsr(MSR_MISC_ENABLE, rdmsr(MSR_MISC_ENABLE) | MISC_ENABLE_TURBO_DISABLE);
    }
    let turbo_disabled = rdmsr(MSR_MISC_ENABLE) & MISC_ENABLE_TURBO_DISABLE != 0 || turbo == max;
    NO_TURBO.store(turbo_disabled, Relaxed);
    MIN_PCT.store(min * 100 / turbo, Relaxed);
    if crate::dtb::arg("cpufreq.default_governor") == Some("performance") {
        CPUS.iter().for_each(|c| c.performance.store(true, Relaxed));
    }
    EPB.set(c6[2] & 1 << 3 != 0);
    HW.set(Some(Hw { min, max, physical, turbo, turbo_disabled }));
    crate::println!("intel_pstate: Intel P-state driver: {} to {} MHz, turbo {} MHz, now {}", min * 100, max * 100, turbo * 100, rdmsr(MSR_PERF_STATUS) >> 8 & 0xff);
    // 頼みを聞かないわけ: CPU の外 (ファームウェアの番人など) が PROCHOT# でおさえているか、SpeedStep が切ってある
    if cpuid(1, 0)[3] & 1 << 22 != 0 && rdmsr(MSR_THERM_STATUS) & 1 << 2 != 0 {
        crate::println!("intel_pstate: PROCHOT# is asserted from outside: the CPU stays slow, whatever is asked for");
    }
    if IGNORE.val() {
        wrmsr(MSR_POWER_CTL, rdmsr(MSR_POWER_CTL) & !POWER_CTL_BIDIR_PROCHOT);
        crate::println!("intel_pstate: aios.prochot=ignore: PROCHOT# from outside ignored, turbo off");
    }
    if rdmsr(MSR_MISC_ENABLE) & 1 << 16 == 0 {
        crate::println!("intel_pstate: SpeedStep is turned off in the CPU");
    }
}

/// ターボなしでいちばん高いところ (Linux の core_get_max_pstate: TDP を選べるものは、その段の)
fn nominal(info: u64, physical: u32) -> u32 {
    if info & 0x6_0000_0000 == 0 {
        return physical;
    }
    let level = rdmsr(MSR_CONFIG_TDP_CONTROL) as u32 & 3;
    let ratio = rdmsr(MSR_CONFIG_TDP_NOMINAL + level) >> if level != 0 { 16 } else { 0 } & 0xff;
    let tar = rdmsr(MSR_TURBO_ACTIVATION_RATIO) & 0xff;
    if ratio > 0 && ratio - 1 == tar { tar as u32 } else { physical }
}

/// cpuinfo の幅 (kHz)
pub fn range(h: &Hw) -> (u32, u32) {
    (h.min * KHZ, if NO_TURBO.load(Relaxed) { h.max } else { h.turbo } * KHZ)
}

/// scaling_min_freq と scaling_max_freq (kHz。幅におさめる)
pub fn limits(h: &Hw, c: &Cpu) -> (u32, u32) {
    let (min, max) = range(h);
    let hi = c.hi.load(Relaxed).clamp(min, max);
    (c.lo.load(Relaxed).clamp(min, hi), hi)
}

/// 頼んでよい P-state の幅 (Linux の intel_pstate_update_perf_limits)
fn bounds(h: &Hw, c: &Cpu) -> (u32, u32) {
    let (lo, hi) = limits(h, c);
    let (lo, hi) = (lo / KHZ, hi / KHZ);
    let most = (h.turbo * MAX_PCT.load(Relaxed)).div_ceil(100);
    let least = (h.turbo * MIN_PCT.load(Relaxed)).div_ceil(100).min(most);
    let (least, most) = (lo.max(least).min(hi), hi.min(most).max(lo));
    let least = least.min(most).max(h.min);
    (least, most.max(least))
}

/// この CPU の速さを見なおす (10 ms たっていれば)。tick と、眠りから戻ったとき (割り込みは止めてある)
pub fn update() {
    if !APERF.val() {
        return;
    }
    let c = &CPUS[cpu_id()];
    let now = crate::timer::uptime_ns();
    let at = c.at.load(Relaxed);
    if now.wrapping_sub(at) < SAMPLE {
        return;
    }
    c.at.store(now.max(1), Relaxed);
    let (a, m, t) = (rdmsr(MSR_APERF), rdmsr(MSR_MPERF), counter());
    let (da, dm, dt) = (a.wrapping_sub(c.aperf.swap(a, Relaxed)), m.wrapping_sub(c.mperf.swap(m, Relaxed)), t.wrapping_sub(c.tsc.swap(t, Relaxed)));
    let h = HW.val();
    if at == 0 {
        if IGNORE.val() {
            wrmsr(MSR_MISC_ENABLE, rdmsr(MSR_MISC_ENABLE) | MISC_ENABLE_TURBO_DISABLE);
        }
        if EPB.val() && rdmsr(MSR_ENERGY_PERF_BIAS) & 0xf == 0 {
            // ファームウェアの 0 (performance) は、決めていないだけのことが多い (Linux の intel_epb.c)。normal に
            wrmsr(MSR_ENERGY_PERF_BIAS, rdmsr(MSR_ENERGY_PERF_BIAS) & !0xf | 6);
        }
        if let Some(h) = h {
            let (least, most) = bounds(&h, c);
            request(c, if c.performance.load(Relaxed) { most } else { least });
        }
        return;
    }
    if dm == 0 || dt == 0 {
        return;
    }
    let (da, dm, dt) = (da as u128, dm as u128, dt as u128);
    c.khz.store((counter_freq() as u128 / 1000 * da / dm) as u32, Relaxed);
    let Some(h) = h else { return };
    let (least, most) = bounds(&h, c);
    if c.performance.load(Relaxed) {
        return request(c, most);
    }
    let top = if NO_TURBO.load(Relaxed) { h.max } else { h.turbo };
    let mut want = ((top + top / 4) as u128 * dm / dt) as u32;
    // 前の間のほうが速かったら、半分だけ近づく (ゆれないように。Linux の get_target_pstate)
    let avg = (h.physical as u128 * da / dm) as u32;
    want = want.max(h.min);
    if avg > want {
        want += (avg - want) / 2;
    }
    request(c, want.clamp(least, most));
}

fn request(c: &Cpu, p: u32) {
    if c.cur.swap(p, Relaxed) == p {
        return;
    }
    let no_turbo = NO_TURBO.load(Relaxed) && !HW.val().is_some_and(|h| h.turbo_disabled);
    wrmsr(MSR_PERF_CTL, (p as u64) << 8 | (no_turbo as u64) << 32);
}

/// 眠る CPU の頼みがまだ高いか (timer.rs: tick を止めずに、また見なおす)
pub fn high() -> bool {
    let Some(h) = HW.val() else { return false };
    let c = &CPUS[cpu_id()];
    !c.performance.load(Relaxed) && c.cur.load(Relaxed) > bounds(&h, c).0
}

/// i 番めの CPU の、このごろの速さ (kHz)。しばらく眠っていれば、いちばん低いところ (わからない機械では時計の速さ)
pub fn khz(i: usize) -> u32 {
    let c = &CPUS[i];
    let k = c.khz.load(Relaxed);
    if k != 0 && crate::timer::uptime_ns().wrapping_sub(c.at.load(Relaxed)) <= 2 * SAMPLE {
        return k;
    }
    HW.val().map_or((counter_freq() / 1000) as u32, |h| h.min * KHZ)
}
