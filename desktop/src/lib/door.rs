// aiterm の入口: 同じユーザーのプログラム (aish-term) が、窓を選んで字を送り、見えている画面を字で読む
//   $XDG_RUNTIME_DIR/aiterm.NAME (0600)。つないで、頼みを書いて、書くほうを閉じると、答えが来て終わる
//     see [N]\n           いまの画面 (と、その前の N 行)
//     last\n             画面のかわりに、さいごのコマンドの出力 (動いているなら、いままでの)
//     send\n バイト...    シェルに送る。答えは see と同じ (送ったものが効くまえの画面)
//   NAME は --name か、あいている番号
//   砂場 (aibox) の中のプログラムは断る: 外の端末に打てたら、砂場の外でコマンドが動いてしまう。部屋の中からは /run/user が
//   見えないが、ただの aibox -- CMD からは見える
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

/// 1 回の頼みの大きさと、つないでいる人の数の上限
const MAX: usize = 1 << 20;
const GUESTS: usize = 16;

/// 頼み: 送るバイト (なければ見るだけ) と、さかのぼる行の数。last は、画面のかわりにさいごのコマンドの出力
#[derive(Debug, Default, PartialEq)]
pub struct Ask {
    pub send: Vec<u8>,
    pub back: usize,
    pub last: bool,
}

struct Guest {
    to: UnixStream,
    /// 砂場の外の人か。中の人には、頼みを聞かずに断る
    outside: bool,
    ask: Vec<u8>,
    /// 答えと、書いた長さ (None は、頼みを読んでいる途中)
    answer: Option<(Vec<u8>, usize)>,
}

pub struct Door {
    path: PathBuf,
    listen: UnixListener,
    guests: Vec<Guest>,
}

impl Drop for Door {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 相手が砂場の外か: no_new_privs (aibox の中のものは、みなこれで、外せない) でないこと。番号は使いまわされるので、
/// pidfd で、読みおわるまで生きていたことも見る。わからなければ、外とは見ない
#[cfg(not(test))]
fn outside(s: &UnixStream) -> bool {
    const SO_PEERPIDFD: libc::c_int = 77;
    let (mut fd, mut len) = (-1 as libc::c_int, 4 as libc::socklen_t);
    if unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, SO_PEERPIDFD, &mut fd as *mut _ as *mut _, &mut len) } != 0 || fd < 0 {
        return false;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let field = |file: String, key: &str| std::fs::read_to_string(file).ok()?.lines().find_map(|l| l.strip_prefix(key).map(|v| v.trim().to_string()));
    let Some(pid) = field(format!("/proc/self/fdinfo/{}", fd.as_raw_fd()), "Pid:") else { return false };
    let free = field(format!("/proc/{}/status", pid), "NoNewPrivs:").is_some_and(|v| v == "0");
    let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    free && unsafe { libc::poll(&mut p, 1, 0) } == 0
}

#[cfg(test)]
fn outside(_: &UnixStream) -> bool {
    let _ = <OwnedFd as FromRawFd>::from_raw_fd;
    true
}

pub fn is_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// dir の aiterm.NAME で待つ。前の aiterm が残したもの (だれも答えない) は置きかえる
fn listen(dir: &Path, name: &str) -> std::io::Result<Door> {
    let path = dir.join(format!("aiterm.{}", name));
    if UnixStream::connect(&path).is_ok() {
        return Err(ErrorKind::AddrInUse.into());
    }
    let _ = std::fs::remove_file(&path);
    let listen = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    listen.set_nonblocking(true)?;
    Ok(Door { path, listen, guests: vec![] })
}

impl Door {
    pub fn open(dir: &Path, name: Option<&str>) -> std::io::Result<Door> {
        if let Some(n) = name {
            return listen(dir, n);
        }
        (1..).find_map(|n| match listen(dir, &format!("{}", n)) {
            Err(e) if e.kind() == ErrorKind::AddrInUse => None,
            r => Some(r),
        }).unwrap()
    }

