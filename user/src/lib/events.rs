// いつ、何が起きたか (aios log、aios why、aios get log.events、health)。ばらばらの記録を、時刻の順の 1 本にする:
//   boot      起動と電源 (init の /var/log/init.log)。前の起動が、電源を切る手順なしで終わっていれば、それも
//   service   サービスのはじまりと終わり (同じ)。だれが頼んだか、終わりの番号、動いていた長さ
//   pkg       ap がしたこと (pkglog.rs)
//   conf      /etc の中で変わったファイル (いまあるものの mtime。なので、ファイルごとに最後の 1 回だけ)
//   do        aiosd がしたこと (apply、rollback、カーネルの入れかえ)、断ったもの
//   crash     落ちたプログラム (crash.rs)
//   kernel    カーネルの記録のうち、大きなもの (oom で殺した、GPU、固まった CPU、こわれた ext4)。この起動のものだけ
// 1 つの出来事は {t, kind, name, what, by?, bad?, hint?}。読めない記録 (人による) はとばす。
//
// init.log の 1 行 (書くのは user/src/bin/init.rs の note):
//   {t, ev: "boot", kernel, boot}   {t, ev: "up", units: [起動のときに起こしたもの]}   {t, ev: "shutdown", reboot, by}
//   {t, ev: "start", unit, by, restart}   {t, ev: "error", unit, what}  (プロセスを作れなかった)
//   {t, ev: "exit", unit, how: "stopped" (頼まれて) | "done" | "failed", code, sig?, ran (秒), again (init がまた起こす), by?}
//   {t, ev: "again", unit, n}       前の exit と同じ終わりかたが、あと n 回 (いちばん新しいのが t)
#![allow(dead_code)] // aios と aiosd と state.rs で使うものがそれぞれちがう
use super::{crash, initctl, klog, pkglog};
use crate::unit;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub const INIT: &str = "/var/log/init.log";
const AIOSD: &str = "/var/log/aiosd.log";
pub const KINDS: [&str; 7] = ["boot", "service", "pkg", "conf", "do", "crash", "kernel"];
const DAY: u64 = 86400;
/// これだけ動いていれば、起動はうまくいっていた (秒)
const WELL: u64 = 10;

fn lines(path: &str) -> Vec<Value> {
    // まわしたあとの前のものから
    let text = |p: &str| fs::read(p).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    [text(&format!("{}.1", path)), text(path)].iter().flat_map(|t| t.lines()).filter_map(|l| serde_json::from_str(l).ok()).collect()
}

pub fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

pub fn t(v: &Value) -> u64 {
    v["t"].as_u64().unwrap_or(0)
}

pub fn short(unit: &str) -> &str {
    unit.strip_suffix(".service").unwrap_or(unit)
}

fn event(t: u64, kind: &str, name: &str, what: String, by: &str) -> Value {
    let mut v = json!({ "t": t, "kind": kind, "name": name, "what": what });
    if !by.is_empty() {
        v["by"] = json!(by);
    }
    v
}

fn bad(mut v: Value, hint: String) -> Value {
    v["bad"] = json!(true);
    if !hint.is_empty() {
        v["hint"] = json!(hint);
    }
    v
}

pub fn span(secs: u64) -> String {
    match secs {
        0..120 => format!("{} s", secs),
        120..7200 => format!("{} min", secs / 60),
        7200..172800 => format!("{} h", secs / 3600),
        _ => format!("{} days", secs / DAY),
    }
}

/// 終わりの番号の意味
pub fn exit_text(e: &Value) -> String {
    if s(e, "ev") == "error" {
        return format!("could not start: {}", s(e, "what"));
    }
    if let Some(sig) = e["sig"].as_i64() {
        let name = match sig {
            1 => "SIGHUP".into(),
            2 => "SIGINT".into(),
            9 => "SIGKILL".into(),
            13 => "SIGPIPE".into(),
            15 => "SIGTERM".into(),
            n => crash::signal_name(n),
        };
        return format!("killed by {}", name);
    }
    match e["code"].as_i64().unwrap_or(0) {
        203 => "exit 203 (init could not run the program in ExecStart)".into(),
        217 => "exit 217 (init could not become the user in User=)".into(),
        n => format!("exit {}", n),
    }
}

