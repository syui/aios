// ネットワーク: イーサネットの口 (Nic: virtio-net か、なければ PC の Realtek の r8169、USB の ax88772) を smoltcp (TCP/IP)
// につなぐ。口は起動のあとで現れてもよく (attach)、抜けてもよい (detach: USB)。ないあいだも lo と、ソケットはいる
// アドレスは DHCP でもらう (Linux の ip=dhcp のように、カーネルの中で)。
// もらった DNS は /proc/net/pnp に出す (/etc/resolv.conf はそこへのリンク)
// アドレスを手で決める (ioctl の SIOCSIFADDR、ip addr add、networkd) と DHCP はやめる。
// 0.0.0.0 にすると DHCP にもどす。インターフェースは 1 つ (eth0)
// ループバック: 127.0.0.1/8 もいつも持ち、自分あて (127.x と自分のアドレス) のフレームは
// virtio に出さずに受け取りの列へもどす (ARP も自分で答える)
// IPv6: eth0 の番地と道は addrconf.rs (link-local と RA からの SLAAC)。それを smoltcp に渡し (sync6)、RS を出す。
// 自分の IPv6 の番地あてのフレーム (と、それを問う NS) も受け取りの列へ。NS / NA / RA は近くの番地の表に (netlink.rs)、
// eth0 から来た ICMPv6 のエラーは poll のあとで inet.rs に
use crate::cell::Bkl;
use crate::defrag;
use crate::nfhook::Stage;
use crate::proc;
use crate::timer;
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, IpAddress, IpCidr, Ipv4Address};

use smoltcp::socket::dhcpv4;
use smoltcp::wire::Ipv4Cidr;

struct Orphan {
    /// 相手の FIN を待つのをやめる時刻 (uptime_ns。0 はまだ FIN_WAIT2 でない)
    until: u64,
    /// 閉じた人の NET の番号
    net: u64,
    /// 自分のポート、相手のポートと番地
    ends: Option<(u16, u16, smoltcp::wire::IpAddress)>,
}

/// 閉じたあとの、外とのつながり
#[derive(Default)]
struct Orphans {
    of: BTreeMap<SocketHandle, Orphan>,
    /// ends の順
    ends: alloc::collections::BTreeSet<(u16, u16, smoltcp::wire::IpAddress, SocketHandle)>,
    /// NET ごとの数
    nets: BTreeMap<u64, usize>,
}

impl Orphans {
    fn insert(&mut self, h: SocketHandle, o: Orphan) {
        self.remove(h);
        *self.nets.entry(o.net).or_insert(0) += 1;
        if let Some((port, dport, addr)) = o.ends {
            self.ends.insert((port, dport, addr, h));
        }
        self.of.insert(h, o);
    }

    fn remove(&mut self, h: SocketHandle) {
        let Some(o) = self.of.remove(&h) else { return };
        if let Some((port, dport, addr)) = o.ends {
            self.ends.remove(&(port, dport, addr, h));
        }
        if let Some(n) = self.nets.get_mut(&o.net) {
            *n -= 1;
            if *n == 0 {
                self.nets.remove(&o.net);
            }
        }
    }
}

pub struct Net {
    pub iface: Interface,
    pub sockets: SocketSet<'static>,
    dev: NetDev,
    /// close されたが、まだ FIN のやりとりが残っている TCP
    orphans: Orphans,
    /// DHCP のソケット (アドレスを手で決めたら None)
    dhcp: Option<SocketHandle>,
    /// DHCP でもらったもの、または手で決めたもの (dns は DHCP でもらっていたもの)
    pub lease: Option<Lease>,
    /// smoltcp に渡した IPv6 の番地と道の版 (addrconf::generation)
    v6gen: u64,
}

#[derive(Clone)]
pub struct Lease {
    pub addr: Ipv4Cidr,
    pub router: Option<Ipv4Address>,
    pub dns: Vec<Ipv4Address>,
}

static NET: Bkl<Option<Net>> = Bkl::new(None);

pub fn now() -> Instant {
    Instant::from_micros((timer::uptime_ns() / 1000) as i64)
}

/// 口をつなぐバスの装置 (/sys と netlink): virtio の番号 (virtioN) か、PCI の装置 (pci::devs の番号)、USB の口 (usb.rs の
/// buses のバスと装置の番号、bInterfaceNumber)
#[derive(Clone, Copy)]
pub enum Parent {
    Virtio(Option<usize>),
    Pci(usize),
    Usb(u8, u8, u8),
}

/// イーサネットの口のドライバ (Linux の net_device_ops)。フレームは宛先の MAC から (FCS なし)
pub trait Nic {
    fn mac(&self) -> [u8; 6];
    /// 自分の割り込み (なければ、ドライバが net::intr を呼ぶ: USB)
    fn irq(&self) -> Option<u32> {
        None
    }
    fn parent(&self) -> Parent;
    fn link(&self) -> bool;
    /// リンクの速さ (Mbit/s) と、全二重か (分からなければ None)
    fn speed(&self) -> Option<(u32, bool)> {
        None
    }
    /// 割り込みを受けた: リンクか設定が変わっていれば true (config_changed へ)
    fn intr(&mut self) -> bool;
    /// 割り込みのあとの poll が終わった
    fn intr_done(&mut self) {}
    fn recv(&mut self) -> Option<Vec<u8>>;
    fn can_send(&mut self) -> bool;
    /// can_send のあとで
    fn send(&mut self, f: &[u8]);
    /// 受けるフレームの選びかた: promisc、allmulti と、マルチキャストの番地
    fn set_rx_mode(&mut self, promisc: bool, allmulti: bool, mc: &[[u8; 6]]);
    /// まわりに番地を知らせるように言われているか (仮想機械がうつったとき) と、知らせ終わった
    fn announce(&self) -> bool {
        false
    }
    fn ack_announce(&mut self) {}
}

/// 口と、自分あてのフレームの列 (ループバック。入れるときにファイアウォールを通してある)
pub struct NetDev {
    /// eth0 の口 (なければ eth0 はない)
    nic: Option<Box<dyn Nic>>,
    lo: VecDeque<Vec<u8>>,
    /// 組あてに送ったものの折りかえし (mc_loop: eth0 で受けたもの。lo の数には入れない)
    looped: VecDeque<Vec<u8>>,
    mac: [u8; 6],
    /// eth0 へ出すのを待つフレーム (virtio-net の送る入れ物は 16 こ: 断片がそれより多いとき。flush で出す)
    txq: VecDeque<Vec<u8>>,
    /// リンク (virtio-net の status の LINK_UP: carrier) と、上がった・下がった数 (Linux の carrier_up_count と
    /// carrier_down_count。virtnet_probe はいちど carrier を下げてから status を読む)
    link: bool,
    ups: u32,
    downs: u32,
    /// 装置に渡したマルチキャストの番地の表 (変われば受けるフレームの選びかたを送りなおす: rx_mode_sync)
    mc_sent: Option<Vec<[u8; 6]>>,
    /// この回の poll で、あといくつ口から受けてよいか (Linux の netdev_budget)
    budget: u32,
}

/// 1 回に口から受けるフレームの数と、つづけてよい時間 (Linux の netdev_budget の 300 と、netdev_budget_usecs)。来るだけ
/// 受けると、小さいフレームをたくさん送られるあいだ、大きなロックを放せず、*_LATER の列ものびつづける。のこりは次の
/// tick (か、次の割り込みやソケットの読み書き) で
const BUDGET: u32 = 300;
const BUDGET_NS: u64 = 2_000_000;
static MORE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// 送り待ちの列がこれより長ければ smoltcp に送らせない
const TXQ_MAX: usize = 64;

/// 断片のたのみ (udp6_send が入れる: IPV6_MTU_DISCOVER が PROBE からのソケットは path MTU ではなく口の MTU で断片に
/// するかを決め、IPV6_MTU の frag_size がそれより小さければ断片の大きさはそれで: ip6_skb_dst_mtu と ip6_setup_cork)。
/// (送り元、あて先、送り元のポート、あて先のポート、断片にするかを決める MTU、断片の大きさの MTU)
type FragHint = (u128, u128, u16, u16, u32, u32);
static FRAG_HINT: Bkl<Vec<FragHint>> = Bkl::new(Vec::new());

pub fn frag_hint(src: u128, dst: u128, sport: u16, dport: u16, limit: u32, chunk: u32) {
    let v = FRAG_HINT.get();
    v.retain(|x| (x.0, x.1, x.2, x.3) != (src, dst, sport, dport));
    if v.len() >= 16 {
        v.remove(0);
    }
    v.push((src, dst, sport, dport, limit, chunk));
}

/// IPv6 のフレームの (断片にするかを決める MTU、断片の大きさの MTU)。ほどけない頭の長さと、その次の頭の番号のあるところも
fn v6_mtus(ip: &[u8]) -> (usize, usize, usize, usize) {
    let dst = u128::from_be_bytes(ip[24..40].try_into().unwrap());
    let (mut hlen, mut nh_at) = (40, 6);
    if ip[6] == 0 && ip.len() > 41 {
        hlen += (ip[41] as usize + 1) * 8;
        nh_at = 40;
    }
    let limit = (crate::addrconf::path_mtu(dst) as usize).min(1500);
    if ip[nh_at] == 17 && ip.len() >= hlen + 4 {
        let src = u128::from_be_bytes(ip[8..24].try_into().unwrap());
        let (sp, dp) = (u16::from_be_bytes([ip[hlen], ip[hlen + 1]]), u16::from_be_bytes([ip[hlen + 2], ip[hlen + 3]]));
        if let Some(h) = FRAG_HINT.get().iter().find(|x| (x.0, x.1, x.2, x.3) == (src, dst, sp, dp)) {
            return ((h.4 as usize).min(1500), (h.5 as usize).min(1500), hlen, nh_at);
        }
    }
    (limit, limit, hlen, nh_at)
}

/// IPv4 の断片の identification (ip_select_ident のかわり)
static IP_ID: AtomicU32 = AtomicU32::new(0);

