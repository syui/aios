// timesyncd: 時計をネットワークの時計に合わせる (SNTP。自作。systemd-timesyncd と同じ役と、同じ設定の書きかた)
//   /etc/systemd/timesyncd.conf (なくてよい)
//     [Time]
//     NTP=ntp.example.jp 192.0.2.1   (前から順に、答えたものに。なければ SERVERS)
//   timesyncd [SERVER...]       合わせつづける (timesyncd.service)。SERVER があれば、設定のかわりにそれに聞く
//   timesyncd -q [SERVER...]    1 度聞いて、ずれを出すだけ (root でなくてよい)
// 電池のない PC の RTC は、起動のたびに何年も前に戻る。それで、さいごの時刻を CLOCK の mtime に残しておき、起きたら、まず
// そこまで進める (ネットワークがなくても、時刻が前の起動より前にはならない)。
// 0.4 秒より大きいずれはすぐ直し、小さいものはカーネルが少しずつ直す (adjtime)。答えは暗号で確かめていない (NTP なので):
// 聞いた相手の、聞いたものへの答えか (送った乱数が返るか) と、EPOCH から SPAN のうちかと、大きく (FAR より) 動かすときは
// ほかの 1 つも同じ時刻を言うか (相手が 2 つ以上あれば) を見る
use std::net::{ToSocketAddrs, UdpSocket};
use std::os::fd::IntoRawFd;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

const CONF: &str = "/etc/systemd/timesyncd.conf";
const CLOCK: &str = "/var/lib/systemd/timesync/clock";
const SERVERS: &str = "time.cloudflare.com time.google.com";
/// これより前の時刻は信じない (2026-12-01)。NTP の秒は 2036 年に 0 に戻るので、戻った数もここから先とみる
const EPOCH: i64 = 1_796_083_200;
/// EPOCH からこれより先の時刻も信じない (15 年。systemd の CLOCK_VALID_RANGE_USEC_MAX)
const SPAN: i64 = 15 * 365 * 86400;
/// これより大きく動かすのは (秒)、ほかの相手も同じ時刻を言うときだけ (1 つの相手がおかしくても、証明書の期限などを
/// こえて時計を動かされないように)。同じとみるのは AGREE まで
const FAR: f64 = 86400.0;
const AGREE: f64 = 10.0;
/// 合わせつづけるときの間 (秒)。合っていれば 2 倍ずつのばす
const POLL: (u64, u64) = (64, 2048);
/// CLOCK に残す間 (秒)
const KEEP: u64 = 600;
/// これより大きいずれは、すぐ直す (秒。systemd の NTP_MAX_ADJUST)
const STEP: f64 = 0.4;

/// 1 回の答え (秒)
#[derive(Debug, Clone, Copy, PartialEq)]
struct Answer {
    /// 相手の時計 - こちらの時計
    offset: f64,
    /// 行って帰る時間 (相手の中の時間は引いて)
    delay: f64,
    /// 相手の、もとの時計からの遠さ (root delay / 2 + root dispersion)
    far: f64,
    stratum: u8,
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let once = args.first().is_some_and(|a| a == "-q");
    if once {
        args.remove(0);
    }
    if args.iter().any(|a| a.starts_with('-')) {
        eprintln!("usage: timesyncd [-q] [SERVER...]");
        std::process::exit(2);
    }
    let servers = if args.is_empty() { servers(&std::fs::read_to_string(CONF).unwrap_or_default()) } else { args };
    if once {
        match ask_any(&servers, 1) {
            Ok((who, a)) => println!("{}: off by {:+.6} s, delay {:.1} ms, stratum {}", who, a.offset, a.delay * 1000.0, a.stratum),
            Err(e) => {
                eprintln!("timesyncd: {}", e);
                std::process::exit(1);
            }
        }
        return;
    }
    if let Err(e) = keeper().and_then(|()| only_time()) {
        eprintln!("timesyncd: {}", e);
        std::process::exit(1);
    }
    sync(&servers)
}

/// [Time] の NTP= (何行でも。空なら、そこまでを消す)。なければ SERVERS
fn servers(conf: &str) -> Vec<String> {
    let (mut on, mut out) = (false, vec![]);
    for l in conf.lines().map(str::trim) {
        if l.starts_with('[') {
            on = l == "[Time]";
        } else if let Some(("NTP", v)) = l.split_once('=').map(|(k, v)| (k.trim(), v.trim()))
            && on
        {
            if v.is_empty() {
                out.clear();
            }
            out.extend(v.split_whitespace().map(String::from));
        }
    }
    if out.is_empty() { SERVERS.split(' ').map(String::from).collect() } else { out }
}

