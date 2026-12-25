// シグナルのハンドラのための rt_sigframe (Linux の arch/x86/kernel/signal_64.c): 戻り先 (SA_RESTORER)、ucontext (uc_flags、
// uc_link、uc_stack、sigcontext、uc_sigmask)、siginfo (128 バイト)、その上の 64 にそろえたところに FP のレジスタ (XSAVE の形)
use super::switch::{FpState, XSAVE_SIZE};
use super::trap::{FLAGS_USER, TrapFrame};
use crate::proc;
use alloc::vec::Vec;

const UC: usize = 8;
const UC_MCONTEXT: usize = 40;
const UC_SIGMASK: usize = 296;
const INFO: usize = UC + 304;
/// 枠のはじめから FP まで: FP が 64 の倍数で、枠のはじめは 16 の倍数から 8 ずれる (call で入ったときと同じ)
const FP: usize = 456;
const FRAME: usize = FP + XSAVE_SIZE + 4;
/// 呼び出しのない関数が、sp の下に置いてよいところ (ABI の red zone)
const REDZONE: u64 = 128;
/// シグナルを受けるのに要るスタック (auxv の AT_MINSIGSTKSZ)
pub const MINSIGSTKSZ: usize = FRAME + 64 + 16;
/// rt_sigreturn が読む大きさ
pub const READ: usize = FRAME;
/// _fpx_sw_bytes の印と、XSAVE の終わりの印
const FP_XSTATE_MAGIC1: u32 = 0x4650_5853;
const FP_XSTATE_MAGIC2: u32 = 0x4650_5845;
/// uc_flags: FP が XSAVE の形、ss が正しい
const UC_FLAGS: u64 = 1 | 2 | 4;

/// 枠の中の uc_stack (sp、flags、size) のはじめ
pub const STACK: usize = UC + 16;
/// 別のスタックからあふれたら積まない (get_sigframe)
pub const CHECK_ALTSTACK: bool = true;

/// ucontext に書くもの: uc_stack (sp、flags、size)、uc_sigmask、フォルトの番地
pub struct Uc {
    pub stack: (u64, i32, u64),
    pub mask: u64,
    /// x86 の cr2 はいつも最後のフォルトの番地 (p.last_fault) なので使わない
    #[allow(dead_code)]
    pub fault: u64,
}

fn put(buf: &mut [u8], off: usize, v: &[u8]) {
    buf[off..off + v.len()].copy_from_slice(v);
}

/// スタックの天辺が sp のとき、枠を置くところ。alt は、いま別のスタック (sigaltstack) に移ったか (そこに red zone はない)
pub fn place(sp: u64, alt: bool) -> u64 {
    let sp = if alt { sp } else { sp.wrapping_sub(REDZONE) };
    (sp.wrapping_sub((FRAME - FP) as u64) & !63).wrapping_sub(FP as u64)
}

/// sigcontext の 18 こ (r8〜r15、rdi、rsi、rbp、rbx、rdx、rax、rcx、rsp、rip、rflags)
fn gregs(tf: &mut TrapFrame) -> [&mut u64; 18] {
    [
        &mut tf.r8,
        &mut tf.r9,
        &mut tf.r10,
        &mut tf.r11,
        &mut tf.r12,
        &mut tf.r13,
        &mut tf.r14,
        &mut tf.r15,
        &mut tf.rdi,
        &mut tf.rsi,
        &mut tf.rbp,
        &mut tf.rbx,
        &mut tf.rdx,
        &mut tf.rax,
        &mut tf.rcx,
        &mut tf.rsp,
        &mut tf.rip,
        &mut tf.rflags,
    ]
}

