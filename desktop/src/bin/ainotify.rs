// ainotify: デスクトップの知らせ。aiwm のバーのベルと、画面の右上に出るカード
//   ainotify send [--by NAME] [--id ID] [--keep] [--live] TEXT...   知らせる (TEXT がなければ標準入力)
//   ainotify clear [ID]          カードから消す (ID がなければ、みな。一覧には残る)
//   ainotify list [N]            さいきんの知らせ (1 行に 1 つの JSON、古いものから)
//   ainotify listen              来た知らせと、カードから消えたもの (1 行に 1 つの JSON)
//   ainotify quiet [on|off]      今は出さない (知らせは一覧にだけ入る)
//   ainotify follow HANDLE[,HANDLE...] [COLLECTION] [--every SEC]
//                                その人 (atproto のアカウント) の新しい記録を、カードに出しつづける (既定は app.bsky.feed.post を 3 秒おき)。
//                                公開の listRecords を読むだけで、鍵は要らない。はじめにあるものは出さず、増えたものだけを古い順に。
//                                人ごとにカード 1 枚で、新しいものはその場所に上書き、消えない。公開されたものなので、配信中も出す
//   ainotify                     いまのようす (カードに出ているもの、出さないか、まだ見ていない数)
//   ainotify bar / panel         aiwm が動かす。bar が受け口になり、カードの窓も出す。panel はベルを押すと出る窓 (一覧とスイッチ)
// 同じ ID の知らせは、カードの同じ場所に上書きする。--keep でなければ、カードからは数秒で消える (設定の show、8 秒)。
// カードは 3 つまでで、新しいものが上。窓の app_id は ainotify.card で、aiwm はそれを右上 (バーの下) のいちばん上に置き、
// キーもポインタも渡さない (押したものは下の窓に届く)。aiwm の絵なので、録画や配信 (aivideo) にも入る。
// 録画中と配信中は、--live のついた知らせだけをカードに出す (ほかは一覧にだけ。見せるつもりのないものが映らないように)
// --by が atproto の handle (syui.ai や @syui.ai) なら @syui.ai と出し、その人のアバターを丸くカードと一覧に出す (handle → DID → PDS の
// app.bsky.actor.profile の avatar。JPEG か PNG)。うしろで取り、~/.cache/ai.syui.os/notify/avatar/HANDLE.ppm に 64x64 で覚えて、
// 1 日たつまで使う (取れなければ 1 時間ごとに試す。そのあいだはベル)。砂場の中から知らせたものは、取りに行かない
// 受け口は $XDG_RUNTIME_DIR/ainotify/door (自分だけ)。砂場 (aibox) の中のプログラムは send だけ
// 設定は ~/.config/ai.syui.os/notify/config: quiet (on か off)、show (カードに出しておく秒)、avatar (on か off。off なら取りに行かない)
#[path = "../lib/glyph.rs"]
mod glyph;
#[path = "../lib/keys.rs"]
mod keys;
#[path = "../lib/panel.rs"]
mod panel;
#[path = "../lib/peer.rs"]
mod peer;
#[path = "../../../user/src/lib/place.rs"]
mod place;
#[path = "../lib/text.rs"]
mod text;
#[path = "../lib/wl.rs"]
mod wl;

use panel::{Event, Panel, Rect};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;

/// 一覧に残す数、カードの数、字の数
const HISTORY: usize = 100;
const CARDS: usize = 3;
const TEXT_MAX: usize = 500;
const NAME_MAX: usize = 40;
/// 聞いているものが読まずにいてよい行の数 (こえたら、その行は捨てる)
const BEHIND: usize = 256;

const BELL: &str = "\u{f009a}";
const BELL_RING: &str = "\u{f009e}";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn die(e: impl std::fmt::Display) -> ! {
    eprintln!("ainotify: {}", e);
    exit(1)
}

fn say(en: &'static str, ja: &'static str) -> &'static str {
    if panel::japanese() { ja } else { en }
}

fn runtime() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(|| PathBuf::from(format!("/tmp/ainotify-{}", unsafe { libc::getuid() })), PathBuf::from)
}

