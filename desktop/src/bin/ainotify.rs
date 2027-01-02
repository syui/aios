// ainotify: デスクトップの知らせ。aiwm のバーのベルと、画面の右上に出るカード
//   ainotify send [--by NAME] [--id ID] [--kind KIND] [--progress N] [--keep] [--live] [--json] TEXT...
//                                知らせる (TEXT がなければ標準入力)。カードに出なかったら (配信中など)、わけを言う。--json なら答えを JSON で
//   ainotify run [--text TEXT] [--by --id --keep --live] CMD ARG...
//                                CMD を動かして、そのあいだ作業中のカードを、終わったら結果 (できた、しくじった) とかかった時間を出す
//   ainotify wait [--after SEQ] [SEC]
//                                次の知らせが来るまで待つ (1 行に 1 つの JSON。SEQ よりあとのものがもうあれば、すぐ)。来なければ 1 で終わる
//   ainotify clear [ID]          カードから消す (ID がなければ、みな。一覧には残る。途中のものを ID で消せば、一覧からも)
//   ainotify list [N]            さいきんの知らせ (1 行に 1 つの JSON、古いものから)
//   ainotify listen              来た知らせと、カードから消えたもの (1 行に 1 つの JSON)
//   ainotify quiet [on|off]      今は出さない (知らせは一覧にだけ入る)
//   ainotify size [N%]           カードの大きさ (字も。100% がふつう。配信で読めるように 150% など)
//   ainotify atproto [on|off]    atproto の通知 (ailog でログインしている自分あての mention、reply、quote) を知らせにするか
//   ainotify follow HANDLE[,HANDLE...] [COLLECTION] [--every SEC]
//                                その人 (atproto のアカウント) の新しい記録を、カードに出しつづける (既定は app.bsky.feed.post を 3 秒おき)。
//                                `ailog watch` の公開の記録を読むだけで、ログインは要らない。はじめにあるものは出さず、増えたものだけを
//                                古い順に。人ごとにカード 1 枚で、新しいものはその場所に上書き、消えない。公開されたものなので、配信中も出す。
//                                --bg なら受け口がうしろでつづける (ainotify follow off まで。名前がなければ、いま見張っているもの)
//   ainotify                     いまのようす (カードに出ているもの、出さないか、まだ見ていない数)
//   ainotify bar / panel         aiwm が動かす。bar が受け口になり、カードの窓も出す。panel はベルを押すと出る窓 (一覧とスイッチ)
// KIND は ok (できた)、error (しくじった)、warn (注意)、busy (作業中)。アイコンの形と色が変わる。--progress は 0〜100 か 3/10 で、カードに棒と %。
// busy と、種類のない --progress は、まだ途中のもの: カードには時刻のかわりに、はじめからの時間を出し、時間では消えない。一覧には同じ ID の
// さいごのものだけを残し、ベルは鳴らさない (終わったら、同じ ID で ok か error を出す。run はこれをする)
// 同じ ID の知らせは、カードの同じ場所に上書きする。--keep でなければ、カードからは数秒で消える (設定の show、8 秒)。
// カードは 3 つまでで、新しいものが上。窓の app_id は ainotify.card で、aiwm はそれを右の列 (バーの下、幅は 400 か画面の 3 分の 1 まで) の
// いちばん上に置き、列からはみ出すところは出さない。キーもポインタも渡さない (押したものは下の窓に届く)。
// aiwm の絵なので、録画や配信 (aivideo) にも入る。
// 録画中と配信中は、--live のついた知らせだけをカードに出す (ほかは一覧にだけ。見せるつもりのないものが映らないように)。
// そのあいだ --live のカードは時間では消えず、3 つをこえたら古いものから押し出される。終わったら、そこから show 秒で消える
// atproto のことは、みな ailog に頼む (ainotify は atproto と話さず、鍵も持たない)。自分は `ailog pds session` の handle (ailog で
// ログインしているアカウント)。--by が atproto の handle (syui.ai や @syui.ai) なら @syui.ai と出し、その人のアバターを丸くカードと
// 一覧に出す。handle から見るのはアバターだけ。絵は `ailog avatar` が ailog の置き場 (at-uri の形、DID/blob/CID) に置いたもの
// (JPEG か PNG)。うしろで聞き、1 日たつまで使う (取れなければ 1 時間ごとに試す。そのあいだはベル)。初めての人のカードは、
// アバターがわかるまで (4 秒まで) 出さずに待つ。砂場の中から知らせたものは、聞きに行かない。ainotify が終われば、動かした ailog も終わる
// 受け口は $XDG_RUNTIME_DIR/ainotify/door (自分だけ)。砂場 (aibox) の中のプログラムは send だけ
// 設定は ~/.config/ai.syui.os/notify/config: quiet (on か off)、show (カードに出しておく秒)、size (カードの大きさ %)、avatar (on か off。off なら取りに行かない)、
// atproto (on か off。既定は on)、reasons (知らせにする通知の種類。既定は mention reply quote。ほかに like repost follow)
#[path = "../lib/air.rs"]
mod air;
#[path = "../lib/peer.rs"]
mod peer;
#[path = "../lib/reader.rs"]
mod reader;
#[path = "../../../user/src/lib/place.rs"]
mod place;

use aikit_window::{self as panel, keys, text};
use panel::{Event, Panel, Rect};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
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

/// $XDG_RUNTIME_DIR (ssh から来たものなど、なければ /run/user/UID。aivoice と同じ)
fn runtime() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })), PathBuf::from)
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
    size: u32,
    avatar: bool,
    atproto: bool,
    reasons: Vec<String>,
}

/// カードの大きさ (%) の、いちばん小さいものと大きいもの
const SIZES: (u32, u32) = (75, 300);

/// atproto の通知のうち、知らせにするもの (設定の reasons がなければ)
const REASONS: [&str; 3] = ["mention", "reply", "quote"];
const ALL_REASONS: [&str; 6] = ["mention", "reply", "quote", "like", "repost", "follow"];

fn config_path() -> PathBuf {
    place::config("notify").join("config")
}

impl Config {
    fn load() -> Config {
        let mut c = Config { quiet: false, show: 8, size: 100, avatar: true, atproto: true, reasons: REASONS.map(String::from).to_vec() };
        for l in std::fs::read_to_string(config_path()).unwrap_or_default().lines() {
            let l = l.trim();
            let Some((k, v)) = l.split_once(char::is_whitespace).filter(|_| !l.starts_with('#')) else { continue };
            match (k, v.trim()) {
                ("quiet", v) => c.quiet = v == "on",
                ("show", v) => c.show = v.parse().map_or(c.show, |v: u64| v.clamp(1, 3600)),
                ("size", v) => c.size = v.trim_end_matches('%').parse().map_or(c.size, |v: u32| v.clamp(SIZES.0, SIZES.1)),
                ("avatar", v) => c.avatar = v != "off",
                ("atproto", v) => c.atproto = v != "off",
                ("reasons", v) => c.reasons = v.split([' ', ',']).filter(|r| ALL_REASONS.contains(r)).map(String::from).collect(),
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

fn on_air() -> bool {
    air::on_air(&runtime())
}

// ---- 受け口 ----

/// 知らせの種類
#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum Kind {
    #[default]
    Plain,
    Ok,
    Error,
    Warn,
    Busy,
}

impl Kind {
    const NAMES: [(&str, Kind); 4] = [("ok", Kind::Ok), ("error", Kind::Error), ("warn", Kind::Warn), ("busy", Kind::Busy)];

    fn of(name: &str) -> Option<Kind> {
        Kind::NAMES.iter().find(|k| k.0 == name).map(|k| k.1)
    }

    fn name(self) -> Option<&'static str> {
        Kind::NAMES.iter().find(|k| k.1 == self).map(|k| k.0)
    }

    /// カードのアイコンと色
    fn icon(self) -> (&'static str, u32) {
        match self {
            Kind::Plain => (BELL_RING, panel::ACCENT),
            Kind::Ok => ("\u{f05e0}", 0x5fd38d),
            Kind::Error => ("\u{f0159}", 0xf0716a),
            Kind::Warn => ("\u{f0026}", 0xf5a742),
            Kind::Busy => ("\u{f051f}", 0x6ab7f5),
        }
    }

    /// だれからか言っていないときの、名前のかわり
    fn label(self) -> &'static str {
        match self {
            Kind::Plain => say("Notice", "知らせ"),
            Kind::Ok => say("Done", "できた"),
            Kind::Error => say("Failed", "しくじった"),
            Kind::Warn => say("Warning", "注意"),
            Kind::Busy => say("Working", "作業中"),
        }
    }
}

/// 進みぐあい: 0〜100 (30、30%) か、いくつのうちのいくつ (3/10) → 0〜100
fn percent(s: &str) -> Option<u8> {
    let (n, of) = s.trim_end_matches('%').split_once('/').unwrap_or((s.trim_end_matches('%'), "100"));
    let (n, of): (f64, f64) = (n.trim().parse().ok()?, of.trim().parse().ok()?);
    (n >= 0.0 && of > 0.0 && of.is_finite()).then(|| (n / of * 100.0).min(100.0) as u8)
}

#[derive(Clone, PartialEq, Default)]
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
    kind: Kind,
    /// 進みぐあい (0〜100)
    progress: Option<u8>,
}

impl Note {
    fn json(&self) -> Value {
        let mut v = json!({ "seq": self.seq, "id": self.id, "by": self.by, "text": self.text, "at": self.at, "keep": self.keep, "live": self.live, "handle": self.handle });
        if let Some(k) = self.kind.name() {
            v["kind"] = k.into();
        }
        if let Some(p) = self.progress {
            v["progress"] = p.into();
        }
        v
    }

