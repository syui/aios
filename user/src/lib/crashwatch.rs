// aiosd が、落ちたプログラムを残す (crash.rs): /proc/ai/crash/last がふえるのを poll で待ち、まだのものを並びにして /var/log/crash/N.json に。並びにするのは、落ちたプロセスの人の権利の子 (aios crash --frames)
use crate::crash::{self, str_of};
use crate::state::pkglog;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 並びにする子にゆるす時間 (秒)、メモリ、答えの大きさ
const SECS: u64 = 20;
const MEM: u64 = 4 << 30;
const OUT: u64 = 256 * 1024;
const WHEEL: u32 = 10;

/// カーネルの記録を残す数
const KERNELS: usize = 8;

pub fn start() {
    std::thread::spawn(|| {
        if let Err(e) = keep_kernel() {
            eprintln!("aiosd: {}: {}", crash::DIR, e);
        }
        let mut done = crash::kept();
        let Ok(last) = fs::File::open(format!("{}/last", crash::RAW)) else { return };
        loop {
            // 読むと知らせの印が消えるので、読んでから見る (見ているあいだにふえれば、次の poll がすぐ返る)
            let _ = std::os::unix::fs::FileExt::read_at(&last, &mut [0u8; 32], 0);
            scan(&mut done);
            let mut p = libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(&last), events: libc::POLLPRI, revents: 0 };
            if unsafe { libc::poll(&mut p, 1, -1) } < 0 {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    });
}

/// done 番までは残した
fn scan(done: &mut u64) {
    for n in crash::numbers(crash::RAW, "") {
        if n <= *done {
            continue;
        }
        *done = n;
        if let Ok(text) = fs::read(format!("{}/{}", crash::RAW, n))
            && let Ok(raw) = serde_json::from_slice::<Value>(&text)
            && let Err(e) = keep(&raw, text)
        {
            eprintln!("aiosd: {}: {}", crash::DIR, e);
        }
    }
}

/// root と wheel だけが読めるファイルを、書きおえてから path に
fn put(path: &str, data: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(crash::DIR)?;
    let tmp = format!("{}/.new", crash::DIR);
    let _ = fs::remove_file(&tmp);
    let mut f = std::os::unix::fs::OpenOptionsExt::mode(fs::OpenOptions::new().write(true).create_new(true), 0o640).open(&tmp)?;
    std::os::unix::fs::fchown(&f, Some(0), Some(WHEEL))?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(&tmp, path)
}

/// 前の起動でカーネルが落ちていれば、その記録を残す (カーネルが覚えているのは、この起動のあいだだけ)
fn keep_kernel() -> std::io::Result<()> {
    let Ok(text) = fs::read(format!("{}/kernel", crash::RAW)) else { return Ok(()) };
    let first = text.split(|&b| b == b'\n').next().unwrap_or(&[]);
    let Some(t) = std::str::from_utf8(first).ok().and_then(|l| l.strip_prefix("time ")?.parse::<u64>().ok()) else { return Ok(()) };
    let have = crash::kernels();
    if have.contains(&t) {
        return Ok(());
    }
    put(&format!("{}/kernel-{}.log", crash::DIR, t), &text[first.len() + 1..])?;
    for old in have.iter().take((have.len() + 1).saturating_sub(KERNELS)) {
        let _ = fs::remove_file(format!("{}/kernel-{}.log", crash::DIR, old));
    }
    if let Some((_, path, why)) = crash::kernel() {
        println!("aiosd: the kernel died: {}: {}", why, path);
    }
    Ok(())
}

/// 1 つ残す
fn keep(raw: &Value, text: Vec<u8>) -> std::io::Result<()> {
    let id = |k: &str| raw[k].as_u64().and_then(|v| u32::try_from(v).ok());
    let frames = match (id("uid"), id("gid")) {
        // 並びにする子が落ちたのなら、それは並びにしない (また落ちて、終わらなくなる)
        _ if str_of(raw, "cmd").ends_with(" crash --frames") => Value::Null,
        (Some(u), Some(g)) => frames(text, u, g).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let mut r = crash::finish(raw, frames);
    if let Some((name, log)) = service(&r) {
        r["service"] = json!(name);
        r["log"] = json!(log);
    }
    let ch = changed(&r);
    if !ch.is_empty() {
        r["changed"] = json!(ch);
    }
    // 同じところで同じに落ちたもの (起きてはまた落ちるサービスなど) は、番号はそのままで新しいものに書きかえ、数だけ残す
    let have = crash::saved();
    let old = have.iter().rfind(|o| crash::same(o, &r));
    let n = old.and_then(|o| o["n"].as_u64()).unwrap_or(crash::numbers(crash::DIR, ".json").last().map_or(1, |n| n + 1));
    r["n"] = json!(n);
    if let Some(o) = old {
        r["times"] = json!(o["times"].as_u64().unwrap_or(1) + 1);
        r["first"] = if o["first"].is_u64() { o["first"].clone() } else { o["t"].clone() };
    }
    put(&format!("{}/{}.json", crash::DIR, n), r.to_string().as_bytes())?;
    if old.is_none() {
        for old in have.iter().take((have.len() + 1).saturating_sub(crash::KEEP)) {
            let _ = fs::remove_file(format!("{}/{}.json", crash::DIR, old["n"]));
        }
        println!("aiosd: crash {}: {}", n, crash::line(&r));
    }
    Ok(())
}

/// 呼び出しの並びを、uid と gid の権利の子に作らせる
fn frames(text: Vec<u8>, uid: u32, gid: u32) -> Option<Value> {
    let mut c = Command::new("/usr/bin/aios");
    c.args(["crash", "--frames"]).env_clear().env("PATH", "/usr/bin:/bin").current_dir("/").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    unsafe {
        c.pre_exec(move || {
            let lim = |what, n: u64| libc::setrlimit(what, &libc::rlimit { rlim_cur: n as _, rlim_max: n as _ });
            lim(libc::RLIMIT_CPU, SECS);
            lim(libc::RLIMIT_AS, MEM);
            lim(libc::RLIMIT_FSIZE, 0);
            libc::nice(10);
            // 補助のグループ、グループ、ユーザーの順に手放す
            if libc::setgroups(0, std::ptr::null()) != 0 || libc::setresgid(gid, gid, gid) != 0 || libc::setresuid(uid, uid, uid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
            Ok(())
        });
    }
    let mut child = c.spawn().ok()?;
    let mut si = child.stdin.take()?;
    std::thread::spawn(move || {
        let _ = si.write_all(&text);
    });
    let so = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = so.take(OUT).read_to_end(&mut v);
        v
    });
    let until = Instant::now() + Duration::from_secs(SECS);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let v: Value = serde_json::from_slice(&reader.join().ok()?).ok()?;
    v.is_array().then_some(v)
}

/// サービスのもの (init の子で、ExecStart のプログラムと同じ) なら、その名前と、記録の終わりの 5 行 (panic の文など)
fn service(r: &Value) -> Option<(String, Vec<String>)> {
    if r["ppid"].as_u64() != Some(1) {
        return None;
    }
    let exe = str_of(r, "exe");
    let words: Vec<&str> = str_of(r, "cmd").split(' ').collect();
    let real = |p: &str| fs::canonicalize(p).map_or(p.to_string(), |p| p.display().to_string());
    // 同じプログラムのサービスが 2 つあれば、引数も同じもの
    let units: Vec<String> = crate::unit::load_all().into_iter().filter(|(_, u)| u.exec_start.first().is_some_and(|p| real(p) == exe)).map(|(n, u)| (n, u.exec_start == words)).fold(Vec::new(), |mut v, (n, same)| {
        if same {
            v.insert(0, n);
        } else {
            v.push(n);
        }
        v
    });
    let unit = units.first()?;
    // (大きな記録は、終わりだけ。なければ空)
    let tail = || -> std::io::Result<Vec<u8>> {
        let mut f = fs::File::open(format!("/var/log/{}.log", unit))?;
        let len = f.metadata()?.len();
        std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(len.saturating_sub(4096)))?;
        let mut b = Vec::new();
        f.take(4096).read_to_end(&mut b)?;
        Ok(b)
    };
    let t = String::from_utf8_lossy(&tail().unwrap_or_default()).into_owned();
    let lines: Vec<String> = t.lines().filter(|l| !l.trim().is_empty()).map(|l| l.chars().take(300).collect()).collect();
    Some((unit.trim_end_matches(".service").to_string(), lines[lines.len().saturating_sub(5)..].to_vec()))
}