fn dir() -> PathBuf {
    runtime().join("ainotify")
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// 時刻 (HH:MM、この機械の時間帯で)
fn clock(t: u64) -> String {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let t = t as i64;
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

/// 字のうち、描けないもの (制御文字) を空白に。改行は残す。長ければ切る
fn clean(s: &str, max: usize, lines: bool) -> String {
    let t: String = s.chars().map(|c| if c.is_control() && !(lines && c == '\n') { ' ' } else { c }).take(max).collect();
    t.trim().to_string()
}

// ---- 設定 ----

struct Config {
    quiet: bool,
    show: u64,
    avatar: bool,
}

fn config_path() -> PathBuf {
    place::config("notify").join("config")
}

impl Config {
    fn load() -> Config {
        let mut c = Config { quiet: false, show: 8, avatar: true };
        for l in std::fs::read_to_string(config_path()).unwrap_or_default().lines() {
            let l = l.trim();
            let Some((k, v)) = l.split_once(char::is_whitespace).filter(|_| !l.starts_with('#')) else { continue };
            match (k, v.trim()) {
                ("quiet", v) => c.quiet = v == "on",
                ("show", v) => c.show = v.parse().map_or(c.show, |v: u64| v.clamp(1, 3600)),
                ("avatar", v) => c.avatar = v != "off",
                _ => eprintln!("ainotify: unknown setting {}", k),
            }
        }
        c
    }
}

/// 設定の 1 行を書きかえる (ほかの行はそのまま)
fn set_config(key: &str, value: &str) -> std::io::Result<()> {
    let p = config_path();
    let old = std::fs::read_to_string(&p).unwrap_or_default();
    let mut lines: Vec<String> = old.lines().filter(|l| l.split_whitespace().next() != Some(key)).map(String::from).collect();
    lines.push(format!("{} {}", key, value));
    std::fs::create_dir_all(p.parent().unwrap())?;
    let new = p.with_extension("new");
    std::fs::write(&new, lines.join("\n") + "\n")?;
    std::fs::rename(new, p)
}

/// 録画中か配信中か (aivideo のようすのファイル。書いたものが生きているときだけ)
fn on_air() -> bool {
    let s = std::fs::read_to_string(runtime().join("aivideo.state")).unwrap_or_default();
    let get = |k: &str| s.lines().find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix(' '))).unwrap_or("").trim().to_string();
    let pid: i32 = get("pid").parse().unwrap_or(0);
    matches!(get("mode").as_str(), "record" | "live") && pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

// ---- 受け口 ----

#[derive(Clone, PartialEq)]
struct Note {
    seq: u64,
    id: String,
    by: String,
    text: String,
    at: u64,
    keep: bool,
    live: bool,
    /// by が atproto の handle (砂場の外から): @ をつけて出し、アバターも
    handle: bool,
}

impl Note {
    fn json(&self) -> Value {
        json!({ "seq": self.seq, "id": self.id, "by": self.by, "text": self.text, "at": self.at, "keep": self.keep, "live": self.live, "handle": self.handle })
    }
}

/// カードの場所 1 つ: どの ID のものか、いま出している知らせ、消す時刻
struct Slot {
    id: String,
    seq: u64,
    until: Option<Instant>,
}

#[derive(Default)]
struct Hub {
    notes: VecDeque<Note>,
    /// 上から
    slots: Vec<Slot>,
    seq: u64,
    unread: u64,
    quiet: bool,
    show: u64,
    listeners: Vec<SyncSender<String>>,
    /// アバターを取りに行くか、覚えている顔 (handle の小文字で)、顔が変わるたびに増える数
    avatar: bool,
    faces: HashMap<String, Face>,
    face_gen: u64,
}

impl Hub {
    fn tell(&mut self, v: Value) {
        let l = v.to_string();
        self.listeners.retain(|tx| !matches!(tx.try_send(l.clone()), Err(TrySendError::Disconnected(_))));
    }

    fn add(&mut self, mut n: Note) -> u64 {
        self.seq += 1;
        n.seq = self.seq;
        if n.id.is_empty() {
            n.id = format!("n{}", n.seq);
        }
        let until = (!n.keep).then(|| Instant::now() + Duration::from_secs(self.show));
        if !self.quiet {
            match self.slots.iter_mut().find(|s| s.id == n.id) {
                Some(s) => {
                    s.seq = n.seq;
                    s.until = until;
                }
                None => {
                    self.slots.insert(0, Slot { id: n.id.clone(), seq: n.seq, until });
                    self.slots.truncate(CARDS);
                }
            }
        }
        self.unread += 1;
        let mut v = n.json();
        v["event"] = "note".into();
        self.tell(v);
        self.notes.push_back(n);
        if self.notes.len() > HISTORY {
            self.notes.pop_front();
        }
        self.seq
    }

    /// カードから消す: ID のもの (None なら、みな)
    fn clear(&mut self, id: Option<&str>) -> usize {
        let gone: Vec<String> = self.slots.iter().filter(|s| id.is_none_or(|i| s.id == i)).map(|s| s.id.clone()).collect();
        self.slots.retain(|s| !gone.contains(&s.id));
        for g in &gone {
            self.tell(json!({ "event": "clear", "id": g }));
        }
        gone.len()
    }

    /// 時間の来たものをカードから消す。次に消えるまでの長さ
    fn expire(&mut self) -> Option<Duration> {
        let now = Instant::now();
        let gone: Vec<String> = self.slots.iter().filter(|s| s.until.is_some_and(|u| u <= now)).map(|s| s.id.clone()).collect();
        for g in gone {
            self.clear(Some(&g));
        }
        self.slots.iter().filter_map(|s| s.until).min().map(|u| u - now)
    }

    /// カードに出すもの (上から)
    fn card(&self, air: bool) -> Vec<Note> {
        if self.quiet {
            return vec![];
        }
        self.slots.iter().filter_map(|s| self.notes.iter().rev().find(|n| n.seq == s.seq)).filter(|n| !air || n.live).cloned().collect()
    }

    fn icon(&self) -> &'static str {
        if self.quiet {
            "#8a93a8 \u{f009b}"
        } else if self.unread > 0 {
            "#f5c518 \u{f009e}"
        } else {
            BELL
        }
    }

    /// 知らせを出した人の顔 (まだないか、ないなら None)
    fn face_of(&self, n: &Note) -> Option<Arc<Vec<u8>>> {
        n.handle.then(|| self.faces.get(&n.by.to_ascii_lowercase())).flatten().and_then(|f| f.px.clone())
    }

    fn status(&self, air: bool) -> Value {
        json!({ "card": self.card(air).iter().map(Note::json).collect::<Vec<_>>(), "quiet": self.quiet, "unread": self.unread, "on_air": air, "listeners": self.listeners.len() })
    }
}

/// 頼みが 1 つ来た (1 行の JSON)
fn guest(hub: &Arc<Mutex<Hub>>, wake: RawFd, c: UnixStream) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let outside = peer::outside(&c);
    let mut to = c.try_clone().map_err(io)?;
    let mut from = BufReader::new(c);
    let mut l = String::new();
    (&mut from).take(1 << 16).read_line(&mut l).map_err(io)?;
    let v: Value = serde_json::from_str(&l).map_err(|e| format!("not a line of JSON: {}", e))?;
    let is = |k: &str| v.get(k).is_some();
    if !outside && !is("send") {
        return Err("refused: a program in a sandbox (aibox) can only send".into());
    }
    if is("listen") {
        let (tx, rx) = sync_channel(BEHIND);
        lock(hub).listeners.push(tx);
        std::thread::spawn(move || pour(rx, to));
        // いなくなるまで待つ
        let _ = std::io::copy(&mut from, &mut std::io::sink());
        return Ok(());
    }
    let a = if let Some(t) = v["send"].as_str() {
        let text = clean(t, TEXT_MAX, true);
        if text.is_empty() {
            return Err("nothing to send".into());
        }
        let mut by = clean(v["by"].as_str().unwrap_or(""), NAME_MAX, false);
        if let Some(h) = by.strip_prefix('@').filter(|h| is_handle(h)) {
            by = h.to_string();
        }
        // 砂場の中からのものは、handle としては出さず、アバターも取りに行かない (外へ知らせる道にならないように)
        let handle = outside && is_handle(&by);
        let n = Note {
            seq: 0,
            id: clean(v["id"].as_str().unwrap_or(""), NAME_MAX, false),
            by: by.clone(),
            text,
            at: unix_now(),
            keep: v["keep"].as_bool().unwrap_or(false),
            live: v["live"].as_bool().unwrap_or(false),
            handle,
        };
        let seq = lock(hub).add(n);
        if handle && lock(hub).avatar {
            want_face(hub, wake, &by);
        }
        json!({ "seq": seq })
    } else if is("clear") {
        json!({ "cleared": lock(hub).clear(v["clear"].as_str()) })
    } else if let Some(on) = v["quiet"].as_bool() {
        set_config("quiet", if on { "on" } else { "off" }).map_err(io)?;
        let mut h = lock(hub);
        h.quiet = on;
        if on {
            h.clear(None);
        }
        h.tell(json!({ "event": "quiet", "on": on }));
        json!({ "quiet": on })
    } else if is("seen") {
        lock(hub).unread = 0;
        json!({ "unread": 0 })
    } else if is("list") {
        let n = v["list"].as_u64().unwrap_or(20).min(HISTORY as u64) as usize;
        let h = lock(hub);
        let notes: Vec<Value> = h.notes.iter().skip(h.notes.len().saturating_sub(n)).map(Note::json).collect();
        let mut s = h.status(on_air());
        s["notes"] = notes.into();
        s
    } else if is("status") {
        lock(hub).status(on_air())
    } else {
        return Err("send, clear, quiet, seen, list, listen or status".into());
    };
    poke(wake);
    to.write_all(format!("{}\n", a).as_bytes()).map_err(io)
}

