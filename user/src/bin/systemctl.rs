// systemctl: init (pid 1) にサービスの操作を頼む。オプションと終わりの番号は systemd のものと同じで、aios にないものは、だまって
// ちがうことをせずに、ないと言う (doc/tools.md の「サービス」)
//   poweroff / reboot / halt / shutdown という名前なら電源を、service という名前なら service NAME CMD を
#[path = "../lib/crash.rs"]
#[allow(dead_code)]
mod crash;
#[path = "../lib/events.rs"]
mod events;
#[path = "../lib/initctl.rs"]
mod initctl;
#[path = "../lib/klog.rs"]
mod klog;
#[path = "../lib/opts.rs"]
mod opts;
#[path = "../lib/pkglog.rs"]
#[allow(dead_code)]
mod pkglog;
#[path = "../lib/unit.rs"]
#[allow(dead_code)]
mod unit;

use opts::Val::{Must, No, Num};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::process::exit;
use unit::Unit;

const ETC: &str = "/etc/systemd/system";

const HELP: &str = "usage: systemctl [OPTIONS] COMMAND [UNIT...]    (aios: the services of init, in the way of systemd)
  list-units [PATTERN]     services that run or failed (--all: every one; --failed; --state=S,...)
  list-unit-files          every unit file and whether it starts at boot
  status [UNIT...]         state, pid and the last lines of the log (-n N); without UNIT, the whole machine
  is-active, is-failed, is-enabled UNIT...    say it, and by the exit code (-q: only the exit code)
  is-system-running        running, or degraded when a service has failed
  show UNIT [-p NAME,...] [--value]           KEY=VALUE for scripts
  cat UNIT                 the unit file with its drop-ins
  start, stop, restart, try-restart, reload, reload-or-restart UNIT...
  kill [-s SIGNAL] UNIT    reset-failed [UNIT]    daemon-reload (after editing a unit file)
  enable, disable [--now], reenable, mask, unmask UNIT...
  poweroff, reboot, halt
options: -q -a -l --no-pager --no-legend --plain -t service --state=S -p NAME --value -n N -o json --now
why a service fails: aios why UNIT; its log: journalctl -u UNIT";

const KNOWN: &[opts::Opt] = &[
    ('q', "quiet", No),
    ('a', "all", No),
    ('l', "full", No),
    ('t', "type", Must),
    ('p', "property", Must),
    ('P', "", Must),
    ('n', "lines", Num),
    ('o', "output", Must),
    ('s', "signal", Must),
    ('f', "force", No),
    ('r', "reverse", No),
    ('h', "help", No),
    ('\0', "state", Must),
    ('\0', "failed", No),
    ('\0', "value", No),
    ('\0', "now", No),
    ('\0', "kill-whom", Must),
    ('\0', "kill-who", Must),
    ('\0', "no-pager", No),
    ('\0', "no-legend", No),
    ('\0', "legend", Must),
    ('\0', "plain", No),
    ('\0', "no-block", No),
    ('\0', "no-ask-password", No),
    ('\0', "no-reload", No),
    ('\0', "no-warn", No),
    ('\0', "no-wall", No),
    ('\0', "wait", No),
    ('\0', "system", No),
    ('\0', "user", No),
    ('\0', "version", No),
];

/// systemd にあって aios にない命令と、かわりのもの
const ABSENT: &[(&str, &str)] = &[
    ("list-timers", "init has no timers; a service can loop with sleep"),
    ("list-sockets", "init has no socket units"),
    ("list-dependencies", "see After=, Wants= and Requires= in: systemctl cat UNIT"),
    ("list-jobs", "init has no job queue"),
    ("edit", "write /etc/systemd/system/UNIT.d/NAME.conf, then: systemctl daemon-reload"),
    ("set-property", "write /etc/systemd/system/UNIT.d/NAME.conf, then: systemctl daemon-reload"),
    ("isolate", "init has one target, multi-user.target"),
    ("set-default", "init has one target, multi-user.target"),
    ("daemon-reexec", "a new init starts with the next reboot"),
    ("soft-reboot", "use: reboot"),
    ("kexec", "use: reboot"),
    ("suspend", "aios cannot sleep"),
    ("hibernate", "aios cannot sleep"),
    ("hybrid-sleep", "aios cannot sleep"),
    ("link", "copy the unit file to /etc/systemd/system, then: systemctl daemon-reload"),
    ("preset", "use enable or disable"),
    ("preset-all", "use enable or disable"),
    ("show-environment", "each unit has its own Environment="),
    ("set-environment", "each unit has its own Environment="),
    ("import-environment", "each unit has its own Environment="),
];

