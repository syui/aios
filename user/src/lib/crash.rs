// 落ちたプログラムの記録 (aios crash、aios get log.crash、aiosd、health)。カーネルは、フォールトや abort で終わるプロセスの
// 終わるまぎわの様子を /proc/ai/crash/N に 8 つまで覚える (kernel/src/crash.rs)。aiosd がそれを読んで (watch)、呼び出しの
// 並び (unwind.rs) と、なぜ落ちたか (why) にして、/var/log/crash/N.json に残す (KEEP こまで。N は通しの番号)。
//
// 並びにするには、落ちたプログラムのファイル (だれが作ったかわからない ELF) を読むので、aiosd (root) は自分では読まず、
// 落ちたプロセスの人の権利にした子 (aios crash --frames。CPU とメモリと時間に上限) に読ませ、その並びだけを受けとる。
// 残すのは名前と行とレジスタだけで、スタックの中身は残さない。読めるのは root と wheel の人。ほかの人は、自分のものを
// カーネルが覚えているあいだだけ (aios crash がその場で並びにする)
#![allow(dead_code)] // aios と aiosd と state.rs で使うものがそれぞれちがう
// ファイル: crash.rs (読むのと、文にするの)、crashcmd.rs (aios crash と、並びにする子)、crashwatch.rs (aiosd が残す)
use serde_json::{Value, json};
use std::fs;

pub const DIR: &str = "/var/log/crash";
pub const RAW: &str = "/proc/ai/crash";
/// 残す数
pub const KEEP: usize = 100;

pub fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn hex(v: &Value) -> Option<u64> {
    u64::from_str_radix(v.as_str()?.trim_start_matches("0x"), 16).ok()
}

/// この起動の印 (カーネルの番号は起動ごとに 1 から)
pub fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default().trim().to_string()
}

pub fn numbers(dir: &str, suffix: &str) -> Vec<u64> {
    let mut v: Vec<u64> = fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.strip_suffix(suffix)?.parse().ok()).collect();
    v.sort();
    v
}

/// カーネルが覚えているもの (古い順。スタックもそのまま)
pub fn raw() -> Vec<Value> {
    numbers(RAW, "").iter().filter_map(|n| serde_json::from_slice(&fs::read(format!("{}/{}", RAW, n)).ok()?).ok()).collect()
}

/// カーネルが落ちたときの記録 (/proc/ai/crash/kernel を aiosd が DIR/kernel-時刻.log に) の、いちばん新しいもの: 時刻、ファイル、
/// なぜ落ちたか
pub fn kernel() -> Option<(u64, String, String)> {
    let t = kernels().pop()?;
    let path = format!("{}/kernel-{}.log", DIR, t);
    let log = fs::read(&path).ok()?;
    Some((t, path, panic_line(&String::from_utf8_lossy(&log))))
}

/// 残してある、カーネルの記録の時刻 (古い順)
pub fn kernels() -> Vec<u64> {
    let mut v: Vec<u64> = fs::read_dir(DIR).into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.strip_prefix("kernel-")?.strip_suffix(".log")?.parse().ok()).collect();
    v.sort();
    v
}

/// 記録の中の、落ちたわけ: 「panic: panicked at 場所:」と、その次の行 (行の頭の [時間] は外して)
fn panic_line(log: &str) -> String {
    let mut lines = log.lines().map(|l| l.split_once("] ").map_or(l, |x| x.1));
    let Some(at) = lines.find_map(|l| l.strip_prefix("panic: panicked at ")) else { return "it stopped without a word (frozen, or reset)".into() };
    let what = lines.next().filter(|l| !l.starts_with("backtrace:")).unwrap_or("");
    format!("{} ({})", what, at.trim_end_matches(':'))
}

/// 残したもの (いちばん新しく落ちた時の、古い順)
pub fn saved() -> Vec<Value> {
    let mut v: Vec<Value> = numbers(DIR, ".json").iter().filter_map(|n| load(*n)).collect();
    v.sort_by_key(|r| (r["t"].as_u64(), r["seq"].as_u64()));
    v
}

