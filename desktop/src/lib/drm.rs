// DRM の KMS で画面に出す (Linux の include/uapi/drm/drm.h と drm_mode.h の ioctl。libdrm は使わない)。使うのは lib/fb.rs
//   card0 を開いて、つながっている connector をみな、いちばんよいモード (か設定の output のもの) で光らせる (MODE_ATOMIC、
//   ALLOW_MODESET)。モニターが 2 枚以上なら、みんなが入る大きな絵 1 枚に描き、それぞれ (Head) が自分のところを映す。
//   出しかたは 2 つで、どちらかは装置が決める (DUMB_PREFER_SHADOW があるか):
//     じか    (virtio_gpu) 画面ぜんぶの dumb の BO 1 枚に描いて primary plane に映し、変わったところは DIRTYFB
//     めくる  (NVIDIA など、GPU のメモリから映すもの。CPU で読むとおそい) RAM の絵に描き、変わったところを、モニターごとに
//             2 枚ある BO のうら側に写して、めくる (NONBLOCK と PAGE_FLIP_EVENT)。次の vblank で、そのモニターの
//             ぜんぶがいっしょに変わる。モニターどうしは、べつべつにめくる。
//             窓の GPU のバッファ (lib/dma.rs) は写さず、primary plane にそのまま出せる (Layer)。そのとき描いた絵のほうは
//             上の overlay plane に移る (描く人は、窓のところを透明にあけておく)
//   カーソルは cursor plane に置き、動かすのは plane の CRTC_X と CRTC_Y だけ (下の窓を描きなおさない)
use crate::config::Monitor;
use crate::fb::{Fb, Screen};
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
    /// 映しているほうと、もういっぽうが遅れているところ (モニターの中の四角)
    front: usize,
    stale: Option<Area>,
    overlay: Option<Plane>,
    layer: Option<Layer>,
    /// めくっているとちゅう (できごとがまだ)
    busy: bool,
}

/// 映しているモニター 1 枚
struct Head {
    crtc: u32,
    primary: Plane,
    pointer: Option<Pointer>,
    /// 絵の中の左上と、大きさ
    at: (i32, i32),
    size: (u32, u32),
    /// めくる出しかたのとき
    flip: Option<Flip>,
}

pub struct Drm {
    file: Rc<File>,
    heads: Vec<Head>,
    /// 絵の 1 行の画素
    stride: usize,
    /// じか: 映している framebuffer
    direct: u32,
    cursor: Option<Cursor>,
}

/// カーソルの絵 (どのモニターにも同じもの)
struct Cursor {
    fb: u32,
    mem: Dumb,
    w: usize,
    h: usize,
    hot: (i32, i32),
}

/// モニターの cursor plane
struct Pointer {
    plane: Plane,
    /// 出すところ (まだか、消したか、ほかのモニターにあるなら None) と、まだ画面に伝えていないか
    at: Option<(i32, i32)>,
    moved: bool,
    shown: bool,
}

impl Drop for Dumb {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.mem as *mut _, self.len) };
    }
}

/// つながっているモニター
struct Found {
    conn: u32,
    name: String,
    mode: Vec<u8>,
    /// つなげる crtc (の何番目)。いまつながっているものが先
    crtcs: Vec<usize>,
    at: Option<(i32, i32)>,
}

impl Found {
    fn num(&self, o: usize) -> u32 {
        u16::from_le_bytes([self.mode[o], self.mode[o + 1]]) as u32
    }

    fn size(&self) -> (i32, i32) {
        (self.num(4) as i32, self.num(14) as i32)
    }
}

/// モードの、1 秒の数の 1000 倍 (clock は kHz)
fn refresh(m: &[u8]) -> u32 {
    let n = |o: usize| u16::from_le_bytes([m[o], m[o + 1]]) as u64;
    let total = n(10) * n(20);
    if total == 0 { 60_000 } else { (r32(m, 0) as u64 * 1_000_000 / total) as u32 }
}

/// connector の名前 (Linux の drm_connector の、sway の output と同じもの)
fn conn_name(typ: u32, n: u32) -> String {
    const NAMES: [&str; 21] =
        ["Unknown", "VGA", "DVI-I", "DVI-D", "DVI-A", "Composite", "SVIDEO", "LVDS", "Component", "DIN", "DP", "HDMI-A", "HDMI-B", "TV", "eDP", "Virtual", "DSI", "DPI", "Writeback", "SPI", "USB"];
    format!("{}-{}", NAMES.get(typ as usize).unwrap_or(&NAMES[0]), n)
}

