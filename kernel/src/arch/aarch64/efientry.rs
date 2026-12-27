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
5:  bl      efi_mmu_off
efi_jump:
    ic      iallu
    dsb     sy
    isb
    mov     x0, x20
    // primary は先頭から 0x1000 (ヘッダーの後ろ)
    add     x5, x19, #0x1000
    br      x5

// efi_enter_aside(dest, src, size, dtb, dtb_size): 読み込まれた Image そのものが dest にかかっているとき。src は外に取った
// その写しで、走っているのもその中。新しい EDK2 は Image のコードのページを書けなくしているので、MMU を切ってから写す
.global efi_enter_aside
efi_enter_aside:
    msr     daifset, #0xf
    mov     x19, x0
    mov     x20, x3
    mov     x21, x4
    mov     x22, x1
    mov     x23, x2
    // 写すもと、写す先 (残っている古い中身を、あとから上に書かせない)、DTB を PoC まで掃き出して、キャッシュから捨てる
    mov     x5, x22
    add     x6, x22, x23
    bl      efi_clean
    mov     x5, x19
    add     x6, x19, x23
    bl      efi_clean
    mov     x5, x20
    add     x6, x20, x21
    bl      efi_clean
    bl      efi_mmu_off
    mov     x5, x19
    mov     x6, x22
    add     x7, x19, x23
1:  ldp     x8, x9, [x6], #16
    stp     x8, x9, [x5], #16
    cmp     x5, x7
    b.lo    1b
    dsb     sy
    // 掃き出してから切るまでのあいだに先読みで入ったかもしれない古い中身を捨てる
    mov     x5, x19
2:  dc      ivac, x5
    add     x5, x5, #64
    cmp     x5, x7
    b.lo    2b
    dsb     sy
    b       efi_jump

// [x5, x6) を PoC まで掃き出して捨てる
efi_clean:
    cmp     x5, x6
    b.hs    1f
    dc      civac, x5
    add     x5, x5, #64
    b       efi_clean
1:  ret

// いまの EL の MMU と キャッシュを切る (x5 をこわす)
efi_mmu_off:
    dsb     sy
    ic      iallu
    dsb     sy
    isb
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
    ret
"#
);

core::arch::global_asm!(
    r#"
.section .text
// efi_rt_call(f, a0, a1, a2, a3, a4): f(a0..a4) を、RT_STACK の上で呼ぶ。x18 はファームウェアが変えても戻す
.global efi_rt_call
efi_rt_call:
    stp     x29, x30, [sp, #-112]!
    stp     x19, x20, [sp, #16]
    stp     x21, x22, [sp, #32]
    stp     x23, x24, [sp, #48]
    stp     x25, x26, [sp, #64]
    stp     x27, x28, [sp, #80]
    str     x18, [sp, #96]
    mov     x9, sp
    adrp    x10, {rt_sp}
    str     x9, [x10, :lo12:{rt_sp}]
    adrp    x10, {rt_stack}
    add     x10, x10, :lo12:{rt_stack}
    add     sp, x10, #{rt_size}
    mov     x29, xzr
    mov     x9, x0
    mov     x0, x1
    mov     x1, x2
    mov     x2, x3
    mov     x3, x4
    mov     x4, x5
    blr     x9
1:  adrp    x10, {rt_sp}
    ldr     x9, [x10, :lo12:{rt_sp}]
    mov     sp, x9
    ldr     x18, [sp, #96]
    ldp     x27, x28, [sp, #80]
    ldp     x25, x26, [sp, #64]
    ldp     x23, x24, [sp, #48]
    ldp     x21, x22, [sp, #32]
    ldp     x19, x20, [sp, #16]
    ldp     x29, x30, [sp], #112
    ret
// ファームウェアの中の例外からもどるところ (efirt::fault): EFI_ABORTED を答えに
.global rt_fault
rt_fault:
    mov     x0, #0x15
    movk    x0, #0x8000, lsl #48
    b       1b
"#,
    rt_sp = sym RT_SP,
    rt_stack = sym RT_STACK,
    rt_size = const RT_STACK_SIZE,
);

/// ファームウェアを呼ぶあいだのスタック (UEFI は 8 KiB より多く要ると言う)。例外の入口が見る 14 ビットめ (trap.rs の VENTRY_EL1) が
/// 0 になる、32 KiB の境目から
const RT_STACK_SIZE: usize = 16 * 1024;
#[repr(C, align(32768))]
struct RtStack([u8; RT_STACK_SIZE]);
static RT_STACK: crate::cell::Raw<RtStack> = crate::cell::Raw::new(RtStack([0; RT_STACK_SIZE]));
/// 呼ぶ前のスタック
static RT_SP: crate::cell::Raw<usize> = crate::cell::Raw::new(0);

pub fn rt_fault_pc() -> usize {
    rt_fault as *const () as usize
}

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

/// 読み込まれた Image (base) が dest にかかっていても、外に取った aside に写して、そこから入れる
pub const ASIDE: bool = true;
/// base の Image をまるごと aside へ写し、その写しの中のコード (番地によらない) で dest に置いて入る
pub unsafe fn enter_aside(dest: usize, aside: usize, base: usize, size: usize, dtb: usize, dtb_size: usize) -> ! {
    unsafe {
        core::ptr::copy_nonoverlapping(base as *const u8, aside as *mut u8, size);
        super::paging::sync_icache(aside, size);
        let enter: unsafe extern "C" fn(usize, usize, usize, usize, usize) -> ! =
            core::mem::transmute(efi_enter_aside as *const () as usize - base + aside);
        enter(dest, aside, size, dtb, dtb_size)
    }
}

unsafe extern "C" {
    pub fn efi_enter(dest: usize, src: usize, size: usize, dtb: usize, dtb_size: usize) -> !;
    fn efi_enter_aside(dest: usize, src: usize, size: usize, dtb: usize, dtb_size: usize) -> !;
    pub fn efi_rt_call(f: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> usize;
    fn rt_fault();
}