/// 受け口の輪を起こす
fn poke(wake: RawFd) {
    unsafe { libc::write(wake, b"!".as_ptr() as *const _, 1) };
}

/// 聞いているものに、行を流しつづける (いなくなるまで)
fn pour(rx: Receiver<String>, mut to: UnixStream) {
    for l in rx {
        if to.write_all(format!("{}\n", l).as_bytes()).is_err() {
            break;
        }
    }
    let _ = to.shutdown(std::net::Shutdown::Both);
}

// ---- カード ----

const CW: i32 = 340;
const CPAD: i32 = 14;
const CGAP: i32 = 8;
const BIG: f32 = 15.0;
const LINE_H: i32 = 21;
const HEAD_H: i32 = 18;
const MAX_LINES: usize = 4;
/// カードの顔の大きさ (字はその右から)
const AV: i32 = 36;

/// 幅 w に折りかえす (英字の語は、なるべく空白で)。max 行をこえたら、さいごの行の終わりを … に
fn wrap(t: &text::Text, s: &str, w: i32, size: f32, max: usize) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for para in s.split('\n') {
        let (mut line, mut lw) = (String::new(), 0);
        for c in para.chars() {
            let cw = t.width(c.encode_utf8(&mut [0; 4]), size);
            if lw + cw > w && !line.is_empty() {
                let cut = line.rfind(' ').filter(|&i| c != ' ' && c.is_ascii() && i > line.len() / 2);
                let rest = cut.map_or(String::new(), |i| line.split_off(i)[1..].to_string());
                out.push(std::mem::replace(&mut line, rest));
                lw = t.width(&line, size);
                if c == ' ' && line.is_empty() {
                    continue;
                }
            }
            line.push(c);
            lw += cw;
        }
        out.push(line);
    }
    if out.len() > max {
        let more = format!("{}{}", out[max - 1], out[max]);
        out.truncate(max);
        out[max - 1] = t.fit(&(more + "…"), w, size);
    }
    out
}

/// 出す名前: handle なら @ をつける
fn name(by: &str, handle: bool) -> String {
    match by {
        "" => say("Notice", "知らせ").to_string(),
        _ if handle => format!("@{}", by),
        _ => by.to_string(),
    }
}

/// カードの窓を描く: 知らせ 1 つが、角の丸い板 1 枚。顔があれば左に丸く (なければベル)
fn draw_card(p: &mut Panel, notes: &[Note], faces: &[Option<Arc<Vec<u8>>>]) -> Result<(), String> {
    let faces: Vec<Option<Vec<u8>>> = faces.iter().map(|f| f.as_ref().map(|px| panel::shrink(px, FACE, FACE, AV as usize))).collect();
    let left = |i: usize| if faces[i].is_some() { AV + 10 } else { 0 };
    let lines: Vec<Vec<String>> = notes.iter().enumerate().map(|(i, n)| wrap(&p.text, &n.text, CW - 2 * CPAD - left(i), BIG, MAX_LINES)).collect();
    let hs: Vec<i32> = lines.iter().enumerate().map(|(i, l)| (CPAD + HEAD_H + 6 + LINE_H * l.len() as i32 + CPAD - 4).max(if faces[i].is_some() { 2 * CPAD + AV } else { 0 })).collect();
    let total = hs.iter().sum::<i32>() + CGAP * (hs.len() as i32 - 1).max(0);
    p.resize(CW, total.max(1))?;
    let mut y = 0;
    let rs: Vec<Rect> = hs.iter().map(|&h| (Rect { x: 0, y, w: CW, h }, y += h + CGAP).0).collect();
    p.plates(&rs);
    for (k, ((n, ls), r)) in notes.iter().zip(&lines).zip(&rs).enumerate() {
        let top = r.y + CPAD;
        let x = r.x + CPAD + left(k);
        let name_x = match &faces[k] {
            Some(px) => {
                p.image.face(r.x + CPAD, top, AV, px);
                x
            }
            None => {
                p.icon(BELL_RING, r.x + CPAD + 7, top + 8, 13.0, panel::ACCENT);
                r.x + CPAD + 20
            }
        };
        let who = name(&n.by, n.handle);
        let t = clock(n.at);
        let tw = p.text.width(&t, panel::SMALL);
        p.draw_in(&who, name_x, top + 13, r.x + CW - CPAD - 8 - tw - name_x, panel::SMALL, panel::DIM);
        p.draw(&t, r.x + CW - CPAD - tw, top + 13, panel::SMALL, panel::DIM);
        for (i, l) in ls.iter().enumerate() {
            p.draw(l, x, top + HEAD_H + 6 + LINE_H * i as i32 + 15, BIG, panel::FG);
        }
    }
    p.show();
    Ok(())
}

// ---- bar: 受け口とカードとアイコン ----

