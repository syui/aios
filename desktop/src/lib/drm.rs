// DRM の KMS で画面に出す (Linux の include/uapi/drm/drm.h と drm_mode.h の ioctl。libdrm は使わない)。使うのは lib/fb.rs
//   card0 を開いて、はじめにつながっている connector を、いちばんよいモードで光らせる (MODE_ATOMIC、ALLOW_MODESET)。
//   出しかたは 2 つで、どちらかは装置が決める (DUMB_PREFER_SHADOW があるか):
//     じか    (virtio_gpu) 画面ぜんぶの dumb の BO 1 枚に描いて primary plane に映し、変わったところは DIRTYFB
//     めくる  (NVIDIA など、GPU のメモリから映すもの。CPU で読むとおそい) RAM の絵に描き、変わったところを 2 枚の BO の
//             うら側に写して、めくる (NONBLOCK と PAGE_FLIP_EVENT)。次の vblank で、ぜんぶいっしょに変わる。
//             窓の GPU のバッファ (lib/dma.rs) は写さず、primary plane にそのまま出せる (Layer)。そのとき描いた絵のほうは
//             上の overlay plane に移る (描く人は、窓のところを透明にあけておく)
//   カーソルは cursor plane に置き、動かすのは plane の CRTC_X と CRTC_Y だけ (下の窓を描きなおさない)
use crate::fb::Fb;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::rc::Rc;

const GET_CAP: u32 = 0xc010_640c;
const SET_CLIENT_CAP: u32 = 0x4010_640d;
const GETRESOURCES: u32 = 0xc040_64a0;
const GETENCODER: u32 = 0xc014_64a6;
const GETCONNECTOR: u32 = 0xc050_64a7;
const GETPROPERTY: u32 = 0xc040_64aa;
const GETPROPBLOB: u32 = 0xc010_64ac;
const RMFB: u32 = 0xc004_64af;
const DIRTYFB: u32 = 0xc018_64b1;
const CREATE_DUMB: u32 = 0xc020_64b2;
const MAP_DUMB: u32 = 0xc010_64b3;
const GETPLANERESOURCES: u32 = 0xc010_64b5;
const GETPLANE: u32 = 0xc020_64b6;
const ADDFB2: u32 = 0xc068_64b8;
const OBJ_GETPROPERTIES: u32 = 0xc020_64b9;
const ATOMIC: u32 = 0xc038_64bc;
const CREATEPROPBLOB: u32 = 0xc010_64bd;

const CAP_ATOMIC: u64 = 3;
const CAP_CURSOR_PLANE_HOTSPOT: u64 = 6;
const CAP_DUMB_PREFER_SHADOW: u64 = 4;
const CAP_CURSOR_WIDTH: u64 = 8;
const CAP_CURSOR_HEIGHT: u64 = 9;
/// MODE_ATOMIC の flags
const FLIP_EVENT: u32 = 1;
const NONBLOCK: u32 = 0x200;
const ALLOW_MODESET: u32 = 0x400;
const FB_MODIFIERS: u32 = 2;
/// read で来るできごと (drm_event)
const EVENT_FLIP_COMPLETE: u32 = 2;
const OBJ_CRTC: u32 = 0xcccc_cccc;
const OBJ_CONNECTOR: u32 = 0xc0c0_c0c0;
const OBJ_PLANE: u32 = 0xeeee_eeee;
const MODE_PREFERRED: u32 = 1 << 3;
const PLANE_OVERLAY: u64 = 0;
const PLANE_PRIMARY: u64 = 1;
const PLANE_CURSOR: u64 = 2;

pub const XRGB8888: u32 = fourcc(b"XR24");
pub const ARGB8888: u32 = fourcc(b"AR24");

pub const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}

/// 画面の四角 (x0, y0, x1, y1)
pub type Area = (i32, i32, i32, i32);

pub fn union(a: Option<Area>, b: Option<Area>) -> Option<Area> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))),
        (a, b) => a.or(b),
    }
}

