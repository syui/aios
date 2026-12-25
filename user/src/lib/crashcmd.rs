// aios crash [N|NAME] [--json]: 落ちたプログラムの記録を見る (crash.rs)
//   aios crash            いちばん新しいものをくわしく、前のものは 1 行ずつ
//   aios crash N|NAME     N 番 (か、その名前のいちばん新しいもの) をくわしく
//   aios crash -p PID     そのプロセスのもの (残すのを待たない)。--brief は 1 行だけ (aish が、コマンドが落ちたときに)
//   aios crash --frames   標準入力のカーネルの記録 (/proc/ai/crash/N) から、呼び出しの並びを標準出力に (aiosd が、落ちた
//                         プロセスの人の権利で動かす)
use crate::crash::{self, str_of};
use crate::state::pkglog;
use crate::unwind;
use serde_json::{Value, json};
use std::io::Read;

const FRAMES: usize = 40;

const USAGE: &str = "usage: aios crash [N|NAME] [-p PID] [--json]
  programs that died of a fault or abort(): why, and where (function and source line).
  Without N or NAME: the newest one in full, and the ones before it, one line each.";

/// 残したものと、カーネルがまだ覚えていて残していないもの (aiosd がまだか、動いていない、残したものを読めない)。古い順
fn all(limit: usize) -> Vec<Value> {
    let mut v = crash::saved();
    let done = crash::kept();
    let more: Vec<Value> = crash::raw().into_iter().filter(|r| r["n"].as_u64().is_some_and(|n| n > done)).collect();
    let skip = more.len().saturating_sub(limit);
    v.extend(more.into_iter().skip(skip).map(|r| fresh(&r)));
    v
}

/// カーネルの記録を、その場で並びに
fn fresh(raw: &Value) -> Value {
    crash::finish(raw, json!(unwind::frames(raw, FRAMES)))
}

pub fn main(args: &[String]) {
    let has = |f: &str| args.iter().any(|a| a == f);
    if has("-h") || has("--help") {
        return println!("{}", USAGE);
    }
    if has("--frames") {
        let mut t = String::new();
        let _ = std::io::stdin().read_to_string(&mut t);
        let raw: Value = serde_json::from_str(&t).unwrap_or_default();
        return println!("{}", json!(unwind::frames(&raw, FRAMES)));
    }
    let as_json = has("--json");
    if let Some(i) = args.iter().position(|a| a == "-p") {
        let pid = args.get(i + 1).and_then(|p| p.parse::<u64>().ok());
        let Some(raw) = pid.and_then(|p| crash::raw().into_iter().rfind(|r| r["pid"].as_u64() == Some(p))) else {
            // もうカーネルが覚えていないなら、残したものから
            let boot = json!(crash::boot_id());
            match pid.and_then(|p| crash::saved().into_iter().rfind(|r| r["pid"].as_u64() == Some(p) && r["boot"] == boot)) {
                Some(r) => return show(&r, as_json, has("--brief")),
                None => std::process::exit(1),
            }
        };
        // 大きなファイルでも、待たせすぎない
        if has("--brief") {
            unsafe { libc::alarm(3) };
        }
        return show(&fresh(&raw), as_json, has("--brief"));
    }
    let want = args.iter().find(|a| !a.starts_with('-'));
    let v = all(8);
    let one = match want {
        None => v.last(),
        Some(w) => match w.parse::<u64>() {
            Ok(n) => v.iter().find(|r| r["n"].as_u64() == Some(n)),
            Err(_) => v.iter().rfind(|r| str_of(r, "name") == w || str_of(r, "exe").rsplit('/').next() == Some(w)),
        },
    };
    let Some(one) = one else {
        match want {
            None if as_json => println!("[]"),
            None if !std::path::Path::new(crash::RAW).exists() => println!("no records (/proc/ai/crash is not here: an older kernel?)"),
            None if crash::numbers(crash::DIR, ".json").is_empty() => println!("no program has crashed"),
            None => println!("no crash that you may see (your own latest ones; root and wheel see all of them)"),
            Some(w) => {
                eprintln!("aios crash: {}: no such record (aios crash lists them)", w);
                std::process::exit(1);
            }
        }
        return;
    };
    if as_json {
        return match want {
            None => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
            Some(_) => show(one, true, false),
        };
    }
    show(one, false, false);
    if want.is_none() && v.len() > 1 {
        println!("\nbefore it (aios crash N):");
        for r in v[..v.len() - 1].iter().rev().take(10) {
            println!("  {:>3}  {}  {}", number(r), time(r), crash::line(r));
        }
    }
}

