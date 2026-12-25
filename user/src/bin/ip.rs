// ip: ネットワークの口、番地、道、近所を見る・変える (iproute2 の ip と同じ打ちかたと同じ出しかた。自作)
//   ip [-4|-6] [-br] [-j [-p]] [-s] [-d] [-o] addr | link | route | neigh | maddr | monitor
//   ip addr add 192.168.1.10/24 dev eth0    番地を足す (del、replace、flush も)
//   ip route add default via 192.168.1.1    (replace、del、flush も)
//   ip route get 1.1.1.1                    そこへは、どの口からどう行くか
// カーネルとは rtnetlink で話す (../lib/rtnl.rs)。aios にないもの (bridge、veth、netns、rule など) は、ないと言って 1
// 起動のときに決めたいなら /etc/systemd/network/*.network (networkd) か /etc/aios.json の net。DHCP にもどすのは
// networkctl reconfigure eth0。つながらないわけは aios net
#[path = "../lib/rtnl.rs"]
#[allow(dead_code)]
mod rtnl;

use rtnl::{Addr, Attrs, Fail, INET, INET6, Link, Msg, Neigh, Nl, Route, mac, name_of};
use serde_json::{Map, Value, json};
use std::net::IpAddr;

const HELP: &str = "usage: ip [OPTIONS] OBJECT [COMMAND]
  OBJECT    addr link route neigh maddr monitor (a l r n: short names work)
  OPTIONS   -4 -6 one family    -br short table    -j JSON    -p pretty JSON    -s counters (-s -s: errors)
            -d details    -o one line each    -h human numbers    -b FILE commands from a file
  ip addr [show] [dev IF] [up] [scope S] [to PREFIX]
  ip addr add|replace|del ADDR/LEN dev IF     ip addr flush dev IF
  ip route [show] [table all] [dev IF] [PREFIX]
  ip route get ADDR [from ADDR]
  ip route add|replace|del default|PREFIX via GATEWAY
  ip neigh [show] [dev IF]
  ip link [show] [dev IF]
  ip monitor [link|addr|route|neigh]
  back to DHCP: networkctl reconfigure IF     why can I not connect: aios net [HOST[:PORT]]";

/// iproute2 の OBJECT で、aios にないもの (だれが代わりか)。並びは iproute2 の、短くした名前が当たる順
const OBJECTS: [(&str, &str); 38] = [
    ("address", ""),
    ("addrlabel", "no address labels"),
    ("maddress", ""),
    ("route", ""),
    ("rule", "one routing table and no rules: ip route show table all"),
    ("neighbor", ""),
    ("neighbour", ""),
    ("ntable", "no neighbour tuning"),
    ("ntbl", "no neighbour tuning"),
    ("link", ""),
    ("l2tp", "no tunnels"),
    ("fou", "no tunnels"),
    ("ila", "no ILA"),
    ("macsec", "no MACsec"),
    ("tunnel", "no tunnels"),
    ("tunl", "no tunnels"),
    ("tuntap", "no TUN or TAP devices"),
    ("tap", "no TUN or TAP devices"),
    ("token", "no IPv6 tokens"),
    ("tcpmetrics", "no TCP metrics cache"),
    ("tcp_metrics", "no TCP metrics cache"),
    ("monitor", ""),
    ("xfrm", "no IPsec"),
    ("mroute", "no multicast routing"),
    ("mrule", "no multicast routing"),
    ("netns", "no named network namespaces. A program apart from the network: aibox --no-net CMD; a room: aibox new NAME"),
    ("netconf", "sysctl net"),
    ("vrf", "no VRFs"),
    ("sr", "no segment routing"),
    ("nexthop", "no nexthop objects"),
    ("mptcp", "no MPTCP"),
    ("ioam", "no IOAM"),
    ("help", ""),
    ("stats", "ip -s link"),
    ("tunnels", "no tunnels"),
    ("bridge", "no bridges"),
    ("wireguard", "no WireGuard"),
    ("dhcp", "networkctl renew IF"),
];

#[derive(Clone, Default)]
struct Opt {
    family: u8,
    brief: bool,
    json: bool,
    pretty: bool,
    stats: u8,
    details: bool,
    one: bool,
    human: bool,
    iec: bool,
    stamp: u8,
}

/// 終わりの番号 (iproute2 と同じ: 1 はしくじり、2 はカーネルの答え、255 は打ちまちがい)
type R = Result<(), i32>;

fn main() {
    // 読み手のいないパイプに書いたら (| head など)、ほかのコマンドと同じように静かに終わる
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut o = Opt::default();
    let mut batch = None;
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        i += 1;
        // -br も --brief も、名前のはじめだけでも (iproute2 の matches)
        let w = a.trim_start_matches('-');
        let is = |full: &str| !w.is_empty() && full.starts_with(w);
        match w {
            "" => break,
            "4" => o.family = INET,
            "6" => o.family = INET6,
            "0" => o.family = libc::AF_PACKET as u8,
            _ if is("family") => {
                o.family = match args.get(i).map(String::as_str) {
                    Some("inet") => INET,
                    Some("inet6") => INET6,
                    Some("link") => libc::AF_PACKET as u8,
                    f => fail(255, format!("invalid protocol family: {}", f.unwrap_or(""))),
                };
                i += 1;
            }
            _ if w.starts_with('c') && ("color".starts_with(w.split('=').next().unwrap_or(w))) => {}
            _ if is("human-readable") => o.human = true,
            _ if is("iec") => (o.human, o.iec) = (true, true),
            _ if is("statistics") || is("stats") => o.stats += 1,
            _ if is("details") => o.details = true,
            _ if is("resolve") || is("Numeric") || is("force") || is("all") => {}
            _ if is("oneline") => o.one = true,
            _ if is("timestamp") => o.stamp = 1,
            _ if is("tshort") || w == "ts" => o.stamp = 2,
            _ if is("brief") => o.brief = true,
            _ if is("json") => o.json = true,
            _ if is("pretty") => o.pretty = true,
            _ if is("batch") => {
                batch = args.get(i).cloned();
                i += 1;
            }
            _ if is("Version") => return println!("ip utility, aios (rtnetlink, the syntax of iproute2)"),
            _ if is("help") => return println!("{}", HELP),
            _ if is("netns") => fail(1, format!("-n {}: aios has no named network namespaces. A program apart from the network: aibox --no-net CMD; a room: aibox new NAME", args.get(i).map_or("", |s| s))),
            _ => fail(255, format!("option {:?} is unknown, try \"ip -help\"", a)),
        }
    }
    let r = match batch {
        Some(f) => run_batch(&f, &o),
        None => run(&args[i..], &o),
    };
    if let Err(c) = r {
        std::process::exit(c);
    }
}

fn fail(code: i32, text: String) -> ! {
    eprintln!("ip: {}", text);
    std::process::exit(code)
}

fn say(code: i32, text: impl std::fmt::Display) -> i32 {
    eprintln!("ip: {}", text);
    code
}

fn run_batch(file: &str, o: &Opt) -> R {
    let t = if file == "-" { std::io::read_to_string(std::io::stdin()) } else { std::fs::read_to_string(file) };
    let t = t.map_err(|e| say(1, format!("{}: {}", file, e)))?;
    for (n, l) in t.lines().enumerate() {
        let w: Vec<String> = l.split('#').next().unwrap_or("").split_whitespace().map(String::from).collect();
        if !w.is_empty() {
            run(&w, o).map_err(|_| say(1, format!("command failed: {}:{}", file, n + 1)))?;
        }
    }
    Ok(())
}

fn run(args: &[String], o: &Opt) -> R {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let Some((obj, rest)) = a.split_first() else {
        eprintln!("{}", HELP);
        return Err(255);
    };
    let Some(&(name, not)) = OBJECTS.iter().find(|x| x.0.starts_with(obj)) else {
        return Err(say(1, format!("object {:?} is unknown, try \"ip help\"", obj)));
    };
    if !not.is_empty() {
        return Err(say(1, format!("{}: aios does not have this. {}", name, not)));
    }
    if name == "help" || rest.first().is_some_and(|w| *w == "help") {
        println!("{}", HELP);
        return Ok(());
    }
    let mut nl = Nl::open(0).map_err(|e| say(1, format!("cannot open netlink socket: {}", e)))?;
    match name {
        "address" => addr(&mut nl, rest, o),
        "link" => link(&mut nl, rest, o),
        "route" => route(&mut nl, rest, o),
        "maddress" => maddr(&mut nl, rest, o),
        "monitor" => monitor(&mut nl, rest, o),
        _ => neigh(&mut nl, rest, o),
    }
}

/// カーネルの「できない」 (iproute2 と同じことばに、aios ができないものなら、そう足す)
fn answer(e: Fail, not: &str) -> i32 {
    match &e.msg {
        Some(m) => eprintln!("Error: {}{}", m, if m.ends_with('.') { "" } else { "." }),
        None => eprintln!("RTNETLINK answers: {}", e.text()),
    }
    if e.errno == libc::EOPNOTSUPP && !not.is_empty() {
        eprintln!("ip: aios {}", not);
    }
    2
}

fn dumped(e: Fail) -> i32 {
    eprintln!("RTNETLINK answers: {}\nDump terminated", e.text());
    1
}

// ---- 出す ----

/// 1 つのもの (口、番地、道、近所)。字と JSON をいっしょに作る
struct Pr {
    json: bool,
    one: bool,
    text: String,
    obj: Map<String, Value>,
}

impl Pr {
    fn new(o: &Opt) -> Pr {
        Pr { json: o.json, one: o.one, text: String::new(), obj: Map::new() }
    }

