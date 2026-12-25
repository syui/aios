// SYN cookies (Linux の net/ipv4/syncookies.c と net/ipv6/syncookies.c)
//   つながりかけ (SYN に答えて、3 つ目の ACK を待っているもの) がいっぱいでも、SYN に答える。相手の SYN のことは何も
//   覚えずに、SYN-ACK の番号 (cookie) に入れておき、戻ってきた ACK の番号からたしかめる。送り元をいつわった SYN には ACK が
//   戻らないので、いくつ送られてもメモリは使わない
//     cookie = hash(番地とポート) + 相手の番号 + 分 << 24 + ((hash(番地とポート、分) + MSS の番号) の下 24 ビット)
//   受けるのは 2 分まで。窓の倍率と SACK は、相手が timestamp を使うときだけ、その下 6 ビットに入れる (Linux の
//   cookie_init_timestamp)。いつ使うかは inet.rs の ext_segment
use crate::cell::Bkl;
use alloc::format;
use alloc::string::String;
use smoltcp::iface::TcpCookie;
use smoltcp::socket::tcp::AiosHandshake;
use smoltcp::wire::{IpAddress, IpEndpoint, TcpRepr};

const MSS4: [u16; 4] = [536, 1300, 1440, 1460];
const MSS6: [u16; 4] = [1220, 1420, 1440, 8940];
const BITS: u32 = 24;
const MASK: u32 = (1 << BITS) - 1;
const MINUTE: u64 = 60_000_000_000;
/// 受ける cookie の古さ (分)
const MAX_AGE: u32 = 2;
/// timestamp の下のビット: 窓の倍率 (0xf はなし)、SACK (ECN の 0x20 は aios にはない)
const TS_BITS: u32 = 6;
const TS_WSCALE: u32 = 0xf;
const TS_SACK: u32 = 0x10;

struct State {
    keys: Option<[(u64, u64); 2]>,
    /// timestamp にいつも足す数 (起動してからの時間が外から見えないように)
    ts_off: u32,
    /// net.ipv4.tcp_syncookies (0 使わない、1 いっぱいのとき、2 いつも)
    mode: u32,
}

static STATE: Bkl<State> = Bkl::new(State { keys: None, ts_off: 0, mode: 1 });

/// /proc/net/netstat の TcpExt に出す数
#[derive(Default)]
pub struct Counts {
    pub sent: u64,
    pub recv: u64,
    pub failed: u64,
    /// accept の行列がいっぱいで捨てた SYN と ACK (ListenOverflows)、それもふくめて listen しているものが捨てたもの (ListenDrops)
    pub overflows: u64,
    pub drops: u64,
}

pub static COUNTS: Bkl<Counts> = Bkl::new(Counts { sent: 0, recv: 0, failed: 0, overflows: 0, drops: 0 });

pub fn mode() -> u32 {
    STATE.get().mode
}

pub fn set_mode(m: u32) {
    STATE.get().mode = m;
}

fn keys() -> [(u64, u64); 2] {
    let s = STATE.get();
    *s.keys.get_or_insert_with(|| {
        s.ts_off = crate::rand::u32();
        [0; 2].map(|_| (crate::rand::u64(), crate::rand::u64()))
    })
}

fn hash(local: IpEndpoint, remote: IpEndpoint, minute: u32, k: usize) -> u32 {
    let mut b = [0u8; 40];
    for (at, a) in [(0, remote.addr), (16, local.addr)] {
        let wide = match a {
            IpAddress::Ipv4(x) => x.to_bits() as u128,
            IpAddress::Ipv6(x) => x.to_bits(),
        };
        b[at..at + 16].copy_from_slice(&wide.to_be_bytes());
    }
    b[32..34].copy_from_slice(&remote.port.to_be_bytes());
    b[34..36].copy_from_slice(&local.port.to_be_bytes());
    b[36..].copy_from_slice(&minute.to_be_bytes());
    crate::rand::siphash(keys()[k], &b) as u32
}

fn minute() -> u32 {
    (crate::timer::uptime_ns() / MINUTE) as u32
}

/// cookie で始めたつながりの timestamp の時計 (ms)
pub fn tsval() -> u32 {
    keys();
    ((crate::timer::uptime_ns() / 1_000_000) as u32).wrapping_add(STATE.get().ts_off)
}

/// SYN に返す SYN-ACK。window と window_shift は、つながったときの箱のもの
pub fn make(local: IpEndpoint, remote: IpEndpoint, syn: &TcpRepr, window: u16, window_shift: u8) -> TcpCookie {
    let table = if matches!(remote.addr, IpAddress::Ipv4(_)) { MSS4 } else { MSS6 };
    let mss = syn.max_seg_size.unwrap_or(0);
    let i = table.iter().rposition(|&m| m <= mss).unwrap_or(0) as u32;
    let now = minute();
    let seq = hash(local, remote, 0, 0)
        .wrapping_add(syn.seq_number.0 as u32)
        .wrapping_add(now << BITS)
        .wrapping_add(hash(local, remote, now, 1).wrapping_add(i) & MASK);
    // timestamp: いまの時刻の下 6 ビットを入れかえ、先に進むなら 1 つ前に (戻って見えると、相手は次のものを捨てる)
    let options = syn.window_scale.map_or(TS_WSCALE, |w| w.min(14) as u32) | if syn.sack_permitted { TS_SACK } else { 0 };
    let clock = tsval().wrapping_sub(STATE.get().ts_off);
    let mut ts = clock >> TS_BITS << TS_BITS | options;
    if ts > clock {
        ts = ts.wrapping_sub(1 << TS_BITS);
    }
    COUNTS.get().sent += 1;
    TcpCookie { seq, window, window_shift, tsval: ts.wrapping_add(STATE.get().ts_off) }
}

/// ACK が、さっき出した cookie に答えたものなら、その SYN と SYN-ACK のこと
pub fn check(local: IpEndpoint, remote: IpEndpoint, ack: &TcpRepr) -> Option<AiosHandshake> {
    let table = if matches!(remote.addr, IpAddress::Ipv4(_)) { MSS4 } else { MSS6 };
    let peer_seq = (ack.seq_number.0 as u32).wrapping_sub(1);
    let seq = (ack.ack_number?.0 as u32).wrapping_sub(1);
    let c = seq.wrapping_sub(hash(local, remote, 0, 0)).wrapping_sub(peer_seq);
    let now = minute();
    let age = now.wrapping_sub(c >> BITS) & (u32::MAX >> BITS);
    let i = c.wrapping_sub(hash(local, remote, now.wrapping_sub(age), 1)) & MASK;
    let mss = table.get(i as usize).filter(|_| age < MAX_AGE);
    let n = COUNTS.get();
    let Some(&mss) = mss else {
        n.failed += 1;
        return None;
    };
    n.recv += 1;
    let options = ack.timestamp.map(|t| t.tsecr.wrapping_sub(STATE.get().ts_off));
    let scale = options.map_or(TS_WSCALE, |o| o & TS_WSCALE);
    Some(AiosHandshake { seq, peer_seq, mss, window_scale: (scale != TS_WSCALE).then_some(scale as u8), sack: options.is_some_and(|o| o & TS_SACK != 0) })
}

/// /proc/net/netstat (netstat -s と nstat が読む): 数えているものだけ
pub fn proc_netstat() -> String {
    let n = COUNTS.get();
    format!("TcpExt: SyncookiesSent SyncookiesRecv SyncookiesFailed ListenOverflows ListenDrops\nTcpExt: {} {} {} {} {}\n", n.sent, n.recv, n.failed, n.overflows, n.drops)
}
