// aibox compose: compose.yml のサービスを、docker なしで動かす。読むのは compose.rs、1 つ 1 つを動かすのは aibox --image
//   up は前で動く見はり役 (-d でうしろへ)。depends_on の順に起こし、restart のとおりに起こしなおし、healthcheck をし、出力を
//   集める。SIGTERM (compose down) と Ctrl-C で、使うほうから順に止める。見はり役は、サービスごとに exec した aibox の親で、中継は
//   しない: サービスどうしはカーネルの口 (gate.rs の GATE_NET) でじかにつながる
//   置き場: ~/.local/share/ai.syui.os/compose/PROJECT (700) に
//     ctl          exec と restart の頼みを受ける口 (AF_UNIX の SOCK_DGRAM)
//     run          動いているあいだ見はり役が fcntl でロックする。その持ち主が見はり役 (room.rs と同じ)
//     state.json   ps が読むもの
//     NAME.log     サービスの出力 (時刻と行。logging の max-size と max-file で回す。前のものは .log.1 から)
//     NAME.hosts   中の /etc/hosts
//     volumes/     名前のついた volume
//   環境は、ほかの人にも見える引数でなく、memfd で渡す
use crate::compose::{self, Check, Health, R, Restart, Service, When};
use crate::{open_image, place, room};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: aibox compose [-f FILE]... [-p PROJECT] [--profile NAME]... COMMAND
       up [-d] [SERVICE]...            start (-d: in the background, once all have started)
       down                            stop
       restart [SERVICE]...            stop, and start again (as they were: for a changed file, down and up)
       ps                              the services and how they are
       exec [-T] SERVICE CMD [ARG]...  run a command in a running service (-T: no terminal)
       logs [-f] [-n LINES] [SERVICE]...
       config                          check the file, and print the aibox commands (without the values of the environment)";

/// 起こしなおすまでの間: はじめと、いちばん長く。これより長く動いていたら、はじめにもどす (docker と同じ)
const BACKOFF: (Duration, Duration, Duration) = (Duration::from_millis(100), Duration::from_secs(60), Duration::from_secs(10));
/// 1 行の長さ (これより長い行は切る)
const LINE: usize = 16 << 10;

fn os(what: &str) -> String {
    format!("{what}: {}", io::Error::last_os_error())
}

fn at<E: std::fmt::Display>(what: impl std::fmt::Display) -> impl FnOnce(E) -> String {
    move |e| format!("{what}: {e}")
}

pub fn main(args: &[String]) -> R<i32> {
    let mut o = compose::Options { files: vec![], project: None, profiles: vec![], data: place::data("compose"), only: vec![] };
    let mut it = args.iter();
    let cmd = loop {
        match it.next().map(String::as_str) {
            Some("-f" | "--file") => o.files.push(it.next().ok_or(USAGE)?.into()),
            Some("-p" | "--project-name") => o.project = Some(it.next().ok_or(USAGE)?.clone()),
            Some("--profile") => o.profiles.push(it.next().ok_or(USAGE)?.clone()),
            Some(c) if !c.starts_with('-') => break c,
            _ => return Err(USAGE.into()),
        }
    };
    let (mut detach, mut follow, mut tail) = (false, false, usize::MAX);
    let (mut plain, mut run) = (false, vec![]);
    while let Some(a) = it.next() {
        match (cmd, a.as_str()) {
            ("exec", "-T" | "--no-tty") if o.only.is_empty() => plain = true,
            ("exec", s) if !s.starts_with('-') => {
                o.only.push(s.into());
                run = it.by_ref().cloned().collect();
            }
            ("up", "-d" | "--detach") => detach = true,
            ("logs", "-f" | "--follow") => follow = true,
            ("logs", "-n" | "--tail") => tail = it.next().and_then(|n| n.parse().ok()).ok_or(USAGE)?,
            ("up" | "logs" | "restart", s) if !s.starts_with('-') => o.only.push(s.into()),
            _ => return Err(USAGE.into()),
        }
    }
    // logs は、名前のものだけ (要るものは足さない)
    let named = if matches!(cmd, "logs" | "exec" | "restart") { std::mem::take(&mut o.only) } else { vec![] };
    let p = compose::load(&o)?;
    let dir = o.data.join(&p.name);
    if let Some(n) = named.iter().find(|n| !p.services.iter().any(|s| s.name == **n)) {
        return Err(format!("{n}: no such service"));
    }
    match cmd {
        "up" => up(p, &dir, detach),
        "down" | "stop" => down(&p.name, &dir),
        "ps" => ps(&p.name, &dir),
        "exec" if !run.is_empty() => exec(&dir, &named[0], &run, plain),
        "restart" => {
            for s in p.services.iter().filter(|s| named.is_empty() || named.contains(&s.name)) {
                ask(&dir, &format!("R{}", s.name), &[])?;
            }
            Ok(0)
        }
        "logs" => logs(&dir, p.services.iter().map(|s| s.name.clone()).filter(|n| named.is_empty() || named.contains(n)).collect(), tail, follow),
        "config" => {
            for s in &p.services {
                let env: Vec<String> = s.env.iter().flat_map(|(k, _)| ["-e".into(), k.clone()]).collect();
                let all = s.args.iter().chain(&env).cloned().chain(["--image".into(), s.image.clone()]).chain(s.command.iter().cloned());
                println!("{}: aibox {}", s.name, all.map(|a| quote(&a)).collect::<Vec<_>>().join(" "));
            }
            Ok(0)
        }
        _ => Err(USAGE.into()),
    }
}