/// eth0 に出すフレーム f が MTU より大きければ断片に (Linux の ip6_fragment と ip_fragment)。IPv6 は path MTU (packet too
/// big で下がったもの、なければ eth0 の mtu) をこえるもの: hop-by-hop のうしろに Fragment ヘッダ、上の層は
/// ((MTU - 頭) & !7) - 8 バイトずつ (IPV6_MTU の frag_size があればその MTU で)、identification はでたらめ。IPv4 は
/// 1500 をこえるもの: (1500 - 頭) & !7 バイトずつ、DF をはずして MF と offset。分けられないもの (頭が MTU をこえる) と、
/// 分けたあとも入れ物 (1514) より大きいものは出さない
fn fragments(f: Vec<u8>) -> Vec<Vec<u8>> {
    const MAX: usize = 1514;
    let v6 = ipv6_ok(&f);
    let ip = &f[14..];
    if v6 {
        let ip = &ip[..40 + u16::from_be_bytes([ip[4], ip[5]]) as usize];
        // ほどけない頭 (IPv6 の頭と hop-by-hop) の長さ hlen、nh_at はその次の頭の番号のあるところ
        let (limit, mtu, hlen, nh_at) = v6_mtus(ip);
        if ip.len() <= limit {
            return alloc::vec![f];
        }
        let mut out = Vec::new();
        if mtu < hlen + 16 {
            return out;
        }
        let per = ((mtu - hlen) & !7) - 8;
        let id = crate::rand::u32();
        let rest = &ip[hlen..];
        let mut off = 0;
        while off < rest.len() {
            let n = per.min(rest.len() - off);
            let more = off + n < rest.len();
            let mut fr = Vec::with_capacity(14 + hlen + 8 + n);
            fr.extend_from_slice(&f[..14]);
            fr.extend_from_slice(&ip[..hlen]);
            fr[14 + 4..14 + 6].copy_from_slice(&((hlen - 40 + 8 + n) as u16).to_be_bytes());
            fr[14 + nh_at] = 44;
            fr.extend_from_slice(&[ip[nh_at], 0]);
            fr.extend_from_slice(&(off as u16 | more as u16).to_be_bytes());
            fr.extend_from_slice(&id.to_be_bytes());
            fr.extend_from_slice(&rest[off..off + n]);
            out.push(fr);
            off += n;
        }
        return out;
    }
    if f.len() <= MAX {
        return alloc::vec![f];
    }
    let mut out = Vec::new();
    if ipv4_ok(&f) {
        let ihl = (ip[0] & 15) as usize * 4;
        let ip = &ip[..u16::from_be_bytes([ip[2], ip[3]]) as usize];
        let per = (1500 - ihl) & !7;
        let mut id = u16::from_be_bytes([ip[4], ip[5]]);
        if id == 0 {
            id = (IP_ID.fetch_add(1, Ordering::Relaxed) as u16).wrapping_add(crate::rand::u32() as u16) | 1;
        }
        let rest = &ip[ihl..];
        let mut off = 0;
        while off < rest.len() {
            let n = per.min(rest.len() - off);
            let more = off + n < rest.len();
            let mut fr = Vec::with_capacity(14 + ihl + n);
            fr.extend_from_slice(&f[..14]);
            fr.extend_from_slice(&ip[..ihl]);
            fr.extend_from_slice(&rest[off..off + n]);
            let h = &mut fr[14..14 + ihl];
            h[2..4].copy_from_slice(&((ihl + n) as u16).to_be_bytes());
            h[4..6].copy_from_slice(&id.to_be_bytes());
            h[6..8].copy_from_slice(&(((off / 8) as u16) | if more { 0x2000 } else { 0 }).to_be_bytes());
            h[10..12].fill(0);
            let sum = crate::nfhook::csum_fold(crate::nfhook::csum_add(0, h));
            h[10..12].copy_from_slice(&sum.to_be_bytes());
            out.push(fr);
            off += n;
        }
    }
    out.retain(|x| x.len() <= MAX);
    out
}

/// eth0 のいまのアドレス (自分あてかを見分ける。なければ 0)、ネットマスクの長さ、ゲートウェイ (ファイアウォールが
/// smoltcp の poll の中から見るので、Net を通さずに)
static ETH_ADDR: AtomicU32 = AtomicU32::new(0);
static ETH_PREFIX: AtomicU32 = AtomicU32::new(0);
static ETH_GW: AtomicU32 = AtomicU32::new(0);

pub fn eth_addr() -> u32 {
    ETH_ADDR.load(Ordering::Relaxed)
}

/// netlink で足した IPv4 の番地 (ip addr add: inet_rtm_newaddr)。lease (DHCP か SIOCSIFADDR の番地) のほかに。どれが
/// primary でどれが secondary か (同じ網の 2 つ目) は netlink.rs が決める
#[derive(Clone)]
pub struct Addr4 {
    pub addr: u32,
    pub prefix: u8,
    /// IFA_BROADCAST (0 はなし)
    pub brd: u32,
    pub label: alloc::string::String,
    /// IFA_F_* (IFA_F_PERMANENT と IFA_F_NOPREFIXROUTE など。SECONDARY は netlink.rs が)
    pub flags: u32,
    pub proto: u8,
    pub scope: u8,
    /// lifetime (秒、u32::MAX はいつまでも。tstamp から数える)
    pub valid: u32,
    pub preferred: u32,
    /// 作った時刻と lifetime を決めた時刻 (ミリ秒、now)
    pub cstamp: u64,
    pub tstamp: u64,
}

static ADDRS4: Bkl<Vec<Addr4>> = Bkl::new(Vec::new());
/// ADDRS4 の数 (フレームごとの自分あてのたしかめを、ないときは速く)
static ADDRS4_N: AtomicU32 = AtomicU32::new(0);

pub fn extra4() -> Vec<Addr4> {
    if ADDRS4_N.load(Ordering::Relaxed) == 0 {
        return Vec::new();
    }
    ADDRS4.get().clone()
}

/// eth0 の IPv4 の番地か (lease と netlink で足したもの)
pub fn is_eth_addr(a: u32) -> bool {
    a != 0 && (a == ETH_ADDR.load(Ordering::Relaxed) || (ADDRS4_N.load(Ordering::Relaxed) != 0 && ADDRS4.get().iter().any(|x| x.addr == a)))
}

/// netlink で足した番地を入れかえて smoltcp にも
pub fn set_extra4(v: Vec<Addr4>) {
    ADDRS4_N.store(v.len() as u32, Ordering::Relaxed);
    *ADDRS4.get() = v;
    if let Some(n) = get() {
        let v4 = n.lease.as_ref().map(|l| l.addr);
        set_addrs(&mut n.iface, v4);
    }
}

/// lease (DHCP か SIOCSIFADDR の番地) を消す (ip addr del でその番地を: DHCP もやめる。ゲートウェイも)
pub fn clear_lease() {
    let Some(n) = get() else { return };
    if let Some(h) = n.dhcp.take() {
        n.sockets.remove(h);
    }
    n.lease = None;
    n.iface.routes_mut().remove_default_ipv4_route();
    set_gw(None);
    set_addrs(&mut n.iface, None);
}

/// 送り元 (あて先 dst への道の prefsrc。netlink で足した番地がなければ eth0 のもの)
pub fn src4(dst: u32) -> u32 {
    if ADDRS4_N.load(Ordering::Relaxed) == 0 {
        return eth_addr();
    }
    crate::netlink::src_for(dst).unwrap_or_else(eth_addr)
}

/// IPv4 の dst へ出せるか (127.0.0.0/8 か、番地があって、口の網の中か、ゲートウェイを通る道がある)。なければ道がない: ENETUNREACH
/// (出してしまうと、smoltcp がだまって捨てて、つなぐ人は時間切れまで待つ)
pub fn routed4(dst: u32) -> bool {
    if dst >> 24 == 127 {
        return true;
    }
    let (a, p) = (eth_addr(), eth_prefix() as u32);
    // 組あてとブロードキャストは、口だけで決まる
    if ETH_GW.load(Ordering::Relaxed) != 0 || dst >> 28 == 0xe || dst == u32::MAX {
        return src4(dst) != 0;
    }
    // 既定の道がない: 口の網の中か、足した番地か足した道 (ip addr add、ip route add) のもの
    (a != 0 && p != 0 && (dst ^ a) >> (32 - p) == 0) || crate::netlink::src_for(dst).is_some()
}

pub fn eth_prefix() -> u8 {
    ETH_PREFIX.load(Ordering::Relaxed) as u8
}

pub fn eth_gateway() -> u32 {
    ETH_GW.load(Ordering::Relaxed)
}

fn set_gw(r: Option<Ipv4Address>) {
    ETH_GW.store(r.map_or(0, |a| u32::from_be_bytes(a.octets())), Ordering::Relaxed);
}

/// ファイアウォールが返した ICMP のエラーで、smoltcp の外 (inet.rs) のソケットに届けるもの (poll のあとで)
static ICMP_LATER: Bkl<Vec<Vec<u8>>> = Bkl::new(Vec::new());
/// eth0 から来た ICMPv6 のエラー (IPv6 の頭から): smoltcp は TCP と UDP のソケットに当てないので、poll のあとで inet.rs に
static ICMP6_LATER: Bkl<Vec<Vec<u8>>> = Bkl::new(Vec::new());
/// eth0 から来たマルチキャストの UDP (eth0 が入っている組あてのもの。IPv6 の頭から): smoltcp は 1 つのソケットにしか
/// わたさず、ソケットが入れた組も知らないので、poll のあとで inet.rs が同じポートのソケットみなに
static MC6_LATER: Bkl<Vec<Vec<u8>>> = Bkl::new(Vec::new());
/// IPv4 のものも (eth0 が入っている組あての UDP: igmp.rs)
static MC4_LATER: Bkl<Vec<Vec<u8>>> = Bkl::new(Vec::new());
/// smoltcp が出したフレーム (MAC の頭から。断片ならはじめのもの) と、lo に流したものか: 送った時刻を待っている
/// ソケット (eth0 への UDP、raw と ping) がある (TXTS_WAIT) ときだけ写して、poll のあとで inet.rs の tx_ts_frame に
/// (Linux の __dev_queue_xmit と start_xmit / loopback_xmit の skb_tx_timestamp)
static TXTS_LATER: Bkl<Vec<(Vec<u8>, bool)>> = Bkl::new(Vec::new());
/// 自分あての IPv4 の ICMP のエラー (IP の頭から) と受けた口: poll のあとで raw と ping のソケット (socket.rs の
/// icmp_err) と UDP とつなぐ途中の TCP (inet.rs の icmp4_sock) に
static ICMP4_LATER: Bkl<Vec<(Vec<u8>, u32)>> = Bkl::new(Vec::new());
pub static TXTS_WAIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// 送り受けの数 (eth0 と lo): 受けたバイト, 受けたフレーム, 出したバイト, 出したフレーム
static ETH_STATS: [core::sync::atomic::AtomicU64; 4] = [const { core::sync::atomic::AtomicU64::new(0) }; 4];
static LO_STATS: [core::sync::atomic::AtomicU64; 4] = [const { core::sync::atomic::AtomicU64::new(0) }; 4];

fn count(lo: bool, rx: bool, len: usize) {
    let s = if lo { &LO_STATS } else { &ETH_STATS };
    let i = if rx { 0 } else { 2 };
    s[i].fetch_add(len as u64, Ordering::Relaxed);
    s[i + 1].fetch_add(1, Ordering::Relaxed);
}

/// むすんだ口から出して、だれも受けないもの (inet.rs): lo は出して受けたところで捨てる (自分の番地でない)、eth0 は
/// 外へ出たことにする (127.0.0.0/8 や ::1 へ: ルーターが捨てる)
pub fn drop_sent(lo: bool, len: usize) {
    count(lo, false, len);
    if lo {
        count(true, true, len);
    }
}

/// (受けたバイト, 受けたフレーム, 出したバイト, 出したフレーム) (/sys/class/net と /proc/net/dev)
pub fn stats(lo: bool) -> [u64; 4] {
    let s = if lo { &LO_STATS } else { &ETH_STATS };
    [0, 1, 2, 3].map(|i| s[i].load(Ordering::Relaxed))
}

/// 127.0.0.0/8 か eth0 のアドレス
fn is_local(ip: &[u8]) -> bool {
    ip[0] == 127 || is_eth_addr(u32::from_be_bytes([ip[0], ip[1], ip[2], ip[3]]))
}

/// 自分の番地 (::1 も) あての ICMPv6 のエラー (type が 128 より小さいもの) のフレームか: inet.rs の icmp6_error に渡す
fn icmp6_err_to_me(f: &[u8]) -> bool {
    let to_me = crate::addrconf::to_me;
    f.len() >= 54 + 48 && f[12..14] == [0x86, 0xdd] && f[20] == 58 && f[54] < 128 && to_me(u128::from_be_bytes(f[38..54].try_into().unwrap()))
}

