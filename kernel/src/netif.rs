// ネットワークのインターフェースの ioctl (Linux と同じ番号と形。ソケットの fd に)
//   見る:   SIOCGIFCONF (一覧) SIOCGIFFLAGS SIOCGIFADDR SIOCGIFNETMASK SIOCGIFBRDADDR
//           SIOCGIFHWADDR (MAC) SIOCGIFMTU SIOCGIFINDEX SIOCGIFNAME (番号から名前: if_indextoname)
//           SIOCGIFTXQLEN (どちらも 1000)
//   変える: SIOCSIFADDR (0.0.0.0 なら DHCP にもどす) SIOCSIFNETMASK
//           SIOCADDRT SIOCDELRT (デフォルトのゲートウェイだけ)  ← root だけ
//           SIOCSIFFLAGS (分けた NET の lo の UP / DOWN だけ。はじめの NET の口は、いまと同じでなければ EOPNOTSUPP)
// 分けた NET の中 (ns.rs) は lo だけ: はじめ DOWN で番地なし、UP にすると 127.0.0.1/8 (netns)
// struct ifreq は 名前 16 バイト + 中身 (sockaddr など) 24 バイト。インターフェースは lo (番号 1) と eth0 (2: netlink と
// /sys/class/net と同じ。Linux と同じ番号)。SIOCGIFCONF は eth0 だけ (aios の ip と networkd は、はじめのものを eth0 と
// みなす。lo は名前で聞ける)
use crate::net;
use crate::proc;
use smoltcp::wire::Ipv4Address;

const SIOCADDRT: u64 = 0x890b;
const SIOCGIFNAME: u64 = 0x8910;
const SIOCDELRT: u64 = 0x890c;
const SIOCGIFCONF: u64 = 0x8912;
const SIOCGIFFLAGS: u64 = 0x8913;
const SIOCSIFFLAGS: u64 = 0x8914;
const SIOCGIFTXQLEN: u64 = 0x8942;
const SIOCGIFADDR: u64 = 0x8915;
const SIOCSIFADDR: u64 = 0x8916;
const SIOCGIFBRDADDR: u64 = 0x8919;
const SIOCGIFNETMASK: u64 = 0x891b;
const SIOCSIFNETMASK: u64 = 0x891c;
const SIOCGIFMTU: u64 = 0x8921;
const SIOCGIFHWADDR: u64 = 0x8927;
const SIOCGIFINDEX: u64 = 0x8933;

const EPERM: i64 = 1;
const EFAULT: i64 = 14;
const ENODEV: i64 = 19;
const ENOTTY: i64 = 25;
const ENETUNREACH: i64 = 101;
const EADDRNOTAVAIL: i64 = 99;
const EOPNOTSUPP: i64 = 95;

const AF_INET: u16 = 2;
const ARPHRD_ETHER: u16 = 1;
const ARPHRD_LOOPBACK: u16 = 772;
const IFF_UP: u16 = 0x1;
const IFF_BROADCAST: u16 = 0x2;
const IFF_RUNNING: u16 = 0x40;
const IFF_MULTICAST: u16 = 0x1000;
const RTF_GATEWAY: u16 = 0x2;
const IFREQ: usize = 40;

type R = Result<i64, i64>;

/// このリクエストを扱うか
pub fn handles(req: u64) -> bool {
    matches!(
        req,
        SIOCADDRT
            | SIOCDELRT
            | SIOCGIFNAME
            | SIOCGIFCONF
            | SIOCGIFFLAGS
            | SIOCSIFFLAGS
            | SIOCGIFADDR
            | SIOCSIFADDR
            | SIOCGIFBRDADDR
            | SIOCGIFNETMASK
            | SIOCSIFNETMASK
            | SIOCGIFMTU
            | SIOCGIFHWADDR
            | SIOCGIFINDEX
            | SIOCGIFTXQLEN
    )
}

fn copy_in(buf: &mut [u8], va: usize) -> Result<(), i64> {
    proc::current().pt().copy_in(buf, va).ok_or(-EFAULT)
}

fn copy_out(va: usize, buf: &[u8]) -> Result<(), i64> {
    proc::current().pt().copy_out(va, buf).ok_or(-EFAULT)
}

fn root() -> Result<(), i64> {
    if !proc::current().cred.capable(crate::cred::CAP_NET_ADMIN) {
        return Err(-EPERM);
    }
    Ok(())
}

