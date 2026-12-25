// /dev/kmsg (1:11。Linux の kernel/printk/printk.c の devkmsg_*): カーネルのログに 1 行足し、1 行ずつ読む。dmesg、systemd、
// コンテナの道具は、/proc/kmsg や syslog(2) より先にこれを見る。ログそのものは kmsg.rs。
//
// - 書く: 1 回の write (writev も) で 1 行、1024 バイトまで (こえれば EINVAL)。頭の "<N>" は優先度 (facility × 8 + level。facility が 0 なら
//   人の 1、なければ 12)。5 秒に 10 こまで (開いたものごと。こえたものは捨てて、閉じるときに数を出す)。
//   /proc/sys/kernel/printk_devkmsg の on と off で変わる
// - 読む: 1 回の read で 1 行、「優先度,番号,µs,-;文」。字でないものと \ は \xNN。入れ物が小さければ EINVAL (その行はとばす)。
//   読む前に消えた行があれば EPIPE を 1 度返して、残っているはじめから。読むのは syslog(2) の READ_ALL と同じ人だけ
// - lseek: 0 をはじめ (SEEK_SET)、消したあと (SEEK_DATA)、終わり (SEEK_END) へ
//
// ちがい: 中に改行のある 1 回の write は、行の数だけの行になる (Linux は 1 つの行で、改行は \x0a と見える)。改行で終わらない行も
// すぐ読める (Linux は次の行が来るまで見せない)。pread は ESPIPE (Linux は位置を見ずに read と同じ)
use crate::file::{self, FileOps, FileRef, Kind};
use crate::kmsg;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use core::cell::Cell;

const EPERM: i64 = 1;
const EAGAIN: i64 = 11;
const EFAULT: i64 = 14;
const ESPIPE: i64 = 29;
const EPIPE: i64 = 32;
const MAJOR: u32 = 1;
const MINOR: u32 = 11;
/// 1 行の長さ (Linux の PRINTKRB_RECORD_MAX)
const MOST: usize = 1024;
/// 書きすぎを止める (Linux の DEFAULT_RATELIMIT_INTERVAL と DEFAULT_RATELIMIT_BURST)
const EVERY: u64 = 5_000_000_000;
const BURST: u32 = 10;
/// 優先度のないもの: 人の (LOG_USER) warning (default_message_loglevel)
const USER: u32 = 1;
const WARNING: u32 = 4;

/// 起動のとき
pub fn init() {
    file::register_chrdev(MAJOR, |mi, flags| (mi == MINOR).then(|| open(flags)));
    crate::fs::add_dev("kmsg", 0o644, false, MAJOR, MINOR);
}

fn open(flags: u32) -> Result<Kind, i64> {
    if kmsg::user_mode() == kmsg::User::Off {
        return Err(-EPERM);
    }
    if flags & 3 != 1 && !kmsg::may_read() {
        return Err(-EPERM);
    }
    Ok(Kind::Ops(Rc::new(Dev { at: Cell::new(kmsg::first()), since: Cell::new(0), sent: Cell::new(0), missed: Cell::new(0) })))
}

/// 開いたもの
struct Dev {
    /// 次に読む行 (書いたバイトの数え方) とその番号
    at: Cell<(usize, u64)>,
    /// 書いた数を数えはじめた時、書いた数、捨てた数
    since: Cell<u64>,
    sent: Cell<u32>,
    missed: Cell<u32>,
}

impl Dev {
    /// もう 1 行書いてよいか (Linux の ___ratelimit)
    fn allowed(&self) -> bool {
        if kmsg::user_mode() == kmsg::User::On {
            return true;
        }
        let now = crate::timer::uptime_ns();
        if self.sent.get() == 0 || now - self.since.get() > EVERY {
            self.since.set(now);
            self.sent.set(0);
        }
        if self.sent.get() >= BURST {
            self.missed.set(self.missed.get().saturating_add(1));
            return false;
        }
        self.sent.set(self.sent.get() + 1);
        true
    }
}

/// 頭の "<N>" を外す: (優先度, のこり)
fn priority(line: &[u8]) -> (u16, &[u8]) {
    let plain = ((USER << 3 | WARNING) as u16, line);
    let Some(rest) = line.strip_prefix(b"<") else { return plain };
    let digits = rest.iter().take_while(|c| c.is_ascii_digit()).count();
    if rest.get(digits) != Some(&b'>') {
        return plain;
    }
    let n = rest[..digits].iter().fold(0u32, |n, c| n.wrapping_mul(10).wrapping_add((c - b'0') as u32));
    let facility = match n >> 3 & 0xff {
        0 => USER,
        f => f,
    };
    ((facility << 3 | n & 7) as u16, &rest[digits + 1..])
}

