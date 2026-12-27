// aios の状態の木 (aios get、doc/tools.md の「状態の木 (aios get)」)。/proc /etc /var/lib/aipkg などから集めて 1 つの JSON にする。
// 読むだけなので root でなくてよい (読めないものは入れない)
use crate::trial;
use serde_json::{Map, Value, json};
use std::fs;

/// 木の一番上の名前 (この順に出す)。health はほかの根から見たて (いちばん上: まずここを見る)
pub const ROOTS: [&str; 12] = ["health", "host", "kernel", "mem", "disk", "proc", "service", "pkg", "net", "user", "boot", "log"];

#[path = "heat.rs"]
mod heat;
#[path = "crash.rs"]
pub mod crash;
#[path = "events.rs"]
pub mod events;
#[path = "initctl.rs"]
mod initctl;
#[path = "klog.rs"]
pub mod klog;
#[path = "netlook.rs"]
#[allow(dead_code)]
pub mod netlook;
#[path = "pkglog.rs"]
#[allow(dead_code)]
pub mod pkglog;

fn read(path: &str) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// root の名前の部分だけ集める (aios get kernel なら kernel だけ見る)
pub fn collect(root: &str) -> Option<Value> {
    Some(match root {
        "health" => health(),
        "host" => host(),
        "kernel" => kernel(),
        "mem" => mem(),
        "disk" => disk(),
        "proc" => procs(),
        "service" => services(),
        "pkg" => pkg(),
        "net" => net(),
        "user" => users(),
        "boot" => boot(),
        "log" => log(),
        _ => return None,
    })
}

pub fn collect_all() -> Value {
    let mut m = Map::new();
    for r in ROOTS {
        if let Some(v) = collect(r) {
            m.insert(r.into(), v);
        }
    }
    Value::Object(m)
}

/// 点でつないだ PATH の値。配列は番号か、name / mount / pid が同じもの
pub fn select<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for key in path {
        cur = match cur {
            Value::Object(m) => m.get(*key)?,
            Value::Array(a) => match key.parse::<usize>().ok().and_then(|i| a.get(i)) {
                Some(x) if !a.iter().any(|e| has_name(e, key)) => x,
                _ => a.iter().find(|e| has_name(e, key))?,
            },
            _ => return None,
        };
    }
    Some(cur)
}

fn has_name(e: &Value, key: &str) -> bool {
    ["name", "mount", "pid"].iter().any(|k| match &e[*k] {
        Value::String(s) => s == key,
        Value::Number(n) => n.to_string() == key,
        _ => false,
    })
}

/// sysctl のような行 (PATH = 値)。配列の要素は名前があれば名前で
pub fn flatten(prefix: &str, v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                flatten(&join(prefix, k), x, out);
            }
        }
        Value::Array(a) if a.iter().all(|e| !e.is_object() && !e.is_array()) => {
            let items: Vec<String> = a.iter().map(scalar).collect();
            out.push(format!("{} = [{}]", prefix, items.join(", ")));
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                // プロセスは名前が重なるので pid で、ディスクはマウント先で、ほかは名前で
                let key = ["pid", "mount", "name"].iter().find_map(|k| match &x[*k] {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                });
                flatten(&join(prefix, &key.unwrap_or_else(|| i.to_string())), x, out);
            }
        }
        _ => out.push(format!("{} = {}", prefix, scalar(v))),
    }
}

fn join(a: &str, b: &str) -> String {
    if a.is_empty() { b.to_string() } else { format!("{}.{}", a, b) }
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        x => x.to_string(),
    }
}

// ---- host ----

fn uname() -> (String, String, String) {
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    unsafe { libc::uname(&mut u) };
    let s = |f: &[libc::c_char]| unsafe { std::ffi::CStr::from_ptr(f.as_ptr()) }.to_string_lossy().into_owned();
    (s(&u.release), s(&u.nodename), s(&u.machine))
}

/// aipkg が入れたパッケージ (名前 → 版)。/var/lib/aipkg/local/NAME-VER-REL
pub fn installed() -> Map<String, Value> {
    let mut m = Map::new();
    let Ok(dir) = fs::read_dir("/var/lib/aipkg/local") else { return m };
    for e in dir.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        // 名前に - が入ることがあるので、後ろから 2 つ (版と rel) を外す
        let mut parts: Vec<&str> = n.rsplitn(3, '-').collect();
        if parts.len() == 3 {
            parts.reverse();
            m.insert(parts[0].to_string(), json!(format!("{}-{}", parts[1], parts[2])));
        }
    }
    m
}

fn host() -> Value {
    let (_, node, machine) = uname();
    let name = read("/etc/hostname").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or(node);
    let base = installed().get("base").and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    json!({ "name": name, "os": os_name(&base), "arch": machine })
}

/// OS の名前: /etc/os-release の NAME と VARIANT (「aios (aikernel)」) と base の版。
/// VARIANT は Arch Linux から作った aios (main ブランチ) と、カーネルから作った aios を見分ける
pub fn os_name(version: &str) -> String {
    let rel = read("/etc/os-release").unwrap_or_default();
    let field = |k: &str| rel.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=').map(|v| v.trim().trim_matches('"').to_string())).filter(|v| !v.is_empty());
    let name = field("NAME").unwrap_or_else(|| "aios".into());
    let variant = field("VARIANT").map_or(String::new(), |v| format!(" ({})", v));
    format!("{}{} {}", name, variant, version).trim().to_string()
}

// ---- kernel ----