fn quote(a: &str) -> String {
    let safe = |b: u8| b.is_ascii_alphanumeric() || b"-_./:=,@%+".contains(&b);
    if !a.is_empty() && a.bytes().all(safe) { a.into() } else { format!("'{}'", a.replace('\'', "'\\''")) }
}

// ---- 見はり役がいるか ----

fn record(f: &File, cmd: i32) -> Option<libc::flock> {
    let mut l: libc::flock = unsafe { std::mem::zeroed() };
    l.l_type = libc::F_WRLCK as _;
    (unsafe { libc::fcntl(f.as_raw_fd(), cmd, &mut l) } == 0).then_some(l)
}

fn pid_of(dir: &Path) -> Option<i32> {
    let f = File::open(dir.join("run")).ok()?;
    record(&f, libc::F_GETLK).filter(|l| l.l_type == libc::F_WRLCK as i16 && l.l_pid > 1).map(|l| l.l_pid)
}

fn private(p: &Path) -> io::Result<File> {
    fs::OpenOptions::new().create(true).read(true).append(true).mode(0o600).open(p)
}

/// 見はり役の口 (dir/ctl)
fn ctl(dir: &Path) -> R<(OwnedFd, libc::sockaddr_un)> {
    let mut a: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    a.sun_family = libc::AF_UNIX as _;
    let p = dir.join("ctl");
    let p = p.as_os_str().as_encoded_bytes();
    if p.len() >= a.sun_path.len() {
        return Err("the path of the project is too long for a socket (-p NAME)".into());
    }
    a.sun_path.iter_mut().zip(p).for_each(|(d, s)| *d = *s as _);
    let s = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if s < 0 { Err(os("socket")) } else { Ok((unsafe { OwnedFd::from_raw_fd(s) }, a)) }
}

fn ask(dir: &Path, msg: &str, fds: &[i32]) -> R<()> {
    pid_of(dir).ok_or("not running")?;
    let (s, a) = ctl(dir)?;
    if crate::give(s.as_raw_fd(), Some(&a), msg.as_bytes(), fds) { Ok(()) } else { Err(os("ask")) }
}

/// 動いているサービスの中で cmd を動かし、同じ番号で終わる。端末なら、中のための新しい端末を作って、あいだを運ぶ (room.rs と同じ)
fn exec(dir: &Path, name: &str, cmd: &[String], plain: bool) -> R<i32> {
    let (tty, inner) = if plain { None } else { room::pty()? }.unzip();
    let sigs = room::Signals::new()?;
    let mut p = [0; 2];
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, p.as_mut_ptr()) } != 0 {
        return Err(os("socketpair"));
    }
    let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1])) };
    let io = |fd: i32| inner.as_ref().filter(|_| unsafe { libc::isatty(fd) } == 1).map_or(fd, |t| t.as_raw_fd());
    let term = if inner.is_some() { std::env::var("TERM").unwrap_or_default() } else { String::new() };
    ask(dir, &format!("x{name}\0{term}\0{}", cmd.join("\0")), &[io(0), io(1), io(2), theirs.as_raw_fd()])?;
    drop((inner, theirs));
    // 答えを待つ子 (Ctrl-C などで終われば口が閉じて、中のものも止まる)
    let child = unsafe { libc::fork() };
    if child == 0 {
        crate::unblock();
        let mut code = 0u8;
        let n = unsafe { libc::recv(ours.as_raw_fd(), (&raw mut code).cast(), 1, 0) };
        if n != 1 {
            eprintln!("aibox compose: {name} is not running (or it says init: false)");
        }
        std::process::exit(if n == 1 { code as i32 } else { 125 });
    }
    drop(ours);
    if child < 0 { Err(os("fork")) } else { Ok(crate::code_of(room::carry(child, &sigs, tty))) }
}

// ---- サービスのようす ----

#[derive(PartialEq, Clone, Copy)]
enum State {
    /// 要るものを待っている
    Waiting,
    Running { pid: i32, since: Instant },
    /// 起こしなおすのを待っている
    Again(Instant),
    /// 終わった (番号か 128 + シグナル)
    Done(i32),
}

#[derive(PartialEq, Clone, Copy)]
enum Beat {
    Starting,
    Healthy,
    Unhealthy,
}

