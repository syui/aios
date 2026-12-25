// aivideo: 画面と音を録る、配信する (aiwm のバーのアイコンと、押すと出る小さな窓。キーとコマンドでも)
//   aivideo                     いまのようす
//   aivideo start [OPTION...]   録画をはじめる (OPTION は aivideo-enc のもの: --output DP-1 --fps 60 --rate 24 --seconds 10 など)
//   aivideo live [OPTION...]    配信をはじめる
//   aivideo stop                とめる (できたファイルの場所を書く)
//   aivideo toggle              録画していなければはじめ、していればとめる
//   aivideo status --json       いまのようすを JSON で (chapters、秒の time、配信先があるか can_live。鍵は出さない)
//   aivideo chapter 題...       しおり: 録画中・配信中の、いまのところから章がはじまる。録画は、できた動画に章が入る。どちらも、動画の説明に
//                               貼れる一覧 (0:00 題) が置き場に .txt で残る
//   aivideo clip [--last 秒 | --from T --to T] [FILE]
//                               切りぬき: 新しい動画に (絵も音も作りなおさないので、はじめは 2 秒まで早くなる)。FILE がなければ、録画中のものか
//                               さいごのもの。--last は終わりから (録画中なら、いまから) の秒。T は 1:02.5 か秒
//   aivideo frame [--at T] [--max 画素] [FILE] OUT.png   1 コマを絵に (--at がなければ、いちばん新しいところ)
//   aivideo bar / aivideo panel aiwm が動かす (/etc/aiwm/config の item aivideo)
// 設定は ~/.config/ai.syui.os/video/config (1 行に「名前 値」): output (モニター。なければ 1 枚目)、fps (60)、rate (録画の Mbps、24)、
//   live_rate (配信の Mbps、12)、dir (できたものの置き場。~/Videos)、tmp (録っているあいだの置き場。/tmp: メモリなので速い)、
//   ca (配信先の証明書を確かめるもの。自分のサーバーに送るとき)
// 配信先は ~/.config/ai.syui.os/video/live: 1 行目に URL (rtmps://...)、2 行目に鍵。本人だけが読めるファイルにする (600)
//   鍵は、ffmpeg にもファイルから読ませる。プログラムの引数 (だれでも見える) や記録には出さない
// しくみ: aivideo run が、aivideo-enc (絵を重ねて H.264 に。glibc) と ffmpeg (入れものと AAC) をつないで、終わるまで見ている。
//   いまのようすは $XDG_RUNTIME_DIR/aivideo.state に。ほかの aivideo はそれを読む
#[path = "../../../user/src/lib/place.rs"]
mod place;

use aikit_window::{self as panel, keys};
use panel::{Event, Panel, Rect};
use serde_json::{Value, json};
use std::ffi::CString;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio, exit};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// バーのアイコン: いつも丸で、録っているあいだと配信のあいだは赤 (aiwm は「#rrggbb 字」を、その色で出す)
const CIRCLE: &str = "\u{f0ec3}";
const ON: &str = "#ff5f57 \u{f0ec3}";
const FOLDER: &str = "\u{f024b}";
const RED: u32 = 0xff5f57;
/// これより空きが少なくなったら、とめる
const SPARE: u64 = 768 << 20;

fn say(en: &'static str, ja: &'static str) -> &'static str {
    if panel::japanese() { ja } else { en }
}

/// $XDG_RUNTIME_DIR (ssh から来たものなど、なければ /run/user/UID。aivoice と同じ)
fn runtime() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })), PathBuf::from)
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| "/".into(), PathBuf::from)
}

