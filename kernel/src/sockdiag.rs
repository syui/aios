// NETLINK_SOCK_DIAG (Linux の net/core/sock_diag.c、net/ipv4/inet_diag.c、tcp_diag.c、udp_diag.c と同じ形と答え):
// ss (iproute2) がソケットの一覧を読む口。AF_INET と AF_INET6 の TCP と UDP (inet_diag)。手本の Linux の設定
// (test/linux.config の INET_DIAG、INET_TCP_DIAG、INET_UDP_DIAG) と同じものを持つ。
//
// - type: SOCK_DIAG_BY_FAMILY (20) と SOCK_DESTROY (21) は struct sock_diag_req の家族の口へ。AF_INET と AF_INET6
//   のほかの家族は ENOENT (AF_UNIX の unix_diag、netlink_diag、packet_diag はない: ss はだまって /proc/net/unix などを
//   読む)、AF_MAX より上は EINVAL。TCPDIAG_GETSOCK (18) は昔の struct inet_diag_req (TCP だけ)。ほかの type は EINVAL
// - NLM_F_DUMP なら一覧 (struct inet_diag_req_v2 の idiag_states、id の sport と dport、INET_DIAG_REQ_BYTECODE の
//   フィルター、INET_DIAG_REQ_PROTOCOL)。答えはみな 1 つのデータグラムに、NLMSG_DONE はその次に (netlink.rs の
//   dump と同じ)。TCP は listen しているもの、bind しただけのもの (TCPF_BOUND_INACTIVE をたのんだときだけ)、そのほか
//   (TIME_WAIT も) の順。道具 (protocol) がなければ dump は NLMSG_DONE の ENOENT
// - NLM_F_DUMP でなければ 1 つ (id の番地とポートと口、cookie: INET_DIAG_NOCOOKIE でなければ同じものだけ)
// - SOCK_DESTROY は EOPNOTSUPP (手本と同じく INET_DIAG_DESTROY を入れない: ss -K はだまってとばす)
// - 答えの属性: INET_DIAG_SHUTDOWN、たのめば TOS と TCLASS (と CLASS_ID: SO_PRIORITY)、AF_INET6 の listen と CLOSE は
//   SKV6ONLY、CAP_NET_ADMIN なら MARK、INET_DIAG_SOCKOPT、たのめば MEMINFO と SKMEMINFO (SO_MEMINFO と同じもの)。
//   TCP は、たのめば INET_DIAG_INFO (struct tcp_info: tcpinfo.rs、ss -i) と INET_DIAG_CONG (TCP_CONGESTION の名前)。
//   tw (TIME_WAIT と fd のない FIN_WAIT2) は MARK だけ
// - 知らせ (ss -E): ソケットが消えたら、SKNLGRP_INET_TCP_DESTROY、INET_UDP、INET6_TCP、INET6_UDP の組に入っている
//   ソケットに 1 つ (sock_diag_broadcast_destroy と inet_diag_handler_get_info: seq と pid は 0、inet_diag_msg の
//   状態と番地とポートと口と cookie と行列だけ、INET_DIAG_PROTOCOL、TCP は INET_DIAG_INFO)。消えるところは inet.rs の gone
use crate::inet::{self, Diag, InetRef};
use alloc::vec::Vec;

pub const NETLINK_SOCK_DIAG: u32 = 4;

const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const EOPNOTSUPP: i64 = 95;
const ESTALE: i64 = 116;

// nlmsghdr (netlink.h)
const NLMSG_HDRLEN: usize = 16;
const NLMSG_DONE: u16 = 3;
const NLMSG_MIN_TYPE: u16 = 16;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_MULTI: u16 = 0x2;
const NLM_F_ACK: u16 = 0x4;
const NLM_F_DUMP: u16 = 0x300;