fn die(code: i32, text: &str) -> ! {
    eprintln!("systemctl: {}", text);
    exit(code)
}

fn ask(cmd: &str, arg: &str) -> (i32, String) {
    initctl::ask(cmd, arg).unwrap_or_else(|e| die(1, &e))
}

/// 1 つ頼んで、言われたことを出す (しくじりは stderr に)
fn tell(cmd: &str, arg: &str) -> i32 {
    let (code, out) = ask(cmd, arg);
    if code == 0 { print!("{}", out) } else { eprint!("{}", out) }
    code
}

struct Opts {
    quiet: bool,
    all: bool,
    plain: bool,
    legend: bool,
    value: bool,
    now: bool,
    json: bool,
    states: Vec<String>,
    types: Vec<String>,
    props: Vec<String>,
    lines: Option<String>,
    signal: String,
    main_only: bool,
}

/// ユニットの様子 (init の言うこと。init の知らないものは、ファイルだけある)
struct Now {
    files: BTreeMap<String, Unit>,
    init: Vec<(String, String, String)>,
}

impl Now {
    fn get() -> Now {
        let mut init = initctl::list().unwrap_or_else(|e| die(1, &e));
        // 起きては倒れるのをくりかえしているものは、見たときにたまたま動いていても failed
        let log = events::init_log();
        for u in init.iter_mut().filter(|u| u.1 == "active" && u.2 == "running") {
            if events::failing(&log, &u.0) {
                (u.1, u.2) = ("failed".into(), "failed".into());
            }
        }
        Now { files: unit::load_all(), init }
    }

    fn state(&self, name: &str) -> (&str, &str) {
        self.init.iter().find(|u| u.0 == name).map_or(("inactive", "dead"), |u| (&u.1, &u.2))
    }

    fn known(&self, name: &str) -> bool {
        self.files.contains_key(name) || self.init.iter().any(|u| u.0 == name)
    }

    fn load(&self, name: &str) -> &'static str {
        match self.files.get(name) {
            None => "not-found",
            Some(u) if u.masked => "masked",
            Some(_) => "loaded",
        }
    }

    fn names(&self) -> Vec<&String> {
        let mut v: Vec<&String> = self.files.keys().chain(self.init.iter().map(|u| &u.0)).collect();
        v.sort();
        v.dedup();
        v
    }

    fn failed(&self) -> usize {
        self.init.iter().filter(|u| u.1 == "failed").count()
    }

    /// 書いた名前を、ユニットの名前に (* などがあれば、合うものみな)
    fn expand(&self, pats: &[String]) -> Vec<String> {
        pats.iter()
            .flat_map(|p| {
                let full = unit::full_name(p);
                if p.contains(['*', '?', '[']) { self.names().into_iter().filter(|n| opts::glob(&full, n) || opts::glob(p, n)).cloned().collect() } else { vec![full] }
            })
            .collect()
    }
}

/// 起動のときに起こすか: enabled、disabled、static ([Install] がない)、masked。なければ None
fn file_state(files: &BTreeMap<String, Unit>, name: &str) -> Option<&'static str> {
    let u = files.get(name)?;
    let linked = || fs::read_dir(ETC).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".wants") && fs::symlink_metadata(e.path().join(name)).is_ok());
    Some(if u.masked {
        "masked"
    } else if linked() {
        "enabled"
    } else if u.wanted_by.is_empty() {
        "static"
    } else {
        "disabled"
    })
}

fn enable(o: &Opts, files: &BTreeMap<String, Unit>, name: &str) -> i32 {
    let Some(u) = files.get(name) else {
        eprintln!("Failed to enable unit: Unit file {} does not exist.", name);
        return 1;
    };
    if u.masked {
        eprintln!("Failed to enable unit: Unit file {} is masked.", u.path);
        return 1;
    }
    if u.wanted_by.is_empty() {
        eprintln!("The unit files have no installation config (WantedBy=...).");
        return 1;
    }
    for t in &u.wanted_by {
        let dir = format!("{}/{}.wants", ETC, t);
        let link = format!("{}/{}", dir, u.name);
        let _ = fs::create_dir_all(&dir);
        if fs::symlink_metadata(&link).is_err() {
            match symlink(&u.path, &link) {
                Ok(()) if o.quiet => {}
                Ok(()) => println!("Created symlink {} → {}.", link, u.path),
                Err(e) => {
                    eprintln!("Failed to enable unit: {}: {}", link, e);
                    return 1;
                }
            }
        }
    }
    0
}

