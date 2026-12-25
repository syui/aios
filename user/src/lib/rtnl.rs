// rtnetlink: カーネルに、口 (LINK)、番地 (ADDR)、道 (ROUTE)、近所 (NEIGH) を聞く、変える、変わるのを待つ
//   ip と aios net と aios get net が使う。形は Linux と同じ (aios のカーネルは kernel/src/netlink.rs)
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub const NEWLINK: u16 = 16;
pub const DELLINK: u16 = 17;
pub const GETLINK: u16 = 18;
pub const NEWADDR: u16 = 20;
pub const DELADDR: u16 = 21;
pub const GETADDR: u16 = 22;
pub const NEWROUTE: u16 = 24;
pub const DELROUTE: u16 = 25;
pub const GETROUTE: u16 = 26;
pub const NEWNEIGH: u16 = 28;
pub const DELNEIGH: u16 = 29;
pub const GETNEIGH: u16 = 30;
pub const GETMULTICAST: u16 = 58;

pub const REQUEST: u16 = 1;
pub const ACK: u16 = 4;
pub const DUMP: u16 = 0x300;
pub const REPLACE: u16 = 0x100;
pub const EXCL: u16 = 0x200;
pub const CREATE: u16 = 0x400;
pub const APPEND: u16 = 0x800;

pub const INET: u8 = libc::AF_INET as u8;
pub const INET6: u8 = libc::AF_INET6 as u8;

/// カーネルの「できない」: errno と、あればそのわけ (NLMSGERR_ATTR_MSG)
#[derive(Debug)]
pub struct Fail {
    pub errno: i32,
    pub msg: Option<String>,
}

impl Fail {
    fn last() -> Fail {
        Fail { errno: io::Error::last_os_error().raw_os_error().unwrap_or(0), msg: None }
    }

    pub fn text(&self) -> String {
        errno_text(self.errno)
    }
}

pub fn errno_text(e: i32) -> String {
    unsafe { std::ffi::CStr::from_ptr(libc::strerror(e)) }.to_string_lossy().into_owned()
}

pub struct Msg {
    pub typ: u16,
    pub body: Vec<u8>,
}

/// 属性の並び (struct rtattr: 長さ、種類、中身。4 バイトにそろえる)
pub struct Attrs<'a>(Vec<(u16, &'a [u8])>);

impl<'a> Attrs<'a> {
    pub fn parse(mut b: &'a [u8]) -> Attrs<'a> {
        let mut v = Vec::new();
        while b.len() >= 4 {
            let len = u16::from_ne_bytes([b[0], b[1]]) as usize;
            if len < 4 || len > b.len() {
                break;
            }
            // 上の 2 ビットは NLA_F_NESTED と NLA_F_NET_BYTEORDER
            v.push((u16::from_ne_bytes([b[2], b[3]]) & 0x3fff, &b[4..len]));
            b = &b[((len + 3) & !3).min(b.len())..];
        }
        Attrs(v)
    }

    pub fn get(&self, typ: u16) -> Option<&'a [u8]> {
        self.0.iter().find(|a| a.0 == typ).map(|a| a.1)
    }

    pub fn all(&self) -> &[(u16, &'a [u8])] {
        &self.0
    }

    pub fn u32(&self, typ: u16) -> Option<u32> {
        self.get(typ).and_then(|b| Some(u32::from_ne_bytes(b.get(..4)?.try_into().ok()?)))
    }

    pub fn u8(&self, typ: u16) -> Option<u8> {
        self.get(typ).and_then(|b| b.first().copied())
    }

    pub fn str(&self, typ: u16) -> Option<String> {
        self.get(typ).map(|b| String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap_or(&[])).into_owned())
    }

    pub fn ip(&self, typ: u16) -> Option<IpAddr> {
        self.get(typ).and_then(ip_of)
    }

    fn words(&self, typ: u16) -> Vec<u32> {
        self.get(typ).map(|b| b.chunks_exact(4).map(|c| u32::from_ne_bytes(c.try_into().unwrap())).collect()).unwrap_or_default()
    }
}

pub fn ip_of(b: &[u8]) -> Option<IpAddr> {
    match b.len() {
        4 => Some(IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(b).ok()?))),
        16 => Some(IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(b).ok()?))),
        _ => None,
    }
}

