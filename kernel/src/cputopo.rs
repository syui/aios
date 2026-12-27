// /sys/devices/system/cpu/cpuN/topology (Linux の drivers/base/topology.c): どの CPU が同じコア、同じパッケージにいるか。
// これがないと、コアの数を数えるプログラム (Unreal Editor、hwloc、lscpu) は、1 つのコアの 2 つのスレッドを 2 つのコアと数える
//
//   physical_package_id, die_id (x86_64), cluster_id, core_id    番号
//   NAME, NAME_list    同じ組の CPU のビット (16 進。桁は CPU の数の分) と、その並び (0-3)。NAME は
//     thread_siblings と core_cpus (同じコア)、cluster_cpus、die_cpus (x86_64)、core_siblings と package_cpus (同じパッケージ)
//
// 番号は smp.rs の topology (起きたときに arch が決める: x86_64 は APIC ID と CPUID、arm64 は DTB の cpu-map)。test/cputopo.c
use crate::arch::{HAS_DIE, NO_CLUSTER};
use crate::smp::{Topo, online, topology};
use alloc::format;
use alloc::string::String;

const FILES: &[&str] = &[
    "physical_package_id", "die_id", "cluster_id", "core_id", "core_cpus", "core_cpus_list", "thread_siblings", "thread_siblings_list",
    "cluster_cpus", "cluster_cpus_list", "die_cpus", "die_cpus_list", "core_siblings", "core_siblings_list", "package_cpus", "package_cpus_list",
];

/// (番号, 名前)。die_* は、ある CPU だけ
pub fn files() -> impl Iterator<Item = (u8, &'static str)> {
    FILES.iter().enumerate().filter(|(_, n)| HAS_DIE || !n.starts_with("die_")).map(|(i, n)| (i as u8, *n))
}

/// cpu と同じ組の CPU のビット
fn group(cpu: usize, same: impl Fn(&Topo, &Topo) -> bool) -> u64 {
    let me = topology(cpu);
    (0..online()).filter(|&c| c == cpu || same(&me, &topology(c))).fold(0, |m, c| m | 1 << c)
}

/// cpuN/topology の i 番のファイルの中身
pub fn show(cpu: usize, i: u8) -> String {
    let t = topology(cpu);
    let name = FILES[i as usize];
    let set = name.trim_end_matches("_list");
    let mask = match set {
        "physical_package_id" => return format!("{}\n", t.package),
        "die_id" => return format!("{}\n", t.die),
        "cluster_id" => return format!("{}\n", t.cluster),
        "core_id" => return format!("{}\n", t.core),
        "cluster_cpus" if t.cluster != NO_CLUSTER => group(cpu, |a, b| a.package == b.package && a.cluster == b.cluster),
        "die_cpus" => group(cpu, |a, b| a.package == b.package && a.die == b.die),
        "core_siblings" | "package_cpus" => group(cpu, |a, b| a.package == b.package),
        _ => group(cpu, |a, b| a == b),
    };
    if set != name {
        return format!("{}\n", crate::procfs::cpu_list(mask));
    }
    format!("{}\n", hex(mask))
}

/// CPU の組を 16 進で (Linux の %*pb): 桁は CPU の数の分、32 こごとにコンマ
pub fn hex(mask: u64) -> String {
    let n = online().max(1);
    let low = mask as u32;
    if n > 32 { format!("{:0w$x},{:08x}", mask >> 32, low, w = (n - 32).div_ceil(4)) } else { format!("{:0w$x}", low, w = n.div_ceil(4)) }
}
