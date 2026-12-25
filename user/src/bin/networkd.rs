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
#[path = "../lib/netif.rs"]
#[allow(dead_code)]
mod netif;

use std::path::Path;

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

/// いまのファイルを読んで、ifs を決める。みなできれば true
fn configure(ifs: &[String], dry: bool) -> bool {
    let mut files: Vec<_> = std::fs::read_dir(DIR).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "network")).collect()).unwrap_or_default();
    files.sort();
    let confs: Vec<Conf> = files.iter().filter_map(|p| parse(p)).collect();
    let mut ok = true;
    for name in ifs {
        let Some(c) = confs.iter().find(|c| c.names.is_empty() || c.names.iter().any(|n| glob(n, name))) else {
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
