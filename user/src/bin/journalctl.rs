// journalctl: サービスのログ (/var/log/UNIT.log)、init のしたこと (init.log)、落ちたもの、カーネルのことば (/proc/kmsg) を、時刻の順の
// 1 本にして見る。オプションは systemd のものと同じ。aios にないものは、だまってちがうものを出さずに、ないと言う
//   サービスの行の時刻は、init のしるし (lib/logmark.rs) から引く (1 秒まで。しるしのない古い行は、時刻がわからない)
#[path = "../lib/crash.rs"]
#[allow(dead_code)]
mod crash;
#[path = "../lib/events.rs"]
mod events;
#[path = "../lib/initctl.rs"]
mod initctl;
#[path = "../lib/klog.rs"]
mod klog;
#[path = "../lib/logmark.rs"]
mod logmark;
#[path = "../lib/opts.rs"]
mod opts;
#[path = "../lib/pkglog.rs"]
#[allow(dead_code)]
mod pkglog;
#[path = "../lib/unit.rs"]
#[allow(dead_code)]
mod unit;
#[path = "../lib/when.rs"]
mod when;

use opts::Val::{May, Must, No, Num};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::process::exit;
use std::time::{Duration, Instant};

const HELP: &str = "usage: journalctl [OPTIONS]    (aios: the logs of services, init and the kernel, in the way of systemd)
  -u, --unit UNIT      this service (again for more; * and ? work); without it, everything
  -k, --dmesg          only the kernel, this boot
  -b, --boot [N]       this boot (0), the one before (-1), ...    --list-boots
  -S, --since T        -U, --until T    \"1 hour ago\", -30m, today, 12:30, \"2026-12-25 12:30\", @UNIX, boot
  -g, --grep REGEX     lines that match (small letters match both; exit 1 when none does)
  -p, --priority P     err, warning, 0..3: failures of services, crashed programs, big kernel messages
  -t, --identifier ID  the name before the colon (sshd, init, kernel, crash)
  -n, --lines [N]      the newest N (10); +N the oldest      -r, --reverse    -f, --follow
  -o, --output FORM    short short-iso short-full short-unix cat json json-pretty
  -q, --quiet          no notes      --utc    --no-hostname    --disk-usage
what happened on the machine (packages, /etc, services, crashes): aios log; why a service fails: aios why";

const KNOWN: &[opts::Opt] = &[
    ('u', "unit", Must),
    ('k', "dmesg", No),
    ('b', "boot", Num),
    ('S', "since", Must),
    ('U', "until", Must),
    ('g', "grep", Must),
    ('p', "priority", Must),
    ('t', "identifier", Must),
    ('n', "lines", Num),
    ('r', "reverse", No),
    ('f', "follow", No),
    ('e', "pager-end", No),
    ('o', "output", Must),
    ('q', "quiet", No),
    ('a', "all", No),
    ('x', "catalog", No),
    ('l', "full", No),
    ('m', "merge", No),
    ('h', "help", No),
    ('\0', "case-sensitive", May),
    ('\0', "no-tail", No),
    ('\0', "no-full", No),
    ('\0', "no-hostname", No),
    ('\0', "no-pager", No),
    ('\0', "utc", No),
    ('\0', "system", No),
    ('\0', "sync", No),
    ('\0', "flush", No),
    ('\0', "list-boots", No),
    ('\0', "disk-usage", No),
    ('\0', "version", No),
    // aios にないもの (ABSENT)
    ('\0', "user", No),
    ('\0', "user-unit", Must),
    ('\0', "rotate", No),
    ('\0', "vacuum-size", Must),
    ('\0', "vacuum-time", Must),
    ('\0', "vacuum-files", Must),
    ('\0', "verify", No),
    ('N', "fields", No),
    ('F', "field", Must),
    ('D', "directory", Must),
    ('M', "machine", Must),
    ('\0', "file", Must),
    ('\0', "root", Must),
    ('\0', "cursor", Must),
    ('\0', "after-cursor", Must),
    ('\0', "show-cursor", No),
    ('\0', "facility", Must),
    ('\0', "output-fields", Must),
];

const FILES: &str = "the log of a service is one file, /var/log/UNIT.log; to empty one: sudo truncate -s 0 /var/log/UNIT.log";

