// aios net [HOST[:PORT] | URL | :PORT] [--json] [-t SEC]: つながらないとき、どこで止まっているかを、下から順にためして言う
//   相手なし   口 → 番地 → 道 → ゲートウェイ → DNS → 外 (ap のサーバー)
//   HOST:PORT  名前 → 道 → つなぐ (番地ごと)。URL なら TLS と HTTP の返事まで
//   HOST       443、80、22 のどれかが答えるか
//   :PORT      この機械のそのポートを、だれが聞いているか、ほかの機械からもつながるか
// はじめにだめだったところが、わけ (why) と、つぎに打つもの (hint)。終わりの番号は、つながる 0、つながらない 1、打ちまちがい 2
use crate::http::{self, Url};
use crate::state::netlook::{self, Check, Look, rtnl};
use crate::tls;
use rustls::pki_types::ServerName;
use rustls::{AlertDescription, CertificateError, ClientConnection, Error as TlsError};
use serde_json::{Value, json};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: aios net [HOST[:PORT] | URL | :PORT] [--json] [-t SECONDS]
       aios net                      can this machine reach the internet, and if not, where does it stop
       aios net git.syui.ai          the name, the route, and whether 443, 80 or 22 answers
       aios net 192.168.1.5:22       one port
       aios net https://git.syui.ai  the certificate and the HTTP answer too
       aios net :3000                who listens on port 3000 here, and can other machines connect
  exit: 0 reachable, 1 not, 2 wrong usage";

/// 1 つのためしと、かかった時間
struct Step(Check, Option<Duration>);

#[derive(Default)]
struct Report {
    steps: Vec<Step>,
}

impl Report {
    fn add(&mut self, c: Check, t: Option<Duration>) {
        self.steps.push(Step(c, t));
    }

    fn ok(&mut self, name: &'static str, what: impl Into<String>, t: Option<Duration>) {
        self.add(Check::new(name, "ok", what, ""), t);
    }
}

pub fn main(args: &[String]) -> ! {
    let (mut target, mut as_json, mut wait) = (None, false, Duration::from_secs(5));
    let mut it = args.iter();
    let wrong = |t: String| -> ! {
        eprintln!("aios net: {}\n{}", t, USAGE);
        std::process::exit(2)
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" | "help" => {
                println!("{}", USAGE);
                std::process::exit(0)
            }
            "-t" => match it.next().and_then(|n| n.parse::<f64>().ok()).filter(|n| (0.1..=600.0).contains(n)) {
                Some(n) => wait = Duration::from_secs_f64(n),
                None => wrong("-t needs seconds (0.1 to 600)".into()),
            },
            a if a.starts_with('-') => wrong(format!("unknown option {}", a)),
            a if target.is_none() => target = Some(a.to_string()),
            a => wrong(format!("{}: one target at a time", a)),
        }
    }
    let mut r = Report::default();
    let name = match &target {
        None => {
            internet(&mut r, wait);
            "the internet".to_string()
        }
        Some(t) => match parse(t) {
            Some(Target::Here(port)) => {
                here(&mut r, port, None);
                format!("port {} here", port)
            }
            Some(Target::Url) => {
                url(&mut r, t, wait);
                t.clone()
            }
            Some(Target::Host(h, p)) => {
                host(&mut r, &h, p, wait);
                t.clone()
            }
            None => wrong(format!("{}: not HOST, HOST:PORT, http(s)://..., or :PORT", t)),
        },
    };
    let v = verdict(&r, &name);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        for Step(c, t) in &r.steps {
            println!("{:<5} {:<9} {}{}", c.status, c.name, c.what, t.map_or(String::new(), |t| format!(" ({})", ms(t))));
            if !c.hint.is_empty() {
                println!("{:<15} → {}", "", c.hint);
            }
        }
        println!("{}", v["summary"].as_str().unwrap_or(""));
    }
    std::process::exit(if v["status"] == "crit" { 1 } else { 0 })
}

/// まとめ: はじめの crit がわけ。なければ、つながる (warn は、言っておくこと)
fn verdict(r: &Report, target: &str) -> Value {
    let bad = |s: &str| r.steps.iter().find(|x| x.0.status == s).map(|x| &x.0);
    let (status, first) = match (bad("crit"), bad("warn")) {
        (Some(c), _) => ("crit", Some(c)),
        (_, Some(c)) => ("warn", Some(c)),
        _ => ("ok", None),
    };
    let here = target.ends_with(" here");
    let summary = match (status, first) {
        ("crit", Some(c)) if here => c.what.clone(),
        ("crit", Some(c)) => format!("cannot reach {}: {}", target, c.what),
        ("warn", Some(c)) if c.name == "connect" => c.what.clone(),
        ("warn", Some(c)) => format!("{} is reachable, but {}", target, c.what),
        _ if here => format!("{} is open to other machines", target),
        _ => format!("{} is reachable", target),
    };
    let checks: Vec<Value> = r
        .steps
        .iter()
        .map(|Step(c, t)| {
            let mut v = c.json();
            if let Some(t) = t {
                v["ms"] = json!((t.as_secs_f64() * 1e4).round() / 10.0);
            }
            v
        })
        .collect();
    let mut v = json!({ "status": status, "target": target, "summary": summary, "checks": checks });
    if let Some(c) = first {
        v["step"] = json!(c.name);
        v["why"] = json!(c.what);
        if !c.hint.is_empty() {
            v["hint"] = json!(c.hint);
        }
    }
    v
}

fn ms(t: Duration) -> String {
    let m = t.as_secs_f64() * 1e3;
    match m {
        ..10.0 => format!("{:.1} ms", m),
        ..1000.0 => format!("{:.0} ms", m),
        _ => format!("{:.1} s", m / 1e3),
    }
}

#[derive(Debug, PartialEq)]
enum Target {
    Here(u16),
    Host(String, Option<u16>),
    Url,
}