    /// まだ途中のもの (同じ ID で、つぎのようすか結果が来る)
    fn ongoing(&self) -> bool {
        self.kind == Kind::Busy || (self.kind == Kind::Plain && self.progress.is_some())
    }
}

/// カードの場所 1 つ: どの ID のものか、いま出している知らせ (0 ならまだない)、消す時刻、顔を待っている知らせ
struct Slot {
    id: String,
    seq: u64,
    until: Option<Instant>,
    /// 初めての人の顔がわかるまで、出さずに待つ知らせ: (seq、待つのをやめる時刻、keep)
    wait: Option<(u64, Instant, bool)>,
}

#[derive(Default)]
struct Hub {
    notes: VecDeque<Note>,
    /// うしろで見張っているもの (follow --bg)
    follow: Option<Follow>,
    /// 上から
    slots: Vec<Slot>,
    seq: u64,
    unread: u64,
    quiet: bool,
    show: u64,
    /// カードの大きさ (%)
    size: u32,
    /// 番号と、送る先
    listeners: Vec<(u64, SyncSender<String>)>,
    /// 聞く人の番号 (つぎは、これに 1 を足したもの)
    ears: u64,
    /// アバターを取りに行くか、覚えている顔 (handle の小文字で)、顔が変わるたびに増える数
    avatar: bool,
    faces: HashMap<String, Face>,
    face_gen: u64,
    /// atproto の通知を知らせにするか、その種類、自分 (ailog でログインしている handle。していなければ None)
    atproto: bool,
    reasons: Vec<String>,
    me: Option<String>,
    /// 自分をすぐ見なおす (atproto の通知を入れたとき。ログインしたあとなど)
    look: bool,
    /// さいごに見たとき、録画中か配信中だったか
    air: bool,
}

impl Hub {
    fn tell(&mut self, v: Value) {
        let l = v.to_string();
        self.listeners.retain(|(_, tx)| !matches!(tx.try_send(l.clone()), Err(TrySendError::Disconnected(_))));
    }

    /// 知らせを 1 つ入れる。air は録画中か配信中か
    fn add(&mut self, mut n: Note, air: bool) -> u64 {
        self.seq += 1;
        n.seq = self.seq;
        if n.id.is_empty() {
            n.id = format!("n{}", n.seq);
        }
        // 途中のものは、一覧には同じ ID のさいごのものだけ。時刻は、はじめのもののまま
        let before = self.notes.iter().rev().find(|o| o.id == n.id && o.ongoing()).map(|o| o.at);
        if n.ongoing() {
            n.at = before.unwrap_or(n.at);
        }
        if !self.quiet {
            let now = Instant::now();
            let until = (!n.keep).then(|| now + Duration::from_secs(self.show));
            // 初めての人は、顔がわかるまで出さずに待つ (出てからベルが顔に変わらないように)
            let wait = (!self.face_ready(&n)).then_some((n.seq, now + FACE_WAIT, n.keep));
            match self.slots.iter_mut().find(|s| s.id == n.id) {
                Some(s) if wait.is_some() => s.wait = wait,
                Some(s) => {
                    s.seq = n.seq;
                    s.until = until;
                    s.wait = None;
                }
                None if wait.is_some() => self.slots.insert(0, Slot { id: n.id.clone(), seq: 0, until: None, wait }),
                None => self.slots.insert(0, Slot { id: n.id.clone(), seq: n.seq, until, wait: None }),
            }
        }
        if before.is_some() {
            // 初めての人の顔を待つあいだは、前のものがまだカードに出ている
            let shown: Vec<u64> = self.slots.iter().map(|s| s.seq).collect();
            self.notes.retain(|o| o.id != n.id || !o.ongoing() || shown.contains(&o.seq));
        }
        self.unread += !n.ongoing() as u64;
        let mut v = n.json();
        v["event"] = "note".into();
        self.tell(v);
        self.notes.push_back(n);
        if self.notes.len() > HISTORY {
            self.notes.pop_front();
        }
        self.trim(air);
        self.seq
    }