/// ICMP のエラー (到達不能、source quench、時間切れ、parameter problem) の断片でない、チェックサムの合うフレームか (raw
/// と ping のソケットに: poll のあとで socket.rs の icmp_err)
fn icmp4_err(f: &[u8]) -> bool {
    let at = 14 + f.get(14).map_or(0, |b| (b & 15) as usize * 4);
    ipv4_ok(f) && f[23] == 1 && matches!(f[20..22], [0 | 0x40, 0]) && f.get(at).is_some_and(|t| matches!(t, 3 | 4 | 11 | 12)) && {
        let end = 14 + u16::from_be_bytes([f[16], f[17]]) as usize;
        f.get(at..end).is_some_and(|b| crate::nfhook::csum_fold(crate::nfhook::csum_add(0, b)) == 0)
    }
}

/// 出すフレームが自分あてか (IPv4 の宛先、ARP の問い合わせ先、IPv6 の宛先と NS の問い合わせ先で見る)
fn loops_back(f: &[u8]) -> bool {
    if f.len() < 14 {
        return false;
    }
    let mine6 = |b: &[u8]| crate::addrconf::to_me(u128::from_be_bytes(b.try_into().unwrap()));
    match u16::from_be_bytes([f[12], f[13]]) {
        0x0800 if f.len() >= 34 => is_local(&f[30..34]),
        0x0806 if f.len() >= 42 => is_local(&f[38..42]),
        // NS (ICMPv6 の 135) は問い合わせる番地 (target) で
        0x86dd if f.len() >= 54 => mine6(&f[38..54]) || (f.len() >= 78 && f[20] == 58 && f[54] == 135 && mine6(&f[62..78])),
        _ => false,
    }
}

impl Device for NetDev {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _t: Instant) -> Option<(Rx, Tx<'_>)> {
        if let Some(frame) = self.lo.pop_front() {
            count(true, true, frame.len());
            return Some((Rx(frame), Tx(self)));
        }
        if let Some(frame) = self.looped.pop_front() {
            return Some((Rx(frame), Tx(self)));
        }
        loop {
            self.flush();
            if self.txq.len() >= TXQ_MAX || self.budget == 0 {
                return None;
            }
            let mut frame = self.nic.as_mut()?.recv()?;
            self.budget -= 1;
            count(false, true, frame.len());
            if !self.sound(&frame) {
                continue;
            }
            // ARP は近くの番地の表に (netlink の RTM_GETNEIGH。自分の MAC あてなら PACKET_HOST)
            if frame.len() >= 14 && frame[12..14] == [8, 6] {
                crate::netlink::arp_in(&frame, frame[..6] == self.mac);
            }
            // ファイアウォール (PRE_ROUTING と LOCAL_IN)。落とせば次のフレームを。断片はそろうまで待つ (defrag.rs)
            if self.is_frag(&frame) {
                match self.defrag(frame) {
                    Some(f) => frame = f,
                    None => continue,
                }
            } else if !self.filter_in(&mut frame, Stage::Both) {
                continue;
            }
            // 決まり (PRE_ROUTING) を通ったあとの、道の見なおし (ip_route_input_noref と ip6_route_input)
            if !routed(&frame) {
                continue;
            }
            // 自分あての ICMP のエラー
            if icmp4_err(&frame) && is_eth_addr(u32::from_be_bytes([frame[30], frame[31], frame[32], frame[33]])) {
                ICMP4_LATER.get().push((frame[14..].to_vec(), crate::netlink::ETH_INDEX as u32));
            }
            // IPv4 のマルチキャスト (決まりを通ったもの。断片でないもの): IGMP は igmp.rs が読み (smoltcp にもわたす)、
            // eth0 が入っている組あての UDP は、その送り元を受けるなら (ip_check_mc_rcu: 送り元のしぼり) inet.rs が同じ
            // ポートのソケットみなに
            if ipv4_ok(&frame) && frame[23] == 2 {
                crate::igmp::rx(crate::netlink::ETH_INDEX, &frame[14..]);
            }
            if ipv4_ok(&frame) && frame[23] == 17 && matches!(frame[20..22], [0 | 0x40, 0]) {
                let src = u32::from_be_bytes([frame[26], frame[27], frame[28], frame[29]]);
                let dst = u32::from_be_bytes([frame[30], frame[31], frame[32], frame[33]]);
                if crate::igmp::is_multicast(dst) && crate::igmp::has(crate::netlink::ETH_INDEX, dst) {
                    if crate::igmp::accepts(crate::netlink::ETH_INDEX, dst, src) {
                        let tot = 14 + u16::from_be_bytes([frame[16], frame[17]]) as usize;
                        MC4_LATER.get().push(frame[14..tot].to_vec());
                    }
                    continue;
                }
            }
            // IPv6 (決まりを通ったもの): RA は addrconf が読み、NS / NA / RA は近くの番地の表に (どれも smoltcp にもわたす)
            if frame.len() >= 54 && frame[12..14] == [0x86, 0xdd] {
                crate::addrconf::rx(&frame);
                crate::netlink::nd_in(&frame, frame[..6] == self.mac);
                // ICMPv6 のエラー (type が 128 より小さいもの) で自分あてのもの
                if icmp6_err_to_me(&frame) {
                    ICMP6_LATER.get().push(frame[14..].to_vec());
                }
                if ipv6_ok(&frame) && frame[20] == 17 && frame[38] == 0xff && mc_joined(u128::from_be_bytes(frame[38..54].try_into().unwrap())) {
                    let tot = 54 + u16::from_be_bytes([frame[18], frame[19]]) as usize;
                    MC6_LATER.get().push(frame[14..tot].to_vec());
                    continue;
                }
            }
            return Some((Rx(frame), Tx(self)));
        }
    }

    fn transmit(&mut self, _t: Instant) -> Option<Tx<'_>> {
        self.flush();
        (self.txq.len() < TXQ_MAX).then_some(Tx(self))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ethernet;
        c.max_transmission_unit = 1514;
        c
    }
}

pub struct Rx(Vec<u8>);

impl RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

pub struct Tx<'a>(&'a mut NetDev);

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        // 先に作ってみて、自分あてなら受け取りの列へ、ほかは virtio へ (どちらもファイアウォールを通ったものだけ)
        let mut buf = alloc::vec![0u8; len];
        let r = f(&mut buf);
        if loops_back(&buf) {
            if self.0.filter_out(&mut buf, true) {
                count(true, false, len);
                // 自分から自分への ICMPv6 のエラー (raw の ICMPv6 で作った packet too big など) も、eth0 から来たものと
                // 同じく inet.rs に (Linux は lo で受けて icmpv6_rcv)
                if icmp6_err_to_me(&buf) {
                    ICMP6_LATER.get().push(buf[14..].to_vec());
                }
                if icmp4_err(&buf) {
                    ICMP4_LATER.get().push((buf[14..].to_vec(), crate::netlink::LO_INDEX as u32));
                }
                if TXTS_WAIT.load(Ordering::Relaxed) {
                    TXTS_LATER.get().push((buf.clone(), true));
                }
                self.0.lo.push_back(buf);
            }
        } else if len >= 14 && buf[12..14] == [0x86, 0xdd] && crate::addrconf::eth_off() {
            // eth0 の IPv6 は切ってある (ip6_output の disable_ipv6: だまって捨てる)
        } else if self.0.filter_out(&mut buf, false) {
            if len >= 14 && buf[12..14] == [8, 6] {
                crate::netlink::arp_out(&buf);
            }
            if len >= 54 && buf[12..14] == [0x86, 0xdd] {
                crate::netlink::nd_out(&buf);
            }
            // MTU より大きければ断片に (決まりはまるごとのものを見た: Linux も断片にするのは POST_ROUTING のあと)
            let frags = fragments(buf);
            if let Some(f) = frags.first().filter(|_| TXTS_WAIT.load(Ordering::Relaxed)) {
                TXTS_LATER.get().push((f.clone(), false));
            }
            self.0.txq.extend(frags);
            self.0.flush();
        }
        r
    }
}

/// IPv4 のパケット (決まりに通せるもの: ipv4_ok) を aios が受けるか (Linux の ip_route_input_slow と ip_mc_validate_source):
/// 送り元が 127/8、組、255.255.255.255、自分の番地のものと、0.0.0.0 のもの (255.255.255.255 あて、224.0.0.x あて、組あての
/// IGMP のほか) は受けない (martian source。127/8 が外から来たのを受けると、ローカルだけのつもりのサービスがだまされる)。
/// あて先は、自分の番地 (secondary も) か、broadcast か、組。looped は、自分の
/// 組あてのものの折りかえし (mc_loop: 送り元が自分でよい)
fn to_us4(ip: &[u8], looped: bool) -> bool {
    use crate::nfhook::is_bcast_or_mcast;
    let be32 = |o: usize| u32::from_be_bytes(ip[o..o + 4].try_into().unwrap());
    let (src, dst) = (be32(12), be32(16));
    let group = dst >> 28 == 0xe;
    let zero_ok = dst == u32::MAX || dst >> 8 == 0xe0_0000 || (group && ip[9] == 2);
    if src >> 24 == 127 || src >> 28 == 0xe || src == u32::MAX || (is_eth_addr(src) && !looped) || (src == 0 && !zero_ok) || dst >> 24 == 127 {
        return false;
    }
    is_eth_addr(dst) || is_bcast_or_mcast(dst) || (ADDRS4_N.load(Ordering::Relaxed) != 0 && ADDRS4.get().iter().any(|x| dst == x.brd || (x.prefix < 31 && dst == x.addr | u32::MAX >> x.prefix)))
}

/// DHCP の答え (UDP 67 → 68)。まだ番地がないときも受ける (Linux の DHCP は AF_PACKET で受ける)
fn dhcp_reply(ip: &[u8]) -> bool {
    let ihl = (ip[0] & 15) as usize * 4;
    ip[9] == 17 && ip[6] & 0x1f == 0 && ip[7] == 0 && ip.len() >= ihl + 4 && ip[ihl..ihl + 4] == [0, 67, 0, 68]
}

/// 決まりを通ったフレームを、このあと (RA、近所さがし、smoltcp) に渡してよいか: aios あてのもの (IP のほかは、そのまま)
fn routed(f: &[u8]) -> bool {
    match f[12..14] {
        [8, 0] => to_us4(&f[14..], false) || (dhcp_reply(&f[14..]) && f[26] != 127 && f[30] != 127),
        [0x86, 0xdd] => {
            // まだ使えない番地 (DAD のとちゅう) あては、近所さがしなどの ICMPv6 だけ
            let dst = u128::from_be_bytes(f[38..54].try_into().unwrap());
            crate::addrconf::is_mine(dst) || if dst >> 120 == 0xff { mc_joined(dst) } else { crate::nfhook::v6_l4(&f[14..]).is_some_and(|x| x.1 == 58) }
        }
        _ => true,
    }
}

/// IPv4 のフレームなら、IP の頭がおかしくないか (版、長さ、頭のチェックサム)。おかしいものは捨てる (sound。Linux の
/// ip_rcv_core もフックの前に)
fn ipv4_ok(f: &[u8]) -> bool {
    if f.len() < 34 || u16::from_be_bytes([f[12], f[13]]) != 0x0800 {
        return false;
    }
    let ip = &f[14..];
    let ihl = (ip[0] & 15) as usize * 4;
    let tot = u16::from_be_bytes([ip[2], ip[3]]) as usize;
    ip[0] >> 4 == 4 && ihl >= 20 && tot >= ihl && tot <= ip.len() && crate::nfhook::csum_fold(crate::nfhook::csum_add(0, &ip[..ihl])) == 0
}

/// IPv6 のフレームなら、頭がおかしくないか (版と長さ: ip6_rcv_core)
fn ipv6_ok(f: &[u8]) -> bool {
    f.len() >= 54 && f[12..14] == [0x86, 0xdd] && f[14] >> 4 == 6 && 54 + u16::from_be_bytes([f[18], f[19]]) as usize <= f.len()
}