/// 合わせつづける
fn sync(servers: &[String]) -> ! {
    let (mut poll, mut wait, mut synced, mut said) = (POLL.0, 1, false, String::new());
    loop {
        let secs = match ask_any(servers, if synced { 3 } else { 1 }).and_then(|r| second(servers, r)) {
            Ok((who, a)) => {
                if let Err(e) = set(&a) {
                    eprintln!("timesyncd: the clock: {}", e);
                    std::process::exit(1);
                }
                if a.offset.abs() >= STEP || !synced || !said.is_empty() {
                    println!("{} timesyncd: {}: the clock was off by {:+.3} s (delay {:.1} ms)", now_text(), who, a.offset, a.delay * 1000.0);
                }
                poll = if !synced || a.offset.abs() >= STEP { POLL.0 } else { (poll * 2).min(POLL.1) };
                (synced, wait, said) = (true, 1, String::new());
                keep();
                poll
            }
            Err(e) => {
                // 同じわけは 1 度だけ
                if e != said {
                    println!("{} timesyncd: {}", now_text(), e);
                    said = e;
                }
                wait = (wait * 2).min(POLL.0);
                wait
            }
        };
        let end = Instant::now() + Duration::from_secs(secs);
        while let Some(left) = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
            std::thread::sleep(left.min(Duration::from_secs(KEEP)));
            keep();
        }
    }
}

/// 前から順に聞いて、はじめに答えたもの (名前と答え)。n 回聞いて、いちばん早く帰ったもの
fn ask_any(servers: &[String], n: usize) -> Result<(String, Answer), String> {
    let mut why = vec![];
    for s in servers {
        match ask_best(s, n) {
            Ok(a) => return Ok((s.clone(), a)),
            Err(e) => why.push(format!("{}: {}", s, e)),
        }
    }
    Err(why.join(", "))
}

/// 大きく動かす答えなら、ほかの相手にも聞いて確かめる (相手が 1 つだけなら、そのまま)
fn second(servers: &[String], (who, a): (String, Answer)) -> Result<(String, Answer), String> {
    let others: Vec<String> = servers.iter().filter(|s| **s != who).cloned().collect();
    if a.offset.abs() < FAR || others.is_empty() {
        return Ok((who, a));
    }
    match ask_any(&others, 1) {
        Ok((_, b)) if agree(&a, &b) => Ok((who, a)),
        Ok((w, b)) => Err(format!("{} says the clock is off by {:+.0} s, but {} says {:+.0} s", who, a.offset, w, b.offset)),
        Err(e) => Err(format!("{} says the clock is off by {:+.0} s, and no other server can confirm it: {}", who, a.offset, e)),
    }
}

fn agree(a: &Answer, b: &Answer) -> bool {
    (a.offset - b.offset).abs() <= AGREE
}

fn ask_best(server: &str, n: usize) -> Result<Answer, String> {
    let addr = (server, 123u16).to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("no address")?;
    let s = UdpSocket::bind(if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).map_err(|e| e.to_string())?;
    // つないでおけば、ほかの相手からのものはカーネルが捨てる
    s.connect(addr).map_err(|e| e.to_string())?;
    let mut best = ask(&s)?;
    for _ in 1..n {
        std::thread::sleep(Duration::from_secs(2));
        if let Ok(a) = ask(&s)
            && a.delay < best.delay
        {
            best = a;
        }
    }
    Ok(best)
}

fn ask(s: &UdpSocket) -> Result<Answer, String> {
    let text = |e: std::io::Error| if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) { "no answer".to_string() } else { e.to_string() };
    // 送る時刻のところには乱数を (こちらの時計を知らせず、答えがこれへのものかを見る)
    let mut q = [0u8; 48];
    q[0] = 4 << 3 | 3; // 版 4、客
    if unsafe { libc::getrandom(q[40..].as_mut_ptr().cast(), 8, 0) } != 8 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let (t0, sent) = (Instant::now(), now());
    s.send(&q).map_err(text)?;
    let end = t0 + Duration::from_secs(3);
    let mut b = [0u8; 512];
    loop {
        let left = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).ok_or("no answer")?;
        s.set_read_timeout(Some(left)).map_err(text)?;
        let n = s.recv(&mut b).map_err(text)?;
        let took = t0.elapsed().as_secs_f64();
        // 前に聞いたものへの答えや、だれかの作ったものは、読みとばす
        if n >= 48 && b[24..32] == q[40..] {
            return read(&b[..48], sent, took);
        }
    }
}