const ABSENT: &[(&str, &str)] = &[
    ("user", "there are no services per user"),
    ("user-unit", "there are no services per user"),
    ("rotate", FILES),
    ("vacuum-size", FILES),
    ("vacuum-time", FILES),
    ("vacuum-files", FILES),
    ("verify", FILES),
    ("fields", "the fields are those of -o json"),
    ("field", "the fields are those of -o json; the services: systemctl list-units --all"),
    ("directory", "it reads only the logs of this machine, in /var/log"),
    ("machine", "it reads only the logs of this machine, in /var/log"),
    ("file", "it reads only the logs of this machine, in /var/log"),
    ("root", "it reads only the logs of this machine, in /var/log"),
    ("cursor", "use --since"),
    ("after-cursor", "use --since"),
    ("show-cursor", "use --since"),
    ("facility", "use -k for the kernel, -u for a service"),
    ("output-fields", "use -o json"),
];

const FORMS: [&str; 7] = ["short", "short-iso", "short-full", "short-unix", "cat", "json", "json-pretty"];

fn die(text: &str) -> ! {
    eprintln!("journalctl: {}", text);
    exit(1)
}

/// 1 行
#[derive(Clone, Debug, PartialEq)]
struct Line {
    /// 時刻 (わからなければ None)
    t: Option<u64>,
    /// 秒より下 (カーネルのだけ)
    us: u32,
    /// だれ: ユニットの短い名前か init、kernel、crash
    id: String,
    /// 話のユニット (init の行も)
    unit: Option<String>,
    text: String,
    prio: u8,
    hint: Option<String>,
}

/// サービスの行の頭の <3> (systemd と同じく、重さとして読む)
fn prio(text: &str) -> (u8, &str) {
    let b = text.as_bytes();
    if b.len() > 2 && b[0] == b'<' && (b'0'..b'8').contains(&b[1]) && b[2] == b'>' { (b[1] - b'0', &text[3..]) } else { (6, text) }
}

fn service_line(unit: &str, t: Option<u64>, raw: &[u8]) -> Line {
    let text = String::from_utf8_lossy(raw);
    let (prio, text) = prio(text.trim_end_matches(['\n', '\r']));
    Line { t, us: 0, id: events::short(unit).into(), unit: Some(unit.into()), text: text.into(), prio, hint: None }
}

/// サービスのログを、頭から順に読む
struct Log {
    unit: String,
    r: BufReader<File>,
    pos: u64,
    end: u64,
    marks: Vec<(u64, u64)>,
    i: usize,
    fresh: Option<u64>,
}

/// at より前で、行の頭になっているところ
fn line_start(f: &mut File, at: u64) -> u64 {
    let mut end = at;
    let mut b = [0u8; 4096];
    while end > 0 {
        let from = end.saturating_sub(b.len() as u64);
        let n = (end - from) as usize;
        if f.seek(SeekFrom::Start(from)).and_then(|_| f.read_exact(&mut b[..n])).is_err() {
            return at;
        }
        if let Some(i) = b[..n].iter().rposition(|&c| c == b'\n') {
            return from + i as u64 + 1;
        }
        end = from;
    }
    0
}

/// 終わり (end) から n 行のはじまり
fn tail_start(f: &mut File, end: u64, n: u64) -> u64 {
    let (mut at, mut left) = (end, n + 1);
    let mut b = vec![0u8; 65536];
    // 終わりの行が、改行で終わっていなければ
    let mut last = [0u8; 1];
    if end > 0 && f.seek(SeekFrom::Start(end - 1)).and_then(|_| f.read_exact(&mut last)).is_ok() && last[0] != b'\n' {
        left = n;
    }
    while at > 0 && left > 0 {
        let from = at.saturating_sub(b.len() as u64);
        let k = (at - from) as usize;
        if f.seek(SeekFrom::Start(from)).and_then(|_| f.read_exact(&mut b[..k])).is_err() {
            return 0;
        }
        for i in (0..k).rev().filter(|&i| b[i] == b'\n') {
            left -= 1;
            if left == 0 {
                return from + i as u64 + 1;
            }
        }
        at = from;
    }
    0
}

