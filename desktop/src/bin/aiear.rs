// aiear: 話しかけられるところ。いつも聞いているか、聞いていないかの、スイッチは 1 つ。聞くもの (耳) と、答えるもの (頭) は、外からつなぐ
//   aiear                 いまのようす
//   aiear on|off|toggle   聞きはじめる、やめる
//   aiear mode [NAME]     頭に、どこまでさせるか (talk look ask free)。選ぶのは人で、起きたときは設定の mode
//   aiear listen          できごとを 1 行に 1 つの JSON で (state part heard passed stop error)
//   aiear source          耳になる: 標準出力に {"on": true} か {"on": false} が出るので、そのあいだだけ聞いて、文字にしたものを標準入力に
//       {"part": 聞いているとちゅうの文}、{"text": 文, "from": はじまり, "to": おわり} (いまの何 ms 前か)、{"error": わけ}
//   aiear mind            頭になる: 標準出力に {"text": 話しかけられた文, "caption": 返事を字幕に出してよいか} と
//       {"stop": true} (やめて) が出る。考えているあいだは、標準入力に
//       {"busy": true}、終わったら {"busy": false}。声は aivoice に頼む。してよいかを聞いているあいだは {"ask": すること}、答えが来たら {"ask": ""}
//   aiear config          いまの設定 (知らない名前や、数でない数があれば、そう言う)
//   aiear bar / panel     aiwm が動かす (バーの item。アイコンを押すたびに、on と off が入れかわる。右のボタンなら、mode を選ぶ窓)
// 話しかけた文は、答えおわるまで、右上のカード (ainotify) に。録画中と配信中は出さない (show live なら出す)
// 音は、ここには来ない。来るのは文字だけで、どこにも残さない。自分に言われたのでない文は、頭にも渡さない
//   - 名前 (アイ) を呼ばれたら、話がはじまる。あとは stay 秒だまるまで、呼ばなくてよい。call off なら、聞こえた文はみな渡す
//   - aivoice が話しているあいだに聞こえた文は、自分の声なら捨てる (言っている文とくらべる)。うなずきも。「とめて」なら、声も頭もとめる。
//     ほかの話なら、声をとめて、そちらを聞く
// 設定は /etc/aiear/config (既定は desktop/etc/aiear/config) で、~/.config/ai.syui.os/ear/config に書いた行が勝つ。1 行に「名前 値」、ことばは
//   空白で区切る。聞こえるたびに読むので、書けばすぐ効く。どれが何かは doc/hw.md、いまのものは aiear config
// しくみ: aiear run が $XDG_RUNTIME_DIR/aiear/door で待つ。だれかが使うときに起き、off でだれもいなければ、10 分で終わる。起きたときは off。
//   パッケージが新しくなったら、話していないときに、だれも切らずに新しいものになる (../lib/renew.rs)。スイッチはそのまま。
//   砂場 (aibox) の中のものには、ようすだけ
use aikit_window as panel;
#[path = "../lib/air.rs"]
mod air;
#[path = "../lib/peer.rs"]
mod peer;
#[path = "../../../user/src/lib/place.rs"]
mod place;
#[path = "../lib/reader.rs"]
mod reader;
#[path = "../lib/renew.rs"]
mod renew;

use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// 読まずにためてよい行の数。こえた相手は切る
const BEHIND: usize = 256;
const IDLE: Duration = Duration::from_secs(600);
const TEXT: usize = 2000;
/// 答えおわってから、話しかけた文のカードを消すまで (考えおわってから声が出るまでより、長く)
const CALM: Duration = Duration::from_secs(2);
/// 入れかわるまえに、だまっている長さ
const QUIET: Duration = Duration::from_secs(3);
/// 既定の設定。ここにある名前だけが、設定できるもの
const DEFAULT: &str = include_str!("../../etc/aiear/config");

const CHECK: &str = "\u{f012c}";
const MIC: &str = "\u{f036c}";
const MIC_OFF: &str = "\u{f036d}";

/// 頭に、どこまでさせるか: 名前、英語、日本語。はじめのものが、ふつう
const MODES: [(&str, &str, &str); 4] = [
    ("free", "Go ahead", "まかせる"),
    ("ask", "Ask first", "きいてから"),
    ("look", "Only look", "見るだけ"),
    ("talk", "No shell", "シェルなし"),
];

fn mode(s: &str) -> Option<(&'static str, &'static str)> {
    MODES.iter().find(|m| m.0 == s).map(|m| (m.0, if panel::japanese() { m.2 } else { m.1 }))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn die(e: impl std::fmt::Display) -> ! {
    eprintln!("aiear: {}", e);
    exit(1)
}

fn run_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map_or_else(|| format!("/run/user/{}", unsafe { libc::getuid() }).into(), PathBuf::from)
}

// ---- 設定 ----

/// 名前と値。既定、機械のもの、自分のもの、の順に重ねる
struct Config(Vec<(String, String)>);

impl Config {
    fn load() -> Config {
        Config::read().0
    }

    /// 設定と、読めなかった行
    fn read() -> (Config, Vec<String>) {
        let files = ["/etc/aiear/config".into(), place::config("ear").join("config")];
        Config::of(files.iter().map(|p: &PathBuf| std::fs::read_to_string(p).unwrap_or_default()))
    }

