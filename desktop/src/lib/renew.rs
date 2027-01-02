// パッケージが新しくなったら、動いているまま新しいプログラムになる (aiear run と aivoice run)
// 同じプロセスで exec し、入口と、つないだままの人を、開いたまま渡すので、だれも切れない。人がつないでいるあいだは終わらない (Mac の耳は
// つなぎっぱなし) ので、しないと、入れたあとも前のものがずっと動く
use serde_json::{Value, json};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

const GIVEN: &str = "AIOS_RENEW";

/// つないだままの人: そのソケットと、何をしに来たか (はじめの 1 行にあたるもの)。と、門
#[derive(Default)]
pub struct Guests(Mutex<Vec<(RawFd, Value)>>, Mutex<()>);

/// つないでいるあいだ持つ。捨ててから、ソケットを閉じること
pub struct Guest<'a>(&'a Guests, RawFd);

impl Guests {
    fn all(&self) -> MutexGuard<'_, Vec<(RawFd, Value)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn add(&self, c: &UnixStream, why: Value) -> Guest<'_> {
        self.all().push((c.as_raw_fd(), why));
        Guest(self, c.as_raw_fd())
    }

    pub fn len(&self) -> usize {
        self.all().len()
    }

    /// 持っているあいだは、だれも入れない (入口で待たせる)。入れてすぐに入れかわると、その人だけ切れてしまう
    pub fn gate(&self) -> MutexGuard<'_, ()> {
        self.1.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 次の人を入れて、数える
    pub fn next(&self, door: &UnixListener, count: &AtomicUsize) -> UnixStream {
        loop {
            let mut p = libc::pollfd { fd: door.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            unsafe { libc::poll(&mut p, 1, -1) };
            let _gate = self.gate();
            if p.revents != 0 {
                if let Ok((c, _)) = door.accept() {
                    count.fetch_add(1, Ordering::SeqCst);
                    return c;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}

impl Drop for Guest<'_> {
    fn drop(&mut self) {
        self.0.all().retain(|g| g.0 != self.1);
    }
}

/// 自分のファイルが新しくなっていれば、その新しいもの
pub fn newer() -> Option<PathBuf> {
    let new = crate::place::me().ok()?;
    (std::fs::read_link("/proc/self/exe").ok()? != new && new.is_file()).then_some(new)
}

/// new になる。戻ってきたら、なれなかったので、そのまま続ける
pub fn become_new(new: &Path, door: &UnixListener, guests: &Guests, state: Value) {
    // exec するまで持つ: とちゅうで閉じられて、その番号がほかのものになると困る
    let g = guests.all();
    let keep = |flag: i32| {
        for fd in g.iter().map(|g| g.0).chain([door.as_raw_fd()]) {
            unsafe { libc::fcntl(fd, libc::F_SETFD, flag) };
        }
    };
    let given = json!({ "pid": std::process::id(), "door": door.as_raw_fd(), "guests": *g, "state": state });
    keep(0);
    let e = std::process::Command::new(new).arg("run").env(GIVEN, given.to_string()).exec();
    keep(libc::FD_CLOEXEC);
    // exec は、する前に SIGPIPE をもとに戻している
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    eprintln!("{}: {}", new.display(), e);
}

pub struct Given {
    pub door: UnixListener,
    pub guests: Vec<(UnixStream, Value)>,
    pub state: Value,
}

/// 前の自分から受けとったもの。ほかのスレッドや子を起こす前に呼ぶ
pub fn given() -> Option<Given> {
    let s = std::env::var(GIVEN).ok()?;
    // 起こす子に渡さない
    unsafe { std::env::remove_var(GIVEN) };
    let v: Value = serde_json::from_str(&s).ok().filter(|v: &Value| v["pid"] == std::process::id())?;
    let open = |v: &Value| {
        let fd = v.as_i64()? as RawFd;
        (unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0).then_some(fd)
    };
    let door = unsafe { UnixListener::from_raw_fd(open(&v["door"])?) };
    let guests = v["guests"].as_array()?.iter().filter_map(|g| Some((unsafe { UnixStream::from_raw_fd(open(&g[0])?) }, g[1].clone()))).collect();
    // 前の自分が終わらせて、まだ見とどけていない子
    while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
    Some(Given { door, guests, state: v["state"].clone() })
}