impl Log {
    /// since より前の印のところまでと、newest があれば終わりの newest 行より前は、読まない。whole なら、書きかけの行はあとで
    fn open(unit: &str, since: Option<u64>, newest: Option<u64>, whole: bool) -> Option<Log> {
        let mut f = File::open(logmark::log_path(unit)).ok()?;
        let m = f.metadata().ok()?;
        let marks = logmark::read(unit);
        let end = if whole { line_start(&mut f, m.len()) } else { m.len() };
        let mut pos = 0;
        if let Some(at) = since.and_then(|t| marks.iter().rposition(|m| m.0 < t && m.0 > 0)).map(|i| marks[i].1.min(end)) {
            pos = line_start(&mut f, at);
        }
        if let Some(n) = newest {
            pos = pos.max(tail_start(&mut f, end, n));
        }
        f.seek(SeekFrom::Start(pos)).ok()?;
        Some(Log { unit: unit.into(), r: BufReader::with_capacity(65536, f), pos, end, marks, i: 0, fresh: logmark::fresh(m.mtime().max(0) as u64, crash::now()) })
    }
}

impl Iterator for Log {
    type Item = Line;
    fn next(&mut self) -> Option<Line> {
        if self.pos >= self.end {
            return None;
        }
        let mut b = vec![];
        let n = self.r.read_until(b'\n', &mut b).ok()? as u64;
        self.pos += n;
        (n > 0).then(|| service_line(&self.unit, logmark::time_of(&self.marks, &mut self.i, self.pos, self.fresh), &b))
    }
}

/// init のしたことと、落ちたもの
fn event_line(e: &Value) -> Line {
    let kind = events::s(e, "kind");
    let unit = match kind {
        "service" => Some(events::s(e, "name")),
        _ => e["service"].as_str(),
    };
    let prio = match (kind, e["bad"] == true) {
        ("crash", _) => 2,
        (_, true) => 3,
        _ => 6,
    };
    let id = if kind == "crash" { "crash" } else { "init" };
    Line { t: Some(events::t(e)), us: 0, id: id.into(), unit: unit.map(unit::full_name), text: events::text(e), prio, hint: e["hint"].as_str().map(String::from) }
}

fn kernel_line(l: &klog::Line, born: u64) -> Line {
    Line { t: Some(born + l.at as u64), us: (l.at.fract() * 1e6) as u32, id: "kernel".into(), unit: None, text: l.text.clone(), prio: l.level(), hint: None }
}

/// 何本かの流れを、時刻の順の 1 本に。1 本の中の順は変えない (時計がもどっても、サービスの行は書かれた順)
struct Merge<'a> {
    v: Vec<std::iter::Peekable<Box<dyn Iterator<Item = Line> + 'a>>>,
}

impl Iterator for Merge<'_> {
    type Item = Line;
    fn next(&mut self) -> Option<Line> {
        // 同じ秒なら、カーネル、init の「はじめた」、サービスの行、init の「終わった」の順 (v の並びと rank)
        let rank = |l: &Line| match l.id.as_str() {
            "kernel" => 0,
            "init" if l.text.contains("started") => 1,
            "init" | "crash" => 3,
            _ => 2,
        };
        let (_, i) = self.v.iter_mut().enumerate().filter_map(|(i, s)| s.peek().map(|l| ((l.t.unwrap_or(0), rank(l)), i))).min()?;
        self.v[i].next()
    }
}

/// 起動: (boot_id、はじまり、いちばん新しい記録)。古い順。いまのものが終わり。first はカーネルのはじめの行の時刻
fn boots(log: &[Value], first: Option<u64>, now: u64) -> Vec<(String, u64, u64)> {
    let mut v: Vec<(String, u64, u64)> = vec![];
    for e in log {
        if events::s(e, "ev") == "boot" {
            v.push((events::s(e, "boot").replace('-', ""), events::t(e), events::t(e)));
        } else if let Some(b) = v.last_mut() {
            b.2 = events::t(e);
        }
    }
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default().trim().replace('-', "");
    // (起動からの時間が、前の起動からつづいている機械 (TSC を 0 にもどさない) では、btime は起動した時刻でない)
    match v.last_mut().filter(|b| b.0 == id) {
        Some(b) => (b.1, b.2) = (b.1.min(first.unwrap_or(b.1)), now),
        None => v.push((id, first.unwrap_or_else(klog::born), now)),
    }
    v
}

