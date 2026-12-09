// IPv4 のマルチキャストの組と IGMPv3 (Linux の net/ipv4/igmp.c)
//
// 口 (lo と eth0) ごとの組 (in_dev->mc_list: 新しいものが先): どの口も 224.0.0.1 に入っていて (ip_mc_up)、ソケットが
// 入れた組 (ip_mc_inc_group / ip_mc_dec_group) はその users を数える。組ができる・なくなると RTNLGRP_IPV4_MCADDR に
// RTM_NEWMULTICAST / DELMULTICAST (inet_ifmcaddr_notify) と IGMPv3 の報告を、eth0 なら装置のマルチキャストの MAC
// (ip_mc_filter_add: virtio-net の MAC_TABLE_SET) も。分けた NET の中は 224.0.0.1 だけ (ソケットは入れない)
//
// 送り元のしぼり (ip_mc_add_src / ip_mc_del_src): 組はソケットのモードの数 (sfcount: EXCLUDE と INCLUDE) と、送り元
// ごとの数を持つ。EXCLUDE のソケットが 1 つでもあれば口は EXCLUDE で、送り元を受けないのは EXCLUDE のソケットのみなが
// しぼっていて INCLUDE のソケットがないとき。INCLUDE だけなら、どれかのソケットが入れた送り元だけを受ける
// (ip_check_mc_rcu)。受けるかが変わった送り元 (sf_markstate と sf_setstate) は robustness 回、ALLOW_NEW_SOURCES (5)
// / BLOCK_OLD_SOURCES (6) で報告し、だれもしぼらなくなった送り元は組の tomb に残して報告する
//
// 報告 (igmp_ifc_event と igmpv3_send_cr): 口ごとに、robustness (2) 回、すぐと 0〜1 秒
// (igmpv3_unsolicited_report_interval) あとに (タイマーはもう 1 度動いて、送るものがなければ止まる)。モードが変わった
// 組は CHANGE_TO_EXCLUDE (4) / CHANGE_TO_INCLUDE (3)、なくなった組 (in_dev の mc_tomb) は EXCLUDE なら TO_IN、INCLUDE
// なら残っていた送り元の BLOCK を。新しい INCLUDE の組はモードの変わりを報告しない (RFC 3376 の 5.1)。lo の報告も出す
// (送り元は、道の送り元 (eth0 の番地) が lo のものでないので 0.0.0.0: igmpv3_get_srcaddr。出したものは lo で受けて
// igmp_rcv が捨てる)。ルーターの IGMPv3 の問い合わせ (12 バイトから) には Max Resp Time までのでたらめな時刻に、
// general なら入っている組みなを、組あてならその組を MODE_IS_EXCLUDE (2) / MODE_IS_INCLUDE (1) で
// (igmp_gq_timer_expire と igmp_timer_expire)。報告は 224.0.0.22 へ、TTL 1、TOS 0xc0、DF (id 0)、Router Alert つき、
// 送り元は eth0 の番地。224.0.0.1 は報告しない。IGMPv1 / v2 のルーターにはまだ合わせない (その問い合わせは見ない)
use crate::cell::Bkl;
use alloc::vec::Vec;

pub const ALL_HOSTS: u32 = 0xe000_0001;
const ALL_REPORTERS: u32 = 0xe000_0016;
const QRV: u8 = 2;
const URI_MS: u32 = 1000;
/// MCAST_EXCLUDE と MCAST_INCLUDE (sfcount と送り元の count の番号)
pub const EXCLUDE: usize = 0;
pub const INCLUDE: usize = 1;
/// 記録の種類
const IS_IN: u8 = 1;
const IS_EX: u8 = 2;
const TO_IN: u8 = 3;
const TO_EX: u8 = 4;
const ALLOW: u8 = 5;
const BLOCK: u8 = 6;

/// 組の送り元 (ip_sf_list)
struct Sf {
    addr: u32,
    /// しぼっているソケットの数 (EXCLUDE、INCLUDE)
    count: [u32; 2],
    /// 前に受けていたか (sf_markstate)
    oldin: bool,
    /// 報告ののこりの回数
    crcount: u8,
}