/// この起動で、カーネルの何番までを残したか
pub fn kept() -> u64 {
    let boot = json!(boot_id());
    saved().iter().filter(|r| r["boot"] == boot).filter_map(|r| r["seq"].as_u64()).max().unwrap_or(0)
}

/// 同じ落ちかたか (同じプログラムを同じに動かして、同じところで)
pub fn same(a: &Value, b: &Value) -> bool {
    let at = |r| culprit(r).map(frame);
    ["exe", "cmd", "uid", "signal", "service"].iter().all(|k| a[k] == b[k]) && at(a).is_some() && at(a) == at(b)
}

pub fn load(n: u64) -> Option<Value> {
    let mut v: Value = serde_json::from_slice(&fs::read(format!("{}/{}.json", DIR, n)).ok()?).ok()?;
    v["n"] = json!(n);
    Some(v)
}

pub fn signal_name(sig: i64) -> String {
    match sig {
        4 => "SIGILL".into(),
        5 => "SIGTRAP".into(),
        6 => "SIGABRT".into(),
        7 => "SIGBUS".into(),
        8 => "SIGFPE".into(),
        11 => "SIGSEGV".into(),
        31 => "SIGSYS".into(),
        n => format!("signal {}", n),
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// なぜ落ちたか (カーネルの記録から 1 文に)
pub fn why(r: &Value) -> String {
    let sig = r["signal"].as_i64().unwrap_or(0);
    let code = r["code"].as_i64().unwrap_or(0);
    if let Some(by) = r["by"].as_u64() {
        return format!("sent by pid {} (kill)", by);
    }
    // SI_USER と SI_TKILL で、送った人がいない: 自分で (abort は 6)
    if (code == 0 || code == -6) && sig != 6 {
        return "sent by itself (kill, raise): aibox and shells end this way, to pass on how their child ended".into();
    }
    let addr = hex(&r["addr"]);
    let at = format!("{:#x}", addr.unwrap_or(0));
    let place = str_of(r, "addr_is");
    match sig {
        6 => "abort(): an assert, a panic, or a broken heap (what it said is on its stderr)".into(),
        4 => "an illegal instruction: a trap the compiler put there (panic, unreachable), or an instruction this CPU does not have".into(),
        5 => "a trap instruction: a breakpoint, or one the compiler put there (panic, unreachable)".into(),
        8 if code == 1 => "integer division by zero".into(),
        8 => "an arithmetic error".into(),
        31 => format!("system call {} is not allowed by its seccomp filter", r["last_syscall"]),
        7 if code == 1 => format!("a misaligned address: {}", at),
        7 => format!("nothing behind the mapping at {}: a mapped file that got shorter, or no memory left", at),
        11 => {
            let (Some(a), Some(access)) = (addr, r["access"].as_str()) else {
                return "a garbage pointer (not even a valid address), or an instruction for the kernel only (abort() in the first process of a box ends with one)".into();
            };
            let sp = r["sp"].as_u64().unwrap_or(0);
            if a < 0x10000 {
                return match access {
                    "exec" => format!("a call through a null function pointer (jumped to {})", at),
                    _ => format!("a null pointer: {} at {}", access, at),
                };
            }
            let outside = place.starts_with("unmapped") || place.contains("PROT_NONE");
            if access != "exec" && outside && a.abs_diff(sp) < 64 * 1024 {
                return format!("the stack overflowed: {} at {}, next to sp {:#x} (recursion without an end, or a very large local array)", access, at, sp);
            }
            let unmapped = r["addr_history"].as_array().and_then(|h| h.last()).and_then(|l| l.as_str()).is_some_and(|l| l.contains("unmap"));
            match access {
                "exec" => format!("jumped to {}, which is not code: {}", at, place),
                _ if outside && unmapped => format!("a pointer to memory that was already unmapped: {} at {}", access, at),
                _ if outside => format!("a bad pointer: {} at {} ({})", access, at, place),
                _ => format!("no right to {} at {}: {}", access, at, place),
            }
        }
        _ => String::new(),
    }
}

/// abort や panic のしくみそのもののフレームか (落ちたわけは、それを呼んだところ)
fn machinery(sym: &str) -> bool {
    let s = sym.split('+').next().unwrap_or(sym);
    // Rust の <std::X as Y>::f、<&mut core::X>::f も std と core のもの
    let s = s.trim_start_matches('_').trim_start_matches('<').trim_start_matches('&').trim_start_matches("mut ");
    matches!(s, "raise" | "gsignal" | "abort" | "assert_fail" | "assert_fail_base" | "assert_rtn" | "libc_message" | "fortify_fail" | "stack_chk_fail" | "chk_fail" | "rust_start_panic" | "rust_panic" | "restore_rt" | "block_app_sigs" | "restore_sigs")
        || ["pthread_kill", "malloc_printerr", "std::", "core::", "alloc::", "panic_abort::", "gnu_cxx::", "cxxabiv1::", "rustc::", "rust_"]
            .iter()
            .any(|p| s.starts_with(p))
}

/// いちばん読むべきフレーム: しくみのところをとばして、名前か行のあるもの
pub fn culprit(r: &Value) -> Option<&Value> {
    let fs = r["frames"].as_array()?;
    let named = |f: &&Value| f["sym"].is_string() || f["line"].is_string();
    fs.iter().filter(named).find(|f| !machinery(str_of(f, "sym"))).or_else(|| fs.first())
}

/// 端末に出すために: 制御文字 (名前やコマンドラインは、落ちたプログラムが決めたもの) を ? に
pub fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { '?' } else { c }).collect()
}

