// Syscall User Dispatch (Linux の kernel/entry/syscall_user_dispatch.c。prctl の PR_SET_SYSCALL_USER_DISPATCH): スレッドの
// システムコールを、カーネルが動かさずに SIGSYS (SYS_USER_DISPATCH) で返す。Wine が、Windows のプログラムがじかに出す
// システムコールを自分で答えるのに使う。呼んだ番地が決めた範囲の中 (Linux のライブラリ) か、selector の 1 バイトが
// ALLOW (0) なら、ふつうに動かす。
// 番号や引数の意味がちがうかもしれないので、ptrace と seccomp と監査より先に見て、横取りしたものはそのどれにも見せない。
// 大きなロックなしの道 (syscall::fast) は allows で見るだけ (selector がまだ写っていなければ、ふつうの道へ)。
// fork の子と exec のあとは、はずれる。いまの Linux (7.5 まで) では x86_64 だけのもの
use crate::arch::regs::USER_DISPATCH as SUPPORTED;
use crate::proc::{self, CRED_SUD, Proc};
use crate::signal::{self, SigInfo};
use crate::trap::TrapFrame;
use core::sync::atomic::{AtomicBool, Ordering};

type R = Result<i64, i64>;
const EPERM: i64 = 1;
const EFAULT: i64 = 14;

/// kernel.syscall_user_dispatch (Linux 7.4 から): 0 なら、あたらしくはかけられない (はずすのはよい)
pub static ALLOWED: AtomicBool = AtomicBool::new(true);

const OFF: u64 = 0;
/// [offset, offset + len) のほかから呼んだものを
const EXCLUSIVE_ON: u64 = 1;
/// [offset, offset + len) の中から呼んだものを
const INCLUSIVE_ON: u64 = 2;
/// selector の 1 バイト
const FILTER_ALLOW: u8 = 0;
const FILTER_BLOCK: u8 = 1;
/// SIGSYS の si_code (SYS_USER_DISPATCH)
const SYS_USER_DISPATCH: i32 = 2;

/// スレッドの決まり (Linux の struct syscall_user_dispatch)。はずしても、fork でも exec でも、値はのこる (ptrace で見える)
#[derive(Clone, Copy, Default)]
pub struct Sud {
    pub on: bool,
    selector: usize,
    offset: usize,
    len: usize,
}

impl Sud {
    pub const NONE: Sud = Sud { on: false, selector: 0, offset: 0, len: 0 };

    /// fork した子とスレッドのもの: はずれている
    pub fn forked(self) -> Sud {
        Sud { on: false, ..self }
    }

    /// 呼んだ番地 (システムコールの次の命令) が、いつも動かす範囲の中か
    #[inline]
    // [lockless]
    fn direct(&self, pc: u64) -> bool {
        (pc as usize).wrapping_sub(self.offset) < self.len
    }
}

/// 大きなロックなしの道で動かしてよいか (Proc の CRED_SUD のとき)
// [lockless]
pub fn allows(p: &Proc, tf: &TrapFrame) -> bool {
    let mut b = [FILTER_BLOCK];
    p.sud.direct(tf.pc()) || p.sud.selector != 0 && p.pt().copy_in_nofault(p.sud.selector, &mut b) && b[0] == FILTER_ALLOW
}

/// 大きなロックの道の入口で (Linux の syscall_user_dispatch): 横取りしたら true (レジスタは呼んだときのまま、SIGSYS が届く)。
/// selector が読めなければ SIGSEGV、知らない値なら SIGSYS で終わる (ハンドラは呼ばない)
pub fn dispatch(p: &mut Proc, tf: &TrapFrame) -> bool {
    let s = p.sud;
    if s.direct(tf.pc()) {
        return false;
    }
    if s.selector != 0 {
        let mut b = [0u8];
        if proc::get_user(s.selector, &mut b).is_err() {
            signal::force_exit(signal::SIGSEGV);
            return true;
        }
        match b[0] {
            FILTER_ALLOW => return false,
            FILTER_BLOCK => {}
            _ => {
                signal::force_exit(signal::SIGSYS);
                return true;
            }
        }
    }
    signal::force(signal::SIGSYS, SigInfo { code: SYS_USER_DISPATCH, addr: tf.pc(), status: tf.sysno() as i32, ..SigInfo::ZERO });
    true
}

/// t の決まりを変える (Linux の task_set_syscall_user_dispatch)
fn set(t: &mut Proc, mode: u64, offset: usize, len: usize, selector: usize) -> R {
    let end = offset.wrapping_add(len);
    let (offset, len) = match mode {
        _ if !SUPPORTED => return Err(crate::why::inval()),
        OFF if offset != 0 || len != 0 || selector != 0 => return Err(crate::why::inval()),
        EXCLUSIVE_ON if offset != 0 && end <= offset => return Err(crate::why::inval()),
        INCLUSIVE_ON if len == 0 || end <= offset => return Err(crate::why::inval()),
        OFF | EXCLUSIVE_ON => (offset, len),
        // 裏がえして、のこりを「いつも動かす範囲」に (0 をまたいでよい: direct の引き算)
        INCLUSIVE_ON => (end, len.wrapping_neg()),
        _ => return Err(crate::why::inval()),
    };
    if mode != OFF && !ALLOWED.load(Ordering::Relaxed) {
        return Err(-EPERM);
    }
    if mode != OFF && selector >= crate::vm::MAXVA {
        return Err(-EFAULT);
    }
    t.sud = Sud { on: mode != OFF, selector, offset, len };
    t.sync_cred_work();
    Ok(0)
}

/// prctl(PR_SET_SYSCALL_USER_DISPATCH, mode, offset, len, selector)
pub fn prctl(mode: u64, offset: usize, len: usize, selector: usize) -> R {
    set(proc::current(), mode, offset, len, selector)
}

/// ptrace の PTRACE_GET_SYSCALL_USER_DISPATCH_CONFIG の struct ptrace_sud_config: mode、selector、offset、len
pub const CONFIG_SIZE: usize = 32;

/// 止まっている t の決まり (size は tracer の言う大きさ)
pub fn config(t: &Proc, size: usize) -> Result<[u8; CONFIG_SIZE], i64> {
    if !SUPPORTED || size != CONFIG_SIZE {
        return Err(crate::why::inval());
    }
    let mut b = [0u8; CONFIG_SIZE];
    for (at, v) in b.chunks_exact_mut(8).zip([t.has_cred_work(CRED_SUD) as usize, t.sud.selector, t.sud.offset, t.sud.len]) {
        at.copy_from_slice(&v.to_le_bytes());
    }
    Ok(b)
}

/// tracer から t へ (CRIU の restore)
pub fn set_config(t: &mut Proc, b: &[u8; CONFIG_SIZE]) -> R {
    let w = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
    set(t, w(0), w(2) as usize, w(3) as usize, w(1) as usize)
}