/// 答えを読む。sent は送ったときのこちらの時刻、took は帰るまでの時間 (秒)
fn read(b: &[u8], sent: f64, took: f64) -> Result<Answer, String> {
    let (leap, mode, stratum) = (b[0] >> 6, b[0] & 7, b[1]);
    let short = |i: usize| u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as f64 / 65536.0;
    let time = |i: usize| {
        let at = |i: usize| u32::from_be_bytes(b[i..i + 4].try_into().unwrap());
        let mut s = at(i) as i64 - 2_208_988_800;
        while s < EPOCH {
            s += 1 << 32;
        }
        s as f64 + at(i + 4) as f64 / 4294967296.0
    };
    if mode != 4 {
        return Err("not an answer of a server".into());
    }
    if stratum == 0 {
        return Err(format!("told to go away ({})", String::from_utf8_lossy(&b[12..16]).trim_end_matches('\0').escape_debug()));
    }
    let far = short(4) / 2.0 + short(8);
    if leap == 3 || stratum > 15 || far > 5.0 || b[40..48] == [0; 8] {
        return Err("its clock is not right itself".into());
    }
    let (got, gave) = (time(32), time(40));
    if gave >= (EPOCH + SPAN) as f64 {
        return Err("its clock is too far ahead".into());
    }
    let delay = (took - (gave - got)).max(0.0);
    Ok(Answer { offset: (got + gave) / 2.0 - (sent + took / 2.0), delay, far, stratum })
}

fn now() -> f64 {
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut t) };
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

/// ログの行の頭: いまの時刻 (UTC)
fn now_text() -> String {
    let t = now() as i64;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&t, &mut tm) };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// 時計を直して、合わせたことをカーネルに (adjtimex の status から STA_UNSYNC がなくなる)
fn set(a: &Answer) -> std::io::Result<()> {
    if a.offset.abs() >= STEP {
        let ns = (a.offset * 1e9) as i64;
        adjtimex(|t| {
            t.modes = libc::ADJ_SETOFFSET | libc::ADJ_NANO;
            t.time.tv_sec = ns.div_euclid(1_000_000_000) as _;
            t.time.tv_usec = ns.rem_euclid(1_000_000_000) as _;
        })?;
    } else {
        adjtimex(|t| {
            t.modes = libc::ADJ_OFFSET_SINGLESHOT;
            t.offset = (a.offset * 1e6) as _;
        })?;
    }
    adjtimex(|t| {
        t.modes = libc::ADJ_STATUS | libc::ADJ_MAXERROR | libc::ADJ_ESTERROR;
        t.status = 0;
        t.maxerror = ((a.far + a.delay / 2.0) * 1e6) as _;
        t.esterror = (a.delay / 2.0 * 1e6) as _;
    })
}