fn disable(o: &Opts, files: &BTreeMap<String, Unit>, name: &str) -> i32 {
    let (mut code, mut any) = (0, false);
    for e in fs::read_dir(ETC).into_iter().flatten().flatten() {
        let link = e.path().join(name);
        if e.file_name().to_string_lossy().ends_with(".wants") && fs::symlink_metadata(&link).is_ok() {
            any = true;
            match fs::remove_file(&link) {
                Ok(()) if o.quiet => {}
                Ok(()) => println!("Removed {}.", link.display()),
                Err(e) => {
                    eprintln!("Failed to disable unit: {}: {}", link.display(), e);
                    code = 1;
                }
            }
        }
    }
    if !any && !files.contains_key(name) {
        eprintln!("Failed to disable unit: Unit file {} does not exist.", name);
        code = 1;
    }
    code
}

fn mask(o: &Opts, name: &str, on: bool) -> i32 {
    let path = format!("{}/{}", ETC, name);
    let masked = fs::read_link(&path).is_ok_and(|p| p.as_os_str() == "/dev/null");
    let r = match (on, masked) {
        (true, true) | (false, false) => return 0,
        (true, false) if fs::symlink_metadata(&path).is_ok() => Err(std::io::Error::other("File already exists (disable it, or move it away)")),
        (true, false) => symlink("/dev/null", &path),
        (false, true) => fs::remove_file(&path),
    };
    match r {
        Ok(()) if o.quiet => 0,
        Ok(()) => {
            println!("{}", if on { format!("Created symlink {} → /dev/null.", path) } else { format!("Removed {}.", path) });
            0
        }
        Err(e) => {
            eprintln!("Failed to {} unit: {}: {}", if on { "mask" } else { "unmask" }, path, e);
            1
        }
    }
}

fn list_units(o: &Opts, pats: &[String]) {
    let now = Now::get();
    let rows: Vec<[String; 5]> = now
        .names()
        .into_iter()
        .filter(|n| o.types.is_empty() || o.types.iter().any(|t| n.ends_with(&format!(".{}", t))))
        .filter(|n| pats.is_empty() || pats.iter().any(|p| opts::glob(p, n) || opts::glob(&unit::full_name(p), n)))
        .filter_map(|n| {
            let ((a, sub), load) = (now.state(n), now.load(n));
            let show = if o.states.is_empty() { o.all || !pats.is_empty() || a != "inactive" } else { o.states.iter().any(|s| s == a || s == sub || s == load) };
            show.then(|| [n.clone(), load.into(), a.into(), sub.into(), now.files.get(n).map_or(String::new(), |u| u.description.clone())])
        })
        .collect();
    if o.json {
        let v: Vec<_> = rows.iter().map(|r| serde_json::json!({ "unit": r[0], "load": r[1], "active": r[2], "sub": r[3], "description": r[4] })).collect();
        return println!("{}", serde_json::Value::Array(v));
    }
    table(o, &["UNIT", "LOAD", "ACTIVE", "SUB", "DESCRIPTION"], &rows, |r| matches!(r[2].as_str(), "failed"));
    if o.legend {
        let more = if o.all || !o.states.is_empty() || !pats.is_empty() { "" } else { " Pass --all to see loaded but inactive units, too." };
        println!("\n{} loaded units listed.{}", rows.len(), more);
    }
}

/// 表。しるし (●) は端末にだけ: パイプの先の awk '{print $1}' が、いつもユニットの名前になるように
fn table<const N: usize>(o: &Opts, head: &[&str; N], rows: &[[String; N]], mark: impl Fn(&[String; N]) -> bool) {
    let tty = unsafe { libc::isatty(1) } == 1 && !o.plain;
    let wide = |i: usize| rows.iter().map(|r| r[i].chars().count()).chain(o.legend.then(|| head[i].len())).max().unwrap_or(0);
    let w: Vec<usize> = (0..N).map(wide).collect();
    let line = |m: bool, r: Vec<&str>| {
        let cells: Vec<String> = r.iter().enumerate().map(|(i, c)| if i + 1 == N { c.to_string() } else { format!("{:<1$}", c, w[i]) }).collect();
        println!("{}{}", if !tty { "" } else if m { "● " } else { "  " }, cells.join(" ").trim_end());
    };
    if o.legend {
        line(false, head.to_vec());
    }
    for r in rows {
        line(mark(r), r.iter().map(String::as_str).collect());
    }
}

