// ネットワークのいまの姿 (口、番地、道、近所、DNS、聞いているソケット) を読んで、外へ出られるかを見たてる。
// 読むだけで、パケットは出さない (aios get net、aios health)。出してためすのは netcheck.rs (aios net)
use crate::netif;
use serde_json::{Value, json};
use std::net::IpAddr;

#[path = "rtnl.rs"]
#[allow(dead_code)]
pub mod rtnl;

use rtnl::{INET, INET6, Link, Neigh, Nl, Route};

/// 1 つの見たて (health と同じ: ok / info / warn / crit)
#[derive(Clone, Debug)]
pub struct Check {
    pub name: &'static str,
    pub status: &'static str,
    pub what: String,
    pub hint: String,
}

impl Check {
    pub fn new(name: &'static str, status: &'static str, what: impl Into<String>, hint: impl Into<String>) -> Check {
        Check { name, status, what: what.into(), hint: hint.into() }
    }

    pub fn json(&self) -> Value {
        let mut v = json!({ "name": self.name, "status": self.status, "what": self.what });
        if !self.hint.is_empty() {
            v["hint"] = json!(self.hint);
        }
        v
    }
}

#[derive(Default)]
pub struct Look {
    pub links: Vec<Link>,
    pub addrs: Vec<rtnl::Addr>,
    pub routes: Vec<Route>,
    pub neighs: Vec<Neigh>,
    pub dns: Vec<IpAddr>,
    /// eth0 の番地は DHCP のもの (/proc/net/pnp。手で決めていれば false)
    pub dhcp: bool,
}

/// 読めなければ None (AF_NETLINK のない砂場など)
pub fn look() -> Option<Look> {
    let mut nl = Nl::open(0).ok()?;
    let mut routes = nl.routes(INET).unwrap_or_default();
    routes.extend(nl.routes(INET6).unwrap_or_default());
    Some(Look {
        links: nl.links().ok()?,
        addrs: nl.addrs(0).unwrap_or_default(),
        routes,
        neighs: nl.neighs(0).unwrap_or_default(),
        dns: servers(&std::fs::read_to_string(RESOLV).unwrap_or_default()),
        dhcp: std::fs::read_to_string("/proc/net/pnp").is_ok_and(|p| p.starts_with("#PROTO: DHCP")),
    })
}

pub const RESOLV: &str = "/etc/resolv.conf";

/// resolv.conf の nameserver (はじめの 3 つ: libc もそこまでしか聞かない)
pub fn servers(text: &str) -> Vec<IpAddr> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            (w.next() == Some("nameserver")).then(|| w.next()?.split('%').next()?.parse().ok()).flatten()
        })
        .take(3)
        .collect()
}

impl Look {
    /// 外へ出る口: 既定の道のもの、なければ lo でないはじめのもの (上がっているものが先)
    pub fn main(&self) -> Option<&Link> {
        let via = self.default(INET).or(self.default(INET6)).and_then(|r| r.oif);
        let real = |l: &&Link| l.flags & rtnl::LOOPBACK == 0;
        via.and_then(|i| self.links.iter().find(|l| l.index == i)).or(self.links.iter().filter(real).find(|l| l.flags & rtnl::UP != 0)).or(self.links.iter().find(real))
    }

    /// 既定の道 (metric のいちばん小さいもの)
    pub fn default(&self, family: u8) -> Option<&Route> {
        self.routes.iter().filter(|r| r.family == family && r.dst_len == 0 && r.gw.is_some() && r.typ == rtnl::UNICAST).min_by_key(|r| r.metric.unwrap_or(0))
    }

    /// ためしたあとの姿として見る: まだ MAC がないもの (INCOMPLETE) は、答えなかった (FAILED)。しくじったものも、ほかのだれかが
    /// また送ると、聞いているとちゅうにもどるので
    pub fn tried(mut self) -> Look {
        for n in self.neighs.iter_mut().filter(|n| n.state & rtnl::INCOMPLETE != 0) {
            n.state = rtnl::FAILED;
        }
        self
    }

    /// 答えないゲートウェイ (family の既定の道の)
    pub fn dead_gateway(&self, family: u8) -> Option<IpAddr> {
        let g = self.default(family)?.gw?;
        self.neigh(&g).filter(|n| n.state & rtnl::FAILED != 0).map(|_| g)
    }

    /// インターネットの IPv6 の番地 (2000::/3) と道があるか
    pub fn global6(&self) -> bool {
        self.default(INET6).is_some() && self.addrs.iter().any(|a| matches!(a.local, IpAddr::V6(x) if x.segments()[0] & 0xe000 == 0x2000))
    }

