//! 外 (eth0) から断片で来た IPv4 と IPv6 の組みたて (Linux の net/ipv4/ip_fragment.c、net/ipv4/inet_fragment.c、
//! net/ipv6/reassembly.c)。net.rs の受け口が呼び、そろえばまるごとのフレームにして返す。
//!
//! - 組は (送り元、あて先、identification、IPv4 は protocol も) ごと。IPv4 は 30 秒、IPv6 は 60 秒でそろわなければ捨て、
//!   はじめの断片が来ていれば ICMP の時間切れ (fragment reassembly time exceeded) を返す
//! - 同じところの断片がまた来たら、それだけ捨てる (IPFRAG_DUP)。少しでも重なるものが来たら、組ごと捨てる
//!   (IPFRAG_OVERLAP。RFC 5722: 重ねてファイアウォールの見たものと中身をちがえる手を通さない)
//! - 持っている断片は IPv4 と IPv6 のそれぞれで 4 MiB まで (ipfrag_high_thresh)。こえているあいだに来たものは捨てる
//! - 同じ送り元のほかの断片が 64 より多くあいだに来た IPv4 の組は、はじめから (ipfrag_max_dist: identification は 16
//!   ビットなので、速い相手だとひとまわりする)
use crate::cell::Bkl;
use crate::nfhook::{csum_add, csum_fold, v6_l4};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

const SEC: u64 = 1_000_000_000;
/// IP_FRAG_TIME と IPV6_FRAG_TIMEOUT
const TIMEOUT: [u64; 2] = [30 * SEC, 60 * SEC];
const HIGH_THRESH: usize = 4 << 20;
/// 断片 1 つを持つのに、フレームのほかにかかるメモリ (組と run の表。Linux の truesize の sk_buff の分)
const OVERHEAD: usize = 1024;
/// 時間切れを見る間 (小さい断片をたくさん送られても、表を見てばかりにならないように)
const TICK: u64 = SEC / 10;
const MAX_DIST: u32 = 64;
/// おぼえておく送り元の数 (inet_peer のかわり)
const PEERS_MAX: usize = 1024;

const IP_MF: u16 = 0x2000;
const IP_DF: u16 = 0x4000;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    src: u128,
    dst: u128,
    id: u32,
    proto: u8,
}

/// 断片 1 つ: 受けたフレーム f (MAC の頭から) の at から n バイトが中身
struct Part {
    f: Vec<u8>,
    at: usize,
    n: usize,
}

/// すきまなくつづいて来た断片 (Linux の run)。end は中身の終わりの位置
struct Run {
    end: usize,
    parts: Vec<Part>,
}

#[derive(Default)]
struct Queue {
    runs: BTreeMap<usize, Run>,
    /// 分かっているところまでの長さ (さいごの断片が来ていれば、まるごとの長さ) と、来た中身のバイト数
    len: usize,
    meat: usize,
    first: bool,
    last: bool,
    /// 来た断片の ECN (ip4_frag_ecn: 1 << ECN の 2 ビット)
    ecn: u8,
    /// いちばん大きい断片と、DF のついたもののうちいちばん大きい断片 (IPv4)
    max_size: usize,
    max_df: usize,
    rid: u32,
    expires: u64,
    mem: usize,
}

enum Bad {
    Dup,
    Overlap,
}

/// 断片を 1 つ入れたあと: まだ、組ごと捨てる、そろった
enum Step {
    Wait,
    Discard,
    Done,
}

impl Queue {
    /// inet_frag_queue_insert: 終わりにつづくものが多いので先に見る。前の run の中にすっぽり入るなら DUP
    fn insert(&mut self, off: usize, p: Part) -> Result<(), Bad> {
        let end = off + p.n;
        if let Some(mut tail) = self.runs.last_entry()
            && tail.get().end < end
        {
            let tail = tail.get_mut();
            if off < tail.end {
                return Err(Bad::Overlap);
            }
            if off == tail.end {
                tail.end = end;
                tail.parts.push(p);
                return Ok(());
            }
        } else if let Some((&start, r)) = self.runs.range(..end).next_back()
            && r.end > off
        {
            return Err(if off >= start && end <= r.end { Bad::Dup } else { Bad::Overlap });
        }
        self.runs.insert(off, Run { end, parts: alloc::vec![p] });
        Ok(())
    }

