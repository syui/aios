// 画面を録る口 (aiwm のもの): モニター 1 枚に出したものを、出すたびに渡す。録るもの (aivideo) が、GPU で重ねて動画にする
// aiwm は、窓の GPU のバッファと自分の絵を別々の plane に出すので、重なった絵はどこにもない。だから重ねるまえのものを渡す
//   ai_capture_manager_v1   要求: destroy (0)、capture (1: new_id ai_capture_v1, wl_output)
//   ai_capture_v1           要求: destroy (0)、done (1: serial) その絵はもう読まない
//     start (0): 幅、高さ、refresh (1 秒に出す数の 1000 倍)、fd、枚数
//                fd は共有メモリ: aiwm の絵が枚数分 (ARGB、掛けたもの。行のあいだにすきまなし) と、カーソルの絵 (CURSOR の大きさ)
//     buffer (1): 番号、fd (dma-buf)、幅、高さ、形 (DRM の fourcc)、modifier (上、下)、offset、stride   はじめて出すもの
//     frame (2): serial、時刻 (CLOCK_MONOTONIC の μs。上、下)、何枚目の絵か、前に渡した絵と違うか、下に敷くバッファの番号 (なければ 0)、
//                バッファの中の左上 (x, y)、出すところ (x, y, 幅, 高さ)、カーソルの先 (x, y。出ていなければ負)
//     gone (3): 番号   そのバッファはもう出ない
// done が来るまで、絵もバッファも書きかえない。たまったら (FLYING) とばして、空いたときにいちばん新しいものを渡す
#![allow(dead_code)]
use crate::drm::{Area, union};
use std::io;
use std::os::fd::{FromRawFd, OwnedFd};
use std::rc::{Rc, Weak};

pub const MANAGER: &str = "ai_capture_manager_v1";
pub const SLOTS: usize = 3;
const FLYING: usize = 3;
pub const CURSOR: (usize, usize) = (10, 17);

/// aiwm の側の 1 つ。T は、渡したバッファを (done まで) 持っておくもの、B はバッファ
pub struct Capture<T, B> {
    pub client: usize,
    pub id: u32,
    pub out: usize,
    mem: *mut u32,
    len: usize,
    size: (usize, usize),
    slots: [Slot; SLOTS],
    /// さいごに渡した絵
    cur: usize,
    flying: Vec<(u32, usize, Option<T>)>,
    /// 渡せなかったものがある
    pub missed: bool,
    serial: u32,
    /// 教えたバッファと、その番号
    known: Vec<(Weak<B>, u32)>,
    last: u32,
}

#[derive(Clone, Copy)]
struct Slot {
    busy: bool,
    /// 画面と違うところ (モニターの中の四角)
    stale: Option<Area>,
}

impl<T, B> Capture<T, B> {
    /// 共有メモリを作る: (これ, 渡す fd)
    pub fn new(client: usize, id: u32, out: usize, (w, h): (i32, i32), cursor: &[u32]) -> io::Result<(Capture<T, B>, OwnedFd)> {
        let size = (w as usize, h as usize);
        let len = (size.0 * size.1 * SLOTS + CURSOR.0 * CURSOR.1) * 4;
        let fd = unsafe { libc::memfd_create(c"aiwm-capture".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let own = unsafe { OwnedFd::from_raw_fd(fd) };
        // 受けた側が縮めると、書くときに落ちる
        if unsafe { libc::ftruncate(fd, len as _) } != 0 || unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let mem = p as *mut u32;
        unsafe { std::ptr::copy_nonoverlapping(cursor.as_ptr(), mem.add(size.0 * size.1 * SLOTS), cursor.len().min(CURSOR.0 * CURSOR.1)) };
        let slot = Slot { busy: false, stale: Some((0, 0, w, h)) };
        Ok((Capture { client, id, out, mem, len, size, slots: [slot; SLOTS], cur: 0, flying: vec![], missed: true, serial: 0, known: vec![], last: 0 }, own))
    }

    /// aiwm の絵の area (モニターの中の四角) が変わった
    pub fn mark(&mut self, area: Option<Area>) {
        if area.is_some() {
            self.slots.iter_mut().for_each(|s| s.stale = union(s.stale, area));
        }
    }

    /// 渡せるなら、いまの絵 (px の、左上が at のところ) を入れた枚: (serial, 何枚目か, 前と違うか)
    pub fn take(&mut self, px: &[u32], stride: usize, at: (i32, i32), hold: Option<T>) -> Option<(u32, usize, bool)> {
        self.missed = true;
        let same = self.slots[self.cur].stale.is_none();
        let free = if same { Some(self.cur) } else { (0..SLOTS).find(|&k| !self.slots[k].busy) };
        let k = free.filter(|_| self.flying.len() < FLYING)?;
        if let Some((x0, y0, x1, y1)) = self.slots[k].stale.take() {
            let n = (x1 - x0).max(0) as usize;
            for y in y0.max(0) as usize..y1.max(0) as usize {
                let from = &px[(y + at.1 as usize) * stride + (x0 + at.0) as usize..][..n];
                unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), self.mem.add((k * self.size.1 + y) * self.size.0 + x0 as usize), n) };
            }
        }
        self.slots[k].busy = true;
        self.cur = k;
        self.missed = false;
        self.serial = self.serial.wrapping_add(1);
        self.flying.push((self.serial, k, hold));
        Some((self.serial, k, !same))
    }

    /// 読み終わった。渡せなかったものがあれば true
    pub fn done(&mut self, serial: u32) -> bool {
        self.flying.retain(|f| f.0 != serial);
        for k in 0..SLOTS {
            self.slots[k].busy = self.flying.iter().any(|f| f.1 == k);
        }
        self.missed
    }

    /// バッファの番号 (はじめてのものなら、新しい番号と true)
    pub fn number(&mut self, b: &Rc<B>) -> (u32, bool) {
        if let Some(k) = self.known.iter().find(|k| std::ptr::eq(k.0.as_ptr(), Rc::as_ptr(b))) {
            return (k.1, false);
        }
        self.last += 1;
        self.known.push((Rc::downgrade(b), self.last));
        (self.last, true)
    }

    /// 教えたもののうち、もうないバッファの番号
    pub fn gone(&mut self) -> Vec<u32> {
        let out = self.known.iter().filter(|k| k.0.strong_count() == 0).map(|k| k.1).collect();
        self.known.retain(|k| k.0.strong_count() > 0);
        out
    }
}

impl<T, B> Drop for Capture<T, B> {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.mem as *mut _, self.len) };
    }
}
