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
// 報告 (mld_ifc_event と mld_send_cr): 口 (lo と eth0) ごとに、robustness (2) 回、すぐと 0〜1 秒
// (mld_v2_unsolicited_report_interval) あとに (IGMPv3 とちがって、タイマーは 2 回で止まる: mld_ifc_work)。続けて
// 変わったものは 1 つの報告に。lo の報告も出す (送り元は lo に link-local がないので ::。出したものは lo で受けて
// 捨てる)。ルーターの問い合わせ (MLDv2 の 130、link-local から) には Maximum Response Delay までのでたらめな時刻に、
// general なら入っている組みなを、組あてならその組を、EXCLUDE のソケットがあれば MODE_IS_EXCLUDE (2)、なければ
// MODE_IS_INCLUDE (1) で (mld_gq_work / igmp6_timer_handler)。報告は ff02::16 へ、hop limit 1、Router Alert つき、
// 送り元は link-local (DAD のとちゅうなら ::)。MLDv1 のルーターと、送り元つきの問い合わせにはまだ合わせない
use crate::cell::Bkl;
use alloc::vec::Vec;

/// MCAST_EXCLUDE と MCAST_INCLUDE (sfcount と送り元の count の番号)
pub const EXCLUDE: usize = 0;
pub const INCLUDE: usize = 1;
const QRV: u8 = 2;
const URI_MS: u32 = 1000;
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
}

static MC: Bkl<Vec<Mc>> = Bkl::new(Vec::new());

/// 口ごとの報告 (idev の mc_tomb、mc_ifc_count とそのタイマー)
struct Ifc {
    /// なくなった組 (新しいものが先)
    tomb: Vec<Mc>,
    count: u8,
    timer: Option<u64>,
}

const IFC: Ifc = Ifc { tomb: Vec::new(), count: 0, timer: None };

struct Mld {
    /// lo と eth0
    ifc: [Ifc; 2],
    /// eth0 の問い合わせの答え: (時刻、組 (0 は general))
    queries: Vec<(u64, u128)>,
}

static MLD: Bkl<Mld> = Bkl::new(Mld { ifc: [IFC, IFC], queries: Vec::new() });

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

/// 口の組 (新しいものが先)
fn groups(mc: &mut [Mc], ifindex: i32) -> Vec<&mut Mc> {
    let mut v: Vec<&mut Mc> = mc.iter_mut().filter(|x| x.ifindex == ifindex && live(x)).collect();
    v.sort_by_key(|x| core::cmp::Reverse(x.seq));
    v
}

fn find(mc: &mut [Mc], ifindex: i32, g: u128) -> Option<&mut Mc> {
    mc.iter_mut().find(|x| x.ifindex == ifindex && x.group == g)
}

/// ソケットが入れた組: (入った順、組、ソケットの数) (addrconf の mc_list に)
pub fn list(ifindex: i32) -> Vec<(u64, u128, u32)> {
    MC.get().iter().filter(|x| x.ifindex == ifindex && x.users > 0).map(|x| (x.seq, x.group, x.users)).collect()
}

/// ソケットがその組に入れたか
pub fn has(ifindex: i32, g: u128) -> bool {
    MC.get().iter().any(|x| x.ifindex == ifindex && x.group == g && x.users > 0)
}

/// 口の組の送り元 (/proc/net/mcfilter6: 組 (新しいものが先)、送り元、EXCLUDE と INCLUDE の数)
pub fn sources(ifindex: i32) -> Vec<(u128, u128, [u32; 2])> {
    groups(MC.get(), ifindex).iter().flat_map(|m| m.sources.iter().map(|s| (m.group, s.addr, s.count))).collect()
}