pub fn ioctl(fd: RawFd, req: u32, a: &mut [u8]) -> io::Result<()> {
    loop {
        if unsafe { libc::ioctl(fd, req as _, a.as_mut_ptr()) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) {
            return Err(e);
        }
    }
}

pub fn r32(a: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(a[o..o + 4].try_into().unwrap())
}

pub fn w32(a: &mut [u8], o: usize, v: u32) {
    a[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn r64(a: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(a[o..o + 8].try_into().unwrap())
}

pub fn w64(a: &mut [u8], o: usize, v: u64) {
    a[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

pub fn addr<T>(v: &mut [T]) -> u64 {
    if v.is_empty() { 0 } else { v.as_mut_ptr() as u64 }
}

pub fn get_cap(fd: RawFd, cap: u64) -> Option<u64> {
    let mut a = [0u8; 16];
    w64(&mut a, 0, cap);
    ioctl(fd, GET_CAP, &mut a).ok().map(|_| r64(&a, 8))
}

fn client_cap(fd: RawFd, cap: u64, v: u64) -> io::Result<()> {
    let mut a = [0u8; 16];
    w64(&mut a, 0, cap);
    w64(&mut a, 8, v);
    ioctl(fd, SET_CLIENT_CAP, &mut a)
}

/// オブジェクトのプロパティ (名前、番号、いまの値)
struct Props(Vec<(String, u32, u64)>);

impl Props {
    fn read(fd: RawFd, obj: u32, typ: u32) -> io::Result<Props> {
        let mut a = [0u8; 32];
        w32(&mut a, 20, obj);
        w32(&mut a, 24, typ);
        ioctl(fd, OBJ_GETPROPERTIES, &mut a)?;
        let n = r32(&a, 16) as usize;
        let (mut ids, mut vals) = (vec![0u32; n], vec![0u64; n]);
        w64(&mut a, 0, addr(&mut ids));
        w64(&mut a, 8, addr(&mut vals));
        ioctl(fd, OBJ_GETPROPERTIES, &mut a)?;
        let n = n.min(r32(&a, 16) as usize);
        let mut out = vec![];
        for i in 0..n {
            let mut p = [0u8; 64];
            w32(&mut p, 16, ids[i]);
            ioctl(fd, GETPROPERTY, &mut p)?;
            let name = &p[24..56];
            let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            out.push((String::from_utf8_lossy(&name[..end]).into_owned(), ids[i], vals[i]));
        }
        Ok(Props(out))
    }

    fn id(&self, name: &str) -> io::Result<u32> {
        self.0.iter().find(|p| p.0 == name).map(|p| p.1).ok_or_else(|| io::Error::other(format!("no property {}", name)))
    }

    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|p| p.0 == name)
    }

    fn value(&self, name: &str) -> Option<u64> {
        self.0.iter().find(|p| p.0 == name).map(|p| p.2)
    }
}

struct Plane {
    id: u32,
    props: Props,
    formats: Vec<u32>,
}

/// MODE_ATOMIC の中身: (オブジェクト, プロパティ, 値)
type Set = Vec<(u32, u32, u64)>;

impl Plane {
    /// fb の src (画素) を、画面の dst に
    fn show(&self, set: &mut Set, crtc: u32, fb: u32, src: (u32, u32, u32, u32), dst: (i32, i32, u32, u32)) -> io::Result<()> {
        let s = |v: i32| v as i64 as u64;
        for (n, v) in [
            ("FB_ID", fb as u64),
            ("CRTC_ID", crtc as u64),
            ("SRC_X", (src.0 as u64) << 16),
            ("SRC_Y", (src.1 as u64) << 16),
            ("SRC_W", (src.2 as u64) << 16),
            ("SRC_H", (src.3 as u64) << 16),
            ("CRTC_X", s(dst.0)),
            ("CRTC_Y", s(dst.1)),
            ("CRTC_W", dst.2 as u64),
            ("CRTC_H", dst.3 as u64),
        ] {
            set.push((self.id, self.props.id(n)?, v));
        }
        Ok(())
    }

    fn hide(&self, set: &mut Set) -> io::Result<()> {
        set.push((self.id, self.props.id("FB_ID")?, 0));
        set.push((self.id, self.props.id("CRTC_ID")?, 0));
        Ok(())
    }
}

/// MODE_ATOMIC を 1 回 (オブジェクトごとにまとめて)
fn commit(fd: RawFd, flags: u32, set: &[(u32, u32, u64)]) -> io::Result<()> {
    let mut objs: Vec<u32> = vec![];
    for &(o, _, _) in set {
        if !objs.contains(&o) {
            objs.push(o);
        }
    }
    let (mut counts, mut ps, mut vs) = (vec![], vec![], vec![]);
    for &o in &objs {
        let mut n = 0u32;
        for &(o2, p, v) in set {
            if o2 == o {
                ps.push(p);
                vs.push(v);
                n += 1;
            }
        }
        counts.push(n);
    }
    let mut a = [0u8; 56];
    w32(&mut a, 0, flags);
    w32(&mut a, 4, objs.len() as u32);
    w64(&mut a, 8, addr(&mut objs));
    w64(&mut a, 16, addr(&mut counts));
    w64(&mut a, 24, addr(&mut ps));
    w64(&mut a, 32, addr(&mut vs));
    ioctl(fd, ATOMIC, &mut a)
}

/// GEM のハンドルに framebuffer をつくる。modifier が None なら、ならびは言わない (dumb)
pub fn add_fb(fd: RawFd, w: u32, h: u32, format: u32, handle: u32, pitch: u32, offset: u32, modifier: Option<u64>) -> io::Result<u32> {
    let mut f = [0u8; 104];
    w32(&mut f, 4, w);
    w32(&mut f, 8, h);
    w32(&mut f, 12, format);
    w32(&mut f, 20, handle);
    w32(&mut f, 36, pitch);
    w32(&mut f, 52, offset);
    if let Some(m) = modifier {
        w32(&mut f, 16, FB_MODIFIERS);
        w64(&mut f, 72, m);
    }
    ioctl(fd, ADDFB2, &mut f)?;
    Ok(r32(&f, 0))
}

pub fn rm_fb(fd: RawFd, fb: u32) {
    let _ = ioctl(fd, RMFB, &mut fb.to_le_bytes());
}

/// dumb の BO と、mmap した画素
struct Dumb {
    handle: u32,
    mem: *mut u32,
    len: usize,
    pitch: u32,
}

impl Dumb {
    fn new(fd: RawFd, w: u32, h: u32) -> io::Result<Dumb> {
        let mut a = [0u8; 32];
        w32(&mut a, 0, h);
        w32(&mut a, 4, w);
        w32(&mut a, 8, 32);
        ioctl(fd, CREATE_DUMB, &mut a)?;
        let (handle, pitch, size) = (r32(&a, 16), r32(&a, 20), r64(&a, 24) as usize);
        let mut m = [0u8; 16];
        w32(&mut m, 0, handle);
        ioctl(fd, MAP_DUMB, &mut m)?;
        let mem = unsafe { libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, r64(&m, 8) as libc::off_t) };
        if mem == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Dumb { handle, mem: mem as *mut u32, len: size, pitch })
    }

    fn fb(&self, fd: RawFd, w: u32, h: u32, format: u32) -> io::Result<u32> {
        add_fb(fd, w, h, format, self.handle, self.pitch, 0, None)
    }
}

