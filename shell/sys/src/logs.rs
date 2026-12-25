// kmsg (カーネルのメッセージ、/proc/kmsg)、log (サービスのログ、/var/log/UNIT.log)、events (いつ、何が起きたか: aios log と aios why)
use super::state::no_aios;
use super::{kmsg_text, read, tail};
use aish_plugin::{Value, error, json};
use std::process::Command;

/// aios log と aios why の字 (人の見るものと同じ)。くわしい形は aios log --json
pub(crate) fn events(a: &Value) -> Value {
    let mut c = Command::new("aios");
    let of = |k: &str| a[k].as_str().filter(|w| !w.is_empty());
    match of("why") {
        // (- ではじまるものを、引数の名前として渡さない)
        Some(w) if w.starts_with('-') => return error(format!("{}: not a service", w)),
        Some("failed") => drop(c.arg("why")),
        Some(w) => drop(c.args(["why", w])),
        None => {
            c.arg("log");
            for (k, flag) in [("since", "--since"), ("until", "--until"), ("kind", "-k")] {
                if let Some(w) = of(k) {
                    c.args([flag, w]);
                }
            }
            if a["bad"] == true {
                c.arg("--bad");
            }
            c.args(["-n", &a["limit"].as_u64().unwrap_or(40).to_string()]);
            if let Some(w) = of("word") {
                c.arg(w.trim_start_matches('-'));
            }
        }
    }
    match c.output() {
        Ok(o) if o.status.success() => json!({ "text": String::from_utf8_lossy(&o.stdout) }),
        Ok(o) => error(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => no_aios(e),
    }
}

pub(crate) fn kmsg(a: &Value) -> Value {
    let Some(k) = kmsg_text() else { return error("no /proc/kmsg (not aios, or an older kernel)") };
    json!({ "text": tail(&k, a["grep"].as_str().unwrap_or(""), a["lines"].as_u64().unwrap_or(50) as usize) })
}

pub(crate) fn log(a: &Value) -> Value {
    let unit = a["unit"].as_str().unwrap_or("");
    if unit.is_empty() {
        let mut names: Vec<String> = std::fs::read_dir("/var/log")
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".log")).collect())
            .unwrap_or_default();
        names.sort();
        return json!({ "text": names.join("\n") + "\n" });
    }
    let full = if unit.contains('.') { unit.to_string() } else { format!("{}.service", unit) };
    let path = format!("/var/log/{}.log", full);
    match read(&path) {
        Some(t) => json!({ "path": path, "text": tail(&t, a["grep"].as_str().unwrap_or(""), a["lines"].as_u64().unwrap_or(50) as usize) }),
        None => error(format!("{}: no log", path)),
    }
}
