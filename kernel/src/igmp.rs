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
// igmp_rcv が捨てる)。報告は 224.0.0.22 へ、TTL 1、TOS 0xc0、DF (id 0)、Router Alert つき、送り元は eth0 の番地。
// 224.0.0.1 は報告しない
//
// 問い合わせ (igmp_heard_query: 口が入っている組あてか 224.0.0.1 あて): IGMPv3 (12 バイトから) は Max Resp Time
// (mr_maxdelay)、QRV (mr_qrv: これからの報告の回数) と QQIC (mr_qi) を覚え、general なら口のタイマー (mr_gq_timer)
// で組みなを 1 つの報告に、組あてなら組のタイマーでその組を、MODE_IS_EXCLUDE (2) / MODE_IS_INCLUDE (1) で答える。
// 送り元つきの問い合わせ (igmp_marksources) は、INCLUDE の組ならたずねた送り元のうち受けるものだけ (sf_gsresp)、
// EXCLUDE の組ならたずねた送り元がみなしぼられていれば答えず、ほかは組の答えを。答える前に組の問い合わせが来れば組の
// 答えに (gsquery)。8 バイトのものは IGMPv1 (code 0) / v2 のルーター: QRV * QI + QRI のあいだ (mr_v1_seen /
// mr_v2_seen)、組ごとに v1 / v2 の報告 (組あて) で答え、入るとすぐと 10 秒まで
// (igmpv2_unsolicited_report_interval) に v2 / v1 の報告を、v2 で出るときにさいごに報告していれば 224.0.0.2 へ離れる
// 知らせを。そのあいだは IGMPv3 の変わりの報告を出さない
use crate::cell::Bkl;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

pub const ALL_HOSTS: u32 = 0xe000_0001;
const ALL_ROUTERS: u32 = 0xe000_0002;
const ALL_REPORTERS: u32 = 0xe000_0016;
/// net.ipv4.igmp_qrv (口の mr_qrv のはじめ)
const QRV: u8 = 2;
/// igmpv3_unsolicited_report_interval と igmpv2_unsolicited_report_interval
const URI_MS: u32 = 1000;
const V2_URI_MS: u32 = 10_000;
/// IGMP_QUERY_INTERVAL と IGMP_QUERY_RESPONSE_INTERVAL
const QI_MS: u64 = 125_000;
const QRI_MS: u64 = 10_000;
/// タイマーの「jiffies + 2」(Linux の HZ 250 で 8 ms。続けて入った組を 1 つの報告にまとめる)
const DELAY_MS: u64 = 8;
/// IGMP の種類
const V1_REPORT: u8 = 0x12;
const V2_REPORT: u8 = 0x16;
const V2_LEAVE: u8 = 0x17;
const V3_REPORT: u8 = 0x22;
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
    /// 送り元の問い合わせでたずねられた (sf_gsresp)
    gsresp: bool,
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
    /// 組のタイマー (問い合わせの答えと、v1 / v2 のあいだの入ったときの報告: tm_running と expires)
    timer: Option<u64>,
    /// 送り元の問い合わせに答える (gsquery)
    gsquery: bool,
    /// さいごに報告したのが自分 (reporter: 組のタイマーで報告した)
    reporter: bool,
    /// v1 / v2 のあいだの入ったときの報告ののこり (unsolicit_count)
    unsolicit: u8,
}

impl Mc {
    fn new(ifindex: i32, group: u32, seq: u64, sfmode: usize) -> Mc {
        let mut sfcount = [0, 0];
        sfcount[sfmode] = 1;
        let (sources, tomb) = (Vec::new(), Vec::new());
        Mc { ifindex, group, users: 1, seq, sfmode, sfcount, sources, tomb, crcount: 0, timer: None, gsquery: false, reporter: false, unsolicit: 0 }
    }
}

/// ソケットが入れた組と 224.0.0.1 (ソケットが入れたときから: users はもとからの 1 をふくむ)
/// 口 (lo と eth0) ごとに、番地で引く: だれかが何万こ入っても、入る・出る・受けるかを見る手間は変わらない
static MC: Bkl<[BTreeMap<u32, Mc>; 2]> = Bkl::new([BTreeMap::new(), BTreeMap::new()]);

