// aiear: 話しかけられるところ。いつも聞いているか、聞いていないかの、スイッチは 1 つ。聞くもの (耳) と、答えるもの (頭) は、外からつなぐ
//   aiear                 いまのようす
//   aiear on|off|toggle   聞きはじめる、やめる
//   aiear listen          できごとを 1 行に 1 つの JSON で (state part heard passed stop error)
//   aiear source          耳になる: 標準出力に {"on": true} か {"on": false} が出るので、そのあいだだけ聞いて、文字にしたものを標準入力に
//       {"part": 聞いているとちゅうの文}、{"text": 文, "from": はじまり, "to": おわり} (いまの何 ms 前か)、{"error": わけ}
//   aiear mind            頭になる: 標準出力に {"text": 話しかけられた文} と {"stop": true} (やめて) が出る。考えているあいだは、標準入力に
//       {"busy": true}、終わったら {"busy": false}。声は aivoice に頼む
//   aiear bar / panel     aiwm が動かす (バーの item。アイコンを押すたびに、on と off が入れかわる)
// 音は、ここには来ない。来るのは文字だけで、どこにも残さない。自分に言われたのでない文は、頭にも渡さない
//   - 名前 (アイ) を呼ばれたら、話がはじまる。あとは stay 秒だまるまで、呼ばなくてよい。call off なら、聞こえた文はみな渡す
//   - aivoice が話しているあいだに聞こえた文は、自分の声なら捨てる (言っている文とくらべる)。うなずきも。「とめて」なら、声も頭もとめる。
//     ほかの話なら、声をとめて、そちらを聞く
// 設定は ~/.config/ai.syui.os/ear/config (1 行に「名前 値」): name (呼ばれかた。空白で区切る)、call (on off)、stay (秒)、show (on なら、
//   話しているあいだ、聞こえた文を画面の下に出す。on と off に切りかわったことも)
// しくみ: aiear run が $XDG_RUNTIME_DIR/aiear/door で待つ。だれかが使うときに起き、off でだれもいなければ、10 分で終わる。起きたときは off。
//   砂場 (aibox) の中のものには、ようすだけ
#[path = "../lib/peer.rs"]
mod peer;
#[path = "../../../user/src/lib/place.rs"]
mod place;

use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio, exit};
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// 読まずにためてよい行の数。こえた相手は切る
const BEHIND: usize = 256;
const IDLE: Duration = Duration::from_secs(600);
/// 声が鳴り終わってからも、部屋にのこる長さ
const TAIL: Duration = Duration::from_millis(400);
const TEXT: usize = 2000;
/// 呼ばれかた: アイと、そう呼んだときに、認識がまちがえて書くもの (ねえアイ は 例は)
const NAME: [&str; 6] = ["アイ", "あい", "愛", "AI", "はい", "例は"];
/// 声と頭をとめることば (それだけを言ったとき)
const STOP: [&str; 11] = ["とめて", "止めて", "とまって", "止まって", "まって", "待って", "ストップ", "だまって", "黙って", "静かにして", "もういいよ"];
/// うなずき
const NOD: [&str; 14] = ["うん", "ううん", "はい", "そう", "そうそう", "へえ", "へー", "ほう", "なるほど", "そっか", "そうか", "そうなんだ", "えっと", "あの"];

const MIC: &str = "\u{f036c}";
const MIC_OFF: &str = "\u{f036d}";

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

struct Config {
    name: Vec<String>,
    call: bool,
    stay: Duration,
    show: bool,
}

