// aiterm: aios の端末 (Wayland のクライアント)
//   疑似端末 (/dev/ptmx) でシェル ($SHELL、なければ /bin/aish) を動かし、
//   その出力を aifont で窓に描く。キーは evdev の番号から文字にして送る (配列は XKB_DEFAULT_LAYOUT)。
//   日本語は入力メソッド (aime など) から text-input-v3 で受けとる: 下書き (preedit) はカーソルのところに
//   下線つきで描き、確定した字をシェルへ送る
//   選ぶ: 左ボタンのドラッグ (ダブルクリックで語、トリプルクリックで行、Shift を押しながらで終わりを動かす。端まで
//   引くとスクロールバックへ)。Ctrl+Shift+C でコピー、Ctrl+Shift+V か Shift+Insert で貼りつけ (wl_data_device)
//   背景は少し透けて、うしろの壁紙や窓が見える (字と、色のついた升目と、カーソルは透けない)。--opacity 1 で透けない
//   aibox の部屋を選んであれば、シェルはその部屋の中 (aibox term)。-e のコマンドは、いつも外
//   字の大きさ: Ctrl と + - で変え、Ctrl+0 ではじめの大きさ (--font、なければ 16 画素) に。窓はそのままで、桁と行が変わる
//   外から使う: 同じユーザーのプログラムが、窓の名前 (--name、なければ番号) を選んで、字を送り、画面を字で読む (ask.rs)
//   aiterm [--name 名前] [--size 桁x行] [--at 場所] [--font 画素] [--opacity 0..1] [-e コマンド...]
//   --at: aiwm の画面のどこに、浮かせて出すか。left right top bottom center と、2 つを - でつないだもの (top-right)
#[path = "../lib/ask.rs"]
mod ask;
#[path = "../lib/door.rs"]
mod door;
#[path = "../lib/peer.rs"]
mod peer;
#[path = "../lib/term.rs"]
mod term;

use aikit_window::text::{emoji, glyph};
use aikit_window::{keys, wl};
use keys::Mods;
use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::process::exit;
use std::rc::Rc;
use term::{Spot, Term, Unit};
use wl::{Arg, Conn};

/// aifont (英字・日本語・Nerd Fonts のアイコンが 1 つに入っている)
const FONT: &str = "/usr/share/fonts/aifont/aifont.ttf";
/// 字の大きさ (画素): はじめのもの、いちばん小さいものと大きいもの、キーで変える幅
const SIZE: u32 = 16;
const SIZES: (u32, u32) = (8, 96);
const STEP: u32 = 2;
/// 字を大きくしても、窓にこれだけの桁と行は入るように
const ROOM: (usize, usize) = (10, 3);
const PAD: usize = 4;
const CURSOR: u32 = 0xf5c518;
/// 背景の濃さ (--opacity がなければ)。うしろが白くても、ふつうの字は 4.5:1 より読みやすい
const OPACITY: f32 = 0.7;
/// 選んだところの背景 (字は、どんな色でも term::FG で)
const SELECTED: u32 = 0x3d4b73;
/// コピーした字の形 (はじめのものがいちばんよい。貼りつけるときも、この順にえらぶ)
const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
/// 貼りつける大きさの上限
const PASTE_MAX: usize = 8 << 20;
/// ダブルクリックの間 (ms)
const CLICK_MS: u32 = 400;
/// 窓の端まで引いているとき、1 行ずつ流す間 (ms)
const EDGE_MS: u32 = 40;
/// 不透明 (画素の上の 8 ビット)
const OPAQUE: u32 = 0xff00_0000;

struct Glyph {
    w: usize,
    h: usize,
    left: i32,
    /// ベースラインから上の端まで
    top: i32,
    alpha: Vec<u8>,
    /// 絵文字なら、1 画素ずつの色 (なければ字の色)
    color: Vec<u32>,
}

impl Glyph {
    /// (xx, yy) の色と濃さ
    fn at(&self, xx: usize, yy: usize, fg: u32) -> (u32, u32) {
        let i = yy * self.w + xx;
        (self.color.get(i).copied().unwrap_or(fg), self.alpha[i] as u32)
    }
}

struct Shm {
    pool: u32,
    buffer: u32,
    fd: RawFd,
    ptr: *mut u32,
    size: usize,
}

fn runtime_dir() -> String {
    std::env::var("XDG_RUNTIME_DIR").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| format!("/run/user/{}", unsafe { libc::getuid() }))
}

