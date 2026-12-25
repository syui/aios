// 窓の GPU のバッファ (dma-buf) と、その「描き終わった」の印 (DRM syncobj の timeline)。aiwm が使う
//   Gpu        受けられる形とならび (primary plane が映せるもの)。クライアントには表 (memfd) で見せる (linux-dmabuf の feedback)
//   Dma        クライアントのバッファ 1 枚: card0 に取りこんで framebuffer にする (そのまま映せる)。read は CPU で写す
//              (plane は 1 枚なので、2 つめの GPU の窓や、透ける絵)
//   Timeline   クライアントの syncobj。点 (数) が終わるのを eventfd で待ち、使い終わったら点を進める
use crate::drm::{self, Drm, ioctl, r32, w32, w64};
use std::cell::OnceCell;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::rc::Rc;

const GEM_CLOSE: u32 = 0x4008_6409;
const PRIME_FD_TO_HANDLE: u32 = 0xc00c_642e;
const SYNCOBJ_CREATE: u32 = 0xc008_64bf;
const SYNCOBJ_DESTROY: u32 = 0xc008_64c0;
const SYNCOBJ_FD_TO_HANDLE: u32 = 0xc010_64c2;
const SYNCOBJ_TIMELINE_WAIT: u32 = 0xc028_64ca;
const SYNCOBJ_TIMELINE_SIGNAL: u32 = 0xc018_64cd;
const SYNCOBJ_EVENTFD: u32 = 0xc018_64cf;
const WAIT_FOR_SUBMIT: u32 = 2;
const CAP_PRIME: u64 = 5;
const CAP_SYNCOBJ_TIMELINE: u64 = 0x14;
/// DRM_FORMAT_MOD_LINEAR と、NVIDIA の block linear (上の 8 ビットが 3 で 0x10 のビット。下の 4 ビットが log2(1 ブロックの GOB の数))
const LINEAR: u64 = 0;

/// 受ける形 (どれも 1 画素 4 バイト): (DRM の名前, 透ける)
const FORMATS: [(&[u8; 4], bool); 8] = [
    (b"XR24", false),
    (b"AR24", true),
    (b"XB24", false),
    (b"AB24", true),
    (b"XR30", false),
    (b"AR30", true),
    (b"XB30", false),
    (b"AB30", true),
];

pub struct Gpu {
    file: Rc<File>,
    /// 描くのに使う GPU (render node の dev_t)
    pub dev: u64,
    pub formats: Vec<(u32, u64)>,
    /// formats の表 (memfd: 形 u32、あき、modifier u64) と大きさ
    pub table: OwnedFd,
    /// syncobj の timeline を待てる
    pub sync: bool,
}

