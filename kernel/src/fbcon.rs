// 画面の字 (Linux の simpledrm と fbcon): UEFI のファームウェアが映している画面 (GOP の linear framebuffer。efi.rs が
// ExitBootServices の前に聞く) に、println とコンソールへの write を字で出す。シリアルの口のない PC で、起動のようすと panic が
// 見えるように。字は font.txt (8x16。アイが描いたもの)、幅が 2560 より大きい画面では 2 倍。
// 画面からは読まない (GPU のメモリを読むのは遅い): 出すべき字 (cells) と出した字 (shown) を持っていて、ちがうますだけ描く。
// 端末としては小さな VT100: カーソルを動かす (A B C D G H d)、消す (J K X)、行と字を足す・消す (L M P @)、色 (m。16 色に
// まるめる)、画面の一部だけのスクロール (r)、カーソルを隠す (?25)。ASCII でない字 (UTF-8) は、けい線とブロックと点字だけ描き、
// ほかは 1 字ごとに ? に。
// GPU のドライバが画面を持ったら off (Linux の aperture_remove_conflicting_devices)。simpledrm (同じ画面の DRM) でだれかが映して
// いるあいだは pause: 字は覚えるだけにして、もどったら (panic のときも) みな描きなおす
use crate::spinlock::SpinLock;
use core::sync::atomic::{AtomicU8, Ordering};

/// ファームウェアが映している画面: 物理アドレス (0 ならない)、大きさ、1 行の点の数 (1 点は 4 バイト)、赤、緑、青のビット
#[derive(Clone, Copy)]
pub struct Screen {
    pub base: u64,
    pub w: u32,
    pub h: u32,
    pub stride: u32,
    pub mask: [u32; 3],
}

impl Screen {
    /// 0xRRGGBB を、この画面の点に
    pub fn pixel(&self, rgb: u32) -> u32 {
        (0..3).fold(0, |v, k| {
            let (mask, b) = (self.mask[k], rgb >> (16 - 8 * k) & 0xff);
            // 8 ビットを、その色のビットの数に
            let n = mask.count_ones();
            v | if n == 0 { 0 } else { (if n >= 8 { b << (n - 8) } else { b >> (8 - n) }) << mask.trailing_zeros() }
        })
    }
}

const W: usize = 8;
const H: usize = 16;
const COLS: usize = 320;
const ROWS: usize = 100;

/// font.txt を点に: "= 字 はじめの行" のあとに 1 行ずつ、# が点 (ビット 7 が左)。書きまちがいはビルドで止まる
const fn font() -> [[u8; H]; 128] {
    let t = include_bytes!("font.txt");
    let mut f = [[0; H]; 128];
    let (mut i, mut c, mut row) = (0, 0, H);
    while i < t.len() {
        if t[i] == b'=' && t[i + 1] == b' ' {
            // "^?" は 127
            c = t[i + 2] as usize;
            i += 3;
            if t[i] != b' ' {
                c = 127;
                i += 1;
            }
            i += 1;
            row = 0;
            while t[i] != b'\n' {
                row = row * 10 + (t[i] - b'0') as usize;
                i += 1;
            }
        } else {
            let mut x = 0;
            while t[i] != b'\n' {
                if t[i] == b'#' {
                    f[c][row] |= 0x80 >> x;
                }
                x += 1;
                i += 1;
            }
            assert!(x <= W);
            row += 1;
        }
        i += 1;
    }
    f
}
static FONT: [[u8; H]; 128] = font();

