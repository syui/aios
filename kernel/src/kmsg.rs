// カーネルのメッセージを覚えておく (Linux の dmesg と同じ)。println! はシリアルの画面にしか出ないので、
// ssh や aiwm の端末、Claude からも読めるように、出したものをここにもためる。/proc/kmsg で読む。
// 行の頭に起動してからの時間 ([    12.345678]) をつける (シリアルの画面にはつけない)
use crate::spinlock::SpinLock;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// ためる大きさ (古いものから消える)
const SIZE: usize = 256 * 1024;

struct Ring {
    buf: [u8; SIZE],
    /// いままでに書いたバイトの数 (buf の位置は head % SIZE)
    head: usize,
    /// 行の途中か (次に書くのが行の頭でない。はじめは頭: みな 0 なので、256 KiB が .data でなく .bss に入る)
    mid: bool,
    /// 終わった行の数 (行の番号はこれで決まる: /dev/kmsg)
    lines: u64,
    /// 優先度が KERN_INFO (6) でない行 (行のはじめ, 優先度)。新しい MARKS こだけおぼえる (人の書いたもの: emit)
    marks: [(usize, u16); MARKS],
    marked: usize,
}

const MARKS: usize = 256;
const INFO: u16 = 6;

/// 書く (println! の uart::Uart、strace) のも読む (/proc/kmsg) のもこのロックを取って
static RING: SpinLock<Ring> = SpinLock::new(Ring { buf: [0; SIZE], head: 0, mid: false, lines: 0, marks: [(0, 0); MARKS], marked: 0 });

fn put(r: &mut Ring, b: u8) {
    r.buf[r.head % SIZE] = b;
    r.head += 1;
    if b == b'\n' {
        r.lines += 1;
        r.mid = false;
    }
}

/// 行の頭: 起動してからの時間
fn stamp(r: &mut Ring) {
    r.mid = true;
    let mut t = [0u8; 32];
    let n = fmt_time(&mut t, crate::timer::uptime_ns());
    for &c in &t[..n] {
        put(r, c);
    }
}

/// 出したものを足す (uart::Uart と strace から)
pub fn push(s: &str) {
    let mut g = RING.lock();
    let r = &mut *g;
    for b in s.bytes() {
        if !r.mid {
            stamp(r);
        }
        put(r, b);
    }
}

/// 人の書いた行を足す (/dev/kmsg: devkmsg.rs)。端末には出さない
pub fn emit(prio: u16, text: &[u8]) {
    let mut g = RING.lock();
    let r = &mut *g;
    if r.mid {
        put(r, b'\n');
    }
    for line in text.split(|&b| b == b'\n') {
        if prio != INFO {
            r.marks[r.marked % MARKS] = (r.head, prio);
            r.marked += 1;
        }
        stamp(r);
        for &b in line {
            put(r, b);
        }
        put(r, b'\n');
    }
}

impl Ring {
    /// start から始まる行の優先度 (marks は行の順にならんでいる)
    fn prio(&self, start: usize) -> u16 {
        let n = self.marked.min(MARKS);
        let mark = |k: usize| self.marks[(self.marked - n + k) % MARKS];
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if mark(mid).0 < start { lo = mid + 1 } else { hi = mid }
        }
        if lo < n && mark(lo).0 == start { mark(lo).1 } else { INFO }
    }

    /// from から先の、残っているはじめの行のはじめ
    fn line_from(&self, from: usize) -> usize {
        let oldest = self.head.saturating_sub(SIZE);
        let mut at = from.max(oldest);
        // 消えたところから始まるなら、行のはじめまで飛ばす (oldest の 1 つ前はもう上書きされているので、そこが行のはじめでもとばす)
        if from < oldest {
            while at < self.head && self.buf[at % SIZE] != b'\n' {
                at += 1;
            }
            at = (at + 1).min(self.head);
        }
        at
    }

    /// at から始まる行の、次の行のはじめ (まだ終わっていなければ None)
    fn next_line(&self, at: usize) -> Option<usize> {
        (at..self.head).find(|k| self.buf[k % SIZE] == b'\n').map(|k| k + 1)
    }

    /// at から始まる行と、その番号
    fn numbered(&self, at: usize) -> (usize, u64) {
        let after = (at..self.head).filter(|k| self.buf[k % SIZE] == b'\n').count();
        (at, self.lines - after as u64)
    }
}

