// aibt: Bluetooth のマウス、キーボード、ゲームのコントローラー (aiwm のバーのアイコンと、押すと出る小さな窓。コマンドでも)
//   aibt                     いまの様子と、覚えている装置
//   aibt on|off              使う / やめる
//   aibt scan [秒]           さがす (既定 20 秒)
//   aibt connect 装置        つなぐ (はじめてなら、ペアリングもする)。装置は、番地か、名前の一部
//   aibt disconnect 装置     切る
//   aibt forget 装置         忘れる
//   aibt daemon [--hci PATH] Bluetooth の係 (aibt.service)
//   aibt bar / aibt panel    aiwm が動かす (/etc/aiwm/config の item aibt)
#[path = "../bt/mod.rs"]
mod bt;
#[path = "../lib/emoji.rs"]
mod emoji;
#[path = "../lib/glyph.rs"]
mod glyph;
#[path = "../lib/keys.rs"]
mod keys;
#[path = "../lib/panel.rs"]
mod panel;
#[path = "../lib/text.rs"]
mod text;
#[path = "../lib/wl.rs"]
mod wl;

use panel::{Event, Panel, Rect};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::process::exit;
use std::time::{Duration, Instant};

const BLUETOOTH: &str = "\u{f00af}";
const CONNECTED: &str = "\u{f00b1}";
const OFF: &str = "\u{f00b2}";
const MOUSE: &str = "\u{f037d}";
const KEYBOARD: &str = "\u{f030c}";
const GAMEPAD: &str = "\u{f0297}";
const CLOSE: &str = "\u{f0156}";
const CHECK: &str = "\u{f012c}";

fn say(en: &'static str, ja: &'static str) -> &'static str {
    if panel::japanese() { ja } else { en }
}

fn usage() -> ! {
    eprintln!("usage: aibt [on|off | scan [SECONDS] | connect DEVICE | disconnect DEVICE | forget DEVICE | daemon [--hci PATH] | bar | panel]");
    exit(2)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match a[..] {
        [] => State::now().map(|s| show(&s)),
        ["on" | "off"] => ask(a[0]),
        ["scan"] => scan(20),
        ["scan", n] => scan(n.parse().unwrap_or_else(|_| usage())),
        ["connect", ref d @ ..] if !d.is_empty() => connect(&d.join(" ")),
        ["disconnect" | "forget", ref d @ ..] if !d.is_empty() => named(&d.join(" ")).and_then(|d| ask(&format!("{} {}", a[0], d.addr))),
        ["daemon"] => bt::daemon::run(None),
        ["daemon", "--hci", p] => bt::daemon::run(Some(p.into())),
        ["bar"] => bar(),
        ["panel"] => run_panel(),
        _ => usage(),
    };
    if let Err(e) = r {
        eprintln!("aibt: {}", e);
        exit(1);
    }
}

// ---- 係との話 ----

#[derive(Clone, Default, PartialEq)]
struct Dev {
    addr: String,
    kind: String,
    now: String,
    paired: bool,
    battery: Option<u8>,
    name: String,
}

impl Dev {
    fn on(&self) -> bool {
        self.now == "on"
    }

    fn icon(&self) -> &'static str {
        match &self.kind[..] {
            "mouse" => MOUSE,
            "keyboard" => KEYBOARD,
            "gamepad" => GAMEPAD,
            _ => BLUETOOTH,
        }
    }

    fn state(&self) -> String {
        match (&self.now[..], self.battery) {
            ("on", Some(b)) => format!("{}%", b),
            ("on", None) => say("connected", "接続中").into(),
            ("trying", _) => say("connecting…", "接続しています…").into(),
            _ if self.paired => say("not connected", "未接続").into(),
            _ => String::new(),
        }
    }
}

/// 係の様子 (bt/store.rs の State::text)
#[derive(Clone, Default, PartialEq)]
struct State {
    power: bool,
    adapter: bool,
    search: bool,
    passkey: Option<(String, String)>,
    error: Option<String>,
    devs: Vec<Dev>,
}

