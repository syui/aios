// 画面に描く。/dev/dri/card0 (Linux の DRM の KMS: lib/drm.rs) が使えればそれを、なければ /dev/fb0 (Linux の fbdev と同じ形) を
//   Fb::open() で開いて mmap、pixels() で描き、present() と present_rect() で画面へ
//   DRM: card0 の master はほかの人が持っていない (はじめに開いた) ときだけ。AIWM_FBDEV=1 なら DRM を使わない。
//        flips() の装置 (NVIDIA など) では present のかわりに flip() でめくり、めくり終わったできごとを flipped() で受ける。
//        そのとき窓の GPU のバッファを写さずに出せる (Layer)。描く絵の上の 8 ビットは不透明さで、0 のところに Layer が見える
//        (ほかの装置は見ない)
//   fbdev: FBIOPAN_DISPLAY と FBIO_DAMAGE。カーソルは使う人が絵に描く (hw_cursor() が false)
use crate::config::Monitor;
use crate::drm::{self, Area, Drm, Flipped, Layer};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::rc::Rc;

const FBIOGET_VSCREENINFO: libc::c_int = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_int = 0x4602;
const FBIOPAN_DISPLAY: libc::c_int = 0x4606;

/// 不透明 (上の 8 ビット)
const OPAQUE: u32 = 0xff00_0000;

/// モニター 1 枚: 名前 (sway の output と同じ) と、絵の中の左上と大きさ、1 秒にめくれる数の 1000 倍
pub struct Screen {
    pub name: String,
    pub at: (i32, i32),
    pub size: (i32, i32),
    pub refresh: u32,
}

/// 描く絵。モニターが 2 枚以上なら、みんなが入る大きさ
pub struct Fb {
    file: Rc<File>,
    mem: *mut u32,
    len: usize,
    pub width: usize,
    pub height: usize,
    /// 1 行の画素の数 (line_length / 4)
    pub stride: usize,
    /// blend が描くところ (x0, y0, x1, y1)。aiwm が変わったところだけ描くときに狭める
    pub clip: (i32, i32, i32, i32),
    /// はじめのものが主
    pub screens: Vec<Screen>,
    drm: Option<Drm>,
}

impl Fb {
    pub fn open(conf: &[Monitor]) -> io::Result<Fb> {
        if std::env::var_os("AIWM_FBDEV").is_none() {
            match drm::open(conf) {
                Ok(mut fb) => {
                    // AIWM_SPLIT=1: 1 枚を左右に分けて、モニター 2 枚のようにあつかう (ためすため。めくらない装置で)
                    if std::env::var_os("AIWM_SPLIT").is_some() && fb.screens.len() == 1 && fb.flips().is_none() {
                        let s = &mut fb.screens[0];
                        s.size.0 /= 2;
                        let right = Screen { name: "split".into(), at: (s.size.0, 0), ..*s };
                        fb.screens.push(right);
                    }
                    return Ok(fb);
                }
                Err(e) if std::env::var_os("AIWM_DEBUG").is_some() => eprintln!("aiwm: /dev/dri/card0: {} (use /dev/fb0)", e),
                Err(_) => {}
            }
        }
        Fb::open_fbdev()
    }

    fn open_fbdev() -> io::Result<Fb> {
        let file = OpenOptions::new().read(true).write(true).open("/dev/fb0")?;
        let fd = file.as_raw_fd();
        let mut var = [0u32; 40];
        let mut fix = [0u8; 80];
        unsafe {
            if libc::ioctl(fd, FBIOGET_VSCREENINFO, var.as_mut_ptr()) != 0 || libc::ioctl(fd, FBIOGET_FSCREENINFO, fix.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        if var[6] != 32 {
            return Err(io::Error::other(format!("{} bits per pixel (want 32)", var[6])));
        }
        let len = u32::from_le_bytes(fix[24..28].try_into().unwrap()) as usize;
        let line = u32::from_le_bytes(fix[48..52].try_into().unwrap()) as usize;
        let mem = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
        if mem == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let (width, height) = (var[0] as usize, var[1] as usize);
        Ok(Fb { file: Rc::new(file), mem: mem as *mut u32, len, width, height, stride: line / 4, clip: (0, 0, width as i32, height as i32), screens: vec![Screen { name: "fb0".into(), at: (0, 0), size: (width as i32, height as i32), refresh: 60_000 }], drm: None })
    }

    /// DRM で: mem (len バイト、1 行 stride 画素) に描く
    pub fn with_drm(drm: Drm, screens: Vec<Screen>, mem: *mut u32, len: usize, (width, height): (usize, usize), stride: usize) -> Fb {
        Fb { file: drm.file(), mem, len, width, height, stride, clip: (0, 0, width as i32, height as i32), screens, drm: Some(drm) }
    }

    /// どの口で描いているか
    pub fn kind(&self) -> &'static str {
        match &self.drm {
            Some(d) if d.layers() => "drm, flip, client buffers on a plane",
            Some(d) if d.flips() => "drm, flip",
            Some(_) => "drm",
            None => "fbdev",
        }
    }

    /// カーソルを画面の側 (DRM の cursor plane) で出せるか。false なら使う人が絵に描く
    pub fn hw_cursor(&self) -> bool {
        self.drm.as_ref().is_some_and(|d| d.has_cursor())
    }

    /// カーソルの絵 (w x h の ARGB、premultiplied。熱いところ hot) を決める。hw_cursor() のときだけ
    pub fn set_cursor(&mut self, img: &[u32], w: usize, h: usize, hot: (i32, i32)) {
        if let Some(d) = self.drm.as_mut() {
            d.set_cursor(img, w, h, hot);
        }
    }

    /// カーソルを (x, y) に (熱いところをそこに)。はじめて呼んだときに出す。flips() の装置では、次の flip() で動く
    pub fn move_cursor(&mut self, x: i32, y: i32) {
        if let Some(d) = self.drm.as_mut() {
            d.move_cursor(x, y);
        }
    }

    /// カーソルを消す (次の move_cursor でまた出る)
    pub fn hide_cursor(&mut self) {
        if let Some(d) = self.drm.as_mut() {
            d.hide_cursor();
        }
    }

    /// めくる装置なら、その DRM (present のかわりに flip を使う)
    pub fn flips(&self) -> Option<&Drm> {
        self.drm.as_ref().filter(|d| d.flips())
    }

    /// モニター i をめくる: 変わったところ dirty と、窓の GPU のバッファ layer と、カーソル
    pub fn flip(&mut self, i: usize, dirty: Option<Area>, layer: Option<Layer>) -> io::Result<()> {
        let px = unsafe { std::slice::from_raw_parts(self.mem, self.len / 4) };
        self.drm.as_mut().map_or(Ok(()), |d| d.flip(i, px, dirty, layer))
    }

    /// めくり終わったモニター (できごとの fd が読めるとき)
    pub fn flipped(&mut self) -> Vec<(usize, Flipped)> {
        self.drm.as_mut().map(|d| d.events()).unwrap_or_default()
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    pub fn pixels(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.mem, self.len / 4) }
    }

