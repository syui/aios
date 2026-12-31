// IPv6 のマルチキャストの組の送り元のしぼりと MLDv2 (Linux の net/ipv6/mcast.c)
//
// 口の組 (idev->mc_list) のうち、いつもある組 (ff01::1 と ff02::1、eth0 の番地ごとの solicited-node: addrconf.rs が
// 番地から数える) は EXCLUDE で入っているものとして数える。ソケットが入れた組 (ipv6_dev_mc_inc / dec) はここで users
// と送り元のしぼり (ip6_mc_add_src / ip6_mc_del_src: igmp.rs と同じ決まり。組の EXCLUDE の数には、いつもある組の数を
// 足す) を持つ。組が口にできる・なくなる (netlink の mc6_sync がくらべて changed を呼ぶ) と、link-local より狭いもの
// (ff01::) と ff02::1 (MAF_NOREPORT) のほかは報告する: できた EXCLUDE の組は CHANGE_TO_EXCLUDE (4) を、なくなった組
// は口の tomb に残して EXCLUDE なら CHANGE_TO_INCLUDE (3)、INCLUDE なら残っていた送り元の BLOCK_OLD_SOURCES (6) を
// (igmp6_group_added / igmp6_group_dropped と mld_add_delrec)。送り元の変わりは ALLOW_NEW_SOURCES (5) / BLOCK を
//
// 報告 (mld_ifc_event と mld_send_cr): 口 (lo と eth0) ごとに、robustness (QRV) 回、8 ms (jiffies + 2) と 0〜1 秒
// (mld_v2_unsolicited_report_interval) あとに (IGMPv3 とちがって、タイマーは QRV 回で止まる: mld_ifc_work)。続けて
// 変わったものは 1 つの報告に。lo の報告も出す (送り元は lo に link-local がないので ::。出したものは lo で受けて
// 捨てる)。報告は ff02::16 へ、hop limit 1、Router Alert つき、送り元は link-local (DAD のとちゅうなら ::)
//
// 問い合わせ (__mld_query_work: 130、link-local から、hop limit 1、Router Alert の MLD つき): 24 バイトのものは
// MLDv1 のルーター。QRV * QI + QRI のあいだは MLDv1 で (組ができると MLDv1 の報告をすぐと 10 秒までにもう 1 度、
// なくなると最後に報告していれば ff02::2 へ離れる知らせ。変わりの報告はしない)。MLDv2 のものは QRV (0 ならそのまま、
// 2 より小さければ 2)、QQIC、Maximum Response Delay を口ごとに覚え、組みなへのものは 1 つの報告に組みなを
// (mld_gq_work)、組へのものは組のタイマーで (igmp6_group_queried と mld_mca_work)、EXCLUDE のソケットがあれば
// MODE_IS_EXCLUDE (2)、なければ MODE_IS_INCLUDE (1) で答える。送り元つきのものは INCLUDE の組ならたずねられた
// 送り元のうち受けるものだけ、EXCLUDE の組はみなしぼっていれば答えない (mld_marksources)
use crate::cell::Bkl;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

/// MCAST_EXCLUDE と MCAST_INCLUDE (sfcount と送り元の count の番号)
pub const EXCLUDE: usize = 0;
pub const INCLUDE: usize = 1;
/// net.ipv6.mld_qrv (口の mc_qrv のはじめ)
const QRV: u8 = 2;
/// mldv2_unsolicited_report_interval と mldv1_unsolicited_report_interval
const URI_MS: u64 = 1000;
const V1_URI_MS: u64 = 10_000;
/// MLD_QI_DEFAULT と MLD_QRI_DEFAULT
const QI_MS: u64 = 125_000;
const QRI_MS: u64 = 10_000;
/// タイマーの「jiffies + 2」(Linux の HZ 250 で 8 ms。続けて入った組を 1 つの報告にまとめる)
const DELAY_MS: u64 = 8;
/// MLDv1 の報告と離れる知らせ (ICMPV6_MGM_REPORT と ICMPV6_MGM_REDUCTION)
const V1_REPORT: u8 = 131;
const V1_DONE: u8 = 132;
/// 記録の種類
const IS_IN: u8 = 1;
const IS_EX: u8 = 2;
const TO_IN: u8 = 3;
const TO_EX: u8 = 4;
const ALLOW: u8 = 5;
const BLOCK: u8 = 6;

/// 組の送り元 (ip6_sf_list)
struct Sf {
    addr: u128,
    /// しぼっているソケットの数 (EXCLUDE、INCLUDE)
    count: [u32; 2],
    /// 前に受けていたか (sf_markstate)
    oldin: bool,
    /// 報告ののこりの回数
    crcount: u8,
    /// 送り元の問い合わせでたずねられた (sf_gsresp)
    gsresp: bool,
}