fn serve(icons: bool) -> ! {
    let d = dir();
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&d);
    let path = d.join("door");
    if UnixStream::connect(&path).is_ok() {
        die("already running");
    }
    let _ = std::fs::remove_file(&path);
    let listen = UnixListener::bind(&path).unwrap_or_else(|e| die(format!("{}: {}", path.display(), e)));
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let mut fds = [0; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        die(std::io::Error::last_os_error());
    }
    let (wake_r, wake) = (fds[0], fds[1]);
    let c = Config::load();
    let hub = Arc::new(Mutex::new(Hub { quiet: c.quiet, show: c.show, avatar: c.avatar, ..Default::default() }));
    let h = hub.clone();
    std::thread::spawn(move || {
        for c in listen.incoming().flatten() {
            let h = h.clone();
            std::thread::spawn(move || {
                let back = c.try_clone();
                if let Err(e) = guest(&h, wake, c)
                    && let Ok(mut b) = back
                {
                    let _ = b.write_all(format!("{}\n", json!({ "error": e })).as_bytes());
                }
            });
        }
    });
    let (mut card, mut shown, mut last) = (None::<Panel>, (Vec::<Note>::new(), 0), "");
    loop {
        let air = on_air();
        let (view, faces, icon, next, busy) = {
            let mut h = lock(&hub);
            let next = h.expire();
            let view = h.card(air);
            let faces: Vec<_> = view.iter().map(|n| h.face_of(n)).collect();
            ((view, h.face_gen), faces, h.icon(), next, !h.slots.is_empty())
        };
        if icons && icon != last {
            last = icon;
            let mut o = std::io::stdout();
            if writeln!(o, "{}", last).and_then(|_| o.flush()).is_err() {
                exit(0);
            }
        }
        if view != shown {
            if view.0.is_empty() {
                card = None;
            } else {
                if card.is_none() {
                    card = Panel::open("ainotify.card", "ainotify", CW, 1).map_err(|e| eprintln!("ainotify: {}", e)).ok();
                }
                if let Some(p) = card.as_mut()
                    && let Err(e) = draw_card(p, &view.0, &faces)
                {
                    eprintln!("ainotify: {}", e);
                    card = None;
                }
            }
            shown = view;
        }
        // カードがあれば、時間の来たものと、録画がはじまったかを見る
        let wait = if busy { next.map_or(1000, |d| (d.as_millis() as i32 + 1).min(1000)) } else { -1 };
        if let Some(p) = card.as_mut() {
            p.wait(&[wake_r], wait);
            if p.closed {
                card = None;
            }
        } else {
            let mut p = [libc::pollfd { fd: wake_r, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: 1, events: 0, revents: 0 }];
            unsafe { libc::poll(p.as_mut_ptr(), if icons { 2 } else { 1 }, wait) };
            // aiwm が終わったら (標準出力の読み手がいなくなったら) 終わる
            if icons && p[1].revents != 0 {
                exit(0);
            }
        }
        let mut b = [0u8; 256];
        while unsafe { libc::read(wake_r, b.as_mut_ptr() as *mut _, b.len()) } > 0 {}
    }
}

// ---- 頼む側 ----

fn connect() -> Result<UnixStream, String> {
    let path = dir().join("door");
    UnixStream::connect(&path).map_err(|e| format!("{}: {} (ainotify bar is not running: it runs as an icon of the aiwm bar)", path.display(), e))
}

/// 1 行頼んで、答えの 1 行
fn ask(v: Value) -> Result<Value, String> {
    let c = connect()?;
    (&c).write_all(format!("{}\n", v).as_bytes()).map_err(|e| e.to_string())?;
    let mut l = String::new();
    BufReader::new(&c).read_line(&mut l).map_err(|e| e.to_string())?;
    let a: Value = serde_json::from_str(&l).map_err(|_| "no answer".to_string())?;
    match a["error"].as_str() {
        Some(e) => Err(e.to_string()),
        None => Ok(a),
    }
}

// ---- follow: atproto の記録を見張る ----

/// handle から DID を引くところ (どのネットワークの handle も引ける) と、did:plc の DID の文書のあるところ
const APPVIEW: &str = "https://public.api.bsky.app";
const PLC: &str = "https://plc.directory";
/// 記録から出す字の数と、覚えておく記録の数
const SHOWN: usize = 160;
const SEEN: usize = 200;

/// URL の中身 (aios の fetch で取る。20 秒まで、max バイトまで)
fn fetch(url: &str, max: usize) -> Result<Vec<u8>, String> {
    let mut c = Command::new("fetch").arg(url).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("fetch: {}", e))?;
    let pid = c.id() as i32;
    let (mut out, mut err) = (c.stdout.take().unwrap(), c.stderr.take().unwrap());
    let said = std::thread::spawn(move || {
        let mut e = vec![];
        let _ = err.read_to_end(&mut e);
        e
    });
    let (tx, rx) = sync_channel(1);
    std::thread::spawn(move || {
        let mut b = vec![];
        let _ = (&mut out).take(max as u64 + 1).read_to_end(&mut b);
        let _ = tx.send(b);
    });
    let got = rx.recv_timeout(Duration::from_secs(20));
    if got.as_ref().is_ok_and(|b| b.len() > max) || got.is_err() {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    let st = c.wait().map_err(|e| e.to_string())?;
    let said = said.join().unwrap_or_default();
    let b = got.map_err(|_| format!("{}: no answer in 20 s", url))?;
    if b.len() > max {
        return Err(format!("{}: more than {} bytes", url, max));
    }
    if !st.success() {
        return Err(format!("{}: {}", url, String::from_utf8_lossy(&said).trim()));
    }
    Ok(b)
}

/// URL の JSON
fn get(url: &str) -> Result<Value, String> {
    serde_json::from_slice(&fetch(url, 4 << 20)?).map_err(|e| format!("{}: {}", url, e))
}

/// 見張る人: handle と、記録のある PDS
struct Who {
    handle: String,
    did: String,
    pds: String,
}