impl State {
    fn parse(s: &str) -> State {
        let mut r = State::default();
        for l in s.lines() {
            let (k, v) = l.split_once(' ').unwrap_or((l, ""));
            match k {
                "power" => r.power = v == "1",
                "adapter" => r.adapter = v == "1",
                "search" => r.search = v == "1",
                "passkey" => r.passkey = v.split_once(' ').map(|(a, n)| (a.into(), n.into())),
                "error" => r.error = Some(v.into()),
                "dev" => {
                    if let [addr, kind, now, paired, battery, name] = v.splitn(6, ' ').collect::<Vec<_>>()[..] {
                        r.devs.push(Dev { addr: addr.into(), kind: kind.into(), now: now.into(), paired: paired == "paired", battery: battery.parse().ok(), name: name.into() });
                    }
                }
                _ => {}
            }
        }
        r
    }

    fn now() -> Result<State, String> {
        let mut c = dial("state")?;
        let mut s = String::new();
        while !s.ends_with(".\n") {
            if c.read_line(&mut s).map_err(|e| e.to_string())? == 0 {
                return Err("the daemon closed the connection".into());
            }
        }
        Ok(State::parse(&s))
    }

    fn icon(&self) -> &'static str {
        match (self.adapter, self.devs.iter().any(Dev::on)) {
            (false, _) => OFF,
            (true, true) => CONNECTED,
            _ => BLUETOOTH,
        }
    }
}

fn dial(line: &str) -> Result<BufReader<UnixStream>, String> {
    let p = bt::daemon::socket();
    let mut c = UnixStream::connect(&p).map_err(|e| format!("{}: {} (sudo systemctl start aibt)", p, e))?;
    c.write_all(format!("{}\n", line).as_bytes()).map_err(|e| e.to_string())?;
    Ok(BufReader::new(c))
}

fn ask(line: &str) -> Result<(), String> {
    let mut s = String::new();
    dial(line)?.read_line(&mut s).map_err(|e| e.to_string())?;
    match s.trim().split_once(' ') {
        Some(("error", e)) => Err(e.into()),
        _ => Ok(()),
    }
}

fn named(s: &str) -> Result<Dev, String> {
    let low = s.to_lowercase();
    let all = State::now()?.devs;
    let hit = all.iter().find(|d| d.addr.eq_ignore_ascii_case(s)).or_else(|| all.iter().find(|d| d.name.to_lowercase().contains(&low)));
    hit.cloned().ok_or_else(|| format!("no device '{}' (aibt scan)", s))
}

fn line(d: &Dev) {
    println!("{} {}  {}  {}  {}", if d.on() { "*" } else { " " }, d.addr, d.name, d.kind, if d.paired { d.state() } else { say("new", "新しい").into() });
}

fn show(s: &State) {
    println!("{}", if s.adapter { say("on", "オン") } else if s.power { say("no adapter", "Bluetooth の部品がない") } else { say("off", "オフ") });
    s.devs.iter().for_each(line);
    if let Some(e) = &s.error {
        println!("{}", e);
    }
}

fn scan(secs: u64) -> Result<(), String> {
    ask(&format!("scan {}", secs))?;
    let until = Instant::now() + Duration::from_secs(secs + 15);
    let mut seen: Vec<Dev> = vec![];
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let s = State::now()?;
        for d in &s.devs {
            // 名前は、あとから分かることがある
            if !seen.iter().any(|x| x.addr == d.addr && x.name == d.name) {
                line(d);
                seen.push(d.clone());
            }
        }
        if !s.search || Instant::now() > until {
            return Ok(());
        }
    }
}