fn list_files(o: &Opts, pats: &[String]) {
    let files = unit::load_all();
    let rows: Vec<[String; 2]> = files
        .keys()
        .filter(|n| pats.is_empty() || pats.iter().any(|p| opts::glob(p, n) || opts::glob(&unit::full_name(p), n)))
        .filter(|n| o.types.is_empty() || o.types.iter().any(|t| n.ends_with(&format!(".{}", t))))
        .filter_map(|n| Some([n.clone(), file_state(&files, n)?.into()]))
        .filter(|r| o.states.is_empty() || o.states.contains(&r[1]))
        .collect();
    if o.json {
        let v: Vec<_> = rows.iter().map(|r| serde_json::json!({ "unit_file": r[0], "state": r[1] })).collect();
        return println!("{}", serde_json::Value::Array(v));
    }
    table(o, &["UNIT FILE", "STATE"], &rows, |_| false);
    if o.legend {
        println!("\n{} unit files listed.", rows.len());
    }
}

/// init の status の、名前のついた行
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().take_while(|l| !l.is_empty()).find_map(|l| l.trim_start().strip_prefix(key)?.strip_prefix(": "))
}

/// show の項目 (systemd と同じ名前)。ユニットがなくても、systemd と同じように答える (LoadState=not-found)
fn properties(now: &Now, name: &str) -> Vec<(&'static str, String)> {
    let (active, sub) = now.state(name);
    let text = if now.known(name) { ask("status", name).1 } else { String::new() };
    let pid = field(&text, "Main PID").and_then(|v| v.split(' ').next()).unwrap_or("0").to_string();
    let code = field(&text, "Exit").and_then(|v| v.strip_prefix("status=")?.parse::<i32>().ok()).unwrap_or(0);
    let since = field(&text, "Active").and_then(|v| Some(v.split_once(" since ")?.1.to_string())).unwrap_or_default();
    // init は、シグナルで終わったものを 128 + 番号で覚えている
    let result = match (active, code) {
        ("failed", 129..=192) => "signal",
        ("failed", _) => "exit-code",
        _ => "success",
    };
    let list = |v: &[String]| v.join(" ");
    let usec = |s: f64| if s.is_finite() { format!("{}us", (s * 1e6) as u64) } else { "infinity".into() };
    let mut v = vec![
        ("Id", name.to_string()),
        ("Names", name.to_string()),
        ("LoadState", now.load(name).into()),
        ("ActiveState", active.into()),
        ("SubState", sub.into()),
        ("Result", result.into()),
        ("MainPID", pid),
        ("ExecMainStatus", code.to_string()),
        ("NRestarts", field(&text, "Restarts").unwrap_or("0").into()),
        ("StateChangeTimestamp", since.clone()),
        ("ActiveEnterTimestamp", if active == "active" { since } else { String::new() }),
        ("UnitFileState", file_state(&now.files, name).unwrap_or("").into()),
    ];
    if let Some(u) = now.files.get(name) {
        v.extend([
            ("Description", u.description.clone()),
            ("FragmentPath", u.path.clone()),
            ("Type", if u.typ == unit::Type::Oneshot { "oneshot" } else { "simple" }.into()),
            ("ExecStart", list(&u.exec_start)),
            ("ExecReload", u.reload.iter().map(|c| c.join(" ")).collect::<Vec<_>>().join("; ")),
            (
                "Restart",
                match u.restart {
                    unit::Restart::Always => "always",
                    unit::Restart::OnFailure => "on-failure",
                    unit::Restart::No => "no",
                }
                .into(),
            ),
            ("RestartUSec", usec(u.restart_sec)),
            ("TimeoutStopUSec", usec(u.stop_sec)),
            ("User", u.user.clone().unwrap_or_default()),
            ("Group", u.group.clone().unwrap_or_default()),
            ("WorkingDirectory", u.workdir.clone().unwrap_or_default()),
            ("Environment", u.env.iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>().join(" ")),
            ("After", list(&u.after)),
            ("Wants", list(&u.wants)),
            ("WantedBy", list(&u.wanted_by)),
        ]);
    }
    v
}