struct Pulse {
    health: Health,
    beat: Beat,
    fails: u32,
    next: Instant,
    /// 聞いているあいだ: いつまで待つか、もうあきらめたか
    asked: Option<(Instant, bool)>,
}

struct Run {
    s: Service,
    door: OwnedFd,
    addr: Ipv4Addr,
    state: State,
    started: bool,
    restarts: u32,
    backoff: Duration,
    pulse: Option<Pulse>,
    probe: Option<OwnedFd>,
    out: Option<File>,
    line: Vec<u8>,
    log: Option<(File, u64)>,
    /// 止めるように言ったとき
    asked: Option<Instant>,
    /// 止まったら、すぐ起こす (restart)
    again: bool,
}

struct Project {
    name: String,
    dir: PathBuf,
    runs: Vec<Run>,
    epoch: Instant,
    /// 前の端末にも出力を出す
    show: bool,
    stopping: bool,
    failed: bool,
    dirty: bool,
}

fn note(s: &str) {
    eprintln!("aibox compose: {s}");
}

fn up(p: compose::Project, dir: &Path, detach: bool) -> R<i32> {
    if let Some(pid) = pid_of(dir) {
        return Err(format!("{} is already running (pid {pid}): aibox compose down, then up", p.name));
    }
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(at(dir.display()))?;
    // image を、なにかを起こす前にみな出しておく。healthcheck は、書いてなければ image のもの
    let mut runs = vec![];
    for (i, s) in p.services.into_iter().enumerate() {
        let (_, _, cfg, _) = open_image(&s.image, !s.build);
        let image = cfg["config"]["Healthcheck"].as_object().map(from_image);
        let h = match &s.check {
            Check::Off => None,
            Check::Image => image.map(|m| compose::health(&m)).transpose().map_err(at(format!("{}: healthcheck of the image", s.name)))?,
            Check::On(own) => {
                let mut m = image.unwrap_or_default();
                m.extend(own.clone());
                Some(compose::health(&m)?)
            }
        };
        let h = h.filter(|h| !h.test.is_empty());
        // 外のパスがなければディレクトリを作る (docker の短い書きかたと同じ)。読むだけのものは、なければ aibox が断る
        for h in s.made.iter().filter(|h| !h.exists()) {
            fs::create_dir_all(h).map_err(at(h.display()))?;
        }
        let door = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if door < 0 {
            return Err(os("socket"));
        }
        let now = Instant::now();
        runs.push(Run {
            door: unsafe { OwnedFd::from_raw_fd(door) },
            // docker の bridge のような番地 (172.18.0.2 から)
            addr: Ipv4Addr::from(0xac12_0002 + i as u32),
            state: State::Waiting,
            started: false,
            restarts: 0,
            backoff: BACKOFF.0,
            pulse: h.map(|health| Pulse { health, beat: Beat::Starting, fails: 0, next: now, asked: None }),
            probe: None,
            out: None,
            line: vec![],
            log: None,
            asked: None,
            again: false,
            s,
        });
    }
    for r in &runs {
        for (d, w) in &r.s.after {
            if *w == When::Healthy && runs.iter().any(|o| o.s.name == *d && o.pulse.is_none()) {
                return Err(format!("{}: depends_on {d}: service_healthy, but {d} has no healthcheck", r.s.name));
            }
        }
    }
    let ready = if detach { Some(background()?) } else { None };
    let mut p = Project { name: p.name, dir: dir.into(), runs, epoch: Instant::now(), show: !detach, stopping: false, failed: false, dirty: true };
    let run = private(&dir.join("run")).map_err(at("run"))?;
    if record(&run, libc::F_SETLK).is_none() {
        return Err(format!("{} is already running", p.name));
    }
    let hosts = p.hosts();
    for (r, h) in p.runs.iter().zip(hosts) {
        fs::write(dir.join(format!("{}.hosts", r.s.name)), h).map_err(at("hosts"))?;
    }
    let r = p.watch(ready);
    let _ = fs::remove_file(dir.join("state.json"));
    r
}

/// image の Healthcheck (時間は ns) を、compose の形に
fn from_image(m: &serde_json::Map<String, Value>) -> serde_json::Map<String, Value> {
    let name = |k: &str| {
        Some(match k {
            "Test" => "test",
            "Interval" => "interval",
            "Timeout" => "timeout",
            "StartPeriod" => "start_period",
            "StartInterval" => "start_interval",
            "Retries" => "retries",
            _ => return None,
        })
    };
    let value = |k: &str, v: &Value| match v {
        Value::Number(n) if k != "Retries" => json!(format!("{}us", n.as_u64().unwrap_or(0) / 1000)),
        Value::Number(n) => json!(n.to_string()),
        // [] は、ないのと同じ (NONE は health が断るので、これも)
        Value::Array(a) if a.first().is_none_or(|t| t == "NONE") => Value::Array(vec![]),
        v => v.clone(),
    };
    m.iter().filter(|(_, v)| v.as_u64() != Some(0)).filter_map(|(k, v)| Some((name(k)?.to_string(), value(k, v)))).collect()
}