fn connect(name: &str) -> Result<(), String> {
    let d = named(name)?;
    ask(&format!("connect {}", d.addr))?;
    let mut told = None;
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let s = State::now()?;
        if s.passkey != told {
            told = s.passkey.clone();
            if let Some((_, n)) = &told {
                println!("{} {}", say("type this on the device, then Enter:", "装置でこの数字を打って、Enter:"), n);
            }
        }
        match s.devs.iter().find(|x| x.addr == d.addr) {
            Some(x) if x.on() => {
                line(x);
                return Ok(());
            }
            Some(x) if x.now == "trying" => {}
            _ => return Err(s.error.unwrap_or("not connected".into())),
        }
    }
}

// ---- バーと窓 ----

/// 係から、変わるたびに届く様子
struct Watch {
    io: Option<BufReader<UnixStream>>,
    part: Vec<u8>,
}

impl Watch {
    fn new() -> Watch {
        let mut w = Watch { io: None, part: vec![] };
        w.dial();
        w
    }

    fn dial(&mut self) {
        self.io = dial("watch").ok();
        self.part.clear();
        if let Some(c) = &self.io {
            let _ = c.get_ref().set_nonblocking(true);
        }
    }

    fn fds(&self) -> Vec<i32> {
        self.io.iter().map(|c| c.get_ref().as_raw_fd()).collect()
    }

    /// 読めるだけ読んで、いちばん新しいもの。係がいなくなったら、空の様子
    fn read(&mut self) -> Option<State> {
        let Some(c) = &mut self.io else {
            self.dial();
            return None;
        };
        let mut b = [0u8; 4096];
        loop {
            match c.get_mut().read(&mut b) {
                Ok(n) if n > 0 => self.part.extend(&b[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                _ => {
                    self.io = None;
                    return Some(State::default());
                }
            }
        }
        let s = String::from_utf8_lossy(&self.part).into_owned();
        let end = s.rfind("\n.\n")? + 3;
        let all = &s[..end];
        let from = all[..end - 3].rfind("\n.\n").map_or(0, |i| i + 3);
        let r = State::parse(&all[from..]);
        self.part = s.as_bytes()[end..].to_vec();
        Some(r)
    }
}

/// アイコンを標準出力に。つながったら、オンとオフで変わる
fn bar() -> Result<(), String> {
    let mut w = Watch::new();
    let (mut s, mut last) = (State::default(), "");
    loop {
        if let Some(n) = w.read() {
            s = n;
        }
        if s.icon() != last {
            last = s.icon();
            let mut o = std::io::stdout();
            if writeln!(o, "{}", last).and_then(|_| o.flush()).is_err() {
                return Ok(());
            }
        }
        // aiwm が終わったら (標準出力の読み手がいなくなったら) 終わる。係がいなければ、ときどき見る
        let mut p: Vec<libc::pollfd> = w.fds().iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        let wait = if p.is_empty() { 3000 } else { -1 };
        p.push(libc::pollfd { fd: 1, events: 0, revents: 0 });
        unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, wait) };
        if p.last().unwrap().revents != 0 {
            return Ok(());
        }
    }
}

const W: i32 = 320;
const PAD: i32 = 16;
const ROW: i32 = 34;
const HEAD: i32 = 44;
/// 一覧に出す数 (新しい装置)
const NEW: usize = 6;

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Power,
    Search,
    Dev(usize),
    Forget(usize),
}

struct Layout {
    known: i32,
    new: i32,
    rows: Vec<(usize, Rect)>,
    search: Rect,
    note: Vec<String>,
    h: i32,
}

/// 長い文を、幅で折る
fn wrap(p: &Panel, s: &str, w: i32) -> Vec<String> {
    let mut v = vec![String::new()];
    for word in s.split_inclusive(|c: char| c == ' ' || !c.is_ascii()) {
        let l = v.last_mut().unwrap();
        if !l.is_empty() && p.text.width(&format!("{}{}", l, word.trim_end()), panel::SMALL) > w {
            v.push(word.into());
        } else {
            l.push_str(word);
        }
    }
    v.truncate(4);
    v
}