fn show(o: &Opts, units: &[String]) -> i32 {
    let now = Now::get();
    let all: Vec<Vec<(&str, String)>> = if units.is_empty() {
        let state = if now.failed() > 0 { "degraded" } else { "running" };
        let v = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim().to_string();
        vec![vec![("Version", format!("aios {}", v)), ("SystemState", state.into()), ("NNames", now.names().len().to_string()), ("NFailedUnits", now.failed().to_string())]]
    } else {
        now.expand(units).iter().map(|n| properties(&now, n)).collect()
    };
    let mut code = 0;
    for (i, v) in all.iter().enumerate() {
        if i > 0 {
            println!();
        }
        let line = |k: &str, x: &str| if o.value { println!("{}", x) } else { println!("{}={}", k, x) };
        if o.props.is_empty() {
            v.iter().for_each(|(k, x)| line(k, x));
        }
        for p in &o.props {
            match v.iter().find(|(k, _)| k == p) {
                Some((k, x)) => line(k, x),
                // systemd はだまるが、ないものを「空」と読まれないように
                None if v.iter().any(|(k, x)| *k == "LoadState" && x == "not-found") => {}
                None => {
                    eprintln!("systemctl: aios does not know the property {} (known: systemctl show UNIT)", p);
                    code = 1;
                }
            }
        }
    }
    code
}

fn status(o: &Opts, units: &[String]) -> i32 {
    let now = Now::get();
    if units.is_empty() {
        let bad: Vec<&str> = now.init.iter().filter(|u| u.1 == "failed").map(|u| u.0.as_str()).collect();
        let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        println!("● {}\n    State: {}\n    Units: {} loaded\n   Failed: {} units{}", host.trim(), if bad.is_empty() { "running" } else { "degraded" }, now.names().len(), bad.len(), if bad.is_empty() { String::new() } else { format!(" ({}): aios why", bad.join(" ")) });
        return 0;
    }
    let mut code = 0;
    for (i, n) in now.expand(units).iter().enumerate() {
        let (c, text) = ask("status", n);
        code = code.max(c);
        if c == 4 {
            // ファイルはあるのに init が知らない
            let why = if now.files.contains_key(n) { " (its file is new: systemctl daemon-reload)" } else { "" };
            eprintln!("{}{}", text.trim_end(), why);
            continue;
        }
        if i > 0 {
            println!();
        }
        let head = text.split("\n\n").next().unwrap_or("").trim_end();
        println!("{}", head);
        if now.state(n).0 == "failed" {
            println!("        Why: aios why {}", events::short(n));
        }
        let lines = o.lines.as_deref().unwrap_or("10");
        if lines == "0" {
            continue;
        }
        println!();
        // 時刻つきのログ。journalctl がなければ (こわれた機械など)、init の出したもので
        let log = std::process::Command::new("/usr/bin/journalctl").args(["-u", n, "-n", lines, "-q"]).stderr(std::process::Stdio::null()).output();
        match log {
            Ok(l) if l.status.success() => print!("{}", String::from_utf8_lossy(&l.stdout)),
            _ => print!("{}", text.split_once("\n\n").map_or("", |x| x.1)),
        }
    }
    code
}

fn cat(units: &[String]) -> i32 {
    let files = unit::load_all();
    let mut code = 0;
    for (i, n) in units.iter().map(|n| unit::full_name(n)).enumerate() {
        let Some(u) = files.get(&n) else {
            eprintln!("No files found for {}.", n);
            code = 1;
            continue;
        };
        let mut paths = vec![u.path.clone()];
        paths.extend(unit::drop_ins(&n));
        for (j, p) in paths.iter().enumerate() {
            if i + j > 0 {
                println!();
            }
            print!("# {}\n{}", p, fs::read_to_string(p).unwrap_or_else(|e| format!("# {}\n", e)));
        }
    }
    code
}

fn need_root() {
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("Access denied (run as root).");
        exit(4);
    }
}

fn signal(name: &str) -> Option<i32> {
    const NAMES: [(&str, i32); 14] = [
        ("HUP", libc::SIGHUP),
        ("INT", libc::SIGINT),
        ("QUIT", libc::SIGQUIT),
        ("ABRT", libc::SIGABRT),
        ("KILL", libc::SIGKILL),
        ("USR1", libc::SIGUSR1),
        ("USR2", libc::SIGUSR2),
        ("ALRM", libc::SIGALRM),
        ("TERM", libc::SIGTERM),
        ("CONT", libc::SIGCONT),
        ("STOP", libc::SIGSTOP),
        ("TSTP", libc::SIGTSTP),
        ("WINCH", libc::SIGWINCH),
        ("PIPE", libc::SIGPIPE),
    ];
    let up = name.to_uppercase();
    let short = up.strip_prefix("SIG").unwrap_or(&up);
    NAMES.iter().find(|x| x.0 == short).map(|x| x.1).or(name.parse().ok().filter(|n| (1..=64).contains(n)))
}

