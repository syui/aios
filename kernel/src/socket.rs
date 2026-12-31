// BSD ソケットのシステムコール。AF_UNIX は unix.rs、AF_INET の TCP と UDP は inet.rs、ICMP の echo (ping) と raw は
// ここで smoltcp のソケットを使う
use crate::apparmor::InetOp;
use crate::cell::{Bkl, RefCell};
use crate::file::{self, FileRef, Kind};
use crate::inet::InetRef;
use crate::net;
use crate::proc;
use crate::unix::UnixRef;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use smoltcp::iface::SocketHandle;
use smoltcp::socket::{icmp, raw};
use smoltcp::wire::{IpAddress, IpEndpoint, IpListenEndpoint, IpProtocol, IpVersion, Ipv4Address};

const EAGAIN: i64 = 11;
const EFAULT: i64 = 14;
const EPERM: i64 = 1;
const EACCES: i64 = 13;
const ENOTSOCK: i64 = 88;
const ESOCKTNOSUPPORT: i64 = 94;
const ECONNABORTED: i64 = 103;
const ENOBUFS: i64 = 105;
const ENOPROTOOPT: i64 = 92;
const EPROTONOSUPPORT: i64 = 93;
const EOPNOTSUPP: i64 = 95;
const EAFNOSUPPORT: i64 = 97;
const EDESTADDRREQ: i64 = 89;
const EADDRINUSE: i64 = 98;
const ENETDOWN: i64 = 100;
const ENOTCONN: i64 = 107;
const ENETUNREACH: i64 = 101;
const ENOENT: i64 = 2;
const EBADF: i64 = 9;
const ERANGE: i64 = 34;
const EMSGSIZE: i64 = 90;
/// smoltcp の raw と ICMP のソケットの入れ物: 送るほうはいちばん大きいもの (IPv6 の頭と 65535 バイト) が 1 つ、受ける
/// ほうは 2 つ入る大きさ (Linux は lo で 65535 バイトまでの echo を送り受けする。raw は送ったものの折りかえしと答え)
const PKT_TX: usize = 40 + 65535;
const PKT_RX: usize = 2 * PKT_TX;
const ENODEV: i64 = 19;
const EADDRNOTAVAIL: i64 = 99;

const AF_UNIX: u64 = 1;
const AF_INET: u64 = 2;
const AF_INET6: u64 = 10;
const AF_NETLINK: u64 = 16;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_RAW: u64 = 3;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_PEEK: u64 = 0x2;
const MSG_CTRUNC: u32 = 0x8;
const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
const IPPROTO_ICMP: u64 = 1;
const IPPROTO_IGMP: u64 = 2;
/// 1 回の読み書きの上限 (Linux の MAX_RW_COUNT)
const MAX_RW: usize = 0x7fff_f000;

#[derive(PartialEq, Clone, Copy)]
enum Proto {
    /// ICMP の echo (Linux の ping ソケット: SOCK_DGRAM + IPPROTO_ICMP。aios ではだれでも ping できる: Linux の
    /// net.ipv4.ping_group_range を 0 2147483647 にしたもの)
    Icmp,
    /// raw の ICMP と IGMP (SOCK_RAW + IPPROTO_ICMP / IPPROTO_IGMP、root だけ)。受けるのは IP ヘッダーからのその
    /// プロトコルのものぜんぶ (traceroute が途中のルーターの「時間切れ」を受ける)。送るものには IP ヘッダーをつける。
    /// IGMP をマルチキャストに送ると、eth0 がその組に入っていれば IP_MULTICAST_LOOP で自分の IGMP にも (ip_mc_output:
    /// 問い合わせは igmp.rs が読む。raw のソケットには折りかえさない)
    Raw,
    /// raw の ICMPv6 (AF_INET6 の SOCK_RAW + IPPROTO_ICMPV6、root だけ: ping6 など。Linux の rawv6)。送るのも受けるのも
    /// ICMPv6 の頭から (IPv6 の頭はカーネルがつけ、はずす)。チェックサムはカーネルが (IPV6_CHECKSUM は 2 にきまり)。
    /// 受けるものは ICMP6_FILTER (type ごとのビット: 立っていれば捨てる) をとおったもの
    Raw6,
    /// ICMPv6 の echo (Linux の ping6 ソケット: AF_INET6 の SOCK_DGRAM + IPPROTO_ICMPV6、net/ipv6/ping.c。Icmp と同じく
    /// だれでも)。送るのも受けるのも ICMPv6 の頭から、チェックサムは smoltcp が
    Icmp6,
}

pub struct Socket {
    proto: Proto,
    handle: Option<SocketHandle>,
    /// 変わったときの知らせの口
    wake: Rc<net::Wake>,
    /// bind した場所 (ICMP は id)
    local: Option<IpListenEndpoint>,
    /// connect 先
    peer: Option<IpEndpoint>,
    pub nonblock: bool,
    /// /proc/PID/fd の socket:[N] の N と fstat の st_ino (作るときに決まる: AF_UNIX と AF_INET と同じ数え)
    ino: u64,
    /// setsockopt IP_TTL (なければ 64) / IPV6_UNICAST_HOPS
    ttl: Option<u8>,
    /// IPV6_MULTICAST_HOPS / IP_MULTICAST_TTL (raw のマルチキャストのあて先。なければ 1: Linux の np->mcast_hops と
    /// inet->mc_ttl)
    mc_hops: Option<u8>,
    /// IP_MULTICAST_LOOP / IPV6_MULTICAST_LOOP (raw の IGMP と MLD: 自分にも折りかえす。既定 1)
    mc_loop: bool,
    /// IPV6_HOPOPTS (Raw6: 送るものにつける hop-by-hop。空ならつけない)
    hopopts: Vec<u8>,
    /// raw の IPv4 のプロトコル (ICMP 1 か IGMP 2)
    ipproto: u8,
    /// 分けた NET (ns.rs) の中: どこへも送れない
    isolated: bool,
    /// ICMP6_FILTER (Raw6。0 はみなとおす)
    filter6: [u32; 8],
    /// 入っているマルチキャストの組 (IP_ADD_MEMBERSHIP、IPV6_JOIN_GROUP、送り元のしぼり: inet.rs の mc_holder。
    /// はじめて使うときに作る)
    mc: Option<crate::inet::InetRef>,
    /// 作ったプロセスの fsuid (sk_uid: /proc/net/raw の uid) と NET
    uid: u32,
    netns: u64,
    /// SOL_SOCKET の値 (SO_ATTACH_FILTER など: sk_set と sk_get)
    sk: SkOpts,
    /// bind で決めたもの (sk_userlocks の SOCK_BINDADDR_LOCK 1 と SOCK_BINDPORT_LOCK 2: AF_UNSPEC の connect でのこす)
    locks: u8,
}

/// 作ったソケット (/proc/net/raw と sockstat が数える。作った順)
static ALL: Bkl<Vec<alloc::rc::Weak<RefCell<Socket>>>> = Bkl::new(Vec::new());

/// raw のソケットの受けるもののしぼり (raw_v4_match と raw_v6_match): smoltcp の raw が受けるときに raw_filter が見る。
/// ソケットは recv のあいだ借りられているので、ソケットの外に (ino ごと。sync_match が写す)
struct RawMatch {
    /// connect した相手と、bind (connect) した自分の番地
    peer: Option<IpAddress>,
    local: Option<IpAddress>,
    mc: Option<InetRef>,
    filter6: [u32; 8],
    /// SO_ATTACH_FILTER
    prog: Option<alloc::sync::Arc<crate::sockfilter::Prog>>,
    /// ICMP のエラーを届けるもの (icmp_err と icmp6_err): 種類、raw の IPv4 のプロトコル、ping の echo の id、NET
    proto: Proto,
    ipproto: u8,
    ident: Option<u16>,
    netns: u64,
    wake: Rc<net::Wake>,
}

static MATCH: Bkl<alloc::collections::BTreeMap<u64, RawMatch>> = Bkl::new(alloc::collections::BTreeMap::new());

/// smoltcp の raw のソケット (key は ino) が受けるか: connect した相手から、bind した番地あてのもの。組あては、IPv4 は
/// 組の送り元のしぼり (ip_mc_sf_allow)、IPv6 は番地を bind したものだけ inet6_mc_check。ICMPv6 は ICMP6_FILTER も
/// (icmpv6_filter: type のビットが立っているもの、ICMPv6 の頭の 4 バイトがないものは受けない)。受けるものには
/// SO_ATTACH_FILTER (raw_rcv_skb と rawv6_rcv_skb の sk_filter)。答えは IP の頭からのこす長さ
fn raw_filter(key: u64, ip: &smoltcp::wire::IpRepr, payload: &[u8]) -> Option<usize> {
    let Some(m) = MATCH.get().get(&key) else { return Some(usize::MAX) };
    if !raw_match(m, ip, payload) {
        return None;
    }
    match &m.prog {
        Some(p) => raw_prog(p, ip, payload, matches!(ip, smoltcp::wire::IpRepr::Ipv6(_))),
        None => Some(usize::MAX),
    }
}

/// smoltcp の ping のソケット (key は ino) が受けるか: echo の答えだけ (ping_rcv。smoltcp は id のあう要求も渡す)。
/// SO_ATTACH_FILTER は ICMP の頭から (ping_queue_rcv_skb の sk_filter)。答えは ICMP の頭からのこす長さ
fn ping_filter(key: u64, ip: &smoltcp::wire::IpRepr, msg: &[u8]) -> Option<usize> {
    let v6 = matches!(ip, smoltcp::wire::IpRepr::Ipv6(_));
    if msg.first() != Some(&if v6 { 129 } else { 0 }) {
        return None;
    }
    // 同じ id の ping と ping6 は、それぞれの版の答えだけ
    let m = MATCH.get();
    let m = m.get(&key)?;
    if (m.proto == Proto::Icmp6) != v6 {
        return None;
    }
    let prog = m.prog.clone();
    match prog {
        Some(p) => raw_prog(&p, ip, msg, true).map(|k| k - ip.header_len()),
        None => Some(usize::MAX),
    }
}

/// SO_ATTACH_FILTER を動かす: skb は MAC の頭 (0 の番地)、IP の頭 (smoltcp が作りなおしたもの。受けるものと同じ)、
/// 中身。skb->data は at_payload なら中身 (ICMP の頭)、でなければ IP の頭。自分の番地からのものは lo、ほかは eth0。
/// 答えは IP の頭からのこす長さ
fn raw_prog(p: &crate::sockfilter::Prog, ip: &smoltcp::wire::IpRepr, payload: &[u8], at_payload: bool) -> Option<usize> {
    let hl = ip.header_len();
    let (v6, own, pkttype) = match (ip.src_addr(), ip.dst_addr()) {
        (IpAddress::Ipv4(s), IpAddress::Ipv4(d)) => {
            let b = crate::nfhook::is_bcast_or_mcast(d.to_bits()) as u8;
            (false, crate::nfhook::is_local(s.to_bits()), if d.is_multicast() { 2 } else { b })
        }
        (IpAddress::Ipv6(s), IpAddress::Ipv6(d)) => {
            let own = s.is_loopback() || crate::addrconf::is_mine(s.to_bits());
            (true, own, if d.is_multicast() { 2 } else { 0 })
        }
        #[allow(unreachable_patterns)]
        _ => return None,
    };
    let protocol: u16 = if v6 { 0x86dd } else { 0x0800 };
    let mut buf = alloc::vec![0u8; 14 + hl + payload.len()];
    buf[12..14].copy_from_slice(&protocol.to_be_bytes());
    ip.emit(&mut buf[14..14 + hl], &smoltcp::phy::ChecksumCapabilities::default());
    buf[14 + hl..].copy_from_slice(payload);
    let (dev, pkttype) = if own { ((1, 772), 0) } else { ((crate::netlink::ETH_INDEX, 1), pkttype) };
    let data = if at_payload { 14 + hl } else { 14 };
    let skb = crate::sockfilter::Skb {
        buf: &buf,
        data,
        net: 14,
        mac: Some(0),
        protocol,
        pkttype,
        mark: 0,
        queue: 0,
        hash: 0,
        dev: Some(dev),
    };
    crate::sockfilter::trim(p, &skb, 1).map(|k| k + (data - 14))
}

/// raw_v4_match と raw_v6_match (raw_filter)
fn raw_match(m: &RawMatch, ip: &smoltcp::wire::IpRepr, payload: &[u8]) -> bool {
    let (src, dst) = (ip.src_addr(), ip.dst_addr());
    if m.peer.is_some_and(|p| p != src) {
        return false;
    }
    match (src, dst) {
        (IpAddress::Ipv4(s), IpAddress::Ipv4(d)) => {
            let mc = || crate::inet::mc4_allow(m.mc.as_ref(), d.to_bits(), s.to_bits(), crate::netlink::ETH_INDEX);
            m.local.is_none_or(|l| l == dst) && (!d.is_multicast() || mc())
        }
        (IpAddress::Ipv6(s), IpAddress::Ipv6(d)) => {
            if payload.len() < 4 || (m.filter6[payload[0] as usize >> 5] >> (payload[0] & 31)) & 1 != 0 {
                return false;
            }
            m.local.is_none_or(|l| l == dst || (d.is_multicast() && crate::inet::mc6_allow(m.mc.as_ref(), d.to_bits(), s.to_bits())))
        }
        #[allow(unreachable_patterns)]
        _ => false,
    }
}

/// 自分あての ICMP のエラー (IP の頭から。受けた口 ifindex) を raw と ping のソケットに (icmp_unreach と
/// icmp_socket_deliver): 中のプロトコルの raw のソケットみなに (raw_icmp_error の raw_v4_match: 中の送り元が自分、
/// 中のあて先が相手)、中が echo の要求ならその id の ping のソケット 1 つに (icmp_err と ping_lookup: bind した番地は
/// 外のあて先と)。info は frag needed の MTU と parameter problem の場所
pub fn icmp_err(ip: &[u8], ifindex: u32) {
    let be32 = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let Some(p) = crate::inet::icmp4_parse(ip) else { return };
    let (typ, code, info, inner) = p;
    let iihl = (inner[0] & 15) as usize * 4;
    let a = |x: u32| IpAddress::Ipv4(Ipv4Address::from_bits(x));
    let (isrc, idst, iproto, l4) = (be32(&inner[12..]), be32(&inner[16..]), inner[9], &inner[iihl..]);
    let echo = (iproto == 1 && l4[0] == 8 && l4[1] == 0).then(|| u16::from_be_bytes([l4[4], l4[5]]));
    let mut ping = false;
    let mut hits = Vec::new();
    let mut bells = Vec::new();
    for m in MATCH.get().values().filter(|m| m.netns == 0) {
        let hit = match m.proto {
            Proto::Raw => m.ipproto == iproto && m.peer.is_none_or(|p| p == a(idst)) && m.local.is_none_or(|l| l == a(isrc)),
            Proto::Icmp => !ping && echo.is_some() && m.ident == echo && m.local.is_none_or(|l| l == a(be32(&ip[16..]))),
            Proto::Raw6 | Proto::Icmp6 => false,
        };
        if let Some(u) = m.mc.clone().filter(|_| hit) {
            ping |= m.proto == Proto::Icmp;
            hits.push((u, m.proto == Proto::Icmp, m.peer.is_some()));
            bells.push(m.wake.clone());
        }
    }
    for (u, ping, connected) in &hits {
        let e = crate::inet::IcmpErr {
            v6: false,
            ping: *ping,
            typ,
            code,
            info,
            to: idst as u128,
            offender: be32(&ip[12..]) as u128,
            local: be32(&ip[16..]) as u128,
            ifindex,
            data: l4,
        };
        crate::inet::sk_icmp_err(u, &e, *connected);
    }
    bells.iter().for_each(|w| w.ring());
}

/// 自分あての ICMPv6 のエラー (IPv6 の頭から。中は ICMPv6 のもの: at はその頭の場所) を raw の ICMPv6 のソケットに
/// (icmpv6_notify の raw6_icmp_error と rawv6_err: raw_v6_match は中の送り元が自分、中のあて先が相手)。中が echo の
/// 要求なら、その id の ping6 のソケット (bind した番地は外のあて先と同じもの) のはじめの 1 つにも (icmpv6_err の
/// ping_err と ping_lookup)
pub fn icmp6_err(ip: &[u8], at: usize, ifindex: u32) {
    let a6 = |o: usize| u128::from_be_bytes(ip[o..o + 16].try_into().unwrap());
    let a = |x: u128| IpAddress::Ipv6(smoltcp::wire::Ipv6Address::from_bits(x));
    let end = (40 + u16::from_be_bytes([ip[4], ip[5]]) as usize).min(ip.len());
    let (isrc, idst) = (a6(48 + 8), a6(48 + 24));
    let l4 = ip.get(at..end).unwrap_or(&[]);
    let echo = (l4.len() >= 8 && l4[..2] == [128, 0]).then(|| u16::from_be_bytes([l4[4], l4[5]]));
    let raw = |m: &RawMatch| m.proto == Proto::Raw6 && m.peer.is_none_or(|p| p == a(idst)) && m.local.is_none_or(|l| l == a(isrc));
    let ping = |m: &RawMatch| m.proto == Proto::Icmp6 && echo.is_some() && m.ident == echo && m.local.is_none_or(|l| l == a(a6(24)));
    let mut hits: Vec<(InetRef, bool, bool)> = Vec::new();
    let mut bells = Vec::new();
    for m in MATCH.get().values().filter(|m| m.netns == 0) {
        let p = ping(m) && !hits.iter().any(|h| h.1);
        if let Some(u) = m.mc.clone().filter(|_| p || raw(m)) {
            hits.push((u, p, m.peer.is_some()));
            bells.push(m.wake.clone());
        }
    }
    for (u, ping, connected) in &hits {
        let e = crate::inet::IcmpErr {
            v6: true,
            ping: *ping,
            typ: ip[40],
            code: ip[41],
            info: u32::from_be_bytes([ip[44], ip[45], ip[46], ip[47]]),
            to: idst,
            offender: a6(8),
            local: a6(24),
            ifindex,
            data: l4,
        };
        crate::inet::sk_icmp_err(u, &e, *connected);
    }
    bells.iter().for_each(|w| w.ring());
}

pub type SockRef = Rc<RefCell<Socket>>;

static NEXT_ID: Bkl<u16> = Bkl::new(49152);

/// ICMP の echo の id (空いているもの)
fn next_id() -> u16 {
    let p = *NEXT_ID.get();
    *NEXT_ID.get() = if p == 65535 { 49152 } else { p + 1 };
    p
}

fn n() -> Result<&'static mut net::Net, i64> {
    net::get().ok_or(-ENETDOWN)
}

fn raw_sock(h: SocketHandle) -> &'static mut raw::Socket<'static> {
    net::get().unwrap().sockets.get_mut::<raw::Socket>(h)
}

fn icmp_sock(h: SocketHandle) -> &'static mut icmp::Socket<'static> {
    net::get().unwrap().sockets.get_mut::<icmp::Socket>(h)
}

/// インターネットのチェックサム (RFC 1071)
fn inet_checksum(b: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    for c in b.chunks(2) {
        sum += u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]) as u32;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// raw と ping のソケットから受けとる (Socket::recv)。なければ、借りを返してから眠って待つ (SO_RCVTIMEO か、recvmmsg の締め切りが
/// あればそこまで): 借りたまま眠ると、ほかのスレッドの送る、poll、fstat が 2 重に借りて、カーネルごと止まる
fn smol_recv(s: &Rc<RefCell<Socket>>, buf: &mut [u8], dontwait: bool, peek: bool) -> Result<(usize, Option<IpEndpoint>, usize), i64> {
    let mut end = None;
    loop {
        net::poll();
        let r = s.borrow_mut().recv(buf, peek);
        if !matches!(r, Err(e) if e == -EAGAIN) {
            return r;
        }
        let (nb, timeo) = {
            let s = s.borrow();
            (s.nonblock || dontwait, s.mc.as_ref().map_or(0, |u| crate::inet::timeos(u).0))
        };
        if nb {
            return Err(-EAGAIN);
        }
        let deadline = proc::wait_end(timeo, &mut end);
        let key = s.borrow().wake.key();
        if deadline == 0 {
            proc::sleep(key)?;
        } else if !proc::sleep_until(key, deadline)? {
            return Err(-EAGAIN);
        }
    }
}