impl Gpu {
    /// 写さずに出せる装置でなければ None
    pub fn open(d: &Drm) -> Option<Gpu> {
        let file = d.file();
        let fd = file.as_raw_fd();
        // PRIME の 1 は取りこみ
        if !d.layers() || drm::get_cap(fd, CAP_PRIME)? & 1 == 0 {
            return None;
        }
        let formats: Vec<(u32, u64)> = d.formats().into_iter().filter(|f| FORMATS.iter().any(|k| drm::fourcc(k.0) == f.0)).collect();
        if formats.is_empty() {
            return None;
        }
        let table: Vec<u8> = formats.iter().flat_map(|(f, m)| [&f.to_le_bytes()[..], &[0; 4], &m.to_le_bytes()].concat()).collect();
        let memfd = unsafe { libc::memfd_create(c"aiwm-formats".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
        if memfd < 0 || unsafe { libc::write(memfd, table.as_ptr() as *const _, table.len()) } != table.len() as isize {
            return None;
        }
        unsafe { libc::fcntl(memfd, libc::F_ADD_SEALS, libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL) };
        let dev = render_dev(&file)?;
        let sync = drm::get_cap(fd, CAP_SYNCOBJ_TIMELINE) == Some(1) && eventfd_works(&file);
        Some(Gpu { file, dev, formats, table: unsafe { OwnedFd::from_raw_fd(memfd) }, sync })
    }

    /// 表の大きさ (バイト)
    pub fn table_len(&self) -> u32 {
        self.formats.len() as u32 * 16
    }
}

/// card0 と同じ GPU の render node (なければ card0) の dev_t
fn render_dev(card: &File) -> Option<u64> {
    let own = card.metadata().ok()?.rdev();
    let dir = format!("/sys/dev/char/{}:{}/device/drm", libc::major(own as _), libc::minor(own as _));
    let name = std::fs::read_dir(dir).ok().and_then(|d| d.flatten().map(|e| e.file_name()).find(|n| n.to_string_lossy().starts_with("renderD")));
    let node = name.and_then(|n| std::fs::metadata(std::path::Path::new("/dev/dri").join(n)).ok()).map(|m| m.rdev());
    Some(node.unwrap_or(own))
}

/// SYNCOBJ_EVENTFD があるか (Linux 6.6 から): 終わった syncobj をつくって待ってみる
fn eventfd_works(card: &Rc<File>) -> bool {
    let mut a = [0u8; 8];
    w32(&mut a, 4, 1);
    if ioctl(card.as_raw_fd(), SYNCOBJ_CREATE, &mut a).is_err() {
        return false;
    }
    Timeline { card: card.clone(), handle: r32(&a, 0) }.eventfd(0).is_ok()
}

/// クライアントが言うバッファ (dma-buf 1 つのもの)
pub struct Desc {
    pub fd: OwnedFd,
    pub w: u32,
    pub h: u32,
    pub format: u32,
    pub modifier: u64,
    pub offset: u32,
    pub stride: u32,
}

pub struct Dma {
    card: Rc<File>,
    pub d: Desc,
    pub fb: u32,
    /// 透けない
    pub opaque: bool,
    /// CPU で読むための写像 (はじめて read したとき)
    map: OnceCell<Option<Map>>,
    /// plane には出せなかった
    pub refused: std::cell::Cell<bool>,
}

impl Dma {
    pub fn new(g: &Gpu, d: Desc) -> io::Result<Dma> {
        let card = g.file.clone();
        if !g.formats.contains(&(d.format, d.modifier)) {
            return Err(io::Error::other(format!("format {:08x} modifier {:x}", d.format, d.modifier)));
        }
        let mut a = [0u8; 12];
        w32(&mut a, 8, d.fd.as_raw_fd() as u32);
        ioctl(card.as_raw_fd(), PRIME_FD_TO_HANDLE, &mut a)?;
        let handle = r32(&a, 0);
        let fb = drm::add_fb(card.as_raw_fd(), d.w, d.h, d.format, handle, d.stride, d.offset, Some(d.modifier));
        // framebuffer がつかんでいるので、ハンドルはもう要らない (同じ BO をまた取りこむと同じハンドルになるので、残さない)
        let mut a = [0u8; 8];
        w32(&mut a, 0, handle);
        let _ = ioctl(card.as_raw_fd(), GEM_CLOSE, &mut a);
        Ok(Dma { fb: fb?, card, opaque: d.opaque(), d, map: OnceCell::new(), refused: Default::default() })
    }

    /// CPU で写す: w x h の ARGB (premultiplied) を out に。読めなければ false
    pub fn read(&self, out: &mut Vec<u32>) -> bool {
        self.map.get_or_init(|| self.d.map()).as_ref().is_some_and(|m| self.d.read(m, out))
    }
}

impl Drop for Dma {
    fn drop(&mut self) {
        drm::rm_fb(self.card.as_raw_fd(), self.fb);
    }
}

/// CPU で読むための写像 (場所、大きさ)
pub struct Map(*const u8, usize);

impl Drop for Map {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.0 as *mut _, self.1) };
    }
}

impl Desc {
    /// 透けない形か
    fn opaque(&self) -> bool {
        FORMATS.iter().any(|k| drm::fourcc(k.0) == self.format && !k.1)
    }