/// 口の組 (ip_mc_list)。なくなった組の記録 (mc_tomb) も同じ形
struct Mc {
    ifindex: i32,
    group: u32,
    users: u32,
    /// 入った順 (装置のマルチキャストの MAC の順)
    seq: u64,
    sfmode: usize,
    sfcount: [u32; 2],
    sources: Vec<Sf>,
    /// 受けなくなった送り元 (報告がのこっているもの)
    tomb: Vec<Sf>,
    /// モードの変わりの報告ののこりの回数
    crcount: u8,
}

/// ソケットが入れた組と 224.0.0.1 (ソケットが入れたときから: users はもとからの 1 をふくむ)
static MC: Bkl<Vec<Mc>> = Bkl::new(Vec::new());

/// 口ごとの報告 (in_dev の mc_tomb、mr_ifc_count とそのタイマー)
struct Ifc {
    /// なくなった組 (新しいものが先)
    tomb: Vec<Mc>,
    count: u8,
    timer: Option<u64>,
}

const IFC: Ifc = Ifc { tomb: Vec::new(), count: 0, timer: None };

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

fn ifc_of(ifindex: i32) -> Option<usize> {
    match ifindex {
        crate::netlink::LO_INDEX => Some(0),
        crate::netlink::ETH_INDEX => Some(1),
        _ => None,
    }
}

/// 口の組 (新しいものが先で、224.0.0.1 は終わり)
fn groups(mc: &mut [Mc], ifindex: i32) -> Vec<&mut Mc> {
    let mut v: Vec<&mut Mc> = mc.iter_mut().filter(|x| x.ifindex == ifindex).collect();
    v.sort_by_key(|x| (x.group == ALL_HOSTS, core::cmp::Reverse(x.seq)));
    v
}

/// 口の組と users (新しいものが先で、224.0.0.1 は終わり)
pub fn list(ifindex: i32) -> Vec<(u32, u32)> {
    let mut v: Vec<(u32, u32)> = groups(MC.get(), ifindex).iter().map(|x| (x.group, x.users)).collect();
    if !v.iter().any(|x| x.0 == ALL_HOSTS) {
        v.push((ALL_HOSTS, 1));
    }
    v
}

/// 口の組の送り元 (/proc/net/mcfilter: 組、送り元、EXCLUDE と INCLUDE の数)
pub fn sources(ifindex: i32) -> Vec<(u32, u32, [u32; 2])> {
    groups(MC.get(), ifindex).iter().flat_map(|m| m.sources.iter().map(|s| (m.group, s.addr, s.count))).collect()
}

/// eth0 の組 (224.0.0.1 のほか) と入った順 (装置のマルチキャストの MAC の順: netlink::eth_macs)
pub fn eth_groups() -> Vec<(u64, u32)> {
    MC.get().iter().filter(|x| x.ifindex == crate::netlink::ETH_INDEX && x.group != ALL_HOSTS).map(|x| (x.seq, x.group)).collect()
}

/// 口がその組に入っているか
pub fn has(ifindex: i32, g: u32) -> bool {
    g == ALL_HOSTS || MC.get().iter().any(|x| x.ifindex == ifindex && x.group == g)
}

/// 口がその組の、その送り元からのものを受けるか (ip_check_mc_rcu: 送り元が 0 なら入っていればよい)
pub fn accepts(ifindex: i32, g: u32, src: u32) -> bool {
    let Some(m) = MC.get().iter().find(|x| x.ifindex == ifindex && x.group == g) else { return g == ALL_HOSTS };
    if src == 0 {
        return true;
    }
    match m.sources.iter().find(|s| s.addr == src) {
        Some(s) => s.count[INCLUDE] != 0 || s.count[EXCLUDE] != m.sfcount[EXCLUDE],
        None => m.sfcount[EXCLUDE] != 0,
    }
}

fn find(mc: &mut [Mc], ifindex: i32, g: u32) -> Option<&mut Mc> {
    mc.iter_mut().find(|x| x.ifindex == ifindex && x.group == g)
}