/// eth0 から受けるマルチキャスト (ipv6_chk_mcast_addr: eth0 が入っている組)。interface-local (ff01::) と scope 0 は外から
/// 来たら捨てる (ip6_rcv_core: RFC 4291 の 2.7)
fn mc_joined(a: u128) -> bool {
    (a >> 112) & 0xf >= 2 && crate::addrconf::mc_has(crate::netlink::ETH_INDEX, a)
}

/// IPv6 の外への (送るときに決まりを通した) raw の ICMPv6 のパケット: filter_out は通しなおさない
static RAW6_PASSED: Bkl<Vec<Vec<u8>>> = Bkl::new(Vec::new());

pub fn raw6_passed(ip: Vec<u8>) {
    let v = RAW6_PASSED.get();
    if v.len() >= 16 {
        v.remove(0);
    }
    v.push(ip);
}

/// 自分あてのもの (IPv6 の頭から: ファイアウォールが返した ICMPv6 や RST) を受け取りの列に (raw のソケットと smoltcp が
/// 受ける)。ICMPv6 のエラーは poll のあとで inet.rs にも
pub fn inject6(ip: Vec<u8>) {
    let Some(n) = get() else { return };
    inject_to(n, ip);
}

/// raw のソケットが組あてに送ったものの折りかえし (IP の頭から。ip_mc_output と ip6_finish_output2 の
/// dev_loopback_xmit: IP_MULTICAST_LOOP で、eth0 がその組のその送り元を受けるとき)。eth0 で受けたものとして
/// PRE_ROUTING と LOCAL_IN に通して smoltcp に渡す (raw のソケットが受け、ICMPv6 の echo には答える。IPv4 の組あての
/// echo には答えない: icmp_echo_ignore_broadcasts)
pub fn mc_loop(ip: &[u8]) {
    let Some(n) = get() else { return };
    let v6 = ip[0] >> 4 == 6;
    let mut f = Vec::with_capacity(14 + ip.len());
    // 組の MAC (IPv6 は 33:33 と下の 32 ビット、IPv4 は 01:00:5e と下の 23 ビット)
    if v6 {
        f.extend_from_slice(&[0x33, 0x33]);
        f.extend_from_slice(&ip[36..40]);
    } else {
        f.extend_from_slice(&[1, 0, 0x5e, ip[17] & 0x7f, ip[18], ip[19]]);
    }
    f.extend_from_slice(&n.dev.mac);
    f.extend_from_slice(if v6 { &[0x86, 0xdd] } else { &[0x08, 0x00] });
    f.extend_from_slice(ip);
    if n.dev.filter_in(&mut f, Stage::Both) {
        n.dev.looped.push_back(f);
    }
}

/// smoltcp が受ける組 (224.0.0.1、ff02::1、solicited-node のほか): eth0 が入っている組 (ソケットが入ったもの。
/// ip_check_mc_rcu と ip6_mc_input の ipv6_chk_mcast_addr)
fn host_groups(a: IpAddress) -> bool {
    match a {
        IpAddress::Ipv4(g) => crate::igmp::has(crate::netlink::ETH_INDEX, g.to_bits()),
        IpAddress::Ipv6(g) => mc_joined(g.to_bits()),
    }
}

/// inject6 と、IPv4 の ICMP のエラー (受け取りの列と、poll のあとで inet.rs に)
fn inject_to(n: &mut Net, ip: Vec<u8>) {
    let v6 = ip.first().is_some_and(|b| b >> 4 == 6);
    if v6 && ip.len() > 40 && ip[6] == 58 && ip[40] < 128 {
        ICMP6_LATER.get().push(ip.clone());
    }
    if !v6 && ip.len() > 20 && ip[9] == 1 && matches!(ip[(ip[0] & 15) as usize * 4], 3 | 11) {
        ICMP_LATER.get().push(ip.clone());
    }
    let mut f = Vec::with_capacity(14 + ip.len());
    f.extend_from_slice(&n.dev.mac);
    f.extend_from_slice(&n.dev.mac);
    f.extend_from_slice(if v6 { &[0x86, 0xdd] } else { &[0x08, 0x00] });
    f.extend_from_slice(&ip);
    n.dev.lo.push_back(f);
}

/// 近所さがしが MAX_PROBES (3) 度答えをもらえず、smoltcp が捨てたパケット (IP の頭から) に、Linux と同じく自分から自分へ
/// 「たどりつけない」を返す (neigh_invalidate → arp_error_report / ndisc_error_report → ipv4_link_failure の
/// icmp_send (ICMP_HOST_UNREACH)、ip6_link_failure の icmpv6_send (ICMPV6_ADDR_UNREACH))。送り元とあて先は、捨てた
/// パケットの送り元 (自分)。中身は捨てたものの頭から (IPv4 は ICMP のパケットが 576 バイト、IPv6 は 1280 バイトまで)。
/// ICMP のエラーと、断片の 2 つめから先には返さない。受けるのは raw のソケットと、送った TCP (connect が
/// EHOSTUNREACH) と UDP (つないだもの)
fn link_failure(n: &mut Net, p: &[u8]) {
    use crate::nfhook::{csum_add, csum_fold};
    match p.first().map(|b| b >> 4) {
        Some(4) if p.len() >= 20 => {
            let ihl = (p[0] & 15) as usize * 4;
            if p.len() < ihl || u16::from_be_bytes([p[6], p[7]]) & 0x1fff != 0 {
                return;
            }
            // icmp_pointers の error のもの (到達不能、source quench、redirect、時間切れ、parameter problem)
            if p[9] == 1 && p.get(ihl).is_some_and(|&ty| matches!(ty, 3 | 4 | 5 | 11 | 12)) {
                return;
            }
            let src = &p[12..16];
            let quote = &p[..p.len().min(576 - 28)];
            let mut ip = Vec::with_capacity(28 + quote.len());
            // tos は IPTOS_TOS と IPTOS_PREC_INTERNETCONTROL、DF なし、TTL 64
            ip.extend_from_slice(&[0x45, (p[1] & 0x1e) | 0xc0]);
            ip.extend_from_slice(&((28 + quote.len()) as u16).to_be_bytes());
            ip.extend_from_slice(&[0, 0, 0, 0, 64, 1, 0, 0]);
            ip.extend_from_slice(src);
            ip.extend_from_slice(src);
            let c = csum_fold(csum_add(0, &ip[..20]));
            ip[10..12].copy_from_slice(&c.to_be_bytes());
            ip.extend_from_slice(&[3, 1, 0, 0, 0, 0, 0, 0]);
            ip.extend_from_slice(quote);
            let c = csum_fold(csum_add(0, &ip[20..]));
            ip[22..24].copy_from_slice(&c.to_be_bytes());
            inject_to(n, ip);
        }
        Some(6) if p.len() >= 40 => {
            // ICMPv6 のエラー (type が 128 より小さいもの) には返さない (icmpv6_send の is_ineligible)
            if let Some((thoff, 58, _)) = crate::nfhook::v6_l4(p)
                && p.get(thoff).is_some_and(|&ty| ty < 128)
            {
                return;
            }
            let src = u128::from_be_bytes(p[8..24].try_into().unwrap());
            let quote = &p[..p.len().min(1280 - 48)];
            let mut body = Vec::with_capacity(8 + quote.len());
            body.extend_from_slice(&[1, 3, 0, 0, 0, 0, 0, 0]);
            body.extend_from_slice(quote);
            let c = crate::addrconf::icmp6_sum(src, src, &body);
            body[2..4].copy_from_slice(&c.to_be_bytes());
            let mut ip = Vec::with_capacity(40 + body.len());
            ip.extend_from_slice(&[0x60, 0, 0, 0]);
            ip.extend_from_slice(&(body.len() as u16).to_be_bytes());
            ip.extend_from_slice(&[58, 64]);
            ip.extend_from_slice(&src.to_be_bytes());
            ip.extend_from_slice(&src.to_be_bytes());
            ip.extend_from_slice(&body);
            inject_to(n, ip);
        }
        _ => {}
    }
}

impl NetDev {
    /// eth0 から来たフレームが、決まりに通せるものか (ip_rcv_core と ip6_rcv_core が、フックの前に捨てるもの): MAC が
    /// aios か組あてで、IP なら頭がおかしくない。smoltcp にまかせると、見かたのちがうところ (IPv4 の頭が 20 バイトより
    /// 短いなど) で、決まりを通らないまま届く
    fn sound(&self, f: &[u8]) -> bool {
        if f.len() < 14 {
            return false;
        }
        let ours = f[0] & 1 != 0 || f[..6] == self.mac;
        match f[12..14] {
            [8, 0] => ours && ipv4_ok(f),
            [0x86, 0xdd] => {
                // eth0 の IPv6 が切ってあれば、決まりの前に捨てる (ip6_rcv_core の disable_ipv6)
                if !ours || crate::addrconf::eth_off() || !ipv6_ok(f) {
                    return false;
                }
                let a = |o: usize| u128::from_be_bytes(f[o..o + 16].try_into().unwrap());
                let (src, dst) = (a(22), a(38));
                // ::1 は lo でしか受けない。組からと、::ffff:a.b.c.d からのもの (IPv4 も受けるソケットには、IPv4 の相手に
                // 見える) も
                src != 1 && dst != 1 && src >> 120 != 0xff && src >> 32 != 0xffff
            }
            _ => true,
        }
    }

    /// 送り待ちのフレームを、口の入れ物があくだけ出す。口がないか、リンクが下がっていれば捨てる (Linux の
    /// dev_deactivate のあとの noop_qdisc): ためておくと、列がいっぱいになって lo まで止まる
    fn flush(&mut self) {
        if self.txq.is_empty() {
            return;
        }
        let Some(nic) = self.nic.as_mut().filter(|n| self.link || n.link()) else {
            self.txq.clear();
            return;
        };
        while !self.txq.is_empty() && nic.can_send() {
            let f = self.txq.pop_front().unwrap();
            count(false, false, f.len());
            nic.send(&f);
        }
    }

    /// この機械が受ける断片か (ほかの機械の MAC あてのものは、smoltcp が捨てる)
    fn is_frag(&self, f: &[u8]) -> bool {
        (f.len() >= 14 && (f[0] & 1 != 0 || f[..6] == self.mac)) && ((ipv4_ok(f) && defrag::is_frag4(f)) || (ipv6_ok(f) && defrag::frag6(f).is_some()))
    }