/// pid と、その子孫
fn family(pid: i32) -> Vec<i32> {
    let kids: Vec<(i32, i32)> = fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p: i32 = e.file_name().to_str()?.parse().ok()?;
            let stat = fs::read_to_string(e.path().join("stat")).ok()?;
            Some((p, stat.rsplit_once(") ")?.1.split(' ').nth(1)?.parse().ok()?))
        })
        .collect();
    let mut v = vec![pid];
    let mut i = 0;
    while i < v.len() {
        v.extend(kids.iter().filter(|k| k.1 == v[i]).map(|k| k.0).collect::<Vec<_>>());
        i += 1;
    }
    v
}

fn main_pid(name: &str) -> Option<i32> {
    let (code, text) = ask("status", name);
    if code == 4 {
        eprint!("{}", text);
        return None;
    }
    let pid = field(&text, "Main PID").and_then(|v| v.split(' ').next()?.parse().ok());
    if pid.is_none() {
        eprintln!("Unit {} is not running.", name);
    }
    pid
}

fn kill(o: &Opts, name: &str) -> i32 {
    let Some(sig) = signal(&o.signal) else { die(1, &format!("Failed to parse signal string {}.", o.signal)) };
    let Some(pid) = main_pid(name) else { return 1 };
    let mut code = 0;
    for p in if o.main_only { vec![pid] } else { family(pid) } {
        if unsafe { libc::kill(p, sig) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::ESRCH) {
                eprintln!("Failed to kill {} ({}): {}", name, p, e);
                code = 1;
            }
        }
    }
    code
}

/// ExecReload= を root で動かす。$MAINPID だけを入れかえる。/bin/kill は自分でする (小さい機械には、ないことがある)
fn reload(u: &Unit) -> i32 {
    if u.reload.is_empty() {
        eprintln!("Failed to reload {0}: it has no ExecReload= (systemctl restart {0}).", u.name);
        return 1;
    }
    let Some(pid) = main_pid(&u.name) else { return 1 };
    for c in &u.reload {
        let w: Vec<String> = c.iter().map(|a| a.replace("${MAINPID}", &pid.to_string()).replace("$MAINPID", &pid.to_string())).collect();
        let ok = match &w[1..] {
            [flag, .., to] if w[0].rsplit('/').next() == Some("kill") && *to == pid.to_string() => {
                let name = if flag == "-s" { w.get(2).map(String::as_str) } else { flag.strip_prefix('-') };
                match name.and_then(signal) {
                    Some(sig) => unsafe { libc::kill(pid, sig) == 0 },
                    None => false,
                }
            }
            args => std::process::Command::new(&w[0]).args(args).env("MAINPID", pid.to_string()).status().is_ok_and(|s| s.success()),
        };
        if !ok {
            eprintln!("Failed to reload {}: {} did not work.", u.name, w.join(" "));
            return 1;
        }
    }
    0
}

/// poweroff、reboot、halt、shutdown という名前で呼ばれた。--help などで電源を切らないように、知らないものはみな断る
fn power(prog: &str, args: &[String]) -> ! {
    const P: &[opts::Opt] = &[('h', "", No), ('P', "poweroff", No), ('r', "reboot", No), ('H', "halt", No), ('c', "", No), ('k', "", No), ('f', "force", No), ('n', "no-sync", No), ('w', "wtmp-only", No), ('d', "no-wtmp", No), ('p', "", No), ('\0', "no-wall", No), ('\0', "help", No), ('\0', "show", No)];
    let shut = prog == "shutdown";
    let usage = if shut { "usage: shutdown [-h|-P|-r|-H] now".to_string() } else { format!("usage: {} [-f]", prog) };
    let (got, rest) = opts::read(args, P).unwrap_or_else(|e| {
        eprintln!("{}: {}\n{}", prog, e, usage);
        exit(1)
    });
    let has = |n: &str| got.iter().any(|g| g.0 == n);
    if has("help") {
        println!("{}", usage);
        exit(0);
    }
    if has("c") || has("k") || has("show") || has("wtmp-only") {
        eprintln!("{}: aios has no scheduled shutdown{}", prog, if has("c") || has("show") { ": nothing is waiting" } else { "" });
        exit(if has("c") || has("show") { 0 } else { 1 });
    }
    let when = rest.first().map(String::as_str);
    if !(matches!(when, Some("now" | "+0" | "0")) || when.is_none() && !shut) {
        eprintln!("{}: aios has no scheduled shutdown: {} now (or: sleep SECONDS && {} now)\n{}", prog, prog, prog, usage);
        exit(1);
    }
    let cmd = if shut { if has("reboot") { "reboot" } else { "poweroff" } } else if prog == "halt" { "poweroff" } else { prog };
    exit(tell(cmd, "-"))
}