/// 字 c (BMP の番号) の、上から y 行めの点。けい線 (U+2500 から)、ブロック (U+2580 から)、点字 (U+2800 から) は式で
fn glyph(c: u16, y: usize) -> u8 {
    let all = |on: bool| if on { 0xff } else { 0 };
    match c {
        0..0x80 => FONT[c as usize][y],
        0x2500..0x2580 => {
            // のびる向き: 上 1、下 2、左 4、右 8
            let to = match c {
                0x2500 => 12,
                0x2502 => 3,
                0x250c | 0x256d => 10,
                0x2510 | 0x256e => 6,
                0x2514 | 0x2570 => 9,
                0x2518 | 0x256f => 5,
                0x251c => 11,
                0x2524 => 7,
                0x252c => 14,
                0x2534 => 13,
                0x253c => 15,
                _ => return FONT[b'?' as usize][y],
            };
            let across = if y == 7 { (if to & 4 != 0 { 0xf8 } else { 0 }) | if to & 8 != 0 { 0x1f } else { 0 } } else { 0 };
            across | if y <= 7 && to & 1 != 0 || y >= 7 && to & 2 != 0 { 0x18 } else { 0 }
        }
        0x2580 => all(y < 8),
        // 下から、左から 8 分の n
        0x2581..=0x2588 => all(y >= 16 - 2 * (c as usize - 0x2580)),
        0x2589..=0x258f => 0xff << (c - 0x2588),
        0x2590 => 0x0f,
        0x2591 => [0x88, 0, 0x22, 0][y % 4],
        0x2592 => [0xaa, 0x55][y % 2],
        0x2593 => [0x77, 0xff, 0xdd, 0xff][y % 4],
        0x2594 => all(y < 2),
        0x2595 => 1,
        0x2596..=0x259f => {
            // 4 つに分けた: 左上 1、右上 2、左下 4、右下 8
            let q = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][c as usize - 0x2596] >> if y < 8 { 0 } else { 2 };
            (if q & 1 != 0 { 0xf0 } else { 0 }) | if q & 2 != 0 { 0x0f } else { 0 }
        }
        0x2800..0x2900 => {
            // 点は 3x3。番号のビットは左の列の上から 0 1 2 6、右が 3 4 5 7
            let (l, r) = [(0, 3), (1, 4), (2, 5), (6, 7)][y / 4];
            if y % 4 == 3 { 0 } else { (if c >> l & 1 != 0 { 0xe0 } else { 0 }) | if c >> r & 1 != 0 { 0x0e } else { 0 } }
        }
        _ => FONT[b'?' as usize][y],
    }
}

/// 16 色 (xterm のものに近い。黒は少しだけ明るくしない: 消した画面と同じ)
const COLORS: [u32; 16] = [
    0x000000, 0xcd3131, 0x3fb950, 0xd7ba7d, 0x569cd6, 0xbc6ec5, 0x4ec9b0, 0xcccccc, 0x767676, 0xf14c4c, 0x73e08a, 0xf5f543, 0x79b8ff, 0xd88ce0, 0x8be9dd, 0xffffff,
];
const FG: u8 = 7;

/// ます: 字 (BMP の番号) | 前の色 << 16 | 後ろの色 << 20
type Cell = u32;
const BLANK: Cell = b' ' as u32 | (FG as u32) << 16;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Text,
    Esc,
    Csi,
    /// OSC や DCS など: BEL か ESC \ まで読みとばす
    Skip,
    SkipEsc,
    /// ESC ( や ESC # の、つぎの 1 文字
    One,
}

struct Con {
    /// 画面の番地 (0 ならない)、大きさ (点)、1 行の u32 の数、字の倍率
    va: usize,
    w: usize,
    h: usize,
    stride: usize,
    scale: usize,
    cols: usize,
    rows: usize,
    pal: [u32; 16],
    cells: [[Cell; COLS]; ROWS],
    shown: [[Cell; COLS]; ROWS],
    x: usize,
    y: usize,
    /// 右のはしに書いたあと (つぎの字で折りかえす)
    wrap: bool,
    /// スクロールするところ [top, bottom)
    top: usize,
    bottom: usize,
    fg: u8,
    bg: u8,
    bold: bool,
    reverse: bool,
    cursor: bool,
    saved: (usize, usize),
    state: State,
    /// 読みかけの UTF-8 の字と、のこりのバイトの数
    utf: (u32, u8),
    private: bool,
    args: [u16; 8],
    nargs: usize,
    /// 画面のメモリにさわらない (hold)
    held: bool,
    /// 同じ画面を使うもの (simpledrm) に、GPU のドライバが画面を持ったことを知らせる口
    gone: Option<fn()>,
}