/// ソケットが組に入る (____ip_mc_inc_group): あればソケットのモードを足し、なければ組を作る (前になくした組の記録は
/// 引きつぐ: igmpv3_del_delrec)。224.0.0.1 は口がもとから EXCLUDE で入っている (ip_mc_up)
pub fn inc(ifindex: i32, g: u32, mode: usize) {
    let mc = MC.get();
    if g == ALL_HOSTS && find(mc, ifindex, g).is_none() {
        mc.push(Mc { ifindex, group: g, users: 1, seq: 0, sfmode: EXCLUDE, sfcount: [1, 0], sources: Vec::new(), tomb: Vec::new(), crcount: 0 });
    }
    if let Some(m) = find(mc, ifindex, g) {
        m.users += 1;
        let _ = add_src(ifindex, g, mode, &[], false);
        return;
    }
    let seq = crate::addrconf::next_seq();
    let mut m = Mc { ifindex, group: g, users: 1, seq, sfmode: mode, sfcount: [0, 0], sources: Vec::new(), tomb: Vec::new(), crcount: 0 };
    m.sfcount[mode] = 1;
    let k = ifc_of(ifindex);
    if let Some(i) = k {
        let t = &mut IGMP.get().ifc[i].tomb;
        if let Some(p) = t.iter().position(|x| x.group == g) {
            let mut old = t.remove(p);
            if m.sfmode == INCLUDE {
                core::mem::swap(&mut m.tomb, &mut old.tomb);
                core::mem::swap(&mut m.sources, &mut old.sources);
                for s in m.sources.iter_mut() {
                    s.crcount = QRV;
                }
            }
        }
        // igmp_group_added: 新しい INCLUDE の組はモードの変わりを報告しない
        if m.sfmode == EXCLUDE {
            m.crcount = QRV;
        }
    }
    mc.push(m);
    crate::netlink::mc4_notify(ifindex, g, true);
    if let Some(i) = k {
        ifc_event(i);
    }
    if ifindex == crate::netlink::ETH_INDEX {
        crate::net::rx_mode_sync();
    }
}

/// ソケットが組を出る (__ip_mc_dec_group): 送り元は先に del_src で外してある。組がなくなれば報告の記録を残す
/// (igmpv3_add_delrec: INCLUDE なら送り元と tomb も)
pub fn dec(ifindex: i32, g: u32) {
    let mc = MC.get();
    let Some(i) = mc.iter().position(|x| x.ifindex == ifindex && x.group == g) else { return };
    mc[i].users -= 1;
    if mc[i].users > 0 || g == ALL_HOSTS {
        return;
    }
    let mut m = mc.remove(i);
    if let Some(k) = ifc_of(ifindex) {
        let mut d = Mc { crcount: QRV, sfcount: [0, 0], sources: Vec::new(), tomb: Vec::new(), ..m };
        if d.sfmode == INCLUDE {
            d.tomb = core::mem::take(&mut m.tomb);
            d.sources = core::mem::take(&mut m.sources);
            for s in d.sources.iter_mut() {
                s.crcount = QRV;
            }
        }
        IGMP.get().ifc[k].tomb.insert(0, d);
        ifc_event(k);
    }
    crate::netlink::mc4_notify(ifindex, g, false);
    if ifindex == crate::netlink::ETH_INDEX {
        crate::net::rx_mode_sync();
    }
}

/// 送り元をいまの状態で受けているか (sf_markstate / sf_setstate の new_in)
fn is_in_now(sfcount: [u32; 2], s: &Sf) -> bool {
    if sfcount[EXCLUDE] != 0 { sfcount[EXCLUDE] == s.count[EXCLUDE] && s.count[INCLUDE] == 0 } else { s.count[INCLUDE] != 0 }
}

fn mark_state(m: &mut Mc) {
    let c = m.sfcount;
    for s in m.sources.iter_mut() {
        s.oldin = is_in_now(c, s);
    }
}

