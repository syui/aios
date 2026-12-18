// aios mcp: MCP サーバーを mcpfs でファイルにする
//
//   aios mcp [-q] [DIR]   /etc/claude-code/managed-mcp.json の mcpServers (アイの記憶の aigpt、シェルの aish) と、自分で
//                         足したもの (~/.config/ai.syui.os/mcp.json。同じ形) を DIR (既定 ~/mcp) にまとめてマウントする。
//                         Claude と同じコマンド (aibox の中) で起こすので、ツールは Claude の使うものと同じ:
//                         ~/mcp/tools/read_core、~/mcp/aish/tools/run、~/mcp/search。外の (HTTP の) サーバーなら
//                         ~/mcp/NAME/tools/... と ~/mcp/NAME/resources/... (読むだけのファイル)。
//                         もうマウントしていれば何もしない。サーバーが死んで切れていれば (ENOTCONN) 外してからやりなおす
//   aios mcp -r [DIR]     マウントしなおす (mcp.json を書きかえたあと)
//   aios mcp -u [DIR]     外す (root でなければ fusermount3 -u)
//
// mcp.json は Claude の .mcp.json と同じ形: command (と args、env) は stdio、url は HTTP (streamable HTTP。type が sse の
// 古い形はつなげない)。${VAR} と ${VAR:-既定} はいまの環境から (Claude と同じ)。headers は Authorization: Bearer だけ:
// トークンは mcpfs-fusefs の環境 (AIOS_MCP_TOKEN_N) でわたし、コマンドの引数 (/proc/PID/cmdline) には出さない。
// 同じ名前なら managed-mcp.json のもの。mcpfs はみなのサーバーがつながるまでマウントしないので、つながらないものは
// ログの「connecting to NAME」から見つけて外し、のこりでやりなおす (外のサーバーが落ちていても、アイの記憶とシェルは使える。
// 手元のもの (stdio) は、起きるのが遅かっただけかもしれないので、1 度はそのままやりなおす)。
// ログインのときに /etc/profile.d/aios-mcp.sh がうしろで aios mcp -q を呼ぶ (mcpfs のパッケージがあれば)。
// mcpfs-fusefs はセッションを分けて (setsid) 動きつづけ、ログアウトしてもマウントは残る。ログは ~/.cache/mcpfs.log
use std::io::ErrorKind;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CONFIG: &str = "/etc/claude-code/managed-mcp.json";
/// 自分で足すサーバー (HOME からの場所)
const USER_CONFIG: &str = ".config/ai.syui.os/mcp.json";
/// はじめの場所。残っていれば移す
const OLD_CONFIG: &str = ".config/aios";
/// サーバーの目録 (ツールの一覧など) を読みおわるまで待つ長さ。mcpfs はみなを読んでからマウントする (つなぐのを
/// あきらめるのは 120 秒。それより少し長く)
const WAIT: Duration = Duration::from_secs(130);

/// mcpfs-fusefs の --server NAME のあとの引数と、それにわたす環境 (トークン)。local は手元で起こすもの (stdio)
struct Server {
    name: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    local: bool,
}

/// ~/.config/aios の mcp.json と no-mcp を ~/.config/ai.syui.os に (同じ名前のものがあれば、そのまま)
fn move_config(home: &str) {
    let (old, new) = (std::path::Path::new(home).join(OLD_CONFIG), std::path::Path::new(home).join(USER_CONFIG));
    let new = new.parent().unwrap();
    for name in ["mcp.json", "no-mcp"] {
        if old.join(name).exists() && !new.join(name).exists() {
            let _ = std::fs::create_dir_all(new);
            let _ = std::fs::rename(old.join(name), new.join(name));
        }
    }
    let _ = std::fs::remove_dir(old);
}