fn adjtimex(fill: impl Fn(&mut libc::timex)) -> std::io::Result<()> {
    let mut t: libc::timex = unsafe { std::mem::zeroed() };
    fill(&mut t);
    if unsafe { libc::adjtimex(&mut t) } < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// CLOCK を開いたもの
static CLOCK_FD: AtomicI32 = AtomicI32::new(-1);

/// さいごの時刻に、いまを残す
fn keep() {
    unsafe { libc::futimens(CLOCK_FD.load(Ordering::Relaxed), std::ptr::null()) };
}

/// 止められたら、残してすぐ終わる (init は待っている)
extern "C" fn bye(_: libc::c_int) {
    keep();
    unsafe { libc::_exit(0) };
}

/// 時計が、CLOCK に残した時刻 (か EPOCH) より前なら、そこまで進める。そのあと CLOCK を開いておく
fn keeper() -> Result<(), String> {
    let dir = CLOCK.rsplit_once('/').unwrap().0;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {}", dir, e))?;
    let was = std::fs::metadata(CLOCK).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    let least = was.map_or(0.0, |d| d.as_secs_f64()).max(EPOCH as f64);
    let t = now();
    if t < least {
        let ts = libc::timespec { tv_sec: least as _, tv_nsec: 0 };
        if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
            return Err(format!("the clock: {}", std::io::Error::last_os_error()));
        }
        println!("{} timesyncd: the clock was {:.0} s behind the last time known here", now_text(), least - t);
    }
    let f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(CLOCK).map_err(|e| format!("{}: {}", CLOCK, e))?;
    std::os::unix::fs::fchown(&f, Some(NOBODY), Some(NOBODY)).map_err(|e| format!("{}: {}", CLOCK, e))?;
    CLOCK_FD.store(f.into_raw_fd(), Ordering::Relaxed);
    unsafe { libc::signal(libc::SIGTERM, bye as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    Ok(())
}

const NOBODY: u32 = 65534;

/// 知らない相手の答えを読むので、root をやめて nobody に。残すのは時計を変える権限 (CAP_SYS_TIME) だけ
fn only_time() -> Result<(), String> {
    const CAP_SYS_TIME: u32 = 25;
    let ok = |r: libc::c_long, what: &str| if r < 0 { Err(format!("{}: {}", what, std::io::Error::last_os_error())) } else { Ok(()) };
    unsafe {
        ok(libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0) as _, "keepcaps")?;
        ok(libc::setgroups(0, std::ptr::null()) as _, "setgroups")?;
        ok(libc::setresgid(NOBODY, NOBODY, NOBODY) as _, "setresgid")?;
        ok(libc::setresuid(NOBODY, NOBODY, NOBODY) as _, "setresuid")?;
        // struct __user_cap_header_struct (版 3、自分) と __user_cap_data_struct 2 つ (effective、permitted、inheritable)
        let head = [0x2008_0522u32, 0];
        let data = [1 << CAP_SYS_TIME, 1 << CAP_SYS_TIME, 0, 0, 0, 0u32];
        ok(libc::syscall(libc::SYS_capset, head.as_ptr(), data.as_ptr()), "capset")?;
        ok(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) as _, "no_new_privs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conf() {
        assert_eq!(servers(""), ["time.cloudflare.com", "time.google.com"]);
        assert_eq!(servers("# NTP=x\n[Time]\nNTP=a b\nNTP = 192.0.2.1\n[Other]\nNTP=c\n"), ["a", "b", "192.0.2.1"]);
        assert_eq!(servers("[Time]\nNTP=a\nNTP=\nNTP=b\n"), ["b"]);
    }

    /// 相手の時計が unix の t のとき (着いて 0.01 秒で返す) の答え
    fn packet(t: f64) -> [u8; 48] {
        let mut b = [0u8; 48];
        b[0] = 4 << 3 | 4;
        b[1] = 2;
        b[8..12].copy_from_slice(&32768u32.to_be_bytes());
        for (i, t) in [(32, t), (40, t + 0.01)] {
            b[i..i + 4].copy_from_slice(&((t as i64 + 2_208_988_800) as u32).to_be_bytes());
            b[i + 4..i + 8].copy_from_slice(&((t.fract() * 4294967296.0) as u32).to_be_bytes());
        }
        b
    }

    /// 大きく動かすのは、ほかの相手も同じ時刻を言うときだけ (答えるのは手元の口)
    #[test]
    fn far() {
        let a = |offset| Answer { offset, delay: 0.0, far: 0.0, stratum: 2 };
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        // 小さいものと、相手が 1 つだけのものは、聞かずに
        assert!(second(&s(&["a", "b"]), ("a".into(), a(3600.0))).is_ok());
        assert!(second(&s(&["a"]), ("a".into(), a(1e9))).is_ok());
        // もう 1 つが答えなければ、動かさない
        assert!(second(&s(&["a", "bad name"]), ("a".into(), a(-1e7))).unwrap_err().contains("no other server"));
        assert!(agree(&a(1e7), &a(1e7 + 3.0)) && !agree(&a(1e7), &a(0.0)));
    }

    #[test]
    fn answers() {
        // 2036 年の前と、NTP の秒が 0 に戻ったあと
        for t in [1_800_000_000.25, 2_200_000_000.25] {
            let a = read(&packet(t), t - 100.02, 0.05).unwrap();
            assert!((a.offset - 100.0).abs() < 1e-5 && (a.delay - 0.04).abs() < 1e-5 && a.far == 0.5 && a.stratum == 2, "{:?}", a);
        }
        assert_eq!(read(&packet(2_300_000_000.0), 1_800_000_000.0, 0.1).unwrap_err(), "its clock is too far ahead");
        let bad = |i: usize, v: u8| {
            let mut b = packet(1_800_000_000.0);
            b[i] = v;
            read(&b, 1_800_000_000.0, 0.1).unwrap_err()
        };
        assert_eq!(bad(0, 4 << 3 | 3), "not an answer of a server");
        assert_eq!(bad(1, 0), "told to go away ()");
        assert_eq!(bad(0, 3 << 6 | 4 << 3 | 4), "its clock is not right itself");
        assert_eq!(bad(8, 1), "its clock is not right itself");
    }
}