fn main() {
    // 読み手のいないパイプに書いたら、ほかのコマンドと同じように静かに終わる
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let mut args: Vec<String> = std::env::args().collect();
    let prog = args.remove(0);
    let prog = prog.rsplit('/').next().unwrap_or(&prog).to_string();
    match prog.as_str() {
        "poweroff" | "reboot" | "halt" | "shutdown" => power(&prog, &args),
        // service NAME CMD
        "service" => match &args[..] {
            [a] if a == "--status-all" => args = vec!["list-units".into(), "--all".into()],
            [name, cmd] if !name.starts_with('-') => args = vec![cmd.clone(), name.clone()],
            _ => {
                eprintln!("usage: service NAME start|stop|restart|reload|status  (or: service --status-all)");
                exit(1);
            }
        },
        _ => {}
    }
    exit(run(&args))
}

fn run(args: &[String]) -> i32 {
    let (got, rest) = opts::read(args, KNOWN).unwrap_or_else(|e| die(1, &format!("{} (see: systemctl --help)", e)));
    let mut o = Opts { quiet: false, all: false, plain: false, legend: true, value: false, now: false, json: false, states: vec![], types: vec![], props: vec![], lines: None, signal: "TERM".into(), main_only: false };
    let list = |v: Option<String>| v.unwrap_or_default().split(',').map(String::from).collect::<Vec<_>>();
    for (name, v) in got {
        match name.as_str() {
            "quiet" => o.quiet = true,
            "all" => o.all = true,
            "plain" => o.plain = true,
            "no-legend" => o.legend = false,
            "legend" => o.legend = v.as_deref() != Some("false") && v.as_deref() != Some("no"),
            "value" => o.value = true,
            "now" => o.now = true,
            "failed" => o.states.push("failed".into()),
            "state" => o.states.extend(list(v)),
            "type" => o.types.extend(list(v)),
            "property" => o.props.extend(list(v)),
            "P" => {
                o.props.extend(list(v));
                o.value = true;
            }
            "lines" => o.lines = v.map(|n| n.trim_start_matches('+').to_string()),
            "signal" => o.signal = v.unwrap_or_default(),
            "kill-whom" | "kill-who" => o.main_only = v.as_deref() == Some("main"),
            "output" => match v.as_deref() {
                Some("json" | "json-pretty" | "json-short") => o.json = true,
                Some(w) if w.starts_with("short") || w == "cat" => {}
                w => die(1, &format!("unknown output format '{}'", w.unwrap_or(""))),
            },
            "user" => die(1, "init has no services per user (only the system's): systemctl without --user, with sudo"),
            "help" => {
                println!("{}", HELP);
                return 0;
            }
            "version" => {
                println!("systemctl of aios init {}", fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim());
                return 0;
            }
            _ => {}
        }
    }
    let (cmd, units) = rest.split_first().map_or(("list-units", &[][..]), |(c, r)| (c.as_str(), r));
    let some = || {
        if units.is_empty() {
            eprintln!("Too few arguments.");
            exit(1);
        }
    };
    match cmd {
        "list-units" => list_units(&o, units),
        "list-unit-files" => list_files(&o, units),
        "get-default" => println!("multi-user.target"),
        "status" => return status(&o, units),
        "show" => return show(&o, units),
        "cat" => {
            some();
            return cat(units);
        }
        "help" => println!("{}", HELP),
        // systemd と同じく、どれか 1 つがそうなら 0
        "is-active" | "is-failed" => {
            some();
            let now = Now::get();
            let want = if cmd == "is-active" { "active" } else { "failed" };
            let names = now.expand(units);
            for n in names.iter().filter(|_| !o.quiet) {
                println!("{}", now.state(n).0);
            }
            return match () {
                _ if names.iter().any(|n| now.state(n).0 == want) => 0,
                _ if want == "failed" => 1,
                _ if !names.iter().any(|n| now.known(n)) => 4,
                _ => 3,
            };
        }
        "is-enabled" => {
            some();
            let now = Now::get();
            let v: Vec<_> = now.expand(units).iter().map(|n| file_state(&now.files, n)).collect();
            for s in v.iter().filter(|_| !o.quiet) {
                println!("{}", s.unwrap_or("not-found"));
            }
            return match () {
                _ if v.iter().any(|s| matches!(s, Some("enabled" | "static"))) => 0,
                _ if v.iter().all(Option::is_none) => 4,
                _ => 1,
            };
        }
        "is-system-running" => {
            let bad = Now::get().failed() > 0;
            if !o.quiet {
                println!("{}", if bad { "degraded" } else { "running" });
            }
            return bad as i32;
        }
        "daemon-reload" => return tell(cmd, "-"),
        "poweroff" | "reboot" | "halt" => {
            some_none(cmd, units);
            return tell(if cmd == "halt" { "poweroff" } else { cmd }, "-");
        }
        "reset-failed" if units.is_empty() => return tell(cmd, "-"),
        "enable" | "disable" | "reenable" | "mask" | "unmask" => {
            some();
            let files = unit::load_all();
            let names: Vec<String> = units.iter().map(|n| unit::full_name(n)).collect();
            let mut code = 0;
            for n in &names {
                code |= match cmd {
                    "enable" => enable(&o, &files, n),
                    "disable" => disable(&o, &files, n),
                    "reenable" => disable(&o, &files, n) | enable(&o, &files, n),
                    "mask" => mask(&o, n, true),
                    _ => mask(&o, n, false),
                };
            }
            // 入れたばかりのユニットも init が知るように、読みなおしてから start / stop する
            if code == 0 {
                ask("daemon-reload", "-");
            }
            if o.now && code == 0 {
                for n in &names {
                    code |= tell(if matches!(cmd, "enable" | "reenable") { "start" } else { "stop" }, n);
                }
            }
            return code;
        }
        "start" | "stop" | "restart" | "try-restart" | "condrestart" | "reload" | "reload-or-restart" | "try-reload-or-restart" | "force-reload" | "kill" | "reset-failed" => {
            some();
            let now = Now::get();
            let mut code = 0;
            for n in now.expand(units) {
                let up = matches!(now.state(&n).0, "active" | "activating");
                let can = now.files.get(&n).is_some_and(|u| !u.reload.is_empty());
                let what = match cmd {
                    "try-restart" | "condrestart" if !up && now.known(&n) => continue,
                    "try-restart" | "condrestart" => "restart",
                    "try-reload-or-restart" | "force-reload" if !up && now.known(&n) => continue,
                    "reload-or-restart" | "try-reload-or-restart" | "force-reload" => if can && up { "reload" } else { "restart" },
                    c => c,
                };
                code = code.max(match what {
                    "reload" => {
                        need_root();
                        match now.files.get(&n) {
                            Some(u) => reload(u),
                            None => {
                                eprintln!("Unit {} not found.", n);
                                5
                            }
                        }
                    }
                    "kill" => {
                        need_root();
                        kill(&o, &n)
                    }
                    w => tell(w, &n),
                });
            }
            return code;
        }
        _ => {
            match ABSENT.iter().find(|a| a.0 == cmd) {
                Some((_, why)) => eprintln!("systemctl: aios does not have '{}': {}.", cmd, why),
                None => eprintln!("Unknown command verb '{}' (see: systemctl --help).", cmd),
            }
            return 1;
        }
    }
    0
}

/// systemctl reboot nginx のような、うっかりで電源を切らないように
fn some_none(cmd: &str, units: &[String]) {
    if !units.is_empty() {
        die(1, &format!("{} takes no unit; nothing was done", cmd));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_and_fields() {
        assert_eq!((signal("SIGHUP"), signal("hup"), signal("9"), signal("nope"), signal("0")), (Some(1), Some(1), Some(9), None, None));
        let t = "● x.service - X\n     Active: active (running) since 2026-12-25 10:00:00 UTC\n   Main PID: 12 (x)\n\n Main PID: 99 (log)\n";
        assert_eq!(field(t, "Main PID"), Some("12 (x)"));
        assert_eq!(field(t, "Exit"), None);
    }
}
