// aiterm: aios の端末 (Wayland のクライアント)
//   疑似端末 (/dev/ptmx) でシェル ($SHELL、なければ /bin/aish) を動かし、
//   その出力を aifont で窓に描く。キーは evdev の番号から文字にして送る (配列は XKB_DEFAULT_LAYOUT)。
//   日本語は入力メソッド (aime-wayland など) から text-input-v3 で受けとる: 下書き (preedit) はカーソルのところに
//   下線つきで描き、確定した字をシェルへ送る
//   背景は少し透けて、うしろの壁紙や窓が見える (字と、色のついた升目と、カーソルは透けない)。--opacity 1 で透けない
//   aiterm [--opacity 0..1] [-e コマンド...]
#[path = "../lib/glyph.rs"]
mod glyph;
#[path = "../lib/keys.rs"]
mod keys;
#[path = "../lib/term.rs"]
mod term;
#[path = "../lib/wl.rs"]
mod wl;

use keys::Mods;
use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::RawFd;
use std::process::exit;
use term::Term;
use wl::{Arg, Conn};

/// aifont (英字・日本語・Nerd Fonts のアイコンが 1 つに入っている)
const FONT: &str = "/usr/share/fonts/aifont/aifont.ttf";
const SIZE: f32 = 16.0;
const PAD: usize = 4;
const CURSOR: u32 = 0xf5c518;
/// 背景の濃さ (--opacity がなければ)。うしろが白くても、ふつうの字は 4.5:1 より読みやすい
const OPACITY: f32 = 0.7;
/// 不透明 (画素の上の 8 ビット)
const OPAQUE: u32 = 0xff00_0000;

struct Glyph {
    w: usize,
    h: usize,
    left: i32,
    /// ベースラインから上の端まで
    top: i32,
    alpha: Vec<u8>,
}

struct Shm {
    pool: u32,
    buffer: u32,
    fd: RawFd,
    ptr: *mut u32,
    size: usize,
}

struct App {
    conn: Conn,
    next_id: u32,
    // グローバル
    compositor: u32,
    shm_global: u32,
    seat: u32,
    wm_base: u32,
    /// zwp_text_input_manager_v3 と、その入力欄 (zwp_text_input_v3)
    ti_manager: u32,
    text_input: u32,
    /// enable を送った (入力欄の enter のあと) と、最後に送ったカーソルの四角
    ti_enabled: bool,
    ti_rect: (i32, i32, i32, i32),
    /// 入力メソッドの下書きと、done までためるもの (下書き、確定した字)
    preedit: String,
    ti_pending: (String, String),
    // 窓
    surface: u32,
    xdg: u32,
    toplevel: u32,
    keyboard: u32,
    pointer: u32,
    configured: bool,
    width: usize,
    height: usize,
    shm: Option<Shm>,
    /// 前の frame がまだ終わっていない
    waiting_frame: Option<u32>,
    focused: bool,
    // 文字
    font: glyph::Font,
    glyphs: HashMap<(char, bool), Glyph>,
    cell_w: usize,
    cell_h: usize,
    ascent: i32,
    term: Term,
    /// 背景 (term::BG) の画素: ARGB の premultiplied。上の 8 ビットが濃さ
    back: u32,
    full_redraw: bool,
    /// 前に描いたカーソルの場所 (動いたら、前の行も描きなおす)
    last_cursor: (usize, usize),
    // シェル
    pty: RawFd,
    child: i32,
    mods: Mods,
    layout: String,
    repeat: Option<(u16, u32)>,
    closed: bool,
    /// シェルを始めた時刻と、シェルが終わったのを見せて待っているか (すぐ / エラーで終わったとき)
    started: std::time::Instant,
    held: bool,
}

fn usage(why: &str) -> ! {
    eprintln!("usage: aiterm [--opacity 0..1] [-e command...] ({}?)", why);
    exit(2)
}