/// -b の書きかたから、何番めの起動か (0 がいま、-1 がその前、1 がいちばん古いもの)
fn pick_boot(b: &[(String, u64, u64)], w: &str) -> Option<usize> {
    if let Ok(n) = w.parse::<i64>() {
        let i = if n > 0 { n - 1 } else { b.len() as i64 - 1 + n };
        return usize::try_from(i).ok().filter(|i| *i < b.len());
    }
    let w = w.replace('-', "");
    b.iter().rposition(|x| w.len() >= 6 && x.0.starts_with(&w))
}

/// 端末のしるし (色など) と、ほかの見えない字をのぞく
fn plain(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\x1b' if it.peek() == Some(&'[') => {
                it.next();
                while it.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            }
            '\t' => o.push(c),
            c if c.is_control() => o.push('?'),
            c => o.push(c),
        }
    }
    o
}

struct Out {
    form: String,
    host: String,
    all: bool,
    explain: bool,
}

impl Out {
    fn text(&self, l: &Line) -> String {
        let text = if self.all || self.form == "cat" { l.text.clone() } else { plain(&l.text) };
        let form = match self.form.as_str() {
            "cat" => return text,
            "json" | "json-pretty" => return self.json(l),
            "short-iso" => "%Y-%m-%dT%H:%M:%S%z",
            "short-full" => "%a %Y-%m-%d %H:%M:%S %Z",
            "short-unix" => "%s",
            _ => "%b %d %H:%M:%S",
        };
        let at = l.t.map_or_else(|| format!("{:<15}", "(no time)"), |t| when::show(t, form));
        let hint = l.hint.as_ref().filter(|_| self.explain).map_or(String::new(), |h| format!("  [{}]", h));
        format!("{} {}{}: {}{}", at, self.host, l.id, text, hint)
    }

    fn json(&self, l: &Line) -> String {
        let from = match l.id.as_str() {
            "kernel" => "kernel",
            "init" | "crash" => "journal",
            _ => "stdout",
        };
        let mut v = json!({ "PRIORITY": l.prio.to_string(), "SYSLOG_IDENTIFIER": l.id, "_TRANSPORT": from, "MESSAGE": l.text });
        if let Some(t) = l.t {
            v["__REALTIME_TIMESTAMP"] = json!((t * 1_000_000 + l.us as u64).to_string());
        }
        if let Some(u) = &l.unit {
            // systemd と同じく、init がユニットのことを言うのは UNIT
            v[if from == "journal" { "UNIT" } else { "_SYSTEMD_UNIT" }] = json!(u);
        }
        if !self.host.is_empty() {
            v["_HOSTNAME"] = json!(self.host.trim());
        }
        if self.form == "json" { v.to_string() } else { serde_json::to_string_pretty(&v).unwrap_or_default() }
    }
}

/// 行をえらぶもの
struct Want {
    since: Option<u64>,
    until: Option<u64>,
    grep: Option<(regex::Regex, bool)>,
    prio: (u8, u8),
    ids: Vec<String>,
    /// 時刻がわからないので、はずした行の数
    lost: u64,
}

impl Want {
    fn new_enough(&mut self, l: &Line) -> bool {
        match l.t {
            None if self.since.is_some() || self.until.is_some() => {
                self.lost += 1;
                false
            }
            t => t.is_none_or(|t| self.since.is_none_or(|s| t >= s) && self.until.is_none_or(|u| t <= u)),
        }
    }

    fn says(&self, l: &Line) -> bool {
        (self.prio.0..=self.prio.1).contains(&l.prio)
            && (self.ids.is_empty() || self.ids.contains(&l.id))
            && self.grep.as_ref().is_none_or(|(re, small)| if *small { re.is_match(&l.text.to_lowercase()) } else { re.is_match(&l.text) })
    }
}

/// "err" は 0..3、"0..3" と "err..warning" も
fn priorities(w: &str) -> Option<(u8, u8)> {
    match w.split_once("..") {
        Some((a, b)) => {
            let (a, b) = (klog::level(a)?, klog::level(b)?);
            Some((a.min(b), a.max(b)))
        }
        None => Some((0, klog::level(w)?)),
    }
}