    /// 入れた知らせが、いまカードに出ないなら、そのわけ
    fn hidden(&self, live: bool, air: bool) -> Option<&'static str> {
        if self.quiet { Some("quiet") } else { (air && !live).then_some("on air") }
    }

    /// 途中のまま、出していたものがいなくなった (run が殺されたなど)
    fn left(&mut self, seq: u64, air: bool) {
        let Some(n) = self.note(seq).filter(|n| n.ongoing()).cloned() else { return };
        let text = format!("{}\n{}", n.text, say("stopped without a result", "とちゅうで、いなくなった"));
        self.add(Note { text, kind: Kind::Warn, progress: None, at: unix_now(), keep: false, ..n }, air);
    }

    fn note(&self, seq: u64) -> Option<&Note> {
        self.notes.iter().rev().find(|n| n.seq == seq)
    }

    /// その場所のカードが、いま見えるか (出している知らせがあり、録画中と配信中なら --live のもの)
    fn visible(&self, s: &Slot, air: bool) -> bool {
        self.note(s.seq).is_some_and(|n| !air || n.live)
    }

    /// 見えるカードが CARDS をこえたら、古いもの (下) から押し出す。見えないもの (録画中の --live でないもの、顔を待つもの) は数えない
    fn trim(&mut self, air: bool) {
        let mut seen = 0;
        let out: Vec<String> = (self.slots.iter().enumerate())
            .filter(|(i, s)| {
                seen += self.visible(s, air) as usize;
                (self.visible(s, air) && seen > CARDS) || *i >= 4 * CARDS
            })
            .map(|(_, s)| s.id.clone())
            .collect();
        for g in out {
            self.clear(Some(&g));
        }
    }

    /// 知らせの顔の用意ができたか: handle でないか、アバターを取りに行かないか、顔があるか、一度聞きおえたか
    fn face_ready(&self, n: &Note) -> bool {
        !n.handle || !self.avatar || self.faces.get(&n.by.to_ascii_lowercase()).is_some_and(|f| f.px.is_some() || (f.next.is_some() && !f.busy))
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

    /// 時間をすすめる: 顔がわかったか待ちきれなくなったものを出し、時間の来たものをカードから消す。録画中と配信中は、
    /// --live のカードを時間では消さない (終わったら、そこから show 秒)。次に見るまでの長さ
    fn expire(&mut self, air: bool) -> Option<Duration> {
        let now = Instant::now();
        let show = Duration::from_secs(self.show);
        let ready: Vec<bool> = (self.slots.iter())
            .map(|s| s.wait.is_some_and(|(seq, until, _)| until <= now || self.note(seq).is_none_or(|n| self.face_ready(n))))
            .collect();
        for (s, r) in self.slots.iter_mut().zip(ready) {
            if let Some((seq, _, keep)) = s.wait.filter(|_| r) {
                (s.seq, s.until, s.wait) = (seq, (!keep).then_some(now + show), None);
            }
        }
        let ended = std::mem::replace(&mut self.air, air) && !air;
        let live: Vec<bool> = self.slots.iter().map(|s| self.note(s.seq).is_some_and(|n| n.live)).collect();
        if ended {
            for (s, _) in self.slots.iter_mut().zip(&live).filter(|(_, l)| **l) {
                s.until = s.until.map(|_| now + show);
            }
        }
        let runs = |s: &Slot, live: bool| s.wait.is_none() && !(air && live);
        let gone: Vec<String> = (self.slots.iter().zip(&live))
            .filter(|(s, l)| runs(s, **l) && s.until.is_some_and(|u| u <= now))
            .map(|(s, _)| s.id.clone())
            .collect();
        for g in gone {
            self.clear(Some(&g));
        }
        self.trim(air);
        let live: Vec<bool> = self.slots.iter().map(|s| self.note(s.seq).is_some_and(|n| n.live)).collect();
        let waits = self.slots.iter().filter_map(|s| s.wait.map(|w| w.1));
        let untils = self.slots.iter().zip(&live).filter(|(s, l)| runs(s, **l)).filter_map(|(s, _)| s.until);
        waits.chain(untils).min().map(|u| u.saturating_duration_since(now))
    }

    /// カードに出すもの (上から)
    fn card(&self, air: bool) -> Vec<Note> {
        if self.quiet {
            return vec![];
        }
        self.slots.iter().filter(|s| self.visible(s, air)).filter_map(|s| self.note(s.seq)).take(CARDS).cloned().collect()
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

    /// その handle の顔の絵のファイル (ailog の置き場。一覧の窓が読む)
    fn face_file(&self, handle: &str) -> Option<String> {
        self.faces.get(&handle.to_ascii_lowercase()).and_then(|f| f.file.clone())
    }

    /// 一覧に出す知らせ: handle なら、その人の顔の絵のファイルも
    fn note_json(&self, n: &Note) -> Value {
        let mut v = n.json();
        if let Some(f) = n.handle.then(|| self.face_file(&n.by)).flatten() {
            v["face"] = f.into();
        }
        v
    }

    fn status(&self, air: bool) -> Value {
        let me = self.me.as_ref().map(|h| json!({ "handle": h, "face": self.face_file(h) }));
        let follow = self.follow.as_ref().map(Follow::json);
        json!({ "card": self.card(air).iter().map(Note::json).collect::<Vec<_>>(), "quiet": self.quiet, "unread": self.unread, "on_air": air, "listeners": self.listeners.len(), "atproto": self.atproto, "me": me, "seq": self.seq, "follow": follow, "size": self.size })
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
        let me = {
            let mut h = lock(hub);
            h.ears += 1;
            let me = h.ears;
            h.listeners.push((me, tx));
            me
        };
        std::thread::spawn(move || pour(rx, to));
        // いなくなるまで待つ
        let _ = std::io::copy(&mut from, &mut std::io::sink());
        lock(hub).listeners.retain(|l| l.0 != me);
        return Ok(());
    }
    let mut hold = None;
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
        let mut n = Note {
            seq: 0,
            id: clean(v["id"].as_str().unwrap_or(""), NAME_MAX, false),
            by: by.clone(),
            text,
            at: unix_now(),
            keep: v["keep"].as_bool().unwrap_or(false),
            live: v["live"].as_bool().unwrap_or(false),
            handle,
            kind: match v["kind"].as_str() {
                None | Some("") => Kind::Plain,
                Some(k) => Kind::of(k).ok_or("kind: ok, error, warn or busy")?,
            },
            progress: v["progress"].as_u64().map(|p| p.min(100) as u8),
        };
        let air = on_air();
        let (live, ongoing) = (n.live, n.ongoing());
        // 途中のものは、結果が来るまで
        n.keep |= ongoing;
        let (seq, why) = {
            let mut h = lock(hub);
            (h.add(n, air), h.hidden(live, air))
        };
        if handle && lock(hub).avatar {
            want_face(hub, wake, &by);
        }
        hold = Some(seq).filter(|_| ongoing && v["hold"] == true);
        match why {
            Some(w) => json!({ "seq": seq, "shown": false, "why": w }),
            None => json!({ "seq": seq, "shown": true }),
        }
    } else if is("clear") {
        let (mut h, id) = (lock(hub), v["clear"].as_str());
        // 途中のものを名ざしで消すのは、取り下げるとき: 結果はもう来ないので、一覧にも残さない
        if let Some(i) = id {
            h.notes.retain(|n| n.id != i || !n.ongoing());
        }
        json!({ "cleared": h.clear(id) })
    } else if let Some(on) = v["quiet"].as_bool() {
        set_config("quiet", if on { "on" } else { "off" }).map_err(io)?;
        let mut h = lock(hub);
        h.quiet = on;
        if on {
            h.clear(None);
        }
        h.tell(json!({ "event": "quiet", "on": on }));
        json!({ "quiet": on })
    } else if let Some(n) = v["size"].as_u64() {
        let n = n.clamp(SIZES.0 as u64, SIZES.1 as u64) as u32;
        set_config("size", &n.to_string()).map_err(io)?;
        lock(hub).size = n;
        json!({ "size": n })
    } else if let Some(on) = v["atproto"].as_bool() {
        set_config("atproto", if on { "on" } else { "off" }).map_err(io)?;
        let mut h = lock(hub);
        h.atproto = on;
        h.look = true;
        h.tell(json!({ "event": "atproto", "on": on }));
        json!({ "atproto": on })
    } else if is("follow") {
        let f = Follow::ask(&v)?;
        let mut h = lock(hub);
        h.follow = f;
        json!({ "follow": h.follow.as_ref().map(Follow::json) })
    } else if is("seen") {
        lock(hub).unread = 0;
        json!({ "unread": 0 })
    } else if is("list") {
        let n = v["list"].as_u64().unwrap_or(20).min(HISTORY as u64) as usize;
        let h = lock(hub);
        let notes: Vec<Value> = h.notes.iter().skip(h.notes.len().saturating_sub(n)).map(|n| h.note_json(n)).collect();
        let mut s = h.status(on_air());
        s["notes"] = notes.into();
        s
    } else if is("status") {
        lock(hub).status(on_air())
    } else {
        return Err("send, clear, quiet, atproto, follow, seen, list, listen or status".into());
    };
    poke(wake);
    to.write_all(format!("{}\n", a).as_bytes()).map_err(io)?;
    if let Some(seq) = hold {
        // 途中のものを出した相手が、いなくなるまで待つ (結果を出していれば、何もしない)
        let _ = std::io::copy(&mut from, &mut std::io::sink());
        lock(hub).left(seq, on_air());
        poke(wake);
    }
    Ok(())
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

/// 行のあたまに来ない字 (その前の字といっしょに、次の行へ)
const NOT_FIRST: &str = "、。，．・：；！？!?,.:;」』）】〉》〕)]}〜ー…‥々ゝゞヽヾぁぃぅぇぉっゃゅょゎァィゥェォッャュョヮヵヶ";

/// 幅 w に折りかえす (英字の語は、なるべく空白で。「、」などは行のあたまにしない)
fn fold(width: impl Fn(&str) -> i32, s: &str, w: i32) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for para in s.split('\n') {
        let (mut line, mut lw) = (String::new(), 0);
        for c in para.chars() {
            let cw = width(c.encode_utf8(&mut [0; 4]));
            if lw + cw > w && !line.is_empty() {
                let half = line.len() / 2;
                let cut = if NOT_FIRST.contains(c) { line.char_indices().rev().find(|(_, h)| !NOT_FIRST.contains(*h)).map(|(i, _)| i) } else { line.rfind(' ').filter(|_| c != ' ' && c.is_ascii()) };
                let rest = cut.filter(|&i| i > 0 && i >= half).map_or(String::new(), |i| line.split_off(i).trim_start().to_string());
                out.push(std::mem::replace(&mut line, rest));
                lw = width(&line);
                if c == ' ' && line.is_empty() {
                    continue;
                }
            }
            line.push(c);
            lw += cw;
        }
        out.push(line);
    }
    out
}

/// 幅 w に折りかえす。max 行をこえたら、さいごの行の終わりを … に
fn wrap(t: &text::Text, s: &str, w: i32, size: f32, max: usize) -> Vec<String> {
    let mut out = fold(|s| t.width(s, size), s, w);
    if out.len() > max {
        let more = format!("{}{}", out[max - 1], out[max]);
        out.truncate(max);
        out[max - 1] = t.fit(&(more + "…"), w, size);
    }
    out
}

/// 出す名前: handle なら @ をつける。なければ、知らせの種類
fn name(by: &str, handle: bool, kind: Kind) -> String {
    match by {
        "" => kind.label().to_string(),
        _ if handle => format!("@{}", by),
        _ => by.to_string(),
    }
}

/// かかった時間 (0:07、12:34、1:02:03)
fn took(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{}:{:02}:{:02}", h, m, s) } else { format!("{}:{:02}", m, s) }
}

/// カードの右の上: 途中のものは進みぐあいとはじめからの時間、ほかは時刻
fn corner(n: &Note, now: u64) -> String {
    if !n.ongoing() {
        return clock(n.at);
    }
    let t = took(now.saturating_sub(n.at));
    n.progress.map_or(t.clone(), |p| format!("{}%  {}", p, t))
}

/// 進みぐあいの棒の高さと、その上のすきま
const BAR: i32 = 4;
const BAR_GAP: i32 = 8;

/// カードを何倍で描くか: 大きさ (%) と、カードを出せる幅から (はみ出すと切れるので、その幅まで)
fn scale(size: u32, room: i32) -> f32 {
    (size as f32 / 100.0).min((room as f32 / CW as f32).max(1.0))
}

/// aiwm がカードを出す列の幅 (aiwm の口に聞く。言わない aiwm なら 400)
fn card_room() -> i32 {
    let ask = || -> std::io::Result<String> {
        let mut c = UnixStream::connect(runtime().join("aiwm"))?;
        c.set_read_timeout(Some(Duration::from_secs(1)))?;
        c.write_all(b"see\n")?;
        c.shutdown(std::net::Shutdown::Write)?;
        let mut t = String::new();
        c.read_to_string(&mut t)?;
        Ok(t)
    };
    let v: Value = ask().ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    v["card_width"].as_i64().unwrap_or(400) as i32
}

