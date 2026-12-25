// 分けた NET の中から外へ出る口 (aibox --image の -p、--link、--allow。doc/net.md の「分けた NET の口」)
//   分けた NET には lo だけがあり、外へはとどかない (Linux と同じ)。外の人が、自分のソケットを使って、頼んだ口だけをあける。
//   中継のプロセスも veth も NAT もない: 中のソケットがそのまま外とつながり、どこへ出てよいかは、つなぐときにここで決める
//   setsockopt(外の NET のソケット, SOL_AIOS, …) を、分けた NET の中 (その NET を変えてよい人) から呼ぶ:
//     GATE_PORT  bind しただけの TCP のソケットと、中のポート: そのソケットの番地とポートへ外から来たつながりを、中でそのポートを
//                listen しているものが受ける。ソケットを閉じるまで (inet.rs の gate_at)
//     GATE_OUT   出てよいところと、中の 127.0.0.1 のポートをこの機械のサービスへつなぐ表 (16 バイトずつ)。1 つの NET に 1 度だけ: 中からあとで広げることはできない
//   インターネットへ出すときも、この機械と、つながっている LAN と、内向きの番地 (RFC 6890) へは出さない (言った番地だけ)
use crate::cell::Bkl;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

pub const SOL_AIOS: i32 = 0xa105;
pub const GATE_PORT: i32 = 1;
pub const GATE_OUT: i32 = 2;

/// GATE_OUT の 1 つ (16 バイト: 種類 u32、番地 u32、ポート u16、中のポート u16、prefix の長さ u8)
enum Rule {
    /// 1: インターネット
    World,
    /// 2: 番地/長さ の、そのポート (0 はどれでも)
    Allow { addr: u32, prefix: u8, port: u16 },
    /// 3: 中の 127.0.0.1:inner でだれも listen していなければ、外の addr:port へ
    Link { inner: u16, addr: u32, port: u16 },
    /// 4: 中では、1024 より下のポートもだれでも bind できる (docker が中の net.ipv4.ip_unprivileged_port_start を 0 にするのと同じ)
    LowPorts,
}

const RULES: usize = 64;

static GATES: Bkl<BTreeMap<u64, Vec<Rule>>> = Bkl::new(BTreeMap::new());

/// いまのプロセスの分けた NET に、出てよいところを決める (inet.rs の setsockopt が、外のソケットかを見てから呼ぶ)
pub fn set_out(netns: u64, val: &[u8]) -> Result<(), i64> {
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
            Rule::Link { .. } | Rule::LowPorts => false,
        })
}

/// 分けた NET の中で、1024 より下のポートをだれでも bind してよいか
pub fn low_ports(netns: u64) -> bool {
    netns != 0 && GATES.get().get(&netns).is_some_and(|v| v.iter().any(|r| matches!(r, Rule::LowPorts)))
}

/// 中の 127.0.0.1:inner が向かう、外の番地とポート
pub fn link(netns: u64, port: u16) -> Option<(u32, u16)> {
    GATES.get().get(&netns)?.iter().find_map(|r| match *r {
        Rule::Link { inner, addr, port: p } if inner == port => Some((addr, p)),
        _ => None,
    })
}