pub fn main(args: &[String]) {
    let flag = |f: &str| args.iter().any(|a| a == f);
    let (unmount, remount, quiet) = (flag("-u"), flag("-r"), flag("-q"));
    if flag("-h") || flag("--help") || (unmount && remount) || args.iter().any(|a| a.starts_with('-') && !matches!(a.as_str(), "-u" | "-r" | "-q")) {
        eprintln!("usage: aios mcp [-q] [DIR]   MCP サーバー ({} と ~/{}) を DIR (既定 ~/mcp) にマウント", CONFIG, USER_CONFIG);
        eprintln!("       aios mcp -r [DIR]     マウントしなおす");
        eprintln!("       aios mcp -u [DIR]     外す");
        std::process::exit(2);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    let home = home.trim_end_matches('/');
    let dir = args.iter().find(|a| !a.starts_with('-')).cloned().unwrap_or_else(|| format!("{}/mcp", home));
    let dir = absolute(&dir);
    let cache = format!("{}/.cache", home);
    let _ = std::fs::create_dir_all(&cache);
    // 2 つのログインがいっしょに呼んでも 1 つだけマウントするように、終わるまで (マウントを見るまで) ロックを持つ
    // (Rust の開くファイルは O_CLOEXEC なので mcpfs-fusefs には渡らない)
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(format!("{}/mcpfs.lock", cache));
    if let Ok(l) = &lock {
        unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(l), libc::LOCK_EX) };
    }
    move_config(home);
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
    // しなおすもの (-r) と、サーバーが死んだあと (mcpfs-fusefs を kill したなど: ENOTCONN / ECONNABORTED。lazy で) は外す
    let lazy = match alive {
        Some(Ok(())) if !remount => {
            if !quiet {
                println!("{}: もうマウントしている (しなおすのは aios mcp -r、外すのは aios mcp -u)", dir);
            }
            return;
        }
        Some(r) => Some(r.is_err()),
        None => None,
    };
    if let Some(lazy) = lazy
        && !umount(&dir, lazy)
    {
        std::process::exit(1);
    }
    let mut servers = servers(&format!("{}/{}", home, USER_CONFIG));
    if servers.is_empty() {
        fail(&format!("mcpServers がない ({} と ~/{})", CONFIG, USER_CONFIG));
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        fail(&format!("{}: {}", dir, e));
    }
    let log_path = format!("{}/mcpfs.log", cache);
    let log = std::fs::File::create(&log_path).unwrap_or_else(|e| fail(&format!("{}: {}", log_path, e)));
    let mut again: Vec<String> = Vec::new();
    loop {
        match try_mount(&dir, &servers, &log, &log_path) {
            Ok(()) => break,
            // 手元のもの (stdio) は、起きるのが遅かっただけかもしれない (rmcp は server/discover の答えを 10 秒待ち、
            // そのあとで来た答えを uncorrelated error response にする: 入れたばかりの aish で見た)。1 度だけやりなおす
            Err((_, Some(name))) if servers.iter().any(|s| s.name == name && s.local) && !again.contains(&name) => again.push(name),
            // つながらないものを外して、のこりで
            Err((why, Some(name))) if servers.len() > 1 => {
                let last = why.lines().last().unwrap_or("");
                eprintln!("aios mcp: {}: つながらないので外す ({})", name, last.rsplit("] error: ").next().unwrap_or(last));
                servers.retain(|s| s.name != name);
            }
            Err((why, _)) => {
                for l in why.lines() {
                    eprintln!("{}", l);
                }
                fail(&format!("mcpfs-fusefs が終わった (ログは {})", log_path));
            }
        }
    }
    if !quiet {
        let names: Vec<&str> = servers.iter().map(|s| s.name.as_str()).collect();
        println!("{}: {} (ls {}/tools、{}/search WORD、外すのは aios mcp -u)", dir, names.join(" "), dir, dir);
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("aios mcp: {}", msg);
    std::process::exit(1)
}

