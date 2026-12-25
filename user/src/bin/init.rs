// aios の init (pid 1): systemd のユニットファイルでサービスを起こし、見守る
//
//   /usr/lib/systemd/system, /etc/systemd/system の *.service を読み、
//   /etc/systemd/system/multi-user.target.wants にあるものを起動する。
//   systemctl とは /run/aiinit.sock で話す (unit::CTL)。
//   起きたこと (起動、サービスのはじまりと終わり、電源) は /var/log/init.log に残す (note)。読むのは aios log と aios why
#[path = "../lib/kmod.rs"]
mod kmod;
#[path = "../lib/logmark.rs"]
mod logmark;
#[path = "../lib/sysctl.rs"]
mod sysctl;
#[path = "../lib/unit.rs"]
mod unit;
#[path = "../lib/users.rs"]
mod users;

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unit::{Restart, Type, Unit};

#[derive(Clone, Copy, PartialEq)]
enum St {
    Inactive,
    /// oneshot を実行中
    Activating,
    Active,
    Failed,
}

struct Svc {
    unit: Unit,
    pid: Option<i32>,
    st: St,
    since: u64,
    exit: Option<i32>,
    restart_at: Option<Instant>,
    /// stop を頼まれた (再起動しない)
    stopping: bool,
    /// これまでに終わらなければ SIGKILL を送る
    kill_at: Option<Instant>,
    restarts: u32,
    /// 起こしたとき (動いていた長さを note に)
    began: Option<Instant>,
    /// 止めてと頼んだ人
    asked: String,
    /// 同じ終わりかたのくりかえし (1 つにまとめる)
    said: Option<Said>,
    /// ログのどこまでを、いつ見たか
    mark: logmark::Marker,
}

/// note に書いた終わりかたと、そのあと同じに終わって、まだ書いていない数。書くのは every ごと (1 分から、倍々で 1 時間まで)
struct Said {
    code: i32,
    last: Instant,
    wrote: Instant,
    more: u32,
    every: Duration,
}

impl Svc {
    fn new(unit: Unit) -> Svc {
        Svc {
            unit,
            pid: None,
            st: St::Inactive,
            since: now_secs(),
            exit: None,
            restart_at: None,
            stopping: false,
            kill_at: None,
            restarts: 0,
            began: None,
            asked: String::new(),
            said: None,
            mark: Default::default(),
        }
    }

    /// 前と同じ終わりかたのくりかえしなら、数えるだけ (true)。起きては落ちるサービスで、記録がいっぱいにならないように
    fn repeats(&mut self, code: i32) -> bool {
        let now = Instant::now();
        if let Some(d) = self.said.as_mut().filter(|d| d.code == code && now.duration_since(d.last) < Duration::from_secs(600)) {
            d.more += 1;
            d.last = now;
            return true;
        }
        self.flush();
        self.said = Some(Said { code, last: now, wrote: now, more: 0, every: Duration::from_secs(60) });
        false
    }

    /// 数えただけのものを書く
    fn flush(&mut self) {
        if let Some(d) = self.said.as_mut().filter(|d| d.more > 0) {
            note(json!({ "ev": "again", "unit": self.unit.name, "n": d.more }));
            d.more = 0;
            d.wrote = Instant::now();
            d.every = (d.every * 2).min(Duration::from_secs(3600));
        }
    }
}

/// プロセスを作れなかったときの、終わりかたの番号のかわり
const NO_START: i32 = i32::MIN;

/// 起きたことの記録 (1 行 1 つの JSON。形は ../lib/events.rs)。書けなくても、先へ進む
const EVENTS: &str = "/var/log/init.log";
const EVENTS_MAX: u64 = 1 << 20;