/// at から先のはじめの行: (そのはじめ、次の行のはじめ、優先度、中身)。at がもう消えていれば、残っているはじめの行。なければ None
pub fn record(at: usize) -> Option<(usize, usize, u16, Vec<u8>)> {
    let r = RING.lock();
    let start = r.line_from(at);
    let next = r.next_line(start)?;
    Some((start, next, r.prio(start), (start..next - 1).map(|k| r.buf[k % SIZE]).collect()))
}

/// 残っているはじめの行、終わった行のあと、CLEAR で消したあと (はじめ, 番号)
pub fn first() -> (usize, u64) {
    let r = RING.lock();
    r.numbered(r.line_from(0))
}

pub fn end() -> (usize, u64) {
    let r = RING.lock();
    let at = if r.mid { (r.line_from(0)..r.head).rev().find(|k| r.buf[k % SIZE] == b'\n').map_or(r.line_from(0), |k| k + 1) } else { r.head };
    (at, r.lines)
}

pub fn cleared() -> (usize, u64) {
    let clear = SYSLOG.lock().clear;
    let r = RING.lock();
    r.numbered(r.line_from(clear))
}

/// いままでに書いたバイトの数
pub fn len() -> usize {
    RING.lock().head
}

/// at (書いたバイトの数え方) から out に写して、その長さを返す (落ちたときに LAN に流すもの: lastwords.rs)
pub fn copy(at: usize, out: &mut [u8]) -> usize {
    let r = RING.lock();
    let n = r.head.saturating_sub(at).min(out.len());
    for (k, b) in out[..n].iter_mut().enumerate() {
        *b = r.buf[(at + k) % SIZE];
    }
    n
}

/// 落ちたときに: 止めた CPU が持っていたかもしれないロックを外す
pub fn force_unlock() {
    RING.force_unlock();
}

/// いままでのものを (消えていないぶん)、行の頭の時間なしで 1 バイトずつ f に (画面を出しはじめるとき: fbcon.rs)
pub fn replay(mut f: impl FnMut(u8)) {
    let r = RING.lock();
    // 2: 時間の中、1: "] " の空き、0: 中身
    let mut head = 2;
    for at in r.head.saturating_sub(SIZE)..r.head {
        let b = r.buf[at % SIZE];
        match (head, b) {
            (0, _) => {
                f(b);
                if b == b'\n' {
                    head = 2;
                }
            }
            (2, b']') => head = 1,
            (1, _) => head = 0,
            _ => {}
        }
    }
}

/// "[    12.345678] " を書いて長さを返す (format! はヒープを使うので、ここでは使わない)
fn fmt_time(out: &mut [u8; 32], ns: u64) -> usize {
    let (sec, us) = (ns / 1_000_000_000, ns / 1000 % 1_000_000);
    let mut digits = [0u8; 20];
    let mut n = 0;
    let mut v = sec;
    loop {
        digits[n] = b'0' + (v % 10) as u8;
        n += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    let mut i = 0;
    out[i] = b'[';
    i += 1;
    for _ in n..5 {
        out[i] = b' ';
        i += 1;
    }
    for k in (0..n).rev() {
        out[i] = digits[k];
        i += 1;
    }
    out[i] = b'.';
    i += 1;
    let mut d = 100_000;
    while d > 0 {
        out[i] = b'0' + (us / d % 10) as u8;
        i += 1;
        d /= 10;
    }
    out[i] = b']';
    out[i + 1] = b' ';
    i + 2
}

// ---- syslog (Linux の kernel/printk/printk.c の do_syslog: dmesg や klogd が使う) ----

/// syslog の状態: READ (2) が読んだところ (書いたバイトの数え方) とその行の中で渡したバイト数 (Linux の syslog_seq と
/// syslog_partial)、READ_CLEAR と CLEAR で消したところ (clear_seq)、端末のレベル (console_loglevel と、CONSOLE_OFF で
/// しまったもの)、dmesg_restrict
struct Syslog {
    read: usize,
    partial: usize,
    clear: usize,
    console: u8,
    saved: u8,
    restrict: bool,
}

static SYSLOG: SpinLock<Syslog> = SpinLock::new(Syslog { read: 0, partial: 0, clear: 0, console: 7, saved: 0, restrict: true });

/// from (書いたバイトの数え方。消えたところなら残っているはじめ) から先の、終わっている行: (その行のはじめ, 次の行の
/// はじめ, "<6>" をつけた行)。aios のメッセージはレベルを持たないので、人の書いたもの (emit) のほかはみな KERN_INFO (6)
fn records(from: usize) -> Vec<(usize, usize, Vec<u8>)> {
    let r = RING.lock();
    let mut out = Vec::new();
    let mut at = r.line_from(from);
    while let Some(next) = r.next_line(at) {
        let mut line = alloc::format!("<{}>", r.prio(at)).into_bytes();
        line.extend((at..next).map(|k| r.buf[k % SIZE]));
        out.push((at, next, line));
        at = next;
    }
    out
}

/// 新しい行が来たかもしれないころまで待つ (書く側は割り込みの中からも来るので、起こしてはもらわず 50 ms ずつ見る)
pub fn wait() -> Result<(), i64> {
    let deadline = crate::timer::ticks() + crate::timer::HZ / 20 + 1;
    crate::proc::sleep_until(&SYSLOG as *const _ as usize, deadline).map(|_| ())
}

/// /dev/kmsg に書くこと (/proc/sys/kernel/printk_devkmsg): 5 秒に 10 こまで、いくつでも、だめ (開けない)
#[derive(Clone, Copy, PartialEq)]
pub enum User {
    Limited,
    On,
    Off,
}
const USERS: [(&str, User); 3] = [("ratelimit", User::Limited), ("on", User::On), ("off", User::Off)];
static USER: SpinLock<User> = SpinLock::new(User::Limited);

pub fn user_mode() -> User {
    *USER.lock()
}

pub fn user_mode_name() -> &'static str {
    let now = user_mode();
    USERS.iter().find(|(_, u)| *u == now).map_or("", |(n, _)| n)
}

