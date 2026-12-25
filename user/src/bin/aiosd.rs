// aiosd: aios を操作する常駐の仕組み (doc/aios.md の段階 2)。root で動く (aiosd.service)
//   /run/aiosd.sock (AF_UNIX) で 1 行 1 つの JSON を受けて、1 行の JSON で答える:
//     {"op":"ping"}
//     {"op":"service","action":"start|stop|restart|enable|disable","name":"sshd"}
//     {"op":"pkg","action":"install|remove|upgrade|refresh","names":["git"]}
//     {"op":"pkg","action":"file","paths":["/home/ai/x-1-1-aarch64.pkg.tar.zst"]}   aipkg -U (aios install pkg)
//     {"op":"power","action":"reboot|poweroff"}
//     {"op":"apply"}      /etc/aios.json のとおりにそろえる (記録は /var/lib/aios/history/N.json)
//     {"op":"rollback"}   ひとつ前の apply の設定に戻す (/etc/aios.json も戻し、そのとき入れたパッケージは外す)
//     {"op":"apply","confirm":60}  ファイアウォールを変えるなら、60 秒のうちに confirm がなければ前の決まりにもどす
//                         (aios.json の firewall.confirm より先。AI が ssh ごしに自分を締め出しても、もどってくる)
//     {"op":"confirm"}    いまのファイアウォールでよい (もどすのをやめる)
//     {"op":"src"}        /usr/src/aios を作る (root:wheel、2775。中身は aios src が wheel の人として git clone)
//     {"op":"kernel","action":"install","path":"/usr/src/aios/target/Image"}   (aikernel の .pkg.tar.zst でもよい)
//                         新しいカーネルを /boot/Image.new に置き、試す entry (aios-new+1.conf) を作る
//     {"op":"box","memory":268435456,"pids":128,"cpus":1.5}   頼んだプロセスを、上限のついた入れもの (cgroup) に。だれでも。
//                          この口が閉じると、中のものをみな止めて片づける (../lib/cage.rs。aibox --image が使う)
//     {"op":"kernel","action":"revert"}   試すのをやめる (試していなければ /boot/Image と /boot/Image.prev を入れかえる)
// 起動したとき: 新しいカーネルを試していたら (systemd-boot と同じ boot counting。doc/tools.md の「改造」)、
//   それで起動していれば (aios.new=1) /boot/Image にし (systemd-bless-boot の役)、ほかので起動していれば試すのをやめる
//   答え: {"ok":true|false,"status":N,"out":"...","err":"..."}
// だれが頼んだかは SO_PEERCRED で見る。変える操作は root と wheel のグループの人だけ。
// したことは /var/log/aiosd.log に 1 行 1 つの JSON で残す。読むだけのこと (状態) は aios get が自分で集める
#[path = "../lib/cage.rs"]
mod cage;
#[path = "../lib/config.rs"]
mod config;
#[path = "../lib/image.rs"]
mod image;
#[path = "../lib/netif.rs"]
#[allow(dead_code)]
mod netif;
#[path = "../lib/sysctl.rs"]
mod sysctl;
#[path = "../lib/state.rs"]
#[allow(dead_code)]
mod state;
#[path = "../lib/unit.rs"]
mod unit;

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::Command;
use std::sync::Mutex;

const SOCK: &str = cage::SOCK;
const LOG: &str = "/var/log/aiosd.log";
/// 子のプログラム (aipkg の post_install など) の PATH (/etc/sudoers の secure_path と同じ)
const PATH: &str = "/usr/local/bin:/usr/bin:/bin:/opt/c/bin";

/// 1 行の長さ、1 人 (root のほか) がいちどに開けるつながりの数 (入れものを持つ口は、cage.rs が別に数える)、記録のファイルの大きさ
/// (こえたら aiosd.log.1 に)
const LINE_MAX: u64 = 1 << 20;
const CONNS_MAX: u32 = 64;
const LOG_MAX: u64 = 4 << 20;