/// 写さずに出す窓の GPU のバッファ: fb の src (画素) を、画面の dst に (大きさは同じ)
#[derive(Clone, Copy, PartialEq)]
pub struct Layer {
    pub fb: u32,
    pub src: (u32, u32),
    pub dst: (i32, i32, u32, u32),
}

/// めくった (PAGE_FLIP_EVENT): 時刻 (CLOCK_MONOTONIC の μs) と vblank の番号
#[derive(Clone, Copy)]
pub struct Flipped {
    pub us: u64,
    pub seq: u32,
}

/// めくる出しかた
struct Flip {
    bufs: [Dumb; 2],
    /// それぞれの framebuffer: primary むけ (XRGB) と overlay むけ (ARGB)
    fbs: [(u32, u32); 2],
    /// 映しているほうと、もういっぽうが遅れているところ
    front: usize,
    stale: Option<Area>,
    overlay: Option<Plane>,
    layer: Option<Layer>,
    /// めくっているとちゅう (できごとがまだ)
    busy: bool,
}

pub struct Drm {
    file: Rc<File>,
    crtc: u32,
    primary: Plane,
    size: (u32, u32),
    /// 1 秒にめくれる数の 1000 倍 (wl_output の refresh)
    pub refresh: u32,
    cursor: Option<Cursor>,
    out: Out,
}