    fn of(files: impl Iterator<Item = String>) -> (Config, Vec<String>) {
        let split = |l: &str| l.split_once(char::is_whitespace).map_or((l.to_string(), String::new()), |(k, v)| (k.into(), v.trim().into()));
        let lines = |f: &str| f.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(split).collect::<Vec<_>>();
        let (mut c, mut bad) = (lines(DEFAULT), vec![]);
        for (k, v) in files.flat_map(|f| lines(&f)) {
            let number = |v: &str| v.parse::<u64>().is_ok();
            match c.iter_mut().find(|x| x.0 == k) {
                None => bad.push(format!("unknown setting: {}", k)),
                Some(x) if number(&x.1) && !number(&v) => bad.push(format!("not a number: {} {}", k, v)),
                Some(x) => x.1 = v,
            }
        }
        (Config(c), bad)
    }

    fn get(&self, k: &str) -> &str {
        self.0.iter().find(|x| x.0 == k).map_or("", |x| &x.1)
    }

    fn on(&self, k: &str) -> bool {
        self.get(k) != "off"
    }

    /// 話の文を、画面に出してよいか: show が on なら、録画中と配信中は出さない
    fn shows(&self) -> bool {
        self.get("show") == "live" || self.on("show") && !air::on_air(&run_dir())
    }

    fn number(&self, k: &str) -> u64 {
        self.get(k).parse().unwrap_or(0)
    }

    fn words(&self, k: &str) -> impl Iterator<Item = &str> {
        self.get(k).split_whitespace()
    }

    /// 聞こえた文とくらべる形で
    fn letters(&self, k: &str) -> Vec<String> {
        self.words(k).map(letters).filter(|w| !w.is_empty()).collect()
    }

    /// 声が鳴り終わってからも、部屋にのこる長さ
    fn tail(&self) -> Duration {
        Duration::from_millis(self.number("tail"))
    }

    /// 呼ばれてから、呼ばれなくてもよい長さ
    fn stay(&self) -> Duration {
        Duration::from_secs(self.number("stay"))
    }
}

// ---- 聞こえた文を見る ----

fn letters(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric() || *c == 'ー').flat_map(char::to_lowercase).collect()
}

fn katakana(c: char) -> bool {
    ('ァ'..='ヺ').contains(&c) || c == 'ー'
}

fn kanji(c: char) -> bool {
    ('一'..='鿿').contains(&c)
}

/// 名前を呼んでいるか。そのあとの文を返す。名前だけで 1 つのことばのとき (うしろが、くぎりか、ちがう種類の字) だけ: アイスや、愛する は、ちがう。
/// くぎりは書かれないことがあるので、漢字の名前のあとの漢字 (愛星のお話) は、呼んだほうと見る
fn called<'a>(text: &'a str, c: &Config) -> Option<&'a str> {
    let head = |s: &'a str| s.trim_start_matches(|c: char| !c.is_alphanumeric());
    let t = head(text);
    // ねえアイ (「え」や「、」が落ちることもある)
    for t in std::iter::once(t).chain(c.words("hey").filter_map(|w| t.strip_prefix(w))).map(head) {
        for n in c.words("name") {
            let Some(rest) = t.get(..n.len()).filter(|h| h.to_lowercase() == n.to_lowercase()).map(|_| &t[n.len()..]) else { continue };
            let rest = c.words("title").find_map(|w| rest.strip_prefix(w)).unwrap_or(rest);
            let end = match rest.chars().next() {
                None => true,
                Some(c) if !c.is_alphanumeric() => c != 'ー',
                Some(c) => n.chars().all(katakana) && !katakana(c) || n.chars().all(kanji) && (kanji(c) || katakana(c)),
            };
            if end {
                return Some(head(rest));
            }
        }
    }
    None
}

/// とめてほしいと言っているか (名前を呼んでからでも)
fn stops(text: &str, c: &Config) -> bool {
    let t = letters(called(text, c).unwrap_or(text));
    let (stop, end) = (c.letters("stop"), c.letters("stop-end"));
    stop.iter().any(|w| t.strip_prefix(w.as_str()).is_some_and(|r| r.is_empty() || stop.iter().chain(&end).any(|w| w == r)))
}

fn nods(text: &str, c: &Config) -> bool {
    let (mut t, nod) = (letters(text), c.letters("nod"));
    while let Some(w) = nod.iter().filter(|w| t.starts_with(w.as_str())).max_by_key(|w| w.len()) {
        t.drain(..w.len());
    }
    t.chars().count() < 2
}

/// 聞こえた文は、自分の言っている文か: 2 字ずつの組が、半分より多く入っている (聞きちがいがあっても、のこりは合う)
fn echo(heard: &str, said: &str) -> bool {
    let (h, s): (Vec<char>, Vec<char>) = (letters(heard).chars().collect(), letters(said).chars().collect());
    if h.len() < 2 {
        return true;
    }
    let same = h.windows(2).filter(|p| s.windows(2).any(|q| *p == q)).count();
    same * 2 > h.len() - 1
}

// ---- まんなか ----

/// aivoice の話したもの 1 つ
struct Said {
    id: u64,
    text: String,
    from: Instant,
    to: Option<Instant>,
}

#[derive(Default)]
struct State {
    on: bool,
    /// 頭が考えているか
    busy: bool,
    /// 呼ばなくてよいのは、いつまでか
    talk: Option<Instant>,
    /// 新しいものがうしろ。古いものは捨てる
    said: VecDeque<Said>,
    /// 耳がしくじったわけ
    error: String,
    shown: bool,
    /// on と off の知らせを、いつ消すか
    notice: Option<Instant>,
    /// 話しかけた文のカードが出ていれば、さいごに答えていた時刻
    card: Option<Instant>,
    /// とめてと言われた時刻: その文のつづきは、もう聞かない
    hushed: Option<Instant>,
    /// 選ばれた mode (なければ、設定の)
    mode: Option<&'static str>,
    /// 頭が、してよいかを聞いて、答えを待っている: うなずきも答え
    asking: bool,
    /// 耳か頭から、さいごに何か来た時刻
    came: Option<Instant>,
}