/// uid ごとの、いま開いているつながりの数
static CONNS: Mutex<std::collections::BTreeMap<u32, u32>> = Mutex::new(std::collections::BTreeMap::new());

/// 変える操作は 1 つずつ (aipkg を 2 つ同時に動かさない)
static BUSY: Mutex<()> = Mutex::new(());

fn main() {
    // 読み手のいなくなった口に書いても終わらない
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let _ = std::fs::remove_file(SOCK);
    let l = match UnixListener::bind(SOCK) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("aiosd: {}: {}", SOCK, e);
            std::process::exit(1);
        }
    };
    // だれでもつなげる (できることは相手によって決める)
    let _ = std::fs::set_permissions(SOCK, std::os::unix::fs::PermissionsExt::from_mode(0o666));
    println!("aiosd: listening on {}", SOCK);
    boot_check();
    // confirm を待っているあいだに電源が切れた (起動の nftables.service は新しい決まりを入れた): 前のものにもどす
    if std::path::Path::new(config::FW_PENDING).exists() {
        fw_revert("not confirmed before the reboot");
    }
    config::fw_boot_sync();
    for c in l.incoming().flatten() {
        let Some((pid, uid, _)) = peer(&c) else { continue };
        {
            let mut n = CONNS.lock().unwrap_or_else(|e| e.into_inner());
            let n = n.entry(uid).or_default();
            if uid != 0 && *n >= CONNS_MAX {
                continue;
            }
            *n += 1;
        }
        // 動かせなければ、閉じたものごと捨てられて、数ももどる
        let seat = Seat(uid);
        let _ = std::thread::Builder::new().spawn(move || serve(c, pid, uid, seat));
    }
}

/// CONNS に数えた 1 つ。なくなると、数をもどす
struct Seat(u32);

impl Drop for Seat {
    fn drop(&mut self) {
        let mut n = CONNS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(x) = n.get_mut(&self.0) {
            *x -= 1;
            if *x == 0 {
                n.remove(&self.0);
            }
        }
    }
}

/// つないだ相手 (pid, uid, gid)
fn peer(c: &UnixStream) -> Option<(i32, u32, u32)> {
    use std::os::fd::AsRawFd;
    let mut cr: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(c.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cr as *mut _ as *mut libc::c_void, &mut len) };
    (r == 0).then_some((cr.pid, cr.uid, cr.gid))
}

