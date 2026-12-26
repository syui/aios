// networkd: /etc/systemd/network/*.network を読んで、アドレス・ゲートウェイ・DNS を決める (自作)
// systemd-networkd と同じ書きかた (使えるのはその一部):
//   [Match]
//   Name=eth0            (* ? も。なければどれでも)
//   [Network]
//   DHCP=yes             (yes / ipv4 なら DHCP。ほかは手で)
//   Address=192.168.1.10/24
//   Gateway=192.168.1.1
//   DNS=1.1.1.1 8.8.8.8  (何行でも)
//   [Address] Address=...   [Route] Gateway=... の書きかたも読む
// ファイルは名前の順に見て、インターフェースに合った最初のものを使う。合うものがなければ何もしない
// (カーネルが DHCP でもらう)。DNS= があれば /etc/resolv.conf に書き、DHCP なら /proc/net/pnp へのリンクにもどす
//   networkd       決める
//   networkd -n    何をするかだけ出す
//   networkd -w    決めて、そのまま待ち、あとから出てきたもの (USB の LAN など) も決める (networkd.service。
//                  systemd-networkd のように rtnetlink の RTNLGRP_LINK を聞く)
// networkctl という名前で呼ぶと、systemd の networkctl と同じ打ちかたで、見る・決めなおす:
//   networkctl [list | status [IF]] [--json]   口の一覧、口ごとの番地・道・DNS
//   networkctl reload | reconfigure IF...      ファイルを読んで決めなおす (合うファイルがなければ DHCP にもどす)
//   networkctl renew IF...                     DHCP に聞きなおす
//   networkctl cat [FILE | IF]                 使っている .network のファイル
#[path = "../lib/netif.rs"]
#[allow(dead_code)]
mod netif;
#[path = "../lib/netlook.rs"]
#[allow(dead_code)]
mod netlook;

use netlook::{Look, rtnl};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const DIR: &str = "/etc/systemd/network";
const RESOLV: &str = "/etc/resolv.conf";

#[derive(Default, Debug)]
struct Conf {
    file: String,
    names: Vec<String>,
    dhcp: bool,
    address: Option<(netif::Addr, u8)>,
    gateway: Option<netif::Addr>,
    dns: Vec<netif::Addr>,
}

fn main() {
    let me = std::env::args().next().unwrap_or_default();
    if me.rsplit('/').next() == Some("networkctl") {
        networkctl(&std::env::args().skip(1).collect::<Vec<_>>());
    }
    let dry = std::env::args().any(|a| a == "-n");
    // 一覧を見る前に聞きはじめる (あいだに出てきたものも知らせが来る)
    let links = std::env::args().any(|a| a == "-w").then(Links::open);
    let ifs = netif::names().unwrap_or_default();
    let ok = configure(&ifs, dry);
    match links {
        Some(Ok(l)) => l.watch(ifs),
        Some(Err(e)) => {
            eprintln!("networkd: netlink: {}", e);
            std::process::exit(1);
        }
        None => std::process::exit(!ok as i32),
    }
}

/// 書いてあるもの (名前の順)
fn confs() -> Vec<Conf> {
    let mut files: Vec<_> = std::fs::read_dir(DIR).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "network")).collect()).unwrap_or_default();
    files.sort();
    files.iter().filter_map(|p| parse(p)).collect()
}

/// その口に合う、はじめのファイル
fn conf_of<'a>(confs: &'a [Conf], name: &str) -> Option<&'a Conf> {
    confs.iter().find(|c| c.names.is_empty() || c.names.iter().any(|n| glob(n, name)))
}