pub fn set_user_mode(name: &str) -> Result<(), i64> {
    let (_, to) = USERS.iter().find(|(n, _)| *n == name).ok_or_else(crate::why::inval)?;
    *USER.lock() = *to;
    Ok(())
}

/// ためてあるものをみな読んでよいか (Linux の check_syslog_permissions の READ_ALL)
pub fn may_read() -> bool {
    !dmesg_restrict() || crate::cred::current().capable(CAP_SYSLOG)
}

const CAP_SYSLOG: u32 = 34;

/// いま書いたところ
fn head() -> usize {
    RING.lock().head
}

/// /proc/sys/kernel/dmesg_restrict。はじめから 1 (Linux の CONFIG_SECURITY_DMESG_RESTRICT=y): ふつうの人は、ほかの人のプログラムの
/// 番地や、装置の様子の出るカーネルのログを読めない
pub fn dmesg_restrict() -> bool {
    SYSLOG.lock().restrict
}

pub fn set_dmesg_restrict(on: bool) {
    SYSLOG.lock().restrict = on;
}

/// syslog (Linux の do_syslog と同じ順): dmesg_restrict が 0 なら READ_ALL (3) と SIZE_BUFFER (10) はだれでも、ほかは
/// CAP_SYSLOG がなければ EPERM (知らない番号も)。READ と READ_ALL は buf がないか len が負なら EINVAL、len 0 は 0。
/// READ_ALL は入る分だけ終わりの行から (READ_CLEAR はそのあと消す)、READ は読んだところから先を (なければ待つ)、
/// CONSOLE_LEVEL は 1〜8 (でなければ EINVAL)。答えは書いたバイト数か大きさ
pub fn syslog(ty: i32, buf: usize, len: i32) -> Result<i64, i64> {
    const EINVAL: i64 = 22;
    const EPERM: i64 = 1;
    const EFAULT: i64 = 14;
    let restricted = dmesg_restrict() || (ty != 3 && ty != 10);
    if restricted && !crate::cred::current().capable(CAP_SYSLOG) {
        return Err(-EPERM);
    }
    let out = |at: usize, b: &[u8]| crate::proc::current().pt().copy_out(at, b).ok_or(-EFAULT);
    match ty {
        0 | 1 => Ok(0),
        2 => {
            if buf == 0 || len < 0 {
                return Err(-EINVAL);
            }
            if len == 0 {
                return Ok(0);
            }
            if buf.checked_add(len as usize).is_none_or(|e| e > crate::vm::MAXVA) {
                return Err(-EFAULT);
            }
            // 読んでいないものが来るまで待つ
            loop {
                let (read, partial) = {
                    let s = SYSLOG.lock();
                    (s.read, s.partial)
                };
                let recs = records(read);
                if !recs.is_empty() {
                    let mut done = 0usize;
                    let mut next = (read, partial);
                    for (i, (start, after, line)) in recs.iter().enumerate() {
                        let skip = if i == 0 && *start == read { partial } else { 0 };
                        let rest = &line[skip..];
                        let room = len as usize - done;
                        if rest.len() > room {
                            // はじめの行だけは切って渡す (Linux の syslog_partial)
                            if done == 0 {
                                out(buf, &rest[..room])?;
                                done = room;
                                next = (*start, skip + room);
                            }
                            break;
                        }
                        out(buf + done, rest)?;
                        done += rest.len();
                        next = (*after, 0);
                    }
                    let mut s = SYSLOG.lock();
                    s.read = next.0;
                    s.partial = next.1;
                    return Ok(done as i64);
                }
                wait()?;
            }
        }
        3 | 4 => {
            if buf == 0 || len < 0 {
                return Err(-EINVAL);
            }
            if len == 0 {
                return Ok(0);
            }
            if buf.checked_add(len as usize).is_none_or(|e| e > crate::vm::MAXVA) {
                return Err(-EFAULT);
            }
            let clear = SYSLOG.lock().clear;
            let recs = records(clear);
            // 終わりの行から、入るところまで
            let mut total = 0usize;
            let mut first = recs.len();
            for (i, (_, _, l)) in recs.iter().enumerate().rev() {
                if total + l.len() > len as usize {
                    break;
                }
                total += l.len();
                first = i;
            }
            let mut done = 0usize;
            for (_, _, l) in &recs[first..] {
                out(buf + done, l)?;
                done += l.len();
            }
            if ty == 4 {
                SYSLOG.lock().clear = recs.last().map_or(clear, |r| r.1);
            }
            Ok(done as i64)
        }
        5 => {
            SYSLOG.lock().clear = head();
            Ok(0)
        }
        6 => {
            let mut s = SYSLOG.lock();
            if s.saved == 0 {
                s.saved = s.console;
            }
            s.console = 1;
            Ok(0)
        }
        7 => {
            let mut s = SYSLOG.lock();
            if s.saved != 0 {
                s.console = s.saved;
                s.saved = 0;
            }
            Ok(0)
        }
        8 => {
            if !(1..=8).contains(&len) {
                return Err(-EINVAL);
            }
            let mut s = SYSLOG.lock();
            s.console = len as u8;
            s.saved = 0;
            Ok(0)
        }
        9 => {
            let (read, partial) = {
                let s = SYSLOG.lock();
                (s.read, s.partial)
            };
            Ok(records(read).iter().map(|r| r.2.len()).sum::<usize>().saturating_sub(partial) as i64)
        }
        10 => Ok(SIZE as i64),
        _ => Err(-EINVAL),
    }
}