fn serve(c: UnixStream, pid: i32, uid: u32, seat: Seat) {
    let Ok(rd) = c.try_clone() else { return };
    let mut w = c;
    let mut held: Option<cage::Cage> = None;
    let mut seat = Some(seat);
    let mut rd = BufReader::new(rd);
    loop {
        let mut line = String::new();
        match (&mut rd).take(LINE_MAX).read_line(&mut line) {
            Ok(n) if n > 0 => {}
            _ => break,
        }
        if line.len() as u64 == LINE_MAX && !line.ends_with('\n') {
            let _ = writeln!(w, "{}", fail("the request is too long"));
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let reply = if req["op"] == "box" { enter_box(&req, uid, pid, &mut held) } else { handle(&req, uid, pid) };
        // 入れものの口は、中のものが動いているあいだ開いたまま。頼みごとのつながりには数えない
        if held.is_some() {
            seat = None;
        }
        if writeln!(w, "{}", reply).and_then(|_| w.flush()).is_err() {
            break;
        }
        // 電源を切るのは、答えを返してから
        if reply["ok"] == true && req["op"] == "power" {
            let _ = Command::new("systemctl").arg(req["action"].as_str().unwrap_or("")).env("PATH", PATH).status();
        }
    }
}

/// 頼んだプロセスを入れものに (1 つの口に 1 つ。口が閉じて held がなくなると、片づく)
fn enter_box(req: &Value, uid: u32, pid: i32, held: &mut Option<cage::Cage>) -> Value {
    let r = if held.is_some() { Err("already in a box".into()) } else { cage::make(req, uid, pid) };
    record(uid, pid, req, if r.is_ok() { 0 } else { 1 });
    match r {
        Ok(c) => {
            *held = Some(c);
            json!({ "ok": true, "status": 0 })
        }
        Err(e) => fail(e),
    }
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

/// root か wheel のグループの人か
fn allowed(uid: u32) -> bool {
    if uid == 0 {
        return true;
    }
    let name = std::fs::read_to_string("/etc/passwd").ok().and_then(|p| {
        p.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|f| f.len() > 2 && f[2].parse() == Ok(uid)).map(|f| f[0].to_string())
    });
    let Some(name) = name else { return false };
    std::fs::read_to_string("/etc/group").is_ok_and(|g| {
        g.lines().any(|l| {
            let f: Vec<&str> = l.split(':').collect();
            f.len() >= 4 && f[0] == "wheel" && f[3].split(',').any(|m| m == name)
        })
    })
}

fn fail(msg: impl std::fmt::Display) -> Value {
    json!({ "ok": false, "err": msg.to_string() })
}

fn handle(req: &Value, uid: u32, pid: i32) -> Value {
    let op = s(req, "op");
    if op == "ping" {
        return json!({ "ok": true, "version": env!("CARGO_PKG_VERSION"), "uid": uid, "allowed": allowed(uid) });
    }
    let cmd: Vec<String> = match op {
        "service" => {
            let (action, name) = (s(req, "action"), s(req, "name"));
            if !matches!(action, "start" | "stop" | "restart" | "enable" | "disable") {
                return fail(format!("service: unknown action {:?} (start stop restart enable disable)", action));
            }
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c)) {
                return fail("service: bad name");
            }
            vec!["systemctl".into(), action.into(), name.into()]
        }
        "pkg" if s(req, "action") == "file" => {
            // 作ったパッケージのファイル (aios build pkg) を入れる
            let paths: Vec<String> = req["paths"].as_array().map(|a| a.iter().filter_map(|n| n.as_str().map(String::from)).collect()).unwrap_or_default();
            if paths.is_empty() || paths.iter().any(|p| !p.starts_with('/') || !p.ends_with(".pkg.tar.zst") || !std::path::Path::new(p).is_file()) {
                return fail("pkg file: give the full paths of .pkg.tar.zst files");
            }
            let mut v = vec!["aipkg".to_string(), "-U".to_string()];
            v.extend(paths);
            v
        }
        "pkg" => {
            let names: Vec<String> = req["names"].as_array().map(|a| a.iter().filter_map(|n| n.as_str().map(String::from)).collect()).unwrap_or_default();
            if names.iter().any(|n| n.is_empty() || n.starts_with('-') || !n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+".contains(c))) {
                return fail("pkg: bad name");
            }
            let flag = match s(req, "action") {
                "install" if !names.is_empty() => "-S",
                "remove" if !names.is_empty() => "-R",
                "upgrade" => "-Syu",
                "refresh" => "-Sy",
                a => return fail(format!("pkg: unknown action {:?} or no names (install remove upgrade refresh)", a)),
            };
            let mut v = vec!["aipkg".to_string(), flag.to_string()];
            v.extend(names);
            v
        }
        "power" => {
            if !matches!(s(req, "action"), "reboot" | "poweroff") {
                return fail("power: reboot or poweroff");
            }
            // 動かすのは答えたあと (serve)
            if !allowed(uid) {
                return deny(uid, pid, req);
            }
            record(uid, pid, req, 0);
            return json!({ "ok": true, "status": 0 });
        }
        "apply" | "rollback" => {
            if !allowed(uid) {
                return deny(uid, pid, req);
            }
            let _busy = BUSY.lock();
            let confirm = req["confirm"].as_u64();
            if confirm.is_some_and(|c| !(10..=3600).contains(&c)) {
                return fail("apply: confirm is seconds from 10 to 3600");
            }
            // もどす先は、いちばん新しい記録 (いま入っているはずのもの) の firewall
            let before = config::history().last().and_then(|&n| config::read_history(n)).map(|r| r["config"]["firewall"].clone());
            let r = if op == "apply" { apply() } else { rollback() };
            let mut r = match r {
                Ok((cfg, rollback_of)) => apply_cfg(&cfg, uid, rollback_of, confirm),
                Err(e) => fail(e),
            };
            // ファイアウォールを入れなおして confirm を待つなら、時計をかける
            if let Some(secs) = r["confirm"].as_u64() {
                fw_wait(r["n"].as_u64().unwrap_or(0), secs, before.unwrap_or(Value::Null));
                r["revert_in_s"] = json!(secs);
            }
            record(uid, pid, req, if r["ok"] == true { 0 } else { 1 });
            return r;
        }
        "confirm" => {
            if !allowed(uid) {
                return deny(uid, pid, req);
            }
            let r = match std::fs::read_to_string(config::FW_PENDING).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
                Some(p) => {
                    let _ = std::fs::remove_file(config::FW_PENDING);
                    println!("aiosd: firewall of record {} confirmed", p["n"]);
                    json!({ "ok": true, "status": 0, "confirmed": p["n"] })
                }
                None => fail("confirm: nothing is waiting (no firewall apply with confirm)"),
            };
            record(uid, pid, req, if r["ok"] == true { 0 } else { 1 });
            return r;
        }
        "src" | "kernel" => {
            if !allowed(uid) {
                return deny(uid, pid, req);
            }
            let _busy = BUSY.lock();
            let r = if op == "src" { src_init() } else { kernel(s(req, "action"), s(req, "path")) };
            let r = match r {
                Ok(msg) => json!({ "ok": true, "status": 0, "out": msg }),
                Err(e) => fail(e),
            };
            record(uid, pid, req, if r["ok"] == true { 0 } else { 1 });
            return r;
        }
        _ => return fail(format!("unknown op {:?} (ping service pkg power apply rollback confirm src kernel)", op)),
    };
    if !allowed(uid) {
        return deny(uid, pid, req);
    }
    let _busy = BUSY.lock();
    match Command::new(&cmd[0]).args(&cmd[1..]).env("PATH", PATH).stdin(std::process::Stdio::null()).output() {
        Ok(o) => {
            let status = o.status.code().unwrap_or(-1);
            record(uid, pid, req, status);
            json!({
                "ok": o.status.success(),
                "status": status,
                "cmd": cmd.join(" "),
                "out": String::from_utf8_lossy(&o.stdout),
                "err": String::from_utf8_lossy(&o.stderr),
            })
        }
        Err(e) => fail(format!("{}: {}", cmd[0], e)),
    }
}

