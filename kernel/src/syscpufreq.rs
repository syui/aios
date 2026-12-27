// /sys/devices/system/cpu の cpufreq と intel_pstate (Linux の drivers/cpufreq/cpufreq.c と intel_pstate.c): 周波数のつまみを
// sysfs.rs の木に見せる。sysfs.rs は Node::Freq で入口と親だけをつなぎ、中はここが決める (systty.rs と同じ形)
//
//   /sys/devices/system/cpu/cpufreq/policyN/    CPU ごと (Linux の intel_pstate と同じで、1 つの CPU に 1 つ)
//   /sys/devices/system/cpu/cpuN/cpufreq        そこへのリンク
//   /sys/devices/system/cpu/intel_pstate/       みなのつまみ (no_turbo、max_perf_pct、min_perf_pct など)
// 周波数を決めるもの (arch の pstate.rs) のない機械では、どれもない。書いたものは、その CPU のつぎの見なおし (10 ms おき) から効く。
// まだ: status に passive と off を書くこと (EOPNOTSUPP)
use crate::arch::pstate::{self, CPUS, EPPS, Hw, MAX_PCT, MIN_PCT, NO_TURBO};
use crate::sysfs::rel;
use crate::vfs::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;

const EOPNOTSUPP: i64 = 95;
const EACCES: i64 = 13;

#[derive(Clone, Copy, PartialEq)]
pub enum T {
    /// cpufreq/、その中の policyN、そのファイル (FILES の番号)
    Dir,
    Policy(u16),
    File(u16, u8),
    /// cpuN/cpufreq
    Link(u16),
    /// intel_pstate/ とそのファイル (KNOBS の番号)
    Pstate,
    Knob(u8),
}

/// 親 (sysfs.rs の木のどこか)
pub enum Up {
    T(T),
    Cpu,
    CpuN(u16),
}

const FILES: [(&str, u32); 16] = [
    ("affected_cpus", 0o444),
    ("base_frequency", 0o444),
    ("cpuinfo_avg_freq", 0o444),
    ("cpuinfo_max_freq", 0o444),
    ("cpuinfo_min_freq", 0o444),
    ("cpuinfo_transition_latency", 0o444),
    ("energy_performance_available_preferences", 0o444),
    ("energy_performance_preference", 0o644),
    ("related_cpus", 0o444),
    ("scaling_available_governors", 0o444),
    ("scaling_cur_freq", 0o444),
    ("scaling_driver", 0o444),
    ("scaling_governor", 0o644),
    ("scaling_max_freq", 0o644),
    ("scaling_min_freq", 0o644),
    ("scaling_setspeed", 0o644),
];
/// HWP のときだけ
const HWP_ONLY: [&str; 3] = ["base_frequency", "energy_performance_available_preferences", "energy_performance_preference"];
const KNOBS: [(&str, u32); 6] = [("max_perf_pct", 0o644), ("min_perf_pct", 0o644), ("no_turbo", 0o644), ("num_pstates", 0o444), ("status", 0o644), ("turbo_pct", 0o444)];

pub fn is_dir(t: T) -> bool {
    matches!(t, T::Dir | T::Policy(_) | T::Pstate)
}

pub fn ino(t: T) -> u64 {
    let (k, a, b): (u64, u16, u8) = match t {
        T::Dir => (0, 0, 0),
        T::Policy(n) => (1, n, 0),
        T::File(n, f) => (2, n, f),
        T::Link(n) => (3, n, 0),
        T::Pstate => (4, 0, 0),
        T::Knob(f) => (5, 0, f),
    };
    1 << 58 | k << 40 | (a as u64) << 8 | b as u64
}

pub fn parent(t: T) -> Up {
    match t {
        T::Dir | T::Pstate => Up::Cpu,
        T::Policy(_) => Up::T(T::Dir),
        T::File(n, _) => Up::T(T::Policy(n)),
        T::Link(n) => Up::CpuN(n),
        T::Knob(_) => Up::T(T::Pstate),
    }
}

pub fn link(t: T) -> Option<String> {
    let T::Link(n) = t else { return None };
    Some(rel(&format!("devices/system/cpu/cpu{}", n), &format!("devices/system/cpu/cpufreq/policy{}", n)))
}

/// ファイルの mode (ディレクトリとリンクは sysfs.rs が決める)
pub fn mode(t: T) -> u32 {
    match t {
        T::File(_, f) => FILES[f as usize].1,
        T::Knob(f) => KNOBS[f as usize].1,
        _ => 0o444,
    }
}

/// /sys/devices/system/cpu に足すもの
pub fn under_cpu() -> Vec<(String, T)> {
    if pstate::hw().is_some() { [("cpufreq".into(), T::Dir), ("intel_pstate".into(), T::Pstate)].into() } else { Vec::new() }
}

/// cpuN に足すもの
pub fn under_cpun(n: u16) -> Option<(String, T)> {
    pstate::hw().map(|_| ("cpufreq".into(), T::Link(n)))
}

