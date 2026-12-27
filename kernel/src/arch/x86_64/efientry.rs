// UEFI とのやりとりのアセンブリ: PE の入口、カーネルへ跳ぶところ (efi.rs)、ランタイムサービスを呼ぶところ (efirt.rs)。
// 番地の表 (GOT: ほかのクレートの memset などはここを通して呼ぶ) はリンクした番地なので、入口で読み込まれたところにずらし、写す前に
// もどす。UEFI は Microsoft の呼び方 (rcx、rdx、r8、r9、スタック。rdi と rsi は呼ばれたほうが残す)

core::arch::global_asm!(
    r#"
.section .text
// GOT のどの項目にも rax を足す (rcx と rdx を使う)
got_add:
    lea     rcx, [rip + _got_start]
    lea     rdx, [rip + _got_end]
1:  cmp     rcx, rdx
    jae     2f
    add     [rcx], rax
    add     rcx, 8
    jmp     1b
2:  jmp     __x86_return_thunk

.global efi_entry
efi_entry:
    // rcx = ImageHandle, rdx = SystemTable
    push    rbp
    mov     rbp, rsp
    push    rdi
    push    rsi
    and     rsp, -16
    mov     rdi, rcx
    mov     rsi, rdx
    lea     r8, [rip + _start]
    movabs  rax, offset _start
    neg     rax
    add     rax, r8
    call    got_add
    mov     rdx, r8
    call    efi_main
    lea     rsp, [rbp - 16]
    pop     rsi
    pop     rdi
    pop     rbp
    jmp     __x86_return_thunk

// efi_enter(dest, src, size, dtb, dtb_size): 写して、boot.rs の primary64 へ (DTB は使わない)。走るのは写すもとのまま
.global efi_enter
efi_enter:
    cli
    cld
    mov     r12, rdi
    mov     r13, rdx
    lea     rcx, [rip + _start]
    movabs  rax, offset _start
    sub     rax, rcx
    call    got_add
    mov     rdx, r13
    cmp     rdi, rsi
    je      1f
    mov     rcx, rdx
    shr     rcx, 3
    rep     movsq
1:  xor     edi, edi
    mov     rsi, r12
    jmp     primary64

// rt_call(f, a0, a1, a2, a3, a4): f(a0..a4) を、RT_STACK の上で呼ぶ (ファームウェアも ret で戻る。呼ぶあいだは IBRS: cpuvuln.rs)
rt_call:
    push    rbp
    push    rbx
    push    r12
    push    r13
    push    r14
    push    r15
    mov     [rip + {rt_sp}], rsp
    lea     rsp, [rip + {rt_stack}]
    add     rsp, {rt_size} - 48
    mov     rax, rdi
    mov     [rsp + 32], r9
    mov     r9, r8
    mov     r8, rcx
    mov     rcx, rsi
    mov     r11, rax
    call    __x86_indirect_thunk_r11
1:  cld
    mov     rsp, [rip + {rt_sp}]
    pop     r15
    pop     r14
    pop     r13
    pop     r12
    pop     rbx
    pop     rbp
    jmp     __x86_return_thunk
// ファームウェアの中の例外からもどるところ (efirt::fault): EFI_ABORTED を答えに
.global rt_fault
rt_fault:
    movabs  rax, 0x8000000000000015
    jmp     1b
"#,
    rt_sp = sym RT_SP,
    rt_stack = sym RT_STACK,
    rt_size = const RT_STACK_SIZE,
);

/// ファームウェアを呼ぶあいだのスタック (UEFI は 8 KiB より多く要ると言う。落ちたときに NMI の小さなスタックから呼んでも足りるように)
const RT_STACK_SIZE: usize = 16 * 1024;
#[repr(C, align(16))]
struct RtStack([u8; RT_STACK_SIZE]);
static RT_STACK: crate::cell::Raw<RtStack> = crate::cell::Raw::new(RtStack([0; RT_STACK_SIZE]));
/// 呼ぶ前のスタック
static RT_SP: crate::cell::Raw<usize> = crate::cell::Raw::new(0);

pub fn rt_fault_pc() -> usize {
    rt_fault as *const () as usize
}

/// place は、読み込まれた Image にかからないところか、そのままのところを選ぶ
pub const ASIDE: bool = false;
pub unsafe fn enter_aside(_dest: usize, _aside: usize, _base: usize, _size: usize, _dtb: usize, _dtb_size: usize) -> ! {
    unreachable!()
}

/// ブートローダーの initrd を読むか: CPU のマイクロコードに (microcode.rs)。残すところを返し、残した物理の番地を kept で聞く
pub const INITRD: bool = true;
pub use super::microcode::{from_initrd as initrd, keep as kept};

/// カーネルを置くところ: 4 GiB より下の空き (EfiConventionalMemory) の、2 MiB にそろえたいちばん低いところ。下の 1 MiB は
/// よける。読み込まれたところは 4 KiB にしかそろっていないので、いつも写す
pub fn place(_base: usize, _ram: usize, size: usize, n: usize, desc: impl Fn(usize) -> (u32, u64, u64)) -> Option<usize> {
    const MIB2: u64 = 2 << 20;
    let mut best: Option<u64> = None;
    for i in 0..n {
        let (ty, a, b) = desc(i);
        let at = (a.max(MIB2) + MIB2 - 1) & !(MIB2 - 1);
        if ty == 7 && at + size as u64 <= b.min(1 << 32) && best.is_none_or(|x| at < x) {
            best = Some(at);
        }
    }
    best.map(|a| a as usize)
}

unsafe extern "C" {
    pub fn efi_enter(dest: usize, src: usize, size: usize, dtb: usize, dtb_size: usize) -> !;
    fn rt_call(f: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> usize;
    fn rt_fault();
}

/// ランタイムサービス f を呼ぶ (efirt.rs)
pub unsafe fn efi_rt_call(f: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    super::cpuvuln::firmware(true);
    let r = unsafe { rt_call(f, a0, a1, a2, a3, a4) };
    super::cpuvuln::firmware(false);
    r
}
