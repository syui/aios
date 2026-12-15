// ユーザーのレジスタを見せる形: ptrace の NT_PRSTATUS (struct user_pt_regs) と NT_PRFPREG (struct user_fpsimd_state)、
// perf の perf_regs、調べもの (/proc/ai/stack)
use super::hwdebug::SPSR_SS;
use super::switch::FpState;
use super::trap::TrapFrame;

/// x0〜x30、sp、pc、pstate
pub const PRSTATUS_SIZE: usize = 34 * 8;
/// v0〜v31、fpsr、fpcr、と 8 バイトの空き
pub const FPREG_SIZE: usize = 32 * 16 + 16;

pub fn prstatus(tf: &TrapFrame) -> [u8; PRSTATUS_SIZE] {
    let mut b = [0u8; PRSTATUS_SIZE];
    for (i, r) in tf.x.iter().enumerate() {
        b[i * 8..i * 8 + 8].copy_from_slice(&r.to_le_bytes());
    }
    b[248..256].copy_from_slice(&tf.sp_el0.to_le_bytes());
    b[256..264].copy_from_slice(&tf.elr.to_le_bytes());
    b[264..272].copy_from_slice(&tf.spsr.to_le_bytes());
    b
}

/// step は 1 命令ずつ走らせているか (PTRACE_SINGLESTEP)
pub fn set_prstatus(tf: &mut TrapFrame, b: &[u8; PRSTATUS_SIZE], step: bool) {
    let w = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
    for i in 0..31 {
        tf.x[i] = w(i);
    }
    tf.sp_el0 = w(31);
    tf.elr = w(32);
    // pstate は EL0 の印だけ (NZCV など)。モードは変えさせない (Linux の valid_user_regs)。SS は 1 命令ずつかで決める
    // (Linux の user_regs_reset_single_step)
    let ss = if step { SPSR_SS } else { 0 };
    tf.spsr = (tf.spsr & !(0xf000_0000 | SPSR_SS)) | (w(33) & 0xf000_0000) | ss;
}

/// はじめて 1 命令ずつにするとき (Linux の user_enable_single_step): SPSR.SS を 1 に
pub fn single_step(tf: &mut TrapFrame) {
    tf.spsr |= SPSR_SS;
}

pub fn fpregs(fp: &FpState) -> [u8; FPREG_SIZE] {
    let mut b = [0u8; FPREG_SIZE];
    for (i, q) in fp.q.iter().enumerate() {
        b[i * 16..i * 16 + 16].copy_from_slice(&q.to_le_bytes());
    }
    b[512..516].copy_from_slice(&(fp.fpsr as u32).to_le_bytes());
    b[516..520].copy_from_slice(&(fp.fpcr as u32).to_le_bytes());
    b
}

pub fn set_fpregs(fp: &mut FpState, b: &[u8; FPREG_SIZE]) {
    for i in 0..32 {
        fp.q[i] = u128::from_le_bytes(b[i * 16..i * 16 + 16].try_into().unwrap());
    }
    fp.fpsr = u32::from_le_bytes(b[512..516].try_into().unwrap()) as u64;
    fp.fpcr = u32::from_le_bytes(b[516..520].try_into().unwrap()) as u64;
}

/// perf の PERF_SAMPLE_REGS_USER のレジスタの数 (x0〜x30、sp、pc)
pub const PERF_REGS: usize = 33;

pub fn perf_reg(tf: &TrapFrame, i: usize) -> u64 {
    match i {
        0..=30 => tf.x[i],
        31 => tf.sp_el0,
        _ => tf.elr,
    }
}

/// 汎用レジスタ (DWARF の番号の順: x0〜x30)
pub fn general(tf: &TrapFrame) -> &[u64] {
    &tf.x
}
