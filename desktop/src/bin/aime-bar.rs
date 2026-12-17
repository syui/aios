// aime-bar: aiwm のバーの、日本語入力 (aime) のアイコン (あ / A)
//   aime-bar bar     aime serve と aime-wayland を動かしておき、いまのモードの字を標準出力に 1 行ずつ
//   aime-bar panel   押すと出る小さな窓: ひらがなか英数をえらぶ。辞書とモデルがまだなら、取ってくるボタンも
//   モードは ~/.cache/aime/mode (「あ」か「A」)。aime-wayland が書き、ほかが書きかえれば aime-wayland もそれに合わせる
#[path = "../lib/glyph.rs"]
mod glyph;
#[path = "../lib/panel.rs"]
mod panel;
#[path = "../lib/text.rs"]
mod text;
#[path = "../lib/wl.rs"]
mod wl;

use panel::{Event, Panel, Rect};
use std::fs;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};
use std::time::{Duration, Instant};

const APP: &str = "aime-bar";
/// 日本語と英数
const MODES: [&str; 2] = ["あ", "A"];
const CHECK: &str = "\u{f012c}";
const DOWNLOAD: &str = "\u{f01da}";

const W: i32 = 260;
const PAD: i32 = 16;
const ROW: i32 = 34;
const HEAD: i32 = 38;
const KEY_ESC: u16 = 1;

fn say(en: &'static str, ja: &'static str) -> &'static str {
    if panel::japanese() { ja } else { en }
}

fn dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into())).join(".cache/aime")
}

/// いまのモード (MODES の番号)。まだなければ英数 (aime-wayland のはじめと同じ)
fn mode() -> usize {
    let t = fs::read_to_string(dir().join("mode")).unwrap_or_default();
    MODES.iter().position(|m| t.trim() == *m).unwrap_or(1)
}