/// 口の組 (ifmcaddr6)。なくなった組の記録 (mc_tomb) も同じ形
struct Mc {
    ifindex: i32,
    group: u128,
    /// ソケットの数 (0 なら、いつもある組の報告のためのものか、なくなって changed を待つもの)
    users: u32,
    /// 入った順 (報告の記録の順)
    seq: u64,
    sfmode: usize,
    /// ソケットのモードの数 (いつもある組の数は auto で足す)
    sfcount: [u32; 2],
    sources: Vec<Sf>,
    /// 受けなくなった送り元 (報告がのこっているもの)
    tomb: Vec<Sf>,
    /// モードの変わりの報告ののこりの回数
    crcount: u8,
    /// 問い合わせの答えの時刻 (mca_work と MAF_TIMER_RUNNING)
    timer: Option<u64>,
    /// 送り元の問い合わせの答えを待つ (MAF_GSQUERY)
    gsquery: bool,
    /// 最後に報告した (MAF_LAST_REPORTER: MLDv1 で離れる知らせを出す)
    reporter: bool,
}

impl Mc {
    fn new(ifindex: i32, group: u128, users: u32, seq: u64, sfmode: usize) -> Mc {
        let (sources, tomb) = (Vec::new(), Vec::new());
        Mc { ifindex, group, users, seq, sfmode, sfcount: [0, 0], sources, tomb, crcount: 0, timer: None, gsquery: false, reporter: false }
    }
}

/// 口 (lo と eth0) ごとの組。番地で引く: だれかが何万こ入っても、入る・出る・受けるかを見る手間は変わらない
static MC: Bkl<[BTreeMap<u128, Mc>; 2]> = Bkl::new([BTreeMap::new(), BTreeMap::new()]);

/// 口ごとの報告 (idev の mc_tomb、mc_ifc_count とそのタイマー) と問い合わせで覚えたもの
struct Ifc {
    /// なくなった組 (seq はなくなった順)
    tomb: BTreeMap<u128, Mc>,
    /// 変わりの報告がのこっているかもしれない組
    dirty: BTreeSet<u128>,
    /// 組のタイマーのうち、いちばん早いもの (これより前には、組を見て回らない)
    soon: Option<u64>,
    count: u8,
    timer: Option<u64>,
    /// mc_qrv と、ミリ秒の mc_qi、mc_qri、mc_maxdelay
    qrv: u8,
    qi: u64,
    qri: u64,
    maxdelay: u64,
    /// MLDv1 のルーターがいるとみなす終わりの時刻 (mc_v1_seen)
    v1_seen: u64,
    /// 組みなの問い合わせの答えの時刻 (mc_gq_work)
    gq: Option<u64>,
    /// すぐ送る MLDv1 の報告と離れる知らせ: (種類、組)
    now: Vec<(u8, u128)>,
}

const IFC: Ifc = Ifc { tomb: BTreeMap::new(), dirty: BTreeSet::new(), soon: None, count: 0, timer: None, qrv: QRV, qi: QI_MS, qri: QRI_MS, maxdelay: URI_MS, v1_seen: 0, gq: None, now: Vec::new() };

impl Ifc {
    /// MLDv1 のルーターがいるか (mld_in_v1_mode)
    fn v1(&self, now: u64) -> bool {
        self.v1_seen > now
    }

    /// unsolicited_report_interval
    fn uri(&self, now: u64) -> u64 {
        if self.v1(now) { V1_URI_MS } else { URI_MS }
    }

    /// t に組のタイマーがある
    fn due(&mut self, t: u64) {
        self.soon = Some(self.soon.map_or(t, |s| s.min(t)));
    }
}

struct Mld {
    /// lo と eth0
    ifc: [Ifc; 2],
}

static MLD: Bkl<Mld> = Bkl::new(Mld { ifc: [IFC, IFC] });

fn ms() -> u64 {
    crate::net::now().total_millis() as u64
}

fn ifc_of(ifindex: i32) -> Option<usize> {
    match ifindex {
        crate::netlink::LO_INDEX => Some(0),
        crate::netlink::ETH_INDEX => Some(1),
        _ => None,
    }
}

/// 口の robustness (mc_qrv)
fn qrv(ifindex: i32) -> u8 {
    ifc_of(ifindex).map_or(QRV, |i| MLD.get().ifc[i].qrv)
}

/// n より小さいでたらめな数 (get_random_u32_below)
fn below(n: u64) -> u64 {
    if n == 0 { 0 } else { crate::rand::u64() % n }
}