/// いまのファイルを読んで、ifs を決める。みなできれば true
fn configure(ifs: &[String], dry: bool) -> bool {
    let confs = confs();
    let mut ok = true;
    for name in ifs {
        let Some(c) = conf_of(&confs, name) else {
            println!("networkd: {}: no .network file (kernel DHCP)", name);
            continue;
        };
        if let Err(e) = apply(name, c, dry) {
            eprintln!("networkd: {}: {}", name, e);
            ok = false;
        }
    }
    // 前に networkd が書いた DNS のファイル (.network) が消えたか、DNS= がなくなったら、カーネルの DHCP のものにもどす
    if !dry && stale(&std::fs::read_to_string(RESOLV).unwrap_or_default(), &confs) {
        if let Err(e) = pnp() {
            eprintln!("networkd: {}: {}", RESOLV, e);
            ok = false;
        }
    }
    ok
}

/// resolv.conf の中身 text が、いまの設定 (confs) にない DNS を networkd が書いたものか
fn stale(text: &str, confs: &[Conf]) -> bool {
    let file = text.lines().next().and_then(|l| l.strip_prefix("# networkd (")?.strip_suffix(')'));
    file.is_some_and(|f| !confs.iter().any(|c| c.file == f && !c.dns.is_empty()))
}

/// 別名に作ったものを /etc/resolv.conf にする (とちゅうで止まっても、ないときはない)
fn put_resolv(make: impl Fn(&Path) -> std::io::Result<()>) -> std::io::Result<()> {
    let tmp = Path::new("/etc/.resolv.conf.new");
    let _ = std::fs::remove_file(tmp);
    make(tmp)?;
    std::fs::rename(tmp, RESOLV)
}

/// /etc/resolv.conf を /proc/net/pnp (カーネルの DHCP がもらった DNS) へのリンクに
fn pnp() -> std::io::Result<()> {
    const PNP: &str = "/proc/net/pnp";
    if std::fs::read_link(RESOLV).ok().as_deref() == Some(Path::new(PNP)) {
        return Ok(());
    }
    put_resolv(|p| std::os::unix::fs::symlink(PNP, p))
}

/// rtnetlink の、インターフェースが出てきた・なくなった知らせ
struct Links(std::fs::File);

impl Links {
    fn open() -> std::io::Result<Links> {
        const RTMGRP_LINK: u32 = 1;
        let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let l = Links(unsafe { std::os::fd::FromRawFd::from_raw_fd(fd) });
        let mut a: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        a.nl_family = libc::AF_NETLINK as u16;
        a.nl_groups = RTMGRP_LINK;
        match unsafe { libc::bind(fd, &a as *const _ as *const libc::sockaddr, size_of::<libc::sockaddr_nl>() as u32) } {
            0 => Ok(l),
            _ => Err(std::io::Error::last_os_error()),
        }
    }

    /// seen にないものが出てくるたびに決める。なくなったものは seen から外す (さしなおしたら、また決める)
    fn watch(mut self, mut seen: Vec<String>) -> ! {
        let mut buf = vec![0u8; 32768];
        loop {
            let now = match std::io::Read::read(&mut self.0, &mut buf) {
                Ok(n) => events(&buf[..n]),
                // 知らせがあふれた: 一覧を見なおす
                Err(e) if e.raw_os_error() == Some(libc::ENOBUFS) => {
                    let ifs = netif::names().unwrap_or_default();
                    seen.retain(|n| ifs.contains(n));
                    ifs.into_iter().map(|n| (n, true)).collect()
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    eprintln!("networkd: netlink: {}", e);
                    std::process::exit(1);
                }
            };
            for (name, there) in now {
                if !there {
                    seen.retain(|n| *n != name);
                } else if name != "lo" && !seen.contains(&name) {
                    configure(std::slice::from_ref(&name), false);
                    seen.push(name);
                }
            }
        }
    }
}

