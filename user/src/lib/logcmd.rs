// aios log (いつ、何が起きたか) と aios why (サービスが、なぜしくじっているか)。集めるのは events.rs
use crate::crash::clean;
use crate::state::events::{self, KINDS, s, t};
use crate::state::pkglog::{time, time_s};
use crate::unit;
use serde_json::Value;

const LOG: &str = "usage: aios log [WORD] [--since T] [--until T] [-k KIND[,KIND]] [-n N] [--bad] [--json]
  what happened on this machine, oldest first: boots and shutdowns, services that started, ended
  or failed, packages, changed files in /etc, aiosd, crashed programs, big kernel messages.
  WORD     only events that say it (a service, a package, a file)
  T        30m 2h 3d (ago), boot (the start of this boot), 12:30, 2026-12-25, \"2026-12-25 12:30\"
  KIND     boot service pkg conf do crash kernel
  -n N     the newest N (40)    --bad  only what went wrong";

const WHY: &str = "usage: aios why [SERVICE] [--json]
  why a service fails: until when it ran well, when it first failed and how, and what changed in
  between (packages, files in /etc). Without SERVICE: every service that has failed.";

fn die(text: String) -> ! {
    eprintln!("aios: {}", text);
    std::process::exit(2)
}

/// 書いた時刻を秒に。end なら、日だけのものはその日の終わり
fn when(w: &str, now: u64, boot: u64, end: bool) -> Option<u64> {
    if w == "boot" {
        return Some(boot);
    }
    if let Some((n, unit)) = w.char_indices().last().and_then(|(i, c)| Some((w[..i].parse::<u64>().ok()?, c))) {
        let secs = match unit {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86400,
            'w' => 7 * 86400,
            _ => return None,
        };
        return Some(now.saturating_sub(n.checked_mul(secs)?));
    }
    let num = |x: &str| x.parse::<i32>().ok();
    // 秒がなければ、その分の頭 (end なら終わり)
    let clock = |x: &str| -> Option<(i32, i32, i32)> {
        let p: Vec<i32> = x.split(':').map(num).collect::<Option<_>>()?;
        let (h, m, s) = match p[..] {
            [h, m] => (h, m, if end { 59 } else { 0 }),
            [h, m, s] => (h, m, s),
            _ => return None,
        };
        ((0..24).contains(&h) && (0..60).contains(&m) && (0..61).contains(&s)).then_some((h, m, s))
    };
    let (here, mut tm) = (now as _, unsafe { std::mem::zeroed::<libc::tm>() });
    unsafe { libc::localtime_r(&here, &mut tm) };
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    let (day, hm) = match w.split_once(['T', ' ']) {
        Some((d, c)) => (Some(d), Some(clock(c)?)),
        None if w.contains(':') => (None, Some(clock(w)?)),
        None => (Some(w), None),
    };
    if let Some(d) = day {
        let mut p = d.split('-');
        let (y, m, d) = (num(p.next()?)?, num(p.next()?)?, num(p.next()?)?);
        if p.next().is_some() || !(1970..10000).contains(&y) || !(1..13).contains(&m) || !(1..32).contains(&d) {
            return None;
        }
        (tm.tm_year, tm.tm_mon, tm.tm_mday) = (y - 1900, m - 1, d);
    }
    match hm {
        Some(c) => (tm.tm_hour, tm.tm_min, tm.tm_sec) = c,
        None if end => (tm.tm_hour, tm.tm_min, tm.tm_sec) = (23, 59, 59),
        None => (tm.tm_hour, tm.tm_min) = (0, 0),
    }
    let at = unsafe { libc::mktime(&mut tm) } as u64;
    // 時刻だけで、まだ来ていないなら、きのうの
    Some(if day.is_none() && at > now { at.saturating_sub(86400) } else { at })
}

/// 1 行に (時刻のうしろ)
fn text(e: &Value) -> String {
    let name = match s(e, "kind") {
        "service" | "conf" => format!("{} ", s(e, "name")),
        _ => String::new(),
    };
    let by = e["by"].as_str().map_or(String::new(), |b| format!(" (by {})", b));
    let times = match (e["times"].as_u64(), e["until"].as_u64()) {
        (Some(n), Some(u)) if n > 1 => format!(", {} times until {}", n, time_s(u).get(11..).unwrap_or("")),
        _ => String::new(),
    };
    clean(&format!("{}{}{}{}", name, s(e, "what"), times, by))
}