impl State {
    fn talking(&self) -> bool {
        self.busy || self.speaking() || self.talk.is_some_and(|t| Instant::now() < t)
    }

    fn speaking(&self) -> bool {
        self.said.iter().any(|s| s.to.is_none())
    }

    /// from から to までのあいだに、話していたこと
    fn over(&self, from: Instant, to: Instant, tail: Duration) -> Option<String> {
        let t: Vec<&str> = self.said.iter().filter(|s| s.from < to && s.to.is_none_or(|e| e + tail > from)).map(|s| s.text.as_str()).collect();
        (!t.is_empty()).then(|| t.join(" "))
    }
}

/// 聞こえた文を、どうするか
#[derive(Debug, PartialEq)]
enum Do {
    Give,
    Stop,
    Pass(&'static str),
}

type Ends = Mutex<Vec<(u64, SyncSender<String>)>>;

#[derive(Default)]
struct Hub {
    state: Mutex<State>,
    listeners: Ends,
    ears: Ends,
    minds: Ends,
    next: AtomicU64,
    guests: AtomicUsize,
    /// 動いている aivoice listen (なければ 0)
    voice: AtomicI32,
    stay: renew::Guests,
}

fn send(to: &Ends, v: &Value) {
    let l = v.to_string() + "\n";
    lock(to).retain(|s| s.1.try_send(l.clone()).is_ok());
}

impl Hub {
    fn status(&self) -> Value {
        let (ear, mind) = (!lock(&self.ears).is_empty(), !lock(&self.minds).is_empty());
        let set = Config::load();
        let s = lock(&self.state);
        let mode = s.mode.or(mode(set.get("mode")).map(|m| m.0)).unwrap_or(MODES[0].0);
        let mut v = json!({ "on": s.on, "mode": mode, "ear": ear, "mind": mind, "talking": s.talking(), "busy": s.busy, "speaking": s.speaking() });
        if !s.error.is_empty() {
            v["error"] = json!(s.error);
        }
        v
    }

    fn told(&self) {
        let mut v = self.status();
        v["event"] = json!("state");
        send(&self.listeners, &v);
    }

    /// 耳に言うこと: 聞くかどうかと、聞きとってほしい名前
    fn to_ear(&self) -> Value {
        json!({ "on": lock(&self.state).on, "name": Config::load().words("name").next() })
    }

    fn switch(&self, on: Option<bool>) -> bool {
        let on = {
            let mut s = lock(&self.state);
            s.on = on.unwrap_or(!s.on);
            (s.talk, s.error) = (None, String::new());
            s.on
        };
        send(&self.ears, &self.to_ear());
        if !on {
            self.deaf();
            self.uncard();
        }
        self.clear();
        self.told();
        self.notice(on);
        on
    }

    fn choose(&self, name: &str) -> Result<(), String> {
        let (name, label) = mode(name).ok_or_else(|| format!("no mode {}: {}", name, MODES.map(|m| m.0).join(" ")))?;
        lock(&self.state).mode = Some(name);
        self.told();
        let c = Config::load();
        if c.on("show") {
            self.flash(&c, label);
        }
        Ok(())
    }

    /// 頭が、してよいかを聞いている (空の字なら、答えが来た)。何をするのかは、声では言いきれないので、カードに
    fn asks(&self, what: &str) {
        let was = std::mem::replace(&mut lock(&self.state).asking, !what.is_empty());
        let c = Config::load();
        if !what.is_empty() && c.shows() {
            let live = if c.get("show") == "live" { &["--live"][..] } else { &[] };
            notify([&["send", "--id", "aiear-ask", "--kind", "warn", "--keep"][..], live, &["--", what]].concat());
        } else if was {
            notify(vec!["clear", "aiear-ask"]);
        }
    }

    /// 切りかわったことを、画面の下に少しだけ (ゲームの中では、バーが見えない)
    fn notice(&self, on: bool) {
        let c = Config::load();
        if !c.on("show") {
            return;
        }
        let (deaf, mindless) = (lock(&self.ears).is_empty(), lock(&self.minds).is_empty());
        let s = c.get(match () {
            _ if !on => "say-off",
            _ if deaf => "say-no-ear",
            _ if mindless => "say-no-mind",
            _ => "say-on",
        });
        self.flash(&c, s);
    }

    fn flash(&self, c: &Config, s: &str) {
        {
            let mut st = lock(&self.state);
            (st.shown, st.notice) = (true, Some(Instant::now() + Duration::from_millis(c.number("notice"))));
        }
        screen(&format!("say {}\n", s));
    }

    /// aivoice のできごとを聞くのを、やめる
    fn deaf(&self) {
        let p = self.voice.swap(0, Ordering::SeqCst);
        if p > 0 {
            unsafe { libc::kill(p, libc::SIGTERM) };
        }
    }

    /// 何もしていない (入れかわっても、だれも困らない)
    fn calm(&self) -> bool {
        let s = lock(&self.state);
        let quiet = |t: Instant| t.elapsed() > QUIET;
        !s.talking() && !s.asking && s.notice.is_none() && s.card.is_none() && s.came.is_none_or(quiet) && s.said.iter().all(|x| x.to.is_some_and(quiet)) && self.guests.load(Ordering::SeqCst) == self.stay.len()
    }