// sock_diag.h と inet_diag.h
const TCPDIAG_GETSOCK: u16 = 18;
const SOCK_DIAG_BY_FAMILY: u16 = 20;
const SOCK_DESTROY: u16 = 21;
const AF_UNSPEC: u8 = 0;
const AF_INET: u8 = 2;
const AF_INET6: u8 = 10;
/// AF_MAX (7.4: AF_MCTP の次)
const AF_MAX: u8 = 46;
const IPPROTO_TCP: u32 = 6;
const IPPROTO_UDP: u32 = 17;
/// struct inet_diag_req_v2 と、昔の struct inet_diag_req の大きさ
const REQ_V2: usize = 56;
const REQ_V1: usize = 60;
const INET_DIAG_NOCOOKIE: u32 = !0;
const INET_DIAG_REQ_BYTECODE: u16 = 1;
const INET_DIAG_REQ_PROTOCOL: u16 = 3;
/// __INET_DIAG_REQ_MAX
const INET_DIAG_REQ_N: u16 = 4;
/// nla_type (NLA_F_NESTED と NLA_F_NET_BYTEORDER をのぞく)
const NLA_TYPE_MASK: u16 = 0x3fff;

// 答えの属性 (INET_DIAG_*)
const INET_DIAG_MEMINFO: u16 = 1;
const INET_DIAG_INFO: u16 = 2;
const INET_DIAG_CONG: u16 = 4;
const INET_DIAG_TOS: u16 = 5;
const INET_DIAG_TCLASS: u16 = 6;
const INET_DIAG_SKMEMINFO: u16 = 7;
const INET_DIAG_SHUTDOWN: u16 = 8;
const INET_DIAG_PROTOCOL: u16 = 10;
const INET_DIAG_SKV6ONLY: u16 = 11;
const INET_DIAG_MARK: u16 = 15;
const INET_DIAG_CLASS_ID: u16 = 17;
const INET_DIAG_SOCKOPT: u16 = 22;

// TCP の状態 (tcp_states.h)。BOUND_INACTIVE は idiag_states だけのもの
const TCP_CLOSE: u8 = 7;
const TCP_LISTEN: u8 = 10;
const TCP_BOUND_INACTIVE: u8 = 13;

// フィルターのバイトコード (inet_diag_bc_op の code)
const BC_NOP: u8 = 0;
const BC_JMP: u8 = 1;
const BC_S_GE: u8 = 2;
const BC_S_LE: u8 = 3;
const BC_D_GE: u8 = 4;
const BC_D_LE: u8 = 5;
const BC_AUTO: u8 = 6;
const BC_S_COND: u8 = 7;
const BC_D_COND: u8 = 8;
const BC_DEV_COND: u8 = 9;
const BC_MARK_COND: u8 = 10;
const BC_S_EQ: u8 = 11;
const BC_D_EQ: u8 = 12;

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn u16_le(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u32_be(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

/// たのみ (struct inet_diag_req_v2 か inet_diag_req を同じ形に: inet_diag_get_exact_compat と inet_diag_dump_compat)
#[derive(Clone, Copy)]
struct Req {
    family: u8,
    protocol: u32,
    ext: u8,
    states: u32,
    /// id (ポートはホストの順、番地は be32 の 4 つ)
    sport: u16,
    dport: u16,
    src: [u32; 4],
    dst: [u32; 4],
    dif: u32,
    cookie: [u32; 2],
}

impl Req {
    /// id (struct inet_diag_sockid: 48 バイト) が at から
    fn id(b: &[u8], at: usize, family: u8, protocol: u32, ext: u8, states: u32) -> Req {
        let words = |o: usize| [u32_be(b, o), u32_be(b, o + 4), u32_be(b, o + 8), u32_be(b, o + 12)];
        Req {
            family,
            protocol,
            ext,
            states,
            sport: u16::from_be_bytes([b[at], b[at + 1]]),
            dport: u16::from_be_bytes([b[at + 2], b[at + 3]]),
            src: words(at + 4),
            dst: words(at + 20),
            dif: u32_le(b, at + 36),
            cookie: [u32_le(b, at + 40), u32_le(b, at + 44)],
        }
    }

    fn v2(b: &[u8]) -> Req {
        Req::id(b, 8, b[0], b[1] as u32, b[2], u32_le(b, 4))
    }

    /// 昔のもの: protocol は TCPDIAG_GETSOCK の TCP
    fn v1(b: &[u8]) -> Req {
        Req::id(b, 4, b[0], IPPROTO_TCP, b[3], u32_le(b, 52))
    }
}

/// たのみの属性 (inet_diag_parse_attrs: 同じものはあとのもの。INET_DIAG_REQ_PROTOCOL は u32 でなければ EINVAL)
struct Attrs<'a> {
    bc: Option<&'a [u8]>,
    protocol: Option<u32>,
}

fn attrs(msg: &[u8], hdrlen: usize) -> Result<Attrs<'_>, i64> {
    let mut a = Attrs { bc: None, protocol: None };
    let mut rest = msg.get(NLMSG_HDRLEN + align4(hdrlen)..).unwrap_or(&[]);
    while rest.len() >= 4 {
        let len = u16_le(rest, 0) as usize;
        if len < 4 || len > rest.len() {
            break;
        }
        let typ = u16_le(rest, 2) & NLA_TYPE_MASK;
        let v = &rest[4..len];
        if typ == INET_DIAG_REQ_PROTOCOL && v.len() != 4 {
            return Err(crate::why::inval());
        }
        if typ < INET_DIAG_REQ_N {
            match typ {
                INET_DIAG_REQ_BYTECODE => a.bc = Some(v),
                INET_DIAG_REQ_PROTOCOL => a.protocol = Some(u32_le(v, 0)),
                _ => {}
            }
        }
        rest = &rest[align4(len).min(rest.len())..];
    }
    Ok(a)
}