fn deny(uid: u32, pid: i32, req: &Value) -> Value {
    // 長いものは頭だけ (ふつうの人が記録をうめられないように)
    let text = req.to_string();
    let short = (text.len() > 300).then(|| json!(format!("{}...", text.chars().take(300).collect::<String>())));
    record(uid, pid, short.as_ref().unwrap_or(req), -13);
    fail(format!("permission denied: uid {} is not root or in wheel", uid))
}

fn record(uid: u32, pid: i32, req: &Value, status: i32) {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let line = json!({ "t": t, "uid": uid, "pid": pid, "req": req, "status": status });
    if std::fs::metadata(LOG).is_ok_and(|m| m.len() > LOG_MAX) {
        let _ = std::fs::rename(LOG, format!("{}.1", LOG));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(LOG) {
        let _ = writeln!(f, "{}", line);
    }
}

// ---- /etc/aios.json ----

/// apply: いまの /etc/aios.json
fn apply() -> Result<(Value, Option<u64>), String> {
    Ok((config::load(config::PATH)?, None))
}

/// rollback: 最後の apply の前の設定。/etc/aios.json をそれに戻し、最後の apply で入れたパッケージのうち
/// 前の設定にないものを外す
fn rollback() -> Result<(Value, Option<u64>), String> {
    let h = config::history();
    let (Some(&last), Some(&prev)) = (h.last(), h.len().checked_sub(2).and_then(|i| h.get(i))) else {
        return Err("rollback: nothing to roll back to (needs two applies in /var/lib/aios/history)".into());
    };
    let (l, p) = (config::read_history(last).ok_or("rollback: cannot read the last record")?, config::read_history(prev).ok_or("rollback: cannot read the record before")?);
    let cfg = p["config"].clone();
    config::save(&cfg)?;
    let keep: Vec<&str> = cfg["pkg"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
    let drop: Vec<String> = l["installed"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).filter(|n| !keep.contains(n)).map(String::from).collect()).unwrap_or_default();
    if !drop.is_empty() {
        let _ = Command::new("aipkg").arg("-R").args(&drop).env("PATH", PATH).stdin(std::process::Stdio::null()).output();
    }
    Ok((cfg, Some(last)))
}

/// cfg にそろえて、記録を残す。confirm (秒) は aios.json の firewall.confirm より先
fn apply_cfg(cfg: &Value, uid: u32, rollback_of: Option<u64>, confirm: Option<u64>) -> Value {
    let mut steps = match config::plan(cfg) {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    let mut wait = None;
    for st in steps.iter_mut() {
        if let config::Act::Firewall(_, c) = &mut st.act {
            if let Some(x) = confirm {
                *c = x;
            }
            if *c > 0 {
                wait = Some(*c);
            }
        }
    }
    let mut done = Vec::new();
    let mut installed: Vec<String> = Vec::new();
    let mut all_ok = true;
    for st in &steps {
        let (ok, out) = config::exec(st, PATH);
        all_ok &= ok;
        if let (true, config::Act::Run(cmd)) = (ok, &st.act)
            && cmd.first().map(String::as_str) == Some("aipkg")
            && cmd.get(1).map(String::as_str) == Some("-S")
        {
            installed.extend(cmd[2..].iter().cloned());
        }
        let mut j = st.json();
        j["ok"] = json!(ok);
        let tail: String = out.chars().rev().take(2000).collect::<Vec<_>>().into_iter().rev().collect();
        j["out"] = json!(tail);
        done.push(j);
    }
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let n = config::write_history(&json!({ "t": t, "uid": uid, "config": cfg, "steps": done, "installed": installed, "rollback_of": rollback_of }));
    let fw_ok = done.iter().any(|d| d["what"] == "firewall" && d["ok"] == true);
    let mut r = json!({ "ok": all_ok, "n": n, "steps": done });
    if let (Some(c), true) = (wait, fw_ok) {
        r["confirm"] = json!(c);
    }
    r
}

// ---- ファイアウォールの confirm (Linux にはない: iptables-apply や netplan try にあたるものを、apply そのものに) ----

/// confirm を待つ: 記録 (/var/lib/aios/firewall-pending.json) を残して、secs 秒たっても残っていれば、もどす
fn fw_wait(n: u64, secs: u64, prev: Value) {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let p = json!({ "n": n, "deadline": t + secs, "confirm": secs, "prev": prev });
    let _ = config::file::put(config::FW_PENDING, p.to_string() + "\n", None);
    println!("aiosd: firewall of record {} loaded; reverted in {} s unless confirmed (aios confirm)", n, secs);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(secs));
        let _busy = BUSY.lock();
        let still = std::fs::read_to_string(config::FW_PENDING).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        if still.is_some_and(|p| p["n"].as_u64() == Some(n)) {
            fw_revert(&format!("not confirmed in {} s", secs));
        }
    });
}