/// sockaddr_in (AF_INET, ポート 0, アドレス)
fn sockaddr(a: Ipv4Address) -> [u8; 16] {
    let mut s = [0u8; 16];
    s[0..2].copy_from_slice(&AF_INET.to_le_bytes());
    s[4..8].copy_from_slice(&a.octets());
    s
}

fn addr_of(s: &[u8]) -> Ipv4Address {
    Ipv4Address::new(s[4], s[5], s[6], s[7])
}

fn mask_of(prefix: u8) -> Ipv4Address {
    let m = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix as u32) };
    Ipv4Address::from_bits(m)
}

/// ネットマスクの長さ (つながった 1 でなければ None)
fn prefix_of(m: Ipv4Address) -> Option<u8> {
    let b = m.to_bits();
    let n = b.leading_ones();
    (b.checked_shl(n).unwrap_or(0) == 0).then_some(n as u8)
}

pub fn ioctl(req: u64, arg: usize) -> R {
    if req == SIOCGIFNAME {
        // dev_ifname: ifr_ifindex (中身の頭の int) の口の名前を ifr_name に。なければ ENODEV (lo はいつもある)
        let mut r = [0u8; IFREQ];
        copy_in(&mut r, arg)?;
        let index = i32::from_le_bytes(r[16..20].try_into().unwrap());
        let Some(l) = crate::netlink::view_links().into_iter().find(|l| l.index == index) else { return Err(-ENODEV) };
        r[..16].fill(0);
        r[..l.name.len()].copy_from_slice(l.name.as_bytes());
        copy_out(arg, &r)?;
        return Ok(0);
    }
    // 分けた NET の中: 口は lo だけ
    if let Some(st) = crate::ns::net_lo() {
        return netns(req, arg, st);
    }
    if req == SIOCGIFCONF {
        // struct ifconf { int ifc_len; char *ifc_buf; }
        let mut c = [0u8; 16];
        copy_in(&mut c, arg)?;
        let len = i32::from_le_bytes(c[0..4].try_into().unwrap()) as usize;
        let buf = u64::from_le_bytes(c[8..16].try_into().unwrap()) as usize;
        let mut n = 0;
        if !net::present() {
            // eth0 がない
        } else if buf != 0 && len >= IFREQ {
            let mut r = [0u8; IFREQ];
            r[..net::IFNAME.len()].copy_from_slice(net::IFNAME.as_bytes());
            r[16..32].copy_from_slice(&sockaddr(net::addr()));
            copy_out(buf, &r)?;
            n = IFREQ;
        } else if buf == 0 {
            n = IFREQ;
        }
        copy_out(arg, &(n as i32).to_le_bytes())?;
        return Ok(0);
    }
    if req == SIOCADDRT || req == SIOCDELRT {
        root()?;
        if !net::present() {
            return Err(-ENETUNREACH);
        }
        // struct rtentry: rt_pad1 (8), rt_dst (16), rt_gateway (16), rt_genmask (16), rt_flags (2)
        let mut rt = [0u8; 58];
        copy_in(&mut rt, arg)?;
        let (dst, gw, mask) = (addr_of(&rt[8..24]), addr_of(&rt[24..40]), addr_of(&rt[40..56]));
        let flags = u16::from_le_bytes([rt[56], rt[57]]);
        // デフォルトの経路 (0.0.0.0/0) だけ
        if dst != Ipv4Address::UNSPECIFIED || mask != Ipv4Address::UNSPECIFIED {
            return Err(crate::why::inval());
        }
        if req == SIOCDELRT {
            net::set_gateway(None);
        } else {
            if flags & RTF_GATEWAY == 0 || gw == Ipv4Address::UNSPECIFIED {
                return Err(crate::why::inval());
            }
            net::set_gateway(Some(gw));
        }
        // netlink の組 (RTMGRP_IPV4_ROUTE) に知らせる
        crate::netlink::changed();
        return Ok(0);
    }
    if !handles(req) {
        return Err(-ENOTTY);
    }
    let mut r = [0u8; IFREQ];
    copy_in(&mut r, arg)?;
    let name_len = r[..16].iter().position(|&b| b == 0).unwrap_or(16);
    if &r[..name_len] == b"lo" {
        return lo(req, arg, r);
    }
    if &r[..name_len] != net::IFNAME.as_bytes() || !net::present() {
        return Err(-ENODEV);
    }
    let cidr = net::cidr();
    match req {
        SIOCGIFFLAGS => {
            let f = IFF_UP | IFF_BROADCAST | IFF_RUNNING | IFF_MULTICAST;
            debug_assert_eq!(f, crate::netlink::ETH_FLAGS);
            // リンクが下がっていれば IFF_RUNNING はない (dev_get_flags の netif_oper_up)
            let f = if net::carrier().is_some_and(|c| c.0) { f } else { f & !IFF_RUNNING };
            r[16..18].copy_from_slice(&f.to_le_bytes());
        }
        SIOCGIFADDR => {
            let c = cidr.ok_or(-EADDRNOTAVAIL)?;
            r[16..32].copy_from_slice(&sockaddr(c.address()));
        }
        SIOCGIFNETMASK => {
            let c = cidr.ok_or(-EADDRNOTAVAIL)?;
            r[16..32].copy_from_slice(&sockaddr(mask_of(c.prefix_len())));
        }
        SIOCGIFBRDADDR => {
            let c = cidr.ok_or(-EADDRNOTAVAIL)?;
            let b = c.address().to_bits() | !mask_of(c.prefix_len()).to_bits();
            r[16..32].copy_from_slice(&sockaddr(Ipv4Address::from_bits(b)));
        }
        SIOCGIFHWADDR => {
            r[16..18].copy_from_slice(&ARPHRD_ETHER.to_le_bytes());
            r[18..24].copy_from_slice(&net::mac().unwrap_or_default());
        }
        SIOCGIFMTU => r[16..20].copy_from_slice(&1500i32.to_le_bytes()),
        SIOCGIFINDEX => r[16..20].copy_from_slice(&crate::netlink::ETH_INDEX.to_le_bytes()),
        SIOCGIFTXQLEN => r[16..20].copy_from_slice(&1000i32.to_le_bytes()),
        SIOCSIFFLAGS => {
            root()?;
            return same_flags(&r);
        }
        SIOCSIFADDR => {
            root()?;
            let a = addr_of(&r[16..32]);
            // inet_abc_len: 組と 255.255.255.255 は番地にならない
            if a.is_multicast() || a.is_broadcast() {
                return Err(crate::why::inval());
            }
            net::set_addr(a, None);
            crate::netlink::changed();
            return Ok(0);
        }
        SIOCSIFNETMASK => {
            root()?;
            let p = prefix_of(addr_of(&r[16..32])).ok_or_else(|| crate::why::inval())?;
            let c = cidr.ok_or(-EADDRNOTAVAIL)?;
            net::set_addr(c.address(), Some(p));
            crate::netlink::changed();
            return Ok(0);
        }
        _ => return Err(-ENOTTY),
    }
    copy_out(arg, &r)?;
    Ok(0)
}

