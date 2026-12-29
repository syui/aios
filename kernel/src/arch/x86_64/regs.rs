// ユーザーのレジスタを見せる形: ptrace の regset (NT_PRSTATUS は struct user_regs_struct、NT_PRFPREG は struct user_i387_struct、
// NT_X86_XSTATE は XSAVE の並び) と x86 だけのたのみ (GETREGS、PEEKUSR ほか)、1 命令ずつ (RFLAGS の TF)、perf の perf_regs、
// 調べもの (/proc/ai/stack)。Linux の arch/x86/kernel/ptrace.c、step.c、fpu/regset.c
use super::cpu::{Tls, XCR0};
use super::switch::XSAVE_SIZE;
use super::trap::{FLAGS_USER, TrapFrame, USER_CS, USER_DS};
use crate::proc::{self, Proc};
use core::sync::atomic::Ordering;

type R = Result<i64, i64>;
const EIO: i64 = 5;
const EFAULT: i64 = 14;
/// Syscall User Dispatch (sud.rs) があるか (Linux の CONFIG_ARCH_SUPPORTS_SYSCALL_USER_DISPATCH)
pub const USER_DISPATCH: bool = true;

const EINVAL: i64 = 22;

const NT_PRSTATUS: u64 = 1;
const NT_PRFPREG: u64 = 2;
const NT_X86_XSTATE: u64 = 0x202;

/// struct user_regs_struct: r15〜rdi の 15 こ、orig_rax、rip、cs、eflags、rsp、ss、fs_base、gs_base、ds、es、fs、gs
const REGS: usize = 27;
/// FXSAVE の形
const FP_SIZE: usize = 512;
/// RFLAGS の TF (1 命令ずつ)
const TF: u64 = 1 << 8;

/// XSAVE の置き場の大きさ (Linux の fpu_user_cfg.max_size)。XSAVE のない CPU では 0
fn xstate_size() -> usize {
    match XCR0.load(Ordering::Relaxed) {
        0 => 0,
        m if m & 4 != 0 => XSAVE_SIZE,
        _ => FP_SIZE + 64,
    }
}

/// GETREGSET / SETREGSET の組: 要素の大きさと、まるごとの大きさ。ないものは None
pub fn regset_size(note: u64) -> Option<(usize, usize)> {
    match note {
        NT_PRSTATUS => Some((8, REGS * 8)),
        NT_PRFPREG => Some((8, FP_SIZE)),
        NT_X86_XSTATE if xstate_size() != 0 => Some((8, xstate_size())),
        _ => None,
    }
}

/// 止まっている tracee の組 note
pub fn regset(t: &Proc, note: u64) -> alloc::vec::Vec<u8> {
    match note {
        NT_PRSTATUS => (0..REGS).flat_map(|i| reg(t, i).to_le_bytes()).collect(),
        _ => {
            let mut v = t.fp.b[..if note == NT_PRFPREG { FP_SIZE } else { xstate_size() }].to_vec();
            // FXSAVE の空き (sw_reserved) のはじめに、使っている部品 (XCR0)。ないなら FXSAVE のまま
            let xcr0 = XCR0.load(Ordering::Relaxed);
            if xcr0 != 0 {
                v[464..FP_SIZE].fill(0);
                v[464..468].copy_from_slice(&xcr0.to_le_bytes());
            }
            v
        }
    }
}

/// 組 note に書く。b は写したところまで
pub fn set_regset(t: &mut Proc, note: u64, b: &[u8]) -> Result<(), i64> {
    if note == NT_PRSTATUS {
        for (i, w) in b.chunks_exact(8).enumerate() {
            set_reg(t, i, u64::from_le_bytes(w.try_into().unwrap()))?;
        }
        return Ok(());
    }
    // 一部だけは書けない
    let all = note == NT_X86_XSTATE;
    if all && b.len() != xstate_size() {
        return Err(-EFAULT);
    }
    if b.len() < FP_SIZE {
        return Err(-EINVAL);
    }
    // MXCSR の決まっていないビット (CPU が FXSAVE に書いた形で見る) があれば EINVAL
    let u32_at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let known = match u32_at(&t.fp.b, 28) {
        0 => 0xffbf,
        m => m,
    };
    let bad = u32_at(b, 24) & !known != 0;
    if !all {
        if bad {
            return Err(-EINVAL);
        }
        t.fp.b[..FP_SIZE].copy_from_slice(b);
        // x87 と SSE は、いま書いたものを使う
        t.fp.b[FP_SIZE] |= 3;
        return Ok(());
    }
    // XSAVE の頭: 入っている部品 (知っているものだけ)、xcomp_bv と空きは 0 (Linux の validate_user_xstate_header)
    let bv = u64::from_le_bytes(b[512..520].try_into().unwrap());
    if bv & !(XCR0.load(Ordering::Relaxed) as u64) != 0 || b[520..576].iter().any(|&x| x != 0) || (bv & 7 != 0 && bad) {
        return Err(-EINVAL);
    }
    let f = &mut t.fp.b;
    if bv & 1 != 0 {
        f[..24].copy_from_slice(&b[..24]);
        f[32..160].copy_from_slice(&b[32..160]);
    }
    if bv & 2 != 0 {
        f[160..416].copy_from_slice(&b[160..416]);
    }
    if bv & 7 != 0 {
        f[24..28].copy_from_slice(&b[24..28]);
    }
    if bv & 4 != 0 {
        f[576..].copy_from_slice(&b[576..]);
    }
    f[512..576].fill(0);
    f[512] = bv as u8;
    Ok(())
}

