// IPv4 のマルチキャストの組と IGMPv3 (Linux の net/ipv4/igmp.c)
//
// 口 (lo と eth0) ごとの組 (in_dev->mc_list: 新しいものが先): どの口も 224.0.0.1 に入っていて (ip_mc_up)、ソケットが
// 入れた組 (ip_mc_inc_group / ip_mc_dec_group) はその users を数える。組ができる・なくなると RTNLGRP_IPV4_MCADDR に
// RTM_NEWMULTICAST / DELMULTICAST (inet_ifmcaddr_notify) と IGMPv3 の報告を、eth0 なら装置のマルチキャストの MAC
// (ip_mc_filter_add: virtio-net の MAC_TABLE_SET) も。分けた NET の中は 224.0.0.1 だけ (ソケットは入れない)
//
// 報告 (igmp_ifc_event と igmpv3_send_cr): 口ごとに、変わった組の記録 (CHANGE_TO_EXCLUDE 4 / CHANGE_TO_INCLUDE 3、
// 送り元なし) を robustness (2) 回、すぐと 0〜1 秒 (igmpv3_unsolicited_report_interval) あとに。続けて変わったものは
// 1 つの報告に。lo の報告も出す (送り元は、道の送り元 (eth0 の番地) が lo のものでないので 0.0.0.0:
// igmpv3_get_srcaddr。出したものは lo で受けて igmp_rcv が捨てる)。
// ルーターの IGMPv3 の問い合わせ (12 バイトから) には Max Resp Time までのでたらめな時刻に、general なら入っている
// 組みなを、組あてならその組を MODE_IS_EXCLUDE (2) で (igmp_gq_timer_expire と igmp_timer_expire)。報告は 224.0.0.22
// へ、TTL 1、TOS 0xc0、DF (id 0)、Router Alert つき、送り元は eth0 の番地。224.0.0.1 は報告しない。IGMPv1 / v2 の
// ルーターにはまだ合わせない (その問い合わせは見ない)
use crate::cell::Bkl;
use alloc::vec::Vec;

pub const ALL_HOSTS: u32 = 0xe000_0001;
const ALL_REPORTERS: u32 = 0xe000_0016;
const QRV: u8 = 2;
const URI_MS: u32 = 1000;

/// ソケットが入れた組: (口、組、ソケットの数、入った順)。224.0.0.1 はもとからの 1 に足す数
static MC: Bkl<Vec<(i32, u32, u32, u64)>> = Bkl::new(Vec::new());

/// 口ごとの報告 (in_dev の mc_tomb と mc_ifc_count)
struct Ifc {
    /// 変わった組: (組、記録の種類、のこりの回数)
    changes: Vec<(u32, u8, u8)>,
    /// 報告を送るのこりの回数と、次の時刻
    cr_left: u8,
    next_cr: u64,
}

const IFC: Ifc = Ifc { changes: Vec::new(), cr_left: 0, next_cr: 0 };

struct Igmp {
    /// lo と eth0
    ifc: [Ifc; 2],
    /// eth0 の問い合わせの答え: (時刻、組 (0 は general))
    queries: Vec<(u64, u32)>,
}

static IGMP: Bkl<Igmp> = Bkl::new(Igmp { ifc: [IFC, IFC], queries: Vec::new() });

fn ms() -> u64 {
    crate::net::now().total_millis() as u64
}

/// 224.0.0.0/4
pub fn is_multicast(a: u32) -> bool {
    a >> 28 == 0xe
}

/// 組の MAC (ip_eth_mc_map: 01:00:5e と下の 23 ビット)
pub fn mac_of(g: u32) -> [u8; 6] {
    let b = g.to_be_bytes();
    [1, 0, 0x5e, b[1] & 0x7f, b[2], b[3]]
}

/// 口の組と users (新しいものが先で、224.0.0.1 は終わり)
pub fn list(ifindex: i32) -> Vec<(u32, u32)> {
    let mc = MC.get();
    let mut v: Vec<&(i32, u32, u32, u64)> = mc.iter().filter(|x| x.0 == ifindex && x.1 != ALL_HOSTS).collect();
    v.sort_by_key(|x| core::cmp::Reverse(x.3));
    let all = 1 + mc.iter().find(|x| x.0 == ifindex && x.1 == ALL_HOSTS).map_or(0, |x| x.2);
    let mut r: Vec<(u32, u32)> = v.iter().map(|x| (x.1, x.2)).collect();
    r.push((ALL_HOSTS, all));
    r
}

/// eth0 の組 (224.0.0.1 のほか) と入った順 (装置のマルチキャストの MAC の順: netlink::eth_macs)
pub fn eth_groups() -> Vec<(u64, u32)> {
    MC.get().iter().filter(|x| x.0 == crate::netlink::ETH_INDEX && x.1 != ALL_HOSTS).map(|x| (x.3, x.1)).collect()
}

/// 口がその組に入っているか (ip_check_mc_rcu: 受けるか、自分にも折りかえすか)
pub fn has(ifindex: i32, g: u32) -> bool {
    g == ALL_HOSTS || MC.get().iter().any(|x| x.0 == ifindex && x.1 == g)
}

/// ソケットが組に入る (ip_mc_inc_group)
pub fn inc(ifindex: i32, g: u32) {
    let mc = MC.get();
    if let Some(x) = mc.iter_mut().find(|x| x.0 == ifindex && x.1 == g) {
        x.2 += 1;
        return;
    }
    mc.push((ifindex, g, 1, crate::addrconf::next_seq()));
    if g != ALL_HOSTS {
        changed(ifindex, g, true);
    }
}