/// lo への ioctl: 見るものは Linux の lo と同じ (127.0.0.1/8、ブロードキャストなし、MTU 65536)。変えるのはできない
fn lo(req: u64, arg: usize, mut r: [u8; IFREQ]) -> R {
    match req {
        SIOCGIFFLAGS => r[16..18].copy_from_slice(&crate::netlink::LO_FLAGS.to_le_bytes()),
        SIOCGIFADDR => r[16..32].copy_from_slice(&sockaddr(Ipv4Address::new(127, 0, 0, 1))),
        SIOCGIFNETMASK => r[16..32].copy_from_slice(&sockaddr(mask_of(8))),
        SIOCGIFBRDADDR => r[16..32].copy_from_slice(&sockaddr(Ipv4Address::UNSPECIFIED)),
        SIOCGIFHWADDR => {
            r[16..18].copy_from_slice(&ARPHRD_LOOPBACK.to_le_bytes());
            r[18..24].fill(0);
        }
        SIOCGIFMTU => r[16..20].copy_from_slice(&65536i32.to_le_bytes()),
        SIOCGIFINDEX => r[16..20].copy_from_slice(&crate::netlink::LO_INDEX.to_le_bytes()),
        SIOCGIFTXQLEN => r[16..20].copy_from_slice(&1000i32.to_le_bytes()),
        SIOCSIFADDR | SIOCSIFNETMASK => {
            root()?;
            return Err(crate::why::inval());
        }
        SIOCSIFFLAGS => {
            root()?;
            return same_flags(&r);
        }
        _ => return Err(-ENOTTY),
    }
    copy_out(arg, &r)?;
    Ok(0)
}