/// 前の決まりにもどす: nft -f で入れる前の決まりを入れなおし、/etc/nftables.conf と /etc/aios.json の firewall も前のものに。
/// 記録 (history) にも残す
fn fw_revert(why: &str) {
    let Some(p) = std::fs::read_to_string(config::FW_PENDING).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return };
    let nft = config::nft().unwrap_or("nft");
    let o = Command::new(nft).args(["-f", config::FW_PREV]).env("PATH", PATH).stdin(std::process::Stdio::null()).output();
    let (ok, out) = match o {
        Ok(o) => (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))),
        Err(e) => (false, format!("{}: {}", nft, e)),
    };
    match std::fs::read_to_string(config::FW_PREV_CONF) {
        Ok(t) => {
            let _ = config::file::put(config::NFT_CONF, &t, None);
            config::fw_record(&t);
        }
        Err(_) => {
            let _ = std::fs::remove_file(config::NFT_CONF);
            let _ = std::fs::remove_file(config::FW_STATE);
        }
    }
    // aios.json が (人の書きかけなどで) 読めなければ、さわらない。記録には、入れたときのものを
    let now = config::load_to_change(config::PATH);
    let readable = now.is_ok();
    let mut cfg = now.unwrap_or_else(|e| {
        println!("aiosd: {}: its firewall is left as it is", e);
        p["n"].as_u64().and_then(config::read_history).map_or_else(|| json!({}), |r| r["config"].clone())
    });
    if let Some(m) = cfg.as_object_mut() {
        if p["prev"].is_null() {
            m.remove("firewall");
        } else {
            m.insert("firewall".into(), p["prev"].clone());
        }
    }
    if readable && let Err(e) = config::save(&cfg) {
        println!("aiosd: {}", e);
    }
    // さいごに消す (途中で電源が切れたら、起動してからもう 1 度もどす)
    let _ = std::fs::remove_file(config::FW_PENDING);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let step = json!({ "what": "firewall", "from": format!("record {}", p["n"]), "to": "the rules before it", "do": format!("revert: {}", why), "ok": ok, "out": out });
    let n = config::write_history(&json!({ "t": t, "uid": 0, "config": cfg, "steps": [step], "installed": [], "revert_of": p["n"] }));
    println!("aiosd: firewall of record {} reverted ({}); record {}", p["n"], why, n);
    record(0, 0, &json!({ "op": "revert", "of": p["n"], "why": why }), if ok { 0 } else { 1 });
}

