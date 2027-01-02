// aivoice: 声を出すところ。口は 1 つで、頼まれた順に鳴らす。体や字幕を出すものには、いつ、どの字を言っているかを伝える
//   aivoice                        いまのようす
//   aivoice say [-w] [--by NAME] [--with JSON] TEXT...   文を声にする (-w は、鳴り終わるまで待つ)
//       TEXT がなければ、標準入力の 1 行ずつ: 文か、{"text","by","with"} の JSON (ssh でつなぎっぱなしにして使える)
//   aivoice play [--by NAME] [--with JSON] [--text T]    標準入力の音を鳴らす: 下の「声の形」のどれか
//       --with: できごとの with にそのまま入れて、体を動かすものに伝える (表情や動き: {"face":"joy","act":"wave"})
//   aivoice stop                   鳴っているものも、待っているものも、とめる
//   aivoice volume [0-100]         声の大きさ
//   aivoice caption [on|off]       いつも字幕を出すか: aiwm の画面の下に、声にあわせて、言った字から色がつく。1 つの声だけなら
//                                  --with '{"caption":true}' (false なら出さない)
//   aivoice listen [--ahead MS]    できごとを 1 行に 1 つの JSON で (queued start sound end)。--ahead は、声の鳴る何 ms 前に start が
//                                  ほしいか (合図から絵になるまでに時間のかかるゲームなど。そのぶん、声を待たせる)
//   aivoice source                 声の元になる: 頼まれた文が標準出力に 1 行ずつ出るので、できた声を標準入力に書く。
//                                  鍵を持つ機械から ssh HOST aivoice source とつなげば、鍵をこの機械に置かなくてよい。とめられた文は {"cancel": 番号}
// 声の形: S16LE・48 kHz・1 チャンネルの音をそのまま、同じ形の wav、ElevenLabs の stream/with-timestamps の答え
//   (output_format=pcm_48000。1 行 1 つの JSON で、audio_base64 と、字ごとの時刻 alignment)
// 設定は ~/.config/ai.syui.os/voice/config (1 行に「名前 値」): source (声の元のコマンド。sh -c で動かし、標準入力に文、標準出力に
//   上の声の形)、player (鳴らすコマンド)、volume (0-100)、lead (書いてから聞こえるまでの ms。既定の 30 は本物の HDMI で測ったもの)、
//   caption (on なら、いつも字幕)
// 声の元は、つないでいるもの、設定の source、の順に選ぶ。どちらもなければ音は出さず、できごとだけ出す (字幕は出せる)
// しくみ: aivoice run が $XDG_RUNTIME_DIR/aivoice/door で待つ。だれかが使うときに起き、10 分だれも使わなければ終わる。
//   砂場 (aibox) の中のものに許すのは、say とようすだけ (中からこの口が見えるのは aibox -w $XDG_RUNTIME_DIR/aivoice のとき)。
//   中のものの声には、字幕を出さない (aiwm は、砂場の中のものには画面を使わせない)
#[path = "../lib/peer.rs"]
mod peer;
#[path = "../../../user/src/lib/place.rs"]
mod place;
#[path = "../lib/reader.rs"]
mod reader;
#[path = "../lib/renew.rs"]
mod renew;

use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio, exit};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const RATE: usize = 48000;
/// 口の開きに使う、音の大きさの数 (1 秒に)
const LEVELS: usize = 60;
/// これだけ届いたら鳴らしはじめる
const AHEAD: usize = RATE / 5;
/// 声の元を待つ長さと、1 つの声の長さの上限
const PATIENCE: Duration = Duration::from_secs(30);
const LONGEST: usize = RATE * 300;
const TEXT: usize = 4000;
const QUEUE: usize = 64;
/// 読まずにためてよい行の数。こえた聞き手は切る
const BEHIND: usize = 1024;
const IDLE: Duration = Duration::from_secs(600);
const PLAYER: &str = "exec aplay -q -t raw -f S16_LE -r 48000 -c 1 -B 80000";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn die(e: impl std::fmt::Display) -> ! {
    eprintln!("aivoice: {}", e);
    exit(1)
}

fn dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map_or_else(|| format!("/run/user/{}", unsafe { libc::getuid() }).into(), PathBuf::from).join("aivoice")
}

/// CLOCK_MONOTONIC の ns。できごとの at はこれ (同じ機械のプログラムなら、そのままくらべられる)
fn now_ns() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

// ---- 設定 ----

struct Config {
    source: String,
    player: String,
    volume: u32,
    lead: u64,
    caption: bool,
}

fn config_path() -> PathBuf {
    place::config("voice").join("config")
}