fn conf_dir() -> PathBuf {
    place::config("video")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn now() -> u64 {
    now_ms() / 1000
}

// ---- 設定 ----

struct Config {
    output: String,
    fps: u32,
    rate: f64,
    live_rate: f64,
    dir: PathBuf,
    tmp: PathBuf,
    ca: PathBuf,
}

impl Config {
    fn load() -> Config {
        let mut c = Config { output: String::new(), fps: 60, rate: 24.0, live_rate: 12.0, dir: home().join("Videos"), tmp: "/tmp".into(), ca: "/etc/ssl/certs/ca-certificates.crt".into() };
        let path = |v: &str| v.strip_prefix("~/").map_or_else(|| PathBuf::from(v), |r| home().join(r));
        for l in std::fs::read_to_string(conf_dir().join("config")).unwrap_or_default().lines() {
            let Some((k, v)) = l.split('#').next().unwrap().trim().split_once(char::is_whitespace) else { continue };
            let v = v.trim();
            match k {
                "output" => c.output = v.into(),
                "fps" => c.fps = v.parse().unwrap_or(c.fps),
                "rate" => c.rate = v.parse().unwrap_or(c.rate),
                "live_rate" => c.live_rate = v.parse().unwrap_or(c.live_rate),
                "dir" => c.dir = path(v),
                "tmp" => c.tmp = path(v),
                "ca" => c.ca = path(v),
                _ => eprintln!("aivideo: unknown setting {k}"),
            }
        }
        c
    }
}

/// 配信先: (URL, 鍵)。鍵は出さない
fn target() -> Result<(String, String), String> {
    let p = conf_dir().join("live");
    let none = || format!("{}: {}", p.display(), say("write the URL on the first line and the stream key on the second", "1 行目に URL、2 行目に鍵を書いてください"));
    let s = std::fs::read_to_string(&p).map_err(|_| none())?;
    // ほかの人が読めたら、読めなくする
    if std::fs::metadata(&p).is_ok_and(|m| m.permissions().mode() & 0o077 != 0) {
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    }
    let mut l = s.lines().map(str::trim).filter(|l| !l.is_empty());
    let url = l.next().filter(|u| u.starts_with("rtmp://") || u.starts_with("rtmps://")).ok_or_else(none)?;
    Ok((url.trim_end_matches('/').into(), l.next().ok_or_else(none)?.into()))
}

// ---- いまのようす ----

#[derive(Clone, Default, PartialEq)]
struct State {
    /// idle、start、record、live、save
    mode: String,
    pid: i32,
    since: u64,
    /// 1 枚目の絵のころの時刻 (ms)。章と切りぬきは、ここから数える
    began: u64,
    /// 録っているもの、または、できたもの
    file: String,
    note: String,
}

impl State {
    fn path() -> PathBuf {
        runtime().join("aivideo.state")
    }

    fn load() -> State {
        let mut s = State { mode: "idle".into(), ..State::default() };
        for l in std::fs::read_to_string(Self::path()).unwrap_or_default().lines() {
            let Some((k, v)) = l.split_once(' ') else { continue };
            match k {
                "mode" => s.mode = v.into(),
                "pid" => s.pid = v.parse().unwrap_or(0),
                "since" => s.since = v.parse().unwrap_or(0),
                "began" => s.began = v.parse().unwrap_or(0),
                "file" => s.file = v.into(),
                "note" => s.note = v.into(),
                _ => {}
            }
        }
        // 見ていたものが、とつぜんいなくなった
        if s.busy() && !alive(s.pid) {
            s.mode = "idle".into();
            s.note = say("it ended abruptly", "とつぜん終わりました").into();
        }
        s
    }

    fn save(&self) -> std::io::Result<()> {
        let tmp = runtime().join(format!("aivideo.state.{}", std::process::id()));
        let line = |s: &str| s.replace('\n', " ");
        std::fs::write(&tmp, format!("mode {}\npid {}\nsince {}\nbegan {}\nfile {}\nnote {}\n", self.mode, self.pid, self.since, self.began, line(&self.file), line(&self.note)))?;
        std::fs::rename(tmp, Self::path())
    }

    fn busy(&self) -> bool {
        self.mode != "idle"
    }

    fn on_air(&self) -> bool {
        matches!(self.mode.as_str(), "record" | "live")
    }

    fn icon(&self) -> &'static str {
        match self.mode.as_str() {
            "record" | "live" => ON,
            _ => CIRCLE,
        }
    }

    fn time(&self) -> String {
        clock(now().saturating_sub(self.since))
    }

    /// はじめから何 ms か
    fn ms(&self) -> u64 {
        now_ms().saturating_sub(self.began)
    }

    fn json(&self) -> Value {
        let list = |c: Vec<Chapter>| c.iter().map(|c| json!({ "at": clock(c.0 / 1000), "title": c.1 })).collect::<Vec<_>>();
        let mut v = json!({ "mode": self.mode, "can_live": target().is_ok() });
        if self.on_air() {
            v["time"] = json!(self.ms() / 1000);
        }
        for (k, s) in [("file", &self.file), ("note", &self.note)] {
            if !s.is_empty() {
                v[k] = json!(s);
            }
        }
        // 終わったあとも、さいごのものの章 (次をはじめるまで)
        let c = chapters();
        if !c.is_empty() {
            v["chapters"] = json!(list(c));
        }
        v
    }

    fn text(&self) -> String {
        match self.mode.as_str() {
            "start" => say("starting", "はじめています").into(),
            "record" => format!("{} {}", say("recording", "録画中"), self.time()),
            "live" => format!("{} {}", say("live", "配信中"), self.time()),
            "save" => say("saving", "保存しています").into(),
            _ => say("not recording", "録っていません").into(),
        }
    }
}

/// 秒を 1:02 か 1:02:03 に (動画の説明に書くと、押せる時刻になる形)
fn clock(t: u64) -> String {
    if t < 3600 { format!("{}:{:02}", t / 60, t % 60) } else { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) }
}

/// 1:02:03、1:02.5、62.5 を ms に
fn at(s: &str) -> Result<u64, String> {
    let bad = || format!("{s}: {}", say("not a time (1:02.5 or 62.5)", "時刻ではありません (1:02.5 か 62.5)"));
    let mut p: Vec<&str> = s.split(':').collect();
    let sec = p.pop().filter(|n| n.starts_with(|c: char| c.is_ascii_digit())).and_then(|n| n.parse::<f64>().ok()).filter(|n| n.is_finite()).ok_or_else(bad)?;
    let mut whole = 0u64;
    for n in &p {
        whole = n.parse::<u64>().ok().filter(|n| *n < 100_000).map(|n| whole * 60 + n).ok_or_else(bad)?;
    }
    if p.len() > 2 || sec >= 1e9 || !p.is_empty() && sec >= 60.0 {
        return Err(bad());
    }
    Ok(whole * 60_000 + (sec * 1000.0).round() as u64)
}

// ---- 章 ----

/// 章: はじまり (ms) と題
type Chapter = (u64, String);

/// いま録っているもの (か、さいごのもの) の章。1 行に「ms 題」
fn chapters_path() -> PathBuf {
    runtime().join("aivideo.chapters")
}

fn chapters() -> Vec<Chapter> {
    whole_chapters(&std::fs::read_to_string(chapters_path()).unwrap_or_default())
}

/// 章は、はじめ (0:00) からすきまなく並ぶもの: さいしょのしおりがはじめのすぐあとなら 0:00 に、もっとあとなら、その前にも 1 つ足す
fn whole_chapters(s: &str) -> Vec<Chapter> {
    let mut v: Vec<Chapter> = s.lines().filter_map(|l| l.split_once(' ')).filter_map(|(t, n)| Some((t.parse().ok()?, n.to_string()))).collect();
    v.sort_by_key(|c| c.0);
    match v.first_mut() {
        Some(c) if c.0 < 5000 => c.0 = 0,
        Some(_) => v.insert(0, (0, say("Start", "はじまり").into())),
        None => {}
    }
    v
}