// ---- 改造 (段階 4) ----

const SRC: &str = "/usr/src/aios";

/// /usr/src/aios を wheel の人が書ける場所にする (中身は作らない)
fn src_init() -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(SRC).map_err(|e| format!("{}: {}", SRC, e))?;
    let gid = std::fs::read_to_string("/etc/group")
        .ok()
        .and_then(|g| g.lines().find_map(|l| l.strip_prefix("wheel:")?.split(':').nth(1)?.parse::<u32>().ok()))
        .ok_or("no wheel group")?;
    let c = std::ffi::CString::new(SRC).unwrap_or_default();
    if unsafe { libc::chown(c.as_ptr(), 0, gid) } != 0 {
        return Err(format!("chown {}: {}", SRC, std::io::Error::last_os_error()));
    }
    // setgid: 中に作るものも wheel のグループになる
    std::fs::set_permissions(SRC, std::fs::Permissions::from_mode(0o2775)).map_err(|e| format!("chmod {}: {}", SRC, e))?;
    // 持ち主 (root) と git を動かす人 (wheel の人) がちがうので、git は「dubious ownership」で止まる。
    // git のシステムの設定 (git のパッケージの backup なので、上げても残る) に、ここは安全と書く
    const GITCONFIG: &str = "/etc/gitconfig";
    if let Ok(g) = std::fs::read_to_string(GITCONFIG)
        && !g.lines().any(|l| l.trim() == format!("directory = {}", SRC))
    {
        let add = format!("{}[safe]\n\tdirectory = {}\n", if g.is_empty() || g.ends_with('\n') { "" } else { "\n" }, SRC);
        config::file::put(GITCONFIG, g + &add, None).map_err(|e| format!("{}: {}", GITCONFIG, e))?;
    }
    Ok(format!("{} (root:wheel 2775)\n", SRC))
}

// ESP (/boot) の中のカーネルと起動の一覧 (systemd-boot と同じ entry)
const ENTRIES: &str = "/boot/loader/entries";
const IMAGE: &str = "/boot/Image";
const PREV: &str = "/boot/Image.prev";
/// 試している新しいカーネル。entry は aios-new+LEFT-DONE.conf (state::boot_new_entry)
const NEW: &str = "/boot/Image.new";
/// 新しいカーネルを試す回数 (ローダーが起動のたびに名前の LEFT を減らし、0 になった entry はうしろに並ぶ)
const NEW_TRIES: u32 = 1;
/// 前の作りで aiboot が読んでいた、試す回数のファイル (いまは使わない)
const OLD_TRY: &str = "/boot/loader/try";