    /// 断片を決まりに通して組みたてる。そろって決まりも通れば、まるごとのフレームを。つながりを見ているなら、組みたてて
    /// から決まりに (nf_defrag_ipv4 と nf_defrag_ipv6)。見ていなければ、IPv4 は断片のまま PRE_ROUTING に、組みたててから
    /// LOCAL_IN に (ip_local_deliver)、IPv6 は断片のままどちらにも (ipv6_frag_rcv は LOCAL_IN のあと: つながりを見ずに
    /// UDP のポートで通す決まりだと、2 つめからの断片はポートが見えずに落ちる)。aios あてでないものは組みたてない
    fn defrag(&mut self, mut f: Vec<u8>) -> Option<Vec<u8>> {
        let v6 = ipv6_ok(&f);
        let (before, after) = match (crate::nftables::ct_on(), v6) {
            (true, _) => (None, Some(Stage::Both)),
            (false, false) => (Some(Stage::PreRouting), Some(Stage::LocalIn)),
            (false, true) => (Some(Stage::Both), None),
        };
        if before.is_some_and(|s| !self.filter_in(&mut f, s)) {
            return None;
        }
        let mut f = if v6 {
            let dst = u128::from_be_bytes(f[38..54].try_into().unwrap());
            if !(crate::addrconf::is_mine(dst) || (dst >> 120 == 0xff && mc_joined(dst))) {
                return None;
            }
            let (nh_at, at) = defrag::frag6(&f)?;
            match defrag::add6(f, nh_at, at) {
                // 断片で来た近所さがしは受けない
                defrag::Got6::Whole(f) if !defrag::is_nd(&f) => f,
                defrag::Got6::Whole(_) | defrag::Got6::Wait => return None,
                defrag::Got6::Problem(f, code, at) => {
                    self.frag_error(&f, 4, code, at);
                    return None;
                }
            }
        } else {
            let be32 = |o: usize| u32::from_be_bytes(f[o..o + 4].try_into().unwrap());
            let (src, dst) = (be32(26), be32(30));
            let group = crate::igmp::is_multicast(dst);
            let local = if group { crate::igmp::has(crate::netlink::ETH_INDEX, dst) } else { is_eth_addr(dst) || crate::nfhook::is_bcast_or_mcast(dst) };
            if !local || src >> 24 == 127 || crate::nfhook::is_bcast_or_mcast(src) {
                return None;
            }
            defrag::add4(f)?
        };
        after.is_none_or(|s| self.filter_in(&mut f, s)).then_some(f)
    }

    /// 断片の送り主へ ICMP のエラーを
    fn frag_error(&mut self, f: &[u8], typ: u8, code: u8, info: u32) {
        if let Some(r) = crate::nfhook::frag_error(f, typ, code, info) {
            self.txq.push_back(r);
            self.flush();
        }
    }

    /// eth0 から来たフレームを決まりに通す (false なら捨てる)。DHCP の答え (UDP 67 → 68) は落とされても届ける
    /// (Linux の DHCP は AF_PACKET で受けるので、netfilter に関わらず届く)
    fn filter_in(&mut self, f: &mut [u8], stage: Stage) -> bool {
        if !crate::nfhook::active() {
            return true;
        }
        if ipv6_ok(f) {
            return self.filter_in6(f, stage);
        }
        if !ipv4_ok(f) {
            // ARP など (IP のおかしいものは sound が捨てている)
            return f.get(12..14) != Some(&[8, 0]);
        }
        use crate::nfhook::{PACKET_BROADCAST, PACKET_HOST, PACKET_MULTICAST};
        let pkttype = if f[..6] == [0xff; 6] {
            PACKET_BROADCAST
        } else if f[0] & 1 != 0 {
            PACKET_MULTICAST
        } else if f[..6] == self.mac {
            PACKET_HOST
        } else {
            // ほかのあて先 (PACKET_OTHERHOST): Linux はフックの前に捨てる
            return false;
        };
        // aios あてか (おかしな送り元とあて先は、PRE_ROUTING のあとで捨てる: routed)
        let (local, dhcp) = (to_us4(&f[14..], f[6..12] == self.mac), dhcp_reply(&f[14..]));
        match crate::nfhook::in_eth(f, local, pkttype, stage) {
            crate::nfhook::EthIn::Pass => true,
            crate::nfhook::EthIn::Drop(reply) => {
                if let Some(r) = reply {
                    self.txq.push_back(r);
                    self.flush();
                }
                dhcp
            }
        }
    }

    /// eth0 から来た IPv6 のフレーム (ip6_rcv_finish と ip6_input): 自分の番地か、受けるマルチキャストあてなら LOCAL_IN
    /// も。ほかのあて先 (PACKET_OTHERHOST) は決まりの前に捨てる (smoltcp も)
    fn filter_in6(&mut self, f: &mut [u8], stage: Stage) -> bool {
        use crate::nfhook::{PACKET_HOST, PACKET_MULTICAST};
        let pkttype = if f[0] & 1 != 0 {
            PACKET_MULTICAST
        } else if f[..6] == self.mac {
            PACKET_HOST
        } else {
            return false;
        };
        let dst = u128::from_be_bytes(f[38..54].try_into().unwrap());
        let local = crate::addrconf::is_mine(dst) || (dst >> 120 == 0xff && mc_joined(dst));
        let tot = 54 + u16::from_be_bytes([f[18], f[19]]) as usize;
        match crate::nfhook::in_eth(&mut f[..tot], local, pkttype, stage) {
            crate::nfhook::EthIn::Pass => true,
            crate::nfhook::EthIn::Drop(reply) => {
                if let Some(r) = reply {
                    self.txq.push_back(r);
                    self.flush();
                }
                false
            }
        }
    }

    /// smoltcp が出すフレームを決まりに通す (false なら出さない)。lo は自分あて (4 つのフック)、ほかは eth0
    /// (LOCAL_OUT と POST_ROUTING)。UDP は sendmsg のときに通してある (DHCP は通さない) ので、ここでは見ない
    fn filter_out(&mut self, f: &mut [u8], lo: bool) -> bool {
        if !crate::nfhook::active() {
            return true;
        }
        if ipv6_ok(f) {
            return self.filter_out6(f, lo);
        }
        if !ipv4_ok(f) {
            return true;
        }
        let tot = u16::from_be_bytes([f[16], f[17]]) as usize;
        let proto = f[23];
        if proto == 17 && !lo {
            return true;
        }
        let ip = &mut f[14..14 + tot];
        let sk = crate::inet::ext_owner(ip);
        let path = if lo { crate::nfhook::lo(ip, sk, 0, 0) } else { crate::nfhook::out_eth(ip, sk, 0, 0) };
        let reply = match path {
            crate::nfhook::Path::Pass => return true,
            crate::nfhook::Path::Out(r, _) | crate::nfhook::Path::In(r, _) => r,
        };
        // 返すもの (自分あて): RST は smoltcp に受けさせ、ICMP は poll のあとで inet.rs に
        if let Some(r) = reply {
            if crate::nfhook::icmp_of(&r).is_some() {
                ICMP_LATER.get().push(r);
            } else {
                let mut fr = Vec::with_capacity(14 + r.len());
                fr.extend_from_slice(&self.mac);
                fr.extend_from_slice(&f[..6]);
                fr.extend_from_slice(&[8, 0]);
                fr.extend_from_slice(&r);
                self.lo.push_back(fr);
            }
        }
        false
    }

    /// IPv6 のフレーム (ip6_local_out: LOCAL_OUT と POST_ROUTING、自分あては lo の 4 つ)。UDP は sendmsg のときに、
    /// raw の ICMPv6 は sendto のときに通してある。自分の番地のための NS と NA (Linux にはない: 自分あては近所を
    /// さがさない) は通さない。返すもの (自分あて: reject の RST と ICMPv6) は受け取りの列に
    fn filter_out6(&mut self, f: &mut [u8], lo: bool) -> bool {
        let tot = 54 + u16::from_be_bytes([f[18], f[19]]) as usize;
        let nh = f[20];
        if nh == 17 {
            return true;
        }
        // raw の ICMPv6 は hop-by-hop の頭 (IPV6_HOPOPTS) がついていることもある
        if nh == 58 || nh == 0 {
            let v = RAW6_PASSED.get();
            if let Some(i) = v.iter().position(|p| p[..] == f[14..tot]) {
                v.remove(i);
                return true;
            }
            if nh == 58 && lo && f.len() > 54 && matches!(f[54], 135 | 136) {
                return true;
            }
        }
        let ip = &mut f[14..tot];
        let sk = crate::inet::ext_owner(ip);
        let path = if lo { crate::nfhook::lo(ip, sk, 0, 0) } else { crate::nfhook::out_eth(ip, sk, 0, 0) };
        let reply = match path {
            crate::nfhook::Path::Pass => return true,
            crate::nfhook::Path::Out(r, _) | crate::nfhook::Path::In(r, _) => r,
        };
        if let Some(r) = reply {
            if r.len() > 40 && r[6] == 58 && r[40] < 128 {
                ICMP6_LATER.get().push(r.clone());
            }
            let mut fr = Vec::with_capacity(14 + r.len());
            fr.extend_from_slice(&self.mac);
            fr.extend_from_slice(&f[..6]);
            fr.extend_from_slice(&[0x86, 0xdd]);
            fr.extend_from_slice(&r);
            self.lo.push_back(fr);
        }
        false
    }
}

/// インターフェースのアドレス: eth0 のもの、それにいつも 127.0.0.1/8、そして eth0 の IPv6 のもの (addrconf)。
/// eth0 を先に置く (smoltcp は同じネットワークのものがなければ先頭を送り元にするので、外へは eth0 から出る)
fn set_addrs(iface: &mut Interface, eth: Option<Ipv4Cidr>) {
    // primary は lease、なければ netlink で足したはじめのもの
    let extra = extra4();
    let first = eth.map(|c| (u32::from_be_bytes(c.address().octets()), c.prefix_len())).or(extra.first().map(|x| (x.addr, x.prefix)));
    ETH_ADDR.store(first.map_or(0, |x| x.0), Ordering::Relaxed);
    ETH_PREFIX.store(first.map_or(0, |x| x.1 as u32), Ordering::Relaxed);
    // DAD のとちゅうの番地は渡さない (smoltcp がその NS に答えたり、そこあてを受けたりしないように)
    let v6 = crate::addrconf::usable_addrs();
    iface.update_ip_addrs(|a| {
        a.clear();
        if let Some(c) = eth {
            let _ = a.push(IpCidr::Ipv4(c));
        }
        // smoltcp の番地は 8 つまで: 127.0.0.1 と IPv6 と ::1 の場所をのこして
        let room = a.capacity().saturating_sub(a.len() + 2 + v6.len());
        for x in extra.iter().take(room) {
            let _ = a.push(IpCidr::Ipv4(Ipv4Cidr::new(Ipv4Address::from_bits(x.addr), x.prefix)));
        }
        let _ = a.push(IpCidr::Ipv4(Ipv4Cidr::new(Ipv4Address::new(127, 0, 0, 1), 8)));
        for x in v6 {
            let _ = a.push(IpCidr::Ipv6(smoltcp::wire::Ipv6Cidr::new(smoltcp::wire::Ipv6Address::from_bits(x.addr), x.prefix)));
        }
        // ::1 (raw の ICMPv6 を lo で折りかえす: 受けて echo に答える。送り元には ::1 あてのときだけ)
        if crate::addrconf::has_lo6(0) {
            let _ = a.push(IpCidr::Ipv6(smoltcp::wire::Ipv6Cidr::new(smoltcp::wire::Ipv6Address::LOCALHOST, 128)));
        }
    });
}

/// netlink で足した IPv4 の番地の lifetime (check_lifetime: 時間切れは消し、preferred が切れたら deprecated に)
fn expire4(_n: &mut Net) {
    if ADDRS4_N.load(Ordering::Relaxed) != 0 {
        crate::netlink::addr4_tick();
    }
}

/// IPv6 の番地と既定のルーターが変わったら smoltcp に (addrconf の版で見る)
fn sync6(n: &mut Net) {
    let g = crate::addrconf::generation();
    if g == n.v6gen {
        return;
    }
    n.v6gen = g;
    let v4 = n.lease.as_ref().map(|l| l.addr);
    set_addrs(&mut n.iface, v4);
    match crate::addrconf::router() {
        Some(r) => {
            let _ = n.iface.routes_mut().add_default_ipv6_route(smoltcp::wire::Ipv6Address::from_bits(r));
        }
        None => {
            n.iface.routes_mut().remove_default_ipv6_route();
        }
    }
    routes_rebuild(n);
    crate::netlink::changed();
    crate::netlink::changed6();
    rx_mode(n);
}

