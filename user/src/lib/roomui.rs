// aibox のバーのアイコン (aibox bar) と、押すと出る窓 (aibox panel)。窓の部品は aiwm のほかのアイコンと同じもの (ai/kit の aikit-window)
//   アイコン: 白い箱のふちは外、色のついた箱は部屋 (新しい端末が開くところ)。窓で選ぶと、それが切りかえ。もう開いている端末は変わらない
//   作る (New room) は、うしろで aibox new を動かす。窓を閉じても続き、しくじれば、わけが次に開いたときにも出る
use crate::{keys, panel};
use crate::room::{self, R};
use panel::{Event, Panel, Rect};
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

const OUT: &str = "\u{f01a7}";
const IN: &str = "\u{f01a6}";
const CONSOLE: &str = "\u{f018d}";
const PLUS: &str = "\u{f0415}";
const CYAN: u32 = 0x5f_d7ff;
const W: i32 = 300;
const HEAD: i32 = 42;
const ROW: i32 = 38;
const PAD: i32 = 16;
/// 出す部屋の数 (のこりは aibox use で)
const MOST: usize = 12;
const LOG: &str = "aibox.log";

/// 置き場 (選んだ部屋と、作るときのわけ) が変わったら読める
struct Watch(fs::File);

impl Watch {
    fn new() -> R<Watch> {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let dir = crate::cstr(&room::runtime().display().to_string());
        unsafe { libc::inotify_add_watch(fd, dir.as_ptr(), libc::IN_MOVED_TO | libc::IN_DELETE) };
        Ok(Watch(unsafe { fs::File::from_raw_fd(fd) }))
    }

    fn drain(&self) {
        let mut b = [0u8; 4096];
        while (&self.0).read(&mut b).is_ok_and(|n| n > 0) {}
    }
}

pub fn bar() -> R<()> {
    let w = Watch::new()?;
    let mut last = None;
    loop {
        let now = room::chosen().is_some();
        if last != Some(now) {
            last = Some(now);
            let line = if now { format!("#{CYAN:06x} {IN}") } else { OUT.to_string() };
            let mut o = std::io::stdout();
            if writeln!(o, "{line}").and_then(|_| o.flush()).is_err() {
                return Ok(());
            }
        }
        // aiwm が終わったら (標準出力の読み手がいなくなったら) 終わる
        let mut p = [libc::pollfd { fd: w.0.as_raw_fd(), events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: 1, events: 0, revents: 0 }];
        unsafe { libc::poll(p.as_mut_ptr(), 2, -1) };
        if p[1].revents != 0 {
            return Ok(());
        }
        w.drain();
    }
}

#[derive(Clone, PartialEq)]
enum Row {
    Outside,
    Room(String, bool),
    Making(String),
    New,
    /// 名前を打っている
    Name(String),
}

/// まだない名前
fn free_name(have: &[String]) -> String {
    (1..).map(|i| format!("room{i}")).find(|n| !have.contains(n)).unwrap()
}