// ---- 受け口 (sock_diag_rcv: netlink_rcv_skb と sock_diag_rcv_msg) ----

/// data のメッセージをみな受けて、答えのデータグラムを返す (netlink.rs の rcv と同じ ACK の決まり)。me は送った
/// ソケットのポート、net はその NET
pub fn rcv(data: &[u8], me: u32, net: u64, cap_ack: bool, ext_ack: bool) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = 0;
    while data.len() - at >= NLMSG_HDRLEN {
        let h = &data[at..];
        let len = u32_le(h, 0) as usize;
        if len < NLMSG_HDRLEN || h.len() < len {
            break;
        }
        let msg = &h[..len];
        let typ = u16_le(msg, 4);
        let flags = u16_le(msg, 6);
        let (mut err, mut dumped) = (0, false);
        if flags & NLM_F_REQUEST != 0 && typ >= NLMSG_MIN_TYPE {
            match cmd(msg, typ, flags, me, net, &mut out) {
                Ok(d) => dumped = d,
                Err(e) => err = e,
            }
        }
        // dump は NLMSG_DONE で終わるので ACK はない (netlink_dump_start の -EINTR)
        if !dumped && (flags & NLM_F_ACK != 0 || err != 0) {
            out.push(crate::netlink::ack(msg, err, cap_ack, ext_ack, None, None, me));
        }
        at += align4(len).min(data.len() - at);
    }
    out
}

/// sock_diag_rcv_msg と __sock_diag_cmd。Ok(true) は dump した
fn cmd(msg: &[u8], typ: u16, flags: u16, me: u32, net: u64, out: &mut Vec<Vec<u8>>) -> Result<bool, i64> {
    let body = &msg[NLMSG_HDRLEN..];
    match typ {
        TCPDIAG_GETSOCK => {
            // inet_diag_rcv_msg_compat
            if body.len() < REQ_V1 {
                return Err(crate::why::inval());
            }
            let req = Req::v1(body);
            if flags & NLM_F_DUMP != 0 {
                dump(msg, REQ_V1, Req { family: AF_UNSPEC, ..req }, me, net, out)?;
                return Ok(true);
            }
            exact(SOCK_DIAG_BY_FAMILY, msg, REQ_V1, req, me, net, out).map(|_| false)
        }
        SOCK_DIAG_BY_FAMILY | SOCK_DESTROY => {
            // struct sock_diag_req (家族と protocol の 2 バイト)
            if body.len() < 2 || body[0] >= AF_MAX {
                return Err(crate::why::inval());
            }
            if body[0] != AF_INET && body[0] != AF_INET6 {
                return Err(-ENOENT);
            }
            // inet_diag_handler_cmd
            if body.len() < REQ_V2 {
                return Err(crate::why::inval());
            }
            let req = Req::v2(body);
            if typ == SOCK_DIAG_BY_FAMILY && flags & NLM_F_DUMP != 0 {
                dump(msg, REQ_V2, req, me, net, out)?;
                return Ok(true);
            }
            exact(typ, msg, REQ_V2, req, me, net, out).map(|_| false)
        }
        _ => Err(crate::why::inval()),
    }
}