/// 受けるかが変わった送り元に報告ののこりを決める (sf_setstate): 受けるようになったものは tomb から出し、受けなく
/// なったものは tomb に。変わった数を返す
fn set_state(m: &mut Mc) -> usize {
    let c = m.sfcount;
    let mut rv = 0;
    for s in m.sources.iter_mut() {
        let new_in = is_in_now(c, s);
        if new_in && !s.oldin {
            m.tomb.retain(|d| d.addr != s.addr);
            s.crcount = QRV;
            rv += 1;
        } else if !new_in && s.oldin {
            s.crcount = 0;
            match m.tomb.iter_mut().find(|d| d.addr == s.addr) {
                Some(d) => d.crcount = QRV,
                None => m.tomb.insert(0, Sf { addr: s.addr, count: s.count, oldin: s.oldin, crcount: QRV }),
            }
            rv += 1;
        }
    }
    rv
}

/// モードが変わった: モードの変わりを報告しなおす (送り元の報告ののこりは消す)
fn mode_changed(m: &mut Mc) {
    m.crcount = QRV;
    for s in m.sources.iter_mut() {
        s.crcount = 0;
    }
}

/// 組に送り元を足す (ip_mc_add_src): delta でなければソケットのモードの数も。モードが変わるか、受ける送り元が
/// 変わったら報告
pub fn add_src(ifindex: i32, g: u32, mode: usize, srcs: &[u32], delta: bool) -> Result<(), i64> {
    let Some(m) = find(MC.get(), ifindex, g) else { return Err(-3) };
    mark_state(m);
    let isexclude = m.sfmode == EXCLUDE;
    if !delta {
        m.sfcount[mode] += 1;
    }
    for &a in srcs {
        match m.sources.iter_mut().find(|s| s.addr == a) {
            Some(s) => s.count[mode] += 1,
            None => {
                let mut s = Sf { addr: a, count: [0, 0], oldin: false, crcount: 0 };
                s.count[mode] = 1;
                m.sources.push(s);
            }
        }
    }
    let event = if isexclude != (m.sfcount[EXCLUDE] != 0) {
        if m.sfcount[EXCLUDE] != 0 {
            m.sfmode = EXCLUDE;
        } else if m.sfcount[INCLUDE] != 0 {
            m.sfmode = INCLUDE;
        }
        mode_changed(m);
        true
    } else {
        set_state(m) > 0
    };
    if event && let Some(i) = ifc_of(ifindex) {
        ifc_event(i);
    }
    Ok(())
}

/// 組から送り元を外す (ip_mc_del_src): delta でなければソケットのモードの数も。だれもしぼらなくなった送り元は、前に
/// 受けていたなら tomb へ (BLOCK の報告)。EXCLUDE のソケットがいなくなれば INCLUDE に
pub fn del_src(ifindex: i32, g: u32, mode: usize, srcs: &[u32], delta: bool) -> Result<(), i64> {
    let Some(m) = find(MC.get(), ifindex, g) else { return Err(-3) };
    mark_state(m);
    if !delta {
        if m.sfcount[mode] == 0 {
            return Err(crate::why::inval());
        }
        m.sfcount[mode] -= 1;
    }
    let mut changerec = false;
    for &a in srcs {
        let Some(k) = m.sources.iter().position(|s| s.addr == a && s.count[mode] != 0) else { continue };
        m.sources[k].count[mode] -= 1;
        if m.sources[k].count == [0, 0] {
            let mut s = m.sources.remove(k);
            if s.oldin {
                s.crcount = QRV;
                m.tomb.insert(0, s);
                changerec = true;
            }
        }
    }
    let event = if m.sfmode == EXCLUDE && m.sfcount[EXCLUDE] == 0 && m.sfcount[INCLUDE] != 0 {
        m.sfmode = INCLUDE;
        mode_changed(m);
        true
    } else {
        set_state(m) > 0 || changerec
    };
    if event && let Some(i) = ifc_of(ifindex) {
        ifc_event(i);
    }
    Ok(())
}

/// 報告を始める (igmp_ifc_event): robustness の回数と、すぐのタイマー
fn ifc_event(i: usize) {
    let f = &mut IGMP.get().ifc[i];
    f.count = QRV;
    f.timer = Some(ms());
}