/// はじめの NET の口の SIOCSIFFLAGS: UP のままならよい、DOWN にはできない (aios の口はいつも UP)
fn same_flags(r: &[u8; IFREQ]) -> R {
    let f = u16::from_le_bytes([r[16], r[17]]);
    if f & IFF_UP != 0 { Ok(0) } else { Err(-EOPNOTSUPP) }
}

/// 分けた NET の中の ioctl: 口は lo だけ (ほかは ENODEV)。番地 (127.0.0.1/8) は一度 UP にしてから、SIOCSIFFLAGS で
/// UP / DOWN、SIOCGIFCONF は番地のある口 (lo)、道は変えられない
fn netns(req: u64, arg: usize, st: crate::ns::Lo) -> R {
    if req == SIOCGIFCONF {
        let mut c = [0u8; 16];
        copy_in(&mut c, arg)?;
        let len = i32::from_le_bytes(c[0..4].try_into().unwrap()) as usize;
        let buf = u64::from_le_bytes(c[8..16].try_into().unwrap()) as usize;
        let mut n = 0;
        if st.has_v4() {
            if buf != 0 && len >= IFREQ {
                let mut r = [0u8; IFREQ];
                r[..2].copy_from_slice(b"lo");
                r[16..32].copy_from_slice(&sockaddr(Ipv4Address::new(127, 0, 0, 1)));
                copy_out(buf, &r)?;
                n = IFREQ;
            } else if buf == 0 {
                n = IFREQ;
            }
        }
        copy_out(arg, &(n as i32).to_le_bytes())?;
        return Ok(0);
    }
    if req == SIOCADDRT || req == SIOCDELRT {
        return Err(if crate::ns::net_admin() { -EOPNOTSUPP } else { -EPERM });
    }
    if !handles(req) {
        return Err(-ENOTTY);
    }
    let mut r = [0u8; IFREQ];
    copy_in(&mut r, arg)?;
    let name_len = r[..16].iter().position(|&b| b == 0).unwrap_or(16);
    if &r[..name_len] != b"lo" {
        return Err(-ENODEV);
    }
    match req {
        SIOCGIFFLAGS => {
            let f: u16 = if st == crate::ns::Lo::Up { crate::netlink::LO_FLAGS } else { 0x8 };
            r[16..18].copy_from_slice(&f.to_le_bytes());
            copy_out(arg, &r)?;
            Ok(0)
        }
        SIOCSIFFLAGS => {
            let f = u16::from_le_bytes([r[16], r[17]]);
            crate::ns::set_lo(f & IFF_UP != 0)?;
            Ok(0)
        }
        SIOCGIFADDR | SIOCGIFNETMASK | SIOCGIFBRDADDR if !st.has_v4() => Err(-EADDRNOTAVAIL),
        SIOCSIFADDR | SIOCSIFNETMASK => Err(if crate::ns::net_admin() { -EOPNOTSUPP } else { -EPERM }),
        _ => lo(req, arg, r),
    }
}

/// /proc/net/route (Linux と同じ形。アドレスは 16 進で、メモリの並びのまま)。分けた NET の中は見出しだけ (main の表は空)
pub fn proc_route() -> alloc::string::String {
    use alloc::format;
    let hex = |a: Ipv4Address| format!("{:08X}", u32::from_le_bytes(a.octets()));
    let mut s = alloc::string::String::from("Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n");
    if let Some(c) = net::cidr().filter(|_| crate::ns::net().is_none()) {
        if let Some(g) = net::gateway() {
            s += &format!("{}\t{}\t{}\t0003\t0\t0\t0\t{}\t0\t0\t0\n", net::IFNAME, hex(Ipv4Address::UNSPECIFIED), hex(g), hex(Ipv4Address::UNSPECIFIED));
        }
        let m = mask_of(c.prefix_len());
        let netw = Ipv4Address::from_bits(c.address().to_bits() & m.to_bits());
        s += &format!("{}\t{}\t{}\t0001\t0\t0\t0\t{}\t0\t0\t0\n", net::IFNAME, hex(netw), hex(Ipv4Address::UNSPECIFIED), hex(m));
    }
    s
}