/// aibox の部屋が選んであるか (aibox use やバーの箱のアイコン)。読めないときも、選んであるとみる (外に開かないほうへ)
fn in_room() -> bool {
    !std::fs::symlink_metadata(runtime_dir() + "/aibox.use").is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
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
    /// 字の大きさ (画素) と、はじめのもの
    px: u32,
    px0: u32,
    glyphs: HashMap<(char, bool), Glyph>,
    /// aifont にない絵文字を描くフォント (なければ □)
    emoji: Option<emoji::Emoji>,
    cell_w: usize,
    cell_h: usize,
    ascent: i32,
    term: Term,
    /// はじめの桁と行 (窓の大きさを aiwm が決めないとき)
    size: (usize, usize),
    /// 背景 (term::BG) の画素: ARGB の premultiplied。上の 8 ビットが濃さ
    back: u32,
    full_redraw: bool,
    /// 前に描いたカーソルの場所 (動いたら、前の行も描きなおす)
    last_cursor: (usize, usize),
    // マウスで選ぶ
    /// ポインタの場所 (窓の中)
    ptr: (f64, f64),
    /// 左ボタンを押している (選んでいる途中)
    dragging: bool,
    /// 前に押した時刻と升目と、続けて押した数
    click: (u32, Spot, u32),
    /// 窓の端で流す: 向き (正で上) と、次の時刻
    edge: Option<(isize, u32)>,
    // クリップボード
    data_manager: u32,
    data_device: u32,
    /// 届いている wl_data_offer と、その形。いまのクリップボードのもの (0 はなし)
    offers: HashMap<u32, Vec<String>>,
    offer: u32,
    /// こちらがコピーしたもの (wl_data_source と中身)。前のものも、cancelled が来るまでは貼る人がいるかもしれない
    sources: Vec<(u32, Rc<[u8]>)>,
    /// 貼る人に書いている途中のもの (口、中身、書いた長さ)
    sending: Vec<(OwnedFd, Rc<[u8]>, usize)>,
    /// 貼りつけの、読んでいる途中のもの
    pasting: Option<(OwnedFd, Vec<u8>)>,
    // シェル
    pty: RawFd,
    /// シェルがまだ読んでいないもの (pty に入りきらなかった分)
    input: Vec<u8>,
    child: i32,
    mods: Mods,
    layout: String,
    repeat: Option<(u16, u32)>,
    closed: bool,
    title: String,
    door: Option<door::Door>,
    /// シェルを始めた時刻と、シェルが終わったのを見せて待っているか (すぐ / エラーで終わったとき)
    started: std::time::Instant,
    /// 人か AI が何か打ったか
    typed: bool,
    held: bool,
}

/// 大きさ px の字の升目: 幅、高さ、上の端からベースラインまで
fn cell(font: &glyph::Font, px: u32) -> (usize, usize, i32) {
    let lm = font.line_metrics(px as f32);
    let (w, h) = (font.advance('M', px as f32).ceil() as usize, (lm.ascent - lm.descent + lm.line_gap).ceil() as usize);
    (w.max(1), h.max(1), lm.ascent.ceil() as i32)
}

/// 字の大きさを変えるキーか: Ctrl と、+ のあるキー (Shift はいらない) で 1、- で -1、0 で 0
fn zoom_key(key: u16, mods: &Mods, layout: &str) -> Option<i32> {
    if !mods.ctrl() || mods.alt() {
        return None;
    }
    let mut m = Mods::default();
    let plain = keys::char_of(key, &m, layout);
    m.update(keys::KEY_LEFTSHIFT, true);
    match plain {
        _ if keys::char_of(key, &m, layout) == Some('+') => Some(1),
        Some('-') if !mods.shift() => Some(-1),
        Some('0') if !mods.shift() => Some(0),
        _ => None,
    }
}

