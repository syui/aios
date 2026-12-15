// プロセスの切りかえ: callee-saved のレジスタと、ユーザーの FP/SIMD のレジスタ。新しいプロセスの入口 (forkret)

/// swtch で保存する callee-saved レジスタ
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Context {
    x19_x30: [u64; 12],
    sp: u64,
}

impl Context {
    pub const ZERO: Self = Self { x19_x30: [0; 12], sp: 0 };

    /// swtch で戻る先 (x30) とスタック
    pub fn start(&mut self, entry: usize, sp: usize) {
        self.x19_x30[11] = entry as u64;
        self.sp = sp as u64;
    }

    /// 戻る先だけ (kthread: スタックは alloc_proc のまま)
    pub fn set_entry(&mut self, entry: usize) {
        self.x19_x30[11] = entry as u64;
    }
}

/// EL0 の FP/SIMD レジスタ (q0-q31, fpcr, fpsr)
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct FpState {
    pub q: [u128; 32],
    pub fpcr: u64,
    pub fpsr: u64,
}

impl FpState {
    pub const ZERO: Self = Self { q: [0; 32], fpcr: 0, fpsr: 0 };
}

core::arch::global_asm!(
    r#"
.section .text
// swtch(old: *mut Context, new: *const Context)
.global swtch
swtch:
    stp     x19, x20, [x0, #0]
    stp     x21, x22, [x0, #16]
    stp     x23, x24, [x0, #32]
    stp     x25, x26, [x0, #48]
    stp     x27, x28, [x0, #64]
    stp     x29, x30, [x0, #80]
    mov     x9, sp
    str     x9, [x0, #96]
    ldp     x19, x20, [x1, #0]
    ldp     x21, x22, [x1, #16]
    ldp     x23, x24, [x1, #32]
    ldp     x25, x26, [x1, #48]
    ldp     x27, x28, [x1, #64]
    ldp     x29, x30, [x1, #80]
    ldr     x9, [x1, #96]
    mov     sp, x9
    ret

// 新しいプロセスは swtch からここへ戻り、大きなロックを放し、TrapFrame を戻して EL0 へ
.global forkret
forkret:
    bl      forkret_unlock
    b       trap_ret

.arch_extension fp
.arch_extension simd
// fp_save(st: *mut FpState)
.global fp_save
fp_save:
    stp     q0, q1, [x0, #0]
    stp     q2, q3, [x0, #32]
    stp     q4, q5, [x0, #64]
    stp     q6, q7, [x0, #96]
    stp     q8, q9, [x0, #128]
    stp     q10, q11, [x0, #160]
    stp     q12, q13, [x0, #192]
    stp     q14, q15, [x0, #224]
    stp     q16, q17, [x0, #256]
    stp     q18, q19, [x0, #288]
    stp     q20, q21, [x0, #320]
    stp     q22, q23, [x0, #352]
    stp     q24, q25, [x0, #384]
    stp     q26, q27, [x0, #416]
    stp     q28, q29, [x0, #448]
    stp     q30, q31, [x0, #480]
    mrs     x1, fpcr
    mrs     x2, fpsr
    add     x0, x0, #512
    stp     x1, x2, [x0]
    ret

// fp_load(st: *const FpState)
.global fp_load
fp_load:
    ldp     q0, q1, [x0, #0]
    ldp     q2, q3, [x0, #32]
    ldp     q4, q5, [x0, #64]
    ldp     q6, q7, [x0, #96]
    ldp     q8, q9, [x0, #128]
    ldp     q10, q11, [x0, #160]
    ldp     q12, q13, [x0, #192]
    ldp     q14, q15, [x0, #224]
    ldp     q16, q17, [x0, #256]
    ldp     q18, q19, [x0, #288]
    ldp     q20, q21, [x0, #320]
    ldp     q22, q23, [x0, #352]
    ldp     q24, q25, [x0, #384]
    ldp     q26, q27, [x0, #416]
    ldp     q28, q29, [x0, #448]
    ldp     q30, q31, [x0, #480]
    add     x0, x0, #512
    ldp     x1, x2, [x0]
    msr     fpcr, x1
    msr     fpsr, x2
    ret
"#
);

unsafe extern "C" {
    pub fn swtch(old: *mut Context, new: *const Context);
    pub fn forkret();
    pub fn fp_save(st: *mut FpState);
    pub fn fp_load(st: *const FpState);
}