impl Config {
    fn load() -> Config {
        let mut c = Config { name: NAME.map(String::from).into(), call: true, stay: Duration::from_secs(30), show: true };
        for l in std::fs::read_to_string(place::config("ear").join("config")).unwrap_or_default().lines() {
            let Some((k, v)) = l.trim().split_once(char::is_whitespace) else { continue };
            let v = v.trim();
            match k {
                "name" => c.name = v.split_whitespace().map(String::from).collect(),
                "call" => c.call = v != "off",
                "stay" => c.stay = v.parse().map_or(c.stay, Duration::from_secs),
                "show" => c.show = v != "off",
                _ => eprintln!("aiear: unknown setting {}", k),
            }
        }
        c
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
fn called<'a>(text: &'a str, names: &[String]) -> Option<&'a str> {
    let head = |s: &'a str| s.trim_start_matches(|c: char| !c.is_alphanumeric());
    let t = head(text);
    // ねえアイ (「え」や「、」が落ちることもある)
    for t in [Some(t), t.strip_prefix("ねえ"), t.strip_prefix("ねぇ"), t.strip_prefix("ね")].into_iter().flatten().map(head) {
        for n in names {
            let Some(rest) = t.get(..n.len()).filter(|h| h.to_lowercase() == n.to_lowercase()).map(|_| &t[n.len()..]) else { continue };
            let rest = ["ちゃん", "さん"].iter().find_map(|w| rest.strip_prefix(w)).unwrap_or(rest);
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
fn stops(text: &str, names: &[String]) -> bool {
    let t = letters(called(text, names).unwrap_or(text));
    STOP.iter().any(|w| t.strip_prefix(w).is_some_and(|r| ["", "ね", "よ", "ください"].contains(&r) || STOP.contains(&r)))
}

fn nods(text: &str) -> bool {
    let mut t = letters(text);
    while let Some(w) = NOD.iter().filter(|w| t.starts_with(**w)).max_by_key(|w| w.len()) {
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
    /// とめてと言われた時刻: その文のつづきは、もう聞かない
    hushed: Option<Instant>,
}

impl State {
    fn talking(&self) -> bool {
        self.busy || self.speaking() || self.talk.is_some_and(|t| Instant::now() < t)
    }

    fn speaking(&self) -> bool {
        self.said.iter().any(|s| s.to.is_none())
    }

    /// from から to までのあいだに、話していたこと
    fn over(&self, from: Instant, to: Instant) -> Option<String> {
        let t: Vec<&str> = self.said.iter().filter(|s| s.from < to && s.to.is_none_or(|e| e + TAIL > from)).map(|s| s.text.as_str()).collect();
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
}

fn send(to: &Ends, v: &Value) {
    let l = v.to_string() + "\n";
    lock(to).retain(|s| s.1.try_send(l.clone()).is_ok());
}

impl Hub {
    fn status(&self) -> Value {
        let (ear, mind) = (!lock(&self.ears).is_empty(), !lock(&self.minds).is_empty());
        let s = lock(&self.state);
        let mut v = json!({ "on": s.on, "ear": ear, "mind": mind, "talking": s.talking(), "busy": s.busy, "speaking": s.speaking() });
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

    fn switch(&self, on: Option<bool>) -> bool {
        let on = {
            let mut s = lock(&self.state);
            s.on = on.unwrap_or(!s.on);
            (s.talk, s.error) = (None, String::new());
            s.on
        };
        send(&self.ears, &json!({ "on": on }));
        if !on {
            self.deaf();
        }
        self.clear();
        self.told();
        self.notice(on);
        on
    }

    /// 切りかわったことを、画面の下に少しだけ (ゲームの中では、バーが見えない)
    fn notice(&self, on: bool) {
        if !Config::load().show {
            return;
        }
        let (deaf, mindless) = (lock(&self.ears).is_empty(), lock(&self.minds).is_empty());
        let s = match () {
            _ if !on => "聞くのをやめたよ",
            _ if !deaf && !mindless => "聞いているよ",
            _ if deaf => "on にしたけれど、耳がつながっていないよ",
            _ => "on にしたけれど、答えるものがつながっていないよ",
        };
        {
            let mut st = lock(&self.state);
            (st.shown, st.notice) = (true, Some(Instant::now() + Duration::from_millis(1500)));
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

    /// 出した文を消す
    fn clear(&self) {
        if std::mem::take(&mut lock(&self.state).shown) {
            screen("say\n");
        }
    }

    fn decide(&self, c: &Config, text: &str, from: Instant, to: Instant) -> Do {
        let s = lock(&self.state);
        if !s.on {
            return Do::Pass("off");
        }
        if s.hushed.is_some_and(|t| from < t + TAIL * 2) && stops(text, &c.name) {
            return Do::Pass("stopped");
        }
        let over = s.over(from, to);
        if (over.is_some() || s.busy) && stops(text, &c.name) && over.as_deref().is_none_or(|o| !STOP.iter().any(|w| letters(o).contains(w))) {
            return Do::Stop;
        }
        if let Some(said) = over {
            return if echo(text, &said) { Do::Pass("echo") } else if nods(text) { Do::Pass("nod") } else { Do::Give };
        }
        if !c.call || s.talking() || called(text, &c.name).is_some() { Do::Give } else { Do::Pass("not called") }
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
                Do::Give if c.show && !lock(&self.state).speaking() => {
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
                    lock(&self.state).talk = Some(now + c.stay);
                    send(&self.minds, &json!({ "text": t }));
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
                s.talk = Some(Instant::now() + Config::load().stay);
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
                        s.talk = Some(now + Config::load().stay);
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

    /// 話の時間が切れたのと、知らせを消すときを見る
    fn watch(&self) -> ! {
        let mut talking = false;
        loop {
            std::thread::sleep(Duration::from_millis(300));
            if lock(&self.state).notice.take_if(|t| *t <= Instant::now()).is_some() {
                self.clear();
            }
            let now = { lock(&self.state).talking() };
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
    let Some((kind, ends)) = kind else {
        if is("on") || is("toggle") {
            hub.switch(v["on"].as_bool());
        }
        return to.write_all(format!("{}\n", hub.status()).as_bytes()).map_err(io);
    };
    let (tx, rx) = sync_channel(BEHIND);
    let me = hub.next.fetch_add(1, Ordering::SeqCst);
    if kind == "source" {
        let _ = tx.try_send(format!("{}\n", json!({ "on": lock(&hub.state).on })));
        lock(&hub.state).error.clear();
    }
    lock(ends).push((me, tx));
    std::thread::spawn(move || pour(rx, to));
    hub.told();
    let mut l = String::new();
    while (&mut from).take(1 << 16).read_line(&mut l).is_ok_and(|n| n > 0) {
        let v: Value = serde_json::from_str(&l).unwrap_or_default();
        match kind {
            "source" => hub.heard(&v),
            "mind" => v["busy"].as_bool().into_iter().for_each(|b| hub.busy(b)),
            _ => {}
        }
        l.clear();
    }
    lock(ends).retain(|e| e.0 != me);
    if kind == "mind" && lock(&hub.minds).is_empty() {
        lock(&hub.state).busy = false;
    }
    hub.told();
    Ok(())
}

fn run() -> ! {
    let d = run_dir().join("aiear");
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&d);
    let path = d.join("door");
    if UnixStream::connect(&path).is_ok() {
        die("already running");
    }
    let _ = std::fs::remove_file(&path);
    let listen = UnixListener::bind(&path).unwrap_or_else(|e| die(format!("{}: {}", path.display(), e)));
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let hub = Arc::new(Hub::default());
    let h = hub.clone();
    std::thread::spawn(move || h.watch());
    let h = hub.clone();
    std::thread::spawn(move || h.ears_on_voice());
    let h = hub.clone();
    std::thread::spawn(move || {
        let mut since = Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(10));
            if h.guests.load(Ordering::SeqCst) > 0 || lock(&h.state).on {
                since = Instant::now();
            } else if since.elapsed() > IDLE {
                let _ = std::fs::remove_file(&path);
                exit(0);
            }
        }
    });
    for c in listen.incoming().flatten() {
        let hub = hub.clone();
        hub.guests.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            let back = c.try_clone();
            if let Err(e) = guest(&hub, c) && let Ok(mut b) = back {
                let _ = b.write_all(format!("{}\n", json!({ "error": e })).as_bytes());
                let _ = b.shutdown(std::net::Shutdown::Both);
            }
            hub.guests.fetch_sub(1, Ordering::SeqCst);
        });
    }
    exit(0)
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

/// バーのアイコン: 切ってある、だれもつないでいない、呼ばれるのを待っている、話している、考えている
fn icon(v: &Value) -> String {
    let is = |k: &str| v[k] == true;
    let (color, mic) = match () {
        _ if !is("on") => ("#7a7f8c ", MIC_OFF),
        _ if !is("ear") || !is("mind") || v["error"].is_string() => ("#ff8787 ", MIC),
        _ if is("busy") => ("#f6e717 ", MIC),
        _ if is("talking") => ("#5fd7ff ", MIC),
        _ => ("", MIC),
    };
    format!("{}{}", color, mic)
}

fn bar() {
    // aiwm が終わったら (標準出力の読み手がいなくなったら) 終わる
    std::thread::spawn(|| {
        let mut p = libc::pollfd { fd: 1, events: 0, revents: 0 };
        unsafe { libc::poll(&mut p, 1, -1) };
        exit(0);
    });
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
        "panel" => ask(&connect(), json!({ "toggle": true }), |_| true),
        "listen" => ask(&connect(), json!({ "listen": true }), show),
        "source" | "mind" => both(&op),
        "bar" => bar(),
        _ => die("usage: aiear [on | off | toggle | listen | source | mind]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        NAME.map(String::from).into()
    }

    #[test]
    fn the_name() {
        let n = names();
        for (t, rest) in [("アイ、端末を開いて", "端末を開いて"), ("アイ端末を開いて。", "端末を開いて。"), ("はい、端末を開いて。", "端末を開いて。"), ("愛", ""), ("ねはい、画面", "画面"), ("ねえ、AI。窓", "窓"), ("ai, open", "open"), ("愛星のお話をして。", "星のお話をして。"), ("愛ちゃん、こんにちは。", "こんにちは。"), ("例は、窓を開いて", "窓を開いて")] {
            assert_eq!(called(t, &n), Some(rest), "{}", t);
        }
        for t in ["アイスが食べたい", "アイーン", "愛する人", "はいはい", "あいさつ", "AIR", "ねえ", "今日はアイの日", ""] {
            assert_eq!(called(t, &n), None, "{}", t);
        }
    }

    #[test]
    fn words() {
        let n = names();
        for t in ["止めて。", "アイ、とめて", "ストップ、ストップ", "待ってね"] {
            assert!(stops(t, &n), "{}", t);
        }
        for t in ["音楽を止めて", "待っていたよ", "うん"] {
            assert!(!stops(t, &n), "{}", t);
        }
        assert!(nods("うん、うん。") && nods("はい、なるほど") && !nods("うん、窓を閉じて"));
        let said = "いまから端末を開いて、ファイルの一覧を見てみるね。";
        assert!(echo("今から端末を開いてファイルの一覧を見て", said));
        assert!(!echo("それより窓を閉じて", said));
    }

    #[test]
    fn what_to_do() {
        let (h, c, now) = (Hub::default(), Config::load(), Instant::now());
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
        let after = Instant::now() + TAIL * 2;
        assert_eq!(h.decide(&c, "いい天気だね", after, after), Do::Give);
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