/// 題を 1 行に (改行と制御文字は空白、100 字まで)
fn title(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect()
}

/// しおりをはさむ: その時刻 (秒)
fn chapter(s: &str) -> Result<u64, String> {
    let (st, t) = (State::load(), title(s));
    if !st.on_air() {
        return Err(st.text());
    }
    if t.is_empty() {
        return Err(say("a chapter needs a title", "章の題を書いてください").into());
    }
    let ms = st.ms();
    let mut f = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(chapters_path()).map_err(|e| e.to_string())?;
    f.write_all(format!("{ms} {t}\n").as_bytes()).map_err(|e| e.to_string())?;
    Ok(ms / 1000)
}

/// 動画の説明に貼れる一覧
fn listing(c: &[Chapter]) -> String {
    c.iter().map(|(t, n)| format!("{} {n}\n", clock(t / 1000))).collect()
}

/// ffmpeg の読む、章の書き方 (ffmetadata)。end は動画の長さ (ms)
fn ffmetadata(c: &[Chapter], end: u64) -> String {
    let mut o = String::from(";FFMETADATA1\n");
    for (i, (t, n)) in c.iter().enumerate() {
        let to = c.get(i + 1).map_or(end, |n| n.0).max(t + 1);
        let n: String = n.chars().flat_map(|c| if "=;#\\".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
        o += &format!("[CHAPTER]\nTIMEBASE=1/1000\nSTART={t}\nEND={to}\ntitle={n}\n");
    }
    o
}

fn alive(pid: i32) -> bool {
    pid > 0 && std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "aivideo")
}

// ---- はじめる、とめる ----

/// うしろで run を動かして、はじまるまで待つ
fn start(mode: &str, args: &[String]) -> Result<State, String> {
    let s = State::load();
    if s.busy() {
        return Err(format!("{} (pid {})", s.text(), s.pid));
    }
    if mode == "live" {
        target()?;
    }
    let me = place::me().map_err(|e| e.to_string())?;
    let mut c = Command::new(me);
    c.arg("run").arg(mode).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    };
    let mut child = c.spawn().map_err(|e| e.to_string())?;
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let s = State::load();
        // 配信は、つながるまで少しかかる (だめなら、そのあいだに終わる)
        if s.pid == child.id() as i32 && s.on_air() && (mode != "live" || now() >= s.since + 3) {
            return Ok(s);
        }
        if child.try_wait().ok().flatten().is_some() {
            return if s.note.is_empty() { Ok(s) } else { Err(s.note) };
        }
        if Instant::now() > until {
            return Err(say("it does not start", "はじまりません").into());
        }
    }
}

/// とめて、ファイルができるまで待つ
fn stop() -> Result<State, String> {
    let s = State::load();
    if !s.busy() {
        return Err(s.text());
    }
    unsafe { libc::kill(s.pid, libc::SIGTERM) };
    while State::load().busy() && alive(s.pid) {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(State::load())
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}

fn stamp() -> String {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&libc::time(std::ptr::null_mut()), &mut tm) };
    format!("{:04}-{:02}-{:02}-{:02}{:02}{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

fn space(p: &Path) -> Option<u64> {
    let c = CString::new(p.as_os_str().as_encoded_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
}

/// メモリの空き (/tmp に録っているときは、ここが先になくなる)
fn memory() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    s.lines().find_map(|l| l.strip_prefix("MemAvailable:")).and_then(|v| v.trim().trim_end_matches(" kB").parse::<u64>().ok()).map(|k| k << 10)
}

/// はじめから終わりまで見ている: 録る → ファイルにする → 置き場へ
fn run(mode: &str, args: &[String]) -> Result<(), String> {
    let dir = runtime();
    let _ = std::fs::create_dir_all(&dir);
    let lock = std::fs::File::create(dir.join("aivideo.lock")).map_err(|e| e.to_string())?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(say("already running", "もう動いています").into());
    }
    for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        unsafe { libc::signal(s, on_stop as extern "C" fn(i32) as libc::sighandler_t) };
    }
    let _ = std::fs::remove_file(chapters_path());
    let mut st = State { mode: "start".into(), pid: std::process::id() as i32, since: now(), began: now_ms(), ..State::default() };
    st.save().map_err(|e| format!("{}: {e}", State::path().display()))?;
    let r = whole(mode, args, &mut st);
    st.mode = "idle".into();
    st.note = r.as_ref().err().cloned().unwrap_or(std::mem::take(&mut st.note));
    let _ = st.save();
    r
}