/// ソケットが組を出る (ip_mc_dec_group)
pub fn dec(ifindex: i32, g: u32) {
    let mc = MC.get();
    let Some(i) = mc.iter().position(|x| x.0 == ifindex && x.1 == g) else { return };
    mc[i].2 -= 1;
    if mc[i].2 > 0 {
        return;
    }
    mc.remove(i);
    if g != ALL_HOSTS {
        changed(ifindex, g, false);
    }
}

/// 組ができた・なくなった: 知らせと IGMPv3 の報告、eth0 なら装置の MAC の表
fn changed(ifindex: i32, g: u32, joined: bool) {
    crate::netlink::mc4_notify(ifindex, g, joined);
    let eth = ifindex == crate::netlink::ETH_INDEX;
    if !eth && ifindex != crate::netlink::LO_INDEX {
        return;
    }
    let m = &mut IGMP.get().ifc[eth as usize];
    m.changes.retain(|x| x.0 != g);
    m.changes.push((g, if joined { 4 } else { 3 }, QRV));
    m.cr_left = QRV;
    m.next_cr = ms();
    if eth {
        crate::net::rx_mode_sync();
    }
}

/// IPv4 の頭のチェックサム、IGMP のチェックサム
fn csum(b: &[u8]) -> [u8; 2] {
    crate::nfhook::csum_fold(crate::nfhook::csum_add(0, b)).to_be_bytes()
}

/// IGMPv3 の報告のフレーム (igmpv3_newpack と igmpv3_sendpack): 記録は (種類、組)
fn report_frame(mac: [u8; 6], src: u32, recs: &[(u8, u32)]) -> Vec<u8> {
    let mut igmp = alloc::vec![0x22, 0, 0, 0, 0, 0];
    igmp.extend_from_slice(&(recs.len() as u16).to_be_bytes());
    for &(t, g) in recs {
        igmp.extend_from_slice(&[t, 0, 0, 0]);
        igmp.extend_from_slice(&g.to_be_bytes());
    }
    let s = csum(&igmp);
    igmp[2..4].copy_from_slice(&s);
    let tot = (24 + igmp.len()) as u16;
    let mut ip = alloc::vec![0x46, 0xc0];
    ip.extend_from_slice(&tot.to_be_bytes());
    ip.extend_from_slice(&[0, 0, 0x40, 0, 1, 2, 0, 0]);
    ip.extend_from_slice(&src.to_be_bytes());
    ip.extend_from_slice(&ALL_REPORTERS.to_be_bytes());
    ip.extend_from_slice(&[0x94, 4, 0, 0]);
    let s = csum(&ip);
    ip[10..12].copy_from_slice(&s);
    let mut f = Vec::with_capacity(14 + tot as usize);
    f.extend_from_slice(&mac_of(ALL_REPORTERS));
    f.extend_from_slice(&mac);
    f.extend_from_slice(&[8, 0]);
    f.extend_from_slice(&ip);
    f.extend_from_slice(&igmp);
    f
}

/// 送る時刻になった報告 (net::poll から): eth0 (lo なら lo) の Ethernet のフレームを返す
pub fn tick(lo: bool) -> Vec<Vec<u8>> {
    let Some(mac) = crate::net::mac() else { return Vec::new() };
    let now = ms();
    let mut recs: Vec<(u8, u32)> = Vec::new();
    let g = IGMP.get();
    let m = &mut g.ifc[!lo as usize];
    if m.cr_left > 0 && now >= m.next_cr {
        for x in m.changes.iter_mut() {
            recs.push((x.1, x.0));
            x.2 -= 1;
        }
        m.changes.retain(|x| x.2 > 0);
        m.cr_left -= 1;
        m.next_cr = now + (crate::rand::u32() % URI_MS) as u64;
    }
    let due: Vec<u32> = if lo { Vec::new() } else { g.queries.iter().filter(|q| q.0 <= now).map(|q| q.1).collect() };
    g.queries.retain(|q| q.0 > now || lo);
    if !due.is_empty() {
        for (_, g) in eth_groups() {
            if due.iter().any(|&q| q == 0 || q == g) {
                recs.push((2, g));
            }
        }
    }
    if recs.is_empty() {
        return Vec::new();
    }
    let src = if lo { 0 } else { u32::from_be_bytes(crate::net::addr().octets()) };
    recs.chunks(64).map(|c| report_frame(mac, src, c)).collect()
}

/// eth0 から来た IGMP (IPv4 の頭から。決まりを通ったもの): IGMPv3 の問い合わせ (type 0x11、12 バイトから) なら、
/// Max Resp Time (1/10 秒。128 からは指数の形) までのでたらめな時刻に答えを決める。前に決めたほうが早ければそのまま
pub fn rx(ip: &[u8]) {
    let ihl = (ip[0] & 15) as usize * 4;
    let tot = u16::from_be_bytes([ip[2], ip[3]]) as usize;
    if ip[9] != 2 || tot > ip.len() || tot < ihl + 12 {
        return;
    }
    let q = &ip[ihl..tot];
    if q[0] != 0x11 || csum(q) != [0, 0] {
        return;
    }
    let code = q[1] as u64;
    let mrt = if code < 128 { code } else { ((code & 0xf) | 0x10) << (((code >> 4) & 7) + 3) };
    let g = u32::from_be_bytes([q[4], q[5], q[6], q[7]]);
    if g != 0 && (g == ALL_HOSTS || !has(crate::netlink::ETH_INDEX, g)) {
        return;
    }
    let at = ms() + crate::rand::u64() % (mrt * 100).max(1);
    let m = IGMP.get();
    match m.queries.iter_mut().find(|x| x.1 == g) {
        Some(x) => x.0 = x.0.min(at),
        None => m.queries.push((at, g)),
    }
}