/// 送り元 s を記録 typ に入れるか (is_in)
fn is_in(sfmode: usize, sfcount: [u32; 2], s: &Sf, typ: u8, gdel: bool, sdel: bool) -> bool {
    match typ {
        IS_IN | IS_EX => {
            if gdel || sdel {
                false
            } else if sfmode == INCLUDE {
                true
            } else if s.count[INCLUDE] != 0 {
                typ == IS_IN
            } else {
                sfcount[EXCLUDE] == s.count[EXCLUDE]
            }
        }
        TO_IN => !gdel && !sdel && s.count[INCLUDE] != 0,
        TO_EX => !gdel && !sdel && sfcount[EXCLUDE] != 0 && s.count[INCLUDE] == 0 && sfcount[EXCLUDE] == s.count[EXCLUDE],
        ALLOW => !gdel && s.crcount != 0 && ((sfmode == INCLUDE) ^ sdel),
        BLOCK if sfmode == INCLUDE => gdel || (s.crcount != 0 && sdel),
        BLOCK => s.crcount != 0 && !gdel && !sdel,
        _ => false,
    }
}

/// 記録: (種類、組、送り元)
type Rec = (u8, u32, Vec<u32>);

/// 組の記録を 1 つ (add_grec): 送り元の表 (sdel なら tomb) から入れるものを選ぶ。ALLOW と BLOCK は送り元の報告の
/// のこりを減らし (なくなった組と送り元のものは 0 で消す)、モードの変わりを報告するあいだは送り元の変わりを報告しない
/// (RFC 3376 の 5.1)。送り元がなければ ALLOW と BLOCK は出さず、ほかはモードの変わりか問い合わせの答えのときだけ
fn add_grec(out: &mut Vec<Rec>, m: &mut Mc, typ: u8, gdel: bool, sdel: bool) {
    if m.group == ALL_HOSTS {
        return;
    }
    let isquery = typ == IS_IN || typ == IS_EX;
    let change = typ == ALLOW || typ == BLOCK;
    let (sfmode, sfcount, crcount) = (m.sfmode, m.sfcount, m.crcount);
    let list = if sdel { &mut m.tomb } else { &mut m.sources };
    let mut srcs = Vec::new();
    let mut i = 0;
    while i < list.len() {
        if !is_in(sfmode, sfcount, &list[i], typ, gdel, sdel) {
            i += 1;
            continue;
        }
        let skip = ((gdel && sfmode == EXCLUDE) || (!gdel && crcount != 0)) && change && list[i].crcount != 0;
        if !skip {
            srcs.push(list[i].addr);
        }
        if change && list[i].crcount != 0 {
            list[i].crcount -= 1;
            if (sdel || gdel) && list[i].crcount == 0 {
                list.remove(i);
                continue;
            }
        }
        i += 1;
    }
    if srcs.is_empty() && (change || (crcount == 0 && !isquery)) {
        return;
    }
    out.push((typ, m.group, srcs));
}

/// 変わったものの報告の記録 (igmpv3_send_cr): なくなった組 (INCLUDE なら送り元の BLOCK、EXCLUDE なら TO_IN) と、
/// 口の組の送り元の変わり (ALLOW と BLOCK) とモードの変わり (TO_EX / TO_IN)
fn send_cr(ifindex: i32, f: &mut Ifc) -> Vec<Rec> {
    let mut out = Vec::new();
    let mut k = 0;
    while k < f.tomb.len() {
        let m = &mut f.tomb[k];
        if m.sfmode == INCLUDE {
            add_grec(&mut out, m, BLOCK, true, false);
            add_grec(&mut out, m, BLOCK, true, true);
        }
        if m.crcount != 0 {
            if m.sfmode == EXCLUDE {
                add_grec(&mut out, m, TO_IN, true, false);
            }
            m.crcount -= 1;
            if m.crcount == 0 {
                m.tomb.retain(|s| s.crcount != 0);
                m.sources.retain(|s| s.crcount != 0);
            }
        }
        if m.crcount == 0 && m.tomb.is_empty() && m.sources.is_empty() {
            f.tomb.remove(k);
        } else {
            k += 1;
        }
    }
    for m in groups(MC.get(), ifindex) {
        let (t, dt) = if m.sfcount[EXCLUDE] != 0 { (BLOCK, ALLOW) } else { (ALLOW, BLOCK) };
        add_grec(&mut out, m, t, false, false);
        add_grec(&mut out, m, dt, false, true);
        if m.crcount != 0 {
            add_grec(&mut out, m, if m.sfmode == EXCLUDE { TO_EX } else { TO_IN }, false, false);
            m.crcount -= 1;
        }
    }
    out
}

