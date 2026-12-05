// aios mcp: Claude の MCP サーバーを mcpfs でファイルにする
//
//   aios mcp [-q] [DIR]   /etc/claude-code/managed-mcp.json の mcpServers (アイの記憶の aigpt、シェルの aish) を
//                         DIR (既定 ~/mcp) にまとめてマウントする。Claude と同じコマンド (aibox の中) で起こすので、
//                         ツールは Claude の使うものと同じ: ~/mcp/tools/read_core、~/mcp/aish/tools/run、~/mcp/search。
//                         もうマウントしていれば何もしない。サーバーが死んで切れていれば (ENOTCONN) 外してからやりなおす
//   aios mcp -u [DIR]     外す (root でなければ fusermount3 -u)
//
// ログインのときに /etc/profile.d/aios-mcp.sh がうしろで aios mcp -q を呼ぶ (mcpfs のパッケージがあれば)。
// mcpfs-fusefs はセッションを分けて (setsid) 動きつづけ、ログアウトしてもマウントは残る。ログは ~/.cache/mcpfs.log
use std::io::ErrorKind;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CONFIG: &str = "/etc/claude-code/managed-mcp.json";
/// サーバーの目録 (ツールの一覧など) を読みおわるまで待つ長さ。mcpfs はみなを読んでからマウントする
const WAIT: Duration = Duration::from_secs(60);