fn resolve(handle: &str) -> Result<Who, String> {
    let did = if handle.starts_with("did:") {
        handle.to_string()
    } else {
        let v = get(&format!("{}/xrpc/com.atproto.identity.resolveHandle?handle={}", APPVIEW, handle))?;
        v["did"].as_str().filter(|d| d.starts_with("did:")).ok_or(format!("{}: no DID", handle))?.to_string()
    };
    let doc = match did.strip_prefix("did:web:") {
        Some(host) => get(&format!("https://{}/.well-known/did.json", host))?,
        None => get(&format!("{}/{}", PLC, did))?,
    };
    let pds = doc["service"].as_array().into_iter().flatten().find(|s| s["id"].as_str().is_some_and(|i| i.ends_with("#atproto_pds")));
    let pds = pds.and_then(|s| s["serviceEndpoint"].as_str()).ok_or(format!("{}: no PDS in the DID document", did))?;
    Ok(Who { handle: handle.to_string(), did, pds: pds.trim_end_matches('/').to_string() })
}

// ---- 顔: 知らせた人が atproto の handle なら、そのアバター ----

/// 覚える顔の大きさ (正方形)、取りなおすまで、取れなかったときに次に試すまで、覚えておく人の数、アバターの絵の大きさの上限
const FACE: usize = 64;
const FACE_FRESH: Duration = Duration::from_secs(24 * 3600);
const FACE_RETRY: Duration = Duration::from_secs(3600);
const FACES: usize = 64;
const BLOB_MAX: usize = 4 << 20;

#[derive(Default)]
struct Face {
    /// FACE×FACE の RGB (まだないか、アバターのない人なら None)
    px: Option<Arc<Vec<u8>>>,
    /// 次に取りに行ってよい時刻 (None ならまだ一度も見ていない)
    next: Option<Instant>,
    busy: bool,
}

/// atproto の handle の形か (点で分けた 2 つ以上の名前、英数字と - だけ、終わりは英字から。使えない TLD はのぞく)
fn is_handle(s: &str) -> bool {
    let labels: Vec<&str> = s.split('.').collect();
    let ok = |l: &&str| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let tld = labels.last().map(|t| t.to_ascii_lowercase()).unwrap_or_default();
    s.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(ok)
        && tld.starts_with(|c: char| c.is_ascii_alphabetic())
        && !["alt", "arpa", "example", "internal", "invalid", "local", "localhost", "onion"].contains(&tld.as_str())
}

fn face_path(handle: &str) -> PathBuf {
    place::cache("notify").join("avatar").join(format!("{}.ppm", handle.to_ascii_lowercase()))
}

/// 覚えた顔 (P6 の PPM、FACE×FACE) と、覚えてからの長さ
fn read_face(path: &Path) -> Option<(Vec<u8>, Duration)> {
    let b = std::fs::read(path).ok()?;
    let px = b.strip_prefix(format!("P6\n{} {}\n255\n", FACE, FACE).as_bytes())?;
    let age = std::fs::metadata(path).ok()?.modified().ok()?.elapsed().unwrap_or_default();
    (px.len() == FACE * FACE * 3).then(|| (px.to_vec(), age))
}

fn write_face(path: &Path, px: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let part = path.with_extension("part");
    let mut b = format!("P6\n{} {}\n255\n", FACE, FACE).into_bytes();
    b.extend_from_slice(px);
    std::fs::write(&part, b)?;
    std::fs::rename(part, path)
}

/// JPEG か PNG を RGB (1 画素 3 バイト) と幅と高さに。透けるところは、カードの地の色に重ねる
fn decode(b: &[u8]) -> Option<(Vec<u8>, usize, usize)> {
    let o = DecoderOptions::default().set_max_width(8192).set_max_height(8192);
    if b.starts_with(&[0xff, 0xd8]) {
        let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(b), o.jpeg_set_out_colorspace(ColorSpace::RGB));
        let px = d.decode().ok()?;
        let i = d.info()?;
        let (w, h) = (i.width as usize, i.height as usize);
        return (w > 0 && h > 0 && px.len() == w * h * 3).then_some((px, w, h));
    }
    if !b.starts_with(b"\x89PNG") {
        return None;
    }
    let mut d = zune_png::PngDecoder::new_with_options(ZCursor::new(b), o.png_set_strip_to_8bit(true));
    let raw = d.decode_raw().ok()?;
    let (w, h) = d.dimensions()?;
    let n = d.colorspace()?.num_components();
    if w == 0 || h == 0 || !(1..=4).contains(&n) || raw.len() != w * h * n {
        return None;
    }
    let back = [panel::BACK >> 16 & 255, panel::BACK >> 8 & 255, panel::BACK & 255];
    let mut px = Vec::with_capacity(w * h * 3);
    for p in raw.chunks_exact(n) {
        let (rgb, a) = match n {
            1 => ([p[0]; 3], 255),
            2 => ([p[0]; 3], p[1]),
            3 => ([p[0], p[1], p[2]], 255),
            _ => ([p[0], p[1], p[2]], p[3]),
        };
        let a = a as u32;
        px.extend((0..3).map(|c| ((rgb[c] as u32 * a + back[c] * (255 - a) + 127) / 255) as u8));
    }
    Some((px, w, h))
}

/// その人の顔を atproto から取る (アバターがなければ None)
fn fetch_face(handle: &str) -> Result<Option<Vec<u8>>, String> {
    let who = resolve(handle)?;
    let v = get(&format!("{}/xrpc/com.atproto.repo.getRecord?repo={}&collection=app.bsky.actor.profile&rkey=self", who.pds, who.did))?;
    let a = &v["value"]["avatar"];
    let Some(cid) = a["ref"]["$link"].as_str().or(a["cid"].as_str()) else { return Ok(None) };
    if cid.is_empty() || !cid.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!("{}: not a CID: {}", handle, cid));
    }
    let blob = fetch(&format!("{}/xrpc/com.atproto.sync.getBlob?did={}&cid={}", who.pds, who.did, cid), BLOB_MAX)?;
    let (px, w, h) = decode(&blob).ok_or(format!("{}: the avatar is not a JPEG or PNG", handle))?;
    Ok(Some(panel::shrink(&px, w, h, FACE)))
}