// ---- 一覧 (inet_diag_dump_start と tcp_diag_dump、udp_diag_dump) ----

/// dump: はじめに属性とフィルターをたしかめ (しくじりは ACK のエラー)、中身と NLMSG_DONE を out へ
fn dump(msg: &[u8], hdrlen: usize, req: Req, me: u32, net: u64, out: &mut Vec<Vec<u8>>) -> Result<(), i64> {
    let a = attrs(msg, hdrlen)?;
    let admin = crate::ns::net_admin();
    let bc = audit(a.bc, admin)?;
    let protocol = a.protocol.unwrap_or(req.protocol);
    let hd = Hd { typ: u16_le(msg, 4), seq: u32_le(msg, 8), me, flags: NLM_F_MULTI };
    let mut d = Vec::new();
    let err = match protocol {
        IPPROTO_TCP => {
            tcp_dump(&req, bc, admin, net, hd, &mut d);
            0
        }
        IPPROTO_UDP => {
            udp_dump(&req, bc, admin, net, hd, &mut d);
            0
        }
        _ => -ENOENT,
    };
    if !d.is_empty() {
        out.push(d);
    }
    let mut e = Vec::new();
    put_msg(&mut e, NLMSG_DONE, NLM_F_MULTI, hd.seq, me, &(err as i32).to_le_bytes());
    out.push(e);
    Ok(())
}

/// 答えの nlmsghdr (type はたのみと同じもの)
#[derive(Clone, Copy)]
struct Hd {
    typ: u16,
    seq: u32,
    me: u32,
    flags: u16,
}

fn family_ok(req: &Req, x: &Diag) -> bool {
    req.family == AF_UNSPEC || x.family == req.family
}

/// tcp_diag_dump: listen しているもの (TCPF_LISTEN をたのみ、dport がなければ)、bind しただけのもの
/// (TCPF_BOUND_INACTIVE をたのめば)、つながりの表のもの (ほかの状態をたのめば。tw は tw_substate で見る)
fn tcp_dump(req: &Req, bc: Option<&[u8]>, admin: bool, net: u64, hd: Hd, d: &mut Vec<u8>) {
    let socks: Vec<(InetRef, Diag)> = inet::diag_socks(net, true).into_iter().map(|u| {
        let x = inet::diag(&u);
        (u, x)
    }).collect();
    let states = req.states;
    if states & (1 << TCP_LISTEN) != 0 && req.dport == 0 {
        for (u, x) in socks.iter().filter(|(_, x)| x.state == TCP_LISTEN && !x.tw) {
            if family_ok(req, x) && (req.sport == 0 || x.sport == req.sport) && bc_ok(bc, x) {
                fill(d, u, x, req.ext, admin, hd);
            }
        }
    }
    if states & (1 << TCP_BOUND_INACTIVE) != 0 {
        for (u, x) in socks.iter().filter(|(_, x)| x.state == TCP_CLOSE && !x.tw && x.sport != 0) {
            if family_ok(req, x) && bc_ok(bc, x) {
                fill(d, u, x, req.ext, admin, hd);
            }
        }
    }
    if states & !(1 << TCP_LISTEN) == 0 {
        return;
    }
    for (u, x) in socks.iter().filter(|(_, x)| x.state != TCP_LISTEN && x.state != TCP_CLOSE) {
        if states & (1 << x.state) != 0
            && family_ok(req, x)
            && (req.sport == 0 || x.sport == req.sport)
            && (req.dport == 0 || x.dport == req.dport)
            && bc_ok(bc, x)
        {
            fill(d, u, x, req.ext, admin, hd);
        }
    }
}