/// 口ごとの報告 (in_dev の mc_tomb、mr_ifc_count とそのタイマー) と問い合わせで覚えたもの
struct Ifc {
    /// なくなった組 (seq はなくなった順)
    tomb: BTreeMap<u32, Mc>,
    /// 変わりの報告がのこっているかもしれない組
    dirty: BTreeSet<u32>,
    /// 組のタイマーのうち、いちばん早いもの (これより前には、組を見て回らない)
    soon: Option<u64>,
    count: u8,
    timer: Option<u64>,
    /// mr_qrv、mr_qi、mr_qri、mr_maxdelay (ミリ秒)
    qrv: u8,
    qi: u64,
    qri: u64,
    maxdelay: u64,
    /// v1 / v2 のルーターがいるとみなすのはこの時刻まで (mr_v1_seen と mr_v2_seen)
    v1_seen: u64,
    v2_seen: u64,
    /// general の問い合わせの答えのタイマー (mr_gq_timer)
    gq: Option<u64>,
    /// すぐに出す v1 / v2 のもの (種類と組: v2 の離れる知らせ)
    now: Vec<(u8, u32)>,
}

const IFC: Ifc =
    Ifc { tomb: BTreeMap::new(), dirty: BTreeSet::new(), soon: None, count: 0, timer: None, qrv: QRV, qi: QI_MS, qri: QRI_MS, maxdelay: 0, v1_seen: 0, v2_seen: 0, gq: None, now: Vec::new() };

impl Ifc {
    /// ルーターの版 (IGMP_V1_SEEN と IGMP_V2_SEEN)
    fn version(&self, now: u64) -> u8 {
        if self.v1_seen > now {
            1
        } else if self.v2_seen > now {
            2
        } else {
            3
        }
    }

    /// unsolicited_report_interval
    fn uri(&self, now: u64) -> u32 {
        if self.version(now) < 3 { V2_URI_MS } else { URI_MS }
    }

    /// t に組のタイマーがある
    fn due(&mut self, t: u64) {
        self.soon = Some(self.soon.map_or(t, |s| s.min(t)));
    }
}

struct Igmp {
    /// lo と eth0
    ifc: [Ifc; 2],
}

static IGMP: Bkl<Igmp> = Bkl::new(Igmp { ifc: [IFC, IFC] });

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

/// 口の組の表
#[track_caller]
fn at(ifindex: i32) -> &'static mut BTreeMap<u32, Mc> {
    &mut MC.get()[(ifindex != crate::netlink::LO_INDEX) as usize]
}

/// 口の組の数
pub fn count(ifindex: i32) -> usize {
    at(ifindex).len()
}

/// 口の組 (新しいものが先で、224.0.0.1 は終わり)
fn groups(ifindex: i32) -> Vec<&'static mut Mc> {
    let mut v: Vec<&'static mut Mc> = at(ifindex).values_mut().collect();
    v.sort_by_key(|x| (x.group == ALL_HOSTS, core::cmp::Reverse(x.seq)));
    v
}

/// 口の組と users (新しいものが先で、224.0.0.1 は終わり)
pub fn list(ifindex: i32) -> Vec<(u32, u32)> {
    let mut v: Vec<(u32, u32)> = groups(ifindex).iter().map(|x| (x.group, x.users)).collect();
    if !v.iter().any(|x| x.0 == ALL_HOSTS) {
        v.push((ALL_HOSTS, 1));
    }
    v
}

/// 口の組の送り元 (/proc/net/mcfilter: 組、送り元、EXCLUDE と INCLUDE の数)
pub fn sources(ifindex: i32) -> Vec<(u32, u32, [u32; 2])> {
    groups(ifindex).iter().flat_map(|m| m.sources.iter().map(|s| (m.group, s.addr, s.count))).collect()
}