    pub fn map(&self) -> Option<Map> {
        let fd = self.fd.as_raw_fd();
        let len = unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
        if len <= 0 {
            return None;
        }
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len as usize, libc::PROT_READ, libc::MAP_SHARED, fd, 0) };
        (p != libc::MAP_FAILED).then_some(Map(p as *const u8, len as usize))
    }

    /// w x h の ARGB (premultiplied) を out に。写像に入りきらなければ false
    pub fn read(&self, m: &Map, out: &mut Vec<u32>) -> bool {
        let (w, h) = (self.w as usize, self.h as usize);
        let pitch = self.stride as usize;
        // block linear: 1 ブロックの行の数。ブロックは横に GOB 1 つ (64 バイト)、縦に GOB (8 行) が 2^n こ
        let block = if self.modifier == LINEAR { 1 } else { 8 << (self.modifier & 15) };
        let rows = h.next_multiple_of(block);
        if pitch < w * 4 || self.offset as usize + pitch * rows > m.1 {
            return false;
        }
        let p = unsafe { m.0.add(self.offset as usize) };
        #[cfg(target_arch = "x86_64")]
        unsafe {
            // 前に読んだものが残っていれば捨てる
            std::arch::x86_64::_mm_mfence()
        };
        out.clear();
        out.resize(w * h, 0);
        if self.modifier == LINEAR {
            for y in 0..h {
                unsafe { copy16(p.add(y * pitch), out[y * w..].as_mut_ptr() as *mut u8, w * 4) };
            }
        } else {
            unblock(p, pitch, rows, block, out, w, h);
        }
        self.convert(out);
        true
    }

    /// 画素の形を ARGB に
    fn convert(&self, px: &mut [u32]) {
        let f = self.format.to_le_bytes();
        let (ten, opaque) = (&f[2..] == b"30", self.opaque());
        for p in px.iter_mut() {
            let v = *p;
            let (a, hi, g, lo) = if ten {
                ((v >> 30) * 0x55, v >> 22 & 255, v >> 12 & 255, v >> 2 & 255)
            } else {
                (v >> 24, v >> 16 & 255, v >> 8 & 255, v & 255)
            };
            let (r, b) = if f[1] == b'R' { (hi, lo) } else { (lo, hi) };
            *p = if opaque { 255 } else { a } << 24 | r << 16 | g << 8 | b;
        }
    }
}

/// block linear を、ふつうの行のならびに。GOB (512 バイト) は 64 バイト x 8 行で、その中は 16 バイトずつ決まった順
fn unblock(p: *const u8, pitch: usize, rows: usize, block: usize, out: &mut [u32], w: usize, h: usize) {
    let gobs = pitch / 64;
    // GOB を、メモリのならぶ順に読む (GPU のメモリは、続けて読むと速い)
    let mut gob = [0u128; 32];
    for by in 0..rows / block {
        for gx in 0..gobs.min((w * 4).div_ceil(64)) {
            for k in 0..block / 8 {
                let (x0, y0) = (gx * 64, by * block + k * 8);
                if y0 >= h {
                    break;
                }
                let at = (by * gobs * block / 8 + gx * block / 8 + k) * 512;
                unsafe { copy16(p.add(at), gob.as_mut_ptr() as *mut u8, 512) };
                for (i, v) in gob.iter().enumerate() {
                    let (dx, dy) = GOB[i];
                    let (x, y) = (x0 + dx as usize, y0 + dy as usize);
                    if y >= h || x >= w * 4 {
                        continue;
                    }
                    let n = (w * 4 - x).min(16) / 4;
                    for (j, o) in out[y * w + x / 4..][..n].iter_mut().enumerate() {
                        *o = (v >> (32 * j)) as u32;
                    }
                }
            }
        }
    }
}

/// GOB の中の、16 バイトのかたまり 32 こ の場所 (バイト, 行)
const GOB: [(u8, u8); 32] = gob_order();

const fn gob_order() -> [(u8, u8); 32] {
    let mut t = [(0, 0); 32];
    let mut i = 0;
    while i < 32 {
        // 下のビットから: y0 y1 x4 y2 x5 (Turing から)
        let (y0, y1, x4, y2, x5) = (i & 1, i >> 1 & 1, i >> 2 & 1, i >> 3 & 1, i >> 4);
        t[i] = ((x4 * 16 + x5 * 32) as u8, (y0 + y1 * 2 + y2 * 4) as u8);
        i += 1;
    }
    t
}