enum Out {
    /// じか: 映している framebuffer
    Direct(u32),
    Flip(Box<Flip>),
}

struct Cursor {
    plane: Plane,
    fb: u32,
    mem: Dumb,
    w: usize,
    h: usize,
    hot: (i32, i32),
    /// 出すところ (まだか、消したなら None) と、まだ画面に伝えていないか
    at: Option<(i32, i32)>,
    moved: bool,
    shown: bool,
}

impl Drop for Dumb {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.mem as *mut _, self.len) };
    }
}

/// card0 を開いて、つながった connector のいちばんよいモードで画面ぜんぶの BO を映す
pub fn open() -> io::Result<Fb> {
    let file = Rc::new(OpenOptions::new().read(true).write(true).open("/dev/dri/card0")?);
    let fd = file.as_raw_fd();
    client_cap(fd, CAP_ATOMIC, 1)?;
    // 仮想の装置 (virtio_gpu) は、これを言えた人にだけ cursor plane を見せる
    let _ = client_cap(fd, CAP_CURSOR_PLANE_HOTSPOT, 1);
    let mut res = [0u8; 64];
    ioctl(fd, GETRESOURCES, &mut res)?;
    let (mut crtcs, mut conns) = (vec![0u32; r32(&res, 36) as usize], vec![0u32; r32(&res, 40) as usize]);
    let mut res = [0u8; 64];
    w64(&mut res, 8, addr(&mut crtcs));
    w64(&mut res, 16, addr(&mut conns));
    w32(&mut res, 36, crtcs.len() as u32);
    w32(&mut res, 40, conns.len() as u32);
    ioctl(fd, GETRESOURCES, &mut res)?;
    // つながった connector とそのモード (PREFERRED のもの、なければはじめのもの)
    let mut found = None;
    for &c in &conns {
        let mut a = [0u8; 80];
        w32(&mut a, 48, c);
        ioctl(fd, GETCONNECTOR, &mut a)?;
        if r32(&a, 60) != 1 || r32(&a, 32) == 0 {
            continue;
        }
        let (nm, ne) = (r32(&a, 32) as usize, r32(&a, 40) as usize);
        let mut modes = vec![0u8; nm * 68];
        let mut encs = vec![0u32; ne];
        let mut b = [0u8; 80];
        w64(&mut b, 0, addr(&mut encs));
        w64(&mut b, 8, addr(&mut modes));
        w32(&mut b, 32, nm as u32);
        w32(&mut b, 40, ne as u32);
        w32(&mut b, 48, c);
        ioctl(fd, GETCONNECTOR, &mut b)?;
        let nm = nm.min(r32(&b, 32) as usize);
        if nm == 0 {
            continue;
        }
        let pick = (0..nm).find(|&i| r32(&modes[i * 68..], 32) & MODE_PREFERRED != 0).unwrap_or(0);
        let enc = if r32(&b, 44) != 0 { r32(&b, 44) } else { encs.first().copied().unwrap_or(0) };
        found = Some((c, modes[pick * 68..pick * 68 + 68].to_vec(), enc));
        break;
    }
    let (conn, mut mode, enc) = found.ok_or_else(|| io::Error::other("no connected connector"))?;
    // encoder がつながる crtc
    let mut e = [0u8; 20];
    w32(&mut e, 0, enc);
    ioctl(fd, GETENCODER, &mut e)?;
    let ci = match crtcs.iter().position(|&c| c == r32(&e, 8)) {
        Some(i) => i,
        None => (0..crtcs.len()).find(|&i| r32(&e, 12) & (1 << i) != 0).ok_or_else(|| io::Error::other("no crtc"))?,
    };
    let crtc = crtcs[ci];
    let (primary, overlay, cursor) = planes(fd, ci)?;
    let primary = primary.ok_or_else(|| io::Error::other("no primary plane"))?;
    let m16 = |o: usize| u16::from_le_bytes([mode[o], mode[o + 1]]) as u32;
    let (w, h, total) = (m16(4), m16(14), m16(10) as u64 * m16(20) as u64);
    // clock は kHz: 1 秒の数の 1000 倍
    let refresh = if total == 0 { 60_000 } else { (r32(&mode, 0) as u64 * 1_000_000 / total) as u32 };
    let mut b = [0u8; 16];
    w64(&mut b, 0, addr(&mut mode));
    w32(&mut b, 8, 68);
    ioctl(fd, CREATEPROPBLOB, &mut b)?;
    let blob = r32(&b, 12);
    let (cp, rp) = (Props::read(fd, conn, OBJ_CONNECTOR)?, Props::read(fd, crtc, OBJ_CRTC)?);
    let mut set = vec![(conn, cp.id("CRTC_ID")?, crtc as u64), (crtc, rp.id("ACTIVE")?, 1), (crtc, rp.id("MODE_ID")?, blob as u64)];
    // RAM の絵に描いて写すか (装置がそうしてほしいと言うとき)
    let shadow = get_cap(fd, CAP_DUMB_PREFER_SHADOW) == Some(1);
    let first = Dumb::new(fd, w, h)?;
    let xrgb = first.fb(fd, w, h, XRGB8888)?;
    primary.show(&mut set, crtc, xrgb, (0, 0, w, h), (0, 0, w, h))?;
    // ほかの plane は、はじめは消しておく (前に使った人のものが残っていれば)
    if let Some(o) = overlay.as_ref().filter(|_| shadow) {
        o.hide(&mut set)?;
    }
    let cursor = match cursor {
        Some(p) if p.hide(&mut set).is_ok() => {
            let cw = get_cap(fd, CAP_CURSOR_WIDTH).unwrap_or(64).clamp(1, 256) as u32;
            let ch = get_cap(fd, CAP_CURSOR_HEIGHT).unwrap_or(64).clamp(1, 256) as u32;
            let mem = Dumb::new(fd, cw, ch).and_then(|d| Ok((d.fb(fd, cw, ch, ARGB8888)?, d)));
            mem.ok().map(|(fb, mem)| Cursor { plane: p, fb, mem, w: cw as usize, h: ch as usize, hot: (0, 0), at: None, moved: false, shown: false })
        }
        _ => None,
    };
    commit(fd, ALLOW_MODESET, &set)?;
    let (mem, len, stride, out);
    if shadow {
        let second = Dumb::new(fd, w, h)?;
        let argb = |d: &Dumb| if overlay.is_some() { d.fb(fd, w, h, ARGB8888) } else { Ok(0) };
        let fbs = [(xrgb, argb(&first)?), (second.fb(fd, w, h, XRGB8888)?, argb(&second)?)];
        len = w as usize * h as usize * 4;
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        mem = p as *mut u32;
        stride = w as usize;
        let all = Some((0, 0, w as i32, h as i32));
        out = Out::Flip(Box::new(Flip { bufs: [first, second], fbs, front: 0, stale: all, overlay, layer: None, busy: false }));
    } else {
        (mem, len, stride) = (first.mem, first.len, first.pitch as usize / 4);
        // 画素は Fb が持つ
        std::mem::forget(first);
        out = Out::Direct(xrgb);
    }
    let drm = Drm { file, crtc, primary, size: (w, h), refresh, cursor, out };
    Ok(Fb::with_drm(drm, mem, len, (w as usize, h as usize), stride))
}