    /// ip_frag_queue と ip6_frag_queue の、どちらにも同じところ
    fn add(&mut self, off: usize, more: bool, ecn: u8, p: Part) -> Step {
        let end = off + p.n;
        if !more {
            // さいごの断片: もっと先のものが来ていたり、さいごが 2 つあって長さがちがえば、おかしい
            if end < self.len || (self.last && end != self.len) {
                return Step::Discard;
            }
            self.last = true;
            self.len = end;
        } else if end > self.len {
            if self.last {
                return Step::Discard;
            }
            self.len = end;
        }
        if end == off {
            return Step::Discard;
        }
        let (n, mem) = (p.n, p.f.capacity() + OVERHEAD);
        match self.insert(off, p) {
            Ok(()) => {}
            Err(Bad::Dup) => return Step::Wait,
            Err(Bad::Overlap) => return Step::Discard,
        }
        self.meat += n;
        self.mem += mem;
        self.ecn |= 1 << (ecn & 3);
        self.first |= off == 0;
        if self.first && self.last && self.meat == self.len { Step::Done } else { Step::Wait }
    }

    /// はじめの断片 (頭と、中身の始まり)
    fn head(&self) -> Option<&Part> {
        self.runs.get(&0).and_then(|r| r.parts.first())
    }

    /// 頭 (keep バイト) に、みなの中身をつなげる
    fn join(&self, keep: usize) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(keep + self.len);
        out.extend_from_slice(&self.head()?.f[..keep]);
        for p in self.runs.values().flat_map(|r| &r.parts) {
            out.extend_from_slice(&p.f[p.at..p.at + p.n]);
        }
        Some(out)
    }

    /// ip_frag_ecn_table: 断片ごとにちがう ECN をまとめる。ECN を使うものと使わないものがまざっていれば None (捨てる)
    fn ecn(&self) -> Option<u8> {
        const NOT_ECT: u8 = 1;
        const ECT: u8 = 2 | 4;
        const CE: u8 = 8;
        if self.ecn & NOT_ECT != 0 && self.ecn != NOT_ECT {
            return None;
        }
        Some(if self.ecn & CE != 0 && self.ecn & ECT != 0 { 3 } else { 0 })
    }
}

#[derive(Default)]
struct Table {
    queues: BTreeMap<Key, Queue>,
    mem: usize,
    /// 送り元ごとの、来た断片の数 (ip_frag_too_far の peer->rid)
    peers: BTreeMap<u128, u32>,
}

const EMPTY: Table = Table { queues: BTreeMap::new(), mem: 0, peers: BTreeMap::new() };
/// IPv4 と IPv6
static TABLES: Bkl<[Table; 2]> = Bkl::new([EMPTY; 2]);
/// いちばん早い時間切れ (なければ u64::MAX)。tick が表を見るまでもないとき
static NEXT: AtomicU64 = AtomicU64::new(u64::MAX);

/// /proc/net/snmp の Ip の ReasmTimeout、ReasmReqds、ReasmOKs、ReasmFails (IPv4 だけ)
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const TIMEOUTS: usize = 0;
const REQDS: usize = 1;
const OKS: usize = 2;
const FAILS: usize = 3;

fn count(v6: bool, i: usize) {
    if !v6 {
        STATS[i].fetch_add(1, Ordering::Relaxed);
    }
}

pub fn stats() -> [u64; 4] {
    [0, 1, 2, 3].map(|i| STATS[i].load(Ordering::Relaxed))
}

/// 組みたての途中の組の数と、持っているバイト数 (/proc/net/sockstat と sockstat6 の FRAG)
pub fn in_use(v6: bool) -> (usize, usize) {
    let t = &TABLES.get()[v6 as usize];
    (t.queues.len(), t.mem)
}

impl Table {
    /// 組のところに断片を入れる。そろったら組を外して返す
    fn add(&mut self, v6: bool, key: Key, off: usize, more: bool, ecn: u8, size: (usize, bool), p: Part) -> Option<Queue> {
        if self.mem > HIGH_THRESH {
            count(v6, FAILS);
            return None;
        }
        let now = crate::timer::uptime_ns();
        let expires = now + TIMEOUT[v6 as usize];
        let fresh = || Queue { expires, ..Queue::default() };
        let q = self.queues.entry(key).or_insert_with(fresh);
        if !v6 {
            if self.peers.len() >= PEERS_MAX && !self.peers.contains_key(&key.src) {
                self.peers.clear();
            }
            let rid = self.peers.entry(key.src).or_insert(0);
            *rid = rid.wrapping_add(1);
            let far = !q.runs.is_empty() && rid.wrapping_sub(q.rid) > MAX_DIST;
            if far {
                count(v6, FAILS);
                self.mem -= q.mem;
                *q = fresh();
            }
            q.rid = *rid;
        }
        NEXT.fetch_min(q.expires, Ordering::Relaxed);
        let was = q.mem;
        let step = q.add(off, more, ecn, p);
        q.max_size = q.max_size.max(size.0);
        if size.1 {
            q.max_df = q.max_df.max(size.0);
        }
        self.mem += q.mem - was;
        match step {
            Step::Wait => None,
            Step::Discard => {
                count(v6, FAILS);
                self.remove(&key);
                None
            }
            Step::Done => self.remove(&key),
        }
    }