    fn put(&mut self, key: &str, v: impl Into<Value>, text: String) {
        self.obj.insert(key.into(), v.into());
        self.text.push_str(&text);
    }

    fn txt(&mut self, t: &str) {
        self.text.push_str(t);
    }

    fn nl(&mut self) {
        self.text.push(if self.one { '\\' } else { '\n' });
    }
}

fn show(v: Vec<Value>, o: &Opt) {
    if o.json {
        println!("{}", if o.pretty { serde_json::to_string_pretty(&v) } else { serde_json::to_string(&v) }.unwrap_or_default());
    }
}

/// 字ならすぐ出し、JSON ならためる
fn emit(p: Pr, out: &mut Vec<Value>) {
    if p.json { out.push(Value::Object(p.obj)) } else { print!("{}", p.text) }
}

const LINK_FLAGS: [(u32, &str); 18] = [
    (8, "LOOPBACK"),
    (2, "BROADCAST"),
    (0x10, "POINTOPOINT"),
    (0x1000, "MULTICAST"),
    (0x80, "NOARP"),
    (0x200, "ALLMULTI"),
    (0x100, "PROMISC"),
    (0x400, "MASTER"),
    (0x800, "SLAVE"),
    (4, "DEBUG"),
    (0x8000, "DYNAMIC"),
    (0x4000, "AUTOMEDIA"),
    (0x2000, "PORTSEL"),
    (0x20, "NOTRAILERS"),
    (1, "UP"),
    (0x10000, "LOWER_UP"),
    (0x20000, "DORMANT"),
    (0x40000, "ECHO"),
];

fn link_flags(p: &mut Pr, flags: u32) {
    let mut v: Vec<String> = Vec::new();
    if flags & rtnl::UP != 0 && flags & rtnl::RUNNING == 0 {
        v.push("NO-CARRIER".into());
    }
    v.extend(LINK_FLAGS.iter().filter(|f| flags & f.0 != 0).map(|f| f.1.to_string()));
    let left = flags & !rtnl::RUNNING & !LINK_FLAGS.iter().fold(0, |a, f| a | f.0);
    if left != 0 {
        v.push(format!("{:x}", left));
    }
    p.put("flags", json!(v), format!("<{}> ", v.join(",")));
}

const OPER: [&str; 7] = ["UNKNOWN", "NOTPRESENT", "DOWN", "LOWERLAYERDOWN", "TESTING", "DORMANT", "UP"];

fn arp_type(t: u16) -> String {
    match t {
        1 => "ether".into(),
        512 => "ppp".into(),
        768 => "ipip".into(),
        769 => "tunnel6".into(),
        772 => "loopback".into(),
        776 => "sit".into(),
        778 => "gre".into(),
        823 => "gre6".into(),
        0xfffe => "none".into(),
        t => format!("[{}]", t),
    }
}

/// print_linkinfo。link は ip link (mode と、-s の数はここで)
fn put_link(p: &mut Pr, l: &Link, links: &[Link], o: &Opt, link: bool) {
    if l.gone {
        p.put("deleted", true, "Deleted ".into());
    }
    let mut shown = l.name.clone();
    match l.link {
        Some(0) => {
            p.obj.insert("link".into(), Value::Null);
            shown.push_str("@NONE");
        }
        Some(i) => {
            p.obj.insert("link".into(), json!(name_of(links, i as i32)));
            shown.push_str(&format!("@{}", name_of(links, i as i32)));
        }
        None => {}
    }
    let oper = l.operstate.map(|s| OPER.get(s as usize).map_or_else(|| format!("{:#x}", s), |s| s.to_string()));
    if o.brief {
        p.put("ifname", l.name.as_str(), format!("{:<16} ", shown));
        if let Some(s) = oper {
            p.put("operstate", s.as_str(), format!("{:<14} ", s));
        }
        if link || o.family == libc::AF_PACKET as u8 {
            p.put("address", mac(&l.mac), format!("{} ", mac(&l.mac)));
            link_flags(p, l.flags);
            p.txt("\n");
        }
        return;
    }
    p.put("ifindex", l.index, format!("{}: ", l.index));
    p.put("ifname", l.name.as_str(), format!("{}: ", shown));
    link_flags(p, l.flags);
    p.put("mtu", l.mtu, format!("mtu {} ", l.mtu));
    if let Some(q) = &l.qdisc {
        p.put("qdisc", q.as_str(), format!("qdisc {} ", q));
    }
    if let Some(m) = l.master {
        let m = name_of(links, m as i32);
        p.put("master", m.as_str(), format!("master {} ", m));
    }
    if let Some(s) = oper {
        p.put("operstate", s.as_str(), format!("state {} ", s));
    }
    if let Some(m) = l.linkmode.filter(|_| link) {
        let m = if m == 0 { "DEFAULT" } else { "DORMANT" };
        p.put("linkmode", m, format!("mode {} ", m));
    }
    if let Some(g) = l.group {
        let g = if g == 0 { "default".to_string() } else { g.to_string() };
        p.put("group", g.as_str(), format!("group {} ", g));
    }
    if let Some(q) = l.txqlen.filter(|&q| q > 0) {
        p.put("txqlen", q, format!("qlen {}", q));
    }
    if o.family == 0 || o.family == libc::AF_PACKET as u8 || o.details {
        p.nl();
        let t = arp_type(l.typ);
        p.put("link_type", t.as_str(), format!("    link/{} ", t));
        if !l.mac.is_empty() {
            p.put("address", mac(&l.mac), mac(&l.mac));
        }
        if !l.brd.is_empty() {
            let peer = l.flags & rtnl::POINTOPOINT != 0;
            if peer {
                p.obj.insert("link_pointtopoint".into(), json!(true));
            }
            p.put("broadcast", mac(&l.brd), format!(" {} {}", if peer { "peer" } else { "brd" }, mac(&l.brd)));
        }
        if !l.permaddr.is_empty() && l.permaddr != l.mac {
            p.put("permaddr", mac(&l.permaddr), format!(" permaddr {}", mac(&l.permaddr)));
        }
    }
    if o.details {
        for &(t, v) in &l.more {
            // addrgenmode は、口の決まりの数のあと、numtxqueues の前
            if t == 31 && link && l.addrgenmode.is_some() {
                let g = ["eui64", "none", "stable_secret", "random"].get(l.addrgenmode.unwrap_or(0) as usize).copied().unwrap_or("unknown");
                p.put("inet6_addr_gen_mode", g, format!("addrgenmode {} ", g));
            }
            match t {
                30 => p.put("promiscuity", v, format!(" promiscuity {} ", v)),
                61 => p.put("allmulti", v, format!("allmulti {} ", v)),
                50 => p.put("min_mtu", v, format!("minmtu {} ", v)),
                51 => p.put("max_mtu", v, format!("maxmtu {} ", v)),
                67 if v != 0 => p.put("netns-immutable", true, "netns-immutable ".into()),
                67 => {}
                31 => p.put("num_tx_queues", v, format!("numtxqueues {} ", v)),
                32 => p.put("num_rx_queues", v, format!("numrxqueues {} ", v)),
                t => {
                    let k = match t {
                        41 => "gso_max_size",
                        40 => "gso_max_segs",
                        59 => "tso_max_size",
                        60 => "tso_max_segs",
                        58 => "gro_max_size",
                        63 => "gso_ipv4_max_size",
                        _ => "gro_ipv4_max_size",
                    };
                    p.put(k, v, format!("{} {} ", k, v));
                }
            }
        }
        for (k, v) in [("parentbus", &l.parentbus), ("parentdev", &l.parentdev)] {
            if let Some(v) = v {
                p.put(k, v.as_str(), format!("{} {} ", k, v));
            }
        }
    }
    if let Some(a) = l.alias.as_ref().filter(|_| link || o.details) {
        p.nl();
        p.put("ifalias", a.as_str(), format!("    alias {}", a));
    }
    if link && o.stats > 0 {
        p.nl();
        put_stats(p, l, o);
    }
    if !l.altnames.is_empty() {
        for n in &l.altnames {
            p.nl();
            p.txt(&format!("    altname {}", n));
        }
        p.obj.insert("altnames".into(), json!(l.altnames));
    }
    p.txt("\n");
}

/// 数 (-h なら 1.23M のように)
fn num(n: u64, o: &Opt) -> String {
    let base: u64 = if o.iec { 1024 } else { 1000 };
    if !o.human || n < base {
        return n.to_string();
    }
    let (mut pow, mut k) = (base, 0);
    while n / base >= pow && k < 5 {
        pow *= base;
        k += 1;
    }
    let v = n / pow;
    let digits = if v < 10 { 2 } else if v < 100 { 1 } else { 0 };
    format!("{:.*}{}{}", digits, n as f64 / pow as f64, ["k", "M", "G", "T", "P", "E"][k], if o.iec { "i" } else { "" })
}