fn kernel() -> Value {
    let (release, _, _) = uname();
    let uptime: f64 = read("/proc/uptime").and_then(|u| u.split_whitespace().next()?.parse().ok()).unwrap_or(0.0);
    let cpus = read("/proc/cpuinfo").map_or(0, |c| c.lines().filter(|l| l.starts_with("processor")).count());
    let modules: Vec<Value> = read("/proc/modules")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().next().map(|n| json!(n)))
        .collect();
    let mut k = json!({
        "release": release,
        "cmdline": read("/proc/cmdline").unwrap_or_default().trim(),
        "uptime_s": (uptime * 10.0).round() / 10.0,
        "cpus": cpus,
        "modules": modules,
    });
    // aios だけにあるもの (Linux の /proc/kmsg は読むと待つので、/proc/bkl があるときだけ)
    if let Some(b) = read("/proc/bkl") {
        k["bkl"] = bkl(&b);
        if let Some(t) = read("/proc/kmsg") {
            let lines: Vec<&str> = t.lines().collect();
            let tail: Vec<Value> = lines[lines.len().saturating_sub(10)..].iter().map(|l| json!(l)).collect();
            k["kmsg_tail"] = Value::Array(tail);
        }
        // /proc/sys (aios のものは少ないので、ぜんぶ。Linux では多すぎるので出さない)
        let mut sc = Map::new();
        for (name, v) in crate::sysctl::all() {
            sc.insert(name, json!(v));
        }
        k["sysctl"] = Value::Object(sc);
    }
    k
}

/// /proc/bkl の「all」の行と、長く持ったものの上から 5 つ
fn bkl(text: &str) -> Value {
    let mut out = json!({});
    if let Some(all) = text.lines().find(|l| l.starts_with("all")) {
        let n: Vec<f64> = all.split_whitespace().filter_map(|w| w.trim_end_matches('%').parse().ok()).collect();
        if n.len() >= 4 {
            out = json!({ "wait_ms": n[0], "wait_pct": n[1], "hold_ms": n[2], "hold_pct": n[3] });
        }
    }
    let top: Vec<Value> = text
        .lines()
        .skip_while(|l| !l.starts_with("hold の長いもの"))
        .skip(1)
        .take(5)
        .filter_map(|l| {
            // 「名前 回数 合計 ms 平均 us」。名前に空白が入ることがある ((page fault)) ので後ろから読む
            let w: Vec<&str> = l.split_whitespace().collect();
            let n = w.len();
            (n >= 6 && w[n - 1] == "us").then(|| {
                json!({ "name": w[..n - 5].join(" "), "count": w[n - 5].parse::<u64>().unwrap_or(0), "total_ms": w[n - 4].parse::<f64>().unwrap_or(0.0) })
            })
        })
        .collect();
    out["top"] = Value::Array(top);
    out
}

// ---- mem / disk ----

fn meminfo() -> Map<String, Value> {
    read("/proc/meminfo")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.to_string(), json!(v.split_whitespace().next()?.parse::<u64>().ok()?)))
        })
        .collect()
}

fn mem() -> Value {
    let m = meminfo();
    let g = |k: &str| m.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
    let avail = if m.contains_key("MemAvailable") { g("MemAvailable") } else { g("MemFree") };
    json!({
        "total_kib": g("MemTotal"),
        "used_kib": g("MemTotal").saturating_sub(avail),
        "swap_total_kib": g("SwapTotal"),
        "swap_used_kib": g("SwapTotal").saturating_sub(g("SwapFree")),
    })
}

fn statvfs(path: &str) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let bs = s.f_frsize as u64;
    Some(((s.f_blocks - s.f_bfree) as u64 * bs / 1024, s.f_blocks as u64 * bs / 1024))
}

fn disk() -> Value {
    let mut out = Vec::new();
    for l in read("/proc/mounts").unwrap_or_default().lines() {
        let w: Vec<&str> = l.split_whitespace().collect();
        if w.len() < 3 || matches!(w[2], "proc" | "sysfs" | "devtmpfs" | "devpts" | "cgroup" | "cgroup2" | "mqueue" | "debugfs" | "securityfs" | "pstore" | "bpf" | "tracefs" | "configfs" | "fusectl") {
            continue;
        }
        let Some((used, total)) = statvfs(w[1]) else { continue };
        out.push(json!({ "mount": w[1], "dev": w[0], "fs": w[2], "used_kib": used, "total_kib": total }));
    }
    Value::Array(out)
}

// ---- proc ----

fn procs() -> Value {
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir("/proc") else { return Value::Array(out) };
    for e in dir.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Some(stat) = read(&format!("/proc/{}/stat", pid)) else { continue };
        let (Some(l), Some(r)) = (stat.find('('), stat.rfind(')')) else { continue };
        let f: Vec<&str> = stat[r + 1..].split_whitespace().collect();
        let num = |i: usize| f.get(i - 3).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
        let rss = read(&format!("/proc/{}/status", pid))
            .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:"))?.split_whitespace().nth(1)?.parse::<u64>().ok())
            .unwrap_or(0);
        let cmd = fs::read(format!("/proc/{}/cmdline", pid)).map(|b| String::from_utf8_lossy(&b).replace('\0', " ").trim().to_string()).unwrap_or_default();
        out.push(json!({
            "pid": pid,
            "ppid": num(4),
            "name": &stat[l + 1..r],
            "state": f.first().copied().unwrap_or("?"),
            "threads": num(20),
            "cpu_s": (num(14) + num(15)) as f64 / 100.0,
            "rss_kib": rss,
            "cmd": cmd,
        }));
    }
    out.sort_by_key(|p| p["pid"].as_u64());
    Value::Array(out)
}

// ---- service ----

fn services() -> Value {
    let enabled = crate::unit::enabled();
    let mut active: std::collections::HashMap<String, (String, String)> = Default::default();
    // init に聞く (init がいなければ空)
    for (n, a, sub) in initctl::list().unwrap_or_default() {
        active.insert(n, (a, sub));
    }
    let mut out = Vec::new();
    for (name, u) in crate::unit::load_all() {
        let short = name.strip_suffix(".service").unwrap_or(&name).to_string();
        let (a, sub) = active.get(&name).cloned().unwrap_or(("unknown".into(), String::new()));
        out.push(json!({
            "name": short,
            "active": a,
            "sub": sub,
            "enabled": enabled.contains(&name),
            "description": u.description,
        }));
    }
    Value::Array(out)
}

// ---- pkg ----