/// 1 行に (時刻のうしろ)
pub fn text(e: &Value) -> String {
    let name = match s(e, "kind") {
        "service" | "conf" => format!("{} ", s(e, "name")),
        _ => String::new(),
    };
    let by = e["by"].as_str().map_or(String::new(), |b| format!(" (by {})", b));
    let times = match (e["times"].as_u64(), e["until"].as_u64()) {
        (Some(n), Some(u)) if n > 1 => format!(", {} times until {}", n, pkglog::time_s(u).get(11..).unwrap_or("")),
        _ => String::new(),
    };
    crash::clean(&format!("{}{}{}{}", name, s(e, "what"), times, by))
}

// ---- init.log ----

/// init の記録を出来事に
pub fn of_init(log: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = vec![];
    // ユニットごとの、いちばん新しい exit の場所 (again を足す、restart で消す)
    let mut last: BTreeMap<String, usize> = BTreeMap::new();
    let (mut down, mut seen) = (true, 0);
    for e in log {
        let (at, unit) = (t(e), s(e, "unit"));
        let name = short(unit);
        match s(e, "ev") {
            "boot" => {
                last.clear();
                let mut v = event(at, "boot", "boot", format!("started, kernel {}", s(e, "kernel")), "");
                if !down {
                    v = bad(v, "aios log --until boot".into());
                    v["down"] = json!(format!("before that it stopped without a shutdown: a kernel crash, a power loss or a reset (the last record is of {})", pkglog::time_s(seen)));
                }
                out.push(v);
                down = false;
            }
            "up" => {
                if let Some(b) = out.iter_mut().rfind(|b| b["kind"] == "boot") {
                    b["what"] = json!(format!("{}, {} services", s(b, "what"), e["units"].as_array().map_or(0, |u| u.len())));
                }
            }
            "shutdown" => {
                down = true;
                out.push(event(at, "boot", "shutdown", if e["reboot"] == true { "rebooting" } else { "powering off" }.into(), s(e, "by")));
            }
            "start" => {
                let again = e["restart"] == true;
                if again && let Some(i) = last.remove(unit).filter(|&i| out[i]["how"] == "stopped") {
                    out[i]["gone"] = json!(true);
                }
                out.push(event(at, "service", name, if again { "restarted" } else { "started" }.into(), s(e, "by")));
            }
            "exit" | "error" => {
                let how = if s(e, "ev") == "error" { "failed" } else { s(e, "how") };
                let ran = e["ran"].as_u64().unwrap_or(0);
                let mut v = event(at, "service", name, String::new(), s(e, "by"));
                v["how"] = json!(how);
                let after = if s(e, "ev") == "error" || ran == 0 { String::new() } else { format!(" after {}", span(ran)) };
                v["what"] = json!(match how {
                    "stopped" => "stopped".into(),
                    "done" => format!("finished{}", after),
                    _ => format!("failed{}: {}", if after.is_empty() { " right away" } else { &after }, exit_text(e)),
                });
                if e["again"] == true {
                    v["what"] = json!(format!("{}, init starts it again", s(&v, "what")));
                }
                out.push(if how == "failed" { bad(v, format!("aios why {}", name)) } else { v });
                last.insert(unit.into(), out.len() - 1);
            }
            "again" => {
                if let Some(v) = last.get(unit).map(|&i| &mut out[i]) {
                    v["times"] = json!(v["times"].as_u64().unwrap_or(1) + e["n"].as_u64().unwrap_or(0));
                    v["until"] = json!(at);
                }
            }
            _ => {}
        }
        seen = at;
    }
    out.retain(|v| v["gone"].is_null());
    for v in out.iter_mut().filter(|v| v["down"].is_string()) {
        v["what"] = json!(format!("{}; {}", s(v, "what"), s(v, "down")));
    }
    out
}

