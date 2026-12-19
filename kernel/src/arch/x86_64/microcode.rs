// CPU のマイクロコードをあたらしくする (Linux の arch/x86/kernel/cpu/microcode/ の amd.c (Zen から) と intel.c)。
//   1. EFI スタブが、ブートローダーのくれる initrd (efi.rs の read_initrd: aiboot や systemd-boot の entry の initrd) の中の
//      kernel/x86/microcode/ の AuthenticAMD.bin か GenuineIntel.bin (Linux と同じ場所。Arch の amd-ucode.img と intel-ucode.img
//      がそのまま使える) から、この CPU のものを選んで残しておく (from_initrd と keep)。initrd のほかのものは読まない
//   2. どの CPU も、ぜい弱性を調べる前に書きこむ (load)。電源を切ると消えるので、起動のたびに
// ファームウェア (BIOS) のものより古いものは書かない。中身は CPU が署名をたしかめる。ハイパーバイザーの上では何もしない
use super::cpu::{cpuid, rdmsr};
use super::cpuvuln::{guest, wrmsr_safe};
use crate::cell::Early;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

const MSR_PLATFORM_ID: u32 = 0x17;
const MSR_UCODE_WRITE: u32 = 0x79;
const MSR_PATCH_LEVEL: u32 = 0x8b;
const MSR_PATCH_LOADER: u32 = 0xc001_0020;
const AMD: &[u8] = b"kernel/x86/microcode/AuthenticAMD.bin";
const INTEL: &[u8] = b"kernel/x86/microcode/GenuineIntel.bin";
/// Intel のものの頭
const HEADER: usize = 48;

/// この CPU のもの (物理の番地、長さ)。EFI スタブが写す前の自分に書くので、bss (primary で消す) でなく .data に
#[unsafe(link_section = ".data")]
static PATCH: Early<(usize, usize)> = Early::new((0, 0));
/// 起動したときの版 (dmesg に)
static OLD: AtomicU32 = AtomicU32::new(0);

fn le(b: &[u8], at: usize) -> Option<u32> {
    let b = b.get(at..at.checked_add(4)?)?;
    Some(b.iter().rev().fold(0, |v, &x| v << 8 | x as u32))
}

fn is_intel() -> bool {
    cpuid(0, 0)[1] == u32::from_le_bytes(*b"Genu")
}

/// PATCH の版 (どちらの会社のものも 4 バイトめから。なければ 0)
fn id() -> u32 {
    match PATCH.val() {
        (0, _) => 0,
        (pa, _) => unsafe { core::ptr::read((crate::memlayout::p2v(pa) + 4) as *const u32) },
    }
}

/// AMD の版の番号から、その当たる CPU の CPUID 1 の EAX (Linux の ucode_rev_to_cpuid。Zen から)
fn signature(id: u32) -> u32 {
    (id >> 24) << 20 | (id >> 20 & 0xf) << 16 | 0xf << 8 | (id >> 12 & 0xf) << 4 | id >> 8 & 0xf
}

/// cpio (newc) のならびの中のファイル (Linux の find_cpio_data)
fn find<'a>(mut b: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    loop {
        // つないだ cpio のあいだの 0
        while le(b, 0)? == 0 {
            b = b.get(4..)?;
        }
        if b.get(..5)? != b"07070" {
            return None;
        }
        let field = |i: usize| b.get(6 + i * 8..14 + i * 8)?.iter().try_fold(0usize, |n, &c| Some(n << 4 | (c as char).to_digit(16)? as usize));
        let (size, len) = (field(6)?, field(11)?);
        let data = (110usize + len).next_multiple_of(4);
        if b.get(110..(110 + len).checked_sub(1)?)? == name {
            return b.get(data..data + size);
        }
        b = b.get((data + size).next_multiple_of(4)..)?;
    }
}

/// initrd の中の、この CPU のもの。EFI スタブの中で走る (リンクした場所でないところ: パニックも表示もしない)
pub fn from_initrd(initrd: &[u8]) -> Option<&[u8]> {
    let me = cpuid(1, 0)[0];
    if is_intel() {
        // 基板の種類 (Linux の intel_get_platform_id)
        let pf = 1 << if guest() { 0 } else { rdmsr(MSR_PLATFORM_ID) >> 50 & 7 };
        return scan_intel(find(initrd, INTEL)?, me, pf);
    }
    let zen = cpuid(0, 0)[1] == u32::from_le_bytes(*b"Auth") && (me >> 20 & 0xff) + (me >> 8 & 0xf) >= 0x17;
    if zen { scan_amd(find(initrd, AMD)?, me) } else { None }
}

/// スタブが残したところ (物理)
pub fn keep(pa: usize, len: usize) {
    PATCH.set((pa, len));
}