/// うしろへ。親は、みな起こせたか、だめだったかを聞いてから終わる
fn background() -> R<File> {
    let mut p = [0; 2];
    if unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(os("pipe"));
    }
    let (mut r, w) = unsafe { (File::from_raw_fd(p[0]), File::from_raw_fd(p[1])) };
    match unsafe { libc::fork() } {
        0 => {
            drop(r);
            unsafe { libc::setsid() };
            Ok(w)
        }
        c if c > 0 => {
            drop(w);
            let mut s = String::new();
            let _ = r.read_to_string(&mut s);
            std::process::exit(if s == "ok" { 0 } else { 1 })
        }
        _ => Err(os("fork")),
    }
}

/// いま (UTC) を 2026-12-25T01:02:03.004Z に
fn stamp() -> String {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{}.{:03}Z", aikit_date::rfc3339(d.as_secs() as _).trim_end_matches('Z'), d.subsec_millis())
}

impl Run {
    fn running(&self) -> bool {
        matches!(self.state, State::Running { .. })
    }

    /// 1 行をログと端末へ
    fn put(&mut self, dir: &Path, wide: usize, show: bool, line: &[u8]) {
        if show {
            let mut o = io::stdout().lock();
            let _ = write!(o, "{:wide$} | ", self.s.name).and_then(|_| o.write_all(line)).and_then(|_| o.write_all(b"\n")).and_then(|_| o.flush());
        }
        let (max, files) = self.s.log;
        if max == 0 {
            return;
        }
        let path = |n: u32| dir.join(if n == 0 { format!("{}.log", self.s.name) } else { format!("{}.log.{n}", self.s.name) });
        if self.log.as_ref().is_some_and(|l| l.1 >= max) {
            self.log = None;
            for n in (1..files).rev() {
                let _ = fs::rename(path(n - 1), path(n));
            }
            let _ = fs::remove_file(path(0));
        }
        if self.log.is_none() {
            self.log = private(&path(0)).ok().map(|f| {
                let n = f.metadata().map_or(0, |m| m.len());
                (f, n)
            });
        }
        if let Some((f, n)) = &mut self.log {
            let l = [stamp().as_bytes(), b" ", line, b"\n"].concat();
            let _ = f.write_all(&l);
            *n += l.len() as u64;
        }
    }

