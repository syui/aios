// 状態の木と変えるもの: get (aios get --json)、do (aiosd に頼んで変える: aios do)、tune (sysctl の値を順に変えて
// コマンドの時間をくらべる: aios tune)
use aish_plugin::{Value, error, json, s};
use std::io::Write;
use std::process::{Command, Stdio};

/// tune: aios tune NAME=V1,V2 [-n N] [--apply] --json -- CMD。root でなければ sudo -n で
pub(crate) fn tune(a: &Value) -> Value {
    let vals: Vec<&str> = a["values"].as_array().map(|v| v.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
    let (name, cmd) = (s(a, "name"), s(a, "cmd"));
    if name.is_empty() || vals.is_empty() || cmd.is_empty() {
        return error("give name, values and cmd");
    }
    let mut args = vec!["aios".to_string(), "tune".into(), format!("{}={}", name, vals.join(",")), "-n".into(), a["n"].as_u64().unwrap_or(3).to_string(), "--json".into()];
    if a["apply"] == true {
        args.push("--apply".into());
    }
    args.push("--".into());
    args.push(cmd.to_string());
    let root = unsafe { libc::geteuid() } == 0;
    let mut c = if root { Command::new(&args[0]) } else { Command::new("sudo") };
    if root {
        c.args(&args[1..]);
    } else {
        c.arg("-n").args(&args);
    }
    match c.stdin(Stdio::null()).output() {
        Ok(o) => {
            let out = String::from_utf8_lossy(&o.stdout);
            let mut r = out.lines().find_map(|l| serde_json::from_str::<Value>(l).ok().filter(|v| v.is_object())).unwrap_or_else(|| json!({}));
            if !o.status.success() {
                r["error"] = json!(String::from_utf8_lossy(&o.stderr).trim().to_string());
            }
            // --apply のときは apply の結果の行も
            let rest: Vec<&str> = out.lines().filter(|l| !l.starts_with('{')).collect();
            if !rest.is_empty() {
                r["text"] = json!(rest.join("\n"));
            }
            r
        }
        Err(e) => no_aios(e),
    }
}

/// aios のコマンドを起こせなかった。ないなら、この機械は aios でない (開発のマシンなど)
pub(crate) fn no_aios(e: std::io::Error) -> Value {
    if e.kind() == std::io::ErrorKind::NotFound {
        return error("no aios command here: this machine is not aios. In the VM (aish-vm): vm start, then vm run `aios health`");
    }
    error(format!("aios: {}", e))
}

/// health と net の答え (status、summary、checks) を 1 つ 1 行に
pub(crate) fn checks(args: &[&str]) -> Value {
    match Command::new("aios").args(args).stdin(Stdio::null()).output() {
        // 終わりの番号は見たて (health は warn 1、crit 2。net はつながらない 1) なので、しくじりにしない
        Ok(o) => {
            let Ok(v) = serde_json::from_slice::<Value>(&o.stdout) else { return error(String::from_utf8_lossy(&o.stderr).trim()) };
            let line = |c: &Value| {
                let hint = c["hint"].as_str().map_or(String::new(), |h| format!("  → {}", h));
                let ms = c["ms"].as_f64().map_or(String::new(), |m| format!(" ({} ms)", m));
                format!("{:<5} {:<9} {}{}{}\n", s(c, "status"), s(c, "name"), s(c, "what"), ms, hint)
            };
            let text: String = v["checks"].as_array().into_iter().flatten().map(line).collect();
            json!({ "text": text, "status": v["status"], "summary": v["summary"], "checks": v["checks"] })
        }
        Err(e) => no_aios(e),
    }
}

/// net: つながるか、だめならどこで止まっているか (aios net)
pub(crate) fn net(a: &Value) -> Value {
    let t = s(a, "target");
    // 選択肢 (-) に見えるものは、わたさない
    if t.starts_with('-') {
        return error(format!("{}: not HOST[:PORT], URL or :PORT", t));
    }
    let wait = a["timeout"].as_u64().unwrap_or(5).clamp(1, 60).to_string();
    let mut args = vec!["net", "--json", "-t", &wait];
    if !t.is_empty() {
        args.push(t);
    }
    checks(&args)
}

pub(crate) fn get(a: &Value) -> Value {
    let path = a["path"].as_str().unwrap_or("");
    let mut c = Command::new("aios");
    c.arg("get");
    if !path.is_empty() {
        c.arg(path);
    }
    match c.arg("--json").output() {
        Ok(o) if o.status.success() => match serde_json::from_slice::<Value>(&o.stdout) {
            Ok(v) if v.is_object() => v,
            Ok(v) => json!({ "value": v }),
            Err(e) => error(format!("aios get: {}", e)),
        },
        Ok(o) => error(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => no_aios(e),
    }
}

/// aiosd に 1 つ頼む (/run/aiosd.sock に 1 行の JSON)
pub(crate) fn do_(a: &Value) -> Value {
    use std::io::BufRead;
    let mut c = match std::os::unix::net::UnixStream::connect("/run/aiosd.sock") {
        Ok(c) => c,
        Err(e) if !crate::aios() => return no_aios(e),
        Err(e) => return error(format!("/run/aiosd.sock: {} (aiosd is not running: sudo systemctl enable --now aiosd)", e)),
    };
    let mut line = String::new();
    if writeln!(c, "{}", a).is_err() || std::io::BufReader::new(&c).read_line(&mut line).is_err() {
        return error("aiosd did not answer");
    }
    serde_json::from_str(&line).unwrap_or_else(|_| error("aiosd: bad answer"))
}
