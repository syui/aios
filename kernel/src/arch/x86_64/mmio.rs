// 機器のレジスタ (MMIO) の読み書き。いつも mov 1 回で (ハイパーバイザーが真似できる形に。aarch64 の mmio.rs と同じわけ)
#![allow(dead_code)]
use core::arch::asm;

#[inline(always)]
pub fn r8(a: usize) -> u8 {
    let v: u8;
    unsafe { asm!("mov {}, [{}]", out(reg_byte) v, in(reg) a, options(nostack, preserves_flags)) };
    v
}

#[inline(always)]
pub fn r16(a: usize) -> u16 {
    let v: u16;
    unsafe { asm!("mov {:x}, [{}]", out(reg) v, in(reg) a, options(nostack, preserves_flags)) };
    v
}

#[inline(always)]
// [lockless]
pub fn r32(a: usize) -> u32 {
    let v: u32;
    unsafe { asm!("mov {:e}, [{}]", out(reg) v, in(reg) a, options(nostack, preserves_flags)) };
    v
}

#[inline(always)]
pub fn r64(a: usize) -> u64 {
    let v: u64;
    unsafe { asm!("mov {}, [{}]", out(reg) v, in(reg) a, options(nostack, preserves_flags)) };
    v
}

#[inline(always)]
pub fn w8(a: usize, v: u8) {
    unsafe { asm!("mov [{}], {}", in(reg) a, in(reg_byte) v, options(nostack, preserves_flags)) };
}

#[inline(always)]
pub fn w16(a: usize, v: u16) {
    unsafe { asm!("mov [{}], {:x}", in(reg) a, in(reg) v, options(nostack, preserves_flags)) };
}

#[inline(always)]
// [lockless]
pub fn w32(a: usize, v: u32) {
    unsafe { asm!("mov [{}], {:e}", in(reg) a, in(reg) v, options(nostack, preserves_flags)) };
}

#[inline(always)]
pub fn w64(a: usize, v: u64) {
    unsafe { asm!("mov [{}], {}", in(reg) a, in(reg) v, options(nostack, preserves_flags)) };
}
