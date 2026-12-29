// ユーザーのレジスタを見せる形: ptrace の regset (NT_PRSTATUS は struct user_pt_regs、NT_PRFPREG は struct user_fpsimd_state、
// NT_ARM_TLS、NT_ARM_SYSTEM_CALL)、1 命令ずつ (SPSR.SS)、perf の perf_regs、調べもの (/proc/ai/stack)。Linux の
// arch/arm64/kernel/ptrace.c
use super::hwdebug::SPSR_SS;
use super::trap::TrapFrame;
use crate::proc::Proc;

const EINVAL: i64 = 22;

const NT_PRSTATUS: u64 = 1;
const NT_PRFPREG: u64 = 2;
const NT_ARM_TLS: u64 = 0x401;
/// いまのシステムコールの番号
const NT_ARM_SYSTEM_CALL: u64 = 0x404;

/// Syscall User Dispatch (sud.rs) があるか (Linux の CONFIG_ARCH_SUPPORTS_SYSCALL_USER_DISPATCH)
pub const USER_DISPATCH: bool = false;

/// x0〜x30、sp、pc、pstate
const REGS: usize = 34;
/// v0〜v31、fpsr、fpcr、と 8 バイトの空き
const FP_SIZE: usize = 32 * 16 + 16;

/// GETREGSET / SETREGSET の組: 要素の大きさと、まるごとの大きさ。ないものは None (NT_ARM_HW_* は ptrace.rs の hw_regset)
pub fn regset_size(note: u64) -> Option<(usize, usize)> {
    match note {
        NT_PRSTATUS => Some((8, REGS * 8)),
        NT_PRFPREG => Some((4, FP_SIZE)),
        // TPIDR_EL0 と TPIDR2_EL0 (SME のもの: いつも 0)
        NT_ARM_TLS => Some((8, 16)),
        NT_ARM_SYSTEM_CALL => Some((4, 4)),
        _ => None,
    }
}

/// 止まっている tracee の組 note
pub fn regset(t: &Proc, note: u64) -> alloc::vec::Vec<u8> {
    let mut v = alloc::vec::Vec::with_capacity(FP_SIZE);
    match note {
        NT_PRSTATUS => {
            let f = t.tf_ref();
            for r in f.x.iter().chain([&f.sp_el0, &f.elr, &f.spsr]) {
                v.extend_from_slice(&r.to_le_bytes());
            }
        }
        NT_PRFPREG => {
            for q in &t.fp.q {
                v.extend_from_slice(&q.to_le_bytes());
            }
            v.extend_from_slice(&(t.fp.fpsr as u32).to_le_bytes());
            v.extend_from_slice(&(t.fp.fpcr as u32).to_le_bytes());
            v.resize(FP_SIZE, 0);
        }
        NT_ARM_TLS => {
            v.extend_from_slice(&t.tls.tls.to_le_bytes());
            v.resize(16, 0);
        }
        _ => v.extend_from_slice(&(t.sysno as i32).to_le_bytes()),
    }
    v
}

/// 組 note に書く。b は写したところまで (のこりはいまのまま)
pub fn set_regset(t: &mut Proc, note: u64, b: &[u8]) -> Result<(), i64> {
    let mut v = regset(t, note);
    v[..b.len()].copy_from_slice(b);
    let w = |i: usize| u64::from_le_bytes(v[i * 8..i * 8 + 8].try_into().unwrap());
    match note {
        NT_PRSTATUS => {
            // EL0 の AArch64 でないか、割り込みを止める pstate は EINVAL (Linux の valid_native_regs)。決まっていないビットは落とす
            let pstate = w(33) & !PSTATE_RES0;
            if pstate & 0x3df != 0 {
                return Err(-EINVAL);
            }
            // SS は、1 命令ずつかで決める (Linux の user_regs_reset_single_step)
            let ss = if t.pt_step { SPSR_SS } else { 0 };
            let f = t.tf();
            for i in 0..31 {
                f.x[i] = w(i);
            }
            f.sp_el0 = w(31);
            f.elr = w(32);
            f.spsr = pstate & !SPSR_SS | ss;
            sync_orig_x0(t);
        }
        NT_PRFPREG => {
            for (i, q) in t.fp.q.iter_mut().enumerate() {
                *q = u128::from_le_bytes(v[i * 16..i * 16 + 16].try_into().unwrap());
            }
            t.fp.fpsr = w(64) & 0xffff_ffff;
            t.fp.fpcr = w(64) >> 32;
        }
        NT_ARM_TLS => t.tls.tls = w(0),
        _ => {
            t.sysno = i32::from_le_bytes(v[..4].try_into().unwrap()) as i64;
            sync_orig_x0(t);
        }
    }
    Ok(())
}