    /// 出力を、あるだけ読む (end なら、終わりのない行も)
    fn drain(&mut self, dir: &Path, wide: usize, show: bool, end: bool) {
        let mut buf = [0u8; 8192];
        while let Some(o) = &mut self.out {
            match o.read(&mut buf) {
                Ok(0) => self.out = None,
                Ok(n) => self.line.extend(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
            while let Some(i) = self.line.iter().position(|&b| b == b'\n').or((self.line.len() >= LINE).then_some(LINE)) {
                let l: Vec<u8> = self.line.drain(..(i + 1).min(self.line.len())).collect();
                self.put(dir, wide, show, l.strip_suffix(b"\n").unwrap_or(&l));
            }
        }
        if end && !self.line.is_empty() {
            let l = std::mem::take(&mut self.line);
            self.put(dir, wide, show, &l);
        }
    }
}

impl Project {
    fn find(&self, n: &str) -> &Run {
        self.runs.iter().find(|r| r.s.name == n).unwrap()
    }

    /// 同じ network にいる、ほかのサービス
    fn peers<'a>(&'a self, r: &'a Run) -> impl Iterator<Item = &'a Run> {
        self.runs.iter().filter(|o| o.s.name != r.s.name && o.s.networks.iter().any(|n| r.s.networks.contains(n)))
    }

    fn hosts(&self) -> Vec<String> {
        let one = |r: &Run| {
            let mut h = "127.0.0.1 localhost\n::1 localhost\n".to_string();
            if !r.s.networks.is_empty() {
                h += &format!("{} {}\n", r.addr, r.s.names.join(" "));
            }
            self.peers(r).for_each(|o| h += &format!("{} {}\n", o.addr, o.s.names.join(" ")));
            r.s.hosts.iter().for_each(|(ip, n)| h += &format!("{ip} {n}\n"));
            h
        };
        self.runs.iter().map(one).collect()
    }

    fn start(&mut self, i: usize) -> R<()> {
        let r = &self.runs[i];
        let mut c = Command::new(place::me().map_err(at("aibox"))?);
        c.args(&r.s.args);
        let mut keep = vec![];
        if !r.s.networks.is_empty() {
            keep.push(r.door.as_raw_fd());
            c.args(["--door", &format!("{}:{}", r.door.as_raw_fd(), r.addr)]);
            for o in self.peers(r) {
                keep.push(o.door.as_raw_fd());
                c.args(["--peer", &format!("{}:{}", o.door.as_raw_fd(), o.addr)]);
            }
        }
        let env = unsafe { libc::memfd_create(c"env".as_ptr(), libc::MFD_CLOEXEC) };
        if env < 0 {
            return Err(os("memfd"));
        }
        let mut env = unsafe { File::from_raw_fd(env) };
        r.s.env.iter().try_for_each(|(k, v)| env.write_all(format!("{k}={v}\0").as_bytes())).and_then(|_| io::Seek::rewind(&mut env)).map_err(at("env"))?;
        keep.push(env.as_raw_fd());
        c.args(["--env-fd", &env.as_raw_fd().to_string(), "--hosts", &self.dir.join(format!("{}.hosts", r.s.name)).display().to_string()]);
        let mut probe = None;
        if r.pulse.is_some() || !r.s.bare {
            let mut p = [0; 2];
            if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, p.as_mut_ptr()) } != 0 {
                return Err(os("socketpair"));
            }
            let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1])) };
            keep.push(theirs.as_raw_fd());
            c.args(["--probe", &theirs.as_raw_fd().to_string()]);
            probe = Some((ours, theirs));
        }
        let mut p = [0; 2];
        if unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(os("pipe"));
        }
        let (out, w) = unsafe { (File::from_raw_fd(p[0]), File::from_raw_fd(p[1])) };
        unsafe { libc::fcntl(out.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        c.args(["--image", &r.s.image, "--"]).args(&r.s.command);
        c.env_remove("TERM").stdin(Stdio::null()).stdout(w.try_clone().map_err(at("pipe"))?).stderr(w);
        // 端末から離す (Ctrl-C は見はり役だけに)。止めているシグナルをほどき、渡す口だけ exec のあとも残す
        unsafe {
            c.pre_exec(move || {
                libc::setsid();
                crate::unblock();
                if keep.iter().any(|&f| libc::fcntl(f, libc::F_SETFD, 0) != 0) { Err(io::Error::last_os_error()) } else { Ok(()) }
            })
        };
        let child = c.spawn().map_err(at("aibox"))?;
        let now = Instant::now();
        let r = &mut self.runs[i];
        r.state = State::Running { pid: child.id() as i32, since: now };
        r.started = true;
        r.out = Some(out);
        r.probe = probe.map(|p| p.0);
        if let Some(p) = &mut r.pulse {
            let first = if p.health.start_period.is_zero() { p.health.interval } else { p.health.start_interval };
            (p.beat, p.fails, p.asked, p.next) = (Beat::Starting, 0, None, now + first);
        }
        self.dirty = true;
        if !self.show {
            return Ok(());
        }
        note(&format!("{} started", self.runs[i].s.name));
        Ok(())
    }

    /// 終わった子を片づけて、起こしなおすかを決める
    fn reap(&mut self) {
        let wide = self.wide();
        loop {
            let mut st = 0;
            let pid = unsafe { libc::waitpid(-1, &mut st, libc::WNOHANG) };
            if pid <= 0 {
                return;
            }
            let (dir, show, stopping) = (self.dir.clone(), self.show, self.stopping);
            let Some(r) = self.runs.iter_mut().find(|r| matches!(r.state, State::Running { pid: p, .. } if p == pid)) else { continue };
            let State::Running { since, .. } = r.state else { continue };
            r.drain(&dir, wide, show, true);
            (r.out, r.probe) = (None, None);
            let code = if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 + libc::WTERMSIG(st) };
            r.asked = None;
            let told = std::mem::take(&mut r.again);
            let again = match r.s.restart {
                _ if stopping => false,
                _ if told => true,
                Restart::Always => true,
                Restart::OnFailure(n) => code != 0 && (n == 0 || r.restarts < n),
                Restart::No => false,
            };
            if told || since.elapsed() >= BACKOFF.2 {
                r.backoff = BACKOFF.0;
            }
            r.state = if again { State::Again(Instant::now() + r.backoff) } else { State::Done(code) };
            let how = if again { format!(", starting again in {:?}", r.backoff) } else { String::new() };
            if again && !told {
                r.backoff = (r.backoff * 2).min(BACKOFF.1);
                r.restarts += 1;
            }
            let text = format!("exited with code {code}{how}");
            r.put(&dir, wide, false, format!("aibox compose: {text}").as_bytes());
            if show {
                note(&format!("{} {text}", r.s.name));
            }
            self.dirty = true;
        }
    }

    /// 要るものがそろったか。そろうことがなければ、わけ
    fn ready(&self, r: &Run) -> R<bool> {
        for (d, when) in &r.s.after {
            let o = self.find(d);
            let ok = match (when, o.state) {
                (When::Started, _) => o.started,
                (When::Healthy, State::Done(c)) => return Err(format!("{}: {d} exited with code {c}", r.s.name)),
                (When::Healthy, _) => o.running() && o.pulse.as_ref().is_some_and(|p| p.beat == Beat::Healthy),
                (When::Completed, State::Done(0)) => true,
                (When::Completed, State::Done(c)) => return Err(format!("{}: {d} exited with code {c}", r.s.name)),
                (When::Completed, _) => false,
            };
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn step(&mut self) {
        let now = Instant::now();
        for i in 0..self.runs.len() {
            let r = &self.runs[i];
            let go = match r.state {
                _ if self.stopping => false,
                State::Waiting => match self.ready(r) {
                    Ok(b) => b,
                    Err(e) => {
                        note(&format!("{e}; stopping"));
                        (self.stopping, self.failed) = (true, true);
                        false
                    }
                },
                State::Again(t) => t <= now,
                _ => false,
            };
            if go && let Err(e) = self.start(i) {
                note(&format!("{}: {e}; stopping", self.runs[i].s.name));
                (self.stopping, self.failed) = (true, true);
            }
            let r = &mut self.runs[i];
            if let (Some(p), Some(fd), State::Running { since, .. }) = (&mut r.pulse, &r.probe, r.state) {
                let send = |m: &[u8]| unsafe { libc::send(fd.as_raw_fd(), m.as_ptr().cast(), m.len(), libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT) } >= 0;
                match p.asked {
                    None if p.next <= now => {
                        if send(format!("r{}", p.health.test.join("\0")).as_bytes()) {
                            p.asked = Some((now + p.health.timeout, false));
                        } else {
                            p.next = now + p.health.interval;
                        }
                    }
                    Some((t, false)) if t <= now => {
                        send(b"k");
                        p.asked = Some((t, true));
                        self.dirty |= p.heard(false, since);
                    }
                    _ => {}
                }
            }
        }
        for i in 0..self.runs.len() {
            // 止めるもの (みなのときは、使うほうから先に)
            if self.stopping || self.runs[i].again {
                let r = &self.runs[i];
                let used = self.stopping && self.runs.iter().any(|o| o.running() && o.s.after.iter().any(|(d, _)| *d == r.s.name));
                let r = &mut self.runs[i];
                let State::Running { pid, .. } = r.state else {
                    if !matches!(r.state, State::Done(_)) {
                        r.state = State::Done(0);
                    }
                    continue;
                };
                match r.asked {
                    None if !used => {
                        unsafe { libc::kill(pid, libc::SIGTERM) };
                        r.asked = Some(now);
                    }
                    Some(t) if now >= t + r.s.grace => {
                        note(&format!("{}: did not stop in {:?}, killing", r.s.name, r.s.grace));
                        unsafe { libc::kill(pid, libc::SIGKILL) };
                        r.asked = Some(now);
                    }
                    _ => {}
                }
            }
        }
    }

    /// つぎにすることのあるとき
    fn next(&self) -> Option<Instant> {
        let one = |r: &Run| {
            let state = if let State::Again(t) = r.state { Some(t) } else { None };
            let beat = r.pulse.as_ref().filter(|_| r.probe.is_some()).and_then(|p| match p.asked {
                None => Some(p.next),
                Some((t, false)) => Some(t),
                _ => None,
            });
            let stop = r.asked.filter(|_| r.running()).map(|t| t + r.s.grace);
            [state, beat, stop].into_iter().flatten().min()
        };
        self.runs.iter().filter_map(one).min()
    }

    /// ctl に来た頼み: R サービス (起こしなおす)、x サービス TERM ARGV (中の 1 番に渡す。だめなら、口が閉じて分かる)
    fn told(&mut self, msg: &[u8], io: Vec<OwnedFd>) {
        let Some((kind, rest)) = msg.split_first() else { return };
        let (name, rest) = rest.split_at(rest.iter().position(|&b| b == 0).unwrap_or(rest.len()));
        let Some(r) = self.runs.iter_mut().find(|r| r.s.name.as_bytes() == name) else { return };
        match kind {
            b'R' if r.running() => r.again = true,
            b'R' if !self.stopping => r.state = State::Again(Instant::now()),
            b'x' if r.running() && io.len() == 4 && !rest.is_empty() => {
                if let Some(p) = &r.probe {
                    let fds: Vec<i32> = io.iter().map(|f| f.as_raw_fd()).collect();
                    crate::give(p.as_raw_fd(), None, &[b"x", &rest[1..]].concat(), &fds);
                }
            }
            _ => {}
        }
    }

    fn wide(&self) -> usize {
        self.runs.iter().map(|r| r.s.name.len()).max().unwrap_or(0)
    }

    /// ps が読むもの
    fn save(&mut self) {
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        let up = |t: Instant| t.duration_since(self.epoch).as_secs();
        let start = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() - self.epoch.elapsed().as_secs();
        let one = |r: &Run| {
            let (state, since) = match r.state {
                State::Waiting => ("waiting".into(), None),
                State::Running { since, .. } => ("running".into(), Some(start + up(since))),
                State::Again(_) => ("restarting".into(), None),
                State::Done(c) => (format!("exited ({c})"), None),
            };
            let beat = r.pulse.as_ref().filter(|_| r.running()).map(|p| match p.beat {
                Beat::Starting => "starting",
                Beat::Healthy => "healthy",
                Beat::Unhealthy => "unhealthy",
            });
            let ports: Vec<&String> = r.s.args.windows(2).filter(|w| w[0] == "-p").map(|w| &w[1]).collect();
            json!({ "name": r.s.name, "image": r.s.image, "state": state, "since": since, "health": beat, "restarts": r.restarts, "ports": ports })
        };
        let v = Value::Array(self.runs.iter().map(one).collect());
        let tmp = self.dir.join("state.tmp");
        if fs::write(&tmp, v.to_string()).is_ok() {
            let _ = fs::rename(&tmp, self.dir.join("state.json"));
        }
    }

    fn watch(&mut self, mut ready: Option<File>) -> R<i32> {
        let sigs = unsafe {
            let mut s: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut s);
            [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGCHLD].iter().for_each(|&x| _ = libc::sigaddset(&mut s, x));
            libc::sigprocmask(libc::SIG_BLOCK, &s, std::ptr::null_mut());
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            let f = libc::signalfd(-1, &s, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            if f < 0 {
                return Err(os("signalfd"));
            }
            OwnedFd::from_raw_fd(f)
        };
        // 前のものが残っていても、いまの見はり役はここだけ (run をロックしている)
        let _ = fs::remove_file(self.dir.join("ctl"));
        let ctl = ctl(&self.dir).and_then(|(s, a)| if unsafe { libc::bind(s.as_raw_fd(), (&raw const a).cast(), size_of_val(&a) as u32) } == 0 { Ok(s) } else { Err(os("ctl")) });
        let ctl = ctl.map_err(|e| note(&format!("no exec and restart: {e}"))).ok();
        let mut buf = vec![0u8; 1 << 16];
        let wide = self.wide();
        loop {
            self.reap();
            self.step();
            self.save();
            let over = self.runs.iter().all(|r| matches!(r.state, State::Done(_)));
            if (over || self.runs.iter().all(|r| r.started)) && !self.failed && let Some(mut w) = ready.take() {
                let _ = w.write_all(b"ok");
                // 呼んだ人の端末をはなす
                let null = fs::OpenOptions::new().read(true).write(true).open("/dev/null").map_err(at("/dev/null"))?;
                (0..3).for_each(|n| _ = unsafe { libc::dup2(null.as_raw_fd(), n) });
            }
            if over {
                return Ok(self.failed as i32);
            }
            // 起こしたばかりなら、つづけてもう一度 (それを待っているものがある)
            let mut fds = [sigs.as_raw_fd(), ctl.as_ref().map_or(-1, |c| c.as_raw_fd())].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).to_vec();
            for r in &self.runs {
                for fd in [r.out.as_ref().map(|o| o.as_raw_fd()), r.probe.as_ref().map(|p| p.as_raw_fd())] {
                    fds.push(libc::pollfd { fd: fd.unwrap_or(-1), events: libc::POLLIN, revents: 0 });
                }
            }
            let waiting = !self.stopping && self.runs.iter().any(|r| r.state == State::Waiting && self.ready(r) != Ok(false));
            let ms = if waiting { 0 } else { self.next().map_or(-1, |t| t.saturating_duration_since(Instant::now()).as_millis() as i32 + 1) };
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, ms) };
            let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
            let size = size_of_val(&info);
            while unsafe { libc::read(sigs.as_raw_fd(), (&raw mut info).cast(), size) } == size as isize {
                if info.ssi_signo as i32 != libc::SIGCHLD {
                    if self.stopping {
                        // もう一度言われたら、待たずに
                        self.runs.iter().for_each(|r| {
                            if let State::Running { pid, .. } = r.state {
                                unsafe { libc::kill(pid, libc::SIGKILL) };
                            }
                        });
                    } else if self.show {
                        note("stopping");
                    }
                    self.stopping = true;
                }
            }
            if fds[1].revents != 0 && let Ok((n, io)) = crate::take(fds[1].fd, &mut buf) {
                self.told(&buf[..n], io);
            }
            let (dir, show) = (self.dir.clone(), self.show);
            for (r, f) in self.runs.iter_mut().zip(fds[2..].chunks(2)) {
                if f[0].revents != 0 {
                    r.drain(&dir, wide, show, false);
                }
                if f[1].revents != 0 && let (Some(fd), State::Running { since, .. }) = (&r.probe, r.state) {
                    let mut code = 0u8;
                    let n = unsafe { libc::recv(fd.as_raw_fd(), (&raw mut code).cast(), 1, libc::MSG_DONTWAIT) };
                    if n == 1 && let Some(p) = &mut r.pulse && let Some((_, late)) = p.asked.take() {
                        if !late {
                            self.dirty |= p.heard(code == 0, since);
                        }
                    } else if n == 0 {
                        r.probe = None;
                    }
                }
            }
        }
    }
}