    /// 新しいプログラムになる。スイッチとモードはそのまま
    fn renew(&self, new: &Path, door: &UnixListener) {
        self.clear();
        let p = self.voice.load(Ordering::SeqCst);
        self.deaf();
        if p > 0 {
            // 終わるのを待つ。見とどけるのは、起こしたスレッドか、新しい自分
            let mut i: libc::siginfo_t = unsafe { std::mem::zeroed() };
            unsafe { libc::waitid(libc::P_PID, p as _, &mut i, libc::WEXITED | libc::WNOWAIT) };
        }
        let state = {
            let s = lock(&self.state);
            json!({ "on": s.on, "mode": s.mode, "error": s.error })
        };
        renew::become_new(new, door, &self.stay, state);
    }

    /// 出した文を消す
    fn clear(&self) {
        if std::mem::take(&mut lock(&self.state).shown) {
            screen("say\n");
        }
    }

    /// 話しかけた文を、右上のカードに (ainotify)。答えおわるまで出しておく
    fn card(&self, c: &Config, text: &str) {
        let (me, live) = (c.get("me"), c.get("show") == "live");
        let by = if me.is_empty() { vec![] } else { vec!["--by", me] };
        notify([&["send", "--id", "aiear", "--kind", "busy"][..], &by, if live { &["--live"] } else { &[] }, &["--", text]].concat());
        lock(&self.state).card = Some(Instant::now());
    }

    fn uncard(&self) {
        if lock(&self.state).card.take().is_some() {
            notify(vec!["clear", "aiear"]);
        }
    }

    fn decide(&self, c: &Config, text: &str, from: Instant, to: Instant) -> Do {
        let s = lock(&self.state);
        if !s.on {
            return Do::Pass("off");
        }
        if s.hushed.is_some_and(|t| from < t + c.tail() * 2) && stops(text, c) {
            return Do::Pass("stopped");
        }
        let over = s.over(from, to, c.tail());
        if (over.is_some() || s.busy) && stops(text, c) && over.as_deref().is_none_or(|o| !c.letters("stop").iter().any(|w| letters(o).contains(w))) {
            return Do::Stop;
        }
        if let Some(said) = over {
            return if echo(text, &said) { Do::Pass("echo") } else if nods(text, c) && !s.asking { Do::Pass("nod") } else { Do::Give };
        }
        if !c.on("call") || s.talking() || called(text, c).is_some() { Do::Give } else { Do::Pass("not called") }
    }

