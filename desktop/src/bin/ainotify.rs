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
// 受け口は $XDG_RUNTIME_DIR/ainotify/door (自分だけ)。砂場 (aibox) の中のプログラムは send だけ
// 設定は ~/.config/ai.syui.os/notify/config: quiet (on か off)、show (カードに出しておく秒)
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
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio, exit};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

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
}

fn config_path() -> PathBuf {
    place::config("notify").join("config")
}

impl Config {
    fn load() -> Config {
        let mut c = Config { quiet: false, show: 8 };
        for l in std::fs::read_to_string(config_path()).unwrap_or_default().lines() {
            let l = l.trim();
            let Some((k, v)) = l.split_once(char::is_whitespace).filter(|_| !l.starts_with('#')) else { continue };
            match (k, v.trim()) {
                ("quiet", v) => c.quiet = v == "on",
                ("show", v) => c.show = v.parse().map_or(c.show, |v: u64| v.clamp(1, 3600)),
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
}

impl Note {
    fn json(&self) -> Value {
        json!({ "seq": self.seq, "id": self.id, "by": self.by, "text": self.text, "at": self.at, "keep": self.keep, "live": self.live })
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

    fn status(&self, air: bool) -> Value {
        json!({ "card": self.card(air).iter().map(Note::json).collect::<Vec<_>>(), "quiet": self.quiet, "unread": self.unread, "on_air": air, "listeners": self.listeners.len() })
    }
}

/// 頼みが 1 つ来た (1 行の JSON)
fn guest(hub: &Mutex<Hub>, wake: RawFd, c: UnixStream) -> Result<(), String> {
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
    let poke = || unsafe {
        libc::write(wake, b"!".as_ptr() as *const _, 1);
    };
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
        let n = Note {
            seq: 0,
            id: clean(v["id"].as_str().unwrap_or(""), NAME_MAX, false),
            by: clean(v["by"].as_str().unwrap_or(""), NAME_MAX, false),
            text,
            at: unix_now(),
            keep: v["keep"].as_bool().unwrap_or(false),
            live: v["live"].as_bool().unwrap_or(false),
        };
        let seq = lock(hub).add(n);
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
    poke();
    to.write_all(format!("{}\n", a).as_bytes()).map_err(io)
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

/// カードの窓を描く: 知らせ 1 つが、角の丸い板 1 枚
fn draw_card(p: &mut Panel, notes: &[Note]) -> Result<(), String> {
    let lines: Vec<Vec<String>> = notes.iter().map(|n| wrap(&p.text, &n.text, CW - 2 * CPAD, BIG, MAX_LINES)).collect();
    let hs: Vec<i32> = lines.iter().map(|l| CPAD + HEAD_H + 6 + LINE_H * l.len() as i32 + CPAD - 4).collect();
    let total = hs.iter().sum::<i32>() + CGAP * (hs.len() as i32 - 1).max(0);
    p.resize(CW, total.max(1))?;
    let mut y = 0;
    let rs: Vec<Rect> = hs.iter().map(|&h| (Rect { x: 0, y, w: CW, h }, y += h + CGAP).0).collect();
    p.plates(&rs);
    for ((n, ls), r) in notes.iter().zip(&lines).zip(&rs) {
        let top = r.y + CPAD;
        p.icon(BELL_RING, r.x + CPAD + 7, top + 8, 13.0, panel::ACCENT);
        let who = if n.by.is_empty() { say("Notice", "知らせ") } else { &n.by };
        let t = clock(n.at);
        let tw = p.text.width(&t, panel::SMALL);
        p.draw_in(who, r.x + CPAD + 20, top + 13, CW - 2 * CPAD - 28 - tw, panel::SMALL, panel::DIM);
        p.draw(&t, r.x + CW - CPAD - tw, top + 13, panel::SMALL, panel::DIM);
        for (i, l) in ls.iter().enumerate() {
            p.draw(l, r.x + CPAD, top + HEAD_H + 6 + LINE_H * i as i32 + 15, BIG, panel::FG);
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
    let hub = Arc::new(Mutex::new(Hub { quiet: c.quiet, show: c.show, ..Default::default() }));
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
    let (mut card, mut shown, mut last) = (None::<Panel>, Vec::<Note>::new(), "");
    loop {
        let air = on_air();
        let (view, icon, next, busy) = {
            let mut h = lock(&hub);
            let next = h.expire();
            (h.card(air), h.icon(), next, !h.slots.is_empty())
        };
        if icons && icon != last {
            last = icon;
            let mut o = std::io::stdout();
            if writeln!(o, "{}", last).and_then(|_| o.flush()).is_err() {
                exit(0);
            }
        }
        if view != shown {
            if view.is_empty() {
                card = None;
            } else {
                if card.is_none() {
                    card = Panel::open("ainotify.card", "ainotify", CW, 1).map_err(|e| eprintln!("ainotify: {}", e)).ok();
                }
                if let Some(p) = card.as_mut()
                    && let Err(e) = draw_card(p, &view)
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

/// URL の JSON (aios の fetch で取る。20 秒まで)
fn get(url: &str) -> Result<Value, String> {
    let c = Command::new("fetch").arg(url).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("fetch: {}", e))?;
    let pid = c.id() as i32;
    let (tx, rx) = sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(c.wait_with_output());
    });
    let o = match rx.recv_timeout(Duration::from_secs(20)) {
        Ok(o) => o.map_err(|e| e.to_string())?,
        Err(_) => {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            return Err(format!("{}: no answer in 20 s", url));
        }
    };
    if !o.status.success() {
        return Err(format!("{}: {}", url, String::from_utf8_lossy(&o.stderr).trim()));
    }
    serde_json::from_slice(&o.stdout).map_err(|e| format!("{}: {}", url, e))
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
            let by = n["by"].as_str().filter(|b| !b.is_empty()).unwrap_or(say("Notice", "知らせ"));
            let t = clock(n["at"].as_u64().unwrap_or(0));
            let tw = p.text.width(&t, panel::SMALL);
            p.draw_in(by, PAD, y + 16, W - 2 * PAD - tw - 8, panel::SMALL, panel::DIM);
            p.draw(&t, W - PAD - tw, y + 16, panel::SMALL, panel::DIM);
            let one = n["text"].as_str().unwrap_or("").replace('\n', " ");
            p.draw_in(&one, PAD, y + 37, W - 2 * PAD, panel::FONT_SIZE, panel::FG);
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
        Note { seq: 0, id: id.into(), by: String::new(), text: text.into(), at: 0, keep: true, live: false }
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
}