/// raw と ping のソケットから送る (Socket::send)。送る列がいっぱいなら、空くまで待つ (SO_SNDTIMEO があればそこまで: EAGAIN)。
/// 近所さがしのあいだにためきれないものは捨てて、送ったことにする (net::tx_room)
fn smol_send(s: &Rc<RefCell<Socket>>, buf: &[u8], to: Option<IpEndpoint>, flags: u64) -> Result<usize, i64> {
    let t0 = crate::timer::ticks();
    loop {
        let r = s.borrow_mut().send(buf, to, flags);
        if !matches!(r, Err(e) if e == -EAGAIN) {
            return r;
        }
        let (h, nb, timeo) = {
            let s = s.borrow();
            (s.handle, s.nonblock || flags & MSG_DONTWAIT != 0, s.mc.as_ref().map_or(0, |u| crate::inet::timeos(u).1))
        };
        let Some(h) = h else { return Err(-EAGAIN) };
        if !net::tx_room(h, nb, t0, timeo)? {
            return Ok(buf.len());
        }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        MATCH.get().remove(&self.ino);
        if let Some(u) = self.mc.take() {
            crate::inet::mc_release(&u);
        }
        let Some(h) = self.handle.take() else { return };
        if let Some(n) = net::get() {
            n.sockets.remove(h);
        }
    }
}

/// raw と ping のソケットで inet.rs の組に渡す option: raw の ICMPv6 は SOL_IPV6 の IPV6_ADD / DROP_MEMBERSHIP、
/// IPV6_MULTICAST_ALL、MCAST_*、ほかは SOL_IP の IP_ADD_MEMBERSHIP から IP_MULTICAST_ALL まで
fn mc_opt(raw6: bool, level: u64, opt: u64) -> bool {
    if raw6 { level == 41 && matches!(opt, 20 | 21 | 29 | 42..=48) } else { level == 0 && matches!(opt, 35..=49) }
}

/// 組を持つもの (inet.rs) に渡す option: 組のもの (mc_opt) と、エラーの行列のもの (IP_PKTINFO、IP_MTU_DISCOVER、
/// IP_RECVERR と IPV6_MTU_DISCOVER、IPV6_RECVERR、IPV6_RECVPKTINFO)
fn holder_opt(raw6: bool, level: u64, opt: u64) -> bool {
    let err = match (raw6, level) {
        (true, 41) => matches!(opt, 23 | 25 | 49),
        (false, 0) => matches!(opt, 8 | 10 | 11),
        _ => false,
    };
    err || mc_opt(raw6, level, opt)
}

/// ちがう版の level (raw の ICMPv6 の SOL_IP と、IPv4 の SOL_IPV6): ENOPROTOOPT (ipv6_setsockopt は SOCK_RAW の SOL_IP
/// を UDP に渡さず、ip_setsockopt は SOL_IP のほかを見ない)
fn other_level(raw6: bool, level: u64) -> bool {
    level == if raw6 { 0 } else { 41 }
}

impl Socket {
    fn new(proto: Proto, ipproto: u8, flags: u64, isolated: bool) -> Socket {
        Socket {
            proto,
            handle: None,
            wake: net::Wake::new(0),
            local: None,
            peer: None,
            nonblock: flags & SOCK_NONBLOCK != 0,
            ino: crate::unix::new_ino(),
            ttl: None,
            mc_hops: None,
            mc_loop: true,
            hopopts: Vec::new(),
            ipproto,
            isolated,
            filter6: [0; 8],
            mc: None,
            uid: proc::current_cred_ref().fsuid,
            netns: crate::ns::net().unwrap_or(0),
            sk: SkOpts::new(),
            locks: 0,
        }
    }

    /// AF_INET6 のもの (raw の ICMPv6 と ping6)
    fn v6(&self) -> bool {
        matches!(self.proto, Proto::Raw6 | Proto::Icmp6)
    }

    /// ping と ping6 (echo の id を持つもの)
    fn ping(&self) -> bool {
        matches!(self.proto, Proto::Icmp | Proto::Icmp6)
    }

    /// 組を持つもの (はじめてなら作る)
    fn mc(&mut self) -> crate::inet::InetRef {
        if let Some(u) = &self.mc {
            return u.clone();
        }
        let family = if self.v6() { AF_INET6 } else { AF_INET } as u16;
        let u = crate::inet::mc_holder(family);
        self.mc = Some(u.clone());
        self.sync_match();
        u
    }

    /// sk_set と sk_get にわたす種類
    fn sk_kind(&self) -> SkKind {
        SkKind {
            unix: false,
            tcp: false,
            udp: false,
            tcp_closed: false,
            reuseport: false,
            bound_dev: 0,
            netns: self.netns,
        }
    }

    /// raw_filter と ping_filter が見るものを写す (作ったとき、bind、connect、組、ICMP6_FILTER、SO_ATTACH_FILTER)
    fn sync_match(&self) {
        {
            let m = RawMatch {
                peer: self.peer.map(|p| p.addr),
                local: self.local.and_then(|l| l.addr),
                mc: self.mc.clone(),
                filter6: self.filter6,
                prog: self.sk.filter.clone(),
                proto: self.proto,
                ipproto: self.ipproto,
                ident: self.local.map(|l| l.port).filter(|_| self.ping() && self.handle.is_some()),
                netns: self.netns,
                wake: self.wake.clone(),
            };
            MATCH.get().insert(self.ino, m);
        }
        if let Some(u) = &self.mc {
            crate::inet::set_sk(u, &self.sk);
        }
    }

    /// sk_err があれば読む前に返して消す (__skb_try_recv_datagram の sock_error: ICMP のエラー)
    fn sock_error(&self) -> Result<(), i64> {
        match self.mc.as_ref().map(crate::inet::take_err) {
            Some(e) if e != 0 => Err(e),
            _ => Ok(()),
        }
    }

    /// IPv4 の送る大きさ (__ip_append_data): IP_MTU_DISCOVER が DO、PROBE か INTERFACE なら口の MTU (lo は 65535、
    /// eth0 は 1500)、ほかは断片にして 65535 まで。入らなければ IP_RECVERR で SO_EE_ORIGIN_LOCAL (ee_info は MTU) を
    /// 残して EMSGSIZE
    fn mtu_check4(&mut self, len: usize, dst: u32) -> Result<(), i64> {
        let u = self.mc();
        let mtu = if dst >> 24 == 127 || crate::nfhook::is_local(dst) { 65535 } else { 1500 };
        let max = if matches!(crate::inet::pmtudisc(&u), 2..=4) { mtu } else { 65535 };
        if 20 + len <= max as usize {
            return Ok(());
        }
        crate::inet::local_error(&u, false, (dst as u128, 0), mtu);
        Err(-EMSGSIZE)
    }

    /// peek なら読んだものを取りださない (MSG_PEEK)。答えは (写した長さ、送り元、データグラムの長さ: MSG_TRUNC)
    /// なければ待たずに EAGAIN (待つのは smol_recv)
    fn recv(&mut self, buf: &mut [u8], peek: bool) -> Result<(usize, Option<IpEndpoint>, usize), i64> {
        match self.proto {
            // IP ヘッダーからぜんぶ。送り元は IP ヘッダーの中
            Proto::Raw => {
                let h = self.bind_raw()?;
                self.sock_error()?;
                let s = raw_sock(h);
                if !s.can_recv() {
                    return Err(-EAGAIN);
                }
                let pkt = if peek { s.peek() } else { s.recv() }.map_err(|_| crate::why::inval())?;
                let n = pkt.len().min(buf.len());
                buf[..n].copy_from_slice(&pkt[..n]);
                let from = (pkt.len() >= 20).then(|| IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::new(pkt[12], pkt[13], pkt[14], pkt[15])), 0));
                Ok((n, from, pkt.len()))
            }
            // ICMPv6 の頭から。送り元は IPv6 の頭の中 (link-local なら scope は eth0)。ICMP6_FILTER は受けるときに
            // (raw_filter)
            Proto::Raw6 => {
                let h = self.bind_raw()?;
                loop {
                    self.sock_error()?;
                    let s = raw_sock(h);
                    if s.can_recv() {
                        let mut pkt = vec![0u8; PKT_TX];
                        let k = if peek { s.peek_slice(&mut pkt) } else { s.recv_slice(&mut pkt) }.map_err(|_| crate::why::inval())?;
                        if k < 41 {
                            if peek {
                                let _ = s.recv_slice(&mut pkt);
                            }
                            continue;
                        }
                        let n = (k - 40).min(buf.len());
                        buf[..n].copy_from_slice(&pkt[40..40 + n]);
                        let from = smoltcp::wire::Ipv6Address::from_bits(u128::from_be_bytes(pkt[8..24].try_into().unwrap()));
                        return Ok((n, Some(IpEndpoint::new(IpAddress::Ipv6(from), 0)), k - 40));
                    }
                    return Err(-EAGAIN);
                }
            }
            // ICMP と ICMPv6 の echo reply (IP ヘッダーなし、ICMP ヘッダーから)
            Proto::Icmp | Proto::Icmp6 => {
                let h = self.bind_icmp()?;
                self.sock_error()?;
                let s = icmp_sock(h);
                if !s.can_recv() {
                    return Err(-EAGAIN);
                }
                let (pkt, from) = if peek { s.peek() } else { s.recv() }.map_err(|_| crate::why::inval())?;
                let n = pkt.len().min(buf.len());
                buf[..n].copy_from_slice(&pkt[..n]);
                Ok((n, Some(IpEndpoint::new(from, 0)), pkt.len()))
            }
        }
    }

    /// AF_UNSPEC の connect (__udp_disconnect): 相手を忘れ、bind で決めていなければ番地と ping の id も手放す
    fn disconnect(&mut self) {
        self.peer = None;
        let (addr, port) = (self.locks & 1 != 0, self.locks & 2 != 0 || !self.ping());
        if let Some(l) = &mut self.local {
            l.addr = l.addr.filter(|_| addr);
            l.port = if port { l.port } else { 0 };
        }
        if !port {
            let h = self.handle.take();
            if let (Some(h), Some(n)) = (h, net::get()) {
                n.sockets.remove(h);
            }
        }
        self.sync_match();
    }

    fn send(&mut self, buf: &[u8], to: Option<IpEndpoint>, flags: u64) -> Result<usize, i64> {
        if self.isolated {
            return Err(-ENETUNREACH);
        }
        match self.proto {
            // ICMP と IGMP のメッセージに IP ヘッダーをつけて送る (Linux の raw で IP_HDRINCL なしと同じ。TTL は
            // マルチキャストなら IP_MULTICAST_TTL)
            Proto::Raw => {
                let to = to.or(self.peer).ok_or(-EDESTADDRREQ)?;
                let IpAddress::Ipv4(dst) = to.addr else { return Err(-EAFNOSUPPORT) };
                if !net::routed4(dst.to_bits()) {
                    return Err(-ENETUNREACH);
                }
                let h = self.bind_raw()?;
                // raw_sendmsg は 65535 バイトまで、IP の頭をつけたものは ip_append_data が
                if buf.len() > 65535 {
                    return Err(-EMSGSIZE);
                }
                self.mtu_check4(buf.len(), dst.to_bits())?;
                if !raw_sock(h).can_send() {
                    return Err(-EAGAIN);
                }
                let total = 20 + buf.len();
                let mc = dst.is_multicast();
                let mut pkt = alloc::vec![0u8; total];
                pkt[0] = 0x45;
                pkt[2..4].copy_from_slice(&(total as u16).to_be_bytes());
                pkt[8] = if mc { self.mc_hops.unwrap_or(1) } else { self.ttl.unwrap_or(64) };
                pkt[9] = self.ipproto;
                // 送り元は道のもの (127.0.0.0/8 へは lo の 127.0.0.1)
                let src = if dst.octets()[0] == 127 { [127, 0, 0, 1] } else { net::addr().octets() };
                pkt[12..16].copy_from_slice(&src);
                pkt[16..20].copy_from_slice(&dst.octets());
                let sum = inet_checksum(&pkt[..20]);
                pkt[10..12].copy_from_slice(&sum.to_be_bytes());
                pkt[20..].copy_from_slice(buf);
                // ip_mc_output (eth0 がその組のその送り元を受けるとき: ip_check_mc_rcu の RTCF_LOCAL。IGMP は入って
                // いれば): IP_MULTICAST_LOOP なら自分にも、TTL 0 は外に出さない。IGMP は igmp.rs が読み、raw の
                // ソケットは net.rs の mc_loop から
                let (eth, g) = (crate::netlink::ETH_INDEX, u32::from_be_bytes(dst.octets()));
                let (igmp, src) = (self.ipproto == 2, u32::from_be_bytes([pkt[12], pkt[13], pkt[14], pkt[15]]));
                let local = mc && if igmp { crate::igmp::has(eth, g) } else { crate::igmp::accepts(eth, g, src) };
                let u = self.mc();
                let want = crate::inet::raw_tx_want(&u, &mut self.sk);
                if !local || pkt[8] != 0 {
                    raw_sock(h).send_slice(&pkt).map_err(|_| -EAGAIN)?;
                    crate::inet::raw_tx_wait(&u, want, false, (self.ipproto, None), g as u128);
                }
                if local && self.mc_loop {
                    if igmp {
                        crate::igmp::rx(eth, &pkt);
                    }
                    net::mc_loop(&pkt);
                }
                net::poll();
                Ok(buf.len())
            }
            // ICMPv6 のメッセージに IPv6 の頭をつけて (rawv6_sendmsg: 送り元は道の送り元のえらびかた、hop limit は
            // IPV6_UNICAST_HOPS か口のもの (マルチキャストは IPV6_MULTICAST_HOPS、既定 1)、チェックサムは擬似ヘッダー
            // から)。IPV6_HOPOPTS があれば hop-by-hop をはさむ (ipv6_push_nfrag_opts。写しの smoltcp の raw が、
            // hop-by-hop のうしろが ICMPv6 のものも出す)
            Proto::Raw6 => {
                let to = to.or(self.peer).ok_or(-EDESTADDRREQ)?;
                let IpAddress::Ipv6(dst) = to.addr else { return Err(-EAFNOSUPPORT) };
                let dst = dst.to_bits();
                if buf.len() < 4 {
                    return Err(crate::why::inval());
                }
                if buf.len() > 65535 {
                    return Err(-90);
                }
                let h = self.bind_raw()?;
                if !raw_sock(h).can_send() {
                    return Err(-EAGAIN);
                }
                // 自分の番地あて (::1 も) は lo から
                let lo = crate::addrconf::to_me(dst);
                let src = if lo {
                    dst
                } else {
                    crate::addrconf::lookup(dst).ok_or_else(|| crate::addrconf::no_route(0))?;
                    crate::addrconf::source_for(dst).ok_or(-ENETUNREACH)?
                };
                let mc = dst >> 120 == 0xff;
                let hops = if mc { self.mc_hops.unwrap_or(1) } else { self.ttl.unwrap_or(crate::addrconf::hop_limit()) };
                // ip6_finish_output2: eth0 がその送り元から受ける組あてのものは IPV6_MULTICAST_LOOP なら自分にも (MLD
                // の問い合わせは mld.rs が読み、raw のソケットと echo の答えは net.rs の mc_loop から)、そのとき
                // hop limit 0 なら外に出さない
                let looped = mc && self.mc_loop && crate::mld::accepts(crate::netlink::ETH_INDEX, dst, src);
                let wire = !looped || hops != 0;
                let hbh = &self.hopopts[..];
                let mut pkt = Vec::with_capacity(40 + hbh.len() + buf.len());
                pkt.extend_from_slice(&[0x60, 0, 0, 0]);
                pkt.extend_from_slice(&((hbh.len() + buf.len()) as u16).to_be_bytes());
                pkt.extend_from_slice(&[if hbh.is_empty() { 58 } else { 0 }, hops]);
                pkt.extend_from_slice(&src.to_be_bytes());
                pkt.extend_from_slice(&dst.to_be_bytes());
                pkt.extend_from_slice(hbh);
                if !hbh.is_empty() {
                    pkt[40] = 58;
                }
                let o = 40 + hbh.len();
                pkt.extend_from_slice(buf);
                pkt[o + 2..o + 4].copy_from_slice(&[0, 0]);
                let sum = crate::addrconf::icmp6_sum(src, dst, &pkt[o..]);
                pkt[o + 2..o + 4].copy_from_slice(&sum.to_be_bytes());
                // ファイアウォール (ip6_local_out: 自分あては lo の 4 つ、外へは LOCAL_OUT と POST_ROUTING)。落ちたら EPERM、
                // 返すもの (reject) は受け取りの列へ。通ったものは net.rs が通しなおさない
                if crate::nfhook::active() {
                    let sk = proc::current().cred.uid;
                    let sk = Some((sk, proc::current().cred.gid));
                    let mut p = pkt.clone();
                    let path = if lo { crate::nfhook::lo(&mut p, sk, 0, 0) } else { crate::nfhook::out_eth(&mut p, sk, 0, 0) };
                    match path {
                        crate::nfhook::Path::Pass if wire => net::raw6_passed(pkt.clone()),
                        crate::nfhook::Path::Pass => {}
                        crate::nfhook::Path::Out(r, w) | crate::nfhook::Path::In(r, w) => {
                            if let Some(r) = r {
                                net::inject6(r);
                                net::poll();
                            }
                            crate::why::firewall(&w.text());
                            return Err(-EPERM);
                        }
                    }
                }
                let u = self.mc();
                let want = crate::inet::raw_tx_want(&u, &mut self.sk);
                if wire {
                    raw_sock(h).send_slice(&pkt).map_err(|_| -EAGAIN)?;
                    crate::inet::raw_tx_wait(&u, want, true, (58, None), dst);
                }
                if looped {
                    crate::mld::query(&pkt);
                    net::mc_loop(&pkt);
                }
                net::poll();
                Ok(buf.len())
            }
            // ICMP と ICMPv6 の echo request (ping_v4_sendmsg と ping_v6_sendmsg): はじめに id を決め
            // (inet_send_prepare の autobind)、ping_common_sendmsg のたしかめ (65535 バイトまで、ICMP の頭、MSG_OOB、
            // code 0 の echo の要求)、それからあて先 (v4 に写した v6 の番地は EINVAL)。id をこのソケットの番号にする。
            // チェックサムは v4 はここで、v6 は smoltcp が
            Proto::Icmp | Proto::Icmp6 => {
                let v6 = self.proto == Proto::Icmp6;
                let h = self.bind_icmp()?;
                if buf.len() > 65535 {
                    return Err(-EMSGSIZE);
                }
                if buf.len() < 8 {
                    return Err(crate::why::inval());
                }
                if flags & crate::inet::MSG_OOB != 0 {
                    return Err(-EOPNOTSUPP);
                }
                if buf[..2] != [if v6 { 128 } else { 8 }, 0] {
                    return Err(crate::why::inval());
                }
                let to = to.or(self.peer).ok_or(-EDESTADDRREQ)?;
                let dst = match to.addr {
                    IpAddress::Ipv4(d) if !v6 => d.to_bits() as u128,
                    IpAddress::Ipv6(d) if v6 && d.to_bits() >> 32 == 0xffff => return Err(crate::why::inval()),
                    IpAddress::Ipv6(d) if v6 => d.to_bits(),
                    _ => return Err(-EAFNOSUPPORT),
                };
                if v6 && !crate::addrconf::to_me(dst) && crate::addrconf::lookup(dst).is_none() {
                    return Err(crate::addrconf::no_route(0));
                }
                if !v6 && !net::routed4(dst as u32) {
                    return Err(-ENETUNREACH);
                }
                if !v6 {
                    self.mtu_check4(buf.len(), dst as u32)?;
                }
                let id = self.local.map_or(0, |l| l.port);
                let mut pkt = buf.to_vec();
                pkt[4..6].copy_from_slice(&id.to_be_bytes());
                pkt[2..4].copy_from_slice(&[0, 0]);
                if !v6 {
                    let sum = inet_checksum(&pkt);
                    pkt[2..4].copy_from_slice(&sum.to_be_bytes());
                }
                let u = self.mc();
                let want = crate::inet::raw_tx_want(&u, &mut self.sk);
                icmp_sock(h).send_slice(&pkt, to.addr).map_err(|_| -EAGAIN)?;
                crate::inet::raw_tx_wait(&u, want, v6, (if v6 { 58 } else { 1 }, Some(id)), dst);
                net::poll();
                Ok(buf.len())
            }
        }
    }

    fn bind_raw(&mut self) -> Result<SocketHandle, i64> {
        if let Some(h) = self.handle {
            return Ok(h);
        }
        let (ver, proto) = match (&self.proto, self.ipproto) {
            (Proto::Raw6, _) => (IpVersion::Ipv6, IpProtocol::Icmpv6),
            (_, 2) => (IpVersion::Ipv4, IpProtocol::Igmp),
            _ => (IpVersion::Ipv4, IpProtocol::Icmp),
        };
        let mut sock = raw::Socket::new(ver, proto, raw::PacketBuffer::sized(16, PKT_RX), raw::PacketBuffer::sized(16, PKT_TX));
        sock.set_filter(Some((raw_filter, self.ino)));
        let h = n()?.sockets.add(sock);
        net::belongs(h, Some(self.wake.clone()));
        self.handle = Some(h);
        Ok(h)
    }

    /// setsockopt IP_TTL: 送るものの TTL (bind していれば、すぐ smoltcp のソケットに)
    fn set_ttl(&mut self, ttl: Option<u8>) {
        self.ttl = ttl;
        if let Some(h) = self.handle.filter(|_| self.ping()) {
            icmp_sock(h).set_hop_limit(ttl);
        }
    }

    /// ICMP も送る前に自動で bind する (id は空いている番号)
    fn bind_icmp(&mut self) -> Result<SocketHandle, i64> {
        if let Some(h) = self.handle {
            return Ok(h);
        }
        let mut sock = icmp::Socket::new(icmp::PacketBuffer::sized(16, PKT_RX), icmp::PacketBuffer::sized(16, PKT_TX));
        let id = self.local.map(|l| l.port).filter(|&p| p != 0).unwrap_or_else(next_id);
        sock.bind(icmp::Endpoint::Ident(id)).map_err(|_| -EADDRINUSE)?;
        sock.set_hop_limit(self.ttl);
        sock.set_filter(Some((ping_filter, self.ino)));
        let h = n()?.sockets.add(sock);
        net::belongs(h, Some(self.wake.clone()));
        let addr = self.local.and_then(|l| l.addr);
        self.local = Some(IpListenEndpoint { addr, port: id });
        self.handle = Some(h);
        self.sync_match();
        Ok(h)
    }

    /// FIONREAD: 次のデータグラムの大きさ
    pub fn available(&self) -> usize {
        net::glance();
        let Some(h) = self.handle else { return 0 };
        match self.proto {
            Proto::Icmp | Proto::Icmp6 => usize::from(icmp_sock(h).can_recv()),
            Proto::Raw => raw_sock(h).peek().map_or(0, |d| d.len()),
            Proto::Raw6 => raw_sock(h).peek().map_or(0, |d| d.len().saturating_sub(40)),
        }
    }

    /// (読める, 書ける, 閉じた)
    pub fn readiness(&self) -> (bool, bool, bool) {
        net::glance();
        let Some(h) = self.handle else { return (false, true, false) };
        match self.proto {
            Proto::Icmp | Proto::Icmp6 => (icmp_sock(h).can_recv(), true, false),
            Proto::Raw | Proto::Raw6 => (raw_sock(h).can_recv(), true, false),
        }
    }
}

