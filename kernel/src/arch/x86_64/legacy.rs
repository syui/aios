// 古いシステムコール: x86_64 の表には、あとで *at や 1、2、3、4 のついたものに置きかわったものも残っている。引数を並べかえる
// だけで同じになるものは canon が新しい番号にし、のこりは sys がする (Linux の fs/open.c、kernel/fork.c などの、新しいほうを
// 呼ぶだけの SYSCALL_DEFINE と同じ)
use super::cpu::Tls;
use super::sysno::nr::*;
use crate::{posix_timers, proc, signal, sysfile, timer};

type R = Result<i64, i64>;
const AT_FDCWD: u64 = -100i64 as u64;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const EFAULT: i64 = 14;
const EINVAL: i64 = 22;

/// 番号と引数を、中で使う形 (aarch64 にもある新しいほう) に
// [lockless]
pub fn canon(nr: u64, a: [u64; 6]) -> (u64, [u64; 6]) {
    let at = AT_FDCWD;
    match nr {
        // tls と ctid の順がちがう (Linux の CONFIG_CLONE_BACKWARDS が arm64 だけ)
        CLONE => (CLONE, [a[0], a[1], a[2], a[4], a[3], a[5]]),
        FORK => (CLONE, [signal::SIGCHLD as u64, 0, 0, 0, 0, 0]),
        VFORK => (CLONE, [proc::CLONE_VFORK | proc::CLONE_VM | signal::SIGCHLD as u64, 0, 0, 0, 0, 0]),
        OPEN => (OPENAT, [at, a[0], a[1], a[2], 0, 0]),
        // O_CREAT | O_WRONLY | O_TRUNC
        CREAT => (OPENAT, [at, a[0], 0o1101, a[1], 0, 0]),
        STAT => (NEWFSTATAT, [at, a[0], a[1], 0, 0, 0]),
        LSTAT => (NEWFSTATAT, [at, a[0], a[1], AT_SYMLINK_NOFOLLOW, 0, 0]),
        ACCESS => (FACCESSAT, [at, a[0], a[1], 0, 0, 0]),
        PIPE => (PIPE2, [a[0], 0, 0, 0, 0, 0]),
        RENAME => (RENAMEAT2, [at, a[0], at, a[1], 0, 0]),
        MKDIR => (MKDIRAT, [at, a[0], a[1], 0, 0, 0]),
        RMDIR => (UNLINKAT, [at, a[0], AT_REMOVEDIR, 0, 0, 0]),
        LINK => (LINKAT, [at, a[0], at, a[1], 0, 0]),
        UNLINK => (UNLINKAT, [at, a[0], 0, 0, 0, 0]),
        SYMLINK => (SYMLINKAT, [a[0], at, a[1], 0, 0, 0]),
        READLINK => (READLINKAT, [at, a[0], a[1], a[2], 0, 0]),
        CHMOD => (FCHMODAT, [at, a[0], a[1], 0, 0, 0]),
        CHOWN => (FCHOWNAT, [at, a[0], a[1], a[2], 0, 0]),
        LCHOWN => (FCHOWNAT, [at, a[0], a[1], a[2], AT_SYMLINK_NOFOLLOW, 0]),
        MKNOD => (MKNODAT, [at, a[0], a[1], a[2], 0, 0]),
        GETPGRP => (GETPGID, [0; 6]),
        EPOLL_CREATE if a[0] as i32 > 0 => (EPOLL_CREATE1, [0; 6]),
        EPOLL_WAIT => (EPOLL_PWAIT, [a[0], a[1], a[2], a[3], 0, 8]),
        INOTIFY_INIT => (INOTIFY_INIT1, [0; 6]),
        SIGNALFD => (SIGNALFD4, [a[0], a[1], a[2], 0, 0, 0]),
        EVENTFD => (EVENTFD2, [a[0] as u32 as u64, 0, 0, 0, 0, 0]),
        _ => (nr, a),
    }
}

/// 割りこまれたときのやりなおしかたや、切るところ (aios.off=) が同じもの
pub fn alike(nr: u64) -> u64 {
    match nr {
        POLL => PPOLL,
        SELECT => PSELECT6,
        EPOLL_CREATE => EPOLL_CREATE1,
        PAUSE => RT_SIGSUSPEND,
        _ => nr,
    }
}

fn load<const N: usize>(va: u64) -> Result<[u64; N], i64> {
    let mut v = [0u64; N];
    let b = unsafe { core::slice::from_raw_parts_mut(v.as_mut_ptr() as *mut u8, N * 8) };
    proc::current().pt().copy_in(b, va as usize).ok_or(-EFAULT)?;
    Ok(v)
}