/// 口のないときの番地 (smoltcp は 0 でない、ひとりあてのものがいる。自分あての ARP と NS の答えだけに使う)
const NO_MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];

// 大きな表をスタックで組みたてる: 呼ぶもの (kmain。スケジューラの下にずっと残る) に埋めこませない
#[inline(never)]
pub fn init() {
    let mut dev =
        NetDev { mac: NO_MAC, nic: None, lo: VecDeque::new(), looped: VecDeque::new(), txq: VecDeque::new(), link: false, ups: 0, downs: 1, mc_sent: None, budget: 0 };
    let mut cfg = Config::new(EthernetAddress(NO_MAC).into());
    cfg.random_seed = crate::rand::u64();
    let mut iface = Interface::new(cfg, &mut dev, now());
    iface.set_host_groups(Some(host_groups));
    iface.set_tcp_door(Some(crate::inet::ext_segment));
    iface.set_random(crate::rand::u32, crate::inet::tcp_isn);
    set_addrs(&mut iface, None);
    let sockets = SocketSet::new(Vec::new());
    *NET.get() = Some(Net { iface, sockets, dev, orphans: Orphans::default(), dhcp: None, lease: None, v6gen: crate::addrconf::generation() });
    // ときどき (5 tick ごと) 回すもの: smoltcp の poll (TCP の再送など) と、inet の SYN のやりなおし・FIN_WAIT2 /
    // TIME_WAIT の終わり (Linux では TCP がそれぞれ回す timer_list)
    crate::timer::every(5, poll);
    crate::timer::every(1, || {
        if MORE.load(Ordering::Relaxed) {
            poll()
        }
    });
    crate::timer::every(5, crate::inet::tick);
    if let Some(nic) = crate::virtio_net::probe().or_else(crate::r8169::probe) {
        attach(nic);
    }
}

/// eth0 があるか
pub fn present() -> bool {
    get().is_some_and(|n| n.dev.nic.is_some())
}

/// 口を eth0 に (Linux の register_netdev と dev_open): DHCP と、リンクが上がっていれば IPv6 の番地を始める。もう eth0 が
/// あれば (口は 1 つだけ)、ネットワークを切ってあれば false
pub fn attach(nic: Box<dyn Nic>) -> bool {
    let Some(n) = get() else { return false };
    if n.dev.nic.is_some() {
        return false;
    }
    let (mac, link, irq) = (nic.mac(), nic.link(), nic.irq());
    for c in &ETH_STATS {
        c.store(0, Ordering::Relaxed);
    }
    n.dev.txq.clear();
    (n.dev.mac, n.dev.link, n.dev.ups, n.dev.downs, n.dev.mc_sent) = (mac, link, link as u32, 1, None);
    n.dev.nic = Some(nic);
    n.iface.set_hardware_addr(EthernetAddress(mac).into());
    n.dhcp = Some(n.sockets.add(dhcpv4::Socket::new()));
    // 割り込み (Linux の request_irq)
    if let Some(irq) = irq {
        crate::irqact::request(irq, |_| intr());
    }
    crate::addrconf::eth_added();
    if link {
        crate::addrconf::init(mac);
    }
    println!("net: {} (dhcp)", EthernetAddress(mac));
    crate::netlink::link_added();
    rx_mode_sync();
    poll();
    true
}

/// eth0 の口がなくなった (Linux の unregister_netdevice: USB の LAN を抜いた)。番地と道、近所の表を消す。ソケットは
/// そのまま (0.0.0.0 で待っているものは、つぎの口でも待つ)
pub fn detach() {
    let Some(n) = get() else { return };
    n.dev.link = false;
    let Some(bye) = crate::netlink::link_down() else { return };
    n.dev.nic = None;
    n.dev.txq.clear();
    clear_lease();
    set_extra4(Vec::new());
    crate::addrconf::down();
    // IPv6 の番地のほうが先に消える (addrconf_notify は inetdev_event より前)
    crate::netlink::changed6();
    sync6(n);
    crate::netlink::link_gone(bye);
    println!("net: {} is gone", IFNAME);
    poll();
}

/// lo か eth0 の disable_ipv6 が変わった (addrconf::set_disable_ipv6: 番地と道の表はもう変わっている): 切ったなら近所の表も
/// からに (neigh_ifdown)、もどしたならリンクが上がったときと同じにはじめから。書いた人にもどる前に、smoltcp と netlink にも
pub fn switched6() {
    let Some(n) = get() else { return };
    if crate::addrconf::eth_off() {
        crate::netlink::neigh_flush6();
    } else if crate::addrconf::is_down() && n.dev.nic.is_some() && n.dev.link {
        crate::addrconf::init(n.dev.mac);
    }
    sync6(n);
    poll();
}

/// eth0 のリンク: (上がっているか、上がった数、下がった数)。eth0 がなければ None
pub fn carrier() -> Option<(bool, u32, u32)> {
    get().filter(|n| n.dev.nic.is_some()).map(|n| (n.dev.link, n.dev.ups, n.dev.downs))
}

/// 受けるフレームの選びかたを装置に (Linux の dev_set_rx_mode → virtnet_set_rx_mode): promisc と allmulti はなしで、
/// MAC の表はマルチキャストの番地 (netlink の eth_macs: ip maddr の dev->mc)。表が前と同じなら送らない。番地や組が
/// 変わったとき (sync6、netlink の mc6_sync) に。組が多ければ (装置の表も、virtio と NIC のどれも 64 か、それより小さい) allmulti:
/// 入るたびに表を作りなおさない
pub fn rx_mode_sync() {
    if let Some(n) = get() {
        rx_mode(n);
    }
}

fn rx_mode(n: &mut Net) {
    let Some(nic) = n.dev.nic.as_mut() else { return };
    let eth = crate::netlink::ETH_INDEX;
    let all = crate::mld::count(eth) + crate::igmp::count(eth) > 256;
    let mc: Vec<[u8; 6]> = if all { Vec::new() } else { crate::netlink::eth_macs().into_iter().map(|x| x.0).collect() };
    if n.dev.mc_sent.as_ref() == Some(&mc) {
        return;
    }
    nic.set_rx_mode(false, all, &mc);
    n.dev.mc_sent = Some(mc);
}

/// eth0 の設定が変わった (設定の変化の割り込み。Linux の virtnet_config_changed_work): status の ANNOUNCE なら、
/// まわりへ知らせてから ACK (netdev_notify_peers: IPv4 の番地ごとの gratuitous ARP と、IPv6 の使える番地ごとの
/// unsolicited NA)。リンクが変われば carrier を変えて、RTM_NEWLINK を知らせる (linkwatch の netif_state_change)
fn config_changed(n: &mut Net) {
    if n.dev.nic.as_ref().is_some_and(|x| x.announce()) {
        let mac = n.dev.mac;
        for a in crate::netlink::addrs().iter().filter(|a| a.index == crate::netlink::ETH_INDEX) {
            // ARP の問い合わせ (arp_send の ARPOP_REQUEST): 送り元もあて先も自分の番地、あて先の MAC は 0
            let mut f = Vec::with_capacity(42);
            f.extend_from_slice(&[0xff; 6]);
            f.extend_from_slice(&mac);
            f.extend_from_slice(&[8, 6, 0, 1, 8, 0, 6, 4, 0, 1]);
            f.extend_from_slice(&mac);
            f.extend_from_slice(&a.addr);
            f.extend_from_slice(&[0; 6]);
            f.extend_from_slice(&a.addr);
            n.dev.txq.push_back(f);
        }
        for mut f in crate::addrconf::unsol_na(mac) {
            if n.dev.filter_out(&mut f, false) {
                n.dev.txq.push_back(f);
            }
        }
        n.dev.flush();
        if let Some(nic) = n.dev.nic.as_mut() {
            nic.ack_announce();
        }
    }
    let Some((up, speed)) = n.dev.nic.as_ref().map(|x| (x.link(), x.speed())) else { return };
    if up == n.dev.link {
        return;
    }
    n.dev.link = up;
    if up {
        n.dev.ups += 1;
        // はじめて上がった: IPv6 の番地はここから (addrconf_notify の NETDEV_CHANGE)。DHCP も、下がっているあいだに
        // 出したものは捨てたので、はじめから
        if crate::addrconf::is_down() {
            crate::addrconf::init(n.dev.mac);
        }
        if let Some(h) = n.dhcp.filter(|_| n.lease.is_none()) {
            n.sockets.get_mut::<dhcpv4::Socket>(h).reset();
        }
    } else {
        n.dev.downs += 1;
        // 相手の MAC は、つぎにつないだ先では変わっているかもしれない (smoltcp の表も: 番地を変えると空になる)
        crate::netlink::neigh_flush();
        n.iface.update_ip_addrs(|_| {});
    }
    match speed {
        Some((mbps, full)) => println!("net: {} link up, {}Mbps/{}", IFNAME, mbps, if full { "Full" } else { "Half" }),
        None => println!("net: {} link {}", IFNAME, if up { "up" } else { "down" }),
    }
    crate::netlink::link_changed();
}

/// 今のアドレス (まだなければ 0.0.0.0)
pub fn addr() -> Ipv4Address {
    get().and_then(|n| n.lease.as_ref()).map_or(Ipv4Address::UNSPECIFIED, |l| l.addr.address())
}

/// インターフェースの名前 (1 つだけ)
pub const IFNAME: &str = "eth0";

/// DHCP でアドレスをもらっているか (false なら手で決めた)
pub fn is_dhcp() -> bool {
    get().is_some_and(|n| n.dhcp.is_some())
}

/// eth0 の MAC の番地 (eth0 がなければ None)
pub fn mac() -> Option<[u8; 6]> {
    get().filter(|n| n.dev.nic.is_some()).map(|n| n.dev.mac)
}

/// eth0 をつなぐバスの装置
pub fn parent() -> Option<Parent> {
    get()?.dev.nic.as_ref().map(|x| x.parent())
}

/// eth0 の virtio の装置の、Linux の virtio バスでの番号 (virtioN)
pub fn virtio_index() -> Option<usize> {
    if let Some(Parent::Virtio(k)) = parent() { k } else { None }
}

/// 今のアドレスとネットマスクの長さ
pub fn cidr() -> Option<Ipv4Cidr> {
    get().and_then(|n| n.lease.as_ref()).map(|l| l.addr)
}

pub fn gateway() -> Option<Ipv4Address> {
    get().and_then(|n| n.lease.as_ref()).and_then(|l| l.router)
}

/// アドレスを手で決める (DHCP はやめる)。0.0.0.0 なら DHCP にもどす。prefix がなければ今のまま (はじめは 24)
pub fn set_addr(addr: Ipv4Address, prefix: Option<u8>) {
    let Some(n) = get() else { return };
    if addr == Ipv4Address::UNSPECIFIED {
        if n.dhcp.is_none() {
            let h = n.sockets.add(dhcpv4::Socket::new());
            belongs(h, None);
            n.dhcp = Some(h);
            set_addrs(&mut n.iface, None);
            n.iface.routes_mut().remove_default_ipv4_route();
            set_gw(None);
            n.lease = None;
            println!("net: dhcp");
        }
        poll();
        return;
    }
    if let Some(h) = n.dhcp.take() {
        n.sockets.remove(h);
    }
    let prefix = prefix.or(n.lease.as_ref().map(|l| l.addr.prefix_len())).unwrap_or(24);
    let c = Ipv4Cidr::new(addr, prefix);
    set_addrs(&mut n.iface, Some(c));
    // ゲートウェイと DNS はそのまま (Linux の ip addr と同じく、DNS はさわらない)
    let (router, dns) = n.lease.as_ref().map_or((None, Vec::new()), |l| (l.router, l.dns.clone()));
    let changed = n.lease.as_ref().is_none_or(|l| l.addr != c);
    n.lease = Some(Lease { addr: c, router, dns });
    if changed {
        println!("net: static {}", c);
    }
    poll();
}