impl Config {
    fn load() -> Config {
        let mut c = Config { source: String::new(), player: PLAYER.into(), volume: 100, lead: 30, caption: false };
        for l in std::fs::read_to_string(config_path()).unwrap_or_default().lines() {
            let l = l.trim();
            let Some((k, v)) = l.split_once(char::is_whitespace).filter(|_| !l.starts_with('#')) else { continue };
            let v = v.trim();
            match k {
                "source" => c.source = v.into(),
                "player" => c.player = v.into(),
                "volume" => c.volume = v.parse().map_or(c.volume, |v: u32| v.min(100)),
                "lead" => c.lead = v.parse().unwrap_or(c.lead),
                "caption" => c.caption = v == "on",
                _ => eprintln!("aivoice: unknown setting {}", k),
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

// ---- 声の形を読む ----

fn base64(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(s.len() / 4 * 3), 0u32, 0);
    for c in s.bytes().filter(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn to_base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    b.chunks(3).flat_map(|c| {
        let v = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        (0..4).map(move |i| if i <= c.len() { T[(v >> (18 - 6 * i) & 63) as usize] as char } else { '=' })
    }).collect()
}

/// 言う字と、はじまり、おわり (ms)
type Char = (String, u32, u32);

/// ElevenLabs の 1 行から、音と、字の時刻
fn piece(v: &Value) -> Result<(Vec<u8>, Vec<Char>), String> {
    let sound = match v["audio_base64"].as_str() {
        Some(a) => base64(a).ok_or("the sound is not base64")?,
        None => vec![],
    };
    let a = &v["alignment"];
    let secs = |k: &str, i: usize| (a[k][i].as_f64().unwrap_or(0.0).max(0.0) * 1000.0).round() as u32;
    let chars = a["characters"].as_array().map_or(vec![], |c| {
        c.iter().enumerate().map(|(i, c)| (c.as_str().unwrap_or("").to_string(), secs("character_start_times_seconds", i), secs("character_end_times_seconds", i))).collect()
    });
    Ok((sound, chars))
}

/// 届いたものを、1 行 1 つの JSON にして渡す (3 つの形の、どれでも)
fn pieces(from: impl Read, mut each: impl FnMut(Value) -> Result<(), String>) -> Result<(), String> {
    let mut r = BufReader::with_capacity(1 << 16, from);
    let head = r.fill_buf().map_err(|e| e.to_string())?;
    // 生の音も、はじめのバイトがたまたま { のことがある: そのあとも字がつづくなら JSON
    if head.first() == Some(&b'{') && head.iter().filter(|c| !c.is_ascii_whitespace()).take(10).all(u8::is_ascii_graphic) {
        let mut l = String::new();
        loop {
            l.clear();
            if r.read_line(&mut l).map_err(|e| e.to_string())? == 0 {
                return Ok(());
            }
            if !l.trim().is_empty() {
                each(serde_json::from_str(&l).map_err(|e| format!("not a line of JSON: {}", e))?)?;
            }
        }
    }
    if head.starts_with(b"RIFF") {
        wav(&mut r)?;
    }
    let (mut b, mut have) = (vec![0u8; 9600], 0);
    loop {
        let n = r.read(&mut b[have..]).map_err(|e| e.to_string())?;
        have += n;
        if have == b.len() || (n == 0 && have > 0) {
            each(json!({ "audio_base64": to_base64(&b[..have & !1]) }))?;
            have = 0;
        }
        if n == 0 {
            return Ok(());
        }
    }
}

/// wav の頭を読んで、音のはじまりまで進める
fn wav(r: &mut impl Read) -> Result<(), String> {
    let mut b = [0u8; 12];
    let bad = |e: std::io::Error| format!("wav: {}", e);
    r.read_exact(&mut b).map_err(bad)?;
    loop {
        let mut h = [0u8; 8];
        r.read_exact(&mut h).map_err(bad)?;
        let n = u32::from_le_bytes(h[4..].try_into().unwrap()) as usize;
        if &h[..4] == b"data" {
            return Ok(());
        }
        let mut c = vec![0u8; (n + n % 2).min(1 << 20)];
        r.read_exact(&mut c).map_err(bad)?;
        if &h[..4] == b"fmt " && (n < 16 || c[..8] != [1, 0, 1, 0, 0x80, 0xbb, 0, 0] || c[14..16] != [16, 0]) {
            return Err("wav: only 16 bit, 48000 Hz, 1 channel".into());
        }
    }
}

// ---- 声 1 つ ----

#[derive(Default)]
struct Sound {
    pcm: Vec<i16>,
    /// 半分だけ届いた標本
    odd: Option<u8>,
    chars: Vec<Char>,
    /// 終わったか (しくじったなら、わけも)
    done: Option<Result<(), String>>,
}

struct Job {
    id: u64,
    by: String,
    text: String,
    with: Value,
    sound: Mutex<Sound>,
    came: Condvar,
    stop: AtomicBool,
    /// 字幕を出すか (なければ、設定のとおり)
    caption: Option<bool>,
    over: AtomicBool,
    /// 頼んだ人に返すもの
    tell: Mutex<Option<SyncSender<String>>>,
}

impl Job {
    fn add(&self, v: &Value) -> Result<(), String> {
        let (b, chars) = piece(v)?;
        let mut s = lock(&self.sound);
        if s.pcm.len() > LONGEST {
            return Err("too long".into());
        }
        let odd = s.odd.take();
        let mut it = odd.into_iter().chain(b);
        while let Some(a) = it.next() {
            match it.next() {
                Some(b) => s.pcm.push(i16::from_le_bytes([a, b])),
                None => s.odd = Some(a),
            }
        }
        s.chars.extend(chars);
        self.came.notify_all();
        Ok(())
    }

    fn done(&self, r: Result<(), String>) {
        lock(&self.sound).done.get_or_insert(r);
        self.came.notify_all();
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// 鳴りはじめて ms で、何字めまで言ったか (空白は数えない)。字の時刻がなければ、全体の長さ (音がなければ silent) から
    fn spoken(&self, ms: u64, silent: Option<u64>) -> usize {
        let s = lock(&self.sound);
        if !s.chars.is_empty() {
            return s.chars.iter().filter(|c| c.1 as u64 <= ms).map(|c| letters(&c.0)).sum();
        }
        let all = silent.or_else(|| s.done.is_some().then(|| (s.pcm.len() * 1000 / RATE) as u64));
        all.map_or(0, |all| (letters(&self.text) as u64 * ms.min(all) / all.max(1)) as usize)
    }
}

// ---- 口 ----

#[derive(Default)]
struct Hub {
    queue: Mutex<VecDeque<Arc<Job>>>,
    asked: Condvar,
    /// いま鳴らしている声と、鳴らすプログラム
    now: Mutex<Option<(Arc<Job>, Option<Child>)>>,
    /// 聞いている人 (番号) と、声の鳴る何 ms 前に知りたいか
    listeners: Mutex<Vec<(u64, u64, SyncSender<String>)>>,
    /// 声の元としてつないでいるもの (あとから来たものを使う) と、頼んであるもの
    sources: Mutex<Vec<(u64, SyncSender<String>)>>,
    asked_of: Mutex<HashMap<u64, (u64, Arc<Job>)>>,
    next: AtomicUsize,
    volume: AtomicU32,
    guests: AtomicUsize,
    stay: renew::Guests,
}

impl Hub {
    fn id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::SeqCst) as u64 + 1
    }

    fn tell(&self, job: &Job, v: Value) {
        let l = v.to_string() + "\n";
        lock(&self.listeners).retain(|s| s.2.try_send(l.clone()).is_ok());
        if let Some(t) = &*lock(&job.tell) {
            let _ = t.try_send(l);
        }
    }

    fn job(&self, text: &str, v: &Value, outside: bool, tell: Option<SyncSender<String>>) -> Result<Arc<Job>, String> {
        let (by, with) = (v["by"].as_str().unwrap_or(""), v["with"].clone());
        if with.to_string().len() > TEXT {
            return Err(format!("with is longer than {} bytes", TEXT));
        }
        if text.chars().count() > TEXT {
            return Err(format!("the text is longer than {} characters", TEXT));
        }
        let caption = if outside { with["caption"].as_bool() } else { Some(false) };
        let job = Arc::new(Job { id: self.id(), by: by.chars().take(64).collect(), text: text.into(), with, sound: Mutex::default(), came: Condvar::new(), stop: AtomicBool::new(false), caption, over: AtomicBool::new(false), tell: Mutex::new(tell) });
        let mut q = lock(&self.queue);
        if q.len() >= QUEUE {
            return Err("too many are waiting".into());
        }
        self.tell(&job, json!({ "event": "queued", "id": job.id, "by": job.by, "text": job.text, "with": job.with }));
        q.push_back(job.clone());
        self.asked.notify_all();
        Ok(job)
    }

    /// 文を声の元に頼む。順番を待つあいだに作りはじめる
    fn make(self: &Arc<Self>, job: &Arc<Job>) {
        let mut sources = lock(&self.sources);
        while let Some((id, s)) = sources.last() {
            lock(&self.asked_of).insert(job.id, (*id, job.clone()));
            if s.try_send(json!({ "id": job.id, "by": job.by, "text": job.text }).to_string() + "\n").is_ok() {
                return;
            }
            lock(&self.asked_of).remove(&job.id);
            sources.pop();
        }
        drop(sources);
        let cmd = Config::load().source;
        if cmd.is_empty() {
            return job.done(Err("no voice source (aivoice source, or source in the config)".into()));
        }
        let job = job.clone();
        std::thread::spawn(move || job.done(run_source(&cmd, &job)));
    }

    fn stop(&self) -> usize {
        let mut n = 0;
        for j in lock(&self.queue).iter() {
            n += 1;
            j.stop.store(true, Ordering::SeqCst);
        }
        if let Some((j, c)) = &mut *lock(&self.now) {
            n += 1;
            j.stop.store(true, Ordering::SeqCst);
            if let Some(c) = c {
                let _ = c.kill();
            }
            // 待つ側は sound を持って見るので、持ってから知らせる (見たあと、待つまえに知らせないように)
            let _s = lock(&j.sound);
            j.came.notify_all();
        }
        // 声の元にも言う: もう作らなくてよい
        let gone: Vec<(u64, u64)> = lock(&self.asked_of).iter().filter(|(_, a)| a.1.stopped()).map(|(id, a)| (a.0, *id)).collect();
        for s in lock(&self.sources).iter() {
            for (_, id) in gone.iter().filter(|g| g.0 == s.0) {
                let _ = s.1.try_send(json!({ "cancel": id }).to_string() + "\n");
            }
        }
        n
    }

    /// 鳴らしているものも、待っているものも、途中の頼みもない (入れかわっても、だれも困らない)
    fn calm(&self) -> bool {
        lock(&self.queue).is_empty() && lock(&self.now).is_none() && lock(&self.asked_of).is_empty() && self.guests.load(Ordering::SeqCst) == self.stay.len()
    }

    fn status(&self) -> Value {
        let now = lock(&self.now).as_ref().map(|(j, _)| json!({ "id": j.id, "by": j.by, "text": j.text }));
        let c = Config::load();
        let source = if !lock(&self.sources).is_empty() { "connected" } else if c.source.is_empty() { "none" } else { "command" };
        json!({ "speaking": now, "waiting": lock(&self.queue).len(), "source": source, "volume": self.volume.load(Ordering::SeqCst), "listeners": lock(&self.listeners).len() })
    }

    /// 鳴らしつづける (スレッド 1 つ)
    fn speak(&self) {
        loop {
            let job = {
                let mut q = lock(&self.queue);
                loop {
                    // 待っている列から出すのと、鳴らしている印をつけるのは、いっしょに (stop が見のがさないように)
                    if let Some(j) = q.pop_front() {
                        *lock(&self.now) = Some((j.clone(), None));
                        break j;
                    }
                    q = self.asked.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            };
            let how = self.one(&job);
            job.over.store(true, Ordering::SeqCst);
            *lock(&self.now) = None;
            lock(&self.asked_of).remove(&job.id);
            let end = match how {
                _ if job.stopped() => json!({ "event": "end", "id": job.id, "how": "stopped" }),
                Ok(true) => json!({ "event": "end", "id": job.id, "how": "done" }),
                Ok(false) => json!({ "event": "end", "id": job.id, "how": "silent", "why": lock(&job.sound).done.clone().and_then(Result::err) }),
                Err(e) => json!({ "event": "end", "id": job.id, "how": "failed", "why": e }),
            };
            self.tell(&job, end);
            lock(&job.tell).take();
        }
    }

    /// 声が、need まで届くか、終わるか、とめられるまで待つ
    fn wait<'a>(&self, job: &'a Job, need: usize) -> MutexGuard<'a, Sound> {
        let until = Instant::now() + PATIENCE;
        let mut s = lock(&job.sound);
        while s.pcm.len() < need && s.done.is_none() && !job.stopped() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                s.done = Some(Err("the voice source did not answer".into()));
                break;
            }
            s = job.came.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        s
    }

    /// 1 つ鳴らす。音がなければ、読む長さだけ待って Ok(false)
    fn one(&self, job: &Arc<Job>) -> Result<bool, String> {
        let c = Config::load();
        self.volume.store(c.volume, Ordering::SeqCst);
        // 音が届くのを待つあいだに、口を開いておく (aplay は、装置を開いてから標準入力を読む)
        let quiet = lock(&job.sound).done.as_ref().is_some_and(Result::is_err);
        let mut to = None;
        if !quiet && !job.stopped() {
            let mut p = Command::new("sh").args(["-c", &c.player]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| format!("the player: {}", e))?;
            to = p.stdin.take();
            if let Some(now) = &mut *lock(&self.now) {
                now.1 = Some(p);
            }
        }
        // 早く知りたい人がいれば、はじめに無音を鳴らして、声を待たせる。そのあいだに音もたまる
        let pad = lock(&self.listeners).iter().map(|l| l.1).max().unwrap_or(0).saturating_sub(c.lead);
        let none = self.wait(job, AHEAD.saturating_sub(pad as usize * RATE / 1000).max(1)).pcm.is_empty();
        if job.stopped() {
            self.close(to, true)?;
            return Ok(false);
        }
        if none {
            self.close(to, true)?;
            let ms = 800 + job.text.chars().count() as u64 * 150;
            self.tell(job, json!({ "event": "start", "id": job.id, "by": job.by, "text": job.text, "with": job.with, "at": now_ns(), "in_ms": 0, "silent": true, "ms": ms }));
            job.captions(c.caption, now_ns(), Some(ms));
            drop(job.came.wait_timeout_while(lock(&job.sound), Duration::from_millis(ms), |_| !job.stopped()));
            return Ok(false);
        }
        let mut to = to.ok_or("the player has no input")?;
        self.tell(job, json!({ "event": "start", "id": job.id, "by": job.by, "text": job.text, "with": job.with, "at": now_ns() + (pad + c.lead) * 1_000_000, "in_ms": pad + c.lead }));
        job.captions(c.caption, now_ns() + (pad + c.lead) * 1_000_000, None);
        let _ = to.write_all(&vec![0; pad as usize * RATE / 1000 * 2]);
        let (mut at, mut chars, mut levels) = (0, 0, 0);
        loop {
            let (b, news) = {
                let s = self.wait(job, at + 1);
                let mut v = json!({ "event": "sound", "id": job.id });
                if s.chars.len() > chars {
                    v["chars"] = json!(s.chars[chars..]);
                    chars = s.chars.len();
                }
                let w = RATE / LEVELS;
                let have = if s.done.is_some() { s.pcm.len().div_ceil(w) } else { s.pcm.len() / w };
                if have > levels {
                    v["from"] = json!(levels);
                    v["levels"] = json!((levels..have).map(|i| level(&s.pcm[i * w..((i + 1) * w).min(s.pcm.len())])).collect::<Vec<f64>>());
                    levels = have;
                }
                let end = s.pcm.len().min(at + RATE / 10);
                (s.pcm[at..end].to_vec(), v)
            };
            if news.as_object().is_some_and(|o| o.len() > 2) {
                self.tell(job, news);
            }
            if b.is_empty() || job.stopped() {
                break;
            }
            at += b.len();
            let v = self.volume.load(Ordering::SeqCst) as i32;
            let bytes: Vec<u8> = b.iter().flat_map(|&x| ((x as i32 * v / 100) as i16).to_le_bytes()).collect();
            if to.write_all(&bytes).is_err() {
                break;
            }
        }
        self.close(Some(to), job.stopped())?;
        Ok(true)
    }

    /// 鳴らすプログラムを終わらせる: 標準入力を閉じて、鳴り終わるのを待つ (cut なら、すぐ)
    fn close(&self, to: Option<std::process::ChildStdin>, cut: bool) -> Result<(), String> {
        drop(to);
        if cut && let Some((_, Some(p))) = &mut *lock(&self.now) {
            let _ = p.kill();
        }
        // stop がとめられるように、待つあいだは印をはなす
        loop {
            match &mut *lock(&self.now) {
                Some((j, Some(p))) => match p.try_wait() {
                    Ok(None) => {}
                    Ok(Some(s)) if s.success() || cut || j.stopped() => return Ok(()),
                    _ => {
                        let mut e = String::new();
                        if let Some(r) = &mut p.stderr {
                            let _ = r.read_to_string(&mut e);
                        }
                        return Err(format!("the player failed: {}", e.trim().lines().last().unwrap_or("no reason given")));
                    }
                },
                _ => return Ok(()),
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

// ---- 字幕 ----

/// 字幕の 1 まいの長さ: これより長くなったら、つぎの文の終わりで、つぎの読点で、かならず、めくる
const PAGE: (usize, usize, usize) = (24, 60, 110);
/// 声の進みを見るあいだと、進まなくても aiwm に言うあいだ (言わないと、字幕は消える)
const LOOK: Duration = Duration::from_millis(30);
const STILL: Duration = Duration::from_millis(500);

fn letters(s: &str) -> usize {
    s.chars().filter(|c| !c.is_whitespace()).count()
}

/// 声の文を、字幕の 1 まいずつに
fn pages(text: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut it = text.chars().peekable();
    // 文の終わりのあと (とじるかっこは、前の文につける)
    let mut end = false;
    while let Some(c) = it.next() {
        let next = it.peek().copied().unwrap_or(' ');
        let page = out.last_mut().unwrap();
        page.push(c);
        end = "。！？!?\n".contains(c) || (c == '.' && next.is_whitespace()) || (end && "」』）)\"".contains(c));
        let n = page.chars().count();
        let turn = n >= PAGE.0 && end || n >= PAGE.1 && ("、，,".contains(c) || c.is_whitespace()) || n >= PAGE.2;
        if turn && !"。、！？!?」』）)\"".contains(next) {
            out.push(String::new());
        }
    }
    out.iter().map(|p| p.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|p| !p.is_empty()).collect()
}

/// はじめから n 字を言ったとき、出しておく 1 まいと、その中で言った字の数。つぎの 1 まいは、その字を言いはじめてから
fn place(pages: &[String], mut n: usize) -> (usize, usize) {
    for (i, p) in pages.iter().enumerate() {
        let has = letters(p);
        if n <= has || i + 1 == pages.len() {
            return (i, n.min(has));
        }
        n -= has;
    }
    (0, 0)
}

/// aiwm の口 (desktop/src/lib/hand.rs) に頼む。画面がなければ false
fn screen(line: &str) -> bool {
    let talk = || {
        let mut c = UnixStream::connect(dir().with_file_name("aiwm"))?;
        c.set_read_timeout(Some(Duration::from_secs(1)))?;
        c.write_all(line.as_bytes())?;
        c.shutdown(std::net::Shutdown::Write)?;
        std::io::copy(&mut c, &mut std::io::sink())
    };
    talk().is_ok()
}

impl Job {
    /// 字幕を出すなら、はじめる (べつのスレッドで。声は待たせない)。at は、聞こえはじめる時刻
    fn captions(self: &Arc<Self>, always: bool, at: u64, silent: Option<u64>) {
        let pages = pages(&self.text);
        if !self.caption.unwrap_or(always) || pages.is_empty() {
            return;
        }
        let job = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_nanos(at.saturating_sub(now_ns())));
            let (mut shown, mut told) = (None, Instant::now());
            loop {
                let over = job.over.load(Ordering::SeqCst);
                // とめられたら、そのまま消えていく
                if job.stopped() {
                    return;
                }
                let n = if over { usize::MAX } else { job.spoken(now_ns().saturating_sub(at) / 1_000_000, silent) };
                let now = place(&pages, n);
                if shown != Some(now) || told.elapsed() > STILL {
                    let page = &pages[now.0];
                    let mut line = format!("said {} {}\n", now.1, page);
                    if shown.is_none_or(|s: (usize, usize)| s.0 != now.0) {
                        line.insert_str(0, &format!("say {}\n", page));
                    }
                    if !screen(&line) {
                        return;
                    }
                    (shown, told) = (Some(now), Instant::now());
                }
                if over {
                    return;
                }
                std::thread::sleep(LOOK);
            }
        });
    }
}

/// 音の大きさ (0 から 1。小数 3 けた)
fn level(x: &[i16]) -> f64 {
    let e = x.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64;
    (e.sqrt() / 32768.0 * 1000.0).round() / 1000.0
}

/// 設定の source を動かす: 標準入力に文、標準出力に声
fn run_source(cmd: &str, job: &Job) -> Result<(), String> {
    let mut p = Command::new("sh").args(["-c", cmd]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("the source: {}", e))?;
    let mut err = p.stderr.take().unwrap();
    let why = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = err.read_to_end(&mut b);
        String::from_utf8_lossy(&b).trim().lines().last().unwrap_or("no reason given").to_string()
    });
    let _ = p.stdin.take().unwrap().write_all(job.text.as_bytes());
    let r = pieces(p.stdout.take().unwrap(), |v| if job.stopped() { Err("stopped".into()) } else { job.add(&v) });
    let _ = if r.is_err() { p.kill() } else { Ok(()) };
    let s = p.wait().map_err(|e| e.to_string())?;
    r?;
    if s.success() { Ok(()) } else { Err(format!("the source failed: {}", why.join().unwrap_or_default())) }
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
    let mut from = BufReader::new(c.try_clone().map_err(io)?);
    let mut l = String::new();
    (&mut from).take(1 << 16).read_line(&mut l).map_err(io)?;
    let v: Value = serde_json::from_str(&l).map_err(|e| format!("not a line of JSON: {}", e))?;
    let is = |k: &str| v.get(k).is_some();
    if !outside && !is("say") && !is("status") {
        return Err("refused: a program in a sandbox (aibox) can only say".into());
    }
    let (tx, rx) = sync_channel(BEHIND);
    if let Some(text) = v["say"].as_str() {
        let job = hub.job(text, &v, outside, Some(tx))?;
        hub.make(&job);
        pour(rx, to);
    } else if is("play") {
        let job = hub.job(v["text"].as_str().unwrap_or(""), &v, outside, Some(tx))?;
        let j = job.clone();
        std::thread::spawn(move || {
            // ここで受けるのは JSON の行だけ (形は、頼む側の aivoice play がそろえる)
            j.done(pieces(from, |v| if j.stopped() { Err("stopped".into()) } else { j.add(&v) }));
        });
        pour(rx, to);
    } else if is("listen") || is("source") {
        return stay(hub, &v, from);
    } else {
        let a = if is("stop") {
            json!({ "stopped": hub.stop() })
        } else if let Some(n) = v["volume"].as_u64() {
            let n = n.min(100) as u32;
            set_config("volume", &n.to_string()).map_err(io)?;
            hub.volume.store(n, Ordering::SeqCst);
            json!({ "volume": n })
        } else if is("status") {
            hub.status()
        } else {
            return Err("say, play, stop, volume, listen, source or status".into());
        };
        to.write_all(format!("{}\n", a).as_bytes()).map_err(io)?;
    }
    Ok(())
}

