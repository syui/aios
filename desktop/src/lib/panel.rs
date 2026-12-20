// バーのアイコンを押すと出る、小さな窓 (aivol と aibt)。Wayland のクライアントと、丸い四角や字を描くところ
//   場所は aiwm が決める (app_id がアイコンのプログラムの名前の窓を、アイコンの下に)。枠と角の丸みは自分で描く
#![allow(dead_code)]
use crate::text::{self, Canvas, FONT, Text};
use crate::wl::{self, Arg, Conn, Msg};
use std::os::fd::RawFd;

pub const BACK: u32 = 0x161a24;
pub const LINE: u32 = 0x2c3242;
pub const FG: u32 = 0xe6eaf4;
pub const DIM: u32 = 0x8a93a8;
/// aiwm の作業中の窓の枠と同じ色
pub const ACCENT: u32 = 0xf5c518;
/// 使っているところの地の色と、ACCENT の上の字
pub const FILL: u32 = 0x2a3040;
pub const ON_ACCENT: u32 = 0x101218;
/// 窓の濃さ (0..=255)
const SOLID: u32 = 244;
const RADIUS: i32 = 12;
pub const FONT_SIZE: f32 = 14.0;
pub const SMALL: f32 = 12.0;

pub enum Event {
    /// 左ボタンを押した / 動いた / 離した (窓の中の場所)
    Down(i32, i32),
    Move(i32, i32),
    Up(i32, i32),
    Leave,
    /// ホイール (正で下)
    Wheel(i32),
    /// キーを押した (evdev の番号)
    Key(u16),
}

#[derive(Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn has(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// 窓の絵 (ARGB の premultiplied)
pub struct Image {
    pub w: i32,
    pub h: i32,
    px: Vec<u32>,
}

impl Canvas for Image {
    fn width(&self) -> i32 {
        self.w
    }

    fn blend(&mut self, x: i32, y: i32, rgb: u32, a: u32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || a == 0 {
            return;
        }
        let p = &mut self.px[(y * self.w + x) as usize];
        let over = |sh: u32, s: u32| ((s * a + (*p >> sh & 255) * (255 - a) + 127) / 255) << sh;
        *p = over(24, 255) | over(16, rgb >> 16 & 255) | over(8, rgb >> 8 & 255) | over(0, rgb & 255);
    }
}

impl Image {
    /// 角の丸い四角。a は濃さ (0..=255)
    pub fn round(&mut self, r: Rect, radius: i32, rgb: u32, a: u32) {
        text::round(self, (r.x, r.y, r.w, r.h), radius, rgb, a);
    }

    pub fn fill(&mut self, r: Rect, rgb: u32) {
        self.round(r, 0, rgb, 255);
    }

    /// 丸く切った絵 (人の顔など): px は d×d の RGB (1 画素 3 バイト) で、左上を (x, y) に
    pub fn face(&mut self, x: i32, y: i32, d: i32, px: &[u8]) {
        if d <= 0 || px.len() != (d * d * 3) as usize {
            return;
        }
        let r = d as f32 / 2.0;
        for j in 0..d {
            for i in 0..d {
                let (dx, dy) = (i as f32 + 0.5 - r, j as f32 + 0.5 - r);
                let a = ((r - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0) * 255.0) as u32;
                let p = ((j * d + i) * 3) as usize;
                self.blend(x + i, y + j, (px[p] as u32) << 16 | (px[p + 1] as u32) << 8 | px[p + 2] as u32, a);
            }
        }
    }
}

/// 絵 (w×h の RGB) のまん中の正方形を n×n に (まとまる画素の平均で。小さければ、のばす)
pub fn shrink(src: &[u8], w: usize, h: usize, n: usize) -> Vec<u8> {
    let s = w.min(h);
    if s == 0 || n == 0 || src.len() < w * h * 3 {
        return vec![];
    }
    let (x0, y0) = ((w - s) / 2, (h - s) / 2);
    let span = |k: usize| (k * s / n, ((k + 1) * s / n).max(k * s / n + 1));
    let mut out = Vec::with_capacity(n * n * 3);
    for j in 0..n {
        let (ya, yb) = span(j);
        for i in 0..n {
            let (xa, xb) = span(i);
            let mut sum = [0u32; 3];
            for y in y0 + ya..y0 + yb {
                for x in x0 + xa..x0 + xb {
                    let p = (y * w + x) * 3;
                    for c in 0..3 {
                        sum[c] += src[p + c] as u32;
                    }
                }
            }
            let k = ((yb - ya) * (xb - xa)) as u32;
            out.extend(sum.iter().map(|v| ((v + k / 2) / k) as u8));
        }
    }
    out
}