fn pkg() -> Value {
    let repos: Vec<Value> = read("/etc/aipkg.conf")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            let name = l.strip_prefix('[')?.strip_suffix(']')?;
            (name != "options").then(|| json!(name))
        })
        .collect();
    json!({ "installed": Value::Object(installed()), "repos": repos })
}

// ---- net ----

fn net() -> Value {
    let look = netlook::look();
    // netlink のない砂場では、前からの口 (ioctl) だけで
    let ifs = look.as_ref().map_or_else(netlook::plain_interfaces, |l| l.interfaces());
    let mut routes: Vec<Value> = crate::netif::routes()
        .into_iter()
        .map(|(dev, dst, gw, prefix)| json!({ "dev": dev, "dst": format!("{}/{}", crate::netif::fmt(dst), prefix), "gw": gw.map(crate::netif::fmt) }))
        .collect();
    if let Some(l) = &look {
        use netlook::rtnl;
        let v6 = l.routes.iter().filter(|r| r.family == rtnl::INET6 && r.typ == rtnl::UNICAST);
        routes.extend(v6.map(|r| json!({ "dev": rtnl::name_of(&l.links, r.oif.unwrap_or(0)), "dst": format!("{}/{}", r.dst.map_or("::".into(), |d| d.to_string()), r.dst_len), "gw": r.gw.map(|g| g.to_string()) })));
    }
    let dns: Vec<Value> = read("/etc/resolv.conf")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_prefix("nameserver").map(|s| json!(s.trim())))
        .collect();
    let listen: Vec<Value> = netlook::listening().iter().map(|l| l.json()).collect();
    json!({ "interfaces": ifs, "routes": routes, "dns": dns, "listen": listen, "firewall": firewall() })
}

/// net.firewall: nftables のいまの様子 (/proc/ai/fw のまとめ: root と wheel の人だけ読める)、aios が入れた決まり
/// (/etc/nftables.conf と、そのあとにだれかが変えたか)、confirm を待っているもの
fn firewall() -> Value {
    let mut f = json!({ "file": crate::config::NFT_CONF, "file_exists": std::path::Path::new(crate::config::NFT_CONF).exists() });
    let rec: Value = read(crate::config::FW_STATE).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    match read("/proc/ai/fw") {
        Some(t) => {
            let lines: Vec<Value> = t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
            if let Some(h) = lines.first() {
                for k in ["active", "conntrack", "tables", "rules", "generation"] {
                    f[k] = h[k].clone();
                }
                f["changed_outside_aios"] = json!(rec["generation"].as_u64().is_some_and(|g| h["generation"].as_u64() != Some(g)));
            }
            let chains: Vec<Value> = lines.iter().filter(|l| l.get("hook").is_some() && l.get("chain").is_some()).map(|c| json!({ "chain": c["chain"], "hook": c["hook"], "priority": c["priority"], "policy": c["policy"], "seen": c["seen"], "to_policy": c["to_policy"] })).collect();
            f["base_chains"] = json!(chains);
            if let Some(d) = lines.iter().find(|l| l.get("drops").is_some()) {
                f["drops"] = d["drops"].clone();
            }
            let recent: Vec<Value> = lines.iter().filter(|l| l.get("ago_ms").is_some() && l.get("hook").is_some()).take(5).cloned().collect();
            f["recent_drops"] = json!(recent);
            if let Some(c) = lines.iter().find_map(|l| l.get("conntrack").filter(|c| c.is_object())) {
                f["conntrack_entries"] = c.clone();
            }
        }
        None => f["error"] = json!("/proc/ai/fw: not readable (root or wheel), or not the aios kernel"),
    }
    if let Some(p) = read(crate::config::FW_PENDING).and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        f["pending_confirm"] = json!({ "record": p["n"], "revert_in_s": p["deadline"].as_u64().unwrap_or(0).saturating_sub(t) });
    }
    f
}

// ---- user ----

fn users() -> Value {
    let groups = read("/etc/group").unwrap_or_default();
    let mut out = Vec::new();
    for l in read("/etc/passwd").unwrap_or_default().lines() {
        let f: Vec<&str> = l.split(':').collect();
        if f.len() < 7 {
            continue;
        }
        let uid: u32 = f[2].parse().unwrap_or(0);
        // ふつうのユーザー (1000 から) と root だけ
        if uid != 0 && uid < 1000 {
            continue;
        }
        let member: Vec<Value> = groups
            .lines()
            .filter_map(|g| {
                let gf: Vec<&str> = g.split(':').collect();
                (gf.len() >= 4 && gf[3].split(',').any(|m| m == f[0])).then(|| json!(gf[0]))
            })
            .collect();
        out.push(json!({ "name": f[0], "uid": uid, "home": f[5], "shell": f[6], "groups": member }));
    }
    Value::Array(out)
}

// ---- boot ----

/// 新しいカーネルを試した最後の起動の結果 (aiosd が残したもの。なければ null)
fn boot_last() -> Value {
    aiosd_log()
        .into_iter()
        .rev()
        .find(|r| r["req"]["op"] == "boot")
        .map(|r| {
            let mut l = json!({ "t": r["t"], "result": r["req"]["result"], "status": r["status"] });
            // 新しいカーネルで起動しなかったわけ (unfinished / load / chosen)
            if !r["req"]["why"].is_null() {
                l["why"] = r["req"]["why"].clone();
            }
            l
        })
        .unwrap_or_default()
}

fn boot() -> Value {
    let list = |dir: &str| -> Vec<Value> {
        let mut v: Vec<String> = fs::read_dir(dir).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        v.sort();
        v.into_iter().map(Value::from).collect()
    };
    let kernels: Vec<Value> = list("/boot").into_iter().filter(|n| n.as_str().is_some_and(|s| s.starts_with("Image"))).collect();
    let new = trial::entry();
    // boot counting (doc/tools.md の「改造」): new は試している新しいカーネルの entry、try はその残りの回数
    // (どちらも試していなければ null)。last は aiosd が残した最後の起動の結果
    json!({
        "esp": "/boot",
        "kernels": kernels,
        "entries": list(trial::ENTRIES),
        "new": new.as_ref().map(|n| n.0.clone()),
        "try": new.and_then(|n| n.1).map(|t| t.0),
        "prev": fs::metadata(trial::PREV).is_ok(),
        "last": boot_last(),
    })
}