// ---- sockaddr_in ----

/// sockaddr_in (v6 なら sockaddr_in6: 24 バイトから。link-local は scope id がいる)
fn read_addr(va: usize, len: usize, v6: bool) -> Result<IpEndpoint, i64> {
    if v6 {
        if len < 24 {
            return Err(crate::why::inval());
        }
        let mut b = [0u8; 28];
        let n = len.min(28);
        proc::current().pt().copy_in(&mut b[..n], va).ok_or(-EFAULT)?;
        if u16::from_le_bytes([b[0], b[1]]) as u64 != AF_INET6 {
            return Err(-EAFNOSUPPORT);
        }
        let a = u128::from_be_bytes(b[8..24].try_into().unwrap());
        let scope = u32::from_le_bytes(b[24..28].try_into().unwrap());
        if (crate::addrconf::is_link_local(a) || (a >> 120 == 0xff && (a >> 112) & 0xf == 2)) && scope == 0 {
            return Err(crate::why::inval());
        }
        return Ok(IpEndpoint::new(IpAddress::Ipv6(smoltcp::wire::Ipv6Address::from_bits(a)), u16::from_be_bytes([b[2], b[3]])));
    }
    if len < 8 {
        return Err(crate::why::inval());
    }
    let mut b = [0u8; 8];
    proc::current().pt().copy_in(&mut b, va).ok_or(-EFAULT)?;
    if u16::from_le_bytes([b[0], b[1]]) as u64 != AF_INET {
        return Err(-EAFNOSUPPORT);
    }
    let port = u16::from_be_bytes([b[2], b[3]]);
    Ok(IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::new(b[4], b[5], b[6], b[7])), port))
}

