// プロセスの切りかえ: callee-saved のレジスタと、ユーザーの x87 / SSE / AVX のレジスタ。新しいプロセスの入口 (forkret)
use super::cpu::XCR0;
use core::arch::asm;
use core::sync::atomic::Ordering;

/// swtch で保存するもの
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Context {
    /// rbx、rbp、r12〜r15
    regs: [u64; 6],
    rsp: u64,
    rip: u64,
}

impl Context {
    pub const ZERO: Self = Self { regs: [0; 6], rsp: 0, rip: 0 };

    /// swtch で行く先とスタック
    pub fn start(&mut self, entry: usize, sp: usize) {
        self.rip = entry as u64;
        self.rsp = sp as u64;
    }

    /// 行く先だけ (kthread: スタックは alloc_proc のまま)。関数の入口では、呼ばれたときと同じく 16 の倍数から 8 ずれている
    pub fn set_entry(&mut self, entry: usize) {
        self.rip = entry as u64;
        self.rsp = (self.rsp & !15) - 8;
    }
}

/// XSAVE の置き場 (ふつうの並び): x87 と SSE の 512、頭の 64、AVX の 256
pub const XSAVE_SIZE: usize = 512 + 64 + 256;

/// ユーザーの FP のレジスタ (XSAVE か FXSAVE の形)
#[repr(C, align(64))]
#[derive(Clone, Copy)]
pub struct FpState {
    pub b: [u8; XSAVE_SIZE],
}

impl FpState {
    /// はじめの形: FCW 0x37f、MXCSR 0x1f80 (ほかは 0。XSTATE_BV が 0 なら CPU がはじめの形にする)
    pub const ZERO: Self = {
        let mut b = [0; XSAVE_SIZE];
        b[0] = 0x7f;
        b[1] = 0x03;
        b[24] = 0x80;
        b[25] = 0x1f;
        Self { b }
    };

    /// ユーザーが書いたものを、XRSTOR が落ちない形に: MXCSR の決まっていないビット、入っているものの印、頭の空き。
    /// xsave でなければ (FXSAVE の形だけ) x87 と SSE だけ
    pub fn sanitize(&mut self, xsave: bool) {
        let m = u32::from_le_bytes(self.b[24..28].try_into().unwrap()) & 0xffff;
        self.b[24..28].copy_from_slice(&m.to_le_bytes());
        let bv = if xsave { self.b[512] & XCR0.load(Ordering::Relaxed) as u8 } else { 3 };
        self.b[512..576].fill(0);
        self.b[512] = bv;
    }
}

core::arch::global_asm!(
    r#"
// 戻り先の予測 (RSB) の 32 をみな埋める: 前に走っていたもの (ほかのプロセス) の call がのこっていて、ret の予測に使われない
// ように (Linux の FILL_RETURN_BUFFER)。rax を使う
.macro FILL_RSB
    mov     eax, 16
773:call    774f
    int3
774:call    775f
    int3
775:add     rsp, 16
    dec     eax
    jnz     773b
    lfence
.endm

.section .text
// swtch(old: *mut Context, new: *const Context)
.global swtch
swtch:
    mov     [rdi], rbx
    mov     [rdi + 8], rbp
    mov     [rdi + 16], r12
    mov     [rdi + 24], r13
    mov     [rdi + 32], r14
    mov     [rdi + 40], r15
    pop     rax
    mov     [rdi + 48], rsp
    mov     [rdi + 56], rax
    mov     rsp, [rsi + 48]
    FILL_RSB
    mov     rbx, [rsi]
    mov     rbp, [rsi + 8]
    mov     r12, [rsi + 16]
    mov     r13, [rsi + 24]
    mov     r14, [rsi + 32]
    mov     r15, [rsi + 40]
    mov     r11, [rsi + 56]
    jmp     __x86_indirect_thunk_r11

// fill_rsb(): IBPB で RSB の消えない CPU で、IBPB のあとに (cpuvuln.rs)
.global fill_rsb
fill_rsb:
    FILL_RSB
    jmp     __x86_return_thunk

// 新しいプロセスは swtch からここへ来て (rsp は TrapFrame)、大きなロックを放し、TrapFrame を戻してユーザーへ
.global forkret
forkret:
    xor     ebp, ebp
    call    forkret_unlock
    jmp     trap_ret
"#
);

unsafe extern "C" {
    pub fn swtch(old: *mut Context, new: *const Context);
    pub fn forkret();
    pub safe fn fill_rsb();
}

/// この CPU の FP のレジスタを st へ
pub unsafe fn fp_save(st: *mut FpState) {
    unsafe {
        match XCR0.load(Ordering::Relaxed) {
            0 => asm!("fxsave64 [{}]", in(reg) st, options(nostack, preserves_flags)),
            m => asm!("xsave64 [{}]", in(reg) st, in("eax") m, in("edx") 0, options(nostack, preserves_flags)),
        }
    }
}

pub unsafe fn fp_load(st: *const FpState) {
    unsafe {
        match XCR0.load(Ordering::Relaxed) {
            0 => asm!("fxrstor64 [{}]", in(reg) st, options(nostack, preserves_flags)),
            m => asm!("xrstor64 [{}]", in(reg) st, in("eax") m, in("edx") 0, options(nostack, preserves_flags)),
        }
    }
}
