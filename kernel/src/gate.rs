// 分けた NET の中から外へ出る口 (aibox --image の -p、--link、--allow。doc/net.md の「分けた NET の口」)
//   分けた NET には lo だけがあり、外へはとどかない (Linux と同じ)。外の人が、自分のソケットを使って、頼んだ口だけをあける。
//   中継のプロセスも veth も NAT もない: 中のソケットがそのまま外とつながり、どこへ出てよいかは、つなぐときにここで決める
//   setsockopt(外の NET のソケット, SOL_AIOS, …) を、分けた NET の中 (その NET を変えてよい人) から呼ぶ:
//     GATE_PORT  bind しただけの TCP か UDP のソケットと、中のポート: そのソケットの番地とポートへ外から来たつながりを、中でその
//                ポートを listen しているもの (UDP なら bind しているもの) が受ける。ソケットを閉じるまで (inet.rs の gate_at、gate_of)。
//                UDP の答えは、さきに送ってきた相手 (heard) になら、出てよいところでなくても出せる
//     GATE_NET   bind していない TCP のソケットを、この NET の戸口にする (何度でも: 起こしなおしたサービスの新しい NET に)。ほかの
//                NET は、GATE_OUT の Peer で戸口のソケットを指して、その NET で listen しているどのポートへもつなげる (UDP も)
//     GATE_OUT   出てよいところと、中の 127.0.0.1 のポートをこの機械のサービスへつなぐ表 (16 バイトずつ)。1 つの NET に 1 度だけ: 中からあとで広げることはできない
//   NET をまたいだつながりは、相手には 127.0.0.1 でなく、その NET の番地 (Me。なければ PEER) か外の番地 (HOST) からに見える:
//   127.0.0.1 からならパスワードを聞かないもの (redis、PostgreSQL の trust) が、まちがえないように
//   インターネットへ出すときも、この機械と、つながっている LAN と、内向きの番地 (RFC 6890) へは出さない (言った番地だけ)
use crate::cell::Bkl;
use crate::inet::Inet;
use alloc::collections::BTreeMap;
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;
use core::cell::RefCell;

pub const SOL_AIOS: i32 = 0xa105;
pub const GATE_PORT: i32 = 1;
pub const GATE_OUT: i32 = 2;
pub const GATE_NET: i32 = 3;

/// 外 (この機械) と、番地を言わなかった NET の、またいだ相手に見せる番地 (docker の bridge の gateway と、はじめのもの)
pub const HOST: u32 = 0xac11_0001;
const PEER: u32 = 0xac11_0002;

/// GATE_OUT の 1 つ (16 バイト: 種類 u32、番地 u32、ポート u16、中のポート u16、prefix の長さ u8。Peer はポートのところに戸口の fd)
enum Rule {
    /// 1: インターネット
    World,
    /// 2: 番地/長さ の、そのポート (0 はどれでも)
    Allow { addr: u32, prefix: u8, port: u16 },
    /// 3: 中の 127.0.0.1:inner でだれも listen していなければ、外の addr:port へ
    Link { inner: u16, addr: u32, port: u16 },
    /// 4: 中では、1024 より下のポートもだれでも bind できる (docker が中の net.ipv4.ip_unprivileged_port_start を 0 にするのと同じ)
    LowPorts,
    /// 5: その番地へは、戸口のソケットの NET の中へ (その番地か 0.0.0.0 に listen しているもの)
    Peer { addr: u32, door: Weak<RefCell<Inet>> },
    /// 6: この NET の番地 (bind できる。またいだ相手にはこれに見える)
    Me { addr: u32 },
}

const RULES: usize = 256;

static GATES: Bkl<BTreeMap<u64, Vec<Rule>>> = Bkl::new(BTreeMap::new());

/// いまのプロセスの分けた NET に、出てよいところを決める (inet.rs の setsockopt が、外のソケットかを見てから呼ぶ)
pub fn set_out(netns: u64, val: &[u8], door: impl Fn(i32) -> Result<Weak<RefCell<Inet>>, i64>) -> Result<(), i64> {
    if val.is_empty() || val.len() % 16 != 0 || val.len() / 16 > RULES {
        return Err(crate::why::inval());
    }
    let mut v = Vec::new();
    for r in val.chunks_exact(16) {
        let u32_at = |i: usize| u32::from_le_bytes(r[i..i + 4].try_into().unwrap());
        let u16_at = |i: usize| u16::from_le_bytes(r[i..i + 2].try_into().unwrap());
        let (addr, port, inner, prefix) = (u32_at(4), u16_at(8), u16_at(10), r[12]);
        v.push(match u32_at(0) {
            1 => Rule::World,
            2 if prefix <= 32 => Rule::Allow { addr, prefix, port },
            3 if port != 0 && inner != 0 => Rule::Link { inner, addr, port },
            4 => Rule::LowPorts,
            5 if private(addr) => Rule::Peer { addr, door: door(u32_at(8) as i32)? },
            6 if private(addr) => Rule::Me { addr },
            _ => return Err(crate::why::inval()),
        });
    }
    let g = GATES.get();
    if g.contains_key(&netns) {
        return Err(-1); // EPERM
    }
    g.insert(netns, v);
    Ok(())
}