/// crtc (の何番目) に使える primary、overlay、cursor の plane。overlay は、透ける絵を primary の上に出せるもの
fn planes(fd: RawFd, ci: usize) -> io::Result<(Option<Plane>, Option<Plane>, Option<Plane>)> {
    let mut pr = [0u8; 16];
    ioctl(fd, GETPLANERESOURCES, &mut pr)?;
    let mut ids = vec![0u32; r32(&pr, 8) as usize];
    w64(&mut pr, 0, addr(&mut ids));
    ioctl(fd, GETPLANERESOURCES, &mut pr)?;
    let (mut primary, mut overlay, mut cursor) = (None::<Plane>, None::<Plane>, None::<Plane>);
    for &id in &ids {
        let mut a = [0u8; 32];
        w32(&mut a, 0, id);
        ioctl(fd, GETPLANE, &mut a)?;
        if r32(&a, 12) & (1 << ci) == 0 {
            continue;
        }
        let mut formats = vec![0u32; r32(&a, 20) as usize];
        w64(&mut a, 24, addr(&mut formats));
        ioctl(fd, GETPLANE, &mut a)?;
        let p = Plane { id, props: Props::read(fd, id, OBJ_PLANE)?, formats };
        match p.props.value("type") {
            Some(PLANE_PRIMARY) if primary.is_none() => primary = Some(p),
            Some(PLANE_CURSOR) if cursor.is_none() => cursor = Some(p),
            Some(PLANE_OVERLAY) if overlay.is_none() && p.formats.contains(&ARGB8888) => overlay = Some(p),
            _ => {}
        }
    }
    // 重なる順を言う装置なら、overlay が上であること
    if let (Some(o), Some(p)) = (&overlay, &primary)
        && let (Some(a), Some(b)) = (o.props.value("zpos"), p.props.value("zpos"))
        && a <= b
    {
        overlay = None;
    }
    Ok((primary, overlay, cursor))
}