fn whole(mode: &str, args: &[String], st: &mut State) -> Result<(), String> {
    let c = Config::load();
    let live = mode == "live";
    let log = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(runtime().join("aivideo.log")).map_err(|e| e.to_string())?;
    let again = || log.try_clone().map_err(|e| e.to_string());
    let lib = std::env::var("AIVIDEO_LIB").unwrap_or_else(|_| "/usr/lib/aivideo".into());
    // 録る側
    let mut enc = Command::new(format!("{lib}/aivideo-enc"));
    if !c.output.is_empty() {
        enc.args(["--output", &c.output]);
    }
    enc.args(["--fps", &c.fps.to_string(), "--rate", &if live { c.live_rate } else { c.rate }.to_string()]);
    if live {
        // 配信は、速さを一定に
        enc.args(["--max", &c.live_rate.to_string()]);
    }
    enc.args(args);
    let fps = args.iter().position(|a| a == "--fps").and_then(|i| args.get(i + 1)?.parse().ok()).unwrap_or(c.fps);
    // ファイルにする側。時刻は、何枚目かから計算しなおす (1 ms ごとの丸めを残さない)
    let mut ff = ffmpeg();
    ff.args(["-f", "matroska", "-i", "pipe:0", "-map", "0", "-c:v", "copy", "-c:a", "aac", "-b:a", "192k"]);
    let mut key = None;
    let mut tmp = PathBuf::new();
    if live {
        let (url, k) = target()?;
        // 鍵は、消してあるファイルの fd から読ませる
        let f = memory_file(&k).map_err(|e| e.to_string())?;
        ff.args(["-f", "flv", "-flvflags", "no_duration_filesize"]);
        if url.starts_with("rtmps") {
            ff.args(["-tls_verify", "1", "-ca_file"]).arg(&c.ca);
        }
        ff.args(["-/rtmp_playpath", &format!("/proc/self/fd/{}", f.as_raw_fd())]).arg(&url);
        key = Some(f);
        st.file = url;
    } else {
        tmp = c.tmp.join(format!("aios-{}.mp4", stamp()));
        ff.args(["-bsf:v", &format!("setts=ts=N*1000:duration=1000:prescale=1:time_base=1/{}", fps * 1000)]);
        // とちゅうで落ちても、そこまでは見られる形 (delay_moov: AAC のはじめの分だけ絵がずれないように)
        // -flush_packets 1: 書けたかたまりを、すぐファイルに (録っているあいだの clip と frame は、これを読む)
        ff.args(["-flush_packets", "1", "-movflags", "+hybrid_fragmented+delay_moov", "-video_track_timescale", &(fps * 1000).to_string(), "-y"]).arg(&tmp);
        st.file = tmp.display().to_string();
    }
    let what = |n: &str, e: std::io::Error| format!("{n}: {e}");
    let mut enc = enc.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| what("aivideo-enc", e))?;
    let pipe = enc.stdout.take().unwrap();
    let made = ff.stdin(pipe).stdout(Stdio::null()).stderr(again()?).spawn();
    // pipe の読む側を、ここには残さない (ffmpeg が先に終わったら、録る側がそれとわかるように)
    drop(ff);
    let mut ff = match made {
        Ok(f) => f,
        Err(e) => {
            let _ = enc.kill();
            let _ = enc.wait();
            return Err(what("ffmpeg", e));
        }
    };
    drop(key);
    // 録る側のことばは、記録しながら読む
    let mut said = Said { from: enc.stderr.take().unwrap().into(), log: again()?, buf: vec![], first: String::new(), last: String::new() };
    let mut asked = None;
    let mut why = String::new();
    let mut tick = Instant::now();
    loop {
        let open = said.read(200);
        if st.mode == "start" && !said.first.is_empty() {
            st.mode = mode.into();
            (st.since, st.began) = (now(), now_ms());
            let _ = st.save();
        }
        // ffmpeg が先に終わったら (配信先がことわった、など)、録るのもやめる
        let gone = ff.try_wait().ok().flatten().is_some();
        if (STOP.load(Ordering::Relaxed) || gone) && asked.is_none() {
            unsafe { libc::kill(enc.id() as i32, libc::SIGTERM) };
            asked = Some(Instant::now());
        }
        // 配信先が受けとらなくなって、たまったものを流しきれない
        if asked.is_some_and(|t| t.elapsed() > Duration::from_secs(10)) {
            let _ = enc.kill();
        }
        if tick.elapsed() > Duration::from_secs(1) && asked.is_none() && !live {
            tick = Instant::now();
            if space(&c.tmp).is_some_and(|n| n < SPARE) || memory().is_some_and(|n| n < SPARE) {
                why = say("stopped: no space left", "空きがなくなったので、とめました").into();
                STOP.store(true, Ordering::Relaxed);
            }
        }
        if !open || enc.try_wait().ok().flatten().is_some() {
            break;
        }
    }
    while said.read(0) {}
    let ok = wait(&mut enc, 10) == Some(0);
    if st.mode == "start" {
        let _ = ff.kill();
        let _ = ff.wait();
        let _ = std::fs::remove_file(&tmp);
        st.file.clear();
        return Err(said.last.trim_start_matches("aivideo-enc: ").to_string());
    }
    st.mode = "save".into();
    let length = st.ms();
    let _ = st.save();
    let done = wait(&mut ff, 60) == Some(0);
    let marks = chapters();
    if live {
        if !marks.is_empty() {
            let _ = std::fs::create_dir_all(&c.dir).and_then(|_| std::fs::write(c.dir.join(format!("aios-live-{}.txt", stamp())), listing(&marks)));
        }
        // 読む側 (ffmpeg) がさきに終わったのなら、配信先のほうの理由
        return if done && ok { Ok(()) } else { Err(tail().unwrap_or_else(|| said.last.clone())) };
    }
    if !done {
        return Err(tail().unwrap_or_else(|| "ffmpeg failed".into()));
    }
    // 章があれば、入れながら移す (だめなら、ふつうに移して、一覧だけ残す)
    let to = if marks.is_empty() { keep(&tmp, &c.dir) } else { bind(&tmp, &c.dir, &marks, length, fps).or_else(|_| keep(&tmp, &c.dir)) };
    match to {
        Ok(p) => {
            if !marks.is_empty() {
                let _ = std::fs::write(p.with_extension("txt"), listing(&marks));
            }
            st.file = p.display().to_string();
        }
        Err(e) => why = format!("{e} ({})", say("left where it was recorded", "録ったところに残してあります")),
    }
    if !ok && why.is_empty() {
        why = said.last.trim_start_matches("aivideo-enc: ").to_string();
    }
    st.note = why;
    Ok(())
}

