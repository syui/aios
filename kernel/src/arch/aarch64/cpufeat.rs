// CPU の機能の印: auxv の AT_HWCAP と AT_HWCAP2 (exec.rs)、/proc/cpuinfo
use alloc::string::String;

/// ID レジスタ (hwcaps と trap.rs の emulate_mrs が読むもの)
#[derive(Clone, Copy)]
enum Id {
    Pfr0,
    Pfr1,
    Isar0,
    Isar1,
    Isar2,
    Mmfr0,
    Mmfr1,
    Mmfr2,
}

/// 印 1 つ: (/proc/cpuinfo の名前, AT_HWCAP2 か, ビット, レジスタ, 欄の位置, 最小の値, 符号つきの欄か)。Linux の
/// arch/arm64/kernel/cpufeature.c (arm64_elf_hwcaps) と同じ決まりで、ビットの順 (cpuinfo の Features もこの順)。
/// カーネルが使わせていないもの (SVE と SME: Z と ZA のレジスタを切りかえで残さない、MTE、BTI、ポインタ認証、GCS、
/// MOPS、WFxT) と、仕掛けのないもの (evtstrm: タイマのイベントの流れ) は出さない。SSBS は cpuvuln.rs が PSTATE.SSBS を
/// スレッドごとに扱うので出す (Linux と同じく SSBS2 から: EL0 の MRS / MSR SSBS)
const CAPS: &[(&str, bool, u32, Id, u32, u64, bool)] = &[
    ("fp", false, 0, Id::Pfr0, 16, 0, true),
    ("asimd", false, 1, Id::Pfr0, 20, 0, true),
    ("aes", false, 3, Id::Isar0, 4, 1, false),
    ("pmull", false, 4, Id::Isar0, 4, 2, false),
    ("sha1", false, 5, Id::Isar0, 8, 1, false),
    ("sha2", false, 6, Id::Isar0, 12, 1, false),
    ("crc32", false, 7, Id::Isar0, 16, 1, false),
    ("atomics", false, 8, Id::Isar0, 20, 2, false),
    ("fphp", false, 9, Id::Pfr0, 16, 1, true),
    ("asimdhp", false, 10, Id::Pfr0, 20, 1, true),
    // cpuid (11) はいつも (EL0 の MRS で ID レジスタを読める: trap.rs の emulate_mrs)
    ("asimdrdm", false, 12, Id::Isar0, 28, 1, false),
    ("jscvt", false, 13, Id::Isar1, 12, 1, false),
    ("fcma", false, 14, Id::Isar1, 16, 1, false),
    ("lrcpc", false, 15, Id::Isar1, 20, 1, false),
    ("dcpop", false, 16, Id::Isar1, 0, 1, false),
    ("sha3", false, 17, Id::Isar0, 32, 1, false),
    ("sm3", false, 18, Id::Isar0, 36, 1, false),
    ("sm4", false, 19, Id::Isar0, 40, 1, false),
    ("asimddp", false, 20, Id::Isar0, 44, 1, false),
    ("sha512", false, 21, Id::Isar0, 12, 2, false),
    ("asimdfhm", false, 23, Id::Isar0, 48, 1, false),
    ("dit", false, 24, Id::Pfr0, 48, 1, false),
    ("uscat", false, 25, Id::Mmfr2, 32, 1, false),
    ("ilrcpc", false, 26, Id::Isar1, 20, 2, false),
    ("flagm", false, 27, Id::Isar0, 52, 1, false),
    ("ssbs", false, 28, Id::Pfr1, 4, 2, false),
    ("sb", false, 29, Id::Isar1, 36, 1, false),
    ("dcpodp", true, 0, Id::Isar1, 0, 2, false),
    ("flagm2", true, 7, Id::Isar0, 52, 2, false),
    ("frint", true, 8, Id::Isar1, 32, 1, false),
    ("i8mm", true, 13, Id::Isar1, 52, 1, false),
    ("bf16", true, 14, Id::Isar1, 44, 1, false),
    ("dgh", true, 15, Id::Isar1, 48, 1, false),
    ("rng", true, 16, Id::Isar0, 60, 1, false),
    ("ecv", true, 19, Id::Mmfr0, 60, 1, false),
    ("afp", true, 20, Id::Mmfr1, 44, 1, false),
    ("rpres", true, 21, Id::Isar2, 4, 1, false),
    ("ebf16", true, 32, Id::Isar1, 44, 2, false),
    ("cssc", true, 34, Id::Isar2, 52, 1, false),
    ("rprfm", true, 35, Id::Isar2, 48, 1, false),
    ("hbc", true, 44, Id::Isar2, 20, 1, false),
    ("lrcpc3", true, 46, Id::Isar1, 20, 3, false),
    ("lse128", true, 47, Id::Isar0, 20, 3, false),
];