fn layout(p: &Panel, s: &State) -> Layout {
    let mut y = HEAD;
    let mut rows = vec![];
    let mut group = |paired: bool, max: usize, y: &mut i32| {
        for (i, _) in s.devs.iter().enumerate().filter(|(_, d)| d.paired == paired).take(max) {
            rows.push((i, Rect { x: 8, y: *y, w: W - 16, h: ROW }));
            *y += ROW;
        }
    };
    let mut l = Layout { known: 0, new: 0, rows: vec![], search: Rect { x: 0, y: 0, w: 0, h: 0 }, note: vec![], h: 0 };
    if s.adapter {
        if s.devs.iter().any(|d| d.paired) {
            l.known = y;
            y += 24;
            group(true, 8, &mut y);
            y += 6;
        }
        if s.devs.iter().any(|d| !d.paired) {
            l.new = y;
            y += 24;
            group(false, NEW, &mut y);
            y += 6;
        }
        l.search = Rect { x: PAD, y: y + 6, w: W - 2 * PAD, h: 32 };
        y += 46;
    }
    l.rows = rows;
    let note = if let Some((_, n)) = &s.passkey {
        format!("{} {}", say("Type this on the device, then Enter:", "装置でこの数字を打って、Enter を押してね:"), n)
    } else if let Some(e) = &s.error {
        e.clone()
    } else if !s.adapter && s.power {
        say("No Bluetooth adapter", "Bluetooth の部品が見つかりません").into()
    } else if s.search && !s.devs.iter().any(|d| !d.paired) {
        say("Put the device into pairing mode", "つなぎたいものを、ペアリングの状態にしてください (PS5 は、Create と PS を長押し)").into()
    } else {
        String::new()
    };
    if !note.is_empty() {
        l.note = wrap(p, &note, W - 2 * PAD);
        y += 4 + 18 * l.note.len() as i32;
    }
    l.h = y + 8;
    l
}

fn cross(r: &Rect) -> Rect {
    Rect { x: r.x + r.w - 32, y: r.y + 3, w: 28, h: r.h - 6 }
}

fn hit(l: &Layout, s: &State, x: i32, y: i32) -> Option<Hit> {
    if y < HEAD {
        return (x > W - PAD - 60).then_some(Hit::Power);
    }
    if l.search.has(x, y) {
        return Some(Hit::Search);
    }
    let (i, r) = l.rows.iter().find(|(_, r)| r.has(x, y))?;
    Some(if s.devs[*i].paired && cross(r).has(x, y) { Hit::Forget(*i) } else { Hit::Dev(*i) })
}

fn paint(p: &mut Panel, s: &State, l: &Layout, over: Option<Hit>, sure: Option<&str>) {
    p.clear();
    p.draw("Bluetooth", PAD, 28, panel::FONT_SIZE, panel::FG);
    p.switch(W - PAD - 40, 12, s.power);
    for (y, t) in [(l.known, say("My devices", "自分のデバイス")), (l.new, say("Nearby", "近くのデバイス"))] {
        if y != 0 {
            p.image.fill(Rect { x: PAD, y, w: W - 2 * PAD, h: 1 }, panel::LINE);
            p.draw(t, PAD, y + 17, panel::SMALL, panel::DIM);
        }
    }
    for &(i, r) in &l.rows {
        let d = &s.devs[i];
        let mine = matches!(over, Some(Hit::Dev(n) | Hit::Forget(n)) if n == i);
        if mine {
            p.image.round(r, 8, panel::FILL, 255);
        }
        let mid = r.y + r.h / 2;
        p.image.round(Rect { x: r.x + 8, y: mid - 12, w: 24, h: 24 }, 12, if d.on() { panel::ACCENT } else { 0x3a4152 }, 255);
        p.icon(d.icon(), r.x + 20, mid, 14.0, if d.on() { panel::ON_ACCENT } else { panel::FG });
        let asked = sure == Some(&d.addr);
        let (t, right) = if asked { (say("forget?", "忘れる?").to_string(), 36) } else { (d.state(), if mine && d.paired { 36 } else { 12 }) };
        let w = p.text.width(&t, panel::SMALL);
        p.draw(&t, r.x + r.w - right - w, mid + 4, panel::SMALL, if asked { panel::ACCENT } else { panel::DIM });
        p.draw_in(&d.name, r.x + 42, mid + 5, r.w - 42 - right - w - 8, panel::FONT_SIZE, panel::FG);
        if d.paired && (mine || asked) {
            let c = cross(&r);
            p.icon(if asked { CHECK } else { CLOSE }, c.x + c.w / 2, mid, 14.0, if over == Some(Hit::Forget(i)) { panel::FG } else { panel::DIM });
        }
    }
    if l.search.w != 0 {
        p.image.round(l.search, 8, if over == Some(Hit::Search) { 0x3a4152 } else { panel::FILL }, 255);
        let t = if s.search { say("Searching… (press to stop)", "さがしています… (押すとやめる)") } else { say("Search for devices", "デバイスをさがす") };
        let w = p.text.width(t, panel::SMALL);
        p.draw(t, l.search.x + (l.search.w - w) / 2, l.search.y + 21, panel::SMALL, panel::FG);
    }
    for (i, n) in l.note.iter().enumerate() {
        let y = l.h - 12 - 18 * (l.note.len() - 1 - i) as i32;
        p.draw_in(n, PAD, y, W - 2 * PAD, panel::SMALL, if s.passkey.is_some() { panel::ACCENT } else { panel::DIM });
    }
    p.show();
}