// ---- log ----

/// aiosd がしたこと (/var/log/aiosd.log、1 行 1 つの JSON)
const AIOSD_LOG: &str = "/var/log/aiosd.log";
/// log に出す新しいものの数
const LOG_TAIL: usize = 20;

fn aiosd_log() -> Vec<Value> {
    read(AIOSD_LOG).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// 起きたことの 1 本 (events.rs)、aiosd の新しい記録と、apply の記録 (/var/lib/aios/history) と、ap の記録 (回ごと) の一覧
fn log() -> Value {
    let all = aiosd_log();
    // pid は呼んだプロセス (配列の名前に pid を使わないように caller に)
    let aiosd: Vec<Value> = all[all.len().saturating_sub(LOG_TAIL)..]
        .iter()
        .map(|r| json!({ "t": r["t"], "uid": r["uid"], "pid": r["pid"], "op": r["req"]["op"], "req": r["req"], "status": r["status"] }))
        .collect();
    let mut hist: Vec<(u64, Value)> = fs::read_dir("/var/lib/aios/history")
        .map(|d| {
            d.flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().strip_suffix(".json")?.parse::<u64>().ok()?;
                    let h: Value = serde_json::from_str(&read(&e.path().display().to_string())?).ok()?;
                    let ok = h["steps"].as_array().is_none_or(|s| s.iter().all(|x| x["ok"] == true));
                    Some((n, json!({ "n": n, "t": h["t"], "uid": h["uid"], "ok": ok, "steps": h["steps"].as_array().map_or(0, |s| s.len()), "rollback_of": h["rollback_of"] })))
                })
                .collect()
        })
        .unwrap_or_default();
    hist.sort_by_key(|h| h.0);
    let apply: Vec<Value> = hist.into_iter().rev().take(LOG_TAIL).rev().map(|h| h.1).collect();
    let runs = pkglog::read();
    let pkg: Vec<Value> = runs[runs.len().saturating_sub(LOG_TAIL)..].iter().map(|r| r.json()).collect();
    let all = crash::saved();
    let short = |r: &Value| json!({ "n": r["n"], "t": r["t"], "name": r["name"], "pid": r["pid"], "uid": r["uid"], "service": r["service"], "signal": crash::signal_name(r["signal"].as_i64().unwrap_or(0)), "why": r["why"], "in": crash::culprit(r).map(crash::frame) });
    let crashes: Vec<Value> = all[all.len().saturating_sub(LOG_TAIL)..].iter().map(short).collect();
    let all = events::all();
    json!({ "events": all[all.len().saturating_sub(LOG_TAIL)..], "aiosd": aiosd, "apply": apply, "pkg": pkg, "crash": crashes })
}

// ---- health ----
//
// いまの見たて (aios get health): ほかの根と /proc/ai から「どこがおかしいか」を集め、1 つずつ status (ok / info / warn /
// crit)、what (何が)、hint (次に使う道具: aios get、aish のツール、コマンド) を出す。いちばん悪いものが全体の status。
// AI がまず見るところ。読めないもの (/proc/ai は root と wheel) は見ずに、そう書く。ネットへは出ない (net は口や道の
// 姿だけ: 出てためすのは aios net。ap -Qu はいちばん新しい ap -Sy の同期データベースとくらべる)

/// 1 つの見たて
fn check(name: &str, status: &str, what: String, hint: &str) -> Value {
    let mut c = json!({ "name": name, "status": status, "what": what });
    if !hint.is_empty() && status != "ok" {
        c["hint"] = json!(hint);
    }
    c
}

fn rank(s: &str) -> u8 {
    match s {
        "crit" => 3,
        "warn" => 2,
        "info" => 1,
        _ => 0,
    }
}

/// KiB を読みやすく
fn kib(k: u64) -> String {
    if k >= 1 << 20 { format!("{:.1} GiB", k as f64 / (1u64 << 20) as f64) } else { format!("{} MiB", k >> 10) }
}

/// GPU がしくじったと、NVIDIA のドライバー (RM) がカーネルの記録に書いたか (いまは起動から now 秒)。止まっていれば、RM の見はり
/// (RC watchdog) が 8 秒ごとに書きつづけるので、30 秒より新しければ、いまも止まっている
fn gpu(kmsg: &str, now: f64) -> Option<(&'static str, String)> {
    let hits = |what: &str| -> Vec<(f64, &str)> {
        let at = |l: &str| l.strip_prefix('[')?.split(']').next()?.trim().parse().ok();
        kmsg.lines().filter(|l| l.contains(what) && (l.contains("NVRM: ") || l.contains("] nvidia"))).map(|l| (at(l).unwrap_or(0.0), l.split_once("] ").map_or(l, |x| x.1))).collect()
    };
    let locked = hits("GPU is probably locked");
    let xids = hits("NVRM: Xid (");
    // 79: PCIe から消えた、119 と 120: GSP (GPU の中の管理のプロセッサ) が答えない。ほかの番号は、使っていたプログラムだけのもの
    let dead = xids.iter().rfind(|x| x.1.split("): ").nth(1).and_then(|n| n.split(',').next()).is_some_and(|n| matches!(n, "79" | "119" | "120")));
    if let (Some(first), Some(last)) = (locked.first(), locked.last()) {
        let ago = now - last.0;
        return Some(if ago < 30.0 {
            ("crit", format!("the GPU has stopped responding (first seen {:.0} s after boot, last {:.0} s ago)", first.0, ago.max(0.0)))
        } else {
            ("warn", format!("the GPU stopped responding {:.0} s after boot; not reported again for {:.0} s", first.0, ago))
        });
    }
    if let Some(d) = dead {
        return Some(("crit", format!("the GPU is gone: {}", d.1)));
    }
    // 起動のとき: RM か画面のところが始まらなかった
    if let Some(l) = hits(" does not start: ").last().or(hits("Failed to initialize DMA").last()) {
        return Some(("crit", format!("the GPU did not start properly: {}", l.1)));
    }
    xids.last().map(|x| ("info", format!("{} GPU error(s) of programs, last: {}", xids.len(), x.1)))
}