/// カードの窓を描く: 知らせ 1 つが、角の丸い板 1 枚。顔があれば左に丸く (なければ種類のアイコン)
fn draw_card(p: &mut Panel, notes: &[Note], faces: &[Option<Arc<Vec<u8>>>], right: &[String], k: f32) -> Result<(), String> {
    let z = |v: i32| (v as f32 * k).round() as i32;
    let (cw, pad, av, line_h, head_h, big, small) = (z(CW), z(CPAD), z(AV), z(LINE_H), z(HEAD_H + 6), BIG * k, panel::SMALL * k);
    let faces: Vec<Option<Vec<u8>>> = faces.iter().map(|f| f.as_ref().map(|px| panel::shrink(px, FACE, FACE, av as usize))).collect();
    let left = |i: usize| if faces[i].is_some() { av + z(10) } else { 0 };
    let lines: Vec<Vec<String>> = notes.iter().enumerate().map(|(i, n)| wrap(&p.text, &n.text, cw - 2 * pad - left(i), big, MAX_LINES)).collect();
    let bar = |i: usize| if notes[i].progress.is_some() { z(BAR + BAR_GAP) } else { 0 };
    let hs: Vec<i32> = lines.iter().enumerate().map(|(i, l)| (pad + head_h + line_h * l.len() as i32 + pad - z(4)).max(if faces[i].is_some() { 2 * pad + av } else { 0 }) + bar(i)).collect();
    let total = hs.iter().sum::<i32>() + z(CGAP) * (hs.len() as i32 - 1).max(0);
    p.resize(cw, total.max(1))?;
    let mut y = 0;
    let rs: Vec<Rect> = hs.iter().map(|&h| (Rect { x: 0, y, w: cw, h }, y += h + z(CGAP)).0).collect();
    p.plates(&rs);
    for (i, ((n, ls), r)) in notes.iter().zip(&lines).zip(&rs).enumerate() {
        let top = r.y + pad;
        let x = r.x + pad + left(i);
        if let Some(px) = &faces[i] {
            p.image.face(r.x + pad, top, av, px);
        }
        // 顔があれば、種類のあるものだけ、名前の前に
        let (icon, color) = n.kind.icon();
        let name_x = if faces[i].is_some() && n.kind == Kind::Plain {
            x
        } else {
            p.icon(icon, x + z(7), top + z(8), 13.0 * k, color);
            x + z(20)
        };
        let who = name(&n.by, n.handle, n.kind);
        let t = &right[i];
        let tw = p.text.width(t, small);
        p.draw_in(&who, name_x, top + z(13), r.x + cw - pad - z(8) - tw - name_x, small, panel::DIM);
        p.draw(t, r.x + cw - pad - tw, top + z(13), small, panel::DIM);
        if let Some(v) = n.progress {
            let whole = Rect { x: r.x + pad, y: r.y + r.h - pad - z(BAR) + z(2), w: cw - 2 * pad, h: z(BAR) };
            p.image.round(whole, whole.h / 2, panel::FILL, 255);
            let w = whole.w * v as i32 / 100;
            if w >= whole.h {
                p.image.round(Rect { w, ..whole }, whole.h / 2, color, 255);
            }
        }
        for (j, l) in ls.iter().enumerate() {
            p.draw(l, x, top + head_h + line_h * j as i32 + z(15), big, panel::FG);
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
    let hub = Arc::new(Mutex::new(Hub { quiet: c.quiet, show: c.show, size: c.size, avatar: c.avatar, atproto: c.atproto, reasons: c.reasons, ..Default::default() }));
    let h = hub.clone();
    std::thread::spawn(move || atproto(h, wake));
    let h = hub.clone();
    std::thread::spawn(move || followed(h, wake));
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
    let (mut card, mut shown, mut last, mut room) = (None::<Panel>, (Vec::<Note>::new(), 0, Vec::<String>::new(), 0), "", CW);
    loop {
        let air = on_air();
        let (view, faces, icon, next, busy) = {
            let mut h = lock(&hub);
            let next = h.expire(air);
            let view = h.card(air);
            let faces: Vec<_> = view.iter().map(|n| h.face_of(n)).collect();
            let right: Vec<_> = view.iter().map(|n| corner(n, unix_now())).collect();
            ((view, h.face_gen, right, h.size), faces, h.icon(), next, !h.slots.is_empty())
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
                if card.is_none() || view.3 != shown.3 {
                    room = card_room();
                }
                if card.is_none() {
                    card = Panel::open("ainotify.card", "ainotify", CW, 1).map_err(|e| eprintln!("ainotify: {}", e)).ok();
                }
                if let Some(p) = card.as_mut()
                    && let Err(e) = draw_card(p, &view.0, &faces, &view.2, scale(view.3, room))
                {
                    eprintln!("ainotify: {}", e);
                    card = None;
                }
            }
            shown = view;
        }
        // カードがあれば、時間の来たものと、録画がはじまったか (途中のものは、はじめからの時間も) を見る
        let most = if shown.0.iter().any(Note::ongoing) { 250 } else { 1000 };
        let wait = if busy { next.map_or(most, |d| (d.as_millis().min(1000) as i32 + 1).min(most)) } else { -1 };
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

// ---- atproto: みな ailog に頼む ----

/// 記録から出す字の数
const SHOWN: usize = 160;

/// ailog を動かす用意。ainotify が終われば (kill されても)、ailog も終わる (PR_SET_PDEATHSIG)
fn ailog_cmd<S: AsRef<std::ffi::OsStr>>(args: impl IntoIterator<Item = S>) -> Command {
    let mut c = Command::new("ailog");
    c.args(args).stdin(Stdio::null());
    let parent = std::process::id() as i32;
    unsafe {
        c.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // 親が先に終わっていたら、動かさない
            if libc::getppid() != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        })
    };
    c
}

/// ailog を動かして、標準出力の JSON (さいごの値) を返す。secs 秒まで、出力は 64 KiB まで
fn ailog(args: &[&str], secs: u64) -> Result<Value, String> {
    let max = 1 << 16;
    let mut c = ailog_cmd(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("ailog: {}", e))?;
    let pid = c.id() as i32;
    let (mut out, mut err) = (c.stdout.take().unwrap(), c.stderr.take().unwrap());
    let said = std::thread::spawn(move || {
        let mut e = vec![];
        let _ = (&mut err).take(max as u64).read_to_end(&mut e);
        e
    });
    let (tx, rx) = sync_channel(1);
    std::thread::spawn(move || {
        let mut b = vec![];
        let _ = (&mut out).take(max as u64 + 1).read_to_end(&mut b);
        let _ = tx.send(b);
    });
    let got = rx.recv_timeout(Duration::from_secs(secs));
    if got.as_ref().is_ok_and(|b| b.len() > max) || got.is_err() {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    let st = c.wait().map_err(|e| e.to_string())?;
    let said = said.join().unwrap_or_default();
    let what = format!("ailog {}", args.join(" "));
    let b = got.map_err(|_| format!("{}: no answer in {} s", what, secs))?;
    if !st.success() {
        let e = String::from_utf8_lossy(&said);
        return Err(format!("{}: {}", what, e.trim().lines().last().unwrap_or("failed")));
    }
    last_json(&String::from_utf8_lossy(&b)).map_err(|e| format!("{}: {}", what, e))
}

/// 出力の JSON のさいごの値。ailog は 1 行のものも、何行にも分けたもの (pds session など) も出す
fn last_json(s: &str) -> Result<Value, String> {
    let mut last = None;
    for v in serde_json::Deserializer::from_str(s).into_iter::<Value>() {
        last = Some(v.map_err(|e| e.to_string())?);
    }
    last.ok_or_else(|| "no JSON".to_string())
}

// ---- 顔: 知らせた人が atproto の handle なら、そのアバター ----

/// 覚える顔の大きさ (正方形)、聞きなおすまで、聞けなかったときに次に試すまで、覚えておく人の数、アバターの絵の大きさの上限
const FACE: usize = 64;
const FACE_FRESH: Duration = Duration::from_secs(24 * 3600);
const FACE_RETRY: Duration = Duration::from_secs(3600);
const FACES: usize = 64;
const BLOB_MAX: usize = 4 << 20;
/// 初めての人のカードを、顔がわかるまで出さずに待つ長さの上限 (ailog が初めて取りに行くと 1〜4 秒)
const FACE_WAIT: Duration = Duration::from_secs(4);

#[derive(Default)]
struct Face {
    /// FACE×FACE の RGB (まだないか、アバターのない人なら None)
    px: Option<Arc<Vec<u8>>>,
    /// 絵のファイル (ailog の置き場)
    file: Option<String>,
    /// 次に聞きに行ってよい時刻 (None ならまだ一度も聞いていない)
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

/// 絵のファイルを読んで FACE×FACE に (JPEG か PNG、BLOB_MAX まで)
fn read_face(file: &str, size: usize) -> Result<Vec<u8>, String> {
    let mut b = vec![];
    std::fs::File::open(file).and_then(|f| f.take(BLOB_MAX as u64 + 1).read_to_end(&mut b)).map_err(|e| format!("{}: {}", file, e))?;
    if b.len() > BLOB_MAX {
        return Err(format!("{}: more than {} bytes", file, BLOB_MAX));
    }
    let (px, w, h) = decode(&b).ok_or(format!("{}: not a JPEG or PNG", file))?;
    Ok(panel::shrink(&px, w, h, size))
}

/// ailog に聞いた顔: (FACE×FACE の RGB と絵のファイル。アバターがなければ None、古いものしかないか)
type Got = (Option<(Vec<u8>, String)>, bool);

/// その人の顔を ailog に聞く。古いものしかなければ (stale)、早めに聞きなおす
fn fetch_face(handle: &str) -> Result<Got, String> {
    let a = ailog(&["avatar", handle], 90)?;
    let stale = a["stale"] == true;
    let Some(file) = a["path"].as_str() else { return Ok((None, stale)) };
    Ok((Some((read_face(file, FACE)?, file.to_string())), stale))
}

/// その人の顔を、まだないか古ければ、うしろで ailog に聞く。わかったら受け口の輪を起こす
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
        let got = fetch_face(&key);
        if let Err(e) = &got {
            eprintln!("ainotify: avatar: {}", e);
        }
        let mut h = lock(&hub);
        let f = h.faces.entry(key).or_default();
        f.busy = false;
        match got {
            Ok((face, stale)) => {
                let (px, file) = face.map_or((None, None), |(px, file)| (Some(Arc::new(px)), Some(file)));
                f.px = px;
                f.file = file;
                f.next = Some(Instant::now() + if stale { FACE_RETRY } else { FACE_FRESH });
            }
            Err(_) => f.next = Some(Instant::now() + FACE_RETRY),
        }
        h.face_gen += 1;
        drop(h);
        poke(wake);
    });
}

// ---- atproto の通知: ailog notify listen ----

/// 自分 (ailog でログインしているか) を見なおす間と、通知が途切れたときに待つ長さ
const AT_AGAIN: Duration = Duration::from_secs(60);