/// print_stats64 (struct rtnl_link_stats64 の順の数)
fn put_stats(p: &mut Pr, l: &Link, o: &Opt) {
    let s = |i: usize| l.stats.get(i).copied().unwrap_or(0);
    let changes = l.carrier_changes.unwrap_or(0) as u64;
    if p.json {
        // -s -s なら、しくじりの内わけも
        let mut rx = json!({ "bytes": s(2), "packets": s(0), "errors": s(4), "dropped": s(6), "over_errors": s(11), "multicast": s(8) });
        let mut tx = json!({ "bytes": s(3), "packets": s(1), "errors": s(5), "dropped": s(7), "carrier_errors": s(17), "collisions": s(9) });
        if o.stats > 1 {
            for (k, i) in [("length_errors", 10), ("crc_errors", 12), ("frame_errors", 13), ("fifo_errors", 14), ("missed_errors", 15)] {
                rx[k] = json!(s(i));
            }
            for (k, i) in [("aborted_errors", 16), ("fifo_errors", 18), ("window_errors", 20), ("heartbeat_errors", 19)] {
                tx[k] = json!(s(i));
            }
            tx["carrier_changes"] = json!(changes);
        }
        for (v, i, k) in [(&mut rx, 21, "compressed"), (&mut tx, 22, "compressed")] {
            if s(i) > 0 {
                v[k] = json!(s(i));
            }
        }
        p.obj.insert("stats64".into(), json!({ "rx": rx, "tx": tx }));
        return;
    }
    let rows = [[s(2), s(0), s(4), s(6), s(15), s(8)], [s(3), s(1), s(5), s(7), s(17), s(9)]];
    let errs = [[0, s(10), s(12), s(13), s(14), s(11)], [0, s(16), s(18), s(20), s(19), changes]];
    // 列の幅は、題と、入る数のうち長いほう (iproute2 は、-h でも -h でない長さで決める)
    let mut w = [10usize, 7, 6, 7, 7, 7];
    for r in rows.iter().chain(if o.stats > 1 { errs.iter() } else { [].iter() }) {
        for (w, v) in w.iter_mut().zip(r) {
            *w = (*w).max(num(*v, o).len());
        }
    }
    let sl = if p.one { "\\" } else { "\n" };
    let heads = [("RX", ["bytes", "packets", "errors", "dropped", "missed", "mcast"], ["length", "crc", "frame", "fifo", "overrun"]), ("TX", ["bytes", "packets", "errors", "dropped", "carrier", "collsns"], ["aborted", "fifo", "window", "heartbt", "transns"])];
    for (k, (name, h, eh)) in heads.iter().enumerate() {
        let cols: Vec<String> = h.iter().zip(w).enumerate().map(|(i, (h, w))| format!("{:>1$}", h, if i == 0 { w - 4 } else { w })).collect();
        p.txt(&format!("{}    {}: {} {:>10}{}    ", if k > 0 { sl } else { "" }, name, cols.join(" "), "", sl));
        for (v, w) in rows[k].iter().zip(w) {
            p.txt(&format!("{:>1$} ", num(*v, o), w));
        }
        if o.stats > 1 {
            let cols: Vec<String> = eh.iter().zip(&w[1..]).map(|(h, w)| format!("{:>1$}", h, w)).collect();
            p.txt(&format!("{}    {} errors:{:>5$} {}{}", sl, name, "", cols.join(" "), sl, w[0].saturating_sub(10)));
            p.txt(&" ".repeat(w[0] + 5));
            for (v, w) in errs[k][1..].iter().zip(&w[1..]) {
                p.txt(&format!("{:>1$} ", num(*v, o), w));
            }
        }
    }
}

fn scope(s: u8) -> String {
    match s {
        0 => "global".into(),
        200 => "site".into(),
        253 => "link".into(),
        254 => "host".into(),
        255 => "nowhere".into(),
        s => s.to_string(),
    }
}

fn scope_of(w: &str) -> Option<u8> {
    [0, 200, 253, 254, 255].into_iter().find(|&s| scope(s) == w).or(if w == "universe" { Some(0) } else { w.parse().ok() })
}

const ADDR_FLAGS: [(u32, &str); 12] = [
    (1, "secondary"),
    (2, "nodad"),
    (4, "optimistic"),
    (8, "dadfailed"),
    (0x10, "home"),
    (0x20, "deprecated"),
    (0x40, "tentative"),
    (0x80, "permanent"),
    (0x100, "mngtmpaddr"),
    (0x200, "noprefixroute"),
    (0x400, "autojoin"),
    (0x800, "stable-privacy"),
];

/// print_addrinfo。one は、行ごとに口の名前をつける (-o と monitor)
fn put_addr(p: &mut Pr, a: &Addr, links: &[Link], o: &Opt, one: bool) {
    if a.gone {
        p.put("deleted", true, "Deleted ".into());
    }
    let local = a.local.to_string();
    if o.brief {
        p.put("local", local.as_str(), local.clone());
        if let Some(q) = a.peer {
            p.put("address", q.to_string(), format!(" peer {}", q));
        }
        p.put("prefixlen", a.prefix, format!("/{} ", a.prefix));
        if let Some(m) = a.metric {
            p.put("metric", m, format!("metric {} ", m));
        }
        return;
    }
    if one {
        let dev = name_of(links, a.index);
        p.put("index", a.index, format!("{}: ", a.index));
        p.put("dev", dev.as_str(), dev.clone());
    }
    let f = if a.family == INET { "inet" } else { "inet6" };
    p.put("family", f, format!("    {} ", f));
    p.put("local", local.as_str(), local.clone());
    if let Some(q) = a.peer {
        p.put("address", q.to_string(), format!(" peer {}", q));
    }
    p.put("prefixlen", a.prefix, format!("/{} ", a.prefix));
    if let Some(m) = a.metric {
        p.put("metric", m, format!("metric {} ", m));
    }
    if let Some(b) = a.brd {
        p.put("broadcast", b.to_string(), format!("brd {} ", b));
    }
    p.put("scope", scope(a.scope), format!("scope {} ", scope(a.scope)));
    let mut left = a.flags;
    for (bit, name) in ADDR_FLAGS {
        let name = if bit == 1 && a.family == INET6 { "temporary" } else { name };
        if bit == rtnl::PERMANENT {
            if a.flags & bit == 0 {
                p.put("dynamic", true, "dynamic ".into());
            }
        } else if a.flags & bit != 0 {
            p.put(name, true, format!("{} ", name));
        }
        left &= !bit;
    }
    if left != 0 {
        p.put("ifa_flags", format!("{:02x}", left), format!("flags {:02x} ", left));
    }
    if let Some(n) = a.proto {
        let n = match n {
            0 => "unspec".to_string(),
            1 => "kernel_lo".into(),
            2 => "kernel_ra".into(),
            3 => "kernel_ll".into(),
            n => n.to_string(),
        };
        let t = if a.proto == Some(0) { String::new() } else { format!("proto {} ", n) };
        p.put("protocol", n, t);
    }
    if let Some(l) = &a.label {
        p.put("label", l.as_str(), l.clone());
    }
    if let Some((valid, pref)) = a.life {
        let sec = |v: u32| if v == u32::MAX { "forever".to_string() } else { format!("{}sec", v) };
        // 期限のすぎた preferred は、負の数で
        let pt = if a.flags & rtnl::DEPRECATED != 0 && pref != u32::MAX { format!("{}sec", pref as i32) } else { sec(pref) };
        p.nl();
        p.put("valid_life_time", valid, format!("       valid_lft {}", sec(valid)));
        p.put("preferred_life_time", pref, format!(" preferred_lft {}", pt));
    }
    p.txt("\n");
}

fn proto(n: u8) -> String {
    match n {
        0 => "unspec",
        1 => "redirect",
        2 => "kernel",
        3 => "boot",
        4 => "static",
        8 => "gated",
        9 => "ra",
        10 => "mrt",
        11 => "zebra",
        12 => "bird",
        13 => "dnrouted",
        14 => "xorp",
        15 => "ntk",
        16 => "dhcp",
        18 => "keepalived",
        42 => "babel",
        99 => "openr",
        186 => "bgp",
        187 => "isis",
        188 => "ospf",
        189 => "rip",
        192 => "eigrp",
        n => return n.to_string(),
    }
    .into()
}

const TYPES: [&str; 12] = ["none", "unicast", "local", "broadcast", "anycast", "multicast", "blackhole", "unreachable", "prohibit", "throw", "nat", "xresolve"];

fn table(t: u32) -> String {
    match t {
        253 => "default".into(),
        254 => "main".into(),
        255 => "local".into(),
        t => t.to_string(),
    }
}

/// ip route の、選ぶもの
#[derive(Default)]
struct Want {
    /// 0 はみな
    table: u32,
    dev: i32,
    proto: Option<u8>,
    scope: Option<u8>,
    typ: Option<u8>,
    via: Option<IpAddr>,
    src: Option<IpAddr>,
    metric: Option<u32>,
    /// root PREFIX (その中のもの) と match PREFIX (それをふくむもの)。ただの PREFIX は両方
    root: Option<(Option<IpAddr>, u8)>,
    matches: Option<(Option<IpAddr>, u8)>,
    /// ip route get の答え
    cloned: bool,
}

impl Want {
    fn takes(&self, r: &Route, single6: bool) -> bool {
        let zero = |f: u8| if f == INET { IpAddr::from([0u8; 4]) } else { IpAddr::from([0u8; 16]) };
        let dst = r.dst.unwrap_or(zero(r.family));
        // IPv6 の表が 1 つだけのカーネルは、種類で local と main を分ける
        let table = if self.table == 0 {
            true
        } else if r.family == INET6 && single6 {
            match self.table {
                rtnl::LOCAL_TABLE => r.typ == rtnl::LOCAL,
                rtnl::MAIN => r.typ != rtnl::LOCAL,
                _ => false,
            }
        } else {
            r.table == self.table
        };
        table
            && (r.flags & rtnl::CLONED != 0) == self.cloned
            && (self.dev == 0 || r.oif == Some(self.dev) || r.hops.iter().any(|h| h.1 == self.dev))
            && self.proto.is_none_or(|p| r.proto == p)
            && self.scope.is_none_or(|s| r.scope == s)
            && self.typ.is_none_or(|t| r.typ == t)
            && self.metric.is_none_or(|m| r.metric.unwrap_or(0) == m)
            && self.via.is_none_or(|g| r.gw == Some(g))
            && self.src.is_none_or(|s| r.prefsrc == Some(s))
            && self.root.is_none_or(|(a, l)| r.dst_len >= l && a.is_none_or(|a| rtnl::inside(&dst, &a, l)))
            && self.matches.is_none_or(|(a, l)| r.dst_len <= l && a.is_none_or(|a| rtnl::inside(&dst, &a, r.dst_len)))
    }
}