/// カーネルのログの行の、起動してからの秒と中身
fn stamped(l: &str) -> (f64, &str) {
    let t = l.strip_prefix('[').and_then(|r| r.split(']').next()?.trim().parse().ok()).unwrap_or(0.0);
    (t, l.split_once("] ").map_or(l, |x| x.1))
}

/// ディスクの読み書きのしくじり (kernel/src/block.rs の failed の行)。マウントしているディスクのものなら crit
fn io_errors(kmsg: &str, mounts: &str, up: f64) -> Option<(&'static str, String)> {
    let hits: Vec<(f64, &str)> = kmsg.lines().map(stamped).filter(|l| l.1.starts_with("I/O error, dev ")).collect();
    let last = hits.last()?;
    let used = hits.iter().filter_map(|h| h.1.strip_prefix("I/O error, dev ")?.split(',').next()).any(|d| mounts.lines().any(|m| m.strip_prefix("/dev/").is_some_and(|m| m.starts_with(d))));
    Some((if used { "crit" } else { "warn" }, format!("{} failed disk requests in the kernel log, the last {} min ago: {}", hits.len(), ((up - last.0).max(0.0) / 60.0) as u64, last.1)))
}

/// こわれているところの見つかったファイルシステム (kernel/src/extfs.rs の broken と、マウントしたときの行)
fn fs_errors(kmsg: &str) -> Option<String> {
    let hits: Vec<&str> = kmsg.lines().map(|l| stamped(l).1).filter(|l| l.starts_with("extfs: error: corrupted") || l.starts_with("extfs: the file system has errors")).collect();
    Some(format!("a file system is damaged ({} times in the kernel log): {}", hits.len(), hits.last()?.trim_start_matches("extfs: ")))
}

/// 待ちの目もり (/proc/pressure の cpu、io、memory の中身): この 1 分のうち、待たされた割合。メモリの回収でだれも進めないのが 2 割を
/// こえたら warn (固まって見える)、ディスクは 6 割をこえたら info (大きな写しでもなる)
fn pressure(cpu: &str, io: &str, mem: &str) -> Option<(&'static str, String)> {
    let avg60 = |t: &str, line: &str| t.lines().find(|l| l.starts_with(line))?.split("avg60=").nth(1)?.split(' ').next()?.parse::<f64>().ok();
    let (c, i, m) = (avg60(cpu, "some")?, avg60(io, "some")?, avg60(mem, "some")?);
    let (i_full, m_full) = (avg60(io, "full")?, avg60(mem, "full")?);
    let st = if m_full >= 20.0 { "warn" } else if i_full >= 60.0 { "info" } else { "ok" };
    Some((st, format!("in the last minute, something waited for a cpu {c:.0}%, the disk {i:.0}% and memory {m:.0}% of the time; nothing could run for the disk {i_full:.0}%, for memory {m_full:.0}%")))
}