fn make(name: &str) -> R<()> {
    let log = fs::File::create(room::runtime().join(LOG)).map_err(|e| e.to_string())?;
    let mut c = Command::new(crate::place::me().map_err(|e| e.to_string())?);
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    };
    c.args(["new", name]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(log).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// 前に作ろうとして、しくじったわけ。1 度見せたら (窓を閉じるときに) 消す
fn trouble() -> Option<String> {
    fs::read_to_string(room::runtime().join(LOG)).ok()?.lines().rev().find_map(|l| l.strip_prefix("aibox: ").map(str::to_string))
}

pub fn panel() -> R<()> {
    let done = run();
    if room::making().is_none() {
        let _ = fs::remove_file(room::runtime().join(LOG));
    }
    done
}

fn run() -> R<()> {
    let watch = Watch::new()?;
    let mut p: Option<Panel> = None;
    let mut over = None;
    let mut typing: Option<String> = None;
    let mut note = String::new();
    loop {
        let now = room::chosen();
        let (names, making) = (room::names(), room::making());
        let mut rows = vec![Row::Outside];
        rows.extend(names.iter().take(MOST).map(|n| Row::Room(n.clone(), room::running(n))));
        match (&making, &typing) {
            (Some(n), _) => rows.push(Row::Making(n.clone())),
            (_, Some(t)) => rows.push(Row::Name(t.clone())),
            _ => rows.push(Row::New),
        }
        let say = if !note.is_empty() {
            note.clone()
        } else if typing.is_some() {
            "a-z 0-9 -   Enter: make   Esc: cancel".into()
        } else if making.is_some() {
            "You can close this window meanwhile".into()
        } else if names.len() > MOST {
            format!("{} more: aibox use NAME", names.len() - MOST)
        } else {
            trouble().unwrap_or("Where new terminals open".into())
        };
        let h = HEAD + ROW * rows.len() as i32 + 34;
        if p.is_none() {
            p = Some(Panel::open("aibox", "aibox", W, h)?);
        }
        let p = p.as_mut().unwrap();
        p.resize(W, h)?;
        p.clear();
        p.draw("Rooms", PAD, 26, panel::FONT_SIZE, panel::FG);
        let at = |i: usize| Rect { x: 8, y: HEAD + ROW * i as i32, w: W - 16, h: ROW };
        for (i, row) in rows.iter().enumerate() {
            let r = at(i);
            let mid = r.y + r.h / 2;
            if over == Some(i) && !matches!(row, Row::Making(_) | Row::Name(_)) {
                p.image.round(r, 8, panel::FILL, 255);
            }
            let (icon, name, state, here) = match row {
                Row::Outside => (CONSOLE, "Outside".to_string(), "", now.is_none()),
                Row::Room(n, on) => (IN, n.clone(), if *on { "running" } else { "" }, now.as_ref() == Some(n)),
                Row::Making(n) => (PLUS, n.clone(), "making...", false),
                Row::New => (PLUS, "New room".to_string(), "", false),
                Row::Name(t) => (PLUS, format!("{t}_"), "", false),
            };
            // 選んでいるところは、丸に色
            let (back, fore) = if here { (if *row == Row::Outside { 0xe6eaf4 } else { CYAN }, panel::ON_ACCENT) } else { (0x3a4152, panel::FG) };
            p.image.round(Rect { x: r.x + 8, y: mid - 13, w: 26, h: 26 }, 13, back, 255);
            p.icon(icon, r.x + 21, mid, 15.0, fore);
            if here {
                p.name(Rect { x: r.x + 8, y: mid - 13, w: 26, h: 26 }, "in use");
            }
            let w = if state.is_empty() { 0 } else { p.text.width(state, panel::SMALL) + 10 };
            if matches!(row, Row::Name(_)) {
                p.image.round(Rect { x: r.x + 40, y: r.y + 5, w: r.w - 48, h: r.h - 10 }, 6, panel::FILL, 255);
            }
            p.draw_in(&name, r.x + 46, mid + 5, r.w - 56 - w, panel::FONT_SIZE, if matches!(row, Row::Making(_)) { panel::DIM } else { panel::FG });
            p.draw(state, r.x + r.w - w, mid + 4, panel::SMALL, panel::DIM);
        }
        p.draw_in(&say, PAD, h - 14, W - 2 * PAD, panel::SMALL, panel::DIM);
        p.show();

        let (events, ready) = p.wait(&[watch.0.as_raw_fd()], if making.is_some() { 300 } else { 2000 });
        if p.closed {
            return Ok(());
        }
        if ready[0] {
            watch.drain();
        }
        for e in events {
            match e {
                Event::Move(x, y) => over = (0..rows.len()).find(|&i| at(i).has(x, y)),
                Event::Leave => over = None,
                Event::Down(x, y) => {
                    note.clear();
                    let done = match (0..rows.len()).find(|&i| at(i).has(x, y)).map(|i| &rows[i]) {
                        Some(Row::Outside) => room::choose(None),
                        Some(Row::Room(n, _)) => room::choose(Some(n)),
                        Some(Row::New) => {
                            typing = Some(free_name(&names));
                            continue;
                        }
                        _ => continue,
                    };
                    match done {
                        Ok(()) => return Ok(()),
                        Err(e) => note = e,
                    }
                }
                Event::Key(keys::KEY_ESC, _) if typing.is_some() => typing = None,
                Event::Key(keys::KEY_ESC, _) => return Ok(()),
                Event::Key(k, _) => {
                    let Some(t) = &mut typing else { continue };
                    note.clear();
                    match k {
                        keys::KEY_BACKSPACE => _ = t.pop(),
                        keys::KEY_ENTER => match room::unused(t).and_then(|_| make(t)) {
                            // aibox new が置き場を作るまで少し待つ (一覧に「作っている」と出るように)
                            Ok(()) => {
                                let n = typing.take().unwrap_or_default();
                                for _ in 0..40 {
                                    if room::making().is_some() || room::names().contains(&n) {
                                        break;
                                    }
                                    std::thread::sleep(std::time::Duration::from_millis(25));
                                }
                            }
                            Err(e) => note = e,
                        },
                        _ => {
                            let c = keys::char_of(k, &keys::Mods::default(), &keys::layout());
                            t.extend(c.filter(|c| (c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-') && t.len() < 32));
                        }
                    }
                }
                _ => {}
            }
        }
    }
}