/// udp_diag_dump: 表にいるもの (bind したもの) を、状態 (CLOSE か ESTABLISHED)、家族、ポートで
fn udp_dump(req: &Req, bc: Option<&[u8]>, admin: bool, net: u64, hd: Hd, d: &mut Vec<u8>) {
    for u in inet::diag_socks(net, false) {
        let x = inet::diag(&u);
        if req.states & (1 << x.state) != 0
            && family_ok(req, &x)
            && (req.sport == 0 || x.sport == req.sport)
            && (req.dport == 0 || x.dport == req.dport)
            && bc_ok(bc, &x)
        {
            fill(d, &u, &x, req.ext, admin, hd);
        }
    }
}

// ---- 1 つ (inet_diag_cmd_exact と tcp_diag_dump_one、udp_diag_dump_one) ----

fn exact(cmd: u16, msg: &[u8], hdrlen: usize, req: Req, me: u32, net: u64, out: &mut Vec<Vec<u8>>) -> Result<(), i64> {
    let a = attrs(msg, hdrlen)?;
    let tcp = match a.protocol.unwrap_or(req.protocol) {
        IPPROTO_TCP => true,
        IPPROTO_UDP => false,
        _ => return Err(-ENOENT),
    };
    if cmd == SOCK_DESTROY {
        return Err(-EOPNOTSUPP);
    }
    let v6 = match req.family {
        AF_INET => false,
        AF_INET6 => true,
        // tcp_diag_find_one_icsk は EINVAL、udp は見つからない
        _ if tcp => return Err(crate::why::inval()),
        _ => return Err(-ENOENT),
    };
    let addr = |w: [u32; 4]| if v6 { w.iter().fold(0u128, |a, &x| a << 32 | x as u128) } else { w[0] as u128 };
    let (src, dst, dif) = (addr(req.src), addr(req.dst), req.dif as i32);
    let found = if tcp {
        inet::diag_find_tcp(net, v6, src, req.sport, dst, req.dport, dif)
    } else {
        inet::diag_find_udp(net, v6, src, req.sport, dst, req.dport, dif)
    };
    let Some(u) = found else { return Err(-ENOENT) };
    // sock_diag_check_cookie (TCP は見つからないことに、UDP は ESTALE のまま)
    if req.cookie != [INET_DIAG_NOCOOKIE; 2] {
        let c = inet::diag_cookie(&u);
        if c as u32 != req.cookie[0] || (c >> 32) as u32 != req.cookie[1] {
            return Err(if tcp { -ENOENT } else { -ESTALE });
        }
    }
    let x = inet::diag(&u);
    let mut d = Vec::new();
    fill(&mut d, &u, &x, req.ext, crate::ns::net_admin(), Hd { typ: u16_le(msg, 4), seq: u32_le(msg, 8), me, flags: 0 });
    out.push(d);
    Ok(())
}

// ---- 答え (inet_sk_diag_fill と tcp_twsk_diag_fill) ----

fn put_msg(out: &mut Vec<u8>, typ: u16, flags: u16, seq: u32, pid: u32, payload: &[u8]) {
    let len = NLMSG_HDRLEN + payload.len();
    out.extend_from_slice(&(len as u32).to_le_bytes());
    out.extend_from_slice(&typ.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&pid.to_le_bytes());
    out.extend_from_slice(payload);
    out.resize(out.len() + align4(len) - len, 0);
}

fn attr(out: &mut Vec<u8>, typ: u16, data: &[u8]) {
    let len = 4 + data.len();
    out.extend_from_slice(&(len as u16).to_le_bytes());
    out.extend_from_slice(&typ.to_le_bytes());
    out.extend_from_slice(data);
    out.resize(out.len() + align4(len) - len, 0);
}