fn run_panel() -> Result<(), String> {
    let mut w = Watch::new();
    let mut s = State::now().unwrap_or(State { error: Some(say("The Bluetooth service is not running (sudo systemctl enable --now aibt)", "Bluetooth の係が動いていません (sudo systemctl enable --now aibt)").into()), ..State::default() });
    let mut p = Panel::open("aibt", "aibt", W, 200)?;
    let mut over = None;
    // 忘れていいかを聞いている装置
    let mut sure: Option<String> = None;
    let r = loop {
        let l = layout(&p, &s);
        p.resize(W, l.h)?;
        paint(&mut p, &s, &l, over, sure.as_deref());
        let (events, ready) = p.wait(&w.fds(), if w.io.is_some() { -1 } else { 2000 });
        if p.closed {
            break Ok(());
        }
        let mut r = Ok(());
        let mut quit = false;
        for e in events {
            match e {
                Event::Down(x, y) => {
                    let h = hit(&l, &s, x, y);
                    let was = sure.take();
                    r = match h {
                        Some(Hit::Power) => ask(if s.power { "off" } else { "on" }),
                        Some(Hit::Search) => ask(if s.search { "stop" } else { "scan 60" }),
                        Some(Hit::Dev(i)) => {
                            let d = &s.devs[i];
                            match &d.now[..] {
                                "on" => ask(&format!("disconnect {}", d.addr)),
                                "trying" => Ok(()),
                                _ => ask(&format!("connect {}", d.addr)),
                            }
                        }
                        Some(Hit::Forget(i)) if was.as_ref() == Some(&s.devs[i].addr) => ask(&format!("forget {}", s.devs[i].addr)),
                        Some(Hit::Forget(i)) => {
                            sure = Some(s.devs[i].addr.clone());
                            Ok(())
                        }
                        None => Ok(()),
                    };
                }
                Event::Move(x, y) => over = hit(&l, &s, x, y),
                Event::Leave => over = None,
                Event::Key(keys::KEY_ESC) => quit = true,
                _ => {}
            }
        }
        if quit {
            break Ok(());
        }
        if (ready.contains(&true) || w.io.is_none())
            && let Some(n) = w.read()
        {
            if n.devs.len() != s.devs.len() {
                over = None;
            }
            s = n;
        }
        if let Err(e) = r {
            s.error = Some(e);
        }
    };
    // 窓を閉じたら、さがすのもやめる (見つけたものは、つぎに開くまで)
    if s.search {
        let _ = ask("stop");
    }
    let _ = ask("clear");
    r
}