/// その人の顔を、まだないか古ければ、うしろで取りに行く (覚えたものがあれば、まずそれを出す)。取れたら受け口の輪を起こす
fn want_face(hub: &Arc<Mutex<Hub>>, wake: RawFd, handle: &str) {
    let key = handle.to_ascii_lowercase();
    {
        let mut h = lock(hub);
        let now = Instant::now();
        if h.faces.get(&key).is_some_and(|f| f.busy || f.next.is_some_and(|n| n > now)) {
            return;
        }
        if !h.faces.contains_key(&key) && h.faces.len() >= FACES {
            let old = h.faces.iter().filter(|(_, f)| !f.busy).min_by_key(|(_, f)| f.next).map(|(k, _)| k.clone());
            if let Some(old) = old {
                h.faces.remove(&old);
            }
        }
        h.faces.entry(key.clone()).or_default().busy = true;
    }
    let hub = hub.clone();
    std::thread::spawn(move || {
        let path = face_path(&key);
        let first = lock(&hub).faces.get(&key).is_none_or(|f| f.next.is_none());
        if first && let Some((px, age)) = read_face(&path) {
            let fresh = age < FACE_FRESH;
            let mut h = lock(&hub);
            let f = h.faces.entry(key.clone()).or_default();
            f.px = Some(Arc::new(px));
            f.next = Some(Instant::now() + FACE_FRESH.saturating_sub(age));
            f.busy = !fresh;
            h.face_gen += 1;
            drop(h);
            poke(wake);
            if fresh {
                return;
            }
        }
        let got = fetch_face(&key);
        match &got {
            Ok(Some(px)) => {
                let _ = write_face(&path, px);
            }
            // アバターを消した人
            Ok(None) => {
                let _ = std::fs::remove_file(&path);
            }
            Err(e) => eprintln!("ainotify: avatar: {}", e),
        }
        let mut h = lock(&hub);
        let f = h.faces.entry(key).or_default();
        f.busy = false;
        match got {
            Ok(px) => {
                f.px = px.map(Arc::new);
                f.next = Some(Instant::now() + FACE_FRESH);
            }
            Err(_) => f.next = Some(Instant::now() + FACE_RETRY),
        }
        h.face_gen += 1;
        drop(h);
        poke(wake);
    });
}

/// 記録の字: text、textContent、title、description のはじめのもの (SHOWN 字まで)
fn record_text(v: &Value) -> Option<String> {
    let t = ["text", "textContent", "title", "description"].iter().find_map(|k| v[*k].as_str().filter(|t| !t.trim().is_empty()))?;
    Some(t.chars().take(SHOWN).collect())
}

/// 1 人ぶんの見張り: 新しい記録 (古い順) を返す。はじめの 1 回は覚えるだけ
struct Watch {
    who: Option<Who>,
    name: String,
    seen: VecDeque<String>,
    first: bool,
}

impl Watch {
    fn news(&mut self, records: &[Value]) -> Vec<String> {
        let mut out = vec![];
        for r in records.iter().rev() {
            let Some(uri) = r["uri"].as_str() else { continue };
            if self.seen.iter().any(|s| s == uri) {
                continue;
            }
            self.seen.push_back(uri.to_string());
            if self.seen.len() > SEEN {
                self.seen.pop_front();
            }
            if !self.first && let Some(t) = record_text(&r["value"]) {
                out.push(t);
            }
        }
        self.first = false;
        out
    }
}

fn follow(names: &str, collection: &str, every: u64) -> Result<(), String> {
    let mut ws: Vec<Watch> = names.split(',').map(str::trim).filter(|n| !n.is_empty()).map(|n| Watch { who: None, name: n.to_string(), seen: VecDeque::new(), first: true }).collect();
    if ws.is_empty() {
        return Err("follow HANDLE[,HANDLE...] [COLLECTION] [--every SEC]".into());
    }
    connect()?;
    let mut last_err = String::new();
    let mut say_err = |e: String| {
        if e != last_err {
            eprintln!("ainotify: {}", e);
            last_err = e;
        }
    };
    loop {
        for w in ws.iter_mut() {
            if w.who.is_none() {
                match resolve(&w.name) {
                    Ok(who) => w.who = Some(who),
                    Err(e) => {
                        say_err(e);
                        continue;
                    }
                }
            }
            let who = w.who.as_ref().unwrap();
            let url = format!("{}/xrpc/com.atproto.repo.listRecords?repo={}&collection={}&limit=20", who.pds, who.did, collection);
            let records = match get(&url) {
                Ok(v) => v["records"].as_array().cloned().unwrap_or_default(),
                Err(e) => {
                    say_err(e);
                    continue;
                }
            };
            let by = who.handle.trim_start_matches('@').to_string();
            for t in w.news(&records) {
                // aiwm を起こしなおしているあいだなどは、出せない (見張りはつづける)
                match ask(json!({ "send": t, "by": by, "id": format!("follow:{}", by), "keep": true, "live": true })) {
                    Ok(a) => println!("{}", json!({ "by": by, "text": t, "seq": a["seq"] })),
                    Err(e) => say_err(e),
                }
            }
        }
        std::thread::sleep(Duration::from_secs(every));
    }
}

// ---- panel: ベルを押すと出る窓 ----

const W: i32 = 320;
const PAD: i32 = 16;
const HEAD: i32 = 44;
const ROW: i32 = 48;
const FOOT: i32 = 40;
const ROWS: usize = 8;
const ROW_AV: i32 = 28;