/// フレーム 1 つを短く: 名前 (行)、なければファイルと場所
pub fn frame(f: &Value) -> String {
    let file = str_of(f, "file");
    let head = match (f["sym"].as_str(), f["off"].as_str().or(f["at"].as_str())) {
        (Some(s), _) => s.to_string(),
        (None, Some(o)) => format!("{}+{}", file, o),
        _ => format!("{} (not in any file)", str_of(f, "pc")),
    };
    clean(&match f["line"].as_str() {
        Some(l) => format!("{} ({})", head, l),
        None if f["sym"].is_string() => format!("{} ({})", head, file),
        None => head,
    })
}

/// 1 行に: どのプログラムが、なぜ、どこで
pub fn line(r: &Value) -> String {
    let at = culprit(r).map(|f| format!(", in {}", frame(f))).unwrap_or_default();
    let times = r["times"].as_u64().map(|n| format!(" ({} times)", n)).unwrap_or_default();
    format!("{} (pid {}) {}: {}{}{}", clean(str_of(r, "name")), r["pid"], signal_name(r["signal"].as_i64().unwrap_or(0)), clean(str_of(r, "why")), at, times)
}

/// 自分で終わったもの (abort と trap) は、並びに出てくる関数から、なにが見つけたか
fn said(r: &Value) -> Option<&'static str> {
    let syms: Vec<&str> = r["frames"].as_array()?.iter().filter(|f| f["how"] != "guess").filter_map(|f| f["sym"].as_str()).collect();
    let has = |p: &str| syms.iter().any(|s| s.trim_start_matches('_').starts_with(p));
    [
        ("core::panicking::panic_bounds_check", "a Rust panic: an index out of bounds (the message is on its stderr)"),
        ("core::panicking::", "a Rust panic (the message is on its stderr)"),
        ("std::panicking::", "a Rust panic (the message is on its stderr)"),
        ("alloc::alloc::handle_alloc_error", "a Rust allocation failed: no memory left, or a size that is not real"),
        ("assert_fail", "a failed assert (the message is on its stderr)"),
        ("stack_chk_fail", "a buffer on the stack was written past its end (__stack_chk_fail)"),
        ("chk_fail", "a buffer would be written past its end (_FORTIFY_SOURCE)"),
        ("fortify_fail", "a buffer would be written past its end (_FORTIFY_SOURCE)"),
        ("malloc_printerr", "the heap is broken: a double free, or a write past the end of a block"),
        ("std::terminate", "an uncaught C++ exception (the message is on its stderr)"),
        ("ZSt9terminate", "an uncaught C++ exception (the message is on its stderr)"),
    ]
    .iter()
    .find(|(p, _)| has(p))
    .map(|(_, w)| *w)
}