struct Buffer {
    id: u32,
    at: usize,
    busy: bool,
}

pub struct Panel {
    conn: Conn,
    next_id: u32,
    compositor: u32,
    shm: u32,
    seat: u32,
    wm_base: u32,
    surface: u32,
    xdg: u32,
    toplevel: u32,
    pointer: u32,
    keyboard: u32,
    buffers: Vec<Buffer>,
    /// 共有メモリ (2 枚ぶん) と、プールの番号、fd
    mem: (*mut u32, usize, u32, RawFd),
    configured: bool,
    /// まだ出していない絵がある
    stale: bool,
    at: (i32, i32),
    pub image: Image,
    pub text: Text,
    /// 閉じるようにいわれた (外を押した、つながりが切れた)
    pub closed: bool,
}

impl Panel {
    /// aiwm につないで、w x h の窓を作る (絵は show() で出る)
    pub fn open(app_id: &str, title: &str, w: i32, h: i32) -> Result<Panel, String> {
        let conn = Conn::connect().map_err(|e| format!("cannot connect to the Wayland compositor: {} (aiwm の中で動かす)", e))?;
        let text = Text::load(FONT)?;
        let mut p = Panel {
            conn,
            next_id: 2,
            compositor: 0,
            shm: 0,
            seat: 0,
            wm_base: 0,
            surface: 0,
            xdg: 0,
            toplevel: 0,
            pointer: 0,
            keyboard: 0,
            buffers: vec![],
            mem: (std::ptr::null_mut(), 0, 0, -1),
            configured: false,
            stale: false,
            at: (-1, -1),
            image: Image { w: 0, h: 0, px: vec![] },
            text,
            closed: false,
        };
        p.globals()?;
        p.surface = p.new_id();
        p.conn.send(p.compositor, 0, &[Arg::O(p.surface)]);
        p.xdg = p.new_id();
        p.conn.send(p.wm_base, 2, &[Arg::O(p.xdg), Arg::O(p.surface)]);
        p.toplevel = p.new_id();
        p.conn.send(p.xdg, 1, &[Arg::O(p.toplevel)]);
        p.conn.send(p.toplevel, 2, &[Arg::S(title)]);
        p.conn.send(p.toplevel, 3, &[Arg::S(app_id)]);
        if p.seat != 0 {
            p.pointer = p.new_id();
            p.conn.send(p.seat, 0, &[Arg::O(p.pointer)]);
            p.keyboard = p.new_id();
            p.conn.send(p.seat, 1, &[Arg::O(p.keyboard)]);
        }
        p.conn.send(p.surface, 6, &[]);
        p.resize(w, h)?;
        Ok(p)
    }