/// 1 つのサービスの、うまく動いていたいちばん新しいときと、そのあとのしくじり
#[derive(Debug, Default, PartialEq)]
pub struct Story {
    /// 起きた時刻と、終わったとき (か、いま)
    pub good: Option<(u64, u64)>,
    /// good のあとで、はじめてしくじった時刻といちばん新しい時刻、数、はじめの行
    pub bad: Option<(u64, u64, u64, Value)>,
    /// いま動いているなら、起きた時刻 (記録のとおりなら)
    pub up: Option<u64>,
}

pub fn story(log: &[Value], unit: &str, now: u64) -> Story {
    let mut st = Story::default();
    let mut seen = 0;
    for e in log {
        let (at, mine) = (t(e), s(e, "unit") == unit);
        match s(e, "ev") {
            // 記録のないまま機械が落ちたか、電源を切ったので終わった
            "boot" => {
                if let Some(from) = st.up.take().filter(|&f| seen >= f + WELL) {
                    st.good = Some((from, seen));
                    st.bad = None;
                }
            }
            "up" if e["units"].as_array().is_some_and(|u| u.iter().any(|x| x == unit)) => st.up = Some(at),
            "start" if mine => st.up = Some(at),
            "exit" if mine => {
                let ran = e["ran"].as_u64().unwrap_or(0);
                let how = s(e, "how");
                if ran >= WELL || how == "done" {
                    st.good = Some((at.saturating_sub(ran), at));
                    st.bad = None;
                }
                if how == "failed" {
                    st.bad = Some(match st.bad.take() {
                        Some((first, _, n, x)) => (first, at, n + 1, x),
                        None => (at, at, 1, e.clone()),
                    });
                }
                st.up = (e["again"] == true).then_some(at);
            }
            "error" if mine => {
                st.bad = Some(match st.bad.take() {
                    Some((first, _, n, x)) => (first, at, n + 1, x),
                    None => (at, at, 1, e.clone()),
                });
                st.up = None;
            }
            "again" if mine => {
                if let Some(b) = &mut st.bad {
                    b.1 = at;
                    b.2 += e["n"].as_u64().unwrap_or(0);
                }
                st.up = Some(at);
            }
            _ => {}
        }
        seen = at;
    }
    // いま、うまく動いている
    if let Some(from) = st.up
        && now >= from + WELL
        && st.bad.as_ref().is_some_and(|b| b.1 <= from)
    {
        st.good = st.good.or(Some((from, now)));
    }
    st
}

// ---- ほかの記録 ----

fn of_pkg() -> Vec<Value> {
    let undone = |r: &pkglog::Run| r.undo.is_some();
    pkglog::read()
        .iter()
        .filter_map(|r| {
            let net = r.net();
            if net.is_empty() {
                return None;
            }
            let one = |c: &pkglog::Change| match (&c.from, &c.to) {
                (Some(a), Some(b)) => format!("{} {} -> {}", c.pkg, a, b),
                (None, Some(b)) => format!("{} {} installed", c.pkg, b),
                (Some(a), None) => format!("{} {} removed", c.pkg, a),
                _ => c.pkg.clone(),
            };
            let more = if net.len() > 3 { format!(" and {} more", net.len() - 3) } else { String::new() };
            let mut v = event(r.t, "pkg", &net[0].pkg, format!("{}: {}{}", r.cmd, net.iter().take(3).map(one).collect::<Vec<_>>().join(", "), more), &r.by);
            v["pkgs"] = json!(net.iter().map(|c| &c.pkg).collect::<Vec<_>>());
            v["hint"] = json!(if undone(r) { format!("ap log {}", r.n) } else { format!("ap log {}; back: sudo ap undo {}", r.n, r.n) });
            Some(v)
        })
        .collect()
}

/// dir の下で、since からあとに中身の変わったファイル (とリンク)
fn changed(dir: &Path, since: u64, depth: u32, out: &mut Vec<(u64, String)>) {
    if depth > 8 {
        return;
    }
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if m.is_dir() {
            changed(&p, since, depth + 1, out);
        } else if m.mtime() as u64 >= since && m.mtime() > 0 {
            out.push((m.mtime() as u64, p.display().to_string()));
        }
    }
}