/// つないだままの人: できごとを聞く人 (listen) と、声の元 (source)。いなくなるまで
fn stay(hub: &Hub, v: &Value, mut from: BufReader<UnixStream>) -> Result<(), String> {
    let to = from.get_ref().try_clone().map_err(|e| e.to_string())?;
    let (tx, rx) = sync_channel(BEHIND);
    let me = hub.id();
    let _guest;
    if v.get("listen").is_some() {
        let ahead = v["ahead"].as_u64().unwrap_or(0).min(1000);
        lock(&hub.listeners).push((me, ahead, tx));
        _guest = hub.stay.add(from.get_ref(), json!({ "listen": true, "ahead": ahead }));
        std::thread::spawn(move || pour(rx, to));
        let _ = std::io::copy(&mut from, &mut std::io::sink());
        lock(&hub.listeners).retain(|l| l.0 != me);
    } else {
        lock(&hub.sources).push((me, tx));
        _guest = hub.stay.add(from.get_ref(), json!({ "source": true }));
        std::thread::spawn(move || pour(rx, to));
        let mut l = String::new();
        while from.read_line(&mut l).is_ok_and(|n| n > 0) {
            if let Ok(v) = serde_json::from_str::<Value>(&l) {
                source_line(hub, me, &v);
            }
            l.clear();
        }
        lock(&hub.sources).retain(|s| s.0 != me);
        lock(&hub.asked_of).retain(|_, (s, j)| {
            if *s == me {
                j.done(Err("the voice source went away".into()));
            }
            *s != me
        });
    }
    Ok(())
}