/// `ailog notify listen` の 1 行 → (だれ、字)
fn atproto_note(v: &Value) -> Option<(String, String)> {
    let by = v["author"]["handle"].as_str().filter(|h| is_handle(h))?.to_ascii_lowercase();
    let text = match v["reason"].as_str()? {
        "like" => say("liked your post", "いいね").to_string(),
        "repost" => say("reposted your post", "リポスト").to_string(),
        "follow" => say("followed you", "フォロー").to_string(),
        _ => v["text"].as_str().filter(|t| !t.trim().is_empty())?.chars().take(SHOWN).collect(),
    };
    Some((by, clean(&text, TEXT_MAX, true)))
}

/// 自分の handle (ailog でログインしていなければ None)。ファイルを読むだけで、ネットには行かない
fn whoami() -> Option<String> {
    ailog(&["pds", "session"], 20).ok()?["handle"].as_str().filter(|h| is_handle(h)).map(str::to_ascii_lowercase)
}

/// 受け口のうしろで: 自分を知り、atproto の通知を on のあいだ `ailog notify listen` で受けて、知らせにする
fn atproto(hub: Arc<Mutex<Hub>>, wake: RawFd) {
    let mut looked: Option<Instant> = None;
    loop {
        if std::mem::take(&mut lock(&hub).look) {
            looked = None;
        }
        if looked.is_none_or(|t| t.elapsed() >= AT_AGAIN) {
            looked = Some(Instant::now());
            let me = whoami();
            let mut h = lock(&hub);
            if h.me != me {
                h.me = me.clone();
                h.tell(json!({ "event": "me", "handle": me }));
                let avatar = h.avatar;
                drop(h);
                if let Some(me) = me.as_deref().filter(|_| avatar) {
                    want_face(&hub, wake, me);
                }
                poke(wake);
            }
        }
        let (on, me, reasons) = {
            let h = lock(&hub);
            (h.atproto, h.me.clone(), h.reasons.clone())
        };
        if !on || me.is_none() || reasons.is_empty() {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let mut args = vec!["notify".to_string(), "listen".into()];
        for r in &reasons {
            args.extend(["-r".to_string(), r.clone()]);
        }
        let on = || {
            let h = lock(&hub);
            h.atproto && h.reasons == reasons
        };
        let said = ailog_lines(&args, on, |v| {
            if let Some((by, text)) = atproto_note(v) {
                add_from(&hub, wake, Note { by, text, at: unix_now(), handle: true, ..Note::default() });
            }
        });
        if let Some(said) = said {
            // ログインが切れたなどで終わった: 自分を見なおして、しばらくしてからもう一度
            eprintln!("ainotify: ailog notify listen ended: {}", said);
            looked = None;
            std::thread::sleep(AT_AGAIN);
        }
    }
}

/// 受け口の中から知らせを入れて、その人の顔も聞く
fn add_from(hub: &Arc<Mutex<Hub>>, wake: RawFd, n: Note) {
    let by = n.by.clone();
    let air = on_air();
    let avatar = {
        let mut h = lock(hub);
        h.add(n, air);
        h.avatar
    };
    if avatar && is_handle(&by) {
        want_face(hub, wake, &by);
    }
    poke(wake);
}

/// ailog を動かして、出した行を 1 つずつ each に。on でなくなったら止めて None、自分で終わったなら、さいごに言ったこと
fn ailog_lines(args: &[String], on: impl Fn() -> bool, mut each: impl FnMut(&Value)) -> Option<String> {
    let mut c = match ailog_cmd(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return Some(e.to_string()),
    };
    let (tx, rx) = sync_channel::<String>(BEHIND);
    let (out, err) = (c.stdout.take().unwrap(), c.stderr.take().unwrap());
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let said = std::thread::spawn(move || BufReader::new(err).lines().map_while(Result::ok).last());
    let off = loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(l) => drop(serde_json::from_str(&l).map(|v| each(&v))),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if on() => {}
            Err(e) => break e == std::sync::mpsc::RecvTimeoutError::Timeout,
        }
    };
    unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
    let st = c.wait();
    let said = said.join().ok().flatten().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    (!off).then(|| said.unwrap_or_else(|| st.map_or_else(|e| e.to_string(), |s| s.to_string())))
}

// ---- follow: その人の公開の記録を見張る (ailog watch) ----

/// `ailog watch` の 1 行 → (だれ、字)
fn watched(v: &Value) -> Option<(String, String)> {
    let by = v["handle"].as_str().map(|h| h.trim_start_matches('@').to_ascii_lowercase())?;
    let text: String = v["text"].as_str().filter(|t| !t.trim().is_empty())?.chars().take(SHOWN).collect();
    Some((by, text))
}

const POSTS: &str = "app.bsky.feed.post";

/// 受け口がうしろで見張るもの (follow --bg)
#[derive(Clone, Debug, PartialEq)]
struct Follow {
    names: String,
    collection: String,
    every: u64,
    /// さいごに ailog watch が終わったわけ (動いていれば None)
    error: Option<String>,
}

impl Follow {
    /// 頼み: {"follow": "HANDLE[,HANDLE...]", "collection", "every"}。null ならやめる
    fn ask(v: &Value) -> Result<Option<Follow>, String> {
        let Some(names) = v["follow"].as_str() else { return Ok(None) };
        let names: Vec<&str> = names.split(',').map(|n| n.trim().trim_start_matches('@')).filter(|n| !n.is_empty()).collect();
        if names.is_empty() || !names.iter().all(|n| is_handle(n)) {
            return Err("follow: handles of atproto (syui.ai,ai.syui.ai)".into());
        }
        let collection = v["collection"].as_str().filter(|c| !c.is_empty()).unwrap_or(POSTS);
        // 種類の名前 (NSID) は、handle と同じく点で分けた名前
        if collection.split('.').count() < 3 || !collection.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') || collection.starts_with('-') {
            return Err(format!("follow: {} is not a collection ({})", collection, POSTS));
        }
        Ok(Some(Follow { names: names.join(","), collection: collection.into(), every: v["every"].as_u64().unwrap_or(3).clamp(2, 60), error: None }))
    }

    fn json(&self) -> Value {
        let mut v = json!({ "names": self.names, "collection": self.collection, "every": self.every });
        if let Some(e) = &self.error {
            v["error"] = e.as_str().into();
        }
        v
    }

    /// 同じものを見張っているか
    fn same(&self, o: &Option<Follow>) -> bool {
        o.as_ref().is_some_and(|o| (&o.names, &o.collection, o.every) == (&self.names, &self.collection, self.every))
    }
}

