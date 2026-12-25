// aibox --image のネットワーク (kernel/src/gate.rs): image の中は分けた NET で、頼んだ口だけをあける。中継のプロセスはない
//   言わなければ、インターネットへは出られ (名前を引くのは外の /etc/resolv.conf のところ)、この機械のほかのサービスと LAN には
//   とどかず、外からは入れない。-p で外の口を中へ、--link で中の 127.0.0.1 の口を外のサービスへ、--allow で LAN の番地へも
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const SOL_AIOS: i32 = 0xa105;
const GATE_PORT: i32 = 1;
const GATE_OUT: i32 = 2;
const GATE_NET: i32 = 3;

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Mode {
    /// インターネットへ出られる
    #[default]
    Out,
    /// 外と同じ NET
    Host,
    /// lo だけ (と、-p、--link、--allow)
    None,
}

#[derive(Default)]
pub struct Net {
    pub mode: Mode,
    /// 外の番地とポート、中のポート、UDP か
    pub publish: Vec<((Ipv4Addr, u16, u16), bool)>,
    /// 外の番地とポート、中のポート
    pub link: Vec<(Ipv4Addr, u16, u16)>,
    /// 番地、prefix の長さ、ポート (0 はどれでも)
    pub allow: Vec<(Ipv4Addr, u8, u16)>,
    /// compose のもの: この NET の戸口と番地、つながるほかのサービスの戸口と番地
    pub door: Option<(OwnedFd, Ipv4Addr)>,
    pub peers: Vec<(OwnedFd, Ipv4Addr)>,
}

/// [IP:]HOST:PORT (docker の -p と同じ順: 外、中)
pub fn port_pair(v: &str, ip: Ipv4Addr) -> Option<(Ipv4Addr, u16, u16)> {
    let p = |s: &str| s.parse::<u16>().ok().filter(|&p| p != 0);
    match v.split(':').collect::<Vec<_>>()[..] {
        [h, c] => Some((ip, p(h)?, p(c)?)),
        [a, h, c] => Some((a.parse().ok()?, p(h)?, p(c)?)),
        _ => None,
    }
}

/// [IP:]HOST:PORT[/tcp|/udp]
pub fn published(v: &str) -> Option<((Ipv4Addr, u16, u16), bool)> {
    let (v, proto) = v.split_once('/').unwrap_or((v, "tcp"));
    Some((port_pair(v, Ipv4Addr::UNSPECIFIED)?, match proto { "tcp" => false, "udp" => true, _ => return None }))
}

/// IP[/N][:PORT]
pub fn allowed(v: &str) -> Option<(Ipv4Addr, u8, u16)> {
    let (net, port) = match v.split_once(':') {
        Some((n, p)) => (n, p.parse().ok().filter(|&p: &u16| p != 0)?),
        None => (v, 0),
    };
    let (ip, len) = match net.split_once('/') {
        Some((a, l)) => (a, l.parse().ok().filter(|&l: &u8| l <= 32)?),
        None => (net, 32),
    };
    Some((ip.parse().ok()?, len, port))
}

fn set(s: &OwnedFd, opt: i32, val: &[u8]) -> std::io::Result<()> {
    let r = unsafe { libc::setsockopt(s.as_raw_fd(), SOL_AIOS, opt, val.as_ptr().cast(), val.len() as u32) };
    if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

impl Net {
    pub fn isolated(&self) -> bool {
        self.mode != Mode::Host
    }

    /// 分ける前に: 外の口を bind して持つ (使われていれば、できないと言う)。はじめの 1 つは、出るほうを頼むためのもの
    pub fn open(&self) -> Result<Vec<OwnedFd>, String> {
        let sock = |udp: bool| {
            let kind = if udp { libc::SOCK_DGRAM } else { libc::SOCK_STREAM };
            let s = unsafe { libc::socket(libc::AF_INET, kind | libc::SOCK_CLOEXEC, 0) };
            if s < 0 { Err(format!("socket: {}", std::io::Error::last_os_error())) } else { Ok(unsafe { OwnedFd::from_raw_fd(s) }) }
        };
        let mut v = vec![sock(false)?];
        for &((ip, port, _), udp) in &self.publish {
            let s = sock(udp)?;
            let mut a: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            a.sin_family = libc::AF_INET as _;
            a.sin_port = port.to_be();
            a.sin_addr.s_addr = u32::from(ip).to_be();
            if unsafe { libc::bind(s.as_raw_fd(), (&raw const a).cast(), size_of_val(&a) as u32) } != 0 {
                return Err(format!("-p {}:{}: {}", ip, port, std::io::Error::last_os_error()));
            }
            v.push(s);
        }
        Ok(v)
    }

    /// 分けたあとに: いまの NET の口をあける。socks は、外の親が image の終わりまで持つ
    pub fn apply(&self, socks: &[OwnedFd]) -> Result<(), String> {
        let mut rules = Vec::new();
        let mut rule = |kind: u32, ip: Ipv4Addr, port: u16, inner: u16, prefix: u8| {
            rules.extend(kind.to_le_bytes());
            rules.extend(u32::from(ip).to_le_bytes());
            rules.extend(port.to_le_bytes());
            rules.extend(inner.to_le_bytes());
            rules.extend([prefix, 0, 0, 0]);
        };
        // 1024 より下のポートも (cap のない中のものが 80 番などを listen できるように: docker と同じ)
        rule(4, Ipv4Addr::UNSPECIFIED, 0, 0, 0);
        if self.mode == Mode::Out {
            rule(1, Ipv4Addr::UNSPECIFIED, 0, 0, 0);
            for l in std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default().lines() {
                if let Some(ip) = l.trim().strip_prefix("nameserver").and_then(|a| a.trim().parse().ok()) {
                    rule(2, ip, 53, 0, 32);
                }
            }
        }
        self.allow.iter().for_each(|&(ip, len, port)| rule(2, ip, port, 0, len));
        self.link.iter().for_each(|&(ip, port, inner)| rule(3, ip, port, inner, 0));
        // 戸口の fd は、ポート 2 つのところに
        self.peers.iter().for_each(|(d, ip)| rule(5, *ip, d.as_raw_fd() as u16, (d.as_raw_fd() >> 16) as u16, 0));
        if let Some((_, ip)) = &self.door {
            rule(6, *ip, 0, 0, 0);
        }
        let old = |e: std::io::Error| if e.raw_os_error() == Some(libc::ENOPROTOOPT) { "this kernel is too old (update aikernel, or --net host)".to_string() } else { e.to_string() };
        set(&socks[0], GATE_OUT, &rules).map_err(|e| format!("network: {}", old(e)))?;
        if let Some((d, _)) = &self.door {
            set(d, GATE_NET, &[]).map_err(|e| format!("network: {}", old(e)))?;
        }
        for (&((ip, port, inner), _), s) in self.publish.iter().zip(&socks[1..]) {
            set(s, GATE_PORT, &(inner as u32).to_le_bytes()).map_err(|e| format!("-p {}:{}:{}: {}", ip, port, inner, old(e)))?;
        }
        Ok(())
    }
}
