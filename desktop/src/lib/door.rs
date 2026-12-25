// 入口: 同じユーザーのプログラムが、頼みを書いて答えを受けとるソケット (0600)。aiterm (ask.rs) と aiwm (hand.rs) が使う
//   つないで、頼みを書いて、書くほうを閉じると、答えが来て終わる。頼みの中身は、使うほうが決める
//   砂場 (aibox) の中のプログラムは断る: 外の端末に打てたり、外の窓を動かせたりしたら、砂場の外でコマンドが動いてしまう。
//   部屋の中からは /run/user が見えないが、ただの aibox -- CMD からは見える
use super::peer::outside;
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

/// 1 回の頼みの大きさと、つないでいる人の数の上限
const MAX: usize = 1 << 20;
const GUESTS: usize = 16;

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

impl Door {
    /// path で待つ。前のものが残したもの (だれも答えない) は置きかえる。だれかが待っていれば AddrInUse
    pub fn open(path: PathBuf) -> std::io::Result<Door> {
        if UnixStream::connect(&path).is_ok() {
            return Err(ErrorKind::AddrInUse.into());
        }
        let _ = std::fs::remove_file(&path);
        let listen = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        listen.set_nonblocking(true)?;
        Ok(Door { path, listen, guests: vec![] })
    }

    /// poll するもの: はじめが入口、あとは来ている人の順
    pub fn poll(&self, to: &mut Vec<libc::pollfd>) {
        to.push(libc::pollfd { fd: self.listen.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        to.extend(self.guests.iter().map(|g| libc::pollfd { fd: g.to.as_raw_fd(), events: if g.answer.is_some() { libc::POLLOUT } else { libc::POLLIN }, revents: 0 }));
    }

    /// 来たものを読み、頼みがそろった人には say の答えを書く (None なら、頼みになっていないので、答えずに閉じる)
    pub fn serve(&mut self, polled: &[libc::pollfd], mut say: impl FnMut(&[u8]) -> Option<String>) {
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
    fn go(&mut self, say: &mut impl FnMut(&[u8]) -> Option<String>) -> bool {
        let mut buf = [0u8; 16384];
        while self.answer.is_none() {
            match self.to.read(&mut buf) {
                // つないだだけ (Door::open が、だれかいるか見るのも)
                Ok(0) if self.ask.is_empty() => return false,
                Ok(0) => {
                    let answer = if self.outside { say(&self.ask) } else { Some("refused: a program in a sandbox (aibox)\n".into()) };
                    let Some(answer) = answer else { return false };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn talking() {
        let dir = std::env::temp_dir().join(format!("door-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 前のものが残したもの
        let path = dir.join("door");
        drop(UnixListener::bind(&path).unwrap());
        let mut a = Door::open(path.clone()).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(Door::open(path.clone()).err().unwrap().kind(), ErrorKind::AddrInUse);
        let big = "x".repeat(700_000);
        let want = big.len();
        let to = path.clone();
        let t = std::thread::spawn(move || {
            // 何も頼まずにいる人がいても、ほかの人は待たされない
            let _idle = UnixStream::connect(&to).unwrap();
            let ask = |b: &[u8]| {
                let mut s = UnixStream::connect(&to).unwrap();
                s.write_all(b).unwrap();
                s.shutdown(Shutdown::Write).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(50));
                let mut r = String::new();
                s.read_to_string(&mut r).unwrap();
                r.len()
            };
            (ask(b"send\nabc"), ask(b"what"))
        });
        let mut got = vec![];
        while !t.is_finished() {
            let mut p = vec![];
            a.poll(&mut p);
            unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, 20) };
            a.serve(&p, |ask| {
                got.push(ask.to_vec());
                ask.starts_with(b"send").then(|| big.clone())
            });
        }
        assert_eq!(t.join().unwrap(), (want, 0));
        assert_eq!(got, [b"send\nabc".to_vec(), b"what".to_vec()]);
        drop(a);
        assert!(!path.exists());
        std::fs::remove_dir(&dir).unwrap();
    }
}