/// eth0 の組 (224.0.0.1 のほか) と入った順 (装置のマルチキャストの MAC の順: netlink::eth_macs)
pub fn eth_groups() -> Vec<(u64, u32)> {
    at(crate::netlink::ETH_INDEX).values().filter(|x| x.group != ALL_HOSTS).map(|x| (x.seq, x.group)).collect()
}

/// 口がその組に入っているか
pub fn has(ifindex: i32, g: u32) -> bool {
    g == ALL_HOSTS || at(ifindex).contains_key(&g)
}

/// 口がその組の、その送り元からのものを受けるか (ip_check_mc_rcu: 送り元が 0 なら入っていればよい)
pub fn accepts(ifindex: i32, g: u32, src: u32) -> bool {
    let Some(m) = find(ifindex, g) else { return g == ALL_HOSTS };
    if src == 0 {
        return true;
    }
    match m.sources.iter().find(|s| s.addr == src) {
        Some(s) => s.count[INCLUDE] != 0 || s.count[EXCLUDE] != m.sfcount[EXCLUDE],
        None => m.sfcount[EXCLUDE] != 0,
    }
}

fn find(ifindex: i32, g: u32) -> Option<&'static mut Mc> {
    at(ifindex).get_mut(&g)
}

/// 口の報告の回数 (in_dev->mr_qrv)
fn qrv(ifindex: i32) -> u8 {
    ifc_of(ifindex).map_or(QRV, |i| IGMP.get().ifc[i].qrv)
}

/// 0 から n より小さいでたらめなミリ秒 (get_random_u32_below)
fn below(n: u64) -> u64 {
    crate::rand::u64() % n.max(1)
}

/// ソケットが組に入る (____ip_mc_inc_group): あればソケットのモードを足し、なければ組を作る (前になくした組の記録は
/// 引きつぐ: igmpv3_del_delrec)。224.0.0.1 は口がもとから EXCLUDE で入っている (ip_mc_up)
pub fn inc(ifindex: i32, g: u32, mode: usize) {
    let mc = at(ifindex);
    if g == ALL_HOSTS {
        mc.entry(g).or_insert_with(|| Mc::new(ifindex, g, 0, EXCLUDE));
    }
    if let Some(m) = mc.get_mut(&g) {
        m.users += 1;
        let _ = add_src(ifindex, g, mode, &[], false);
        return;
    }
    let mut m = Mc::new(ifindex, g, crate::addrconf::next_seq(), mode);
    let k = ifc_of(ifindex);
    let mut event = false;
    if let Some(i) = k {
        let f = &mut IGMP.get().ifc[i];
        let qrv = f.qrv;
        if let Some(mut old) = f.tomb.remove(&g) {
            f.dirty.insert(g);
            if m.sfmode == INCLUDE {
                core::mem::swap(&mut m.tomb, &mut old.tomb);
                core::mem::swap(&mut m.sources, &mut old.sources);
                for s in m.sources.iter_mut() {
                    s.crcount = qrv;
                }
            } else {
                m.crcount = qrv;
            }
        }
        // igmp_group_added: v1 / v2 のあいだはすぐと、のこり 1 回を組のタイマーで。v3 なら変わりの報告 (新しい
        // INCLUDE の組はモードの変わりを報告しない)
        m.unsolicit = QRV;
        let now = ms();
        if f.version(now) < 3 {
            m.timer = Some(now + DELAY_MS);
            f.due(now + DELAY_MS);
        } else {
            if m.sfmode == EXCLUDE {
                m.crcount = qrv;
            }
            event = true;
        }
    }
    mc.insert(g, m);
    crate::netlink::mc4_notify(ifindex, g, true);
    if let (Some(i), true) = (k, event) {
        ifc_event(i, g);
    }
    if ifindex == crate::netlink::ETH_INDEX {
        crate::net::rx_mode_sync();
    }
}

