// aivideo: 画面と音を録る、配信する (aiwm のバーのアイコンと、押すと出る小さな窓。キーとコマンドでも)
//   aivideo                     いまのようす
//   aivideo start [OPTION...]   録画をはじめる (OPTION は aivideo-enc のもの: --output DP-1 --fps 60 --rate 24 --seconds 10 など)
//   aivideo live [OPTION...]    配信をはじめる
//   aivideo stop                とめる (できたファイルの場所を書く)
//   aivideo toggle              録画していなければはじめ、していればとめる
//   aivideo bar / aivideo panel aiwm が動かす (/etc/aiwm/config の item aivideo)
// 設定は ~/.config/ai.syui.os/video/config (1 行に「名前 値」): output (モニター。なければ 1 枚目)、fps (60)、rate (録画の Mbps、24)、
//   live_rate (配信の Mbps、12)、dir (できたものの置き場。~/Videos)、tmp (録っているあいだの置き場。/tmp: メモリなので速い)、
//   ca (配信先の証明書を確かめるもの。自分のサーバーに送るとき)
// 配信先は ~/.config/ai.syui.os/video/live: 1 行目に URL (rtmps://...)、2 行目に鍵。本人だけが読めるファイルにする (600)
//   鍵は、ffmpeg にもファイルから読ませる。プログラムの引数 (だれでも見える) や記録には出さない
// しくみ: aivideo run が、aivideo-enc (絵を重ねて H.264 に。glibc) と ffmpeg (入れものと AAC) をつないで、終わるまで見ている。
//   いまのようすは $XDG_RUNTIME_DIR/aivideo.state に。ほかの aivideo はそれを読む
#[path = "../lib/emoji.rs"]
mod emoji;
#[path = "../lib/glyph.rs"]
mod glyph;
#[path = "../lib/keys.rs"]
mod keys;
#[path = "../lib/panel.rs"]
mod panel;
#[path = "../../../user/src/lib/place.rs"]
mod place;
#[path = "../lib/text.rs"]
mod text;
#[path = "../lib/wl.rs"]
mod wl;

use panel::{Event, Panel, Rect};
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

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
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
        std::fs::write(&tmp, format!("mode {}\npid {}\nsince {}\nfile {}\nnote {}\n", self.mode, self.pid, self.since, line(&self.file), line(&self.note)))?;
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
        let t = now().saturating_sub(self.since);
        if t < 3600 { format!("{}:{:02}", t / 60, t % 60) } else { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) }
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
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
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
    let mut st = State { mode: "start".into(), pid: std::process::id() as i32, since: now(), ..State::default() };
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
    let local = Path::new("/opt/c/bin/ffmpeg");
    let mut ff = Command::new(std::env::var_os("AIVIDEO_FFMPEG").map(PathBuf::from).unwrap_or_else(|| if local.exists() { local.into() } else { "ffmpeg".into() }));
    ff.args(["-hide_banner", "-loglevel", "warning", "-f", "matroska", "-i", "pipe:0", "-map", "0", "-c:v", "copy", "-c:a", "aac", "-b:a", "192k"]);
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
        ff.args(["-movflags", "+hybrid_fragmented+delay_moov", "-video_track_timescale", &(fps * 1000).to_string(), "-y"]).arg(&tmp);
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
            st.since = now();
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
    let _ = st.save();
    let done = wait(&mut ff, 60) == Some(0);
    if live {
        // 読む側 (ffmpeg) がさきに終わったのなら、配信先のほうの理由
        return if done && ok { Ok(()) } else { Err(tail().unwrap_or_else(|| said.last.clone())) };
    }
    if !done {
        return Err(tail().unwrap_or_else(|| "ffmpeg failed".into()));
    }
    let to = keep(&tmp, &c.dir);
    match to {
        Ok(p) => st.file = p.display().to_string(),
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
                Event::Key(keys::KEY_ESC) => return Ok(()),
                Event::Key(keys::KEY_ENTER) => act = Some(rows[0].0).filter(|_| rows[0].3),
                _ => {}
            }
        }
        if ready[0] {
            watch.drain();
        }
        // はじめるときは、この窓を消してから (録画に入らないように)
        let own = |args: &[&str]| {
            let me = std::env::current_exe().map_err(|e| e.to_string())?;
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
        None | Some("status") => show(Ok(State::load())),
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
            eprintln!("usage: aivideo [status | start [OPTION...] | live [OPTION...] | stop | toggle]");
            exit(2);
        }
    }
}