/// 並びに出てくるファイルのパッケージのうち、この 1 週間に ap が変えたもの (わけかもしれない)
fn changed(r: &Value) -> Vec<String> {
    let runs = pkglog::read();
    let since = crash::now().saturating_sub(7 * 86400);
    let recent: Vec<_> = runs.iter().filter(|r| r.t >= since).collect();
    if recent.is_empty() {
        return Vec::new();
    }
    let mut files: Vec<&str> = r["frames"].as_array().into_iter().flatten().filter_map(|f| f["file"].as_str()).collect();
    files.push(str_of(r, "exe").rsplit('/').next().unwrap_or(""));
    files.sort();
    files.dedup();
    let mut out = Vec::new();
    for run in recent.iter().rev() {
        for c in run.net().iter().filter(|c| c.to.is_some() && c.from != c.to) {
            let list = fs::read_to_string(format!("/var/lib/aipkg/local/{}-{}/files", c.pkg, c.to.as_deref().unwrap_or(""))).unwrap_or_default();
            if list.lines().any(|l| files.contains(&l.rsplit('/').next().unwrap_or(l)) && !l.ends_with('/')) && !out.iter().any(|(p, _): &(String, String)| *p == c.pkg) {
                let what = format!("{} {} -> {} at {} (ap log {}; back: sudo ap undo {} {})", c.pkg, c.from.as_deref().unwrap_or("new"), c.to.as_deref().unwrap_or(""), pkglog::time(run.t), run.n, run.n, c.pkg);
                out.push((c.pkg.clone(), what));
            }
        }
    }
    out.into_iter().map(|o| o.1).collect()
}