/// 同じディレクトリでいちどに変わったものは 1 つに
fn of_conf(mut files: Vec<(u64, String)>) -> Vec<Value> {
    let dir = |p: &str| p.rsplit_once('/').map_or("/", |d| d.0).to_string();
    files.sort();
    let mut groups: Vec<(u64, String, Vec<String>)> = vec![];
    for (at, p) in files {
        match groups.iter_mut().find(|g| at - g.0 <= 2 && g.1 == dir(&p)) {
            Some(g) => g.2.push(p),
            None => groups.push((at, dir(&p), vec![p])),
        }
    }
    let one = |at: u64, p: &str| {
        let mut v = event(at, "conf", p, "changed".into(), "");
        v["paths"] = json!([p]);
        v
    };
    groups
        .into_iter()
        .flat_map(|(at, d, ps)| {
            if ps.len() <= 4 {
                return ps.iter().map(|p| one(at, p)).collect::<Vec<_>>();
            }
            let mut v = event(at, "conf", &d, format!("{} files in it changed", ps.len()), "");
            v["paths"] = json!(ps);
            vec![v]
        })
        .collect()
}

fn of_aiosd(log: &[Value]) -> Vec<Value> {
    log.iter()
        .filter_map(|r| {
            let (req, status) = (&r["req"], r["status"].as_i64().unwrap_or(0));
            let (op, action) = (s(req, "op"), s(req, "action"));
            // うまくいったものは、init と ap と crash の記録にもうある
            if status == 0 && (matches!(op, "service" | "pkg" | "power" | "ping" | "box")) && !matches!(action, "enable" | "disable") {
                return None;
            }
            let uid = r["uid"].as_u64().unwrap_or(0);
            let by = fs::read_to_string("/etc/passwd").unwrap_or_default().lines().find(|l| l.split(':').nth(2) == Some(&uid.to_string())).and_then(|l| l.split(':').next().map(String::from)).unwrap_or(uid.to_string());
            let names: Vec<&str> = req["names"].as_array().into_iter().flatten().filter_map(|n| n.as_str()).collect();
            let text = [op, action, s(req, "name"), &names.join(" ")].iter().filter(|w| !w.is_empty()).copied().collect::<Vec<_>>().join(" ");
            let text = match op {
                "boot" => s(req, "result").to_string(),
                "" => "a request".into(),
                _ => text,
            };
            let what = match status {
                0 => text,
                -13 => format!("{}: not allowed (not root or wheel)", text),
                n => format!("{}: failed ({})", text, n),
            };
            let v = event(t(r), "do", "aiosd", what, if op == "boot" { "" } else { &by });
            Some(match (status, op) {
                (0, "apply") => {
                    let mut v = v;
                    v["hint"] = json!("aios history; back: aios rollback");
                    v
                }
                (0, _) => v,
                _ => bad(v, "aios get log.aiosd".into()),
            })
        })
        .collect()
}

pub fn of_crash() -> Vec<Value> {
    crash::saved()
        .iter()
        .map(|r| {
            let mut v = bad(event(t(r), "crash", s(r, "name"), crash::line(r), ""), format!("aios crash {}", r["n"]));
            if let Some(u) = r["service"].as_str() {
                v["service"] = json!(short(u));
            }
            v
        })
        .collect()
}

/// カーネルの記録 ([起動からの秒] つき) のうち、大きなもの。born は起動した時刻
fn of_kernel(kmsg: &str, born: u64) -> Vec<Value> {
    let mut out: Vec<Value> = vec![];
    for l in kmsg.lines() {
        let Some((at, text)) = l.strip_prefix('[').and_then(|l| l.split_once("] ")) else { continue };
        let Ok(at) = at.trim().parse::<f64>() else { continue };
        if !klog::BIG.iter().any(|b| text.contains(b)) {
            continue;
        }
        let at = born + at as u64;
        let head: String = text.chars().take(24).collect();
        // つづけて何度も言うものは 1 つに
        match out.iter_mut().rfind(|v| v["head"] == head.as_str() && at - v["until"].as_u64().unwrap_or(t(v)) < 600) {
            Some(v) => {
                v["times"] = json!(v["times"].as_u64().unwrap_or(1) + 1);
                v["until"] = json!(at);
            }
            None => {
                let mut v = bad(event(at, "kernel", "kernel", text.into(), ""), "dmesg".into());
                v["head"] = json!(head);
                out.push(v);
            }
        }
    }
    out.iter_mut().for_each(|v| drop(v.as_object_mut().map(|m| m.remove("head"))));
    out
}