/// 端末のレベル (/proc/sys/kernel/printk の 1 つ目)
pub fn console_loglevel() -> u8 {
    SYSLOG.lock().console
}

/// 同じく、変える (SysRq の 0-9)
pub fn set_console_loglevel(n: u8) {
    SYSLOG.lock().console = n;
}

/// ためてあるもの (古いものが消えて途中から始まるなら、最初の行の残りは捨てる)
pub fn text() -> String {
    let r = RING.lock();
    let bytes: Vec<u8> = if r.head <= SIZE {
        r.buf[..r.head].to_vec()
    } else {
        let at = r.head % SIZE;
        let mut v = r.buf[at..].to_vec();
        v.extend_from_slice(&r.buf[..at]);
        match v.iter().position(|&c| c == b'\n') {
            Some(i) => v.split_off(i + 1),
            None => v,
        }
    };
    String::from_utf8_lossy(&bytes).into_owned()
}

/// 5 秒に 10 まで (Linux の ___ratelimit と printk_ratelimit)。こえたものは捨てて、数を次の 5 秒のはじめに知らせる
pub struct Ratelimit {
    begin: AtomicU64,
    said: AtomicU32,
    missed: AtomicU32,
}

impl Ratelimit {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Ratelimit {
        Ratelimit { begin: AtomicU64::new(0), said: AtomicU32::new(0), missed: AtomicU32::new(0) }
    }

    /// いま出してよいか。who は、捨てた数の行の頭
    // [lockless]
    pub fn ok(&self, who: &str) -> bool {
        let (now, begin) = (crate::timer::uptime_ns().max(1), self.begin.load(Relaxed));
        if begin == 0 || now.saturating_sub(begin) > 5_000_000_000 {
            self.begin.store(now, Relaxed);
            self.said.store(0, Relaxed);
            let missed = self.missed.swap(0, Relaxed);
            if missed > 0 {
                crate::println!("{}: {} callbacks suppressed", who, missed);
            }
        }
        let ok = self.said.fetch_add(1, Relaxed) < 10;
        if !ok {
            self.missed.fetch_add(1, Relaxed);
        }
        ok
    }
}