/// ログのあるユニットと、ファイルのあるユニット
fn units() -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir("/var/log").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.strip_suffix(".log").filter(|n| n.ends_with(".service")).map(String::from)).collect();
    v.extend(unit::load_all().into_keys());
    v.sort();
    v.dedup();
    v
}

fn choose(pats: &[String]) -> Vec<String> {
    let all = units();
    let mut v = vec![];
    for p in pats {
        let full = unit::full_name(p);
        if p.contains(['*', '?', '[']) {
            v.extend(all.iter().filter(|n| opts::glob(p, n) || opts::glob(&full, n)).cloned());
        } else if all.contains(&full) {
            v.push(full);
        } else {
            let short = events::short(&full);
            let near: Vec<&str> = all.iter().filter(|n| n.contains(short) || short.contains(events::short(n))).map(String::as_str).collect();
            die(&format!("there is no unit {}{}", full, if near.is_empty() { " (systemctl list-units --all)".into() } else { format!(" (did you mean {}?)", near.join(" or ")) }));
        }
    }
    v.sort();
    v.dedup();
    v
}

fn disk_usage() {
    fn walk(dir: &str, v: &mut Vec<(u64, String)>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path().to_string_lossy().into_owned();
            match e.metadata() {
                Ok(m) if m.is_dir() => walk(&p, v),
                Ok(m) => v.push((m.blocks() * 512, p)),
                _ => {}
            }
        }
    }
    let size = |n: u64| match n {
        0..1024 => format!("{}B", n),
        1024..1048576 => format!("{:.1}K", n as f64 / 1024.0),
        1048576..1073741824 => format!("{:.1}M", n as f64 / 1048576.0),
        _ => format!("{:.1}G", n as f64 / 1073741824.0),
    };
    let mut v = vec![];
    walk("/var/log", &mut v);
    v.sort_by(|a, b| b.cmp(a));
    println!("The logs take up {} in /var/log.", size(v.iter().map(|x| x.0).sum()));
    for (n, p) in v.iter().take(5).filter(|x| x.0 >= 1 << 20) {
        println!("{:>8} {}", size(*n), p);
    }
}

fn list_boots(b: &[(String, u64, u64)], json: bool) {
    let n = b.len() as i64;
    if json {
        let v: Vec<Value> = b.iter().enumerate().map(|(i, b)| json!({ "index": i as i64 + 1 - n, "boot_id": b.0, "first_entry": b.1 * 1_000_000, "last_entry": b.2 * 1_000_000 })).collect();
        return println!("{}", Value::Array(v));
    }
    println!("IDX BOOT ID                          FIRST ENTRY                 LAST ENTRY");
    for (i, b) in b.iter().enumerate() {
        let t = |t| when::show(t, "%a %Y-%m-%d %H:%M:%S %Z");
        println!("{:>3} {:<32} {:<27} {}", i as i64 + 1 - n, b.0, t(b.1), t(b.2));
    }
}