/// sockaddr_in か sockaddr_in6 (link-local の scope id は eth0)
fn endpoint_bytes(ep: Option<IpEndpoint>) -> Vec<u8> {
    if let Some(IpEndpoint { addr: IpAddress::Ipv6(a), port }) = ep {
        let a = a.to_bits();
        let mut b = vec![0u8; 28];
        b[0..2].copy_from_slice(&(AF_INET6 as u16).to_le_bytes());
        b[2..4].copy_from_slice(&port.to_be_bytes());
        b[8..24].copy_from_slice(&a.to_be_bytes());
        if crate::addrconf::is_link_local(a) || (a >> 120 == 0xff && (a >> 112) & 0xf == 2) {
            b[24..28].copy_from_slice(&(crate::netlink::ETH_INDEX as u32).to_le_bytes());
        }
        return b;
    }
    let mut b = vec![0u8; 16];
    b[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    if let Some(ep) = ep {
        b[2..4].copy_from_slice(&ep.port.to_be_bytes());
        if let IpAddress::Ipv4(a) = ep.addr {
            b[4..8].copy_from_slice(&a.octets());
        }
    }
    b
}

// ---- 共通 ----

type R = Result<i64, i64>;

/// 0 で埋めない受け渡しの場所 (読んだ・写した分だけを使う)
fn uninit(n: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(n);
    unsafe { v.set_len(n) };
    v
}

/// ソケットのシステムコールの fd (Linux の fdget: ない fd と O_PATH のものは EBADF)
fn fd_file(fd: u64) -> Result<FileRef, i64> {
    let f = proc::current().files().get(fd).cloned().ok_or(-file::EBADF)?;
    if f.borrow().flags & file::O_PATH != 0 {
        return Err(-file::EBADF);
    }
    Ok(f)
}

/// fd の AF_INET / AF_INET6 の TCP か UDP のソケット (gate.rs の Peer の戸口)
pub fn inet(fd: u64) -> Result<InetRef, i64> {
    let f = fd_file(fd)?;
    let u = f.borrow().kind.ops_ref::<crate::inet::InetFile>().map(|u| u.0.clone());
    u.ok_or(-ENOTSOCK)
}

/// どのソケットか
enum Sock {
    Unix(FileRef, UnixRef),
    Inet(FileRef, InetRef),
    Smol(SockRef),
}

// ---- AppArmor (lsm.c の socket の hook。決まりのあるプロセスだけ見る) ----

/// 作れるか (security_socket_create: family と型の範囲のあと、その family があるかより先。PF_INET の SOCK_PACKET は
/// PF_PACKET として)
fn aa_create(domain: u64, t: u64, protocol: u64) -> Result<(), i64> {
    if !crate::apparmor::confined() {
        return Ok(());
    }
    let fam = if domain == AF_INET && t == 10 { 17 } else { domain };
    if fam == AF_UNIX {
        return crate::apparmor::unix_create(t as u32, protocol as u32);
    }
    let audit = || crate::apparmor::NetAudit { pre: alloc::string::String::new(), post: if fam == AF_UNIX { " addr=none".into() } else { alloc::string::String::new() } };
    crate::apparmor::net_perm("create", crate::apparmor::MAY_CREATE, fam as u32, t as u32, protocol as u32, &audit)
}

/// ソケットへの op (getsockname、getpeername、shutdown、sockopt、listen、accept、bind。inet は sendmsg と recvmsg も:
/// what は AF_INET の番地の見かた。相手の名前は確かめて記録に)。AF_UNIX の送る・受けるは unix.rs (unix_may_send) で見る
/// AppArmor の aa_sock_file_perm (ソケットを read / write の口で: file.rs の aa_sock_file)。ソケットのことだけで見る
/// (相手の番地は見ない: aa_label_sk_perm)
pub fn aa_file(f: &FileRef, request: u32) -> Result<(), i64> {
    let s = {
        let k = &f.borrow().kind;
        if let Some(u) = k.ops_ref::<crate::unix::UnixFile>() {
            Sock::Unix(f.clone(), u.0.clone())
        } else if let Some(u) = k.ops_ref::<crate::inet::InetFile>() {
            Sock::Inet(f.clone(), u.0.clone())
        } else if let Some(s) = k.ops_ref::<SockFile>() {
            Sock::Smol(s.0.clone())
        } else {
            return Ok(());
        }
    };
    aa_sk(&s, "file_perm", request, InetOp::Sk)
}

fn aa_sk(s: &Sock, op: &str, request: u32, what: InetOp) -> Result<(), i64> {
    if !crate::apparmor::confined() {
        return Ok(());
    }
    match s {
        Sock::Unix(_, u) => crate::unix::aa_perm(u, op, request),
        Sock::Inet(_, u) => aa_inet(u, op, request, what),
        Sock::Smol(s) => {
            if let InetOp::Remote(r) = &what
                && crate::apparmor::net_mediated()
            {
                crate::inet::aa_map_addr(*r)?;
            }
            let (t, local, proto) = {
                let s = s.borrow();
                let proto = if s.proto == Proto::Icmp { IPPROTO_ICMP as u32 } else { s.ipproto as u32 };
                (if matches!(s.proto, Proto::Raw | Proto::Raw6) { 3 } else { 2 }, smol_name(&s), proto)
            };
            crate::apparmor::inet_perm(op, request, t, proto, &local, what, &crate::apparmor::NetAudit::default)
        }
    }
}

/// ICMP と raw のソケットの名前 (getsockname と同じ。raw の ICMPv6 は :: とポートの欄に protocol の 58: inet6_create)
fn smol_name(s: &Socket) -> Vec<u8> {
    if s.v6() {
        // ping6 はポートの欄に id (inet6_getname の inet_sport)
        let port = if s.proto == Proto::Raw6 { 58 } else { s.local.map_or(0, |l| l.port) };
        let addr = s.local.and_then(|l| l.addr).unwrap_or(IpAddress::Ipv6(smoltcp::wire::Ipv6Address::UNSPECIFIED));
        return endpoint_bytes(Some(IpEndpoint::new(addr, port)));
    }
    endpoint_bytes(s.local.map(|l| IpEndpoint::new(l.addr.unwrap_or(IpAddress::Ipv4(net::addr())), l.port)))
}

/// SO_RCVTIMEO と SO_SNDTIMEO (_OLD と _NEW)
fn timeo_opt(opt: u64) -> bool {
    matches!(opt, 20 | 21 | 66 | 67)
}

/// raw と ping のソケットの送り先 (ping6 は sockaddr_in6 の 28 バイトから: ping_v6_sendmsg)
fn smol_dst(s: &SockRef, va: usize, len: usize) -> Result<IpEndpoint, i64> {
    let (icmp6, v6) = {
        let s = s.borrow();
        (s.proto == Proto::Icmp6, s.v6())
    };
    if icmp6 && len < 28 {
        return Err(crate::why::inval());
    }
    read_addr(va, len, v6).map(loopback)
}

/// 0.0.0.0 と :: あては自分へ (Linux の ip_route_output_key_hash_rcu と rawv6_sendmsg: BSD のならい)
fn loopback(mut ep: IpEndpoint) -> IpEndpoint {
    ep.addr = match ep.addr {
        IpAddress::Ipv4(a) if a.is_unspecified() => IpAddress::Ipv4(Ipv4Address::LOCALHOST),
        IpAddress::Ipv6(a) if a.is_unspecified() => IpAddress::Ipv6(smoltcp::wire::Ipv6Address::LOCALHOST),
        a => a,
    };
    ep
}

/// recv の答えの長さ: raw は MSG_TRUNC ならデータグラムの長さ (raw_recvmsg と rawv6_recvmsg)、ping は写した長さ
fn trunc_ret(s: &Socket, k: usize, full: usize, flags: u64) -> usize {
    let raw = matches!(s.proto, Proto::Raw | Proto::Raw6);
    if raw && flags & crate::inet::MSG_TRUNC != 0 { full } else { k }
}

/// ping と raw の IPv4 の bind の番地 (ping_check_bind_addr と raw_bind): 自分のものでなければ EADDRNOTAVAIL (raw は組あてと
/// ブロードキャストもよい)
fn bind4_check(a: u32, ping: bool, netns: u64) -> Result<(), i64> {
    let ok = a == 0 || crate::inet::is_local(a, netns) || (!ping && crate::inet::is_special(a));
    ok.then_some(()).ok_or(-EADDRNOTAVAIL)
}

/// ping6 の bind の名前 (ping_check_bind_addr): sockaddr_in6 の 28 バイト、AF_INET6、:: かユニキャスト (組あてと v4 に
/// 写したものは EINVAL)、scope のいる番地は scope id (ない口は ENODEV)、自分の番地 (でなければ EADDRNOTAVAIL)
fn ping6_bind_check(va: usize, len: usize, netns: u64) -> Result<(), i64> {
    if len < 28 {
        return Err(crate::why::inval());
    }
    let mut b = [0u8; 28];
    proc::current().pt().copy_in(&mut b, va).ok_or(-EFAULT)?;
    if u16::from_le_bytes([b[0], b[1]]) as u64 != AF_INET6 {
        return Err(-EAFNOSUPPORT);
    }
    let a = u128::from_be_bytes(b[8..24].try_into().unwrap());
    let scope = u32::from_le_bytes(b[24..28].try_into().unwrap());
    let unicast = a >> 120 != 0xff && a >> 32 != 0xffff;
    if (a != 0 && !unicast) || (crate::addrconf::is_link_local(a) && scope == 0) {
        return Err(crate::why::inval());
    }
    if scope != 0 && !crate::netlink::dev_exists(netns, scope as i32) {
        return Err(-ENODEV);
    }
    if a != 0 && !crate::inet::is_local6(a, netns) {
        return Err(-EADDRNOTAVAIL);
    }
    Ok(())
}

/// AF_INET へ送る (security_socket_sendmsg)。landlock (hook_socket_sendmsg): TCP の MSG_FASTOPEN は送り先の CONNECT_TCP、
/// UDP は送り先の SEND_UDP と、口がまだなければ autobind のポート 0 の BIND_UDP。それから AppArmor
/// (apparmor_socket_sendmsg: TCP の MSG_FASTOPEN で名前があれば、つなぐのも見る)
fn lsm_send(u: &InetRef, flags: u64, to: Option<&[u8]>) -> Result<(), i64> {
    const MSG_FASTOPEN: u64 = 0x2000_0000;
    if crate::cred::current().sandbox.is_some() {
        use crate::landlock::*;
        match crate::inet::ll_kind(u) {
            (Some(true), _) => {
                if let Some(a) = to.filter(|_| flags & MSG_FASTOPEN != 0) {
                    check_socket(crate::inet::family(u), a, CONNECT_TCP, true)?;
                }
            }
            (Some(false), bound) => {
                if let Some(a) = to {
                    check_socket(crate::inet::family(u), a, SEND_UDP, false)?;
                }
                check_autobind_udp(crate::inet::family(u), bound)?;
            }
            _ => {}
        }
    }
    aa_inet(u, "sendmsg", crate::apparmor::MAY_SEND, InetOp::Remote(to))?;
    if flags & MSG_FASTOPEN != 0 && to.is_some() && u.borrow().tcp {
        aa_inet(u, "connect", crate::apparmor::MAY_CONNECT, InetOp::Remote(to))?;
    }
    Ok(())
}

/// AF_INET のソケットへの op (read / write も: sock_read_iter と sock_write_iter は recvmsg と sendmsg の hook を通る)
fn aa_inet(u: &InetRef, op: &str, request: u32, what: InetOp) -> Result<(), i64> {
    if !crate::apparmor::confined() {
        return Ok(());
    }
    if let InetOp::Remote(r) = &what
        && crate::apparmor::net_mediated()
    {
        crate::inet::aa_map_addr(*r)?;
    }
    crate::inet::aa_perm(u, op, request, what)
}

/// fd のソケット (ない fd は EBADF、ソケットでなければ ENOTSOCK)
fn sock(fd: u64) -> Result<Sock, i64> {
    let f = fd_file(fd)?;
    let k = {
        let k = &f.borrow().kind;
        if let Some(u) = k.ops_ref::<crate::unix::UnixFile>() {
            Ok(u.0.clone())
        } else if let Some(u) = k.ops_ref::<crate::inet::InetFile>() {
            Err(Ok(u.0.clone()))
        } else if let Some(s) = k.ops_ref::<SockFile>() {
            Err(Err(s.0.clone()))
        } else {
            return Err(-ENOTSOCK);
        }
    };
    Ok(match k {
        Ok(u) => Sock::Unix(f, u),
        Err(Ok(u)) => Sock::Inet(f, u),
        Err(Err(s)) => Sock::Smol(s),
    })
}

/// ユーザーの名前 (Linux の move_addr_to_kernel: 長さは 0 から sockaddr_storage (128) まで)
fn addr_in(va: usize, len: usize) -> Result<Vec<u8>, i64> {
    let len = len as u32 as i32;
    if !(0..=128).contains(&len) {
        return Err(crate::why::inval());
    }
    let mut b = vec![0u8; len as usize];
    if len > 0 {
        proc::current().pt().copy_in(&mut b, va).ok_or(-EFAULT)?;
    }
    Ok(b)
}

/// 名前を返す (Linux の move_addr_to_user): *lenp までを写し、*lenp には本当の長さ
fn addr_out(va: usize, lenp: usize, name: &[u8]) -> Result<(), i64> {
    let pt = proc::current().pt();
    let mut l = [0u8; 4];
    pt.copy_in(&mut l, lenp).ok_or(-EFAULT)?;
    let len = i32::from_le_bytes(l).min(name.len() as i32);
    if len < 0 {
        return Err(crate::why::inval());
    }
    if len > 0 {
        pt.copy_out(va, &name[..len as usize]).ok_or(-EFAULT)?;
    }
    pt.copy_out(lenp, &(name.len() as u32).to_le_bytes()).ok_or(-EFAULT)?;
    Ok(())
}

fn nonblock_of(f: &FileRef, flags: u64) -> bool {
    flags & MSG_DONTWAIT != 0 || f.borrow().flags & file::O_NONBLOCK != 0
}

/// 入れ物 (iovec) の先頭 need バイトに書けるか (ページごとに 1 バイトを読んで書きもどす)
fn writable(iov: &[(usize, usize)], need: usize) -> bool {
    let pt = proc::current().pt();
    let mut left = need;
    for &(base, len) in iov {
        if left == 0 {
            break;
        }
        let n = len.min(left);
        let mut at = base;
        while at < base + n {
            let mut b = [0u8; 1];
            if pt.copy_in(&mut b, at).is_none() || pt.copy_out(at, &b).is_none() {
                return false;
            }
            at = (at / crate::memlayout::PGSIZE + 1) * crate::memlayout::PGSIZE;
        }
        if pt.copy_in(&mut [0u8; 1], base + n - 1).is_none() {
            return false;
        }
        left -= n;
    }
    true
}

/// 受けたものを入れ物 (iovec) へ
fn copy_out_iov(iov: &[(usize, usize)], data: &[u8]) -> Result<(), i64> {
    let pt = proc::current().pt();
    let mut done = 0;
    for &(base, len) in iov {
        if done == data.len() {
            break;
        }
        let n = len.min(data.len() - done);
        pt.copy_out(base, &data[done..done + n]).ok_or(-EFAULT)?;
        done += n;
    }
    Ok(())
}

/// AF_UNIX から入れ物 (iovec) へ受ける。stream は、読めるものがあるのに入れ物にさわれなければ、読まずに EFAULT
/// (Linux の unix_stream_read_actor は写せなければその skb を残す)。dgram は受けてから写す (写せなければ、その
/// メッセージはなくなって EFAULT: Linux の __unix_dgram_recvmsg)
fn unix_recv(u: &UnixRef, iov: &[(usize, usize)], flags: u64, nonblock: bool) -> Result<crate::unix::Recv, i64> {
    let total = iov.iter().fold(0usize, |a, x| a.saturating_add(x.1)).min(MAX_RW);
    let stream = u.borrow().typ == crate::unix::SOCK_STREAM;
    if stream && flags & crate::unix::MSG_OOB == 0 && total > 0 {
        let need = total.min(crate::unix::pending(u) as usize);
        if need > 0 && !writable(iov, need) {
            return Err(-EFAULT);
        }
    }
    let r = crate::unix::recv(u, total, flags, nonblock)?;
    copy_out_iov(iov, &r.data)?;
    Ok(r)
}

/// AF_INET から入れ物へ受ける。TCP は、入れ物にさわれなければ読まずに EFAULT (Linux の tcp_recvmsg は写せなかった
/// ところから先を残す)。UDP は受けてから写す (写せなければ、そのデータグラムはなくなって EFAULT)
fn inet_recv(u: &InetRef, iov: &[(usize, usize)], flags: u64, nonblock: bool) -> Result<crate::inet::Recv, i64> {
    let total = iov.iter().fold(0usize, |a, x| a.saturating_add(x.1)).min(MAX_RW);
    if u.borrow().tcp && flags & (crate::inet::MSG_OOB | crate::inet::MSG_TRUNC) == 0 && total > 0 {
        let need = total.min(crate::inet::pending(u) as usize);
        if need > 0 && !writable(iov, need) {
            return Err(-EFAULT);
        }
    }
    let r = crate::inet::recv(u, total, flags, nonblock)?;
    copy_out_iov(iov, &r.data)?;
    Ok(r)
}

/// read / readv / preadv2 (位置 -1) で AF_UNIX のソケットから (Linux の sock_read_iter: 長さ 0 なら何もせずに 0。
/// 届いた fd は閉じる)
pub fn unix_readv(f: &FileRef, u: &UnixRef, iov: &[(usize, usize)], nowait: bool) -> R {
    if iov.iter().all(|x| x.1 == 0) {
        return Ok(0);
    }
    let r = unix_recv(u, iov, 0, nowait || nonblock_of(f, 0))?;
    count_msgs(crate::syscall::nr::RECVFROM, Ok(r.ret as i64))
}

/// write / writev / pwritev2 (位置 -1) で AF_UNIX のソケットへ (Linux の sock_write_iter: 長さ 0 でも送る。
/// SOCK_STREAM の EPIPE は SIGPIPE、RWF_NOSIGNAL なら送らない)
pub fn unix_writev(f: &FileRef, u: &UnixRef, iov: &[(usize, usize)], nowait: bool, nosignal: bool) -> R {
    take_send_err_file(f)?;
    let total = iov.iter().fold(0usize, |a, x| a.saturating_add(x.1)).min(MAX_RW);
    let flags = if nosignal { crate::unix::MSG_NOSIGNAL } else { 0 };
    count_msgs(crate::syscall::nr::SENDTO, crate::unix::send(u, crate::unix::Src::User(iov), total, None, &[], flags, nowait || nonblock_of(f, 0)))
}

/// read / readv / preadv2 で AF_INET のソケットから (長さ 0 なら何もせずに 0)
pub fn inet_readv(f: &FileRef, u: &InetRef, iov: &[(usize, usize)], nowait: bool) -> R {
    if iov.iter().all(|x| x.1 == 0) {
        return Ok(0);
    }
    aa_inet(u, "recvmsg", crate::apparmor::MAY_RECEIVE, InetOp::Remote(None))?;
    let r = inet_recv(u, iov, 0, nowait || nonblock_of(f, 0))?;
    count_msgs(crate::syscall::nr::RECVFROM, Ok(r.ret as i64))
}

/// write / writev / pwritev2 で AF_INET のソケットへ (TCP の EPIPE は SIGPIPE、RWF_NOSIGNAL なら送らない)
pub fn inet_writev(f: &FileRef, u: &InetRef, iov: &[(usize, usize)], nowait: bool, nosignal: bool) -> R {
    take_send_err_file(f)?;
    lsm_send(u, 0, None)?;
    let total = iov.iter().fold(0usize, |a, x| a.saturating_add(x.1)).min(MAX_RW);
    let flags = if nosignal { crate::inet::MSG_NOSIGNAL } else { 0 };
    count_msgs(crate::syscall::nr::SENDTO, crate::inet::send(u, crate::unix::Src::User(iov), total, None, &[], flags, nowait || nonblock_of(f, 0)))
}

/// AF_INET と AF_INET6 の型と protocol (Linux の inet_create と inet6_create: 型ごとの表にあるか (なければ
/// ESOCKTNOSUPPORT、protocol がちがえば EPROTONOSUPPORT)、raw は CAP_NET_RAW、ping (ICMP、ICMPv6) は
/// net.ipv4.ping_group_range (既定の 1 0 はだれも入らない))
fn inet_check(t: u64, protocol: u64, v6: bool) -> Result<(), i64> {
    let p = protocol as u32 as i32;
    if !(0..263).contains(&p) {
        return Err(crate::why::inval());
    }
    let ping = if v6 { 58 } else { 1 };
    match t {
        SOCK_STREAM if p == 0 || p == 6 => Ok(()),
        SOCK_DGRAM if p == 0 || p == 17 => Ok(()),
        SOCK_DGRAM if p == ping => Err(-EACCES),
        SOCK_RAW if p != 0 => {
            if crate::cred::current().capable(crate::cred::CAP_NET_RAW) { Ok(()) } else { Err(-EPERM) }
        }
        SOCK_STREAM | SOCK_DGRAM | SOCK_RAW => Err(-EPROTONOSUPPORT),
        _ => Err(-ESOCKTNOSUPPORT),
    }
}

/// socket と socketpair の型のフラグと範囲 (Linux の __sys_socket と __sock_create: 知らないフラグは EINVAL、family は
/// EAFNOSUPPORT、型は EINVAL の順)。(family, 型, フラグ)
fn sock_args(domain: u64, typ: u64) -> Result<(u64, u64, u64), i64> {
    let typ = typ as u32 as u64;
    if typ & !0xf & !(SOCK_CLOEXEC | SOCK_NONBLOCK) != 0 {
        return Err(crate::why::inval());
    }
    let d = domain as u32 as i32;
    if !(0..46).contains(&d) {
        return Err(-EAFNOSUPPORT);
    }
    if typ & 0xf >= 11 {
        return Err(crate::why::inval());
    }
    Ok((d as u64, typ & 0xf, typ & !0xf))
}

/// IPv6 のない機械 (ipv6.disable=1) の AF_INET6 は、ない family (__sock_create の net_families。型や protocol より先)
fn no_ipv6(domain: u64) -> Result<(), i64> {
    if domain == AF_INET6 && crate::addrconf::off() { Err(-EAFNOSUPPORT) } else { Ok(()) }
}

fn add_fd(s: Socket, cloexec: bool) -> R {
    s.sync_match();
    let rc = Rc::new(RefCell::new(s));
    let all = ALL.get();
    all.retain(|w| w.strong_count() > 0);
    all.push(Rc::downgrade(&rc));
    let f: FileRef = file::new(Kind::Ops(Rc::new(SockFile(rc))), 2);
    let fd = proc::current().files().add(f, cloexec, 0)?;
    Ok(fd as i64)
}

/// socketpair: AF_UNIX だけ (AF_INET は作れるものなら EOPNOTSUPP)
pub fn socketpair(domain: u64, typ: u64, protocol: u64, sv: usize) -> R {
    let (domain, t, flags) = sock_args(domain, typ)?;
    // AppArmor の create は口ごとに (Linux は sock_create を 2 度)
    aa_create(domain, t, protocol)?;
    no_ipv6(domain)?;
    if domain == AF_INET || domain == AF_INET6 {
        inet_check(t, protocol, domain == AF_INET6)?;
        aa_create(domain, t, protocol)?;
        return Err(-EOPNOTSUPP);
    }
    if domain != AF_UNIX {
        return Err(-EAFNOSUPPORT);
    }
    let a = crate::unix::create(t, protocol as u32 as u64)?;
    aa_create(domain, t, protocol)?;
    let b = crate::unix::create(t, protocol as u32 as u64)?;
    crate::unix::pair(&a, &b);
    let cloexec = flags & SOCK_CLOEXEC != 0;
    let files = proc::current().files();
    let fa = files.add(crate::unix::file_of(a, flags), cloexec, 0)?;
    let fb = files.add(crate::unix::file_of(b, flags), cloexec, 0).inspect_err(|_| drop(files.set(fa, None)))?;
    let mut v = [0u8; 8];
    v[..4].copy_from_slice(&(fa as i32).to_le_bytes());
    v[4..].copy_from_slice(&(fb as i32).to_le_bytes());
    if proc::current().pt().copy_out(sv, &v).is_none() {
        let files = proc::current().files();
        files.set(fa, None);
        files.set(fb, None);
        return Err(-EFAULT);
    }
    Ok(0)
}

// ---- AF_NETLINK (netlink.rs): どのシステムコールも、はじめに netlink の fd かを見て、そちらへ ----

/// 入れ物 (iovec) から送るものを集める。total は呼ぶほうが確かめた大きさ (利用者の iov の合計のままで呼ばない:
/// 2 GiB まであるので、確保だけでカーネルのメモリがなくなる)
fn gather(iov: &[(usize, usize)], total: usize) -> Result<Vec<u8>, i64> {
    let mut data = Vec::with_capacity(total);
    for &(base, len) in iov {
        let k = len.min(total - data.len());
        if k == 0 {
            continue;
        }
        let at = data.len();
        data.resize(at + k, 0);
        proc::current().pt().copy_in(&mut data[at..], base).ok_or(-EFAULT)?;
    }
    Ok(data)
}

/// netlink に送る (sendto と sendmsg)
fn nl_send(n: &crate::netlink::NetlinkRef, iov: &[(usize, usize)], to: Option<&[u8]>, flags: u64) -> R {
    let total = iov.iter().fold(0usize, |a, x| a.saturating_add(x.1)).min(MAX_RW);
    crate::netlink::send(n, total, || gather(iov, total), to, flags)
}

/// netlink から受ける (recvfrom と recvmsg): (返す数、msg_flags、送ったものの名前)
fn nl_recv(f: &FileRef, n: &crate::netlink::NetlinkRef, iov: &[(usize, usize)], flags: u64) -> Result<(i64, u32, [u8; 12]), i64> {
    let room = iov.iter().fold(0usize, |a, x| a.saturating_add(x.1)).min(MAX_RW);
    let r = crate::netlink::recv(n, room, flags, nonblock_of(f, flags))?;
    copy_out_iov(iov, &r.data)?;
    Ok((r.len as i64, r.flags, r.from))
}

pub fn socket(domain: u64, typ: u64, protocol: u64) -> R {
    let (domain, t, flags) = sock_args(domain, typ)?;
    aa_create(domain, t, protocol)?;
    no_ipv6(domain)?;
    let cloexec = flags & SOCK_CLOEXEC != 0;
    if domain == AF_NETLINK {
        let n = crate::netlink::create(t, protocol)?;
        let fd = proc::current().files().add(crate::netlink::file_of(n, flags), cloexec, 0)?;
        return Ok(fd as i64);
    }
    if domain == AF_UNIX {
        let u = crate::unix::create(t, protocol as u32 as u64)?;
        let fd = proc::current().files().add(crate::unix::file_of(u, flags), cloexec, 0)?;
        return Ok(fd as i64);
    }
    // AF_INET6 (inet.rs の TCP と UDP。raw は ICMPv6 だけ。ping6 のソケットは v4 の ping と同じくだれでも)
    if domain == AF_INET6 {
        if t == SOCK_DGRAM && protocol as u32 == 58 {
            n()?;
            let mut s = Socket::new(Proto::Icmp6, 58, flags, crate::ns::net().is_some());
            s.mc();
            return add_fd(s, cloexec);
        }
        inet_check(t, protocol, true)?;
        if t == SOCK_RAW {
            if protocol as u32 != 58 {
                return Err(-EPROTONOSUPPORT);
            }
            n()?;
            let isolated = crate::ns::net().is_some();
            let mut s = Socket::new(Proto::Raw6, 58, flags, isolated);
            s.mc();
            if !isolated {
                s.bind_raw()?;
            }
            return add_fd(s, cloexec);
        }
        let u = crate::inet::create6(t, protocol as u32 as u64)?;
        let fd = proc::current().files().add(crate::inet::file_of(u, flags), cloexec, 0)?;
        return Ok(fd as i64);
    }
    if domain != AF_INET {
        return Err(-EAFNOSUPPORT);
    }
    let isolated = crate::ns::net().is_some();
    let protocol = protocol as u32 as u64;
    // ping はだれでも (Linux の ping_group_range を広げたもの)。raw は root だけ、ICMP と IGMP だけ
    let raw = t == SOCK_RAW && matches!(protocol, IPPROTO_ICMP | IPPROTO_IGMP) && crate::cred::current().capable(crate::cred::CAP_NET_RAW);
    if (t == SOCK_DGRAM && protocol == IPPROTO_ICMP) || raw {
        n()?;
        let proto = if t == SOCK_RAW { Proto::Raw } else { Proto::Icmp };
        let mut s = Socket::new(proto, protocol as u8, flags, isolated);
        s.mc();
        // raw は作ったときから受ける (traceroute は受ける口を poll で待つだけで、送らない)
        if s.proto == Proto::Raw && !isolated {
            s.bind_raw()?;
        }
        return add_fd(s, cloexec);
    }
    inet_check(t, protocol, false)?;
    if t == SOCK_RAW {
        return Err(-EPROTONOSUPPORT);
    }
    let u = crate::inet::create(t, protocol)?;
    let fd = proc::current().files().add(crate::inet::file_of(u, flags), cloexec, 0)?;
    Ok(fd as i64)
}

pub fn bind(fd: u64, addr: usize, len: usize) -> R {
    if let Some((_, n)) = crate::netlink::of_fd(fd) {
        return crate::netlink::bind(&n, &addr_in(addr, len)?);
    }
    match sock(fd)? {
        Sock::Unix(_, u) => {
            let a = addr_in(addr, len)?;
            // AppArmor (aa_unix_bind_perm): 名前は family だけ (autobind) から sockaddr_un まで
            if crate::apparmor::confined() {
                if !(2..=110).contains(&a.len()) {
                    return Err(crate::why::inval());
                }
                crate::unix::aa_bind(&u, &a)?;
            }
            crate::unix::bind(&u, &a)
        }
        Sock::Inet(_, u) => {
            let a = addr_in(addr, len)?;
            // landlock (hook_socket_bind): TCP は BIND_TCP、UDP は BIND_UDP
            if let (Some(tcp), _) = crate::inet::ll_kind(&u) {
                use crate::landlock::*;
                check_socket(crate::inet::family(&u), &a, if tcp { BIND_TCP } else { BIND_UDP }, false)?;
            }
            if crate::apparmor::confined() {
                if crate::apparmor::net_mediated() {
                    aa_bind_addr(&a)?;
                }
                crate::inet::aa_perm(&u, "bind", crate::apparmor::MAY_BIND, InetOp::Bind(&a))?;
            }
            crate::inet::bind(&u, &a)
        }
        Sock::Smol(s) => {
            if crate::apparmor::confined() {
                let a = addr_in(addr, len)?;
                if crate::apparmor::net_mediated() {
                    aa_bind_addr(&a)?;
                }
                aa_sk(&Sock::Smol(s.clone()), "bind", crate::apparmor::MAY_BIND, InetOp::Bind(&a))?;
            }
            let (v6, ping) = (s.borrow().v6(), s.borrow().ping());
            if s.borrow().proto == Proto::Icmp6 {
                ping6_bind_check(addr, len, s.borrow().netns)?;
            }
            let ep = read_addr(addr, len, v6)?;
            if let IpAddress::Ipv4(a) = ep.addr {
                bind4_check(u32::from_be_bytes(a.octets()), ping, s.borrow().netns)?;
            }
            let mut s = s.borrow_mut();
            // ping_bind: id を決めたものは EINVAL。決めたら id をとる (ping_get_port)
            if ping && s.handle.is_some() {
                return Err(crate::why::inval());
            }
            let a = if ep.addr.is_unspecified() { None } else { Some(ep.addr) };
            s.local = Some(IpListenEndpoint { addr: a, port: ep.port });
            s.locks = u8::from(a.is_some()) | if ep.port != 0 { 2 } else { 0 };
            if ping && !s.isolated {
                s.bind_icmp()?;
            }
            s.sync_match();
            Ok(0)
        }
    }
}

/// AF_INET の bind の名前の確かめ (af_inet.c の bind_map_addr: AF_UNSPEC は INADDR_ANY だけ AF_INET として)
fn aa_bind_addr(a: &[u8]) -> Result<(), i64> {
    if a.len() < 2 {
        return Err(crate::why::inval());
    }
    match u16::from_le_bytes([a[0], a[1]]) {
        0 if a.get(4..8).is_some_and(|x| x != [0, 0, 0, 0]) => Err(-EAFNOSUPPORT),
        0 | 2 if a.len() < 16 => Err(crate::why::inval()),
        0 | 2 => Ok(()),
        10 if a.len() < 24 => Err(crate::why::inval()),
        10 => Ok(()),
        _ => Err(-EAFNOSUPPORT),
    }
}

/// listen: backlog は (unsigned で) somaxconn まで
pub fn listen(fd: u64, backlog: u64) -> R {
    if crate::netlink::of_fd(fd).is_some() {
        return Err(-EOPNOTSUPP);
    }
    let s = sock(fd)?;
    match &s {
        Sock::Unix(_, u) if crate::apparmor::confined() => crate::unix::aa_listen(u, (backlog as u32).min(crate::netconf::mine().somaxconn))?,
        _ => aa_sk(&s, "listen", crate::apparmor::MAY_LISTEN, InetOp::Cmd(crate::apparmor::CMD_LISTEN, &[(backlog as u32).min(crate::netconf::mine().somaxconn) as u16]))?,
    }
    match s {
        Sock::Unix(_, u) => crate::unix::listen(&u, (backlog as u32).min(crate::netconf::mine().somaxconn)),
        Sock::Inet(_, u) => crate::inet::listen(&u, backlog),
        Sock::Smol(_) => Err(-EOPNOTSUPP),
    }
}

/// accept4 (Linux の __sys_accept4_file: EBADF、知らないフラグの EINVAL、ENOTSOCK の順)。名前は相手 (つないできた口)
/// のもの。名前を返せなければ、受けた口は閉じる
pub fn accept(fd: u64, addr: usize, lenp: usize, flags: u64) -> R {
    fd_file(fd)?;
    let flags = flags as u32 as u64;
    if flags & !(SOCK_CLOEXEC | SOCK_NONBLOCK) != 0 {
        return Err(crate::why::inval());
    }
    if crate::netlink::of_fd(fd).is_some() {
        return Err(-EOPNOTSUPP);
    }
    let s = sock(fd)?;
    // AppArmor: 受けるのを待つ前に (security_socket_accept)
    match &s {
        Sock::Unix(_, u) if crate::apparmor::confined() => crate::unix::aa_accept(u)?,
        _ => aa_sk(&s, "accept", crate::apparmor::MAY_ACCEPT, InetOp::Sk)?,
    }
    match s {
        Sock::Unix(f, u) => {
            let n = crate::unix::accept(&f, &u)?;
            let name = crate::unix::name(&n, true).map_err(|_| -ECONNABORTED)?;
            let nf = crate::unix::file_of(n, flags);
            if addr != 0 {
                addr_out(addr, lenp, &name)?;
            }
            let fd = proc::current().files().add(nf, flags & SOCK_CLOEXEC != 0, 0)?;
            Ok(fd as i64)
        }
        Sock::Inet(f, u) => {
            let n = crate::inet::accept(&f, &u)?;
            let name = if addr != 0 { Some(crate::inet::name(&n, 2)) } else { None };
            let nf = crate::inet::file_of(n, flags);
            if let Some(name) = name {
                let name = name.map_err(|_| -ECONNABORTED)?;
                addr_out(addr, lenp, &name)?;
            }
            let fd = proc::current().files().add(nf, flags & SOCK_CLOEXEC != 0, 0)?;
            Ok(fd as i64)
        }
        Sock::Smol(_) => Err(-EOPNOTSUPP),
    }
}

pub fn connect(fd: u64, addr: usize, len: usize) -> R {
    if let Some((_, n)) = crate::netlink::of_fd(fd) {
        return crate::netlink::connect(&n, &addr_in(addr, len)?);
    }
    match sock(fd)? {
        Sock::Unix(f, u) => {
            let a = addr_in(addr, len)?;
            crate::unix::connect(&f, &u, &a)
        }
        Sock::Inet(f, u) => {
            let a = addr_in(addr, len)?;
            // landlock (hook_socket_connect): TCP は CONNECT_TCP、UDP は SEND_UDP (AF_UNSPEC で切るのはよい) と、口が
            // まだなければ autobind のポート 0 の BIND_UDP
            if let (Some(tcp), bound) = crate::inet::ll_kind(&u) {
                use crate::landlock::*;
                check_socket(crate::inet::family(&u), &a, if tcp { CONNECT_TCP } else { SEND_UDP }, true)?;
                if !tcp && a.len() >= 2 && u16::from_le_bytes([a[0], a[1]]) != 0 {
                    check_autobind_udp(crate::inet::family(&u), bound)?;
                }
            }
            // AppArmor (aa_inet_connect_perm)。AF_UNSPEC (つなぐのをやめる) は相手の番地なし: Linux は (family, type) の
            // connect の許し (aa_sk_perm)。aios の af_inet の決まり (apparmor-inet) では peer=(ip=none) の connect として
            // 番地までたどる (番地の決まりのないプロファイルは、Linux と同じく (family, type) で決まる)
            if crate::apparmor::confined() {
                if a.len() < 2 && crate::apparmor::net_mediated() {
                    return Err(crate::why::inval());
                }
                if a.len() >= 2 {
                    let unspec = u16::from_le_bytes([a[0], a[1]]) == 0;
                    aa_inet(&u, "connect", crate::apparmor::MAY_CONNECT, InetOp::Remote(if unspec { None } else { Some(&a) }))?;
                }
            }
            crate::inet::connect(&f, &u, &a)
        }
        Sock::Smol(s) => {
            if crate::apparmor::confined() {
                let a = addr_in(addr, len)?;
                // AF_UNSPEC は相手の番地なし (上の Inet と同じ)
                let unspec = a.len() >= 2 && u16::from_le_bytes([a[0], a[1]]) == 0;
                aa_sk(&Sock::Smol(s.clone()), "connect", crate::apparmor::MAY_CONNECT, InetOp::Remote(if unspec { None } else { Some(&a) }))?;
            }
            // AF_UNSPEC は相手を忘れる (inet_dgram_connect の disconnect)
            if len < 2 {
                return Err(crate::why::inval());
            }
            let mut fam = [0u8; 2];
            proc::current().pt().copy_in(&mut fam, addr).ok_or(-EFAULT)?;
            if u16::from_le_bytes(fam) == 0 {
                s.borrow_mut().disconnect();
                return Ok(0);
            }
            let v6 = s.borrow().v6();
            let ep = loopback(read_addr(addr, len, v6)?);
            let mut s = s.borrow_mut();
            if s.isolated {
                return Err(-ENETUNREACH);
            }
            s.peer = Some(ep);
            // connect は、bind した番地がなければ道の送り元を自分の番地にする (ip4_datagram_connect と
            // ip6_datagram_connect の rcv_saddr)
            if s.local.and_then(|l| l.addr).is_none() {
                let src = match ep.addr {
                    IpAddress::Ipv4(d) => {
                        let d = u32::from_be_bytes(d.octets());
                        Some(IpAddress::Ipv4(Ipv4Address::from_bits(if d >> 24 == 127 { 0x7f00_0001 } else { net::src4(d) })))
                    }
                    IpAddress::Ipv6(d) => {
                        let d = d.to_bits();
                        let mine = crate::inet::is_local6(d, s.netns);
                        let a = if mine { Some(d) } else { crate::addrconf::source_for(d) };
                        a.map(|a| IpAddress::Ipv6(smoltcp::wire::Ipv6Address::from_bits(a)))
                    }
                };
                let port = s.local.map_or(0, |l| l.port);
                s.local = Some(IpListenEndpoint { addr: src, port });
            }
            s.sync_match();
            match s.proto {
                Proto::Icmp | Proto::Icmp6 => s.bind_icmp().map(|_| 0),
                Proto::Raw | Proto::Raw6 => s.bind_raw().map(|_| 0),
            }
        }
    }
}

pub fn sendto(fd: u64, buf: usize, len: usize, flags: u64, addr: usize, alen: usize) -> R {
    take_send_err(fd)?;
    let len = len.min(MAX_RW);
    if let Some((_, n)) = crate::netlink::of_fd(fd) {
        let to = if addr != 0 { Some(addr_in(addr, alen)?) } else { None };
        return nl_send(&n, &[(buf, len)], to.as_deref(), flags);
    }
    match sock(fd)? {
        Sock::Unix(f, u) => {
            let to = if addr != 0 { Some(addr_in(addr, alen)?) } else { None };
            let iov = [(buf, len)];
            let nb = nonblock_of(&f, flags);
            crate::unix::send(&u, crate::unix::Src::User(&iov), len, to.as_deref(), &[], flags, nb)
        }
        Sock::Inet(f, u) => {
            let to = if addr != 0 { Some(addr_in(addr, alen)?) } else { None };
            lsm_send(&u, flags, to.as_deref())?;
            let iov = [(buf, len)];
            let nb = nonblock_of(&f, flags);
            crate::inet::send(&u, crate::unix::Src::User(&iov), len, to.as_deref(), &[], flags, nb)
        }
        Sock::Smol(s) => {
            if crate::apparmor::confined() {
                let to = if addr != 0 { Some(addr_in(addr, alen)?) } else { None };
                aa_sk(&Sock::Smol(s.clone()), "sendmsg", crate::apparmor::MAY_SEND, InetOp::Remote(to.as_deref()))?;
            }
            let to = if addr != 0 { Some(smol_dst(&s, addr, alen)?) } else { None };
            let mut data = uninit(len.min(64 * 1024));
            proc::current().pt().copy_in(&mut data, buf).ok_or(-EFAULT)?;
            let n = smol_send(&s, &data, to, flags)?;
            Ok(n as i64)
        }
    }
}

/// recvmmsg がとっておいたエラー (file の recv_err) があれば、それを返して消す (fd がおかしければ、ふつうの道が答える)
fn take_recv_err(fd: u64) -> Result<(), i64> {
    if let Ok(f) = fd_file(fd) {
        let mut b = f.borrow_mut();
        if b.recv_err != 0 {
            return Err(core::mem::take(&mut b.recv_err));
        }
    }
    Ok(())
}

/// sendmmsg がとっておいたエラー (file の send_err) があれば、それを返して消す
fn take_send_err_file(f: &FileRef) -> Result<(), i64> {
    let mut b = f.borrow_mut();
    if b.send_err != 0 {
        return Err(core::mem::take(&mut b.send_err));
    }
    Ok(())
}

/// 送るまえに: sendmmsg がとっておいたエラーを返す (fd がおかしければ、ふつうの道が答える)
fn take_send_err(fd: u64) -> Result<(), i64> {
    match fd_file(fd) {
        Ok(f) => take_send_err_file(&f),
        Err(_) => Ok(()),
    }
}

pub fn recvfrom(fd: u64, buf: usize, len: usize, flags: u64, addr: usize, lenp: usize) -> R {
    take_recv_err(fd)?;
    let iov = [(buf, len.min(MAX_RW))];
    if let Some((f, n)) = crate::netlink::of_fd(fd) {
        let (k, _, from) = nl_recv(&f, &n, &iov, flags)?;
        if addr != 0 {
            addr_out(addr, lenp, &from)?;
        }
        return Ok(k);
    }
    let s = sock(fd)?;
    if !matches!(s, Sock::Unix(..)) {
        aa_sk(&s, "recvmsg", crate::apparmor::MAY_RECEIVE, InetOp::Remote(None))?;
    }
    match s {
        Sock::Unix(f, u) => {
            let r = unix_recv(&u, &iov, flags, nonblock_of(&f, flags))?;
            if addr != 0 {
                addr_out(addr, lenp, r.from.as_deref().unwrap_or(&[]))?;
            }
            Ok(r.ret as i64)
        }
        Sock::Inet(f, u) => {
            let r = inet_recv(&u, &iov, flags, nonblock_of(&f, flags))?;
            if addr != 0 {
                addr_out(addr, lenp, r.from.as_ref().map_or(&[][..], |a| &a[..]))?;
            }
            Ok(r.ret as i64)
        }
        // MSG_ERRQUEUE: raw と ping のエラーの行列 (組を持つもの)
        Sock::Smol(s) if flags & crate::inet::MSG_ERRQUEUE != 0 => {
            let u = s.borrow_mut().mc();
            let r = crate::inet::recv_error(&u, len.min(MAX_RW))?;
            proc::current().pt().copy_out(buf, &r.data).ok_or(-EFAULT)?;
            if addr != 0 {
                addr_out(addr, lenp, r.from.as_deref().unwrap_or(&[]))?;
            }
            Ok(r.ret as i64)
        }
        Sock::Smol(s) => {
            let mut data = uninit(len.min(64 * 1024));
            let (k, from, full) = smol_recv(&s, &mut data, flags & MSG_DONTWAIT != 0, flags & MSG_PEEK != 0)?;
            proc::current().pt().copy_out(buf, &data[..k]).ok_or(-EFAULT)?;
            if addr != 0 {
                addr_out(addr, lenp, &endpoint_bytes(from))?;
            }
            Ok(trunc_ret(&s.borrow(), k, full, flags) as i64)
        }
    }
}

pub fn getsockname(fd: u64, addr: usize, lenp: usize) -> R {
    if let Some((_, n)) = crate::netlink::of_fd(fd) {
        addr_out(addr, lenp, &crate::netlink::name(&n, false))?;
        return Ok(0);
    }
    let s = sock(fd)?;
    aa_sk(&s, "getsockname", crate::apparmor::MAY_GETATTR, InetOp::Sk)?;
    match s {
        Sock::Unix(_, u) => addr_out(addr, lenp, &crate::unix::name(&u, false)?)?,
        Sock::Inet(_, u) => addr_out(addr, lenp, &crate::inet::name(&u, 0)?)?,
        Sock::Smol(s) => {
            let name = smol_name(&s.borrow());
            addr_out(addr, lenp, &name)?;
        }
    }
    Ok(0)
}

pub fn getpeername(fd: u64, addr: usize, lenp: usize) -> R {
    if let Some((_, n)) = crate::netlink::of_fd(fd) {
        addr_out(addr, lenp, &crate::netlink::name(&n, true))?;
        return Ok(0);
    }
    let s = sock(fd)?;
    aa_sk(&s, "getpeername", crate::apparmor::MAY_GETATTR, InetOp::Sk)?;
    match s {
        Sock::Unix(_, u) => addr_out(addr, lenp, &crate::unix::name(&u, true)?)?,
        Sock::Inet(_, u) => addr_out(addr, lenp, &crate::inet::name(&u, 1)?)?,
        Sock::Smol(s) => {
            // ポートの欄が 0 なら ENOTCONN (inet_getname と inet6_getname の inet_dport)
            let peer = s.borrow().peer;
            if peer.is_none_or(|p| p.port == 0) {
                return Err(-ENOTCONN);
            }
            addr_out(addr, lenp, &endpoint_bytes(peer))?;
        }
    }
    Ok(0)
}

// ---- どのソケットにもある SOL_SOCKET のもの (Linux の net/core/sock.c の sk_setsockopt と sk_getsockopt) ----

/// SOF_TIMESTAMPING_* (include/uapi/linux/net_tstamp.h)
const TS_RX_SOFTWARE: u32 = 1 << 3;
const TS_SOFTWARE: u32 = 1 << 4;
const TS_OPT_ID: u32 = 1 << 7;
const TS_OPT_STATS: u32 = 1 << 12;
const TS_OPT_TSONLY: u32 = 1 << 11;
const TS_BIND_PHC: u32 = 1 << 15;
const TS_OPT_ID_TCP: u32 = 1 << 16;
const TS_OPT_RX_FILTER: u32 = 1 << 17;
const TS_MASK: u32 = (1 << 19) - 1;

/// どの種類のソケットか (sk_is_unix、sk_is_tcp、SOCK_DGRAM の UDP)。tcp_closed は TCP の CLOSE か LISTEN、reuseport は
/// SO_REUSEPORT (の組に入っている)、bound_dev はむすんだ口
#[derive(Clone, Copy)]
pub struct SkKind {
    pub unix: bool,
    pub tcp: bool,
    pub udp: bool,
    pub tcp_closed: bool,
    pub reuseport: bool,
    pub bound_dev: i32,
    pub netns: u64,
}

/// inet.rs と unix.rs のソケットが持つ、ほかに使い道の少ない SOL_SOCKET の値 (Linux の sk_flags の SOCK_RCVTSTAMP
/// など、sk_tsflags、sk_mark、sk_ll_usec、sk_max_pacing_rate、sk_txtime など)
#[derive(Clone)]
pub struct SkOpts {
    /// SO_DEBUG (SOCK_DBG)
    pub debug: bool,
    pub no_check: bool,
    /// SO_TIMESTAMP (SOCK_RCVTSTAMP)、SO_TIMESTAMPNS (SOCK_RCVTSTAMPNS)、_NEW のもの (SOCK_TSTAMP_NEW)
    pub rcvtstamp: bool,
    pub rcvtstampns: bool,
    pub tstamp_new: bool,
    /// SO_TIMESTAMPING の印と bind_phc
    pub tsflags: u32,
    pub bind_phc: i32,
    /// 送った時刻の番号 (sk_tskey: SOF_TIMESTAMPING_OPT_ID をつけたときに 0 から)
    pub tskey: u32,
    pub mark: u32,
    pub rcvmark: bool,
    pub rcvprio: bool,
    pub rxq_ovfl: bool,
    pub wifi_status: bool,
    pub nofcs: bool,
    pub select_err: bool,
    pub passsec: bool,
    /// SO_LOCK_FILTER (SOCK_FILTER_LOCKED)
    pub filter_locked: bool,
    /// SO_ATTACH_FILTER でつけた classic BPF (sk_filter。accept の子とは同じものを分けあう)
    pub filter: Option<alloc::sync::Arc<crate::sockfilter::Prog>>,
    pub busy_poll: i32,
    pub prefer_busy_poll: bool,
    pub busy_budget: u16,
    pub pacing: u64,
    pub incoming_cpu: i32,
    pub zerocopy: bool,
    /// SO_TXTIME: (clockid, flags)。決めたら SOCK_TXTIME
    pub txtime: Option<(i32, u32)>,
    pub txrehash: u8,
    /// sock_gen_cookie (0 ならまだ)
    pub cookie: u64,
}

impl SkOpts {
    /// 新しいソケット (sock_init_data: sk_incoming_cpu -1、sk_max_pacing_rate ~0、sk_txrehash は
    /// net.core.txrehash の 1)
    pub const fn new() -> Self {
        SkOpts {
            debug: false,
            no_check: false,
            rcvtstamp: false,
            rcvtstampns: false,
            tstamp_new: false,
            tsflags: 0,
            bind_phc: 0,
            tskey: 0,
            mark: 0,
            rcvmark: false,
            rcvprio: false,
            rxq_ovfl: false,
            wifi_status: false,
            nofcs: false,
            select_err: false,
            passsec: false,
            filter_locked: false,
            filter: None,
            busy_poll: 0,
            prefer_busy_poll: false,
            busy_budget: 0,
            pacing: u64::MAX,
            incoming_cpu: -1,
            zerocopy: false,
            txtime: None,
            txrehash: 1,
            cookie: 0,
        }
    }

    /// accept で作る子 (sk_clone_lock: 値を写して、cookie は新しく)
    pub fn child(&self) -> Self {
        SkOpts { cookie: 0, ..self.clone() }
    }

    /// 受けたものに時刻を書くか (SO_TIMESTAMP* か、SO_TIMESTAMPING の SOFTWARE と RX_SOFTWARE)
    pub fn want_rx_time(&self) -> bool {
        self.rcvtstamp || (self.tsflags & TS_SOFTWARE != 0 && (self.tsflags & TS_RX_SOFTWARE != 0 || self.tsflags & TS_OPT_RX_FILTER == 0))
    }

    /// 受けたものに時刻の印をつけさせるか (Linux の sock_enable_timestamp: SO_TIMESTAMP* か
    /// SOF_TIMESTAMPING_RX_SOFTWARE。Linux はどれかのソケットがたのめば受けたものみなにつける: netstamp_needed_key)
    pub fn netstamp(&self) -> bool {
        self.rcvtstamp || self.tsflags & TS_RX_SOFTWARE != 0
    }
}

static NEXT_COOKIE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// ソケットの cookie (sock_gen_cookie: はじめて聞かれたときに決める。SO_COOKIE と sock_diag の idiag_cookie)
pub fn gen_cookie(o: &mut SkOpts) -> u64 {
    if o.cookie == 0 {
        o.cookie = NEXT_COOKIE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    o.cookie
}

/// SOL_SOCKET の setsockopt のうち、どのソケットにもあるもの (val は 4 バイトから)。知らないものは None
pub fn sk_set(o: &mut SkOpts, k: SkKind, opt: i32, val: &[u8]) -> Option<Result<(), i64>> {
    use crate::cred::{CAP_NET_ADMIN, CAP_NET_RAW};
    let v = i32::from_le_bytes(val[..4].try_into().unwrap());
    let b = v != 0;
    let c = proc::current_cred_ref();
    let r = match opt {
        // SO_DEBUG: 入れるのは CAP_NET_ADMIN
        1 => {
            if b && !c.capable(CAP_NET_ADMIN) {
                Err(-EACCES)
            } else {
                o.debug = b;
                Ok(())
            }
        }
        11 => {
            o.no_check = b;
            Ok(())
        }
        14 | 49 | 53 => {
            if opt == 49 {
                o.incoming_cpu = v;
            }
            Ok(())
        }
        // SO_TIMESTAMP、SO_TIMESTAMPNS と _NEW のもの (sock_set_timestamp)
        29 | 35 | 63 | 64 => {
            o.rcvtstamp = b;
            o.rcvtstampns = b && (opt == 35 || opt == 64);
            if b {
                o.tstamp_new = opt >= 63;
            }
            Ok(())
        }
        // SO_TIMESTAMPING (sock_set_timestamping): 8 バイトなら struct so_timestamping (flags と bind_phc)
        37 | 65 => {
            let (f, phc) = if val.len() == 8 { (v as u32, i32::from_le_bytes(val[4..8].try_into().unwrap())) } else { (v as u32, 0) };
            if f & !TS_MASK != 0 || (f & TS_OPT_ID_TCP != 0 && f & TS_OPT_ID == 0) {
                Err(crate::why::inval())
            } else if f & TS_OPT_ID != 0 && o.tsflags & TS_OPT_ID == 0 && k.tcp && k.tcp_closed {
                Err(crate::why::inval())
            } else if f & TS_OPT_STATS != 0 && f & TS_OPT_TSONLY == 0 {
                Err(crate::why::inval())
            } else if f & TS_BIND_PHC != 0 {
                // sock_timestamping_bind_phc: むすんだ口がなければ EOPNOTSUPP。口に PHC はない
                Err(if k.bound_dev == 0 { -EOPNOTSUPP } else { crate::why::inval() })
            } else {
                // OPT_ID を新しくつけたら番号は 0 から (TCP は送ったバイトの数から: aios の TCP は時刻を送らない)
                if f & TS_OPT_ID != 0 && o.tsflags & TS_OPT_ID == 0 {
                    o.tskey = 0;
                }
                o.tsflags = f;
                o.bind_phc = phc;
                o.tstamp_new = opt == 65;
                Ok(())
            }
        }
        // SO_DETACH_FILTER (sk_detach_filter: 止めてあれば EPERM、なければ ENOENT)
        27 => {
            if o.filter_locked {
                Err(-EPERM)
            } else {
                o.filter.take().map(|_| ()).ok_or(-ENOENT)
            }
        }
        44 => {
            if o.filter_locked && !b {
                Err(-EPERM)
            } else {
                o.filter_locked = b;
                Ok(())
            }
        }
        36 => {
            if !c.capable(CAP_NET_RAW) && !c.capable(CAP_NET_ADMIN) {
                Err(-EPERM)
            } else {
                o.mark = v as u32;
                Ok(())
            }
        }
        75 | 82 | 40 | 41 | 43 | 45 => {
            *match opt {
                75 => &mut o.rcvmark,
                82 => &mut o.rcvprio,
                40 => &mut o.rxq_ovfl,
                41 => &mut o.wifi_status,
                43 => &mut o.nofcs,
                _ => &mut o.select_err,
            } = b;
            Ok(())
        }
        // SO_PASSSEC は AF_UNIX (と netlink) だけ
        34 => {
            if k.unix {
                o.passsec = b;
                Ok(())
            } else {
                Err(-EOPNOTSUPP)
            }
        }
        46 => {
            if v < 0 {
                Err(crate::why::inval())
            } else {
                o.busy_poll = v;
                Ok(())
            }
        }
        69 => {
            if b && !c.capable(CAP_NET_ADMIN) {
                Err(-EPERM)
            } else {
                o.prefer_busy_poll = b;
                Ok(())
            }
        }
        70 => {
            if v > o.busy_budget as i32 && !c.capable(CAP_NET_ADMIN) {
                Err(-EPERM)
            } else if !(0..=u16::MAX as i32).contains(&v) {
                Err(crate::why::inval())
            } else {
                o.busy_budget = v as u16;
                Ok(())
            }
        }
        // SO_MAX_PACING_RATE: 8 バイトなら unsigned long、~0U は ~0UL
        47 => {
            o.pacing = if val.len() >= 8 {
                u64::from_le_bytes(val[..8].try_into().unwrap())
            } else if v as u32 == u32::MAX {
                u64::MAX
            } else {
                v as u32 as u64
            };
            Ok(())
        }
        // SO_ATTACH_BPF と SO_ATTACH_REUSEPORT_EBPF: bpf のプログラムはないので、fd が何でも EOPNOTSUPP
        50 | 52 => Err(if val.len() == 4 { -EOPNOTSUPP } else { crate::why::inval() }),
        // SO_ATTACH_FILTER (TCP につけるのは CAP_NET_ADMIN、copy_bpf_fprog_from_user: struct sock_fprog の 16 バイト、
        // sk_attach_filter: 止めてあれば EPERM、あとは sockfilter.rs の確かめ)。前のものは置きかえる
        26 => {
            if k.tcp && !c.capable(CAP_NET_ADMIN) {
                Err(-EPERM)
            } else if val.len() < crate::sockfilter::FPROG {
                Err(crate::why::inval())
            } else if o.filter_locked {
                Err(-EPERM)
            } else {
                crate::sockfilter::load(val).map(|p| o.filter = Some(p))
            }
        }
        // SO_ATTACH_REUSEPORT_CBPF (inet は inet.rs の reuse_attach。ほかは組がないので、確かめのあと EINVAL)
        51 => {
            if val.len() < crate::sockfilter::FPROG {
                Err(crate::why::inval())
            } else if o.filter_locked {
                Err(-EPERM)
            } else {
                crate::sockfilter::load(val).and(Err(crate::why::inval()))
            }
        }
        // SO_DETACH_REUSEPORT_BPF (reuseport_detach_prog)
        68 => Err(if o.filter_locked {
            -EPERM
        } else if k.reuseport {
            -ENOENT
        } else {
            crate::why::inval()
        }),
        // SO_ZEROCOPY: TCP と UDP だけ、0 か 1
        60 => {
            if !(k.tcp || k.udp) {
                Err(-EOPNOTSUPP)
            } else if !(0..=1).contains(&v) {
                Err(crate::why::inval())
            } else {
                o.zerocopy = b;
                Ok(())
            }
        }
        // SO_TXTIME: struct sock_txtime (8 バイト)。CLOCK_MONOTONIC のほかは CAP_NET_ADMIN、REALTIME、MONOTONIC、
        // TAI だけ (sockopt_validate_clockid)
        61 => {
            if val.len() != 8 {
                Err(crate::why::inval())
            } else {
                let f = u32::from_le_bytes(val[4..8].try_into().unwrap());
                if f & !3 != 0 {
                    Err(crate::why::inval())
                } else if v != 1 && !c.capable(CAP_NET_ADMIN) {
                    Err(-EPERM)
                } else if !matches!(v, 0 | 1 | 11) {
                    Err(crate::why::inval())
                } else {
                    o.txtime = Some((v, f));
                    Ok(())
                }
            }
        }
        // SO_RESERVE_MEM: 入れものの memcg で数えないので、ふやすのは EOPNOTSUPP (sock_reserve_memory)
        73 => Err(if !(0..=1 << 30).contains(&v) { crate::why::inval() } else { -EOPNOTSUPP }),
        74 => {
            if !k.tcp {
                Err(-EOPNOTSUPP)
            } else if !(-1..=1).contains(&v) {
                Err(crate::why::inval())
            } else {
                // SOCK_TXREHASH_DEFAULT (255) は net.core.txrehash (1)
                o.txrehash = if v as u8 == 255 { 1 } else { v as u8 };
                Ok(())
            }
        }
        // SO_DEVMEM_DONTNEED: TCP だけ。struct dmabuf_token (8 バイト) を 128 まで。devmem のページはないので何もしない
        80 => {
            if !k.tcp {
                Err(-EBADF)
            } else if val.len() % 8 != 0 || val.len() > 8 * 128 {
                Err(crate::why::inval())
            } else {
                Ok(())
            }
        }
        _ => return None,
    };
    Some(r)
}

/// SOL_SOCKET の getsockopt のうち、どのソケットにもあるもの (len は入れ物の長さ。答えは len までに切る)。知らないもの
/// は None
pub fn sk_get(o: &mut SkOpts, k: SkKind, opt: i32, len: i32) -> Option<Result<Vec<u8>, i64>> {
    let int = |v: i32| v.to_le_bytes().to_vec();
    let mut b = match opt {
        1 => int(o.debug as i32),
        11 => int(o.no_check as i32),
        14 | 56 | 73 => int(0),
        29 => int((o.rcvtstamp && !o.tstamp_new && !o.rcvtstampns) as i32),
        35 => int((o.rcvtstampns && !o.tstamp_new) as i32),
        63 => int((o.rcvtstamp && o.tstamp_new) as i32),
        64 => int((o.rcvtstampns && o.tstamp_new) as i32),
        // struct so_timestamping。_NEW は _NEW で決めたときだけ
        37 | 65 => {
            let mut b = alloc::vec![0u8; 8];
            if opt == 37 || o.tstamp_new {
                b[..4].copy_from_slice(&o.tsflags.to_le_bytes());
                b[4..].copy_from_slice(&o.bind_phc.to_le_bytes());
            }
            b
        }
        // SO_GET_FILTER: つけた命令のまま (len と optlen は命令の数なので、getsockopt が見る)
        26 => return Some(Ok(o.filter.as_ref().map_or(Vec::new(), |p| p.orig_insns()))),
        34 if !k.unix => return Some(Err(-EOPNOTSUPP)),
        34 => int(o.passsec as i32),
        36 => int(o.mark as i32),
        75 => int(o.rcvmark as i32),
        82 => int(o.rcvprio as i32),
        40 => int(o.rxq_ovfl as i32),
        41 => int(o.wifi_status as i32),
        43 => int(o.nofcs as i32),
        44 => int(o.filter_locked as i32),
        45 => int(o.select_err as i32),
        46 => int(o.busy_poll),
        69 => int(o.prefer_busy_poll as i32),
        // SO_BPF_EXTENSIONS: SKF_AD_MAX
        48 => int(64),
        47 => {
            if len >= 8 {
                o.pacing.to_le_bytes().to_vec()
            } else {
                int(o.pacing.min(u32::MAX as u64) as u32 as i32)
            }
        }
        49 => int(o.incoming_cpu),
        57 => {
            if len < 8 {
                return Some(Err(crate::why::inval()));
            }
            gen_cookie(o).to_le_bytes().to_vec()
        }
        // SO_NETNS_COOKIE: 長さはちょうど 8
        71 => {
            if len != 8 {
                return Some(Err(crate::why::inval()));
            }
            (k.netns + 1).to_le_bytes().to_vec()
        }
        60 => int(o.zerocopy as i32),
        61 => {
            let (id, f) = o.txtime.unwrap_or((0, 0));
            let mut b = int(id);
            b.extend_from_slice(&f.to_le_bytes());
            b
        }
        74 if !k.tcp => return Some(Err(-EOPNOTSUPP)),
        74 => int(o.txrehash as i32),
        _ => return None,
    };
    b.truncate(len as usize);
    Some(Ok(b))
}

/// SO_MEMINFO の答え (sk_get_meminfo: rmem_alloc、rcvbuf、wmem_alloc、sndbuf、fwd_alloc、wmem_queued、optmem、
/// backlog、drops の 9 つの u32 を len まで)
pub fn meminfo(rmem: usize, rcvbuf: usize, wmem: usize, sndbuf: usize, len: i32) -> Vec<u8> {
    let mut b: Vec<u8> = [rmem, rcvbuf, wmem, sndbuf, 0, 0, 0, 0, 0].iter().flat_map(|&x| (x as u32).to_le_bytes()).collect();
    b.truncate(len.max(0) as usize);
    b
}

/// 受けたものにつける SOL_SOCKET の付帯データ (Linux の __sock_recv_cmsgs と __sock_recv_timestamp: 時刻、
/// SO_TIMESTAMPING の software の時刻、SO_MARK、SO_PRIORITY)。t は受けた時刻 (CLOCK_REALTIME の ns。0 なら読む時)
pub fn rx_cmsgs(o: &SkOpts, t: u64, mark: Option<u32>, prio: Option<u32>, out: &mut Vec<(i32, i32, Vec<u8>)>) {
    let t = if t == 0 { crate::timer::epoch_ns() } else { t };
    let (sec, nsec) = ((t / 1_000_000_000) as i64, (t % 1_000_000_000) as i64);
    if o.rcvtstamp {
        let mut b = sec.to_le_bytes().to_vec();
        if o.rcvtstampns {
            b.extend_from_slice(&nsec.to_le_bytes());
            out.push((1, if o.tstamp_new { 64 } else { 35 }, b));
        } else {
            b.extend_from_slice(&(nsec / 1000).to_le_bytes());
            out.push((1, if o.tstamp_new { 63 } else { 29 }, b));
        }
    }
    if o.tsflags & TS_SOFTWARE != 0 && (o.tsflags & TS_RX_SOFTWARE != 0 || o.tsflags & TS_OPT_RX_FILTER == 0) {
        // struct scm_timestamping: ts[0] が software、[1] と [2] は 0
        let mut b = alloc::vec![0u8; 48];
        b[..8].copy_from_slice(&sec.to_le_bytes());
        b[8..16].copy_from_slice(&nsec.to_le_bytes());
        out.push((1, if o.tstamp_new { 65 } else { 37 }, b));
    }
    if let Some(m) = mark.filter(|_| o.rcvmark) {
        out.push((1, 36, m.to_le_bytes().to_vec()));
    }
    if let Some(p) = prio.filter(|_| o.rcvprio) {
        out.push((1, 12, p.to_le_bytes().to_vec()));
    }
}

/// エラーの行列の送った時刻につける時刻 (__sock_recv_timestamp: SO_TIMESTAMP* と、SOFTWARE なら SCM_TIMESTAMPING。
/// エラーの行列のものは RX_SOFTWARE や OPT_RX_FILTER を見ない)。t は送った時刻
pub fn err_tstamp_cmsgs(o: &SkOpts, t: u64, out: &mut Vec<(i32, i32, Vec<u8>)>) {
    let rx = SkOpts {
        tsflags: o.tsflags & TS_SOFTWARE,
        ..o.clone()
    };
    rx_cmsgs(&rx, t, None, None, out);
}

pub fn getsockopt(fd: u64, level: u64, opt: u64, val: usize, lenp: usize) -> R {
    const SOL_SOCKET: u64 = 1;
    const SO_TYPE: u64 = 3;
    const SO_ERROR: u64 = 4;
    // SO_ERROR: recvmmsg と sendmmsg がとっておいたエラーが先 (読むと消える。受けとりのほうから)
    if level == SOL_SOCKET && opt == SO_ERROR
        && let Ok(f) = fd_file(fd)
        && (f.borrow().recv_err != 0 || f.borrow().send_err != 0)
    {
        let pt = proc::current().pt();
        let mut l = [0u8; 4];
        pt.copy_in(&mut l, lenp).ok_or(-EFAULT)?;
        let len = i32::from_le_bytes(l);
        if len < 0 {
            return Err(crate::why::inval());
        }
        let e = {
            let mut b = f.borrow_mut();
            if b.recv_err != 0 { core::mem::take(&mut b.recv_err) } else { core::mem::take(&mut b.send_err) }
        };
        let v = ((-e) as i32).to_le_bytes();
        let k = (len as usize).min(4);
        pt.copy_out(val, &v[..k]).ok_or(-EFAULT)?;
        pt.copy_out(lenp, &(k as u32).to_le_bytes()).ok_or(-EFAULT)?;
        return Ok(0);
    }
    if let Some((_, n)) = crate::netlink::of_fd(fd) {
        let v = crate::netlink::getsockopt(&n, level, opt)?;
        let pt = proc::current().pt();
        let mut l = [0u8; 4];
        pt.copy_in(&mut l, lenp).ok_or(-EFAULT)?;
        let len = i32::from_le_bytes(l);
        if len < 0 {
            return Err(crate::why::inval());
        }
        // SO_GET_FILTER: len と optlen は命令の数 (下の blocks と同じ)
        if (level, opt) == (SOL_SOCKET, 26) {
            if len != 0 && (len as usize) < v.len() / 8 {
                return Err(crate::why::inval());
            }
            if len != 0 {
                pt.copy_out(val, &v).ok_or(-EFAULT)?;
            }
            pt.copy_out(lenp, &((v.len() / 8) as u32).to_le_bytes()).ok_or(-EFAULT)?;
            return Ok(0);
        }
        let k = (len as usize).min(v.len());
        pt.copy_out(val, &v[..k]).ok_or(-EFAULT)?;
        pt.copy_out(lenp, &(k as u32).to_le_bytes()).ok_or(-EFAULT)?;
        return Ok(0);
    }
    let s = sock(fd)?;
    // AppArmor: 長さを読む前に (do_sock_getsockopt)
    match &s {
        Sock::Unix(_, u) if crate::apparmor::confined() => crate::unix::aa_opt(u, "getsockopt", crate::apparmor::MAY_GETOPT, opt as u32)?,
        _ => aa_sk(&s, "getsockopt", crate::apparmor::MAY_GETOPT, InetOp::Cmd(crate::apparmor::CMD_OPT, &[level as u16, opt as u16]))?,
    }
    let pt = proc::current().pt();
    let mut l = [0u8; 4];
    pt.copy_in(&mut l, lenp).ok_or(-EFAULT)?;
    let len = i32::from_le_bytes(l);
    // IP_MSFILTER と MCAST_MSFILTER (IPv6 のものも): 頭 (組と口、たのむ送り元の数) を読んでから。頭より短ければ
    // EINVAL。書くのは頭とたのまれた数までの送り元 (len を見ない: do_ip_getsockopt と ipv6_get_msfilter)
    let msf = match &s {
        Sock::Inet(_, u) if (level == 0 && (opt == 41 || opt == 48)) || (level == 41 && opt == 48) => Some(u.clone()),
        Sock::Smol(x) if mc_opt(x.borrow().v6(), level, opt) && (opt == 41 || opt == 48) => Some(x.borrow_mut().mc()),
        _ => None,
    };
    if let Some(u) = msf {
        let head = if opt == 41 { 16 } else { 144 };
        if len < head {
            return Err(crate::why::inval());
        }
        let mut h = alloc::vec![0u8; head as usize];
        pt.copy_in(&mut h, val).ok_or(-EFAULT)?;
        let v = crate::inet::msfilter_get(&u, level as i32, opt as i32, &h)?;
        pt.copy_out(lenp, &(v.len() as u32).to_le_bytes()).ok_or(-EFAULT)?;
        pt.copy_out(val, &v).ok_or(-EFAULT)?;
        return Ok(0);
    }
    // SO_PEERGROUPS (AF_UNIX: 入れ物が短ければ、いる長さを optlen に書いて ERANGE)
    if let (SOL_SOCKET, 59, Sock::Unix(_, u)) = (level, opt, &s) {
        if len < 0 {
            return Err(crate::why::inval());
        }
        let g = crate::unix::peergroups(u)?;
        if (len as usize) < g.len() {
            pt.copy_out(lenp, &(g.len() as u32).to_le_bytes()).ok_or(-EFAULT)?;
            return Err(-ERANGE);
        }
        pt.copy_out(val, &g).ok_or(-EFAULT)?;
        pt.copy_out(lenp, &(g.len() as u32).to_le_bytes()).ok_or(-EFAULT)?;
        return Ok(0);
    }
    // SO_GET_FILTER (sk_get_filter): len と optlen はバイトでなく命令の数。len が 0 なら数だけ、たりなければ EINVAL、
    // なければ 0
    let blocks = (level, opt) == (SOL_SOCKET, 26);
    if blocks && len < 0 {
        return Err(crate::why::inval());
    }
    let qlen = if blocks { i32::MAX } else { len };
    let v = match s {
        Sock::Unix(_, u) => crate::unix::getsockopt(&u, level as i32, opt as i32, qlen)?,
        Sock::Inet(_, u) => crate::inet::getsockopt(&u, level as i32, opt as i32, qlen)?,
        // IPV6_HOPOPTS (raw の ICMPv6: ipv6_getsockopt_sticky。決めたものを len まで、なければ 0 バイト)
        Sock::Smol(s) if (level, opt) == (41, 54) && s.borrow().proto == Proto::Raw6 => {
            if len < 0 {
                return Err(crate::why::inval());
            }
            let mut b = s.borrow().hopopts.clone();
            b.truncate(len as usize);
            b
        }
        Sock::Smol(s) if other_level(s.borrow().v6(), level) => return Err(-ENOPROTOOPT),
        // SO_ERROR (sock_error: 読んだら 0 に。ICMP のエラー)
        Sock::Smol(s) if (level, opt) == (SOL_SOCKET, SO_ERROR) => {
            if len < 0 {
                return Err(crate::why::inval());
            }
            let u = s.borrow_mut().mc();
            let mut b = ((-crate::inet::take_err(&u)) as i32).to_le_bytes().to_vec();
            b.truncate(len.min(4) as usize);
            b
        }
        // IPV6_MULTICAST_ALL と IP_MULTICAST_ALL、エラーの行列のもの (組を持つもの。組に入る option は inet.rs が
        // ENOPROTOOPT)
        Sock::Smol(s) if holder_opt(s.borrow().v6(), level, opt) || (level == SOL_SOCKET && timeo_opt(opt)) => {
            let u = s.borrow_mut().mc();
            crate::inet::getsockopt(&u, level as i32, opt as i32, len)?
        }
        // ICMP6_FILTER (raw の ICMPv6: 32 バイト)
        Sock::Smol(s) if (level, opt) == (58, 1) && s.borrow().proto == Proto::Raw6 => {
            let f = s.borrow().filter6;
            let mut b: Vec<u8> = f.iter().flat_map(|w| w.to_le_bytes()).collect();
            b.truncate(len.clamp(0, 32) as usize);
            b
        }
        Sock::Smol(s) => {
            // SOL_SOCKET の SO_ATTACH_FILTER など (sk_get が知っているもの)
            let k = s.borrow().sk_kind();
            let sk = if level == SOL_SOCKET && !matches!(opt, SO_TYPE | 38 | 39) {
                sk_get(&mut s.borrow_mut().sk, k, opt as i32, qlen)
            } else {
                None
            };
            match sk {
                Some(r) => r?,
                None => {
                    let v: i32 = match (level, opt) {
                        (SOL_SOCKET, SO_TYPE) => if matches!(s.borrow().proto, Proto::Raw | Proto::Raw6) { 3 } else { 2 },
                        // SO_PROTOCOL と SO_DOMAIN
                        (SOL_SOCKET, 38) => s.borrow().ipproto as i32,
                        (SOL_SOCKET, 39) => (if s.borrow().v6() { AF_INET6 } else { AF_INET }) as i32,
                        (0, 2) => s.borrow().ttl.unwrap_or(64) as i32,
                        (41, 16) if s.borrow().v6() => s.borrow().ttl.unwrap_or(64) as i32,
                        (41, 18) if s.borrow().v6() => s.borrow().mc_hops.unwrap_or(1) as i32,
                        _ => 0,
                    };
                    let mut b = v.to_le_bytes().to_vec();
                    b.truncate(len.clamp(0, 4) as usize);
                    b
                }
            }
        }
    };
    if blocks && len != 0 && (len as usize) < v.len() / 8 {
        return Err(crate::why::inval());
    }
    if !v.is_empty() && !(blocks && len == 0) {
        pt.copy_out(val, &v).ok_or(-EFAULT)?;
    }
    let n = if blocks { v.len() / 8 } else { v.len() };
    pt.copy_out(lenp, &(n as u32).to_le_bytes()).ok_or(-EFAULT)?;
    Ok(0)
}

pub fn shutdown(fd: u64, how: u64) -> R {
    if crate::netlink::of_fd(fd).is_some() {
        return Err(-EOPNOTSUPP);
    }
    let s = sock(fd)?;
    aa_sk(&s, "socket_shutdown", crate::apparmor::MAY_SHUTDOWN, InetOp::Sk)?;
    match s {
        Sock::Unix(_, u) => crate::unix::shutdown(&u, how as u32 as u64),
        Sock::Inet(_, u) => crate::inet::shutdown(&u, how),
        Sock::Smol(_) => Ok(0),
    }
}

/// struct msghdr: (name, namelen の場所, iov の (base, len) たち, controllen の場所, flags の場所)
struct MsgHdr {
    name: usize,
    namelen_at: usize,
    iov: Vec<(usize, usize)>,
    control: usize,
    controllen: usize,
    controllen_at: usize,
    flags_at: usize,
}

fn read_msghdr(va: usize) -> Result<MsgHdr, i64> {
    let pt = proc::current().pt();
    let mut b = [0u8; 56];
    pt.copy_in(&mut b, va).ok_or(-EFAULT)?;
    let u = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) as usize;
    let (iov_at, iovlen) = (u(16), u(24));
    if iovlen > 1024 {
        return Err(-EMSGSIZE);
    }
    let mut iov = Vec::with_capacity(iovlen);
    for i in 0..iovlen {
        let mut e = [0u8; 16];
        pt.copy_in(&mut e, iov_at + i * 16).ok_or(-EFAULT)?;
        iov.push((u64::from_le_bytes(e[..8].try_into().unwrap()) as usize, u64::from_le_bytes(e[8..].try_into().unwrap()) as usize));
    }
    Ok(MsgHdr { name: u(0), namelen_at: va + 8, iov, control: u(32), controllen: u(40), controllen_at: va + 40, flags_at: va + 48 })
}

/// 付帯データの大きさのかぎり (Linux の net.core.optmem_max)
pub const OPTMEM_MAX: usize = 128 << 10;

/// sendmsg の名前と付帯データ (Linux の ___sys_sendmsg: msghdr、名前 (長さ < 0 は EINVAL、128 まで)、iovec、付帯データ
/// (OPTMEM_MAX に入らなければ ENOBUFS))
fn send_parts(m: &MsgHdr) -> Result<(Option<Vec<u8>>, Vec<u8>), i64> {
    let pt = proc::current().pt();
    let mut l = [0u8; 4];
    pt.copy_in(&mut l, m.namelen_at).ok_or(-EFAULT)?;
    let namelen = i32::from_le_bytes(l);
    if namelen < 0 {
        return Err(crate::why::inval());
    }
    let to = if m.name != 0 && namelen > 0 { Some(addr_in(m.name, (namelen as usize).min(128))?) } else { None };
    let n = if m.control != 0 { m.controllen } else { 0 };
    // optmem_max に入るだけ (sock_kmalloc)
    if n >= OPTMEM_MAX {
        return Err(-ENOBUFS);
    }
    let mut ctl = vec![0u8; n];
    if n != 0 {
        pt.copy_in(&mut ctl, m.control).ok_or(-EFAULT)?;
    }
    Ok((to, ctl))
}

pub fn sendmsg(fd: u64, msg: usize, flags: u64) -> R {
    take_send_err(fd)?;
    if let Some((_, n)) = crate::netlink::of_fd(fd) {
        let m = read_msghdr(msg)?;
        let (to, _) = send_parts(&m)?;
        return nl_send(&n, &m.iov, to.as_deref(), flags);
    }
    let s = sock(fd)?;
    let m = read_msghdr(msg)?;
    let total = m.iov.iter().fold(0usize, |a, x| a.saturating_add(x.1)).min(MAX_RW);
    match s {
        Sock::Unix(f, u) => {
            let (to, ctl) = send_parts(&m)?;
            crate::unix::send(&u, crate::unix::Src::User(&m.iov), total, to.as_deref(), &ctl, flags, nonblock_of(&f, flags))
        }
        Sock::Inet(f, u) => {
            let (to, ctl) = send_parts(&m)?;
            lsm_send(&u, flags, to.as_deref())?;
            crate::inet::send(&u, crate::unix::Src::User(&m.iov), total, to.as_deref(), &ctl, flags, nonblock_of(&f, flags))
        }
        Sock::Smol(s) => {
            let namelen = if m.name != 0 {
                let mut l = [0u8; 4];
                proc::current().pt().copy_in(&mut l, m.namelen_at).ok_or(-EFAULT)?;
                Some(u32::from_le_bytes(l) as usize)
            } else {
                None
            };
            if crate::apparmor::confined() {
                let to = namelen.map(|n| addr_in(m.name, n)).transpose()?;
                aa_sk(&Sock::Smol(s.clone()), "sendmsg", crate::apparmor::MAY_SEND, InetOp::Remote(to.as_deref()))?;
            }
            let to = namelen.map(|n| smol_dst(&s, m.name, n)).transpose()?;
            // 65535 バイトまで (ping_common_sendmsg と raw_sendmsg)。入れ物を作る前に見る
            if total > 65535 {
                return Err(-EMSGSIZE);
            }
            // 付帯データは見ない (大きさのかぎりだけ: send_parts と同じ)
            if m.controllen > OPTMEM_MAX {
                return Err(-ENOBUFS);
            }
            let mut data = vec![0u8; total];
            let mut at = 0;
            for (base, len) in &m.iov {
                proc::current().pt().copy_in(&mut data[at..at + len], *base).ok_or(-EFAULT)?;
                at += len;
            }
            let n = smol_send(&s, &data, to, flags)?;
            Ok(n as i64)
        }
    }
}

/// recvmmsg / sendmmsg: struct mmsghdr (msghdr 56 バイト + msg_len) の並びを 1 つずつ (vlen は UIO_MAXIOV まで)。
/// 1 つもできなければそのエラー、できたあとのエラーはそこまでの数 (Linux と同じ)。待つのも Linux と同じく 1 つずつ
/// (MSG_WAITFORONE なら 2 つ目からは待たない)。aios がえらんだちがい (recvmmsg-timeout): recvmmsg の timeout は
/// 呼び出しの締め切りで、受けとりで眠るのはそこまで (時間切れで、受けたものがあればその数、なければ EAGAIN)。Linux は
/// datagram を受けたあとにしか見ないので、vlen より少なければいつまでも待つ (recvmmsg(2) の BUGS)。残りの時間は Linux
/// と同じく timeout に書きもどす (受けたものがあるとき)
pub fn mmsg(fd: u64, vec: usize, vlen: usize, flags: u64, send: bool, timeout: usize) -> R {
    const MSG_WAITFORONE: u64 = 0x10000;
    const NS: u64 = 1_000_000_000;
    // Linux の __sys_recvmmsg: timeout を読んで確かめるのは fd より先。眠るのは tick の締め切りまで、残りの時間は
    // ns の終わりの時刻から (tick にくり上げた分で、もとの timeout より長くならないように)
    let end = if timeout != 0 {
        let mut ts = [0u8; 16];
        proc::current().pt().copy_in(&mut ts, timeout).ok_or(-EFAULT)?;
        let sec = i64::from_le_bytes(ts[..8].try_into().unwrap());
        let nsec = i64::from_le_bytes(ts[8..].try_into().unwrap());
        if sec < 0 || !(0..NS as i64).contains(&nsec) {
            return Err(crate::why::inval());
        }
        let ns = (sec as u64).saturating_mul(NS).saturating_add(nsec as u64);
        Some((crate::timer::ticks_after(ns), crate::timer::uptime_ns().saturating_add(ns)))
    } else {
        None
    };
    let deadline = end.map(|(d, _)| d);
    let mut done = 0;
    for i in 0..vlen.min(1024) {
        let hdr = vec + i * 64;
        let mut f = flags & !MSG_WAITFORONE;
        if i > 0 && flags & MSG_WAITFORONE != 0 {
            f |= MSG_DONTWAIT;
        }
        let r = if send {
            sendmsg(fd, hdr, f)
        } else {
            proc::current().recv_deadline = deadline.unwrap_or(0);
            let r = recvmsg(fd, hdr, f);
            proc::current().recv_deadline = 0;
            r
        };
        match r {
            Ok(n) => {
                proc::current().pt().copy_out(hdr + 56, &(n as u32).to_le_bytes()).ok_or(-14)?;
                done += 1;
            }
            Err(e) if done == 0 => return Err(e),
            // aios がえらんだちがい (recvmmsg-error): 受けたあとのエラーはソケットのエラーとは別にとっておき、次の受けとりで
            // かならず返す (Linux は sk_err に書くので、次の send や ICMP のエラーが持っていく)。EAGAIN はとっておかない
            // aios がえらんだちがい (sendmmsg-error): 送ったあとのエラーも send_err にとっておき、次の送りか SO_ERROR で
            // 返す (Linux はなくす)。EAGAIN (いっぱい) と EINTR (シグナル) はソケットのエラーではないので、とっておかない
            Err(e) => {
                if e != -EAGAIN
                    && !(send && e == -proc::EINTR)
                    && let Ok(f) = fd_file(fd)
                {
                    let mut b = f.borrow_mut();
                    if send { b.send_err = e } else { b.recv_err = e }
                }
                break;
            }
        }
        if deadline.is_some_and(|d| crate::timer::ticks() >= d) {
            break;
        }
    }
    if let Some((_, end_ns)) = end
        && done > 0
    {
        let left = end_ns.saturating_sub(crate::timer::uptime_ns());
        let mut ts = [0u8; 16];
        ts[..8].copy_from_slice(&(left / NS).to_le_bytes());
        ts[8..].copy_from_slice(&(left % NS).to_le_bytes());
        proc::current().pt().copy_out(timeout, &ts).ok_or(-EFAULT)?;
    }
    Ok(done)
}

/// 付帯データを入れ物に (Linux の put_cmsg: 頭が入らなければ MSG_CTRUNC だけ、中身が入らなければ切って MSG_CTRUNC)。
/// (書くもの, 使った長さ, flags)
pub fn put_cmsgs(list: &[(i32, i32, Vec<u8>)], space: Option<usize>) -> (Vec<(usize, Vec<u8>)>, usize, u32) {
    let mut writes = Vec::new();
    let (mut used, mut flags) = (0usize, 0u32);
    for (level, typ, data) in list {
        let Some(room) = space.map(|s| s - used) else {
            flags |= MSG_CTRUNC;
            continue;
        };
        if room < 16 {
            flags |= MSG_CTRUNC;
            continue;
        }
        let full = 16 + data.len();
        let mut cmlen = full;
        if room < full {
            flags |= MSG_CTRUNC;
            cmlen = room;
        }
        let mut b = Vec::with_capacity(full);
        b.extend_from_slice(&(cmlen as u64).to_le_bytes());
        b.extend_from_slice(&level.to_le_bytes());
        b.extend_from_slice(&typ.to_le_bytes());
        b.extend_from_slice(data);
        b.truncate(cmlen);
        writes.push((used, b));
        used += full.div_ceil(8) * 8;
        used = used.min(space.unwrap_or(0));
    }
    (writes, used, flags)
}

pub fn recvmsg(fd: u64, msg: usize, flags: u64) -> R {
    take_recv_err(fd)?;
    if let Some((f, n)) = crate::netlink::of_fd(fd) {
        let m = read_msghdr(msg)?;
        let (k, mflags, from) = nl_recv(&f, &n, &m.iov, flags)?;
        let pt = proc::current().pt();
        if m.name != 0 {
            addr_out(m.name, m.namelen_at, &from)?;
        }
        pt.copy_out(m.controllen_at, &0u64.to_le_bytes()).ok_or(-EFAULT)?;
        pt.copy_out(m.flags_at, &mflags.to_le_bytes()).ok_or(-EFAULT)?;
        return Ok(k);
    }
    let s = sock(fd)?;
    let m = read_msghdr(msg)?;
    if !matches!(s, Sock::Unix(..)) {
        aa_sk(&s, "recvmsg", crate::apparmor::MAY_RECEIVE, InetOp::Remote(None))?;
    }
    let pt = proc::current().pt();
    let namelen = |m: &MsgHdr| -> Result<i32, i64> {
        let mut l = [0u8; 4];
        proc::current().pt().copy_in(&mut l, m.namelen_at).ok_or(-EFAULT)?;
        let n = i32::from_le_bytes(l);
        if n < 0 {
            return Err(crate::why::inval());
        }
        Ok(n)
    };
    match s {
        Sock::Unix(f, u) => {
            let namelen = namelen(&m)?;
            let mut r = unix_recv(&u, &m.iov, flags, nonblock_of(&f, flags))?;
            // 名前: 入れ物の長さが 0 なら、名前の長さも 0 (Linux は msg_name を NULL にして受ける)
            if m.name != 0 {
                let from = if namelen > 0 { r.from.clone().unwrap_or_default() } else { Vec::new() };
                addr_out(m.name, m.namelen_at, &from)?;
            }
            let space = (m.control != 0).then_some(m.controllen);
            let cloexec = flags & crate::unix::MSG_CMSG_CLOEXEC != 0;
            let out = crate::unix::scm_out(&mut r, crate::unix::scm_opts(&u), space, cloexec);
            for (off, b) in &out.writes {
                pt.copy_out(m.control + off, b).ok_or(-EFAULT)?;
            }
            let mflags = r.flags | out.flags | (flags & crate::unix::MSG_CMSG_CLOEXEC) as u32;
            pt.copy_out(m.flags_at, &mflags.to_le_bytes()).ok_or(-EFAULT)?;
            pt.copy_out(m.controllen_at, &(out.used as u64).to_le_bytes()).ok_or(-EFAULT)?;
            Ok(r.ret as i64)
        }
        Sock::Inet(f, u) => {
            let namelen = namelen(&m)?;
            let r = inet_recv(&u, &m.iov, flags, nonblock_of(&f, flags))?;
            inet_msg_out(&m, namelen, &r, flags)
        }
        // MSG_ERRQUEUE: raw と ping のエラーの行列 (組を持つもの)
        Sock::Smol(s) if flags & crate::inet::MSG_ERRQUEUE != 0 => {
            let namelen = namelen(&m)?;
            let total = m.iov.iter().fold(0usize, |a, x| a.saturating_add(x.1)).min(MAX_RW);
            let u = s.borrow_mut().mc();
            let r = crate::inet::recv_error(&u, total)?;
            copy_out_iov(&m.iov, &r.data)?;
            inet_msg_out(&m, namelen, &r, flags)
        }
        Sock::Smol(s) => {
            let total: usize = m.iov.iter().map(|(_, l)| l).sum();
            let mut data = uninit(total.min(64 * 1024));
            let (k, from, full) = smol_recv(&s, &mut data, flags & MSG_DONTWAIT != 0, flags & MSG_PEEK != 0)?;
            copy_out_iov(&m.iov, &data[..k])?;
            if m.name != 0 {
                addr_out(m.name, m.namelen_at, &endpoint_bytes(from))?;
            }
            let mflags = if full > k { crate::inet::MSG_TRUNC as u32 } else { 0 };
            pt.copy_out(m.controllen_at, &0u64.to_le_bytes()).ok_or(-EFAULT)?;
            pt.copy_out(m.flags_at, &mflags.to_le_bytes()).ok_or(-EFAULT)?;
            Ok(trunc_ret(&s.borrow(), k, full, flags) as i64)
        }
    }
}

/// recvmsg の答えを msghdr に (名前、付帯データ、msg_flags): inet.rs のソケットと、raw と ping のエラーの行列
fn inet_msg_out(m: &MsgHdr, namelen: i32, r: &crate::inet::Recv, flags: u64) -> R {
    let pt = proc::current().pt();
    if m.name != 0 {
        let from: &[u8] = if namelen > 0 { r.from.as_ref().map_or(&[][..], |a| &a[..]) } else { &[] };
        addr_out(m.name, m.namelen_at, from)?;
    }
    let space = (m.control != 0).then_some(m.controllen);
    let (writes, used, cflags) = put_cmsgs(&r.cmsgs, space);
    for (off, b) in &writes {
        pt.copy_out(m.control + off, b).ok_or(-EFAULT)?;
    }
    let mflags = r.flags | cflags | (flags & MSG_CMSG_CLOEXEC) as u32;
    pt.copy_out(m.flags_at, &mflags.to_le_bytes()).ok_or(-EFAULT)?;
    pt.copy_out(m.controllen_at, &(used as u64).to_le_bytes()).ok_or(-EFAULT)?;
    Ok(r.ret as i64)
}

/// /proc/net/tcp と /proc/net/udp (inet.rs)
pub fn proc_net(want_tcp: bool) -> Result<alloc::string::String, i64> {
    crate::inet::proc_net(want_tcp)
}

pub fn setsockopt(fd: u64, level: u64, opt: u64, val: usize, len: usize) -> R {
    const IPPROTO_IP: u64 = 0;
    const IP_TTL: u64 = 2;
    let nl = crate::netlink::of_fd(fd);
    let s = if nl.is_some() { None } else { Some(sock(fd)?) };
    // Linux の do_sock_setsockopt: 長さ < 0 は EINVAL
    let len = len as u32 as i32;
    if len < 0 {
        return Err(crate::why::inval());
    }
    if let Some((_, n)) = nl {
        let mut b = vec![0u8; (len as usize).min(64)];
        if !b.is_empty() {
            proc::current().pt().copy_in(&mut b, val).ok_or(-EFAULT)?;
        }
        crate::sockfilter::fetch(level, opt, &mut b, len as usize);
        return crate::netlink::setsockopt(&n, level, opt, &b);
    }
    let s = s.unwrap();
    match &s {
        Sock::Unix(_, u) if crate::apparmor::confined() => crate::unix::aa_opt(u, "setsockopt", crate::apparmor::MAY_SETOPT, opt as u32)?,
        _ => aa_sk(&s, "setsockopt", crate::apparmor::MAY_SETOPT, InetOp::Cmd(crate::apparmor::CMD_OPT, &[level as u16, opt as u16]))?,
    }
    let mut b = vec![0u8; (len as usize).min(64)];
    match s {
        Sock::Unix(_, u) => {
            // Linux の sk_setsockopt: SOL_SOCKET でなければ EOPNOTSUPP、4 バイトより短ければ EINVAL、写してから
            if level as i32 != 1 {
                return Err(-EOPNOTSUPP);
            }
            // SO_BINDTODEVICE の名前は短くてもよい
            if len < 4 && opt != 25 {
                return Err(crate::why::inval());
            }
            b.truncate(16);
            proc::current().pt().copy_in(&mut b, val).ok_or(-EFAULT)?;
            crate::sockfilter::fetch(level, opt, &mut b, len as usize);
            crate::unix::setsockopt(&u, level as i32, opt as i32, &b)
        }
        Sock::Inet(_, u) => {
            // struct group_req (MCAST_JOIN_GROUP) は 136 バイト。IP_MSFILTER と MCAST_MSFILTER は送り元の数だけ長く、
            // optmem_max (131072) より長ければ写さずに ENOBUFS (ip_setsockopt と ipv6_set_mcast_msfilter)
            let msf = (level == 0 && (opt == 41 || opt == 48)) || (level == 41 && opt == 48);
            if msf && len > 131072 {
                return Err(-ENOBUFS);
            }
            b.resize((len as usize).min(if msf { 131072 } else { 512 }), 0);
            if !b.is_empty() {
                proc::current().pt().copy_in(&mut b, val).ok_or(-EFAULT)?;
            }
            crate::sockfilter::fetch(level, opt, &mut b, len as usize);
            crate::inet::setsockopt(&u, level as i32, opt as i32, &b)
        }
        Sock::Smol(s) => {
            let raw6 = s.borrow().v6();
            if other_level(raw6, level) {
                return Err(-ENOPROTOOPT);
            }
            // SOL_SOCKET (sk_setsockopt: SO_BINDTODEVICE のほかは 4 バイトから)。知らないものは受けるだけ
            if level == 1 && opt != 25 {
                if len < 4 {
                    return Err(crate::why::inval());
                }
                if timeo_opt(opt) {
                    let mut b = vec![0u8; (len as usize).min(16)];
                    proc::current().pt().copy_in(&mut b, val).ok_or(-EFAULT)?;
                    let u = s.borrow_mut().mc();
                    return crate::inet::setsockopt(&u, 1, opt as i32, &b);
                }
                proc::current().pt().copy_in(&mut b, val).ok_or(-EFAULT)?;
                crate::sockfilter::fetch(level, opt, &mut b, len as usize);
                let k = s.borrow().sk_kind();
                let r = sk_set(&mut s.borrow_mut().sk, k, opt as i32, &b);
                if let Some(r) = r {
                    r?;
                    s.borrow().sync_match();
                }
                return Ok(0);
            }
            // マルチキャストの組とエラーの行列の option (inet.rs の UDP と同じ。長さの決まりも)
            if holder_opt(raw6, level, opt) {
                let msf = opt == 41 || opt == 48;
                if msf && len > 131072 {
                    return Err(-ENOBUFS);
                }
                b.resize((len as usize).min(if msf { 131072 } else { 512 }), 0);
                if !b.is_empty() {
                    proc::current().pt().copy_in(&mut b, val).ok_or(-EFAULT)?;
                }
                let u = s.borrow_mut().mc();
                return crate::inet::setsockopt(&u, level as i32, opt as i32, &b);
            }
            // ICMP6_FILTER (raw の ICMPv6: 32 バイトより長ければ 32 まで)
            if (level, opt) == (58, 1) && s.borrow().proto == Proto::Raw6 {
                let mut v = [0u8; 32];
                let n = (len as usize).min(32);
                proc::current().pt().copy_in(&mut v[..n], val).ok_or(-EFAULT)?;
                let mut f = [0u32; 8];
                for (i, w) in f.iter_mut().enumerate() {
                    *w = u32::from_le_bytes(v[i * 4..i * 4 + 4].try_into().unwrap());
                }
                s.borrow_mut().filter6 = f;
                s.borrow().sync_match();
                return Ok(0);
            }
            // IPV6_UNICAST_HOPS と IPV6_MULTICAST_HOPS (raw の ICMPv6。-1 は既定)
            if (level, opt) == (41, 18) && raw6 {
                let mut v = [0u8; 4];
                let n = (len as usize).min(4);
                proc::current().pt().copy_in(&mut v[..n], val).ok_or(-EFAULT)?;
                s.borrow_mut().mc_hops = match i32::from_le_bytes(v) {
                    -1 => None,
                    v @ 0..=255 => Some(v as u8),
                    _ => return Err(crate::why::inval()),
                };
                return Ok(0);
            }
            if (level, opt) == (41, 16) && raw6 {
                let mut v = [0u8; 4];
                let n = (len as usize).min(4);
                proc::current().pt().copy_in(&mut v[..n], val).ok_or(-EFAULT)?;
                let v = i32::from_le_bytes(v);
                let hops = match v {
                    -1 => None,
                    0..=255 => Some(v as u8),
                    _ => return Err(crate::why::inval()),
                };
                s.borrow_mut().set_ttl(hops);
                return Ok(0);
            }
            // IPV6_MULTICAST_LOOP (raw の ICMPv6: int の 0 か 1)
            if (level, opt) == (41, 19) && raw6 {
                if len < 4 {
                    return Err(crate::why::inval());
                }
                let mut v = [0u8; 4];
                proc::current().pt().copy_in(&mut v, val).ok_or(-EFAULT)?;
                s.borrow_mut().mc_loop = match i32::from_le_bytes(v) {
                    0 => false,
                    1 => true,
                    _ => return Err(crate::why::inval()),
                };
                return Ok(0);
            }
            // IPV6_HOPOPTS (raw の ICMPv6: ipv6_set_opt_hdr。8 の倍数で、頭の長さとあうもの。0 なら外す)
            if (level, opt) == (41, 54) && s.borrow().proto == Proto::Raw6 {
                let n = len as usize;
                if n == 0 {
                    s.borrow_mut().hopopts.clear();
                    return Ok(0);
                }
                if n < 2 || n & 7 != 0 || n > 8 * 255 {
                    return Err(crate::why::inval());
                }
                let mut v = alloc::vec![0u8; n];
                proc::current().pt().copy_in(&mut v, val).ok_or(-EFAULT)?;
                if (v[1] as usize + 1) * 8 > n {
                    return Err(crate::why::inval());
                }
                v.truncate((v[1] as usize + 1) * 8);
                s.borrow_mut().hopopts = v;
                return Ok(0);
            }
            // IP_MULTICAST_TTL (-1 は 1) と IP_MULTICAST_LOOP (raw の IPv4: do_ip_setsockopt。int か 1 バイト)
            if level == IPPROTO_IP && (opt == 33 || opt == 34) && s.borrow().proto == Proto::Raw {
                if len < 1 {
                    return Err(crate::why::inval());
                }
                let mut v = [0u8; 4];
                let n = if len >= 4 { 4 } else { 1 };
                proc::current().pt().copy_in(&mut v[..n], val).ok_or(-EFAULT)?;
                let v = if n == 4 { i32::from_le_bytes(v) } else { v[0] as i32 };
                if opt == 34 {
                    s.borrow_mut().mc_loop = v != 0;
                } else {
                    s.borrow_mut().mc_hops = match v {
                        -1 => Some(1),
                        0..=255 => Some(v as u8),
                        _ => return Err(crate::why::inval()),
                    };
                }
                return Ok(0);
            }
            if (level, opt) == (IPPROTO_IP, IP_TTL) {
                let mut v = [0u8; 4];
                let n = (len as usize).min(4);
                proc::current().pt().copy_in(&mut v[..n], val).ok_or(-EFAULT)?;
                let v = i32::from_le_bytes(v);
                let ttl = match v {
                    -1 => None,
                    1..=255 => Some(v as u8),
                    _ => return Err(crate::why::inval()),
                };
                s.borrow_mut().set_ttl(ttl);
            }
            Ok(0)
        }
    }
}

/// いまの NET の生きているソケット (作った順)
fn live() -> Vec<SockRef> {
    let netns = crate::ns::net().unwrap_or(0);
    ALL.get().iter().filter_map(|w| w.upgrade()).filter(|s| s.try_borrow().is_ok_and(|s| s.netns == netns)).collect()
}

/// sockstat の RAW (raw_prot: IPv4 の raw) と sockstat6 の RAW6 (rawv6_prot) の inuse
pub fn raw_inuse(v6: bool) -> usize {
    live().iter().filter(|s| s.borrow().proto == if v6 { Proto::Raw6 } else { Proto::Raw }).count()
}

/// /proc/net/raw と raw6 (raw_seq_show と raw6_seq_show)。Linux はプロトコルを NET ごとのでたらめ (net_hash_mix) で
/// まぜたバケツの順なので、aios はプロトコルの順でバケツはプロトコルの番号。同じプロトコルは新しいものが先
/// (sk_add_node_rcu)。ポートはプロトコル、相手のポートは 0、st は connect したら 1 (ESTABLISHED) でなければ 7
/// (CLOSE)、rx_queue は受けて読んでいないバイト、ref は 2、番地 (%pK) は 0
pub fn proc_raw(v6: bool) -> Result<alloc::string::String, i64> {
    let mut out = alloc::string::String::from(if v6 {
        "  sl  local_address                         remote_address                        "
    } else {
        "  sl  local_address rem_address   "
    });
    out.push_str("st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n");
    let mut v: Vec<SockRef> = live().into_iter().filter(|s| s.borrow().proto == if v6 { Proto::Raw6 } else { Proto::Raw }).collect();
    v.reverse();
    v.sort_by_key(|s| s.borrow().ipproto);
    let hex4 = |a: Option<IpAddress>| match a {
        Some(IpAddress::Ipv4(a)) => alloc::format!("{:08X}", u32::from_le_bytes(a.octets())),
        _ => alloc::string::String::from("00000000"),
    };
    let hex6 = |a: Option<IpAddress>| match a {
        Some(IpAddress::Ipv6(a)) => a.octets().chunks(4).map(|c| alloc::format!("{:08X}", u32::from_le_bytes(c.try_into().unwrap()))).collect(),
        _ => "0".repeat(32),
    };
    for s in v {
        let s = s.borrow();
        let (local, peer) = (s.local.and_then(|l| l.addr), s.peer.map(|p| p.addr));
        let st = if s.peer.is_some() { 1 } else { 7 };
        let rx = s.handle.map_or(0, |h| raw_sock(h).recv_queue());
        let p = s.ipproto;
        let addrs = if v6 {
            alloc::format!("{:5}: {}:{:04X} {}:0000", p, hex6(local), p, hex6(peer))
        } else {
            alloc::format!("{:4}: {}:{:04X} {}:0000", p, hex4(local), p, hex4(peer))
        };
        crate::heap::line(&mut out, format_args!("{} {:02X} 00000000:{:08X} 00:00000000 00000000 {:5}        0 {} 2 0 0\n", addrs, st, rx, s.uid, s.ino))?;
    }
    Ok(out)
}

/// /proc/net/sockstat (ss -s が読む): 使っているソケットの数
pub fn proc_sockstat() -> alloc::string::String {
    let c = crate::inet::counts();
    let smol = live().len();
    let (frags, frag_mem) = crate::defrag::in_use(false);
    // sockets: used は Linux の sock_inuse_get: どの family のソケットも (AF_UNIX も。TIME_WAIT の tw はのぞく)
    alloc::format!(
        "sockets: used {}\nTCP: inuse {} orphan {} tw {} alloc {} mem {}\nUDP: inuse {} mem 0\nUDPLITE: inuse 0\nRAW: inuse {}\nFRAG: inuse {} memory {}\n",
        c.alloc + c.udp_all + smol + crate::unix::live(),
        c.inuse,
        c.orphan,
        c.tw,
        c.alloc,
        smoltcp::socket::tcp::aios_mem().div_ceil(crate::memlayout::PGSIZE),
        c.udp,
        raw_inuse(false),
        frags,
        frag_mem
    )
}

/// /proc/net/snmp (ss -s と netstat -s が読む): TCP のつながっている数と、断片の組みたて (defrag.rs) のほかは 0
pub fn proc_snmp() -> alloc::string::String {
    let estab = crate::inet::counts().estab;
    let [timeout, reqds, oks, fails] = crate::defrag::stats();
    alloc::format!(
        "Ip: Forwarding DefaultTTL InReceives InHdrErrors InAddrErrors ForwDatagrams InUnknownProtos InDiscards InDelivers OutRequests OutDiscards OutNoRoutes ReasmTimeout ReasmReqds ReasmOKs ReasmFails FragOKs FragFails FragCreates OutTransmits\n\
Ip: 2 64 0 0 0 0 0 0 0 0 0 0 {timeout} {reqds} {oks} {fails} 0 0 0 0\n\
Tcp: RtoAlgorithm RtoMin RtoMax MaxConn ActiveOpens PassiveOpens AttemptFails EstabResets CurrEstab InSegs OutSegs RetransSegs InErrs OutRsts InCsumErrors\n\
Tcp: 1 200 120000 -1 0 0 0 0 {estab} 0 0 0 0 0 0\n\
Udp: InDatagrams NoPorts InErrors OutDatagrams RcvbufErrors SndbufErrors InCsumErrors IgnoredMulti MemErrors\n\
Udp: 0 0 0 0 0 0 0 0 0\n"
    )
}

/// システムコール (main.rs が syscall::register で置く。Linux の net/socket.c)
pub const SYSCALLS: &[u64] = {
    use crate::syscall::nr::*;
    &[SOCKET, SOCKETPAIR, BIND, LISTEN, ACCEPT, ACCEPT4, CONNECT, GETSOCKNAME, GETPEERNAME, SENDTO, RECVFROM, SETSOCKOPT, GETSOCKOPT, SHUTDOWN, SENDMSG, RECVMSG, RECVMMSG, SENDMMSG]
};

/// getrusage の ru_msgsnd と ru_msgrcv (aios がえらんだちがい (getrusage-fields): BSD の sosend と soreceive と同じく、
/// ソケットで送ったメッセージと、1 バイト以上受けたメッセージを数える。sendmmsg と recvmmsg はその数。Linux はいつも 0)。
/// n は送り受けのシステムコールの番号 (read と write は RECVFROM と SENDTO として)
fn count_msgs(n: u64, r: R) -> R {
    use crate::syscall::nr::*;
    if let Ok(v) = r {
        let p = proc::current();
        match n {
            SENDTO | SENDMSG => p.msgsnd += 1,
            SENDMMSG => p.msgsnd += v as u64,
            RECVFROM | RECVMSG if v > 0 => p.msgrcv += 1,
            RECVMMSG => p.msgrcv += v as u64,
            _ => {}
        }
    }
    r
}

pub fn sys(n: u64, a: &[u64; 6]) -> Result<i64, i64> {
    count_msgs(n, sys_inner(n, a))
}

fn sys_inner(n: u64, a: &[u64; 6]) -> Result<i64, i64> {
    use crate::syscall::nr::*;
    match n {
        SOCKET => socket(a[0], a[1], a[2]),
        SOCKETPAIR => socketpair(a[0], a[1], a[2], a[3] as usize),
        BIND => bind(a[0], a[1] as usize, a[2] as usize),
        LISTEN => listen(a[0], a[1]),
        ACCEPT => accept(a[0], a[1] as usize, a[2] as usize, 0),
        ACCEPT4 => accept(a[0], a[1] as usize, a[2] as usize, a[3]),
        CONNECT => connect(a[0], a[1] as usize, a[2] as usize),
        GETSOCKNAME => getsockname(a[0], a[1] as usize, a[2] as usize),
        GETPEERNAME => getpeername(a[0], a[1] as usize, a[2] as usize),
        SENDTO => sendto(a[0], a[1] as usize, a[2] as usize, a[3], a[4] as usize, a[5] as usize),
        RECVFROM => recvfrom(a[0], a[1] as usize, a[2] as usize, a[3], a[4] as usize, a[5] as usize),
        SETSOCKOPT => setsockopt(a[0], a[1], a[2], a[3] as usize, a[4] as usize),
        GETSOCKOPT => getsockopt(a[0], a[1], a[2], a[3] as usize, a[4] as usize),
        SHUTDOWN => shutdown(a[0], a[1]),
        SENDMSG => sendmsg(a[0], a[1] as usize, a[2]),
        RECVMSG => recvmsg(a[0], a[1] as usize, a[2]),
        RECVMMSG => mmsg(a[0], a[1] as usize, a[2] as usize, a[3], false, a[4] as usize),
        SENDMMSG => mmsg(a[0], a[1] as usize, a[2] as usize, a[3], true, 0),
        _ => Err(-38),
    }
}

/// AF_INET の ICMP (ping) と raw のソケット (smoltcp) の fd の中身 (file::Kind::Ops)
pub struct SockFile(pub SockRef);

impl file::FileOps for SockFile {
    fn describe(&self) -> alloc::string::String {
        alloc::format!("socket:[{}]", self.0.borrow().ino)
    }
    /// O_ASYNC の表の鍵 (fasync.rs: ソケットの番地。Linux の sock_fasync)
    fn fasync_key(&self) -> Option<usize> {
        Some(Rc::as_ptr(&self.0) as *const u8 as usize)
    }
    fn class(&self) -> usize {
        4
    }
    fn read(&self, dst: &mut [u8], _nonblock: bool) -> Result<usize, i64> {
        smol_recv(&self.0, dst, false, false).map(|(n, ..)| n)
    }
    fn write(&self, src: &[u8], _nonblock: bool) -> Result<usize, i64> {
        smol_send(&self.0, src, None, 0)
    }
    fn stat(&self) -> file::Stat {
        let s = self.0.borrow();
        file::Stat { dev: crate::vfs::encode_dev(crate::vfs::SOCK_DEV), ino: s.ino, uid: s.uid, ..file::Stat::dev(0o140000 | 0o777, 0) }
    }
    fn mount(&self) -> (u64, bool) {
        (crate::vfs::SOCK_MNT, false)
    }
    /// エラーの行列に入れたときも進む (組を持つもの)
    fn event_gen(&self) -> u64 {
        let s = self.0.borrow();
        s.wake.count() + s.mc.as_ref().map_or(0, |u| crate::inet::holder_wake(u).0)
    }
    fn pending(&self) -> Option<u64> {
        Some(self.0.borrow().available() as u64)
    }
    fn mask_readiness(&self) -> bool {
        true
    }
    /// datagram_poll: 読めれば IN、sk_err かエラーの行列があれば ERR、いつも OUT
    fn poll_mask(&self) -> Option<u32> {
        let s = self.0.borrow();
        let mut m = file::POLLOUT | file::POLLWRNORM | crate::unix::POLLWRBAND;
        if s.readiness().0 {
            m |= file::POLLIN | file::POLLRDNORM;
        }
        if s.mc.as_ref().is_some_and(crate::inet::has_err) {
            m |= file::POLLERR;
        }
        Some(m)
    }
    fn fionread(&self) -> Option<Result<usize, i64>> {
        Some(Ok(self.0.borrow().available()))
    }
    fn readiness(&self) -> (bool, bool, bool) {
        self.0.borrow().readiness()
    }
    /// 届くと net::poll が知らせの口を、エラーの行列に入れると組を持つものの印を起こす
    fn poll_keys(&self) -> Option<Vec<usize>> {
        let s = self.0.borrow();
        let mut v = vec![s.wake.key()];
        v.extend(s.mc.as_ref().map(|u| crate::inet::holder_wake(u).1));
        Some(v)
    }
    fn lockable(&self) -> bool {
        true
    }
    /// sockfs の inode: 開いた人のもの
    fn owner(&self) -> Option<u32> {
        Some(crate::cred::current().fsuid)
    }
    fn set_nonblock(&self, on: bool) {
        self.0.borrow_mut().nonblock = on;
    }
    /// ネットワークのインターフェース (ip、networkd)
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        crate::netif::handles(req).then(|| crate::netif::ioctl(req, arg))
    }
}
