// process_vm_readv / process_vm_writev: ほかのプロセスのメモリを、止めずに自分のメモリと写す (Linux の CONFIG_CROSS_MEMORY_ATTACH:
// mm/process_vm_access.c)。gdb、strace、Go や Rust のクラッシュの道具が使う。してよいかは ptrace の ATTACH と同じ (REALCREDS)、
// ページは領域の許しのとおり (/proc/PID/mem と同じ read_remote / write_remote)。main.rs が syscall::register でつなぐ
use crate::memlayout::PGSIZE;
use crate::proc;
use crate::syscall::nr;
use crate::sysfile::{iov_total, iovec_from_user, iovecs};

const EPERM: i64 = 1;
const ESRCH: i64 = 3;
const EFAULT: i64 = 14;

pub const SYSCALLS: &[u64] = &[nr::PROCESS_VM_READV, nr::PROCESS_VM_WRITEV];

pub fn sys(n: u64, a: &[u64; 6]) -> Result<i64, i64> {
    let (local, remote) = ((a[1] as usize, a[2] as usize), (a[3] as usize, a[4] as usize));
    copy(a[0] as i32, local, remote, a[5], n == nr::PROCESS_VM_WRITEV)
}

/// Linux の process_vm_rw と同じ順: flags、自分の iovec、相手の iovec (どちらかが空なら、相手がいなくても 0)、相手 (ESRCH)、
/// 許し (EPERM)。1 ページずつ写し、とちゅうでだめなら、そこまでのバイト数 (はじめからなら EFAULT)
fn copy(pid: i32, local: (usize, usize), remote: (usize, usize), flags: u64, write: bool) -> Result<i64, i64> {
    if flags != 0 {
        return Err(crate::why::inval());
    }
    let mine = iovecs(local.0, local.1)?;
    if iov_total(&mine)? == 0 {
        return Ok(0);
    }
    let theirs = iovec_from_user(remote.0, remote.1)?;
    if iov_total(&theirs)? == 0 {
        return Ok(0);
    }
    let global = if pid > 0 { crate::ns::to_global(pid as u32) } else { None };
    let mm = {
        let t = global.and_then(proc::find_thread).ok_or(-ESRCH)?;
        let mm = t.mm_get().ok_or(-ESRCH)?;
        if t.mm_id() != proc::current().mm_id() && !crate::cred::ptrace_may_access(t, true, false) {
            return Err(-EPERM);
        }
        mm
    };
    let mut page = crate::heap::try_vec(PGSIZE, true)?;
    let mut mine = mine.into_iter().filter(|v| v.1 != 0);
    let (mut to, mut room) = mine.next().unwrap_or((0, 0));
    let mut done = 0;
    let end = |done: usize| if done == 0 { Err(-EFAULT) } else { Ok(done as i64) };
    for (mut from, mut left) in theirs {
        while left != 0 {
            if room == 0 {
                match mine.next() {
                    Some(v) => (to, room) = v,
                    None => return Ok(done as i64),
                }
            }
            if proc::current().killed {
                return end(done);
            }
            // 自分の側はページの境目まで: とちゅうの穴で止まっても、写せたバイト数がわかる
            let n = left.min(room).min(PGSIZE - to % PGSIZE);
            let b = &mut page[..n];
            let got = if write {
                if proc::get_user(to, b).is_err() {
                    return end(done);
                }
                let pt = &mut mm.get().pt;
                let _h = pt.hold();
                pt.write_remote(from, b)
            } else {
                let got = {
                    let pt = &mut mm.get().pt;
                    let _h = pt.hold();
                    pt.read_remote(from, b)
                };
                if proc::put_user(to, &b[..got]).is_err() {
                    return end(done);
                }
                got
            };
            done += got;
            if got < n {
                return end(done);
            }
            (from, left, to, room) = (from.wrapping_add(n), left - n, to + n, room - n);
        }
    }
    Ok(done as i64)
}