fn row(e: &Value) -> String {
    let hint = e["hint"].as_str().map_or(String::new(), |h| format!("  [{}]", clean(h)));
    format!("{} {}  {:<8} {}{}", if e["bad"] == true { "!" } else { " " }, time_s(t(e)).get(11..).unwrap_or(""), s(e, "kind"), text(e), hint)
}

fn days(v: &[&Value], indent: &str) {
    let mut day = String::new();
    for e in v {
        let d: String = time(t(e)).chars().take(10).collect();
        if d != day {
            println!("{}{}", indent, d);
            day = d;
        }
        println!("{}{}", indent, row(e));
    }
}

pub fn log(args: &[String]) {
    let (mut word, mut since, mut until, mut kinds, mut n, mut json, mut only_bad) = (None, None, None, Vec::<String>::new(), 40usize, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().unwrap_or_else(|| die(format!("log: {} needs a value\n{}", a, LOG)));
        match a.as_str() {
            "-h" | "--help" => return println!("{}", LOG),
            "--json" => json = true,
            "--bad" => only_bad = true,
            "--since" => since = Some(val()),
            "--until" => until = Some(val()),
            "-k" | "--kind" => kinds = val().split(',').map(String::from).collect(),
            "-n" => n = val().parse().unwrap_or_else(|_| die("log: -n needs a number".into())),
            w if w.starts_with('-') || word.is_some() => die(format!("log: {}: what is it?\n{}", w, LOG)),
            w => word = Some(w.to_lowercase()),
        }
    }
    if let Some(k) = kinds.iter().find(|k| !KINDS.contains(&k.as_str())) {
        die(format!("log: no kind {} (one of: {})", k, KINDS.join(" ")));
    }
    let all = events::all();
    let now = crate::crash::now();
    let boot = all.iter().rfind(|e| s(e, "name") == "boot" && s(e, "kind") == "boot").map_or(0, t);
    let at = |w: Option<String>, end: bool| w.map(|w| when(&w, now, boot, end).unwrap_or_else(|| die(format!("log: {}: not a time (30m, 2h, 3d, boot, 12:30, 2026-12-25, \"2026-12-25 12:30\")", w))));
    let (since, until) = (at(since, false).unwrap_or(0), at(until, true).unwrap_or(u64::MAX));
    let hit = |e: &Value| {
        // つづけて起きたものは、はじめと終わりのあいだにかかれば
        t(e) <= until
            && e["until"].as_u64().unwrap_or(t(e)) >= since
            && (kinds.is_empty() || kinds.iter().any(|k| k == s(e, "kind")))
            && (!only_bad || e["bad"] == true)
            && word.as_ref().is_none_or(|w| [text(e), s(e, "name").into(), s(e, "service").into(), e["paths"].to_string(), e["pkgs"].to_string()].iter().any(|x| x.to_lowercase().contains(w.as_str())))
    };
    let v: Vec<&Value> = all.iter().filter(|e| hit(e)).collect();
    let cut = v.len().saturating_sub(n);
    if json {
        return println!("{}", serde_json::to_string_pretty(&v[cut..]).unwrap_or_default());
    }
    let hidden = events::hidden();
    if !hidden.is_empty() {
        println!("(not shown, for root and wheel only: {})", hidden.join(", "));
    }
    if v.is_empty() {
        return println!("nothing{}", if all.is_empty() { " recorded yet (init writes /var/log/init.log from the next boot on)" } else { " like that" });
    }
    if cut > 0 {
        println!("({} older: -n {}, or --until \"{}\")", cut, v.len(), time_s(t(v[cut])));
    }
    days(&v[cut..], "");
}