/// この CPU の種類だけのシステムコール
pub fn sys(nr: u64, a: &[u64; 6]) -> Option<R> {
    Some(match nr {
        POLL => {
            let ms = a[2] as i32;
            sysfile::poll_until(a[0] as usize, a[1] as u32 as usize, (ms >= 0).then(|| proc::timeout_at(ms as u64 * 1_000_000)))
        }
        SELECT => select(a),
        // 大きさは使わないが、0 と負はしくじる
        EPOLL_CREATE => Err(-EINVAL),
        DUP2 if a[0] as u32 == a[1] as u32 => sysfile::fcntl(a[0], 1, 0).map(|_| a[1] as u32 as i64),
        DUP2 => sysfile::dup3(a[0], a[1], 0),
        // ハンドラを呼ぶまで眠る
        PAUSE => loop {
            if let Err(e) = proc::sleep_until(0, 0) {
                break Err(e);
            }
        },
        ALARM => {
            let left = posix_timers::real_left();
            posix_timers::set_real(a[0] as u32 as u64 * 1_000_000_000, 0);
            // 残りは秒に丸める (0 にはしない: Linux の alarm_setitimer)
            let sec = left / 1_000_000_000;
            Ok(if left % 1_000_000_000 >= 500_000_000 || sec == 0 && left != 0 { sec + 1 } else { sec } as i64)
        }
        GETDENTS => getdents(a[0], a[1] as usize, a[2] as u32 as usize),
        UTIME => times(AT_FDCWD, a[0], a[1], |v: [u64; 2]| Ok([(v[0] as i64, 0), (v[1] as i64, 0)])),
        UTIMES => times(AT_FDCWD, a[0], a[1], usec),
        FUTIMESAT => times(a[0], a[1], a[2], usec),
        TIME => {
            let t = timer::coarse_real_ns() / 1_000_000_000;
            if a[0] != 0 && proc::current().pt().copy_out(a[0] as usize, &t.to_le_bytes()).is_none() { Err(-EFAULT) } else { Ok(t as i64) }
        }
        ARCH_PRCTL => arch_prctl(a[0] as u32, a[1]),
        _ => return None,
    })
}

/// struct timeval 2 つを (秒、ns) に
fn usec(v: [u64; 4]) -> Result<[(i64, i64); 2], i64> {
    if v[1] >= 1_000_000 || v[3] >= 1_000_000 {
        return Err(-EINVAL);
    }
    Ok([(v[0] as i64, v[1] as i64 * 1000), (v[2] as i64, v[3] as i64 * 1000)])
}

fn times<const N: usize>(dirfd: u64, path: u64, va: u64, f: impl Fn([u64; N]) -> Result<[(i64, i64); 2], i64>) -> R {
    let t = if va == 0 { None } else { Some(f(load(va)?)?) };
    sysfile::utimens(dirfd as i32 as i64, path as usize, t, 0)
}

/// select: 期限は struct timeval で、残りを書きもどす
fn select(a: &[u64; 6]) -> R {
    let until = if a[4] == 0 {
        None
    } else {
        let [s, us] = load::<2>(a[4])?;
        if (s as i64) < 0 || (us as i64) < 0 {
            return Err(-EINVAL);
        }
        Some(proc::timeout_at(s.saturating_mul(1_000_000_000).saturating_add(us * 1000)))
    };
    let r = sysfile::select_until(a[0] as u32 as usize, a[1] as usize, a[2] as usize, a[3] as usize, until);
    if let Some(t) = until {
        let left = t.saturating_sub(timer::uptime_ns());
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&(left / 1_000_000_000).to_le_bytes());
        b[8..].copy_from_slice(&(left % 1_000_000_000 / 1000).to_le_bytes());
        let _ = proc::current().pt().copy_out(a[4] as usize, &b);
    }
    r
}

/// struct linux_dirent: 大きさは linux_dirent64 と同じで、名前が 1 バイト前にあり、種類は終わりの 1 バイト
fn getdents(fd: u64, buf: usize, len: usize) -> R {
    let mut v = sysfile::dents(fd, len)?;
    let mut at = 0;
    while at < v.len() {
        let n = u16::from_le_bytes([v[at + 16], v[at + 17]]) as usize;
        let ty = v[at + 18];
        v.copy_within(at + 19..at + n, at + 18);
        v[at + n - 1] = ty;
        at += n;
    }
    proc::current().pt().copy_out(buf, &v).ok_or(-EFAULT)?;
    Ok(v.len() as i64)
}

fn arch_prctl(code: u32, addr: u64) -> R {
    let mut t = Tls::read();
    let r = tls_prctl(&mut t, code, addr)?;
    t.load();
    Ok(r)
}

/// FS と GS の土台を読み書きする (Linux の do_arch_prctl_64: arch_prctl(2) と PTRACE_ARCH_PRCTL)。ユーザーの番地でなければ EPERM
pub fn tls_prctl(t: &mut Tls, code: u32, addr: u64) -> R {
    const ARCH_SET_GS: u32 = 0x1001;
    const ARCH_SET_FS: u32 = 0x1002;
    const ARCH_GET_FS: u32 = 0x1003;
    const ARCH_GET_GS: u32 = 0x1004;
    match code {
        ARCH_SET_GS | ARCH_SET_FS if addr >= super::paging::MAXVA as u64 => return Err(-1),
        ARCH_SET_GS => t.gs = addr,
        ARCH_SET_FS => t.tls = addr,
        ARCH_GET_FS => proc::put_user(addr as usize, &t.tls.to_le_bytes())?,
        ARCH_GET_GS => proc::put_user(addr as usize, &t.gs.to_le_bytes())?,
        _ => return Err(-EINVAL),
    }
    Ok(0)
}