static CON: SpinLock<Con> = SpinLock::new(Con {
    va: 0,
    w: 0,
    h: 0,
    stride: 0,
    scale: 1,
    cols: 0,
    rows: 0,
    pal: [0; 16],
    cells: [[0; COLS]; ROWS],
    shown: [[0; COLS]; ROWS],
    x: 0,
    y: 0,
    wrap: false,
    top: 0,
    bottom: 0,
    fg: FG,
    bg: 0,
    bold: false,
    reverse: false,
    cursor: true,
    saved: (0, 0),
    state: State::Text,
    utf: (0, 0),
    private: false,
    args: [0; 8],
    nargs: 0,
    held: false,
    gone: None,
});
/// 画面の字: ない (ロックも取らない)、出している、覚えるだけ (simpledrm でだれかが映している)
static MODE: AtomicU8 = AtomicU8::new(OFF);
const OFF: u8 = 0;
const SHOWN: u8 = 1;
const PAUSED: u8 = 2;

/// 何よりも先に (uart::early_init のあと。aarch64 は RAM を決めるまで写せないので、決めたあとにもう一度)。画面があれば
/// 消して、それまでのカーネルのメッセージを出す
pub fn init(s: &Screen) {
    if s.base == 0 || MODE.load(Ordering::Relaxed) != OFF {
        return;
    }
    let Some(va) = crate::memlayout::map_screen(s.base as usize, (s.stride * s.h) as usize * 4) else { return };
    {
        let mut g = CON.lock();
        let c = &mut *g;
        (c.va, c.w, c.h, c.stride) = (va, s.w as usize, s.h as usize, s.stride as usize);
        c.scale = if c.w > 2560 { 2 } else { 1 };
        (c.cols, c.rows) = ((c.w / (W * c.scale)).min(COLS), (c.h / (H * c.scale)).min(ROWS));
        if c.cols < 20 || c.rows < 5 {
            return;
        }
        c.bottom = c.rows;
        for (p, &rgb) in c.pal.iter_mut().zip(&COLORS) {
            *p = s.pixel(rgb);
        }
        c.clear();
        for y in 0..c.rows {
            c.cells[y] = [BLANK; COLS];
        }
    }
    MODE.store(SHOWN, Ordering::Release);
    crate::kmsg::replay(|b| CON.lock().put(b, true));
    let (cols, rows) = {
        let mut c = CON.lock();
        c.draw();
        (c.cols, c.rows)
    };
    println!("console: {}x{} at {:#x}, {}x{} characters", s.w, s.h, s.base, cols, rows);
}

/// 画面の字があれば (覚えるだけのときも)、その桁と行の数
pub fn size() -> Option<(u16, u16)> {
    (MODE.load(Ordering::Acquire) != OFF).then(|| {
        let c = CON.lock();
        (c.cols as u16, c.rows as u16)
    })
}

/// 画面を GPU のドライバにわたす (もう描かない)。why は、画面に残す終わりの行
pub fn off(why: &str) {
    if MODE.load(Ordering::Acquire) != OFF {
        println!("console: the screen goes to {}", why);
        MODE.store(OFF, Ordering::Release);
        let gone = CON.lock().gone;
        if let Some(f) = gone {
            f();
        }
    }
}

/// 画面に字を出しているか (キーボードの字をコンソールに入れるか: kbd.rs)
pub fn shown() -> bool {
    MODE.load(Ordering::Acquire) == SHOWN
}

