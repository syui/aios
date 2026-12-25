// シグナルのハンドラのための rt_sigframe: siginfo (128 バイト)、ucontext (uc_flags、uc_link、uc_stack、uc_sigmask、
// sigcontext と、その __reserved に FP/SIMD の fpsimd_context)、おしまいに frame record (Linux の arch/arm64/kernel/signal.c)
use super::switch::FpState;
use super::trap::TrapFrame;
use crate::proc;
use alloc::vec::Vec;

const UC: usize = 128;
const UC_MCONTEXT: usize = 176;
const MC_RESERVED: usize = 288;
const RESERVED: usize = 4096;
const FRAME: usize = UC + UC_MCONTEXT + MC_RESERVED + RESERVED + 16;
/// シグナルを受けるのに要るスタック (auxv の AT_MINSIGSTKSZ: Linux の signal_minsigstksz と同じく、枠 + frame_record の
/// 16 + そろえの 16)
pub const MINSIGSTKSZ: usize = FRAME + 16 + 16;
/// rt_sigreturn が読む大きさ (frame record の手前まで)
pub const READ: usize = FRAME - 16;
const FPSIMD_MAGIC: u32 = 0x4650_8001;
const FPSIMD_SIZE: usize = 528;

/// 枠の中の uc_stack (sp、flags、size) のはじめ
pub const STACK: usize = UC + 16;
/// 別のスタックからあふれるかは見ない (Linux の arm64 と同じ)
pub const CHECK_ALTSTACK: bool = false;

/// ucontext に書くもの: uc_stack (sp、flags、size)、uc_sigmask、フォルトの番地
pub struct Uc {
    pub stack: (u64, i32, u64),
    pub mask: u64,
    pub fault: u64,
}

fn put(buf: &mut [u8], off: usize, v: &[u8]) {
    buf[off..off + v.len()].copy_from_slice(v);
}

/// スタックの天辺が sp のとき、枠を置くところ (_alt はいま別のスタックに移ったか: red zone のある x86_64 だけが見る)
pub fn place(sp: u64, _alt: bool) -> u64 {
    (sp - FRAME as u64) & !15
}

pub fn build(tf: &TrapFrame, _sp: u64, info: &[u8; 128], c: &Uc, _restorer: Option<u64>) -> Vec<u8> {
    let mut f = alloc::vec![0u8; FRAME];
    f[..UC].copy_from_slice(info);
    // uc_stack、uc_sigmask
    put(&mut f, UC + 16, &c.stack.0.to_le_bytes());
    put(&mut f, UC + 24, &c.stack.1.to_le_bytes());
    put(&mut f, UC + 32, &c.stack.2.to_le_bytes());
    put(&mut f, UC + 40, &c.mask.to_le_bytes());
    // uc_mcontext
    let mc = UC + UC_MCONTEXT;
    put(&mut f, mc, &c.fault.to_le_bytes());
    for (i, r) in tf.x.iter().enumerate() {
        put(&mut f, mc + 8 + i * 8, &r.to_le_bytes());
    }
    put(&mut f, mc + 256, &tf.sp_el0.to_le_bytes());
    put(&mut f, mc + 264, &tf.elr.to_le_bytes());
    put(&mut f, mc + 272, &tf.spsr.to_le_bytes());
    // __reserved: fpsimd_context と終わりの印
    let r = mc + MC_RESERVED;
    let fp = proc::fp_snapshot();
    put(&mut f, r, &FPSIMD_MAGIC.to_le_bytes());
    put(&mut f, r + 4, &(FPSIMD_SIZE as u32).to_le_bytes());
    put(&mut f, r + 8, &(fp.fpsr as u32).to_le_bytes());
    put(&mut f, r + 12, &(fp.fpcr as u32).to_le_bytes());
    for (i, q) in fp.q.iter().enumerate() {
        put(&mut f, r + 16 + i * 16, &q.to_le_bytes());
    }
    // frame record (fp, lr)
    put(&mut f, FRAME - 16, &tf.x[29].to_le_bytes());
    put(&mut f, FRAME - 8, &tf.x[30].to_le_bytes());
    f
}

/// ハンドラへ向ける: sp は place で置いた枠。戻り先は SA_RESTORER のもの (musl)、なければ vDSO の __kernel_rt_sigreturn
/// (aarch64 の glibc。前は 0 で、ハンドラから戻ると番地 0 で SIGSEGV になった)
pub fn enter(tf: &mut TrapFrame, sp: u64, sig: i32, handler: u64, restorer: Option<u64>) {
    tf.x[0] = sig as u64;
    tf.x[1] = sp;
    tf.x[2] = sp + UC as u64;
    tf.x[29] = sp + (FRAME - 16) as u64;
    tf.x[30] = restorer.unwrap_or_else(|| super::vdso::sigtramp().unwrap_or(0));
    tf.sp_el0 = sp;
    tf.elr = handler;
}

/// rt_sigreturn のときの枠の場所
pub fn at(tf: &TrapFrame) -> usize {
    tf.sp_el0 as usize
}

/// 枠 (READ バイト) からレジスタを戻す。答えは uc_sigmask
pub fn restore(tf: &mut TrapFrame, f: &[u8]) -> u64 {
    let mc = UC + UC_MCONTEXT;
    let u = |o: usize| u64::from_le_bytes(f[o..o + 8].try_into().unwrap());
    for i in 0..31 {
        tf.x[i] = u(mc + 8 + i * 8);
    }
    tf.sp_el0 = u(mc + 256);
    tf.elr = u(mc + 264);
    // EL0 のまま、条件フラグと SSBS だけ戻す (SSBS はユーザーも MSR で変えられる。Linux の valid_user_regs も残す)
    tf.spsr = u(mc + 272) & (0xf000_0000 | 1 << 12);
    let r = mc + MC_RESERVED;
    if u32::from_le_bytes(f[r..r + 4].try_into().unwrap()) == FPSIMD_MAGIC {
        let mut fp: FpState = proc::fp_snapshot();
        fp.fpsr = u32::from_le_bytes(f[r + 8..r + 12].try_into().unwrap()) as u64;
        fp.fpcr = u32::from_le_bytes(f[r + 12..r + 16].try_into().unwrap()) as u64;
        for i in 0..32 {
            fp.q[i] = u128::from_le_bytes(f[r + 16 + i * 16..r + 32 + i * 16].try_into().unwrap());
        }
        proc::fp_restore(&fp);
    }
    u(UC + 40)
}