/// ID レジスタの値 (この CPU の)
fn id_reg(r: Id) -> u64 {
    let v: u64;
    unsafe {
        match r {
            Id::Pfr0 => core::arch::asm!("mrs {}, id_aa64pfr0_el1", out(reg) v),
            Id::Pfr1 => core::arch::asm!("mrs {}, id_aa64pfr1_el1", out(reg) v),
            Id::Isar0 => core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) v),
            Id::Isar1 => core::arch::asm!("mrs {}, id_aa64isar1_el1", out(reg) v),
            // 古いアセンブラの名前のない ID_AA64ISAR2_EL1 (op0 3, op1 0, CRn 0, CRm 6, op2 2)
            Id::Isar2 => core::arch::asm!("mrs {}, s3_0_c0_c6_2", out(reg) v),
            Id::Mmfr0 => core::arch::asm!("mrs {}, id_aa64mmfr0_el1", out(reg) v),
            Id::Mmfr1 => core::arch::asm!("mrs {}, id_aa64mmfr1_el1", out(reg) v),
            Id::Mmfr2 => core::arch::asm!("mrs {}, id_aa64mmfr2_el1", out(reg) v),
        }
    }
    v
}

fn has(c: &(&str, bool, u32, Id, u32, u64, bool)) -> bool {
    let v = (id_reg(c.3) >> c.4) & 0xf;
    // 符号つきの欄 (FP と AdvSIMD) の 0xf は「ない」(-1)
    if c.6 && v == 0xf {
        return false;
    }
    v >= c.5
}

/// (AT_HWCAP, AT_HWCAP2): この CPU で使える命令 (Linux の arm64 と同じ印)。前は FP、ASIMD、AES、PMULL、SHA1、SHA2、
/// CRC32、ATOMICS と CPUID だけで、dotprod (asimddp) や fp16 (asimdhp)、i8mm を見るもの (llama.cpp の ggml、zstd、dav1d)
/// が、ある CPU でもおそい道を選んでいた
pub fn hwcaps() -> (u64, u64) {
    let mut h = (1u64 << 11, 0u64); // CPUID
    for c in CAPS.iter().filter(|c| has(c)) {
        if c.1 {
            h.1 |= 1 << c.2;
        } else {
            h.0 |= 1 << c.2;
        }
    }
    h
}

/// /proc/cpuinfo の Features (Linux と同じ名前と順)
fn features() -> String {
    let mut s = String::new();
    for c in CAPS.iter() {
        if c.2 == 12 && !c.1 {
            // cpuid は asimdhp と asimdrdm のあいだ (ビット 11)
            s.push_str("cpuid ");
        }
        if has(c) {
            s.push_str(c.0);
            s.push(' ');
        }
    }
    s.pop();
    s
}

/// /proc/cpuinfo の i 番めの CPU (Linux の arm64 と同じ行)
pub fn cpuinfo(i: usize) -> String {
    let midr: u64;
    unsafe { core::arch::asm!("mrs {}, midr_el1", out(reg) midr) };
    alloc::format!(
        "processor\t: {}\nBogoMIPS\t: {}.00\nFeatures\t: {}\nCPU implementer\t: {:#04x}\nCPU architecture: 8\nCPU variant\t: {:#x}\nCPU part\t: {:#05x}\nCPU revision\t: {}\n\n",
        i,
        crate::timer::freq() * 2 / 1_000_000,
        features(),
        (midr >> 24) & 0xff,
        (midr >> 20) & 0xf,
        (midr >> 4) & 0xfff,
        midr & 0xf
    )
}