/// ディレクトリの中
pub fn children(t: T) -> Vec<(String, T)> {
    match t {
        T::Dir => (0..crate::smp::online().max(1) as u16).map(|n| (format!("policy{}", n), T::Policy(n))).collect(),
        T::Policy(n) => FILES.iter().enumerate().filter(|(_, x)| pstate::hw().is_some_and(|h| h.hwp) || !HWP_ONLY.contains(&x.0)).map(|(f, x)| (x.0.into(), T::File(n, f as u8))).collect(),
        T::Pstate => KNOBS.iter().enumerate().map(|(f, x)| (x.0.into(), T::Knob(f as u8))).collect(),
        _ => Vec::new(),
    }
}

pub fn lookup(t: T, name: &str) -> Result<T, i64> {
    children(t).into_iter().find(|c| c.0 == name).map(|c| c.1).ok_or(-ENOENT)
}

fn min_pct(h: &Hw) -> u32 {
    h.min * 100 / h.turbo
}

/// ファイルの中身
pub fn read(t: T) -> Result<Vec<u8>, i64> {
    let h = pstate::hw().ok_or(-ENOENT)?;
    let s = match t {
        T::File(n, f) => {
            let c = CPUS.get(n as usize).ok_or(-ENOENT)?;
            let h = pstate::of(c).ok_or(-ENOENT)?;
            let num = |v: u32| format!("{}\n", v);
            match FILES[f as usize].0 {
                "affected_cpus" | "related_cpus" => num(n as u32),
                "base_frequency" => num(pstate::base(&h)),
                "energy_performance_available_preferences" => ["default"].into_iter().chain(EPPS.iter().map(|e| e.0)).map(|e| format!("{} ", e)).collect::<String>() + "\n",
                "energy_performance_preference" => {
                    let v = if c.performance.load(Relaxed) { 0 } else { c.epp.load(Relaxed) };
                    EPPS.iter().find(|e| e.1 == v).map_or_else(|| num(v), |e| format!("{}\n", e.0))
                }
                "cpuinfo_avg_freq" | "scaling_cur_freq" => num(pstate::khz(n as usize)),
                "cpuinfo_max_freq" => num(pstate::range(&h).1),
                "cpuinfo_min_freq" => num(pstate::range(&h).0),
                "cpuinfo_transition_latency" => num(0),
                "scaling_available_governors" => "performance powersave\n".into(),
                "scaling_driver" => "intel_pstate\n".into(),
                "scaling_governor" => if c.performance.load(Relaxed) { "performance\n" } else { "powersave\n" }.into(),
                "scaling_max_freq" => num(pstate::limits(&h, c).1),
                "scaling_min_freq" => num(pstate::limits(&h, c).0),
                _ => "<unsupported>\n".into(),
            }
        }
        T::Knob(f) => {
            let (all, plain) = (h.turbo - h.min + 1, h.max - h.min + 1);
            match KNOBS[f as usize].0 {
                "max_perf_pct" => format!("{}\n", MAX_PCT.load(Relaxed)),
                "min_perf_pct" => format!("{}\n", MIN_PCT.load(Relaxed)),
                "no_turbo" => format!("{}\n", NO_TURBO.load(Relaxed) as u32),
                "num_pstates" => format!("{}\n", all),
                "status" => "active\n".into(),
                // Linux の固定小数点 (8 ビット) のまるめのまま
                _ => format!("{}\n", 100 - ((plain << 8) / all * 100 >> 8)),
            }
        }
        _ => return Err(-EINVAL),
    };
    Ok(s.into_bytes())
}

pub fn write(t: T, b: &[u8]) -> Result<usize, i64> {
    let h = pstate::hw().ok_or(-ENOENT)?;
    let word = core::str::from_utf8(b).ok().and_then(|s| s.split_ascii_whitespace().next()).ok_or(-EINVAL)?;
    let num = || word.parse::<u32>().map_err(|_| -EINVAL);
    match t {
        T::File(n, f) => {
            let c = CPUS.get(n as usize).ok_or(-ENOENT)?;
            match FILES[f as usize].0 {
                "scaling_governor" => match word {
                    "performance" => c.performance.store(true, Relaxed),
                    "powersave" => c.performance.store(false, Relaxed),
                    _ => return Err(-EINVAL),
                },
                "scaling_max_freq" => c.hi.store(num()?, Relaxed),
                "scaling_min_freq" => c.lo.store(num()?, Relaxed),
                "energy_performance_preference" => pstate::set_epp(c, word)?,
                "scaling_setspeed" => return Err(-EINVAL),
                _ => return Err(-EACCES),
            }
        }
        T::Knob(f) => match KNOBS[f as usize].0 {
            "max_perf_pct" => MAX_PCT.store(num()?.min(100).max(MIN_PCT.load(Relaxed)), Relaxed),
            "min_perf_pct" => MIN_PCT.store(num()?.max(min_pct(&h)).min(MAX_PCT.load(Relaxed)), Relaxed),
            "no_turbo" => {
                let off = num()? != 0;
                if h.turbo_disabled && !off {
                    return Err(-EPERM);
                }
                NO_TURBO.store(off, Relaxed);
                if off {
                    MIN_PCT.fetch_min(h.max * 100 / h.turbo, Relaxed);
                }
            }
            "status" if word == "active" => {}
            "status" if matches!(word, "passive" | "off") => return Err(-EOPNOTSUPP),
            "status" => return Err(-EINVAL),
            _ => return Err(-EACCES),
        },
        _ => return Err(-EACCES),
    }
    Ok(b.len())
}