/// ソケットが組を出る (__ip_mc_dec_group): 送り元は先に del_src で外してある。組がなくなれば (__igmp_group_dropped)、
/// v1 のあいだはなにもせず、v2 のあいだはさいごに報告していれば離れる知らせを、v3 なら報告の記録を残す
/// (igmpv3_add_delrec: INCLUDE なら送り元と tomb も)
pub fn dec(ifindex: i32, g: u32) {
    let Some(m) = find(ifindex, g) else { return };
    m.users -= 1;
    if m.users > 0 || g == ALL_HOSTS {
        return;
    }
    let Some(mut m) = at(ifindex).remove(&g) else { return };
    if let Some(k) = ifc_of(ifindex) {
        let f = &mut IGMP.get().ifc[k];
        let qrv = f.qrv;
        match f.version(ms()) {
            1 => {}
            2 => {
                if m.reporter {
                    f.now.push((V2_LEAVE, g));
                }
            }
            _ => {
                let mut d = Mc { crcount: qrv, sfcount: [0, 0], seq: crate::addrconf::next_seq(), sources: Vec::new(), tomb: Vec::new(), timer: None, ..m };
                if d.sfmode == INCLUDE {
                    d.tomb = core::mem::take(&mut m.tomb);
                    d.sources = core::mem::take(&mut m.sources);
                    for s in d.sources.iter_mut() {
                        s.crcount = qrv;
                    }
                }
                f.tomb.insert(g, d);
                ifc_event(k, g);
            }
        }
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
fn set_state(m: &mut Mc, qrv: u8) -> usize {
    let c = m.sfcount;
    let mut rv = 0;
    for s in m.sources.iter_mut() {
        let new_in = is_in_now(c, s);
        if new_in && !s.oldin {
            m.tomb.retain(|d| d.addr != s.addr);
            s.crcount = qrv;
            rv += 1;
        } else if !new_in && s.oldin {
            s.crcount = 0;
            match m.tomb.iter_mut().find(|d| d.addr == s.addr) {
                Some(d) => d.crcount = qrv,
                None => m.tomb.insert(0, Sf { addr: s.addr, count: s.count, oldin: s.oldin, crcount: qrv, gsresp: false }),
            }
            rv += 1;
        }
    }
    rv
}

/// モードが変わった: モードの変わりを報告しなおす (送り元の報告ののこりは消す)
fn mode_changed(m: &mut Mc, qrv: u8) {
    m.crcount = qrv;
    for s in m.sources.iter_mut() {
        s.crcount = 0;
    }
}

/// 組に送り元を足す (ip_mc_add_src): delta でなければソケットのモードの数も。モードが変わるか、受ける送り元が
/// 変わったら報告
pub fn add_src(ifindex: i32, g: u32, mode: usize, srcs: &[u32], delta: bool) -> Result<(), i64> {
    let qrv = qrv(ifindex);
    let Some(m) = find(ifindex, g) else { return Err(-3) };
    mark_state(m);
    let isexclude = m.sfmode == EXCLUDE;
    if !delta {
        m.sfcount[mode] += 1;
    }
    for &a in srcs {
        match m.sources.iter_mut().find(|s| s.addr == a) {
            Some(s) => s.count[mode] += 1,
            None => {
                let mut s = Sf { addr: a, count: [0, 0], oldin: false, crcount: 0, gsresp: false };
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
        mode_changed(m, qrv);
        true
    } else {
        set_state(m, qrv) > 0
    };
    if event && let Some(i) = ifc_of(ifindex) {
        ifc_event(i, g);
    }
    Ok(())
}

/// 組から送り元を外す (ip_mc_del_src): delta でなければソケットのモードの数も。だれもしぼらなくなった送り元は、前に
/// 受けていたなら tomb へ (BLOCK の報告)。EXCLUDE のソケットがいなくなれば INCLUDE に
pub fn del_src(ifindex: i32, g: u32, mode: usize, srcs: &[u32], delta: bool) -> Result<(), i64> {
    let qrv = qrv(ifindex);
    let Some(m) = find(ifindex, g) else { return Err(-3) };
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
                s.crcount = qrv;
                m.tomb.insert(0, s);
                changerec = true;
            }
        }
    }
    let event = if m.sfmode == EXCLUDE && m.sfcount[EXCLUDE] == 0 && m.sfcount[INCLUDE] != 0 {
        m.sfmode = INCLUDE;
        mode_changed(m, qrv);
        true
    } else {
        set_state(m, qrv) > 0 || changerec
    };
    if event && let Some(i) = ifc_of(ifindex) {
        ifc_event(i, g);
    }
    Ok(())
}

/// 組 g が変わったので報告を始める (igmp_ifc_event): robustness の回数と、すぐのタイマー。v1 / v2 のルーターがいるあいだは
/// 出さない
fn ifc_event(i: usize, g: u32) {
    let f = &mut IGMP.get().ifc[i];
    f.dirty.insert(g);
    let now = ms();
    if f.version(now) < 3 {
        return;
    }
    f.count = f.qrv;
    f.timer = Some(now + DELAY_MS);
}

/// 送り元 s を記録 typ に入れるか (is_in)
/// (問い合わせの答えは、送り元の問い合わせならたずねられたものだけ: gsquery と sf_gsresp)
fn is_in(m: &Mc, s: &Sf, typ: u8, gdel: bool, sdel: bool) -> bool {
    let (sfmode, sfcount) = (m.sfmode, m.sfcount);
    match typ {
        IS_IN | IS_EX => {
            if gdel || sdel || (m.gsquery && !s.gsresp) {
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
/// (送り元のない MODE_IS_INCLUDE は「入っていない」なので、答えても出さない: Linux 7.4)。問い合わせの答えは送り元の
/// 問い合わせの印 (sf_gsresp と gsquery) を消す
fn add_grec(out: &mut Vec<Rec>, m: &mut Mc, typ: u8, gdel: bool, sdel: bool) {
    if m.group == ALL_HOSTS {
        return;
    }
    let isquery = typ == IS_IN || typ == IS_EX;
    let change = typ == ALLOW || typ == BLOCK;
    let (sfmode, crcount) = (m.sfmode, m.crcount);
    let mut list = core::mem::take(if sdel { &mut m.tomb } else { &mut m.sources });
    let mut srcs = Vec::new();
    let mut i = 0;
    while i < list.len() {
        if !is_in(m, &list[i], typ, gdel, sdel) {
            i += 1;
            continue;
        }
        let skip = ((gdel && sfmode == EXCLUDE) || (!gdel && crcount != 0)) && change && list[i].crcount != 0;
        if !skip {
            if isquery {
                list[i].gsresp = false;
            }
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
    *(if sdel { &mut m.tomb } else { &mut m.sources }) = list;
    if isquery {
        m.gsquery = false;
    }
    if srcs.is_empty() && (change || typ == IS_IN || (crcount == 0 && !isquery)) {
        return;
    }
    out.push((typ, m.group, srcs));
}

/// 変わったものの報告の記録 (igmpv3_send_cr): なくなった組 (INCLUDE なら送り元の BLOCK、EXCLUDE なら TO_IN) と、
/// 口の組の送り元の変わり (ALLOW と BLOCK) とモードの変わり (TO_EX / TO_IN)。どちらも新しいものから。口の組は、変わったもの
/// だけを見る
fn send_cr(ifindex: i32, f: &mut Ifc) -> Vec<Rec> {
    let mut out = Vec::new();
    let mut gone: Vec<(core::cmp::Reverse<u64>, u32)> = f.tomb.iter().map(|(&g, m)| (core::cmp::Reverse(m.seq), g)).collect();
    crate::sort::heap(&mut gone);
    for (_, g) in gone {
        let Some(m) = f.tomb.get_mut(&g) else { continue };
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
            f.tomb.remove(&g);
        }
    }
    let dirty = core::mem::take(&mut f.dirty);
    let mut v: Vec<&'static mut Mc> = dirty.iter().filter_map(|&g| at(ifindex).get_mut(&g)).collect();
    v.sort_by_key(|m| core::cmp::Reverse(m.seq));
    for m in v {
        let (t, dt) = if m.sfcount[EXCLUDE] != 0 { (BLOCK, ALLOW) } else { (ALLOW, BLOCK) };
        add_grec(&mut out, m, t, false, false);
        add_grec(&mut out, m, dt, false, true);
        if m.crcount != 0 {
            add_grec(&mut out, m, if m.sfmode == EXCLUDE { TO_EX } else { TO_IN }, false, false);
            m.crcount -= 1;
        }
        if m.crcount != 0 || m.sources.iter().chain(&m.tomb).any(|s| s.crcount != 0) {
            f.dirty.insert(m.group);
        }
    }
    out
}

/// IPv4 の頭のチェックサム、IGMP のチェックサム
fn csum(b: &[u8]) -> [u8; 2] {
    crate::nfhook::csum_fold(crate::nfhook::csum_add(0, b)).to_be_bytes()
}

/// IGMP のメッセージ (チェックサムはここで) を dst へ送るフレーム: TTL 1、TOS 0xc0、DF (id 0)、Router Alert つき
/// (igmpv3_newpack と igmp_send_report)
fn ip_frame(mac: [u8; 6], src: u32, dst: u32, mut igmp: Vec<u8>) -> Vec<u8> {
    let s = csum(&igmp);
    igmp[2..4].copy_from_slice(&s);
    let tot = (24 + igmp.len()) as u16;
    let mut ip = alloc::vec![0x46, 0xc0];
    ip.extend_from_slice(&tot.to_be_bytes());
    ip.extend_from_slice(&[0, 0, 0x40, 0, 1, 2, 0, 0]);
    ip.extend_from_slice(&src.to_be_bytes());
    ip.extend_from_slice(&dst.to_be_bytes());
    ip.extend_from_slice(&[0x94, 4, 0, 0]);
    let s = csum(&ip);
    ip[10..12].copy_from_slice(&s);
    let mut f = Vec::with_capacity(14 + tot as usize);
    f.extend_from_slice(&mac_of(dst));
    f.extend_from_slice(&mac);
    f.extend_from_slice(&[8, 0]);
    f.extend_from_slice(&ip);
    f.extend_from_slice(&igmp);
    f
}

/// IGMPv3 の報告のフレーム (224.0.0.22 へ)
fn report_frame(mac: [u8; 6], src: u32, recs: &[Rec]) -> Vec<u8> {
    let mut igmp = alloc::vec![V3_REPORT, 0, 0, 0, 0, 0];
    igmp.extend_from_slice(&(recs.len() as u16).to_be_bytes());
    for (t, g, srcs) in recs {
        igmp.extend_from_slice(&[*t, 0]);
        igmp.extend_from_slice(&(srcs.len() as u16).to_be_bytes());
        igmp.extend_from_slice(&g.to_be_bytes());
        for s in srcs {
            igmp.extend_from_slice(&s.to_be_bytes());
        }
    }
    ip_frame(mac, src, ALL_REPORTERS, igmp)
}

/// v1 / v2 の報告 (組あて) と v2 の離れる知らせ (224.0.0.2 へ) のフレーム (igmp_send_report)
fn old_frame(mac: [u8; 6], src: u32, typ: u8, g: u32) -> Vec<u8> {
    let mut igmp = alloc::vec![typ, 0, 0, 0];
    igmp.extend_from_slice(&g.to_be_bytes());
    ip_frame(mac, src, if typ == V2_LEAVE { ALL_ROUTERS } else { g }, igmp)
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
    let f = &mut IGMP.get().ifc[!lo as usize];
    let (ver, uri) = (f.version(now), f.uri(now) as u64);
    // v2 の離れる知らせ
    for (t, g) in core::mem::take(&mut f.now) {
        out.push(old_frame(mac, src, t, g));
    }
    // igmp_ifc_timer_expire: 送って、のこりの回数があればでたらめな間をあけてもう一度
    if f.timer.is_some_and(|t| now >= t) {
        let recs = send_cr(ifindex, f);
        out.extend(frames(mac, src, recs, mtu));
        if f.count > 0 {
            f.count -= 1;
            f.timer = Some(now + below(uri) + DELAY_MS);
        } else {
            f.timer = None;
        }
    }
    // igmp_gq_timer_expire: 組みなの答えを 1 つの報告に (組ごとに、EXCLUDE のソケットがあれば MODE_IS_EXCLUDE)
    if f.gq.is_some_and(|t| now >= t) {
        f.gq = None;
        let mut recs = Vec::new();
        for m in groups(ifindex) {
            add_grec(&mut recs, m, if m.sfcount[EXCLUDE] != 0 { IS_EX } else { IS_IN }, false, false);
        }
        out.extend(frames(mac, src, recs, mtu));
    }
    // igmp_timer_expire: 組のタイマー。v1 / v2 の入ったときの報告ののこりがあればもう一度。ルーターの版の報告を
    if f.soon.is_none_or(|t| now < t) {
        return out;
    }
    f.soon = None;
    for m in groups(ifindex) {
        let Some(t) = m.timer else { continue };
        if now < t {
            f.due(t);
            continue;
        }
        m.timer = None;
        if m.unsolicit > 0 {
            m.unsolicit -= 1;
            if m.unsolicit > 0 {
                let t = now + below(uri) + DELAY_MS;
                m.timer = Some(t);
                f.due(t);
            }
        }
        m.reporter = true;
        match ver {
            1 => out.push(old_frame(mac, src, V1_REPORT, m.group)),
            2 => out.push(old_frame(mac, src, V2_REPORT, m.group)),
            _ => {
                let mut recs = Vec::new();
                add_grec(&mut recs, m, if m.sfcount[EXCLUDE] != 0 { IS_EX } else { IS_IN }, false, false);
                out.extend(frames(mac, src, recs, mtu));
            }
        }
    }
    out
}

/// /proc/net/igmp の口の Querier (V1、V2、V3) と組ごとの users、タイマーののこり (1/100 秒)、reporter (新しい
/// ものが先で、224.0.0.1 は終わり)
pub fn proc_rows(ifindex: i32) -> (&'static str, Vec<(u32, u32, Option<u64>, bool)>) {
    let now = ms();
    let ver = ifc_of(ifindex).map_or(3, |i| IGMP.get().ifc[i].version(now));
    let mut v: Vec<(u32, u32, Option<u64>, bool)> =
        groups(ifindex).iter().map(|m| (m.group, m.users, m.timer.map(|t| t.saturating_sub(now) / 10), m.reporter)).collect();
    if !v.iter().any(|x| x.0 == ALL_HOSTS) {
        v.push((ALL_HOSTS, 1, None, false));
    }
    (["V1", "V2", "V3"][ver as usize - 1], v)
}

/// 送り元の問い合わせの送り元に印をつける (igmp_marksources と igmp_xmarksources): 答えるなら true。EXCLUDE の組は
/// たずねた送り元がみなしぼられていれば答えず (組の答えにする)、INCLUDE の組はたずねた送り元のうち受けるものに印
fn mark_sources(m: &mut Mc, srcs: &[u32]) -> bool {
    let mut scount = 0;
    if m.sfmode == EXCLUDE {
        for s in m.sources.iter() {
            if scount == srcs.len() {
                break;
            }
            for &a in srcs {
                if s.count[INCLUDE] != 0 || m.sfcount[EXCLUDE] != s.count[EXCLUDE] {
                    break;
                }
                if a == s.addr {
                    scount += 1;
                    break;
                }
            }
        }
        m.gsquery = false;
        return scount != srcs.len();
    }
    for s in m.sources.iter_mut() {
        if scount == srcs.len() {
            break;
        }
        if srcs.contains(&s.addr) {
            s.gsresp = true;
            scount += 1;
        }
    }
    m.gsquery = scount != 0;
    m.gsquery
}

/// 組のタイマーを max までに (igmp_mod_timer): 動いていて、それより早く終わるならそのまま
fn mod_timer(f: &mut Ifc, m: &mut Mc, now: u64, max: u64) {
    m.unsolicit = 0;
    if m.timer.is_some_and(|t| t.saturating_sub(now) < max) {
        return;
    }
    let t = now + below(max) + DELAY_MS;
    m.timer = Some(t);
    f.due(t);
}

/// 口に来た IGMP (IPv4 の頭から。決まりを通ったもの。eth0 から来たものと、自分で送って折りかえしたもの): 問い合わせ
/// (igmp_heard_query)。マルチキャストあてなら口が入っている組あてのものだけ (ip_check_mc_rcu)
pub fn rx(ifindex: i32, ip: &[u8]) {
    let Some(k) = ifc_of(ifindex) else { return };
    if ip.len() < 20 {
        return;
    }
    let ihl = (ip[0] & 15) as usize * 4;
    let tot = u16::from_be_bytes([ip[2], ip[3]]) as usize;
    if ip[9] != 2 || tot > ip.len() || tot < ihl + 8 {
        return;
    }
    let dst = u32::from_be_bytes([ip[16], ip[17], ip[18], ip[19]]);
    if is_multicast(dst) && !has(ifindex, dst) {
        return;
    }
    let q = &ip[ihl..tot];
    if q[0] != 0x11 || csum(q) != [0, 0] {
        return;
    }
    let now = ms();
    let f = &mut IGMP.get().ifc[k];
    let len = q.len();
    let mut group = u32::from_be_bytes([q[4], q[5], q[6], q[7]]);
    // 3 ビットの指数の形 (igmpv3_mrt と igmpv3_qqi)
    let decode = |c: u8| -> u64 {
        let c = c as u64;
        if c < 128 { c } else { ((c & 0xf) | 0x10) << (((c >> 4) & 7) + 3) }
    };
    let mut srcs: Vec<u32> = Vec::new();
    let mut mark = false;
    let max;
    if len == 8 {
        // v1 (code 0) / v2 のルーター: 変わりの報告と、なくなった組と送り元の記録をやめる
        let seen = now + f.qrv as u64 * f.qi + f.qri;
        if q[1] == 0 {
            max = QRI_MS;
            f.v1_seen = seen;
            group = 0;
        } else {
            max = q[1] as u64 * 100;
            f.v2_seen = seen;
        }
        f.count = 0;
        f.timer = None;
        f.tomb.clear();
        for m in groups(ifindex) {
            m.tomb.clear();
        }
    } else if len < 12 {
        return;
    } else if f.version(now) == 1 {
        max = QRI_MS;
        group = 0;
    } else if f.version(now) == 2 {
        max = (decode(q[1]) * 100).max(1);
    } else {
        let n = u16::from_be_bytes([q[10], q[11]]) as usize;
        if len < 12 + 4 * n {
            return;
        }
        srcs = (0..n).map(|i| u32::from_be_bytes(q[12 + 4 * i..16 + 4 * i].try_into().unwrap())).collect();
        max = (decode(q[1]) * 100).max(1);
        f.maxdelay = max;
        // RFC 3376 の 4.1.6 と 4.1.7: 0 ならきまりのもの。8.3: Query Response Interval は Query Interval より短く
        f.qrv = if q[8] & 7 != 0 { q[8] & 7 } else { QRV };
        f.qi = if decode(q[9]) != 0 { decode(q[9]) * 1000 } else { QI_MS };
        if f.qri >= f.qi {
            f.qri = (f.qi / 1000).saturating_sub(1) * 1000;
        }
        if group == 0 {
            // igmp_gq_start_timer: 送り元つきは捨てる。動いているタイマーのほうが早ければそのまま
            if n == 0 {
                let exp = now + below(f.maxdelay) + DELAY_MS;
                if !f.gq.is_some_and(|t| exp >= t) {
                    f.gq = Some(exp);
                }
            }
            return;
        }
        mark = n != 0;
    }
    for m in groups(ifindex) {
        if (group != 0 && group != m.group) || m.group == ALL_HOSTS {
            continue;
        }
        m.gsquery = if m.timer.is_some() { m.gsquery && mark } else { mark };
        let changed = !m.gsquery || mark_sources(m, &srcs);
        if changed {
            mod_timer(f, m, now, max);
        }
    }
}