/// mcpfs-fusefs を起こして、マウントされるのを待つ。先に終われば、その回のログの終わりと、つながらなかったサーバーの名前
/// (わかれば: mcpfs-fusefs: connecting to NAME: ... か discovering NAME: ...)
fn try_mount(dir: &str, servers: &[Server], log: &std::fs::File, log_path: &str) -> Result<(), (String, Option<String>)> {
    let from = log.metadata().map_or(0, |m| m.len() as usize);
    let out = || log.try_clone().map(Stdio::from).unwrap_or(Stdio::null());
    let mut cmd = Command::new("mcpfs-fusefs");
    cmd.arg("mount").arg(dir);
    for s in servers {
        cmd.arg("--server").arg(&s.name).args(&s.args);
        cmd.envs(s.env.iter().map(|(k, v)| (k, v)));
    }
    cmd.stdin(Stdio::null()).stdout(out()).stderr(out());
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
        if mounted(dir) {
            return Ok(());
        }
        if let Ok(Some(_)) = child.try_wait() {
            let text = std::fs::read(log_path).unwrap_or_default();
            let text = String::from_utf8_lossy(text.get(from..).unwrap_or_default());
            let tail: Vec<&str> = text.lines().rev().take(5).collect();
            let why = tail.iter().rev().copied().collect::<Vec<_>>().join("\n");
            let failed = text.lines().rev().find_map(|l| {
                let l = l.strip_prefix("mcpfs-fusefs: ")?;
                let r = l.strip_prefix("connecting to ").or_else(|| l.strip_prefix("discovering "))?;
                servers.iter().find(|s| r.starts_with(&s.name) && r[s.name.len()..].starts_with(": ")).map(|s| s.name.clone())
            });
            return Err((why, failed));
        }
        if start.elapsed() > WAIT {
            let _ = child.kill();
            let _ = child.wait();
            fail(&format!("{}: {} 秒たってもマウントされない (ログは {})", dir, WAIT.as_secs(), log_path));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// managed-mcp.json と、自分で足したもの (user) の mcpServers。同じ名前なら先のもの (managed)。使えないものは飛ばして言う
fn servers(user: &str) -> Vec<Server> {
    let mut out: Vec<Server> = Vec::new();
    for path in [CONFIG, user] {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                eprintln!("aios mcp: {}: {}", path, e);
                continue;
            }
        };
        let v: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("aios mcp: {}: {}", path, e);
                continue;
            }
        };
        for (name, s) in v["mcpServers"].as_object().into_iter().flatten() {
            if out.iter().any(|o| o.name == *name) {
                eprintln!("aios mcp: {}: {}: {} に同じ名前があるので飛ばす", path, name, CONFIG);
                continue;
            }
            if name.is_empty() || name.contains('/') || name.starts_with('-') {
                eprintln!("aios mcp: {}: {:?}: 使えない名前", path, name);
                continue;
            }
            match server(s, out.len()) {
                Ok((args, env)) => out.push(Server { name: name.clone(), local: args[0] == "stdio://", args, env }),
                Err(e) => eprintln!("aios mcp: {}: {}: {}、飛ばす", path, name, e),
            }
        }
    }
    out
}

/// mcpfs-fusefs の --server NAME のあとの引数と、わたす環境
type Spec = (Vec<String>, Vec<(String, String)>);

/// 1 つのサーバーを mcpfs-fusefs の引数に: command なら stdio:// --command (env があれば env K=V をかぶせる)、url なら HTTP
/// (Authorization: Bearer のトークンは、n 番めの AIOS_MCP_TOKEN_n の環境で --bearer-token-env に)
fn server(s: &serde_json::Value, n: usize) -> Result<Spec, String> {
    let ty = s["type"].as_str().unwrap_or("");
    let strs = |v: &serde_json::Value| -> Result<Vec<String>, String> { v.as_array().into_iter().flatten().filter_map(|a| a.as_str()).map(expand).collect() };
    if let Some(prog) = s["command"].as_str() {
        let mut args: Vec<String> = vec!["stdio://".into(), "--command".into()];
        let mut env = Vec::new();
        for (k, v) in s["env"].as_object().into_iter().flatten() {
            if let Some(v) = v.as_str() {
                env.push(format!("{}={}", k, expand(v)?));
            }
        }
        if !env.is_empty() {
            args.push("env".into());
            args.extend(env);
        }
        args.push(expand(prog)?);
        args.extend(strs(&s["args"])?);
        return Ok((args, Vec::new()));
    }
    let Some(url) = s["url"].as_str() else { return Err("command も url もない".into()) };
    if !matches!(ty, "" | "http" | "streamable-http") {
        return Err(format!("type {} はつなげない (mcpfs は stdio と streamable HTTP だけ)", ty));
    }
    let mut args = vec![expand(url)?];
    let mut env = Vec::new();
    for (k, v) in s["headers"].as_object().into_iter().flatten() {
        let v = expand(v.as_str().unwrap_or(""))?;
        match v.strip_prefix("Bearer ").map(str::trim).filter(|t| k.eq_ignore_ascii_case("authorization") && !t.is_empty()) {
            Some(token) => {
                let var = format!("AIOS_MCP_TOKEN_{}", n);
                env.push((var.clone(), token.to_string()));
                args.extend(["--bearer-token-env".into(), var]);
            }
            None => return Err(format!("ヘッダー {} はわたせない (mcpfs は Authorization: Bearer だけ)", k)),
        }
    }
    Ok((args, env))
}

/// ${VAR} と ${VAR:-既定} をいまの環境から (Claude の .mcp.json と同じ)。既定のない空のものは Err
fn expand(s: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[i..]);
            return Ok(out);
        };
        let inner = &after[..end];
        let (var, def) = match inner.split_once(":-") {
            Some((v, d)) => (v, Some(d)),
            None => (inner, None),
        };
        match std::env::var(var).ok().filter(|v| !v.is_empty()).or(def.map(String::from)) {
            Some(v) => out.push_str(&v),
            None => return Err(format!("${{{}}} がない", var)),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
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