/// 録る側の標準エラー出力
struct Said {
    from: std::process::ChildStderr,
    log: std::fs::File,
    buf: Vec<u8>,
    /// recording ... の行と、さいごの行
    first: String,
    last: String,
}

impl Said {
    fn read(&mut self, ms: i32) -> bool {
        use std::io::Read;
        if !panel::poll(&[self.from.as_raw_fd()], ms)[0] {
            return ms > 0;
        }
        let mut b = [0; 4096];
        let n = self.from.read(&mut b).unwrap_or(0);
        let _ = self.log.write_all(&b[..n]);
        self.buf.extend(&b[..n]);
        while let Some(i) = self.buf.iter().position(|c| *c == b'\n') {
            let l: Vec<u8> = self.buf.drain(..=i).collect();
            let l = String::from_utf8_lossy(&l).trim().to_string();
            if l.starts_with("recording ") {
                self.first = l.clone();
            }
            self.last = l;
        }
        n > 0
    }
}

/// 記録の中の、ffmpeg の言い分: いちばんはじめのもの (あとのものは「開けない」のくりかえし)
fn tail() -> Option<String> {
    let s = std::fs::read_to_string(runtime().join("aivideo.log")).ok()?;
    let own = ["recorded ", "recording ", "aivideo-enc:"];
    let l = s.lines().find(|l| !l.trim().is_empty() && !own.iter().any(|o| l.starts_with(o)) && !l.contains("Guessed Channel Layout"))?;
    // 「[tls @ 0x1000310940] 」はとる
    Some(l.split_once("] ").map_or(l, |x| x.1).trim().to_string())
}

/// 終わるまで、長くて secs 秒 (それより長ければ、終わらせる)
fn wait(c: &mut Child, secs: u64) -> Option<i32> {
    let until = Instant::now() + Duration::from_secs(secs);
    loop {
        match c.try_wait() {
            Ok(Some(s)) => return s.code(),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = c.kill();
                return c.wait().ok().and_then(|s| s.code());
            }
        }
    }
}

/// s だけが入った、名前のないファイル。子 (ffmpeg) に渡る
fn memory_file(s: &str) -> std::io::Result<OwnedFd> {
    let fd = unsafe { libc::memfd_create(c"aivideo".as_ptr(), 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
    f.write_all(s.as_bytes())?;
    Ok(f.into())
}

/// 置き場へ移す (別のディスクなら、写してから消す)
fn keep(from: &Path, dir: &Path) -> Result<PathBuf, String> {
    let to = dir.join(from.file_name().unwrap());
    let err = |e: std::io::Error| format!("{}: {e}", dir.display());
    std::fs::create_dir_all(dir).map_err(err)?;
    if std::fs::rename(from, &to).is_ok() {
        return Ok(to);
    }
    let size = std::fs::metadata(from).map_err(err)?.len();
    if space(dir).is_some_and(|n| n < size + (64 << 20)) {
        return Err(format!("{}: {}", dir.display(), say("not enough space", "空きがたりません")));
    }
    let part = to.with_extension("part");
    let r = std::fs::copy(from, &part).and_then(|_| std::fs::File::open(&part)?.sync_all()).and_then(|_| std::fs::rename(&part, &to));
    if let Err(e) = r {
        let _ = std::fs::remove_file(&part);
        return Err(err(e));
    }
    let _ = std::fs::remove_file(from);
    Ok(to)
}

/// 章を入れて、置き場へ (絵と音は、そのまま写す)
fn bind(from: &Path, dir: &Path, c: &[Chapter], end: u64, fps: u32) -> Result<PathBuf, String> {
    let meta = memory_file(&ffmetadata(c, end)).map_err(|e| e.to_string())?;
    let mut ff = ffmpeg();
    ff.arg("-i").arg(from).args(["-f", "ffmetadata", "-i", &format!("/proc/self/fd/{}", meta.as_raw_fd())]);
    ff.args(["-map", "0", "-map_metadata", "0", "-map_chapters", "1", "-c", "copy", "-video_track_timescale", &(fps * 1000).to_string()]);
    let to = dir.join(from.file_name().unwrap());
    make(ff, &to, std::fs::metadata(from).map_or(0, |m| m.len()))?;
    let _ = std::fs::remove_file(from);
    Ok(to)
}

fn ffmpeg() -> Command {
    let local = Path::new("/opt/c/bin/ffmpeg");
    let mut c = Command::new(std::env::var_os("AIVIDEO_FFMPEG").map(PathBuf::from).unwrap_or_else(|| if local.exists() { local.into() } else { "ffmpeg".into() }));
    c.args(["-hide_banner", "-loglevel", "warning"]).stdin(Stdio::null());
    c
}

/// ffmpeg で mp4 を作る。できあがるまでは .part で、しくじったら残さない。size は、できるもののおよその大きさ
fn make(mut ff: Command, to: &Path, size: u64) -> Result<(), String> {
    let dir = to.parent().unwrap_or(Path::new("/"));
    let err = |e: std::io::Error| format!("{}: {e}", dir.display());
    std::fs::create_dir_all(dir).map_err(err)?;
    if space(dir).is_some_and(|n| n < size + (64 << 20)) {
        return Err(format!("{}: {}", dir.display(), say("not enough space", "空きがたりません")));
    }
    let part = to.with_extension("part");
    let r = ff.args(["-f", "mp4", "-y"]).arg(&part).output().map_err(|e| format!("ffmpeg: {e}")).and_then(|o| {
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("ffmpeg failed").to_string());
        }
        std::fs::File::open(&part).and_then(|f| f.sync_all()).and_then(|_| std::fs::rename(&part, to)).map_err(err)
    });
    if r.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    r
}