    pub fn addrs_of(&self, index: i32) -> impl Iterator<Item = &rtnl::Addr> {
        self.addrs.iter().filter(move |a| a.index == index)
    }

    /// この機械の番地か
    pub fn mine(&self, a: &IpAddr) -> bool {
        a.is_loopback() || self.addrs.iter().any(|x| x.local == *a)
    }

    pub fn neigh(&self, a: &IpAddr) -> Option<&Neigh> {
        self.neighs.iter().find(|n| n.dst == Some(*a))
    }

    /// 口から DNS まで、下から順の見たて。はじめの crit が、つながらないわけ
    pub fn checks(&self) -> Vec<Check> {
        self.checks_for(0)
    }

    /// family (INET か INET6。0 はどちらでも) の相手へ出るには
    pub fn checks_for(&self, family: u8) -> Vec<Check> {
        let mut v = Vec::new();
        let Some(l) = self.main() else {
            v.push(Check::new("link", "crit", "no network interface besides lo", "in a room or under unshare -n that is as asked; else a card without a driver: dmesg | grep -iE 'net|eth|usb'"));
            return v;
        };
        let bytes = |i: usize| l.stats.get(i).copied().unwrap_or(0);
        let mut what = format!("{} is up, {}, mtu {}, received {}, sent {}", l.name, rtnl::mac(&l.mac), l.mtu, size(bytes(2)), size(bytes(3)));
        // はじめの 2 つは、起動のときに下がって上がったぶん
        if let Some(n) = l.carrier_changes.filter(|&n| n >= 4) {
            what.push_str(&format!(", the link has gone down {} times since boot", n / 2 - 1));
        }
        v.push(if l.flags & rtnl::UP == 0 {
            Check::new("link", "crit", format!("{} is down", l.name), format!("sudo ip link set {} up", l.name))
        } else if l.flags & rtnl::RUNNING == 0 {
            Check::new("link", "crit", format!("{} has no link: the cable is out, or the other end is off", l.name), format!("the cable and the switch; ip monitor link shows when {} comes back", l.name))
        } else {
            Check::new("link", "ok", what, "")
        });

        let v4: Vec<&rtnl::Addr> = self.addrs_of(l.index).filter(|a| a.family == INET).collect();
        let v6: Vec<&rtnl::Addr> = self.addrs_of(l.index).filter(|a| a.family == INET6 && a.scope != 253).collect();
        let show = |a: &&rtnl::Addr| format!("{}/{}{}", a.local, a.prefix, if self.dhcp && a.family == INET && a.flags & rtnl::SECONDARY == 0 { " (DHCP)" } else { "" });
        let list = v4.iter().chain(&v6).map(show).collect::<Vec<_>>().join(", ");
        // インターネットの IPv6 があれば、IPv4 がなくても出られる
        let only6 = v4.is_empty() && self.global6() && family != INET;
        v.push(if v4.is_empty() {
            let why = if self.dhcp { "DHCP has not answered" } else { "none is set, and DHCP is off" };
            // DHCP が答えないのに IPv6 はある: IPv6 だけの網かもしれない
            let (st, more) = match (only6, self.dhcp) {
                (true, true) => ("info", format!(" ({} only)", list)),
                (true, false) => ("warn", format!(" ({} only)", list)),
                _ => ("crit", String::new()),
            };
            Check::new("address", st, format!("{} has no IPv4 address{}: {}", l.name, more, why), format!("sudo networkctl reconfigure {} asks DHCP again; by hand: sudo ip addr add ADDR/LEN dev {}", l.name, l.name))
        } else if let Some(a) = v4.iter().find(|a| matches!(a.local, IpAddr::V4(x) if x.is_link_local())) {
            Check::new("address", "warn", format!("{} has only a made-up address, {}", l.name, a.local), format!("sudo networkctl reconfigure {}", l.name))
        } else if let Some(a) = v6.iter().find(|a| a.flags & rtnl::DADFAILED != 0) {
            Check::new("address", "warn", format!("another machine already has {}", a.local), "")
        } else {
            Check::new("address", "ok", list.clone(), "")
        });

        let gw = self.default(INET).or(self.default(INET6).filter(|_| only6));
        let Some(gw) = gw else {
            v.push(Check::new("route", "crit", "no default route: only machines on this network can be reached", format!("sudo ip route add default via ROUTER; from DHCP: sudo networkctl reconfigure {}", l.name)));
            return self.dns_check(v);
        };
        let g = gw.gw.unwrap();
        // ゲートウェイは、口の網の中にいるもの (IPv6 の fe80:: はいつもそう)
        let near = g.is_ipv6() || self.addrs.iter().any(|a| rtnl::inside(&g, &a.peer.unwrap_or(a.local), a.prefix) && a.prefix < 32);
        v.push(if near {
            Check::new("route", "ok", format!("default via {} dev {}", g, rtnl::name_of(&self.links, gw.oif.unwrap_or(0))), "")
        } else {
            Check::new("route", "crit", format!("the gateway {} is not in the network of {} ({})", g, l.name, list), "wrong gateway, or wrong length after the address: ip addr; ip route")
        });
        match self.neigh(&g).map(|n| (n.state, rtnl::mac(&n.mac))) {
            Some((s, _)) if s & rtnl::FAILED != 0 => v.push(Check::new("gateway", "crit", format!("{} does not answer (ARP)", g), "the router is off, or it has another address")),
            Some((s, m)) if s & (rtnl::REACHABLE | rtnl::STALE | 8 | 0x10 | 0x80) != 0 => v.push(Check::new("gateway", "ok", format!("{} answers ({})", g, m), "")),
            _ => {}
        }
        self.dns_check(v)
    }