/// デフォルトのゲートウェイ (None で消す)
pub fn set_gateway(gw: Option<Ipv4Address>) {
    let Some(n) = get() else { return };
    match gw {
        Some(r) => {
            let _ = n.iface.routes_mut().add_default_ipv4_route(r);
        }
        None => {
            n.iface.routes_mut().remove_default_ipv4_route();
        }
    }
    if let Some(l) = n.lease.as_mut() {
        l.router = gw;
    }
    set_gw(gw);
    poll();
}

/// ip route add の道 (宛先、prefix の長さ、ゲートウェイ)
static EXTRA4: Bkl<Vec<(u32, u8, u32)>> = Bkl::new(Vec::new());

/// ip route add の道を smoltcp の道の表に (既定の道はそのまま。IPv6 の ip -6 route add のものも入れなおす)。入りきらなければ
/// false
pub fn set_routes(rs: &[(u32, u8, u32)]) -> bool {
    *EXTRA4.get() = rs.to_vec();
    let Some(n) = get() else { return false };
    routes_rebuild(n)
}

fn routes_rebuild(n: &mut Net) -> bool {
    let mut ok = true;
    let v4 = EXTRA4.get().clone();
    let v6 = crate::addrconf::user_routes();
    n.iface.routes_mut().update(|v| {
        v.retain(|r| r.cidr.prefix_len() == 0);
        for &(dst, len, gw) in &v4 {
            let r = smoltcp::iface::Route {
                cidr: smoltcp::wire::IpCidr::Ipv4(Ipv4Cidr::new(Ipv4Address::from_bits(dst), len)),
                via_router: smoltcp::wire::IpAddress::Ipv4(Ipv4Address::from_bits(gw)),
                preferred_until: None,
                expires_at: None,
            };
            if v.push(r).is_err() {
                ok = false;
            }
        }
        for &(dst, len, gw) in &v6 {
            // 既定の道 (::/0) は RA のものと同じ場所なので入れない
            if len == 0 {
                continue;
            }
            let r = smoltcp::iface::Route {
                cidr: smoltcp::wire::IpCidr::Ipv6(smoltcp::wire::Ipv6Cidr::new(smoltcp::wire::Ipv6Address::from_bits(dst), len)),
                via_router: smoltcp::wire::IpAddress::Ipv6(smoltcp::wire::Ipv6Address::from_bits(gw)),
                preferred_until: None,
                expires_at: None,
            };
            if v.push(r).is_err() {
                ok = false;
            }
        }
    });
    ok
}

/// DHCP の知らせをインターフェースに映す
fn dhcp_event(n: &mut Net) {
    let Some(h) = n.dhcp else { return };
    let ev = n.sockets.get_mut::<dhcpv4::Socket>(h).poll();
    match ev {
        Some(dhcpv4::Event::Configured(c)) => {
            set_addrs(&mut n.iface, Some(c.address));
            match c.router {
                Some(r) => {
                    let _ = n.iface.routes_mut().add_default_ipv4_route(r);
                }
                None => {
                    n.iface.routes_mut().remove_default_ipv4_route();
                }
            }
            set_gw(c.router);
            let lease = Lease { addr: c.address, router: c.router, dns: c.dns_servers.iter().copied().collect() };
            let changed = n.lease.as_ref().is_none_or(|l| l.addr != lease.addr || l.router != lease.router);
            if changed {
                print!("net: dhcp {}", lease.addr);
                if let Some(r) = lease.router {
                    print!(" gw {}", r);
                }
                for d in &lease.dns {
                    print!(" dns {}", d);
                }
                println!();
            }
            n.lease = Some(lease);
            if changed {
                crate::netlink::changed();
            }
        }
        Some(dhcpv4::Event::Deconfigured) => {
            // 始めにも来るので、持っていたときだけ知らせる
            if n.lease.is_some() {
                println!("net: dhcp lease lost");
            }
            let had = n.lease.is_some();
            set_addrs(&mut n.iface, None);
            n.iface.routes_mut().remove_default_ipv4_route();
            set_gw(None);
            n.lease = None;
            if had {
                crate::netlink::changed();
            }
        }
        None => {}
    }
}

/// netconsole= のあて先: (こちらのポート、こちらの番地、むこうのポート、むこうの番地、むこうの MAC)
fn netconsole() -> Option<(u16, Option<Ipv4Address>, u16, Ipv4Address, [u8; 6])> {
    let (me, to) = crate::dtb::arg("netconsole")?.split_once(',')?;
    let port = |s: &str, or: u16| if s.is_empty() { Some(or) } else { s.parse().ok() };
    let (sport, me) = me.trim_start_matches('+').split_once('@')?;
    let me = me.split_once('/').map_or(me, |(a, _)| a);
    let (dport, to) = to.split_once('@')?;
    let (to, mac) = to.split_once('/').unwrap_or((to, ""));
    let mut m = [0xff; 6];
    if !mac.is_empty() {
        let mut parts = mac.split(':');
        for b in &mut m {
            *b = u8::from_str_radix(parts.next()?, 16).ok()?;
        }
    }
    let me = if me.is_empty() { None } else { Some(me.parse().ok()?) };
    Some((port(sport, 6665)?, me, port(dport, 6666)?, to.parse().ok()?, m))
}

/// カーネルが落ちたときに: 記録の終わりを UDP で送る (Linux の netconsole。ほかの CPU は止まっているので、ロックを見ない)
pub fn last_words() {
    let Some((sport, me, dport, to, mac)) = netconsole() else { return };
    let Some(n) = NET.alone().as_mut() else { return };
    // USB の口は、コントローラの割り込みとほかのロックがいるので使えない
    let Some(nic) = n.dev.nic.as_mut().filter(|x| !matches!(x.parent(), Parent::Usb(..))) else { return };
    let me = me.or(n.lease.as_ref().map(|l| l.addr.address())).unwrap_or(Ipv4Address::UNSPECIFIED);
    let mut f = [0u8; 1100];
    crate::lastwords::tail(|b| {
        f[..6].copy_from_slice(&mac);
        f[6..12].copy_from_slice(&n.dev.mac);
        f[12..14].copy_from_slice(&[8, 0]);
        let ip = &mut f[14..34];
        ip.fill(0);
        (ip[0], ip[8], ip[9]) = (0x45, 64, 17);
        ip[2..4].copy_from_slice(&(28 + b.len() as u16).to_be_bytes());
        ip[12..16].copy_from_slice(&me.octets());
        ip[16..20].copy_from_slice(&to.octets());
        let mut sum: u32 = ip.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]]) as u32).sum();
        while sum >> 16 != 0 {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        ip[10..12].copy_from_slice(&(!(sum as u16)).to_be_bytes());
        f[34..36].copy_from_slice(&sport.to_be_bytes());
        f[36..38].copy_from_slice(&dport.to_be_bytes());
        f[38..40].copy_from_slice(&(8 + b.len() as u16).to_be_bytes());
        // チェックサムなし (IPv4 の UDP は 0 でよい)
        f[40..42].fill(0);
        f[42..42 + b.len()].copy_from_slice(b);
        for _ in 0..100 {
            if nic.can_send() {
                nic.send(&f[..42 + b.len()]);
                break;
            }
            crate::lastwords::spin_ns(1_000_000);
        }
        crate::lastwords::spin_ns(1_000_000);
    });
    // 出ていくまで (このあと起こしなおす)
    crate::lastwords::spin_ns(100_000_000);
}

#[track_caller]
pub fn get() -> Option<&'static mut Net> {
    NET.get().as_mut()
}

/// 外のソケットの知らせの口。smoltcp のソケットが変わったら (net::poll)、数を進めて、key で眠っている人を起こす。
/// 前は 1 つの channel でみなを起こし、パケットが 1 つ来るたびに、だまっているつながりのものも、みな起きて見なおしていた。
/// 同じポートの UDP は、届いたものを分けあう (ext_udp_pull) ので、1 つの口をみなで持つ
pub struct Wake {
    key: usize,
    count: core::cell::Cell<u64>,
    /// listen しているもの: つながり 1 つで起こすのは、accept で眠るもの 1 つ
    pub one: core::cell::Cell<bool>,
}

impl Wake {
    /// key は待つ人が眠る channel (0 なら、この口だけのもの)
    pub fn new(key: usize) -> Rc<Wake> {
        Rc::new(Wake { key, count: core::cell::Cell::new(0), one: core::cell::Cell::new(false) })
    }

    pub fn key(&self) -> usize {
        if self.key == 0 { self as *const Wake as usize } else { self.key }
    }

    /// 変わった回数 (epoll の EPOLLET は、これが進んだら知らせる: 読みきって空になったあとにまた来たのを、ビットだけでは
    /// 見分けられない)
    pub fn count(&self) -> u64 {
        self.count.get()
    }

    pub fn ring(&self) {
        self.count.set(self.count.get() + 1);
        if self.one.get() {
            proc::wakeup_one(self.key());
        } else {
            proc::wakeup(self.key());
        }
        proc::poll_wake(self.key());
    }
}

/// smoltcp のソケットの番号ごとの知らせの口 (だれも待たないもの (孤児、DHCP) は None)。ソケットを足した人が決める
static WAKES: Bkl<Vec<Option<Rc<Wake>>>> = Bkl::new(Vec::new());

/// ソケット h が変わったら w を鳴らす
pub fn belongs(h: SocketHandle, w: Option<Rc<Wake>>) {
    let v = WAKES.get();
    if v.len() <= h.index() {
        v.resize(h.index() + 1, None);
    }
    v[h.index()] = w;
}

/// smoltcp のソケット h の送る列がいっぱいのとき: 空くまでを少し待つ (true なら、呼ぶ側がやりなおす。待たない (nb) か、t0
/// (はじめに送ろうとした時) から timeo (SO_SNDTIMEO の ns。0 はなし) がすぎたら EAGAIN)。列が近所さがしを待っている
/// なら false: 呼ぶ側はだまって捨てて、送ったことにする (Linux も、近所をさがすあいだにためるのは unres_qlen まで:
/// __neigh_event_send)。3 秒たっても空かない (口が下がっている) ものも
pub fn tx_room(h: SocketHandle, nb: bool, t0: u64, timeo: u64) -> Result<bool, i64> {
    const EAGAIN: i64 = 11;
    let now = crate::timer::ticks();
    if get().is_none_or(|n| n.sockets.neighbor_pending(h)) || now >= t0 + 3 * crate::timer::HZ {
        return Ok(false);
    }
    if nb {
        return Err(-EAGAIN);
    }
    let end = if timeo == 0 { u64::MAX } else { t0 + (timeo / (1_000_000_000 / crate::timer::HZ)).max(1) };
    if now >= end {
        return Err(-EAGAIN);
    }
    let key = WAKES.get().get(h.index()).and_then(|w| w.as_ref()).map_or(&NET as *const _ as usize, |w| w.key());
    crate::proc::sleep_until(key, (now + crate::timer::HZ / 20 + 1).min(end))?;
    poll();
    Ok(true)
}