/// 変換の用意 (aime setup の取ってくる、辞書とモデル) ができているか
fn ready() -> bool {
    let v = dir().join("v2");
    v.join("sysdict.bin").exists() && v.join("models/zenz-v3.2-small.gguf").exists()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice() {
        ["--version" | "-V"] => {
            println!("aime-bar {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["bar"] => bar().map_err(|e| e.to_string()),
        ["panel"] => run_panel(),
        _ => {
            eprintln!("usage: aime-bar [bar | panel]");
            exit(2)
        }
    };
    if let Err(e) = r {
        eprintln!("aime-bar: {}", e);
        exit(1);
    }
}

// ---- アイコン ----

/// ~/.cache/aime の中のファイルの変わったのを知る口
fn watch() -> std::io::Result<OwnedFd> {
    use std::os::unix::fs::PermissionsExt;
    let d = dir();
    fs::create_dir_all(&d)?;
    fs::set_permissions(&d, fs::Permissions::from_mode(0o700))?;
    let path = std::ffi::CString::new(d.into_os_string().into_encoded_bytes())?;
    unsafe {
        let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        if libc::inotify_add_watch(fd.as_raw_fd(), path.as_ptr(), libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO) < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(fd)
    }
}

fn drain(fd: RawFd) {
    let mut b = [0u8; 4096];
    while unsafe { libc::read(fd, b.as_mut_ptr() as *mut _, b.len()) } > 0 {}
}

fn bar() -> std::io::Result<()> {
    let w = watch()?;
    // 変換のサーバーは、用意ができていて、ほかに動いているものがないときだけ
    keep(&["aime", "serve"], || ready() && std::os::unix::net::UnixStream::connect(dir().join("aime.sock")).is_err());
    keep(&["aime-wayland"], || true);
    let mut last = None;
    loop {
        let m = mode();
        if last != Some(m) {
            last = Some(m);
            let mut o = std::io::stdout();
            writeln!(o, "{}", MODES[m]).and_then(|_| o.flush())?;
        }
        // aiwm が終わったら (標準出力の読み手がいなくなったら) 終わる
        let mut p = [libc::pollfd { fd: w.as_raw_fd(), events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: 1, events: 0, revents: 0 }];
        unsafe { libc::poll(p.as_mut_ptr(), 2, -1) };
        if p[1].revents != 0 {
            return Ok(());
        }
        drain(w.as_raw_fd());
    }
}

/// cmd を動かしておく: want のあいだ、終わったらまた (すぐ終わるものは、間をのばしながら)。aime-bar が終われば、いっしょに終わる
fn keep(cmd: &'static [&'static str], want: fn() -> bool) {
    std::thread::spawn(move || {
        let mut wait = 5;
        loop {
            if want() {
                let t = Instant::now();
                let mut c = Command::new(cmd[0]);
                c.args(&cmd[1..]).stdin(Stdio::null()).stdout(Stdio::null());
                unsafe {
                    c.pre_exec(|| {
                        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                        Ok(())
                    });
                }
                let r = c.spawn().and_then(|mut c| c.wait());
                eprintln!("aime-bar: {}: {}", cmd.join(" "), r.map_or_else(|e| e.to_string(), |s| s.to_string()));
                wait = if t.elapsed() > Duration::from_secs(60) { 1 } else { (wait * 2).min(60) };
            } else {
                wait = 2;
            }
            std::thread::sleep(Duration::from_secs(wait));
        }
    });
}

// ---- 用意 (aime setup) ----

/// aime setup が動いているか。動いているあいだ、その子が setup.lock の flock を持つ
fn setting_up() -> bool {
    lock().is_none()
}

fn lock() -> Option<fs::File> {
    let f = fs::OpenOptions::new().create(true).append(true).open(dir().join("setup.lock")).ok()?;
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(f)
}

/// aime setup を、この窓が閉じても続くように動かす。出すものは ~/.cache/aime/setup.log に
fn setup() -> std::io::Result<()> {
    let Some(f) = lock() else { return Ok(()) };
    let log = fs::File::create(dir().join("setup.log"))?;
    let fd = f.as_raw_fd();
    let mut c = Command::new("aime");
    c.arg("setup").stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    unsafe {
        c.pre_exec(move || {
            libc::setsid();
            // ロックごと渡す
            libc::fcntl(fd, libc::F_SETFD, 0);
            Ok(())
        });
    }
    c.spawn().map(|_| ())
}

/// 取ってきた大きさ (MB)
fn fetched() -> u64 {
    fn size(d: &Path) -> u64 {
        let entries = fs::read_dir(d).into_iter().flatten().flatten();
        entries.filter_map(|e| e.metadata().ok().map(|m| if m.is_dir() { size(&e.path()) } else { m.len() })).sum()
    }
    (size(&dir().join("mozc")) + size(&dir().join("v2/models"))) >> 20
}

// ---- 押すと出る窓 ----

#[derive(Clone, Copy, PartialEq)]
enum Need {
    Nothing,
    Setup,
    Running(u64),
}

impl Need {
    fn now() -> Need {
        if setting_up() {
            Need::Running(fetched())
        } else if ready() {
            Need::Nothing
        } else {
            Need::Setup
        }
    }

    fn height(self) -> i32 {
        HEAD + 2 * ROW + if self == Need::Nothing { 8 } else { 8 + ROW + 8 }
    }
}

/// 行の場所。0 と 1 はモード、2 は用意
fn row(i: usize) -> Rect {
    Rect { x: 8, y: HEAD + ROW * i as i32 + if i == 2 { 8 } else { 0 }, w: W - 16, h: ROW }
}

fn run_panel() -> Result<(), String> {
    fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
    let mut need = Need::now();
    let mut p = Panel::open(APP, say("Input", "日本語入力"), W, need.height())?;
    let (mut over, mut dirty) = (None, true);
    while !p.closed {
        if dirty {
            p.resize(W, need.height())?;
            paint(&mut p, mode(), need, over);
            dirty = false;
        }
        let (events, _) = p.wait(&[], if need == Need::Nothing { -1 } else { 500 });
        let now = Need::now();
        dirty |= now != need;
        need = now;
        let hit = |x: i32, y: i32| (0..if need == Need::Setup { 3 } else { 2 }).find(|&i| row(i).has(x, y));
        for e in events {
            match e {
                Event::Key(KEY_ESC) => return Ok(()),
                Event::Move(x, y) if hit(x, y) != over => (over, dirty) = (hit(x, y), true),
                Event::Leave => (over, dirty) = (None, true),
                Event::Down(x, y) => match hit(x, y) {
                    Some(2) => {
                        setup().map_err(|e| format!("aime setup: {}", e))?;
                        (over, dirty) = (None, true);
                    }
                    Some(i) => return fs::write(dir().join("mode"), MODES[i]).map_err(|e| e.to_string()),
                    None => {}
                },
                _ => {}
            }
        }
    }
    Ok(())
}

fn paint(p: &mut Panel, mode: usize, need: Need, over: Option<usize>) {
    p.clear();
    p.draw(say("Input", "日本語入力"), PAD, 26, panel::FONT_SIZE, panel::FG);
    let keys = say("Ctrl+Space", "半角/全角");
    let w = p.text.width(keys, panel::SMALL);
    p.draw(keys, W - PAD - w, 26, panel::SMALL, panel::DIM);
    let line = |p: &mut Panel, i: usize, icon: &str, on: bool, label: &str| {
        let r = row(i);
        if over == Some(i) {
            p.image.round(r, 8, panel::FILL, 255);
        }
        let mid = r.y + r.h / 2;
        p.image.round(Rect { x: r.x + 8, y: mid - 12, w: 24, h: 24 }, 12, if on { panel::ACCENT } else { 0x3a4152 }, 255);
        p.icon(icon, r.x + 20, mid, 14.0, if on { panel::ON_ACCENT } else { panel::FG });
        p.draw_in(label, r.x + 42, mid + 5, r.w - 72, panel::FONT_SIZE, panel::FG);
        if on {
            p.icon(CHECK, r.x + r.w - 16, mid, 16.0, panel::ACCENT);
        }
    };
    line(p, 0, MODES[0], mode == 0, say("Hiragana", "ひらがな"));
    line(p, 1, MODES[1], mode == 1, say("English", "英数"));
    if need != Need::Nothing {
        let r = row(2);
        p.image.fill(Rect { x: PAD, y: r.y - 5, w: W - 2 * PAD, h: 1 }, panel::LINE);
        let text = match need {
            Need::Running(mb) => format!("{} {} MB", say("Downloading", "取ってきている"), mb),
            _ => say("Get dictionary", "辞書を取ってくる").to_string(),
        };
        line(p, 2, DOWNLOAD, false, &text);
    }
    p.show();
}