    fn new_id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id - 1
    }

    fn globals(&mut self) -> Result<(), String> {
        let reg = self.new_id();
        self.conn.send(1, 1, &[Arg::O(reg)]);
        let sync = self.new_id();
        self.conn.send(1, 0, &[Arg::O(sync)]);
        loop {
            self.conn.flush().map_err(|e| e.to_string())?;
            while let Some(mut m) = self.conn.next() {
                if m.id == sync {
                    return if self.compositor * self.shm * self.wm_base != 0 { Ok(()) } else { Err("the compositor lacks wl_compositor / wl_shm / xdg_wm_base".into()) };
                }
                if m.id != reg || m.op != 0 {
                    continue;
                }
                let (name, iface, ver) = (m.uint(), m.string(), m.uint());
                let want = match iface.as_str() {
                    "wl_compositor" => 4,
                    "wl_shm" => 1,
                    "wl_seat" => 5,
                    "xdg_wm_base" => 2,
                    _ => continue,
                };
                let id = self.new_id();
                self.conn.send(reg, 0, &[Arg::U(name), Arg::S(&iface), Arg::U(ver.min(want)), Arg::O(id)]);
                match iface.as_str() {
                    "wl_compositor" => self.compositor = id,
                    "wl_shm" => self.shm = id,
                    "wl_seat" => self.seat = id,
                    _ => self.wm_base = id,
                }
            }
            poll(&[self.conn.fd], -1);
            if !self.conn.recv().unwrap_or(false) {
                return Err("the compositor closed the connection".into());
            }
        }
    }

    /// 窓の大きさを変える (絵は描きなおす)
    pub fn resize(&mut self, w: i32, h: i32) -> Result<(), String> {
        if (self.image.w, self.image.h) == (w, h) {
            return Ok(());
        }
        for b in std::mem::take(&mut self.buffers) {
            self.conn.send(b.id, 0, &[]);
        }
        self.unmap();
        let n = (w * h) as usize;
        let (fd, ptr) = wl::shm(n * 8).map_err(|e| e.to_string())?;
        let pool = self.new_id();
        self.conn.send(self.shm, 0, &[Arg::O(pool), Arg::Fd(fd), Arg::I(n as i32 * 8)]);
        for i in 0..2 {
            let id = self.new_id();
            self.conn.send(pool, 0, &[Arg::O(id), Arg::I(i * n as i32 * 4), Arg::I(w), Arg::I(h), Arg::I(w * 4), Arg::U(0)]);
            self.buffers.push(Buffer { id, at: i as usize * n, busy: false });
        }
        self.mem = (ptr as *mut u32, n * 2, pool, fd);
        self.image = Image { w, h, px: vec![0; n] };
        Ok(())
    }

    fn unmap(&mut self) {
        let (ptr, n, pool, fd) = self.mem;
        if pool != 0 {
            self.conn.send(pool, 1, &[]);
            let _ = self.conn.flush();
            unsafe {
                libc::munmap(ptr as *mut _, n * 4);
                libc::close(fd);
            }
            self.mem = (std::ptr::null_mut(), 0, 0, -1);
        }
    }

    /// 描きはじめる: 角の丸い地だけにする
    pub fn clear(&mut self) {
        let (w, h) = (self.image.w, self.image.h);
        self.plates(&[Rect { x: 0, y: 0, w, h }]);
    }

    /// 描きはじめる: 角の丸い地を、rs のそれぞれに (あいだは透明)
    pub fn plates(&mut self, rs: &[Rect]) {
        self.image.px.fill(0);
        for &r in rs {
            self.plate(r);
        }
    }

    fn plate(&mut self, r: Rect) {
        let (iw, ih) = (self.image.w, self.image.h);
        if r.w < 3 || r.h < 3 || r.x < 0 || r.y < 0 || r.x + r.w > iw || r.y + r.h > ih {
            return;
        }
        self.image.round(r, RADIUS, LINE, 255);
        // 中は、ふちをくりぬいてから、少し透ける地を
        let (w, h) = (r.w - 2, r.h - 2);
        let mut inner = Image { w, h, px: vec![0; (w * h) as usize] };
        inner.round(Rect { x: 0, y: 0, w, h }, RADIUS - 1, BACK, 255);
        for y in 0..h {
            for x in 0..w {
                let s = inner.px[(y * w + x) as usize];
                let a = s >> 24;
                let d = &mut self.image.px[((r.y + 1 + y) * iw + r.x + 1 + x) as usize];
                let ch = |sh: u32| ((s >> sh & 255) * SOLID / 255 + (*d >> sh & 255) * (255 - a) / 255).min(255) << sh;
                *d = ch(24) | ch(16) | ch(8) | ch(0);
            }
        }
    }

    pub fn draw(&mut self, s: &str, x: i32, y: i32, size: f32, rgb: u32) {
        self.text.draw(&mut self.image, s, x, y, size, rgb);
    }

    /// 幅 w に入るだけ描く (入らなければ終わりを … に)
    pub fn draw_in(&mut self, s: &str, x: i32, y: i32, w: i32, size: f32, rgb: u32) {
        let t = self.text.fit(s, w, size);
        self.draw(&t, x, y, size, rgb);
    }

    pub fn icon(&mut self, s: &str, cx: i32, cy: i32, size: f32, rgb: u32) {
        self.text.icon(&mut self.image, s, cx, cy, size, rgb);
    }

    /// 入 / 切のスイッチ (40x22)
    pub fn switch(&mut self, x: i32, y: i32, on: bool) {
        self.image.round(Rect { x, y, w: 40, h: 22 }, 11, if on { ACCENT } else { 0x3a4152 }, 255);
        self.image.round(Rect { x: if on { x + 20 } else { x + 2 }, y: y + 2, w: 18, h: 18 }, 9, if on { ON_ACCENT } else { 0xc8d0e0 }, 255);
    }

    /// 描いた絵を出す
    pub fn show(&mut self) {
        self.stale = true;
        self.present();
    }

    fn present(&mut self) {
        if !self.stale || !self.configured {
            return;
        }
        let Some(b) = self.buffers.iter_mut().find(|b| !b.busy) else { return };
        b.busy = true;
        let (id, at, n) = (b.id, b.at, self.image.px.len());
        unsafe { std::ptr::copy_nonoverlapping(self.image.px.as_ptr(), self.mem.0.add(at), n) };
        self.conn.send(self.surface, 1, &[Arg::O(id), Arg::I(0), Arg::I(0)]);
        self.conn.send(self.surface, 9, &[Arg::I(0), Arg::I(0), Arg::I(self.image.w), Arg::I(self.image.h)]);
        self.conn.send(self.surface, 6, &[]);
        self.stale = false;
    }

    /// できごとか、fds のどれかか、timeout (ミリ秒、負なら待ちつづける) まで待つ: (できごと, 読める fds)
    pub fn wait(&mut self, fds: &[RawFd], timeout: i32) -> (Vec<Event>, Vec<bool>) {
        if self.conn.flush().is_err() {
            self.closed = true;
            return (vec![], vec![false; fds.len()]);
        }
        let all: Vec<RawFd> = std::iter::once(self.conn.fd).chain(fds.iter().copied()).collect();
        let mut ready = poll(&all, timeout);
        let mut out = vec![];
        if ready.remove(0) {
            if !self.conn.recv().unwrap_or(false) {
                self.closed = true;
            }
            while let Some(m) = self.conn.next() {
                self.event(m, &mut out);
            }
            self.present();
        }
        (out, ready)
    }

    fn event(&mut self, mut m: Msg, out: &mut Vec<Event>) {
        if m.id == self.wm_base && m.op == 0 {
            let serial = m.uint();
            self.conn.send(self.wm_base, 3, &[Arg::U(serial)]);
        } else if m.id == self.xdg && m.op == 0 {
            let serial = m.uint();
            self.conn.send(self.xdg, 4, &[Arg::U(serial)]);
            self.configured = true;
        } else if m.id == self.toplevel && m.op == 1 {
            self.closed = true;
        } else if m.id == self.pointer {
            match m.op {
                0 => {
                    m.uint();
                    m.uint();
                    self.at = (m.fixed() as i32, m.fixed() as i32);
                    out.push(Event::Move(self.at.0, self.at.1));
                }
                1 => out.push(Event::Leave),
                2 => {
                    m.uint();
                    self.at = (m.fixed() as i32, m.fixed() as i32);
                    out.push(Event::Move(self.at.0, self.at.1));
                }
                3 => {
                    m.uint();
                    m.uint();
                    if m.uint() == 0x110 {
                        out.push(if m.uint() == 1 { Event::Down(self.at.0, self.at.1) } else { Event::Up(self.at.0, self.at.1) });
                    }
                }
                4 => {
                    m.uint();
                    if m.uint() == 0 {
                        let v = m.fixed();
                        out.push(Event::Wheel(v.signum() as i32 * (v.abs() / 10.0).ceil() as i32));
                    }
                }
                _ => {}
            }
        } else if m.id == self.keyboard {
            match m.op {
                0 => {
                    if let Some(fd) = self.conn.take_fd() {
                        unsafe { libc::close(fd) };
                    }
                }
                3 => {
                    m.uint();
                    m.uint();
                    let code = m.uint() as u16;
                    if m.uint() == 1 {
                        out.push(Event::Key(code));
                    }
                }
                _ => {}
            }
        } else if m.op == 0
            && let Some(b) = self.buffers.iter_mut().find(|b| b.id == m.id)
        {
            b.busy = false;
        }
    }
}

impl Drop for Panel {
    /// 窓を閉じる (つながりは Conn が切る。共有メモリはここで返す)
    fn drop(&mut self) {
        self.unmap();
    }
}

/// fds のどれかが読めるまで待つ (負の fd は見ない)
pub fn poll(fds: &[RawFd], timeout: i32) -> Vec<bool> {
    let mut p: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
    let n = unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, timeout) };
    p.iter().map(|p| n > 0 && p.revents != 0).collect()
}

/// 画面のことばが日本語か (LC_ALL、LC_MESSAGES、LANG のはじめにあるもの)
pub fn japanese() -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"].iter().filter_map(|k| std::env::var(k).ok()).find(|v| !v.is_empty()).is_some_and(|v| v.starts_with("ja"))
}