/// 読む人に見せる形 (Linux の info_print_ext_header と msg_print_ext_body)
fn show(prio: u16, seq: u64, line: &[u8]) -> String {
    use core::fmt::Write;
    // "[    12.345678] " の数字をつなげると µs
    let head = if line.first() == Some(&b'[') { line.iter().position(|&c| c == b']').unwrap_or(0) } else { 0 };
    let us = line[..head].iter().filter(|c| c.is_ascii_digit()).fold(0u64, |n, c| n.wrapping_mul(10).wrapping_add((c - b'0') as u64));
    let text = if head > 0 { line.get(head + 2..).unwrap_or(&[]) } else { line };
    let mut s = format!("{prio},{seq},{us},-;");
    for &c in text {
        if (b' '..127).contains(&c) && c != b'\\' {
            s.push(c as char);
        } else {
            let _ = write!(s, "\\x{c:02x}");
        }
    }
    s.push('\n');
    s
}

impl FileOps for Dev {
    fn describe(&self) -> String {
        "/dev/kmsg".into()
    }
    fn class(&self) -> usize {
        7
    }
    fn opened(&self) -> bool {
        true
    }
    fn stream(&self) -> bool {
        true
    }
    fn stat(&self) -> file::Stat {
        file::Stat::dev(crate::vfs::S_IFCHR | 0o644, (MAJOR as u64) << 8 | MINOR as u64)
    }
    /// writev は入れ物みなで 1 行 (write_iter)、readv は入れ物ごと (read)
    fn rw_iter(&self, write: bool) -> Option<bool> {
        Some(write)
    }
    fn writev(&self, _f: &FileRef, iov: &[(usize, usize)], _nowait: bool, _nosignal: bool) -> Option<Result<i64, i64>> {
        let total = iov.iter().map(|v| v.1).sum::<usize>();
        if total > MOST {
            return Some(Err(crate::why::inval()));
        }
        let mut line = alloc::vec![0; total];
        let mut to = &mut line[..];
        for &(from, n) in iov {
            let (part, rest) = to.split_at_mut(n);
            if crate::proc::current().pt().copy_in(part, from).is_none() {
                return Some(Err(-EFAULT));
            }
            to = rest;
        }
        Some(self.write(&line, false).map(|n| n as i64))
    }
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        loop {
            let (at, seq) = self.at.get();
            if let Some((start, next, prio, line)) = kmsg::record(at) {
                if start != at {
                    self.at.set(kmsg::first());
                    return Err(-EPIPE);
                }
                self.at.set((next, seq + 1));
                let s = show(prio, seq, &line);
                if s.len() > dst.len() {
                    return Err(crate::why::inval());
                }
                dst[..s.len()].copy_from_slice(s.as_bytes());
                return Ok(s.len());
            }
            if nonblock {
                return Err(-EAGAIN);
            }
            kmsg::wait()?;
        }
    }
    fn write(&self, src: &[u8], _nonblock: bool) -> Result<usize, i64> {
        if src.len() > MOST {
            return Err(crate::why::inval());
        }
        if kmsg::user_mode() != kmsg::User::Off && self.allowed() {
            let (prio, text) = priority(src);
            let text = text.split(|&c| c == 0).next().unwrap_or(&[]);
            kmsg::emit(prio, text.strip_suffix(b"\n").unwrap_or(text));
        }
        Ok(src.len())
    }
    fn llseek(&self, off: i64, whence: u32) -> Option<Result<usize, i64>> {
        let to = match whence {
            _ if off != 0 => return Some(Err(-ESPIPE)),
            0 => kmsg::first(),
            2 => kmsg::end(),
            3 => kmsg::cleared(),
            _ => return Some(Err(crate::why::inval())),
        };
        self.at.set(to);
        Some(Ok(0))
    }
    /// 読める行があれば IN と RDNORM、読む前に消えたものがあれば ERR と PRI も (Linux の devkmsg_poll)
    fn poll_mask(&self) -> Option<u32> {
        let at = self.at.get().0;
        Some(match at < kmsg::end().0 {
            false => 0,
            true if at < kmsg::first().0 => 0x41 | 0x8 | 0x2,
            true => 0x41,
        })
    }
    fn event_gen(&self) -> u64 {
        kmsg::len() as u64
    }
    fn release(&self) {
        if self.missed.get() > 0 {
            println!("{}: {} output lines suppressed due to ratelimiting", crate::proc::current().comm(), self.missed.get());
        }
    }
}