/// poll がさいごに終わったとき (起動からの ns)
static POLLED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// ソケットのようすを見る前の poll。着いたものは割り込みが運ぶので、いま済んだばかり (0.2 ms) ならしない: poll(2) で見張る
/// fd の 1 つごとに、口のようすを見なおさないように。やりのこし (MORE) があれば、つづきを
pub fn glance() {
    if MORE.load(Ordering::Relaxed) || crate::timer::uptime_ns() - POLLED.load(Ordering::Relaxed) > 200_000 {
        poll();
    }
}

/// パケットを出し入れし、待っている人を起こす。タイマ、割り込み、システムコールから呼ぶ
pub fn poll() {
    let Some(n) = get() else { return };
    // IPv6: DAD の NS と RS を出す、lifetime の切れたものを捨てる、変わったものを smoltcp に
    n.dev.flush();
    for mut f in crate::mld::tick(false).into_iter().chain(crate::addrconf::tick()).chain(crate::igmp::tick(false)) {
        if n.dev.filter_out(&mut f, false) {
            n.dev.txq.push_back(f);
        }
    }
    // lo の IGMP と MLD の報告: ファイアウォールを通ったら数えるだけ (Linux も lo で受けて igmp_rcv と
    // igmp6_event_report が捨てる)
    for mut f in crate::igmp::tick(true).into_iter().chain(crate::mld::tick(true)) {
        if n.dev.filter_out(&mut f, true) {
            count(true, false, f.len());
        }
    }
    // そろわないまま時間の切れた断片の送り主へ、ICMP の時間切れ (ICMP_EXC_FRAGTIME と ICMPV6_EXC_FRAGTIME)
    for f in defrag::tick() {
        n.dev.frag_error(&f, if f[14] >> 4 == 6 { 3 } else { 11 }, 1, 0);
    }
    n.dev.flush();
    sync6(n);
    // 試し用のカーネル: 写しの smoltcp の表 (SocketSet の Index) が、送ることのあるソケットを見落としていないか
    #[cfg(aios_yield)]
    {
        smoltcp::iface::AIOS_CHECK.store(true, Ordering::Relaxed);
        let missed = smoltcp::iface::AIOS_MISSED.swap(0, Ordering::Relaxed);
        if missed > 0 {
            println!("net: MISSED {}", missed);
        }
    }
    let t0 = crate::timer::uptime_ns();
    MORE.store(false, Ordering::Relaxed);
    let mut changed = false;
    loop {
        n.dev.budget = BUDGET;
        changed |= n.iface.poll(now(), &mut n.dev, &mut n.sockets) == smoltcp::iface::PollResult::SocketStateChanged;
        if n.dev.budget > 0 {
            break;
        }
        if crate::timer::uptime_ns() >= t0 + BUDGET_NS {
            MORE.store(true, Ordering::Relaxed);
            break;
        }
        later();
    }
    // smoltcp は 1 回に、ソケットごとに 1 つだけ送る: 送れるもの (窓と cwnd の分) をみな出すまで (Linux の tcp_write_xmit)。
    // 次の poll は、だれも読み書きしなければ 5 tick 先。口の入れ物があくのを待つものも、次の tick か、ソケットを見るとき (glance) に
    while changed && !MORE.load(Ordering::Relaxed) && n.iface.poll_egress(now(), &mut n.dev, &mut n.sockets) == smoltcp::iface::PollResult::SocketStateChanged {
        if crate::timer::uptime_ns() >= t0 + BUDGET_NS {
            MORE.store(true, Ordering::Relaxed);
        }
    }
    if !n.dev.txq.is_empty() {
        MORE.store(true, Ordering::Relaxed);
    }
    // 自分あてに出したものを受け取る (ARP の問い合わせ → 答え → パケット、と続くので何回か)。近所さがしがしくじった
    // あて先は、この回のあいだ、それを待っていたパケット (ソケットの列にあるもの。1 回の poll でソケットごとに 1 つ)
    // をみな捨てる (Linux の neigh_invalidate が arp_queue をみな捨てる)。UDP の列は 16 まで
    for _ in 0..32 {
        // 近所さがしがしくじって捨てたものには、自分から自分へ「たどりつけない」を (lo の列と、inet.rs のソケットに)
        let failures = n.iface.take_neighbor_failures();
        let failed = !failures.is_empty();
        for p in failures {
            link_failure(n, &p);
        }
        if n.dev.lo.is_empty() && !failed {
            break;
        }
        n.iface.poll(now(), &mut n.dev, &mut n.sockets);
    }
    // 次にそのあて先へ送るものは、また問い合わせから (__neigh_event_send の NUD_FAILED)
    n.iface.forget_failed_neighbors();
    dhcp_event(n);
    sync6(n);
    expire4(n);
    crate::netlink::neigh_tick();
    later();
    crate::inet::ext_ts_poll();
    // 変わったソケットを待つ人だけを起こす。終わった孤児は片づける
    for h in n.sockets.take_touched() {
        use smoltcp::socket::tcp::State;
        if let Some(o) = n.orphans.of.get_mut(&h) {
            if orphan_done(&n.sockets, h, &mut o.until) {
                n.orphans.remove(h);
                n.sockets.remove(h);
            }
        } else if let Some(w) = WAKES.get().get(h.index()).cloned().flatten()
            // つながりかけは、だれも待たない (SYN のあらしで、listen しているものを起こしつづけない)
            && n.sockets.tcp_state(h) != Some(State::SynReceived)
        {
            w.ring();
        }
    }
    POLLED.store(crate::timer::uptime_ns(), Ordering::Relaxed);
}

/// 孤児 h は終わったか (until は、FIN_WAIT2 で相手の FIN を待つのをやめる時刻)
fn orphan_done(sockets: &SocketSet<'_>, h: SocketHandle, until: &mut u64) -> bool {
    use smoltcp::socket::tcp::State;
    match sockets.tcp_state(h) {
        None | Some(State::Closed | State::TimeWait) => true,
        // 相手の FIN を待つのは 60 秒 (Linux の tcp_fin_timeout。そのあとに来たものには RST)
        Some(State::FinWait2) => {
            let now = crate::timer::uptime_ns();
            if *until == 0 {
                *until = now + 60_000_000_000;
            }
            now >= *until
        }
        _ => false,
    }
}

/// 1 秒ごと: 時刻の来た孤児を片づける
pub fn reap() {
    let Some(n) = get() else { return };
    let done: Vec<SocketHandle> = n.orphans.of.iter_mut().filter_map(|(&h, o)| orphan_done(&n.sockets, h, &mut o.until).then_some(h)).collect();
    for h in done {
        n.orphans.remove(h);
        n.sockets.remove(h);
    }
}

/// smoltcp の poll のあいだにたまったもの (ICMP のエラー、組あての UDP、送った時刻) を、受けるソケットに (smoltcp の poll の
/// 外で)
fn later() {
    let icmp = core::mem::take(ICMP_LATER.get());
    for r in icmp {
        crate::inet::icmp_error(&r);
        crate::socket::icmp_err(&r, crate::netlink::LO_INDEX as u32);
    }
    let later4 = core::mem::take(ICMP4_LATER.get());
    for (ip, dev) in later4 {
        crate::socket::icmp_err(&ip, dev);
        crate::inet::icmp4_sock(&ip, dev);
    }
    let later6 = core::mem::take(ICMP6_LATER.get());
    for r in later6 {
        crate::inet::icmp6_error(&r);
    }
    let mc6 = core::mem::take(MC6_LATER.get());
    for ip in mc6 {
        crate::inet::udp6_mcast_rx(&ip);
    }
    let mc4 = core::mem::take(MC4_LATER.get());
    for ip in mc4 {
        crate::inet::udp4_mcast_rx(&ip);
    }
    let txts = core::mem::take(TXTS_LATER.get());
    for (f, lo) in txts {
        crate::inet::tx_ts_frame(&f, lo);
    }
}

pub fn intr() {
    if let Some(n) = get()
        && n.dev.nic.as_mut().is_some_and(|x| x.intr())
    {
        config_changed(n);
    }
    poll();
    if let Some(nic) = get().and_then(|n| n.dev.nic.as_mut()) {
        nic.intr_done();
    }
}

/// 孤児の数 (/proc/net/sockstat): まだ終わっていないものと、FIN_WAIT2 と TIME_WAIT (Linux では tw)
pub fn orphan_counts() -> (usize, usize) {
    use smoltcp::socket::tcp::State;
    let Some(n) = get() else { return (0, 0) };
    let tw = n.orphans.of.keys().filter(|&&h| matches!(n.sockets.tcp_state(h), Some(State::FinWait2 | State::TimeWait | State::Closed))).count();
    (n.orphans.of.len() - tw, tw)
}

/// 分けた NET の中のものが閉じて、送り終わりを待っているものの数: net のものと、分けた NET みなのもの
pub fn orphans_of(net: u64) -> (usize, usize) {
    get().map_or((0, 0), |n| {
        let count = |net| n.orphans.nets.get(&net).copied().unwrap_or(0);
        (if net != 0 { count(net) } else { 0 }, n.orphans.of.len() - count(0))
    })
}

/// 閉じたあとの外とのつながりが、まだ自分のポート port と相手 (addr と dport) の組を使っているか: 同じ組でつなぎなおすと、
/// 相手の答えがのこりのほうに届く (addr と dport は None ならどれでも)
pub fn closing(port: u16, addr: Option<smoltcp::wire::IpAddress>, dport: Option<u16>) -> bool {
    use smoltcp::wire::{IpAddress, Ipv4Address};
    let first = (port, dport.unwrap_or(0), IpAddress::Ipv4(Ipv4Address::UNSPECIFIED), SocketHandle::default());
    get().is_some_and(|n| {
        let mut v = n.orphans.ends.range(first..).take_while(|e| e.0 == port && dport.is_none_or(|p| p == e.1));
        v.any(|e| addr.is_none_or(|a| a == e.2))
    })
}

/// TCP を閉じる。FIN が終わるまで持っておく (相手が答えなければ、Linux の tcp_orphan_retries の 8 回ぶんか、TCP_USER_TIMEOUT であきらめる)。
/// つなぐ途中 (SYN_SENT) なら、なにも送らずにやめる (close のままだと、相手が決まっているので RST を送る)。孤児が多すぎれば
/// (1 つ 96 KiB から。RAM の 16 分の 1 まで)、待たずに RST を (Linux の tcp_max_orphans と tcp_out_of_resources)。分けた NET (net) は、
/// その 4 分の 1 まで (みなで 4 分の 3 まで): 1 つの箱がいっぱいにして、ほかの人が閉じたつながりの、送り残しを捨てさせないように
pub fn orphan(h: SocketHandle, net: u64) {
    if let Some(n) = get() {
        let t = n.sockets.get_mut::<smoltcp::socket::tcp::Socket>(h);
        if t.state() == smoltcp::socket::tcp::State::SynSent {
            n.sockets.remove(h);
            return;
        }
        let ends = t.local_endpoint().zip(t.remote_endpoint()).map(|(l, r)| (l.port, r.port, r.addr));
        let (user_timeout, keepalive) = t.give_up().map_or((None, None), |g| (g.user_timeout, g.keepalive));
        t.set_give_up(Some(smoltcp::socket::tcp::AiosGiveUp { syn_retries: 0, retries: 8, orphan: true, user_timeout, keepalive }));
        let most = (crate::kalloc::npages() * crate::memlayout::PGSIZE / 16 / (96 << 10)).max(64);
        let (mine, boxes) = orphans_of(net);
        if n.orphans.of.len() >= most || net != 0 && (mine >= most / 4 || boxes >= most / 4 * 3) {
            t.abort();
        } else {
            t.close();
        }
        belongs(h, None);
        n.orphans.insert(h, Orphan { until: 0, net, ends });
    }
}