/// 声の元から来た 1 行: {"id": N, ...声の形の JSON} か {"id": N, "done": true} か {"id": N, "error": "..."}
fn source_line(hub: &Hub, me: u64, v: &Value) {
    let Some(id) = v["id"].as_u64() else { return };
    let Some(job) = lock(&hub.asked_of).get(&id).filter(|a| a.0 == me).map(|a| a.1.clone()) else { return };
    let r = if let Some(e) = v["error"].as_str() {
        Err(e.to_string())
    } else if v["done"].as_bool() == Some(true) {
        Ok(())
    } else {
        match job.add(v) {
            Ok(()) if !job.stopped() => return,
            r => r,
        }
    };
    job.done(r);
    lock(&hub.asked_of).remove(&id);
}

fn run() -> ! {
    let d = dir();
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&d);
    let path = d.join("door");
    let given = renew::given();
    let hub = Arc::new(Hub::default());
    let listen = match given {
        Some(g) => {
            // 声の番号は、前の続きから
            hub.next.store(g.state["next"].as_u64().unwrap_or(0) as usize, Ordering::SeqCst);
            for (n, (c, v)) in g.guests.into_iter().enumerate() {
                let h = hub.clone();
                hub.guests.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    let _ = stay(&h, &v, BufReader::new(c));
                    h.guests.fetch_sub(1, Ordering::SeqCst);
                });
                // 来た順に (声の元は、あとから来たものを使う)。みなそろってから、次の人を入れる
                for _ in 0..200 {
                    if hub.stay.len() > n {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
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
    hub.volume.store(Config::load().volume, Ordering::SeqCst);
    let h = hub.clone();
    std::thread::spawn(move || h.speak());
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
                    renew::become_new(&new, &door, &h.stay, json!({ "next": h.next.load(Ordering::SeqCst) }));
                }
            }
            if h.guests.load(Ordering::SeqCst) > 0 || lock(&h.now).is_some() || !lock(&h.queue).is_empty() {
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

/// aivoice run につなぐ。いなければ起こす
fn connect() -> UnixStream {
    let path = dir().join("door");
    if let Ok(c) = UnixStream::connect(&path) {
        return c;
    }
    let me = place::me().unwrap_or_else(|e| die(e));
    let mut c = Command::new(me);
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
        if let Some(e) = serde_json::from_str::<Value>(&l).ok().and_then(|v| v["error"].as_str().map(String::from)) {
            die(e);
        }
        if !each(&l) {
            break;
        }
    }
}

/// 標準入力を、つないだ先に流す (別のスレッドで)
fn stdin_to(c: &UnixStream, each: impl Fn(std::io::Stdin, &mut UnixStream) -> Result<(), String> + Send + 'static) {
    let mut to = c.try_clone().unwrap_or_else(|e| die(e));
    std::thread::spawn(move || {
        match each(std::io::stdin(), &mut to) {
            // 書けないのは、相手が閉じたとき。わけは、読むほうに来ている
            Err(e) if !e.is_empty() => die(e),
            _ => {}
        }
        let _ = to.shutdown(std::net::Shutdown::Write);
    });
}

/// 出したそばから見えるように (行ごとに)
fn show(l: &str) -> bool {
    let mut o = std::io::stdout().lock();
    writeln!(o, "{}", l).and_then(|_| o.flush()).is_ok()
}

/// 鳴り終わるまで見る。音が出なければ 1 で終わる
fn until_end(l: &str) -> bool {
    let v: Value = serde_json::from_str(l).unwrap_or_default();
    if let Some(e) = v["error"].as_str() {
        die(e);
    }
    if v["event"] != "end" {
        return true;
    }
    match v["how"].as_str() {
        Some("done" | "stopped") => {}
        how => die(format!("{}: {}", how.unwrap_or("?"), v["why"].as_str().unwrap_or(""))),
    }
    false
}

fn main() {
    let mut a = std::env::args().skip(1);
    let op = a.next().unwrap_or_default();
    let (mut by, mut text, mut with, mut ahead, mut wait, mut words) = (String::new(), String::new(), Value::Null, 0, false, Vec::new());
    while let Some(x) = a.next() {
        let mut val = || a.next().unwrap_or_else(|| die(format!("{}: a value is missing", x)));
        match x.as_str() {
            "--by" => by = val(),
            "--text" => text = val(),
            "--ahead" => ahead = val().parse().unwrap_or_else(|_| die("--ahead: ms")),
            "--with" => with = serde_json::from_str(&val()).unwrap_or_else(|e| die(format!("--with: {}", e))),
            "-w" if op == "say" => wait = true,
            "--" => words.extend(a.by_ref()),
            _ => words.push(x),
        }
    }
    let words = words.join(" ");
    match op.as_str() {
        "run" => run(),
        "" => ask(&connect(), json!({ "status": true }), show),
        "say" if !words.trim().is_empty() => ask(&connect(), json!({ "say": words, "by": by, "with": with }), |l| wait && until_end(l)),
        "say" => {
            for l in std::io::stdin().lines().map_while(Result::ok).filter(|l| !l.trim().is_empty()) {
                let v: Value = serde_json::from_str(&l).ok().filter(Value::is_object).unwrap_or_else(|| json!({ "text": l }));
                let by = if v["by"].is_string() { &v["by"] } else { &json!(by) };
                ask(&connect(), json!({ "say": v["text"].as_str().unwrap_or(""), "by": by, "with": v["with"] }), |l| wait && until_end(l));
            }
        }
        "play" => {
            let c = connect();
            let mut to = &c;
            to.write_all(format!("{}\n", json!({ "play": true, "text": text, "by": by, "with": with })).as_bytes()).unwrap_or_else(|e| die(e));
            stdin_to(&c, |i, to| pieces(i, |v| to.write_all(format!("{}\n", v).as_bytes()).map_err(|_| String::new())));
            for l in BufReader::new(&c).lines().map_while(Result::ok) {
                if !until_end(&l) {
                    return;
                }
            }
            die("aivoice run went away")
        }
        "stop" => ask(&connect(), json!({ "stop": true }), show),
        "volume" if words.is_empty() => ask(&connect(), json!({ "status": true }), |l| show(&serde_json::from_str::<Value>(l).unwrap_or_default()["volume"].to_string())),
        "volume" => ask(&connect(), json!({ "volume": words.parse::<u64>().unwrap_or_else(|_| die("volume: 0 to 100")) }), |_| true),
        "caption" => match words.as_str() {
            "" => println!("{}", if Config::load().caption { "on" } else { "off" }),
            "on" | "off" => set_config("caption", &words).unwrap_or_else(|e| die(e)),
            _ => die("caption: on or off"),
        },
        "listen" => {
            reader::exit_when_gone();
            ask(&connect(), json!({ "listen": true, "ahead": ahead }), show)
        }
        "source" => {
            let c = connect();
            let mut to = &c;
            to.write_all(b"{\"source\":true}\n").unwrap_or_else(|e| die(e));
            stdin_to(&c, |mut i, to| std::io::copy(&mut i, to).map(drop).map_err(|_| String::new()));
            for l in BufReader::new(&c).lines().map_while(Result::ok) {
                if !show(&l) {
                    break;
                }
            }
        }
        _ => die("usage: aivoice [say [-w] [--by NAME] [--with JSON] TEXT | play [--by NAME] [--with JSON] [--text T] | stop | volume [0-100] | caption [on|off] | listen [--ahead MS] | source]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_both_ways() {
        for n in 0..10u8 {
            let b: Vec<u8> = (0..n).map(|i| i.wrapping_mul(97).wrapping_add(200)).collect();
            assert_eq!(base64(&to_base64(&b)).unwrap(), b);
        }
        assert_eq!(base64("5pif").unwrap(), "星".as_bytes());
        assert!(base64("a b").is_none());
    }

    #[test]
    fn three_shapes() {
        let pcm: Vec<u8> = (0..20001u32).map(|i| i as u8).collect();
        let read = |b: &[u8]| {
            let mut out = vec![];
            pieces(b, |v| Ok(out.extend(piece(&v)?.0))).map(|_| out)
        };
        assert_eq!(read(&pcm).unwrap(), pcm[..20000]);
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\0\x77\x01\0\x02\0\x10\0LIST\x03\0\0\0abc\0data\0\0\0\0".to_vec();
        wav.extend(&pcm);
        assert_eq!(read(&wav).unwrap(), pcm[..20000]);
        wav[22] = 2;
        assert!(read(&wav).is_err());
        let l = json!({ "audio_base64": to_base64(&pcm[..3]), "alignment": { "characters": ["星"], "character_start_times_seconds": [0.2], "character_end_times_seconds": [0.4] } });
        assert_eq!(read(format!("{}\n\n{}\n", l, l).as_bytes()).unwrap(), [0, 1, 2, 0, 1, 2]);
        assert_eq!(piece(&l).unwrap().1, [("星".to_string(), 200, 400)]);
        assert!(read(b"{\"a\":").is_err());
    }

    #[test]
    fn captions() {
        assert_eq!(pages("やあ。アイだよ！"), ["やあ。アイだよ！"]);
        let a = "いまから、この窓に、小さなお話を書いてみるね。";
        assert_eq!(pages(&format!("「{}」\n  うまく  いくかな？", a)), [format!("「{}」", a), "うまく いくかな？".into()]);
        assert_eq!(pages("The first one is version 1.5 of it. And the second."), ["The first one is version 1.5 of it.", "And the second."]);
        let long = "あ".repeat(70) + "、" + &"い".repeat(150);
        assert_eq!(pages(&long).iter().map(|p| p.chars().count()).collect::<Vec<_>>(), [71, 110, 40]);
        assert!(pages(" \n").is_empty());
        let p = ["あ い".to_string(), "うえお".into()];
        assert_eq!([0, 1, 2, 3, 5, 9].map(|n| place(&p, n)), [(0, 0), (0, 1), (0, 2), (1, 1), (1, 3), (1, 3)]);
    }

    #[test]
    fn how_far() {
        let hub = Hub::default();
        let j = hub.job("あ いう", &json!({ "with": { "caption": true } }), true, None).unwrap();
        assert_eq!((j.caption, j.spoken(500, None), j.spoken(500, Some(1000)), j.spoken(9000, Some(1000))), (Some(true), 0, 1, 3));
        // 長さは、みな届いてからわかる
        j.add(&json!({ "audio_base64": to_base64(&vec![0; RATE * 2]) })).unwrap();
        assert_eq!(j.spoken(400, None), 0);
        j.done(Ok(()));
        assert_eq!((j.spoken(400, None), j.spoken(700, None)), (1, 2));
        j.add(&json!({ "alignment": { "characters": ["あ", " ", "い", "う"], "character_start_times_seconds": [0.1, 0.2, 0.3, 0.9], "character_end_times_seconds": [0.2, 0.3, 0.9, 1.0] } })).unwrap();
        assert_eq!([50, 250, 400, 950].map(|ms| j.spoken(ms, None)), [0, 1, 2, 3]);
        // 砂場の中の人は、画面に出せない
        assert_eq!(hub.job("あ", &json!({ "with": { "caption": true } }), false, None).unwrap().caption, Some(false));
    }

    #[test]
    fn half_samples_join() {
        let hub = Hub::default();
        let j = hub.job("", &Value::Null, true, None).unwrap();
        for b in [&[1u8, 2, 3][..], &[4, 5], &[6]] {
            j.add(&json!({ "audio_base64": to_base64(b) })).unwrap();
        }
        assert_eq!(lock(&j.sound).pcm, [0x201, 0x403, 0x605]);
    }
}