/// 受け口のうしろで: follow --bg で頼まれたものを、やめるまで見張る
fn followed(hub: Arc<Mutex<Hub>>, wake: RawFd) {
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let Some(f) = lock(&hub).follow.clone() else { continue };
        let on = || f.same(&lock(&hub).follow);
        let args = ["watch", &f.names, "-c", &f.collection, "-i", &f.every.to_string()].map(String::from);
        let said = ailog_lines(&args, on, |v| {
            if let Some((by, text)) = watched(v).filter(|_| on()) {
                if let Some(f) = lock(&hub).follow.as_mut() {
                    f.error = None;
                }
                let handle = is_handle(&by);
                add_from(&hub, wake, Note { id: format!("follow:{}", by), by, text: clean(&text, TEXT_MAX, true), at: unix_now(), keep: true, live: true, handle, ..Note::default() });
            }
        });
        if let Some(said) = said {
            eprintln!("ainotify: ailog watch ended: {}", said);
            if on()
                && let Some(f) = lock(&hub).follow.as_mut()
            {
                f.error = Some(said);
            }
            let t0 = Instant::now();
            while on() && t0.elapsed() < AT_AGAIN {
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

fn follow(names: &str, collection: &str, every: u64) -> Result<(), String> {
    if names.split(',').all(|n| n.trim().is_empty()) {
        return Err("follow HANDLE[,HANDLE...] [COLLECTION] [--every SEC] [--bg]".into());
    }
    connect()?;
    let every = every.to_string();
    let mut c = ailog_cmd(&["watch", names, "-c", collection, "-i", &every]).stdout(Stdio::piped()).spawn().map_err(|e| format!("ailog: {}", e))?;
    let mut last_err = String::new();
    for l in BufReader::new(c.stdout.take().unwrap()).lines().map_while(Result::ok) {
        let Some((by, t)) = serde_json::from_str(&l).ok().as_ref().and_then(watched) else { continue };
        // aiwm を起こしなおしているあいだなどは、出せない (見張りはつづける)
        match ask(json!({ "send": t, "by": by, "id": format!("follow:{}", by), "keep": true, "live": true })) {
            Ok(a) => println!("{}", json!({ "by": by, "text": t, "seq": a["seq"] })),
            Err(e) if e != last_err => {
                eprintln!("ainotify: {}", e);
                last_err = e;
            }
            Err(_) => {}
        }
    }
    let st = c.wait().map_err(|e| e.to_string())?;
    Err(format!("ailog watch ended ({})", st))
}

// ---- wait: 次の知らせを待つ ----

/// SEQ よりあとの知らせ (なければ、これから来るもの)。途中のものは数えない。secs 秒待っても来なければ、からっぽ
fn wait(after: Option<u64>, secs: Option<u64>) -> Result<Vec<Value>, String> {
    let until = secs.map(|s| Instant::now() + Duration::from_secs(s));
    // 聞きはじめてから一覧を見る (あいだに来たものを落とさないように)
    let mut ears = BufReader::new(connect()?);
    ears.get_ref().write_all(b"{\"listen\":true}\n").map_err(|e| e.to_string())?;
    let s = ask(json!({ "list": HISTORY }))?;
    let now = s["seq"].as_u64().unwrap_or(0);
    // 受け口が起こしなおされて、数がはじめからになっていれば、みな新しい
    let after = after.map_or(now, |a| if a > now { 0 } else { a });
    let fresh = |n: &Value| n["seq"].as_u64().is_some_and(|q| q > after) && n["kind"] != "busy" && (n.get("progress").is_none() || n.get("kind").is_some());
    let got: Vec<Value> = s["notes"].as_array().into_iter().flatten().filter(|n| fresh(n)).cloned().collect();
    if !got.is_empty() {
        return Ok(got);
    }
    loop {
        let left = until.map(|u| u.saturating_duration_since(Instant::now()));
        if left.is_some_and(|l| l.is_zero()) {
            return Ok(vec![]);
        }
        ears.get_ref().set_read_timeout(left).map_err(|e| e.to_string())?;
        let mut l = String::new();
        match ears.read_line(&mut l) {
            Ok(0) => return Err("ainotify bar ended".into()),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(vec![]),
            Err(e) => return Err(e.to_string()),
        }
        let mut v: Value = serde_json::from_str(&l).unwrap_or_default();
        if v["event"] == "note" && fresh(&v) {
            v.as_object_mut().unwrap().remove("event");
            return Ok(vec![v]);
        }
    }
}

// ---- run: コマンドを動かして、作業中と結果のカードを ----

/// 知らせを出すときの、オプションのもの
#[derive(Default)]
struct Opts {
    by: String,
    id: String,
    kind: String,
    progress: Option<u8>,
    keep: bool,
    live: bool,
}

impl Opts {
    fn send(&self, text: &str) -> Value {
        let mut v = json!({ "send": text, "by": self.by, "id": self.id, "kind": self.kind, "keep": self.keep, "live": self.live });
        if let Some(p) = self.progress {
            v["progress"] = p.into();
        }
        v
    }
}

/// コマンドの終わりかた → 種類と、カードの 2 行目と、自分の終了コード
fn ended(st: std::process::ExitStatus, secs: u64) -> (Kind, String, i32) {
    use std::os::unix::process::ExitStatusExt;
    let t = took(secs);
    match (st.code(), st.signal()) {
        (Some(0), _) => (Kind::Ok, t, 0),
        (Some(c), _) => (Kind::Error, format!("{} {}  {}", say("status", "終了コード"), c, t), c),
        (_, Some(s @ (libc::SIGINT | libc::SIGTERM | libc::SIGHUP))) => (Kind::Warn, format!("{}  {}", say("stopped", "止めた"), t), 128 + s),
        (_, s) => (Kind::Error, format!("{} {}  {}", say("signal", "シグナル"), s.unwrap_or(0), t), 128 + s.unwrap_or(0)),
    }
}

/// コマンドを動かして、そのあいだと終わりを知らせる。知らせが出せなくても、コマンドは動かす。終了コードはコマンドのもの
fn run(cmd: &[String], text: &str, mut o: Opts) -> ! {
    let Some(prog) = cmd.first() else { die("run [--text TEXT] CMD ARG...") };
    let what = if text.is_empty() { cmd.join(" ") } else { text.to_string() };
    // カードは 4 行まで。結果の行が切れないように
    let what: String = if what.chars().count() > 90 { what.chars().take(89).chain(['…']).collect() } else { what };
    if o.id.is_empty() {
        // 同じところの同じコマンドは、同じカードに (しくじったカードが、つぎに動かしたときに変わる)
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        (cmd, std::env::current_dir().ok()).hash(&mut h);
        o.id = format!("run:{:016x}", h.finish());
    }
    let mut c = Command::new(prog);
    c.args(&cmd[1..]);
    unsafe {
        // Ctrl+C はコマンドだけに効き (run は結果を出すまで残る)、run が殺されたら、コマンドも終わる
        c.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGQUIT, libc::SIG_DFL);
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong, 0, 0, 0);
            Ok(())
        });
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGQUIT, libc::SIG_IGN);
    }
    let t0 = Instant::now();
    let mut child = c.spawn().unwrap_or_else(|e| {
        eprintln!("ainotify: {}: {}", prog, e);
        exit(127)
    });
    // つないだままにして、run が殺されたら、受け口が作業中のカードを片づける
    let hold = connect().and_then(|s| {
        let busy = Opts { kind: "busy".into(), by: o.by.clone(), id: o.id.clone(), ..o };
        let mut v = busy.send(&what);
        v["hold"] = true.into();
        (&s).write_all(format!("{}\n", v).as_bytes()).map_err(|e| e.to_string())?;
        let mut l = String::new();
        BufReader::new(&s).read_line(&mut l).map_err(|e| e.to_string())?;
        Ok(s)
    });
    if let Err(e) = &hold {
        eprintln!("ainotify: {}", e);
    }
    let st = child.wait().unwrap_or_else(|e| die(e));
    let (kind, line, code) = ended(st, t0.elapsed().as_secs());
    o.kind = kind.name().unwrap_or("").into();
    // しくじったものは、見るまで残す
    o.keep |= kind == Kind::Error;
    if hold.is_ok()
        && let Err(e) = ask(o.send(&format!("{}\n{}", what, line)))
    {
        eprintln!("ainotify: {}", e);
    }
    exit(code)
}

// ---- panel: ベルを押すと出る窓 ----

const W: i32 = 320;
const PAD: i32 = 16;
const HEAD: i32 = 44;
const ROW: i32 = 48;
const FOOT: i32 = 40;
const ROWS: usize = 8;
const ROW_AV: i32 = 28;
/// 自分と atproto の通知のスイッチの段
const AT: i32 = 40;
const ME_AV: i32 = 24;