/// カーネルの記録と並びから、残す形に (スタックと地図は入れない)
pub fn finish(raw: &Value, frames: Value) -> Value {
    let mut r = raw.clone();
    if let Some(o) = r.as_object_mut() {
        for k in ["stack", "stack_at", "maps", "x", "n"] {
            o.remove(k);
        }
    }
    r["frames"] = frames;
    r["why"] = json!(match r["signal"].as_i64() {
        Some(6 | 4 | 5) => said(&r).map_or_else(|| why(raw), |s| s.to_string()),
        _ => why(raw),
    });
    r["boot"] = json!(boot_id());
    r["seq"] = raw["n"].clone();
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(sig: i64, code: i64, addr: &str, access: &str, is: &str) -> Value {
        json!({ "signal": sig, "code": code, "addr": addr, "access": access, "addr_is": is, "sp": 0x7000_0000u64, "pc": 0x40_1000, "name": "p", "pid": 7, "exe": "/usr/bin/p" })
    }

    #[test]
    fn says_why() {
        let null = rec(11, 1, "0x10", "write", "unmapped: 0x3ffff0 below [0x400000-0x401000) r--p usr/bin/p");
        assert!(why(&null).starts_with("a null pointer: write at 0x10"), "{}", why(&null));
        let far = rec(11, 1, "0x123456789000", "read", "unmapped");
        assert!(!why(&far).contains("null") && why(&far).contains("0x123456789000"), "{}", why(&far));
        assert!(why(&rec(6, -6, "", "", "")).starts_with("abort()"));
        assert!(why(&json!({ "signal": 11, "code": 0 })).starts_with("sent by itself"));
        assert!(why(&json!({ "signal": 11, "code": 128, "addr": "0x0" })).starts_with("a garbage pointer"));
    }

    #[test]
    fn says_why_the_kernel_died() {
        let log = "[    1.0] net: up\n[   12.345678] panic: panicked at kernel/src/aiproc.rs:269:13:\n[   12.345680] /proc/ai/ctl: test\n[   12.345690] backtrace: 0x1\n";
        assert_eq!(super::panic_line(log), "/proc/ai/ctl: test (kernel/src/aiproc.rs:269:13)");
        assert_eq!(super::panic_line("[ 1.0] nothing\n"), "it stopped without a word (frozen, or reset)");
    }

    #[test]
    fn finds_the_culprit_and_the_same_crash() {
        let frames = json!([
            { "file": "libc.so", "sym": "abort", "at": "0x1", "off": 1 },
            { "file": "p", "sym": "inner", "at": "0x2", "off": 2, "line": "p.c:12" },
        ]);
        let mut a = rec(6, -6, "", "", "");
        a["frames"] = frames;
        let at = culprit(&a).map(frame).unwrap_or_default();
        assert!(at.contains("inner") && at.contains("p.c:12"), "{}", at);
        let raw = json!({ "signal": 6, "code": -6 });
        let panic = json!([
            { "sym": "raise+0x3f" }, { "sym": "<std::sys::stdio::unix::Stderr as std::io::Write>::write_fmt+0x31" },
            { "sym": "core::panicking::panic_bounds_check+0x3c" }, { "sym": "p::main+0x2d0" }, { "sym": "std::rt::lang_start_internal+0x3fe" },
        ]);
        let p = finish(&raw, panic);
        assert!(str_of(&p, "why").contains("index out of bounds"));
        assert_eq!(culprit(&p).map(|f| str_of(f, "sym")), Some("p::main+0x2d0"));
        let mut b = a.clone();
        b["pid"] = json!(9);
        assert!(same(&a, &b));
        b["cmd"] = json!("p --other");
        assert!(!same(&a, &b));
        // どこかわからないものは、まとめない
        a["frames"] = Value::Null;
        assert!(!same(&a, &a.clone()));
    }

    #[test]
    fn control_characters_do_not_reach_the_terminal() {
        assert_eq!(clean("a\x1b[31m\nb"), "a?[31m?b");
    }
}