fn main() {
    // 版だけ (画面や Wayland を開く前に。aish-pkg test が動くか確かめるのに使う)
    if std::env::args().nth(1).is_some_and(|a| a == "--version" || a == "-V") {
        println!("aiterm {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let mut args = std::env::args().skip(1);
    let mut opacity = OPACITY;
    let mut cmd: Vec<String> = vec![];
    while let Some(a) = args.next() {
        match a.as_str() {
            "-e" => cmd = args.by_ref().collect(),
            "--opacity" => match args.next().and_then(|v| v.parse().ok()).filter(|v| (0.0..=1.0).contains(v)) {
                Some(v) => opacity = v,
                None => usage("--opacity 0..1"),
            },
            a => usage(a),
        }
    }
    let conn = Conn::connect().unwrap_or_else(|e| {
        eprintln!("aiterm: cannot connect to the Wayland compositor: {} (aiwm の中で動かす)", e);
        exit(1)
    });
    let data = std::fs::read(FONT).unwrap_or_else(|e| {
        eprintln!("aiterm: {}: {} (aipkg -S aifont)", FONT, e);
        exit(1)
    });
    let font = glyph::Font::from_bytes(data).unwrap_or_else(|e| {
        eprintln!("aiterm: {}: {}", FONT, e);
        exit(1)
    });
    let lm = font.line_metrics(SIZE);
    let cell_w = font.metrics('M', SIZE).advance_width.ceil() as usize;
    let cell_h = (lm.ascent - lm.descent + lm.line_gap).ceil() as usize;
    let ascent = lm.ascent.ceil() as i32;
    let mut app = App {
        conn,
        next_id: 2,
        compositor: 0,
        shm_global: 0,
        seat: 0,
        wm_base: 0,
        ti_manager: 0,
        text_input: 0,
        ti_enabled: false,
        ti_rect: (0, 0, 0, 0),
        preedit: String::new(),
        ti_pending: (String::new(), String::new()),
        surface: 0,
        xdg: 0,
        toplevel: 0,
        keyboard: 0,
        pointer: 0,
        configured: false,
        width: 0,
        height: 0,
        shm: None,
        waiting_frame: None,
        focused: false,
        font,
        glyphs: HashMap::new(),
        cell_w: cell_w.max(1),
        cell_h: cell_h.max(1),
        ascent,
        term: Term::new(80, 24),
        back: glass(term::BG, opacity),
        full_redraw: true,
        last_cursor: (0, 0),
        pty: -1,
        child: 0,
        started: std::time::Instant::now(),
        held: false,
        mods: Mods::default(),
        layout: keys::layout(),
        repeat: None,
        closed: false,
    };
    app.setup();
    app.spawn(&cmd);
    app.run();
}

impl App {
    fn new_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// グローバルを集めて、窓を作る
    fn setup(&mut self) {
        let reg = self.new_id();
        self.conn.send(1, 1, &[Arg::O(reg)]);
        let sync = self.new_id();
        self.conn.send(1, 0, &[Arg::O(sync)]);
        let mut globals = vec![];
        self.roundtrip(sync, |_, m| {
            if m.id == reg && m.op == 0 {
                let name = m.uint();
                let iface = m.string();
                let ver = m.uint();
                globals.push((name, iface, ver));
            }
        });
        for (name, iface, ver) in globals {
            let want = match iface.as_str() {
                "wl_compositor" => 4,
                "wl_shm" => 1,
                "wl_seat" => 5,
                "xdg_wm_base" => 2,
                "zwp_text_input_manager_v3" => 1,
                _ => continue,
            };
            let id = self.new_id();
            self.conn.send(reg, 0, &[Arg::U(name), Arg::S(&iface), Arg::U(ver.min(want)), Arg::O(id)]);
            match iface.as_str() {
                "wl_compositor" => self.compositor = id,
                "wl_shm" => self.shm_global = id,
                "wl_seat" => self.seat = id,
                "zwp_text_input_manager_v3" => self.ti_manager = id,
                _ => self.wm_base = id,
            }
        }
        if self.compositor == 0 || self.shm_global == 0 || self.wm_base == 0 {
            eprintln!("aiterm: the compositor lacks wl_compositor / wl_shm / xdg_wm_base");
            exit(1);
        }
        self.surface = self.new_id();
        self.conn.send(self.compositor, 0, &[Arg::O(self.surface)]);
        self.xdg = self.new_id();
        self.conn.send(self.wm_base, 2, &[Arg::O(self.xdg), Arg::O(self.surface)]);
        self.toplevel = self.new_id();
        self.conn.send(self.xdg, 1, &[Arg::O(self.toplevel)]);
        self.conn.send(self.toplevel, 2, &[Arg::S("aiterm")]);
        self.conn.send(self.toplevel, 3, &[Arg::S("aiterm")]);
        if self.seat != 0 {
            self.keyboard = self.new_id();
            self.conn.send(self.seat, 1, &[Arg::O(self.keyboard)]);
            // マウスのホイールでスクロールバック
            self.pointer = self.new_id();
            self.conn.send(self.seat, 0, &[Arg::O(self.pointer)]);
            if self.ti_manager != 0 {
                self.text_input = self.new_id();
                self.conn.send(self.ti_manager, 1, &[Arg::O(self.text_input), Arg::O(self.seat)]);
            }
        }
        self.conn.send(self.surface, 6, &[]);
        let _ = self.conn.flush();
    }

    /// sync の done が来るまで、来たものを f に渡す
    fn roundtrip(&mut self, sync: u32, mut f: impl FnMut(&mut Conn, &mut wl::Msg)) {
        let _ = self.conn.flush();
        loop {
            while let Some(mut m) = self.conn.next() {
                if m.id == sync && m.op == 0 {
                    return;
                }
                f(&mut self.conn, &mut m);
            }
            let mut p = libc::pollfd { fd: self.conn.fd, events: libc::POLLIN, revents: 0 };
            unsafe { libc::poll(&mut p, 1, -1) };
            if !self.conn.recv().unwrap_or(false) {
                eprintln!("aiterm: the compositor closed the connection");
                exit(1);
            }
        }
    }

    // ---- シェル ----

    fn spawn(&mut self, cmd: &[String]) {
        unsafe {
            let m = libc::open(c"/dev/ptmx".as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
            if m < 0 {
                eprintln!("aiterm: /dev/ptmx: {}", std::io::Error::last_os_error());
                exit(1);
            }
            let mut n: libc::c_int = 0;
            libc::ioctl(m, libc::TIOCSPTLCK, &mut n);
            libc::ioctl(m, libc::TIOCGPTN, &mut n);
            let slave = CString::new(format!("/dev/pts/{}", n)).unwrap();
            let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/aish".into());
            let argv: Vec<CString> = if cmd.is_empty() {
                vec![CString::new(shell.clone()).unwrap()]
            } else {
                vec![CString::new("/bin/sh").unwrap(), CString::new("-c").unwrap(), CString::new(cmd.join(" ")).unwrap()]
            };
            let prog = argv[0].clone();
            let mut ptrs: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
            ptrs.push(std::ptr::null());
            std::env::set_var("TERM", "xterm-256color");
            std::env::set_var("COLORTERM", "truecolor");
            // 子の口はフォークの前に開いておく。シェルが開くのを待たずに読むと、カーネルによっては
            // (開いた子がない) EIO が返り、シェルが終わったと思ってしまう
            let s = libc::open(slave.as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
            if s < 0 {
                eprintln!("aiterm: {}: {}", slave.to_string_lossy(), std::io::Error::last_os_error());
                exit(1);
            }
            let pid = libc::fork();
            if pid == 0 {
                libc::setsid();
                libc::ioctl(s, libc::TIOCSCTTY, 0);
                libc::dup2(s, 0);
                libc::dup2(s, 1);
                libc::dup2(s, 2);
                if s > 2 {
                    libc::close(s);
                }
                libc::execv(prog.as_ptr(), ptrs.as_ptr());
                libc::_exit(127);
            }
            // 子の口はシェルが持つ。こちらは閉じる (シェルが終わると読みが EIO になる)
            libc::close(s);
            libc::fcntl(m, libc::F_SETFL, libc::O_NONBLOCK);
            self.pty = m;
            self.child = pid;
            self.started = std::time::Instant::now();
        }
    }

    fn set_winsize(&self) {
        let ws = libc::winsize { ws_row: self.term.rows as u16, ws_col: self.term.cols as u16, ws_xpixel: self.width as u16, ws_ypixel: self.height as u16 };
        unsafe { libc::ioctl(self.pty, libc::TIOCSWINSZ, &ws) };
    }

    fn write_pty(&self, b: &[u8]) {
        let mut done = 0;
        while done < b.len() {
            let n = unsafe { libc::write(self.pty, b[done..].as_ptr() as *const _, b.len() - done) };
            if n <= 0 {
                let e = std::io::Error::last_os_error().raw_os_error();
                if e == Some(libc::EAGAIN) || e == Some(libc::EINTR) {
                    let mut p = libc::pollfd { fd: self.pty, events: libc::POLLOUT, revents: 0 };
                    unsafe { libc::poll(&mut p, 1, 100) };
                    continue;
                }
                return;
            }
            done += n as usize;
        }
    }

    // ---- 回す ----

    fn run(&mut self) {
        while !self.closed {
            let mut pfds = [
                libc::pollfd { fd: self.conn.fd, events: libc::POLLIN, revents: 0 },
                // シェルが終わって待っているあいだは pty を見ない (負の fd は poll が飛ばす)
                libc::pollfd { fd: if self.held { -1 } else { self.pty }, events: libc::POLLIN, revents: 0 },
            ];
            let timeout = match self.repeat {
                Some((_, at)) => (at.wrapping_sub(wl::now_ms()) as i32).clamp(0, 1000),
                None => -1,
            };
            unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout) };
            if pfds[0].revents != 0 {
                match self.conn.recv() {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!("aiterm: the compositor closed the connection");
                        break;
                    }
                    Err(e) => {
                        eprintln!("aiterm: the compositor connection: {}", e);
                        break;
                    }
                }
                while let Some(m) = self.conn.next() {
                    self.event(m);
                }
            }
            if pfds[1].revents != 0 {
                let mut buf = [0u8; 16384];
                let n = unsafe { libc::read(self.pty, buf.as_mut_ptr() as *mut _, buf.len()) };
                if n > 0 {
                    self.term.feed(&buf[..n as usize]);
                    if !self.term.reply.is_empty() {
                        let r = std::mem::take(&mut self.term.reply);
                        self.write_pty(&r);
                    }
                    if let Some(t) = self.term.title.take() {
                        self.conn.send(self.toplevel, 2, &[Arg::S(&t)]);
                    }
                } else if n == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EAGAIN) {
                    // シェルが終わった。すぐ (3 秒たたずに) かエラーで終わったなら、わけを見せてキーを待つ
                    // (何も言わずに窓が消えると、なぜ動かないのかわからない)
                    let mut st = 0;
                    if self.child > 0 {
                        unsafe { libc::waitpid(self.child, &mut st, 0) };
                        self.child = 0;
                    }
                    let why = if libc::WIFSIGNALED(st) {
                        format!("killed by signal {}", libc::WTERMSIG(st))
                    } else {
                        format!("exit status {}", libc::WEXITSTATUS(st))
                    };
                    let ok = libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0;
                    if ok && self.started.elapsed() >= std::time::Duration::from_secs(3) {
                        break;
                    }
                    eprintln!("aiterm: the shell ended ({})", why);
                    self.term.feed(format!("\r\n\x1b[33m[aiterm: the shell ended ({}). press a key to close]\x1b[0m", why).as_bytes());
                    self.held = true;
                    self.full_redraw = true;
                }
            }
            if let Some((code, at)) = self.repeat {
                if wl::now_ms().wrapping_sub(at) as i32 >= 0 {
                    self.repeat = Some((code, wl::now_ms() + 40));
                    self.send_key(code);
                }
            }
            self.draw();
            self.update_cursor_rect();
            if self.conn.flush().is_err() {
                break;
            }
        }
        if self.child > 0 {
            unsafe { libc::kill(self.child, libc::SIGHUP) };
        }
    }

    fn event(&mut self, mut m: wl::Msg) {
        let id = m.id;
        if id == 1 {
            if m.op == 0 {
                let (_, code, msg) = (m.uint(), m.uint(), m.string());
                eprintln!("aiterm: protocol error {}: {}", code, msg);
                exit(1);
            }
            return;
        }
        if id == self.wm_base && m.op == 0 {
            let s = m.uint();
            self.conn.send(self.wm_base, 3, &[Arg::U(s)]);
        } else if id == self.toplevel && m.op == 0 {
            let (w, h) = (m.int(), m.int());
            if w > 0 && h > 0 {
                self.width = w as usize;
                self.height = h as usize;
            } else if self.width == 0 {
                self.width = 80 * self.cell_w + 2 * PAD;
                self.height = 24 * self.cell_h + 2 * PAD;
            }
            let states = m.array();
            self.focused = states.chunks(4).any(|c| u32::from_le_bytes(c.try_into().unwrap()) == 4);
            self.term.dirty[self.term.cy] = true;
        } else if id == self.toplevel && m.op == 1 {
            self.closed = true;
        } else if id == self.xdg && m.op == 0 {
            let serial = m.uint();
            self.conn.send(self.xdg, 4, &[Arg::U(serial)]);
            self.configured = true;
            self.resize();
        } else if Some(id) == self.waiting_frame && m.op == 0 {
            self.waiting_frame = None;
        } else if self.shm.as_ref().is_some_and(|s| s.buffer == id) {
            // release: 写してもらったのでまた使える
        } else if id == self.keyboard {
            self.keyboard_event(m);
        } else if id == self.text_input && id != 0 {
            self.text_input_event(m);
        } else if id == self.pointer && m.op == 4 {
            // wl_pointer.axis (時刻, 軸, 値)。縦 (0) だけ。1 段 (10) で 3 行、負は上へ
            let (_time, axis, v) = (m.uint(), m.uint(), m.fixed());
            if axis == 0 && v != 0.0 {
                let lines = ((v / 10.0 * 3.0).round() as isize).clamp(-30, 30);
                self.term.scroll_view(if lines == 0 { -v.signum() as isize } else { -lines });
            }
        }
    }

    fn keyboard_event(&mut self, mut m: wl::Msg) {
        match m.op {
            0 => {
                // keymap: fd は使わない (配列は XKB_DEFAULT_LAYOUT)
                let _ = m.uint();
                if let Some(fd) = self.conn.take_fd() {
                    unsafe { libc::close(fd) };
                }
            }
            1 => {
                let caps = self.mods.caps;
                self.mods = Mods::default();
                self.mods.caps = caps;
            }
            2 => self.repeat = None,
            3 => {
                let (_serial, _time, key, state) = (m.uint(), m.uint(), m.uint() as u16, m.uint());
                let pressed = state == 1;
                if self.mods.update(key, pressed) {
                    return;
                }
                if pressed {
                    self.send_key(key);
                    self.repeat = Some((key, wl::now_ms() + 500));
                } else if self.repeat.is_some_and(|(k, _)| k == key) {
                    self.repeat = None;
                }
            }
            4 => {
                let (_s, _dep, _lat, locked) = (m.uint(), m.uint(), m.uint(), m.uint());
                self.mods.caps = locked & keys::MOD_LOCK != 0;
            }
            _ => {}
        }
    }

    /// 入力欄 (zwp_text_input_v3) のイベント: enter で enable (端末の欄)、leave で disable。
    /// preedit_string と commit_string は done で決まる
    fn text_input_event(&mut self, mut m: wl::Msg) {
        let ti = self.text_input;
        match m.op {
            0 => {
                self.conn.send(ti, 1, &[]);
                // content_type: hint none、purpose terminal (13)
                self.conn.send(ti, 5, &[Arg::U(0), Arg::U(13)]);
                self.ti_enabled = true;
                self.ti_rect = self.cursor_rect();
                let r = self.ti_rect;
                self.conn.send(ti, 6, &[Arg::I(r.0), Arg::I(r.1), Arg::I(r.2), Arg::I(r.3)]);
                self.conn.send(ti, 7, &[]);
            }
            1 => {
                self.conn.send(ti, 2, &[]);
                self.conn.send(ti, 7, &[]);
                self.ti_enabled = false;
                self.set_preedit(String::new());
            }
            2 => self.ti_pending.0 = m.string(),
            3 => self.ti_pending.1 = m.string(),
            5 => {
                let (preedit, commit) = std::mem::take(&mut self.ti_pending);
                if !commit.is_empty() && !self.held {
                    if self.term.view > 0 {
                        self.term.scroll_view(-(self.term.view as isize));
                    }
                    self.write_pty(commit.as_bytes());
                }
                self.set_preedit(preedit);
            }
            _ => {}
        }
    }

    fn set_preedit(&mut self, p: String) {
        if p != self.preedit {
            self.preedit = p;
            if self.term.cy < self.term.rows {
                self.term.dirty[self.term.cy] = true;
            }
        }
    }

    /// カーソルの升目 (窓の中の四角)
    fn cursor_rect(&self) -> (i32, i32, i32, i32) {
        ((PAD + self.term.cx * self.cell_w) as i32, (PAD + self.term.cy * self.cell_h) as i32, self.cell_w as i32, self.cell_h as i32)
    }

    /// カーソルが動いたら入力欄の四角を送りなおす (入力メソッドが候補をそのすぐ下に出す)
    fn update_cursor_rect(&mut self) {
        if !self.ti_enabled {
            return;
        }
        let r = self.cursor_rect();
        if r != self.ti_rect {
            self.ti_rect = r;
            self.conn.send(self.text_input, 6, &[Arg::I(r.0), Arg::I(r.1), Arg::I(r.2), Arg::I(r.3)]);
            self.conn.send(self.text_input, 7, &[]);
        }
    }

    /// キーをシェルへのバイトにして送る
    fn send_key(&mut self, key: u16) {
        if self.held {
            self.closed = true;
            return;
        }
        // Shift+PageUp / PageDown: スクロールバック (シェルには送らない)
        let page = self.term.rows.saturating_sub(1).max(1) as isize;
        match key {
            keys::KEY_PAGEUP if self.mods.shift() => {
                self.term.scroll_view(page);
                return;
            }
            keys::KEY_PAGEDOWN if self.mods.shift() => {
                self.term.scroll_view(-page);
                return;
            }
            _ => {}
        }
        // ほかのキーは今の画面に戻ってから
        if self.term.view > 0 {
            self.term.scroll_view(-(self.term.view as isize));
        }
        let app = self.term.app_cursor;
        let arrow = |c: char| if app { format!("\x1bO{}", c) } else { format!("\x1b[{}", c) };
        let seq: Option<String> = match key {
            keys::KEY_ENTER => Some("\r".into()),
            keys::KEY_BACKSPACE => Some(if self.mods.ctrl() { "\x08" } else { "\x7f" }.into()),
            keys::KEY_TAB => Some(if self.mods.shift() { "\x1b[Z" } else { "\t" }.into()),
            keys::KEY_ESC => Some("\x1b".into()),
            keys::KEY_UP => Some(arrow('A')),
            keys::KEY_DOWN => Some(arrow('B')),
            keys::KEY_RIGHT => Some(arrow('C')),
            keys::KEY_LEFT => Some(arrow('D')),
            keys::KEY_HOME => Some("\x1b[H".into()),
            keys::KEY_END => Some("\x1b[F".into()),
            keys::KEY_INSERT => Some("\x1b[2~".into()),
            keys::KEY_DELETE => Some("\x1b[3~".into()),
            keys::KEY_PAGEUP => Some("\x1b[5~".into()),
            keys::KEY_PAGEDOWN => Some("\x1b[6~".into()),
            _ => None,
        };
        let mut out = Vec::new();
        if let Some(s) = seq {
            if self.mods.alt() && s.len() == 1 {
                out.push(0x1b);
            }
            out.extend_from_slice(s.as_bytes());
        } else if let Some(c) = keys::char_of(key, &self.mods, &self.layout) {
            if self.mods.alt() {
                out.push(0x1b);
            }
            if self.mods.ctrl() {
                let b = match c {
                    'a'..='z' | 'A'..='Z' => Some(c.to_ascii_lowercase() as u8 & 0x1f),
                    ' ' | '@' | '2' => Some(0),
                    '[' | '3' => Some(0x1b),
                    '\\' | '4' => Some(0x1c),
                    ']' | '5' => Some(0x1d),
                    '^' | '6' => Some(0x1e),
                    '_' | '-' | '7' => Some(0x1f),
                    '/' => Some(0x1f),
                    _ => None,
                };
                match b {
                    Some(b) => out.push(b),
                    None => return,
                }
            } else {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        } else {
            return;
        }
        self.write_pty(&out);
    }

    // ---- 描く ----

    /// 窓の大きさが決まった / 変わった: 共有メモリを作りなおし、升目の数をなおす
    fn resize(&mut self) {
        let (w, h) = (self.width.max(self.cell_w + 2 * PAD), self.height.max(self.cell_h + 2 * PAD));
        if self.shm.as_ref().is_some_and(|s| s.size == w * h * 4) && self.width == w {
            return;
        }
        if let Some(old) = self.shm.take() {
            self.conn.send(old.buffer, 0, &[]);
            self.conn.send(old.pool, 1, &[]);
            unsafe {
                libc::munmap(old.ptr as *mut _, old.size);
                libc::close(old.fd);
            }
        }
        let size = w * h * 4;
        let (fd, ptr) = wl::shm(size).unwrap_or_else(|e| {
            eprintln!("aiterm: shared memory: {}", e);
            exit(1)
        });
        let pool = self.new_id();
        self.conn.send(self.shm_global, 0, &[Arg::O(pool), Arg::Fd(fd), Arg::I(size as i32)]);
        let buffer = self.new_id();
        self.conn.send(pool, 0, &[Arg::O(buffer), Arg::I(0), Arg::I(w as i32), Arg::I(h as i32), Arg::I(w as i32 * 4), Arg::U((self.back >= OPAQUE) as u32)]);
        self.shm = Some(Shm { pool, buffer, fd, ptr: ptr as *mut u32, size });
        self.width = w;
        self.height = h;
        let cols = (w - 2 * PAD) / self.cell_w;
        let rows = (h - 2 * PAD) / self.cell_h;
        self.term.resize(cols, rows);
        if self.pty >= 0 {
            self.set_winsize();
        }
        self.full_redraw = true;
    }

    fn glyph(&mut self, c: char, bold: bool) -> &Glyph {
        let (font, w, h, ascent) = (&self.font, self.cell_w, self.cell_h, self.ascent);
        self.glyphs.entry((c, bold)).or_insert_with(|| {
            if let '\u{2800}'..='\u{28ff}' = c {
                return Glyph { w, h, left: 0, top: ascent, alpha: braille(c as u32 as u8, w, h) };
            }
            let (m, alpha) = font.rasterize(c, SIZE);
            let alpha = if bold {
                // 太字: 横に 1 画素ずらして重ねる
                let mut b = alpha.clone();
                for y in 0..m.height {
                    for x in 1..m.width {
                        let i = y * m.width + x;
                        b[i] = b[i].max(alpha[i - 1]);
                    }
                }
                b
            } else {
                alpha
            };
            Glyph { w: m.width, h: m.height, left: m.xmin, top: m.height as i32 + m.ymin, alpha }
        })
    }

    fn draw(&mut self) {
        if !self.configured || self.waiting_frame.is_some() || self.shm.is_none() {
            return;
        }
        let cur = (self.term.cx, self.term.cy);
        if cur != self.last_cursor {
            if self.last_cursor.1 < self.term.rows {
                self.term.dirty[self.last_cursor.1] = true;
            }
            self.term.dirty[cur.1] = true;
            self.last_cursor = cur;
        }
        let full = std::mem::take(&mut self.full_redraw);
        if !full && !self.term.dirty.iter().any(|&d| d) {
            return;
        }
        let (w, h) = (self.width, self.height);
        let px = {
            let s = self.shm.as_ref().unwrap();
            unsafe { std::slice::from_raw_parts_mut(s.ptr, w * h) }
        };
        if full {
            px.fill(self.back);
        }
        let (cw, ch) = (self.cell_w, self.cell_h);
        let mut y_min = usize::MAX;
        let mut y_max = 0;
        for row in 0..self.term.rows {
            if !full && !self.term.dirty[row] {
                continue;
            }
            self.term.dirty[row] = false;
            let y0 = PAD + row * ch;
            y_min = y_min.min(y0);
            y_max = y_max.max(y0 + ch);
            for col in 0..self.term.cols {
                let cell = self.term.view_cell(col, row);
                // 2 マスの字の右半分は、左半分といっしょに描いた
                if cell.c == term::WIDE_CONT {
                    continue;
                }
                let wide = col + 1 < self.term.cols && self.term.view_cell(col + 1, row).c == term::WIDE_CONT;
                let cw = if wide { cw * 2 } else { cw };
                let x0 = PAD + col * self.cell_w;
                // さかのぼって見ているあいだはカーソルを出さない
                let cursor = self.term.cursor_visible && self.term.view == 0 && row == self.term.cy && col == self.term.cx;
                let (mut fg, mut bg) = (cell.fg, cell.bg);
                if cursor && self.focused {
                    (fg, bg) = (term::BG, CURSOR);
                }
                for y in y0..y0 + ch {
                    px[y * w + x0..y * w + x0 + cw].fill(if bg == term::BG { self.back } else { bg | OPAQUE });
                }
                if cursor && !self.focused {
                    // 作業中でなければ枠だけ
                    for x in x0..x0 + cw {
                        px[y0 * w + x] = CURSOR | OPAQUE;
                        px[(y0 + ch - 1) * w + x] = CURSOR | OPAQUE;
                    }
                    for y in y0..y0 + ch {
                        px[y * w + x0] = CURSOR | OPAQUE;
                        px[y * w + x0 + cw - 1] = CURSOR | OPAQUE;
                    }
                }
                if cell.c != ' ' {
                    let base = y0 as i32 + self.ascent;
                    let g = self.glyph(cell.c, cell.bold);
                    let gx = x0 as i32 + g.left;
                    let gy = base - g.top;
                    for yy in 0..g.h {
                        let y = gy + yy as i32;
                        if y < y0 as i32 || y >= (y0 + ch) as i32 {
                            continue;
                        }
                        for xx in 0..g.w {
                            let x = gx + xx as i32;
                            if x < 0 || x as usize >= w {
                                continue;
                            }
                            let a = g.alpha[yy * g.w + xx] as u32;
                            if a == 0 {
                                continue;
                            }
                            let p = &mut px[y as usize * w + x as usize];
                            *p = mix(fg, *p, a);
                        }
                    }
                }
                if cell.ul {
                    let y = y0 + ch - 2;
                    px[y * w + x0..y * w + x0 + cw].fill(fg | OPAQUE);
                }
            }
            // 入力メソッドの下書き: カーソルのところから、下線をつけて重ねる (行の端で切る)
            if row == self.term.cy && self.term.view == 0 && !self.preedit.is_empty() {
                let mut col = self.term.cx;
                for c in self.preedit.clone().chars() {
                    let n = term::char_width(c).max(1);
                    if col + n > self.term.cols {
                        break;
                    }
                    let (x0, cw) = (PAD + col * self.cell_w, self.cell_w * n);
                    for y in y0..y0 + ch {
                        px[y * w + x0..y * w + x0 + cw].fill(self.back);
                    }
                    let base = y0 as i32 + self.ascent;
                    let g = self.glyph(c, false);
                    let (gx, gy) = (x0 as i32 + g.left, base - g.top);
                    for yy in 0..g.h {
                        let y = gy + yy as i32;
                        if y < y0 as i32 || y >= (y0 + ch) as i32 {
                            continue;
                        }
                        for xx in 0..g.w {
                            let x = gx + xx as i32;
                            let a = g.alpha[yy * g.w + xx] as u32;
                            if x < 0 || x as usize >= w || a == 0 {
                                continue;
                            }
                            let p = &mut px[y as usize * w + x as usize];
                            *p = mix(term::FG, *p, a);
                        }
                    }
                    let y = y0 + ch - 2;
                    px[y * w + x0..y * w + x0 + cw].fill(CURSOR | OPAQUE);
                    col += n;
                }
            }
        }
        if full {
            (y_min, y_max) = (0, h);
        }
        if y_min >= y_max {
            return;
        }
        let s = self.shm.as_ref().unwrap();
        let (buffer, surface) = (s.buffer, self.surface);
        self.conn.send(surface, 1, &[Arg::O(buffer), Arg::I(0), Arg::I(0)]);
        self.conn.send(surface, 9, &[Arg::I(0), Arg::I(y_min as i32), Arg::I(w as i32), Arg::I((y_max - y_min) as i32)]);
        let cb = self.new_id();
        self.conn.send(surface, 3, &[Arg::O(cb)]);
        self.waiting_frame = Some(cb);
        self.conn.send(surface, 6, &[]);
    }
}

/// 背景の色 rgb を、濃さ opacity の ARGB (premultiplied) に
fn glass(rgb: u32, opacity: f32) -> u32 {
    let a = (opacity * 255.0).round() as u32;
    let m = |v: u32| (v * a + 127) / 255;
    a << 24 | m(rgb >> 16 & 255) << 16 | m(rgb >> 8 & 255) << 8 | m(rgb & 255)
}

/// 透けない色 fg を、濃さ a で bg (ARGB の premultiplied) に重ねる
fn mix(fg: u32, bg: u32, a: u32) -> u32 {
    let m = |s: u32, d: u32| (s * a + d * (255 - a)) / 255;
    let ch = |k: u32| m((fg | OPAQUE) >> k & 255, bg >> k & 255) << k;
    ch(24) | ch(16) | ch(8) | ch(0)
}

/// 点字 (U+2800 から) の絵。フォントになくても出るように、升目を横 2 縦 4 に分けて丸い点を打つ (aios のロゴもこれ)
fn braille(dots: u8, w: usize, h: usize) -> Vec<u8> {
    // どのビットがどの点か: 左の列が 1 2 3 7、右の列が 4 5 6 8 の点
    const BITS: [[u8; 4]; 2] = [[0, 1, 2, 6], [3, 4, 5, 7]];
    let (sx, sy) = (w as f32 / 2.0, h as f32 / 4.0);
    let r = sx.min(sy) * 0.38;
    let mut alpha = vec![0; w * h];
    for (i, a) in alpha.iter_mut().enumerate() {
        // 1 画素を 4x4 に分けて、点に入った割合を濃さに
        let inside = (0..16)
            .filter(|k| {
                let (x, y) = ((i % w) as f32 + (k % 4) as f32 / 4.0 + 0.125, (i / w) as f32 + (k / 4) as f32 / 4.0 + 0.125);
                let (col, row) = (((x / sx) as usize).min(1), ((y / sy) as usize).min(3));
                let (dx, dy) = (x - (col as f32 + 0.5) * sx, y - (row as f32 + 0.5) * sy);
                dots >> BITS[col][row] & 1 == 1 && dx * dx + dy * dy <= r * r
            })
            .count();
        *a = (inside * 255 / 16) as u8;
    }
    alpha
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn braille_dots() {
        let (w, h) = (10, 20);
        let at = |dots: char, col: usize, row: usize| braille(dots as u32 as u8, w, h)[(row * 5 + 2) * w + col * 5 + 2];
        let seen = |dots: char| -> Vec<(usize, usize)> { (0..8).map(|i| (i / 4, i % 4)).filter(|&(c, r)| at(dots, c, r) > 200).collect() };
        assert_eq!(seen('⠀'), []);
        assert_eq!(seen('⠁'), [(0, 0)]);
        assert_eq!(seen('⡀'), [(0, 3)]);
        assert_eq!(seen('⢠'), [(1, 2), (1, 3)]);
        assert_eq!(seen('⡄'), [(0, 2), (0, 3)]);
        assert_eq!(seen('⣿').len(), 8);
    }

    #[test]
    fn see_through() {
        assert_eq!(glass(term::BG, 1.0), term::BG | OPAQUE);
        assert_eq!(glass(0xffffff, 0.0), 0);
        let g = glass(term::BG, 0.5);
        assert_eq!((g >> 24, g >> 16 & 255), (128, 11));
        // 字は透けず、ふちだけ背景とまざる。premultiplied なので、色は濃さをこえない
        assert_eq!(mix(0xd8dee9, g, 255), 0xffd8dee9);
        assert_eq!(mix(0xd8dee9, g, 0), g);
        let e = mix(0xffffff, 0, 100);
        assert_eq!((e >> 24, e & 255), (100, 100));
    }
}
