// UEFI とのやりとりのアセンブリ: PE の入口、カーネルへ跳ぶところ (efi.rs)、ランタイムサービスを呼ぶところ (efirt.rs)

core::arch::global_asm!(
    r#"
.section .text
.global efi_entry
efi_entry:
    // x0 = ImageHandle, x1 = SystemTable
    stp     x29, x30, [sp, #-16]!
    mov     x29, sp
    // adr は ±1 MiB までなので、カーネルが大きくなっても届く adrp + add で
    adrp    x2, _start
    add     x2, x2, :lo12:_start
    bl      efi_main
    ldp     x29, x30, [sp], #16
    ret

// efi_enter(dest, src, size, dtb, dtb_size): 写して、掃き出して、MMU を切って跳ぶ
.global efi_enter
efi_enter:
    msr     daifset, #0xf
    mov     x19, x0
    mov     x20, x3
    mov     x21, x4
    // 写す (重ならないことは AllocatePages で確かめてある)
    mov     x5, x0
    mov     x6, x1
    mov     x7, x2
1:  cbz     x7, 2f
    ldr     x8, [x6], #8
    str     x8, [x5], #8
    sub     x7, x7, #8
    b       1b
    // 写したところと DTB を PoC まで掃き出す (MMU を切った後もそのまま読めるように)
2:  mov     x5, x19
    add     x6, x19, x2
3:  dc      cvac, x5
    add     x5, x5, #64
    cmp     x5, x6
    b.lo    3b
    mov     x5, x20
    add     x6, x20, x21
4:  cmp     x5, x6
    b.hs    5f
    dc      cvac, x5
    add     x5, x5, #64
    b       4b
5:  dsb     sy
    ic      iallu
    dsb     sy
    isb
    // いまの EL の MMU と キャッシュを切る
    mrs     x5, CurrentEL
    lsr     x5, x5, #2
    cmp     x5, #2
    b.ne    6f
    mrs     x5, sctlr_el2
    bic     x5, x5, #1
    bic     x5, x5, #(1 << 2)
    bic     x5, x5, #(1 << 12)
    msr     sctlr_el2, x5
    b       7f
6:  mrs     x5, sctlr_el1
    bic     x5, x5, #1
    bic     x5, x5, #(1 << 2)
    bic     x5, x5, #(1 << 12)
    msr     sctlr_el1, x5
7:  isb
    ic      iallu
    dsb     sy
    isb
    mov     x0, x20
    // primary は先頭から 0x1000 (ヘッダーの後ろ)
    add     x5, x19, #0x1000
    br      x5
"#
);

core::arch::global_asm!(
    r#"
.section .text
// efi_rt_call(f, a0, a1, a2, a3, a4): f(a0..a4) を呼ぶ。x18 はファームウェアが変えても戻す
.global efi_rt_call
efi_rt_call:
    stp     x29, x30, [sp, #-32]!
    mov     x29, sp
    str     x18, [sp, #16]
    mov     x9, x0
    mov     x0, x1
    mov     x1, x2
    mov     x2, x3
    mov     x3, x4
    mov     x4, x5
    blr     x9
    ldr     x18, [sp, #16]
    ldp     x29, x30, [sp], #32
    ret
"#
);

/// ブートローダーの initrd は読まない
pub const INITRD: bool = false;
pub fn initrd(_: &[u8]) -> Option<&[u8]> {
    None
}
pub fn kept(_pa: usize, _len: usize) {}

/// カーネルを置くところ: RAM の先頭 + 0x80000 (RAM の先頭は、いちばん低い RAM の 1 GiB の頭)
pub fn place(_base: usize, ram: usize, _size: usize, _n: usize, _desc: impl Fn(usize) -> (u32, u64, u64)) -> Option<usize> {
    Some((ram & !0x3fff_ffff) + 0x80000)
}

unsafe extern "C" {
    pub fn efi_enter(dest: usize, src: usize, size: usize, dtb: usize, dtb_size: usize) -> !;
    pub fn efi_rt_call(f: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> usize;
}