    fn dns_check(&self, mut v: Vec<Check>) -> Vec<Check> {
        v.push(if self.dns.is_empty() {
            Check::new("dns", "crit", format!("no DNS server in {}: no name can be looked up", RESOLV), "net.eth0.dns in /etc/aios.json, then sudo aios apply")
        } else {
            Check::new("dns", "ok", self.dns.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", "), "")
        });
        v
    }

    /// 口ごとの JSON (aios get net の interfaces。addr と dhcp は、前からの形のまま)
    pub fn interfaces(&self) -> Vec<Value> {
        let one = |l: &Link| {
            let first = self.addrs_of(l.index).find(|a| a.family == INET && a.flags & rtnl::SECONDARY == 0);
            json!({
                "name": l.name,
                "addr": first.map(|a| format!("{}/{}", a.local, a.prefix)),
                "dhcp": self.dhcp && l.flags & rtnl::LOOPBACK == 0,
                "addrs": self.addrs_of(l.index).map(|a| format!("{}/{}", a.local, a.prefix)).collect::<Vec<_>>(),
                "up": l.flags & rtnl::UP != 0,
                "link": l.flags & rtnl::RUNNING != 0,
                "mac": rtnl::mac(&l.mac),
                "mtu": l.mtu,
                "rx_bytes": l.stats.get(2),
                "tx_bytes": l.stats.get(3),
            })
        };
        self.links.iter().filter(|l| l.flags & rtnl::LOOPBACK == 0).map(one).collect()
    }
}

/// health の 1 行: みなよければ、番地とゲートウェイと DNS。だめなら、下から順に
pub fn health(l: &Look) -> Check {
    // 部屋や aibox --no-net の中: ネットがないのは、頼んだとおり
    if l.main().is_none() {
        return Check::new("net", "info", "only lo here (a room, aibox --no-net, or no network card)", "aios net");
    }
    let bad: Vec<Check> = l.checks().into_iter().filter(|c| !matches!(c.status, "ok" | "info")).collect();
    match bad.first() {
        // ネットのない機械も、機械としては動いている: warn まで
        Some(c) => Check::new("net", "warn", bad.iter().map(|c| c.what.clone()).collect::<Vec<_>>().join("; "), format!("{}{}aios net", c.hint, if c.hint.is_empty() { "" } else { "; " })),
        None => {
            let c = l.checks();
            let of = |n: &str| c.iter().find(|c| c.name == n).map_or(String::new(), |c| c.what.clone());
            Check::new("net", "ok", format!("{}, {}, dns {}", of("address"), of("route"), of("dns")), "")
        }
    }
}

pub fn size(n: u64) -> String {
    match n {
        0..1024 => format!("{} B", n),
        1024..1048576 => format!("{} KiB", n >> 10),
        1048576..1073741824 => format!("{:.1} MiB", n as f64 / 1048576.0),
        _ => format!("{:.1} GiB", n as f64 / 1073741824.0),
    }
}

// ---- 聞いているソケット ----

#[derive(Clone, Debug, PartialEq)]
pub struct Listen {
    pub udp: bool,
    pub addr: IpAddr,
    pub port: u16,
    pub uid: u32,
    pub inode: u64,
    /// (pid、名前)。ほかの人のものは、root でないと見えない
    pub owner: Option<(u32, String)>,
}