/// 報告する組か (MAF_NOREPORT でない: ff02::1 と、link-local より狭いものはのぞく)
pub fn reportable(g: u128) -> bool {
    g != crate::addrconf::ALL_NODES && (g >> 112) & 0xf >= 2
}

/// 組の EXCLUDE と INCLUDE の数 (いつもある組の数を EXCLUDE に足す)
fn counts(m: &Mc) -> [u32; 2] {
    [m.sfcount[EXCLUDE] + crate::addrconf::auto_users(m.ifindex, m.group), m.sfcount[INCLUDE]]
}

/// 口にある組か (なくなって changed を待つものでない)
fn live(m: &Mc) -> bool {
    m.users > 0 || crate::addrconf::auto_users(m.ifindex, m.group) > 0
}

/// 口の組の表
#[track_caller]
fn at(ifindex: i32) -> &'static mut BTreeMap<u128, Mc> {
    &mut MC.get()[(ifindex != crate::netlink::LO_INDEX) as usize]
}

/// 口の組 (新しいものが先)
fn groups(ifindex: i32) -> Vec<&'static mut Mc> {
    let mut v: Vec<&'static mut Mc> = at(ifindex).values_mut().filter(|x| live(x)).collect();
    v.sort_by_key(|x| core::cmp::Reverse(x.seq));
    v
}

fn find(ifindex: i32, g: u128) -> Option<&'static mut Mc> {
    at(ifindex).get_mut(&g)
}

/// 口の組の数
pub fn count(ifindex: i32) -> usize {
    at(ifindex).len()
}

/// ソケットが入れた組: (入った順、組、ソケットの数) (addrconf の mc_list に)
pub fn list(ifindex: i32) -> Vec<(u64, u128, u32)> {
    at(ifindex).values().filter(|x| x.users > 0).map(|x| (x.seq, x.group, x.users)).collect()
}

/// ソケットがその組に入れたか
pub fn has(ifindex: i32, g: u128) -> bool {
    find(ifindex, g).is_some_and(|x| x.users > 0)
}

/// 口の組の送り元 (/proc/net/mcfilter6: 組 (新しいものが先)、送り元、EXCLUDE と INCLUDE の数)
pub fn sources(ifindex: i32) -> Vec<(u128, u128, [u32; 2])> {
    groups(ifindex).iter().flat_map(|m| m.sources.iter().map(|s| (m.group, s.addr, s.count))).collect()
}

/// 口がその組の、その送り元からのものを受けるか (ipv6_chk_mcast_addr: 送り元が :: なら入っていればよい)
pub fn accepts(ifindex: i32, g: u128, src: u128) -> bool {
    if !crate::addrconf::mc_has(ifindex, g) {
        return false;
    }
    let Some(m) = find(ifindex, g) else { return true };
    if src == 0 {
        return true;
    }
    let c = counts(m);
    match m.sources.iter().find(|s| s.addr == src) {
        Some(s) => s.count[INCLUDE] != 0 || s.count[EXCLUDE] != c[EXCLUDE],
        None => c[EXCLUDE] != 0,
    }
}

/// ソケットが組に入る (__ipv6_dev_mc_inc): あればソケットのモードを足し、なければ組を作る (いつもある組なら
/// EXCLUDE)。口に組ができたときの報告は changed で
pub fn inc(ifindex: i32, g: u128, mode: usize) {
    if let Some(m) = find(ifindex, g) {
        m.users += 1;
        let _ = add_src(ifindex, g, mode, &[], false);
        return;
    }
    let sfmode = if crate::addrconf::auto_users(ifindex, g) > 0 { EXCLUDE } else { mode };
    let seq = crate::addrconf::next_seq();
    let mut m = Mc::new(ifindex, g, 1, seq, sfmode);
    m.sfcount[mode] = 1;
    at(ifindex).insert(g, m);
}

/// 報告するものも問い合わせの答えも覚えていない (いつもある組の Mc はいらない)
fn quiet(m: &Mc) -> bool {
    m.crcount == 0 && m.sources.is_empty() && m.tomb.is_empty() && m.timer.is_none() && !m.reporter
}

/// ソケットが組を出る (__ipv6_dev_mc_dec): 送り元は先に del_src で外してある。口から組がなくなれば、changed が報告の
/// 記録を残すまでとっておく
pub fn dec(ifindex: i32, g: u128) {
    let Some(m) = find(ifindex, g).filter(|x| x.users > 0) else { return };
    m.users -= 1;
    // いつもある組のままで、報告するものがのこっていなければいらない
    if m.users == 0 && crate::addrconf::auto_users(ifindex, g) > 0 && quiet(m) {
        at(ifindex).remove(&g);
    }
}