fn number(r: &Value) -> String {
    r["n"].as_u64().map_or("-".into(), |n| n.to_string())
}

fn time(r: &Value) -> String {
    pkglog::time(r["t"].as_u64().unwrap_or(0))
}

fn show(r: &Value, as_json: bool, brief: bool) {
    if as_json {
        return println!("{}", serde_json::to_string_pretty(r).unwrap_or_default());
    }
    if brief {
        let at = crash::culprit(r).map(|f| format!(", in {}", crash::frame(f))).unwrap_or_default();
        return println!("{}{}", crash::clean(str_of(r, "why")), at);
    }
    let sig = r["signal"].as_i64().unwrap_or(0);
    println!("{}  {}  {}  {} (pid {}, uid {})", number(r), time(r), crash::signal_name(sig), crash::clean(str_of(r, "name")), r["pid"], r["uid"]);
    let row = |k: &str, v: &str| {
        if !v.is_empty() {
            println!("  {:<7} {}", k, crash::clean(v));
        }
    };
    row("why", str_of(r, "why"));
    if let (Some(n), Some(t)) = (r["times"].as_u64(), r["first"].as_u64()) {
        row("times", &format!("{} times the same, first at {}", n, pkglog::time(t)));
    }
    row("in", &crash::culprit(r).map(crash::frame).unwrap_or_default());
    row("cmd", str_of(r, "cmd"));
    row("exe", str_of(r, "exe"));
    if let Some(t) = r["threads"].as_u64().filter(|&t| t > 1) {
        row("thread", &format!("{} (it had {})", r["tid"], t));
    }
    row("service", str_of(r, "service"));
    for c in r["changed"].as_array().into_iter().flatten().filter_map(|c| c.as_str()) {
        row("changed", c);
    }
    for t in r["texts"].as_array().into_iter().flatten().filter_map(|t| t.as_str()) {
        row("text", t.trim_end());
    }
    if r["private"] == true {
        row("note", "the stack is not kept: the program may hold secrets (setuid, or PR_SET_DUMPABLE 0)");
    }
    // 同じ関数がつづくところ (終わらない再帰) は、3 つまで
    let frames: Vec<&Value> = r["frames"].as_array().into_iter().flatten().collect();
    let name = |f: &Value| f["sym"].as_str().map(|s| s.rsplit_once('+').map_or(s, |s| s.0).to_string());
    let mut again = 0;
    for (i, f) in frames.iter().enumerate() {
        let me = name(f);
        if me.is_some() && i >= 3 && frames[i - 3..i].iter().all(|p| name(p) == me) {
            again += 1;
            if frames.get(i + 1).is_none_or(|n| name(n) != me) {
                println!("            ({} again, {} more)", me.unwrap_or_default(), again);
                again = 0;
            }
            continue;
        }
        let sure = if f["how"] == "guess" { "?" } else { " " };
        println!("  {}{:<3}{}{}", if i == 0 { "stack " } else { "      " }, format!("{:>2}", i), sure, crash::frame(f));
        if let Some(s) = f["strings_near"].as_array().filter(|_| i < 4) {
            println!("            near: {}", s.iter().filter_map(|x| x.as_str()).map(|x| format!("{:?}", crash::clean(x).chars().take(60).collect::<String>())).collect::<Vec<_>>().join(" "));
        }
    }
    for (i, l) in r["log"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).enumerate() {
        println!("  {:<7} {}", if i == 0 { "log" } else { "" }, crash::clean(l));
    }
}