/// /etc の変わったものを見はじめるとき: 記録のはじまり (なければ 7 日前)。もっと前のものは、入れたときの時刻なので
fn floor(init: &[Value]) -> u64 {
    init.first().map_or(crash::now().saturating_sub(7 * DAY), t)
}

fn conf_since(since: u64) -> Vec<Value> {
    let mut files = vec![];
    changed(Path::new("/etc"), since, 0, &mut files);
    of_conf(files)
}

/// ぜんぶ、古い順
pub fn all() -> Vec<Value> {
    let init = lines(INIT);
    let mut v = of_init(&init);
    v.extend(of_pkg());
    v.extend(conf_since(floor(&init)));
    v.extend(of_aiosd(&lines(AIOSD)));
    v.extend(of_crash());
    v.extend(of_kernel(&fs::read_to_string("/proc/kmsg").unwrap_or_default(), klog::born()));
    v.sort_by_key(|e| (t(e), rank(e)));
    v
}

/// 同じ秒のものの順: 起動がいちばん先、わけになりそうなもの (設定、パッケージ) は、サービスより先
fn rank(e: &Value) -> u8 {
    match (s(e, "kind"), s(e, "name")) {
        ("boot", "boot") => 0,
        ("conf", _) => 1,
        ("pkg", _) => 2,
        ("do", _) => 3,
        ("kernel", _) => 4,
        ("crash", _) => 5,
        ("boot", _) => 7,
        _ => 6,
    }
}

/// この人には読めない記録
pub fn hidden() -> Vec<&'static str> {
    let shut = |r: std::io::Result<()>| r.is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
    let file = |p: &str| shut(fs::File::open(p).map(drop));
    // 落ちたものの記録は、フォルダーは見えて、中のファイルが読めない (0640)
    let crashes = match fs::read_dir(crash::DIR) {
        Err(e) => shut(Err(e)),
        Ok(d) => d.flatten().any(|e| e.path().extension().is_some_and(|x| x == "json") && e.path().to_str().is_some_and(file)),
    };
    [("boots and services", file(INIT)), ("packages", file(pkglog::LOG)), ("aiosd", file(AIOSD)), ("crashed programs", crashes), ("kernel messages", file("/proc/kmsg"))]
        .into_iter()
        .filter(|x| x.1)
        .map(|x| x.0)
        .collect()
}

/// この起動の始まりが、電源を切る手順なしの終わりのあとか (起動した時刻と、その文)
pub fn unclean() -> Option<(u64, String)> {
    of_init(&lines(INIT)).iter().rfind(|e| e["kind"] == "boot" && e["name"] == "boot").filter(|e| e["bad"] == true).map(|e| (t(e), s(e, "down").to_string()))
}

// ---- なぜ ----