/// 口がその組の、その送り元からのものを受けるか (ipv6_chk_mcast_addr: 送り元が :: なら入っていればよい)
pub fn accepts(ifindex: i32, g: u128, src: u128) -> bool {
    if !crate::addrconf::mc_has(ifindex, g) {
        return false;
    }
    let Some(m) = MC.get().iter().find(|x| x.ifindex == ifindex && x.group == g) else { return true };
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
    if let Some(m) = find(MC.get(), ifindex, g) {
        m.users += 1;
        let _ = add_src(ifindex, g, mode, &[], false);
        return;
    }
    let sfmode = if crate::addrconf::auto_users(ifindex, g) > 0 { EXCLUDE } else { mode };
    let seq = crate::addrconf::next_seq();
    let mut m = Mc { ifindex, group: g, users: 1, seq, sfmode, sfcount: [0, 0], sources: Vec::new(), tomb: Vec::new(), crcount: 0 };
    m.sfcount[mode] = 1;
    MC.get().push(m);
}

/// ソケットが組を出る (__ipv6_dev_mc_dec): 送り元は先に del_src で外してある。口から組がなくなれば、changed が報告の
/// 記録を残すまでとっておく
pub fn dec(ifindex: i32, g: u128) {
    let mc = MC.get();
    let Some(i) = mc.iter().position(|x| x.ifindex == ifindex && x.group == g && x.users > 0) else { return };
    mc[i].users -= 1;
    // いつもある組のままで、報告するものがのこっていなければいらない
    let m = &mc[i];
    if m.users == 0 && crate::addrconf::auto_users(ifindex, g) > 0 && m.crcount == 0 && m.sources.is_empty() && m.tomb.is_empty() {
        mc.remove(i);
    }
}