/// SPSR の、いつも 0 のビット (Linux の SPSR_EL1_AARCH64_RES0_BITS)。SSBS、BTYPE、DIT、TCO、NZCV は書ける
const PSTATE_RES0: u64 = !0xffff_ffff | 3 << 26 | 3 << 22 | 0xff << 13 | 1 << 5;

/// tracer が x0 を変えたら、システムコールの 1 つめの引数も (やりなおしと /proc/PID/syscall と audit。Linux 7.4 の
/// update_syscall_orig_x0_after_ptrace)。出口の止まりの x0 は戻り値なので、そのまま
fn sync_orig_x0(t: &mut Proc) {
    let exit = t.pt_info.as_ref().is_none_or(|(_, i)| i.code & !0x80 == crate::signal::SIGTRAP && t.pt_msg == 2);
    if t.sysno != -1 && !exit {
        t.orig_x0 = t.tf_ref().x[0];
    }
}

/// レジスタのひと組をみな写す古いたのみは、aarch64 にはない (GETREGSET だけ)
pub fn whole(_req: u64) -> Option<(bool, u64)> {
    None
}

/// aarch64 だけの ptrace のたのみ: ない (PEEKUSR ほかは EIO)
pub fn ptrace(_t: &mut Proc, _req: u64, _addr: usize, _data: usize) -> Option<Result<i64, i64>> {
    None
}

/// tracer が 1 命令ずつにする (Linux の user_enable_single_step): はじめてなら SPSR.SS を 1 に。もう 1 命令ずつならそのまま。
/// MDSCR_EL1.SS は、切りかえのときに hwdebug.rs が pt_step から
pub fn step_on(t: &mut Proc) {
    if !t.pt_step {
        t.tf().spsr |= SPSR_SS;
    }
}

/// 1 命令ずつをやめる: MDSCR_EL1.SS を立てないだけ
pub fn step_off(_t: &mut Proc) {}

/// ハンドラのわくを積む前: 1 命令ずつのまま
pub fn before_handler(_t: &mut Proc) {}

/// システムコールから 1 命令ずつで戻るときの SIGTRAP (Linux の user_single_step_report): SI_USER で、番地はない
pub fn step_report(_tf: &TrapFrame) -> (i32, u64) {
    (0, 0)
}

/// システムコールの入口と出口の止まりのあいだ、x7 は 0 (入口) か 1 (出口) (Linux の ptrace_save_reg)。もとの値を返す
pub fn syscall_stop(tf: &mut TrapFrame, entry: bool) -> u64 {
    // ユーザーの syscall(-1): とばしても ENOSYS が見えるように
    if entry && tf.x[8] as i32 == -1 {
        tf.x[0] = -38i64 as u64;
    }
    core::mem::replace(&mut tf.x[7], !entry as u64)
}

/// seccomp の TRACE の止まりの前: レジスタはそのまま
pub fn seccomp_stop(_tf: &mut TrapFrame) {}

/// seccomp の TRAP のハンドラに見せるレジスタを、呼んだときのものに (Linux の syscall_rollback): x0 は 1 つめの引数
pub fn syscall_rollback(tf: &mut TrapFrame, _nr: u64, a0: u64) {
    tf.x[0] = a0;
}

/// 止まりのあと: x7 をもどす (tracer が書いても捨てる)
pub fn syscall_resume(tf: &mut TrapFrame, saved: u64) {
    tf.x[7] = saved;
}

/// システムコールの番号を変える (SET_SYSCALL_INFO。Linux の syscall_set_nr): x8 はそのまま。-1 なら、答えは ENOSYS
pub fn set_sysno(t: &mut Proc, nr: i32) {
    t.sysno = nr as i64;
    if nr == -1 {
        t.tf().x[0] = -38i64 as u64;
    }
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