fn run_panel() -> Result<(), String> {
    let mut ears = BufReader::new(connect()?);
    ears.get_ref().write_all(b"{\"listen\":true}\n").map_err(|e| e.to_string())?;
    let mut s = ask(json!({ "list": ROWS }))?;
    ask(json!({ "seen": true }))?;
    let mut over = None;
    let mut p: Option<Panel> = None;
    // 顔の絵 (ailog の置き場のファイル → 縮めたもの)。窓が開いているあいだだけ覚える
    let mut faces: HashMap<(String, usize), Option<Vec<u8>>> = HashMap::new();
    let mut face = |file: Option<&str>, size: i32| -> Option<Vec<u8>> {
        let f = file?.to_string();
        faces.entry((f.clone(), size as usize)).or_insert_with(|| read_face(&f, size as usize).ok()).clone()
    };
    loop {
        let quiet = s["quiet"].as_bool().unwrap_or(false);
        let at_on = s["atproto"].as_bool().unwrap_or(false);
        let me = s["me"]["handle"].as_str().map(str::to_string);
        let notes: Vec<Value> = s["notes"].as_array().cloned().unwrap_or_default().into_iter().rev().collect();
        let carded = !s["card"].as_array().is_none_or(|c| c.is_empty());
        let rows = notes.len().max(1) as i32;
        let h = HEAD + AT + ROW * rows + if carded { FOOT } else { 8 };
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
        // 自分 (ailog でログインしているアカウント) と、atproto の通知のスイッチ
        let at = Rect { x: W - PAD - 40, y: HEAD + 9, w: 40, h: 22 };
        let at_label = say("atproto", "atproto の通知");
        let aw = p.text.width(at_label, panel::SMALL);
        p.draw(at_label, at.x - 8 - aw, HEAD + 25, panel::SMALL, panel::DIM);
        p.switch(at.x, at.y, at_on);
        match &me {
            Some(m) => {
                let x = match face(s["me"]["face"].as_str(), ME_AV) {
                    Some(px) => {
                        p.image.face(PAD, HEAD + 8, ME_AV, &px);
                        PAD + ME_AV + 8
                    }
                    None => PAD,
                };
                p.draw_in(&name(m, true, Kind::Plain), x, HEAD + 25, at.x - 8 - aw - 8 - x, panel::SMALL, panel::FG);
            }
            None => p.draw_in(say("not logged in (ailog)", "ailog でログインしていない"), PAD, HEAD + 25, at.x - 8 - aw - 8 - PAD, panel::SMALL, panel::DIM),
        }
        let top = HEAD + AT;
        if notes.is_empty() {
            p.draw(say("Nothing yet", "まだ何もない"), PAD, top + 28, panel::FONT_SIZE, panel::DIM);
        }
        for (i, n) in notes.iter().enumerate() {
            let y = top + ROW * i as i32;
            let by = n["by"].as_str().unwrap_or("");
            let handle = n["handle"] == true;
            // 顔は、受け口が ailog から聞いた絵のファイルを読むだけ
            let x = match face(n["face"].as_str().filter(|_| handle), ROW_AV) {
                Some(px) => {
                    p.image.face(PAD, y + 10, ROW_AV, &px);
                    PAD + ROW_AV + 10
                }
                None => PAD,
            };
            let t = clock(n["at"].as_u64().unwrap_or(0));
            let tw = p.text.width(&t, panel::SMALL);
            let kind = n["kind"].as_str().and_then(Kind::of).unwrap_or_default();
            let name_x = if kind == Kind::Plain {
                x
            } else {
                let (icon, color) = kind.icon();
                p.icon(icon, x + 6, y + 12, 12.0, color);
                x + 18
            };
            p.draw_in(&name(by, handle, kind), name_x, y + 16, W - PAD - name_x - tw - 8, panel::SMALL, panel::DIM);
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
                Event::Key(keys::KEY_ESC, _) => return Ok(()),
                Event::Move(x, y) => over = (carded && clear.has(x, y)).then_some(0),
                Event::Leave => over = None,
                Event::Down(x, y) if Rect { x: sw.x - 8 - lw, y: 0, w: W - sw.x + 8 + lw, h: HEAD }.has(x, y) => {
                    ask(json!({ "quiet": !quiet }))?;
                    again = true;
                }
                Event::Down(x, y) if Rect { x: at.x - 8 - aw, y: HEAD, w: W - at.x + 8 + aw, h: AT }.has(x, y) => {
                    ask(json!({ "atproto": !at_on }))?;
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

const HELP: &str = "\
ainotify                                   what is shown now (JSON)
ainotify send [OPTION...] TEXT...          show a card (no TEXT: from standard input)
  --kind ok|error|warn|busy                its icon and colour
  --progress N                             a bar: 0..100, or 3/10
  --by NAME                                from whom (a handle of atproto: with its avatar)
  --id ID                                  the same ID: in the same place
  --keep                                   until it is cleared
  --live                                   also while recording or on air
  --json                                   say what became of it
ainotify run [--text TEXT] [OPTION...] CMD ARG...
                                           run CMD: a card while it works, then how it ended
ainotify wait [--after SEQ] [SEC]          wait for the next notice (JSON lines; status 1: none came)
ainotify list [N] / listen                 the last ones / as they come (JSON lines)
ainotify clear [ID]                        take cards away
ainotify quiet [on|off]                    no cards for now
ainotify size [N%]                         how large the cards are (100%; 150% to be read on a stream)
ainotify atproto [on|off]                  notifications of atproto (ailog)
ainotify follow HANDLE[,HANDLE...] [COLLECTION] [--every SEC] [--bg]
                                           show what they write (--bg: in the background, until follow off)";

fn main() {
    let mut a = std::env::args().skip(1);
    let op = a.next().unwrap_or_default();
    let (mut o, mut every, mut words) = (Opts::default(), 3, Vec::new());
    let (mut text, mut after, mut bg, mut json_out) = (String::new(), None, false, false);
    while let Some(x) = a.next() {
        let mut val = || a.next().unwrap_or_else(|| die(format!("{}: a value is missing", x)));
        match x.as_str() {
            "--by" => o.by = val(),
            "--id" => o.id = val(),
            "--kind" => {
                o.kind = val();
                if Kind::of(&o.kind).is_none() {
                    die("--kind: ok, error, warn or busy");
                }
            }
            "--progress" => o.progress = Some(percent(&val()).unwrap_or_else(|| die("--progress: 0..100, or 3/10"))),
            "--keep" => o.keep = true,
            "--live" => o.live = true,
            "--json" => json_out = true,
            "--text" => text = val(),
            "--bg" => bg = true,
            "--after" => after = Some(val().parse().unwrap_or_else(|_| die("--after: a number (seq)"))),
            "--every" => every = val().parse::<u64>().unwrap_or_else(|_| die("--every: seconds")).clamp(2, 60),
            "--" => words.extend(a.by_ref()),
            _ => {
                words.push(x);
                // run は、コマンドからあとは、みなコマンドのもの
                if op == "run" {
                    words.extend(a.by_ref());
                }
            }
        }
    }
    if op == "run" {
        run(&words, &text, o);
    }
    let words = words.join(" ");
    let print = |v: Value| println!("{}", v);
    let r = match op.as_str() {
        "bar" => serve(true),
        "serve" => serve(false),
        "panel" => run_panel(),
        "help" | "--help" | "-h" => {
            println!("{}", HELP);
            Ok(())
        }
        "send" => {
            let mut text = words;
            if text.is_empty() {
                std::io::stdin().take(1 << 16).read_to_string(&mut text).unwrap_or_else(|e| die(e));
            }
            ask(o.send(&text)).map(|v| match v["why"].as_str() {
                _ if json_out => print(v),
                Some("quiet") => eprintln!("ainotify: {}", say("no card: do not disturb is on (it is in the list)", "カードには出ていない: 「今は出さない」になっている (一覧には入れた)")),
                Some(_) => eprintln!("ainotify: {}", say("no card: recording or on air, and it is not --live (it is in the list)", "カードには出ていない: 録画中か配信中 (見せてよいものなら --live。一覧には入れた)")),
                None => {}
            })
        }
        "wait" => {
            let secs = Some(words.trim()).filter(|w| !w.is_empty()).map(|w| w.parse().unwrap_or_else(|_| die("wait [--after SEQ] [SEC]")));
            wait(after, secs).map(|got| {
                if got.is_empty() {
                    exit(1);
                }
                got.into_iter().for_each(print);
            })
        }
        "clear" => ask(json!({ "clear": Some(words).filter(|w| !w.is_empty()) })).map(|_| ()),
        "quiet" => match words.as_str() {
            "" => ask(json!({ "status": true })).map(|v| println!("{}", if v["quiet"] == true { "on" } else { "off" })),
            "on" | "off" => ask(json!({ "quiet": words == "on" })).map(|_| ()),
            _ => Err("quiet [on|off]".into()),
        },
        "size" => match words.trim_end_matches('%') {
            "" => ask(json!({ "status": true })).map(|v| println!("{}%", v["size"])),
            n => match n.parse::<u32>() {
                Ok(n) if (SIZES.0..=SIZES.1).contains(&n) => ask(json!({ "size": n })).map(|_| ()),
                _ => Err(format!("size [{}%..{}%]", SIZES.0, SIZES.1)),
            },
        },
        "atproto" => match words.as_str() {
            "" => ask(json!({ "status": true })).map(|v| println!("{}", if v["atproto"] == true { "on" } else { "off" })),
            "on" | "off" => ask(json!({ "atproto": words == "on" })).map(|_| ()),
            _ => Err("atproto [on|off]".into()),
        },
        "list" => ask(json!({ "list": words.parse::<u64>().unwrap_or(20) })).map(|v| {
            for n in v["notes"].as_array().into_iter().flatten() {
                print(n.clone());
            }
        }),
        "listen" => connect().and_then(|c| {
            (&c).write_all(b"{\"listen\":true}\n").map_err(|e| e.to_string())?;
            reader::exit_when_gone();
            for l in BufReader::new(&c).lines().map_while(Result::ok) {
                println!("{}", l);
            }
            Ok(())
        }),
        "follow" => {
            let mut w = words.split_whitespace();
            let (names, collection) = (w.next().unwrap_or("").to_string(), w.next().unwrap_or(POSTS));
            match names.as_str() {
                "" if !bg => ask(json!({ "status": true })).map(|v| print(v["follow"].clone())),
                "off" => ask(json!({ "follow": null })).map(|_| ()),
                _ if bg => ask(json!({ "follow": names, "collection": collection, "every": every })).map(|_| ()),
                _ => follow(&names, collection, every),
            }
        }
        "" => ask(json!({ "status": true })).map(print),
        _ => Err(format!("{}: not a command (ainotify --help)", op)),
    };
    if let Err(e) = r {
        die(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> Hub {
        Hub { show: 8, size: 100, ..Default::default() }
    }

    fn note(id: &str, text: &str) -> Note {
        Note { id: id.into(), text: text.into(), keep: true, ..Note::default() }
    }

    #[test]
    fn lines_start_with_a_letter() {
        let f = |s: &str, w: i32| fold(|s| s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum(), s, w).join("|");
        assert_eq!(f("いまね、できた！", 6), "いま|ね、で|きた！");
        assert_eq!(f("できたよ！！", 8), "できた|よ！！");
        assert_eq!(f("あ\n、い", 8), "あ|、い");
        assert_eq!(f("hello big world", 9), "hello big|world");
        assert_eq!(f("hello wide world", 9), "hello|wide|world");
        // みな、あたまに来ない字でも、終わる
        assert_eq!(f("！！！！！", 4), "！！|！！|！");
        assert_eq!(f("a, b", 1), "a|,|b");
    }

    #[test]
    fn cards_grow_as_far_as_the_column() {
        assert_eq!((scale(100, 400), scale(150, 640), scale(75, 400)), (1.0, 1.5, 0.75));
        // 列からはみ出すと切れるので、そこまで
        assert_eq!(scale(300, 640), 640.0 / 340.0);
        assert_eq!(scale(100, 0), 1.0);
    }

    #[test]
    fn same_id_overwrites_in_place() {
        let mut h = hub();
        h.add(note("a", "1"), false);
        h.add(note("b", "2"), false);
        h.add(note("a", "3"), false);
        let c: Vec<String> = h.card(false).iter().map(|n| n.text.clone()).collect();
        assert_eq!(c, vec!["2", "3"]);
        assert_eq!(h.notes.len(), 3);
        assert_eq!(h.unread, 3);
    }

    #[test]
    fn three_cards_at_most_newest_on_top() {
        let mut h = hub();
        for i in 0..5 {
            h.add(note("", &i.to_string()), false);
        }
        let c: Vec<String> = h.card(false).iter().map(|n| n.text.clone()).collect();
        assert_eq!(c, vec!["4", "3", "2"]);
    }

    #[test]
    fn on_air_shows_only_live() {
        let mut h = hub();
        h.add(note("a", "private"), false);
        h.add(Note { live: true, ..note("b", "for the stream") }, false);
        assert_eq!(h.card(true).len(), 1);
        assert_eq!(h.card(true)[0].text, "for the stream");
        assert_eq!(h.card(false).len(), 2);
    }

    #[test]
    fn quiet_keeps_the_list_only() {
        let mut h = hub();
        h.quiet = true;
        h.add(note("a", "x"), false);
        assert!(h.card(false).is_empty() && h.slots.is_empty() && h.notes.len() == 1);
    }

    #[test]
    fn not_kept_goes_away() {
        let mut h = hub();
        h.show = 0;
        h.add(Note { keep: false, ..note("a", "x") }, false);
        h.expire(false);
        assert!(h.card(false).is_empty());
    }

    fn texts(h: &Hub, air: bool) -> Vec<String> {
        h.card(air).iter().map(|n| n.text.clone()).collect()
    }

    #[test]
    fn on_air_live_cards_stay_until_pushed_out() {
        let mut h = hub();
        h.show = 0;
        let live = |t: &str| Note { keep: false, live: true, ..note("", t) };
        h.add(Note { keep: false, ..note("", "before") }, false);
        h.add(Note { keep: true, ..note("k", "kept, not for the stream") }, false);
        h.add(live("1"), true);
        h.add(live("2"), true);
        h.expire(true);
        assert_eq!(texts(&h, true), vec!["2", "1"], "not gone by time on air");
        h.add(Note { keep: false, ..note("", "private") }, true);
        h.add(live("3"), true);
        assert_eq!(texts(&h, true), vec!["3", "2", "1"], "one not for the stream does not push one out");
        h.add(live("4"), true);
        h.expire(true);
        assert_eq!(texts(&h, true), vec!["4", "3", "2"], "the oldest is pushed out");
        // 終わったら、そこから show 秒 (ここでは 0) で消える。--keep のものは残る
        h.expire(false);
        assert_eq!(texts(&h, false), vec!["kept, not for the stream"]);
    }

    #[test]
    fn a_new_face_is_waited_for() {
        let mut h = Hub { avatar: true, ..hub() };
        let by = |b: &str, t: &str| Note { by: b.into(), handle: true, ..note("", t) };
        h.add(note("", "first"), false);
        h.add(by("new.test", "from someone new"), false);
        assert_eq!(texts(&h, false), vec!["first"], "not yet: no face known");
        h.expire(false);
        assert_eq!(texts(&h, false), vec!["first"]);
        // ailog が答えた (アバターがなくても、聞きおえたら出す)
        h.faces.insert("new.test".into(), Face { next: Some(Instant::now() + FACE_FRESH), ..Default::default() });
        h.expire(false);
        assert_eq!(texts(&h, false), vec!["from someone new", "first"]);
        // 知っている人は待たない
        h.add(by("New.Test", "again"), false);
        assert_eq!(texts(&h, false)[0], "again");
        // 答えがなくても、FACE_WAIT がたてば出す
        h.add(by("slow.test", "slow"), false);
        h.faces.insert("slow.test".into(), Face { busy: true, ..Default::default() });
        h.expire(false);
        assert_eq!(texts(&h, false)[0], "again");
        h.slots[0].wait.as_mut().unwrap().1 = Instant::now();
        h.expire(false);
        assert_eq!(texts(&h, false), vec!["slow", "again", "from someone new"]);
    }

    #[test]
    fn work_going_on_is_one_line_of_the_list() {
        let mut h = hub();
        let busy = |p: Option<u8>, at: u64| Note { kind: Kind::Busy, progress: p, at, ..note("job", "build") };
        h.add(note("a", "x"), false);
        h.add(busy(None, 100), false);
        let seq = h.add(busy(Some(40), 130), false);
        assert_eq!((h.notes.len(), h.unread, h.slots.len()), (2, 1, 2));
        // 時刻は、はじめのもの: 経った時間が出る
        assert_eq!((h.notes[1].at, h.notes[1].progress, corner(&h.notes[1], 175)), (100, Some(40), "40%  1:15".into()));
        // 結果は、途中のものに代わる。もう途中のものではないので、いなくなっても何もしない
        h.add(Note { kind: Kind::Ok, at: 200, ..note("job", "done") }, false);
        h.left(seq, false);
        assert_eq!((h.notes.len(), h.unread, h.notes[1].text.as_str(), h.notes[1].at), (2, 2, "done", 200));
        // もう一度: はじめから。途中でいなくなったら、そう言う
        let seq = h.add(busy(None, 300), false);
        assert_eq!((h.notes.len(), h.notes[2].at), (3, 300));
        h.left(seq, false);
        assert_eq!((h.notes.len(), h.notes[2].kind, h.notes[2].text.lines().next()), (3, Kind::Warn, Some("build")));
        assert_eq!(h.slots.len(), 2);
    }

    #[test]
    fn says_why_there_is_no_card() {
        let mut h = hub();
        assert_eq!((h.hidden(false, false), h.hidden(false, true), h.hidden(true, true)), (None, Some("on air"), None));
        h.quiet = true;
        assert_eq!(h.hidden(true, false), Some("quiet"));
    }

    #[test]
    fn how_far_and_how_long() {
        assert_eq!(["30", "30%", "3/10", "1/3", "250", "0/5"].map(percent), [Some(30), Some(30), Some(30), Some(33), Some(100), Some(0)]);
        assert!(["", "x", "-1", "1/0", "1/2/3", "nan", "1/inf"].iter().all(|s| percent(s).is_none()));
        assert_eq!([7, 754, 3723].map(took), ["0:07", "12:34", "1:02:03"]);
        for (n, k) in Kind::NAMES {
            assert_eq!((Kind::of(n), k.name()), (Some(k), Some(n)));
        }
        use std::os::unix::process::ExitStatusExt;
        let end = |raw: i32| ended(std::process::ExitStatus::from_raw(raw), 5);
        assert_eq!((end(0).0, end(0).2, end(3 << 8).0, end(3 << 8).2), (Kind::Ok, 0, Kind::Error, 3));
        assert_eq!((end(2).0, end(2).2, end(11).0, end(11).2), (Kind::Warn, 130, Kind::Error, 139));
    }

    #[test]
    fn whom_to_follow() {
        let f = |v: Value| Follow::ask(&v).map(|f| f.map(|f| (f.names, f.collection, f.every)));
        assert_eq!(f(json!({ "follow": "@syui.ai, ai.syui.ai", "collection": "ai.syui.ue.chat", "every": 1 })), Ok(Some(("syui.ai,ai.syui.ai".into(), "ai.syui.ue.chat".into(), 2))));
        assert_eq!(f(json!({ "follow": "syui.ai" })), Ok(Some(("syui.ai".into(), POSTS.into(), 3))));
        assert_eq!(f(json!({ "follow": null })), Ok(None));
        for bad in [json!({ "follow": "-x" }), json!({ "follow": "" }), json!({ "follow": "syui" }), json!({ "follow": "syui.ai", "collection": "-c" }), json!({ "follow": "syui.ai", "collection": "a b.c.d" })] {
            assert!(f(bad.clone()).is_err(), "{}", bad);
        }
    }

    #[test]
    fn follow_and_atproto_lines_become_notes() {
        let w = json!({ "handle": "Syui.ai", "did": "did:plc:x", "text": "あ".repeat(200) });
        let (by, t) = watched(&w).unwrap();
        assert_eq!((by.as_str(), t.chars().count()), ("syui.ai", SHOWN));
        assert!(watched(&json!({ "handle": "syui.ai", "text": " " })).is_none());
        let n = |reason: &str, text: &str| json!({ "reason": reason, "author": { "did": "did:plc:x", "handle": "Syui.ai" }, "text": text });
        assert_eq!(atproto_note(&n("mention", "やあ\u{1b}")), Some(("syui.ai".into(), "やあ".into())));
        assert_eq!(atproto_note(&n("like", "")).map(|x| x.0), Some("syui.ai".into()));
        assert!(atproto_note(&n("reply", "")).is_none());
        let mut bad = n("mention", "x");
        bad["author"]["handle"] = "not a handle".into();
        assert!(atproto_note(&bad).is_none());
    }

    #[test]
    fn ailog_json_on_one_line_or_many() {
        let me = |s: &str| last_json(s).map(|v| v["handle"].as_str().unwrap_or("").to_string());
        assert_eq!(me("{\"handle\":\"a.test\"}\n"), Ok("a.test".into()));
        assert_eq!(me("{\n  \"did\": \"did:plc:x\",\n  \"handle\": \"a.test\"\n}\n"), Ok("a.test".into()));
        assert_eq!(me("{\"handle\":\"a\"}\n{\"handle\":\"b\"}\n"), Ok("b".into()));
        assert!(last_json("").is_err());
        assert!(last_json("{\"handle\":").is_err());
    }

    #[test]
    fn the_list_carries_the_face_file_from_ailog() {
        let mut h = hub();
        h.faces.insert("syui.ai".into(), Face { file: Some("/x/did:plc:x/blob/c".into()), ..Default::default() });
        let n = Note { by: "syui.ai".into(), handle: true, ..note("a", "x") };
        assert_eq!(h.note_json(&n)["face"], "/x/did:plc:x/blob/c");
        let n = Note { by: "syui.ai".into(), handle: false, ..note("a", "x") };
        assert!(h.note_json(&n).get("face").is_none());
        h.me = Some("syui.ai".into());
        assert_eq!(h.status(false)["me"], json!({ "handle": "syui.ai", "face": "/x/did:plc:x/blob/c" }));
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
        assert_eq!(name("ai.syui.ai", true, Kind::Ok), "@ai.syui.ai");
        assert_eq!(name("ai.syui.ai", false, Kind::Plain), "ai.syui.ai");
        assert_eq!(name("テスト", false, Kind::Plain), "テスト");
        assert_eq!(name("", false, Kind::Error), Kind::Error.label());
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
}
