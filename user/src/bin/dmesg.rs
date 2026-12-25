// dmesg: カーネルのことば (/proc/kmsg) を見る。オプションは util-linux のものと同じ。読めるのは root と wheel の人
#[path = "../lib/klog.rs"]
mod klog;
#[path = "../lib/opts.rs"]
mod opts;
#[path = "../lib/when.rs"]
mod when;

use opts::Val::{May, Must, No};
use std::process::exit;

const HELP: &str = "usage: dmesg [OPTIONS]    (aios: the messages of the kernel since this boot, the newest 256 KiB)
  -T, --ctime          times of day instead of seconds since the boot    --time-format ctime|iso|notime|raw
  -t, --notime         no times      -H, --human    times of day
  -w, --follow         wait for new messages      -W, --follow-new    only the new ones
  -l, --level LIST     err, warn+, ... (aios guesses: oom, a stuck CPU, a GPU error, a broken ext4 are err, the rest info)
  -x, --decode         facility and level before each line      -J, --json
  --since T, --until T \"1 hour ago\", -30m, 12:30, \"2026-12-25 12:30\"
a kernel that crashed: aios crash; everything in the order of time: journalctl -b";

const KNOWN: &[opts::Opt] = &[
    ('T', "ctime", No),
    ('t', "notime", No),
    ('H', "human", No),
    ('w', "follow", No),
    ('W', "follow-new", No),
    ('l', "level", Must),
    ('f', "facility", Must),
    ('k', "kernel", No),
    ('u', "userspace", No),
    ('x', "decode", No),
    ('r', "raw", No),
    ('J', "json", No),
    ('P', "nopager", No),
    ('L', "color", May),
    ('S', "syslog", No),
    ('s', "buffer-size", Must),
    ('h', "help", No),
    ('V', "version", No),
    ('\0', "time-format", Must),
    ('\0', "since", Must),
    ('\0', "until", Must),
    ('c', "read-clear", No),
    ('C', "clear", No),
    ('n', "console-level", Must),
    ('D', "console-off", No),
    ('E', "console-on", No),
];

const LEVELS: [&str; 8] = ["emerg", "alert", "crit", "err", "warn", "notice", "info", "debug"];

fn die(text: &str) -> ! {
    eprintln!("dmesg: {}", text);
    exit(1)
}

/// "err,warn"、"warn+" (それより重いものも)、"+notice" (軽いものも)
fn levels(w: &str) -> Option<Vec<u8>> {
    let mut v = vec![];
    for p in w.split(',') {
        if let Some(n) = p.strip_suffix('+') {
            v.extend(0..=klog::level(n)?);
        } else if let Some(n) = p.strip_prefix('+') {
            v.extend(klog::level(n)?..8);
        } else {
            v.push(klog::level(p)?);
        }
    }
    Some(v)
}

fn main() {
    // 読み手のいないパイプに書いたら、ほかのコマンドと同じように静かに終わる
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (got, rest) = opts::read(&args, KNOWN).unwrap_or_else(|e| die(&format!("{} (see: dmesg --help)", e)));
    let has = |n: &str| got.iter().any(|g| g.0 == n);
    let last = |n: &str| got.iter().rfind(|g| g.0 == n).and_then(|g| g.1.clone());
    if has("help") {
        return println!("{}", HELP);
    }
    if has("version") {
        return println!("dmesg of aios {}", std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim());
    }
    if let Some(r) = rest.first() {
        die(&format!("{}: what is it? (to search: dmesg | grep {})", r, r));
    }
    if has("clear") || has("read-clear") {
        die("aios's kernel log cannot be cleared; to see only what is new: dmesg -W, or dmesg --since -5m");
    }
    if has("console-level") || has("console-off") || has("console-on") {
        die("aios's kernel writes every message to its console");
    }
    let only = last("level").map(|w| levels(&w).unwrap_or_else(|| die(&format!("unknown level '{}' ({})", w, LEVELS.join(" ")))));
    // 出すのはカーネルだけ
    let none = has("userspace") && !has("kernel") || last("facility").is_some_and(|f| !f.split(',').any(|f| f == "kern"));
    let form = match last("time-format").as_deref() {
        None if has("notime") => "notime",
        None if has("ctime") || has("human") => "ctime",
        None | Some("raw") => "raw",
        Some("ctime") => "ctime",
        Some("iso") => "iso",
        Some("notime") => "notime",
        Some(f) => die(&format!("unknown time format '{}' (aios has: ctime iso notime raw)", f)),
    };
    let read = || klog::read().unwrap_or_else(|e| die(&format!("read kernel buffer failed: {} (run as root: sudo dmesg)", e)));
    let born = klog::born();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let time = |n: &str| last(n).map(|w| when::like_systemd(&w, now, born).unwrap_or_else(|| die(&format!("invalid time value \"{}\"", w))));
    let (since, until) = (time("since"), time("until"));
    let hit = |l: &klog::Line| {
        let t = born + l.at as u64;
        !none && only.as_ref().is_none_or(|v| v.contains(&l.level())) && since.is_none_or(|s| t >= s) && until.is_none_or(|u| t <= u)
    };
    let say = |l: &klog::Line| {
        let t = born + l.at as u64;
        let at = match form {
            "ctime" => format!("[{}] ", when::show(t, "%a %b %e %H:%M:%S %Y")),
            "iso" => format!("{},{:06}{} ", when::show(t, "%Y-%m-%dT%H:%M:%S"), (l.at.fract() * 1e6) as u32, when::show(t, "%z")),
            "notime" => String::new(),
            _ => format!("{} ", l.stamp()),
        };
        let who = if has("raw") {
            format!("<{}>", l.level())
        } else if has("decode") {
            format!("kern  :{:<6}: ", LEVELS[l.level() as usize])
        } else {
            String::new()
        };
        let text: String = l.text.chars().map(|c| if c.is_control() && c != '\t' { '?' } else { c }).collect();
        println!("{}{}{}", who, at, text);
    };

    let v = read();
    if has("json") {
        let rows: Vec<_> = v.iter().filter(|l| hit(l)).map(|l| serde_json::json!({ "pri": l.level(), "time": l.at, "msg": l.text })).collect();
        return println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "dmesg": rows })).unwrap_or_default());
    }
    if !has("follow-new") {
        v.iter().filter(|l| hit(l)).for_each(say);
    }
    if !has("follow") && !has("follow-new") {
        return;
    }
    let mut end = v.last().cloned();
    loop {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let v = read();
        klog::since(&v, end.as_ref()).iter().filter(|l| hit(l)).for_each(say);
        end = v.last().cloned().or(end);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn levels() {
        let l = |w: &str| super::levels(w);
        assert_eq!((l("err"), l("crit+"), l("+info"), l("err,7"), l("loud")), (Some(vec![3]), Some(vec![0, 1, 2]), Some(vec![6, 7]), Some(vec![3, 7]), None));
    }
}
