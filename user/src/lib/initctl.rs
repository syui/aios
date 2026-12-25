#![allow(dead_code)]
// init (pid 1) に頼む口: systemctl と、状態の木 (state.rs の service)
use crate::unit;
use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

/// init に 1 つ頼んで、(終了コード, 本文) を受け取る
pub fn ask(cmd: &str, arg: &str) -> Result<(i32, String), String> {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    let mut text = String::new();
    let r = UnixStream::connect(unit::CTL).and_then(|mut c| {
        writeln!(c, "{} {}", cmd, arg)?;
        c.read_to_string(&mut text)
    });
    match r {
        Ok(_) => {}
        // 起きているのは前の init かもしれない (このパッケージを入れてから、まだ起動しなおしていない)
        Err(e) if matches!(e.kind(), NotFound | ConnectionRefused) && old_init() => text = ask_old(cmd, arg)?,
        // init がいない (chroot の中で aipkg が daemon-reload を頼んだときなど)
        Err(e) => return Err(format!("init is not reachable ({}): {}", unit::CTL, e)),
    }
    let (code, body) = text.split_once('\n').unwrap_or((&text, ""));
    Ok((code.trim().parse().unwrap_or(1), body.to_string()))
}

/// 前の init の口 (FIFO)
const OLD: &str = "/run/aiinit.ctl";

fn old_init() -> bool {
    use std::os::unix::fs::FileTypeExt;
    fs::symlink_metadata(OLD).is_ok_and(|m| m.file_type().is_fifo())
}

/// 前の init に頼む: 返事の FIFO を作って渡す (前の init の動いている機械がなくなったら消す)
fn ask_old(cmd: &str, arg: &str) -> Result<String, String> {
    let reply = format!("/tmp/.systemctl.{}", std::process::id());
    let c = CString::new(reply.as_str()).unwrap();
    unsafe {
        libc::unlink(c.as_ptr());
        if libc::mknod(c.as_ptr(), libc::S_IFIFO | 0o600, 0) != 0 {
            return Err(format!("cannot create {}", reply));
        }
    }
    // O_NONBLOCK: init (いつも読むために開いている) がいなければ、待たずに ENXIO で終わる (chroot の中で
    // aipkg が daemon-reload を頼んだときなど)。頼みは 1 行で短いので、そのまま書ける
    let sent = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(OLD).and_then(|mut f| writeln!(f, "{} {} {}", cmd, arg, reply))
    };
    if let Err(e) = sent {
        let _ = fs::remove_file(&reply);
        return Err(format!("init is not reachable ({}): {}", OLD, e));
    }
    let mut text = String::new();
    let _ = fs::File::open(&reply).and_then(|mut f| f.read_to_string(&mut text));
    let _ = fs::remove_file(&reply);
    Ok(text)
}

/// ユニットの様子: (名前、active など、running など)。init の list-units の表から
pub fn list() -> Result<Vec<(String, String, String)>, String> {
    let (code, text) = ask("list-units", "-")?;
    if code != 0 {
        return Err(text.trim().to_string());
    }
    Ok(text.lines().skip(1).map(|l| l.split_whitespace().collect::<Vec<_>>()).filter(|w| w.len() >= 3).map(|w| (w[0].into(), w[1].into(), w[2].into())).collect())
}