fn parse(t: &str) -> Option<Target> {
    let port = |p: &str| p.parse::<u16>().ok().filter(|&p| p != 0);
    if t.contains("://") {
        return http::parse_url(t).is_ok().then_some(Target::Url);
    }
    // IPv6 は、かっこなしでも (そのときポートはない)
    if t.parse::<IpAddr>().is_ok() {
        return Some(Target::Host(t.into(), None));
    }
    if let Some(p) = t.strip_prefix(':') {
        return port(p).map(Target::Here);
    }
    // 数だけなら、この機械のポート
    if t.bytes().all(|b| b.is_ascii_digit()) {
        return port(t).map(Target::Here);
    }
    let (h, p) = match t.strip_prefix('[').and_then(|r| r.split_once(']')) {
        Some((h, "")) => (h, None),
        Some((h, r)) => (h, Some(port(r.strip_prefix(':')?)?)),
        None => match t.split_once(':') {
            Some((h, p)) => (h, Some(port(p)?)),
            None => (t, None),
        },
    };
    let good = !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':') || b >= 0x80);
    good.then(|| Target::Host(h.to_string(), p))
}

// ---- 名前 ----

/// DNS のサーバー 1 つの答え
#[derive(Clone, Debug, PartialEq)]
enum Answer {
    Addrs(Vec<IpAddr>),
    /// 答えの番号 (3 はそんな名前はない、2 はサーバーが引けない、5 はことわる)。0 は、名前はあるが番地がない
    Code(u8),
    Silent,
    /// 送れない・ことわられた
    Err(String),
}