fn run_panel() -> Result<(), String> {
    let mut ears = BufReader::new(connect()?);
    ears.get_ref().write_all(b"{\"listen\":true}\n").map_err(|e| e.to_string())?;
    let mut s = ask(json!({ "list": ROWS }))?;
    ask(json!({ "seen": true }))?;
    let mut over = None;
    let mut p: Option<Panel> = None;
    loop {
        let quiet = s["quiet"].as_bool().unwrap_or(false);
        let notes: Vec<Value> = s["notes"].as_array().cloned().unwrap_or_default().into_iter().rev().collect();
        let carded = !s["card"].as_array().is_none_or(|c| c.is_empty());
        let rows = notes.len().max(1) as i32;
        let h = HEAD + ROW * rows + if carded { FOOT } else { 8 };
        if p.is_none() {
            p = Some(Panel::open("ainotify", "ainotify", W, h)?);
        }
        let p = p.as_mut().unwrap();
        p.resize(W, h)?;
        p.clear();
        p.draw(say("Notifications", "知らせ"), PAD, 28, panel::FONT_SIZE, panel::FG);
        let sw = Rect { x: W - PAD - 40, y: 12, w: 40, h: 22 };
        let label = say("Do not disturb", "今は出さない");
        let lw = p.text.width(label, panel::SMALL);
        p.draw(label, sw.x - 8 - lw, 28, panel::SMALL, panel::DIM);
        p.switch(sw.x, sw.y, quiet);
        if notes.is_empty() {
            p.draw(say("Nothing yet", "まだ何もない"), PAD, HEAD + 28, panel::FONT_SIZE, panel::DIM);
        }
        for (i, n) in notes.iter().enumerate() {
            let y = HEAD + ROW * i as i32;
            let by = n["by"].as_str().unwrap_or("");
            let handle = n["handle"] == true;
            // 顔は、受け口が覚えたものを読むだけ
            let face = handle.then(|| read_face(&face_path(by))).flatten();
            let x = match face {
                Some((px, _)) => {
                    p.image.face(PAD, y + 10, ROW_AV, &panel::shrink(&px, FACE, FACE, ROW_AV as usize));
                    PAD + ROW_AV + 10
                }
                None => PAD,
            };
            let t = clock(n["at"].as_u64().unwrap_or(0));
            let tw = p.text.width(&t, panel::SMALL);
            p.draw_in(&name(by, handle), x, y + 16, W - PAD - x - tw - 8, panel::SMALL, panel::DIM);
            p.draw(&t, W - PAD - tw, y + 16, panel::SMALL, panel::DIM);
            let one = n["text"].as_str().unwrap_or("").replace('\n', " ");
            p.draw_in(&one, x, y + 37, W - PAD - x, panel::FONT_SIZE, panel::FG);
        }
        let clear = Rect { x: 8, y: h - FOOT, w: W - 16, h: FOOT - 6 };
        if carded {
            if over == Some(0) {
                p.image.round(clear, 8, panel::FILL, 255);
            }
            p.draw(say("Clear the cards", "カードを消す"), clear.x + 10, clear.y + 22, panel::FONT_SIZE, panel::FG);
        }
        p.show();
        let (events, ready) = p.wait(&[ears.get_ref().as_raw_fd()], -1);
        if p.closed {
            return Ok(());
        }
        let mut again = ready[0];
        for e in events {
            match e {
                Event::Key(keys::KEY_ESC) => return Ok(()),
                Event::Move(x, y) => over = (carded && clear.has(x, y)).then_some(0),
                Event::Leave => over = None,
                Event::Down(x, y) if Rect { x: sw.x - 8 - lw, y: 0, w: W - sw.x + 8 + lw, h: HEAD }.has(x, y) => {
                    ask(json!({ "quiet": !quiet }))?;
                    again = true;
                }
                Event::Down(x, y) if carded && clear.has(x, y) => {
                    ask(json!({ "clear": null }))?;
                    again = true;
                }
                _ => {}
            }
        }
        if ready[0] {
            let mut l = String::new();
            if ears.read_line(&mut l).map_err(|e| e.to_string())? == 0 {
                return Ok(());
            }
        }
        if again {
            s = ask(json!({ "list": ROWS }))?;
            ask(json!({ "seen": true }))?;
        }
    }
}