pub fn why(args: &[String]) {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return println!("{}", WHY);
    }
    let json = args.iter().any(|a| a == "--json");
    let units = unit::load_all();
    let init = events::init_log();
    let active = |n: &str| -> String {
        let a = std::process::Command::new("systemctl").args(["is-active", n]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        events::state(&init, n, &a)
    };
    let names: Vec<String> = match args.iter().find(|a| !a.starts_with('-')) {
        Some(n) => vec![unit::full_name(n)],
        None => units.keys().filter(|n| active(n) == "failed").cloned().collect(),
    };
    let mut out = vec![];
    for n in &names {
        let Some(u) = units.get(n) else {
            let near: Vec<&str> = units.keys().map(|k| events::short(k)).filter(|k| k.contains(events::short(n)) || events::short(n).contains(k)).collect();
            // ユニットのファイルはもうなくても、記録にはある (消したサービス)
            let was = init.iter().any(|e| e["unit"] == n.as_str());
            let more = if was { format!(" now (its unit file is gone); aios log {}", events::short(n)) } else if near.is_empty() { String::new() } else { format!(" (near: {})", near.join(" ")) };
            eprintln!("aios why: no service {}{}", events::short(n), more);
            std::process::exit(1);
        };
        out.push(events::why(u, &active(n)));
    }
    if json {
        return println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    }
    if out.is_empty() {
        return println!("no service has failed");
    }
    for (i, v) in out.iter().enumerate() {
        if i > 0 {
            println!();
        }
        tell(v);
    }
}

fn tell(v: &Value) {
    let line = |k: &str, w: &str| println!("  {:<8} {}", k, clean(w));
    let at = |x: &Value| time_s(x.as_u64().unwrap_or(0));
    let f = &v["failed"];
    println!("{}: {}", clean(s(v, "service")), if s(v, "active").is_empty() { "unknown" } else { s(v, "active") });
    if let Some(w) = v["skipped"].as_str() {
        line("skipped", w);
    }
    if f.is_object() {
        let n = f["times"].as_u64().unwrap_or(1);
        let more = if n > 1 { format!(", {} times until {}", n, at(&f["last"])) } else { String::new() };
        line("failed", &format!("{}  {}{}", at(&f["first"]), s(f, "how"), more));
    } else {
        line("failed", "never, as far as init.log goes");
    }
    let g = &v["good"];
    if g.is_object() {
        line("ran well", &format!("{} to {}", at(&g["from"]), at(&g["to"])));
    } else if f.is_object() {
        line("ran well", "never, as far as init.log goes");
    }
    if let Some(c) = v["changed"].as_array() {
        println!("  {}:", if c.is_empty() { "changed  nothing in between (packages, /etc, boots)" } else { "changed in between (* looks related)" });
        for e in c {
            let mark = if e["related"] == true { "*" } else { " " };
            let after = if e["after"] == true { ", after the first failure (maybe before it too)" } else { "" };
            let hint = e["hint"].as_str().map_or(String::new(), |h| format!("  [{}]", clean(h)));
            println!("  {} {}  {:<5} {}{}{}", mark, time_s(t(e)), s(e, "kind"), text(e), after, hint);
        }
        if let Some(n) = v["left_out"].as_u64() {
            println!("    ({} more: aios log --since \"{}\")", n, if g.is_object() { at(&g["from"]) } else { at(&f["first"]) });
        }
    }
    if v["crash"].is_object() {
        line("crash", &format!("{}  [aios crash {}]", s(&v["crash"], "what"), v["crash"]["n"]));
    }
    for (i, l) in v["log"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).enumerate() {
        line(if i == 0 { "it said" } else { "" }, l);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        unsafe { std::env::set_var("TZ", "UTC") };
        let now = 1_798_216_245; // 2026-12-25 16:30:45 UTC
        let w = |x: &str, end| when(x, now, 7, end).map(time);
        assert_eq!(when("boot", now, 7, false), Some(7));
        assert_eq!(when("90s", now, 7, false), Some(now - 90));
        assert_eq!(w("2h", false).as_deref(), Some("2026-12-25 14:30"));
        assert_eq!(w("12:05", false).as_deref(), Some("2026-12-25 12:05"));
        assert_eq!(when("2026-12-25 16:30:45", now, 7, false), Some(now));
        assert_eq!(when("16:30:44", now, 7, true), Some(now - 1));
        assert_eq!(when("16:29", now, 7, true), Some(now - 46));
        assert_eq!(w("17:00", false).as_deref(), Some("2026-12-24 17:00"));
        assert_eq!(w("2026-12-24", false).as_deref(), Some("2026-12-24 00:00"));
        assert_eq!(w("2026-12-24", true).as_deref(), Some("2026-12-24 23:59"));
        assert_eq!(w("2026-12-24 08:01", false).as_deref(), Some("2026-12-24 08:01"));
        for x in ["", "x", "12", "25:00", "2026-13-01", "2026-12", "12:00:00:00", "12:-1", "é", "3y"] {
            assert_eq!(when(x, now, 7, false), None, "{}", x);
        }
    }
}