/// 問いの形 (RFC 1035)
fn question(id: u16, name: &str, typ: u16) -> Option<Vec<u8>> {
    let mut q = id.to_be_bytes().to_vec();
    q.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for l in name.trim_end_matches('.').split('.').filter(|_| !name.is_empty()) {
        if l.is_empty() || l.len() > 63 {
            return None;
        }
        q.push(l.len() as u8);
        q.extend_from_slice(l.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&typ.to_be_bytes());
    q.extend_from_slice(&[0, 1]);
    (q.len() <= 512).then_some(q)
}

/// 答えの中の番地 (CNAME をたどったものも、同じ答えに入っている)
fn answers(id: u16, b: &[u8]) -> Option<Answer> {
    let u = |i: usize| b.get(i..i + 2).map(|x| u16::from_be_bytes([x[0], x[1]]));
    if u(0)? != id || b.get(2)? & 0x80 == 0 {
        return None;
    }
    let code = b.get(3)? & 15;
    if code != 0 {
        return Some(Answer::Code(code));
    }
    let skip = |mut i: usize| loop {
        match *b.get(i)? {
            0 => return Some(i + 1),
            n if n >= 0xc0 => return Some(i + 2),
            n => i += 1 + n as usize,
        }
    };
    let mut i = 12;
    for _ in 0..u(4)? {
        i = skip(i)? + 4;
    }
    let mut v = Vec::new();
    for _ in 0..u(6)? {
        i = skip(i)?;
        let (t, len) = (u(i)?, u(i + 8)? as usize);
        let d = b.get(i + 10..i + 10 + len)?;
        if matches!(t, A | AAAA) {
            v.extend(rtnl::ip_of(d));
        }
        i += 10 + len;
    }
    Some(if v.is_empty() { Answer::Code(0) } else { Answer::Addrs(v) })
}

const A: u16 = 1;
const AAAA: u16 = 28;

/// サーバーに A を (なければ AAAA も) 聞く。1 度は聞きなおす (UDP は落ちることがある)
fn ask(server: IpAddr, name: &str, first: u16, wait: Duration) -> (Answer, Duration) {
    let t0 = Instant::now();
    let one = |typ: u16| -> std::io::Result<Answer> {
        let s = UdpSocket::bind(if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
        s.connect((server, 53))?;
        let id = (std::process::id() as u16) ^ (t0.elapsed().subsec_nanos() as u16) ^ typ;
        let Some(q) = question(id, name, typ) else { return Ok(Answer::Err("not a name DNS can hold".into())) };
        let end = Instant::now() + wait;
        for k in 0..2 {
            s.send(&q)?;
            let till = if k == 0 { Instant::now() + wait / 2 } else { end };
            let mut b = [0u8; 1500];
            loop {
                let left = till.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                s.set_read_timeout(Some(left))?;
                match s.recv(&mut b) {
                    Ok(n) => {
                        if let Some(a) = answers(id, &b[..n]) {
                            return Ok(a);
                        }
                    }
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => break,
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(Answer::Silent)
    };
    let r = one(first).and_then(|a| if a == Answer::Code(0) && first == A { one(AAAA) } else { Ok(a) });
    (r.unwrap_or_else(|e| Answer::Err(errno_words(&e))), t0.elapsed())
}

fn ask_all(servers: &[IpAddr], name: &str, wait: Duration) -> Vec<(IpAddr, Answer, Duration)> {
    std::thread::scope(|s| {
        let h: Vec<_> = servers.iter().map(|&d| (d, s.spawn(move || ask(d, name, A, wait)))).collect();
        h.into_iter().map(|(d, h)| h.join().map_or((d, Answer::Silent, wait), |(a, t)| (d, a, t))).collect()
    })
}

fn errno_words(e: &std::io::Error) -> String {
    e.raw_os_error().map_or_else(|| e.to_string(), rtnl::errno_text)
}

/// DNS のしくじりのわけ (はじめの、いちばんたしかなもの)
fn dns_why(name: &str, v: &[(IpAddr, Answer, Duration)]) -> Check {
    let who = |want: fn(&Answer) -> bool| v.iter().filter(|x| want(&x.1)).map(|x| x.0.to_string()).collect::<Vec<_>>().join(", ");
    let has = |want: fn(&Answer) -> bool| v.iter().any(|x| want(&x.1));
    if v.is_empty() {
        return Check::new("name", "crit", format!("no DNS server in {}, so no name can be looked up", netlook::RESOLV), "net.eth0.dns in /etc/aios.json, then sudo aios apply");
    }
    if has(|a| *a == Answer::Code(3)) {
        return Check::new("name", "crit", format!("there is no name {} (DNS {} says so)", name, who(|a| *a == Answer::Code(3))), "check the spelling; a name only this machine knows goes in /etc/hosts");
    }
    if has(|a| *a == Answer::Code(0)) {
        return Check::new("name", "crit", format!("{} exists but has no address (DNS {})", name, who(|a| *a == Answer::Code(0))), "a name for mail or something else, not for a machine: www.? another name?");
    }
    if let Some((d, Answer::Code(c), _)) = v.iter().find(|x| matches!(x.1, Answer::Code(_))) {
        let w = match c {
            2 => "cannot look it up (SERVFAIL): the server's own way out, or the name's own servers, are broken",
            5 => "refuses to answer us (REFUSED)",
            _ => "answers with an error",
        };
        return Check::new("name", "crit", format!("DNS server {} {}", d, w), format!("another server: net.eth0.dns in /etc/aios.json (now {})", v.iter().map(|x| x.0.to_string()).collect::<Vec<_>>().join(", ")));
    }
    if let Some((d, Answer::Err(e), _)) = v.iter().find(|x| matches!(x.1, Answer::Err(_))) {
        return Check::new("name", "crit", format!("cannot ask the DNS server {}: {}", d, e), "aios net (without a target) looks at the network itself");
    }
    Check::new("name", "crit", format!("no DNS server answers ({})", who(|_| true)), "aios net (without a target) looks at the network itself; another server: net.eth0.dns in /etc/aios.json")
}

/// 名前 → 番地。プログラムと同じ引きかた (/etc/hosts も) と、サーバーごとの問いを、いっしょに
fn name(r: &mut Report, l: &Look, h: &str, wait: Duration) -> Vec<IpAddr> {
    if let Ok(a) = h.parse() {
        return vec![a];
    }
    let t0 = Instant::now();
    let hosts: Vec<IpAddr> = std::fs::read_to_string("/etc/hosts").unwrap_or_default().lines().filter_map(|x| hosts_line(x, h)).collect();
    let (tx, rx) = mpsc::channel();
    let h2 = h.to_string();
    // 時間を決められない getaddrinfo は、べつの糸で (答えがなければ、おいていく)
    std::thread::spawn(move || tx.send((h2.as_str(), 0).to_socket_addrs().map(|a| a.map(|a| a.ip()).collect::<Vec<_>>())));
    let asked = if hosts.is_empty() { ask_all(&l.dns, h, wait) } else { vec![] };
    let good = asked.iter().find(|x| matches!(x.1, Answer::Addrs(_)));
    let dead: Vec<String> = asked.iter().filter(|x| x.1 == Answer::Silent).map(|x| x.0.to_string()).collect();
    // だれかが答えたなら getaddrinfo も答える。みなだまっているなら、待たない (search の名前は、NXDOMAIN のあとに)
    let left = if asked.iter().any(|x| x.1 != Answer::Silent) || !hosts.is_empty() { wait } else { Duration::from_millis(50) };
    let mut v = match rx.recv_timeout(left) {
        Ok(Ok(v)) => v,
        _ => match good {
            Some((_, Answer::Addrs(v), _)) => v.clone(),
            _ => vec![],
        },
    };
    v.dedup();
    if v.is_empty() {
        r.add(dns_why(h, &asked), Some(t0.elapsed()));
        return v;
    }
    let from = match good {
        _ if !hosts.is_empty() => " (/etc/hosts)".to_string(),
        Some(g) => format!(" (DNS {})", g.0),
        None => String::new(),
    };
    let t = good.map_or(t0.elapsed(), |g| g.2);
    let list = v.iter().take(4).map(|a| a.to_string()).collect::<Vec<_>>().join(", ");
    r.ok("name", format!("{} = {}{}{}", h, list, if v.len() > 4 { ", ..." } else { "" }, from), Some(t));
    if !dead.is_empty() {
        r.add(Check::new("dns", "warn", format!("the DNS server {} does not answer, so every new name is slow", dead.join(", ")), "take it out: net.eth0.dns in /etc/aios.json"), None);
    }
    v
}

/// /etc/hosts の 1 行に、その名前があれば番地
fn hosts_line(l: &str, name: &str) -> Option<IpAddr> {
    let mut w = l.split('#').next()?.split_whitespace();
    let a = w.next()?.parse().ok()?;
    w.any(|n| n.eq_ignore_ascii_case(name.trim_end_matches('.'))).then_some(a)
}

// ---- つなぐ ----

/// 1 つの番地へつないだ結果
struct Try {
    to: SocketAddr,
    took: Duration,
    got: Result<TcpStream, std::io::Error>,
}

/// みな並べて (はじめの IPv6 がだまっていても、IPv4 がつながればわかる)
fn connect(to: &[SocketAddr], wait: Duration) -> Vec<Try> {
    std::thread::scope(|s| {
        let h: Vec<_> = to
            .iter()
            .map(|&to| {
                s.spawn(move || {
                    let t0 = Instant::now();
                    let got = TcpStream::connect_timeout(&to, wait);
                    Try { to, took: t0.elapsed(), got }
                })
            })
            .collect();
        h.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}

/// つながらないわけの強さ: たしかなもの (ことわられた) が先
fn weight(e: &std::io::Error) -> u8 {
    match e.raw_os_error() {
        Some(libc::ECONNREFUSED) => 0,
        Some(libc::EACCES | libc::EPERM) => 1,
        Some(libc::EHOSTUNREACH) => 3,
        Some(libc::ENETUNREACH | libc::EADDRNOTAVAIL) => 4,
        _ => 2,
    }
}

fn service(port: u16) -> &'static str {
    match port {
        22 => " (ssh)",
        53 => " (DNS)",
        80 => " (http)",
        443 => " (https)",
        _ => "",
    }
}

/// さいきん、その相手へのもの (か、そのポートに来たもの) を、この機械のファイアウォールが落としたか。だれの決まりか
fn dropped(to: Option<IpAddr>, port: u16, within: Duration) -> Option<(String, u64)> {
    let t = std::fs::read_to_string("/proc/ai/fw").ok()?;
    drop_in(&t, to, port, within)
}

fn drop_in(t: &str, to: Option<IpAddr>, port: u16, within: Duration) -> Option<(String, u64)> {
    t.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find_map(|v| {
        let ago = v["ago_ms"].as_u64()?;
        let hook = v["hook"].as_str()?;
        let hit = ago <= within.as_millis() as u64
            && v["dport"].as_u64() == Some(port as u64)
            && match to {
                Some(a) => matches!(hook, "output" | "postrouting") && v["dst"].as_str() == Some(&a.to_string()),
                None => matches!(hook, "input" | "prerouting"),
            };
        hit.then(|| (format!("{}{}", hook, v["by"].as_str().map_or(String::new(), |b| format!(": {}", b))), ago))
    })
}

const FW_HINT: &str = "aios get net.firewall.recent_drops, sudo nft list ruleset; change it with firewall in /etc/aios.json and sudo aios apply --confirm 60";

/// つながらないわけを言う。to はためしたもの
fn why_not(l: &Look, t: &Try, e: &std::io::Error) -> Check {
    let (a, port) = (t.to.ip(), t.to.port());
    let c = |what: String, hint: String| Check::new("connect", "crit", what, hint);
    if let Some((by, _)) = dropped(Some(a), port, t.took + Duration::from_secs(1)) {
        return c(format!("the firewall of this machine drops it ({})", by), FW_HINT.into());
    }
    // この機械のファイアウォールの記録は、root と wheel の人だけが読める
    let blind = if std::fs::File::open("/proc/ai/fw").is_err() && std::path::Path::new("/proc/bkl").exists() { ". This user cannot see whether the firewall here dropped it: sudo aios net" } else { "" };
    let near = l.addrs.iter().find(|x| x.family == rtnl::family(&a) && x.prefix < if a.is_ipv4() { 32 } else { 128 } && rtnl::inside(&a, &x.local, x.prefix));
    match e.raw_os_error() {
        Some(libc::ECONNREFUSED) if l.mine(&a) => c(format!("nothing listens on port {} here", port), String::new()),
        Some(libc::ECONNREFUSED) => {
            let ssh = if port == 22 { "start sshd there" } else { "start the service there; or it listens on another port, or only on its own 127.0.0.1; or a firewall there rejects it" };
            c(format!("{} answers, but refuses port {}{}: nothing listens there", a, port, service(port)), ssh.into())
        }
        Some(libc::EACCES | libc::EPERM) => c(format!("this program is not allowed to connect to port {}", port), format!("a sandbox (aibox -n PORT, Landlock) or a firewall: aibox -n {} ..., or aios net outside it", port)),
        Some(libc::ENETUNREACH | libc::EADDRNOTAVAIL) if l.main().is_none() => {
            c(format!("no way to {}: this program sees only lo", a), "it runs in a room or under aibox --no-net: run it outside, or with --net host, --allow, --link".into())
        }
        Some(libc::ENETUNREACH | libc::EADDRNOTAVAIL) if a.is_ipv6() => c(format!("no IPv6 route to {}: this network gives no IPv6", a), "use its IPv4 address (curl -4, ssh -4)".into()),
        Some(libc::ENETUNREACH | libc::EADDRNOTAVAIL) => c(format!("no route to {}", a), "ip route; aios net (without a target) says what is missing".into()),
        Some(libc::EHOSTUNREACH) if near.is_some() => c(format!("no machine has the address {} on this network (no answer to ARP)", a), "it is off, or it got another address: ip neigh shows who is here".into()),
        Some(libc::EHOSTUNREACH) if let Some(g) = l.dead_gateway(rtnl::family(&a)) => c(format!("no way to {}: the gateway {} does not answer", a, g), "the router is off, or it has another address: ip route".into()),
        Some(libc::EHOSTUNREACH) => c(format!("a router on the way says {} cannot be reached", a), "the network of the other side is down, or a router refuses the way".into()),
        Some(libc::ECONNRESET) => c(format!("{} cut the connection to port {} at once", a, port), "a filter on the way, or a proxy in front of the service that has nothing behind it".into()),
        _ if near.is_some() && l.neigh(&a).is_some_and(|n| n.state & (rtnl::REACHABLE | rtnl::STALE | 8 | 0x10) != 0) => {
            c(format!("{} is there (it answers ARP) but port {} stays silent for {}", a, port, ms(t.took)), format!("a firewall on that machine drops it: open the port there{}", blind))
        }
        _ if near.is_some() => c(format!("no answer from {} in {}, and not to ARP either", a, ms(t.took)), "the machine is off, or it has another address: ip neigh".into()),
        _ => c(format!("no answer from {}:{} in {}", a, port, ms(t.took)), format!("a firewall there or on the way drops it, or the machine is off. aios net checks this side; another port: aios net HOST:PORT{}", blind)),
    }
}

/// この側の見たてのうち、だめなもの (相手のせいでないなら、こちらがわけ)
fn base(r: &mut Report, a: Option<&IpAddr>, l: Option<&Look>) {
    let Some(l) = l else { return };
    // 同じ網の相手なら、道やゲートウェイは関係ない
    let near = a.is_some_and(|a| l.addrs.iter().any(|x| x.prefix > 0 && x.prefix < 32 && rtnl::inside(a, &x.local, x.prefix)));
    let mut v: Vec<Check> = l.checks_for(a.map_or(0, rtnl::family)).into_iter().filter(|c| c.status == "crit" && !(near && matches!(c.name, "route" | "gateway" | "dns")) && !(a.is_some() && c.name == "dns")).collect();
    // だめなところは、下のもの (口、番地) が先。もう言ったものより前に
    v.truncate(1);
    for c in v {
        r.steps.insert(0, Step(c, None));
    }
}

/// つなぐ (わけも)。つながったものを返す
fn reach(r: &mut Report, l: &Look, to: &[IpAddr], ports: &[u16], wait: Duration) -> Option<(TcpStream, SocketAddr)> {
    let list: Vec<SocketAddr> = to.iter().take(6).flat_map(|&a| ports.iter().map(move |&p| SocketAddr::new(a, p))).collect();
    let mut v = connect(&list, wait);
    v.sort_by_key(|t| t.took);
    let good = v.iter().position(|t| t.got.is_ok());
    let bad: Vec<&Try> = v.iter().filter(|t| t.got.is_err()).collect();
    let err = |t: &Try| std::io::Error::from_raw_os_error(t.got.as_ref().err().and_then(|e| e.raw_os_error()).unwrap_or(libc::ETIMEDOUT));
    let Some(g) = good else {
        // みなだめ: いちばんたしかなわけ
        let Some(t) = bad.iter().min_by_key(|t| weight(&err(t))) else { return None };
        let e = err(t);
        if e.raw_os_error() == Some(libc::ECONNREFUSED) && ports.len() > 1 {
            r.add(Check::new("connect", "warn", format!("the machine {} is there, but nothing listens on {}", t.to.ip(), ports.iter().map(u16::to_string).collect::<Vec<_>>().join(", ")), "say which port: aios net HOST:PORT"), Some(t.took));
            return None;
        }
        // いまの姿。1 秒ためしたか、つながらないと言われたなら、まだ答えのない ARP は、答えないもの
        let mut now = netlook::look();
        if e.raw_os_error() == Some(libc::EHOSTUNREACH) || t.took >= Duration::from_secs(1) {
            now = now.map(Look::tried);
        }
        r.add(why_not(now.as_ref().unwrap_or(&Default::default()), t, &e), Some(t.took));
        if weight(&e) >= 2 && !l.mine(&t.to.ip()) {
            base(r, Some(&t.to.ip()), now.as_ref());
        }
        return None;
    };
    let to6 = bad.iter().find(|t| t.to.is_ipv6() && weight(&err(t)) == 2 && !v[g].to.is_ipv6());
    let open: Vec<String> = ports.iter().filter(|p| v.iter().any(|t| t.got.is_ok() && t.to.port() == **p)).map(|p| format!("{}{}", p, service(*p))).collect();
    let src = v[g].got.as_ref().ok().and_then(|s| s.local_addr().ok()).map_or(String::new(), |a| format!(", from {}", a.ip()));
    let what = if ports.len() > 1 { format!("{} answers on {}{}", v[g].to.ip(), open.join(", "), src) } else { format!("{} answers{}", v[g].to, src) };
    r.ok("connect", what, Some(v[g].took));
    if let Some(t) = to6 {
        r.add(Check::new("ipv6", "warn", format!("its IPv6 address {} does not answer: programs that try IPv6 first wait on every connection", t.to.ip()), "IPv6 is broken on this network: ip -6 route; for one command: curl -4, git -c http.version=HTTP/1.1, ssh -4"), None);
    }
    let t = v.swap_remove(g);
    t.got.ok().map(|s| (s, t.to))
}

// ---- 相手ごと ----

/// ap のサーバーのホスト (はじめの Server)。なければ git.syui.ai
fn server() -> String {
    std::fs::read_to_string("/etc/aipkg.conf")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Server")?.trim_start().strip_prefix('=').map(|v| v.trim().to_string()))
        .find_map(|u| http::parse_url(&u).ok().map(|u| u.host.to_string()))
        .unwrap_or("git.syui.ai".into())
}

/// 相手なし: 外へ出られるか。先に DNS と外をためして (ARP も動く)、そのあとの姿を見たてる
fn internet(r: &mut Report, wait: Duration) {
    let l = netlook::look().unwrap_or_default();
    let host = server();
    // 口も番地もなければ、DNS と外は、ためすまでもない
    let first = l.checks();
    let up = l.main().is_none() || !first.iter().any(|c| c.status == "crit" && matches!(c.name, "link" | "address"));
    let mut out = Report::default();
    let (asked, there) = if up {
        let asked = ask_all(&l.dns, &host, wait.min(Duration::from_secs(4)));
        let good = asked.iter().find_map(|x| if let Answer::Addrs(v) = &x.1 { Some((x.0, v.clone())) } else { None });
        // インターネットの IPv6 の番地と道があるなら、IPv6 でも出られるか (あるのに通じないと、なんでも遅い)
        let six = l.global6();
        let there = match good {
            Some((d, mut v)) => {
                if let (true, Answer::Addrs(more)) = (six, ask(d, &host, AAAA, wait).0) {
                    v.extend(more);
                }
                reach(&mut out, &l, &v, &[443], wait).is_some()
            }
            None => false,
        };
        (asked, there)
    } else {
        (vec![], false)
    };
    for mut c in netlook::look().unwrap_or(l).checks() {
        if c.name == "link" && there && c.status == "crit" {
            // 部屋の中: 口は lo だけでも、カーネルの戸口 (aibox --image) から外へ出られる
            c = Check::new("link", "ok", "only lo, but this room has a way out (aibox)", "");
        }
        if matches!(c.name, "address" | "route" | "gateway") && there && c.status == "crit" {
            c.status = "warn";
        }
        if c.name != "dns" || c.status != "ok" || asked.is_empty() {
            r.add(c, None);
            continue;
        }
        let ok: Vec<_> = asked.iter().filter(|x| matches!(x.1, Answer::Addrs(_))).collect();
        let silent: Vec<String> = asked.iter().filter(|x| !matches!(x.1, Answer::Addrs(_))).map(|x| x.0.to_string()).collect();
        match ok.first() {
            Some(g) if silent.is_empty() => r.ok("dns", format!("{} answers", ok.iter().map(|x| x.0.to_string()).collect::<Vec<_>>().join(", ")), Some(g.2)),
            Some(g) => r.add(Check::new("dns", "warn", format!("{} answers, {} does not: every new name is slow", g.0, silent.join(", ")), "take it out: net.eth0.dns in /etc/aios.json"), Some(g.2)),
            None => {
                let w = dns_why(&host, &asked);
                r.add(Check { name: "dns", hint: w.hint.replace("aios net (without a target) looks at the network itself; ", ""), ..w }, asked.iter().map(|x| x.2).max());
            }
        }
    }
    for Step(c, t) in out.steps {
        // この側のわけは、もう上に
        if matches!(c.name, "connect" | "ipv6") {
            let name = if c.name == "connect" { "reach" } else { c.name };
            r.add(Check { name, what: format!("{}: {}", host, c.what), ..c }, t);
        }
    }
    if let Some(p) = http::proxy_for(&Url { scheme: "https", host: &host, port: 443, path: "/" }).and_then(|p| http::proxy_parts(&p).ok().map(|x| format!("{}:{}", x.1, x.2))) {
        r.add(Check::new("proxy", "info", format!("https_proxy is {}: ap, curl and git go through it", p), format!("aios net https://{} checks that way", host)), None);
    }
}

fn host(r: &mut Report, h: &str, port: Option<u16>, wait: Duration) {
    let l = netlook::look().unwrap_or_default();
    let v = name(r, &l, h, wait);
    if v.is_empty() {
        return base(r, None, netlook::look().as_ref());
    }
    if v.iter().all(|a| l.mine(a)) {
        if let Some(p) = port {
            return here(r, p, v.first().copied());
        }
        let n = netlook::listening().iter().filter(|x| !x.udp).count();
        return r.ok("route", format!("{} is this machine ({} TCP ports open: aios get net.listen)", v[0], n), None);
    }
    route(r, &v);
    match port {
        Some(p) => reach(r, &l, &v, &[p], wait),
        None => reach(r, &l, &v, &[443, 80, 22], wait),
    };
}

/// そこへの道 (あれば 1 行。ないわけは、つなぐときに)
fn route(r: &mut Report, v: &[IpAddr]) {
    let Ok(mut nl) = rtnl::Nl::open(0) else { return };
    let links = nl.links().unwrap_or_default();
    if let Some((a, x)) = v.iter().find_map(|a| nl.route_to(&rtnl::Ask::to(*a)).ok().map(|x| (a, x))) {
        let dev = rtnl::name_of(&links, x.oif.unwrap_or(0));
        let what = match x.gw {
            Some(g) => format!("{} via {} dev {}", a, g, dev),
            None => format!("{} is on this network, dev {}", a, dev),
        };
        r.ok("route", what, None);
    }
}

/// この機械のポート: だれが、どの番地で聞いているか
fn here(r: &mut Report, port: u16, asked: Option<IpAddr>) {
    let all = netlook::listening();
    let mut v: Vec<_> = all.iter().filter(|l| l.port == port).collect();
    let l = netlook::look().unwrap_or_default();
    if v.is_empty() {
        let open: Vec<String> = all.iter().filter(|x| !x.udp).map(|x| format!("{} {}", x.port, x.owner.as_ref().map_or("?", |o| &o.1))).collect();
        let hint = if open.is_empty() { "nothing at all listens here: start the service (aios why NAME says why one failed)".to_string() } else { format!("open now: {}", open.into_iter().take(8).collect::<Vec<_>>().join(", ")) };
        return r.add(Check::new("listen", "crit", format!("nothing listens on port {} on this machine", port), hint), None);
    }
    // だれでも入れるものから
    v.sort_by_key(|x| (x.udp, x.addr.is_loopback(), !x.addr.is_unspecified()));
    let who = |x: &netlook::Listen| format!("{} listens on {}:{}{}", x.who(), if x.addr.is_ipv6() { format!("[{}]", x.addr) } else { x.addr.to_string() }, port, if x.udp { " (UDP)" } else { "" });
    let x = v[0];
    r.ok("listen", v.iter().map(|x| who(x)).collect::<Vec<_>>().join("; "), None);
    if let Some(a) = asked.filter(|a| !v.iter().any(|x| x.addr == *a || (x.addr.is_unspecified() && (x.addr.is_ipv6() || a.is_ipv4())))) {
        return r.add(Check::new("connect", "crit", format!("but not on {}", a), format!("connect to {} instead, or make it listen on 0.0.0.0", x.addr)), None);
    }
    if !x.udp {
        // 聞いていても、受けとる手 (accept) が止まっていることがある: つながるかも見る
        let a = if x.addr.is_unspecified() { if x.addr.is_ipv6() { IpAddr::from([0u16, 0, 0, 0, 0, 0, 0, 1]) } else { IpAddr::from([127, 0, 0, 1]) } } else { x.addr };
        let t = connect(&[SocketAddr::new(a, port)], Duration::from_secs(2)).remove(0);
        match &t.got {
            Ok(_) => r.ok("connect", format!("{} answers", t.to), Some(t.took)),
            Err(e) => r.add(Check::new("connect", "crit", format!("{} does not take the connection: {}", x.who(), errno_words(e)), "the program is stuck or its queue is full: aios why NAME, or its log"), Some(t.took)),
        }
    }
    if asked.is_some_and(|a| a.is_loopback()) {
        return;
    }
    if x.addr.is_loopback() {
        return r.add(Check::new("outside", "warn", format!("only this machine can connect: it listens on {}", x.addr), "for other machines, make it listen on 0.0.0.0 (often --host 0.0.0.0)"), None);
    }
    if let Some((by, ago)) = dropped(None, port, Duration::from_secs(600)) {
        return r.add(Check::new("outside", "warn", format!("the firewall dropped a connection to port {} from outside {} s ago ({})", port, ago / 1000, by), FW_HINT), None);
    }
    let at: Vec<String> = l.main().into_iter().flat_map(|m| l.addrs_of(m.index)).filter(|a| a.scope == 0 && (x.addr.is_unspecified() || x.addr == a.local)).map(|a| SocketAddr::new(a.local, port).to_string()).collect();
    if !at.is_empty() {
        r.ok("outside", format!("other machines connect to {}", at.join(" or ")), None);
    }
}

// ---- URL ----

fn url(r: &mut Report, t: &str, wait: Duration) {
    let Ok(u) = http::parse_url(t) else { return };
    let l = netlook::look().unwrap_or_default();
    let h = u.host.trim_start_matches('[').trim_end_matches(']');
    let (s, to) = match http::proxy_for(&u) {
        // プロキシを通る: まずプロキシまで、それから CONNECT
        Some(p) => {
            let Ok((_, ph, pp)) = http::proxy_parts(&p) else {
                return r.add(Check::new("proxy", "crit", "the proxy in https_proxy or http_proxy is not http://HOST:PORT", "echo $https_proxy $http_proxy"), None);
            };
            r.add(Check::new("proxy", "info", format!("goes through the proxy {}:{} (from the environment)", ph, pp), ""), None);
            let v = name(r, &l, ph, wait);
            if v.is_empty() {
                return base(r, None, netlook::look().as_ref());
            }
            if reach(r, &l, &v, &[pp], wait).is_none() {
                return;
            }
            let t0 = Instant::now();
            match http::tcp(&u) {
                Ok(s) => {
                    r.ok("tunnel", format!("the proxy connects to {}:{}", u.host, u.port), Some(t0.elapsed()));
                    (s, None)
                }
                Err(e) => return r.add(Check::new("tunnel", "crit", e.to_string(), "the proxy does not let this host through: ask who runs it, or no_proxy=HOST to go around it"), Some(t0.elapsed())),
            }
        }
        None => {
            let v = name(r, &l, h, wait);
            if v.is_empty() {
                return base(r, None, netlook::look().as_ref());
            }
            if !v.iter().all(|a| l.mine(a)) {
                route(r, &v);
            }
            match reach(r, &l, &v, &[u.port], wait) {
                Some((s, to)) => (s, Some(to)),
                None => return,
            }
        }
    };
    let _ = (s.set_read_timeout(Some(wait)), s.set_write_timeout(Some(wait)));
    let mut s = tls::Quiet(s);
    // HEAD に答えないサーバーもある: GET で、頭だけ読んで切る
    let req = format!("GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: aios-net\r\nAccept: */*\r\nConnection: close\r\n\r\n", u.path, if matches!((u.scheme, u.port), ("http", 80) | ("https", 443)) { u.host.to_string() } else { format!("{}:{}", u.host, u.port) });
    if u.scheme == "http" {
        return answer(r, s, &req, wait);
    }
    let t0 = Instant::now();
    let made = ServerName::try_from(h.to_string()).map_err(|_| TlsError::General("this name cannot be in a certificate".into())).and_then(|n| ClientConnection::new(tls::config().map_err(|e| TlsError::General(e.to_string()))?, n));
    let mut c = match made {
        Ok(c) => c,
        Err(e) => return r.add(tls_why(h, &e), None),
    };
    while c.is_handshaking() {
        if let Err(e) = c.complete_io(&mut s) {
            let w = match e.get_ref().and_then(|e| e.downcast_ref::<TlsError>()) {
                Some(e) => tls_why(h, e),
                None if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Check::new("tls", "crit", format!("connected, but no TLS answer in {}", ms(wait)), "the server is stuck, or big packets are lost on the way (a VPN or PPPoE with a smaller MTU): sudo ip route replace default via GATEWAY mtu 1400"),
                None => Check::new("tls", "crit", format!("the connection was cut during the TLS handshake ({})", errno_words(&e)), "a filter on the way cuts it, or the port does not speak TLS (try http://)"),
            };
            return r.add(w, Some(t0.elapsed()));
        }
    }
    let ver = c.protocol_version().map_or("TLS".into(), |v| format!("{:?}", v).replace("TLSv1_", "TLS 1."));
    r.ok("tls", format!("{}, the certificate is good for {}{}", ver, h, to.map_or(String::new(), |t| format!(" at {}", t.ip()))), Some(t0.elapsed()));
    answer(r, rustls::StreamOwned::new(c, s), &req, wait)
}

/// 証明書と TLS のしくじりを、わかることばで
fn tls_why(h: &str, e: &TlsError) -> Check {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let c = |what: String, hint: &str| Check::new("tls", "crit", what, hint);
    // この版の証明書の時代より前なら、時計がおかしい (2026-01-01)
    let clock = now < 1_767_225_600;
    let bad_clock = || c(format!("the clock of this machine says {}, so no certificate is valid", day(now)), "set the clock: sudo systemctl restart timesyncd, or sudo date -s 'YYYY-MM-DD HH:MM'");
    match e {
        TlsError::InvalidCertificate(x) => match x {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } | CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } if clock => bad_clock(),
            CertificateError::ExpiredContext { not_after, .. } => c(format!("the certificate of {} expired on {} (the clock here says {})", h, day(not_after.as_secs()), day(now)), "if the clock is right, the owner of the site has to renew it"),
            CertificateError::Expired => c(format!("the certificate of {} has expired (the clock here says {})", h, day(now)), "if the clock is right, the owner of the site has to renew it"),
            CertificateError::NotValidYetContext { not_before, .. } => c(format!("the certificate of {} starts on {}, but the clock here says {}", h, day(not_before.as_secs()), day(now)), "the clock here is probably behind: sudo systemctl restart timesyncd"),
            CertificateError::NotValidYet => c(format!("the certificate of {} is not valid yet (the clock here says {})", h, day(now)), "the clock here is probably behind: sudo systemctl restart timesyncd"),
            CertificateError::UnknownIssuer => c(format!("nobody this machine trusts signed the certificate of {}", h), "a self-made certificate, or a proxy that opens TLS: add its CA (PEM) to /etc/ssl/certs/ca-certificates.crt only if you trust it; an old list: sudo ap -S ca-certificates"),
            // openssl req -x509 で作ったままのもの (認証局の証明書を、そのままサーバーに)
            x if x.to_string().contains("CaUsedAsEndEntity") => c(format!("the certificate of {} is a self-made one (signed by itself)", h), "nobody vouches for it: use a real certificate, or http:// inside your own network"),
            CertificateError::NotValidForName => c(format!("the certificate is for another name, not {}", h), "the name points at another machine, or the site does not serve this name"),
            CertificateError::NotValidForNameContext { presented, .. } => c(format!("the certificate is for {}, not {}", presented.iter().take(4).map(|p| p.trim_start_matches("DnsName(\"").trim_end_matches("\")").to_string()).collect::<Vec<_>>().join(", "), h), "the name points at another machine, or the site does not serve this name"),
            CertificateError::Revoked => c(format!("the certificate of {} was revoked", h), "do not trust it"),
            x => c(format!("the certificate of {} is not accepted: {}", h, x), ""),
        },
        TlsError::InvalidMessage(_) => c("what answers on this port does not speak TLS".into(), "try http:// instead of https://"),
        TlsError::AlertReceived(AlertDescription::UnrecognisedName) => c(format!("the server does not know the name {}", h), "the name points at a server that does not serve it"),
        TlsError::AlertReceived(a) => c(format!("the server ended the handshake: {:?}", a), "it may want an old TLS version or a client certificate"),
        e => c(format!("TLS: {}", e), ""),
    }
}

/// 1970 からの秒を日付に (UTC)
fn day(t: u64) -> String {
    let (mut y, mut d) = (1970, t / 86400);
    let leap = |y: u64| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    while d >= 365 + leap(y) as u64 {
        d -= 365 + leap(y) as u64;
        y += 1;
    }
    let mut m = 0;
    for n in [31, 28 + leap(y) as u64, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if d < n {
            break;
        }
        d -= n;
        m += 1;
    }
    format!("{}-{:02}-{:02}", y, m + 1, d + 1)
}

/// HTTP の返事の 1 行め
fn answer(r: &mut Report, mut s: impl Read + Write, req: &str, wait: Duration) {
    let t0 = Instant::now();
    let mut b = Vec::new();
    let mut buf = [0u8; 2048];
    let sent = s.write_all(req.as_bytes()).and_then(|_| s.flush());
    let e = loop {
        if b.windows(4).any(|w| w == b"\r\n\r\n") || b.len() > 32768 {
            break None;
        }
        match s.read(&mut buf) {
            Ok(0) => break None,
            Ok(n) => b.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => break Some(e),
        }
    };
    let t = Some(t0.elapsed());
    let text = String::from_utf8_lossy(&b);
    let first = text.lines().next().unwrap_or("").trim();
    let Some(code) = first.strip_prefix("HTTP/").and_then(|l| l.split_whitespace().nth(1)?.parse::<u16>().ok()) else {
        let c = match e.or(sent.err()) {
            _ if !first.is_empty() => Check::new("http", "crit", "what answers does not speak HTTP", format!("it says: {:?}", first.chars().take(60).collect::<String>())),
            Some(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Check::new("http", "crit", format!("connected, but no HTTP answer in {}", ms(wait)), "the program behind it is stuck or slow: aios net URL -t 30"),
            _ => Check::new("http", "crit", "the server closed the connection without an answer", "it may want https:// (TLS), or the program behind it crashed"),
        };
        return r.add(c, t);
    };
    let at = text.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("location")).map(|(_, v)| v.trim().to_string()));
    let code_text = first.split_once(' ').map_or(first, |x| x.1);
    r.add(
        match code {
            300..=399 => Check::new("http", "ok", format!("{} → {}", code_text, at.unwrap_or("?".into())), ""),
            502..=504 => Check::new("http", "warn", format!("the server says {}", code_text), "the network is fine: the program behind that server is down"),
            500..=599 => Check::new("http", "warn", format!("the server says {}", code_text), "the network is fine: the server itself fails"),
            407 => Check::new("http", "warn", format!("the proxy says {}", code_text), "the proxy wants a user and password in https_proxy"),
            _ => Check::new("http", "ok", code_text, ""),
        },
        t,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn targets() {
        let h = |a: &str, p| Some(Target::Host(a.into(), p));
        assert_eq!(parse("git.syui.ai"), h("git.syui.ai", None));
        assert_eq!(parse("git.syui.ai:22"), h("git.syui.ai", Some(22)));
        assert_eq!(parse(":3000"), Some(Target::Here(3000)));
        assert_eq!(parse("3000"), Some(Target::Here(3000)));
        assert_eq!(parse("::1"), h("::1", None));
        assert_eq!(parse("[fe80::1]:22"), h("fe80::1", Some(22)));
        assert_eq!(parse("https://git.syui.ai/x"), Some(Target::Url));
        for bad in ["", ":0", ":70000", "70000", "ftp://x", "a b", "h:x", "h:0", "[::1]x"] {
            assert_eq!(parse(bad), None, "{}", bad);
        }
    }

    #[test]
    fn dns_messages() {
        let q = question(7, "a.bc", 1).unwrap();
        assert_eq!(&q[12..], b"\x01a\x02bc\x00\x00\x01\x00\x01");
        assert!(question(7, "a..b", 1).is_none() && question(7, &"x".repeat(64), 1).is_none());
        // CNAME のあとの A (名前は前のところを指す)
        let mut b = q.clone();
        b[2] = 0x81;
        b[3] = 0x80;
        b[7] = 2;
        b.extend_from_slice(b"\xc0\x0c\x00\x05\x00\x01\x00\x00\x00\x3c\x00\x04\x01x\xc0\x0c");
        b.extend_from_slice(b"\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x3c\x00\x04\x01\x02\x03\x04");
        assert_eq!(answers(7, &b), Some(Answer::Addrs(vec![ip("1.2.3.4")])));
        assert_eq!(answers(8, &b), None);
        assert_eq!(answers(7, &b[..b.len() - 2]), None);
        b[3] = 0x83;
        assert_eq!(answers(7, &b), Some(Answer::Code(3)));
        let mut none = q.clone();
        none[2] = 0x81;
        assert_eq!(answers(7, &none), Some(Answer::Code(0)));
    }

    #[test]
    fn dns_reasons() {
        let d = Duration::ZERO;
        let w = |v: &[Answer]| dns_why("x.y", &v.iter().map(|a| (ip("1.1.1.1"), a.clone(), d)).collect::<Vec<_>>()).what;
        assert!(w(&[]).starts_with("no DNS server in"));
        // だまっているものがあっても、「ない」と言うものがあれば、それがわけ
        assert!(w(&[Answer::Silent, Answer::Code(3)]).starts_with("there is no name x.y"));
        assert!(w(&[Answer::Code(2)]).contains("SERVFAIL"));
        assert!(w(&[Answer::Silent]).starts_with("no DNS server answers"));
    }

    #[test]
    fn hosts_file() {
        assert_eq!(hosts_line("10.0.2.2 host web # note", "WEB"), Some(ip("10.0.2.2")));
        assert_eq!(hosts_line("10.0.2.2 host # web", "web"), None);
        assert_eq!(hosts_line("# 10.0.2.2 web", "web"), None);
    }

    #[test]
    fn firewall_records() {
        let t = "{\"drops\":2,\"kept\":2}\n{\"ago_ms\":300,\"hook\":\"output\",\"proto\":\"tcp\",\"src\":\"10.0.2.15\",\"dst\":\"1.2.3.4\",\"sport\":5,\"dport\":443,\"by\":\"inet f out handle 4\"}\n{\"ago_ms\":9000,\"hook\":\"input\",\"dst\":\"10.0.2.15\",\"dport\":80,\"by\":\"policy\"}\n";
        let s = Duration::from_secs;
        assert_eq!(drop_in(t, Some(ip("1.2.3.4")), 443, s(1)), Some(("output: inet f out handle 4".into(), 300)));
        assert_eq!(drop_in(t, Some(ip("1.2.3.5")), 443, s(1)), None);
        assert_eq!(drop_in(t, None, 80, s(1)), None);
        assert_eq!(drop_in(t, None, 80, s(60)), Some(("input: policy".into(), 9000)));
    }

    #[test]
    fn days() {
        assert_eq!(day(0), "1970-01-01");
        assert_eq!(day(951_782_400), "2000-02-29");
        assert_eq!(day(1_767_225_600), "2026-01-01");
    }

    #[test]
    fn verdicts() {
        let mut r = Report::default();
        r.ok("name", "x", None);
        assert_eq!((verdict(&r, "h")["status"].clone(), verdict(&r, "h")["summary"].clone()), (json!("ok"), json!("h is reachable")));
        r.add(Check::new("http", "warn", "the server says 502", "h"), Some(Duration::from_millis(3)));
        assert_eq!(verdict(&r, "h")["status"], "warn");
        r.add(Check::new("tls", "crit", "bad", ""), None);
        let v = verdict(&r, "h");
        assert_eq!((v["status"].clone(), v["step"].clone(), v["summary"].clone()), (json!("crit"), json!("tls"), json!("cannot reach h: bad")));
        assert_eq!(v["checks"][1]["ms"], 3.0);
    }
}