pub fn ip_bytes(a: &IpAddr) -> Vec<u8> {
    match a {
        IpAddr::V4(a) => a.octets().to_vec(),
        IpAddr::V6(a) => a.octets().to_vec(),
    }
}

pub fn family(a: &IpAddr) -> u8 {
    if a.is_ipv4() { INET } else { INET6 }
}

/// 属性を 1 つ足す
pub fn attr(out: &mut Vec<u8>, typ: u16, data: &[u8]) {
    out.extend_from_slice(&((data.len() + 4) as u16).to_ne_bytes());
    out.extend_from_slice(&typ.to_ne_bytes());
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

pub struct Nl {
    fd: i32,
    seq: u32,
}

impl Drop for Nl {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

impl Nl {
    /// groups は知らせを聞く組 (RTMGRP_* のビット。聞くだけなら 0)
    pub fn open(groups: u32) -> io::Result<Nl> {
        let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let nl = Nl { fd, seq: 0 };
        let one = 1i32;
        // しくじりのわけも文で (NETLINK_EXT_ACK)
        unsafe { libc::setsockopt(fd, libc::SOL_NETLINK, 11, &one as *const i32 as *const libc::c_void, 4) };
        let mut a: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        a.nl_family = libc::AF_NETLINK as u16;
        a.nl_groups = groups;
        if unsafe { libc::bind(fd, &a as *const _ as *const libc::sockaddr, size_of::<libc::sockaddr_nl>() as u32) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(nl)
    }

    fn send(&mut self, typ: u16, flags: u16, body: &[u8]) -> Result<(), Fail> {
        self.seq += 1;
        let mut m = Vec::with_capacity(16 + body.len());
        m.extend_from_slice(&((16 + body.len()) as u32).to_ne_bytes());
        m.extend_from_slice(&typ.to_ne_bytes());
        m.extend_from_slice(&(flags | REQUEST).to_ne_bytes());
        m.extend_from_slice(&self.seq.to_ne_bytes());
        m.extend_from_slice(&0u32.to_ne_bytes());
        m.extend_from_slice(body);
        if unsafe { libc::send(self.fd, m.as_ptr() as *const libc::c_void, m.len(), 0) } < 0 { Err(Fail::last()) } else { Ok(()) }
    }

    /// 1 つのデータグラムの中のメッセージ (種類、flags、seq、中身)
    pub fn recv(&self) -> io::Result<Vec<(u16, u16, u32, Vec<u8>)>> {
        let mut buf = vec![0u8; 256 * 1024];
        let n = loop {
            let n = unsafe { libc::recv(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
            if n >= 0 {
                break n as usize;
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        };
        let (mut b, mut out) = (&buf[..n], Vec::new());
        while b.len() >= 16 {
            let len = u32::from_ne_bytes(b[..4].try_into().unwrap()) as usize;
            if len < 16 || len > b.len() {
                break;
            }
            let half = |i: usize| u16::from_ne_bytes([b[i], b[i + 1]]);
            out.push((half(4), half(6), u32::from_ne_bytes(b[8..12].try_into().unwrap()), b[16..len].to_vec()));
            b = &b[((len + 3) & !3).min(b.len())..];
        }
        Ok(out)
    }

    /// 1 つ頼む。答えのメッセージ (変えるものには答えがないので空)
    pub fn call(&mut self, typ: u16, flags: u16, body: &[u8]) -> Result<Vec<Msg>, Fail> {
        let dump = flags & DUMP == DUMP && matches!(typ, GETLINK | GETADDR | GETROUTE | GETNEIGH | GETMULTICAST);
        self.send(typ, flags | if dump { 0 } else { ACK }, body)?;
        let mut out = Vec::new();
        loop {
            for (t, fl, seq, body) in self.recv().map_err(|_| Fail::last())? {
                if seq != self.seq {
                    continue;
                }
                match t {
                    // NLMSG_ERROR: errno (0 なら ACK)、頼んだメッセージ、NLM_F_ACK_TLVS なら属性
                    2 => {
                        let e = body.get(..4).map_or(0, |b| -i32::from_ne_bytes(b.try_into().unwrap()));
                        if e == 0 {
                            return Ok(out);
                        }
                        let inner = body.get(4..8).map_or(16, |b| u32::from_ne_bytes(b.try_into().unwrap()) as usize);
                        // NLM_F_CAPPED (0x100) なら、頼んだメッセージは頭だけ
                        let at = 4 + if fl & 0x100 != 0 { 16 } else { (inner + 3) & !3 };
                        let msg = (fl & 0x200 != 0).then(|| Attrs::parse(body.get(at..).unwrap_or(&[])).str(1)).flatten();
                        return Err(Fail { errno: e, msg });
                    }
                    // NLMSG_DONE
                    3 => {
                        let e = body.get(..4).map_or(0, |b| -i32::from_ne_bytes(b.try_into().unwrap()));
                        return if e > 0 { Err(Fail { errno: e, msg: None }) } else { Ok(out) };
                    }
                    t => out.push(Msg { typ: t, body }),
                }
            }
        }
    }

    /// 一覧。family は 0 (みな)、INET、INET6 (LINK の 17 は PF_PACKET)
    pub fn dump(&mut self, typ: u16, family: u8) -> Result<Vec<Msg>, Fail> {
        // struct ifinfomsg (16) がいちばん長い。ndmsg と rtmsg は 12、ifaddrmsg は 8
        let mut body = vec![0u8; if typ == GETLINK { 16 } else { 12 }];
        body[0] = family;
        self.call(typ, DUMP, &body)
    }

    pub fn links(&mut self) -> Result<Vec<Link>, Fail> {
        Ok(self.dump(GETLINK, 0)?.iter().filter_map(link).collect())
    }

    pub fn addrs(&mut self, family: u8) -> Result<Vec<Addr>, Fail> {
        Ok(self.dump(GETADDR, family)?.iter().filter_map(addr).collect())
    }

    pub fn routes(&mut self, family: u8) -> Result<Vec<Route>, Fail> {
        Ok(self.dump(GETROUTE, family)?.iter().filter_map(route).collect())
    }

    pub fn neighs(&mut self, family: u8) -> Result<Vec<Neigh>, Fail> {
        Ok(self.dump(GETNEIGH, family)?.iter().filter_map(neigh).collect())
    }

    /// あて先への道 (ip route get)
    pub fn route_to(&mut self, q: &Ask) -> Result<Route, Fail> {
        let mut b = vec![family(&q.dst), if q.dst.is_ipv4() { 32 } else { 128 }, 0, 0, 0, 0, 0, 0];
        if let Some(s) = q.from {
            b[2] = if s.is_ipv4() { 32 } else { 128 };
        }
        // RTM_F_LOOKUP_TABLE は IPv4 だけ。RTM_F_FIB_MATCH: 答えでなく、当たった道そのもの
        b.extend_from_slice(&((if q.dst.is_ipv4() { 0x1000u32 } else { 0 }) | if q.fibmatch { 0x2000 } else { 0 }).to_ne_bytes());
        attr(&mut b, 1, &ip_bytes(&q.dst));
        if let Some(s) = q.from {
            attr(&mut b, 2, &ip_bytes(&s));
        }
        if q.oif > 0 {
            attr(&mut b, 4, &q.oif.to_ne_bytes());
        }
        self.call(GETROUTE, 0, &b)?.iter().find_map(route).ok_or(Fail { errno: libc::ENODATA, msg: None })
    }
}

pub struct Ask {
    pub dst: IpAddr,
    pub from: Option<IpAddr>,
    pub oif: i32,
    pub fibmatch: bool,
}

impl Ask {
    pub fn to(dst: IpAddr) -> Ask {
        Ask { dst, from: None, oif: 0, fibmatch: false }
    }
}

// ---- 口 ----

#[derive(Clone, Default, Debug)]
pub struct Link {
    pub gone: bool,
    pub index: i32,
    pub name: String,
    pub typ: u16,
    pub flags: u32,
    pub mtu: u32,
    pub qdisc: Option<String>,
    pub operstate: Option<u8>,
    pub linkmode: Option<u8>,
    pub group: Option<u32>,
    pub txqlen: Option<u32>,
    pub mac: Vec<u8>,
    pub brd: Vec<u8>,
    pub permaddr: Vec<u8>,
    /// 下の口 (IFLA_LINK)
    pub link: Option<u32>,
    pub master: Option<u32>,
    pub kind: Option<String>,
    pub alias: Option<String>,
    pub altnames: Vec<String>,
    pub carrier_changes: Option<u32>,
    /// struct rtnl_link_stats64 (rx_packets、tx_packets、rx_bytes、tx_bytes、rx_errors、...)
    pub stats: Vec<u64>,
    /// -d の数 (名前、IFLA の番号の順に、あるもの)
    pub more: Vec<(u16, u32)>,
    pub addrgenmode: Option<u8>,
    pub parentbus: Option<String>,
    pub parentdev: Option<String>,
}

pub const UP: u32 = 1;
pub const LOOPBACK: u32 = 8;
pub const POINTOPOINT: u32 = 0x10;
pub const RUNNING: u32 = 0x40;

/// -d で出す数の属性 (promiscuity、allmulti、min_mtu、max_mtu、netns-immutable、num_tx_queues、num_rx_queues、gso、tso、gro)
const MORE: [u16; 14] = [30, 61, 50, 51, 67, 31, 32, 41, 40, 59, 60, 58, 63, 64];

pub fn link(m: &Msg) -> Option<Link> {
    if !matches!(m.typ, NEWLINK | DELLINK) || m.body.len() < 16 {
        return None;
    }
    let b = &m.body;
    let word = |i: usize| u32::from_ne_bytes(b[i..i + 4].try_into().unwrap());
    let a = Attrs::parse(&b[16..]);
    let info = a.get(18).map(Attrs::parse);
    let gen_mode = a.get(26).and_then(|v| Attrs::parse(v).get(10)).and_then(|v| Attrs::parse(v).u8(8));
    Some(Link {
        gone: m.typ == DELLINK,
        index: word(4) as i32,
        name: a.str(3)?,
        typ: u16::from_ne_bytes([b[2], b[3]]),
        flags: word(8),
        mtu: a.u32(4).unwrap_or(0),
        qdisc: a.str(6),
        operstate: a.u8(16),
        linkmode: a.u8(17),
        group: a.u32(27),
        txqlen: a.u32(13),
        mac: a.get(1).unwrap_or(&[]).to_vec(),
        brd: a.get(2).unwrap_or(&[]).to_vec(),
        permaddr: a.get(54).unwrap_or(&[]).to_vec(),
        link: a.u32(5),
        master: a.u32(10),
        kind: info.and_then(|i| i.str(1)),
        alias: a.str(20),
        altnames: a.get(52).map(|v| Attrs::parse(v).all().iter().filter(|x| x.0 == 53).map(|x| String::from_utf8_lossy(x.1).trim_end_matches('\0').to_string()).collect()).unwrap_or_default(),
        carrier_changes: a.u32(35),
        stats: a.get(23).map(|v| v.chunks_exact(8).map(|c| u64::from_ne_bytes(c.try_into().unwrap())).collect()).unwrap_or_default(),
        more: MORE.iter().filter_map(|&t| Some((t, if t == 67 { a.u8(t)? as u32 } else { a.u32(t)? }))).collect(),
        addrgenmode: gen_mode,
        parentbus: a.str(57),
        parentdev: a.str(56),
    })
}

pub fn mac(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect::<Vec<_>>().join(":")
}

/// 口の番号の名前 (知らなければ if3 のように)
pub fn name_of(links: &[Link], index: i32) -> String {
    links.iter().find(|l| l.index == index).map_or_else(|| format!("if{}", index), |l| l.name.clone())
}

// ---- 番地 ----

#[derive(Clone, Debug)]
pub struct Addr {
    pub gone: bool,
    pub family: u8,
    pub prefix: u8,
    pub scope: u8,
    pub index: i32,
    pub flags: u32,
    pub local: IpAddr,
    /// 点と点の口の相手 (local とちがうときだけ)
    pub peer: Option<IpAddr>,
    pub brd: Option<IpAddr>,
    pub label: Option<String>,
    pub metric: Option<u32>,
    pub proto: Option<u8>,
    /// (valid、preferred) 秒。u32::MAX はずっと
    pub life: Option<(u32, u32)>,
    /// カーネルからの中身のまま (消すとき)
    pub raw: Vec<u8>,
}

pub const PERMANENT: u32 = 0x80;
pub const SECONDARY: u32 = 1;
pub const DEPRECATED: u32 = 0x20;
pub const TENTATIVE: u32 = 0x40;
pub const DADFAILED: u32 = 8;

pub fn addr(m: &Msg) -> Option<Addr> {
    if !matches!(m.typ, NEWADDR | DELADDR) || m.body.len() < 8 {
        return None;
    }
    let b = &m.body;
    let a = Attrs::parse(&b[8..]);
    // IPv6 は IFA_ADDRESS だけのことがある
    let (address, local) = (a.ip(1), a.ip(2));
    let life = a.words(6);
    Some(Addr {
        gone: m.typ == DELADDR,
        family: b[0],
        prefix: b[1],
        scope: b[3],
        index: i32::from_ne_bytes(b[4..8].try_into().unwrap()),
        flags: a.u32(8).unwrap_or(b[2] as u32),
        local: local.or(address)?,
        peer: address.filter(|p| local.is_some_and(|l| l != *p)),
        brd: a.ip(4),
        label: a.str(3),
        metric: a.u32(9),
        proto: a.u8(11),
        // struct ifa_cacheinfo: preferred、valid、cstamp、tstamp
        life: (life.len() >= 2).then(|| (life[1], life[0])),
        raw: b.clone(),
    })
}

// ---- 道 ----

#[derive(Clone, Debug)]
pub struct Route {
    pub gone: bool,
    pub family: u8,
    pub dst: Option<IpAddr>,
    pub dst_len: u8,
    pub src: Option<IpAddr>,
    pub src_len: u8,
    pub table: u32,
    pub proto: u8,
    pub scope: u8,
    pub typ: u8,
    pub flags: u32,
    pub gw: Option<IpAddr>,
    pub oif: Option<i32>,
    pub prefsrc: Option<IpAddr>,
    pub metric: Option<u32>,
    pub uid: Option<u32>,
    pub pref: Option<u8>,
    /// (RTAX の番号、値)
    pub metrics: Vec<(u16, u32)>,
    /// struct rta_cacheinfo: clntref、lastuse、expires、error、used、id、ts、tsage
    pub cache: Vec<u32>,
    /// (ゲートウェイ、口、重さ)
    pub hops: Vec<(Option<IpAddr>, i32, u32)>,
    pub raw: Vec<u8>,
}

pub const MAIN: u32 = 254;
pub const LOCAL_TABLE: u32 = 255;
pub const UNICAST: u8 = 1;
pub const LOCAL: u8 = 2;
/// RTM_F_CLONED: 道の表のものでなく、引いた答え
pub const CLONED: u32 = 0x200;

pub fn route(m: &Msg) -> Option<Route> {
    if !matches!(m.typ, NEWROUTE | DELROUTE) || m.body.len() < 12 {
        return None;
    }
    let b = &m.body;
    let a = Attrs::parse(&b[12..]);
    let mut hops = Vec::new();
    // struct rtnexthop: 長さ、flags、重さ - 1、口、そのあとに属性
    let mut h = a.get(9).unwrap_or(&[]);
    while h.len() >= 8 {
        let len = u16::from_ne_bytes([h[0], h[1]]) as usize;
        if len < 8 || len > h.len() {
            break;
        }
        hops.push((Attrs::parse(&h[8..len]).ip(5), i32::from_ne_bytes(h[4..8].try_into().unwrap()), h[3] as u32 + 1));
        h = &h[((len + 3) & !3).min(h.len())..];
    }
    Some(Route {
        gone: m.typ == DELROUTE,
        family: b[0],
        dst: a.ip(1),
        dst_len: b[1],
        src: a.ip(2),
        src_len: b[2],
        table: a.u32(15).unwrap_or(b[4] as u32),
        proto: b[5],
        scope: b[6],
        typ: b[7],
        flags: u32::from_ne_bytes(b[8..12].try_into().unwrap()),
        gw: a.ip(5),
        oif: a.u32(4).map(|v| v as i32),
        prefsrc: a.ip(7),
        metric: a.u32(6),
        uid: a.u32(25),
        pref: a.u8(20),
        metrics: a.get(8).map(|v| Attrs::parse(v).all().iter().filter(|x| x.1.len() == 4).map(|x| (x.0, u32::from_ne_bytes(x.1.try_into().unwrap()))).collect()).unwrap_or_default(),
        cache: a.words(12),
        hops,
        raw: b.clone(),
    })
}

// ---- 近所 (ARP と NDP) ----

#[derive(Clone, Debug)]
pub struct Neigh {
    pub gone: bool,
    pub family: u8,
    pub index: i32,
    pub state: u16,
    pub flags: u8,
    pub dst: Option<IpAddr>,
    pub mac: Vec<u8>,
    pub probes: Option<u32>,
    /// struct nda_cacheinfo: confirmed、used、updated (1/100 秒)、refcnt
    pub cache: Vec<u32>,
}

pub const INCOMPLETE: u16 = 1;
pub const REACHABLE: u16 = 2;
pub const STALE: u16 = 4;
pub const FAILED: u16 = 0x20;
pub const NOARP: u16 = 0x40;
pub const NEIGH_STATES: [(u16, &str); 8] =
    [(INCOMPLETE, "INCOMPLETE"), (REACHABLE, "REACHABLE"), (STALE, "STALE"), (8, "DELAY"), (0x10, "PROBE"), (FAILED, "FAILED"), (NOARP, "NOARP"), (0x80, "PERMANENT")];

pub fn neigh(m: &Msg) -> Option<Neigh> {
    if !matches!(m.typ, NEWNEIGH | DELNEIGH) || m.body.len() < 12 {
        return None;
    }
    let b = &m.body;
    let a = Attrs::parse(&b[12..]);
    Some(Neigh {
        gone: m.typ == DELNEIGH,
        family: b[0],
        index: i32::from_ne_bytes(b[4..8].try_into().unwrap()),
        state: u16::from_ne_bytes([b[8], b[9]]),
        flags: b[10],
        dst: a.ip(1),
        mac: a.get(2).unwrap_or(&[]).to_vec(),
        probes: a.u32(4),
        cache: a.words(3),
    })
}

/// a が net/len の中か
pub fn inside(a: &IpAddr, net: &IpAddr, len: u8) -> bool {
    let (x, y) = (ip_bytes(a), ip_bytes(net));
    x.len() == y.len() && (0..len as usize).all(|i| i / 8 >= x.len() || (x[i / 8] ^ y[i / 8]) & (0x80 >> (i % 8)) == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn prefixes() {
        assert!(inside(&ip("10.0.2.2"), &ip("10.0.2.15"), 24));
        assert!(!inside(&ip("10.0.3.2"), &ip("10.0.2.15"), 24));
        assert!(inside(&ip("10.0.3.2"), &ip("10.0.2.15"), 23));
        assert!(inside(&ip("1.2.3.4"), &ip("9.9.9.9"), 0));
        assert!(inside(&ip("fe80::1"), &ip("fe80::2"), 64));
        assert!(!inside(&ip("fe80::1"), &ip("10.0.0.1"), 0));
    }

    #[test]
    fn attributes() {
        let mut b = Vec::new();
        attr(&mut b, 3, b"eth0\0");
        attr(&mut b, 4, &1500u32.to_ne_bytes());
        let a = Attrs::parse(&b);
        assert_eq!((a.str(3).as_deref(), a.u32(4), a.u32(9)), (Some("eth0"), Some(1500), None));
        // 長さのこわれたものは、そこまで
        b.extend_from_slice(&[200, 0, 5, 0]);
        assert_eq!(Attrs::parse(&b).all().len(), 2);
    }

    #[test]
    fn messages() {
        // 10.0.2.0/24 dev 2 proto kernel scope link src 10.0.2.15
        let mut b = vec![INET, 24, 0, 0, 254, 2, 253, 1, 0, 0, 0, 0];
        attr(&mut b, 1, &[10, 0, 2, 0]);
        attr(&mut b, 4, &2u32.to_ne_bytes());
        attr(&mut b, 7, &[10, 0, 2, 15]);
        let r = route(&Msg { typ: NEWROUTE, body: b }).unwrap();
        assert_eq!((r.dst, r.dst_len, r.oif, r.prefsrc, r.table, r.gw), (Some(ip("10.0.2.0")), 24, Some(2), Some(ip("10.0.2.15")), MAIN, None));
        assert!(route(&Msg { typ: NEWROUTE, body: vec![INET] }).is_none());
        let mut b = vec![INET6, 64, 0x80, 253, 2, 0, 0, 0];
        attr(&mut b, 1, &ip_bytes(&ip("fe80::1")));
        let a = addr(&Msg { typ: NEWADDR, body: b }).unwrap();
        assert_eq!((a.local, a.peer, a.flags), (ip("fe80::1"), None, PERMANENT));
    }
}