impl Pulse {
    /// 1 回の答え。ようすが変わったら true
    fn heard(&mut self, ok: bool, since: Instant) -> bool {
        let (old, early) = (self.beat, since.elapsed() < self.health.start_period);
        if ok {
            (self.beat, self.fails) = (Beat::Healthy, 0);
        } else if !(early && self.beat == Beat::Starting) {
            self.fails += 1;
            if self.fails >= self.health.retries {
                self.beat = Beat::Unhealthy;
            }
        }
        self.next = Instant::now() + if early && self.beat == Beat::Starting { self.health.start_interval } else { self.health.interval };
        self.beat != old
    }
}

// ---- ほかのコマンド ----

fn down(name: &str, dir: &Path) -> R<i32> {
    let Some(pid) = pid_of(dir) else {
        println!("{name} is not running");
        return Ok(0);
    };
    if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
        return Err(os("stop"));
    }
    while pid_of(dir) == Some(pid) {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(0)
}

fn ps(name: &str, dir: &Path) -> R<i32> {
    let v: Value = match pid_of(dir).and_then(|_| fs::read_to_string(dir.join("state.json")).ok()) {
        Some(s) => serde_json::from_str(&s).map_err(at("state.json"))?,
        None => {
            println!("{name} is not running");
            return Ok(1);
        }
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let mut rows = vec![["SERVICE", "STATE", "UP", "RESTARTS", "PORTS", "IMAGE"].map(String::from)];
    for s in v.as_array().into_iter().flatten() {
        let t = |k: &str| s[k].as_str().unwrap_or("").to_string();
        let up = s["since"].as_u64().map_or(String::new(), |t| {
            let s = now.saturating_sub(t);
            match s {
                0..60 => format!("{s}s"),
                60..3600 => format!("{}m", s / 60),
                3600..172800 => format!("{}h", s / 3600),
                _ => format!("{}d", s / 86400),
            }
        });
        let state = if s["health"].is_string() { format!("{} ({})", t("state"), t("health")) } else { t("state") };
        let ports: Vec<&str> = s["ports"].as_array().into_iter().flatten().filter_map(|p| p.as_str()).collect();
        rows.push([t("name"), state, up, s["restarts"].to_string(), ports.join(","), t("image")]);
    }
    let wide: Vec<usize> = (0..6).map(|i| rows.iter().map(|r| r[i].len()).max().unwrap_or(0)).collect();
    for r in rows {
        println!("{}", r.iter().zip(&wide).map(|(c, w)| format!("{c:w$}")).collect::<Vec<_>>().join("  ").trim_end());
    }
    Ok(0)
}

fn logs(dir: &Path, names: Vec<String>, tail: usize, follow: bool) -> R<i32> {
    let wide = names.iter().map(String::len).max().unwrap_or(0);
    let mut all: Vec<(String, usize)> = vec![];
    let mut open: Vec<Option<File>> = vec![];
    for (i, n) in names.iter().enumerate() {
        let mut lines = vec![];
        for k in (1..100).rev() {
            if let Ok(b) = fs::read(dir.join(format!("{n}.log.{k}"))) {
                lines.extend(String::from_utf8_lossy(&b).lines().map(String::from));
            }
        }
        let mut f = File::open(dir.join(format!("{n}.log"))).ok();
        let mut b = vec![];
        if let Some(f) = &mut f {
            let _ = f.read_to_end(&mut b);
        }
        lines.extend(String::from_utf8_lossy(&b).lines().map(String::from));
        let skip = lines.len().saturating_sub(tail);
        all.extend(lines.drain(skip..).map(|l| (l, i)));
        open.push(f);
    }
    // 行のはじめは時刻なので、そのままならべる
    all.sort_by(|a, b| a.0.split(' ').next().cmp(&b.0.split(' ').next()));
    let print = |l: &str, i: usize| writeln!(io::stdout(), "{:wide$} | {}", names[i], l.split_once(' ').map_or("", |x| x.1)).is_ok();
    if !all.iter().all(|(l, i)| print(l, *i)) {
        return Ok(0);
    }
    let mut left = vec![String::new(); names.len()];
    while follow {
        std::thread::sleep(Duration::from_millis(300));
        for (i, n) in names.iter().enumerate() {
            let mut b = vec![];
            if let Some(f) = &mut open[i] {
                let _ = f.read_to_end(&mut b);
            }
            // 回されたら、新しいほうへ
            use std::os::unix::fs::MetadataExt;
            let path = dir.join(format!("{n}.log"));
            let ino = |m: io::Result<fs::Metadata>| m.ok().map(|m| m.ino());
            if b.is_empty() && ino(fs::metadata(&path)) != open[i].as_ref().and_then(|f| ino(f.metadata())) {
                open[i] = File::open(&path).ok();
            }
            left[i] += &String::from_utf8_lossy(&b);
            while let Some(e) = left[i].find('\n') {
                let l: String = left[i].drain(..=e).collect();
                if !print(l.trim_end_matches('\n'), i) {
                    return Ok(0);
                }
            }
        }
    }
    Ok(0)
}