/// print_route
fn put_route(p: &mut Pr, r: &Route, links: &[Link], o: &Opt, w: &Want) {
    if r.gone {
        p.put("deleted", true, "Deleted ".into());
    }
    if r.typ != rtnl::UNICAST || o.details {
        let t = TYPES.get(r.typ as usize).map_or(r.typ.to_string(), |t| t.to_string());
        p.put("type", t.as_str(), format!("{} ", t));
    }
    let bits = if r.family == INET { 32 } else { 128 };
    let cidr = |a: Option<IpAddr>, len: u8| match a {
        Some(a) if len == bits => a.to_string(),
        Some(a) => format!("{}/{}", a, len),
        None if len > 0 => format!("0/{}", len),
        None => "default".into(),
    };
    let d = cidr(r.dst, r.dst_len);
    p.put("dst", d.as_str(), format!("{} ", d));
    if r.src.is_some() || r.src_len > 0 {
        let s = cidr(r.src, r.src_len);
        p.put("from", s.as_str(), format!("from {} ", s));
    }
    if let Some(g) = r.gw.filter(|_| w.via.is_none()) {
        p.put("gateway", g.to_string(), format!("via {} ", g));
    }
    if let Some(i) = r.oif.filter(|_| w.dev == 0) {
        let n = name_of(links, i);
        p.put("dev", n.as_str(), format!("dev {} ", n));
    }
    if r.table != 0 && (r.table != rtnl::MAIN || o.details) && w.table == 0 {
        p.put("table", table(r.table), format!("table {} ", table(r.table)));
    }
    if r.flags & rtnl::CLONED == 0 {
        if (r.proto != 3 || o.details) && w.proto.is_none() {
            p.put("protocol", proto(r.proto), format!("proto {} ", proto(r.proto)));
        }
        if (r.scope != 0 || o.details) && w.scope.is_none() {
            p.put("scope", scope(r.scope), format!("scope {} ", scope(r.scope)));
        }
    }
    if let Some(s) = r.prefsrc.filter(|_| w.src.is_none()) {
        p.put("prefsrc", s.to_string(), format!("src {} ", s));
    }
    if let Some(m) = r.metric.filter(|_| w.metric.is_none()) {
        p.put("metric", m, format!("metric {} ", m));
    }
    let fl: Vec<&str> = [(1, "dead"), (4, "onlink"), (2, "pervasive"), (8, "offload"), (0x40, "trap"), (0x100, "notify"), (0x10, "linkdown"), (0x20, "unresolved")]
        .iter()
        .filter(|f| r.flags & f.0 != 0)
        .map(|f| f.1)
        .collect();
    p.put("flags", json!(fl), fl.iter().map(|f| format!("{} ", f)).collect());
    if let Some(u) = r.uid {
        p.put("uid", u, format!("uid {} ", u));
    }
    if r.family == INET && r.flags & rtnl::CLONED != 0 {
        // RTCF_*: 引いた答えのしるし
        let names = [(0x80000000u32, "local"), (0x20000000, "mc"), (0x10000000, "brd"), (0x40000, "redirected"), (0x1000000, "redirect"), (0x10000, "notify")];
        let c: Vec<&str> = names.iter().filter(|f| r.flags & !0xffff & f.0 != 0).map(|f| f.1).collect();
        p.nl();
        p.put("cache", json!(c), if c.is_empty() { "    cache ".into() } else { format!("    cache <{}> ", c.join(",")) });
    }
    let c = |i: usize| r.cache.get(i).copied().unwrap_or(0);
    if c(2) != 0 {
        p.put("expires", c(2) as i32 / 100, format!("expires {}sec ", c(2) as i32 / 100));
    }
    if c(3) != 0 {
        p.put("error", c(3), format!("error {} ", c(3)));
    }
    if o.stats > 0 {
        for (i, k, n) in [(0, "users", 1), (4, "used", 1), (1, "age", 100)] {
            if c(i) != 0 {
                p.put(k, c(i) / n, format!("{} {}{} ", k, c(i) / n, if n > 1 { "sec" } else { "" }));
            }
        }
    }
    let names = ["", "lock", "mtu", "window", "rtt", "rttvar", "ssthresh", "cwnd", "advmss", "reordering", "hoplimit", "initcwnd", "features", "rto_min", "initrwnd", "quickack"];
    let mut ms = Map::new();
    let lock = r.metrics.iter().find(|m| m.0 == 1).map_or(0, |m| m.1);
    for &(k, v) in r.metrics.iter().filter(|m| m.0 > 1 && !(m.0 == 10 && m.1 == u32::MAX)) {
        let n = names.get(k as usize).map_or(format!("metric {}", k), |n| n.to_string());
        let v = v / match k {
            4 => 8,
            5 => 4,
            _ => 1,
        };
        let t = if matches!(k, 4 | 5 | 13) { if v >= 1000 { format!("{}s", v as f64 / 1e3) } else { format!("{}ms", v) } } else { v.to_string() };
        p.txt(&format!("{} {}{} ", n, if lock & (1 << k) != 0 { "lock " } else { "" }, t));
        ms.insert(n, json!(v));
    }
    if !r.metrics.is_empty() {
        p.obj.insert("metrics".into(), json!([ms]));
    }
    if let Some(x) = r.pref {
        let x = match x {
            0 => "medium",
            1 => "high",
            3 => "low",
            _ => "invalid",
        };
        p.put("pref", x, format!("pref {}", x));
    }
    if !r.hops.is_empty() {
        let mut v = Vec::new();
        for (g, i, n) in &r.hops {
            let dev = name_of(links, *i);
            p.nl();
            p.txt("\tnexthop ");
            let mut h = json!({ "dev": dev, "weight": n, "flags": [] });
            if let Some(g) = g {
                p.txt(&format!("via {} ", g));
                h["gateway"] = json!(g.to_string());
            }
            p.txt(&format!("dev {} weight {} ", dev, n));
            v.push(h);
        }
        p.obj.insert("nexthops".into(), json!(v));
    }
    p.txt("\n");
}

/// print_neigh。dev は、口を選んだので口の名前を出さない
fn put_neigh(p: &mut Pr, n: &Neigh, links: &[Link], o: &Opt, dev: bool) {
    if n.gone {
        p.put("deleted", true, "Deleted ".into());
    }
    let (dst, name, m) = (n.dst.map(|d| d.to_string()).unwrap_or_default(), name_of(links, n.index), mac(&n.mac));
    if o.brief {
        p.put("dst", dst.as_str(), format!("{:<39} ", dst));
        if !dev {
            p.put("dev", name.as_str(), format!("{:<16} ", name));
        }
        if !m.is_empty() {
            p.put("lladdr", m.as_str(), m.clone());
        }
        return p.txt("\n");
    }
    p.put("dst", dst.as_str(), format!("{} ", dst));
    if !dev {
        p.put("dev", name.as_str(), format!("dev {} ", name));
    }
    if !m.is_empty() {
        p.put("lladdr", m.as_str(), format!("lladdr {} ", m));
    }
    for (bit, k) in [(0x80, "router"), (8, "proxy"), (0x10, "extern_learn"), (0x20, "offload")] {
        if n.flags & bit != 0 {
            p.put(k, Value::Null, format!("{} ", k));
        }
    }
    if o.stats > 0 {
        let c = |i: usize| n.cache.get(i).copied().unwrap_or(0);
        if n.cache.len() >= 4 {
            if c(3) != 0 {
                p.put("refcnt", c(3), format!(" ref {}", c(3)));
            }
            p.put("used", c(1) / 100, format!(" used {}", c(1) / 100));
            p.put("confirmed", c(0) / 100, format!("/{}", c(0) / 100));
            p.put("updated", c(2) / 100, format!("/{}", c(2) / 100));
        }
        if let Some(v) = n.probes {
            p.put("probes", v, format!("probes {} ", v));
        }
    }
    let st: Vec<&str> = rtnl::NEIGH_STATES.iter().filter(|s| n.state & s.0 != 0).map(|s| s.1).collect();
    if !st.is_empty() {
        p.put("state", json!(st), st.iter().map(|s| format!("{} ", s)).collect());
    }
    p.txt("\n");
}

// ---- 打ったものを読む ----

/// ことばの並びを前から読む (dev IF のような、次のことばが要るもの)
struct Words<'a> {
    w: &'a [&'a str],
    i: usize,
}

impl<'a> Words<'a> {
    fn new(w: &'a [&'a str]) -> Words<'a> {
        Words { w, i: 0 }
    }

    fn next(&mut self) -> Option<&'a str> {
        self.i += 1;
        self.w.get(self.i - 1).copied()
    }

    fn val(&mut self, what: &str) -> Result<&'a str, i32> {
        self.next().ok_or_else(|| {
            eprintln!("Command line is not complete. Try option \"help\"");
            say(255, format!("{} needs a value", what))
        })
    }

    fn num<T: std::str::FromStr>(&mut self, what: &str) -> Result<T, i32> {
        let v = self.val(what)?;
        v.parse().map_err(|_| wrong(what, v))
    }
}

fn wrong(what: &str, v: &str) -> i32 {
    eprintln!("Error: argument \"{}\" is wrong: invalid {} value", v, what);
    255
}

fn dev_index(links: &[Link], name: &str) -> Result<i32, i32> {
    links.iter().find(|l| l.name == name || l.altnames.iter().any(|a| a == name)).map(|l| l.index).ok_or_else(|| {
        eprintln!("Cannot find device \"{}\"", name);
        1
    })
}

