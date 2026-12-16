// CPU のマイクロコードをあたらしくする (AMD の Zen から。Linux の arch/x86/kernel/cpu/microcode/amd.c)。
//   1. EFI スタブが、ブートローダーのくれる initrd (efi.rs の initrd: aiboot や systemd-boot の entry の initrd) の中の
//      kernel/x86/microcode/AuthenticAMD.bin (Linux と同じ場所。Arch の amd-ucode.img がそのまま使える) から、この CPU のものを
//      選んで写しておく (from_initrd)。initrd のほかのものは読まない
//   2. どの CPU も、ぜい弱性を調べる前に書きこむ (load)。電源を切ると消えるので、起動のたびに
// ファームウェア (BIOS) のものより古いものは書かない。中身は CPU が署名をたしかめる。ハイパーバイザーの上では何もしない
use super::cpu::{cpuid, rdmsr};
use crate::cell::Early;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

const MSR_PATCH_LEVEL: u32 = 0x8b;
const MSR_PATCH_LOADER: u32 = 0xc001_0020;
const FILE: &[u8] = b"kernel/x86/microcode/AuthenticAMD.bin";
/// いちばん大きいもの (family 0x1a) が入る大きさ
const MAX: usize = 16 << 10;

#[repr(align(16))]
struct Patch([u8; MAX]);

// EFI スタブが写す前の自分に書くので、bss (primary で消す) でなく .data に
#[unsafe(link_section = ".data")]
static PATCH: Early<Patch> = Early::new(Patch([0; MAX]));
/// 起動したときの版 (dmesg に)
static OLD: AtomicU32 = AtomicU32::new(0);

fn le(b: &[u8], at: usize) -> Option<u32> {
    let b = b.get(at..at.checked_add(4)?)?;
    Some(b.iter().rev().fold(0, |v, &x| v << 8 | x as u32))
}

/// PATCH の版 (patch_id。なければ 0)
fn id() -> u32 {
    le(&PATCH.get().0, 4).unwrap_or(0)
}

/// 版の番号から、その当たる CPU の CPUID 1 の EAX (Linux の ucode_rev_to_cpuid。Zen から)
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

/// initrd の中から、この CPU のものを PATCH に。EFI スタブの中で走る (リンクした場所でないところ: パニックも表示もしない)
pub fn from_initrd(initrd: &[u8]) {
    let me = cpuid(1, 0)[0];
    if cpuid(0, 0)[1] == u32::from_le_bytes(*b"Auth") && (me >> 20 & 0xff) + (me >> 8 & 0xf) >= 0x17 && let Some(file) = find(initrd, FILE) {
        scan(file, me);
    }
}

/// 入れもの (いくつもつないである): "DMA\0"、CPU の表 (Zen からは見ない)、版ごとのもの (種類 1、長さ、中身)
fn scan(mut b: &[u8], me: u32) -> Option<()> {
    loop {
        match (le(b, 0)?, le(b, 4)?) {
            (0x0041_4d44, 0) => b = b.get(12usize.checked_add(le(b, 8)? as usize)?..)?,
            (1, n) => {
                let p = b.get(8..8usize.checked_add(n as usize)?)?;
                let rev = le(p, 4)?;
                // nb_dev_id と sb_dev_id (12 と 16) のあるものは、チップセットごとのもの (Linux も使わない)
                if signature(rev) == me && le(p, 12)? == 0 && le(p, 16)? == 0 && rev > id() && let Some(to) = PATCH.get_mut().0.get_mut(..p.len()) {
                    to.copy_from_slice(p);
                }
                b = b.get(8 + n as usize..)?;
            }
            _ => return None,
        }
    }
}

/// いまの版 (Intel は上の 32 ビット)
pub fn revision() -> u32 {
    let intel = cpuid(0, 0)[1] == u32::from_le_bytes(*b"Genu");
    (rdmsr(MSR_PATCH_LEVEL) >> if intel { 32 } else { 0 }) as u32
}

/// 書きこむ (CPU ごと。はじめの CPU が first)
pub fn load(first: bool) {
    let new = id();
    if new == 0 || super::cpuvuln::guest() {
        return;
    }
    let old = revision();
    // 同じ版も書く: となりのスレッドがもう新しくしたコアでも、スレッドごとのところがある (Linux も)
    if old <= new {
        let at = &raw const PATCH.get().0 as u64;
        super::cpuvuln::wrmsr_safe(MSR_PATCH_LOADER, at);
        // Zen 1 と 2 は、書きこみのときの写しが TLB にのこる
        if cpuid(1, 0)[0] >> 20 & 0xff == 8 {
            for va in [at, at + MAX as u64 - 1] {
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