/// サービスに関係がありそうか: ユニットのファイル、コマンドに出てくる道、ログの終わりに出てくる道、名前の似たもの
fn related(e: &Value, u: &unit::Unit, tail: &str) -> bool {
    let name = short(&u.name).split('@').next().unwrap_or("");
    let stem = if name.len() > 3 { name.strip_suffix('d').unwrap_or(name) } else { name };
    // パッケージは名前のどこかに (openssh)、ファイルは道の中の 1 語として (/etc/ssh/、sshd_config。ssh2 はちがう)
    let like = |x: &str| stem.len() >= 3 && x.contains(stem);
    let word = |x: &str| {
        let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
        stem.len() >= 3 && x.match_indices(stem).any(|(i, _)| edge(x[..i].chars().last()) && edge(x[i + stem.len()..].strip_prefix('d').unwrap_or(&x[i + stem.len()..]).chars().next()))
    };
    let exe = u.exec_start.first().map_or("", |p| p.rsplit('/').next().unwrap_or(p));
    let list = |k: &str| e[k].as_array().cloned().unwrap_or_default();
    list("paths").iter().filter_map(|p| p.as_str()).any(|p| p == u.path || p.contains(&format!("/{}.d/", u.name)) || word(p) || tail.contains(p) || u.exec_start.iter().any(|a| a.contains(p)))
        || list("pkgs").iter().filter_map(|p| p.as_str()).any(|p| like(p) || p == exe)
        || s(e, "service") == short(&u.name)
}

/// 起きては倒れるのをくりかえしていて、いま見たときだけ active か (記録のさいごが、また起こす failed で、いまのプロセスは若い)
pub fn failing(init: &[Value], unit: &str) -> bool {
    if init.iter().rfind(|e| s(e, "unit") == unit || matches!(s(e, "ev"), "boot")).is_none_or(|e| !(s(e, "ev") == "again" || e["again"] == true && s(e, "how") == "failed")) {
        return false;
    }
    let Ok((_, text)) = initctl::ask("status", unit) else { return false };
    let pid = text.lines().find_map(|l| l.trim().strip_prefix("Main PID: ")?.split(' ').next()?.parse::<u32>().ok());
    let up = fs::read_to_string("/proc/uptime").ok().and_then(|t| t.split(' ').next()?.parse::<f64>().ok()).unwrap_or(0.0);
    // stat の 22 番目 (名前の ) のうしろの 20 番目) が、起動から起きるまで
    let began = pid.and_then(|p| fs::read_to_string(format!("/proc/{}/stat", p)).ok()).and_then(|t| t.rsplit_once(") ")?.1.split(' ').nth(19)?.parse::<f64>().ok());
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    began.is_none_or(|b| up - b / hz < WELL as f64)
}

/// サービスの様子: systemctl の言うことに、起きては倒れるのをくりかえしているものは failed と
pub fn state(init: &[Value], unit: &str, active: &str) -> String {
    if active == "active" && failing(init, unit) { "failed".into() } else { active.into() }
}

pub fn init_log() -> Vec<Value> {
    lines(INIT)
}

/// サービスの記録の終わり
fn tail(unit: &str, n: usize) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = fs::File::open(format!("/var/log/{}.log", unit)) else { return vec![] };
    let len = f.metadata().map_or(0, |m| m.len());
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(8192)));
    let mut b = vec![];
    let _ = f.read_to_end(&mut b);
    let text = String::from_utf8_lossy(&b).into_owned();
    // 同じ行のつづき (起きては同じに落ちる) は 1 つに
    let mut v: Vec<(String, u32)> = vec![];
    for l in text.lines().filter(|l| !l.trim().is_empty()) {
        match v.last_mut() {
            Some(x) if x.0 == l => x.1 += 1,
            _ => v.push((l.into(), 1)),
        }
    }
    v[v.len().saturating_sub(n)..].iter().map(|(l, n)| format!("{}{}", l.chars().take(300).collect::<String>(), if *n > 1 { format!("  ({} times)", n) } else { String::new() })).collect()
}