/// card0 を開いて、つながっているモニターをみな映す
pub fn open(conf: &[Monitor]) -> io::Result<Fb> {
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
    let mut found = vec![];
    for &c in &conns {
        found.extend(monitor(fd, c, &crtcs, conf)?);
    }
    // 設定でみな消していても、1 枚は映す
    if found.is_empty() {
        for &c in &conns {
            found.extend(monitor(fd, c, &crtcs, &[])?);
        }
        found.truncate(1);
    }
    arrange(&mut found);
    // いっしょに映せなければ (crtc や帯域が足りない)、うしろのものからあきらめる
    loop {
        match light(&file, &crtcs, &conns, &found) {
            Err(e) if found.len() > 1 => eprintln!("aiwm: {}: {} (leaving it dark)", found.pop().unwrap().name, e),
            r => return r,
        }
    }
}

/// connector c がつながっていれば、そのモード (設定の mode、なければ PREFERRED、なければはじめのもの) と、つなげる crtc
fn monitor(fd: RawFd, c: u32, crtcs: &[u32], conf: &[Monitor]) -> io::Result<Option<Found>> {
    let mut a = [0u8; 80];
    w32(&mut a, 48, c);
    ioctl(fd, GETCONNECTOR, &mut a)?;
    if r32(&a, 60) != 1 || r32(&a, 32) == 0 {
        return Ok(None);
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
    let (name, nm) = (conn_name(r32(&b, 52), r32(&b, 56)), nm.min(r32(&b, 32) as usize));
    let mine = conf.iter().find(|m| m.name == name);
    if nm == 0 || mine.is_some_and(|m| m.off) {
        return Ok(None);
    }
    let all: Vec<&[u8]> = modes.chunks(68).take(nm).collect();
    let best = all.iter().copied().find(|m| r32(m, 32) & MODE_PREFERRED != 0).unwrap_or(all[0]);
    let mode = match mine.and_then(|m| m.mode) {
        Some((w, h, hz)) => {
            let size = |m: &[u8]| (u16::from_le_bytes([m[4], m[5]]) as u32, u16::from_le_bytes([m[14], m[15]]) as u32);
            // Hz を書いていなければ、いちばん速いもの
            let far = |m: &[u8]| (refresh(m) as i64 - hz.map_or(i32::MAX as i64, |z| (z * 1000.0) as i64)).abs();
            let m = all.iter().copied().filter(|m| size(m) == (w, h)).min_by_key(|m| far(m));
            if m.is_none() {
                eprintln!("aiwm: {}: no mode {}x{}", name, w, h);
            }
            m.unwrap_or(best)
        }
        None => best,
    };
    // いまの encoder の crtc を先に
    let now = r32(&b, 44);
    let mut can: Vec<usize> = vec![];
    for e in std::iter::once(now).filter(|&e| e != 0).chain(encs) {
        let mut a = [0u8; 20];
        w32(&mut a, 0, e);
        ioctl(fd, GETENCODER, &mut a)?;
        let (cur, mask) = (r32(&a, 8), r32(&a, 12));
        can.extend(crtcs.iter().position(|&c| c == cur));
        can.extend((0..crtcs.len()).filter(|i| mask >> i & 1 != 0));
    }
    Ok(Some(Found { conn: c, name, mode: mode.to_vec(), crtcs: can, at: mine.and_then(|m| m.at) }))
}

/// モニターを置くところ: 設定の position か、なければ 0 0 (ふさがっていれば、ほかのものの右)。主 (0 0 のもの、なければ
/// はじめのもの) を先頭にして、左上のはしを 0 0 にそろえる
fn arrange(found: &mut [Found]) {
    for i in 0..found.len() {
        if found[i].at.is_none() {
            let (w, h) = found[i].size();
            let put: Vec<Area> = found.iter().filter_map(|f| f.at.map(|(x, y)| (x, y, x + f.size().0, y + f.size().1))).collect();
            let free = !put.iter().any(|r| r.0 < w && r.1 < h && r.2 > 0 && r.3 > 0);
            found[i].at = Some((if free { 0 } else { put.iter().map(|r| r.2).max().unwrap_or(0) }, 0));
        }
    }
    found.sort_by_key(|f| f.at != Some((0, 0)));
    let at = |f: &Found| f.at.unwrap_or_default();
    let (x, y) = (found.iter().map(|f| at(f).0).min().unwrap_or(0), found.iter().map(|f| at(f).1).min().unwrap_or(0));
    for f in found.iter_mut() {
        f.at = Some((at(f).0 - x, at(f).1 - y));
    }
}

/// found をみな、いっしょに光らせる
fn light(file: &Rc<File>, crtcs: &[u32], conns: &[u32], found: &[Found]) -> io::Result<Fb> {
    let fd = file.as_raw_fd();
    let (w, h) = found.iter().fold((0, 0), |m: (i32, i32), f| (m.0.max(f.at.unwrap().0 + f.size().0), m.1.max(f.at.unwrap().1 + f.size().1)));
    let (w, h) = (w as u32, h as u32);
    // RAM の絵に描いて写すか (装置がそうしてほしいと言うとき。AIWM_SHADOW=1 はためすため)
    let shadow = get_cap(fd, CAP_DUMB_PREFER_SHADOW) == Some(1) || std::env::var_os("AIWM_SHADOW").is_some();
    let one = if shadow { None } else { Some(Dumb::new(fd, w, h)?) };
    let direct = one.as_ref().map_or(Ok(0), |d| d.fb(fd, w, h, XRGB8888))?;
    let (mut set, mut heads, mut screens, mut used): (Set, Vec<Head>, Vec<Screen>, Vec<usize>) = (vec![], vec![], vec![], vec![]);
    for f in found {
        let ci = f.crtcs.iter().copied().find(|c| !used.contains(c)).ok_or_else(|| io::Error::other("no free crtc"))?;
        used.push(ci);
        let crtc = crtcs[ci];
        let (primary, overlay, cursor) = planes(fd, ci)?;
        let primary = primary.ok_or_else(|| io::Error::other("no primary plane"))?;
        let (at, size) = (f.at.unwrap(), (f.size().0 as u32, f.size().1 as u32));
        let mut mode = f.mode.clone();
        let mut b = [0u8; 16];
        w64(&mut b, 0, addr(&mut mode));
        w32(&mut b, 8, 68);
        ioctl(fd, CREATEPROPBLOB, &mut b)?;
        let (cp, rp) = (Props::read(fd, f.conn, OBJ_CONNECTOR)?, Props::read(fd, crtc, OBJ_CRTC)?);
        set.extend([(f.conn, cp.id("CRTC_ID")?, crtc as u64), (crtc, rp.id("ACTIVE")?, 1), (crtc, rp.id("MODE_ID")?, r32(&b, 12) as u64)]);
        let flip = if shadow {
            let bufs = [Dumb::new(fd, size.0, size.1)?, Dumb::new(fd, size.0, size.1)?];
            let fbs = |d: &Dumb| Ok::<_, io::Error>((d.fb(fd, size.0, size.1, XRGB8888)?, if overlay.is_some() { d.fb(fd, size.0, size.1, ARGB8888)? } else { 0 }));
            let fbs = [fbs(&bufs[0])?, fbs(&bufs[1])?];
            // 窓のバッファを出すまで、overlay は消しておく (前に使った人のものが残っていれば)
            if let Some(o) = &overlay {
                o.hide(&mut set)?;
            }
            primary.show(&mut set, crtc, fbs[0].0, (0, 0, size.0, size.1), (0, 0, size.0, size.1))?;
            Some(Flip { bufs, fbs, front: 0, stale: Some((0, 0, size.0 as i32, size.1 as i32)), overlay, layer: None, busy: false })
        } else {
            primary.show(&mut set, crtc, direct, (at.0 as u32, at.1 as u32, size.0, size.1), (0, 0, size.0, size.1))?;
            None
        };
        let pointer = cursor.filter(|p| p.hide(&mut set).is_ok()).map(|plane| Pointer { plane, at: None, moved: false, shown: false });
        heads.push(Head { crtc, primary, pointer, at, size, flip });
        screens.push(Screen { name: f.name.clone(), at, size: f.size(), refresh: refresh(&f.mode) });
    }
    dark(fd, crtcs, conns, &heads, found, &mut set)?;
    // カーソルを画面の側に出すのは、どのモニターにも出せるとき
    let cursor = if heads.iter().all(|h| h.pointer.is_some()) {
        let cw = get_cap(fd, CAP_CURSOR_WIDTH).unwrap_or(64).clamp(1, 256) as u32;
        let ch = get_cap(fd, CAP_CURSOR_HEIGHT).unwrap_or(64).clamp(1, 256) as u32;
        let mem = Dumb::new(fd, cw, ch).and_then(|d| Ok((d.fb(fd, cw, ch, ARGB8888)?, d)));
        mem.ok().map(|(fb, mem)| Cursor { fb, mem, w: cw as usize, h: ch as usize, hot: (0, 0) })
    } else {
        None
    };
    commit(fd, ALLOW_MODESET, &set)?;
    let (mem, len, stride) = match one {
        Some(d) => {
            let v = (d.mem, d.len, d.pitch as usize / 4);
            // 画素は Fb が持つ
            std::mem::forget(d);
            v
        }
        None => {
            let len = w as usize * h as usize * 4;
            let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
            if p == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            (p as *mut u32, len, w as usize)
        }
    };
    let drm = Drm { file: file.clone(), heads, stride, direct, cursor };
    Ok(Fb::with_drm(drm, screens, mem, len, (w as usize, h as usize), stride))
}

/// 使わない crtc を、映していればとめる (設定で消したモニターや、前の人のもの)
fn dark(fd: RawFd, crtcs: &[u32], conns: &[u32], heads: &[Head], found: &[Found], set: &mut Set) -> io::Result<()> {
    let mut off = vec![];
    for &c in crtcs.iter().filter(|c| !heads.iter().any(|h| h.crtc == **c)) {
        let p = Props::read(fd, c, OBJ_CRTC)?;
        if p.value("MODE_ID").is_some_and(|v| v != 0) {
            set.extend([(c, p.id("ACTIVE")?, 0), (c, p.id("MODE_ID")?, 0)]);
            off.push(c);
        }
    }
    for &c in conns.iter().filter(|c| !off.is_empty() && !found.iter().any(|f| f.conn == **c)) {
        let p = Props::read(fd, c, OBJ_CONNECTOR)?;
        if p.value("CRTC_ID").is_some_and(|v| off.contains(&(v as u32))) {
            set.push((c, p.id("CRTC_ID")?, 0));
        }
    }
    for &c in &off {
        let (a, b, d) = planes(fd, crtcs.iter().position(|x| *x == c).unwrap())?;
        for p in [a, b, d].into_iter().flatten().filter(|p| p.props.value("CRTC_ID") == Some(c as u64)) {
            p.hide(set)?;
        }
    }
    Ok(())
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
        self.direct == 0
    }

    /// 窓の GPU のバッファを、そのまま出せるか
    pub fn layers(&self) -> bool {
        self.heads.iter().all(|h| h.flip.as_ref().is_some_and(|f| f.overlay.is_some()))
    }

    /// モニター i が、めくっているとちゅうか
    pub fn busy(&self, i: usize) -> bool {
        self.heads[i].flip.as_ref().is_some_and(|f| f.busy)
    }

    /// primary plane が映せる形とならび (IN_FORMATS の blob: drm_format_modifier_blob)
    pub fn formats(&self) -> Vec<(u32, u64)> {
        let Some(id) = self.heads[0].primary.props.value("IN_FORMATS").filter(|&v| v != 0) else { return vec![] };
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
        if self.direct == 0 {
            return;
        }
        let mut clip = [0u8; 8];
        let mut a = [0u8; 24];
        w32(&mut a, 0, self.direct);
        if let Some((x0, y0, x1, y1)) = r {
            for (i, v) in [x0, y0, x1, y1].into_iter().enumerate() {
                clip[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
            }
            w32(&mut a, 12, 1);
            w64(&mut a, 16, clip.as_mut_ptr() as u64);
        }
        let _ = ioctl(self.fd(), DIRTYFB, &mut a);
    }

    /// モニター i をめくる: 描いた絵 px の変わったところ dirty と、窓のバッファ layer (どちらも、絵ぜんぶの中の場所) と、
    /// カーソル。次の vblank で出て、できごと (events) が来る。だめなら (layer を映せないなど) 何も変わらない
    pub fn flip(&mut self, i: usize, px: &[u32], dirty: Option<Area>, layer: Option<Layer>) -> io::Result<()> {
        let (fd, stride) = (self.fd(), self.stride);
        let h = &mut self.heads[i];
        let (crtc, (ox, oy), (w, hh)) = (h.crtc, h.at, h.size);
        let Some(f) = h.flip.as_mut() else { return Ok(()) };
        // ここからは、モニターの中の場所で
        let dirty = dirty.map(|d| (d.0 - ox, d.1 - oy, d.2 - ox, d.3 - oy));
        let layer = layer.map(|l| Layer { dst: (l.dst.0 - ox, l.dst.1 - oy, l.dst.2, l.dst.3), ..l });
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
                out[a..a + n].copy_from_slice(&px[(y + oy as usize) * stride + (x0 + ox) as usize..][..n]);
            }
        }
        if dirty.is_some() || moved {
            let (full, at) = ((0, 0, w, hh), (0, 0, w, hh));
            match (&layer, &f.overlay) {
                (Some(_), Some(o)) => o.show(&mut set, crtc, f.fbs[back].1, full, at)?,
                _ => {
                    h.primary.show(&mut set, crtc, f.fbs[back].0, full, at)?;
                    if let Some(o) = f.overlay.as_ref().filter(|_| moved) {
                        o.hide(&mut set)?;
                    }
                }
            }
        }
        if let Some(l) = layer {
            h.primary.show(&mut set, crtc, l.fb, (l.src.0, l.src.1, l.dst.2, l.dst.3), l.dst)?;
        }
        if let (Some(p), Some(c)) = (h.pointer.as_ref().filter(|p| p.moved), &self.cursor) {
            p.place(c, crtc, &mut set);
        }
        if set.is_empty() {
            // frame コールバックだけ: 次の vblank を待つのに、いまの plane をもう一度
            let (p, fb) = (&h.primary, f.fbs[f.front].0);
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
        if let Some(p) = h.pointer.as_mut().filter(|p| p.moved) {
            p.moved = false;
            p.shown = p.at.is_some();
        }
        Ok(())
    }

    /// できごとを読む (poll で読めるとき): めくり終わったモニターと、その時刻
    pub fn events(&mut self) -> Vec<(usize, Flipped)> {
        let mut b = [0u8; 1024];
        let n = unsafe { libc::read(self.fd(), b.as_mut_ptr() as *mut _, b.len()) };
        let (mut at, mut out) = (0, vec![]);
        while n > 0 && at + 32 <= n as usize {
            let len = r32(&b, at + 4) as usize;
            if r32(&b, at) == EVENT_FLIP_COMPLETE
                && let Some(i) = self.heads.iter().position(|h| h.crtc == r32(&b, at + 28))
            {
                if let Some(f) = self.heads[i].flip.as_mut() {
                    f.busy = false;
                }
                out.push((i, Flipped { us: r32(&b, at + 16) as u64 * 1_000_000 + r32(&b, at + 20) as u64, seq: r32(&b, at + 24) }));
            }
            at += len.max(8);
        }
        out
    }

    /// モニター i のカーソルが動いて、まだ伝えていない (めくる ときは flip がいっしょに伝える)
    pub fn cursor_moved(&self, i: usize) -> bool {
        self.heads[i].pointer.as_ref().is_some_and(|p| p.moved)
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
        for p in self.heads.iter_mut().filter_map(|h| h.pointer.as_mut()).filter(|p| p.shown) {
            let mut set = vec![];
            if p.plane.hide(&mut set).is_ok() {
                let _ = commit(fd, 0, &set);
            }
            p.shown = false;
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
        let fd = self.fd();
        let Some(c) = &self.cursor else { return };
        for h in &mut self.heads {
            let Some(p) = h.pointer.as_mut() else { continue };
            // 指しているところのあるモニターにだけ出す
            let here = at.map(|(x, y)| (x - h.at.0, y - h.at.1)).filter(|&(x, y)| x >= 0 && y >= 0 && x < h.size.0 as i32 && y < h.size.1 as i32);
            if here.is_none() && p.at.is_none() {
                continue;
            }
            (p.at, p.moved) = (here, true);
            if h.flip.is_some() {
                continue;
            }
            let mut set = vec![];
            p.place(c, h.crtc, &mut set);
            p.moved = false;
            match commit(fd, 0, &set) {
                Ok(()) => p.shown = here.is_some(),
                Err(e) if std::env::var_os("AIWM_DEBUG").is_some() => eprintln!("aiwm: cursor plane: {}", e),
                Err(_) => {}
            }
        }
    }
}

impl Pointer {
    /// 絵 c を置くところ (もう出ていれば場所だけ。消したのなら外す)
    fn place(&self, c: &Cursor, crtc: u32, set: &mut Set) {
        let Some((x, y)) = self.at else {
            if self.shown {
                let _ = self.plane.hide(set);
            }
            return;
        };
        let (at, p) = ((x - c.hot.0, y - c.hot.1), &self.plane);
        if self.shown {
            for (n, v) in [("CRTC_X", at.0), ("CRTC_Y", at.1)] {
                set.extend(p.props.id(n).ok().map(|i| (p.id, i, v as i64 as u64)));
            }
            return;
        }
        let (w, h) = (c.w as u32, c.h as u32);
        let _ = p.show(set, crtc, c.fb, (0, 0, w, h), (at.0, at.1, w, h));
        if p.props.has("HOTSPOT_X") && p.props.has("HOTSPOT_Y") {
            for (n, v) in [("HOTSPOT_X", c.hot.0), ("HOTSPOT_Y", c.hot.1)] {
                set.extend(p.props.id(n).ok().map(|i| (p.id, i, v as u64)));
            }
        }
    }
}