fn main() {
    // 読み手のいないパイプに書いたら、ほかのコマンドと同じように静かに終わる
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (got, rest) = opts::read(&args, KNOWN).unwrap_or_else(|e| die(&format!("{} (see: journalctl --help)", e)));
    let has = |n: &str| got.iter().any(|g| g.0 == n);
    let last = |n: &str| got.iter().rfind(|g| g.0 == n).map(|g| g.1.clone().unwrap_or_default());
    let every = |n: &str| got.iter().filter(|g| g.0 == n).filter_map(|g| g.1.clone()).collect::<Vec<_>>();
    if has("help") {
        return println!("{}", HELP);
    }
    if has("version") {
        return println!("journalctl of aios {}", fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim());
    }
    if let Some((n, why)) = ABSENT.iter().find(|a| has(a.0)) {
        die(&format!("aios does not have --{}: {}", n, why));
    }
    let mut pats = every("unit");
    let mut ids = every("identifier");
    // FIELD=VALUE (systemd と同じ)
    for r in &rest {
        match r.split_once('=') {
            Some(("_SYSTEMD_UNIT" | "UNIT", u)) => pats.push(u.into()),
            Some(("SYSLOG_IDENTIFIER" | "_COMM", i)) => ids.push(i.into()),
            Some((k, _)) => die(&format!("aios keeps no field {} (it has _SYSTEMD_UNIT and SYSLOG_IDENTIFIER)", k)),
            None => die(&format!("{}: what is it? (a service: journalctl -u {})", r, r)),
        }
    }
    if has("utc") {
        // (ほかの糸はまだない)
        unsafe { std::env::set_var("TZ", "UTC0") };
    }
    let form = last("output").unwrap_or("short".into());
    if !FORMS.contains(&form.as_str()) {
        die(&format!("no output format {} (aios has: {})", form, FORMS.join(" ")));
    }
    if has("disk-usage") {
        return disk_usage();
    }
    if has("sync") || has("flush") {
        // サービスはファイルにじかに書くので、待つものはない
        return;
    }
    let now = crash::now();
    let quiet = has("quiet");
    let note = |s: &str| {
        if !quiet {
            eprintln!("journalctl: note: {}", s);
        }
    };
    let log = events::init_log();
    let kernel = klog::read();
    let boots = boots(&log, kernel.as_ref().ok().and_then(|v| Some(klog::born() + v.first()?.at as u64)), now);
    if has("list-boots") {
        return list_boots(&boots, form.starts_with("json"));
    }

    let kernel_only = has("dmesg");
    let mut want = Want { since: None, until: None, grep: None, prio: (0, 7), ids, lost: 0 };
    if let Some(b) = last("boot").or(kernel_only.then(String::new)).filter(|b| b != "all") {
        let i = pick_boot(&boots, if b.is_empty() { "0" } else { &b }).unwrap_or_else(|| die(&format!("no boot {} (journalctl --list-boots)", b)));
        want.since = Some(boots[i].1);
        want.until = boots.get(i + 1).map(|n| n.1 - 1);
        if kernel_only && i + 1 < boots.len() {
            die("the kernel's messages of earlier boots are not kept (of one that crashed: aios crash)");
        }
    }
    let born = boots.last().map_or(0, |b| b.1);
    let time = |n: &str| last(n).map(|w| when::like_systemd(&w, now, born).unwrap_or_else(|| die(&format!("{}: not a time (\"1 hour ago\", -30m, today, 12:30, \"2026-12-25 12:30\", @UNIX, boot)", w))));
    // -b と --since の両方なら、せまいほう
    if let Some(t) = time("since") {
        want.since = Some(want.since.map_or(t, |s| s.max(t)));
    }
    if let Some(t) = time("until") {
        want.until = Some(want.until.map_or(t, |u| u.min(t)));
    }
    if let Some(p) = last("priority") {
        want.prio = priorities(&p).unwrap_or_else(|| die(&format!("no priority {} (emerg alert crit err warning notice info debug, 0 to 7)", p)));
    }
    if let Some(g) = last("grep") {
        let re = regex::Regex::new(&g).unwrap_or_else(|e| die(&format!("--grep: {}", e)));
        let small = match last("case-sensitive").as_deref() {
            Some("no" | "false" | "0") => die("--case-sensitive=no: write the pattern in small letters instead"),
            Some(_) => false,
            None => !g.chars().any(char::is_uppercase),
        };
        want.grep = Some((re, small));
    }
    let follow = has("follow");
    let mut n = last("lines").map_or(if follow && !has("no-tail") { "10".into() } else { String::from("all") }, |n| if n.is_empty() { "10".into() } else { n });
    if has("pager-end") && !has("lines") && !follow {
        n = "1000".into();
    }
    let oldest = n.starts_with('+');
    let n: Option<u64> = if n == "all" { None } else { Some(n.trim_start_matches('+').parse().unwrap_or_else(|_| die(&format!("--lines: {}: not a number", n)))) };

    let names = if pats.is_empty() { units() } else { choose(&pats) };
    let one = !pats.is_empty();
    // 選びかたがなければ、ログの終わりだけ読めばたりる
    let simple = want.grep.is_none() && want.until.is_none() && want.prio == (0, 7) && want.ids.is_empty();
    let newest = n.filter(|_| simple && !oldest);
    let mut src: Vec<Box<dyn Iterator<Item = Line>>> = vec![];
    let mut kernel_last = None;
    if !one {
        match kernel {
            Ok(v) => {
                kernel_last = v.last().cloned();
                let born = klog::born();
                src.push(Box::new(v.into_iter().map(move |l| kernel_line(&l, born))));
            }
            Err(e) if kernel_only => die(&format!("{}: {} (run as root: sudo journalctl -k)", klog::PATH, e)),
            Err(_) => note("the kernel's messages are for root (sudo journalctl)"),
        }
    }
    if !kernel_only {
        let about = |l: &Line| !one || l.unit.as_ref().is_some_and(|u| names.contains(u));
        let of = |v: Vec<Value>| v.iter().map(event_line).filter(about).collect::<Vec<_>>().into_iter();
        src.push(Box::new(of(events::of_init(&log))));
        src.push(Box::new(of(events::of_crash())));
    }
    // (follow のとき: ここまで読んだ)
    let mut read: BTreeMap<String, u64> = BTreeMap::new();
    if !kernel_only {
        for u in &names {
            if let Some(l) = Log::open(u, want.since, newest, follow) {
                read.insert(u.clone(), l.end);
                src.push(Box::new(l));
            }
        }
    }

    let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let host = if has("no-hostname") || host.trim().is_empty() { String::new() } else { format!("{} ", host.trim()) };
    let out = Out { form, host, all: has("all"), explain: has("catalog") };
    let mut to = std::io::BufWriter::new(std::io::stdout().lock());
    // 起動のさかい
    let mut seen = None;
    let cut = !out.form.starts_with("json") && out.form != "cat" && !quiet;
    let mut say = |to: &mut dyn Write, l: &Line| {
        if cut && let Some(t) = l.t {
            let b = boots.iter().rposition(|b| b.1 <= t);
            if seen.is_some_and(|s| s != b)
                && let Some(b) = b
            {
                let _ = writeln!(to, "-- Boot {} --", boots[b].0);
            }
            seen = Some(b);
        }
        let _ = writeln!(to, "{}", out.text(l));
    };
    let mut shown = 0u64;
    let all = Merge { v: src.into_iter().map(Iterator::peekable).collect() };
    let mut keep: VecDeque<Line> = VecDeque::new();
    let hold = has("reverse") || n.is_some() && !oldest;
    for l in all {
        if !want.says(&l) || !want.new_enough(&l) {
            continue;
        }
        shown += 1;
        if hold {
            keep.push_back(l);
            if n.is_some_and(|n| !oldest && keep.len() as u64 > n) {
                keep.pop_front();
            }
        } else {
            say(&mut to, &l);
        }
        if oldest && n.is_some_and(|n| shown >= n) {
            break;
        }
    }
    let show: Box<dyn Iterator<Item = &Line>> = if has("reverse") { Box::new(keep.iter().rev()) } else { Box::new(keep.iter()) };
    show.for_each(|l| say(&mut to, l));
    if shown == 0 && !quiet && !out.form.starts_with("json") && !follow {
        let _ = writeln!(to, "-- No entries --");
    }
    let _ = to.flush();
    if want.lost > 0 {
        note(&format!("{} lines left out: when they were written is not known (they are older than the times that init keeps). See them without --since, --until and -b", want.lost));
    }
    if want.prio.1 < 6 && !kernel_only {
        note("services give their lines no priority, so they count as info. To look inside them: -g 'error|fail'");
    }
    if !follow {
        exit((shown == 0 && want.grep.is_some()) as i32);
    }
    tail(&want, &names, one, kernel_only, read, kernel_last, &mut |l| {
        say(&mut to, l);
        let _ = to.flush();
    })
}