/// IPv4 の頭のチェックサム、IGMP のチェックサム
fn csum(b: &[u8]) -> [u8; 2] {
    crate::nfhook::csum_fold(crate::nfhook::csum_add(0, b)).to_be_bytes()
}

/// IGMPv3 の報告のフレーム (igmpv3_newpack と igmpv3_sendpack)
fn report_frame(mac: [u8; 6], src: u32, recs: &[Rec]) -> Vec<u8> {
    let mut igmp = alloc::vec![0x22, 0, 0, 0, 0, 0];
    igmp.extend_from_slice(&(recs.len() as u16).to_be_bytes());
    for (t, g, srcs) in recs {
        igmp.extend_from_slice(&[*t, 0]);
        igmp.extend_from_slice(&(srcs.len() as u16).to_be_bytes());
        igmp.extend_from_slice(&g.to_be_bytes());
        for s in srcs {
            igmp.extend_from_slice(&s.to_be_bytes());
        }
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

/// 記録を MTU (eth0 は 1500) におさまる報告に分ける (igmpv3_newpack: 頭は IP の 24 と IGMP の 8)
fn frames(mac: [u8; 6], src: u32, recs: Vec<Rec>, mtu: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut cur: Vec<Rec> = Vec::new();
    let mut size = 32;
    for r in recs {
        let n = 8 + 4 * r.2.len();
        if !cur.is_empty() && size + n > mtu {
            out.push(report_frame(mac, src, &cur));
            cur.clear();
            size = 32;
        }
        size += n;
        cur.push(r);
    }
    if !cur.is_empty() {
        out.push(report_frame(mac, src, &cur));
    }
    out
}

/// 送る時刻になった報告 (net::poll から): eth0 (lo なら lo) の Ethernet のフレームを返す
pub fn tick(lo: bool) -> Vec<Vec<u8>> {
    let Some(mac) = crate::net::mac() else { return Vec::new() };
    let now = ms();
    let ifindex = if lo { crate::netlink::LO_INDEX } else { crate::netlink::ETH_INDEX };
    let src = if lo { 0 } else { u32::from_be_bytes(crate::net::addr().octets()) };
    let mtu = if lo { 65536 } else { 1500 };
    let mut out = Vec::new();
    let g = IGMP.get();
    let f = &mut g.ifc[!lo as usize];
    // igmp_ifc_timer_expire: 送って、のこりの回数があればでたらめな間をあけてもう一度
    if f.timer.is_some_and(|t| now >= t) {
        let recs = send_cr(ifindex, f);
        out.extend(frames(mac, src, recs, mtu));
        if f.count > 0 {
            f.count -= 1;
            f.timer = Some(now + (crate::rand::u32() % URI_MS) as u64);
        } else {
            f.timer = None;
        }
    }
    if lo {
        return out;
    }
    // 問い合わせの答え (igmpv3_send_report): 組ごとに、EXCLUDE のソケットがあれば MODE_IS_EXCLUDE
    let due: Vec<u32> = g.queries.iter().filter(|q| q.0 <= now).map(|q| q.1).collect();
    g.queries.retain(|q| q.0 > now);
    if !due.is_empty() {
        let mut recs = Vec::new();
        for m in groups(MC.get(), ifindex) {
            if due.iter().any(|&q| q == 0 || q == m.group) {
                add_grec(&mut recs, m, if m.sfcount[EXCLUDE] != 0 { IS_EX } else { IS_IN }, false, false);
            }
        }
        out.extend(frames(mac, src, recs, mtu));
    }
    out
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