    /// 声をとめる
    fn hush(&self) {
        if lock(&self.state).speaking() {
            let _ = Command::new("aivoice").arg("stop").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    }

    fn stop(&self) {
        lock(&self.state).hushed = Some(Instant::now());
        send(&self.minds, &json!({ "stop": true }));
        self.hush();
        send(&self.listeners, &json!({ "event": "stop" }));
    }

    /// 耳から来た 1 行
    fn heard(&self, v: &Value) {
        let (now, c) = (Instant::now(), Config::load());
        let ago = |k: &str| now.checked_sub(Duration::from_millis(v[k].as_u64().unwrap_or(0).min(600_000))).unwrap_or(now);
        if let Some(e) = v["error"].as_str() {
            lock(&self.state).error = e.chars().take(200).collect();
            send(&self.listeners, &json!({ "event": "error", "why": e }));
            self.told();
        } else if let Some(t) = v["part"].as_str() {
            let t: String = t.chars().take(TEXT).collect();
            // とめてほしいときは、言いおわるのを待たない
            match self.decide(&c, &t, now, now) {
                Do::Stop => self.stop(),
                Do::Give if c.shows() && !lock(&self.state).speaking() => {
                    {
                        let mut s = lock(&self.state);
                        (s.shown, s.notice) = (true, None);
                    }
                    screen(&format!("say {}\n", t.split_whitespace().collect::<Vec<_>>().join(" ")));
                }
                _ => return,
            }
            send(&self.listeners, &json!({ "event": "part", "text": t }));
        } else if let Some(t) = v["text"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
            let t: String = t.chars().take(TEXT).collect();
            match self.decide(&c, &t, ago("from"), ago("to")) {
                Do::Give => {
                    self.hush();
                    let asked = {
                        let mut s = lock(&self.state);
                        s.talk = Some(now + c.stay());
                        s.asking
                    };
                    let shows = c.shows();
                    if shows && !asked {
                        self.card(&c, &t);
                    }
                    send(&self.minds, &json!({ "text": t, "caption": shows }));
                    send(&self.listeners, &json!({ "event": "heard", "text": t }));
                    self.told();
                }
                Do::Stop => self.stop(),
                // なぜ渡さなかったかだけ。文は出さない
                Do::Pass(why) => send(&self.listeners, &json!({ "event": "passed", "why": why })),
            }
        }
    }

    fn busy(&self, on: bool) {
        {
            let mut s = lock(&self.state);
            s.busy = on;
            if !on {
                s.talk = Some(Instant::now() + Config::load().stay());
            }
        }
        if on {
            self.clear();
        }
        self.told();
    }

    /// aivoice のできごと 1 つ
    fn voice(&self, v: &Value) {
        let now = Instant::now();
        {
            let mut s = lock(&self.state);
            match v["event"].as_str() {
                Some("start") if v["silent"] != true => {
                    let text = v["text"].as_str().unwrap_or("").into();
                    s.said.push_back(Said { id: v["id"].as_u64().unwrap_or(0), text, from: now + Duration::from_millis(v["in_ms"].as_u64().unwrap_or(0)), to: None });
                    s.shown = false;
                }
                Some("end") => {
                    let id = v["id"].as_u64().unwrap_or(0);
                    s.said.iter_mut().filter(|x| x.id == id).for_each(|x| x.to = Some(now));
                    if s.talk.is_some() {
                        s.talk = Some(now + Config::load().stay());
                    }
                    while s.said.front().is_some_and(|x| x.to.is_some_and(|t| now.duration_since(t) > Duration::from_secs(60))) {
                        s.said.pop_front();
                    }
                }
                _ => return,
            }
        }
        self.told();
    }

    /// 話の時間が切れたのと、知らせとカードを消すときを見る
    fn watch(&self) -> ! {
        let mut talking = false;
        loop {
            std::thread::sleep(Duration::from_millis(300));
            if lock(&self.state).notice.take_if(|t| *t <= Instant::now()).is_some() {
                self.clear();
            }
            let (now, calm) = {
                let mut s = lock(&self.state);
                if s.card.is_some() && (s.busy || s.speaking()) {
                    s.card = Some(Instant::now());
                }
                (s.talking(), s.card.is_some_and(|t| t.elapsed() > CALM))
            };
            if calm {
                self.uncard();
            }
            if talking != now {
                talking = now;
                self.told();
            }
        }
    }

    /// on のあいだ、aivoice のできごとを聞く
    fn ears_on_voice(&self) -> ! {
        loop {
            if !lock(&self.state).on {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            let mut c = Command::new("aivoice");
            c.arg("listen").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
            unsafe { c.pre_exec(|| (libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == 0).then_some(()).ok_or_else(std::io::Error::last_os_error)) };
            if let Ok(mut p) = c.spawn() {
                self.voice.store(p.id() as i32, Ordering::SeqCst);
                if !lock(&self.state).on {
                    self.deaf();
                }
                for l in BufReader::new(p.stdout.take().unwrap()).lines().map_while(Result::ok) {
                    self.voice(&serde_json::from_str(&l).unwrap_or_default());
                }
                self.voice.store(0, Ordering::SeqCst);
                let _ = p.kill();
                let _ = p.wait();
                let now = Instant::now();
                lock(&self.state).said.iter_mut().filter(|s| s.to.is_none()).for_each(|s| s.to = Some(now));
            }
            if lock(&self.state).on {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

/// aiwm の口 (desktop/src/lib/hand.rs) に頼む。画面がなければ、何もしない
fn screen(line: &str) {
    let talk = || {
        let mut c = UnixStream::connect(run_dir().join("aiwm"))?;
        c.set_read_timeout(Some(Duration::from_secs(1)))?;
        c.write_all(line.as_bytes())?;
        c.shutdown(std::net::Shutdown::Write)?;
        std::io::copy(&mut c, &mut std::io::sink())
    };
    let _ = talk();
}

/// ainotify に頼む。順に、うしろで (なければ、何もしない)
fn notify(args: Vec<&str>) {
    static TO: OnceLock<mpsc::Sender<Vec<String>>> = OnceLock::new();
    let to = TO.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Vec<String>>();
        std::thread::spawn(move || {
            for a in rx {
                let _ = Command::new("ainotify").args(a).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
            }
        });
        tx
    });
    let _ = to.send(args.into_iter().map(String::from).collect());
}

// ---- 入口 ----

/// 送るものを、閉じられるまで書く
fn pour(rx: Receiver<String>, mut to: UnixStream) {
    for l in rx {
        if to.write_all(l.as_bytes()).is_err() {
            break;
        }
    }
    let _ = to.shutdown(std::net::Shutdown::Both);
}

fn guest(hub: &Arc<Hub>, c: UnixStream) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let outside = peer::outside(&c);
    let mut to = c.try_clone().map_err(io)?;
    let mut from = BufReader::new(c);
    let mut l = String::new();
    (&mut from).take(1 << 16).read_line(&mut l).map_err(io)?;
    let v: Value = serde_json::from_str(&l).map_err(|e| format!("not a line of JSON: {}", e))?;
    let is = |k: &str| v.get(k).is_some();
    if !outside && !is("status") {
        return Err("refused: a program in a sandbox (aibox) can only see the state".into());
    }
    let kind = [("listen", &hub.listeners), ("source", &hub.ears), ("mind", &hub.minds)].into_iter().find(|k| is(k.0));
    let Some((kind, _)) = kind else {
        if is("on") || is("toggle") {
            hub.switch(v["on"].as_bool());
        }
        if let Some(m) = v["mode"].as_str() {
            hub.choose(m)?;
        }
        return to.write_all(format!("{}\n", hub.status()).as_bytes()).map_err(io);
    };
    stay(hub, kind, from, false)
}

/// つないだままの人 (kind は listen、source、mind)。いなくなるまで。again なら、入れかわる前からいた人で、向こうは何も知らない
fn stay(hub: &Hub, kind: &str, mut from: BufReader<UnixStream>, again: bool) -> Result<(), String> {
    let ends = match kind {
        "listen" => &hub.listeners,
        "source" => &hub.ears,
        _ => &hub.minds,
    };
    let to = from.get_ref().try_clone().map_err(|e| e.to_string())?;
    let (tx, rx) = sync_channel(BEHIND);
    let me = hub.next.fetch_add(1, Ordering::SeqCst);
    if kind == "source" && !again {
        let _ = tx.try_send(format!("{}\n", hub.to_ear()));
        lock(&hub.state).error.clear();
    }
    lock(ends).push((me, tx));
    let _guest = hub.stay.add(from.get_ref(), json!({ kind: true }));
    std::thread::spawn(move || pour(rx, to));
    if !again {
        hub.told();
    }
    let mut l = String::new();
    while (&mut from).take(1 << 16).read_line(&mut l).is_ok_and(|n| n > 0) {
        lock(&hub.state).came = Some(Instant::now());
        let v: Value = serde_json::from_str(&l).unwrap_or_default();
        match kind {
            "source" => hub.heard(&v),
            "mind" => {
                v["ask"].as_str().into_iter().for_each(|a| hub.asks(&a.chars().take(TEXT).collect::<String>()));
                v["busy"].as_bool().into_iter().for_each(|b| hub.busy(b));
            }
            _ => {}
        }
        l.clear();
    }
    lock(ends).retain(|e| e.0 != me);
    if kind == "mind" && lock(&hub.minds).is_empty() {
        lock(&hub.state).busy = false;
        hub.asks("");
    }
    hub.told();
    Ok(())
}

fn run() -> ! {
    let d = run_dir().join("aiear");
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&d);
    let path = d.join("door");
    let given = renew::given();
    let hub = Arc::new(Hub::default());
    let listen = match given {
        Some(g) => {
            {
                let mut s = lock(&hub.state);
                s.on = g.state["on"] == true;
                s.mode = g.state["mode"].as_str().and_then(mode).map(|m| m.0);
                s.error = g.state["error"].as_str().unwrap_or("").into();
            }
            let n = g.guests.len();
            for (c, v) in g.guests {
                let Some(kind) = ["listen", "source", "mind"].into_iter().find(|k| v.get(k).is_some()) else { continue };
                let hub = hub.clone();
                hub.guests.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    let _ = stay(&hub, kind, BufReader::new(c), true);
                    hub.guests.fetch_sub(1, Ordering::SeqCst);
                });
            }
            // みなそろってから、次の人を入れる
            for _ in 0..200 {
                if hub.stay.len() >= n {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            hub.told();
            g.door
        }
        None => {
            if UnixStream::connect(&path).is_ok() {
                die("already running");
            }
            let _ = std::fs::remove_file(&path);
            let l = UnixListener::bind(&path).unwrap_or_else(|e| die(format!("{}: {}", path.display(), e)));
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            l
        }
    };
    let door = listen.try_clone().unwrap_or_else(|e| die(e));
    let h = hub.clone();
    std::thread::spawn(move || h.watch());
    let h = hub.clone();
    std::thread::spawn(move || h.ears_on_voice());
    let h = hub.clone();
    std::thread::spawn(move || {
        let mut since = Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(10));
            if let Some(new) = renew::newer() && h.calm() {
                // 出したばかりのものが、届ききってから
                std::thread::sleep(Duration::from_secs(1));
                let _gate = h.stay.gate();
                if h.calm() {
                    h.renew(&new, &door);
                }
            }
            if h.guests.load(Ordering::SeqCst) > 0 || lock(&h.state).on {
                since = Instant::now();
            } else if since.elapsed() > IDLE {
                let _ = std::fs::remove_file(&path);
                exit(0);
            }
        }
    });
    loop {
        let c = hub.stay.next(&listen, &hub.guests);
        let hub = hub.clone();
        std::thread::spawn(move || {
            let back = c.try_clone();
            if let Err(e) = guest(&hub, c) && let Ok(mut b) = back {
                let _ = b.write_all(format!("{}\n", json!({ "error": e })).as_bytes());
                let _ = b.shutdown(std::net::Shutdown::Both);
            }
            hub.guests.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

// ---- 頼む側 ----

/// aiear run につなぐ。いなければ起こす
fn connect() -> UnixStream {
    let path = run_dir().join("aiear/door");
    if let Ok(c) = UnixStream::connect(&path) {
        return c;
    }
    let mut c = Command::new(place::me().unwrap_or_else(|e| die(e)));
    c.arg("run").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).current_dir("/");
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    };
    c.spawn().unwrap_or_else(|e| die(e));
    for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(10));
        if let Ok(c) = UnixStream::connect(&path) {
            return c;
        }
    }
    die(format!("{}: nobody answers", path.display()))
}

/// 1 行頼んで、来た行を each に (false でやめる)
fn ask(c: &UnixStream, v: Value, mut each: impl FnMut(&str) -> bool) {
    let mut to = c;
    to.write_all(format!("{}\n", v).as_bytes()).unwrap_or_else(|e| die(e));
    for l in BufReader::new(c).lines().map_while(Result::ok) {
        if let Some(e) = serde_json::from_str::<Value>(&l).ok().filter(|v| v.get("event").is_none() && v.get("on").is_none()).and_then(|v| v["error"].as_str().map(String::from)) {
            die(e);
        }
        if !each(&l) {
            break;
        }
    }
}

fn show(l: &str) -> bool {
    let mut o = std::io::stdout().lock();
    writeln!(o, "{}", l).and_then(|_| o.flush()).is_ok()
}

/// 標準入力も、つないだ先に流す (耳と頭)。標準入力が終わったら、終わる
fn both(kind: &str) {
    let c = connect();
    let mut to = c.try_clone().unwrap_or_else(|e| die(e));
    let first = json!({ kind: true });
    to.write_all(format!("{}\n", first).as_bytes()).unwrap_or_else(|e| die(e));
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin(), &mut to);
        // 書くほうだけ閉じる: 断られたわけは、まだ読む。あとは向こうが閉じる
        let _ = to.shutdown(std::net::Shutdown::Write);
    });
    for l in BufReader::new(&c).lines().map_while(Result::ok) {
        if let Some(e) = serde_json::from_str::<Value>(&l).ok().and_then(|v| v["error"].as_str().map(String::from)) {
            die(e);
        }
        if !show(&l) {
            break;
        }
    }
}