/// サービスが、いつまでうまく動いていて、いつ、どうしくじって、そのあいだに何が変わったか。active は systemctl の言うこと
pub fn why(u: &unit::Unit, active: &str) -> Value {
    let init = lines(INIT);
    let now = crash::now();
    let st = story(&init, &u.name, now);
    let mut v = json!({ "service": short(&u.name), "active": state(&init, &u.name, active), "unit": u.path });
    if let Some(c) = unit::unmet(&u.conds, unit::exists) {
        v["skipped"] = json!(format!("init does not start it: ConditionPathExists={} is not met", c));
    }
    let said = tail(&u.name, 6);
    if let Some((from, to)) = st.good {
        v["good"] = json!({ "from": from, "to": to });
    }
    if let Some((first, last, n, e)) = &st.bad {
        v["failed"] = json!({ "first": first, "last": last, "times": n, "how": exit_text(e), "ran_s": e["ran"] });
        // うまく動いたときに起きてから、はじめてしくじるまで (なければ、その前の 1 日)
        let from = st.good.map_or(first.saturating_sub(DAY), |g| g.0);
        let text = said.join("\n");
        let mut ch: Vec<Value> = all()
            .into_iter()
            .filter(|e| matches!(s(e, "kind"), "pkg" | "conf" | "do" | "boot" | "kernel"))
            // しくじったあとに変わった /etc は、前にも変わっていたかもしれない (見えるのは最後の 1 回だけ) ので、関係のありそうなものは
            .filter(|e| t(e) > from && (t(e) <= *first || s(e, "kind") == "conf"))
            .map(|mut e| {
                if related(&e, u, &text) {
                    e["related"] = json!(true);
                }
                if t(&e) > *first {
                    e["after"] = json!(true);
                }
                e
            })
            .filter(|e| e["after"] != true || e["related"] == true)
            .collect();
        let quiet = ch.len();
        if quiet > 12 {
            let keep = quiet - 12;
            let mut i = 0;
            ch.retain(|e| {
                i += 1;
                e["related"] == true || i > keep
            });
            v["left_out"] = json!(quiet - ch.len());
        }
        v["changed"] = json!(ch);
        if let Some(c) = crash::saved().iter().rfind(|r| r["service"].as_str().map(short) == Some(short(&u.name)) && t(r) + 5 >= *first) {
            v["crash"] = json!({ "n": c["n"], "what": crash::line(c) });
        }
    }
    if !said.is_empty() {
        v["log"] = json!(said);
    }
    v
}