impl Listen {
    pub fn who(&self) -> String {
        match &self.owner {
            Some((pid, n)) => format!("{} (pid {})", n, pid),
            None => format!("a program of uid {}", self.uid),
        }
    }

    /// 短く: 22/tcp sshd
    pub fn brief(&self) -> String {
        let who = self.owner.as_ref().map_or(format!("uid {}", self.uid), |o| o.1.clone());
        format!("{}/{} {}", self.port, if self.udp { "udp" } else { "tcp" }, who)
    }

    pub fn json(&self) -> Value {
        json!({ "proto": if self.udp { "udp" } else { "tcp" }, "addr": self.addr.to_string(), "port": self.port, "uid": self.uid, "pid": self.owner.as_ref().map(|o| o.0), "program": self.owner.as_ref().map(|o| o.1.clone()) })
    }
}

/// /proc/net/tcp と udp の 1 つ (番地は 32 ビットずつ、機械の並びの 16 進)
fn parse_socks(text: &str, udp: bool) -> Vec<Listen> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            // TCP は LISTEN (0A)、UDP は bind しただけでつないでいないもの (07)
            if f.len() < 10 || f[3] != if udp { "07" } else { "0A" } {
                return None;
            }
            let (a, p) = f[1].split_once(':')?;
            let b: Vec<u8> = (0..a.len() / 8).filter_map(|i| u32::from_str_radix(a.get(i * 8..i * 8 + 8)?, 16).ok()).flat_map(u32::to_ne_bytes).collect();
            let port = u16::from_str_radix(p, 16).ok().filter(|&p| p != 0)?;
            Some(Listen { udp, addr: rtnl::ip_of(&b)?, port, uid: f[7].parse().ok()?, inode: f[9].parse().ok()?, owner: None })
        })
        .collect()
}

/// 同じものは 1 つにして、はじめの 8 つ
pub fn some(v: &[String]) -> String {
    let mut u: Vec<&str> = Vec::new();
    for s in v {
        if !u.contains(&s.as_str()) {
            u.push(s);
        }
    }
    let more = u.len().saturating_sub(8);
    u.truncate(8);
    u.join(", ") + &if more > 0 { format!(" and {} more", more) } else { String::new() }
}

/// 聞いているもの (番号の順)
pub fn listening() -> Vec<Listen> {
    let mut v = Vec::new();
    for (f, udp) in [("tcp", false), ("tcp6", false), ("udp", true), ("udp6", true)] {
        v.extend(parse_socks(&std::fs::read_to_string(format!("/proc/net/{}", f)).unwrap_or_default(), udp));
    }
    // だれのものか: /proc/PID/fd の socket:[inode]
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        for f in std::fs::read_dir(e.path().join("fd")).into_iter().flatten().flatten() {
            let Ok(t) = std::fs::read_link(f.path()) else { continue };
            let Some(ino) = t.to_str().and_then(|t| t.strip_prefix("socket:[")?.strip_suffix(']')?.parse::<u64>().ok()) else { continue };
            for l in v.iter_mut().filter(|l| l.inode == ino && l.owner.is_none()) {
                l.owner = Some((pid, std::fs::read_to_string(e.path().join("comm")).unwrap_or_default().trim().to_string()));
            }
        }
    }
    v.sort_by_key(|l| (l.udp, l.port, l.addr));
    v
}