    fn remove(&mut self, key: &Key) -> Option<Queue> {
        let q = self.queues.remove(key)?;
        self.mem -= q.mem;
        Some(q)
    }
}

/// フレーム (頭は確かめてある) が IPv4 の断片か (ip_is_fragment)
pub fn is_frag4(f: &[u8]) -> bool {
    u16::from_be_bytes([f[20], f[21]]) & (IP_MF | 0x1fff) != 0
}

/// IPv6 のフレーム (頭は確かめてある) の Fragment ヘッダ: (それをさす「次の頭」のあるところ、ヘッダのところ)。どちらも
/// IPv6 の頭から。前にあるのは hop-by-hop、routing、destination options だけ
pub fn frag6(f: &[u8]) -> Option<(usize, usize)> {
    let ip = &f[14..];
    let (mut nh_at, mut at) = (6, 40);
    for _ in 0..8 {
        match *ip.get(nh_at)? {
            44 => return Some((nh_at, at)),
            0 | 43 | 60 => {
                let next = at + (*ip.get(at + 1)? as usize + 1) * 8;
                (nh_at, at) = (at, next);
            }
            _ => return None,
        }
    }
    None
}

/// ip_defrag。そろったら、まるごとのフレームを (断片の 1 つとして来たときと同じく、MAC の頭から)
pub fn add4(f: Vec<u8>) -> Option<Vec<u8>> {
    count(false, REQDS);
    let ip = &f[14..];
    let be32 = |o: usize| u32::from_be_bytes(ip[o..o + 4].try_into().unwrap()) as u128;
    let ihl = (ip[0] & 15) as usize * 4;
    let tot = u16::from_be_bytes([ip[2], ip[3]]) as usize;
    let fo = u16::from_be_bytes([ip[6], ip[7]]);
    let (off, more) = ((fo & 0x1fff) as usize * 8, fo & IP_MF != 0);
    let key = Key { src: be32(12), dst: be32(16), id: u16::from_be_bytes([ip[4], ip[5]]) as u32, proto: ip[9] };
    let mut n = tot - ihl;
    if more {
        // つづきがあるのに 8 の倍数でなければ、そこまでに切る
        n &= !7;
    }
    let (tos, size) = (ip[1], (n + ihl, fo & IP_DF != 0));
    let q = TABLES.get()[0].add(false, key, off, more, tos, size, Part { f, at: 14 + ihl, n })?;
    let whole = whole4(&q);
    count(false, if whole.is_some() { OKS } else { FAILS });
    whole
}

/// ip_frag_reasm: 頭ははじめの断片のもの。65535 バイトをこえるもの (ping of death) は捨てる
fn whole4(q: &Queue) -> Option<Vec<u8>> {
    let ecn = q.ecn()?;
    let keep = q.head()?.at;
    let ihl = keep - 14;
    if ihl + q.len > 65535 {
        return None;
    }
    let mut out = q.join(keep)?;
    let h = &mut out[14..keep];
    h[1] |= ecn;
    h[2..4].copy_from_slice(&((ihl + q.len) as u16).to_be_bytes());
    // いちばん大きい断片に DF があれば、まるごとにも (IP_DF と IPSKB_FRAG_PMTU)
    h[6..8].copy_from_slice(&if q.max_df == q.max_size { IP_DF } else { 0 }.to_be_bytes());
    h[10..12].fill(0);
    let sum = csum_fold(csum_add(0, h));
    h[10..12].copy_from_slice(&sum.to_be_bytes());
    Some(out)
}

/// IPv6 の断片を入れた答え
pub enum Got6 {
    Whole(Vec<u8>),
    Wait,
    /// 頭がおかしい: 返す parameter problem の (もとのフレーム、code、場所)
    Problem(Vec<u8>, u8, u32),
}