    /// (x, y) に色 (0xRRGGBB) を a (0..=255) の濃さで重ねる
    pub fn blend(&mut self, x: i32, y: i32, rgb: u32, a: u32) {
        let (cx0, cy0, cx1, cy1) = self.clip;
        if x < cx0.max(0) || y < cy0.max(0) || x >= cx1.min(self.width as i32) || y >= cy1.min(self.height as i32) || a == 0 {
            return;
        }
        let i = y as usize * self.stride + x as usize;
        let p = &mut self.pixels()[i];
        if a >= 255 {
            *p = rgb | OPAQUE;
            return;
        }
        let mix = |s: u32, d: u32| (s * a + d * (255 - a)) / 255;
        let (sr, sg, sb) = (rgb >> 16 & 255, rgb >> 8 & 255, rgb & 255);
        let (dr, dg, db) = (*p >> 16 & 255, *p >> 8 & 255, *p & 255);
        *p = mix(255, *p >> 24) << 24 | mix(sr, dr) << 16 | mix(sg, dg) << 8 | mix(sb, db);
    }

    pub fn fill(&mut self, rgb: u32) {
        self.pixels().fill(rgb | OPAQUE);
    }

    /// 描いたものを画面へ
    pub fn present(&self) {
        if let Some(d) = &self.drm {
            d.dirty(None);
            return;
        }
        let mut var = [0u32; 40];
        unsafe { libc::ioctl(self.file.as_raw_fd(), FBIOPAN_DISPLAY, var.as_mut_ptr()) };
    }
}

impl Fb {
    #[allow(dead_code)]
    /// 四角 [x0, x1) x [y0, y1) だけ画面へ (FBIO_DAMAGE。古いカーネルで使えなければ、その行を write)
    pub fn present_rect(&self, x0: usize, y0: usize, x1: usize, y1: usize) {
        const FBIO_DAMAGE: libc::c_ulong = 0x4010_46a0;
        let (x1, y1) = (x1.min(self.width), y1.min(self.height));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        if let Some(d) = &self.drm {
            d.dirty(Some((x0 as u16, y0 as u16, x1 as u16, y1 as u16)));
            return;
        }
        let r = [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32];
        if unsafe { libc::ioctl(self.file.as_raw_fd(), FBIO_DAMAGE as _, r.as_ptr()) } != 0 {
            self.present_rows(y0, y1);
        }
    }

    #[allow(dead_code)]
    /// [y0, y1) の行だけ画面へ (その行を自分自身へ書くと、カーネルがその行だけ送る)
    pub fn present_rows(&self, y0: usize, y1: usize) {
        let (y0, y1) = (y0.min(self.height), y1.min(self.height));
        if y0 >= y1 {
            return;
        }
        if self.drm.is_some() {
            self.present_rect(0, y0, self.width, y1);
            return;
        }
        let off = y0 * self.stride * 4;
        let len = (y1 - y0) * self.stride * 4;
        let fd = self.file.as_raw_fd();
        unsafe {
            libc::lseek(fd, off as _, libc::SEEK_SET);
            let mut done = 0;
            while done < len {
                let n = libc::write(fd, (self.mem as *const u8).add(off + done) as *const _, len - done);
                if n <= 0 {
                    break;
                }
                done += n as usize;
            }
        }
    }
}

impl crate::text::Canvas for Fb {
    fn width(&self) -> i32 {
        self.width as i32
    }
    fn blend(&mut self, x: i32, y: i32, rgb: u32, a: u32) {
        Fb::blend(self, x, y, rgb, a)
    }
}

impl Drop for Fb {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.mem as *mut _, self.len) };
    }
}