/// 画面をいっしょに使う (simpledrm.rs): 写した番地。字を出していなければ None。gone は、GPU のドライバが画面を持ったときに呼ぶ
pub fn share(gone: fn()) -> Option<usize> {
    let mut c = CON.lock();
    shown().then(|| {
        c.gone = Some(gone);
        c.va
    })
}

/// simpledrm でだれかが映しはじめた (on: 字は覚えるだけ)、やめた (みな描きなおす)
pub fn pause(on: bool) {
    let mut c = CON.lock();
    match (MODE.load(Ordering::Acquire), on) {
        (SHOWN, true) => MODE.store(PAUSED, Ordering::Release),
        (PAUSED, false) => {
            c.clear();
            c.draw();
            MODE.store(SHOWN, Ordering::Release);
        }
        _ => {}
    }
}

/// 画面のメモリにさわらないようにする (Linux の console_lock: GPU のドライバが、GPU を起こすあいだ頼む)。戻ったら、書いている
/// 途中の CPU もない。字は覚えておいて、やめたら描く
#[cfg(aios_nvidia)]
pub fn hold(on: bool) {
    let mut c = CON.lock();
    c.held = on;
    if shown() {
        c.draw();
    }
}

/// hold のたしかめ (aios.nvidia=test): そのあいだは字を出しても画面のメモリは変わらず、やめたら変わる。画面がなければ None
#[cfg(aios_nvidia)]
pub fn test_hold() -> Option<bool> {
    let sum = || {
        let c = CON.lock();
        // SAFETY: init の写した画面の中
        (0..c.h * c.stride).fold(0u64, |a, k| a.rotate_left(5) ^ unsafe { (c.va as *const u32).add(k).read_volatile() } as u64)
    };
    if !shown() {
        return None;
    }
    hold(true);
    let before = sum();
    println!("console: held");
    let kept = sum() == before;
    hold(false);
    Some(kept && sum() != before)
}

/// カーネルが落ちた (lastwords.rs: 動いている CPU は 1 つだけ): simpledrm の映しているものの上に、字を
pub fn panic() {
    #[cfg(aios_nvidia)]
    if shown() {
        CON.force_unlock();
        hold(false);
    }
    if MODE.load(Ordering::Acquire) == PAUSED {
        CON.force_unlock();
        pause(false);
    }
}

/// 出す。newline なら \n だけで行のはじめへ (カーネルの println)。端末の write は ONLCR がもう \r をつけている
pub fn force_unlock() {
    CON.force_unlock();
}

pub fn write(b: &[u8], newline: bool) {
    if MODE.load(Ordering::Acquire) == OFF {
        return;
    }
    // 割り込みを止めて取るので、ふつうは待てば取れる。持ったまま panic したときだけあきらめる
    for _ in 0..1 << 24 {
        if let Some(mut c) = CON.try_lock() {
            for &ch in b {
                c.put(ch, newline);
            }
            if shown() {
                c.draw();
            }
            return;
        }
        core::hint::spin_loop();
    }
}

/// at (4 バイトにそろう) から n 点を塗る。v は同じ色が 2 つ
fn fill(mut at: usize, mut n: usize, v: u64) {
    if at % 8 != 0 && n > 0 {
        unsafe { (at as *mut u32).write_volatile(v as u32) };
        (at, n) = (at + 4, n - 1);
    }
    for k in 0..n / 2 {
        unsafe { (at as *mut u64).add(k).write_volatile(v) };
    }
    if n % 2 != 0 {
        unsafe { (at as *mut u32).add(n - 1).write_volatile(v as u32) };
    }
}

impl Con {
    /// 画面を黒に (出した字はない)
    fn clear(&mut self) {
        let black = self.pal[0] as u64 | (self.pal[0] as u64) << 32;
        for y in 0..self.h {
            fill(self.va + y * self.stride * 4, self.w, black);
        }
        self.shown.fill([BLANK; COLS]);
    }