fn health() -> Value {
    let mut cs: Vec<Value> = Vec::new();

    // サービス: しくじったもの
    let svc = services();
    let init = events::init_log();
    let failed: Vec<String> = svc
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some((s["name"].as_str()?, s["active"].as_str()?)))
        .filter(|(n, a)| events::state(&init, &crate::unit::full_name(n), a) == "failed")
        .map(|(n, _)| n.to_string())
        .collect();
    cs.push(if failed.is_empty() {
        check("service", "ok", format!("{} units, none failed", svc.as_array().map_or(0, |a| a.len())), "")
    } else {
        // いつから、どうしくじっていて、その前に何が変わったか。1 日のうちにパッケージが変わっていれば、それも (わけかもしれない)
        let units = crate::unit::load_all();
        let told: Vec<String> = failed.iter().map(|n| units.get(&crate::unit::full_name(n)).map_or(n.clone(), |u| events::why_line(&events::why(u, "failed")))).collect();
        let hint = &format!("aios why {} (aish: events, with why); journalctl -u {}", failed[0], failed[0]);
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let hint = match pkglog::read().last().filter(|r| r.t + 86400 > t) {
            Some(r) => format!("{}; packages changed {} min ago: ap log {} (back: sudo ap undo {})", hint, t.saturating_sub(r.t) / 60, r.n, r.n),
            None => hint.clone(),
        };
        check("service", "crit", format!("failed: {}", told.join(". ")), &hint)
    });

    // この起動の前に、電源を切る手順なしで止まっていた (1 日のうち)
    if let Some((t, what)) = events::unclean().filter(|u| u.0 + 86400 > crash::now()) {
        cs.push(check("down", "info", format!("this boot began at {}; {}", pkglog::time(t), what), "aios log --until boot"));
    }

    // カーネルが落ちて、起きなおした (1 日のうち)
    if let Some((t, path, why)) = crash::kernel().filter(|k| k.0 + 86400 > crash::now()) {
        cs.push(check("panic", "warn", format!("the kernel died at {} and restarted: {}", pkglog::time(t), why), &format!("sudo tail -60 {}", path)));
    }

    // 落ちたプログラム (1 日のうち): サービスなら warn、ほかは info (試しているものが落ちるのは、よくある)
    let since = crash::now().saturating_sub(86400);
    let recent: Vec<Value> = crash::saved().into_iter().filter(|r| r["t"].as_u64().is_some_and(|t| t >= since)).collect();
    if let Some(last) = recent.iter().rfind(|r| r["service"].is_string()).or(recent.last()) {
        let status = if last["service"].is_string() { "warn" } else { "info" };
        cs.push(check("crash", status, format!("{} in the last day, {}: {}", recent.len(), if status == "warn" { "the last service" } else { "the last" }, crash::line(last)), &format!("aios crash {}", last["n"])));
    }

    // ディスク: 9 割で warn、98% で crit
    let mut full: Vec<(String, u64, u64)> = Vec::new();
    for d in disk().as_array().into_iter().flatten() {
        let (used, total) = (d["used_kib"].as_u64().unwrap_or(0), d["total_kib"].as_u64().unwrap_or(0));
        if total > 0 && used * 100 >= total * 90 {
            full.push((d["mount"].as_str().unwrap_or("?").to_string(), used * 100 / total, total - used));
        }
    }
    let worst = full.iter().map(|f| f.1).max().unwrap_or(0);
    cs.push(if full.is_empty() {
        check("disk", "ok", "every mount under 90%".into(), "")
    } else {
        let what = full.iter().map(|(m, p, left)| format!("{} {}% ({} left)", m, p, kib(*left))).collect::<Vec<_>>().join(", ");
        check("disk", if worst >= 98 { "crit" } else { "warn" }, what, "aios get disk; du -sh /var/cache/* ~/.cache/*; ap -Sc")
    });

    // ディスクの読み書きのしくじりと、こわれているところの見つかったファイルシステム (カーネルのログから)
    let kmsg = read("/proc/kmsg").unwrap_or_default();
    let up: f64 = read("/proc/uptime").and_then(|t| t.split(' ').next()?.parse().ok()).unwrap_or(0.0);
    if let Some((st, what)) = io_errors(&kmsg, &read("/proc/mounts").unwrap_or_default(), up) {
        cs.push(check("io", st, what, "copy what matters off that disk first; dmesg | grep -E 'I/O error|nvme|ata'; the cable, the port, then the disk itself"));
    }
    if let Some(what) = fs_errors(&kmsg) {
        cs.push(check("fs", "crit", what, "copy what matters off it first; then e2fsck -f on it, unmounted (from another system)"));
    }

    // メモリ: 使えるものが 1 割を切ったら warn、3% で crit。スワップが半分をこえたら warn
    let m = meminfo();
    let g = |k: &str| m.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
    let (total, avail) = (g("MemTotal"), if m.contains_key("MemAvailable") { g("MemAvailable") } else { g("MemFree") });
    let (st, sf) = (g("SwapTotal"), g("SwapFree"));
    let pct = (avail * 100).checked_div(total).unwrap_or(100);
    let mut ms = if pct < 3 { "crit" } else if pct < 10 { "warn" } else { "ok" };
    let mut what = format!("{} of {} available ({}%)", kib(avail), kib(total), pct);
    if st > 0 && (st - sf) * 2 > st {
        ms = if rank(ms) < 2 { "warn" } else { ms };
        what.push_str(&format!(", swap {} of {} used", kib(st - sf), kib(st)));
    }
    cs.push(check("mem", ms, what, "aios get proc (rss_kib); aish: mem"));
    if let [Some(c), Some(i), Some(m)] = ["cpu", "io", "memory"].map(|n| read(&format!("/proc/pressure/{n}")))
        && let Some((st, what)) = pressure(&c, &i, &m)
    {
        cs.push(check("pressure", st, what, "cat /proc/pressure/*; the same per cgroup: /sys/fs/cgroup/*/*.pressure; aish: procs"));
    }

    // カーネル (aios のものだけ): BKL の取りわすれ、ヒープ、oom
    if let Some(b) = read("/proc/bkl") {
        let unlocked: Vec<&str> = b.lines().filter(|l| l.starts_with("unlocked ")).collect();
        cs.push(if unlocked.is_empty() {
            check("bkl", "ok", "nothing touched without the big lock".into(), "")
        } else {
            check("bkl", "crit", format!("touched without the big lock: {}", unlocked.iter().map(|l| l.trim_start_matches("unlocked ")).collect::<Vec<_>>().join(", ")), "a kernel bug: the FILE:LINE in kernel/src; cat /proc/bkl; aish: bkl")
        });
        match read("/proc/ai/heap").and_then(|t| serde_json::from_str::<Value>(t.lines().next()?).ok()) {
            Some(h) => {
                let n = |k: &str| h[k].as_u64().unwrap_or(0);
                let (fails, kills, emerg) = (n("fails"), n("oom_kills"), n("emergencies"));
                // 入れもの (箱) が自分の上限をこえたもの: 機械のメモリは足りている
                let boxed = n("memcg_oom_kills");
                let st = if kills > 0 || emerg > 0 { "warn" } else if fails + boxed > 0 { "info" } else { "ok" };
                cs.push(check("heap", st, format!("kernel heap {} used of {} (peak {}), {} failed allocations, {} oom kills, {} emergencies{}", kib(n("used") / 1024), kib(n("size") / 1024), kib(n("peak") / 1024), fails, kills, emerg, if boxed > 0 { format!("; {} killed in a box over its own memory limit", boxed) } else { String::new() }), "cat /proc/ai/heap; dmesg | grep oom; aish: mem"));
            }
            None => cs.push(check("heap", "info", "/proc/ai/heap: not readable (root or wheel)".into(), "sudo aios get health")),
        }
        // oom で殺したもの (kmsg の終わり)
        let kills: Vec<String> = kmsg.lines().filter(|l| l.contains("oom: killed")).map(|l| l.trim().to_string()).collect();
        if let Some(last) = kills.last() {
            cs.push(check("oom", "warn", format!("{} oom kill(s) in the kernel log, last: {}", kills.len(), last), "dmesg | grep oom; aios get proc"));
        }
        // NVIDIA の GPU
        if let Some((st, what)) = gpu(&kmsg, up) {
            cs.push(check("gpu", st, what, "dmesg | grep -E 'NVRM|nvidia'; nvidia-smi; a reboot resets the GPU"));
        } else if fs::metadata("/proc/driver/nvidia/version").is_ok() {
            cs.push(check("gpu", "ok", "no GPU errors in the kernel log".into(), ""));
        }
        // 長く眠ったままのスレッド: ディスクを待つもの (ps の D) が 60 秒より長い (Linux の hung task は 120 秒)
        let d: Vec<u64> = procs().as_array().into_iter().flatten().filter(|p| p["state"] == "D").filter_map(|p| p["pid"].as_u64()).collect();
        if !d.is_empty() {
            let stuck: Vec<String> = read("/proc/ai/threads")
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|t| t["pid"].as_u64().is_some_and(|p| d.contains(&p)) && t["slept_s"].as_f64().is_some_and(|s| s > 60.0))
                .map(|t| format!("{} ({}) {}s in {}", t["tid"], t["name"].as_str().unwrap_or("?"), t["slept_s"].as_f64().unwrap_or(0.0) as u64, t["sys"].as_str().unwrap_or("?")))
                .collect();
            cs.push(if stuck.is_empty() {
                check("hung", "ok", format!("{} in disk wait, none longer than 60 s", d.len()), "")
            } else {
                check("hung", "warn", format!("waiting on the disk for long: {}", stuck.join(", ")), "aish: hang, stack TID, threads")
            });
        } else {
            cs.push(check("hung", "ok", "nothing waiting on the disk".into(), ""));
        }
    }

    // 温度とファン (センサーのドライバのある機械だけ): 95 度からと、ファンが速いとき
    if let Some(h) = heat::read() {
        let hot = h.temps.first().is_some_and(|t| t.1 >= 95.0);
        cs.push(check("heat", if hot || h.loud().is_some() { "warn" } else { "ok" }, h.text(), "aish: procs; grep . /sys/class/hwmon/hwmon*/*_input; grep fan_loud /var/log/aiwatch.service.log"));
    }

    // 起動: 試している新しいカーネル、起動しなくて前のものに戻ったもの、入れたのにまだ使っていないもの
    let (running, _, _) = uname();
    let pkg = installed().get("aikernel").and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    let last = boot_last();
    // いまのパッケージを入れるより前の記録は、前のカーネルのこと
    let put = fs::metadata(format!("/var/lib/aipkg/local/aikernel-{}/desc", pkg)).and_then(|m| m.modified()).ok();
    let since = put.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let why = last["why"].as_str().filter(|_| last["t"].as_u64().is_some_and(|t| t >= since)).unwrap_or("");
    cs.push(if let Some((e, tries)) = trial::entry() {
        let left = tries.map_or(String::new(), |t| format!(", {} tries left", t.0));
        check("boot", "info", format!("a new kernel is on trial ({}{}): the next boot starts it, and aiosd keeps it if it comes up", e, left), "sudo reboot; aios get boot; aios install kernel --revert (to drop it)")
    } else if pkg.is_empty() || running.ends_with(&pkg) {
        check("boot", "ok", "no kernel on trial".into(), "")
    } else if matches!(why, "unfinished" | "load") {
        check("boot", "warn", format!("the new kernel did not come up ({}); running {}, but the package is aikernel {}", why, running, pkg), &format!("aios get boot.last; to try it again: aios install kernel /var/cache/aipkg/aikernel-{}-{}.pkg.tar.zst", pkg, std::env::consts::ARCH))
    } else {
        check("boot", "info", format!("running {}, but the package is aikernel {}", running, pkg), "a reboot starts /boot/Image; aios get boot")
    });

    // ファイアウォール: 確かめ待ち (aios confirm しなければ戻る)、aios の外で変えたもの
    let fw = firewall();
    if let Some(p) = fw.get("pending_confirm") {
        cs.push(check("firewall", "warn", format!("apply {} waits for aios confirm; reverts in {} s", p["record"], p["revert_in_s"]), "aios confirm (or let it revert); aios get net.firewall"));
    } else if fw["changed_outside_aios"] == true {
        cs.push(check("firewall", "info", "the ruleset was changed outside aios apply".into(), "aios diff; aios config (to keep it) or aios apply (to restore)"));
    } else {
        // 入ってくるものを見る鎖があるか。なければ、外にひらいている口 (127.0.0.1 と ::1 のほか) がそのまま届く
        let guarded = fw["base_chains"].as_array().is_some_and(|a| a.iter().any(|c| c["hook"] == "input"));
        let open: Vec<String> = netlook::listening().iter().filter(|l| !l.addr.to_canonical().is_loopback()).map(|l| l.brief()).collect();
        let rules = fw["rules"].as_u64().unwrap_or(0);
        cs.push(if guarded || open.is_empty() {
            check("firewall", "ok", format!("{} rules{}", rules, if guarded { "" } else { ", nothing is open to the network" }), "")
        } else {
            check("firewall", "info", format!("no rule for what comes in; open to the network: {}", netlook::some(&open)), "aios get net.listen; the firewall of aios.json (doc/tools.md)")
        });
    }

    // apply: いちばん新しい記録がしくじった
    let lg = log();
    if let Some(last) = lg["apply"].as_array().and_then(|a| a.last()) {
        cs.push(if last["ok"] == true {
            check("apply", "ok", format!("last apply {} ok", last["n"]), "")
        } else {
            check("apply", "warn", format!("last apply {} failed", last["n"]), "aios get log.apply; aios history; aios rollback")
        });
    }

    // パッケージ: 同期データベースより古いもの (ap -Qu。ネットは見ない)
    if let Ok(o) = std::process::Command::new("ap").arg("-Qu").stderr(std::process::Stdio::null()).output() {
        let lines: Vec<String> = String::from_utf8_lossy(&o.stdout).lines().map(String::from).collect();
        let synced = fs::read_dir("/var/lib/aipkg/sync")
            .ok()
            .and_then(|d| d.flatten().filter_map(|e| e.metadata().ok()?.modified().ok()).max())
            .and_then(|t| t.elapsed().ok());
        let age = synced.map_or(String::from("never synced"), |a| format!("synced {} h ago", a.as_secs() / 3600));
        cs.push(if synced.is_none() {
            // 同期データベースがなければ、新しい版があるかはわからない
            check("pkg", "info", "the repository was never synced: cannot tell what is new".into(), "sudo ap -Sy; then aios health")
        } else if lines.is_empty() {
            check("pkg", "ok", format!("up to date ({})", age), "")
        } else {
            check("pkg", "info", format!("{} can be upgraded ({}): {}", lines.len(), age, lines.iter().take(8).cloned().collect::<Vec<_>>().join(", ")), "sudo ap -Syu")
        });
    }

    // ネット (パケットは出さずに、いまの姿から: 口、番地、既定の道、ゲートウェイ、DNS)
    if let Some(l) = netlook::look() {
        let c = netlook::health(&l);
        cs.push(check(c.name, c.status, c.what, &c.hint));
    }

    let worst = cs.iter().map(|c| c["status"].as_str().unwrap_or("ok")).max_by_key(|s| rank(s)).unwrap_or("ok").to_string();
    let bad: Vec<String> = cs.iter().filter(|c| rank(c["status"].as_str().unwrap_or("ok")) >= 2).map(|c| format!("{}: {}", c["name"].as_str().unwrap_or(""), c["what"].as_str().unwrap_or(""))).collect();
    json!({
        "status": worst,
        "summary": if bad.is_empty() { "nothing needs attention".to_string() } else { bad.join("; ") },
        "checks": cs,
    })
}