fn main() {
    let mut a = std::env::args().skip(1);
    let op = a.next().unwrap_or_default();
    let (mut by, mut id, mut keep, mut live, mut every, mut words) = (String::new(), String::new(), false, false, 3, Vec::new());
    while let Some(x) = a.next() {
        let mut val = || a.next().unwrap_or_else(|| die(format!("{}: a value is missing", x)));
        match x.as_str() {
            "--by" => by = val(),
            "--id" => id = val(),
            "--keep" => keep = true,
            "--live" => live = true,
            "--every" => every = val().parse::<u64>().unwrap_or_else(|_| die("--every: seconds")).clamp(2, 60),
            "--" => words.extend(a.by_ref()),
            _ => words.push(x),
        }
    }
    let words = words.join(" ");
    let print = |v: Value| println!("{}", v);
    let r = match op.as_str() {
        "bar" => serve(true),
        "run" => serve(false),
        "panel" => run_panel(),
        "send" => {
            let mut text = words;
            if text.is_empty() {
                std::io::stdin().take(1 << 16).read_to_string(&mut text).unwrap_or_else(|e| die(e));
            }
            ask(json!({ "send": text, "by": by, "id": id, "keep": keep, "live": live })).map(|_| ())
        }
        "clear" => ask(json!({ "clear": Some(words).filter(|w| !w.is_empty()) })).map(|_| ()),
        "quiet" => match words.as_str() {
            "" => ask(json!({ "status": true })).map(|v| println!("{}", if v["quiet"] == true { "on" } else { "off" })),
            "on" | "off" => ask(json!({ "quiet": words == "on" })).map(|_| ()),
            _ => Err("quiet [on|off]".into()),
        },
        "list" => ask(json!({ "list": words.parse::<u64>().unwrap_or(20) })).map(|v| {
            for n in v["notes"].as_array().into_iter().flatten() {
                print(n.clone());
            }
        }),
        "listen" => connect().and_then(|c| {
            (&c).write_all(b"{\"listen\":true}\n").map_err(|e| e.to_string())?;
            for l in BufReader::new(&c).lines().map_while(Result::ok) {
                println!("{}", l);
            }
            Ok(())
        }),
        "follow" => {
            let mut w = words.split_whitespace();
            let names = w.next().unwrap_or("").to_string();
            follow(&names, w.next().unwrap_or("app.bsky.feed.post"), every)
        }
        "" => ask(json!({ "status": true })).map(print),
        _ => Err("send, clear, list, listen, quiet, bar or panel (see the top of desktop/src/bin/ainotify.rs)".into()),
    };
    if let Err(e) = r {
        die(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> Hub {
        Hub { show: 8, ..Default::default() }
    }

    fn note(id: &str, text: &str) -> Note {
        Note { seq: 0, id: id.into(), by: String::new(), text: text.into(), at: 0, keep: true, live: false, handle: false }
    }

    #[test]
    fn same_id_overwrites_in_place() {
        let mut h = hub();
        h.add(note("a", "1"));
        h.add(note("b", "2"));
        h.add(note("a", "3"));
        let c: Vec<String> = h.card(false).iter().map(|n| n.text.clone()).collect();
        assert_eq!(c, vec!["2", "3"]);
        assert_eq!(h.notes.len(), 3);
        assert_eq!(h.unread, 3);
    }

    #[test]
    fn three_cards_at_most_newest_on_top() {
        let mut h = hub();
        for i in 0..5 {
            h.add(note("", &i.to_string()));
        }
        let c: Vec<String> = h.card(false).iter().map(|n| n.text.clone()).collect();
        assert_eq!(c, vec!["4", "3", "2"]);
    }

    #[test]
    fn on_air_shows_only_live() {
        let mut h = hub();
        h.add(note("a", "private"));
        h.add(Note { live: true, ..note("b", "for the stream") });
        assert_eq!(h.card(true).len(), 1);
        assert_eq!(h.card(true)[0].text, "for the stream");
        assert_eq!(h.card(false).len(), 2);
    }

    #[test]
    fn quiet_keeps_the_list_only() {
        let mut h = hub();
        h.quiet = true;
        h.add(note("a", "x"));
        assert!(h.card(false).is_empty() && h.slots.is_empty() && h.notes.len() == 1);
    }

    #[test]
    fn not_kept_goes_away() {
        let mut h = hub();
        h.show = 0;
        h.add(Note { keep: false, ..note("a", "x") });
        h.expire();
        assert!(h.card(false).is_empty());
    }

    #[test]
    fn follow_shows_only_new_records_oldest_first() {
        let rec = |u: &str, t: &str| json!({ "uri": u, "value": { "text": t } });
        let mut w = Watch { who: None, name: String::new(), seen: VecDeque::new(), first: true };
        assert!(w.news(&[rec("b", "2"), rec("a", "1")]).is_empty());
        assert_eq!(w.news(&[rec("d", "4"), rec("c", "3"), rec("b", "2")]), vec!["3", "4"]);
        assert!(w.news(&[rec("d", "4")]).is_empty());
        assert_eq!(record_text(&json!({ "title": "t", "description": "d" })), Some("t".into()));
        assert_eq!(record_text(&json!({ "text": " ", "textContent": "c" })), Some("c".into()));
        assert_eq!(record_text(&json!({ "text": "あ".repeat(200) })).map(|t| t.chars().count()), Some(SHOWN));
    }

    #[test]
    fn control_characters_become_spaces() {
        assert_eq!(clean("a\u{1b}[31mb\nc", 100, true), "a [31mb\nc");
        assert_eq!(clean("a\nb", 100, false), "a b");
        assert_eq!(clean("あいう", 2, false), "あい");
    }

    fn unhex(h: &str) -> Vec<u8> {
        (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn a_handle_is_shown_with_an_at() {
        assert_eq!(name("ai.syui.ai", true), "@ai.syui.ai");
        assert_eq!(name("ai.syui.ai", false), "ai.syui.ai");
        assert_eq!(name("テスト", false), "テスト");
    }

    #[test]
    fn handles_get_a_face_names_do_not() {
        for h in ["syui.ai", "ai.syui.ai", "a-b.c0.dev", "Syui.AI"] {
            assert!(is_handle(h), "{}", h);
        }
        for n in ["syui", "テスト", "aivideo", "-a.com", "a-.com", "a..com", ".a.com", "a.com.", "a b.com", "a.1com", "x.onion", "x.local", "a_b.com", "did:plc:abc"] {
            assert!(!is_handle(n), "{}", n);
        }
        assert!(!is_handle(&format!("{}.com", "a".repeat(64))));
    }

    #[test]
    fn a_jpeg_and_a_png_with_transparency() {
        // ffmpeg で作った 16x16 の赤
        let (px, w, h) = decode(&unhex("ffd8ffe000104a46494600010200000100010000fffe00104c61766336332e32342e31303000ffdb0043000804040404040505050505050606060606060606060606060607070708080807070706060707080808080909090808080809090a0a0a0c0c0b0b0e0e0e111114ffc4004c0001010000000000000000000000000000000601010100000000000000000000000000000607100100000000000000000000000000000000110100000000000000000000000000000000ffc00011080010001003012200021100031100ffda000c03010002110311003f008b004d7f7fffd9")).unwrap();
        assert_eq!((w, h, px.len()), (16, 16, 16 * 16 * 3));
        assert!(px[0] > 240 && px[1] < 16 && px[2] < 16, "{:?}", &px[..3]);
        // 2x2 の RGBA: 左上は緑、ほかは透明 (カードの地の色になる)
        let png = unhex("89504e470d0a1a0a0000000d494844520000000200000002080600000072b60d240000000e4944415478da6360f80f84c800001df401ff1abf21c00000000049454e44ae426082");
        let (px, w, h) = decode(&png).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(&px[..6], &[0, 255, 0, 0x16, 0x1a, 0x24]);
        assert!(decode(b"GIF89a").is_none());
        assert!(decode(&[0xff, 0xd8, 0xff]).is_none());
    }

    #[test]
    fn shrink_takes_the_middle_square_and_averages() {
        // 4x2: まん中の 2x2 (x = 1, 2) だけ
        let mut src = vec![0u8; 4 * 2 * 3];
        for y in 0..2 {
            for (x, v) in [(1, 100u8), (2, 200)] {
                src[(y * 4 + x) * 3..][..3].copy_from_slice(&[v; 3]);
            }
        }
        assert_eq!(panel::shrink(&src, 4, 2, 1), vec![150; 3]);
        assert_eq!(panel::shrink(&src, 4, 2, 2), vec![100, 100, 100, 200, 200, 200, 100, 100, 100, 200, 200, 200]);
        // 小さければ、のばす
        assert_eq!(panel::shrink(&[7, 8, 9], 1, 1, 3), [7, 8, 9].repeat(9));
    }

    #[test]
    fn a_face_is_remembered_as_a_ppm() {
        let d = std::env::temp_dir().join(format!("ainotify-test-{}", std::process::id()));
        let p = d.join("avatar").join("syui.ai.ppm");
        let px: Vec<u8> = (0..FACE * FACE * 3).map(|i| i as u8).collect();
        write_face(&p, &px).unwrap();
        let (back, age) = read_face(&p).unwrap();
        assert_eq!(back, px);
        assert!(age < Duration::from_secs(60));
        std::fs::write(&p, b"P6\n2 2\n255\n123456789012").unwrap();
        assert!(read_face(&p).is_none());
        let _ = std::fs::remove_dir_all(d);
    }
}