    fn attr(&self) -> Cell {
        let fg = if self.bold && self.fg < 8 { self.fg + 8 } else { self.fg };
        let (f, b) = if self.reverse { (self.bg, fg) } else { (fg, self.bg) };
        (f as u32) << 16 | (b as u32) << 20
    }

    /// 消したところ (後ろの色だけは、いまのもの)
    fn blank(&self) -> Cell {
        b' ' as u32 | (FG as u32) << 16 | (self.bg as u32) << 20
    }

    /// [a, b) の行を n 行上へ (負なら下へ)
    fn scroll(&mut self, a: usize, b: usize, n: isize) {
        let k = (n.unsigned_abs()).min(b - a);
        let blank = self.blank();
        if n > 0 {
            self.cells.copy_within(a + k..b, a);
            self.cells[b - k..b].fill([blank; COLS]);
        } else {
            self.cells.copy_within(a..b - k, a + k);
            self.cells[a..a + k].fill([blank; COLS]);
        }
    }

    fn line_feed(&mut self) {
        if self.y + 1 == self.bottom {
            self.scroll(self.top, self.bottom, 1);
        } else if self.y + 1 < self.rows {
            self.y += 1;
        }
    }

    fn put(&mut self, b: u8, newline: bool) {
        match self.state {
            State::Text => self.text(b, newline),
            State::Esc => self.escape(b),
            State::Csi => self.csi(b),
            State::One => self.state = State::Text,
            State::Skip => match b {
                7 => self.state = State::Text,
                0x1b => self.state = State::SkipEsc,
                _ => {}
            },
            State::SkipEsc => self.state = if b == b'\\' { State::Text } else { State::Skip },
        }
    }

    fn text(&mut self, b: u8, newline: bool) {
        match b {
            b'\n' | 11 | 12 => {
                if newline {
                    self.x = 0;
                }
                self.wrap = false;
                self.line_feed();
            }
            b'\r' => (self.x, self.wrap) = (0, false),
            8 => (self.x, self.wrap) = (self.x.saturating_sub(1), false),
            b'\t' => self.x = ((self.x / 8 + 1) * 8).min(self.cols - 1),
            0x1b => self.state = State::Esc,
            0..0x20 | 0x7f => {}
            0x20..0x7f => self.char(b as u32),
            // UTF-8: はじめのバイトに続きの数がある。途中で切れたものは捨てる
            0x80..0xc0 => {
                if let (c, n @ 1..) = self.utf {
                    let c = c << 6 | (b & 0x3f) as u32;
                    self.utf = (c, n - 1);
                    if n == 1 {
                        self.char(c);
                    }
                }
            }
            _ => {
                let n = (b.leading_ones() as u8).min(4) - 1;
                self.utf = ((b & 0x3f >> n) as u32, n);
            }
        }
    }

    fn char(&mut self, c: u32) {
        if self.wrap {
            (self.x, self.wrap) = (0, false);
            self.line_feed();
        }
        self.cells[self.y][self.x] = if c < 0x1_0000 { c } else { b'?' as u32 } | self.attr();
        if self.x + 1 < self.cols { self.x += 1 } else { self.wrap = true }
    }

    fn escape(&mut self, b: u8) {
        self.state = State::Text;
        match b {
            b'[' => {
                (self.args, self.nargs, self.private) = ([0; 8], 0, false);
                self.state = State::Csi;
            }
            b']' | b'P' | b'X' | b'^' | b'_' => self.state = State::Skip,
            b'(' | b')' | b'*' | b'+' | b'#' | b'%' => self.state = State::One,
            b'7' => self.saved = (self.x, self.y),
            b'8' => (self.x, self.y, self.wrap) = (self.saved.0, self.saved.1, false),
            b'D' => self.line_feed(),
            b'E' => {
                self.x = 0;
                self.line_feed();
            }
            b'M' if self.y == self.top => self.scroll(self.top, self.bottom, -1),
            b'M' => self.y = self.y.saturating_sub(1),
            b'c' => {
                (self.fg, self.bg, self.bold, self.reverse, self.cursor) = (FG, 0, false, false, true);
                (self.x, self.y, self.wrap, self.top, self.bottom) = (0, 0, false, 0, self.rows);
                self.cells.fill([BLANK; COLS]);
            }
            _ => {}
        }
    }