fn want(family: u8) -> &'static str {
    match family {
        INET => "inet",
        INET6 => "inet6",
        _ => "any valid",
    }
}

/// 10.0.0.0/8、10/8、1.2.3.4、fe80::1/64、default。(番地 (default は None)、長さ、長さを書いたか)
fn prefix(s: &str, family: u8) -> Result<(Option<IpAddr>, u8, bool), i32> {
    if matches!(s, "default" | "any" | "all") {
        return Ok((None, 0, false));
    }
    let bad = || {
        eprintln!("Error: {} prefix is expected rather than \"{}\".", want(family), s);
        1
    };
    let (a, l) = s.split_once('/').map_or((s, None), |(a, l)| (a, Some(l)));
    let ip: IpAddr = match a.parse() {
        Ok(a) => a,
        // 10/8 のような短い書きかた
        Err(_) => {
            let p: Vec<u8> = a.split('.').map(|x| x.parse().ok()).collect::<Option<_>>().filter(|p: &Vec<u8>| p.len() < 4).ok_or_else(bad)?;
            let mut o = [0u8; 4];
            o[..p.len()].copy_from_slice(&p);
            IpAddr::from(o)
        }
    };
    if family != 0 && rtnl::family(&ip) != family && family != libc::AF_PACKET as u8 {
        return Err(bad());
    }
    let max = if ip.is_ipv4() { 32 } else { 128 };
    let len = match l {
        Some(l) => l.parse().ok().filter(|&l: &u8| l <= max).ok_or_else(bad)?,
        None => max,
    };
    Ok((Some(ip), len, l.is_some()))
}

fn plain(s: &str, family: u8) -> Result<IpAddr, i32> {
    s.parse::<IpAddr>().ok().filter(|a| family == 0 || rtnl::family(a) == family).ok_or_else(|| {
        eprintln!("Error: {} address is expected rather than \"{}\".", want(family), s);
        1
    })
}

/// 命令のことば (名前のはじめだけでも。iproute2 の並びの順)
fn verb<'a>(w: Option<&&str>, all: &[&'a str]) -> Option<&'a str> {
    match w {
        None => Some("show"),
        Some(w) => all.iter().find(|v| v.starts_with(*w)).copied(),
    }
}

fn no_verb(obj: &str, w: &str) -> i32 {
    say(255, format!("command {:?} is unknown, try \"ip {} help\"", w, obj))
}

// ---- addr ----

fn addr(nl: &mut Nl, a: &[&str], o: &Opt) -> R {
    let v = verb(a.first(), &["add", "change", "chg", "replace", "delete", "show", "lst", "list", "flush", "save", "restore"]);
    match v {
        None => Err(no_verb("address", a[0])),
        Some("show" | "lst" | "list") => addr_show(nl, a.get(1..).unwrap_or(&[]), o),
        Some("flush") => addr_flush(nl, &a[1..], o),
        Some(v @ ("save" | "restore")) => Err(say(1, format!("addr {}: aios does not have this", v))),
        Some(v) => addr_change(nl, v, &a[1..], o),
    }
}

/// 番地の選びかた (show と flush)
struct Pick {
    family: u8,
    dev: i32,
    up: bool,
    down: bool,
    scope: Option<u8>,
    to: Option<(Option<IpAddr>, u8)>,
    label: Option<String>,
    /// (しるし、あるものか)
    flags: Vec<(u32, bool)>,
    any: bool,
}

impl Pick {
    fn read(nl: &mut Nl, a: &[&str], o: &Opt) -> Result<Pick, i32> {
        let mut k = Pick { family: o.family, dev: 0, up: false, down: false, scope: None, to: None, label: None, flags: vec![], any: !a.is_empty() };
        let mut w = Words::new(a);
        while let Some(x) = w.next() {
            let (neg, f) = x.strip_prefix('-').map_or((false, x), |f| (true, f));
            match x {
                "to" => {
                    let (a, l, _) = prefix(w.val("to")?, o.family)?;
                    k.family = a.map_or(k.family, |a| rtnl::family(&a));
                    k.to = Some((a, l));
                }
                "scope" => {
                    let s = w.val("scope")?;
                    k.scope = if s == "all" { None } else { Some(scope_of(s).ok_or_else(|| wrong("scope", s))?) };
                }
                "up" => k.up = true,
                "down" => k.down = true,
                "label" => k.label = Some(w.val("label")?.into()),
                "group" | "master" | "vrf" | "type" | "proto" => {
                    return Err(say(1, format!("addr show {}: aios does not have this", x)));
                }
                "nomaster" | "novf" => {}
                "dynamic" => k.flags.push((rtnl::PERMANENT, false)),
                "permanent" => k.flags.push((rtnl::PERMANENT, true)),
                "primary" => k.flags.push((1, false)),
                "temporary" => k.flags.push((1, true)),
                _ if ADDR_FLAGS.iter().any(|y| y.1 == f) => k.flags.push((ADDR_FLAGS.iter().find(|y| y.1 == f).unwrap().0, !neg)),
                _ => {
                    let n = if x == "dev" { w.val("dev")? } else { x };
                    let links = nl.links().map_err(dumped)?;
                    k.dev = links.iter().find(|l| l.name == n || l.altnames.iter().any(|a| a == n)).map(|l| l.index).ok_or_else(|| {
                        eprintln!("Device \"{}\" does not exist.", n);
                        1
                    })?;
                }
            }
        }
        Ok(k)
    }

    fn addr(&self, a: &Addr) -> bool {
        (self.dev == 0 || a.index == self.dev)
            && (self.family == 0 || a.family == self.family)
            && self.scope.is_none_or(|s| a.scope == s)
            && self.to.is_none_or(|(n, l)| n.is_none_or(|n| rtnl::inside(&a.local, &n, l)))
            && self.label.as_ref().is_none_or(|l| a.label.as_ref() == Some(l) || a.label.as_ref().is_some_and(|x| l.strip_suffix('*').is_some_and(|p| x.starts_with(p))))
            && self.flags.iter().all(|f| (a.flags & f.0 != 0) == f.1)
    }

    fn link(&self, l: &Link) -> bool {
        (self.dev == 0 || l.index == self.dev) && !(self.up && l.flags & rtnl::UP == 0) && !(self.down && l.flags & rtnl::UP != 0)
    }

    /// 番地で選んでいるか (そのときは、当たる番地のない口は出さない)
    fn by_addr(&self) -> bool {
        self.family != 0 || self.scope.is_some() || self.to.is_some() || self.label.is_some() || !self.flags.is_empty()
    }
}

fn addr_show(nl: &mut Nl, a: &[&str], o: &Opt) -> R {
    let k = Pick::read(nl, a, o)?;
    let links = nl.links().map_err(dumped)?;
    let packet = o.family == libc::AF_PACKET as u8;
    let addrs = if packet { vec![] } else { nl.addrs(k.family).map_err(dumped)? };
    let mut out = Vec::new();
    for l in links.iter().filter(|l| k.link(l)) {
        let mine: Vec<&Addr> = addrs.iter().filter(|x| x.index == l.index && k.addr(x)).collect();
        if k.by_addr() && !packet && mine.is_empty() {
            continue;
        }
        let mut p = Pr::new(o);
        if o.brief || !o.one || packet {
            put_link(&mut p, l, &links, &Opt { family: k.family, ..o.clone() }, false);
        }
        let mut info = Vec::new();
        for x in mine {
            let mut q = Pr::new(o);
            put_addr(&mut q, x, &links, o, o.one);
            p.txt(&q.text);
            info.push(Value::Object(q.obj));
        }
        if !packet {
            p.obj.insert("addr_info".into(), json!(info));
            if o.brief {
                p.txt("\n");
            }
            if o.stats > 0 && !o.brief && !o.one {
                put_stats(&mut p, l, o);
                p.txt("\n");
            }
        }
        emit(p, &mut out);
    }
    show(out, o);
    Ok(())
}