/// struct inet_diag_msg (72 バイト) と属性を 1 つのメッセージに
fn fill(d: &mut Vec<u8>, u: &InetRef, x: &Diag, ext: u8, admin: bool, hd: Hd) {
    let want = |a: u16| ext as u32 & 1 << (a - 1) != 0;
    let cookie = inet::diag_cookie(u);
    let mut p = Vec::with_capacity(160);
    p.extend_from_slice(&[x.family, x.state, x.timer, x.retrans]);
    p.extend_from_slice(&x.sport.to_be_bytes());
    p.extend_from_slice(&x.dport.to_be_bytes());
    for w in x.src.iter().chain(x.dst.iter()) {
        p.extend_from_slice(&w.to_be_bytes());
    }
    for v in [x.dev_if, cookie as u32, (cookie >> 32) as u32, x.expires, x.rqueue, x.wqueue, x.uid, x.inode] {
        p.extend_from_slice(&v.to_le_bytes());
    }
    if x.tw {
        if admin {
            attr(&mut p, INET_DIAG_MARK, &x.mark.to_le_bytes());
        }
        put_msg(d, hd.typ, hd.flags, hd.seq, hd.me, &p);
        return;
    }
    // inet_diag_msg_attrs_fill
    attr(&mut p, INET_DIAG_SHUTDOWN, &[x.shutdown]);
    if want(INET_DIAG_TOS) {
        attr(&mut p, INET_DIAG_TOS, &[x.tos]);
    }
    if x.family == AF_INET6 {
        if want(INET_DIAG_TCLASS) {
            attr(&mut p, INET_DIAG_TCLASS, &[x.tclass]);
        }
        if x.state == TCP_LISTEN || x.state == TCP_CLOSE {
            attr(&mut p, INET_DIAG_SKV6ONLY, &[x.v6only as u8]);
        }
    }
    if admin {
        attr(&mut p, INET_DIAG_MARK, &x.mark.to_le_bytes());
    }
    // INET_DIAG_CLASS_ID (たのむビットは 8 ビットの idiag_ext に入らないので TCLASS で。cgroup の classid は 0 なので
    // SO_PRIORITY)
    if want(INET_DIAG_TCLASS) {
        attr(&mut p, INET_DIAG_CLASS_ID, &x.priority.to_le_bytes());
    }
    attr(&mut p, INET_DIAG_SOCKOPT, &x.sockopt);
    // inet_sk_diag_fill: struct inet_diag_meminfo (rmem_alloc、wmem_queued、forward_alloc、wmem_alloc) と
    // sk_get_meminfo の 9 つ
    if want(INET_DIAG_MEMINFO) {
        let m = |i: usize| u32_le(&x.skmem, i * 4);
        let mut b = Vec::new();
        for v in [m(0), m(5), m(4), m(2)] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        attr(&mut p, INET_DIAG_MEMINFO, &b);
    }
    if want(INET_DIAG_SKMEMINFO) {
        attr(&mut p, INET_DIAG_SKMEMINFO, &x.skmem);
    }
    // TCP (inet_connection_sock のあるもの: SOCKOPT の is_icsk) だけ: struct tcp_info (tcp_diag_get_info) と
    // TCP_CONGESTION の名前 (NUL まで)。UDP は道具に info の大きさがなく、どちらもない
    if x.sockopt[0] & 2 != 0 {
        if want(INET_DIAG_INFO) {
            attr(&mut p, INET_DIAG_INFO, &inet::tcp_info(u));
        }
        if want(INET_DIAG_CONG) {
            let mut name = inet::tcp_cong(u).as_bytes().to_vec();
            name.push(0);
            attr(&mut p, INET_DIAG_CONG, &name);
        }
    }
    put_msg(d, hd.typ, hd.flags, hd.seq, hd.me, &p);
}