    fn csi(&mut self, b: u8) {
        match b {
            b'0'..=b'9' => {
                let a = &mut self.args[self.nargs.min(7)];
                *a = a.saturating_mul(10).saturating_add((b - b'0') as u16);
                return;
            }
            b';' | b':' => {
                self.nargs = (self.nargs + 1).min(8);
                return;
            }
            b'<'..=b'?' => {
                self.private = true;
                return;
            }
            0x20..0x30 => return,
            // 途中の制御文字はそのまま (VT100)
            0..0x20 if b != 0x1b => return self.text(b, false),
            _ => {}
        }
        self.state = State::Text;
        let n = (self.nargs + 1).min(8);
        let arg = |k: usize| self.args[k] as usize;
        let one = arg(0).max(1);
        if self.private {
            if matches!(b, b'h' | b'l') && self.args[..n].contains(&25) {
                self.cursor = b == b'h';
            }
            return;
        }
        let (lastx, lasty) = (self.cols - 1, self.rows - 1);
        let (x, y) = (self.x, self.y);
        let blank = self.blank();
        match b {
            b'A' => self.y = y.saturating_sub(one),
            b'B' | b'e' => self.y = (y + one).min(lasty),
            b'C' | b'a' => self.x = (x + one).min(lastx),
            b'D' => self.x = x.saturating_sub(one),
            b'E' => (self.x, self.y) = (0, (y + one).min(lasty)),
            b'F' => (self.x, self.y) = (0, y.saturating_sub(one)),
            b'G' | b'`' => self.x = (one - 1).min(lastx),
            b'd' => self.y = (one - 1).min(lasty),
            b'H' | b'f' => (self.x, self.y) = ((arg(1).max(1) - 1).min(lastx), (one - 1).min(lasty)),
            b'J' | b'K' => {
                let (a, z) = match arg(0) {
                    0 => (x, COLS),
                    1 => (0, x + 1),
                    _ => (0, COLS),
                };
                self.cells[y][a..z].fill(blank);
                if b == b'J' {
                    match arg(0) {
                        0 => self.cells[y + 1..].fill([blank; COLS]),
                        1 => self.cells[..y].fill([blank; COLS]),
                        _ => self.cells.fill([blank; COLS]),
                    }
                }
            }
            b'X' => self.cells[y][x..(x + one).min(COLS)].fill(blank),
            b'P' | b'@' => {
                let cols = self.cols;
                let k = one.min(cols - x);
                let row = &mut self.cells[y];
                if b == b'P' {
                    row.copy_within(x + k..cols, x);
                    row[cols - k..cols].fill(blank);
                } else {
                    row.copy_within(x..cols - k, x + k);
                    row[x..x + k].fill(blank);
                }
            }
            b'L' | b'M' if (self.top..self.bottom).contains(&y) => self.scroll(y, self.bottom, if b == b'M' { one as isize } else { -(one as isize) }),
            b'S' => self.scroll(self.top, self.bottom, one as isize),
            b'T' => self.scroll(self.top, self.bottom, -(one as isize)),
            b'r' => {
                let (t, e) = (one - 1, if arg(1) == 0 { self.rows } else { arg(1).min(self.rows) });
                if t + 1 < e {
                    (self.top, self.bottom, self.x, self.y) = (t, e, 0, 0);
                }
            }
            b's' => self.saved = (x, y),
            b'u' => (self.x, self.y) = self.saved,
            b'm' => return self.color(n),
            _ => return,
        }
        self.wrap = false;
    }