#[cfg(test)]
mod tests {
    use super::{fs_errors, gpu, io_errors, pressure};

    const LOCKED: &str = "\
[   31.017501] nvidia-modeset: ERROR: GPU:0: Failed to initialize DMA.
[   31.095739] nvidia: 0000:05:00.0 10de:2803 is running, RM 620.85.02 (2092 ms)
[  102.677678] NVRM: nvAssertFailedNoLog: Assertion failed: GPPut < WATCHDOG_GPFIFO_ENTRIES @ kernel_watchdog.c:1716
[  109.677834] NVRM: kwdtWatchdog_IMPL: RC watchdog: GPU is probably locked!  Notify Timeout Seconds: 7
[  157.681504] NVRM: kwdtWatchdog_IMPL: RC watchdog: GPU is probably locked!  Notify Timeout Seconds: 7
";

    #[test]
    fn waits() {
        let t = |some: &str, full: &str| format!("some avg10=0.00 avg60={some} avg300=0.00 total=1\nfull avg10=99.00 avg60={full} avg300=0.00 total=1\n");
        let on = |i: &str, m: &str| pressure(&t("3.20", "0.00"), &t("70.00", i), &t("41.50", m)).unwrap();
        assert_eq!(on("12.00", "3.00").0, "ok");
        assert_eq!(on("60.00", "3.00").0, "info");
        let (st, what) = on("60.00", "20.00");
        assert_eq!(st, "warn");
        assert!(what.contains("a cpu 3%, the disk 70% and memory 42%"), "{what}");
        assert!(pressure("", "", "").is_none());
    }