impl Drm {
    fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    pub fn file(&self) -> Rc<File> {
        self.file.clone()
    }

    pub fn has_cursor(&self) -> bool {
        self.cursor.is_some()
    }

    /// めくる出しかたか
    pub fn flips(&self) -> bool {
        matches!(self.out, Out::Flip(_))
    }

    /// 窓の GPU のバッファを、そのまま出せるか
    pub fn layers(&self) -> bool {
        matches!(&self.out, Out::Flip(f) if f.overlay.is_some())
    }

    /// めくっているとちゅうか
    pub fn busy(&self) -> bool {
        matches!(&self.out, Out::Flip(f) if f.busy)
    }

    /// primary plane が映せる形とならび (IN_FORMATS の blob: drm_format_modifier_blob)
    pub fn formats(&self) -> Vec<(u32, u64)> {
        let Some(id) = self.primary.props.value("IN_FORMATS").filter(|&v| v != 0) else { return vec![] };
        let mut a = [0u8; 16];
        w32(&mut a, 0, id as u32);
        if ioctl(self.fd(), GETPROPBLOB, &mut a).is_err() {
            return vec![];
        }
        let mut b = vec![0u8; r32(&a, 4) as usize];
        w64(&mut a, 8, addr(&mut b));
        if b.len() < 24 || ioctl(self.fd(), GETPROPBLOB, &mut a).is_err() {
            return vec![];
        }
        let (nf, fo, nm, mo) = (r32(&b, 8) as usize, r32(&b, 12) as usize, r32(&b, 16) as usize, r32(&b, 20) as usize);
        if b.len() < fo + nf * 4 || b.len() < mo + nm * 24 {
            return vec![];
        }
        let mut out = vec![];
        for m in b[mo..mo + nm * 24].chunks(24) {
            let (mask, first) = (r64(m, 0), r32(m, 8) as usize);
            out.extend((0..64).filter(|i| mask & 1 << i != 0 && first + i < nf).map(|i| (r32(&b, fo + (first + i) * 4), r64(m, 16))));
        }
        out
    }