fn addr_change(nl: &mut Nl, v: &str, a: &[&str], o: &Opt) -> R {
    let (mut local, mut len, mut given, mut peer, mut brd, mut label, mut dev, mut sc) = (None, 0, false, None, None, None, None, None);
    let (mut flags, mut metric, mut valid, mut pref) = (0u32, None, None, None);
    let forever = |s: &str| if s == "forever" { Some(u32::MAX) } else { s.trim_end_matches("sec").parse().ok() };
    let mut w = Words::new(a);
    while let Some(x) = w.next() {
        match x {
            "peer" | "remote" => peer = Some(prefix(w.val(x)?, o.family)?),
            "broadcast" | "brd" => brd = Some(w.val(x)?.to_string()),
            "scope" => {
                let s = w.val("scope")?;
                sc = Some(scope_of(s).ok_or_else(|| wrong("scope", s))?);
            }
            "dev" => dev = Some(w.val("dev")?.to_string()),
            "label" => label = Some(w.val("label")?.to_string()),
            "metric" | "priority" | "preference" => metric = Some(w.num::<u32>("metric")?),
            "valid_lft" => {
                let s = w.val(x)?;
                valid = Some(forever(s).ok_or_else(|| wrong(x, s))?);
            }
            "preferred_lft" => {
                let s = w.val(x)?;
                pref = Some(forever(s).ok_or_else(|| wrong(x, s))?);
            }
            "anycast" | "proto" => return Err(say(1, format!("addr {} {}: aios does not have this", v, x))),
            "nodad" | "home" | "mngtmpaddr" | "noprefixroute" | "autojoin" | "optimistic" => flags |= ADDR_FLAGS.iter().find(|f| f.1 == x).unwrap().0,
            _ => {
                let s = if x == "local" { w.val(x)? } else { x };
                if local.is_some() {
                    return Err(say(255, format!("{:?}: a second address? (ip addr {} ADDR/LEN dev IF)", s, v)));
                }
                let (ip, l, g) = prefix(s, o.family)?;
                (local, len, given) = (Some(ip.ok_or_else(|| wrong("address", s))?), l, g);
            }
        }
    }
    let Some(dev) = dev else {
        eprintln!("Not enough information: \"dev\" argument is required.");
        return Err(1);
    };
    let links = nl.links().map_err(dumped)?;
    let index = dev_index(&links, &dev)?;
    let del = v == "delete";
    let Some(ip) = local else { return Err(say(255, format!("addr {}: which address? ip addr {} ADDR/LEN dev {}", v, v, dev))) };
    if del && !given {
        // iproute2 も、長さがなければ、その番地のどの長さのものも消す
        len = 0;
    }
    if let Some((_, l, true)) = peer {
        len = l;
    }
    // scope は、127.* と ::1 なら host (iproute2 の default_scope)
    let sc = sc.unwrap_or(if !del && ip.is_loopback() && ip.is_ipv4() { 254 } else { 0 });
    let mut b = vec![rtnl::family(&ip), len, flags as u8, sc];
    b.extend_from_slice(&index.to_ne_bytes());
    rtnl::attr(&mut b, 2, &rtnl::ip_bytes(&ip));
    if !(del && !given) {
        rtnl::attr(&mut b, 1, &rtnl::ip_bytes(&peer.and_then(|p| p.0).unwrap_or(ip)));
    }
    if let (Some(s), IpAddr::V4(v4)) = (&brd, ip) {
        let host = u32::MAX.checked_shr(len as u32).unwrap_or(0);
        let x = match s.as_str() {
            "+" => IpAddr::from((u32::from(v4) | host).to_be_bytes()),
            "-" => IpAddr::from((u32::from(v4) & !host).to_be_bytes()),
            s => plain(s, INET)?,
        };
        rtnl::attr(&mut b, 4, &rtnl::ip_bytes(&x));
    }
    if let Some(l) = &label {
        rtnl::attr(&mut b, 3, format!("{}\0", l).as_bytes());
    }
    if let Some(m) = metric {
        rtnl::attr(&mut b, 9, &m.to_ne_bytes());
    }
    if flags > 0xff {
        rtnl::attr(&mut b, 8, &flags.to_ne_bytes());
    }
    if valid.is_some() || pref.is_some() {
        let (v, p) = (valid.unwrap_or(u32::MAX), pref.unwrap_or(u32::MAX));
        if v < p {
            return Err(say(1, "preferred_lft is greater than valid_lft"));
        }
        let mut c = p.to_ne_bytes().to_vec();
        c.extend_from_slice(&v.to_ne_bytes());
        c.extend_from_slice(&[0; 8]);
        rtnl::attr(&mut b, 6, &c);
    }
    let fl = match v {
        "add" => rtnl::CREATE | rtnl::EXCL,
        "replace" => rtnl::CREATE | rtnl::REPLACE,
        "change" | "chg" => rtnl::REPLACE,
        _ => 0,
    };
    nl.call(if del { rtnl::DELADDR } else { rtnl::NEWADDR }, fl, &b).map_err(|e| answer(e, "changes only the addresses of eth0 (up to 8), without a peer"))?;
    if del {
        gone(nl, index, &dev);
    }
    Ok(())
}

/// IPv4 の番地がなくなったら、DHCP も止まっている: もどしかたを知らせる (だまって消えると、つながらないわけがわからない)
fn gone(nl: &mut Nl, index: i32, dev: &str) {
    let lo = nl.links().is_ok_and(|l| l.iter().any(|l| l.index == index && l.flags & rtnl::LOOPBACK != 0));
    if !lo && std::path::Path::new("/proc/bkl").exists() && nl.addrs(INET).is_ok_and(|v| !v.iter().any(|a| a.index == index)) {
        eprintln!("ip: {} has no IPv4 address now, and DHCP is off. Back to DHCP: networkctl reconfigure {}", dev, dev);
    }
}

fn addr_flush(nl: &mut Nl, a: &[&str], o: &Opt) -> R {
    let k = Pick::read(nl, a, o)?;
    if !k.any {
        eprintln!("Flush requires arguments.");
        return Err(1);
    }
    let links = nl.links().map_err(dumped)?;
    let mut had = Vec::new();
    // primary を消すと、同じ網の secondary も消える。残っているものがなくなるまで (iproute2 と同じ)
    for _ in 0..10 {
        let v: Vec<Addr> = nl.addrs(k.family).map_err(dumped)?.into_iter().filter(|x| k.addr(x)).collect();
        if v.is_empty() {
            break;
        }
        for x in &v {
            if x.family == INET && !had.contains(&x.index) {
                had.push(x.index);
            }
            match nl.call(rtnl::DELADDR, 0, &x.raw) {
                Ok(_) => {}
                Err(e) if e.errno == libc::EADDRNOTAVAIL => {}
                Err(e) => return Err(answer(e, "changes only the addresses of eth0")),
            }
        }
    }
    for i in had {
        gone(nl, i, &name_of(&links, i));
    }
    Ok(())
}

// ---- link ----

fn link(nl: &mut Nl, a: &[&str], o: &Opt) -> R {
    let v = verb(a.first(), &["add", "set", "change", "replace", "delete", "show", "lst", "list", "xstats", "afstats", "property"]);
    match v {
        None => Err(no_verb("link", a[0])),
        Some("show" | "lst" | "list") => {
            let k = Pick::read(nl, a.get(1..).unwrap_or(&[]), o)?;
            let links = nl.links().map_err(dumped)?;
            let mut out = Vec::new();
            // ip link は -4 や -6 でも MAC を出す
            let o2 = Opt { family: 0, ..o.clone() };
            for l in links.iter().filter(|l| k.link(l)) {
                let mut p = Pr::new(o);
                put_link(&mut p, l, &links, &o2, true);
                emit(p, &mut out);
            }
            show(out, o);
            Ok(())
        }
        Some("set" | "change") => link_set(nl, &a[1..]),
        Some(v) => Err(say(1, format!("link {}: aios has no virtual interfaces (bridge, veth, vlan, dummy, tun). A program apart from the network: aibox --no-net CMD", v))),
    }
}

fn link_set(nl: &mut Nl, a: &[&str]) -> R {
    let (mut dev, mut up) = (None, None);
    let mut w = Words::new(a);
    while let Some(x) = w.next() {
        match x {
            "up" => up = Some(true),
            "down" => up = Some(false),
            "dev" => dev = Some(w.val("dev")?),
            _ if dev.is_none() => dev = Some(x),
            _ => return Err(say(1, format!("link set {}: aios can only bring lo up and down (under aibox --no-net); eth0 stays as the driver made it", x))),
        }
    }
    let Some(dev) = dev else {
        eprintln!("Not enough information: \"dev\" argument is required.");
        return Err(1);
    };
    let index = dev_index(&nl.links().map_err(dumped)?, dev)?;
    let Some(up) = up else { return Ok(()) };
    let mut b = vec![0u8; 4];
    b.extend_from_slice(&index.to_ne_bytes());
    b.extend_from_slice(&(up as u32).to_ne_bytes());
    b.extend_from_slice(&1u32.to_ne_bytes());
    nl.call(rtnl::NEWLINK, 0, &b).map_err(|e| answer(e, "keeps its interface up. To stop the traffic: a firewall (nft), or ip addr flush dev IF"))?;
    Ok(())
}

// ---- route ----

fn route(nl: &mut Nl, a: &[&str], o: &Opt) -> R {
    let v = verb(a.first(), &["list", "show", "lst", "get", "add", "change", "chg", "replace", "prepend", "append", "test", "delete", "flush", "save", "restore", "showdump"]);
    match v {
        None => Err(no_verb("route", a[0])),
        Some("list" | "show" | "lst") => route_show(nl, a.get(1..).unwrap_or(&[]), o),
        Some("get") => route_get(nl, &a[1..], o),
        Some("flush") => {
            if a.len() < 2 {
                eprintln!("\"ip route flush\" requires arguments.");
                return Err(1);
            }
            let (family, k) = route_pick(nl, &a[1..], o)?;
            let mut n = 0;
            for r in nl.routes(family).map_err(dumped)?.iter().filter(|r| k.takes(r, false)) {
                match nl.call(rtnl::DELROUTE, 0, &r.raw) {
                    Ok(_) => n += 1,
                    Err(e) if e.errno == libc::ESRCH => {}
                    Err(e) => return Err(answer(e, ONLY_GW)),
                }
            }
            if n == 0 {
                println!("Nothing to flush.");
            }
            Ok(())
        }
        Some(v @ ("save" | "restore" | "showdump" | "test")) => Err(say(1, format!("route {}: aios does not have this", v))),
        Some(v) => route_change(nl, v, &a[1..], o),
    }
}

const ONLY_GW: &str = "changes only the routes through a gateway on eth0 (default or PREFIX via GATEWAY); the others come from the addresses";

