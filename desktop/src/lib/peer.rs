// つないできた相手が、砂場 (aibox) の中のプログラムか
use std::os::unix::net::UnixStream;

/// 相手が砂場の外か: no_new_privs (aibox の中のものは、みなこれで、外せない) でないこと。番号は使いまわされるので、
/// pidfd で、読みおわるまで生きていたことも見る。わからなければ、外とは見ない
#[cfg(not(test))]
pub fn outside(s: &UnixStream) -> bool {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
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
pub fn outside(_: &UnixStream) -> bool {
    true
}