pub fn main(args: &[String]) {
    let unmount = args.iter().any(|a| a == "-u");
    let quiet = args.iter().any(|a| a == "-q");
    if args.iter().any(|a| a == "-h" || a == "--help") || args.iter().any(|a| a.starts_with('-') && !matches!(a.as_str(), "-u" | "-q")) {
        eprintln!("usage: aios mcp [-q] [DIR]   Claude の MCP サーバー ({}) を DIR (既定 ~/mcp) にマウント", CONFIG);
        eprintln!("       aios mcp -u [DIR]     外す");
        std::process::exit(2);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    let dir = args.iter().find(|a| !a.starts_with('-')).cloned().unwrap_or_else(|| format!("{}/mcp", home.trim_end_matches('/')));
    let dir = absolute(&dir);
    let cache = format!("{}/.cache", home.trim_end_matches('/'));
    let _ = std::fs::create_dir_all(&cache);
    // 2 つのログインがいっしょに呼んでも 1 つだけマウントするように、終わるまで (マウントを見るまで) ロックを持つ
    // (Rust の開くファイルは O_CLOEXEC なので mcpfs-fusefs には渡らない)
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(format!("{}/mcpfs.lock", cache));
    if let Ok(l) = &lock {
        unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(l), libc::LOCK_EX) };
    }
    let alive = mounted(&dir).then(|| std::fs::read_dir(&dir).map(|_| ()));
    if unmount {
        match alive {
            None => fail(&format!("{}: マウントしていない", dir)),
            Some(r) => {
                if !umount(&dir, r.is_err()) {
                    std::process::exit(1);
                }
            }
        }
        return;
    }
    match alive {
        Some(Ok(())) => {
            if !quiet {
                println!("{}: もうマウントしている (外すのは aios mcp -u)", dir);
            }
            return;
        }
        // サーバーが死んだあと (mcpfs-fusefs を kill したなど): ENOTCONN / ECONNABORTED。lazy で外してやりなおす
        Some(Err(_)) => {
            if !umount(&dir, true) {
                std::process::exit(1);
            }
        }
        None => {}
    }
    let servers = servers();
    if servers.is_empty() {
        fail(&format!("{}: mcpServers がない", CONFIG));
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        fail(&format!("{}: {}", dir, e));
    }
    let log_path = format!("{}/mcpfs.log", cache);
    let log = std::fs::File::create(&log_path).unwrap_or_else(|e| fail(&format!("{}: {}", log_path, e)));
    let mut cmd = Command::new("mcpfs-fusefs");
    cmd.arg("mount").arg(&dir);
    for (name, spec) in &servers {
        cmd.arg("--server").arg(name).args(spec);
    }
    cmd.stdin(Stdio::null()).stdout(log.try_clone().map(Stdio::from).unwrap_or(Stdio::null())).stderr(Stdio::from(log));
    // ログインのセッションから離す (端末を閉じても SIGHUP で止まらない)
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == ErrorKind::NotFound => fail("mcpfs-fusefs がない (sudo ap -S mcpfs)"),
        Err(e) => fail(&format!("mcpfs-fusefs: {}", e)),
    };
    let start = Instant::now();
    loop {
        if mounted(&dir) {
            break;
        }
        if let Ok(Some(st)) = child.try_wait() {
            let tail = std::fs::read_to_string(&log_path).unwrap_or_default();
            let tail: Vec<&str> = tail.lines().rev().take(5).collect();
            for l in tail.iter().rev() {
                eprintln!("{}", l);
            }
            fail(&format!("mcpfs-fusefs が終わった ({}、ログは {})", st, log_path));
        }
        if start.elapsed() > WAIT {
            fail(&format!("{}: {} 秒たってもマウントされない (ログは {})", dir, WAIT.as_secs(), log_path));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !quiet {
        let names: Vec<&str> = servers.iter().map(|(n, _)| n.as_str()).collect();
        println!("{}: {} (ls {}/tools、{}/search WORD、外すのは aios mcp -u)", dir, names.join(" "), dir, dir);
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("aios mcp: {}", msg);
    std::process::exit(1)
}

/// managed-mcp.json の mcpServers を mcpfs-fusefs の --server NAME のあとの引数に: command なら stdio:// --command
/// (env があれば env K=V をかぶせる)、url なら HTTP (headers のものは mcpfs がわたせないので飛ばす)
fn servers() -> Vec<(String, Vec<String>)> {
    let text = std::fs::read_to_string(CONFIG).unwrap_or_else(|e| fail(&format!("{}: {}", CONFIG, e)));
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|e| fail(&format!("{}: {}", CONFIG, e)));
    let mut out = Vec::new();
    for (name, s) in v["mcpServers"].as_object().into_iter().flatten() {
        if let Some(prog) = s["command"].as_str() {
            let mut spec: Vec<String> = vec!["stdio://".into(), "--command".into()];
            let env: Vec<String> = s["env"].as_object().into_iter().flatten().filter_map(|(k, v)| v.as_str().map(|v| format!("{}={}", k, v))).collect();
            if !env.is_empty() {
                spec.push("env".into());
                spec.extend(env);
            }
            spec.push(prog.into());
            spec.extend(s["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(String::from)));
            out.push((name.clone(), spec));
        } else if let Some(url) = s["url"].as_str() {
            if s.get("headers").is_some_and(|h| h.as_object().is_some_and(|h| !h.is_empty())) {
                eprintln!("aios mcp: {}: headers のあるサーバーは飛ばす (mcpfs は bearer token だけ)", name);
                continue;
            }
            out.push((name.clone(), vec![url.into()]));
        }
    }
    out
}

/// いまのディレクトリからの絶対パス (/proc/self/mounts とくらべる形: 親は symlink を解く。DIR そのものは切れた
/// マウントかもしれないので解かない)
fn absolute(dir: &str) -> String {
    let p = std::path::Path::new(dir);
    let p = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
    let (parent, name) = (p.parent(), p.file_name());
    match (parent.and_then(|d| std::fs::canonicalize(d).ok()), name) {
        (Some(d), Some(n)) => d.join(n).to_string_lossy().into_owned(),
        _ => p.to_string_lossy().trim_end_matches('/').to_string(),
    }
}

/// /proc/self/mounts に DIR の FUSE のマウントがあるか (場所は \040 などの 8 進で書かれる)
fn mounted(dir: &str) -> bool {
    let s = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    s.lines().any(|l| {
        let f: Vec<&str> = l.split(' ').collect();
        f.len() > 2 && f[2].starts_with("fuse") && unescape(f[1]) == dir
    })
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            out.push((b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 外す。root なら umount2、ほかは fusermount3 -u (自分のマウントだけ外せる)。lazy は切れたものに (MNT_DETACH / -z)
fn umount(dir: &str, lazy: bool) -> bool {
    if unsafe { libc::geteuid() } == 0 {
        let c = std::ffi::CString::new(dir).unwrap_or_default();
        if unsafe { libc::umount2(c.as_ptr(), if lazy { libc::MNT_DETACH } else { 0 }) } == 0 {
            return true;
        }
        eprintln!("aios mcp: {}: {}", dir, std::io::Error::last_os_error());
        return false;
    }
    match Command::new("fusermount3").arg(if lazy { "-uz" } else { "-u" }).arg("--").arg(dir).status() {
        Ok(s) => s.success(),
        Err(e) => {
            eprintln!("aios mcp: fusermount3: {} (sudo ap -S fuse3)", e);
            false
        }
    }
}