/// 口に組ができた・なくなった (netlink の mc6_sync から: igmp6_group_added と mld_del_delrec、igmp6_group_dropped と
/// mld_add_delrec)。できた組は、前になくした組の記録を引きつぎ (INCLUDE なら送り元と tomb も)、EXCLUDE ならモードの
/// 変わりを報告する。なくなった組は記録を残す (INCLUDE なら送り元と tomb も)
pub fn changed(ifindex: i32, g: u128, joined: bool) {
    let mc = MC.get();
    let k = ifc_of(ifindex).filter(|_| reportable(g) && (ifindex != crate::netlink::ETH_INDEX || crate::addrconf::mld_src().is_some()));
    if !joined {
        let old = mc.iter().position(|x| x.ifindex == ifindex && x.group == g && x.users == 0).map(|i| mc.remove(i));
        let Some(k) = k else { return };
        let m = old.unwrap_or(Mc { ifindex, group: g, users: 0, seq: 0, sfmode: EXCLUDE, sfcount: [0, 0], sources: Vec::new(), tomb: Vec::new(), crcount: 0 });
        let mut d = Mc { users: 0, crcount: QRV, sfcount: [0, 0], sources: Vec::new(), tomb: Vec::new(), ..m };
        if d.sfmode == INCLUDE {
            d.tomb = m.tomb;
            d.sources = m.sources;
            for s in d.sources.iter_mut() {
                s.crcount = QRV;
            }
        }
        MLD.get().ifc[k].tomb.insert(0, d);
        ifc_event(k);
        return;
    }
    let Some(k) = k else { return };
    if find(mc, ifindex, g).is_none() {
        let seq = crate::addrconf::next_seq();
        mc.push(Mc { ifindex, group: g, users: 0, seq, sfmode: EXCLUDE, sfcount: [0, 0], sources: Vec::new(), tomb: Vec::new(), crcount: 0 });
    }
    let m = find(mc, ifindex, g).unwrap();
    let t = &mut MLD.get().ifc[k].tomb;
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
    // 新しい INCLUDE の組はモードの変わりを報告しない
    if m.sfmode == EXCLUDE {
        m.crcount = QRV;
    }
    ifc_event(k);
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
fn set_state(m: &mut Mc) -> usize {
    let c = counts(m);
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

/// 組に送り元を足す (ip6_mc_add_src): delta でなければソケットのモードの数も。モードが変わるか、受ける送り元が
/// 変わったら報告。口に組がなければ ESRCH
pub fn add_src(ifindex: i32, g: u128, mode: usize, srcs: &[u128], delta: bool) -> Result<(), i64> {
    let Some(m) = find(MC.get(), ifindex, g).filter(|m| live(m)) else { return Err(-3) };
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
    let c = counts(m);
    let event = if isexclude != (c[EXCLUDE] != 0) {
        if c[EXCLUDE] != 0 {
            m.sfmode = EXCLUDE;
        } else if c[INCLUDE] != 0 {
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

/// 組から送り元を外す (ip6_mc_del_src): delta でなければソケットのモードの数も。だれもしぼらなくなった送り元は、前に
/// 受けていたなら tomb へ (BLOCK の報告)。EXCLUDE のソケットがいなくなれば INCLUDE に
pub fn del_src(ifindex: i32, g: u128, mode: usize, srcs: &[u128], delta: bool) -> Result<(), i64> {
    let Some(m) = find(MC.get(), ifindex, g).filter(|m| live(m)) else { return Err(-3) };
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
                s.crcount = QRV;
                m.tomb.insert(0, s);
                changerec = true;
            }
        }
    }
    let c = counts(m);
    let event = if m.sfmode == EXCLUDE && c[EXCLUDE] == 0 && c[INCLUDE] != 0 {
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

/// 報告を始める (mld_ifc_event): robustness の回数と、すぐのタイマー
fn ifc_event(i: usize) {
    let f = &mut MLD.get().ifc[i];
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
type Rec = (u8, u128, Vec<u128>);

/// 組の記録を 1 つ (add_grec): 送り元の表 (sdel なら tomb) から入れるものを選ぶ。ALLOW と BLOCK は送り元の報告の
/// のこりを減らし (なくなった組と送り元のものは 0 で消す)、モードの変わりを報告するあいだは送り元の変わりを報告しない
/// (RFC 3810 の 6.1)。送り元がなければ ALLOW と BLOCK は出さず、ほかはモードの変わりか問い合わせの答えのときだけ
fn add_grec(out: &mut Vec<Rec>, m: &mut Mc, typ: u8, gdel: bool, sdel: bool) {
    if !reportable(m.group) {
        return;
    }
    let isquery = typ == IS_IN || typ == IS_EX;
    let change = typ == ALLOW || typ == BLOCK;
    let (sfmode, sfcount, crcount) = (m.sfmode, if gdel { m.sfcount } else { counts(m) }, m.crcount);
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

/// 変わったものの報告の記録 (mld_send_cr): なくなった組 (INCLUDE なら送り元の BLOCK、EXCLUDE なら TO_IN) と、口の組の
/// 送り元の変わり (ALLOW と BLOCK) とモードの変わり (TO_EX / TO_IN)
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
        let (t, dt) = if counts(m)[EXCLUDE] != 0 { (BLOCK, ALLOW) } else { (ALLOW, BLOCK) };
        add_grec(&mut out, m, t, false, false);
        add_grec(&mut out, m, dt, false, true);
        if m.crcount != 0 {
            add_grec(&mut out, m, if m.sfmode == EXCLUDE { TO_EX } else { TO_IN }, false, false);
            m.crcount -= 1;
        }
    }
    // いつもある組のための、報告し終わったものはいらない
    MC.get().retain(|m| m.users > 0 || m.crcount != 0 || !m.sources.is_empty() || !m.tomb.is_empty() || !live(m));
    out
}

/// MLDv2 の報告のフレーム (mld_newpack と mld_sendpack)
fn report_frame(mac: [u8; 6], src: u128, recs: &[Rec]) -> Vec<u8> {
    let dst = 0xff02u128 << 112 | 0x16;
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
    let sum = crate::addrconf::icmp6_sum(src, dst, &icmp);
    icmp[2..4].copy_from_slice(&sum.to_be_bytes());
    let mut f = Vec::with_capacity(62 + icmp.len());
    f.extend_from_slice(&[0x33, 0x33, 0, 0, 0, 0x16]);
    f.extend_from_slice(&mac);
    f.extend_from_slice(&[0x86, 0xdd, 0x60, 0, 0, 0]);
    f.extend_from_slice(&((8 + icmp.len()) as u16).to_be_bytes());
    // hop-by-hop (Router Alert の MLD と PadN) のあとに ICMPv6、hop limit 1
    f.extend_from_slice(&[0, 1]);
    f.extend_from_slice(&src.to_be_bytes());
    f.extend_from_slice(&dst.to_be_bytes());
    f.extend_from_slice(&[58, 0, 5, 2, 0, 0, 1, 0]);
    f.extend_from_slice(&icmp);
    f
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
        0
    } else {
        let Some(a) = crate::addrconf::mld_src() else { return Vec::new() };
        a
    };
    let now = ms();
    let ifindex = if lo { crate::netlink::LO_INDEX } else { crate::netlink::ETH_INDEX };
    let mtu = if lo { 65536 } else { 1500 };
    let mut out = Vec::new();
    let g = MLD.get();
    let f = &mut g.ifc[!lo as usize];
    // mld_ifc_work: 送って、のこりの回数があれば減らし、まだあればでたらめな間をあけてもう一度
    if f.timer.is_some_and(|t| now >= t) {
        let recs = send_cr(ifindex, f);
        out.extend(frames(mac, src, recs, mtu));
        f.timer = None;
        if f.count > 0 {
            f.count -= 1;
            if f.count > 0 {
                f.timer = Some(now + (crate::rand::u32() % URI_MS) as u64);
            }
        }
    }
    if lo {
        return out;
    }
    // 問い合わせの答え (mld_send_report): 組ごとに、EXCLUDE のソケットがあれば MODE_IS_EXCLUDE
    let due: Vec<u128> = g.queries.iter().filter(|q| q.0 <= now).map(|q| q.1).collect();
    g.queries.retain(|q| q.0 > now);
    if !due.is_empty() {
        let mut recs = Vec::new();
        let all = crate::addrconf::mc_list_seq(ifindex);
        let mc = MC.get();
        for (_, grp, _) in all.into_iter().rev() {
            if !reportable(grp) || !due.iter().any(|&q| q == 0 || q == grp) {
                continue;
            }
            match find(mc, ifindex, grp) {
                Some(m) => {
                    let t = if counts(m)[EXCLUDE] != 0 { IS_EX } else { IS_IN };
                    add_grec(&mut recs, m, t, false, false);
                }
                None => recs.push((IS_EX, grp, Vec::new())),
            }
        }
        out.extend(frames(mac, src, recs, mtu));
    }
    out
}

/// 組あての問い合わせの答えを待っている組の、のこりのミリ秒 (/proc/net/igmp6 の MAF_TIMER_RUNNING とタイマー)
pub fn query_left(g: u128) -> Option<u64> {
    let now = ms();
    MLD.get().queries.iter().find(|q| q.1 == g && g != 0).map(|q| q.0.saturating_sub(now))
}

/// MLD の問い合わせ (hop-by-hop のあとの ICMPv6 の 130。igmp6_event_query): MLDv2 のもの (28 バイトから) だけ。答えは
/// Maximum Response Delay (ミリ秒。32768 からは指数の形) までのでたらめな時刻に。前に決めたもののほうが早ければそのまま
pub fn query(ip: &[u8]) {
    let plen = u16::from_be_bytes([ip[4], ip[5]]) as usize;
    let off = 40 + (ip[41] as usize + 1) * 8;
    if ip[40] != 58 || ip.len() < 40 + plen || off + 28 > 40 + plen {
        return;
    }
    let src = u128::from_be_bytes(ip[8..24].try_into().unwrap());
    let dst = u128::from_be_bytes(ip[24..40].try_into().unwrap());
    let q = &ip[off..40 + plen];
    if q[0] != 130 || !crate::addrconf::is_link_local(src) || crate::addrconf::icmp6_sum(src, dst, q) != 0 {
        return;
    }
    let code = u16::from_be_bytes([q[4], q[5]]) as u64;
    let mrd = if code < 32768 { code } else { ((code & 0xfff) | 0x1000) << (((code >> 12) & 7) + 3) };
    let g = u128::from_be_bytes(q[8..24].try_into().unwrap());
    if g != 0 && !(reportable(g) && crate::addrconf::mc_has(crate::netlink::ETH_INDEX, g)) {
        return;
    }
    let at = ms() + crate::rand::u64() % mrd.max(1);
    let m = MLD.get();
    match m.queries.iter_mut().find(|x| x.1 == g) {
        Some(x) => x.0 = x.0.min(at),
        None => m.queries.push((at, g)),
    }
}