/// ソケットが消えた (Linux の sock_diag_broadcast_destroy: 組に入っているソケットがあるときだけ。答えは
/// inet_diag_handler_get_info の形: nlmsghdr の flags、seq、pid は 0、inet_diag_msg のタイマー、uid、inode は 0)
pub fn destroyed(u: &InetRef) {
    let (group, net) = inet::diag_group(u);
    if !crate::netlink::has_listeners_in(NETLINK_SOCK_DIAG, group, net) {
        return;
    }
    let x = inet::diag_gone(u);
    let cookie = inet::diag_cookie(u);
    let mut p = Vec::with_capacity(368);
    p.extend_from_slice(&[x.family, x.state, 0, 0]);
    p.extend_from_slice(&x.sport.to_be_bytes());
    p.extend_from_slice(&x.dport.to_be_bytes());
    for w in x.src.iter().chain(x.dst.iter()) {
        p.extend_from_slice(&w.to_be_bytes());
    }
    for v in [x.dev_if, cookie as u32, (cookie >> 32) as u32, 0, x.rqueue, x.wqueue, 0, 0] {
        p.extend_from_slice(&v.to_le_bytes());
    }
    attr(&mut p, INET_DIAG_PROTOCOL, &[(if x.tcp { IPPROTO_TCP } else { IPPROTO_UDP }) as u8]);
    if let Some(info) = x.info {
        attr(&mut p, INET_DIAG_INFO, &info);
    }
    let mut d = Vec::with_capacity(NLMSG_HDRLEN + p.len());
    put_msg(&mut d, SOCK_DIAG_BY_FAMILY, 0, 0, 0, &p);
    crate::netlink::notify_in(NETLINK_SOCK_DIAG, group, net, d);
}

// ---- フィルター (inet_diag_bc_audit と inet_diag_bc_run) ----

/// バイトコードの pos の op (code、yes、no)。終わりをこえたところは 0
fn op_at(bc: &[u8], pos: usize) -> (u8, i64, i64) {
    let b = |i: usize| bc.get(pos + i).copied().unwrap_or(0);
    (b(0), b(1) as i64, u16::from_le_bytes([b(2), b(3)]) as i64)
}

fn byte_at(bc: &[u8], pos: usize) -> u8 {
    bc.get(pos).copied().unwrap_or(0)
}

fn word_le(bc: &[u8], pos: usize) -> u32 {
    u32::from_le_bytes(core::array::from_fn(|i| byte_at(bc, pos + i)))
}

fn word_be(bc: &[u8], pos: usize) -> u32 {
    u32::from_be_bytes(core::array::from_fn(|i| byte_at(bc, pos + i)))
}

/// valid_cc: のこりが cc のところが op の頭か (yes でたどれるか)
fn valid_cc(bc: &[u8], mut len: i64, cc: i64) -> bool {
    let mut pos = 0usize;
    while len >= 0 {
        if cc > len {
            return false;
        }
        if cc == len {
            return true;
        }
        let (_, yes, _) = op_at(bc, pos);
        if yes < 4 || yes & 3 != 0 {
            return false;
        }
        len -= yes;
        pos += yes as usize;
    }
    false
}