/// バーのアイコン: 切ってある、だれもつないでいない、呼ばれるのを待っている、話している、考えている。まかせるのでないなら、そのモードも
fn icon(v: &Value) -> String {
    let is = |k: &str| v[k] == true;
    let (color, mic) = match () {
        _ if !is("on") => ("#7a7f8c ", MIC_OFF),
        _ if !is("ear") || !is("mind") || v["error"].is_string() => ("#ff8787 ", MIC),
        _ if is("busy") => ("#f6e717 ", MIC),
        _ if is("talking") => ("#5fd7ff ", MIC),
        _ => ("", MIC),
    };
    let less = v["mode"].as_str().filter(|m| *m != MODES[0].0).and_then(mode);
    format!("{}{}{}", color, mic, less.map_or(String::new(), |m| format!(" {}", m.1)))
}

/// 右のボタンで押すと出る窓: スイッチと、mode。えらんだら、しまう
fn menu() -> Result<(), String> {
    use panel::{Event, Panel, Rect, keys};
    const W: i32 = 230;
    const ROW: i32 = 34;
    const TOP: i32 = 8;
    let now = |v: Value| {
        let mut s = Value::Null;
        ask(&connect(), v, |l| {
            s = serde_json::from_str(l).unwrap_or_default();
            false
        });
        s
    };
    let (s, ja) = (now(json!({ "status": true })), panel::japanese());
    let on = s["on"] == true;
    let switch = match (on, ja) {
        (true, true) => "聞くのをやめる",
        (true, false) => "Stop listening",
        (false, true) => "聞く",
        (false, false) => "Listen",
    };
    let at = |i: usize| Rect { x: 8, y: TOP + ROW * i as i32 + if i > 0 { 13 } else { 0 }, w: W - 16, h: ROW };
    let rows = MODES.len() + 1;
    let h = at(rows - 1).y + ROW + TOP;
    let mut p = Panel::open("aiear", "aiear", W, h)?;
    let mut over = None;
    loop {
        p.clear();
        p.image.fill(Rect { x: 16, y: TOP + ROW + 6, w: W - 32, h: 1 }, panel::LINE);
        for i in 0..rows {
            let (r, here) = (at(i), i > 0 && s["mode"] == MODES[i - 1].0);
            if over == Some(i) {
                p.image.round(r, 8, panel::FILL, 255);
            }
            p.icon(if i == 0 { if on { MIC_OFF } else { MIC } } else if here { CHECK } else { "" }, r.x + 18, r.y + r.h / 2, 16.0, panel::ACCENT);
            p.draw_in(if i == 0 { switch } else { mode(MODES[i - 1].0).unwrap().1 }, r.x + 36, r.y + r.h / 2 + 5, r.w - 44, panel::FONT_SIZE, panel::FG);
        }
        p.show();
        let (events, _) = p.wait(&[], -1);
        if p.closed {
            return Ok(());
        }
        let row = |x, y| (0..rows).find(|i| at(*i).has(x, y));
        for e in events {
            let chosen = match e {
                Event::Down(x, y) => row(x, y),
                Event::Key(keys::KEY_ENTER, _) => over,
                Event::Key(keys::KEY_ESC, _) => return Ok(()),
                Event::Key(keys::KEY_DOWN, _) => {
                    over = Some(over.map_or(0, |i| (i + 1) % rows));
                    None
                }
                Event::Key(keys::KEY_UP, _) => {
                    over = Some(over.map_or(rows - 1, |i| (i + rows - 1) % rows));
                    None
                }
                Event::Move(x, y) => {
                    over = row(x, y);
                    None
                }
                Event::Leave => {
                    over = None;
                    None
                }
                _ => None,
            };
            if let Some(i) = chosen {
                now(if i == 0 { json!({ "on": !on }) } else { json!({ "mode": MODES[i - 1].0 }) });
                return Ok(());
            }
        }
    }
}