/// AMD の入れもの (いくつもつないである): "DMA\0"、CPU の表 (Zen からは見ない)、版ごとのもの (種類 1、長さ、中身)
fn scan_amd(mut b: &[u8], me: u32) -> Option<&[u8]> {
    let (mut best, mut id) = (None, 0);
    loop {
        match (le(b, 0), le(b, 4)) {
            (Some(0x0041_4d44), Some(0)) => b = b.get(12usize.checked_add(le(b, 8)? as usize)?..)?,
            (Some(1), Some(n)) => {
                let p = b.get(8..8usize.checked_add(n as usize)?)?;
                let rev = le(p, 4)?;
                // nb_dev_id と sb_dev_id (12 と 16) のあるものは、チップセットごとのもの (Linux も使わない)
                if signature(rev) == me && le(p, 12)? == 0 && le(p, 16)? == 0 && rev > id {
                    (best, id) = (Some(p), rev);
                }
                b = b.get(8 + n as usize..)?;
            }
            _ => return best,
        }
    }
}

/// Intel のもののならび (Linux の scan_microcode)。1 つは、頭 (形 1、版、日づけ、CPU、合計、読みこみかた 1、基板の印、中身の長さ、
/// 全体の長さ、空き 3 つ)、中身、ほかに当たる CPU の表。こわれたものがまじっていれば、どれも使わない
fn scan_intel(mut b: &[u8], me: u32, pf: u32) -> Option<&[u8]> {
    let (mut best, mut id, now) = (None, 0, revision());
    while !b.is_empty() {
        let (data, total) = match le(b, 28)? as usize {
            0 => (2000, 2048),
            n => (n, le(b, 32)? as usize),
        };
        let p = b.get(..total)?;
        let table = p.get(HEADER.checked_add(data)?..)?;
        let sum = |b: &[u8]| b.chunks_exact(4).fold(0u32, |s, w| s.wrapping_add(le(w, 0).unwrap_or(0)));
        if total == 0 || total % 4 != 0 || data % 4 != 0 || le(p, 0)? != 1 || le(p, 20)? != 1 || sum(p.get(..HEADER + data)?) != 0 || sum(table) != 0 {
            return None;
        }
        if !table.is_empty() && table.len() != 20usize.checked_add((le(table, 0)? as usize).checked_mul(12)?)? {
            return None;
        }
        // CPU と、基板の印 (0 ならどれでも)
        let hit = |b: &[u8], cpu: usize, flags: usize| le(b, cpu) == Some(me) && le(b, flags).is_some_and(|f| f == 0 || f & pf != 0);
        let mine = hit(p, 12, 24) || table.get(20..).is_some_and(|t| t.chunks_exact(12).any(|e| hit(e, 0, 4)));
        let rev = le(p, 4)?;
        // GNR98: Granite Rapids は、0x1000405 をとびこすとマシンチェックになることがある (Linux の revision_is_safe)
        let jump = me == 0xa06d1 && pf & 0x95 != 0 && now < 0x0100_0405 && rev > 0x0100_0405;
        if mine && !jump && rev > id {
            (best, id) = (Some(p), rev);
        }
        b = b.get(total..)?;
    }
    best
}

/// initrd にあった、この CPU のものの版 (なければ 0)
pub fn newest() -> u32 {
    id()
}

/// いまの版。Intel は、0 を書いて CPUID 1 をすると、上の 32 ビットに
pub fn revision() -> u32 {
    if !is_intel() {
        return rdmsr(MSR_PATCH_LEVEL) as u32;
    }
    if !guest() {
        super::cpu::wrmsr(MSR_PATCH_LEVEL, 0);
        cpuid(1, 0);
    }
    (rdmsr(MSR_PATCH_LEVEL) >> 32) as u32
}

/// 書きこむ (CPU ごと。はじめの CPU が first)
pub fn load(first: bool) {
    let (new, (pa, len)) = (id(), PATCH.val());
    if new == 0 || guest() {
        return;
    }
    let (old, at) = (revision(), crate::memlayout::p2v(pa) as u64);
    if is_intel() {
        // となりのスレッドがもう新しくしたコアなら、しない
        if old < new {
            wrmsr_safe(MSR_UCODE_WRITE, at + HEADER as u64);
        }
    } else if old <= new {
        // 同じ版も書く: となりのスレッドがもう新しくしたコアでも、スレッドごとのところがある (Linux も)
        wrmsr_safe(MSR_PATCH_LOADER, at);
        // Zen 1 と 2 は、書きこみのときの写しが TLB にのこる
        if cpuid(1, 0)[0] >> 20 & 0xff == 8 {
            for va in [at, at + len as u64 - 1] {
                unsafe { core::arch::asm!("invlpg [{}]", in(reg) va, options(nostack)) };
            }
        }
    }
    if first {
        OLD.store(old, Relaxed);
    }
}

/// どうなったか (はじめの CPU が、書きこんだあとに)
pub fn report() {
    let (old, now, new) = (OLD.load(Relaxed), revision(), id());
    match new {
        0 => crate::println!("microcode: revision {:#x}", now),
        _ if old == 0 => crate::println!("microcode: revision {:#x}, {:#x} is in the initrd (a virtual machine: not loaded)", now, new),
        _ if now == new && old != new => crate::println!("microcode: updated from {:#x} to {:#x}", old, now),
        _ if now < new => crate::println!("microcode: revision {:#x}, the CPU did not take {:#x}", now, new),
        _ => crate::println!("microcode: revision {:#x} ({:#x} in the initrd)", now, new),
    }
}