/// 口に組ができた・なくなった (netlink の mc6_sync から: igmp6_group_added と mld_del_delrec、igmp6_group_dropped と
/// igmp6_leave_group)。できた組は、前になくした組の記録を引きつぎ (INCLUDE なら送り元と tomb も)、EXCLUDE ならモードの
/// 変わりを報告する。なくなった組は記録を残す (INCLUDE なら送り元と tomb も)。MLDv1 のルーターがいるあいだは、できた
/// 組は MLDv1 の報告をすぐと 10 秒までにもう 1 度 (igmp6_join_group)、なくなった組は最後に報告していれば離れる知らせ
pub fn changed(ifindex: i32, g: u128, joined: bool) {
    let mc = at(ifindex);
    let k = ifc_of(ifindex).filter(|_| reportable(g) && (ifindex != crate::netlink::ETH_INDEX || crate::addrconf::mld_src().is_some()));
    let now = ms();
    if !joined {
        let old = if mc.get(&g).is_some_and(|x| x.users == 0) { mc.remove(&g) } else { None };
        let Some(k) = k else { return };
        let f = &mut MLD.get().ifc[k];
        let m = old.unwrap_or(Mc::new(ifindex, g, 0, 0, EXCLUDE));
        if f.v1(now) {
            if m.reporter {
                f.now.push((V1_DONE, g));
            }
            return;
        }
        let mut d = Mc::new(ifindex, g, 0, crate::addrconf::next_seq(), m.sfmode);
        d.crcount = f.qrv;
        if d.sfmode == INCLUDE {
            d.tomb = m.tomb;
            d.sources = m.sources;
            for s in d.sources.iter_mut() {
                s.crcount = f.qrv;
            }
        }
        f.tomb.insert(g, d);
        ifc_event(k, g);
        return;
    }
    let Some(k) = k else { return };
    let m = mc.entry(g).or_insert_with(|| Mc::new(ifindex, g, 0, crate::addrconf::next_seq(), EXCLUDE));
    let f = &mut MLD.get().ifc[k];
    if let Some(mut old) = f.tomb.remove(&g) {
        if m.sfmode == INCLUDE {
            f.dirty.insert(g);
            core::mem::swap(&mut m.tomb, &mut old.tomb);
            core::mem::swap(&mut m.sources, &mut old.sources);
            for s in m.sources.iter_mut() {
                s.crcount = f.qrv;
            }
        }
    }
    if f.v1(now) {
        f.now.push((V1_REPORT, g));
        let mut delay = m.timer.map_or(V1_URI_MS, |t| t.saturating_sub(now));
        if delay >= V1_URI_MS {
            delay = below(V1_URI_MS);
        }
        m.timer = Some(now + delay);
        f.due(now + delay);
        m.reporter = true;
        return;
    }
    // 新しい INCLUDE の組はモードの変わりを報告しない
    if m.sfmode == EXCLUDE {
        m.crcount = f.qrv;
    }
    ifc_event(k, g);
}

/// 口の IPv6 が (また) はじまった: ソケットの入っている組をみな報告する (ipv6_mc_up)
pub fn rejoin(ifindex: i32) {
    for (_, g, _) in list(ifindex) {
        changed(ifindex, g, true);
    }
}

/// 送り元をいまの状態で受けているか (sf_markstate / sf_setstate の new_in)
fn is_in_now(sfcount: [u32; 2], s: &Sf) -> bool {
    if sfcount[EXCLUDE] != 0 { sfcount[EXCLUDE] == s.count[EXCLUDE] && s.count[INCLUDE] == 0 } else { s.count[INCLUDE] != 0 }
}

fn mark_state(m: &mut Mc) {
    let c = counts(m);
    for s in m.sources.iter_mut() {
        s.oldin = is_in_now(c, s);
    }
}