/// 前からの口 (netif の ioctl) だけのもの: netlink のない砂場で
pub fn plain_interfaces() -> Vec<Value> {
    netif::names()
        .unwrap_or_default()
        .iter()
        .filter_map(|n| netif::get(n).ok())
        .map(|i| json!({ "name": i.name, "addr": i.addr.map(|a| format!("{}/{}", netif::fmt(a), i.prefix)), "dhcp": i.dhcp }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn addr(s: &str, prefix: u8) -> rtnl::Addr {
        let local = ip(s);
        rtnl::Addr { gone: false, family: rtnl::family(&local), prefix, scope: 0, index: 2, flags: 0x80, local, peer: None, brd: None, label: None, metric: None, proto: None, life: None, raw: vec![] }
    }

    fn gateway(g: &str) -> Route {
        let gw = ip(g);
        Route { gone: false, family: rtnl::family(&gw), dst: None, dst_len: 0, src: None, src_len: 0, table: 254, proto: 3, scope: 0, typ: 1, flags: 0, gw: Some(gw), oif: Some(2), prefsrc: None, metric: None, uid: None, pref: None, metrics: vec![], cache: vec![], hops: vec![], raw: vec![] }
    }

    fn good() -> Look {
        let l = |index, name: &str, flags| Link { index, name: name.into(), flags, mtu: 1500, ..Link::default() };
        Look { links: vec![l(1, "lo", 0x49), l(2, "eth0", 0x43)], addrs: vec![addr("10.0.2.15", 24)], routes: vec![gateway("10.0.2.2")], neighs: vec![], dns: vec![ip("10.0.2.3")], dhcp: true }
    }

    fn first_bad(l: &Look) -> String {
        l.checks().iter().find(|c| c.status != "ok").map_or("none".into(), |c| format!("{}: {}", c.name, c.what))
    }

    #[test]
    fn walks_up_from_the_link() {
        let mut l = good();
        assert_eq!(first_bad(&l), "none");
        assert_eq!(health(&l).what, "10.0.2.15/24 (DHCP), default via 10.0.2.2 dev eth0, dns 10.0.2.3");
        l.dns.clear();
        assert!(first_bad(&l).starts_with("dns: no DNS server"));
        l.neighs = vec![Neigh { gone: false, family: INET, index: 2, state: rtnl::FAILED, flags: 0, dst: Some(ip("10.0.2.2")), mac: vec![], probes: None, cache: vec![] }];
        assert_eq!(first_bad(&l), "gateway: 10.0.2.2 does not answer (ARP)");
        // だれかがまた聞いているとちゅう: ためしたあとなら、答えなかったもの
        l.neighs[0].state = rtnl::INCOMPLETE;
        assert_eq!((first_bad(&l).as_str(), l.dead_gateway(INET)), ("dns: no DNS server in /etc/resolv.conf: no name can be looked up", None));
        l = l.tried();
        assert_eq!((first_bad(&l).as_str(), l.dead_gateway(INET)), ("gateway: 10.0.2.2 does not answer (ARP)", Some(ip("10.0.2.2"))));
        l.routes = vec![gateway("10.0.3.2")];
        assert!(first_bad(&l).starts_with("route: the gateway 10.0.3.2 is not in the network of eth0"));
        l.routes.clear();
        assert!(first_bad(&l).starts_with("route: no default route"));
        l.addrs.clear();
        assert_eq!(first_bad(&l), "address: eth0 has no IPv4 address: DHCP has not answered");
        l.links[1].flags = 0x3;
        assert!(first_bad(&l).starts_with("link: eth0 has no link"));
        l.links[1].flags = 0x2;
        assert_eq!(first_bad(&l), "link: eth0 is down");
        assert_eq!((health(&l).status, health(&l).hint.ends_with("; aios net")), ("warn", true));
        l.links.pop();
        assert_eq!(first_bad(&l), "link: no network interface besides lo");
        assert_eq!(health(&l).status, "info");
    }

    #[test]
    fn ipv6_only_is_fine() {
        let mut l = good();
        l.addrs = vec![addr("2001:db8::5", 64)];
        l.routes = vec![gateway("fe80::1")];
        assert_eq!((l.checks()[1].status, health(&l).status), ("info", "ok"));
        assert_eq!(l.checks_for(INET)[1].status, "crit");
        l.dhcp = false;
        assert_eq!(l.checks()[1].status, "warn");
        // 閉じた網の番地だけでは、外へ出られない
        l.addrs = vec![addr("fec0::5", 64)];
        assert_eq!(l.checks()[1].status, "crit");
    }

    #[test]
    fn resolv_conf() {
        assert_eq!(servers("# x\nnameserver 1.1.1.1\nsearch a\nnameserver fe80::1%eth0\nnameservers 2\nnameserver\n"), vec![ip("1.1.1.1"), ip("fe80::1")]);
        assert!(servers("").is_empty());
    }

    #[test]
    fn sockets() {
        let t = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 77 1 0 100 0 0 10 0\n   1: 0F02000A:0016 0202000A:9999 01 00000000:00000000 00:00000000 00000000     0        0 78 1 0 100 0 0 10 0\n";
        let v = parse_socks(t, false);
        assert_eq!(v, vec![Listen { udp: false, addr: ip("127.0.0.1"), port: 3000, uid: 1000, inode: 77, owner: None }]);
        let t6 = "h\n   0: 00000000000000000000000000000000:0016 00000000000000000000000000000000:0000 0A 0:0 0:0 0 0 0 5 1\n";
        assert_eq!(parse_socks(t6, false)[0].addr, ip("::"));
    }
}