/// 起動したときに: 試していた新しいカーネルで起動できたか、ローダーがほかのもので起動したか
fn boot_check() {
    let _ = std::fs::remove_file(OLD_TRY);
    let Some((_, tries)) = state::boot_new_entry() else {
        // entry のない Image.new は、途中で止まった install の残り
        let _ = std::fs::remove_file(NEW);
        return;
    };
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let words: Vec<&str> = cmdline.split_whitespace().collect();
    let (msg, why, status) = if words.contains(&"aios.new=1") {
        match promote() {
            Ok(()) => ("the new kernel booted".to_string(), String::new(), 0),
            Err(e) => {
                eprintln!("aiosd: {}", e);
                (format!("the new kernel booted, but making it /boot/Image failed: {}", e), String::new(), 2)
            }
        }
    } else {
        // わけ: aiboot が渡したもの (load) か、数えから (ローダーが試した: unfinished、試していない: chosen)
        let why = words.iter().find_map(|w| w.strip_prefix("aios.fallback_why=")).map(String::from).unwrap_or_else(|| {
            if matches!(tries, Some((0, _))) { "unfinished" } else { "chosen" }.to_string()
        });
        let what = match why.as_str() {
            "unfinished" => "the new kernel did not finish booting (it was tried, but aiosd did not start; reset went back)",
            "load" => "the new kernel could not be loaded (the firmware's LoadImage failed: not a bootable Image)",
            _ => "another entry was chosen in the boot menu (the new kernel was not tried)",
        };
        cancel();
        (format!("{}; /boot/Image is the old one", what), why, 1)
    };
    println!("aiosd: {}", msg);
    let mut req = json!({ "op": "boot", "result": msg });
    if !why.is_empty() {
        req["why"] = json!(why);
    }
    record(0, std::process::id() as i32, &req, status);
}

/// 試していた新しいカーネルで起動できた: /boot/Image にして (前のものは /boot/Image.prev と一覧の
/// 「previous kernel」)、試す entry を消す。/boot/Image がないときを作らない (そこで電源が切れると起動できない) ように、前のものは
/// 写してから
fn promote() -> Result<(), String> {
    if let Ok(old) = std::fs::read(IMAGE) {
        // ESP に 4 つめは入らないかもしれないので、もっと前のものを先に消す
        let _ = std::fs::remove_file(PREV);
        config::file::put(PREV, old, None).map_err(|e| format!("{} -> {}: {}", IMAGE, PREV, e))?;
    }
    std::fs::rename(NEW, IMAGE).map_err(|e| format!("{} -> {}: {}", NEW, IMAGE, e))?;
    prev_entry()?;
    cancel();
    Ok(())
}

/// 試すのをやめる: 試す entry と /boot/Image.new を消す (/boot/Image はそのまま)
fn cancel() {
    while let Some((name, _)) = state::boot_new_entry() {
        if std::fs::remove_file(format!("{}/{}", ENTRIES, name)).is_err() {
            break;
        }
    }
    let _ = std::fs::remove_file(NEW);
}

/// カーネルの Image か、aikernel のパッケージ (.pkg.tar.zst) の中の boot/Image
fn read_kernel(path: &str) -> Result<Vec<u8>, String> {
    if !path.ends_with(".pkg.tar.zst") {
        return std::fs::read(path).map_err(|e| e.to_string());
    }
    let o = std::process::Command::new("tar").args(["-xOf", path, "boot/Image"]).output().map_err(|e| format!("tar: {}", e))?;
    if !o.status.success() || o.stdout.is_empty() {
        return Err(format!("no boot/Image in the package {}", String::from_utf8_lossy(&o.stderr).trim()).trim_end().into());
    }
    Ok(o.stdout)
}

