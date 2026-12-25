// wl_shm のプール (アプリと分けあうメモリ) と、その中の絵。中身のファイルはアプリのものなので、いつ縮むかわからない
use std::os::fd::RawFd;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

/// 不透明 (画素の上の 8 ビット)
pub const OPAQUE: u32 = 0xff00_0000;

/// いま写しているプールの場所と長さ (なければ 0)、写すあいだにファイルが足りなかったか
static AT: AtomicUsize = AtomicUsize::new(0);
static LEN: AtomicUsize = AtomicUsize::new(0);
static TORN: AtomicBool = AtomicBool::new(false);

/// SIGBUS: プールのファイルがマップより短い (アプリが縮めた)。そのプールを 0 のページに替えて続ける。ほかのところなら落ちる
extern "C" fn bus(sig: i32, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    let (at, len) = (AT.load(Relaxed), LEN.load(Relaxed));
    unsafe {
        let bad = (*info).si_addr() as usize;
        if (at..at + len).contains(&bad) {
            let p = libc::mmap(at as *mut _, len, libc::PROT_READ, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED, -1, 0);
            if p != libc::MAP_FAILED {
                TORN.store(true, Relaxed);
                return;
            }
        }
        libc::signal(sig, libc::SIG_DFL);
    }
}

/// はじめに 1 度: SIGBUS を受ける
pub fn guard() {
    unsafe {
        let mut a: libc::sigaction = std::mem::zeroed();
        a.sa_sigaction = bus as *const () as usize;
        a.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
        libc::sigaction(libc::SIGBUS, &a, null_mut());
    }
}

pub struct Pool {
    pub fd: RawFd,
    ptr: *const u8,
    size: usize,
}

impl Pool {
    /// fd はもらう (マップできなければ閉じる)
    pub fn map(fd: RawFd, size: usize) -> Option<Pool> {
        let p = unsafe { libc::mmap(null_mut(), size, libc::PROT_READ, libc::MAP_SHARED, fd, 0) };
        if p == libc::MAP_FAILED {
            unsafe { libc::close(fd) };
            return None;
        }
        Some(Pool { fd, ptr: p as *const u8, size })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr as *mut _, self.size);
            libc::close(self.fd);
        }
    }
}

#[derive(Clone)]
pub struct Buffer {
    pub pool: Rc<Pool>,
    pub offset: usize,
    pub w: usize,
    pub h: usize,
    pub stride: usize,
    /// wl_shm の形式: 0 = ARGB8888、1 = XRGB8888 (アルファは使わない)
    pub format: u32,
}

impl Buffer {
    /// 絵を写す。プールに入りきらないか、ファイルが足りなければ false
    pub fn copy(&self, out: &mut Vec<u32>) -> bool {
        let end = self.h.checked_sub(1).and_then(|n| n.checked_mul(self.stride)?.checked_add(self.offset)?.checked_add(self.w.checked_mul(4)?));
        if end.is_none_or(|end| end > self.pool.size) {
            return false;
        }
        out.resize(self.w * self.h, 0);
        AT.store(self.pool.ptr as usize, Relaxed);
        LEN.store(self.pool.size, Relaxed);
        for (y, row) in out.chunks_exact_mut(self.w.max(1)).enumerate() {
            // offset と stride は 4 の倍数とはかぎらないので、バイトで写す
            unsafe { std::ptr::copy_nonoverlapping(self.pool.ptr.add(self.offset + y * self.stride), row.as_mut_ptr() as *mut u8, self.w * 4) };
        }
        LEN.store(0, Relaxed);
        if self.format != 0 {
            out.iter_mut().for_each(|p| *p |= OPAQUE);
        }
        !TORN.swap(false, Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pool_that_shrinks() {
        guard();
        let fd = unsafe { libc::memfd_create(c"t".as_ptr(), libc::MFD_CLOEXEC) };
        let size = 4 * 4096;
        assert_eq!(unsafe { libc::ftruncate(fd, size as _) }, 0);
        let px: Vec<u32> = (0..4096).collect();
        assert_eq!(unsafe { libc::write(fd, px.as_ptr() as *const _, size) }, size as isize);
        let pool = Rc::new(Pool::map(fd, size).unwrap());
        let b = |offset, format| Buffer { pool: pool.clone(), offset, w: 100, h: 10, stride: 1024, format };
        let mut out = vec![];
        assert!(b(4096, 0).copy(&mut out) && out[100] == 1024 + 256);
        assert!(b(2, 1).copy(&mut out) && out[0] == OPAQUE | 1 << 16);
        assert!(!b(size - 4096, 0).copy(&mut out) && !b(usize::MAX - 8, 0).copy(&mut out));
        // アプリが縮めた: 落ちずに、だめだと言う。ほかのプールはそのまま写せる
        assert_eq!(unsafe { libc::ftruncate(fd, 4096) }, 0);
        assert!(!b(4096, 0).copy(&mut out));
        let other = unsafe { libc::memfd_create(c"u".as_ptr(), libc::MFD_CLOEXEC) };
        assert_eq!(unsafe { libc::write(other, px.as_ptr() as *const _, size) }, size as isize);
        let other = Buffer { pool: Rc::new(Pool::map(other, size).unwrap()), ..b(0, 0) };
        assert!(other.copy(&mut out) && out[1] == 1);
        assert!(Pool::map(-1, 4096).is_none());
    }
}