/// NET がなくなった (ns.rs の Net の Drop)
pub fn gone(netns: u64) {
    GATES.get().remove(&netns);
}

/// Peer と Me に使える番地: 172.16.0.0/12 (docker と同じところ)
fn private(a: u32) -> bool {
    within(a, 0xac10_0000, 12)
}

fn find<T>(netns: u64, f: impl FnMut(&Rule) -> Option<T>) -> Option<T> {
    if netns == 0 { None } else { GATES.get().get(&netns)?.iter().find_map(f) }
}

/// この NET の番地
pub fn me(netns: u64) -> Option<u32> {
    find(netns, |r| if let Rule::Me { addr } = *r { Some(addr) } else { None })
}

/// またいだ相手に見せる番地
pub fn seen_as(netns: u64) -> u32 {
    if netns == 0 { HOST } else { me(netns).unwrap_or(PEER) }
}

/// addr がほかの NET の番地なら、その戸口 (閉じていれば中の None)
pub fn peer(netns: u64, addr: u32) -> Option<Option<Rc<RefCell<Inet>>>> {
    find(netns, |r| match r {
        Rule::Peer { addr: a, door } if *a == addr => Some(door.upgrade()),
        _ => None,
    })
}

fn within(a: u32, base: u32, prefix: u8) -> bool {
    prefix == 0 || (a ^ base) >> (32 - prefix as u32) == 0
}

/// インターネットのユニキャストの番地か: 内向きと特別なもの (RFC 6890)、この機械の番地とつながっている網のほか
fn world(a: u32) -> bool {
    const INNER: [(u32, u8); 14] = [
        (0x0000_0000, 8),  // 0.0.0.0/8
        (0x0a00_0000, 8),  // 10.0.0.0/8
        (0x6440_0000, 10), // 100.64.0.0/10
        (0x7f00_0000, 8),  // 127.0.0.0/8
        (0xa9fe_0000, 16), // 169.254.0.0/16 (クラウドの 169.254.169.254 も)
        (0xac10_0000, 12), // 172.16.0.0/12
        (0xc000_0000, 24), // 192.0.0.0/24
        (0xc000_0200, 24), // 192.0.2.0/24
        (0xc0a8_0000, 16), // 192.168.0.0/16
        (0xc612_0000, 15), // 198.18.0.0/15
        (0xc633_6400, 24), // 198.51.100.0/24
        (0xcb00_7100, 24), // 203.0.113.0/24
        (0xe000_0000, 4),  // 224.0.0.0/4
        (0xf000_0000, 4),  // 240.0.0.0/4
    ];
    !INNER.iter().any(|&(b, p)| within(a, b, p))
        && !crate::net::is_eth_addr(a)
        && !crate::net::cidr().is_some_and(|c| within(a, c.address().to_bits(), c.prefix_len()))
        && !crate::net::extra4().iter().any(|x| within(a, x.addr, x.prefix))
}

/// 分けた NET netns から addr の port へ出てよいか (port が None なら、どれかのポートへは)
pub fn may_send(netns: u64, addr: u32, port: Option<u16>) -> bool {
    let Some(v) = GATES.get().get(&netns) else { return false };
    // この機械の番地へは、道が中を向くので出せない (Link で)
    !crate::net::is_eth_addr(addr)
        && v.iter().any(|r| match *r {
            Rule::World => world(addr),
            Rule::Allow { addr: base, prefix, port: p } => within(addr, base, prefix) && (p == 0 || port.is_none_or(|q| q == p)),
            _ => false,
        })
}

/// 分けた NET の中で、1024 より下のポートをだれでも bind してよいか
pub fn low_ports(netns: u64) -> bool {
    find(netns, |r| matches!(r, Rule::LowPorts).then_some(())).is_some()
}

/// 中の 127.0.0.1:inner が向かう、外の番地とポート
pub fn link(netns: u64, port: u16) -> Option<(u32, u16)> {
    find(netns, |r| match *r {
        Rule::Link { inner, addr, port: p } if inner == port => Some((addr, p)),
        _ => None,
    })
}