    fn at(lines: usize, now: f64) -> Option<(&'static str, String)> {
        gpu(&LOCKED.split_inclusive('\n').take(lines).collect::<String>(), now)
    }

    #[test]
    fn stopped() {
        let (st, what) = at(5, 160.0).unwrap();
        assert_eq!(st, "crit");
        assert!(what.contains("first seen 110 s after boot, last 2 s ago"), "{what}");
        assert_eq!(at(5, 200.0).unwrap().0, "warn");
    }

    #[test]
    fn did_not_start() {
        let (st, what) = at(2, 60.0).unwrap();
        assert!(st == "crit" && what.ends_with("Failed to initialize DMA."), "{what}");
        assert_eq!(gpu("[   20.1] nvidia: RM does not start: 0x56\n", 60.0).unwrap().0, "crit");
        assert_eq!(gpu("[   20.1] nvidia: 0000:05:00.0 10de:2803 does not start: RmInitAdapter (9 ms)\n", 60.0).unwrap().0, "crit");
    }

    #[test]
    fn xid() {
        let x = |n: &str| gpu(&format!("[   90.5] NVRM: Xid (PCI:0000:05:00): {n}, pid=40, name=x\n"), 99.0).unwrap().0;
        assert_eq!((x("13"), x("79"), x("119")), ("info", "crit", "crit"));
    }

    #[test]
    fn quiet() {
        assert!(gpu("", 5.0).is_none());
        assert!(gpu("[   31.095739] nvidia: 0000:05:00.0 10de:2803 is running, RM 620.85.02 (2092 ms)\n", 60.0).is_none());
        // ほかのものの記録
        assert!(gpu("[   31.0] eth0: does not start: no link\n", 60.0).is_none());
    }

    #[test]
    fn disk() {
        let log = "[    1.000000] vda: vda1 vda2\n[   60.000000] I/O error, dev vda, sector 2048 op 0x0:(READ)\n[   61.000000] I/O error, dev vda, sector 4096 op 0x1:(WRITE)\n";
        let on = |m: &str| io_errors(log, m, 181.0).unwrap();
        assert_eq!(on("/dev/vda2 / ext4 rw 0 0\n"), ("crit", "2 failed disk requests in the kernel log, the last 2 min ago: I/O error, dev vda, sector 4096 op 0x1:(WRITE)".to_string()));
        // 使っていないディスク (抜いた USB など)
        assert_eq!(on("/dev/sda1 / ext4 rw 0 0\n").0, "warn");
        assert!(io_errors("[    1.0] vda: vda1 vda2\n", "/dev/vda2 / ext4 rw 0 0\n", 9.0).is_none());
    }

    #[test]
    fn damaged() {
        assert!(fs_errors("[    1.0] extfs: journal on\n").is_none());
        let what = fs_errors("[    1.0] extfs: the file system has errors (3 since the last fsck, the last at extfs.rs:12): run e2fsck\n[    2.0] extfs: error: corrupted file system (kernel/src/extfs.rs:12)\n").unwrap();
        assert!(what.contains("(2 times in the kernel log): error: corrupted"), "{what}");
    }
}