/// ipv6_frag_rcv。(nh_at, at) は frag6 の答え
pub fn add6(mut f: Vec<u8>, nh_at: usize, at: usize) -> Got6 {
    /// ICMPV6_HDR_FIELD と ICMPV6_HDR_INCOMP
    const FIELD: u8 = 0;
    const INCOMPLETE: u8 = 3;
    let plen = u16::from_be_bytes([f[18], f[19]]) as usize;
    let tot = 40 + plen;
    // payload length が 0 (jumbo) か、Fragment ヘッダが入っていない
    if plen == 0 || at + 8 > tot {
        return Got6::Problem(f, FIELD, at as u32);
    }
    f.truncate(14 + tot);
    let ip = &f[14..];
    let (nh, fo) = (ip[at], u16::from_be_bytes([ip[at + 2], ip[at + 3]]));
    let (off, more) = ((fo & !7) as usize, fo & 1 != 0);
    if off == 0 && !more {
        // ひとつだけの断片 (atomic fragment): ほかの組とまぜず、Fragment ヘッダを外すだけ (RFC 6946)
        f[14 + nh_at] = nh;
        f[18..20].copy_from_slice(&((plen - 8) as u16).to_be_bytes());
        f.drain(14 + at..14 + at + 8);
        return Got6::Whole(f);
    }
    // はじめの断片に上の層の頭まで入っていなければ捨てる (RFC 8200 の 4.5: ファイアウォールに頭を見せない手)
    if off == 0
        && let Some((l4, proto, _)) = v6_l4(ip)
        && l4 + match proto { 6 => 20, 17 | 58 => 8, _ => 1 } > tot
    {
        return Got6::Problem(f, INCOMPLETE, 0);
    }
    let n = tot - at - 8;
    if off + n > 65535 {
        return Got6::Problem(f, FIELD, at as u32 + 2);
    }
    if more && n & 7 != 0 {
        return Got6::Problem(f, FIELD, 4);
    }
    let addr = |o: usize| u128::from_be_bytes(ip[o..o + 16].try_into().unwrap());
    let key = Key { src: addr(8), dst: addr(24), id: u32::from_be_bytes(ip[at + 4..at + 8].try_into().unwrap()), proto: 0 };
    let ecn = ip[1] >> 4;
    let q = TABLES.get()[1].add(true, key, off, more, ecn, (0, false), Part { f, at: 14 + at + 8, n });
    q.and_then(|q| whole6(&q)).map_or(Got6::Wait, Got6::Whole)
}

/// ip6_frag_reasm: 頭ははじめの断片のもの (Fragment ヘッダは外す)
fn whole6(q: &Queue) -> Option<Vec<u8>> {
    let ecn = q.ecn()?;
    let head = q.head()?;
    let (nh_at, at) = frag6(&head.f)?;
    let plen = at - 40 + q.len;
    if plen > 65535 {
        return None;
    }
    let nh = head.f[14 + at];
    let mut out = q.join(14 + at)?;
    out[14 + nh_at] = nh;
    out[15] |= ecn << 4;
    out[18..20].copy_from_slice(&(plen as u16).to_be_bytes());
    Some(out)
}

/// 組みたてた (ひとつだけの断片も) IPv6 のフレームが、近所さがし (RS、RA、NS、NA、redirect) か。断片で来たものは
/// 受けない (RFC 6980 と、Linux の suppress_frag_ndisc)
pub fn is_nd(f: &[u8]) -> bool {
    v6_l4(&f[14..]).is_some_and(|(at, proto, _)| proto == 58 && matches!(f.get(14 + at), Some(133..=137)))
}

/// 時間切れの組を捨てる (ip_expire と ip6_frag_expire)。返すのは、ICMP の時間切れを返す先: はじめの断片が来ていた組の、
/// そのフレーム
pub fn tick() -> Vec<Vec<u8>> {
    let now = crate::timer::uptime_ns();
    let mut out = Vec::new();
    if now < NEXT.load(Ordering::Relaxed) {
        return out;
    }
    let mut next = u64::MAX;
    for (v6, t) in [false, true].into_iter().zip(TABLES.get().iter_mut()) {
        let old: Vec<Key> = t.queues.iter().filter(|(_, q)| q.expires <= now).map(|(k, _)| *k).collect();
        for q in old.iter().filter_map(|k| t.remove(k)) {
            count(v6, FAILS);
            count(v6, TIMEOUTS);
            out.extend(q.runs.into_iter().next().filter(|(off, _)| *off == 0).and_then(|(_, r)| r.parts.into_iter().next()).map(|p| p.f));
        }
        next = t.queues.values().map(|q| q.expires).fold(next, u64::min);
    }
    NEXT.store(next.max(now + TICK), Ordering::Relaxed);
    out
}