/// (聞く family、選ぶもの)
fn route_pick(nl: &mut Nl, a: &[&str], o: &Opt) -> Result<(u8, Want), i32> {
    let mut k = Want { table: rtnl::MAIN, ..Want::default() };
    let mut family = o.family;
    let mut w = Words::new(a);
    let mut dev = None;
    while let Some(x) = w.next() {
        match x {
            "table" => {
                let t = w.val("table")?;
                k.table = match t {
                    "all" => 0,
                    "main" => rtnl::MAIN,
                    "local" => rtnl::LOCAL_TABLE,
                    "default" => 253,
                    "cache" => {
                        k.cloned = true;
                        k.table
                    }
                    t => t.parse().map_err(|_| wrong("table", t))?,
                };
            }
            "cache" | "cached" | "cloned" => k.cloned = true,
            "dev" | "oif" => dev = Some(w.val("dev")?),
            "proto" | "protocol" => {
                let s = w.val("proto")?;
                k.proto = if s == "all" { None } else { Some((0..=255).find(|&n| proto(n) == s).ok_or_else(|| wrong("proto", s))?) };
            }
            "scope" => {
                let s = w.val("scope")?;
                k.scope = if s == "all" { None } else { Some(scope_of(s).ok_or_else(|| wrong("scope", s))?) };
            }
            "type" => {
                let s = w.val("type")?;
                k.typ = Some(TYPES.iter().position(|t| *t == s).ok_or_else(|| wrong("type", s))? as u8);
            }
            "metric" | "priority" | "preference" => k.metric = Some(w.num("metric")?),
            "via" => k.via = Some(plain(w.val("via")?, 0)?),
            "src" => k.src = Some(plain(w.val("src")?, 0)?),
            "vrf" | "tos" | "dsfield" | "iif" | "mark" | "realms" | "from" => return Err(say(1, format!("route show {}: aios does not have this", x))),
            _ => {
                let x = if x == "to" { w.val("to")? } else { x };
                let (root, matches) = (x == "root", x == "match");
                let p = if root || matches || x == "exact" { w.val(x)? } else { x };
                let (a, l, _) = prefix(p, o.family)?;
                if let Some(a) = a {
                    family = rtnl::family(&a);
                }
                if !matches {
                    k.root = Some((a, l));
                }
                if !root {
                    k.matches = Some((a, l));
                }
            }
        }
    }
    if let Some(d) = dev {
        k.dev = dev_index(&nl.links().map_err(dumped)?, d)?;
    }
    // iproute2: 表を選んでいれば IPv4、table all なら両方
    if family == 0 && k.table != 0 {
        family = INET;
    }
    Ok((family, k))
}

fn route_show(nl: &mut Nl, a: &[&str], o: &Opt) -> R {
    let (family, k) = route_pick(nl, a, o)?;
    let links = nl.links().map_err(dumped)?;
    let mut all = nl.routes(family).map_err(dumped)?;
    if family == 0 && !all.iter().any(|r| r.family == INET6) {
        // aios の AF_UNSPEC は IPv4 だけ (IP_MULTIPLE_TABLES のない Linux と同じ)。table all なら、IPv6 も
        all.extend(nl.routes(INET6).unwrap_or_default());
    }
    let single6 = !all.iter().any(|r| r.family == INET6 && r.table != rtnl::MAIN);
    let mut out = Vec::new();
    for r in all.iter().filter(|r| k.takes(r, single6)) {
        let mut p = Pr::new(o);
        put_route(&mut p, r, &links, o, &k);
        emit(p, &mut out);
    }
    show(out, o);
    Ok(())
}

fn route_get(nl: &mut Nl, a: &[&str], o: &Opt) -> R {
    let links = nl.links().map_err(dumped)?;
    let (mut dst, mut from, mut oif, mut fibmatch) = (None, None, 0, false);
    let mut w = Words::new(a);
    while let Some(x) = w.next() {
        match x {
            "from" => from = Some(plain(w.val("from")?, o.family)?),
            "oif" | "dev" => oif = dev_index(&links, w.val(x)?)?,
            "fibmatch" => fibmatch = true,
            "iif" | "mark" | "vrf" | "tos" | "dsfield" | "uid" | "ipproto" | "sport" | "dport" | "notify" | "connected" => return Err(say(1, format!("route get {}: aios does not have this", x))),
            x => {
                let x = if x == "to" { w.val("to")? } else { x };
                let (a, l, _) = prefix(x, o.family)?;
                let a = a.ok_or_else(|| wrong("address", x))?;
                if l != if a.is_ipv4() { 32 } else { 128 } {
                    eprintln!("Warning: /{} as prefix is invalid, only /32 (or none) is supported.", l);
                }
                dst = Some(a);
            }
        }
    }
    let Some(dst) = dst else {
        eprintln!("need at least a destination address");
        return Err(255);
    };
    let r = nl.route_to(&rtnl::Ask { dst, from, oif, fibmatch }).map_err(|e| {
        if e.errno == libc::ENETUNREACH {
            let six = dst.is_ipv6();
            eprintln!("ip: no route to {}{}", dst, if six { " (IPv6 needs a router that gives an address: ip -6 route)" } else { ": there is no default route (aios net)" });
        }
        answer(e, "")
    })?;
    let mut p = Pr::new(o);
    put_route(&mut p, &r, &links, o, &Want { cloned: true, ..Want::default() });
    let mut out = Vec::new();
    emit(p, &mut out);
    show(out, o);
    Ok(())
}

fn route_change(nl: &mut Nl, v: &str, a: &[&str], o: &Opt) -> R {
    let del = v == "delete";
    let (mut dst, mut gw, mut dev, mut src, mut metric) = (None, None, None, None, None);
    let (mut pr, mut sc, mut typ, mut tb, mut fl) = (None, None, 0u8, None, 0u32);
    let mut metrics = Vec::new();
    let mut w = Words::new(a);
    while let Some(x) = w.next() {
        match x {
            "via" => {
                let s = w.val("via")?;
                gw = Some(plain(if matches!(s, "inet" | "inet6") { w.val("via")? } else { s }, 0)?);
            }
            "dev" | "oif" => dev = Some(w.val("dev")?),
            "src" => src = Some(plain(w.val("src")?, o.family)?),
            "metric" | "priority" | "preference" => metric = Some(w.num::<u32>("metric")?),
            "proto" | "protocol" => {
                let s = w.val("proto")?;
                pr = Some((0..=255).find(|&n| proto(n) == s).ok_or_else(|| wrong("proto", s))?);
            }
            "scope" => {
                let s = w.val("scope")?;
                sc = Some(scope_of(s).ok_or_else(|| wrong("scope", s))?);
            }
            "table" => {
                let s = w.val("table")?;
                tb = Some((0..=255u32).find(|&t| table(t) == s).ok_or_else(|| wrong("table", s))?);
            }
            "onlink" => fl |= 4,
            "mtu" | "advmss" | "window" | "hoplimit" => {
                let n = w.num::<u32>(x)?;
                rtnl::attr(&mut metrics, [("mtu", 2), ("window", 3), ("advmss", 8), ("hoplimit", 10)].iter().find(|m| m.0 == x).unwrap().1, &n.to_ne_bytes());
            }
            "nexthop" | "nhid" | "encap" | "realms" | "tos" | "vrf" | "congctl" | "expires" | "pref" | "from" => return Err(say(1, format!("route {} {}: aios does not have this", v, x))),
            _ if TYPES[1..].contains(&x) => typ = TYPES.iter().position(|t| *t == x).unwrap() as u8,
            _ => {
                let s = if x == "to" { w.val("to")? } else { x };
                if dst.is_some() {
                    return Err(say(255, format!("{:?}: what is it? (ip route {} PREFIX via GATEWAY)", s, v)));
                }
                dst = Some(prefix(s, o.family)?);
            }
        }
    }
    let Some((ip, len, _)) = dst else { return Err(say(255, format!("route {}: which route? ip route {} default via GATEWAY", v, v))) };
    let family = ip.or(gw).or(src).map_or(if o.family == 0 { INET } else { o.family }, |a| rtnl::family(&a));
    if typ == 0 && !del {
        typ = rtnl::UNICAST;
    }
    let sc = sc.unwrap_or(match typ {
        2 | 10 => 254,
        3..=5 => 253,
        0 | 1 if gw.is_none() => if del { 255 } else { 253 },
        _ if del => 255,
        _ => 0,
    });
    let tb = tb.unwrap_or(if typ == rtnl::LOCAL { rtnl::LOCAL_TABLE } else { rtnl::MAIN });
    let mut b = vec![family, len, 0, 0, tb as u8, pr.unwrap_or(if del { 0 } else { 3 }), sc, typ];
    b.extend_from_slice(&fl.to_ne_bytes());
    if let Some(ip) = ip {
        rtnl::attr(&mut b, 1, &rtnl::ip_bytes(&ip));
    }
    if let Some(g) = gw {
        rtnl::attr(&mut b, 5, &rtnl::ip_bytes(&g));
    }
    if let Some(d) = dev {
        rtnl::attr(&mut b, 4, &dev_index(&nl.links().map_err(dumped)?, d)?.to_ne_bytes());
    }
    if let Some(s) = src {
        rtnl::attr(&mut b, 7, &rtnl::ip_bytes(&s));
    }
    if let Some(m) = metric {
        rtnl::attr(&mut b, 6, &m.to_ne_bytes());
    }
    if !metrics.is_empty() {
        rtnl::attr(&mut b, 8, &metrics);
    }
    let flags = match v {
        "add" => rtnl::CREATE | rtnl::EXCL,
        "replace" => rtnl::CREATE | rtnl::REPLACE,
        "change" | "chg" => rtnl::REPLACE,
        "append" => rtnl::CREATE | rtnl::APPEND,
        "prepend" => rtnl::CREATE,
        _ => 0,
    };
    nl.call(if del { rtnl::DELROUTE } else { rtnl::NEWROUTE }, flags, &b).map_err(|e| answer(e, ONLY_GW))?;
    Ok(())
}

// ---- neigh ----

