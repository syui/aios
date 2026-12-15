// ユーザーのレジスタを見せる形: ptrace の NT_PRSTATUS (struct user_regs_struct) と NT_PRFPREG (struct user_i387_struct)、
// perf の perf_regs、調べもの (/proc/ai/stack)
use super::switch::FpState;
use super::trap::{FLAGS_USER, TrapFrame};

/// r15〜rdi の 15 こ、orig_rax、rip、cs、eflags、rsp、ss、fs_base、gs_base、ds、es、fs、gs
pub const PRSTATUS_SIZE: usize = 27 * 8;
/// FXSAVE の形
pub const FPREG_SIZE: usize = 512;

pub fn prstatus(tf: &TrapFrame) -> [u8; PRSTATUS_SIZE] {
    let mut b = [0u8; PRSTATUS_SIZE];
    let v = [
        tf.r15, tf.r14, tf.r13, tf.r12, tf.rbp, tf.rbx, tf.r11, tf.r10, tf.r9, tf.r8, tf.rax, tf.rcx, tf.rdx, tf.rsi, tf.rdi, tf.orig, tf.rip, tf.cs, tf.rflags, tf.rsp, tf.ss,
    ];
    for (i, r) in v.iter().enumerate() {
        b[i * 8..i * 8 + 8].copy_from_slice(&r.to_le_bytes());
    }
    b
}

/// step は 1 命令ずつ走らせているか (PTRACE_SINGLESTEP)
pub fn set_prstatus(tf: &mut TrapFrame, b: &[u8; PRSTATUS_SIZE], step: bool) {
    let w = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
    let v = [
        &mut tf.r15,
        &mut tf.r14,
        &mut tf.r13,
        &mut tf.r12,
        &mut tf.rbp,
        &mut tf.rbx,
        &mut tf.r11,
        &mut tf.r10,
        &mut tf.r9,
        &mut tf.r8,
        &mut tf.rax,
        &mut tf.rcx,
        &mut tf.rdx,
        &mut tf.rsi,
        &mut tf.rdi,
        &mut tf.orig,
        &mut tf.rip,
    ];
    for (i, r) in v.into_iter().enumerate() {
        *r = w(i);
    }
    // cs と ss は変えさせない。RFLAGS はユーザーの変えてよいところだけ。TF は 1 命令ずつかで決める
    let tf_bit = if step { 1 << 8 } else { 0 };
    tf.rflags = tf.rflags & !FLAGS_USER | w(18) & FLAGS_USER | tf_bit;
    tf.rsp = w(19);
}

/// はじめて 1 命令ずつにするとき: RFLAGS の TF
pub fn single_step(tf: &mut TrapFrame) {
    tf.rflags |= 1 << 8;
}

pub fn fpregs(fp: &FpState) -> [u8; FPREG_SIZE] {
    fp.b[..FPREG_SIZE].try_into().unwrap()
}

pub fn set_fpregs(fp: &mut FpState, b: &[u8; FPREG_SIZE]) {
    fp.b[..FPREG_SIZE].copy_from_slice(b);
    // x87 と SSE は、いま書いたものを使う
    fp.b[512] |= 3;
    fp.sanitize(true);
}

/// perf の PERF_SAMPLE_REGS_USER のレジスタの数 (PERF_REG_X86_64_MAX)
pub const PERF_REGS: usize = 24;

pub fn perf_reg(tf: &TrapFrame, i: usize) -> u64 {
    [
        tf.rax, tf.rbx, tf.rcx, tf.rdx, tf.rsi, tf.rdi, tf.rbp, tf.rsp, tf.rip, tf.rflags, tf.cs, tf.ss, 0, 0, 0, 0, tf.r8, tf.r9, tf.r10, tf.r11, tf.r12, tf.r13, tf.r14, tf.r15,
    ][i]
}

/// 汎用レジスタ (DWARF の番号の順: rax、rdx、rcx、rbx、rsi、rdi、rbp、rsp、r8〜r15)
pub fn general(tf: &TrapFrame) -> [u64; 16] {
    [tf.rax, tf.rdx, tf.rcx, tf.rbx, tf.rsi, tf.rdi, tf.rbp, tf.rsp, tf.r8, tf.r9, tf.r10, tf.r11, tf.r12, tf.r13, tf.r14, tf.r15]
}
