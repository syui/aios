//! aiterm の窓: 入口 ($XDG_RUNTIME_DIR/aiterm.NAME。desktop/src/lib/door.rs) と話す、窓を開く

use crate::quote;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::net::Shutdown;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

pub fn dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        Some(d) => d.into(),
        // ssh から来たときは、変数がない
        None => format!("/run/user/{}", std::fs::metadata("/proc/self").map_or(0, |m| m.uid())).into(),
    }
}

/// 窓に 1 つ頼んで、答えの字 (PermissionDenied: 砂場の中からは、使わせてもらえない)
pub fn ask(name: &str, head: &str, body: &[u8]) -> Result<String> {
    let mut c = UnixStream::connect(dir().join(format!("aiterm.{}", name)))?;
    c.set_read_timeout(Some(Duration::from_secs(5)))?;
    c.write_all(&[head.as_bytes(), b"\n", body].concat())?;
    c.shutdown(Shutdown::Write)?;
    let mut t = String::new();
    c.read_to_string(&mut t)?;
    if t.starts_with("refused") { Err(ErrorKind::PermissionDenied.into()) } else { Ok(t) }
}

/// まだ開いていない窓の名前: base、base-2、...
pub fn free(base: &str) -> String {
    let name = |n: usize| if n == 1 { base.to_string() } else { format!("{}-{}", base, n) };
    (1..).map(name).find(|n| ask(n, "see 0", b"").is_err()).unwrap()
}

/// aibox の部屋の名前として書けるか (- ではじまると、aibox の指定になる)
pub fn is_room(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// 新しい窓を、aiwm の画面に (呼んだものが終わっても残る)。room が "" なら外、run は中で動かす sh の行 ("" ならシェル)、
/// at は、はじめのディレクトリ ("" ならホーム)、place は画面のどこに浮かせるか ("" なら aiwm が並べる)。開いたかは、呼んだほうが見る
pub fn open(name: &str, size: &str, place: &str, room: &str, at: &str, run: &str) -> Result<()> {
    let path = std::env::var("PATH").unwrap_or_default();
    if !path.split(':').any(|d| std::path::Path::new(d).join("aiterm").is_file()) {
        return Err(Error::other("no aiterm here (a sandbox, or a machine without a screen)"));
    }
    let cd = if at.is_empty() { String::new() } else { format!("cd {}; ", quote(at)) };
    let mut c = Command::new("sh");
    c.args(["-c", "exec aiterm \"$@\" < /dev/null > /dev/null 2>&1 &", "sh", "--name", name, "--size", size]);
    if !place.is_empty() {
        c.args(["--at", place]);
    }
    let line = match (room, run) {
        ("", "") => format!("{}exec \"${{SHELL:-/bin/aish}}\"", cd),
        ("", run) => format!("exec sh -lc {}", quote(&format!("{}exec {}", cd, run))),
        // 題に、部屋の名前を (部屋が選んであるときの aibox term と同じ)
        (room, "") if cd.is_empty() => format!("printf '\\033]0;{room}\\007'; exec aibox shell {room}"),
        (room, "") => format!("printf '\\033]0;{room}\\007'; exec aibox shell {room} -- sh -c {}", quote(&format!("{}exec \"$SHELL\"", cd))),
        (room, run) => format!("printf '\\033]0;{room}\\007'; exec aibox shell {room} -- sh -lc {}", quote(&format!("{}exec {}", cd, run))),
    };
    c.args(["-e", &line]).env("XDG_RUNTIME_DIR", dir()).stdin(Stdio::null()).stdout(Stdio::null());
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        c.env("WAYLAND_DISPLAY", "wayland-0");
    }
    // 端末のシェルに、aish --mcp のしるしを渡さない
    c.env_remove("AISH_MCP");
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    c.status().map(drop)
}

/// どの部屋で使うか ("" は外): 引数で言われたもの、ツール room で言われたもの (ev の room)、aibox use で選んであるもの、の順に
pub fn room(arg: &str, place: &str) -> std::result::Result<String, String> {
    match if arg.is_empty() { place } else { arg } {
        "outside" => return Ok(String::new()),
        "" => {}
        n if is_room(n) => return Ok(n.into()),
        _ => return Err("room: the name of an aibox room (aibox ls), or outside".into()),
    }
    match std::fs::read_to_string(dir().join("aibox.use")) {
        Ok(n) if !n.trim().is_empty() => Ok(n.trim().into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        // 外だと思って、外のファイルを変えないように
        _ => Err("cannot read which room is chosen (aibox use): give room (its name, or outside)".into()),
    }
}