fn usage(why: &str) -> ! {
    eprintln!("usage: aiterm [--name name] [--size COLSxROWS] [--at PLACE] [--font PIXELS] [--opacity 0..1] [-e command...] ({}?)", why);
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
    let mut name = None;
    let mut size = (80, 24);
    let mut px = SIZE;
    let mut at = None;
    let mut cmd: Vec<String> = vec![];
    while let Some(a) = args.next() {
        match a.as_str() {
            "-e" => cmd = args.by_ref().collect(),
            "--name" => match args.next().filter(|n| ask::is_name(n)) {
                Some(n) => name = Some(n),
                None => usage("--name a-z, 0-9, - and _"),
            },
            "--size" => match args.next().and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))) {
                Some((w, h)) if (10..=1000).contains(&w) && (3..=1000).contains(&h) => size = (w, h),
                _ => usage("--size 120x36"),
            },
            "--at" => match args.next().and_then(|v| place_of(&v)) {
                Some(p) => at = Some(p),
                None => usage("--at left, right, top, bottom, center or two of them: top-right"),
            },
            "--font" => match args.next().and_then(|v| v.parse().ok()).filter(|v| (SIZES.0..=SIZES.1).contains(v)) {
                Some(v) => px = v,
                None => usage(&format!("--font {}..{}", SIZES.0, SIZES.1)),
            },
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
    let font = glyph::Font::load(FONT).unwrap_or_else(|e| {
        eprintln!("aiterm: {} (aipkg -S aifont)", e);
        exit(1)
    });
    let (cell_w, cell_h, ascent) = cell(&font, px);
    let door = match ask::open(runtime_dir().as_ref(), name.as_deref()) {
        Ok(d) => Some(d),
        Err(e) if name.is_some() => {
            eprintln!("aiterm: {}: {}", name.unwrap(), e);
            exit(1)
        }
        // 入口がなくても、端末としては使える
        Err(e) => {
            eprintln!("aiterm: {}: {} (other programs cannot use this window)", runtime_dir(), e);
            None
        }
    };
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
        emoji: emoji::Emoji::load(emoji::FONT).ok(),
        px,
        px0: px,
        cell_w,
        cell_h,
        ascent,
        term: Term::new(size.0, size.1),
        size,
        back: glass(term::BG, opacity),
        full_redraw: true,
        last_cursor: (0, 0),
        ptr: (0.0, 0.0),
        dragging: false,
        click: (0, (0, 0), 0),
        edge: None,
        data_manager: 0,
        data_device: 0,
        offers: HashMap::new(),
        offer: 0,
        sources: vec![],
        sending: vec![],
        pasting: None,
        pty: -1,
        input: vec![],
        child: 0,
        started: std::time::Instant::now(),
        typed: false,
        held: false,
        mods: Mods::default(),
        layout: keys::layout(),
        repeat: None,
        closed: false,
        title: "aiterm".into(),
        door,
    };
    app.setup(at);
    app.spawn(&cmd);
    app.run();
}