pub fn build(tf: &TrapFrame, sp: u64, info: &[u8; 128], c: &Uc, restorer: Option<u64>) -> Vec<u8> {
    let mut f = alloc::vec![0u8; FRAME];
    put(&mut f, 0, &restorer.unwrap_or(0).to_le_bytes());
    put(&mut f, UC, &UC_FLAGS.to_le_bytes());
    put(&mut f, UC + 16, &c.stack.0.to_le_bytes());
    put(&mut f, UC + 24, &c.stack.1.to_le_bytes());
    put(&mut f, UC + 32, &c.stack.2.to_le_bytes());
    let mc = UC + UC_MCONTEXT;
    let mut t = *tf;
    for (i, r) in gregs(&mut t).iter().enumerate() {
        put(&mut f, mc + i * 8, &r.to_le_bytes());
    }
    // cs、gs、fs、ss
    put(&mut f, mc + 144, &(tf.cs as u16).to_le_bytes());
    put(&mut f, mc + 150, &(tf.ss as u16).to_le_bytes());
    // err、trapno、oldmask、cr2、fpstate
    let p = proc::current();
    put(&mut f, mc + 152, &p.last_esr.to_le_bytes());
    put(&mut f, mc + 160, &p.last_fault.2.to_le_bytes());
    put(&mut f, mc + 168, &c.mask.to_le_bytes());
    put(&mut f, mc + 176, &p.last_fault.1.to_le_bytes());
    put(&mut f, mc + 184, &(sp + FP as u64).to_le_bytes());
    put(&mut f, UC + UC_SIGMASK, &c.mask.to_le_bytes());
    put(&mut f, INFO, info);
    let fp = proc::fp_snapshot();
    put(&mut f, FP, &fp.b);
    // FXSAVE の空き (464 から): 印、大きさ、入っているもの、XSAVE の大きさ
    put(&mut f, FP + 464, &FP_XSTATE_MAGIC1.to_le_bytes());
    put(&mut f, FP + 468, &(XSAVE_SIZE as u32 + 4).to_le_bytes());
    put(&mut f, FP + 472, &(super::cpu::XCR0.load(core::sync::atomic::Ordering::Relaxed) as u64).to_le_bytes());
    put(&mut f, FP + 480, &(XSAVE_SIZE as u32).to_le_bytes());
    put(&mut f, FP + XSAVE_SIZE, &FP_XSTATE_MAGIC2.to_le_bytes());
    f
}

/// ハンドラへ向ける: sp は place で置いた枠 (そのはじめが戻り先)
pub fn enter(tf: &mut TrapFrame, sp: u64, sig: i32, handler: u64, _restorer: Option<u64>) {
    tf.rdi = sig as u64;
    tf.rsi = sp + INFO as u64;
    tf.rdx = sp + UC as u64;
    tf.rax = 0;
    tf.rsp = sp;
    tf.rip = handler;
    // DF、RF、TF
    tf.rflags &= !(1 << 10 | 1 << 16 | 1 << 8);
    // ハンドラは、はじめの形の FP のレジスタから (Linux の fpu__clear_user_states。もとのものは枠にあり、sigreturn でもどる)
    proc::fp_restore(&FpState::ZERO);
}

/// rt_sigreturn のときの枠の場所 (戻り先は ret で降ろしてある)
pub fn at(tf: &TrapFrame) -> usize {
    tf.rsp.wrapping_sub(8) as usize
}

/// 枠 (READ バイト) からレジスタを戻す。答えは uc_sigmask
pub fn restore(tf: &mut TrapFrame, f: &[u8]) -> u64 {
    let mc = UC + UC_MCONTEXT;
    let u = |o: usize| u64::from_le_bytes(f[o..o + 8].try_into().unwrap());
    let flags = tf.rflags;
    for (i, r) in gregs(tf).into_iter().enumerate() {
        *r = u(mc + i * 8);
    }
    tf.rflags = tf.rflags & FLAGS_USER | flags & !FLAGS_USER;
    let mut fp = FpState::ZERO;
    if u(mc + 184) != 0 {
        fp.b.copy_from_slice(&f[FP..FP + XSAVE_SIZE]);
        let u32_at = |o: usize| u32::from_le_bytes(f[o..o + 4].try_into().unwrap());
        fp.sanitize(u32_at(FP + 464) == FP_XSTATE_MAGIC1 && u32_at(FP + XSAVE_SIZE) == FP_XSTATE_MAGIC2);
    }
    proc::fp_restore(&fp);
    u(UC + UC_SIGMASK)
}