// ---- 切りぬきと 1 コマ ----

/// 使う動画と、その長さ (ms)。file がなければ、録画中のものか、さいごのもの
fn source(file: Option<&str>) -> Result<(PathBuf, u64, bool), String> {
    let s = State::load();
    let p = PathBuf::from(file.unwrap_or(&s.file));
    if file.is_none() && s.mode == "live" {
        return Err(say("what is streamed is not kept here: record it to cut it", "配信は、手もとに残していません (録画なら切りぬけます)").into());
    }
    if file.is_none() && (s.mode == "start" || s.mode == "save") {
        return Err(s.text());
    }
    if p.as_os_str().is_empty() || !p.is_file() {
        return Err(if p.as_os_str().is_empty() { say("no recording yet", "まだ録画がありません").into() } else { format!("{}: {}", p.display(), say("no such file", "ありません")) });
    }
    if s.mode == "record" && Path::new(&s.file) == p {
        return Ok((p, s.ms(), true));
    }
    let len = length(&p).ok_or_else(|| format!("{}: {}", p.display(), say("not a video", "動画ではありません")))?;
    Ok((p, len, false))
}

/// 動画の長さ (ms): ffmpeg の言う Duration
fn length(p: &Path) -> Option<u64> {
    let o = ffmpeg().args(["-loglevel", "info", "-i"]).arg(p).output().ok()?;
    let s = String::from_utf8_lossy(&o.stderr);
    at(s.lines().find_map(|l| l.trim().strip_prefix("Duration: "))?.split(',').next()?).ok()
}

/// 録画中の動画は、2 秒ごと (絵のひとまとまり) に書かれる: ここまでが書かれるのを待つ
const GROUP: Duration = Duration::from_millis(2600);