/// 新しいカーネルを試す / やめる。試すのは systemd-boot と同じ boot counting (doc/tools.md の「改造」)
fn kernel(action: &str, path: &str) -> Result<String, String> {
    match action {
        "install" => {
            let new = read_kernel(path).map_err(|e| format!("{}: {}", path, e))?;
            image::check(&new).map_err(|e| format!("{}: {}", path, e))?;
            cancel();
            config::file::put(NEW, &new, None).map_err(|e| format!("{}: {}", NEW, e))?;
            // sort-key があるので、残りがあるあいだは一覧の先頭 (default の aios* に当たる)。
            // options は今の aios.conf と同じに、aiosd が見分けるための aios.new=1 を足す
            let name = format!("aios-new+{}.conf", NEW_TRIES);
            let text = format!("title   aios (new kernel)\nsort-key aios\nlinux   /Image.new\n{}options aios.new=1\n", options("aios.conf"));
            std::fs::create_dir_all(ENTRIES).map_err(|e| format!("{}: {}", ENTRIES, e))?;
            config::file::put(&format!("{}/{}", ENTRIES, name), text, None).map_err(|e| format!("{}/{}: {}", ENTRIES, name, e))?;
            show_menu();
            Ok(format!(
                "{} <- {} ({} bytes), {}/{}. reboot to try it: if it boots, it becomes {} (the old one {}); if not, the next boot goes back to the old one\n",
                NEW,
                path,
                new.len(),
                ENTRIES,
                name,
                IMAGE,
                PREV
            ))
        }
        "revert" => {
            if state::boot_new_entry().is_some() {
                cancel();
                return Ok(format!("stopped trying the new kernel ({} removed). {} stays\n", NEW, IMAGE));
            }
            // 書きかけの /boot/Image で起動することのないように、前のものは名前を変えて置く
            let a = std::fs::read(IMAGE).map_err(|e| format!("{}: {}", IMAGE, e))?;
            if !std::path::Path::new(PREV).exists() {
                return Err(format!("{}: not there (nothing to revert to)", PREV));
            }
            std::fs::rename(PREV, IMAGE).map_err(|e| format!("{} -> {}: {}", PREV, IMAGE, e))?;
            config::file::put(PREV, &a, None).map_err(|e| format!("{}: {}", PREV, e))?;
            Ok(format!("{} and {} swapped. reboot to use it\n", IMAGE, PREV))
        }
        a => Err(format!("kernel: unknown action {:?} (install revert)", a)),
    }
}

/// entry の options の行 (root= など) と initrd の行 (CPU のマイクロコード)
fn options(entry: &str) -> String {
    std::fs::read_to_string(format!("{}/{}", ENTRIES, entry))
        .unwrap_or_default()
        .lines()
        .filter(|l| matches!(l.split_whitespace().next(), Some("options" | "initrd")))
        .map(|l| format!("{}\n", l))
        .collect()
}

/// 起動の一覧に前のカーネルを出す (prev-aios.conf。default の aios* には当たらない名前)
fn prev_entry() -> Result<(), String> {
    std::fs::create_dir_all(ENTRIES).map_err(|e| format!("{}: {}", ENTRIES, e))?;
    let text = format!("title   aios (previous kernel)\nlinux   /Image.prev\n{}", options("aios.conf"));
    config::file::put(&format!("{}/prev-aios.conf", ENTRIES), text, None).map_err(|e| format!("{}: {}", ENTRIES, e))?;
    show_menu();
    Ok(())
}

/// 一覧が出るように、loader.conf の timeout 0 を 3 秒にする
fn show_menu() {
    let conf = "/boot/loader/loader.conf";
    if let Ok(t) = std::fs::read_to_string(conf) {
        let fixed: Vec<String> = t.lines().map(|l| if l.split_whitespace().collect::<Vec<_>>() == ["timeout", "0"] { "timeout 3".to_string() } else { l.to_string() }).collect();
        let _ = config::file::put(conf, fixed.join("\n") + "\n", None);
    }
}