fn note(mut v: Value) {
    v["t"] = json!(now_secs());
    if fs::metadata(EVENTS).is_ok_and(|m| m.len() > EVENTS_MAX) {
        let _ = fs::rename(EVENTS, format!("{}.1", EVENTS));
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(EVENTS) {
        let _ = f.write_all(format!("{}\n", v).as_bytes());
    }
}

/// 起動した。書きかけで電源が切れた行があれば、そこで終わらせてから
fn note_boot() {
    if fs::read(EVENTS).is_ok_and(|b| b.last().is_some_and(|&c| c != b'\n'))
        && let Ok(mut f) = fs::OpenOptions::new().append(true).open(EVENTS)
    {
        let _ = f.write_all(b"\n");
    }
    let one = |p: &str| fs::read_to_string(p).unwrap_or_default().trim().to_string();
    note(json!({ "ev": "boot", "kernel": one("/proc/sys/kernel/osrelease"), "boot": one("/proc/sys/kernel/random/boot_id") }));
}

struct Init {
    svcs: BTreeMap<String, Svc>,
    /// これから起動する予定のもの (After= の相手が入っていたら先に起動する)
    pending: std::collections::BTreeSet<String>,
    /// 頼まれた電源の操作 (true は再起動): 返事を返してからする
    power: Option<bool>,
    /// 電源の操作を頼んだ人
    power_by: String,
    /// いま頼みをきいている相手 (空なら init が自分でしていること)。note の by
    asker: String,
    /// 止めてから、また起動するところ (restart)
    again: bool,
    /// 起動のときのものをみな起こした (note の up のあと)
    up: bool,
}

/// systemctl の頼みへの返事
enum Reply {
    /// 本文と終了コード
    Now(String, i32),
    /// このユニットが止まってから (true なら、また起動してから)
    Stopped(String, bool),
}

/// oneshot が終わるのを待つ長さ (TimeoutStartSec= がなければ、過ぎても止めずに、ほかのものの起動に進む)
const ONESHOT_WAIT: f64 = 90.0;

/// ユニットに書いてある秒 (infinity も)
fn secs(s: f64) -> Duration {
    Duration::try_from_secs_f64(s).unwrap_or(Duration::from_secs(1 << 32))
}

/// 子の pid が終わるのを、長くても limit だけ待つ。終わりの status (時間切れなら None)
fn wait_child(pid: i32, limit: Duration) -> Option<i32> {
    let end = Instant::now() + limit;
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
    let r = loop {
        let mut status = 0;
        match unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } {
            0 => {}
            // いない子 (もう刈り取った) は、終わったもの
            _ => break Some(status),
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break None;
        }
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // pidfd がなければ 10 ms ごとに見る
        let ms = if fd >= 0 { left.as_millis().clamp(1, 1000) } else { 10 };
        unsafe { libc::poll(&mut p, 1, ms as i32) };
    };
    if fd >= 0 {
        unsafe { libc::close(fd) };
    }
    r
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

const KEY_POWER: usize = 116;

/// 電源ボタン: KEY_POWER のある /dev/input/eventN (ACPI の Power Button と、キーボード) を開く (systemd-logind の
/// power-switch の装置。evdev は開いた fd ごとにイベントを読むので、デスクトップのキーを取りはしない)
fn power_keys() -> Vec<i32> {
    let mut v = Vec::new();
    let Ok(rd) = fs::read_dir("/dev/input") else { return v };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("event") {
            continue;
        }
        let p = cstr(&format!("/dev/input/{}", name));
        let fd = unsafe { libc::open(p.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 {
            continue;
        }
        // EVIOCGBIT(EV_KEY, 96)
        let mut bits = [0u8; 96];
        let req = (2u64 << 30) | ((bits.len() as u64) << 16) | ((b'E' as u64) << 8) | 0x21;
        let n = unsafe { libc::ioctl(fd, req as _, bits.as_mut_ptr()) };
        if n > 0 && bits[KEY_POWER / 8] & (1 << (KEY_POWER % 8)) != 0 {
            v.push(fd);
        } else {
            unsafe { libc::close(fd) };
        }
    }
    v
}

/// 電源ボタンを押したときにすること (/etc/systemd/logind.conf の HandlePowerKey。既定は poweroff)
fn power_key_action() -> String {
    let conf = fs::read_to_string("/etc/systemd/logind.conf").unwrap_or_default();
    let v = conf.lines().filter_map(|l| l.trim().strip_prefix("HandlePowerKey=")).last().unwrap_or("poweroff");
    v.trim().to_string()
}

fn find_exe(prog: &str) -> Option<String> {
    if prog.starts_with('/') {
        return Some(prog.to_string());
    }
    ["/usr/bin", "/bin"].iter().map(|d| format!("{}/{}", d, prog)).find(|p| fs::metadata(p).is_ok())
}

/// サービスのプロセスを作る
fn spawn(u: &Unit) -> Result<i32, String> {
    let exe = u.exec_start.first().and_then(|p| find_exe(p)).ok_or("ExecStart not found")?;
    let args: Vec<CString> = u.exec_start.iter().map(|a| cstr(a)).collect();
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    // /etc/profile と同じ (/opt/c/bin は [c] のパッケージ: aiwm の exec で firefox などを名前だけで動かせるように)
    env.insert("PATH".into(), "/usr/local/bin:/usr/bin:/bin:/opt/c/bin".into());
    env.insert("HOME".into(), "/root".into());
    env.insert("USER".into(), "root".into());
    env.insert("TERM".into(), "vt100".into());
    // User=: そのユーザーの HOME などと、/run/user/UID (XDG_RUNTIME_DIR)
    let mut who: Option<users::User> = None;
    if let Some(name) = &u.user {
        let mut usr = users::by_name(name).ok_or(format!("User={}: no such user", name))?;
        if let Some(g) = &u.group {
            usr.gid = users::groups().into_iter().find(|(n, _, _)| n == g).map(|(_, gid, _)| gid).ok_or(format!("Group={}: no such group", g))?;
        }
        users::make_home(&usr);
        let run = format!("/run/user/{}", usr.uid);
        let _ = fs::create_dir_all(&run);
        let c = cstr(&run);
        unsafe {
            libc::chown(c.as_ptr(), usr.uid, usr.gid);
            libc::chmod(c.as_ptr(), 0o700);
        }
        env.insert("HOME".into(), usr.home.clone());
        env.insert("USER".into(), usr.name.clone());
        env.insert("LOGNAME".into(), usr.name.clone());
        env.insert("SHELL".into(), usr.shell.clone());
        env.insert("XDG_RUNTIME_DIR".into(), run);
        who = Some(usr);
    }
    for (k, v) in &u.env {
        env.insert(k.clone(), v.clone());
    }
    let envs: Vec<CString> = env.iter().map(|(k, v)| cstr(&format!("{}={}", k, v))).collect();
    let log = format!("/var/log/{}.log", u.name);
    let (exe, log) = (cstr(&exe), cstr(&log));
    // WorkingDirectory=~ はホーム
    let workdir = match u.workdir.as_deref() {
        Some("~") => Some(cstr(env.get("HOME").map_or("/", |h| h.as_str()))),
        w => w.map(cstr),
    };
    let tty = u.tty;

    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err("fork failed".into());
    }
    if pid > 0 {
        return Ok(pid);
    }
    // 子
    unsafe {
        libc::setsid();
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        let (inp, out) = if tty {
            let c = libc::open(c"/dev/console".as_ptr(), libc::O_RDWR);
            (c, c)
        } else {
            let n = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
            let l = libc::open(log.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND, 0o644);
            (n, if l >= 0 { l } else { libc::open(c"/dev/console".as_ptr(), libc::O_WRONLY) })
        };
        libc::dup2(inp, 0);
        libc::dup2(out, 1);
        libc::dup2(out, 2);
        if inp > 2 {
            libc::close(inp);
        }
        if out > 2 && out != inp {
            libc::close(out);
        }
        if let Some(usr) = &who {
            if let Err(e) = users::become_user(usr) {
                eprintln!("init: {}", e);
                libc::_exit(217); // systemd の EXIT_USER
            }
        }
        if let Some(d) = &workdir {
            libc::chdir(d.as_ptr());
        }
        let mut argv: Vec<*const libc::c_char> = args.iter().map(|a| a.as_ptr()).collect();
        argv.push(std::ptr::null());
        let mut envp: Vec<*const libc::c_char> = envs.iter().map(|e| e.as_ptr()).collect();
        envp.push(std::ptr::null());
        libc::execve(exe.as_ptr(), argv.as_ptr(), envp.as_ptr());
        libc::_exit(203); // systemd の EXIT_EXEC
    }
}

impl Init {
    fn load() -> Init {
        let svcs = unit::load_all()
            .into_iter()
            .map(|(n, u)| (n, Svc::new(u)))
            .collect();
        Init { svcs, pending: Default::default(), power: None, power_by: String::new(), asker: String::new(), again: false, up: false }
    }

    /// name を起動する。依存 (Wants/Requires) も起動し、After にある oneshot は終わるまで待つ
    fn start(&mut self, name: &str, depth: u32) -> Result<(), String> {
        let Some(s) = self.svcs.get(name) else { return Err(format!("Unit {} not found.", name)) };
        if matches!(s.st, St::Active | St::Activating) || depth > 16 {
            return Ok(());
        }
        if s.unit.masked {
            return Err(format!("Failed to start {}: Unit is masked (systemctl unmask).", name));
        }
        let u = s.unit.clone();
        self.pending.remove(name);
        // ConditionPathExists= と ConditionPathExistsGlob=: 合わなければ起動しないで飛ばす (失敗ではない)
        if let Some(p) = unit::unmet(&u.conds, unit::exists) {
            println!("init: {}: skipped (ConditionPathExists={})", name, p);
            return Ok(());
        }
        for a in &u.after {
            if self.pending.contains(a) {
                let _ = self.start(a, depth + 1);
            }
        }
        for d in &u.wants {
            if self.svcs.contains_key(d) {
                let _ = self.start(d, depth + 1);
            }
        }
        for a in &u.after {
            self.wait_oneshot(a);
        }
        let s = self.svcs.get_mut(name).unwrap();
        // 書きはじめる前の大きさを見ておく (はじめての行の時刻もわかるように)
        s.mark.look(name);
        s.stopping = false;
        s.kill_at = None;
        s.restart_at = None;
        match spawn(&u) {
            Ok(pid) => {
                s.pid = Some(pid);
                s.st = if u.typ == Type::Oneshot { St::Activating } else { St::Active };
                s.since = now_secs();
                s.exit = None;
                s.began = Some(Instant::now());
                // (起動のときのものは note の up にまとめて、自分で起こしなおすものは、終わったときの again で)
                if !self.asker.is_empty() {
                    s.flush();
                    s.said = None;
                    note(json!({ "ev": "start", "unit": name, "by": self.asker, "restart": self.again }));
                }
                Ok(())
            }
            Err(e) => {
                s.st = St::Failed;
                // プロセスを作れなかった (メモリや数が足りない) だけなら、あとでまた
                if u.restart != Restart::No {
                    s.restart_at = Some(Instant::now() + secs(u.restart_sec.max(1.0)));
                }
                if !s.repeats(NO_START) {
                    note(json!({ "ev": "error", "unit": name, "what": e, "by": self.asker }));
                }
                Err(format!("{}: {}", name, e))
            }
        }
    }

    /// name が実行中の oneshot なら終わるまで待つ。ずっと終わらないものがあっても、ほかのもの (getty など) は起動できるように
    fn wait_oneshot(&mut self, name: &str) {
        let Some((pid, limit)) = self.svcs.get(name).filter(|s| s.st == St::Activating).and_then(|s| Some((s.pid?, s.unit.start_sec))) else { return };
        let mut status = wait_child(pid, secs(limit.unwrap_or(ONESHOT_WAIT)));
        if status.is_none() && limit.is_some() {
            println!("init: {}: start operation timed out. Terminating.", name);
            for (sig, wait) in [(libc::SIGTERM, 5), (libc::SIGKILL, 5)] {
                unsafe { libc::kill(pid, sig) };
                status = wait_child(pid, Duration::from_secs(wait));
                if status.is_some() {
                    break;
                }
            }
        }
        match status {
            Some(status) => self.exited(pid, status),
            None => println!("init: {}: still starting: going on without it", name),
        }
    }

    /// 止めはじめる: SIGTERM を送るだけで、待たない (init が待つと、電源ボタンもほかの頼みも止まる)。終わらなければ
    /// tick が SIGKILL を送る。まだ動いていれば true
    fn stop(&mut self, name: &str) -> Result<bool, String> {
        let s = self.svcs.get_mut(name).ok_or(format!("Unit {} not found.", name))?;
        s.stopping = true;
        s.restart_at = None;
        s.asked = self.asker.clone();
        if let Some(pid) = s.pid {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            // ログインのシェルは SIGTERM では終わらない
            if s.unit.tty {
                unsafe { libc::kill(pid, libc::SIGHUP) };
            }
            s.kill_at.get_or_insert(Instant::now() + secs(s.unit.stop_sec));
            return Ok(true);
        }
        if s.st != St::Failed {
            s.st = St::Inactive;
        }
        Ok(false)
    }

    fn running(&self, name: &str) -> bool {
        self.svcs.get(name).is_some_and(|s| s.pid.is_some())
    }

    /// 子が終わった
    fn exited(&mut self, pid: i32, status: i32) {
        let Some(s) = self.svcs.values_mut().find(|s| s.pid == Some(pid)) else { return };
        let code = if libc::WIFSIGNALED(status) { 128 + libc::WTERMSIG(status) } else { libc::WEXITSTATUS(status) };
        s.pid = None;
        s.kill_at = None;
        s.exit = Some(code);
        s.since = now_secs();
        let ok = code == 0 || s.unit.ignore_failure;
        s.st = match (s.unit.typ, ok) {
            _ if s.stopping => St::Inactive,
            (Type::Oneshot, true) => St::Active, // oneshot は終わっても active (RemainAfterExit 相当)
            (_, true) => St::Inactive,
            (_, false) => St::Failed,
        };
        let again = !s.stopping
            && !s.unit.restart_prevent.contains(&code)
            && match s.unit.restart {
                Restart::Always => true,
                Restart::OnFailure => !ok,
                Restart::No => false,
            };
        if again {
            s.restarts += 1;
            s.restart_at = Some(Instant::now() + secs(s.unit.restart_sec));
        }
        // 起動のときの oneshot がうまく終わったのは、up にある
        let quiet = !self.up && ok && s.unit.typ == Type::Oneshot;
        if !quiet && (s.stopping || !s.repeats(code)) {
            s.flush();
            let how = if s.stopping { "stopped" } else if ok { "done" } else { "failed" };
            let mut v = json!({ "ev": "exit", "unit": s.unit.name, "how": how, "code": code, "ran": s.began.map_or(0, |b| b.elapsed().as_secs()), "again": again });
            if libc::WIFSIGNALED(status) {
                v["sig"] = json!(libc::WTERMSIG(status));
            }
            if s.stopping {
                v["by"] = json!(s.asked);
            }
            note(v);
        }
    }

    /// サービスのログが、いつ、どこまで書かれたか (lib/logmark.rs)
    fn look(&mut self) {
        for (n, s) in self.svcs.iter_mut().filter(|(_, s)| !s.unit.tty) {
            s.mark.look(n);
        }
    }

    fn tick(&mut self) {
        for (n, s) in self.svcs.iter_mut() {
            if let (Some(pid), Some(t)) = (s.pid, s.kill_at)
                && t <= Instant::now()
            {
                println!("init: {}: did not stop in {} s: killing it", n, s.unit.stop_sec);
                unsafe { libc::kill(pid, libc::SIGKILL) };
                s.kill_at = Some(Instant::now() + Duration::from_secs(5));
            }
            if s.said.as_ref().is_some_and(|d| d.more > 0 && d.wrote.elapsed() >= d.every) {
                s.flush();
            }
        }
        let due: Vec<String> = self.svcs.iter().filter(|(_, s)| s.restart_at.is_some_and(|t| t <= Instant::now())).map(|(n, _)| n.clone()).collect();
        for n in due {
            let _ = self.start(&n, 0);
        }
    }

    fn state_str(s: &Svc) -> String {
        if s.stopping && s.pid.is_some() {
            return "deactivating (stop-sigterm)".into();
        }
        let sub = match (s.st, s.pid) {
            (St::Active, Some(_)) => "running",
            (St::Active, None) => "exited",
            (St::Activating, _) => "start",
            (St::Failed, _) => "failed",
            (St::Inactive, _) => "dead",
        };
        let st = match s.st {
            St::Inactive => "inactive",
            St::Activating => "activating",
            St::Active => "active",
            St::Failed => "failed",
        };
        format!("{} ({})", st, sub)
    }

    fn status(&self, name: &str) -> String {
        let Some(s) = self.svcs.get(name) else { return format!("Unit {} could not be found.\n", name) };
        let enabled = if unit::enabled().iter().any(|e| e == name) { "enabled" } else { "disabled" };
        let mut o = format!("{} {} - {}\n", if s.st == St::Active { "●" } else { "○" }, name, s.unit.description);
        o += &format!("     Loaded: loaded ({}; {})\n", s.unit.path, enabled);
        o += &format!("     Active: {} since {}\n", Init::state_str(s), unit::fmt_time(s.since));
        if let Some(pid) = s.pid {
            o += &format!("   Main PID: {} ({})\n", pid, s.unit.exec_start.first().map_or("", |p| p.rsplit('/').next().unwrap_or(p)));
        } else if let Some(code) = s.exit {
            o += &format!("       Exit: status={}\n", code);
        }
        if s.restarts > 0 {
            o += &format!("   Restarts: {}\n", s.restarts);
        }
        if let Some(log) = log_end(name) {
            let lines: Vec<&str> = log.lines().collect();
            if !lines.is_empty() {
                o += "\n";
                for l in &lines[lines.len().saturating_sub(5)..] {
                    o += &format!("{}\n", l);
                }
            }
        }
        o
    }

    fn list(&self) -> String {
        let mut o = format!("{:<28} {:<10} {:<10} {}\n", "UNIT", "ACTIVE", "SUB", "DESCRIPTION");
        for (n, s) in &self.svcs {
            let full = Init::state_str(s);
            let (a, sub) = full.split_once(' ').unwrap_or((&full, ""));
            o += &format!("{:<28} {:<10} {:<10} {}\n", n, a, sub.trim_matches(['(', ')']), s.unit.description);
        }
        o
    }

    /// systemctl からの 1 行 "cmd unit" を、uid の人が。電源を切るものは、返事を返してから (power)
    fn command(&mut self, line: &str, uid: u32) -> Reply {
        let mut w = line.split_whitespace();
        let (cmd, arg) = (w.next().unwrap_or(""), w.next().map(unit::full_name).unwrap_or_default());
        if uid == 0 && matches!(cmd, "stop" | "restart") {
            let again = cmd == "restart";
            return match self.stop(&arg) {
                Ok(true) => Reply::Stopped(arg, again),
                Ok(false) if again => self.finish(&arg, true),
                Ok(false) => Reply::Now(String::new(), 0),
                Err(e) => Reply::Now(format!("{}\n", e), 1),
            };
        }
        let (out, code) = self.answer(line, uid);
        Reply::Now(out, code)
    }

    /// 止まったあと (again なら、また起動する)
    fn finish(&mut self, name: &str, again: bool) -> Reply {
        self.again = again;
        let (out, code) = if again { res(self.start(name, 0)) } else { (String::new(), 0) };
        self.again = false;
        Reply::Now(out, code)
    }

    /// stop と restart のほかの頼み: (本文, 終了コード)
    fn answer(&mut self, line: &str, uid: u32) -> (String, i32) {
        let mut w = line.split_whitespace();
        let (cmd, arg) = (w.next().unwrap_or(""), w.next().map(unit::full_name).unwrap_or_default());
        // 変える操作は root だけ
        let read_only = matches!(cmd, "status" | "is-active" | "list-units");
        if !read_only && uid != 0 {
            return ("Access denied (run as root).\n".into(), 4);
        }
        match cmd {
            "start" => res(self.start(&arg, 0)),
            "status" => {
                let known = self.svcs.contains_key(&arg);
                let active = self.svcs.get(&arg).is_some_and(|s| s.st == St::Active);
                (self.status(&arg), if !known { 4 } else if active { 0 } else { 3 })
            }
            "is-active" => {
                let s = self.svcs.get(&arg).map_or("inactive".to_string(), |s| Init::state_str(s));
                let st = s.split(' ').next().unwrap_or("").to_string();
                (st.clone() + "\n", if st == "active" { 0 } else { 3 })
            }
            "list-units" => (self.list(), 0),
            // failed を忘れる ("-" ならみな)
            "reset-failed" => {
                let all = arg == unit::full_name("-");
                if !all && !self.svcs.contains_key(&arg) {
                    return (format!("Unit {} not loaded.\n", arg), 1);
                }
                for (_, s) in self.svcs.iter_mut().filter(|(n, s)| (all || **n == arg) && s.st == St::Failed && s.restart_at.is_none()) {
                    s.st = St::Inactive;
                    s.restarts = 0;
                }
                (String::new(), 0)
            }
            "daemon-reload" => {
                let fresh = unit::load_all();
                for (n, u) in fresh {
                    match self.svcs.get_mut(&n) {
                        Some(s) => s.unit = u,
                        None => {
                            self.svcs.insert(n, Svc::new(u));
                        }
                    }
                }
                (String::new(), 0)
            }
            "poweroff" | "reboot" | "halt" => {
                self.power = Some(cmd == "reboot");
                self.power_by = self.asker.clone();
                (String::new(), 0)
            }
            _ => (format!("Unknown command {}\n", cmd), 1),
        }
    }

    /// by は頼んだ人 (か、電源ボタン)
    fn shutdown(&mut self, reboot: bool, by: &str) -> ! {
        println!("aios: stopping services");
        self.svcs.values_mut().for_each(Svc::flush);
        note(json!({ "ev": "shutdown", "reboot": reboot, "by": by }));
        end_all();
        self.look();
        unsafe {
            libc::sync();
            libc::reboot(if reboot { libc::RB_AUTOBOOT } else { libc::RB_POWER_OFF });
        }
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

/// プロセスをみな終わらせる (systemd-shutdown の broadcast_signal と同じに): SIGTERM と、端末のあるものには SIGHUP も (シェルは
/// SIGTERM では終わらない)。待っても終わらないものは SIGKILL で。ファイルを書き終えて閉じ、装置 (GPU) も放してから電源を切れる
fn end_all() {
    const WAIT: Duration = Duration::from_secs(5);
    for sig in [libc::SIGTERM, libc::SIGKILL] {
        unsafe { libc::kill(-1, sig) };
        if sig == libc::SIGTERM {
            for pid in with_tty() {
                unsafe { libc::kill(pid, libc::SIGHUP) };
            }
        }
        // 親をなくしたものは init の子になるので、子がいなくなれば (ECHILD)、もうだれもいない
        let end = Instant::now() + WAIT;
        while Instant::now() < end {
            match unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } {
                0 => std::thread::sleep(Duration::from_millis(10)),
                p if p < 0 => return,
                _ => {}
            }
        }
    }
    println!("aios: some processes do not end");
}

/// 端末のあるプロセス (/proc/PID/stat の 7 番目 tty_nr が 0 でないもの)。init は入れない
fn with_tty() -> Vec<i32> {
    let tty = |pid: &i32| {
        let stat = fs::read_to_string(format!("/proc/{}/stat", pid)).unwrap_or_default();
        stat.rsplit_once(')').and_then(|(_, s)| s.split_whitespace().nth(4)).is_some_and(|t| t != "0")
    };
    let pids = fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok());
    pids.filter(|&p| p != 1).filter(tty).collect()
}

/// サービスのログの終わりの 8 KiB (大きなログを、init がまるごと読まないように)
fn log_end(name: &str) -> Option<String> {
    let mut f = fs::File::open(logmark::log_path(name)).ok()?;
    let len = f.metadata().ok()?.len();
    io::Seek::seek(&mut f, io::SeekFrom::Start(len.saturating_sub(8192))).ok()?;
    let mut b = vec![];
    f.read_to_end(&mut b).ok()?;
    let text = String::from_utf8_lossy(&b).into_owned();
    // 途中から読んだなら、はじめの行は切れている
    Some(if len > 8192 { text.split_once('\n').map_or(String::new(), |x| x.1.into()) } else { text })
}

fn res(r: Result<(), String>) -> (String, i32) {
    match r {
        Ok(()) => (String::new(), 0),
        Err(e) => (format!("{}\n", e), 1),
    }
}

/// systemctl の口につないできた人
struct Client {
    c: UnixStream,
    uid: u32,
    pid: i32,
    buf: Vec<u8>,
    since: Instant,
    /// 頼まれたユニットが止まるのを待っている (名前と、また起動するか)
    job: Option<(String, bool)>,
}

/// systemctl の口。init は 1 本の流れなので、だれのことも待たない (頼みを書かない人は TIMEOUT でやめる)
struct Door {
    l: Option<UnixListener>,
    clients: Vec<Client>,
}

impl Door {
    const TIMEOUT: Duration = Duration::from_secs(5);
    /// root でない人が同時につなげる数 (こえたら、つないだところで切る。root の頼みは止めない)
    const OTHERS: usize = 32;
    const LINE: usize = 4096;

    fn open() -> Door {
        let _ = fs::remove_file(unit::CTL);
        let l = UnixListener::bind(unit::CTL).and_then(|l| {
            // だれでもつなげる (できることは相手によって決める: command)
            fs::set_permissions(unit::CTL, std::os::unix::fs::PermissionsExt::from_mode(0o666))?;
            l.set_nonblocking(true)?;
            Ok(l)
        });
        if let Err(e) = &l {
            println!("init: {}: {}", unit::CTL, e);
        }
        Door { l: l.ok(), clients: Vec::new() }
    }

    fn fds(&self) -> impl Iterator<Item = i32> {
        self.l.iter().map(|l| l.as_raw_fd()).chain(self.clients.iter().filter(|c| c.job.is_none()).map(|c| c.c.as_raw_fd()))
    }

    /// 止まるのを待っている人がいる
    fn waiting(&self) -> bool {
        self.clients.iter().any(|c| c.job.is_some())
    }

    /// 新しい人を入れて、行のそろった人の頼みをきく
    fn serve(&mut self, init: &mut Init) {
        while let Some((c, _)) = self.l.as_ref().and_then(|l| l.accept().ok()) {
            let Some((uid, pid)) = peer(&c) else { continue };
            let full = uid != 0 && self.clients.iter().filter(|c| c.uid != 0).count() >= Self::OTHERS;
            if !full && c.set_nonblocking(true).is_ok() {
                self.clients.push(Client { c, uid, pid, buf: Vec::new(), since: Instant::now(), job: None });
            }
        }
        self.clients.retain_mut(|c| {
            if let Some((name, again)) = &c.job {
                if init.running(name) {
                    return true;
                }
                init.asker = init.svcs.get(name).map(|s| s.asked.clone()).unwrap_or_default();
                let r = init.finish(name, *again);
                init.asker.clear();
                if let Reply::Now(out, code) = r {
                    let _ = c.c.write_all(format!("{}\n{}", code, out).as_bytes());
                }
                return false;
            }
            let mut b = [0u8; Self::LINE];
            match c.c.read(&mut b) {
                Ok(n) if n > 0 => c.buf.extend_from_slice(&b[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                _ => return false,
            }
            let Some(i) = c.buf.iter().position(|&b| b == b'\n') else {
                return c.buf.len() < Self::LINE && c.since.elapsed() < Self::TIMEOUT;
            };
            let line = String::from_utf8_lossy(&c.buf[..i]).into_owned();
            init.asker = who(c.uid, c.pid);
            let r = init.command(&line, c.uid);
            init.asker.clear();
            let (out, code) = match r {
                Reply::Now(out, code) => (out, code),
                Reply::Stopped(name, again) => {
                    c.job = Some((name, again));
                    return true;
                }
            };
            // 1 行目に終了コード、そのあとに本文。ソケットの箱に入るだけ書く (読まない人を待たない)
            let _ = c.c.write_all(format!("{}\n{}", code, out).as_bytes());
            false
        });
    }
}

/// 頼んだ人の名前。sudo や aiosd ごしの root なら、その向こうの人 (環境の AIPKG_BY か SUDO_USER。書けるのは root だけ)
fn who(uid: u32, pid: i32) -> String {
    if uid == 0 {
        let env = fs::read(format!("/proc/{}/environ", pid)).unwrap_or_default();
        for k in ["AIPKG_BY=", "SUDO_USER="] {
            if let Some(v) = env.split(|&b| b == 0).find_map(|e| e.strip_prefix(k.as_bytes())).filter(|v| !v.is_empty()) {
                return String::from_utf8_lossy(v).into_owned();
            }
        }
    }
    users::by_uid(uid).map_or_else(|| uid.to_string(), |u| u.name)
}

/// つないだ人の uid と pid (SO_PEERCRED)
fn peer(c: &UnixStream) -> Option<(u32, i32)> {
    let mut cr: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(c.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cr as *mut _ as *mut libc::c_void, &mut len) };
    (r == 0).then_some((cr.uid, cr.pid))
}

/// RTC がその土地の時刻なら (/etc/adjtime の 3 行めが LOCAL: Windows といっしょに使う PC)、カーネルの時計を UTC に直す。
/// ちがえば 0 を渡して、あとのだれかの tz で時計がずれないようにする (systemd の initialize_clock と同じ)
fn local_rtc() {
    let local = fs::read_to_string("/etc/adjtime").is_ok_and(|s| s.lines().nth(2).is_some_and(|l| l.trim() == "LOCAL"));
    let mut west = 0;
    if local {
        unsafe {
            let now = libc::time(std::ptr::null_mut());
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&now, &mut tm);
            west = -(tm.tm_gmtoff / 60) as i32;
        }
    }
    let tz = [west, 0];
    if unsafe { libc::syscall(libc::SYS_settimeofday, 0usize, tz.as_ptr()) } != 0 {
        println!("init: the time zone: {}", io::Error::last_os_error());
    } else if local {
        println!("init: the RTC is in local time, {} minutes from UTC", -west);
    }
}

fn main() {
    if std::process::id() != 1 {
        eprintln!("init: must be run as pid 1");
        std::process::exit(1);
    }
    // 開けるファイルの数: systemd の DefaultLimitNOFILE と同じ 1024:524288 (カーネルのはじめは Linux と同じ 1024:4096。
    // 多く開くもの (Go のランタイムなど) はソフトをハードまで上げる)。サービスもログインもこれを受けつぐ
    let nofile = libc::rlimit { rlim_cur: 1024, rlim_max: 524288 };
    unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &nofile) };
    // ホスト名: /etc/hostname をカーネルに (uname の nodename。aios apply の host.name も変える)
    if let Ok(h) = std::fs::read_to_string("/etc/hostname") {
        let h = h.trim();
        if !h.is_empty() {
            unsafe { libc::sethostname(h.as_ptr() as *const libc::c_char, h.len()) };
        }
    }
    local_rtc();
    note_boot();
    // モジュール: /etc/modules-load.d/*.conf に書いてあるドライバを起こす (systemd-modules-load と同じ)
    for m in kmod::boot_list() {
        match kmod::load(&m) {
            Ok(()) => println!("init: module {}", m),
            Err(e) => println!("init: module {}: {}", m, e),
        }
    }
    // カーネルの値: /etc/sysctl.conf と /etc/sysctl.d/*.conf を /proc/sys に (systemd-sysctl と同じ)
    for f in sysctl::boot_files() {
        for e in sysctl::apply_file(&f) {
            println!("init: sysctl: {}", e);
        }
    }
    let mut init = Init::load();
    let enabled = unit::enabled();
    println!("aios init: {} units, {} enabled", init.svcs.len(), enabled.len());
    init.pending = enabled.iter().cloned().collect();
    // Before=sysinit.target のもの (AppArmor のプロファイルを読む apparmor.service など) を先に。oneshot は終わるまで待つ
    let (early, rest): (Vec<String>, Vec<String>) = enabled.iter().cloned().partition(|n| init.svcs.get(n).is_some_and(|s| unit::early(&s.unit)));
    for n in &early {
        if let Err(e) = init.start(n, 0) {
            println!("init: {}", e);
        }
        init.wait_oneshot(n);
    }
    for n in &rest {
        if let Err(e) = init.start(n, 0) {
            println!("init: {}", e);
        }
    }

    let up: Vec<&String> = init.svcs.iter().filter(|(_, s)| matches!(s.st, St::Active | St::Activating)).map(|(n, _)| n).collect();
    note(json!({ "ev": "up", "units": up }));
    init.up = true;

    let mut door = Door::open();
    init.look();
    let mut looked = Instant::now();
    // 電源ボタン (systemd-logind の HandlePowerKey)
    let keys = power_keys();
    loop {
        let pfd = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let mut pfds: Vec<libc::pollfd> = keys.iter().copied().chain(door.fds()).map(pfd).collect();
        unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as _, if door.waiting() { 10 } else { 100 }) };
        door.serve(&mut init);
        if let Some(reboot) = init.power {
            let by = init.power_by.clone();
            init.shutdown(reboot, &by);
        }
        for p in pfds[..keys.len()].iter().filter(|p| p.revents & libc::POLLIN != 0) {
            // struct input_event (24 バイト): type (16)、code (18)、value (20)
            let mut b = [0u8; 24 * 16];
            let k = unsafe { libc::read(p.fd, b.as_mut_ptr() as *mut _, b.len()) };
            let ev = |e: &[u8]| (u16::from_ne_bytes([e[16], e[17]]), u16::from_ne_bytes([e[18], e[19]]), i32::from_ne_bytes([e[20], e[21], e[22], e[23]]));
            let pressed = b[..k.max(0) as usize].chunks_exact(24).map(ev).any(|e| e == (1, KEY_POWER as u16, 1));
            if pressed {
                let act = power_key_action();
                println!("init: power key pressed ({})", act);
                match act.as_str() {
                    "poweroff" | "reboot" | "halt" => init.shutdown(act == "reboot", "the power button"),
                    _ => {}
                }
            }
        }
        // 終わった子 (サービスも、親をなくした子も) を刈り取る
        loop {
            let mut status = 0;
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if pid <= 0 {
                break;
            }
            init.exited(pid, status);
        }
        init.tick();
        if looked.elapsed() >= Duration::from_secs(1) {
            looked = Instant::now();
            init.look();
        }
        let _ = std::io::stdout().flush();
    }
}