    /// 変わった四角を画面へ (None なら画面ぜんぶ)。じか のときだけ
    pub fn dirty(&self, r: Option<(u16, u16, u16, u16)>) {
        let Out::Direct(fb) = &self.out else { return };
        let mut clip = [0u8; 8];
        let mut a = [0u8; 24];
        w32(&mut a, 0, *fb);
        if let Some((x0, y0, x1, y1)) = r {
            for (i, v) in [x0, y0, x1, y1].into_iter().enumerate() {
                clip[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
            }
            w32(&mut a, 12, 1);
            w64(&mut a, 16, clip.as_mut_ptr() as u64);
        }
        let _ = ioctl(self.fd(), DIRTYFB, &mut a);
    }

    /// めくる: 描いた絵 px (1 行は画面の幅) の変わったところ dirty と、窓のバッファ layer と、カーソル。次の vblank で出て、
    /// できごと (events) が来る。だめなら (layer を映せないなど) 何も変わらない
    pub fn flip(&mut self, px: &[u32], dirty: Option<Area>, layer: Option<Layer>) -> io::Result<()> {
        let (fd, crtc, (w, h)) = (self.fd(), self.crtc, self.size);
        let Out::Flip(f) = &mut self.out else { return Ok(()) };
        let mut set = vec![];
        // 絵が変わったか、出す plane が変わる (窓のバッファが出る、なくなる)
        let moved = layer.is_some() != f.layer.is_some();
        let back = if dirty.is_some() { 1 - f.front } else { f.front };
        if let Some(d) = dirty {
            let (x0, y0, x1, y1) = union(Some(d), f.stale).unwrap();
            let b = &f.bufs[back];
            let pitch = b.pitch as usize / 4;
            let out = unsafe { std::slice::from_raw_parts_mut(b.mem, b.len / 4) };
            for y in y0 as usize..y1 as usize {
                let (a, n) = (y * pitch + x0 as usize, (x1 - x0) as usize);
                out[a..a + n].copy_from_slice(&px[y * w as usize + x0 as usize..][..n]);
            }
        }
        if dirty.is_some() || moved {
            let (full, at) = ((0, 0, w, h), (0, 0, w, h));
            match (&layer, &f.overlay) {
                (Some(_), Some(o)) => o.show(&mut set, crtc, f.fbs[back].1, full, at)?,
                _ => {
                    self.primary.show(&mut set, crtc, f.fbs[back].0, full, at)?;
                    if let Some(o) = f.overlay.as_ref().filter(|_| moved) {
                        o.hide(&mut set)?;
                    }
                }
            }
        }
        if let Some(l) = layer {
            self.primary.show(&mut set, crtc, l.fb, (l.src.0, l.src.1, l.dst.2, l.dst.3), l.dst)?;
        }
        let cur = self.cursor.as_ref().filter(|c| c.moved);
        if let Some(c) = cur {
            c.place(crtc, &mut set);
        }
        if set.is_empty() {
            // frame コールバックだけ: 次の vblank を待つのに、いまの plane をもう一度
            let (p, fb) = (&self.primary, f.fbs[f.front].0);
            set.push((p.id, p.props.id("FB_ID")?, fb as u64));
        }
        if let Err(e) = commit(fd, NONBLOCK | FLIP_EVENT, &set) {
            // うら側には、もう写した。映しているほうとのちがいは残る
            f.stale = union(f.stale, dirty);
            return Err(e);
        }
        if let Some(d) = dirty {
            f.stale = Some(d);
            f.front = back;
        }
        f.layer = layer;
        f.busy = true;
        if let Some(c) = self.cursor.as_mut().filter(|c| c.moved) {
            c.moved = false;
            c.shown = c.at.is_some();
        }
        Ok(())
    }

    /// できごとを読む (poll で読めるとき): めくり終わっていれば、その時刻
    pub fn events(&mut self) -> Option<Flipped> {
        let mut b = [0u8; 1024];
        let n = unsafe { libc::read(self.fd(), b.as_mut_ptr() as *mut _, b.len()) };
        let (mut at, mut out) = (0, None);
        while n > 0 && at + 32 <= n as usize {
            let len = r32(&b, at + 4) as usize;
            if r32(&b, at) == EVENT_FLIP_COMPLETE {
                out = Some(Flipped { us: r32(&b, at + 16) as u64 * 1_000_000 + r32(&b, at + 20) as u64, seq: r32(&b, at + 24) });
            }
            at += len.max(8);
        }
        if out.is_some()
            && let Out::Flip(f) = &mut self.out
        {
            f.busy = false;
        }
        out
    }

    /// カーソルが動いて、まだ伝えていない (めくる ときは flip がいっしょに伝える)
    pub fn cursor_moved(&self) -> bool {
        self.cursor.as_ref().is_some_and(|c| c.moved)
    }

    pub fn set_cursor(&mut self, img: &[u32], w: usize, h: usize, hot: (i32, i32)) {
        let fd = self.file.as_raw_fd();
        let Some(c) = self.cursor.as_mut() else { return };
        let px = unsafe { std::slice::from_raw_parts_mut(c.mem.mem, c.mem.len / 4) };
        let stride = c.mem.pitch as usize / 4;
        for y in 0..c.h {
            for x in 0..c.w {
                px[y * stride + x] = if x < w && y < h { img.get(y * w + x).copied().unwrap_or(0) } else { 0 };
            }
        }
        c.hot = (hot.0.clamp(0, c.w as i32 - 1), hot.1.clamp(0, c.h as i32 - 1));
        // 同じ framebuffer のままでは絵を送りなおさない (virtio_gpu の cursor plane) ので、いったん外す
        if c.shown {
            let mut set = vec![];
            if c.plane.hide(&mut set).is_ok() {
                let _ = commit(fd, 0, &set);
            }
            c.shown = false;
        }
    }

    pub fn move_cursor(&mut self, x: i32, y: i32) {
        self.put_cursor(Some((x, y)));
    }

    /// 消す (次の move_cursor でまた出る)
    pub fn hide_cursor(&mut self) {
        self.put_cursor(None);
    }

    fn put_cursor(&mut self, at: Option<(i32, i32)>) {
        let (fd, crtc, flips) = (self.fd(), self.crtc, self.flips());
        let Some(c) = self.cursor.as_mut() else { return };
        (c.at, c.moved) = (at, true);
        if flips {
            return;
        }
        let mut set = vec![];
        c.place(crtc, &mut set);
        c.moved = false;
        match commit(fd, 0, &set) {
            Ok(()) => c.shown = at.is_some(),
            Err(e) if std::env::var_os("AIWM_DEBUG").is_some() => eprintln!("aiwm: cursor plane: {}", e),
            Err(_) => {}
        }
    }
}

impl Cursor {
    /// 置くところ (もう出ていれば場所だけ。消したのなら外す)
    fn place(&self, crtc: u32, set: &mut Set) {
        let Some((x, y)) = self.at else {
            if self.shown {
                let _ = self.plane.hide(set);
            }
            return;
        };
        let (at, p) = ((x - self.hot.0, y - self.hot.1), &self.plane);
        if self.shown {
            for (n, v) in [("CRTC_X", at.0), ("CRTC_Y", at.1)] {
                set.extend(p.props.id(n).ok().map(|i| (p.id, i, v as i64 as u64)));
            }
            return;
        }
        let (w, h) = (self.w as u32, self.h as u32);
        let _ = p.show(set, crtc, self.fb, (0, 0, w, h), (at.0, at.1, w, h));
        if p.props.has("HOTSPOT_X") && p.props.has("HOTSPOT_Y") {
            for (n, v) in [("HOTSPOT_X", self.hot.0), ("HOTSPOT_Y", self.hot.1)] {
                set.extend(p.props.id(n).ok().map(|i| (p.id, i, v as u64)));
            }
        }
    }
}