/// netlink のメッセージから (名前, 出てきたか)
fn events(mut b: &[u8]) -> Vec<(String, bool)> {
    const RTM_NEWLINK: u16 = 16;
    const RTM_DELLINK: u16 = 17;
    const IFLA_IFNAME: u16 = 3;
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
    let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let mut out = Vec::new();
    while b.len() >= 16 {
        let (len, typ) = (u32_at(b, 0), u16_at(b, 4));
        if len < 16 || len > b.len() {
            break;
        }
        // struct nlmsghdr (16) と struct ifinfomsg (16) のあとに、属性 (長さ、種類、中身) がならぶ
        let mut a = if matches!(typ, RTM_NEWLINK | RTM_DELLINK) { b.get(32..len).unwrap_or(&[]) } else { &[] };
        while a.len() >= 4 {
            let n = u16_at(a, 0) as usize;
            if n < 4 || n > a.len() {
                break;
            }
            if u16_at(a, 2) == IFLA_IFNAME {
                out.push((String::from_utf8_lossy(&a[4..n]).trim_end_matches('\0').to_string(), typ == RTM_NEWLINK));
            }
            a = &a[n.next_multiple_of(4).min(a.len())..];
        }
        b = &b[len.next_multiple_of(4).min(b.len())..];
    }
    out
}

fn apply(name: &str, c: &Conf, dry: bool) -> std::io::Result<()> {
    let mut msg = format!("networkd: {} ({})", name, c.file);
    if c.dhcp || c.address.is_none() {
        msg += " dhcp";
        if !dry {
            let now = netif::get(name)?;
            if !now.dhcp {
                netif::set_dhcp(name)?;
            }
        }
    } else if let Some((a, p)) = c.address {
        msg += &format!(" {}/{}", netif::fmt(a), p);
        if !dry {
            netif::set_addr(name, a, p)?;
            netif::set_gateway(c.gateway)?;
        }
        if let Some(g) = c.gateway {
            msg += &format!(" gw {}", netif::fmt(g));
        }
    }
    for d in &c.dns {
        msg += &format!(" dns {}", netif::fmt(*d));
    }
    if !dry {
        resolv(c)?;
    }
    println!("{}{}", msg, if dry { " (dry run)" } else { "" });
    Ok(())
}

/// DNS: 書いてあれば /etc/resolv.conf に。DHCP で DNS が書いてなければ /proc/net/pnp へのリンクにもどす
fn resolv(c: &Conf) -> std::io::Result<()> {
    if !c.dns.is_empty() {
        let body: String = c.dns.iter().map(|d| format!("nameserver {}\n", netif::fmt(*d))).collect();
        put_resolv(|p| std::fs::write(p, format!("# networkd ({})\n{}", c.file, body)))
    } else if c.dhcp || c.address.is_none() {
        pnp()
    } else {
        Ok(())
    }
}

fn parse(path: &Path) -> Option<Conf> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut c = Conf { file: path.file_name()?.to_string_lossy().into_owned(), ..Default::default() };
    let mut sec = String::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
            continue;
        }
        if let Some(s) = l.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            sec = s.to_string();
            continue;
        }
        let Some((k, v)) = l.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match (sec.as_str(), k) {
            ("Match", "Name") => c.names.extend(v.split_whitespace().map(String::from)),
            ("Network", "DHCP") => c.dhcp = matches!(v, "yes" | "true" | "ipv4" | "1" | "on"),
            ("Network", "Address") | ("Address", "Address") => {
                if c.address.is_none() {
                    c.address = netif::parse_cidr(v);
                    if c.address.is_none() {
                        eprintln!("networkd: {}: bad Address={}", c.file, v);
                    }
                }
            }
            ("Network", "Gateway") | ("Route", "Gateway") => c.gateway = netif::parse_addr(v),
            ("Network", "DNS") => c.dns.extend(v.split_whitespace().filter_map(netif::parse_addr)),
            _ => {}
        }
    }
    Some(c)
}

// ---- networkctl ----