    fn color(&mut self, n: usize) {
        let mut k = 0;
        while k < n {
            let a = self.args[k];
            match a {
                0 => (self.fg, self.bg, self.bold, self.reverse) = (FG, 0, false, false),
                1 => self.bold = true,
                22 => self.bold = false,
                7 => self.reverse = true,
                27 => self.reverse = false,
                30..=37 => self.fg = (a - 30) as u8,
                90..=97 => self.fg = (a - 90 + 8) as u8,
                39 => self.fg = FG,
                40..=47 => self.bg = (a - 40) as u8,
                100..=107 => self.bg = (a - 100 + 8) as u8,
                49 => self.bg = 0,
                38 | 48 if k + 1 < n => {
                    let c = if self.args[k + 1] == 2 && k + 4 < n {
                        k += 4;
                        near(self.args[k - 2], self.args[k - 1], self.args[k])
                    } else if self.args[k + 1] == 5 && k + 2 < n {
                        k += 2;
                        match self.args[k] {
                            v @ 0..16 => v as u8,
                            v @ 16..232 => {
                                let l = |v: u16| if v == 0 { 0 } else { 55 + 40 * v };
                                near(l((v - 16) / 36), l((v - 16) / 6 % 6), l((v - 16) % 6))
                            }
                            v => {
                                let g = 8 + 10 * (v.min(255) - 232);
                                near(g, g, g)
                            }
                        }
                    } else {
                        return;
                    };
                    if a == 38 { self.fg = c } else { self.bg = c }
                }
                _ => {}
            }
            k += 1;
        }
    }

    /// cells と shown のちがうますを描く
    fn draw(&mut self) {
        if self.held {
            return;
        }
        let s = self.scale;
        for row in 0..self.rows {
            let cell = |c: &Con, col: usize| {
                let v = c.cells[row][col];
                // カーソルは色を入れかえたます
                if c.cursor && row == c.y && col == c.x { v & 0xffff | v >> 20 << 16 | (v >> 16 & 0xf) << 20 } else { v }
            };
            let Some(a) = (0..self.cols).find(|&k| cell(self, k) != self.shown[row][k]) else { continue };
            let z = (a..self.cols).rfind(|&k| cell(self, k) != self.shown[row][k]).map_or(a, |k| k + 1);
            for line in 0..H * s {
                // 点の行ごとに左から右へ (write-combining のバッファがつづけて埋まるように)
                let mut at = self.va + ((row * H * s + line) * self.stride + a * W * s) * 4;
                for col in a..z {
                    let v = cell(self, col);
                    if v != self.shown[row][col] {
                        let bits = glyph(v as u16, line / s);
                        let (f, b) = (self.pal[(v >> 16 & 0xf) as usize], self.pal[(v >> 20) as usize]);
                        let dot = |k: usize| (if bits & 0x80 >> k != 0 { f } else { b }) as u64;
                        if s == 1 && at % 8 == 0 {
                            for k in 0..W / 2 {
                                unsafe { (at as *mut u64).add(k).write_volatile(dot(2 * k) | dot(2 * k + 1) << 32) };
                            }
                        } else {
                            for k in 0..W {
                                fill(at + k * s * 4, s, dot(k) | dot(k) << 32);
                            }
                        }
                    }
                    at += W * s * 4;
                }
            }
            for col in a..z {
                self.shown[row][col] = cell(self, col);
            }
        }
        crate::arch::wmb();
    }
}

/// いちばん近い 16 色
fn near(r: u16, g: u16, b: u16) -> u8 {
    let d = |c: u32| [(16, r), (8, g), (0, b)].iter().map(|&(s, v)| ((c >> s & 0xff) as i32 - v as i32).pow(2)).sum::<i32>();
    (0..16).min_by_key(|&k| d(COLORS[k as usize])).unwrap_or(FG)
}