impl App {
    fn new_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// グローバルを集めて、窓を作る。at は、窓を出す場所 (aiwm でなければ、きかない)
    fn setup(&mut self, at: Option<(i32, i32)>) {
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
        let mut placer = 0;
        for (name, iface, ver) in globals {
            let want = match iface.as_str() {
                "wl_compositor" => 4,
                "wl_shm" => 1,
                "wl_seat" => 5,
                "xdg_wm_base" => 2,
                "zwp_text_input_manager_v3" => 1,
                "wl_data_device_manager" => 3,
                "ai_place_manager_v1" if at.is_some() => 1,
                _ => continue,
            };
            let id = self.new_id();
            self.conn.send(reg, 0, &[Arg::U(name), Arg::S(&iface), Arg::U(ver.min(want)), Arg::O(id)]);
            match iface.as_str() {
                "wl_compositor" => self.compositor = id,
                "wl_shm" => self.shm_global = id,
                "wl_seat" => self.seat = id,
                "zwp_text_input_manager_v3" => self.ti_manager = id,
                "wl_data_device_manager" => self.data_manager = id,
                "ai_place_manager_v1" => placer = id,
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
        self.conn.send(self.toplevel, 2, &[Arg::S(&self.title)]);
        self.conn.send(self.toplevel, 3, &[Arg::S("aiterm")]);
        if let Some((x, y)) = at.filter(|_| placer != 0) {
            self.conn.send(placer, 0, &[Arg::O(self.surface), Arg::I(x), Arg::I(y)]);
        }
        if self.seat != 0 {
            self.keyboard = self.new_id();
            self.conn.send(self.seat, 1, &[Arg::O(self.keyboard)]);
            // マウスで選ぶのと、ホイールでスクロールバック
            self.pointer = self.new_id();
            self.conn.send(self.seat, 0, &[Arg::O(self.pointer)]);
            if self.ti_manager != 0 {
                self.text_input = self.new_id();
                self.conn.send(self.ti_manager, 1, &[Arg::O(self.text_input), Arg::O(self.seat)]);
            }
            if self.data_manager != 0 {
                self.data_device = self.new_id();
                self.conn.send(self.data_manager, 1, &[Arg::O(self.data_device), Arg::O(self.seat)]);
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
            let argv: Vec<CString> = if cmd.is_empty() && in_room() {
                // 部屋に入れなければ、aibox がわけを言う。外のシェルは開かない
                vec![CString::new("/usr/bin/aibox").unwrap(), CString::new("term").unwrap()]
            } else if cmd.is_empty() {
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

    /// シェルへ送る。入りきらない分はためておき、読んでもらえたら続きを (大きな貼りつけや、読まない相手でも止まらない)
    fn write_pty(&mut self, b: &[u8]) {
        self.input.extend_from_slice(b);
        self.flush_pty();
    }

    fn flush_pty(&mut self) {
        let n = put(self.pty, &self.input).unwrap_or(self.input.len());
        self.input.drain(..n);
    }

    // ---- 回す ----

    fn run(&mut self) {
        while !self.closed {
            let more = |yes: bool| if yes { libc::POLLOUT } else { 0 };
            let mut pfds = vec![
                libc::pollfd { fd: self.conn.fd, events: libc::POLLIN | more(self.conn.pending_out()), revents: 0 },
                // シェルが終わって待っているあいだは pty を見ない (負の fd は poll が飛ばす)
                libc::pollfd { fd: if self.held { -1 } else { self.pty }, events: libc::POLLIN | more(!self.input.is_empty()), revents: 0 },
                libc::pollfd { fd: self.pasting.as_ref().map_or(-1, |p| p.0.as_raw_fd()), events: libc::POLLIN, revents: 0 },
            ];
            let doors = pfds.len() + self.sending.len();
            pfds.extend(self.sending.iter().map(|s| libc::pollfd { fd: s.0.as_raw_fd(), events: libc::POLLOUT, revents: 0 }));
            if let Some(d) = &self.door {
                d.poll(&mut pfds);
            }
            let wait = |at: u32| (at.wrapping_sub(wl::now_ms()) as i32).clamp(0, 1000);
            let timeout = self.repeat.map(|r| wait(r.1)).into_iter().chain(self.edge.map(|e| wait(e.1))).min().unwrap_or(-1);
            unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as _, timeout) };
            // うしろのもの (貼りつけの口) から: 下で増えたり減ったりする前に
            if pfds[3..doors].iter().any(|p| p.revents != 0) {
                self.sending.retain_mut(|(fd, data, done)| match put(fd.as_raw_fd(), &data[*done..]) {
                    Ok(n) => {
                        *done += n;
                        *done < data.len()
                    }
                    Err(()) => false,
                });
            }
            if pfds[2].revents != 0 {
                self.paste_read();
            }
            if pfds[1].revents & libc::POLLOUT != 0 {
                self.flush_pty();
            }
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
            if pfds[1].revents & !libc::POLLOUT != 0 {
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
                        self.title = t;
                    }
                } else if n == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EAGAIN) {
                    // シェルが終わった。何も打たないのにすぐ (3 秒たたずに) か、エラーで終わったなら、わけを見せてキーを待つ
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
                    if ok && (self.typed || self.started.elapsed() >= std::time::Duration::from_secs(3)) {
                        break;
                    }
                    eprintln!("aiterm: the shell ended ({})", why);
                    self.term.feed(format!("\r\n\x1b[33m[aiterm: the shell ended ({}). press a key to close]\x1b[0m", why).as_bytes());
                    self.held = true;
                    self.full_redraw = true;
                }
            }
            if let Some(mut d) = self.door.take() {
                d.serve(&pfds[doors..], |b| ask::ask(b).map(|a| self.asked(a)));
                self.door = Some(d);
            }
            if let Some((code, at)) = self.repeat {
                if wl::now_ms().wrapping_sub(at) as i32 >= 0 {
                    self.repeat = Some((code, wl::now_ms() + 40));
                    self.send_key(code);
                }
            }
            if let Some((way, at)) = self.edge {
                if wl::now_ms().wrapping_sub(at) as i32 >= 0 {
                    self.edge = Some((way, wl::now_ms() + EDGE_MS));
                    self.term.scroll_view(way);
                    self.term.select_to(self.spot());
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

    /// 入口からの頼み (ask.rs)。答えの 1 行目は、桁 行 カーソルの桁 行 と、いまの様子。2 行目は窓の題、3 行目から画面
    fn asked(&mut self, ask: ask::Ask) -> String {
        if let Some(want) = ask.find {
            let (cw, ch) = (self.cell_w, self.cell_h);
            let at = self.term.find(&want).into_iter().map(|(x, y, w, h)| format!("\n{} {} {} {}", PAD + x * cw, PAD + y * ch, w * cw, h * ch));
            return std::iter::once(std::process::id().to_string()).chain(at).collect();
        }
        if let Some(px) = ask.font {
            self.set_font(px);
        }
        if !ask.send.is_empty() {
            // シェルが終わって待っているなら、キーと同じく、窓を閉じる
            self.closed |= self.held;
            self.term.scroll_view(-(self.term.view as isize));
            self.typed = true;
            self.write_pty(&ask.send);
        }
        let t = &self.term;
        let mut head = format!("{} {} {} {}", t.cols, t.rows, t.cx, t.cy);
        for (yes, word) in [(self.focused, "focused"), (t.app_cursor, "appcursor"), (t.full_screen(), "fullscreen"), (self.held, "ended")] {
            if yes {
                head = head + " " + word;
            }
        }
        // 印 (OSC 133) を出すシェルなら、その様子と、終わったコマンドの数と、さいごの終わりの番号
        let shell = match t.shell {
            term::Shell::Unknown => "",
            term::Shell::Prompt => "prompt",
            term::Shell::More => "more",
            term::Shell::Running => "running",
        };
        if !shell.is_empty() {
            head = format!("{} {} ran={} status={}", head, shell, t.ran, t.status);
        }
        head = format!("{} font={} pid={}", head, self.px, std::process::id());
        format!("{}\n{}\n{}", head, self.title.replace('\n', " "), if ask.last { t.output() } else { t.text(ask.back) })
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
                self.width = self.size.0 * self.cell_w + 2 * PAD;
                self.height = self.size.1 * self.cell_h + 2 * PAD;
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
        } else if id == self.pointer {
            self.pointer_event(m);
        } else if id == self.data_device && id != 0 {
            // data_offer (0): 新しい offer の番号。selection (5): いまのクリップボード (0 なら空)。ほか (ドラッグ) は使わない
            match m.op {
                0 => {
                    self.offers.insert(m.uint(), vec![]);
                }
                5 => {
                    self.offer = m.uint();
                    let now = self.offer;
                    for (old, _) in self.offers.extract_if(|&o, _| o != now) {
                        self.conn.send(old, 2, &[]);
                    }
                }
                _ => {}
            }
        } else if let Some(kinds) = self.offers.get_mut(&id) {
            if m.op == 0 {
                kinds.push(m.string());
            }
        } else if let Some(i) = self.sources.iter().position(|s| s.0 == id) {
            match m.op {
                // send (形、口): 貼る人に書く。すぐには読まないことがあるので、poll の中で少しずつ
                1 => {
                    if let Some(fd) = self.conn.take_fd() {
                        unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) };
                        self.sending.push((unsafe { OwnedFd::from_raw_fd(fd) }, self.sources[i].1.clone(), 0));
                    }
                }
                // cancelled: ほかのものがコピーされた
                2 => {
                    self.conn.send(id, 1, &[]);
                    self.sources.remove(i);
                }
                _ => {}
            }
        }
    }

    // ---- 選ぶ、コピー、貼りつけ ----

    /// ポインタのところの升目の境 (行の通し番号と、左右の近いほうの境)
    fn spot(&self) -> Spot {
        let y = ((self.ptr.1 - PAD as f64) / self.cell_h as f64).clamp(0.0, self.term.rows as f64 - 1.0) as usize;
        let x = ((self.ptr.0 - PAD as f64) / self.cell_w as f64).round().clamp(0.0, self.term.cols as f64) as usize;
        (self.term.line_at(y), x)
    }

    /// wl_pointer: enter (0)、leave (1)、motion (2)、button (3)、axis (4)
    fn pointer_event(&mut self, mut m: wl::Msg) {
        match m.op {
            0 => {
                let (_serial, _surface) = (m.uint(), m.uint());
                self.ptr = (m.fixed(), m.fixed());
            }
            1 => (self.dragging, self.edge) = (false, None),
            2 => {
                let _time = m.uint();
                self.ptr = (m.fixed(), m.fixed());
                if self.dragging {
                    self.term.select_to(self.spot());
                    // 端まで引いたら、離すか戻るまで流しつづける
                    let way = (self.ptr.1 < PAD as f64) as isize - (self.ptr.1 >= (PAD + self.term.rows * self.cell_h) as f64) as isize;
                    self.edge = (way != 0).then(|| (way, self.edge.map_or(wl::now_ms(), |e| e.1)));
                }
            }
            3 => {
                let (_serial, time, button, state) = (m.uint(), m.uint(), m.uint(), m.uint());
                if button != keys::BTN_LEFT as u32 {
                    return;
                }
                (self.dragging, self.edge) = (state == 1, None);
                if state != 1 {
                    return;
                }
                // 続けて押した数は、同じ升目で数える (境でなく: 升目のまんなかで変わらないように)
                let cell = (self.spot().0, ((self.ptr.0 - PAD as f64).max(0.0) / self.cell_w as f64) as usize);
                let n = if time.wrapping_sub(self.click.0) < CLICK_MS && cell == self.click.1 { self.click.2 % 3 + 1 } else { 1 };
                self.click = (time, cell, n);
                if self.mods.shift() && self.term.selected().is_some() {
                    self.term.select_to(self.spot());
                } else if n == 1 {
                    self.term.select(self.spot(), Unit::Char);
                } else {
                    self.term.select(cell, if n == 2 { Unit::Word } else { Unit::Line });
                }
            }
            4 => {
                // 縦 (0) だけ。1 段 (10) で 3 行、負は上へ
                let (_time, axis, v) = (m.uint(), m.uint(), m.fixed());
                if axis == 0 && v != 0.0 {
                    let lines = ((v / 10.0 * 3.0).round() as isize).clamp(-30, 30);
                    self.term.scroll_view(if lines == 0 { -v.signum() as isize } else { -lines });
                    if self.dragging {
                        self.term.select_to(self.spot());
                    }
                }
            }
            _ => {}
        }
    }

    /// 選んだ字をクリップボードに (serial は押したキーのもの)。選んでいなければ何もしない
    fn copy(&mut self, serial: u32) {
        let text: Rc<[u8]> = self.term.selection().as_bytes().into();
        if text.is_empty() || self.data_device == 0 {
            return;
        }
        let id = self.new_id();
        self.conn.send(self.data_manager, 0, &[Arg::O(id)]);
        for t in TEXT {
            self.conn.send(id, 0, &[Arg::S(t)]);
        }
        self.conn.send(self.data_device, 1, &[Arg::O(id), Arg::U(serial)]);
        self.sources.push((id, text));
    }

    /// クリップボードの字を頼む。中身はパイプで届く (自分がコピーしたものかもしれないので、ここで待たずに poll で読む)
    fn paste(&mut self) {
        let Some(kinds) = self.offers.get(&self.offer) else { return };
        let Some(kind) = TEXT.iter().find(|t| kinds.iter().any(|k| k == *t)) else { return };
        let mut p = [0; 2];
        if unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return;
        }
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1])) };
        unsafe { libc::fcntl(p[0], libc::F_SETFL, libc::O_NONBLOCK) };
        self.conn.send_fd(self.offer, 1, &[Arg::S(kind)], w);
        self.pasting = Some((r, vec![]));
    }

    /// 貼りつけの続きを読む。終わりまで読んだらシェルへ
    fn paste_read(&mut self) {
        let Some((fd, data)) = &mut self.pasting else { return };
        let mut buf = [0u8; 65536];
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr() as *mut _, buf.len()) };
        if n > 0 {
            data.extend_from_slice(&buf[..n as usize]);
            if data.len() > PASTE_MAX {
                eprintln!("aiterm: the clipboard has more than {} MiB of text: not pasted", PASTE_MAX >> 20);
                self.pasting = None;
            }
            return;
        }
        if n < 0 && std::io::Error::last_os_error().raw_os_error().is_some_and(again) {
            return;
        }
        let text = String::from_utf8_lossy(&self.pasting.take().unwrap().1).into_owned();
        if n == 0 && !self.held {
            self.term.scroll_view(-(self.term.view as isize));
            self.write_pty(&term::paste_bytes(&text, self.term.bracketed));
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
                let (serial, _time, key, state) = (m.uint(), m.uint(), m.uint() as u16, m.uint());
                let pressed = state == 1;
                if self.mods.update(key, pressed) {
                    return;
                }
                // コピーと貼りつけ (押しつづけてもくり返さない。シェルには送らない)。シェルが終わって待っているあいだも、コピーはできる
                if pressed && self.mods.shift() && !self.mods.alt() {
                    let paste = key == if self.mods.ctrl() { keys::KEY_V } else { keys::KEY_INSERT };
                    let copy = self.mods.ctrl() && key == keys::KEY_C;
                    if copy || paste && !self.held {
                        self.repeat = None;
                        if copy { self.copy(serial) } else { self.paste() }
                        return;
                    }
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
        if let Some(way) = zoom_key(key, &self.mods, &self.layout) {
            return self.set_font(match way {
                0 => 0,
                1 => self.px + STEP,
                _ => self.px.saturating_sub(STEP).max(SIZES.0),
            });
        }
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
        self.typed = true;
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
        self.fit();
    }

    /// 字の大きさを px に (0 なら、はじめのもの)
    fn set_font(&mut self, px: u32) {
        let want = if px == 0 { self.px0 } else { px.clamp(SIZES.0, SIZES.1) };
        let room = |px: u32| {
            let (w, h, _) = cell(&self.font, px);
            self.shm.is_none() || (self.width.saturating_sub(2 * PAD) / w >= ROOM.0 && self.height.saturating_sub(2 * PAD) / h >= ROOM.1)
        };
        // 入らなければ、入るまで小さく (いまより大きくするときだけ)
        let px = (self.px.min(want)..=want).rev().find(|&p| room(p)).unwrap_or(want.min(self.px));
        if px == self.px {
            return;
        }
        self.px = px;
        (self.cell_w, self.cell_h, self.ascent) = cell(&self.font, px);
        self.glyphs.clear();
        if self.shm.is_some() {
            self.fit();
        }
    }

    /// 窓に入る桁と行を、端末とシェルに
    fn fit(&mut self) {
        let cols = self.width.saturating_sub(2 * PAD) / self.cell_w;
        let rows = self.height.saturating_sub(2 * PAD) / self.cell_h;
        self.term.resize(cols, rows);
        if self.pty >= 0 {
            self.set_winsize();
        }
        self.full_redraw = true;
    }

    fn glyph(&mut self, c: char, bold: bool) -> &Glyph {
        let (font, px, w, h, ascent) = (&self.font, self.px as f32, self.cell_w, self.cell_h, self.ascent);
        let emoji = self.emoji.as_ref();
        self.glyphs.entry((c, bold)).or_insert_with(|| {
            if let '\u{2800}'..='\u{28ff}' = c {
                return Glyph { w, h, left: 0, top: ascent, alpha: braille(c as u32 as u8, w, h), color: Vec::new() };
            }
            if let Some(alpha) = block(c, w, h) {
                return Glyph { w, h, left: 0, top: ascent, alpha, color: Vec::new() };
            }
            if !font.has(c)
                && let Some(g) = emoji.and_then(|e| emoji_glyph(e, c, px, w * term::char_width(c).max(1), h, ascent))
            {
                return g;
            }
            let (m, alpha) = font.rasterize(c, px);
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
            Glyph { w: m.width, h: m.height, left: m.xmin, top: m.height as i32 + m.ymin, alpha, color: Vec::new() }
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
        let selected = self.term.selected();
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
            let line = self.term.line_at(row);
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
                if selected.is_some_and(|(a, b)| a <= (line, col) && (line, col) < b) {
                    (fg, bg) = (term::FG, SELECTED);
                }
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
                            let (rgb, a) = g.at(xx, yy, fg);
                            if a == 0 {
                                continue;
                            }
                            let p = &mut px[y as usize * w + x as usize];
                            *p = mix(rgb, *p, a);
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
                            if x < 0 || x as usize >= w {
                                continue;
                            }
                            let (rgb, a) = g.at(xx, yy, term::FG);
                            if a == 0 {
                                continue;
                            }
                            let p = &mut px[y as usize * w + x as usize];
                            *p = mix(rgb, *p, a);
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

/// いまは読めない・書けないだけ
fn again(e: i32) -> bool {
    e == libc::EAGAIN || e == libc::EINTR
}

/// 止まらない口 fd に書けるだけ書いて、書いた長さを返す。相手がいなければ Err
fn put(fd: RawFd, b: &[u8]) -> Result<usize, ()> {
    let mut done = 0;
    while done < b.len() {
        let n = unsafe { libc::write(fd, b[done..].as_ptr() as *const _, b.len() - done) };
        if n < 0 {
            return if std::io::Error::last_os_error().raw_os_error().is_some_and(again) { Ok(done) } else { Err(()) };
        }
        done += n as usize;
    }
    Ok(done)
}

/// 場所の名前を、あいているところの左から・上から何千分の 1 か、に
fn place_of(s: &str) -> Option<(i32, i32)> {
    let (mut x, mut y) = (None, None);
    for word in s.split('-') {
        let (which, v) = match word {
            "left" => (&mut x, 0),
            "right" => (&mut x, 1000),
            "top" => (&mut y, 0),
            "bottom" => (&mut y, 1000),
            "center" if s == word => return Some((500, 500)),
            _ => return None,
        };
        if which.replace(v).is_some() {
            return None;
        }
    }
    Some((x.unwrap_or(500), y.unwrap_or(500)))
}

/// 背景の色 rgb を、濃さ opacity の ARGB (premultiplied) に
fn glass(rgb: u32, opacity: f32) -> u32 {
    let a = (opacity * 255.0).round() as u32;
    let m = |v: u32| (v * a + 127) / 255;
    a << 24 | m(rgb >> 16 & 255) << 16 | m(rgb >> 8 & 255) << 8 | m(rgb & 255)
}

/// 透けない色 fg を、濃さ a で bg (ARGB の premultiplied) に重ねる
/// 絵文字を、cw×ch のマス (2 マスの字なら 2 つぶん) に入る大きさで、まん中に
fn emoji_glyph(e: &emoji::Emoji, c: char, px: f32, cw: usize, ch: usize, ascent: i32) -> Option<Glyph> {
    let (n, g) = e.cluster(&[c])?;
    if n != 1 {
        return None;
    }
    // 字の大きさで作ってみて、マスからはみ出すなら、そのぶん小さく
    let first = e.image(g, px)?;
    let fit = (cw as f32 / first.m.width as f32).min(ch as f32 / first.m.height as f32).min(1.0);
    let img = if fit < 1.0 { e.image(g, px * fit)? } else { first };
    let (w, h) = (img.m.width, img.m.height);
    let alpha = img.px.iter().map(|p| p[3]).collect();
    let color = img.px.iter().map(|p| (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32).collect();
    // 横はマスのまん中、縦はベースラインに置いて、下にはみ出すなら上げる
    let left = (cw as i32 - w as i32) / 2;
    let top = (h as i32 + img.m.ymin).min(ascent).max(h as i32 - (ch as i32 - ascent));
    Some(Glyph { w, h, left, top, alpha, color })
}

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

/// 塗りの字 (U+2580 から 259f) の絵。フォントの字は升目より少し細く、ならべると間に線が見えるので、升目いっぱいに塗る。
/// 境は画素にそろえる: 上半分と下半分のように、あわせて 1 升になる 2 つは、重なりもすきまもない
fn block(c: char, w: usize, h: usize) -> Option<Vec<u8>> {
    let (x, y) = (|k: usize| (w * k + 4) / 8, |k: usize| (h * k + 4) / 8);
    let n = match c {
        '\u{2580}'..='\u{259f}' => c as usize - 0x2580,
        _ => return None,
    };
    let mut alpha = vec![0; w * h];
    let mut fill = |x0, x1, y0, y1, a| (y0..y1).for_each(|y: usize| alpha[y * w + x0..y * w + x1].fill(a));
    match n {
        0x00 => fill(0, w, 0, y(4), 255),
        0x01..=0x08 => fill(0, w, y(8 - n), h, 255),
        0x09..=0x0f => fill(0, x(16 - n), 0, h, 255),
        0x10 => fill(x(4), w, 0, h, 255),
        0x11..=0x13 => fill(0, w, 0, h, [64, 128, 191][n - 0x11]),
        0x14 => fill(0, w, 0, y(1), 255),
        0x15 => fill(x(7), w, 0, h, 255),
        // 4 つに分けたうちの、左上 1、右上 2、左下 4、右下 8
        _ => {
            let parts = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][n - 0x16];
            for i in (0..4).filter(|i| parts >> i & 1 == 1) {
                let (right, low) = (i & 1, i >> 1);
                fill(right * x(4), if right == 1 { w } else { x(4) }, low * y(4), if low == 1 { h } else { y(4) }, 255);
            }
        }
    }
    Some(alpha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_fills_the_cell() {
        for (w, h) in [(10, 19), (9, 20), (7, 13)] {
            let sum = |cs: &str| -> Vec<u32> {
                let mut v = vec![0; w * h];
                cs.chars().for_each(|c| v.iter_mut().zip(block(c, w, h).unwrap()).for_each(|(s, a)| *s += a as u32));
                v
            };
            let full = vec![255; w * h];
            for pair in ["█", "▀▄", "▌▐", "▔▇", "▉▕", "▖▝▘▗", "▞▚", "▙▝", "▛▗", "▜▖", "▟▘"] {
                assert_eq!(sum(pair), full, "{} {}x{}", pair, w, h);
            }
            assert!(sum("░").iter().all(|&a| a == 64) && sum("▓").iter().all(|&a| a == 191));
            assert!(block('▁', w, h).unwrap()[(h - 1) * w] == 255 && block('▁', w, h).unwrap()[(h / 2) * w] == 0);
        }
        assert!(block('─', 10, 19).is_none() && block('■', 10, 19).is_none());
    }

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
    fn places() {
        for (name, at) in [("right", (1000, 500)), ("top", (500, 0)), ("top-right", (1000, 0)), ("left-bottom", (0, 1000)), ("center", (500, 500))] {
            assert_eq!(place_of(name), Some(at), "{}", name);
        }
        for bad in ["", "up", "left-right", "top-top", "center-left", "left-center", "top-left-right"] {
            assert_eq!(place_of(bad), None, "{}", bad);
        }
    }

    #[test]
    fn zoom_keys() {
        let key = |mods: &[u16], key: u16, layout: &str| {
            let mut m = Mods::default();
            mods.iter().for_each(|&k| assert!(m.update(k, true)));
            zoom_key(key, &m, layout)
        };
        let (ctrl, shift, alt) = (keys::KEY_LEFTCTRL, keys::KEY_LEFTSHIFT, keys::KEY_LEFTALT);
        // - 0 と、+ のあるキー (us は = のところ、jp は ; のところ)
        assert_eq!([12, 11, 13].map(|k| key(&[ctrl], k, "us")), [Some(-1), Some(0), Some(1)]);
        assert_eq!([12, 11, 39].map(|k| key(&[ctrl], k, "jp")), [Some(-1), Some(0), Some(1)]);
        assert_eq!((key(&[ctrl, shift], 13, "us"), key(&[ctrl, shift], 39, "jp")), (Some(1), Some(1)));
        // Ctrl+_ や、Ctrl のないもの、Alt のあるものは、シェルへ
        assert_eq!((key(&[ctrl, shift], 12, "us"), key(&[], 13, "us"), key(&[ctrl, alt], 13, "us"), key(&[ctrl], 13, "jp")), (None, None, None, None));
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