    /// poll するもの: はじめが入口、あとは来ている人の順
    pub fn poll(&self, to: &mut Vec<libc::pollfd>) {
        to.push(libc::pollfd { fd: self.listen.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        to.extend(self.guests.iter().map(|g| libc::pollfd { fd: g.to.as_raw_fd(), events: if g.answer.is_some() { libc::POLLOUT } else { libc::POLLIN }, revents: 0 }));
    }

    /// 来たものを読み、頼みがそろった人には say の答えを書く
    pub fn serve(&mut self, polled: &[libc::pollfd], mut say: impl FnMut(Ask) -> String) {
        let mut i = 0;
        self.guests.retain_mut(|g| {
            i += 1;
            polled.get(i).is_none_or(|p| p.revents == 0) || g.go(&mut say)
        });
        if polled.first().is_some_and(|p| p.revents != 0) {
            while let Ok((to, _)) = self.listen.accept() {
                if to.set_nonblocking(true).is_ok() {
                    if self.guests.len() >= GUESTS {
                        self.guests.remove(0);
                    }
                    let outside = outside(&to);
                    self.guests.push(Guest { to, outside, ask: vec![], answer: None });
                }
            }
        }
    }
}

impl Guest {
    /// 進めるだけ進む。false で、もう終わり
    fn go(&mut self, say: &mut impl FnMut(Ask) -> String) -> bool {
        let mut buf = [0u8; 16384];
        while self.answer.is_none() {
            match self.to.read(&mut buf) {
                Ok(0) => {
                    let Some(ask) = ask(&self.ask) else { return false };
                    let answer = if self.outside { say(ask) } else { "refused: a program in a sandbox (aibox)\n".into() };
                    self.answer = Some((answer.into_bytes(), 0));
                }
                Ok(n) if self.ask.len() + n <= MAX => self.ask.extend_from_slice(&buf[..n]),
                Ok(_) => return false,
                Err(e) => return e.kind() == ErrorKind::WouldBlock,
            }
        }
        let Some((data, done)) = &mut self.answer else { return false };
        while *done < data.len() {
            match self.to.write(&data[*done..]) {
                Ok(n) if n > 0 => *done += n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                _ => return false,
            }
        }
        let _ = self.to.shutdown(Shutdown::Both);
        false
    }
}

fn ask(b: &[u8]) -> Option<Ask> {
    let end = b.iter().position(|&c| c == b'\n')?;
    let (head, body) = (std::str::from_utf8(&b[..end]).ok()?, &b[end + 1..]);
    match head.split_once(' ').unwrap_or((head, "0")) {
        ("see", n) if body.is_empty() => Some(Ask { back: n.parse().ok()?, ..Ask::default() }),
        ("last", "0") if body.is_empty() => Some(Ask { last: true, ..Ask::default() }),
        ("send", "0") => Some(Ask { send: body.to_vec(), ..Ask::default() }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks() {
        assert_eq!(ask(b"see\n"), Some(Ask::default()));
        assert_eq!(ask(b"see 20\n"), Some(Ask { back: 20, ..Ask::default() }));
        assert_eq!(ask(b"last\n"), Some(Ask { last: true, ..Ask::default() }));
        assert_eq!(ask(b"send\nls\n\x1b"), Some(Ask { send: b"ls\n\x1b".to_vec(), ..Ask::default() }));
        for bad in [&b""[..], b"see", b"see x\n", b"see\nls", b"rm\n", b"\xff\n"] {
            assert_eq!(ask(bad), None, "{:?}", bad);
        }
    }

    #[test]
    fn names() {
        assert!(is_name("ai") && is_name("a-1_B"));
        assert!(!is_name("") && !is_name("../x") && !is_name("a.b") && !is_name("a b"));
    }

    #[test]
    fn talking() {
        let dir = std::env::temp_dir().join(format!("door-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 前の aiterm が残したもの
        drop(UnixListener::bind(dir.join("aiterm.1")).unwrap());
        let mut a = Door::open(&dir, None).unwrap();
        let b = Door::open(&dir, None).unwrap();
        assert!(a.path.ends_with("aiterm.1") && b.path.ends_with("aiterm.2"));
        assert_eq!(std::fs::metadata(&a.path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(Door::open(&dir, Some("1")).err().unwrap().kind(), ErrorKind::AddrInUse);
        let path = a.path.clone();
        let big = "x".repeat(700_000);
        let want = big.len();
        let t = std::thread::spawn(move || {
            // 何も頼まずにいる人がいても、ほかの人は待たされない
            let _idle = UnixStream::connect(&path).unwrap();
            let mut s = UnixStream::connect(&path).unwrap();
            s.write_all(b"send\nabc").unwrap();
            s.shutdown(Shutdown::Write).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            let mut r = String::new();
            s.read_to_string(&mut r).unwrap();
            r.len()
        });
        let mut got = vec![];
        while !t.is_finished() {
            let mut p = vec![];
            a.poll(&mut p);
            unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, 20) };
            a.serve(&p, |ask| {
                got.push(ask);
                big.clone()
            });
        }
        assert_eq!(t.join().unwrap(), want);
        assert_eq!(got, [Ask { send: b"abc".to_vec(), ..Ask::default() }]);
        let left = a.path.clone();
        drop(a);
        assert!(!left.exists());
        drop(b);
        std::fs::remove_dir(&dir).unwrap();
    }
}