fn neigh(nl: &mut Nl, a: &[&str], o: &Opt) -> R {
    let v = verb(a.first(), &["add", "change", "chg", "replace", "delete", "get", "show", "lst", "list", "flush"]);
    let get = v == Some("get");
    match v {
        None => return Err(no_verb("neigh", a[0])),
        Some("show" | "lst" | "list" | "get") => {}
        Some(v) => return Err(say(2, format!("neigh {}: aios does not change this table: ARP and NDP fill it, and an entry that does not answer goes away by itself", v))),
    }
    let links = nl.links().map_err(dumped)?;
    let (mut dev, mut to, mut nud) = (0, None, 0xffu16 & !rtnl::NOARP);
    let mut w = Words::new(a.get(1..).unwrap_or(&[]));
    while let Some(x) = w.next() {
        match x {
            "dev" => dev = dev_index(&links, w.val("dev")?)?,
            "nud" => {
                let s = w.val("nud")?;
                nud = match rtnl::NEIGH_STATES.iter().find(|n| n.1.eq_ignore_ascii_case(s)) {
                    Some(n) => n.0,
                    None if s == "all" => 0xffff,
                    None => return Err(wrong("nud state", s)),
                };
            }
            "unused" | "proxy" | "router" | "vrf" | "master" | "nomaster" | "protocol" => return Err(say(1, format!("neigh show {}: aios does not have this", x))),
            _ => to = Some(prefix(if x == "to" { w.val("to")? } else { x }, o.family)?),
        }
    }
    let mut out = Vec::new();
    let mut n = 0;
    for x in nl.neighs(o.family).map_err(dumped)? {
        let hit = to.as_ref().is_none_or(|(a, l, _)| a.is_none_or(|a| x.dst.is_some_and(|d| rtnl::inside(&d, &a, *l))));
        if (dev != 0 && x.index != dev) || !hit || x.state & nud == 0 {
            continue;
        }
        n += 1;
        let mut p = Pr::new(o);
        put_neigh(&mut p, &x, &links, o, dev != 0);
        emit(p, &mut out);
    }
    show(out, o);
    if get && n == 0 {
        eprintln!("RTNETLINK answers: {}", rtnl::errno_text(libc::ENOENT));
        return Err(2);
    }
    Ok(())
}

// ---- maddr ----

fn maddr(nl: &mut Nl, a: &[&str], o: &Opt) -> R {
    let v = verb(a.first(), &["add", "delete", "show", "lst", "list"]);
    let mut dev = 0;
    match v {
        None => return Err(no_verb("maddr", a[0])),
        Some("add" | "delete") => return Err(say(1, "maddr: aios does not join groups by hand; a program joins with IP_ADD_MEMBERSHIP")),
        _ => {}
    }
    let links = nl.links().map_err(dumped)?;
    if let Some(d) = a.get(1..).unwrap_or(&[]).iter().rfind(|w| **w != "dev") {
        dev = dev_index(&links, d)?;
    }
    // (口、family の名前、番地、使っている数)
    let mut v = Vec::new();
    for (f, name) in [(libc::AF_PACKET as u8, "link"), (INET, "inet"), (INET6, "inet6")] {
        if o.family != 0 && o.family != f {
            continue;
        }
        for m in nl.dump(rtnl::GETMULTICAST, f).unwrap_or_default() {
            if m.body.len() < 8 {
                continue;
            }
            let at = Attrs::parse(&m.body[8..]);
            let x = at.get(7).map(|b| rtnl::ip_of(b).map_or_else(|| mac(b), |a| a.to_string()));
            v.push((i32::from_ne_bytes(m.body[4..8].try_into().unwrap()), name, x.unwrap_or_default(), at.u32(12).unwrap_or(1)));
        }
    }
    let mut out = Vec::new();
    for l in links.iter().filter(|l| dev == 0 || l.index == dev) {
        let mine: Vec<_> = v.iter().filter(|m| m.0 == l.index).collect();
        if mine.is_empty() {
            continue;
        }
        let mut p = Pr::new(o);
        p.put("ifindex", l.index, format!("{}:", l.index));
        p.put("ifname", l.name.as_str(), format!("\t{}\n", l.name));
        let mut ms = Vec::new();
        for (_, f, a, n) in mine {
            p.txt(&format!("\t{:<5} {}{}\n", f, a, if *n != 1 { format!(" users {}", n) } else { String::new() }));
            let mut j = if *f == "link" { json!({ "link": a }) } else { json!({ "family": f, "address": a }) };
            if *n != 1 {
                j["users"] = json!(n);
            }
            ms.push(j);
        }
        p.obj.insert("maddr".into(), json!(ms));
        emit(p, &mut out);
    }
    show(out, o);
    Ok(())
}

// ---- monitor ----

fn monitor(nl: &mut Nl, a: &[&str], o: &Opt) -> R {
    // RTMGRP_*: LINK 1、NEIGH 4、IPV4_IFADDR 0x10、IPV4_ROUTE 0x40、IPV6_IFADDR 0x100、IPV6_ROUTE 0x400
    let mut groups = 0;
    let mut label = false;
    for w in a {
        match *w {
            "label" => label = true,
            "all" => (groups, label) = (0x555, true),
            w if "link".starts_with(w) => groups |= 1,
            w if "address".starts_with(w) => groups |= 0x110,
            w if "route".starts_with(w) => groups |= 0x440,
            w if "neighbour".starts_with(w) || w == "neighbor" => groups |= 4,
            w => return Err(say(255, format!("argument {:?} is unknown, try \"ip help\"", w))),
        }
    }
    let groups = if groups == 0 { 0x555 } else { groups };
    let groups = match o.family {
        INET => groups & !0x500,
        INET6 => groups & !0x50,
        _ => groups,
    };
    let ear = Nl::open(groups).map_err(|e| say(1, e))?;
    // 知らせの -j は、1 つずつ 1 行の JSON
    let w = Want::default();
    loop {
        for (typ, _, _, body) in ear.recv().map_err(|e| say(1, e))? {
            let links = nl.links().unwrap_or_default();
            let m = Msg { typ, body };
            let mut p = Pr::new(o);
            let tag = if let Some(l) = rtnl::link(&m) {
                put_link(&mut p, &l, &links, o, true);
                "[LINK]"
            } else if let Some(x) = rtnl::addr(&m) {
                put_addr(&mut p, &x, &links, o, true);
                "[ADDR]"
            } else if let Some(r) = rtnl::route(&m) {
                put_route(&mut p, &r, &links, o, &w);
                "[ROUTE]"
            } else if let Some(n) = rtnl::neigh(&m) {
                put_neigh(&mut p, &n, &links, o, false);
                "[NEIGH]"
            } else {
                continue;
            };
            if o.json {
                println!("{}", Value::Object(p.obj));
                continue;
            }
            print!("{}{}{}", stamp(o.stamp), if label { tag } else { "" }, p.text);
            use std::io::Write;
            std::io::stdout().flush().ok();
        }
    }
}

/// -t と -ts (いまの時刻)
fn stamp(k: u8) -> String {
    if k == 0 {
        return String::new();
    }
    unsafe {
        let mut tv: libc::timeval = std::mem::zeroed();
        libc::gettimeofday(&mut tv, std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&tv.tv_sec, &mut tm);
        let f = if k == 1 { c"%a %b %e %H:%M:%S %Y" } else { c"%Y-%m-%dT%H:%M:%S" };
        let mut b = [0u8; 64];
        let n = libc::strftime(b.as_mut_ptr() as *mut libc::c_char, b.len(), f.as_ptr(), &tm);
        let t = String::from_utf8_lossy(&b[..n]).into_owned();
        if k == 1 { format!("Timestamp: {} {} usec\n", t, tv.tv_usec) } else { format!("[{}.{:06}] ", t, tv.tv_usec) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        let p = |s: &str| prefix(s, 0).map(|(a, l, g)| (a.map(|a| a.to_string()), l, g));
        assert_eq!(p("10.0.0.0/8"), Ok((Some("10.0.0.0".into()), 8, true)));
        assert_eq!(p("10/8"), Ok((Some("10.0.0.0".into()), 8, true)));
        assert_eq!(p("192.168.1/24"), Ok((Some("192.168.1.0".into()), 24, true)));
        assert_eq!(p("1.2.3.4"), Ok((Some("1.2.3.4".into()), 32, false)));
        assert_eq!(p("fe80::1/64"), Ok((Some("fe80::1".into()), 64, true)));
        assert_eq!(p("default"), Ok((None, 0, false)));
        assert!(p("10.0.0.0/33").is_err() && p("eth0").is_err() && p("").is_err());
        assert!(prefix("1.2.3.4", INET6).is_err());
    }

    #[test]
    fn verbs() {
        let all = ["list", "show", "lst", "get", "add", "delete"];
        assert_eq!(verb(Some(&"ls"), &all), Some("lst"));
        assert_eq!(verb(Some(&"s"), &all), Some("show"));
        assert_eq!(verb(Some(&"del"), &all), Some("delete"));
        assert_eq!(verb(Some(&"nope"), &all), None);
        assert_eq!(verb(None, &all), Some("show"));
        let obj = |w: &str| OBJECTS.iter().find(|x| x.0.starts_with(w)).map(|x| x.0);
        assert_eq!((obj("a"), obj("r"), obj("l"), obj("n"), obj("m"), obj("ru")), (Some("address"), Some("route"), Some("link"), Some("neighbor"), Some("maddress"), Some("rule")));
    }

    #[test]
    fn numbers() {
        let o = |human, iec| Opt { human, iec, ..Opt::default() };
        assert_eq!(num(1234567, &o(false, false)), "1234567");
        assert_eq!(num(999, &o(true, false)), "999");
        assert_eq!(num(1234567, &o(true, false)), "1.23M");
        assert_eq!(num(12345678, &o(true, false)), "12.3M");
        assert_eq!(num(1536, &o(true, true)), "1.50ki");
    }
}