/// 受けるかが変わった送り元に報告ののこりを決める (sf_setstate): 受けるようになったものは tomb から出し、受けなく
/// なったものは tomb に。変わった数を返す
fn set_state(m: &mut Mc, qrv: u8) -> usize {
    let c = counts(m);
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

/// 組に送り元を足す (ip6_mc_add_src): delta でなければソケットのモードの数も。モードが変わるか、受ける送り元が
/// 変わったら報告。口に組がなければ ESRCH
pub fn add_src(ifindex: i32, g: u128, mode: usize, srcs: &[u128], delta: bool) -> Result<(), i64> {
    let qrv = qrv(ifindex);
    let Some(m) = find(ifindex, g).filter(|m| live(m)) else { return Err(-3) };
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
    let c = counts(m);
    let event = if isexclude != (c[EXCLUDE] != 0) {
        if c[EXCLUDE] != 0 {
            m.sfmode = EXCLUDE;
        } else if c[INCLUDE] != 0 {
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

/// 組から送り元を外す (ip6_mc_del_src): delta でなければソケットのモードの数も。だれもしぼらなくなった送り元は、前に
/// 受けていたなら tomb へ (BLOCK の報告)。EXCLUDE のソケットがいなくなれば INCLUDE に
pub fn del_src(ifindex: i32, g: u128, mode: usize, srcs: &[u128], delta: bool) -> Result<(), i64> {
    let qrv = qrv(ifindex);
    let Some(m) = find(ifindex, g).filter(|m| live(m)) else { return Err(-3) };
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
            if s.oldin && reportable(g) {
                s.crcount = qrv;
                m.tomb.insert(0, s);
                changerec = true;
            }
        }
    }
    let c = counts(m);
    let event = if m.sfmode == EXCLUDE && c[EXCLUDE] == 0 && c[INCLUDE] != 0 {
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

/// 組 g が変わったので報告を始める (mld_ifc_event): robustness の回数と、8 ms のタイマー。MLDv1 のルーターがいるあいだは
/// しない
fn ifc_event(i: usize, g: u128) {
    let f = &mut MLD.get().ifc[i];
    f.dirty.insert(g);
    let now = ms();
    if f.v1(now) {
        return;
    }
    f.count = f.qrv;
    f.timer = Some(now + DELAY_MS);
}

/// 送り元 s を記録 typ に入れるか (is_in)
/// (問い合わせの答えは、送り元の問い合わせならたずねられたものだけ: gsquery と sf_gsresp)
fn is_in(sfmode: usize, sfcount: [u32; 2], gsquery: bool, s: &Sf, typ: u8, gdel: bool, sdel: bool) -> bool {
    match typ {
        IS_IN | IS_EX => {
            if gdel || sdel || (gsquery && !s.gsresp) {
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
type Rec = (u8, u128, Vec<u128>);

/// 組の記録を 1 つ (add_grec): 送り元の表 (sdel なら tomb) から入れるものを選ぶ。ALLOW と BLOCK は送り元の報告の
/// のこりを減らし (なくなった組と送り元のものは 0 で消す)、モードの変わりを報告するあいだは送り元の変わりを報告しない
/// (RFC 3810 の 6.1)。送り元がなければ ALLOW と BLOCK は出さず、ほかはモードの変わりか問い合わせの答えのときだけ。
/// 問い合わせの答えは送り元の印と gsquery を消す
fn add_grec(out: &mut Vec<Rec>, m: &mut Mc, typ: u8, gdel: bool, sdel: bool) {
    if !reportable(m.group) {
        return;
    }
    let isquery = typ == IS_IN || typ == IS_EX;
    let change = typ == ALLOW || typ == BLOCK;
    let (sfmode, sfcount, crcount) = (m.sfmode, if gdel { m.sfcount } else { counts(m) }, m.crcount);
    let gsquery = m.gsquery;
    let list = if sdel { &mut m.tomb } else { &mut m.sources };
    let mut srcs = Vec::new();
    let mut i = 0;
    while i < list.len() {
        if !is_in(sfmode, sfcount, gsquery, &list[i], typ, gdel, sdel) {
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
    if isquery {
        m.gsquery = false;
    }
    if srcs.is_empty() && (change || typ == IS_IN || (crcount == 0 && !isquery)) {
        return;
    }
    out.push((typ, m.group, srcs));
}

/// 変わったものの報告の記録 (mld_send_cr): なくなった組 (INCLUDE なら送り元の BLOCK、EXCLUDE なら TO_IN) と、口の組の
/// 送り元の変わり (ALLOW と BLOCK) とモードの変わり (TO_EX / TO_IN)。どちらも新しいものから。口の組は、変わったものだけを見る
fn send_cr(ifindex: i32, f: &mut Ifc) -> Vec<Rec> {
    let mut out = Vec::new();
    let mut gone: Vec<(core::cmp::Reverse<u64>, u128)> = f.tomb.iter().map(|(&g, m)| (core::cmp::Reverse(m.seq), g)).collect();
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
    let mut v: Vec<&'static mut Mc> = dirty.iter().filter_map(|&g| at(ifindex).get_mut(&g)).filter(|m| live(m)).collect();
    v.sort_by_key(|m| core::cmp::Reverse(m.seq));
    let mut done = Vec::new();
    for m in v {
        let (t, dt) = if counts(m)[EXCLUDE] != 0 { (BLOCK, ALLOW) } else { (ALLOW, BLOCK) };
        add_grec(&mut out, m, t, false, false);
        add_grec(&mut out, m, dt, false, true);
        if m.crcount != 0 {
            add_grec(&mut out, m, if m.sfmode == EXCLUDE { TO_EX } else { TO_IN }, false, false);
            m.crcount -= 1;
        }
        if m.crcount != 0 || m.sources.iter().chain(&m.tomb).any(|s| s.crcount != 0) {
            f.dirty.insert(m.group);
        } else if m.users == 0 && quiet(m) {
            done.push(m.group);
        }
    }
    // いつもある組のための、報告し終わって問い合わせの答えも覚えていないものはいらない
    for g in done {
        at(ifindex).remove(&g);
    }
    out
}

/// MLD のフレーム (mld_newpack と igmp6_send): hop-by-hop (Router Alert の MLD と PadN) のあとに ICMPv6、hop limit 1
fn ip6_frame(mac: [u8; 6], src: u128, dst: u128, mut icmp: Vec<u8>) -> Vec<u8> {
    let sum = crate::addrconf::icmp6_sum(src, dst, &icmp);
    icmp[2..4].copy_from_slice(&sum.to_be_bytes());
    let mut f = Vec::with_capacity(62 + icmp.len());
    f.extend_from_slice(&[0x33, 0x33]);
    f.extend_from_slice(&(dst as u32).to_be_bytes());
    f.extend_from_slice(&mac);
    f.extend_from_slice(&[0x86, 0xdd, 0x60, 0, 0, 0]);
    f.extend_from_slice(&((8 + icmp.len()) as u16).to_be_bytes());
    f.extend_from_slice(&[0, 1]);
    f.extend_from_slice(&src.to_be_bytes());
    f.extend_from_slice(&dst.to_be_bytes());
    f.extend_from_slice(&[58, 0, 5, 2, 0, 0, 1, 0]);
    f.extend_from_slice(&icmp);
    f
}

/// MLDv2 の報告のフレーム (mld_sendpack: ff02::16 へ)
fn report_frame(mac: [u8; 6], src: u128, recs: &[Rec]) -> Vec<u8> {
    let mut icmp = alloc::vec![143, 0, 0, 0, 0, 0];
    icmp.extend_from_slice(&(recs.len() as u16).to_be_bytes());
    for (t, g, srcs) in recs {
        icmp.extend_from_slice(&[*t, 0]);
        icmp.extend_from_slice(&(srcs.len() as u16).to_be_bytes());
        icmp.extend_from_slice(&g.to_be_bytes());
        for s in srcs {
            icmp.extend_from_slice(&s.to_be_bytes());
        }
    }
    ip6_frame(mac, src, 0xff02u128 << 112 | 0x16, icmp)
}

/// MLDv1 の報告 (組へ) と離れる知らせ (ff02::2 へ) のフレーム (igmp6_send)
fn v1_frame(mac: [u8; 6], src: u128, typ: u8, g: u128) -> Vec<u8> {
    let dst = if typ == V1_DONE { 0xff02u128 << 112 | 2 } else { g };
    let mut icmp = alloc::vec![typ, 0, 0, 0, 0, 0, 0, 0];
    icmp.extend_from_slice(&g.to_be_bytes());
    ip6_frame(mac, src, dst, icmp)
}

/// 記録を MTU におさまる報告に分ける (mld_newpack: 頭は IPv6 の 40、hop-by-hop の 8、MLD の 8)
fn frames(mac: [u8; 6], src: u128, recs: Vec<Rec>, mtu: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut cur: Vec<Rec> = Vec::new();
    let mut size = 56;
    for r in recs {
        let n = 20 + 16 * r.2.len();
        if !cur.is_empty() && size + n > mtu {
            out.push(report_frame(mac, src, &cur));
            cur.clear();
            size = 56;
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
    let src = if lo {
        if !crate::addrconf::has_lo6(0) {
            return Vec::new();
        }
        0
    } else {
        let Some(a) = crate::addrconf::mld_src() else { return Vec::new() };
        a
    };
    let now = ms();
    let ifindex = if lo { crate::netlink::LO_INDEX } else { crate::netlink::ETH_INDEX };
    let mtu = if lo { 65536 } else { 1500 };
    let mut out = Vec::new();
    let f = &mut MLD.get().ifc[!lo as usize];
    let (v1, uri) = (f.v1(now), f.uri(now));
    // MLDv1 の報告と離れる知らせ
    for (t, g) in core::mem::take(&mut f.now) {
        out.push(v1_frame(mac, src, t, g));
    }
    // mld_ifc_work: 送って、のこりの回数があれば減らし、まだあればでたらめな間をあけてもう一度
    if f.timer.is_some_and(|t| now >= t) {
        let recs = send_cr(ifindex, f);
        out.extend(frames(mac, src, recs, mtu));
        f.timer = None;
        if f.count > 0 {
            f.count -= 1;
            if f.count > 0 {
                f.timer = Some(now + below(uri) + DELAY_MS);
            }
        }
    }
    // mld_gq_work: 組みなの答えを 1 つの報告に (組ごとに、EXCLUDE のソケットがあれば MODE_IS_EXCLUDE)
    if f.gq.is_some_and(|t| now >= t) {
        f.gq = None;
        let mut recs = Vec::new();
        for (_, grp, _) in crate::addrconf::mc_list_seq(ifindex).into_iter().rev() {
            if !reportable(grp) {
                continue;
            }
            match find(ifindex, grp) {
                Some(m) => {
                    let t = if counts(m)[EXCLUDE] != 0 { IS_EX } else { IS_IN };
                    add_grec(&mut recs, m, t, false, false);
                }
                None => recs.push((IS_EX, grp, Vec::new())),
            }
        }
        out.extend(frames(mac, src, recs, mtu));
    }
    // mld_mca_work: 組のタイマー。MLDv1 のルーターがいれば MLDv1 の報告を、いなければ MLDv2 の組の答えを
    if f.soon.is_none_or(|t| now < t) {
        return out;
    }
    f.soon = None;
    for m in at(ifindex).values_mut() {
        let Some(t) = m.timer else { continue };
        if now < t || !live(m) {
            f.due(t);
            continue;
        }
        m.timer = None;
        m.reporter = true;
        if v1 {
            out.push(v1_frame(mac, src, V1_REPORT, m.group));
        } else {
            let mut recs = Vec::new();
            let t = if counts(m)[EXCLUDE] != 0 { IS_EX } else { IS_IN };
            add_grec(&mut recs, m, t, false, false);
            out.extend(frames(mac, src, recs, mtu));
        }
    }
    out
}

/// /proc/net/igmp6 の組の flags のうち問い合わせのもの (MAF_TIMER_RUNNING 1、MAF_LAST_REPORTER 2、MAF_GSQUERY 0x10)
/// と、タイマーののこり (ミリ秒)
pub fn proc_flags(ifindex: i32, g: u128) -> (u32, u64) {
    let now = ms();
    match find(ifindex, g).filter(|x| live(x)) {
        Some(m) => {
            let fl = m.timer.is_some() as u32 | (m.reporter as u32) << 1 | (m.gsquery as u32) << 4;
            (fl, m.timer.map_or(0, |t| t.saturating_sub(now)))
        }
        None => (0, 0),
    }
}

/// 送り元の問い合わせの送り元に印をつける (mld_marksources と mld_xmarksources): 答えるなら true。EXCLUDE の組は
/// たずねた送り元がみなしぼられていれば答えず (組の答えにする)、INCLUDE の組はたずねた送り元のうち受けるものに印
fn mark_sources(m: &mut Mc, srcs: &[u128]) -> bool {
    let mut scount = 0;
    if m.sfmode == EXCLUDE {
        let ex = counts(m)[EXCLUDE];
        for s in m.sources.iter() {
            if scount == srcs.len() {
                break;
            }
            for &a in srcs {
                if s.count[INCLUDE] != 0 || ex != s.count[EXCLUDE] {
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

/// 組への問い合わせ (igmp6_group_queried): 答えのタイマーを resp までのでたらめな時刻に (動いていて、それより早く
/// 終わるならそのまま)。ff02::1 と link-local より狭いものは答えない
fn queried(f: &mut Ifc, m: &mut Mc, now: u64, resp: u64) {
    if !reportable(m.group) {
        return;
    }
    let mut delay = m.timer.map_or(resp, |t| t.saturating_sub(now));
    if delay >= resp {
        delay = below(resp);
    }
    m.timer = Some(now + delay);
    f.due(now + delay);
}

/// MLD の問い合わせ (IPv6 の頭から。eth0 から来たものと、自分で送って折りかえしたもの: __mld_query_work)。
/// マルチキャストあてなら口が入っている組あてのものだけ。送り元が link-local、hop limit 1、hop-by-hop に Router
/// Alert の MLD (0) のあるものだけ (RFC 3810 の 6.2)。24 バイトのものと MLDv1 のルーターがいるあいだは MLDv1 として
/// (組みなへのものも組ごとに。MLDv1 のものは MLDv1 のルーターがいるとみなす時刻をのばし、変わりの報告と、なくなった
/// 組と送り元の記録をやめる)、28 バイトからのものは MLDv2 として。Maximum Response Delay はミリ秒 (32768 からは
/// 指数の形)
pub fn query(ip: &[u8]) {
    let ifindex = crate::netlink::ETH_INDEX;
    if ip.len() < 48 || ip[6] != 0 || ip[7] != 1 {
        return;
    }
    let plen = u16::from_be_bytes([ip[4], ip[5]]) as usize;
    let off = 40 + (ip[41] as usize + 1) * 8;
    if ip[40] != 58 || ip.len() < 40 + plen || off + 24 > 40 + plen {
        return;
    }
    // hop-by-hop の Router Alert (5、長さ 2、MLD は 0)
    let (mut i, mut ra) = (42, false);
    while i + 1 < off {
        if ip[i] == 0 {
            i += 1;
            continue;
        }
        let n = ip[i + 1] as usize;
        if ip[i] == 5 && n == 2 && i + 4 <= off && ip[i + 2..i + 4] == [0, 0] {
            ra = true;
        }
        i += 2 + n;
    }
    let src = u128::from_be_bytes(ip[8..24].try_into().unwrap());
    let dst = u128::from_be_bytes(ip[24..40].try_into().unwrap());
    let q = &ip[off..40 + plen];
    if !ra || q[0] != 130 || !crate::addrconf::is_link_local(src) || crate::addrconf::icmp6_sum(src, dst, q) != 0 {
        return;
    }
    if dst >> 120 == 0xff && !crate::addrconf::mc_has(ifindex, dst) {
        return;
    }
    let group = u128::from_be_bytes(q[8..24].try_into().unwrap());
    if group != 0 && group >> 120 != 0xff {
        return;
    }
    let now = ms();
    let f = &mut MLD.get().ifc[1];
    let len = q.len();
    let code = u16::from_be_bytes([q[4], q[5]]) as u64;
    let mrd = if code < 32768 { code } else { ((code & 0xfff) | 0x1000) << (((code >> 12) & 7) + 3) };
    let mut srcs: Vec<u128> = Vec::new();
    let mut mark = false;
    let max;
    if len == 24 || f.v1(now) {
        // mld_process_v1: MLDv1 のものでなければ 32767 まで
        max = if len == 24 { code } else { code.min(32767) }.max(1);
        if len == 24 {
            f.v1_seen = now + f.qrv as u64 * f.qi + f.qri;
        }
        f.gq = None;
        f.count = 0;
        f.timer = None;
        f.tomb.clear();
        for m in at(ifindex).values_mut() {
            m.tomb.clear();
        }
    } else if len >= 28 {
        // mld_process_v2: QRV は 0 ならそのままで 2 より小さくしない、QQIC (秒。128 からは指数の形)、QRI
        let n = u16::from_be_bytes([q[26], q[27]]) as usize;
        max = mrd.max(1);
        if q[24] & 7 != 0 {
            f.qrv = q[24] & 7;
        }
        f.qrv = f.qrv.max(QRV);
        let c = q[25] as u64;
        f.qi = if c < 128 { c } else { ((c & 0xf) | 0x10) << (((c >> 4) & 7) + 3) } * 1000;
        f.qri = mrd;
        f.maxdelay = max;
        if group == 0 {
            // mld_gq_start_work: 送り元つきは捨てる
            if n == 0 {
                f.gq = Some(now + below(f.maxdelay) + DELAY_MS);
            }
            return;
        }
        if n != 0 {
            if len < 28 + 16 * n {
                return;
            }
            srcs = (0..n).map(|i| u128::from_be_bytes(q[28 + 16 * i..44 + 16 * i].try_into().unwrap())).collect();
            mark = true;
        }
    } else {
        return;
    }
    for (seq, g, _) in crate::addrconf::mc_list_seq(ifindex) {
        if (group != 0 && g != group) || !reportable(g) {
            continue;
        }
        // いつもある組 (solicited-node) は答えを覚えるために Mc を作る
        let m = at(ifindex).entry(g).or_insert_with(|| Mc::new(ifindex, g, 0, seq, EXCLUDE));
        if group == 0 {
            queried(f, m, now, max);
            continue;
        }
        m.gsquery = if m.timer.is_some() { m.gsquery && mark } else { mark };
        if !m.gsquery || mark_sources(m, &srcs) {
            queried(f, m, now, max);
        }
    }
}