/// n バイト写す。GPU のメモリ (write combining の写像) は、ふつうに読むと 1 回ずつ取りにいっておそいので、
/// x86_64 では、まとめて読む命令で (p が 16 にそろっているとき)
unsafe fn copy16(p: *const u8, out: *mut u8, n: usize) {
    #[cfg(target_arch = "x86_64")]
    if p as usize % 16 == 0 && std::is_x86_feature_detected!("sse4.1") {
        return unsafe { stream(p, out, n) };
    }
    unsafe { std::ptr::copy_nonoverlapping(p, out, n) };
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
unsafe fn stream(p: *const u8, out: *mut u8, n: usize) {
    use std::arch::x86_64::*;
    for i in 0..n / 16 {
        unsafe { _mm_storeu_si128(out.add(i * 16) as *mut __m128i, _mm_stream_load_si128(p.add(i * 16) as *const __m128i)) };
    }
    let at = n / 16 * 16;
    unsafe { std::ptr::copy_nonoverlapping(p.add(at), out.add(at), n - at) };
}

pub struct Timeline {
    card: Rc<File>,
    handle: u32,
}

impl Timeline {
    /// クライアントの syncobj の fd から
    pub fn import(g: &Gpu, fd: OwnedFd) -> io::Result<Timeline> {
        let mut a = [0u8; 16];
        w32(&mut a, 8, fd.as_raw_fd() as u32);
        ioctl(g.file.as_raw_fd(), SYNCOBJ_FD_TO_HANDLE, &mut a)?;
        Ok(Timeline { card: g.file.clone(), handle: r32(&a, 0) })
    }

    /// 点 point が終わったか。まだなら、終わったら読める eventfd
    pub fn wait(&self, point: u64) -> Option<OwnedFd> {
        let (mut hs, mut ps) = ([self.handle], [point]);
        let mut a = [0u8; 40];
        w64(&mut a, 0, drm::addr(&mut hs));
        w64(&mut a, 8, drm::addr(&mut ps));
        w32(&mut a, 24, 1);
        w32(&mut a, 28, WAIT_FOR_SUBMIT);
        if ioctl(self.card.as_raw_fd(), SYNCOBJ_TIMELINE_WAIT, &mut a).is_ok() {
            return None;
        }
        self.eventfd(point).map_err(|e| eprintln!("aiwm: syncobj eventfd: {}", e)).ok()
    }

    fn eventfd(&self, point: u64) -> io::Result<OwnedFd> {
        let e = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if e < 0 {
            return Err(io::Error::last_os_error());
        }
        let e = unsafe { OwnedFd::from_raw_fd(e) };
        let mut a = [0u8; 24];
        w32(&mut a, 0, self.handle);
        w64(&mut a, 8, point);
        w32(&mut a, 16, e.as_raw_fd() as u32);
        ioctl(self.card.as_raw_fd(), SYNCOBJ_EVENTFD, &mut a)?;
        Ok(e)
    }

    /// 点 point まで進める (バッファを使い終わった)
    pub fn signal(&self, point: u64) {
        let (mut hs, mut ps) = ([self.handle], [point]);
        let mut a = [0u8; 24];
        w64(&mut a, 0, drm::addr(&mut hs));
        w64(&mut a, 8, drm::addr(&mut ps));
        w32(&mut a, 16, 1);
        if let Err(e) = ioctl(self.card.as_raw_fd(), SYNCOBJ_TIMELINE_SIGNAL, &mut a) {
            eprintln!("aiwm: syncobj signal: {}", e);
        }
    }
}

impl Drop for Timeline {
    fn drop(&mut self) {
        let mut a = [0u8; 8];
        w32(&mut a, 0, self.handle);
        let _ = ioctl(self.card.as_raw_fd(), SYNCOBJ_DESTROY, &mut a);
    }
}