const HELP: &str = "usage: networkctl [list | status [IF]] [--json=short|pretty]
       networkctl reload                 read /etc/systemd/network/*.network again and apply
       networkctl reconfigure IF...      the same for IF (no file: back to DHCP)
       networkctl renew IF...            ask DHCP again
       networkctl cat [FILE | IF]        the .network file in use
  whether it reaches the internet, and if not why: aios net [HOST[:PORT]]      addresses and routes: ip";

fn networkctl(args: &[String]) -> ! {
    let (mut words, mut as_json, mut legend) = (Vec::new(), None, true);
    for a in args {
        match a.as_str() {
            "-h" | "--help" | "help" => {
                println!("{}", HELP);
                std::process::exit(0)
            }
            "--json=short" => as_json = Some(false),
            "--json" | "--json=pretty" => as_json = Some(true),
            "--no-legend" => legend = false,
            "--no-pager" | "-a" | "--all" | "-l" | "--full" | "-s" | "--stats" | "--no-ask-password" | "--json=off" => {}
            a if a.starts_with('-') => stop(1, &format!("unknown option {}\n{}", a, HELP)),
            a => words.push(a),
        }
    }
    let (cmd, rest) = words.split_first().map_or(("list", &[][..]), |(c, r)| (*c, r));
    let look = netlook::look().unwrap_or_else(|| stop(1, "cannot ask the kernel (netlink)"));
    // 口の名前 (番号でも、* でも)。書かなければ、みな
    let pick = |all: bool| -> Vec<String> {
        if rest.is_empty() && !all {
            stop(1, &format!("{} which interface? networkctl {} {}", cmd, cmd, look.main().map_or("IF", |l| &l.name)));
        }
        let v: Vec<String> = look.links.iter().filter(|l| rest.is_empty() || rest.iter().any(|w| glob(w, &l.name) || w.parse() == Ok(l.index))).map(|l| l.name.clone()).collect();
        if let Some(w) = rest.iter().find(|w| !look.links.iter().any(|l| glob(w, &l.name) || w.parse() == Ok(l.index))) {
            stop(1, &format!("Interface \"{}\" not found.", w));
        }
        v
    };
    match cmd {
        "list" => list(&look, &pick(true), as_json, legend),
        "status" => {
            let v = if rest.is_empty() { look.main().map(|l| vec![l.name.clone()]).unwrap_or_default() } else { pick(false) };
            status(&look, &v, as_json)
        }
        "reload" | "reconfigure" | "renew" => {
            let ifs: Vec<String> = if cmd == "reload" { look.links.iter().map(|l| l.name.clone()).collect() } else { pick(false) };
            if unsafe { libc::geteuid() } != 0 {
                stop(1, &format!("{} needs root: sudo networkctl {}", cmd, words.join(" ")));
            }
            let ok = again(cmd, &ifs.into_iter().filter(|n| n != "lo").collect::<Vec<_>>());
            std::process::exit(!ok as i32)
        }
        "cat" => {
            let c = confs();
            let files: Vec<String> = if rest.is_empty() { c.iter().map(|c| c.file.clone()).collect() } else { rest.iter().map(|w| conf_of(&c, w).filter(|_| look.links.iter().any(|l| l.name == *w)).map_or(w.to_string(), |c| c.file.clone())).collect() };
            if files.is_empty() {
                println!("# no file in {}: the kernel asks DHCP", DIR);
            }
            for f in files {
                let p = Path::new(DIR).join(&f);
                match std::fs::read_to_string(&p) {
                    Ok(t) => println!("# {}\n{}", p.display(), t.trim_end()),
                    Err(_) => stop(1, &format!("no .network file for {} (the kernel asks DHCP)", f)),
                }
            }
        }
        "up" | "down" => stop(1, &format!("{}: aios keeps its interface up. To stop the traffic: a firewall (nft), or sudo ip addr flush dev IF (back: networkctl reconfigure IF)", cmd)),
        "lldp" | "label" | "delete" | "forcerenew" | "edit" | "mask" | "unmask" | "persistent-storage" => stop(1, &format!("{}: aios does not have this. The files are in {}, or net in /etc/aios.json", cmd, DIR)),
        c => stop(1, &format!("Unknown command verb '{}'.\n{}", c, HELP)),
    }
    std::process::exit(0)
}

fn stop(code: i32, t: &str) -> ! {
    eprintln!("networkctl: {}", t);
    std::process::exit(code)
}

/// OPERATIONAL (networkd の operstate): off、no-carrier、carrier、degraded (link-local だけ)、routable
fn oper(look: &Look, l: &rtnl::Link) -> &'static str {
    let a: Vec<_> = look.addrs_of(l.index).collect();
    match () {
        _ if l.flags & rtnl::UP == 0 => "off",
        _ if l.flags & rtnl::LOOPBACK != 0 => "carrier",
        _ if l.flags & rtnl::RUNNING == 0 => "no-carrier",
        _ if a.iter().any(|a| a.scope < 253) => "routable",
        _ if !a.is_empty() => "degraded",
        _ => "carrier",
    }
}

fn setup(look: &Look, l: &rtnl::Link) -> &'static str {
    match oper(look, l) {
        _ if l.flags & rtnl::LOOPBACK != 0 => "unmanaged",
        "routable" => "configured",
        "off" | "no-carrier" => "pending",
        _ => "configuring",
    }
}

fn print_json(v: &Value, pretty: bool) {
    println!("{}", if pretty { serde_json::to_string_pretty(v) } else { serde_json::to_string(v) }.unwrap_or_default());
}

fn row(look: &Look, l: &rtnl::Link) -> Value {
    let kind = if l.flags & rtnl::LOOPBACK != 0 { "loopback" } else { "ether" };
    json!({ "Index": l.index, "Name": l.name, "Type": kind, "OperationalState": oper(look, l), "AdministrativeState": setup(look, l) })
}

fn list(look: &Look, names: &[String], as_json: Option<bool>, legend: bool) {
    let v: Vec<Value> = look.links.iter().filter(|l| names.contains(&l.name)).map(|l| row(look, l)).collect();
    if let Some(p) = as_json {
        return print_json(&json!({ "Interfaces": v }), p);
    }
    let w = v.iter().map(|x| x["Name"].as_str().unwrap_or("").len()).max().unwrap_or(0).max(4);
    if legend {
        println!("IDX {:<w$} TYPE     OPERATIONAL SETUP", "LINK");
    }
    let s = |x: &Value, k: &str| x[k].as_str().unwrap_or("").to_string();
    for x in &v {
        println!("{:>3} {:<w$} {:<8} {:<11} {}", x["Index"].as_i64().unwrap_or(0), s(x, "Name"), s(x, "Type"), s(x, "OperationalState"), s(x, "AdministrativeState"));
    }
    if legend {
        println!("\n{} links listed.", v.len());
    }
}

fn status(look: &Look, names: &[String], as_json: Option<bool>) {
    let conf = confs();
    let mut all = Vec::new();
    for l in look.links.iter().filter(|l| names.contains(&l.name)) {
        let file = conf_of(&conf, &l.name).map(|c| format!("{}/{}", DIR, c.file));
        let addrs: Vec<String> = look.addrs_of(l.index).map(|a| format!("{}{}", a.local, if a.family == rtnl::INET && look.dhcp && a.scope == 0 && a.flags & rtnl::SECONDARY == 0 { " (DHCPv4)" } else { "" })).collect();
        let gws: Vec<String> = [rtnl::INET, rtnl::INET6].iter().filter_map(|&f| look.default(f)).filter(|r| r.oif == Some(l.index)).filter_map(|r| r.gw.map(|g| g.to_string())).collect();
        let dns: Vec<String> = if l.flags & rtnl::LOOPBACK == 0 { look.dns.iter().map(|d| d.to_string()).collect() } else { vec![] };
        if as_json.is_some() {
            let mut v = row(look, l);
            v["HardwareAddress"] = json!(rtnl::mac(&l.mac));
            v["MTU"] = json!(l.mtu);
            v["NetworkFile"] = json!(file);
            v["Addresses"] = json!(look.addrs_of(l.index).map(|a| format!("{}/{}", a.local, a.prefix)).collect::<Vec<_>>());
            v["Gateways"] = json!(gws);
            v["DNS"] = json!(dns);
            all.push(v);
            continue;
        }
        println!("● {}: {}", l.index, l.name);
        let line = |k: &str, v: &[String]| {
            for (i, x) in v.iter().enumerate() {
                println!("{:>18}{} {}", if i == 0 { k } else { "" }, if i == 0 { ":" } else { " " }, x);
            }
        };
        line("Network File", &[file.unwrap_or("n/a (the kernel asks DHCP)".into())]);
        line("State", &[format!("{} ({})", oper(look, l), setup(look, l))]);
        line("Hardware Address", &[rtnl::mac(&l.mac)]);
        line("MTU", &[l.mtu.to_string()]);
        line("Address", &addrs);
        line("Gateway", &gws);
        line("DNS", &dns);
        let bad: Vec<String> = look.checks().iter().filter(|c| c.status != "ok" && l.flags & rtnl::LOOPBACK == 0).map(|c| c.what.clone()).collect();
        line("Problem", &bad);
    }
    if let Some(p) = as_json {
        print_json(&if all.len() == 1 { all.remove(0) } else { json!({ "Interfaces": all }) }, p);
    }
}

/// 決めなおして、番地がつくまで待つ (10 秒まで)。DHCP で番地がなかったら、そう言う
fn again(cmd: &str, ifs: &[String]) -> bool {
    let conf = confs();
    let mut ok = true;
    for n in ifs {
        let c = conf_of(&conf, n).filter(|c| !c.dhcp && c.address.is_some());
        if let Some(c) = c.filter(|_| cmd == "renew") {
            eprintln!("networkctl: {} has a fixed address ({}/{}), not DHCP", n, DIR, c.file);
            ok = false;
            continue;
        }
        // 手で決めたものでなければ、はじめから聞きなおす。DNS もカーネルの DHCP のものに (.network に DNS= があれば、それ)
        if let Err(e) = if c.is_none() { netif::set_dhcp(n) } else { Ok(()) } {
            eprintln!("networkctl: {}: {}", n, e);
            ok = false;
        }
    }
    if cmd != "renew" {
        ok &= configure(ifs, false);
    }
    let t0 = Instant::now();
    for n in ifs {
        // 番地の見えたとき。道は、そのすぐあとにつく (DHCP のくれる道はないこともあるので、1 秒だけ待つ)
        let mut seen = None;
        loop {
            let look = netlook::look().unwrap_or_default();
            let Some(l) = look.links.iter().find(|l| l.name == *n) else { break };
            if let Some(a) = look.addrs_of(l.index).find(|a| a.family == rtnl::INET) {
                let gw = look.default(rtnl::INET).and_then(|r| r.gw);
                if gw.is_some() || seen.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(1) {
                    println!("{}: {}/{}{}", n, a.local, a.prefix, gw.map_or(String::new(), |g| format!(" via {}", g)));
                    break;
                }
            } else if t0.elapsed() > Duration::from_secs(10) {
                eprintln!("networkctl: {}: no address after 10 s: {}", n, look.checks().iter().find(|c| c.status == "crit").map_or("DHCP has not answered".into(), |c| c.what.clone()));
                ok = false;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    ok
}

/// * と ? だけのワイルドカード
fn glob(pat: &str, s: &str) -> bool {
    fn m(p: &[char], s: &[char]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some('*'), _) => m(&p[1..], s) || (!s.is_empty() && m(p, &s[1..])),
            (Some('?'), Some(_)) => m(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => m(&p[1..], &s[1..]),
            _ => false,
        }
    }
    m(&pat.chars().collect::<Vec<_>>(), &s.chars().collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_resolv_conf() {
        let conf = |file: &str, dns: &[&str]| Conf { file: file.into(), dns: dns.iter().filter_map(|d| netif::parse_addr(d)).collect(), ..Default::default() };
        let mine = "# networkd (10-lan.network)\nnameserver 1.1.1.1\n";
        assert!(stale(mine, &[]));
        assert!(stale(mine, &[conf("10-lan.network", &[]), conf("20.network", &["8.8.8.8"])]));
        assert!(!stale(mine, &[conf("10-lan.network", &["1.1.1.1"])]));
        assert!(!stale("nameserver 9.9.9.9\n", &[]));
        assert!(!stale("", &[]));
    }
}