/// inet_diag_bc_audit: 知らない op、短いもの、行き先が op の頭でないものは EINVAL。MARK_COND は CAP_NET_ADMIN
/// (EPERM)。CGROUP_COND は手本と同じく持たない (SOCK_CGROUP_DATA がない: EINVAL)
fn audit(bc: Option<&[u8]>, admin: bool) -> Result<Option<&[u8]>, i64> {
    let Some(code) = bc else { return Ok(None) };
    if code.len() < 4 {
        return Err(crate::why::inval());
    }
    let total = code.len() as i64;
    let (mut pos, mut len) = (0usize, total);
    while len > 0 {
        let (op, yes, no) = op_at(code, pos);
        let mut min = 4i64;
        match op {
            BC_S_COND | BC_D_COND => {
                // struct inet_diag_hostcond (8 バイト) と番地
                min += 8;
                if len < min {
                    return Err(crate::why::inval());
                }
                let alen = match byte_at(code, pos + 4) {
                    AF_UNSPEC => 0,
                    AF_INET => 4,
                    AF_INET6 => 16,
                    _ => return Err(crate::why::inval()),
                };
                min += alen;
                if len < min || byte_at(code, pos + 5) as i64 > 8 * alen {
                    return Err(crate::why::inval());
                }
            }
            BC_DEV_COND | BC_S_EQ | BC_S_GE | BC_S_LE | BC_D_EQ | BC_D_GE | BC_D_LE => {
                min += 4;
                if len < min {
                    return Err(crate::why::inval());
                }
            }
            BC_MARK_COND => {
                if !admin {
                    return Err(-EPERM);
                }
                min += 8;
                if len < min {
                    return Err(crate::why::inval());
                }
            }
            BC_AUTO | BC_JMP | BC_NOP => {}
            _ => return Err(crate::why::inval()),
        }
        if op != BC_NOP {
            if no < min || no > len + 4 || no & 3 != 0 {
                return Err(crate::why::inval());
            }
            if no < len && !valid_cc(code, total, len - no) {
                return Err(crate::why::inval());
            }
        }
        if yes < min || yes > len + 4 || yes & 3 != 0 {
            return Err(crate::why::inval());
        }
        pos += yes as usize;
        len -= yes;
    }
    if len == 0 { Ok(Some(code)) } else { Err(crate::why::inval()) }
}

/// bitstring_match: 頭から bits ビットが同じか (be32 の並び)
fn bits_match(a: &[u32], b: &[u32], bits: u32) -> bool {
    let words = (bits >> 5) as usize;
    let bits = bits & 31;
    if a[..words] != b[..words] {
        return false;
    }
    bits == 0 || (a[words] ^ b[words]) & (u32::MAX << (32 - bits)) == 0
}

/// inet_diag_bc_sk と inet_diag_bc_run: フィルターがなければ通す。entry は sk_num、相手のポート、番地 (IPv4 は 1 つ)、
/// むすんだ口、SOCK_BINDPORT_LOCK、SO_MARK (tw も同じソケットのもの)
fn bc_ok(bc: Option<&[u8]>, x: &Diag) -> bool {
    let Some(code) = bc else { return true };
    let (mut pos, mut len) = (0usize, code.len() as i64);
    while len > 0 {
        let (op, yes, no) = op_at(code, pos);
        let port = || u16::from_le_bytes([byte_at(code, pos + 6), byte_at(code, pos + 7)]);
        let ok = match op {
            BC_JMP => false,
            BC_S_EQ => x.sport == port(),
            BC_S_GE => x.sport >= port(),
            BC_S_LE => x.sport <= port(),
            BC_D_EQ => x.dport == port(),
            BC_D_GE => x.dport >= port(),
            BC_D_LE => x.dport <= port(),
            BC_AUTO => x.tw || !x.lock_port,
            BC_S_COND | BC_D_COND => {
                let fam = byte_at(code, pos + 4);
                let plen = byte_at(code, pos + 5) as u32;
                let want = word_le(code, pos + 8) as i32;
                let (p, a) = if op == BC_S_COND { (x.sport, &x.src) } else { (x.dport, &x.dst) };
                let c: [u32; 4] = core::array::from_fn(|i| word_be(code, pos + 12 + 4 * i));
                if want != -1 && want != p as i32 {
                    false
                } else if fam != AF_UNSPEC && fam != x.family {
                    // AF_INET6 のソケットの写した番地は IPv4 の条件にも
                    x.family == AF_INET6 && fam == AF_INET && a[0] == 0 && a[1] == 0 && a[2] == 0xffff && bits_match(&a[3..], &c, plen)
                } else {
                    plen == 0 || bits_match(a, &c, plen)
                }
            }
            BC_DEV_COND => word_le(code, pos + 4) == x.dev_if,
            BC_MARK_COND => x.mark & word_le(code, pos + 8) == word_le(code, pos + 4),
            _ => true,
        };
        let step = if ok { yes } else { no };
        // audit がたしかめたので行き先はいつも前 (ここに来ることはない)
        if step <= 0 {
            return false;
        }
        len -= step;
        pos += step as usize;
    }
    len == 0
}