/// struct user_regs_struct の i 番め。セグメントは、ユーザーが変えても覚えていない (64 ビットではどれも 0)
fn reg(t: &Proc, i: usize) -> u64 {
    let f = t.tf_ref();
    match i {
        0 => f.r15,
        1 => f.r14,
        2 => f.r13,
        3 => f.r12,
        4 => f.rbp,
        5 => f.rbx,
        6 => f.r11,
        7 => f.r10,
        8 => f.r9,
        9 => f.r8,
        10 => f.rax,
        11 => f.rcx,
        12 => f.rdx,
        13 => f.rsi,
        14 => f.rdi,
        // 例外と割り込みで入ったなら -1 (TrapFrame の orig はエラーコード)
        15 => if f.from_syscall() { f.orig } else { u64::MAX },
        16 => f.rip,
        17 => f.cs,
        // tracer が立てた TF は見せない (Linux の get_flags)
        18 => f.rflags & !if t.pt_forced { TF } else { 0 },
        19 => f.rsp,
        20 => f.ss,
        21 => t.tls.tls,
        22 => t.tls.gs,
        _ => 0,
    }
}

/// i 番めを v に (Linux の putreg)
fn set_reg(t: &mut Proc, i: usize, mut v: u64) -> Result<(), i64> {
    if i == 21 || i == 22 {
        if v >= super::paging::MAXVA as u64 {
            return Err(-EIO);
        }
        *if i == 21 { &mut t.tls.tls } else { &mut t.tls.gs } = v;
        return Ok(());
    }
    if i == 18 {
        // TF を書いたなら、それはユーザーのもの。書かなくても、1 命令ずつなら立てておく (Linux の set_flags)
        if v & TF != 0 {
            t.pt_forced = false;
        } else if t.pt_forced {
            v |= TF;
        }
        let f = t.tf();
        f.rflags = f.rflags & !FLAGS_USER | v & FLAGS_USER;
        return Ok(());
    }
    let f = t.tf();
    *match i {
        0 => &mut f.r15,
        1 => &mut f.r14,
        2 => &mut f.r13,
        3 => &mut f.r12,
        4 => &mut f.rbp,
        5 => &mut f.rbx,
        6 => &mut f.r11,
        7 => &mut f.r10,
        8 => &mut f.r9,
        9 => &mut f.r8,
        10 => &mut f.rax,
        11 => &mut f.rcx,
        12 => &mut f.rdx,
        13 => &mut f.rsi,
        14 => {
            f.rdi = v;
            t.orig_x0 = v;
            return Ok(());
        }
        // 番号 (入口の止まりで変えれば、それを呼ぶ。-1 なら呼ばない)
        15 => {
            if f.from_syscall() {
                f.orig = v;
                t.sysno = v as i32 as i64;
            }
            return Ok(());
        }
        16 => &mut f.rip,
        19 => &mut f.rsp,
        // セグメント: 0 (cs と ss のほか) か、特権 3 のもの。cs と ss は、aios にあるもの (64 ビット) だけ
        17 => return if v as u16 as u64 == USER_CS { Ok(()) } else { Err(-EIO) },
        20 => return if v as u16 as u64 == USER_DS { Ok(()) } else { Err(-EIO) },
        _ => return if v as u16 == 0 || v & 3 == 3 { Ok(()) } else { Err(-EIO) },
    } = v;
    Ok(())
}

/// レジスタのひと組をみな写す古いたのみ (GETREGS、SETREGS、GETFPREGS、SETFPREGS): (書くか, 組)
pub fn whole(req: u64) -> Option<(bool, u64)> {
    Some(match req {
        12 => (false, NT_PRSTATUS),
        13 => (true, NT_PRSTATUS),
        14 => (false, NT_PRFPREG),
        15 => (true, NT_PRFPREG),
        _ => return None,
    })
}

/// x86 だけの ptrace のたのみ (Linux の arch_ptrace)。知らないものは None
pub fn ptrace(t: &mut Proc, req: u64, addr: usize, data: usize) -> Option<R> {
    const PEEKUSR: u64 = 3;
    const POKEUSR: u64 = 6;
    const ARCH_PRCTL: u64 = 30;
    Some(match req {
        PEEKUSR => user(t, addr).and_then(|v| proc::put_user(data, &v.to_le_bytes()).map(|_| 0)),
        POKEUSR => set_user(t, addr, data as u64),
        ARCH_PRCTL => {
            let mut tls: Tls = t.tls;
            let r = super::legacy::tls_prctl(&mut tls, data as u32, addr as u64);
            if r.is_ok() {
                t.tls = tls;
            }
            r
        }
        _ => return None,
    })
}