fn bar() {
    // aiwm が終わったら (標準出力の読み手がいなくなったら) 終わる
    reader::exit_when_gone();
    let mut last = String::new();
    ask(&connect(), json!({ "listen": true }), |l| {
        let v: Value = serde_json::from_str(l).unwrap_or_default();
        let i = icon(&v);
        v["event"] != "state" || i == last || {
            last = i;
            show(&last)
        }
    });
}

fn main() {
    let op = std::env::args().nth(1).unwrap_or_default();
    match op.as_str() {
        "run" => run(),
        "" => ask(&connect(), json!({ "status": true }), show),
        "on" | "off" => ask(&connect(), json!({ "on": op == "on" }), show),
        "toggle" => ask(&connect(), json!({ "toggle": true }), show),
        "panel" if std::env::var("AIWM_BUTTON").is_ok_and(|b| b == "right") => menu().unwrap_or_else(|e| die(e)),
        "panel" => ask(&connect(), json!({ "toggle": true }), |_| true),
        "mode" => match std::env::args().nth(2) {
            Some(m) => ask(&connect(), json!({ "mode": m }), show),
            None => ask(&connect(), json!({ "status": true }), |l| {
                let now = serde_json::from_str::<Value>(l).unwrap_or_default();
                MODES.iter().all(|m| show(&format!("{} {}  {}", if now["mode"] == m.0 { "*" } else { " " }, m.0, mode(m.0).unwrap().1)))
            }),
        },
        "listen" => {
            reader::exit_when_gone();
            ask(&connect(), json!({ "listen": true }), show)
        }
        "source" | "mind" => both(&op),
        "bar" => bar(),
        "config" => {
            let (c, bad) = Config::read();
            c.0.iter().for_each(|(k, v)| _ = show(format!("{} {}", k, v).trim_end()));
            if !bad.is_empty() {
                die(bad.join(", "));
            }
        }
        _ => die("usage: aiear [on | off | toggle | mode [NAME] | listen | source | mind | config]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(mine: &str) -> Config {
        Config::of([mine.to_string()].into_iter()).0
    }

    #[test]
    fn settings() {
        let (c, bad) = Config::of(["stay 5\nnod\n".into(), "# a\nstop やめて  おわり\nstay long\nnam x\nshow off\n".into()].into_iter());
        assert_eq!(bad, ["not a number: stay long", "unknown setting: nam"]);
        assert_eq!((c.stay().as_secs(), c.on("show"), c.on("call"), c.words("name").next()), (5, false, true, Some("アイ")));
        assert!(stops("やめてね", &c) && !stops("とめて", &c) && !nods("うんうん", &c));
        let c = with("name ドライ\nhey おーい\ntitle くん");
        assert_eq!((called("おーい、ドライくん、起きて", &c), called("アイ、起きて", &c)), (Some("起きて"), None));
    }

    #[test]
    fn the_name() {
        let n = with("");
        for (t, rest) in [("アイ、端末を開いて", "端末を開いて"), ("アイ端末を開いて。", "端末を開いて。"), ("はい、端末を開いて。", "端末を開いて。"), ("愛", ""), ("ねはい、画面", "画面"), ("ねえ、AI。窓", "窓"), ("ai, open", "open"), ("愛星のお話をして。", "星のお話をして。"), ("愛ちゃん、こんにちは。", "こんにちは。"), ("例は、窓を開いて", "窓を開いて")] {
            assert_eq!(called(t, &n), Some(rest), "{}", t);
        }
        for t in ["アイスが食べたい", "アイーン", "愛する人", "はいはい", "あいさつ", "AIR", "ねえ", "今日はアイの日", ""] {
            assert_eq!(called(t, &n), None, "{}", t);
        }
    }

    #[test]
    fn words() {
        let n = with("");
        for t in ["止めて。", "アイ、とめて", "ストップ、ストップ", "待ってね"] {
            assert!(stops(t, &n), "{}", t);
        }
        for t in ["音楽を止めて", "待っていたよ", "うん"] {
            assert!(!stops(t, &n), "{}", t);
        }
        assert!(nods("うん、うん。", &n) && nods("はい、なるほど", &n) && !nods("うん、窓を閉じて", &n));
        let said = "いまから端末を開いて、ファイルの一覧を見てみるね。";
        assert!(echo("今から端末を開いてファイルの一覧を見て", said));
        assert!(!echo("それより窓を閉じて", said));
    }

    #[test]
    fn what_to_do() {
        let (h, c, now) = (Hub::default(), with(""), Instant::now());
        let d = |t: &str| h.decide(&c, t, now, now);
        assert_eq!(d("アイ、やあ"), Do::Pass("off"));
        lock(&h.state).on = true;
        assert_eq!((d("アイ、やあ"), d("やあ"), d("とめて")), (Do::Give, Do::Pass("not called"), Do::Pass("not called")));
        lock(&h.state).talk = Some(now + Duration::from_secs(9));
        assert_eq!((d("やあ"), d("とめて")), (Do::Give, Do::Give));
        h.voice(&json!({ "event": "start", "id": 1, "text": "きょうは、いい天気だね", "in_ms": 0 }));
        let later = Instant::now() + Duration::from_millis(1);
        let d = |t: &str| h.decide(&c, t, later, later);
        assert_eq!((d("今日はいい天気だね"), d("うんうん"), d("とめて"), d("窓を閉じて")), (Do::Pass("echo"), Do::Pass("nod"), Do::Stop, Do::Give));
        h.voice(&json!({ "event": "end", "id": 1 }));
        // 部屋にのこる声
        assert_eq!(h.decide(&c, "いい天気だね", later, later), Do::Pass("echo"));
        let after = Instant::now() + c.tail() * 2;
        assert_eq!(h.decide(&c, "いい天気だね", after, after), Do::Give);
    }

    /// してよいかを聞いているあいだは、かぶった「はい」も答え
    #[test]
    fn asking() {
        let (h, c) = (Hub::default(), with(""));
        lock(&h.state).on = true;
        h.voice(&json!({ "event": "start", "id": 1, "text": "ログを消すね。していい？", "in_ms": 0 }));
        let later = Instant::now() + Duration::from_millis(1);
        let d = |t: &str| h.decide(&c, t, later, later);
        assert_eq!(d("はい。"), Do::Pass("nod"));
        lock(&h.state).asking = true;
        assert_eq!((d("はい。"), d("していい"), d("とめて")), (Do::Give, Do::Pass("echo"), Do::Stop));
    }

    #[test]
    fn modes() {
        let h = Hub::default();
        assert!(h.status()["mode"] == "free" && h.choose("root").is_err() && h.status()["mode"] == "free");
        lock(&h.state).mode = Some("ask");
        assert_eq!(h.status()["mode"], "ask");
        assert!(icon(&json!({ "on": true, "ear": true, "mind": true, "mode": "ask" })).starts_with(&format!("{} ", MIC)));
    }

    #[test]
    fn icons() {
        let on = json!({ "on": true, "ear": true, "mind": true });
        let with = |k: &str| {
            let mut v = on.clone();
            v[k] = json!(true);
            icon(&v)
        };
        assert_eq!((icon(&json!({ "on": false })), icon(&json!({ "on": true })), icon(&on)), (format!("#7a7f8c {}", MIC_OFF), format!("#ff8787 {}", MIC), MIC.to_string()));
        assert!(with("busy").starts_with("#f6e717") && with("talking").starts_with("#5fd7ff"));
    }
}
