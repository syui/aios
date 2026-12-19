// CPU の機能: auxv の AT_HWCAP と /proc/cpuinfo (Linux の arch/x86/kernel/cpu/proc.c)
use super::cpu::{cpuid, has_leaf};
use alloc::string::String;

/// (AT_HWCAP, AT_HWCAP2): CPUID の 1 の EDX と、ユーザーが使える FSGSBASE (1 ビットめ)
pub fn hwcaps() -> (u64, u64) {
    let fsgs = has_leaf(7) && cpuid(7, 0)[1] & 1 != 0;
    (cpuid(1, 0)[3] as u64, (fsgs as u64) << 1)
}

/// flags に書く名前: (CPUID の葉、下の葉、レジスタ (eax 0、ebx 1、ecx 2、edx 3)、下のビットから順の名前。"" は書かない)
const FLAGS: &[(u32, u32, usize, &[(u8, &str)])] = &[
    (
        1,
        0,
        3,
        &[
            (0, "fpu"), (1, "vme"), (2, "de"), (3, "pse"), (4, "tsc"), (5, "msr"), (6, "pae"), (7, "mce"), (8, "cx8"), (9, "apic"), (11, "sep"), (12, "mtrr"), (13, "pge"),
            (14, "mca"), (15, "cmov"), (16, "pat"), (17, "pse36"), (19, "clflush"), (23, "mmx"), (24, "fxsr"), (25, "sse"), (26, "sse2"), (27, "ss"), (28, "ht"),
        ],
    ),
    (0x8000_0001, 0, 3, &[(11, "syscall"), (20, "nx"), (22, "mmxext"), (25, "fxsr_opt"), (26, "pdpe1gb"), (27, "rdtscp"), (29, "lm")]),
    (
        1,
        0,
        2,
        &[
            (0, "pni"), (1, "pclmulqdq"), (3, "monitor"), (9, "ssse3"), (12, "fma"), (13, "cx16"), (17, "pcid"), (19, "sse4_1"), (20, "sse4_2"), (21, "x2apic"), (22, "movbe"),
            (23, "popcnt"), (24, "tsc_deadline_timer"), (25, "aes"), (26, "xsave"), (28, "avx"), (29, "f16c"), (30, "rdrand"), (31, "hypervisor"),
        ],
    ),
    (0x8000_0008, 0, 1, &[(0, "clzero"), (1, "irperf"), (2, "xsaveerptr"), (4, "rdpru"), (9, "wbnoinvd"), (12, "ibpb"), (14, "ibrs"), (15, "stibp"), (24, "ssbd")]),
    (0x8000_0001, 0, 2, &[(0, "lahf_lm"), (2, "svm"), (5, "abm"), (6, "sse4a"), (7, "misalignsse"), (8, "3dnowprefetch")]),
    (
        7,
        0,
        1,
        &[
            (0, "fsgsbase"), (3, "bmi1"), (5, "avx2"), (7, "smep"), (8, "bmi2"), (9, "erms"), (10, "invpcid"), (18, "rdseed"), (19, "adx"), (20, "smap"), (23, "clflushopt"),
            (24, "clwb"), (29, "sha_ni"),
        ],
    ),
    (7, 0, 3, &[(10, "md_clear"), (26, "ibrs"), (26, "ibpb"), (27, "stibp"), (28, "flush_l1d"), (29, "arch_capabilities"), (31, "ssbd")]),
    (7, 0, 2, &[(2, "umip"), (3, "pku"), (9, "vaes"), (10, "vpclmulqdq"), (22, "rdpid")]),
];

fn flags() -> String {
    let mut s = String::new();
    for (leaf, sub, reg, names) in FLAGS {
        if !has_leaf(*leaf) {
            continue;
        }
        let v = cpuid(*leaf, *sub)[*reg];
        for (bit, name) in *names {
            if v >> bit & 1 != 0 {
                s.push_str(name);
                s.push(' ');
            }
        }
    }
    if super::pti::on() {
        s.push_str("pti ");
    }
    s.pop();
    s
}

/// 4 バイトずつの ASCII (NUL まで)
fn text(regs: &[u32]) -> String {
    regs.iter().flat_map(|r| r.to_le_bytes()).take_while(|&c| c != 0).map(char::from).collect()
}

/// CPU の名前 (CPUID の 0x80000002〜4)
fn model_name() -> String {
    if !has_leaf(0x8000_0004) {
        return "unknown".into();
    }
    let r: alloc::vec::Vec<u32> = (0x8000_0002..=0x8000_0004).flat_map(|l| cpuid(l, 0)).collect();
    text(&r).trim().into()
}

/// /proc/cpuinfo の i 番めの CPU
pub fn cpuinfo(i: usize) -> String {
    let [_, b, c, d] = cpuid(0, 0);
    let v = cpuid(1, 0)[0];
    let family = (v >> 8 & 0xf) + if v >> 8 & 0xf == 0xf { v >> 20 & 0xff } else { 0 };
    let model = (v >> 4 & 0xf) | if matches!(v >> 8 & 0xf, 6 | 0xf) { (v >> 16 & 0xf) << 4 } else { 0 };
    let hz = super::cpu::counter_freq();
    let khz = super::pstate::khz(i);
    let phys = if has_leaf(0x8000_0008) { cpuid(0x8000_0008, 0)[0] } else { 0x3024 };
    alloc::format!(
        "processor\t: {}\nvendor_id\t: {}\ncpu family\t: {}\nmodel\t\t: {}\nmodel name\t: {}\nstepping\t: {}\nmicrocode\t: {:#x}\ncpu MHz\t\t: {}.{:03}\nphysical id\t: 0\nsiblings\t: {}\ncore id\t\t: {}\ncpu cores\t: {}\napicid\t\t: {}\ninitial apicid\t: {}\nfpu\t\t: yes\nfpu_exception\t: yes\ncpuid level\t: {}\nwp\t\t: yes\nflags\t\t: {}\nbugs\t\t: {}\nbogomips\t: {}.{:02}\nclflush size\t: {}\ncache_alignment\t: 64\naddress sizes\t: {} bits physical, {} bits virtual\npower management:\n\n",
        i,
        text(&[b, d, c]),
        family,
        model,
        model_name(),
        v & 0xf,
        super::microcode::revision(),
        khz / 1000,
        khz % 1000,
        crate::smp::online(),
        i,
        crate::smp::online(),
        i,
        i,
        cpuid(0, 0)[0],
        flags(),
        super::cpuvuln::bugs(),
        hz * 2 / 1_000_000,
        hz * 2 / 10_000 % 100,
        (cpuid(1, 0)[1] >> 8 & 0xff) * 8,
        phys & 0xff,
        phys >> 8 & 0xff,
    )
}