fn secs(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

fn clip(file: Option<&str>, last: Option<u64>, from: Option<u64>, to: Option<u64>) -> Result<(PathBuf, u64), String> {
    let (src, len, now) = source(file)?;
    let end = to.unwrap_or(len).min(len);
    let start = last.map(|n| len.saturating_sub(n)).or(from).unwrap_or(0);
    if start >= end {
        return Err(format!("{}: {} - {} ({} {})", src.display(), clock(start / 1000), clock(end / 1000), say("there is nothing there; its length is", "何もありません。長さは"), clock(len / 1000)));
    }
    if now && len - end < GROUP.as_millis() as u64 {
        std::thread::sleep(GROUP);
    }
    let dir = Config::load().dir;
    let stem = src.file_stem().map_or("aios".into(), |s| s.to_string_lossy().into_owned());
    let name = |n: usize| dir.join(format!("{stem}-clip{n}.mp4"));
    let out = (1..).map(name).find(|p| !p.exists()).unwrap();
    let mut ff = ffmpeg();
    // 頭の絵 (キーフレーム) から。-map_chapters -1: もとの章は、時刻が合わなくなる
    ff.args(["-ss", &secs(start), "-i"]).arg(&src).args(["-t", &secs(end - start), "-map", "0:v", "-map", "0:a?", "-map_chapters", "-1"]);
    ff.args(["-c", "copy", "-avoid_negative_ts", "make_zero", "-movflags", "+faststart"]);
    let whole = std::fs::metadata(&src).map_or(0, |m| m.len());
    make(ff, &out, (whole as f64 * (end - start) as f64 / len.max(1) as f64) as u64)?;
    let made = length(&out).filter(|n| *n > 0);
    if made.is_none() {
        let _ = std::fs::remove_file(&out);
    }
    Ok((out, made.ok_or(say("there is nothing there yet", "そこには、まだ何もありません"))?))
}

/// 1 コマを PNG に: その時刻
fn frame(file: Option<&str>, at: Option<u64>, max: u32, out: &Path) -> Result<u64, String> {
    let (src, len, now) = source(file)?;
    // いちばん新しいところ: さいごの絵は、終わりより少し前
    let newest = len.saturating_sub(if now { GROUP.as_millis() as u64 } else { 100 });
    let t = at.unwrap_or(newest).min(newest);
    let scale = format!("scale='min({max},iw)':'min({max},ih)':force_original_aspect_ratio=decrease");
    let o = ffmpeg().args(["-ss", &secs(t), "-i"]).arg(&src).args(["-frames:v", "1", "-vf", &scale, "-c:v", "png", "-f", "image2", "-update", "1", "-y"]).arg(out).output().map_err(|e| format!("ffmpeg: {e}"))?;
    if !o.status.success() || std::fs::metadata(out).map_or(0, |m| m.len()) == 0 {
        return Err(String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or(say("there is no picture there", "そこに絵がありません")).to_string());
    }
    Ok(t)
}

/// 引数を、「--名前 値」と、ほかのものに
fn split(args: &[String], names: &[&str]) -> Result<(std::collections::HashMap<String, String>, Vec<String>), String> {
    let (mut opt, mut rest) = (std::collections::HashMap::new(), vec![]);
    let mut i = args.iter();
    while let Some(a) = i.next() {
        if names.contains(&a.as_str()) {
            opt.insert(a.clone(), i.next().ok_or(format!("{a}: {}", say("needs a value", "値がありません")))?.clone());
        } else if a.starts_with("--") {
            return Err(format!("{a}: {}", say("no such option", "そういう指定はありません")));
        } else {
            rest.push(a.clone());
        }
    }
    Ok((opt, rest))
}

fn run_clip(args: &[String]) -> Result<(), String> {
    let (o, rest) = split(args, &["--last", "--from", "--to"])?;
    let t = |k: &str| o.get(k).map(|v| at(v)).transpose();
    let (last, from, to) = (t("--last")?, t("--from")?, t("--to")?);
    if last.is_some() && (from.is_some() || to.is_some()) || last.or(from).or(to).is_none() || rest.len() > 1 {
        return Err("usage: aivideo clip [--last SEC | --from T --to T] [FILE]".into());
    }
    let (p, ms) = clip(rest.first().map(String::as_str), last, from, to)?;
    println!("{} ({})", p.display(), clock(ms.div_ceil(1000)));
    Ok(())
}

fn run_frame(args: &[String]) -> Result<(), String> {
    let (o, mut rest) = split(args, &["--at", "--max"])?;
    let max = o.get("--max").map_or(Ok(8192), |v| v.parse().ok().filter(|n| (16..=8192).contains(n)).ok_or("--max: 16 - 8192"))?;
    let out = rest.pop().filter(|_| rest.len() < 2).ok_or("usage: aivideo frame [--at T] [--max N] [FILE] OUT.png")?;
    let t = frame(rest.first().map(String::as_str), o.get("--at").map(|v| at(v)).transpose()?, max, Path::new(&out))?;
    println!("{out} ({})", clock(t / 1000));
    Ok(())
}

// ---- バー ----

/// $XDG_RUNTIME_DIR の aivideo.state が変わるのを待つもの
struct Watch(i32);

impl Watch {
    fn new() -> Watch {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if let Ok(c) = CString::new(runtime().as_os_str().as_encoded_bytes()) {
            unsafe { libc::inotify_add_watch(fd, c.as_ptr(), libc::IN_MOVED_TO) };
        }
        Watch(fd)
    }

    fn drain(&self) {
        let mut b = [0u8; 4096];
        while unsafe { libc::read(self.0, b.as_mut_ptr() as *mut _, b.len()) } > 0 {}
    }
}

fn bar() {
    let w = Watch::new();
    let mut last = "";
    loop {
        let s = State::load();
        if s.icon() != last {
            last = s.icon();
            let mut o = std::io::stdout();
            if writeln!(o, "{last}").and_then(|_| o.flush()).is_err() {
                return;
            }
        }
        // aiwm が終わったら (標準出力の読み手がいなくなったら) 終わる。録っているあいだは、run が落ちていないかも見る
        let mut p = [libc::pollfd { fd: w.0, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: 1, events: 0, revents: 0 }];
        unsafe { libc::poll(p.as_mut_ptr(), 2, if s.busy() { 2000 } else { -1 }) };
        if p[1].revents != 0 {
            return;
        }
        w.drain();
    }
}

// ---- 押すと出る窓 ----

const W: i32 = 300;
const PAD: i32 = 16;
const ROW: i32 = 40;
const HEAD: i32 = 42;

#[derive(Clone, Copy, PartialEq)]
enum Do {
    Record,
    Live,
    Stop,
    Open,
}

/// 出す行: (すること, アイコン, 字, 押せるか)
fn rows(s: &State) -> Vec<(Do, &'static str, String, bool)> {
    let mut v = vec![];
    if s.busy() {
        v.push((Do::Stop, "\u{f04db}", say("Stop", "とめる").to_string(), s.on_air()));
    } else {
        v.push((Do::Record, CIRCLE, say("Start recording", "録画をはじめる").to_string(), true));
        v.push((Do::Live, "\u{f1720}", say("Go live", "配信をはじめる").to_string(), target().is_ok()));
    }
    let last = Path::new(&s.file);
    if !s.busy() && last.is_absolute() && last.exists() {
        v.push((Do::Open, FOLDER, last.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()), true));
    }
    v
}