/// -f: 新しい行を、来るたびに
fn tail(want: &Want, names: &[String], one: bool, kernel_only: bool, mut read: BTreeMap<String, u64>, mut kernel_last: Option<klog::Line>, say: &mut dyn FnMut(&Line)) -> ! {
    let size = |p: &str| fs::metadata(p).map_or(0, |m| m.len());
    // path の at からの、改行で終わる行
    let news = |path: &str, at: &mut u64| -> Vec<Vec<u8>> {
        let len = size(path);
        if len < *at {
            // 空にされた
            *at = 0;
        }
        let mut b = vec![];
        if len == *at || !File::open(path).is_ok_and(|mut f| f.seek(SeekFrom::Start(*at)).is_ok() && f.take(1 << 20).read_to_end(&mut b).is_ok()) {
            return vec![];
        }
        // (1 MiB より長い行は、そこで切る)
        let n = b.iter().rposition(|&c| c == b'\n').map_or(if b.len() == 1 << 20 { b.len() } else { 0 }, |i| i + 1);
        *at += n as u64;
        b[..n].split_inclusive(|&c| c == b'\n').map(<[u8]>::to_vec).collect()
    };
    let mut init_at = size(events::INIT);
    let mut names = names.to_vec();
    let mut looked = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let now = Some(crash::now());
        let mut v: Vec<Line> = vec![];
        if !kernel_only {
            let recs: Vec<Value> = news(events::INIT, &mut init_at).iter().filter_map(|l| serde_json::from_slice(l).ok()).collect();
            v.extend(events::of_init(&recs).iter().map(event_line).filter(|l| !one || l.unit.as_ref().is_some_and(|u| names.contains(u))));
            for u in &names {
                let at = read.entry(u.clone()).or_insert(0);
                v.extend(news(&logmark::log_path(u), at).iter().map(|b| service_line(u, now, b)));
            }
        }
        if looked.elapsed() >= Duration::from_secs(1) {
            looked = Instant::now();
            if !one && let Ok(k) = klog::read() {
                let born = klog::born();
                v.extend(klog::since(&k, kernel_last.as_ref()).iter().map(|l| kernel_line(l, born)));
                kernel_last = k.last().cloned();
            }
            if !one && !kernel_only {
                names = units();
            }
        }
        v.iter().filter(|l| want.says(l)).for_each(&mut *say);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(t: u64, id: &str, text: &str) -> Line {
        Line { t: (t > 0).then_some(t), us: 0, id: id.into(), unit: None, text: text.into(), prio: 6, hint: None }
    }

    #[test]
    fn one_stream() {
        // 時計がもどっても (b の 9)、1 本の中の順はそのまま
        let a = vec![l(0, "a", "old"), l(5, "a", "a5"), l(10, "a", "a10")];
        let b = vec![l(5, "b", "b5"), l(12, "b", "b12"), l(9, "b", "b9")];
        let i = vec![l(5, "init", "a started"), l(10, "init", "a failed right away: exit 1")];
        let v: Vec<Box<dyn Iterator<Item = Line>>> = vec![Box::new(i.into_iter()), Box::new(a.into_iter()), Box::new(b.into_iter())];
        let m = Merge { v: v.into_iter().map(Iterator::peekable).collect() };
        assert_eq!(m.map(|l| l.text).collect::<Vec<_>>(), ["old", "a started", "a5", "b5", "a10", "a failed right away: exit 1", "b12", "b9"]);
    }

    #[test]
    fn small_things() {
        assert_eq!((prio("<3>bad"), prio("<b>x"), prio("<9>x"), prio("x")), ((3, "bad"), (6, "<b>x"), (6, "<9>x"), (6, "x")));
        assert_eq!((priorities("err"), priorities("4"), priorities("warning..err"), priorities("bad")), (Some((0, 3)), Some((0, 4)), Some((3, 4)), None));
        assert_eq!(plain("\x1b[1;31mred\x1b[0m\ta\x07b"), "red\ta?b");
        let b: Vec<_> = ["aaaaaaaa", "bbbbbbbb", "cccccccc"].iter().map(|x| (x.to_string(), 1, 2)).collect();
        let p = |w: &str| pick_boot(&b, w);
        assert_eq!((p("0"), p("-1"), p("-2"), p("-3"), p("1"), p("4"), p("bbbbbb"), p("zzzzzz")), (Some(2), Some(1), Some(0), None, Some(0), None, Some(1), None));
    }

    #[test]
    fn where_to_start() {
        let p = std::env::temp_dir().join(format!("journalctl-test-{}", std::process::id()));
        fs::write(&p, "one\ntwo\nthree\nfour").unwrap();
        let mut f = File::open(&p).unwrap();
        assert_eq!((line_start(&mut f, 10), line_start(&mut f, 8), line_start(&mut f, 2), line_start(&mut f, 18)), (8, 8, 0, 14));
        assert_eq!((tail_start(&mut f, 18, 1), tail_start(&mut f, 14, 1), tail_start(&mut f, 14, 2), tail_start(&mut f, 14, 9), tail_start(&mut f, 14, 0)), (14, 8, 4, 0, 14));
        fs::remove_file(&p).unwrap();
    }
}