/// 1 行で: いつから、どうしくじっているか
pub fn why_line(v: &Value) -> String {
    let f = &v["failed"];
    if !f.is_object() {
        return s(v, "service").into();
    }
    let n = f["times"].as_u64().unwrap_or(1);
    let since = pkglog::time(f["first"].as_u64().unwrap_or(0));
    let hit: Vec<String> = v["changed"].as_array().into_iter().flatten().filter(|e| e["related"] == true).map(|e| if s(e, "kind") == "conf" { s(e, "name").to_string() } else { s(e, "what").to_string() }).collect();
    // しくじりに近いものから 2 つ
    let hit: Vec<String> = hit.into_iter().rev().take(2).collect();
    let hit = if hit.is_empty() { String::new() } else { format!("; changed before that: {}", hit.join(", ")) };
    format!("{}: {}, {} {}{}", s(v, "service"), s(f, "how"), if n > 1 { format!("{} times since", n) } else { "at".into() }, since, hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(text: &str) -> Vec<Value> {
        text.lines().filter_map(|l| serde_json::from_str(l.trim()).ok()).collect()
    }

    const BOOT: &str = r#"{"t":100,"ev":"boot","kernel":"k1"}
        {"t":101,"ev":"up","units":["a.service","b.service"]}"#;

    #[test]
    fn a_reload_that_breaks_a_service() {
        let l = log(&format!(
            "{}\n{}",
            BOOT,
            r#"{"t":500,"ev":"exit","unit":"a.service","how":"stopped","code":143,"sig":15,"ran":399,"by":"ai"}
            {"t":500,"ev":"start","unit":"a.service","by":"ai","restart":true}
            {"t":501,"ev":"exit","unit":"a.service","how":"failed","code":2,"ran":0,"again":true}
            {"t":560,"ev":"again","unit":"a.service","n":7}"#
        ));
        let st = story(&l, "a.service", 565);
        assert_eq!(st.good, Some((101, 500)));
        assert_eq!(st.bad.as_ref().map(|b| (b.0, b.1, b.2)), Some((501, 560, 8)));
        // しくじっていないものは、起きてからずっと
        assert_eq!(story(&l, "b.service", 565), Story { good: None, bad: None, up: Some(101) });
        let e = of_init(&l);
        let what: Vec<String> = e.iter().map(|e| format!("{} {}", s(e, "name"), s(e, "what"))).collect();
        assert_eq!(what, ["boot started, kernel k1, 2 services", "a restarted", "a failed right away: exit 2, init starts it again"]);
        assert_eq!((&e[1]["by"], &e[2]["times"], &e[2]["until"], &e[2]["bad"]), (&json!("ai"), &json!(8), &json!(560), &json!(true)));
    }

    #[test]
    fn a_service_that_fails_after_a_reboot() {
        // 前の起動では動いていて、設定が変わり、次の起動でしくじった
        let l = log(&format!(
            "{}\n{}",
            BOOT,
            r#"{"t":900,"ev":"shutdown","reboot":true,"by":"ai"}
            {"t":910,"ev":"boot","kernel":"k2"}
            {"t":911,"ev":"exit","unit":"a.service","how":"failed","code":203,"ran":0,"again":false}
            {"t":912,"ev":"up","units":["b.service"]}"#
        ));
        let st = story(&l, "a.service", 2000);
        assert_eq!(st.good, Some((101, 900)));
        assert_eq!(st.bad.map(|b| (b.0, b.2)), Some((911, 1)));
        assert_eq!(st.up, None);
        assert!(of_init(&l).iter().filter(|e| e["kind"] == "boot").all(|e| e["bad"].is_null()));
    }

    #[test]
    fn a_boot_after_a_power_loss() {
        let l = log(&format!("{}\n{}", BOOT, r#"{"t":300,"ev":"start","unit":"c.service","by":"root","restart":false}
            {"t":9
            {"t":400,"ev":"boot","kernel":"k1"}"#));
        let e = of_init(&l);
        assert_eq!(e.last().unwrap()["bad"], true);
        assert!(s(e.last().unwrap(), "what").contains("without a shutdown"));
        // はじめの起動は、前がないので言わない
        assert!(e[0]["bad"].is_null());
        assert_eq!(story(&l, "b.service", 401).good, Some((101, 300)));
    }

    #[test]
    fn files_of_one_moment_are_one_event() {
        let f = |t: u64, p: &str| (t, p.to_string());
        let v = of_conf(vec![f(9, "/etc/b"), f(5, "/etc/ssl/1"), f(5, "/etc/ssl/2"), f(6, "/etc/ssl/3"), f(6, "/etc/ssl/4"), f(7, "/etc/ssl/5")]);
        assert_eq!(v.iter().map(|e| format!("{} {} {}", t(e), s(e, "name"), s(e, "what"))).collect::<Vec<_>>(), ["5 /etc/ssl 5 files in it changed", "9 /etc/b changed"]);
    }

    #[test]
    fn what_looks_related() {
        let u = unit::parse("sshd.service", "/usr/lib/systemd/system/sshd.service", "[Service]\nExecStart=/usr/bin/sshd -f /etc/other/keys\n");
        let conf = |p: &str| related(&json!({ "kind": "conf", "paths": [p] }), &u, "bad line in /etc/said.conf");
        for (p, want) in [("/etc/ssh/ssh_config", true), ("/etc/default/sshd", true), ("/etc/other/keys", true), ("/etc/said.conf", true), ("/usr/lib/systemd/system/sshd.service", true), ("/etc/ssh2.conf", false), ("/etc/passwd", false)] {
            assert_eq!(conf(p), want, "{}", p);
        }
        let pkg = |p: &str| related(&json!({ "kind": "pkg", "pkgs": ["zlib", p] }), &u, "");
        assert!(pkg("openssh") && !pkg("curl"));
    }

    #[test]
    fn big_kernel_messages() {
        let v = of_kernel("[   12.5] oom: killed pid 7 (x) holding 9 pages\n[13.0] virtio: hi\n[14.0] oom: killed pid 8 (y)\nnot a line\n[2000.0] oom: killed pid 9 (z)", 1000);
        assert_eq!(v.iter().map(|e| (t(e), e["times"].as_u64().unwrap_or(1))).collect::<Vec<_>>(), [(1012, 1), (1014, 1), (3000, 1)]);
    }
}