/// struct user の大きさと、u_debugreg の場所
const USER_SIZE: usize = 928;
const DEBUGREG: usize = 848;

/// struct user の addr の 8 バイト (レジスタとデバッグレジスタ。ほかは 0)
fn user(t: &Proc, addr: usize) -> Result<u64, i64> {
    if addr % 8 != 0 || addr >= USER_SIZE {
        return Err(-EIO);
    }
    Ok(match addr / 8 {
        i if i < REGS => reg(t, i),
        i if (DEBUGREG / 8..DEBUGREG / 8 + 8).contains(&i) => super::hwdebug::debugreg(t, i - DEBUGREG / 8),
        _ => 0,
    })
}

fn set_user(t: &mut Proc, addr: usize, v: u64) -> R {
    if addr % 8 != 0 || addr >= USER_SIZE {
        return Err(-EIO);
    }
    match addr / 8 {
        i if i < REGS => set_reg(t, i, v).map(|_| 0),
        i if (DEBUGREG / 8..DEBUGREG / 8 + 8).contains(&i) => super::hwdebug::set_debugreg(t, i - DEBUGREG / 8, v).map(|_| 0),
        _ => Err(-EIO),
    }
}

/// tracer が 1 命令ずつにする (Linux の enable_single_step): TF を立て、立てたのが自分なら覚える (ユーザーが自分で立てたもの、
/// つぎの命令が立てるものなら、あとで消さない)。もう 1 命令ずつなら、システムコールや sigreturn で消えていても、また立てる
pub fn step_on(t: &mut Proc) {
    let again = t.pt_step;
    let sets = sets_tf(t);
    let f = t.tf();
    if again {
        f.rflags |= TF;
    }
    let was = f.rflags & TF != 0;
    f.rflags |= TF;
    if sets {
        t.pt_forced = false;
    } else if !was {
        t.pt_forced = true;
    }
}

/// 1 命令ずつをやめる (Linux の user_disable_single_step): 自分で立てた TF だけ消す。前は消さなかったので、CONT や DETACH の
/// あとにも SIGTRAP が来て、離したプロセスは死んでいた
pub fn step_off(t: &mut Proc) {
    if core::mem::take(&mut t.pt_forced) {
        t.tf().rflags &= !TF;
    }
}

/// つぎの命令が TF を変えるか (popf と iret。Linux の is_setting_trap_flag)
fn sets_tf(t: &Proc) -> bool {
    let mut b = [0u8; 15];
    let n = t.read_mem(t.tf_ref().rip as usize, &mut b);
    for &c in &b[..n] {
        match c {
            0x9d | 0xcf => return true,
            // 大きさ、セグメント、くりかえし、REX の前置き
            0x66 | 0x67 | 0x2e | 0x36 | 0x3e | 0x26 | 0x64 | 0x65 | 0xf0 | 0xf2 | 0xf3 | 0x40..=0x4f => {}
            _ => return false,
        }
    }
    false
}

/// ハンドラのわくを積む前 (Linux の x86 の handle_signal): 1 命令ずつは、いったんやめる (積む RFLAGS に TF を見せない。つづけるなら
/// tracer がまた立てる)
pub fn before_handler(t: &mut Proc) {
    if t.pt_step {
        step_off(t);
        t.pt_step = false;
    }
}

/// システムコールから 1 命令ずつで戻るときの SIGTRAP (Linux の user_single_step_report): (si_code (TRAP_BRKPT)、si_addr)
pub fn step_report(tf: &TrapFrame) -> (i32, u64) {
    (1, tf.rip)
}

/// システムコールの入口の止まりの前に: rax は -ENOSYS (呼ばなければこれが答え。tracer はこれで入口とわかる)
pub fn syscall_stop(tf: &mut TrapFrame, entry: bool) -> u64 {
    if entry {
        tf.rax = -38i64 as u64;
    }
    0
}

/// seccomp の TRACE の止まりの前も、rax は -ENOSYS (とばして答えを書かなければ、これが答え)
pub fn seccomp_stop(tf: &mut TrapFrame) {
    tf.rax = -38i64 as u64;
}

/// seccomp の TRAP のハンドラに見せるレジスタを、呼んだときのものに (Linux の syscall_rollback): rax は番号。Chromium と
/// Firefox の砂場は、これが si_syscall とちがえば、そのプロセスを終わらせる
pub fn syscall_rollback(tf: &mut TrapFrame, nr: u64, _a0: u64) {
    tf.rax = nr;
}

/// 止まりのあと
pub fn syscall_resume(_tf: &mut TrapFrame, _saved: u64) {}

/// システムコールの番号を変える (SET_SYSCALL_INFO。Linux の syscall_set_nr)
pub fn set_sysno(t: &mut Proc, nr: i32) {
    t.tf().orig = nr as i64 as u64;
    t.sysno = nr as i64;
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