fn run_panel() -> Result<(), String> {
    let watch = Watch::new();
    let mut s = State::load();
    let mut over = None;
    let mut p: Option<Panel> = None;
    loop {
        let rows = rows(&s);
        let note = if s.busy() { String::new() } else { s.note.clone() };
        let h = HEAD + ROW * rows.len() as i32 + if note.is_empty() { 10 } else { 34 };
        if p.is_none() {
            p = Some(Panel::open("aivideo", "aivideo", W, h)?);
        }
        let p = p.as_mut().unwrap();
        p.resize(W, h)?;
        p.clear();
        p.draw(say("Video", "録画と配信"), PAD, 26, panel::FONT_SIZE, panel::FG);
        let t = s.text();
        let w = p.text.width(&t, panel::SMALL);
        p.draw(&t, W - PAD - w, 26, panel::SMALL, if s.on_air() { RED } else { panel::DIM });
        let at = |i: usize| Rect { x: 8, y: HEAD + ROW * i as i32, w: W - 16, h: ROW };
        for (i, (act, icon, text, can)) in rows.iter().enumerate() {
            let r = at(i);
            if over == Some(i) && *can {
                p.image.round(r, 8, panel::FILL, 255);
            }
            let mid = r.y + r.h / 2;
            let hot = *can && *act != Do::Open;
            p.image.round(Rect { x: r.x + 8, y: mid - 13, w: 26, h: 26 }, 13, if hot { RED } else { 0x3a4152 }, 255);
            p.icon(icon, r.x + 21, mid, 15.0, if hot { 0xffffff } else { panel::FG });
            p.draw_in(text, r.x + 44, mid + 5, r.w - 56, panel::FONT_SIZE, if *can { panel::FG } else { panel::DIM });
        }
        if !note.is_empty() {
            p.draw_in(&note, PAD, h - 14, W - 2 * PAD, panel::SMALL, panel::DIM);
        }
        p.show();
        let (events, ready) = p.wait(&[watch.0], if s.on_air() { 500 } else { -1 });
        if p.closed {
            return Ok(());
        }
        let mut act = None;
        for e in events {
            match e {
                Event::Down(x, y) => act = (0..rows.len()).find(|&i| at(i).has(x, y) && rows[i].3).map(|i| rows[i].0),
                Event::Move(x, y) => over = (0..rows.len()).find(|&i| at(i).has(x, y)),
                Event::Leave => over = None,
                Event::Key(keys::KEY_ESC, _) => return Ok(()),
                Event::Key(keys::KEY_ENTER, _) => act = Some(rows[0].0).filter(|_| rows[0].3),
                _ => {}
            }
        }
        if ready[0] {
            watch.drain();
        }
        // はじめるときは、この窓を消してから (録画に入らないように)
        let own = |args: &[&str]| {
            let me = place::me().map_err(|e| e.to_string())?;
            let mut c = Command::new(me);
            unsafe {
                c.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                })
            };
            c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|_| ()).map_err(|e| e.to_string())
        };
        match act {
            Some(Do::Record) => return own(&["start"]),
            Some(Do::Live) => return own(&["live"]),
            Some(Do::Stop) => return own(&["stop"]),
            Some(Do::Open) => {
                let dir = Path::new(&s.file).parent().map(|d| d.display().to_string()).unwrap_or_default();
                return Command::new("aifile").arg(dir).stdin(Stdio::null()).spawn().map(|_| ()).map_err(|e| format!("aifile: {e}"));
            }
            None => {}
        }
        s = State::load();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    let show = |r: Result<State, String>| match r {
        Ok(s) => {
            println!("{}{}{}", s.text(), if s.file.is_empty() { "" } else { ": " }, s.file);
            if !s.note.is_empty() {
                println!("{}", s.note);
            }
        }
        Err(e) => {
            eprintln!("aivideo: {e}");
            exit(1);
        }
    };
    match args.first().map(String::as_str) {
        Some("status") if rest == ["--json"] => println!("{}", State::load().json()),
        None | Some("status") => show(Ok(State::load())),
        Some("chapter") => match chapter(&rest.join(" ")) {
            Ok(t) => println!("{} {}", clock(t), title(&rest.join(" "))),
            Err(e) => show(Err(e)),
        },
        Some(c @ ("clip" | "frame")) => {
            if let Err(e) = if c == "clip" { run_clip(rest) } else { run_frame(rest) } {
                show(Err(e));
            }
        }
        Some("start") => show(start("record", rest)),
        Some("live") => show(start("live", rest)),
        Some("stop") => show(stop()),
        Some("toggle") => show(if State::load().busy() { stop() } else { start("record", rest) }),
        Some("bar") => bar(),
        Some("panel") => {
            if let Err(e) = run_panel() {
                eprintln!("aivideo: {e}");
                exit(1);
            }
        }
        Some("run") => {
            if let Err(e) = run(rest.first().map_or("record", String::as_str), rest.get(1..).unwrap_or_default()) {
                eprintln!("aivideo: {e}");
                exit(1);
            }
        }
        Some(_) => {
            eprintln!("usage: aivideo [status [--json] | start [OPTION...] | live [OPTION...] | stop | toggle | chapter TITLE | clip --last SEC [FILE] | frame [--at T] [FILE] OUT.png]");
            exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        for (s, ms) in [("0", 0), ("62.5", 62_500), ("1:02.5", 62_500), ("1:02:03", 3_723_000), ("90", 90_000), ("00:00:01.23", 1230), ("120:00", 7_200_000)] {
            assert_eq!(at(s), Ok(ms), "{s}");
        }
        for s in ["", "-1", "1:", ":1", "1:60", "1:-1", "a", "nan", "inf", "1:2:3:4", "1e30", "+1", "1:2.x", "N/A"] {
            assert!(at(s).is_err(), "{s}");
        }
        assert_eq!((clock(0), clock(62), clock(3723)), ("0:00".into(), "1:02".into(), "1:02:03".into()));
    }

    #[test]
    fn chapters_from_the_start() {
        assert!(whole_chapters("").is_empty());
        assert_eq!(whole_chapters("1200 一つ目\n65000 二つ目 の 題\n"), [(0, "一つ目".into()), (65000, "二つ目 の 題".into())]);
        let v = whole_chapters("90000 b\nbroken\n30000 a\n");
        assert_eq!((v.len(), v[0].0, v[1].1.as_str(), v[2].1.as_str()), (3, 0, "a", "b"));
        assert_eq!(listing(&[(0, "あ".into()), (3_723_000, "い".into())]), "0:00 あ\n1:02:03 い\n");
    }

    #[test]
    fn titles_and_the_metadata() {
        assert_eq!(title("  a\n\tb \u{7} c "), "a b c");
        assert_eq!(title(&"字".repeat(300)).chars().count(), 100);
        let m = ffmetadata(&[(0, "a=b;c#d\\e".into()), (2000, "い".into())], 1500);
        assert_eq!(m, ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\ntitle=a\\=b\\;c\\#d\\\\e\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=2000\nEND=2001\ntitle=い\n");
    }

    #[test]
    fn options() {
        let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        let (o, r) = split(&v("--from 1 x.mp4 --to 2"), &["--from", "--to"]).unwrap();
        assert_eq!((o["--from"].as_str(), o["--to"].as_str(), r), ("1", "2", v("x.mp4")));
        assert!(split(&v("--from"), &["--from"]).is_err() && split(&v("--no 1"), &["--from"]).is_err());
    }
}
