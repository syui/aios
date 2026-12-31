// AF_INET の TCP と UDP。答え (返す数、エラー、poll のビット、名前、sockopt) は Linux 7.3 の net/ipv4 (af_inet.c、
// tcp.c、tcp_input.c、tcp_ipv4.c、tcp_minisocks.c、udp.c、datagram.c、inet_connection_sock.c、ip_sockglue.c) と同じ。
//
// AF_INET6 (段階 1: Linux 7.4 の net/ipv6 の af_inet6.c、tcp_ipv6.c、udp.c、datagram.c、ipv6_sockglue.c): ::1 と ::、
// v4 の番地を写したもの (::ffff:a.b.c.d)、IPV6_V6ONLY。Linux と同じく 1 つのソケットに v4 の欄 (rcv_saddr ...) と
// v6 の欄 (rcv6 ...) があり、IPv4 とのやりとり (写した番地、:: で待つものへの IPv4) は v4 の欄でいつもの道を通る。
// IPv6 だけのもの (v6) は v4 の欄が LOOPBACK4_IPV6 (127.0.0.6) で、v6only なので IPv4 からは見えない。ポートの表は
// v4 と v6 で 1 つ (Linux の bhash)。IPv6 の番地は ::1 と eth0 のもの (addrconf.rs: link-local と SLAAC)。自分の番地へは
// IPv4 と同じくパケットを作らずに相手の行列へ、ほかは smoltcp (道は addrconf の表、送り元は ipv6_dev_get_saddr のえらびかた)。
// link-local の名前の scope id は eth0 (aios の口は 1 つ)。
// ファイアウォール (nftables) は ::1 のものも IPv4 と同じく lo の 4 つのフックに通す (IPv6 の頭で)。conntrack はまだ
// IPv6 を見ない
//
// Linux とちがうところ: aios の中どうし (127.0.0.0/8、eth0 のアドレス、0.0.0.0 あて) はパケットを作らない。TCP は
// つないだ相手の受ける行列に送ったものをそのまま入れ、UDP は届け先のソケットの行列に入れる (Linux は lo をとおして
// TCP をまるごと動かす: 3 回のあいさつ、ACK、窓、再送のタイマ、Nagle、遅らせた ACK)。見えるもの (状態、エラー、poll、
// FIN と RST の届きかた、TIME_WAIT、listen の行列があふれたときの待ち) は同じにして、時間しだいのもの (Nagle と
// 遅らせた ACK で小さな書きこみがたまる) はなくす。外 (eth0 の向こう) の相手だけ smoltcp で (net.rs)
//
// - ポートの表: bind のぶつかり (SO_REUSEADDR、SO_REUSEPORT、listen しているもの、TIME_WAIT)、ポート 0 は
//   32768〜60999 から (Linux の ip_local_port_range)
// - TCP: listen の行列は backlog + 1 まで (あふれた connect は SYN_SENT のまま、1、2、4 … 秒ごとにやりなおす)。
//   backlog 0 の listen は SYN cookie でつながる (受けた側の MSS が cookie の表のもの)。MSG_OOB は最後の 1 バイトが
//   urgent (SIOCATMARK、SO_OOBINLINE)。閉じたら FIN (読んでいないものがあれば RST)、閉じたあとも FIN_WAIT2 /
//   TIME_WAIT で 60 秒残る (ポートを持ち、そのあいだ相手が送ったら RST)
// - UDP: connect した相手へ届かない (ポートにだれもいない) と次に ECONNREFUSED (Linux の ICMP)、MSG_MORE でためる、
//   IP_RECVERR と IPV6_RECVERR のエラーの行列 (ICMP と ICMPv6)
//
// 大きなロックの中で動く (Rc と RefCell)。借りたまま眠らない、2 つのソケットを同時に借りない (自分につないだものは
// 相手が自分)
use crate::cell::{Bkl, RefCell};
use crate::file::{self, FileRef, Kind, Stat};
use crate::net;
use crate::proc;
use crate::syncookie;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use smoltcp::iface::{SocketHandle, SocketSet, TcpDoor};
use smoltcp::socket::{tcp, udp};
use smoltcp::wire::{IpAddress, IpEndpoint, IpListenEndpoint, IpRepr, IpVersion, Ipv4Address, Ipv6Address, TcpControl, TcpRepr};

const EPERM: i64 = 1;
const EAGAIN: i64 = 11;
const EACCES: i64 = 13;
const ENODEV: i64 = 19;
const EPROTO: i64 = 71;
const EFAULT: i64 = 14;
const EPIPE: i64 = 32;
const EDOM: i64 = 33;
const EDESTADDRREQ: i64 = 89;
const EMSGSIZE: i64 = 90;
const ENOPROTOOPT: i64 = 92;
const EOPNOTSUPP: i64 = 95;
const EAFNOSUPPORT: i64 = 97;
const ENOBUFS: i64 = 105;
const ENOMEM: i64 = 12;
const EADDRINUSE: i64 = 98;
const EADDRNOTAVAIL: i64 = 99;
const ENETUNREACH: i64 = 101;
const ECONNABORTED: i64 = 103;
const ECONNRESET: i64 = 104;
const EISCONN: i64 = 106;
const ENOTCONN: i64 = 107;
const ETIMEDOUT: i64 = 110;
const ECONNREFUSED: i64 = 111;
const EALREADY: i64 = 114;
const EINPROGRESS: i64 = 115;

pub const MSG_OOB: u64 = 0x1;
pub const MSG_PEEK: u64 = 0x2;
pub const MSG_TRUNC: u64 = 0x20;
pub const MSG_DONTWAIT: u64 = 0x40;
const MSG_WAITALL: u64 = 0x100;
pub const MSG_ERRQUEUE: u64 = 0x2000;
pub const MSG_NOSIGNAL: u64 = 0x4000;
const MSG_MORE: u64 = 0x8000;
const MSG_ZEROCOPY: u64 = 0x400_0000;

use crate::unix::{POLLERR, POLLHUP, POLLIN, POLLOUT, POLLPRI, POLLRDHUP, POLLRDNORM, POLLWRBAND, POLLWRNORM};

const AF_UNSPEC: u16 = 0;
const AF_INET: u16 = 2;
pub const AF_INET6: u16 = 10;
const LOOPBACK: u32 = 0x7f00_0001;
/// ::1
const LOOPBACK6: u128 = 1;
/// IPv6 だけのソケットの v4 の欄 (Linux の LOOPBACK4_IPV6: 127.0.0.6)
const LOOPBACK4_IPV6: u32 = 0x7f00_0006;

/// shutdown のビット (Linux の RCV_SHUTDOWN と SEND_SHUTDOWN)
const RCV: u8 = 1;
const SEND: u8 = 2;
const BOTH: u8 = 3;

/// TCP の入れ物の既定 (Linux の net.ipv4.tcp_rmem[1] / tcp_wmem[1])、UDP の (net.core.rmem_default / wmem_default)、
/// setsockopt で決められる上限 (net.core.rmem_max / wmem_max) と下限 (SOCK_MIN_SNDBUF / SOCK_MIN_RCVBUF)
pub const TCP_RCVBUF: usize = 131072;
pub const TCP_SNDBUF: usize = 16384;
pub const UDP_BUF: usize = 212992;
pub const BUF_MAX: usize = 4 << 20;
const MIN_SNDBUF: usize = 4608;
const MIN_RCVBUF: usize = 2304;
/// TCP_MAXSEG: つなぐ前 (TCP_MSS_DEFAULT)。ループバックで知らせる MSS (IPv4 の 65535 から IP と TCP の頭)。つないだ
/// ものは、相手の知らせたもの (TCP_MAXSEG があればそれまで) からタイムスタンプの 12 を引き、相手の窓の半分まで
/// (Linux の tcp_bound_to_half_wnd: 測ったもの。connect した側は 65483 の半分、受けた側と自分につないだものは 65536 の半分)
const MSS_DEFAULT: i32 = 536;
const ADV_MSS: i32 = 65495;
const HALF_WND_CLIENT: i32 = 32741;
/// IPv6 のループバック: MSS は 65536 から IPv6 の頭 40 と TCP の 20、connect した側の窓の半分は 65464 の半分
const ADV_MSS6: i32 = 65476;
const HALF_WND_CLIENT6: i32 = 32732;
const HALF_WND_SERVER: i32 = 32768;
/// TCP の受ける行列にためておける大きさ (送る側はこれより多くは書けない: 待つ / EAGAIN)。SO_RCVBUF を決めたものは
/// その大きさ
const TCP_QUEUE: usize = 4 << 20;
/// SYN をやりなおす数 (net.ipv4.tcp_syn_retries)、FIN_WAIT2 と TIME_WAIT の長さ (tcp_fin_timeout、TCP_TIMEWAIT_LEN)
pub const SYN_RETRIES: i32 = 6;
/// つながったあとの再送をあきらめるまで (net.ipv4.tcp_retries2: 924.6 秒)
pub const TCP_RETRIES2: u8 = 15;
pub const FIN_TIMEOUT: u64 = 60;

/// urgent のバイトの状態 (Linux の TCP_URG_VALID / NOTYET / READ)
const URG_VALID: u16 = 0x100;
const URG_NOTYET: u16 = 0x200;
const URG_READ: u16 = 0x400;

const HZ: u64 = crate::timer::HZ;
/// delayed ACK の短いほう (TCP_DELACK_MIN: 40 ms。lo の srtt はこれより短いので、pingpong の ato はこれ)
const DELACK_MIN: u64 = HZ / 25;

/// TCP の状態 (番号は Linux と同じ: /proc/net/tcp の st)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    Established = 1,
    SynSent = 2,
    /// aios の中では 3 回のあいさつをすぐにすませるので、この状態は残らない (match のために)
    #[allow(dead_code)]
    SynRecv = 3,
    FinWait1 = 4,
    FinWait2 = 5,
    TimeWait = 6,
    Close = 7,
    CloseWait = 8,
    LastAck = 9,
    Listen = 10,
    Closing = 11,
}

/// ソケットの層の状態 (Linux の struct socket の state)
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ss {
    Unconnected,
    Connecting,
    Connected,
    Disconnecting,
}

/// TCP の受ける行列の 1 つ (Linux の skb): seq からのバイト。fin はそのあとの FIN (seq の 1 つぶん)。tstamp は受けた
/// 時刻 (受ける人が時刻をたのんでいなければ 0: Linux の has_rxtstamp)
struct Seg {
    seq: u32,
    data: Vec<u8>,
    fin: bool,
    tstamp: u64,
}

impl Seg {
    fn end(&self) -> u32 {
        self.seq.wrapping_add(self.data.len() as u32).wrapping_add(self.fin as u32)
    }
}

/// UDP のデータグラム: 送り元 (アドレス, ポート)、あて先のアドレス (IP_PKTINFO)、数えた大きさ (skb の truesize)
struct Dgram {
    data: Vec<u8>,
    from: (u32, u16),
    to: u32,
    /// IPv6 のもの: (送り元, あて先)
    v6: Option<(u128, u128)>,
    tos: u8,
    ttl: u8,
    truesize: usize,
    /// 受けた口 (IPV6_PKTINFO の ipi6_ifindex: 自分あては lo、外からのものは eth0)
    ifindex: u32,
    /// 受けた時刻 (CLOCK_REALTIME の ns: 受ける人が時刻をたのんでいたとき。0 なら読むときの時刻)、送った人の SO_MARK と
    /// SO_PRIORITY (skb の mark と priority: 自分あてのもの)
    tstamp: u64,
    mark: u32,
    prio: u32,
}

/// IP_RECVERR と IPV6_RECVERR のエラーの行列のもの (Linux の sock_exterr_skb): 送ったものの中身、errno、ICMP (v6 なら
/// ICMPv6) の種類、あて先、知らせてきた番地、その ICMP を受けた口と番地 (IPv4 の番地は下の 32 ビットに)
#[derive(Default)]
struct ErrMsg {
    data: Vec<u8>,
    errno: u32,
    v6: bool,
    typ: u8,
    code: u8,
    /// ee_info (packet too big の MTU、送った時刻の種類 SCM_TSTAMP_*)
    info: u32,
    /// ee_data (送った時刻の OPT_ID の番号)
    ee_data: u32,
    to: (u128, u16),
    offender: u128,
    ifindex: u32,
    local: u128,
    /// ee_origin: SO_EE_ORIGIN_LOCAL (1: 送るときに分かった EMSGSIZE。知らせてきた番地も付帯データの口もない)、
    /// SO_EE_ORIGIN_ICMP (2)、SO_EE_ORIGIN_ICMP6 (3)、SO_EE_ORIGIN_TIMESTAMPING (4: 送った時刻。送り元が offender、
    /// あて先が local)、SO_EE_ORIGIN_ZEROCOPY (5: MSG_ZEROCOPY で送ったものの番号が info から ee_data まで)
    origin: u8,
    /// 送った時刻 (CLOCK_REALTIME の ns)
    tstamp: u64,
}

const EE_ORIGIN_LOCAL: u8 = 1;

impl Inet {
    /// エラーの行列に入れる (sock_queue_err_skb: 受けたものとあわせて rcvbuf をこえるなら捨てる)
    fn err_push(&mut self, m: ErrMsg) {
        let used = self.rmem + self.errq.iter().map(|m| udp_truesize(m.data.len())).sum::<usize>();
        if used + udp_truesize(m.data.len()) < self.rcvbuf {
            self.errq.push_back(m);
        }
    }
}

/// 送るときの時刻をたのんだ TCP の送り (Linux の tcp_tx_timestamp: sendmsg の最後のバイトの skb に印をつける)
struct TxTs {
    /// 送りの終わり (wseq の数えで、最後のバイトは end - 1)
    end: u32,
    /// 送る印 (TX_SCHED、TX_SOFTWARE、TX_ACK)
    tx: u32,
    /// SCHED と SND を出した (lo に流した)
    sent: bool,
    /// 最後のバイトの segment の中身 (ACK の知らせに写す: 送りなおしの行列の skb は中身だけ)
    seg: Vec<u8>,
    /// eth0 のもの (smoltcp の TCP): end の TCP の番号 (出たフレームとくらべる)。中どうしのものは 0
    seq: u32,
}
const EE_ORIGIN_TIMESTAMPING: u8 = 4;
const EE_ORIGIN_ZEROCOPY: u8 = 5;
/// SO_EE_CODE_ZEROCOPY_COPIED: ユーザーのページを使わずに写した
const EE_CODE_ZEROCOPY_COPIED: u8 = 1;

pub struct Inet {
    pub tcp: bool,
    /// TCP: つながりの表 (Linux の ehash か listen の表) から外れたときの状態 (Linux 7.4 の inet_unhash の
    /// unhashed_state)。つながろうとしたもの・つながったものは、もう listen できない (EINVAL)。listen していたものは、
    /// もう connect できない (EINVAL)。accept した子は新しく (None)
    unhashed: Option<St>,
    /// TCP: 一度つながった (ESTABLISHED になった)。AF_UNSPEC の connect で切ると、つながったことのないものにもどる。
    /// aios がえらんだちがい send-notconn: つながったことのないものへ書くと ENOTCONN (Linux は EPIPE)
    was_conn: bool,
    /// TCP: あて先へのみちを持つ (Linux の sk_dst_cache: connect でポートがとれたら持ち、tcp_disconnect と IPv4 の
    /// bind で捨てる。受けた子ははじめから)。ことわられたり閉じたりしても持ったまま。IP_MTU と IPV6_MTU はこれで答える
    dst: bool,
    /// SO_PROTOCOL
    protocol: u8,
    /// 分けた NET (なければ 0)
    net: u64,
    state: St,
    ss: Ss,
    shutdown: u8,
    /// sk_err (SO_ERROR、次の読み書きで返す)
    err: i64,
    /// FIN を受けた (Linux の SOCK_DONE)
    done: bool,
    /// fd がない (閉じた、または accept されていない: Linux の SOCK_DEAD と sk_socket なし)
    dead: bool,
    has_file: bool,
    /// アドレスとポート (ホストの順): 受けるアドレス (inet_rcv_saddr)、送り元 (inet_saddr)、表にあるポート (inet_num)、
    /// 名前に見せるポート (inet_sport)、相手
    rcv_saddr: u32,
    saddr: u32,
    num: u16,
    sport: u16,
    daddr: u32,
    dport: u16,
    /// AF_INET か AF_INET6
    pub family: u16,
    /// AF_INET6 の IPv6 の欄 (Linux の sk_v6_rcv_saddr、np->saddr、sk_v6_daddr): bind と connect で決まる (IPv4 の
    /// ものは v4 の番地を写したもの。:: は 0)。v6only は IPV6_V6ONLY (ipv6_only_sock: IPv6 だけの番地に bind しても立つ)。
    /// v6 はいまの bind かつながりが IPv6 だけのもの (v4 の欄は LOOPBACK4_IPV6)
    rcv6: u128,
    saddr6: u128,
    daddr6: u128,
    v6only: bool,
    v6: bool,
    // IPPROTO_IPV6 (IPV6_UNICAST_HOPS は -1 なら 64、IPV6_MULTICAST_HOPS、IPV6_MULTICAST_LOOP、IPV6_TCLASS、
    // IPV6_RECVPKTINFO / RECVTCLASS / RECVHOPLIMIT、IPV6_MTU_DISCOVER、IPV6_RECVERR)
    hops6: i32,
    mc_hops6: i32,
    mc_loop6: bool,
    /// IPV6_MULTICAST_IF (np->mcast_oif): 口を決めていない組あてを送る口 (0 は道のとおり)。uc_oif6 は IPV6_UNICAST_IF
    /// (np->ucast_oif: 口を決めていないユニキャストのもの)
    mc_oif6: i32,
    uc_oif6: i32,
    /// 入っている IPv6 のマルチキャストの組 (np->ipv6_mc_list: 新しいものが先)。mc_all6 は IPV6_MULTICAST_ALL
    /// (入っていない組あてのものも受ける)
    mc6: Vec<Mc6>,
    mc_all6: bool,
    /// IPV6_ADDR_PREFERENCES (np->srcprefs: IPV6_PREFER_SRC_TMP 1、PUBLIC 2、COA 4)
    srcprefs: u32,
    tclass: i32,
    rx_pktinfo6: bool,
    rx_tclass: bool,
    rx_hoplimit: bool,
    pmtudisc6: i32,
    recverr6: bool,
    /// IPV6_DONTFRAG、IPV6_RECVPATHMTU と、まだ読んでいない IPV6_PATHMTU (ipv6_local_rxpmtu: (あて先、口、MTU))、
    /// IPV6_MTU の frag_size (0 はなし)
    dontfrag6: bool,
    rxpmtu_on: bool,
    rxpmtu: Option<(u128, u32, u32)>,
    frag_size: u32,
    /// bind で決めたもの (SOCK_BINDADDR_LOCK / SOCK_BINDPORT_LOCK) と、setsockopt で決めた入れ物 (SOCK_SNDBUF_LOCK /
    /// SOCK_RCVBUF_LOCK)
    lock_addr: bool,
    lock_port: bool,
    lock_sndbuf: bool,
    lock_rcvbuf: bool,
    /// ポートの表にいる。pseq はそこでの番号 (bind した順)
    hashed: bool,
    pseq: u64,
    /// ポートは connect が自分で取った (bind したものでも、listen しているものの子でもない): 相手のちがう connect と分け合える
    /// (Linux の inet_bind_bucket の fastreuse が -1)
    picked: bool,
    /// 時刻の表にいるときの時刻 (0 ならいない)
    tkey: u64,
    // SOL_SOCKET
    /// ほかに使い道の少ない SOL_SOCKET の値 (時刻、SO_MARK など: socket.rs の sk_set と sk_get)
    sk: crate::socket::SkOpts,
    reuse: bool,
    reuseport: bool,
    /// SO_REUSEPORT の組
    rgrp: Option<ReuseRef>,
    keepalive: bool,
    oobinline: bool,
    broadcast: bool,
    dontroute: bool,
    passcred: bool,
    priority: u32,
    linger: bool,
    linger_secs: u64,
    rcvlowat: i32,
    peek_off: i32,
    rcvtimeo: u64,
    sndtimeo: u64,
    sndbuf: usize,
    rcvbuf: usize,
    // IPPROTO_TCP
    nodelay: bool,
    cork: bool,
    user_mss: i32,
    mss_cache: i32,
    mss_clamp: i32,
    keepidle: i32,
    keepintvl: i32,
    keepcnt: i32,
    syncnt: i32,
    /// TCP_LINGER2 (秒。0 は tcp_fin_timeout、-1 は FIN_WAIT2 を待たずに RST)
    linger2: i32,
    user_timeout: u32,
    notsent_lowat: u32,
    window_clamp: i32,
    // TCP の受ける側 (seq は Linux の rcv_nxt と copied_seq。はじめは 1)
    rq: VecDeque<Seg>,
    rcv_nxt: u32,
    copied_seq: u32,
    urg_data: u16,
    urg_seq: u32,
    /// つないだ相手 (aios の中のもの)。自分につないだものは自分
    peer: Option<Weak<RefCell<Inet>>>,
    /// 相手がこの行列があくのを待っている (読んだら起こす)
    writer_waits: bool,
    /// MSG_MORE と TCP_CORK でためているもの (MSS に満ちるか、ためない送り、TCP_NODELAY、FIN で出す)
    cork_buf: Vec<u8>,
    /// listen: backlog と、つながって accept を待つもの
    max_backlog: u32,
    acceptq: VecDeque<InetRef>,
    /// SYN_SENT: listen の行列があふれていてやりなおす回数と、次の時刻 (tick)
    syn_tries: i32,
    syn_next: u64,
    /// FIN_WAIT2 / TIME_WAIT で残っているものの終わりの時刻 (tick)
    expires: u64,
    // UDP
    dq: VecDeque<Dgram>,
    rmem: usize,
    /// MSG_MORE でためているもの (中身、あて先)
    pending: Option<(Vec<u8>, u32, u16)>,
    errq: VecDeque<ErrMsg>,
    /// MSG_ZEROCOPY の番号 (Linux の sk_zckey)
    zckey: u32,
    /// TCP の送ったバイトの数え (つないでから。Linux の write_seq、送りだしたもの、snd_una にあたる): 書いた
    /// (cork_buf にためたものも)、deliver にわたした、相手の行列に入った
    wseq: u32,
    txd: u32,
    una: u32,
    /// 送るときの時刻をたのんだ TCP の送り (送った順)
    tx_ts: VecDeque<TxTs>,
    /// 送りだした最後の segment (tx_ts があるときだけ)
    last_seg: Vec<u8>,
    // IPPROTO_IP
    tos: u8,
    uc_ttl: i32,
    mc_ttl: u8,
    mc_loop: bool,
    mc_all: bool,
    /// 入っている IPv4 のマルチキャストの組 (inet->mc_list: 新しいものが先)
    mc4: Vec<Mc4>,
    /// IP_MULTICAST_IF (inet->mc_index と mc_addr): マルチキャストを送る口と送り元。uc_index は IP_UNICAST_IF
    mc_index: i32,
    mc_addr: u32,
    uc_index: i32,
    /// むすんだ口 (sk_bound_dev_if: SO_BINDTODEVICE、SO_BINDTOIFINDEX、IPv6 の link-local の scope id で bind か
    /// connect したもの)。0 はむすんでいない。その口から来たものだけを受け、その口から送る
    dev_if: i32,
    recverr: bool,
    pktinfo: bool,
    recvtos: bool,
    recvttl: bool,
    freebind: bool,
    pmtudisc: u8,
    bind_no_port: bool,
    /// IP_LOCAL_PORT_RANGE (下の 16 ビットが下の端、上が上の端。0 は決めていない)
    port_range: u32,
    minttl: u8,
    /// 外 (eth0 の向こう) とのもの: smoltcp のソケット (TCP のつながり、UDP の口) と、外からつないでくるものを待つ口
    ext: Option<SocketHandle>,
    /// 分けた NET の中のものなら、そのための外のポート
    out: Option<OutPort>,
    /// TIME_WAIT なら、WAITS のところ
    waiting: Option<Waiting>,
    /// 外との口の知らせ
    wake: Option<Rc<net::Wake>>,
    ext_listen: Option<Vec<SocketHandle>>,
    /// 分けた NET の、このポートにわたした口 (gate.rs の GATE_PORT)
    gate: Option<(u64, u16)>,
    /// 戸口になっている NET (gate.rs の GATE_NET)
    gate_net: Option<u64>,
    /// 口をわたされたポートの UDP: ここへ答えてよい、送ってきた相手 (新しいものがあと)
    heard: Vec<Heard>,
    /// listen: SYN cookie をさいごに出した時刻 (起動からの ns。0 はまだ)
    cookie_at: u64,
    /// fstat に見せるもの (Linux の sockfs の inode)
    ino: u64,
    uid: u32,
    gid: u32,
    mode: u32,
    mtime: u64,
    ctime: u64,
    /// 拡張属性 (sockfs の inode の user.*)
    xattrs: crate::vfs::SockXattrs,
    /// 状態が変わるたびに増える数 (epoll の EPOLLET)
    pub generation: u64,
    /// 中どうしの TCP で、決まりと conntrack に見せる次の seq (つないだときの ISN + 1 から、データの長さだけ進む。0 は
    /// まだ見せていない)
    ct_seq: u32,
    /// おくらせている ACK (tick。0 はなし): ESTABLISHED で FIN を受けた側は Linux の tcp_fin が pingpong にして、ACK を
    /// delayed ACK (lo では TCP_DELACK_MIN の 40 ms) で出す。そのあいだに自分も閉じれば、FIN が ACK も運ぶ
    ack_due: u64,
    /// ファイアウォールが落としたデータの segment (seq、中身、urgent)。送りなおすまで相手に届かない (Linux の再送)
    fw_hold: VecDeque<(u32, Vec<u8>, bool)>,
    /// 送りなおしの時刻 (tick)、回数、FIN も待っているか
    fw_next: u64,
    fw_tries: u32,
    fw_fin: bool,
    /// TCP: tcp_info に見せる数えと窓、TCP_CONGESTION (tcpinfo.rs)
    ti: crate::tcpinfo::Stats,
    /// 消えたことを sock_diag の組に知らせた (Linux の __sk_free で 1 度だけ。TIME_WAIT の写しは小さな tw なので知らせない)
    gone: bool,
}

pub type InetRef = Rc<RefCell<Inet>>;
type W = Weak<RefCell<Inet>>;

/// SO_REUSEPORT の組 (Linux の struct sock_reuseport): 組に入った順のソケット (外れたら最後のものをその穴へ:
/// __reuseport_detach_sock) と、SO_ATTACH_REUSEPORT_CBPF のプログラム。UDP は bind で組に入る (TCP は組を
/// プログラムの入れものにだけ使い、listen のえらびにはまだ使わない)
struct Reuse {
    socks: Vec<W>,
    prog: Option<alloc::sync::Arc<crate::sockfilter::Prog>>,
}
type ReuseRef = Rc<RefCell<Reuse>>;
type R = Result<i64, i64>;

// ---- 表 ----

// どれも端から探さない: つながりや TIME_WAIT がいくつあっても、socket、connect、accept、close の手間は変わらない
// (Linux の bhash、listening_hash、tw の timer にあたる)

/// ポートの表: (NET, TCP か, ポート) → そこにいるもの (pseq の順 = bind した順。accept を待つ子や TIME_WAIT も
/// listen しているもののポートにいる: Linux の inet_inherit_port)
static PORTS: Bkl<BTreeMap<(u64, bool, u16), BTreeMap<u64, W>>> = Bkl::new(BTreeMap::new());
static PSEQ: Bkl<u64> = Bkl::new(0);
/// listen しているものだけ: (NET, ポート) → pseq の順。listen をやめたものは lookup_listener で掃く
static LISTENERS: Bkl<BTreeMap<(u64, u16), BTreeMap<u64, W>>> = Bkl::new(BTreeMap::new());
/// fd がなくなっても残っているもの (FIN_WAIT2、TIME_WAIT、LAST_ACK)
static ORPHANS: Bkl<BTreeMap<usize, InetRef>> = Bkl::new(BTreeMap::new());
/// すべて (/proc/net/tcp と udp)
static ALL: Bkl<Vec<W>> = Bkl::new(Vec::new());
/// 前に掃いてから、消えたものの数 (sweep)
static GONE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// deliver_now が、受けた相手のためていたもの (MSG_MORE) を送っているところ (その送りで届いたものからは、
/// さらに送らない)
static PEER_PUSH: Bkl<bool> = Bkl::new(false);
/// 時刻でやることがあるもの: (その時刻, key) の順 (SYN のやりなおし、FIN_WAIT2 / TIME_WAIT の終わり)。tick は
/// 時刻の来たものだけを見る
static TIMED: Bkl<BTreeMap<(u64, usize), W>> = Bkl::new(BTreeMap::new());

#[track_caller]
fn ports() -> &'static mut BTreeMap<(u64, bool, u16), BTreeMap<u64, W>> {
    PORTS.get()
}

#[track_caller]
fn listeners() -> &'static mut BTreeMap<(u64, u16), BTreeMap<u64, W>> {
    LISTENERS.get()
}

#[track_caller]
fn orphans() -> &'static mut BTreeMap<usize, InetRef> {
    ORPHANS.get()
}

#[track_caller]
fn all() -> &'static mut Vec<W> {
    ALL.get()
}

impl Drop for Inet {
    fn drop(&mut self) {
        GONE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
}

fn sweep() {
    crate::heap::sweep(all(), &GONE, |w| w.strong_count() > 0);
}

#[track_caller]
fn timed() -> &'static mut BTreeMap<(u64, usize), W> {
    TIMED.get()
}

fn key(u: &InetRef) -> usize {
    Rc::as_ptr(u) as usize
}

fn ticks() -> u64 {
    crate::timer::ticks()
}

fn before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

fn after(a: u32, b: u32) -> bool {
    before(b, a)
}

/// 状態が変わった: epoll の数を進め、待っている人 (読む、書く、つなぐ、poll) を起こす
fn notify(u: &InetRef) {
    let _p = crate::prof::span("inet:wake");
    let outside = {
        let mut s = u.borrow_mut();
        s.generation += 1;
        s.wake.as_ref().map(|w| w.key()).filter(|&k| k != key(u))
    };
    proc::wakeup(key(u));
    // 外からも受ける UDP の recv は、同じポートのものみなの口で眠っている (udp_recv)。中どうしで届いたものやエラーでも起こす
    if let Some(k) = outside {
        proc::wakeup(k);
    }
    proc::poll_wake(key(u));
}

/// listen しているもの l につながりが 1 つ来た: accept で眠るものを 1 つ (Linux の inet_csk_wait_for_connect は exclusive に待つ)
/// と、poll で見張るものを起こす
fn arrived(l: &InetRef) {
    l.borrow_mut().generation += 1;
    proc::wakeup_one(key(l));
    proc::poll_wake(key(l));
}

/// 外との口の知らせ (net::Wake): TCP は自分の印で起こすもの。同じポートの UDP はみなで 1 つ (届いたものを分けあう)
fn wake_of(u: &InetRef) -> Rc<net::Wake> {
    let (tcp, k) = {
        let s = u.borrow();
        if let Some(w) = &s.wake {
            return w.clone();
        }
        (s.tcp, (s.net, false, s.num))
    };
    let w = if tcp {
        net::Wake::new(key(u))
    } else {
        let same = ports().get(&k).into_iter().flat_map(|m| m.values()).filter_map(|w| w.upgrade());
        same.filter_map(|o| { let s = o.borrow(); s.wake.clone().filter(|_| s.ext.is_some()) }).next().unwrap_or_else(|| net::Wake::new(0))
    };
    u.borrow_mut().wake = Some(w.clone());
    w
}

/// O_ASYNC の表に知らせる (fasync.rs。Linux の sk_wake_async)
fn wake_async(u: &InetRef, band: i32) {
    crate::fasync::kill(key(u), crate::signal::SIGIO, band);
}

fn upgrade(w: &Option<W>) -> Option<InetRef> {
    w.as_ref().and_then(|w| w.upgrade())
}

/// 眠る (SO_RCVTIMEO / SO_SNDTIMEO か、recvmmsg の締め切りがあればそこまで: 時間切れは EAGAIN)。until は時刻で
/// やることの時刻 (0 は無し)
fn wait(chan: usize, timeo: u64, until: u64, end: &mut Option<u64>) -> Result<(), i64> {
    let deadline = proc::wait_end(timeo, end);
    let d = match (deadline, until) {
        (0, x) | (x, 0) => x,
        (a, b) => a.min(b),
    };
    let woken = proc::sleep_until(chan, d)?;
    if !woken && deadline != 0 && ticks() >= deadline {
        return Err(-EAGAIN);
    }
    Ok(())
}

/// 新しいソケット (持ち主と NET を決めて: タイマから作るもの (受ける口、TIME_WAIT) は、いまのプロセスのものでない)
fn new_sock_as(tcp: bool, protocol: u8, uid: u32, gid: u32, netns: u64) -> InetRef {
    let u = new_inet(tcp, protocol, uid, gid, netns);
    sweep();
    all().push(Rc::downgrade(&u));
    u
}

/// raw と ping のソケット (socket.rs の smoltcp のもの) の組。Linux の raw と ping も inet_sock と ipv6_pinfo の組の
/// 一覧を持ち、ip_mc_join_group と ipv6_sock_mc_join は UDP と同じ。組の欄だけを使う Inet (ソケットの表には入れない)
pub fn mc_holder(family: u16) -> InetRef {
    let c = proc::current_cred_ref();
    let u = new_inet(false, 255, c.fsuid, c.fsgid, crate::ns::net().unwrap_or(0));
    u.borrow_mut().family = family;
    u
}

/// SO_RCVTIMEO と SO_SNDTIMEO (ns。0 はいつまでも。raw と ping のソケットの組の欄にも)
pub fn timeos(u: &InetRef) -> (u64, u64) {
    let s = u.borrow();
    (s.rcvtimeo, s.sndtimeo)
}

/// mc_holder の組を出る (閉じるとき: ipv6_sock_mc_close と ip_mc_drop_socket)
pub fn mc_release(u: &InetRef) {
    mc6_close(u);
    mc4_close(u);
}

/// mc_holder にエラーがあるか (raw と ping の datagram_poll の POLLERR: sk_err かエラーの行列)
pub fn has_err(u: &InetRef) -> bool {
    let s = u.borrow();
    s.err != 0 || !s.errq.is_empty()
}

/// mc_holder の変わった回数と起こす印 (エラーの行列に入れると notify が進めて起こす: raw と ping の epoll と poll)
pub fn holder_wake(u: &InetRef) -> (u64, usize) {
    (u.borrow().generation, key(u))
}

/// mc_holder にソケットの SOL_SOCKET の値を写す (送るときの時刻の印と、エラーの行列を読むときの SO_TIMESTAMP*)
pub fn set_sk(u: &InetRef, sk: &crate::socket::SkOpts) {
    u.borrow_mut().sk = sk.clone();
}

/// mc_holder の IP_MTU_DISCOVER (ping と raw の送る大きさ)
pub fn pmtudisc(u: &InetRef) -> u8 {
    u.borrow().pmtudisc
}

/// raw のソケットがその組あてのものを受けるか (raw_v4_input の ip_mc_sf_allow: 受けた口で入っている組なら送り元の
/// しぼり、入っていなければ IP_MULTICAST_ALL。組がまだなければ入っていない)
pub fn mc4_allow(u: Option<&InetRef>, g: u32, src: u32, ifindex: i32) -> bool {
    let Some(x) = u.and_then(|u| u.try_borrow().ok()) else { return true };
    match x.mc4.iter().find(|m| m.g == g && m.dev == ifindex) {
        None => x.mc_all,
        Some(Mc4 { sl: None, mode, .. }) => *mode == crate::igmp::EXCLUDE,
        Some(Mc4 { sl: Some(l), mode, .. }) => l.contains(&src) == (*mode == crate::igmp::INCLUDE),
    }
}

/// raw の ICMPv6 のソケットがその組あてのものを受けるか (raw_v6_match の inet6_mc_check: 番地を bind したものだけ)
pub fn mc6_allow(u: Option<&InetRef>, g: u128, src: u128) -> bool {
    let Some(x) = u.and_then(|u| u.try_borrow().ok()) else { return true };
    mc6_check(&x.mc6, x.mc_all6, g, src)
}

fn new_inet(tcp: bool, protocol: u8, uid: u32, gid: u32, netns: u64) -> InetRef {
    let now = crate::timer::coarse_epoch_ns();
    Rc::new(RefCell::new(Inet {
        tcp,
        unhashed: None,
        was_conn: false,
        dst: false,
        protocol,
        net: netns,
        state: St::Close,
        ss: Ss::Unconnected,
        shutdown: 0,
        err: 0,
        done: false,
        dead: false,
        has_file: true,
        rcv_saddr: 0,
        saddr: 0,
        num: 0,
        sport: 0,
        daddr: 0,
        dport: 0,
        family: AF_INET,
        rcv6: 0,
        saddr6: 0,
        daddr6: 0,
        v6only: false,
        v6: false,
        hops6: -1,
        mc_hops6: 1,
        mc_loop6: true,
        mc_oif6: 0,
        uc_oif6: 0,
        mc6: Vec::new(),
        mc_all6: true,
        srcprefs: 0,
        tclass: 0,
        rx_pktinfo6: false,
        rx_tclass: false,
        rx_hoplimit: false,
        pmtudisc6: 1,
        recverr6: false,
        dontfrag6: false,
        rxpmtu_on: false,
        rxpmtu: None,
        frag_size: 0,
        lock_addr: false,
        lock_port: false,
        picked: false,
        lock_sndbuf: false,
        lock_rcvbuf: false,
        hashed: false,
        pseq: 0,
        tkey: 0,
        sk: crate::socket::SkOpts::new(),
        reuse: false,
        reuseport: false,
        rgrp: None,
        keepalive: false,
        oobinline: false,
        broadcast: false,
        dontroute: false,
        passcred: false,
        priority: 0,
        linger: false,
        linger_secs: 0,
        rcvlowat: 1,
        peek_off: -1,
        rcvtimeo: 0,
        sndtimeo: 0,
        sndbuf: if tcp { TCP_SNDBUF } else { UDP_BUF },
        rcvbuf: if tcp { TCP_RCVBUF } else { UDP_BUF },
        nodelay: false,
        cork: false,
        user_mss: 0,
        mss_cache: MSS_DEFAULT,
        mss_clamp: MSS_DEFAULT,
        keepidle: 0,
        keepintvl: 0,
        keepcnt: 0,
        syncnt: 0,
        linger2: 0,
        user_timeout: 0,
        notsent_lowat: 0,
        window_clamp: 0,
        rq: VecDeque::new(),
        rcv_nxt: 1,
        copied_seq: 1,
        urg_data: 0,
        urg_seq: 0,
        peer: None,
        writer_waits: false,
        cork_buf: Vec::new(),
        max_backlog: 0,
        acceptq: VecDeque::new(),
        syn_tries: 0,
        syn_next: 0,
        expires: 0,
        dq: VecDeque::new(),
        rmem: 0,
        pending: None,
        errq: VecDeque::new(),
        zckey: 0,
        wseq: 0,
        txd: 0,
        una: 0,
        tx_ts: VecDeque::new(),
        last_seg: Vec::new(),
        tos: 0,
        uc_ttl: -1,
        mc_ttl: 1,
        mc_loop: true,
        mc_all: true,
        mc4: Vec::new(),
        mc_index: 0,
        mc_addr: 0,
        uc_index: 0,
        dev_if: 0,
        recverr: false,
        pktinfo: false,
        recvtos: false,
        recvttl: false,
        freebind: false,
        pmtudisc: 1,
        bind_no_port: false,
        port_range: 0,
        minttl: 0,
        ext: None,
        out: None,
        waiting: None,
        wake: None,
        ext_listen: None,
        gate: None,
        gate_net: None,
        heard: Vec::new(),
        cookie_at: 0,
        ino: crate::unix::new_ino(),
        uid,
        gid,
        mode: 0o777,
        mtime: now,
        ctime: now,
        xattrs: Default::default(),
        generation: 0,
        ct_seq: 0,
        ack_due: 0,
        fw_hold: VecDeque::new(),
        fw_next: 0,
        fw_tries: 0,
        fw_fin: false,
        ti: crate::tcpinfo::Stats::new(crate::netconf::get(netns).cong),
        gone: false,
    }))
}

/// socket(AF_INET, SOCK_STREAM | SOCK_DGRAM, protocol): 型と protocol は呼ぶほうで見た (socket.rs の inet_check)
/// landlock が見るソケットか (Linux の sk_is_tcp / sk_is_udp: SOCK_STREAM の IPPROTO_TCP、SOCK_DGRAM の IPPROTO_UDP) と、
/// もう口が決まっているか (inet_num。UDP は決まっていなければ送る・つなぐときに autobind する)
pub fn ll_kind(u: &InetRef) -> (Option<bool>, bool) {
    let s = u.borrow();
    let kind = match (s.tcp, s.protocol) {
        (true, 6) => Some(true),
        (false, 17) => Some(false),
        _ => None,
    };
    (kind, s.num != 0)
}

pub fn create(typ: u64, protocol: u64) -> Result<InetRef, i64> {
    crate::heap::room_in(all(), 1)?;
    let tcp = typ == 1;
    let c = proc::current_cred_ref();
    Ok(new_sock_as(tcp, if protocol != 0 { protocol as u8 } else if tcp { 6 } else { 17 }, c.fsuid, c.fsgid, crate::ns::net().unwrap_or(0)))
}

/// socket(AF_INET6, ...): IPV6_V6ONLY ははじめ 0 (net.ipv6.bindv6only)。IPv4 の IP_MULTICAST_ALL ははじめ 0 (Linux の
/// inet6_create は inet_create とちがって MC_ALL を立てない: 入っていない IPv4 の組あてのものは受けない)
pub fn create6(typ: u64, protocol: u64) -> Result<InetRef, i64> {
    let u = create(typ, protocol)?;
    let mut s = u.borrow_mut();
    s.family = AF_INET6;
    s.mc_all = false;
    drop(s);
    Ok(u)
}

pub fn family(u: &InetRef) -> u16 {
    u.borrow().family
}

pub fn file_of(u: InetRef, flags: u64) -> FileRef {
    file::new(Kind::Ops(Rc::new(InetFile(u))), file::O_RDWR | if flags & 0o4000 != 0 { file::O_NONBLOCK } else { 0 })
}

// ---- AppArmor (af_inet.c。v9 の決まりなら番地まで見る (apparmor.rs の inet_perm)。番地は記録にも) ----

/// 番地の確かめ (af_inet.c の map_addr: 名前がなければよい、AF_INET は 16 バイト、AF_INET6 は 24 バイトなければ EINVAL、
/// ほかの family は EAFNOSUPPORT)。決まりのあるプロセスだけ
pub fn aa_map_addr(a: Option<&[u8]>) -> Result<(), i64> {
    let Some(a) = a.filter(|a| a.len() >= 2) else { return Ok(()) };
    match u16::from_le_bytes([a[0], a[1]]) {
        2 if a.len() < 16 => Err(crate::why::inval()),
        2 => Ok(()),
        10 if a.len() < 24 => Err(crate::why::inval()),
        10 => Ok(()),
        _ => Err(-97),
    }
}

/// いまのプロセスの決まりで、このソケットへの op。自分の番地は今の名前 (getsockname と同じ)、bind は bind する名前
/// (saddr= と src=)、相手のあることは相手の名前 (daddr= と dest=)
pub fn aa_perm(u: &InetRef, op: &str, request: u32, what: crate::apparmor::InetOp) -> Result<(), i64> {
    use crate::apparmor::{InetOp, inet_addr_audit};
    let (typ, proto, sk, local) = {
        let s = u.borrow();
        let sk = inet_addr_audit(Some(&name_of(&s, s.rcv_saddr, if s.v6 { s.rcv6 } else { mapped(s.rcv_saddr) }, s.sport)), "laddr", "lport")
            + &inet_addr_audit(Some(&name_of(&s, s.daddr, peer6(&s), s.dport)), "faddr", "fport");
        let local = name_of(&s, if s.rcv_saddr != 0 { s.rcv_saddr } else { s.saddr }, local6(&s), s.sport);
        (if s.tcp { 1 } else { 2 }, s.protocol as u32, sk, local)
    };
    let (bind, remote) = match &what {
        InetOp::Bind(a) => (Some(*a), None),
        InetOp::Remote(r) => (None, *r),
        _ => (None, None),
    };
    let pre = || {
        let mut s = sk.clone();
        s.push_str(&inet_addr_audit(Some(bind.unwrap_or(&local)), "saddr", "src"));
        s.push_str(&inet_addr_audit(remote, "daddr", "dest"));
        crate::apparmor::NetAudit { pre: s, post: String::new() }
    };
    crate::apparmor::inet_perm(op, request, typ, proto, &local, what, &pre)
}

// ---- アドレス ----

/// eth0 のアドレス (なければ 0)
fn eth() -> u32 {
    u32::from_be_bytes(net::addr().octets())
}

/// aios の中のアドレスか (Linux の RTN_LOCAL: 127.0.0.0/8 と、分けていない NET の eth0 のアドレス)。分けた NET の
/// 127.0.0.0/8 は、lo を一度 UP にして番地ができてから
pub fn is_local(a: u32, netns: u64) -> bool {
    (a >> 24 == 127 && crate::ns::lo_state(netns).has_v4()) || if netns == 0 { net::is_eth_addr(a) } else { crate::gate::me(netns) == Some(a) }
}

fn is_multicast(a: u32) -> bool {
    a >> 28 == 0xe
}

/// 組あてかブロードキャストか
pub fn is_special(a: u32) -> bool {
    is_multicast(a) || is_broadcast(a)
}

fn is_broadcast(a: u32) -> bool {
    if a == u32::MAX {
        return true;
    }
    let bcast = |base: u32, p: u32| p < 31 && a == base | (u32::MAX >> p);
    net::cidr().is_some_and(|c| bcast(u32::from_be_bytes(c.address().octets()), c.prefix_len() as u32))
        || net::extra4().iter().any(|x| bcast(x.addr, x.prefix as u32) || (x.brd != 0 && a == x.brd))
}

/// あて先へのみち (Linux の ip_route_output): (あて先, 送り元, aios の中か)。あて先 0.0.0.0 は自分 (送り元か
/// 127.0.0.1)。外へ出られなければ ENETUNREACH。口 (oif) を決めていれば、表に道がなくても、その口の網にいるとみなす
fn route(netns: u64, daddr: u32, saddr: u32, oif: i32) -> Result<(u32, u32, bool), i64> {
    // 分けた NET の lo が UP でなければ道がない (127.0.0.1 へも)
    if netns != 0 && crate::ns::lo_state(netns) != crate::ns::Lo::Up {
        return Err(-ENETUNREACH);
    }
    if daddr == 0 {
        let d = if saddr != 0 { saddr } else { LOOPBACK };
        return Ok((d, if saddr != 0 { saddr } else { LOOPBACK }, true));
    }
    if daddr >> 24 == 127 {
        return Ok((daddr, if saddr != 0 { saddr } else { LOOPBACK }, true));
    }
    if netns == 0 && net::is_eth_addr(daddr) {
        // local の道の prefsrc (secondary の番地へは primary から)
        return Ok((daddr, if saddr != 0 { saddr } else { net::src4(daddr) }, true));
    }
    // 分けた NET の、自分の番地と、つながっているほかの NET の番地
    if netns != 0 && (crate::gate::me(netns) == Some(daddr) || crate::gate::peer(netns, daddr).is_some()) {
        return Ok((daddr, if saddr != 0 { saddr } else { crate::gate::seen_as(netns) }, true));
    }
    // 分けた NET からは、あけた口だけ (gate.rs。ポートは ext_connect と ext_udp_send が見る)
    if (netns != 0 && !crate::gate::may_send(netns, daddr, None)) || net::get().is_none() || eth() == 0 || (oif == 0 && !net::routed4(daddr)) {
        return Err(-ENETUNREACH);
    }
    // 送り元は道の prefsrc (netlink で足した番地があれば、あて先の網のもの)
    Ok((daddr, if saddr != 0 { saddr } else { net::src4(daddr) }, false))
}

/// 組あてと 255.255.255.255 に出す口はあるか (ip_route_output_key_hash_rcu): 口か送り元 (saddr) を決めていれば、表を
/// 見ずにその口から。でなければ表 (分けた NET の main の表は空)。lo が UP でなければ、どちらもない
fn mcast_route(netns: u64, saddr: u32, oif: i32) -> Result<(), i64> {
    if oif != 0 && !crate::netlink::dev_exists(netns, oif) {
        return Err(-ENODEV);
    }
    let up = netns == 0 || crate::ns::lo_state(netns) == crate::ns::Lo::Up;
    let table = netns == 0 && net::get().is_some() && eth() != 0;
    (up && (oif != 0 || saddr != 0 || table)).then_some(()).ok_or(-ENETUNREACH)
}

/// 口を決めた道 (flowi4_oif / flowi6_oif) が、ふつうの道とどうちがうか
#[derive(Clone, Copy, PartialEq)]
enum Via {
    /// ふつうの道 (口を決めていないか、決めた口がふつうの道と同じ)
    Normal,
    /// 自分あてで、受けた口はこれ (Linux の rt_iif: 決めた口)
    Local(i32),
    /// その口に出して、だれも受けない (lo へ自分のでない番地: ip_rcv が捨てる。eth0 へ 127.0.0.0/8 や ::1: local の
    /// 道の口 lo と合わないので、ふつうの道で外へ出る)
    Drop(i32),
}

/// 口を決めずに自分あてに送ったものを受ける口 (Linux の rt_iif: その番地の local の道の口。eth0 の番地は eth0、
/// ほかは lo)
fn iif4(netns: u64, daddr: u32) -> i32 {
    if netns == 0 && net::is_eth_addr(daddr) { crate::netlink::ETH_INDEX } else { crate::netlink::LO_INDEX }
}

/// IPv6 のもの (::1 は lo、ほかの自分の番地は eth0 のもの)
fn iif6(netns: u64, daddr: u128) -> i32 {
    if netns == 0 && daddr != LOOPBACK6 { crate::netlink::ETH_INDEX } else { crate::netlink::LO_INDEX }
}

/// IPv4 のユニキャストを、決めた口から (ip_route_output_key_hash_rcu): ない口は ENODEV。lo からは自分の番地
/// (127.0.0.0/8 と eth0 のもの) が自分あて、ほかは lo に出して捨てる (道がなくても、口のつながりにいるとみなす)。
/// eth0 からは eth0 の番地が自分あて (受けた口は eth0)、127.0.0.0/8 は外へ出して捨てる
fn via4(netns: u64, daddr: u32, oif: i32) -> Result<Via, i64> {
    if oif == 0 {
        return Ok(Via::Normal);
    }
    if !crate::netlink::dev_exists(netns, oif) {
        return Err(-ENODEV);
    }
    let lo = oif == crate::netlink::LO_INDEX;
    let loopback = daddr >> 24 == 127;
    Ok(if daddr == 0 || (is_local(daddr, netns) && (lo || !loopback)) {
        Via::Local(oif)
    } else if lo || loopback {
        Via::Drop(oif)
    } else {
        Via::Normal
    })
}

/// IPv6 を決めた口から (ip6_route_output の RT6_LOOKUP_F_IFACE): lo からは ::1 だけ (ほかは ENETUNREACH: eth0 の
/// 番地も lo の道にない)。eth0 からは eth0 の番地が自分あて、::1 は外へ出して捨てる。ほかの口は ENETUNREACH
fn via6(netns: u64, daddr: u128, oif: i32) -> Result<Via, i64> {
    if oif == 0 {
        return Ok(Via::Normal);
    }
    if oif == crate::netlink::LO_INDEX {
        return if daddr == LOOPBACK6 && is_local6(daddr, netns) { Ok(Via::Local(oif)) } else { Err(crate::addrconf::no_route(netns)) };
    }
    if oif != crate::netlink::ETH_INDEX || netns != 0 {
        return Err(-ENETUNREACH);
    }
    if crate::addrconf::eth_off() {
        return Err(crate::addrconf::no_route(netns));
    }
    Ok(if daddr == LOOPBACK6 {
        Via::Drop(oif)
    } else if is_local6(daddr, netns) {
        Via::Local(oif)
    } else {
        Via::Normal
    })
}

/// sockaddr_in (16 バイト)
fn sockaddr(a: u32, port: u16) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..2].copy_from_slice(&AF_INET.to_le_bytes());
    b[2..4].copy_from_slice(&port.to_be_bytes());
    b[4..8].copy_from_slice(&a.to_be_bytes());
    b
}

fn parse(a: &[u8]) -> (u16, u16, u32) {
    let fam = u16::from_le_bytes([a[0], a[1]]);
    let port = if a.len() >= 4 { u16::from_be_bytes([a[2], a[3]]) } else { 0 };
    let addr = if a.len() >= 8 { u32::from_be_bytes([a[4], a[5], a[6], a[7]]) } else { 0 };
    (fam, port, addr)
}

fn ipv4(a: u32) -> Ipv4Address {
    Ipv4Address::from_bits(a)
}

// ---- IPv6 のアドレス (128 ビットの数。:: は 0、::1 は 1) ----

/// v4 の番地を写したもの (::ffff:a.b.c.d)
fn mapped(a: u32) -> u128 {
    0xffff_0000_0000u128 | a as u128
}

fn is_mapped(a: u128) -> bool {
    a >> 32 == 0xffff
}

fn v6_multicast(a: u128) -> bool {
    a >> 120 == 0xff
}

/// scope id がいるもの (__ipv6_addr_needs_scope_id: fe80::/10 と、multicast の link-local・interface-local)
fn v6_needs_scope(a: u128) -> bool {
    a >> 118 == 0x3fa || (v6_multicast(a) && matches!((a >> 112) & 0xf, 1 | 2))
}

/// aios の中の IPv6 のアドレスか (::1 と eth0 のもの)。分けた NET は lo が UP のときの ::1 だけ。::1 は、lo の disable_ipv6 で
/// なくなる
pub fn is_local6(a: u128, netns: u64) -> bool {
    if a == LOOPBACK6 { crate::addrconf::has_lo6(netns) } else { netns == 0 && crate::addrconf::is_mine(a) }
}

/// IPv6 のあて先へのみち (ip6_route_output と ip6_dst_lookup_tail): (あて先, 送り元, 自分あてか)。自分の番地へは
/// lo (送り元はあて先そのもの)、ほかは addrconf の道の表 (なければ ENETUNREACH) で、送り元は決めていなければ
/// ipv6_dev_get_saddr。送り元にできる番地が 1 つもなければ EADDRNOTAVAIL (addrconf::no_route)。scope のいる番地と組あての口が
/// eth0 でなければ ENETUNREACH (lo には組あての道がない)。分けた NET の中は ::1 だけ。lo だけ切ってあると、::1 も eth0 の
/// 既定の道から外へ (Linux と同じ)
fn route6(netns: u64, daddr: u128, saddr: u128, scope: u32, prefs: u32) -> Result<(u128, u128, bool), i64> {
    if (v6_needs_scope(daddr) || v6_multicast(daddr)) && scope != 0 && scope != crate::netlink::ETH_INDEX as u32 {
        return Err(-ENETUNREACH);
    }
    if is_local6(daddr, netns) {
        return Ok((daddr, if saddr != 0 { saddr } else { daddr }, true));
    }
    if netns != 0 || crate::addrconf::lookup(daddr).is_none() {
        return Err(if saddr != 0 { -ENETUNREACH } else { crate::addrconf::no_route(netns) });
    }
    let src = if saddr != 0 { saddr } else { crate::addrconf::source_for_prefs(daddr, prefs).ok_or(-ENETUNREACH)? };
    Ok((daddr, src, false))
}

/// sockaddr_in6 (28 バイト: family、port、flowinfo、addr、scope_id)。scope のいる番地 (link-local) の scope id は eth0
/// (ipv6_iface_scope_id: Linux はソケットの口か、受けた口。aios の口は 1 つ)
fn sockaddr6(a: u128, port: u16) -> [u8; 28] {
    let mut b = [0u8; 28];
    b[..2].copy_from_slice(&AF_INET6.to_le_bytes());
    b[2..4].copy_from_slice(&port.to_be_bytes());
    b[8..24].copy_from_slice(&a.to_be_bytes());
    if v6_needs_scope(a) {
        b[24..28].copy_from_slice(&(crate::netlink::ETH_INDEX as u32).to_le_bytes());
    }
    b
}

/// sockaddr_in6 を読む: (family, port, addr, scope_id)。短いところは 0
fn parse6(a: &[u8]) -> (u16, u16, u128, u32) {
    let fam = if a.len() >= 2 { u16::from_le_bytes([a[0], a[1]]) } else { 0 };
    let port = if a.len() >= 4 { u16::from_be_bytes([a[2], a[3]]) } else { 0 };
    let addr = if a.len() >= 24 { u128::from_be_bytes(a[8..24].try_into().unwrap()) } else { 0 };
    let scope = if a.len() >= 28 { u32::from_le_bytes(a[24..28].try_into().unwrap()) } else { 0 };
    (fam, port, addr, scope)
}

/// 自分の名前の IPv6 の番地 (inet6_getname: sk_v6_rcv_saddr、:: なら np->saddr。IPv4 のものは写した番地)
fn local6(s: &Inet) -> u128 {
    if s.v6 {
        return if s.rcv6 != 0 { s.rcv6 } else { s.saddr6 };
    }
    let a = if s.rcv_saddr != 0 { s.rcv_saddr } else { s.saddr };
    if a == 0 && !is_mapped(s.rcv6) { 0 } else { mapped(a) }
}

/// 相手の IPv6 の番地
fn peer6(s: &Inet) -> u128 {
    if s.v6 {
        s.daddr6
    } else if s.daddr == 0 {
        0
    } else {
        mapped(s.daddr)
    }
}

/// ソケットの名前 (family のもの)
fn name_of(s: &Inet, a4: u32, a6: u128, port: u16) -> Vec<u8> {
    if s.family == AF_INET6 { sockaddr6(a6, port).to_vec() } else { sockaddr(a4, port).to_vec() }
}

/// lo の決まりに通すパケットの送り元とあて先 (IPv6 のつながりなら v6 の欄)。rev は相手からのもの
fn ends(s: &Inet, rev: bool) -> crate::nfhook::Ends {
    use crate::nfhook::Ends;
    match (s.v6, rev) {
        (true, false) => Ends::V6(s.saddr6, s.daddr6),
        (true, true) => Ends::V6(s.daddr6, s.saddr6),
        (false, false) => Ends::V4(s.saddr, s.daddr),
        (false, true) => Ends::V4(s.daddr, s.saddr),
    }
}

/// bind で決めていないアドレスを手放す (Linux の inet_reset_saddr: v6 の欄も)
fn reset_saddr(s: &mut Inet) {
    s.saddr = 0;
    s.rcv_saddr = 0;
    s.rcv6 = 0;
    s.saddr6 = 0;
    s.v6 = false;
}

// ---- ポートの表 ----

/// その口のポートにいるもの (bind した順。消えたものは掃く)
fn owners(netns: u64, tcp: bool, port: u16) -> Vec<InetRef> {
    let k = (netns, tcp, port);
    let Some(v) = ports().get_mut(&k) else { return Vec::new() };
    v.retain(|_, w| w.strong_count() > 0);
    let out: Vec<InetRef> = v.values().filter_map(|w| w.upgrade()).collect();
    if v.is_empty() {
        ports().remove(&k);
    }
    out
}

/// connect が、つなぐ先を決めたソケット u の自分のポートに port を使えるか (Linux の __inet_hash_connect): だれもいないか、いるのが
/// connect で取ったもの (picked) だけで、4 つ組がほかと同じでない (tuple_used)。相手がちがえば、同じポートからいくつでもつなげる
fn port_shares(u: &InetRef, port: u16) -> bool {
    let (netns, saddr, daddr, dport) = {
        let s = u.borrow();
        (s.net, s.saddr, s.daddr, s.dport)
    };
    if netns == 0 && out_busy(true, port) {
        return false;
    }
    if let Some(v) = ports().get(&(netns, true, port))
        && v.values().filter_map(|w| w.upgrade()).any(|o| !o.borrow().picked)
    {
        return false;
    }
    !tuple_used(u, saddr, port, daddr, dport)
}

/// そのポートにだれもいないか (空いているポートを探すとき: 中身は写さない)
fn port_free(netns: u64, tcp: bool, port: u16) -> bool {
    if netns == 0 && out_busy(tcp, port) {
        return false;
    }
    let k = (netns, tcp, port);
    let Some(v) = ports().get_mut(&k) else { return true };
    if v.values().any(|w| w.strong_count() > 0) {
        return false;
    }
    ports().remove(&k);
    true
}

/// 分けた NET の中のソケットが、外と話すのに使っている外のポート (中のポートとは別の番号: 外のものや、ほかの NET の中のものと
/// ぶつからないように)
static OUT_PORTS: Bkl<BTreeMap<(bool, u16), W>> = Bkl::new(BTreeMap::new());

fn out_busy(tcp: bool, port: u16) -> bool {
    OUT_PORTS.get().contains_key(&(tcp, port))
}

/// 外のポート port で話している、分けた NET の中のソケット
fn out_sock(tcp: bool, port: u16) -> Option<InetRef> {
    OUT_PORTS.get().get(&(tcp, port))?.upgrade().filter(|u| u.try_borrow_mut().is_ok_and(|s| s.ext.is_some()))
}

/// 分けた NET の中のソケットが取っている外のポート (手放すと空く)
struct OutPort {
    net: u64,
    tcp: bool,
    port: u16,
}

/// (NET、TCP か) ごとの、取っている外のポートの数
static OUT_COUNT: Bkl<BTreeMap<(u64, bool), usize>> = Bkl::new(BTreeMap::new());

impl Drop for OutPort {
    fn drop(&mut self) {
        OUT_PORTS.get().remove(&(self.tcp, self.port));
        let m = OUT_COUNT.get();
        let k = (self.net, self.tcp);
        if let Some(n) = m.get_mut(&k) {
            *n -= 1;
            if *n == 0 {
                m.remove(&k);
            }
        }
    }
}

/// u のために外のポートを 1 つ (なければ EADDRNOTAVAIL)。外のポートは、この機械のものみなで分けて使う: 1 つの NET は 4 分の 1
/// (ふつうは 7058) まで、分けた NET みなで 4 分の 3 まで (閉じて、送り終わりを待っているものも数える): 1 つの箱が使いきって、
/// この機械やほかの箱が外へつなげなくならないように。閉じたあと送り終わりを待っているもの (net::orphan) のポートも避ける
fn out_port(u: &InetRef, tcp: bool) -> Result<u16, i64> {
    let net = u.borrow().net;
    // 外のポートは、この機械の NET の ip_local_port_range から
    let (lo, hi) = crate::netconf::get(0).ports;
    let range = (hi - lo) as u32 + 1;
    let part = (range as usize).div_ceil(4);
    let m = OUT_COUNT.get();
    let (left, all_left) = if tcp { net::orphans_of(net) } else { (0, 0) };
    let mine = m.get(&(net, tcp)).copied().unwrap_or(0) + left;
    let all = m.iter().filter(|(k, _)| k.1 == tcp).map(|(_, n)| *n).sum::<usize>() + all_left;
    if mine >= part || all >= part * 3 {
        return Err(-EADDRNOTAVAIL);
    }
    let start = crate::rand::u32() % range;
    let port = (0..range).map(|i| lo + ((start + i) % range) as u16).find(|&p| port_free(0, tcp, p) && !(tcp && net::closing(p, None, None))).ok_or(-EADDRNOTAVAIL)?;
    OUT_PORTS.get().insert((tcp, port), Rc::downgrade(u));
    *m.entry((net, tcp)).or_insert(0) += 1;
    u.borrow_mut().out = Some(OutPort { net, tcp, port });
    Ok(port)
}

/// 分けた NET にわたした外のソケット (GATE_PORT)
static GATED: Bkl<Vec<W>> = Bkl::new(Vec::new());

/// 分けた NET の中の UDP に、わたした口から送ってきた相手
#[derive(Clone, Copy)]
struct Heard {
    /// 中から見える番地とポート
    from: (u32, u16),
    /// この機械の外の NET のものなら、もとの番地と、送ったさき (答えは、そこから来たように見せる)
    host: Option<(u32, u32)>,
}

/// 覚えておく相手の数。こえたら古いものから忘れる (送り元をいつわったものが来ても、使うメモリはここまで)
const HEARD: usize = 256;

fn hear(s: &mut Inet, from: (u32, u16), host: Option<(u32, u32)>) {
    if let Some(i) = s.heard.iter().position(|h| h.from == from) {
        s.heard.remove(i);
    } else if s.heard.len() == HEARD {
        s.heard.remove(0);
    }
    s.heard.push(Heard { from, host });
}

fn heard(u: &InetRef, addr: u32, port: u16) -> Option<Heard> {
    u.borrow().heard.iter().rev().find(|h| h.from == (addr, port)).copied()
}

/// 外のポート port への TCP の口のうち、opens が受けると言うもの: 中の (NET, ポート)
fn gate_at(port: u16, opens: impl Fn(&Inet) -> bool) -> Option<(u64, u16)> {
    GATED.get().iter().filter_map(|w| w.upgrade()).find_map(|h| h.try_borrow().ok().and_then(|h| h.gate.filter(|_| h.tcp && h.num == port && opens(&h))))
}

/// 中のポートにわたされた、外のソケット
fn gate_of(netns: u64, tcp: bool, port: u16) -> Option<InetRef> {
    GATED.get().iter().filter_map(|w| w.upgrade()).find(|h| h.try_borrow().is_ok_and(|h| h.tcp == tcp && h.gate == Some((netns, port))))
}

/// daddr が、つながっているほかの NET の番地なら、その NET (いま動いていなければ、中の None)
fn peer_net(netns: u64, daddr: u32) -> Option<Option<u64>> {
    crate::gate::peer(netns, daddr).map(|door| door?.try_borrow().ok()?.gate_net)
}

/// 中どうしのつなぎで、その NET にはだれも listen していないとき: 外の口なら分けた NET の中のものへ、分けた NET の 127.0.0.1 の
/// つないだ口 (--link) なら外のものへ (それが、ほかの分けた NET にわたした口でもよい)、つながっているほかの NET の番地なら
/// その中のものへ
fn gate_listener(netns: u64, daddr: u32, dport: u16) -> Option<InetRef> {
    let lo = crate::netlink::LO_INDEX;
    if let Some(net) = peer_net(netns, daddr) {
        let net = net?;
        return lookup_listener(net, crate::gate::me(net).unwrap_or(daddr), dport, lo);
    }
    let (addr, port) = if netns == 0 {
        (daddr, dport)
    } else if daddr >> 24 == 127 {
        crate::gate::link(netns, dport)?
    } else {
        return None;
    };
    if netns != 0 && let Some(l) = lookup_listener(0, addr, port, iif4(0, addr)) {
        return Some(l);
    }
    let (net, inner) = gate_at(port, |h| h.rcv_saddr == 0 || h.rcv_saddr == addr)?;
    lookup_listener(net, LOOPBACK, inner, lo)
}

/// setsockopt の SOL_AIOS: 外の NET のソケット u で、いまのプロセスの分けた NET の口をあける (gate.rs)
fn gate_set(u: &InetRef, opt: i32, val: &[u8]) -> R {
    let Some(netns) = crate::ns::net().filter(|_| u.borrow().net == 0) else { return Err(-ENOPROTOOPT) };
    if !crate::ns::net_admin() {
        return Err(-EPERM);
    }
    match opt {
        crate::gate::GATE_OUT => crate::gate::set_out(netns, val, |fd| {
            let f = crate::socket::inet(fd as u64)?;
            let ok = f.try_borrow().is_ok_and(|s| s.net == 0 && s.tcp && s.family == AF_INET);
            if ok { Ok(Rc::downgrade(&f)) } else { Err(crate::why::inval()) }
        })?,
        crate::gate::GATE_NET => {
            let mut s = u.borrow_mut();
            if !s.tcp || s.family != AF_INET || s.num != 0 || s.state != St::Close {
                return Err(crate::why::inval());
            }
            s.gate_net = Some(netns);
        }
        crate::gate::GATE_PORT if val.len() >= 4 => {
            let inner = u16::try_from(u32::from_le_bytes(val[..4].try_into().unwrap())).ok().filter(|&p| p != 0).ok_or_else(|| crate::why::inval())?;
            let mut s = u.borrow_mut();
            if s.family != AF_INET || s.num == 0 || s.state != St::Close || s.gate.is_some() || gate_of(netns, s.tcp, inner).is_some() {
                return Err(crate::why::inval());
            }
            s.gate = Some((netns, inner));
            // UDP の外の口は、中でそのポートに bind したものが持つ
            if let Some((h, n)) = s.ext.take().zip(net::get()) {
                n.sockets.remove(h);
            }
            let v = GATED.get();
            v.retain(|w| w.strong_count() > 0);
            v.push(Rc::downgrade(u));
        }
        _ => return Err(-ENOPROTOOPT),
    }
    Ok(0)
}

fn hash_port(u: &InetRef, port: u16) {
    let (k, q) = {
        let mut s = u.borrow_mut();
        let q = {
            let n = PSEQ.get();
            *n += 1;
            *n
        };
        s.num = port;
        s.sport = port;
        s.hashed = true;
        s.picked = false;
        s.pseq = q;
        ((s.net, s.tcp, port), q)
    };
    ports().entry(k).or_default().insert(q, Rc::downgrade(u));
    if !k.1 && u.borrow().reuseport {
        reuse_add(u, port);
    }
}

/// 組をひとつ作る (reuseport_alloc: u だけの組)
fn reuse_new(u: &InetRef) -> ReuseRef {
    let socks = alloc::vec![Rc::downgrade(u)];
    Rc::new(RefCell::new(Reuse { socks, prog: None }))
}

/// UDP の bind で SO_REUSEPORT の組に入る (udp_reuseport_add_sock: 同じ持ち主でそろったもの (reuseport_match) の組の
/// うしろへ。bind する前に作った自分の組は捨てる (そのプログラムも)。そろったものがなければ自分の組 (bind する前に
/// 作ったものはそのまま))
fn reuse_add(u: &InetRef, port: u16) {
    let me = me_of(&u.borrow());
    let peer = owners(me.net, false, port).into_iter().filter(|o| !Rc::ptr_eq(o, u)).find(|o| {
        let o = o.borrow();
        o.reuseport && o.uid == me.uid && reuse_peer(&me, &o)
    });
    reuse_join(u, peer);
}

/// TCP の listen で SO_REUSEPORT の組に入る (__inet_hash の inet_reuseport_add_sock: listen している同じ持ち主で
/// そろったものの組のうしろへ。なければ自分の組)
fn reuse_listen(u: &InetRef) {
    let me = me_of(&u.borrow());
    let port = u.borrow().num;
    let v = listeners().get(&(me.net, port));
    let list: Vec<InetRef> = v.iter().flat_map(|v| v.values()).filter_map(|w| w.upgrade()).collect();
    let peer = list.into_iter().filter(|o| !Rc::ptr_eq(o, u)).find(|o| {
        let o = o.borrow();
        o.state == St::Listen && o.hashed && o.num == port && o.reuseport && o.uid == me.uid && reuse_peer(&me, &o)
    });
    reuse_join(u, peer);
}

/// peer の組のうしろへ入る (reuseport_add_sock: 自分の組は捨てる)。peer がなければ自分の組 (reuseport_alloc: もう
/// あればそのまま)
fn reuse_join(u: &InetRef, peer: Option<InetRef>) {
    let g = match peer {
        Some(o) => {
            let g = o.borrow_mut().rgrp.get_or_insert_with(|| reuse_new(&o)).clone();
            g.borrow_mut().socks.push(Rc::downgrade(u));
            g
        }
        None => {
            let g = u.borrow().rgrp.clone();
            g.unwrap_or_else(|| reuse_new(u))
        }
    };
    u.borrow_mut().rgrp = Some(g);
}

/// 組から出る (reuseport_detach_sock: 最後のものをその穴へ)
fn reuse_detach(u: &InetRef) {
    let Some(g) = u.borrow_mut().rgrp.take() else { return };
    let mut g = g.borrow_mut();
    if let Some(i) = g.socks.iter().position(|w| w.as_ptr() == Rc::as_ptr(u)) {
        g.socks.swap_remove(i);
    }
}

/// SO_ATTACH_REUSEPORT_CBPF (sk_reuseport_attach_filter: struct sock_fprog の 16 バイト、止めてあれば EPERM、
/// プログラムの確かめ。reuseport_attach_prog: 表にないもの (UDP は bind の前、TCP は CLOSE のもの) は SO_REUSEPORT
/// なら組を作り (でなければ EINVAL)、表にあるのに組がなければ EINVAL (TCP の SO_REUSEPORT で listen したものには
/// listen が作った組がある)。前のプログラムは置きかえる
fn reuse_attach(u: &InetRef, val: &[u8]) -> Result<(), i64> {
    if val.len() < crate::sockfilter::FPROG {
        return Err(crate::why::inval());
    }
    if u.borrow().sk.filter_locked {
        return Err(-EPERM);
    }
    let p = crate::sockfilter::load(val)?;
    let g = {
        let s = u.borrow();
        match &s.rgrp {
            Some(g) => g.clone(),
            None if s.reuseport && if s.tcp { s.state == St::Close } else { !s.hashed } => {
                drop(s);
                let g = reuse_new(u);
                u.borrow_mut().rgrp = Some(g.clone());
                g
            }
            None => return Err(crate::why::inval()),
        }
    };
    g.borrow_mut().prog = Some(p);
    Ok(())
}

/// SO_DETACH_REUSEPORT_BPF (止めてあれば EPERM。reuseport_detach_prog: 組がなければ SO_REUSEPORT で ENOENT、でなければ
/// EINVAL。プログラムがなければ ENOENT)
fn reuse_detach_prog(u: &InetRef) -> Result<(), i64> {
    const ENOENT: i64 = 2;
    let s = u.borrow();
    if s.sk.filter_locked {
        return Err(-EPERM);
    }
    let Some(g) = &s.rgrp else {
        return Err(if s.reuseport { -ENOENT } else { crate::why::inval() });
    };
    g.borrow_mut().prog.take().map(|_| ()).ok_or(-ENOENT)
}

/// SO_REUSEPORT の組からえらぶ (reuseport_select_sock): 組のプログラムを UDP の頭のうしろから動かして
/// (run_bpf_filter)、答えの番号のもの。プログラムがない、番号が組の数より大きいときは r のまま
/// (Linux はハッシュでえらぶ)
#[allow(clippy::too_many_arguments)]
fn reuse_pick(r: InetRef, e: crate::nfhook::Ends, sport: u16, dport: u16, data: &[u8], tos: u8, ttl: u8, mark: u32) -> InetRef {
    let Some((g, p)) = reuse_prog(&r) else { return r };
    let i = with_udp_skb(e, sport, dport, data, tos, ttl, Rx::Lo, mark, true, |skb| p.run(skb));
    reuse_nth(&g, i).unwrap_or(r)
}

/// r の組とそのプログラム
fn reuse_prog(r: &InetRef) -> Option<(ReuseRef, alloc::sync::Arc<crate::sockfilter::Prog>)> {
    let g = r.borrow().rgrp.clone()?;
    let p = g.borrow().prog.clone()?;
    Some((g, p))
}

/// 組の i 番目 (組の数より大きければなし)
fn reuse_nth(g: &ReuseRef, i: u32) -> Option<InetRef> {
    g.borrow().socks.get(i as usize).and_then(|w| w.upgrade())
}

/// TCP の SYN で listen しているものの組からえらぶ (inet_lhash2_lookup の lookup_reuseport): 組のプログラムを
/// Linux が lo に流す SYN (from から) の TCP の頭 (オプションも) のうしろから動かして、答えの番号のもの
fn tcp_reuse_pick(from: &InetRef, l: InetRef, e: crate::nfhook::Ends, sport: u16, dport: u16, isn: u32, mss: u16) -> InetRef {
    let Some((g, p)) = reuse_prog(&l) else { return l };
    let (tos, ttl, mark) = {
        let s = from.borrow();
        (ip_tos(&s), ip_ttl(&s), s.sk.mark)
    };
    let v6 = matches!(e, crate::nfhook::Ends::V6(..));
    let pkt = syn_pkt(e, sport, dport, crate::nfhook::SYN, isn, 0, mss, tos, ttl);
    let hdr = if v6 { 40 } else { 20 } + 40;
    let i = with_ip_skb(&pkt, v6, hdr, Rx::Lo, mark, |skb| p.run(skb));
    reuse_nth(&g, i).unwrap_or(l)
}

/// Linux が lo に流す SYN か SYN-ACK (IP の頭から。オプションは MSS、SACK、timestamp、窓の倍率の 20 バイト)。窓は
/// SYN が 65495、SYN-ACK が 65483 (lo の MTU と既定の入れ物での Linux の値。IPv6 は 65476 と 65464)。IP の id は
/// SYN が乱数、ほかは 0
#[allow(clippy::too_many_arguments)]
fn syn_pkt(e: crate::nfhook::Ends, sport: u16, dport: u16, flags: u8, seq: u32, ack: u32, mss: u16, tos: u8, ttl: u8) -> Vec<u8> {
    use crate::nfhook;
    let v6 = matches!(e, nfhook::Ends::V6(..));
    let synack = flags & nfhook::ACK != 0;
    let ts = (crate::timer::uptime_ns() / 1_000_000) as u32;
    let opts = nfhook::syn_opts(mss, ts, if synack { ts } else { 0 });
    let (win, id) = match (synack, v6) {
        (true, false) => (65483, 0),
        (false, false) => (65495, crate::rand::u32() as u16),
        (true, true) => (65464, 0),
        (false, true) => (65476, 0),
    };
    nfhook::tcp_ends(e, sport, dport, seq, ack, flags, win, &opts, tos, ttl, id, &[])
}

/// TCP の SO_ATTACH_FILTER (tcp_filter: sk_filter_trim_cap を TCP の頭から、TCP の頭 (オプションも) より短くは
/// 切らない)。pkt は lo に流れるもの (IP の頭から)、mark は送り手の。捨てるなら None、ほかは残す中身のバイト数
fn tcp_filter(to: &InetRef, pkt: &[u8], v6: bool, mark: u32) -> Option<usize> {
    let Some(f) = to.borrow().sk.filter.clone() else {
        return Some(usize::MAX);
    };
    let ip = if v6 { 40 } else { 20 };
    let doff = (pkt[ip + 12] >> 4) as usize * 4;
    with_ip_skb(pkt, v6, ip, Rx::Lo, mark, |skb| crate::sockfilter::trim(&f, skb, doff)).map(|n| n - doff)
}

/// 表から出す (inet_num は 0 に。名前に見せるポートは TCP ではそのまま: Linux の inet_put_port)
fn put_port(u: &InetRef) {
    let k = {
        let mut s = u.borrow_mut();
        if !s.hashed {
            return;
        }
        s.hashed = false;
        let k = ((s.net, s.tcp, s.num), s.pseq);
        s.num = 0;
        s.pseq = 0;
        k
    };
    if !k.0.1 {
        reuse_detach(u);
    }
    if let Some(v) = ports().get_mut(&k.0) {
        v.remove(&k.1);
        if v.is_empty() {
            ports().remove(&k.0);
        }
    }
    // listen の表からも。ここで消さないと、だれもつなぎに来ないポートの行と、その弱い参照がつかむソケットのメモリがのこる (掃くのは、
    // つなぐ人がそのポートをさがしたときだけ: socket、listen、close をくりかえすだけで、メモリが 1.5 KB ずつ永久にへっていた)
    let l = (k.0.0, k.0.2);
    if k.0.1 {
        if let Some(v) = listeners().get_mut(&l) {
            v.remove(&k.1);
            if v.is_empty() {
                listeners().remove(&l);
            }
        }
    }
}

/// bind をしらべるときの自分
#[derive(Clone, Copy)]
struct Me {
    tcp: bool,
    net: u64,
    rcv_saddr: u32,
    family: u16,
    rcv6: u128,
    v6only: bool,
    reuse: bool,
    reuseport: bool,
    uid: u32,
    dev_if: i32,
}

fn me_of(s: &Inet) -> Me {
    Me {
        tcp: s.tcp,
        net: s.net,
        rcv_saddr: s.rcv_saddr,
        family: s.family,
        rcv6: s.rcv6,
        v6only: s.v6only,
        reuse: s.reuse,
        reuseport: s.reuseport,
        uid: s.uid,
        dev_if: s.dev_if,
    }
}

/// むすんだ口が重なるか (どちらかがむすんでいないか、同じ口: inet_bind_conflict と udp_lib_lport_inuse)
fn dev_overlap(me: &Me, o: &Inet) -> bool {
    me.dev_if == 0 || o.dev_if == 0 || me.dev_if == o.dev_if
}

/// IPv6 の番地の種類 (ipv6_addr_type のうち bind に要るもの)
#[derive(PartialEq, Clone, Copy)]
enum T6 {
    Any,
    Mapped,
    Native,
}

fn t6(a: u128) -> T6 {
    if a == 0 {
        T6::Any
    } else if is_mapped(a) {
        T6::Mapped
    } else {
        T6::Native
    }
}

/// アドレスが重なるか (Linux の inet_rcv_saddr_equal で match_wildcard: v4 どうしは 0.0.0.0 か同じ。AF_INET6 は
/// ipv6_rcv_saddr_equal: どちらも写した番地なら v4 として、:: は相手が v6only の写した番地でなければ重なる、ほかは同じ番地)
fn addr_overlap(me: &Me, o: &Inet) -> bool {
    let v4 = |a: u32, b: u32| a == b || a == 0 || b == 0;
    if me.family != AF_INET6 {
        return !o.v6only && v4(me.rcv_saddr, o.rcv_saddr);
    }
    let (a1, a2) = (t6(me.rcv6), if o.family == AF_INET6 { t6(o.rcv6) } else { T6::Mapped });
    if a1 == T6::Mapped && a2 == T6::Mapped {
        return !o.v6only && v4(me.rcv_saddr, o.rcv_saddr);
    }
    if a1 == T6::Any && a2 == T6::Any {
        return true;
    }
    if a2 == T6::Any && !(o.v6only && a1 == T6::Mapped) {
        return true;
    }
    if a1 == T6::Any && !(me.v6only && a2 == T6::Mapped) {
        return true;
    }
    o.family == AF_INET6 && o.rcv6 == me.rcv6
}

/// UDP の SO_REUSEPORT どうしで、同じ組に入れるほどそろっているか (Linux 7.4-rc5 の udp_sk_reuseport_match: family、
/// IPV6_V6ONLY、SO_REUSEADDR、むすんだ口、番地 (ワイルドカードでなく、そのもの) が同じ)
fn reuseport_match(me: &Me, o: &Inet) -> bool {
    me.reuse == o.reuse && reuse_peer(me, o)
}

/// SO_REUSEPORT の組になれるもの (udp_reuseport_add_sock と inet_reuseport_add_sock): family、v6only、むすんだ口、
/// 番地 (inet_rcv_saddr_equal、match_wildcard なし)
fn reuse_peer(me: &Me, o: &Inet) -> bool {
    if me.family != o.family || me.v6only != o.v6only || me.dev_if != o.dev_if {
        return false;
    }
    if me.family != AF_INET6 {
        return me.rcv_saddr == o.rcv_saddr;
    }
    // ipv6_rcv_saddr_equal (match_wildcard なし): どちらも写した番地なら v4 として、どちらも :: か、同じ番地
    match (t6(me.rcv6), t6(o.rcv6)) {
        (T6::Mapped, T6::Mapped) => !o.v6only && me.rcv_saddr == o.rcv_saddr,
        (T6::Any, T6::Any) => true,
        _ => me.rcv6 == o.rcv6,
    }
}

/// port に bind するとぶつかるか。TCP は Linux の inet_bind_conflict (relax、reuseport_ok): どちらも SO_REUSEADDR で
/// 相手が listen していなければよい、どちらも SO_REUSEPORT で同じ持ち主 (か相手が TIME_WAIT) ならよい。UDP は
/// udp_lib_lport_inuse: どちらも SO_REUSEADDR ならよい。新しいものから見て、重なったものがどちらも SO_REUSEPORT で
/// 同じ持ち主なら、そろっていれば (reuseport_match) ぶつからないで終わり、そろわなければそれはとばして続ける (7.4-rc5
/// から。rc4 までは、はじめに重なったそれだけで決めたので、あとのぶつかるものを見のがした)
fn conflicts(me: &Me, u: &InetRef, port: u16) -> bool {
    if me.net == 0 && out_busy(me.tcp, port) {
        return true;
    }
    let list = owners(me.net, me.tcp, port);
    if me.tcp {
        return list.iter().filter(|o| !Rc::ptr_eq(o, u)).any(|o| {
            let o = o.borrow();
            if !addr_overlap(me, &o) || !dev_overlap(me, &o) {
                return false;
            }
            if me.reuse && o.reuse && o.state != St::Listen {
                return false;
            }
            !(me.reuseport && o.reuseport && (o.state == St::TimeWait || o.uid == me.uid))
        });
    }
    for o in list.iter().rev().filter(|o| !Rc::ptr_eq(o, u)) {
        let o = o.borrow();
        if (!o.reuse || !me.reuse) && dev_overlap(me, &o) && addr_overlap(me, &o) {
            if o.reuseport && me.reuseport && o.uid == me.uid {
                if reuseport_match(me, &o) {
                    return false;
                }
                continue;
            }
            return true;
        }
    }
    false
}

/// ポートを取る (Linux の get_port: 0 なら空いているものを。ぶつかれば EADDRINUSE)。bind と listen から
fn get_port(u: &InetRef, snum: u16) -> Result<(), i64> {
    get_port_for(u, snum, None)
}

/// ポート 0 のときに選ぶところ: 下の端と数、そのソケットが IP_LOCAL_PORT_RANGE で決めたか (Linux の
/// inet_sk_get_local_port_range: ソケットの端は、NET の ip_local_port_range の中にあるものだけ効く)
fn port_range(s: &Inet) -> (u32, u32, bool) {
    let (mut lo, mut hi) = crate::netconf::get(s.net).ports;
    let (a, b) = (s.port_range as u16, (s.port_range >> 16) as u16);
    if s.port_range != 0 {
        let net = lo..=hi;
        if net.contains(&a) {
            lo = a;
        }
        if net.contains(&b) {
            hi = b;
        }
    }
    (lo as u32, hi as u32 - lo as u32 + 1, s.port_range != 0)
}

/// connect が見はじめるところを、相手ごと (hash の下の 16 ビット) に進めたもの (Linux の table_perturb、RFC 6056 の 3.3.4)
static PERTURB: [core::sync::atomic::AtomicU32; 1 << 16] = [const { core::sync::atomic::AtomicU32::new(0) }; 1 << 16];

/// connect がどこから見るか: PERTURB の番号と、そこに足すもの (Linux の inet_sk_port_offset: 番地と相手のポートの、ひみつの鍵つきの
/// hash)。同じ相手へは、つぎつぎに先のポートを使う: でたらめに選ぶと、閉じたばかりのポートをまた引き、相手の TIME_WAIT と同じ組で
/// つなぐことがあった (300 回で 3 つほど)
fn port_offset(s: &Inet) -> (usize, u32) {
    static KEY: Bkl<Option<(u64, u64)>> = Bkl::new(None);
    let key = *KEY.get().get_or_insert_with(|| (crate::rand::u64(), crate::rand::u64()));
    let (a, b) = if s.v6 { (s.rcv6, s.daddr6) } else { (s.saddr as u128, s.daddr as u128) };
    let mut m = [0u8; 42];
    m[..16].copy_from_slice(&a.to_le_bytes());
    m[16..32].copy_from_slice(&b.to_le_bytes());
    m[32..34].copy_from_slice(&s.dport.to_le_bytes());
    m[34..].copy_from_slice(&s.net.to_le_bytes());
    let h = crate::rand::siphash(key, &m);
    (h as usize % PERTURB.len(), (h >> 32) as u32)
}

/// 空いているポートを選ぶ。Linux と同じく TCP は bind (と listen) が奇数を先に (inet_csk_find_open_port)、connect が
/// 偶数を先に (__inet_hash_connect: ip_local_port_range の下の端 32768 と同じ偶奇) 見る。でないと、bind(0) で取って閉じた
/// ばかりのポートへの connect が、たまたま同じポートを自分に選んで自分につながる (self-connect: CI の test/inetsock.c の
/// 「connect to a closed port」が 28232 回に 1 回ほど通らなかった)。UDP は偶奇を見ない (udp_lib_get_port)。
/// connect はつなぐ先のポート: それは選ばない。connect で取って空いたばかりのポートへの connect も同じ偶数から選ぶので、
/// 14116 回に 1 回ほど自分につながる (Linux でも起きる。どれを選ぶかは乱数なので、避けても Linux の答えの中)
fn get_port_for(u: &InetRef, snum: u16, connect: Option<u16>) -> Result<(), i64> {
    let me = me_of(&u.borrow());
    if snum != 0 {
        if conflicts(&me, u, snum) {
            return Err(-EADDRINUSE);
        }
        if !u.borrow().hashed {
            hash_port(u, snum);
        }
        return Ok(());
    }
    let (lo, range, own) = port_range(&u.borrow());
    let next = connect.map(|_| port_offset(&u.borrow()));
    let start = next.map_or_else(crate::rand::u32, |(k, h)| h.wrapping_add(PERTURB[k].load(core::sync::atomic::Ordering::Relaxed))) % range;
    let found = if me.tcp {
        // はじめの偶奇 (connect は下の端と同じ、bind はちがうほう) の半分、それからもう一方。数が奇数でも、どれも見る (7.5 の
        // c7d11f97e8。7.4 までは、さいごの 1 つが空いていても EADDRINUSE になった)。IP_LOCAL_PORT_RANGE を決めたものの
        // connect は、偶奇を見ないで順に
        let free = |p: u16| match connect {
            Some(d) => p != d && port_shares(u, p),
            None => port_free(me.net, true, p) && !(me.net == 0 && net::closing(p, None, None)),
        };
        // connect は、つぎに同じ相手へつなぐときは、選んだところの先から (少しだけでたらめに飛ばす)
        let went = |i: u32, step: u32| {
            if let Some((k, _)) = next {
                PERTURB[k].fetch_add((i.max(crate::rand::u32() % 8) + 1) * step, core::sync::atomic::Ordering::Relaxed);
            }
        };
        if own && connect.is_some() {
            (0..range).map(|i| (i, (lo + (start + i) % range) as u16)).find(|&(_, p)| free(p)).map(|(i, p)| {
                went(i, 1);
                p
            })
        } else {
            let first = if connect.is_some() { 0 } else { 1 };
            [first, first ^ 1].into_iter().find_map(|par| {
                let half = (range - par).div_ceil(2);
                let (i, p) = (0..half).map(|i| (i, (lo + ((start / 2 + i) % half) * 2 + par) as u16)).find(|&(_, p)| free(p))?;
                went(i, 2);
                Some(p)
            })
        }
    } else {
        (0..range).map(|i| (lo + (start + i) % range) as u16).find(|&p| port_free(me.net, false, p))
    };
    match found {
        Some(p) => {
            hash_port(u, p);
            u.borrow_mut().picked = connect.is_some();
            Ok(())
        }
        None => Err(-EADDRINUSE),
    }
}

/// 自分で bind する (Linux の inet_autobind: UDP の送る前と connect の前)
fn autobind(u: &InetRef) -> Result<(), i64> {
    if u.borrow().num != 0 {
        return Ok(());
    }
    get_port(u, 0).map_err(|_| -EAGAIN)?;
    ext_udp_bind(u);
    Ok(())
}

// ---- bind / listen ----

/// bind (Linux の __inet_bind): 長さ、family (AF_UNSPEC は 0.0.0.0 だけ)、自分のアドレスか (でなければ
/// EADDRNOTAVAIL。IP_FREEBIND ならよい)、1024 より下は root だけ、もう bind していれば EINVAL、ポート
pub fn bind(u: &InetRef, a: &[u8]) -> R {
    if u.borrow().family == AF_INET6 {
        return bind6(u, a);
    }
    if a.len() < 16 {
        return Err(crate::why::inval());
    }
    let (fam, port, addr) = parse(a);
    if fam != AF_INET && !(fam == AF_UNSPEC && addr == 0) {
        return Err(-EAFNOSUPPORT);
    }
    let (netns, freebind) = {
        let s = u.borrow();
        (s.net, s.freebind)
    };
    let special = is_multicast(addr) || is_broadcast(addr);
    if !(addr == 0 || is_local(addr, netns) || special || freebind) {
        return Err(-EADDRNOTAVAIL);
    }
    if port != 0 && (port as u32) < crate::netconf::get(netns).prot_sock && !crate::gate::low_ports(netns) && !proc::current_cred_ref().capable(crate::cred::CAP_NET_BIND_SERVICE) {
        return Err(-EACCES);
    }
    {
        let mut s = u.borrow_mut();
        if s.state != St::Close || s.num != 0 {
            return Err(crate::why::inval());
        }
        s.rcv_saddr = addr;
        s.saddr = if special { 0 } else { addr };
    }
    let no_port = u.borrow().bind_no_port;
    if port != 0 || !no_port {
        if let Err(e) = get_port(u, port) {
            let mut s = u.borrow_mut();
            s.rcv_saddr = 0;
            s.saddr = 0;
            return Err(e);
        }
    }
    {
        let mut s = u.borrow_mut();
        if s.rcv_saddr != 0 {
            s.lock_addr = true;
        }
        if port != 0 {
            s.lock_port = true;
        }
        s.sport = s.num;
        s.daddr = 0;
        s.dport = 0;
        // みちも捨てる (Linux の __inet_bind の sk_dst_reset: ことわられた TCP を bind しなおすと IP_MTU は ENOTCONN。
        // IPv6 の __inet6_bind は捨てない)
        s.dst = false;
    }
    ext_udp_bind(u);
    Ok(0)
}

/// AF_INET6 の bind (Linux の inet6_bind と __inet6_bind): 長さ (SIN6_LEN_RFC2133 の 24)、family、TCP に multicast は
/// EINVAL、1024 より下は root だけ、もう bind していれば EINVAL。写した番地は v6only なら EINVAL、v4 のたしかめ。IPv6 の
/// 番地は scope のいるもの (fe80::) は口がなければ EINVAL、自分のもの (::1) でなければ EADDRNOTAVAIL。IPv6 だけの
/// 番地に bind したら v6only になる
fn bind6(u: &InetRef, a: &[u8]) -> R {
    if a.len() < 24 {
        return Err(crate::why::inval());
    }
    let (fam, port, addr, scope) = parse6(a);
    if fam != AF_INET6 {
        return Err(-EAFNOSUPPORT);
    }
    let (tcp, netns, freebind, v6only) = {
        let s = u.borrow();
        (s.tcp, s.net, s.freebind, s.v6only)
    };
    if v6_multicast(addr) && tcp {
        return Err(crate::why::inval());
    }
    if port != 0 && (port as u32) < crate::netconf::get(netns).prot_sock && !crate::gate::low_ports(netns) && !proc::current_cred_ref().capable(crate::cred::CAP_NET_BIND_SERVICE) {
        return Err(-EACCES);
    }
    {
        let s = u.borrow();
        if s.state != St::Close || s.num != 0 {
            return Err(crate::why::inval());
        }
    }
    let native = addr != 0 && !is_mapped(addr);
    let v4 = if is_mapped(addr) {
        if v6only {
            return Err(crate::why::inval());
        }
        let v4 = addr as u32;
        if !(v4 == 0 || is_local(v4, netns) || is_multicast(v4) || is_broadcast(v4) || freebind) {
            return Err(-EADDRNOTAVAIL);
        }
        v4
    } else if native {
        if v6_needs_scope(addr) {
            // scope id があればその口にむすぶ (むすんでいたものも変える)。むすんだ口がなければ EINVAL、ない口は
            // ENODEV。口があっても、aios の口には link-local の番地がない
            if scope != 0 {
                u.borrow_mut().dev_if = scope as i32;
            }
            let d = u.borrow().dev_if;
            if d == 0 {
                return Err(crate::why::inval());
            }
            if !crate::netlink::dev_exists(netns, d) {
                return Err(-ENODEV);
            }
        }
        if !v6_multicast(addr) && !(is_local6(addr, netns) || freebind) {
            return Err(-EADDRNOTAVAIL);
        }
        LOOPBACK4_IPV6
    } else {
        0
    };
    {
        let mut s = u.borrow_mut();
        s.rcv_saddr = v4;
        s.saddr = v4;
        s.rcv6 = addr;
        if !v6_multicast(addr) {
            s.saddr6 = addr;
        }
        if native {
            s.v6only = true;
            s.v6 = true;
        }
    }
    let no_port = u.borrow().bind_no_port;
    if port != 0 || !no_port {
        if let Err(e) = get_port(u, port) {
            let mut s = u.borrow_mut();
            s.v6only = v6only;
            reset_saddr(&mut s);
            return Err(e);
        }
    }
    {
        let mut s = u.borrow_mut();
        if addr != 0 {
            s.lock_addr = true;
        }
        if port != 0 {
            s.lock_port = true;
        }
        s.sport = s.num;
        s.daddr = 0;
        s.dport = 0;
    }
    ext_udp_bind(u);
    Ok(0)
}

/// listen (Linux の inet_listen と inet_csk_listen_start): TCP だけ、つないでいないもの。はじめての listen は
/// ポートを取りなおす (listen するものとして、ぶつかりをしらべる。bind していなければ空いているものを)
pub fn listen(u: &InetRef, backlog: u64) -> R {
    let backlog = (backlog as u32).min(crate::netconf::get(u.borrow().net).somaxconn);
    {
        let s = u.borrow();
        if !s.tcp {
            return Err(-EOPNOTSUPP);
        }
        if s.ss != Ss::Unconnected || !matches!(s.state, St::Close | St::Listen) {
            return Err(crate::why::inval());
        }
    }
    u.borrow_mut().max_backlog = backlog;
    if u.borrow().state == St::Listen {
        return Ok(0);
    }
    u.borrow_mut().state = St::Listen;
    let (num, bound) = {
        let s = u.borrow();
        (s.num, s.hashed)
    };
    if let Err(e) = get_port(u, num) {
        u.borrow_mut().state = St::Close;
        return Err(e);
    }
    {
        let mut s = u.borrow_mut();
        s.sport = s.num;
        s.dst = false;
    }
    // つながろうとしたもの・つながったものは、表に入れられない (Linux 7.4 の __inet_hash)。listen の前にポートを
    // 持っていなければ、とったポートを返して名前のポートも 0 に (inet_csk_listen_start)
    if u.borrow().unhashed.is_some_and(|st| st != St::Listen) {
        if !bound {
            put_port(u);
            u.borrow_mut().sport = 0;
        }
        u.borrow_mut().state = St::Close;
        return Err(crate::why::inval());
    }
    let (k, q) = {
        let s = u.borrow();
        ((s.net, s.num), s.pseq)
    };
    listeners().entry(k).or_default().insert(q, Rc::downgrade(u));
    if u.borrow().reuseport {
        reuse_listen(u);
    }
    ext_listen(u);
    notify(u);
    Ok(0)
}

// ---- TCP: つなぐ ----

impl Inet {
    /// ファイアウォールが落としたデータの送りなおしと、おくらせている ACK をやめる (Linux の tcp_done と tcp_disconnect の
    /// tcp_clear_xmit_timers と tcp_write_queue_purge)。時計だけがのこると、tick が同じものをくりかえして機械ごと止まった
    fn fw_clear(&mut self) {
        self.fw_hold = VecDeque::new();
        self.fw_next = 0;
        self.fw_tries = 0;
        self.fw_fin = false;
        self.ack_due = 0;
    }
}

/// 時刻でやることがあるものとして覚える (tick が見る): いまの状態の時刻 (SYN_SENT ならやりなおし、fd のない
/// FIN_WAIT2 / TIME_WAIT なら終わり) で表に入れなおす。どれでもなければ表から出す
fn arm(u: &InetRef) {
    let mut s = u.borrow_mut();
    if s.state == St::Close {
        s.fw_clear();
    }
    let mut at = match s.state {
        St::SynSent => s.syn_next,
        St::TimeWait | St::FinWait2 if s.dead => s.expires,
        _ => 0,
    };
    // ファイアウォールが落としたデータの送りなおし
    if s.fw_next != 0 && (at == 0 || s.fw_next < at) {
        at = s.fw_next;
    }
    // おくらせている ACK
    if s.ack_due != 0 && (at == 0 || s.ack_due < at) {
        at = s.ack_due;
    }
    if s.tkey == at {
        return;
    }
    if s.tkey != 0 {
        timed().remove(&(s.tkey, key(u)));
    }
    s.tkey = at;
    if at != 0 {
        timed().insert((at, key(u)), Rc::downgrade(u));
    }
}

fn disarm(u: &InetRef) {
    let mut s = u.borrow_mut();
    if s.tkey != 0 {
        timed().remove(&(s.tkey, key(u)));
        s.tkey = 0;
    }
}

/// fd がなくなっても残すもの
fn keep_orphan(u: &InetRef) {
    orphans().insert(key(u), u.clone());
}

fn drop_orphan(u: &InetRef) {
    orphans().remove(&key(u));
}

/// 4 つ組 (自分のアドレスとポート、相手のアドレスとポート) がもう使われているか (Linux の __inet_check_established:
/// つながったもの、TIME_WAIT。TIME_WAIT は 1 秒たっていれば使いなおせる: tcp_tw_reuse の 2 はループバックだけ)。外との
/// つながりは、閉じたあとののこり (net.rs の orphan) も
fn tuple_used(u: &InetRef, saddr: u32, sport: u16, daddr: u32, dport: u16) -> bool {
    let (netns, tcp, v6, s6, d6) = {
        let s = u.borrow();
        (s.net, s.tcp, s.v6, s.rcv6, s.daddr6)
    };
    for o in owners(netns, tcp, sport) {
        if Rc::ptr_eq(&o, u) {
            continue;
        }
        let (hit, tw, exp) = {
            let x = o.borrow();
            let same = if v6 { x.v6 && x.rcv6 == s6 && x.daddr6 == d6 } else { !x.v6 && x.rcv_saddr == saddr && x.daddr == daddr };
            let hit = same && x.dport == dport && !matches!(x.state, St::Listen | St::Close);
            (hit, x.state == St::TimeWait, x.expires)
        };
        if !hit {
            continue;
        }
        if tw && ticks() + (FIN_TIMEOUT - 1) * HZ >= exp {
            kill(&o);
            continue;
        }
        return true;
    }
    let peer = if v6 { ip6(d6) } else { IpAddress::Ipv4(ipv4(daddr)) };
    netns == 0 && tcp && net::closing(sport, Some(peer), Some(dport))
}

/// listen しているもの (Linux の __inet_lookup_listener: そのアドレスのものを先に、なければ 0.0.0.0 のもの。むすんだ
/// 口は受けた口と同じものだけで、むすんだものを先に。同じなら新しいもの)
fn lookup_listener(netns: u64, daddr: u32, dport: u16, dif: i32) -> Option<InetRef> {
    let k = (netns, dport);
    let v = listeners().get_mut(&k)?;
    // listen をやめたもの、ポートを持ちなおしたものは掃く
    v.retain(|&q, w| {
        w.upgrade().is_some_and(|o| {
            let o = o.borrow();
            o.state == St::Listen && o.hashed && o.pseq == q && o.num == dport
        })
    });
    let list: Vec<InetRef> = v.values().filter_map(|w| w.upgrade()).collect();
    if v.is_empty() {
        listeners().remove(&k);
    }
    // v6only の AF_INET6 は IPv4 を受けない。同じなら AF_INET を先に (compute_score)、そのなかで新しいもの
    let pick = |exact: bool| {
        let ok = |o: &&InetRef| {
            let o = o.borrow();
            !o.v6only && (o.dev_if == 0 || o.dev_if == dif) && if exact { o.rcv_saddr == daddr } else { o.rcv_saddr == 0 }
        };
        let v: Vec<&InetRef> = list.iter().rev().filter(ok).collect();
        let score = |o: &InetRef| {
            let o = o.borrow();
            (o.dev_if != 0) as u8 * 2 + (o.family == AF_INET) as u8
        };
        let best = v.iter().map(|o| score(o)).max()?;
        v.into_iter().find(|o| score(o) == best).cloned()
    };
    pick(true).or_else(|| pick(false))
}

/// IPv6 のあて先に listen しているもの (inet6_lookup_listener: AF_INET6 だけ、その番地のものを先に、なければ ::)
fn lookup_listener6(netns: u64, daddr: u128, dport: u16, dif: i32) -> Option<InetRef> {
    let k = (netns, dport);
    let v = listeners().get(&k)?;
    let list: Vec<InetRef> = v
        .iter()
        .filter_map(|(&q, w)| {
            w.upgrade().filter(|o| {
                let o = o.borrow();
                o.state == St::Listen && o.hashed && o.pseq == q && o.num == dport && o.family == AF_INET6 && (o.dev_if == 0 || o.dev_if == dif)
            })
        })
        .collect();
    let pick = |want: u128| {
        let v: Vec<&InetRef> = list.iter().rev().filter(|o| o.borrow().rcv6 == want).collect();
        v.iter().find(|o| o.borrow().dev_if != 0).or(v.first()).map(|o| (*o).clone())
    };
    pick(daddr).or_else(|| pick(0))
}

/// つながった (Linux の tcp_finish_connect / tcp_init_transfer): MSS (相手の知らせたもの、自分の TCP_MAXSEG、窓の
/// 半分) と、入れ物を広げる (Linux の tcp_sndbuf_expand: 2 × cwnd 10 × MSS の skb の大きさ。決めたものはそのまま)
fn established(s: &mut Inet, peer_mss: i32, half_wnd: i32) {
    s.state = St::Established;
    s.was_conn = true;
    let mut clamp = peer_mss;
    if s.user_mss != 0 && s.user_mss < clamp {
        clamp = s.user_mss;
    }
    s.mss_clamp = clamp;
    s.mss_cache = (clamp - 12).min(half_wnd);
    if !s.lock_sndbuf {
        let per = (clamp.max(s.mss_cache) as usize + 576).next_power_of_two() + 256;
        let want = (2 * 10 * per).min(4194304);
        if s.sndbuf < want {
            s.sndbuf = want;
        }
    }
}

/// tcp_info の受ける窓の大きさ (Linux の tcp_full_space: sk_rcvbuf の半分) と、決めた window_clamp (TCP_WINDOW_CLAMP、
/// SO_RCVBUF を決めたものは tcp_full_space: tcp_connect_init と tcp_openreq_init_rwin)
fn ti_space(s: &Inet) -> (u32, u32) {
    let full = (s.rcvbuf / 2) as u32;
    let clamp = if s.window_clamp > 0 { s.window_clamp as u32 } else if s.lock_rcvbuf { full } else { 0 };
    (full, if s.lock_rcvbuf && (clamp == 0 || clamp > full) { full } else { clamp })
}

/// tcp_info の tcp_space (受ける行列の空き)。Linux は受けた skb の truesize から窓の倍率 (scaling_ratio) を決めなおし、
/// lo の大きな segment では窓が広がる。aios は相手の行列の大きさ (TCP_QUEUE) で止めるので、窓はいつも sk_rcvbuf の半分
fn ti_free(s: &Inet) -> u32 {
    ti_space(s).0
}

/// 中どうしでつながった (SYN、SYN-ACK、ACK): tcp_info の数えと窓 (tcpinfo.rs)。s はつないだもの、x は受けた子、
/// l_mss は listen しているものの TCP_MAXSEG、t0 は SYN を送りはじめた時刻 (RTT)
fn ti_handshake(s: &mut Inet, x: &mut Inet, v6: bool, l_mss: i32, t0: u64) {
    use crate::tcpinfo::TS_LEN;
    let rtt = ((crate::tcpinfo::now_ns().saturating_sub(t0)) / 1000).min(u32::MAX as u64) as u32;
    let adv = |m: i32| (if v6 { adv_mss6(m) } else { adv_mss(m) }) as u32;
    // つないだほうは自分の MSS の倍数の窓 (SYN にはまだ timestamp を見ていない)、受けたほうは timestamp を引いた
    // listen しているものの MSS の倍数 (tcp_select_initial_window)
    let (sfull, sclamp) = ti_space(s);
    let (sw, sws, sclamp) = crate::tcpinfo::initial_window(sfull, adv(s.user_mss), sclamp);
    let (xfull, xclamp) = ti_space(x);
    let (xw, xws, xclamp) = crate::tcpinfo::initial_window(xfull, adv(l_mss) - TS_LEN, xclamp);
    let tries = s.syn_tries.max(0) as u32;
    // SYN (やりなおしも) と SYN-ACK
    s.ti.segs_out = 1 + tries;
    s.ti.total_retrans = tries;
    s.ti.established(sw, sws, sclamp, adv(s.user_mss) - TS_LEN, s.mss_cache as u32, sfull, s.rcv_nxt);
    s.ti.snd_ws = xws;
    s.ti.snd_wnd = xw;
    s.ti.acked(1, 1, false, rtt);
    x.ti.established(xw, xws, xclamp, adv(x.user_mss) - TS_LEN, x.mss_cache as u32, xfull, x.rcv_nxt);
    x.ti.snd_ws = sws;
    x.ti.segs_in = 1;
    // 3 つ目の ACK (窓は倍率をかけて)
    let free = ti_free(s);
    let w = s.ti.send_seg(free, sfull, s.rcv_nxt);
    x.ti.snd_wnd = w;
    x.ti.segs_in += 1;
    x.ti.delivered = 1;
    x.ti.rtt_sample(rtt);
}

/// 中どうしの segment を送った (データ、ACK、FIN): 知らせる窓を相手へ (tcp_select_window)。答えはその窓
fn ti_send(u: &InetRef) -> u32 {
    let mut s = u.borrow_mut();
    let free = ti_free(&s);
    let full = ti_space(&s).0;
    let nxt = s.rcv_nxt;
    s.ti.send_seg(free, full, nxt)
}

/// 相手から SYN でない segment (データ、ACK、FIN) が来た: 窓の大きさが知らされる (Linux の tcp_ack_update_window:
/// 窓が max_window をこえたら tcp_sync_mss)。ループバックの窓は 65483 を 128 にそろえた 65536 なので、半分は 32768
/// (SYN-ACK の窓は 65483 で、つないだほうは 32741 から)
fn wnd_seen(u: &InetRef) {
    let mut s = u.borrow_mut();
    if s.ext.is_none() && s.state != St::SynSent {
        s.mss_cache = s.mss_cache.max((s.mss_clamp - 12).min(HALF_WND_SERVER));
    }
}

/// こちらが SYN で知らせる MSS (Linux の tcp_mss_clamp: TCP_MAXSEG があればそれまで)
fn adv_mss(user_mss: i32) -> i32 {
    if user_mss != 0 && user_mss < ADV_MSS { user_mss } else { ADV_MSS }
}

/// IPv6 のループバックで知らせる MSS
fn adv_mss6(user_mss: i32) -> i32 {
    if user_mss != 0 && user_mss < ADV_MSS6 { user_mss } else { ADV_MSS6 }
}

/// SYN を送る (connect とやりなおし): 自分につないだもの、listen しているものの行列 (あふれていれば落とされる:
/// SYN_SENT のまま、やりなおしの時刻を決める)、いなければ RST (ECONNREFUSED)。in_call は connect のシステムコールの
/// 中か (ファイアウォールが落としたわけを、そのシステムコールに残す。tick のやりなおしでは残さない)
fn syn(u: &InetRef, in_call: bool) {
    let _p = crate::prof::span("inet:syn");
    let t0 = crate::tcpinfo::now_ns();
    let (netns, saddr, sport, daddr, dport, my_mss, my_ttl, v6, saddr6, daddr6, oif) = {
        let s = u.borrow();
        (s.net, s.saddr, s.num, s.daddr, s.dport, s.user_mss, if s.uc_ttl < 0 { 64 } else { s.uc_ttl }, s.v6, s.saddr6, s.daddr6, s.dev_if)
    };
    // むすんだ口から: だれも受けない口へ出したものは、届かなかった SYN と同じ。受けた口はむすんだ口か、番地の口
    let via = if v6 { via6(netns, daddr6, oif) } else { via4(netns, daddr, oif) }.unwrap_or(Via::Normal);
    if let Via::Drop(_) = via {
        if u.borrow().state == St::SynSent {
            syn_lost(u);
        }
        return;
    }
    let dif = match via {
        Via::Local(i) => i,
        _ if v6 => iif6(netns, daddr6),
        _ => iif4(netns, daddr),
    };
    // IPv6 のループバックの MSS と窓
    let (adv, half_client) = if v6 { (adv_mss6 as fn(i32) -> i32, HALF_WND_CLIENT6) } else { (adv_mss as fn(i32) -> i32, HALF_WND_CLIENT) };
    // ファイアウォール (lo の 4 つのフック): Linux が lo に流す SYN と同じもの。落ちれば届かなかった SYN と同じく
    // やりなおす (reject の RST や ICMP が届けば、それで終わる)。IPv6 のものは IPv6 の頭で
    let fw = netns == 0 && crate::nfhook::active();
    let isn = if fw { crate::rand::u32() } else { 0 };
    let (fwd, back) = {
        let s = u.borrow();
        (ends(&s, false), ends(&s, true))
    };
    if fw && !fw_tcp(Some(u), fwd, sport, dport, crate::nfhook::SYN, isn, 0, adv(my_mss) as u16, in_call) {
        if u.borrow().state == St::SynSent {
            syn_lost(u);
        }
        return;
    }
    // 自分につないだ (同時に開く: SYN を受けて SYN_RECV、SYN-ACK を受けて ESTABLISHED)
    if (if v6 { saddr6 == daddr6 } else { saddr == daddr }) && sport == dport {
        let mut s = u.borrow_mut();
        established(&mut s, adv(my_mss), HALF_WND_SERVER);
        s.peer = Some(Rc::downgrade(u));
        s.syn_tries = 0;
        drop(s);
        notify(u);
        wake_async(u, crate::fasync::POLL_OUT);
        return;
    }
    let found = if v6 { lookup_listener6(netns, daddr6, dport, dif) } else { lookup_listener(netns, daddr, dport, dif).or_else(|| gate_listener(netns, daddr, dport)) };
    let Some(l) = found.map(|l| tcp_reuse_pick(u, l, fwd, sport, dport, isn, adv(my_mss) as u16)) else {
        // だれもいない: カーネルが返す RST (tcp_v4_send_reset) も決まりを通る。落ちれば SYN をやりなおす
        if fw && !fw_tcp(None, back, dport, sport, crate::nfhook::RST | crate::nfhook::ACK, 0, isn.wrapping_add(1), 0, false) {
            syn_lost(u);
            return;
        }
        tcp_reset(u);
        return;
    };
    // listen しているものの SO_ATTACH_FILTER (tcp_v4_rcv の tcp_filter: 行列を見る前)。落ちれば届かなかった SYN と同じ
    if l.borrow().sk.filter.is_some() {
        let (tos, ttl, mark) = {
            let s = u.borrow();
            (ip_tos(&s), ip_ttl(&s), s.sk.mark)
        };
        let pkt = syn_pkt(fwd, sport, dport, crate::nfhook::SYN, isn, 0, adv(my_mss) as u16, tos, ttl);
        if tcp_filter(&l, &pkt, v6, mark).is_none() {
            syn_lost(u);
            return;
        }
    }
    let full = {
        let l = l.borrow();
        l.acceptq.len() as u32 > l.max_backlog
    };
    if full {
        syn_lost(u);
        return;
    }
    // SYN-ACK (listen しているほうから)。落ちれば SYN をやりなおす (返すものは listen しているほうへ: 見ない)
    let sisn = if fw { crate::rand::u32() } else { 0 };
    if fw {
        let theirs = adv(l.borrow().user_mss) as u16;
        if !fw_tcp(None, back, dport, sport, crate::nfhook::SYN | crate::nfhook::ACK, sisn, isn.wrapping_add(1), theirs, false) {
            syn_lost(u);
            return;
        }
    }
    // つなぐものの SO_ATTACH_FILTER (SYN_SENT で受ける SYN-ACK の tcp_filter)。落ちれば SYN をやりなおす (listen して
    // いるほうは SYN-ACK を送りなおす)。3 つ目の ACK には listen しているものの filter をかけない
    if u.borrow().sk.filter.is_some() {
        let (theirs, tos, ttl, mark) = {
            let l = l.borrow();
            (adv(l.user_mss) as u16, ip_tos(&l), ip_ttl(&l), l.sk.mark)
        };
        let fl = crate::nfhook::SYN | crate::nfhook::ACK;
        let pkt = syn_pkt(back, dport, sport, fl, sisn, isn.wrapping_add(1), theirs, tos, ttl);
        if tcp_filter(u, &pkt, v6, mark).is_none() {
            syn_lost(u);
            return;
        }
    }
    // listen しているものを写して受ける口を作る (Linux の sk_clone_lock: 決めたものはみな引きつぐ)
    let c = {
        let l = l.borrow();
        let c = new_sock_as(true, l.protocol, l.uid, l.gid, l.net);
        // NET をまたいだものは、127.0.0.1 からには見せない (gate.rs)
        let (from, to) = if l.net == netns { (saddr, daddr) } else { (crate::gate::seen_as(netns), if l.net == 0 { daddr } else { crate::gate::seen_as(l.net) }) };
        {
            let mut x = c.borrow_mut();
            // accept されるまで fd はないが、閉じたもの (SOCK_DEAD) ではない
            x.has_file = false;
            x.dst = true;
            x.reuse = l.reuse;
            x.reuseport = l.reuseport;
            x.keepalive = l.keepalive;
            x.oobinline = l.oobinline;
            x.broadcast = l.broadcast;
            x.dontroute = l.dontroute;
            x.passcred = l.passcred;
            x.nodelay = l.nodelay;
            x.cork = l.cork;
            x.linger = l.linger;
            x.lock_sndbuf = l.lock_sndbuf;
            x.lock_rcvbuf = l.lock_rcvbuf;
            x.sk = l.sk.child();
            x.recverr = l.recverr;
            x.pktinfo = l.pktinfo;
            x.recvtos = l.recvtos;
            x.recvttl = l.recvttl;
            x.freebind = l.freebind;
            x.mc_loop = l.mc_loop;
            x.mc_all = l.mc_all;
            x.bind_no_port = l.bind_no_port;
            x.port_range = l.port_range;
            x.priority = l.priority;
            x.linger_secs = l.linger_secs;
            x.rcvlowat = l.rcvlowat;
            x.rcvtimeo = l.rcvtimeo;
            x.sndtimeo = l.sndtimeo;
            x.sndbuf = l.sndbuf;
            x.rcvbuf = l.rcvbuf;
            x.user_mss = l.user_mss;
            x.keepidle = l.keepidle;
            x.keepintvl = l.keepintvl;
            x.keepcnt = l.keepcnt;
            x.syncnt = l.syncnt;
            x.linger2 = l.linger2;
            x.user_timeout = l.user_timeout;
            x.notsent_lowat = l.notsent_lowat;
            x.ti.cong = l.ti.cong;
            x.tos = l.tos;
            x.uc_ttl = l.uc_ttl;
            // IP_MULTICAST_TTL は受けた ACK の TTL (Linux の tcp_v4_syn_recv_sock)
            x.mc_ttl = my_ttl as u8;
            x.pmtudisc = l.pmtudisc;
            x.minttl = l.minttl;
            x.uid = l.uid;
            x.gid = l.gid;
            x.rcv_saddr = to;
            x.saddr = to;
            // SOCK_BINDPORT_LOCK は写さない (sk_clone_lock: 子は bind でポートを決めたものではない。閉じればポートを
            // 手放し、ss の autobound のフィルター (INET_DIAG_BC_AUTO) にも入る)
            x.lock_addr = l.lock_addr;
            x.lock_port = false;
            x.daddr = from;
            x.dport = sport;
            // AF_INET6 で待つものの子は AF_INET6 (IPv4 のつながりなら名前は写した番地)。IPv6 の設定も引きつぐ
            x.family = l.family;
            x.v6only = l.v6only;
            x.v6 = v6;
            x.rcv6 = if v6 { daddr6 } else { mapped(to) };
            x.saddr6 = x.rcv6;
            x.daddr6 = if v6 { saddr6 } else { mapped(from) };
            x.hops6 = l.hops6;
            x.mc_hops6 = l.mc_hops6;
            x.mc_loop6 = l.mc_loop6;
            x.tclass = l.tclass;
            x.rx_pktinfo6 = l.rx_pktinfo6;
            x.rx_tclass = l.rx_tclass;
            x.rx_hoplimit = l.rx_hoplimit;
            x.pmtudisc6 = l.pmtudisc6;
            x.recverr6 = l.recverr6;
            x.dontfrag6 = l.dontfrag6;
            x.rxpmtu_on = l.rxpmtu_on;
            x.frag_size = l.frag_size;
            x.ss = Ss::Connected;
            established(&mut x, adv(my_mss), HALF_WND_SERVER);
            // listen する前の shutdown の印も写る (Linux の sk_clone_lock は sk_shutdown もそのまま写す)
            x.shutdown = l.shutdown;
            x.peer = Some(Rc::downgrade(u));
        }
        c
    };
    let lport = l.borrow().num;
    hash_port(&c, lport);
    let l_mss = l.borrow().user_mss;
    {
        let theirs = adv(l_mss);
        let mut s = u.borrow_mut();
        established(&mut s, theirs, half_client);
        s.peer = Some(Rc::downgrade(&c));
        ti_handshake(&mut s, &mut c.borrow_mut(), v6, l_mss, t0);
        s.syn_tries = 0;
    }
    // 写った SEND の shutdown は、つながったところで FIN を送る (Linux の tcp_rcv_state_process の TCP_SYN_RECV)
    if c.borrow().shutdown & SEND != 0 {
        let fin = close_state(&mut c.borrow_mut());
        if fin {
            send_fin(&c);
        }
    }
    // 3 つ目の ACK (SYN_RECV → ESTABLISHED、ASSURED)。このあとの FIN や RST も ct_seg で
    if fw {
        u.borrow_mut().ct_seq = isn.wrapping_add(1);
        c.borrow_mut().ct_seq = sisn.wrapping_add(1);
        ct_seg(u, crate::nfhook::ACK);
    }
    l.borrow_mut().acceptq.push_back(c);
    arrived(&l);
    // O_ASYNC: listen のものに POLL_IN (Linux の tcp_child_process の sk_data_ready)、つないだものに POLL_OUT (Linux の
    // tcp_rcv_synsent_state_process)
    wake_async(&l, crate::fasync::POLL_IN);
    wake_async(u, crate::fasync::POLL_OUT);
    notify(u);
}

/// 中どうしの TCP の、データのない segment (3 つ目の ACK、閉じるときの FIN と ACK、RST) を Linux が lo に流すのと
/// 同じ形 (timestamp のオプションつきの 52 バイト、窓 512) で lo の決まりと conntrack に通す (u から相手へ)。落とされても
/// 止めない (つながりはもうできている。データの segment は通さない)
fn ct_seg(u: &InetRef, flags: u8) {
    use crate::nfhook;
    // ACK を運ぶ segment なら、おくらせていた ACK はいらない
    if flags & nfhook::ACK != 0 {
        u.borrow_mut().ack_due = 0;
    }
    if !nfhook::active() {
        return;
    }
    let (e, sport, dport, seq, tos, ttl, peer, sk, prio) = {
        let s = u.borrow();
        (ends(&s, false), s.sport, s.dport, s.ct_seq, ip_tos(&s), ip_ttl(&s), upgrade(&s.peer), (s.uid, s.gid), s.priority)
    };
    if seq == 0 {
        return;
    }
    let ack = peer.as_ref().map_or(0, |p| p.borrow().ct_seq);
    let fl = if flags & nfhook::RST != 0 && ack == 0 { flags & !nfhook::ACK } else { flags };
    let ts = (crate::timer::uptime_ns() / 1_000_000) as u32;
    let mut opt = [1u8, 1, 8, 10, 0, 0, 0, 0, 0, 0, 0, 0];
    opt[4..8].copy_from_slice(&ts.to_be_bytes());
    opt[8..12].copy_from_slice(&ts.to_be_bytes());
    let mut pkt = nfhook::tcp_ends(e, sport, dport, seq, ack, fl, 512, &opt, tos, ttl, 0, &[]);
    let _ = nfhook::lo(&mut pkt, Some(sk), 0, prio);
    if flags & nfhook::FIN != 0 {
        u.borrow_mut().ct_seq = seq.wrapping_add(1);
    }
}

/// SYN が届かなかった (listen の行列があふれた、ファイアウォールが落とした): SYN_SENT のまま、やりなおす時刻を決める
fn syn_lost(u: &InetRef) {
    let mut s = u.borrow_mut();
    let rto = 1u64 << s.syn_tries.min(10);
    s.syn_next = ticks() + rto * HZ;
    drop(s);
    arm(u);
}

// ---- ファイアウォール (nftables: nfhook.rs と nftables.rs) ----

/// 中どうしの TCP の 1 つのパケット (SYN、SYN-ACK、RST) を、Linux が lo に流すものと同じ形で lo の決まりに通す。
/// 通れば true。落ちて返すもの (reject の RST か ICMP) が届けば、送った側 (from) にそれを当てる
#[allow(clippy::too_many_arguments)]
fn fw_tcp(from: Option<&InetRef>, e: crate::nfhook::Ends, sport: u16, dport: u16, flags: u8, seq: u32, ack: u32, mss: u16, in_call: bool) -> bool {
    use crate::nfhook;
    let (tos, ttl, sk, prio) = match from {
        Some(u) => {
            let s = u.borrow();
            (ip_tos(&s), ip_ttl(&s), Some((s.uid, s.gid)), s.priority)
        }
        None => (0, 64, None, 0),
    };
    let mut pkt = if flags & nfhook::SYN != 0 {
        syn_pkt(e, sport, dport, flags, seq, ack, mss, tos, ttl)
    } else {
        nfhook::tcp_ends(e, sport, dport, seq, ack, flags, 0, &[], tos, ttl, 0, &[])
    };
    let reply = match nfhook::lo(&mut pkt, sk, 0, prio) {
        nfhook::Path::Pass => return true,
        nfhook::Path::Out(r, why) | nfhook::Path::In(r, why) => {
            if in_call {
                crate::why::firewall(&why.text());
            }
            r
        }
    };
    if let (Some(u), Some(r)) = (from, reply) {
        if r[0] >> 4 == 6 {
            // ICMPv6 の到達不能 (tcp_v6_err) か RST
            match nfhook::icmp6_of(&r) {
                Some(code) => tcp_icmp(u, nfhook::icmp6_errno(code).0),
                None if r.get(6) == Some(&58) => {}
                None => tcp_reset(u),
            }
            return false;
        }
        match nfhook::icmp_of(&r) {
            Some((3, code)) => tcp_icmp(u, nfhook::icmp_errno(code).0),
            Some(_) => {}
            None => tcp_reset(u),
        }
    }
    false
}

/// lo の決まりに通すパケットの TOS と TTL (IPv6 なら traffic class と hop limit)
fn ip_tos(s: &Inet) -> u8 {
    if s.v6 { s.tclass as u8 } else { s.tos }
}

fn ip_ttl(s: &Inet) -> u8 {
    let t = if s.v6 { s.hops6 } else { s.uc_ttl };
    if t < 0 { 64 } else { t as u8 }
}

/// ICMP の到達不能を受けた TCP (Linux の tcp_v4_err): つなぐところ (SYN_SENT、SYN_RECV) ならそのエラーで終わる。
/// つながったものには、やわらかいエラー (sk_err_soft) なので何もしない
fn tcp_icmp(u: &InetRef, errno: i64) {
    let (st, ext) = {
        let s = u.borrow();
        (s.state, s.ext)
    };
    if !matches!(st, St::SynSent | St::SynRecv) {
        return;
    }
    // smoltcp の abort と close は相手が決まったまま CLOSED にするので RST を送るが、Linux はつなぐ途中 (SYN_SENT) で
    // やめるときは何も送らない (tcp_done): 写しの smoltcp に足した forget で
    if let Some(h) = ext {
        let t = tcp_sock(h);
        match t.state() {
            tcp::State::SynSent => t.forget(),
            tcp::State::SynReceived => t.abort(),
            // もうつながった (こちらはまだ見ていない)
            _ => return,
        }
    }
    u.borrow_mut().err = -errno;
    tcp_done(u);
}

/// 外から来た ICMP のエラーの、中の TCP の番号が、まだ ACK のないものか (tcp_v4_err の between(seq, snd_una, snd_nxt)):
/// つながりを見られない人が、やめさせられないように
fn tcp_err_seq(u: &InetRef, seq: u32) -> bool {
    let ext = u.borrow().ext;
    ext.is_some_and(|h| tcp_sock(h).unacked_seq(seq))
}

/// smoltcp が出す TCP のソケットの持ち主 (meta skuid / skgid)。ip は IPv4 の頭から。listen しているものの SYN-ACK
/// は、その持ち主
pub fn ext_owner(ip: &[u8]) -> Option<(u32, u32)> {
    if *ip.first()? >> 4 == 6 {
        return ext_owner6(ip);
    }
    let ihl = (*ip.first()? & 15) as usize * 4;
    if ip.len() < ihl + 4 || ip[9] != 6 {
        return None;
    }
    let be32 = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let (sa, da) = (be32(&ip[12..16]), be32(&ip[16..20]));
    let (sp, dp) = (u16::from_be_bytes([ip[ihl], ip[ihl + 1]]), u16::from_be_bytes([ip[ihl + 2], ip[ihl + 3]]));
    let mut listener = None;
    for w in all().iter() {
        let Some(u) = w.upgrade() else { continue };
        let Ok(s) = u.try_borrow() else { continue };
        if !s.tcp {
            continue;
        }
        if s.ext.is_some() && s.sport == sp && s.daddr == da && s.dport == dp {
            return Some((s.uid, s.gid));
        }
        if s.ext_listen.is_some() && s.num == sp && (s.rcv_saddr == 0 || s.rcv_saddr == sa) {
            listener = Some((s.uid, s.gid));
        }
    }
    listener
}

/// ext_owner の IPv6 (smoltcp が出す TCP)
fn ext_owner6(ip: &[u8]) -> Option<(u32, u32)> {
    let (thoff, proto, _) = crate::nfhook::v6_l4(ip)?;
    if proto != 6 || ip.len() < thoff + 4 {
        return None;
    }
    let sa = u128::from_be_bytes(ip[8..24].try_into().unwrap());
    let da = u128::from_be_bytes(ip[24..40].try_into().unwrap());
    let (sp, dp) = (u16::from_be_bytes([ip[thoff], ip[thoff + 1]]), u16::from_be_bytes([ip[thoff + 2], ip[thoff + 3]]));
    let mut listener = None;
    for w in all().iter() {
        let Some(u) = w.upgrade() else { continue };
        let Ok(s) = u.try_borrow() else { continue };
        if !s.tcp {
            continue;
        }
        if s.ext.is_some() && s.v6 && s.sport == sp && s.daddr6 == da && s.dport == dp {
            return Some((s.uid, s.gid));
        }
        if s.ext_listen.is_some() && s.num == sp && (s.rcv6 == 0 || s.rcv6 == sa) {
            listener = Some((s.uid, s.gid));
        }
    }
    listener
}

/// 受けたパケット (eth0 から、自分あて。IP の頭から) の early demux (ip_rcv_finish_core の tcp_v4_early_demux /
/// udp_v4_early_demux と IPv6 のもの): TCP はつながり (SYN_SENT も: ehash) のソケット、UDP は connect して 4 つが
/// みな合うソケットの持ち主 (fsuid, fsgid)。listen しているものと断片には見ない。LOCAL_IN の meta skuid / skgid
pub fn demux_owner(ip: &[u8]) -> Option<(u32, u32)> {
    let v6 = *ip.first()? >> 4 == 6;
    let (thoff, proto) = if v6 {
        let (off, proto, frag) = crate::nfhook::v6_l4(ip)?;
        if frag != 0 {
            return None;
        }
        (off, proto)
    } else {
        let ihl = (*ip.first()? & 15) as usize * 4;
        // MF か offset のある断片
        if ip.len() < 20 || u16::from_be_bytes([ip[6], ip[7]]) & 0x3fff != 0 {
            return None;
        }
        (ihl, ip[9])
    };
    if (proto != 6 && proto != 17) || ip.len() < thoff + 4 {
        return None;
    }
    let (sp, dp) = (u16::from_be_bytes([ip[thoff], ip[thoff + 1]]), u16::from_be_bytes([ip[thoff + 2], ip[thoff + 3]]));
    let (sa, da) = if v6 {
        (u128::from_be_bytes(ip[8..24].try_into().unwrap()), u128::from_be_bytes(ip[24..40].try_into().unwrap()))
    } else {
        (u32::from_be_bytes(ip[12..16].try_into().unwrap()) as u128, u32::from_be_bytes(ip[16..20].try_into().unwrap()) as u128)
    };
    for w in all().iter() {
        let Some(u) = w.upgrade() else { continue };
        let Ok(s) = u.try_borrow() else { continue };
        let (peer, me) = if v6 {
            if !s.v6 {
                continue;
            }
            (s.daddr6, if s.rcv6 != 0 { s.rcv6 } else { s.saddr6 })
        } else {
            if s.v6 || (s.family == AF_INET6 && s.v6only) {
                continue;
            }
            (s.daddr as u128, if s.rcv_saddr != 0 { s.rcv_saddr } else { s.saddr } as u128)
        };
        let hit = if proto == 6 {
            s.tcp && s.ext.is_some() && s.sport == dp && peer == sa && s.dport == sp
        } else {
            !s.tcp && s.state == St::Established && s.num == dp && peer == sa && s.dport == sp && me == da
        };
        if hit {
            return Some((s.uid, s.gid));
        }
    }
    None
}

/// ファイアウォールが返した ICMP の到達不能 (自分あて。IPv4 の頭から) を、送ったソケットに (tcp_v4_err、__udp4_lib_err)
pub fn icmp_error(r: &[u8]) {
    if r.len() < 28 + 20 + 8 || r[20] != 3 {
        return;
    }
    let be32 = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let (code, offender) = (r[21], be32(&r[12..16]));
    let inner = &r[28..];
    let ihl = (inner[0] & 15) as usize * 4;
    if inner.len() < ihl + 8 {
        return;
    }
    let (sa, da, proto) = (be32(&inner[12..16]), be32(&inner[16..20]), inner[9]);
    let (sp, dp) = (u16::from_be_bytes([inner[ihl], inner[ihl + 1]]), u16::from_be_bytes([inner[ihl + 2], inner[ihl + 3]]));
    match proto {
        6 => {
            let u = all().iter().filter_map(|w| w.upgrade()).find(|u| u.try_borrow().is_ok_and(|s| s.tcp && s.saddr == sa && s.sport == sp && s.daddr == da && s.dport == dp && s.state != St::Listen));
            if let Some(u) = u {
                tcp_icmp(&u, crate::nfhook::icmp_errno(code).0);
            }
        }
        17 => {
            if let Some(u) = udp_lookup(0, da, dp, sa, sp, None)
                && u.try_borrow_mut().is_ok()
            {
                unreach_udp(&u, &inner[ihl + 8..], da, dp, sa, code, offender, crate::netlink::ETH_INDEX as u32);
            }
        }
        _ => {}
    }
}

/// connect (Linux の __inet_stream_connect と tcp_v4_connect)。aios の中のあいてには、そのまま SYN を届けて答えも
/// 受けとる: 待たないものは、つながっても断られても EINPROGRESS (Linux は答えを、connect が返るときに受ける)
pub fn connect(f: &FileRef, u: &InetRef, a: &[u8]) -> R {
    let nonblock = f.borrow().flags & file::O_NONBLOCK != 0;
    if !u.borrow().tcp {
        return udp_connect(u, a);
    }
    if a.len() < 2 {
        return Err(crate::why::inval());
    }
    let (fam, _, _) = parse(a);
    if fam == AF_UNSPEC {
        let r = tcp_disconnect(u);
        u.borrow_mut().ss = if r.is_err() { Ss::Disconnecting } else { Ss::Unconnected };
        return Ok(0);
    }
    let ss = u.borrow().ss;
    let err = match ss {
        Ss::Connected => return Err(-EISCONN),
        Ss::Disconnecting => return Err(crate::why::inval()),
        Ss::Connecting => -EALREADY,
        Ss::Unconnected => {
            if u.borrow().state != St::Close {
                return Err(-EISCONN);
            }
            if u.borrow().family == AF_INET6 {
                tcp_v6_connect(u, a)?;
            } else {
                tcp_v4_connect(u, a)?;
            }
            u.borrow_mut().ss = Ss::Connecting;
            -EINPROGRESS
        }
    };
    if ss == Ss::Unconnected && nonblock {
        return Err(err);
    }
    let mut end = None;
    loop {
        ext_sync(u);
        let (st, timeo, next) = {
            let s = u.borrow();
            (s.state, s.sndtimeo, s.syn_next)
        };
        if !matches!(st, St::SynSent | St::SynRecv) {
            break;
        }
        if nonblock {
            return Err(err);
        }
        match wait(key(u), timeo, next, &mut end) {
            Ok(()) => {}
            Err(e) if e == -EAGAIN => return Err(err),
            Err(e) => return Err(e),
        }
    }
    if u.borrow().state == St::Close {
        let e = take_err(u);
        u.borrow_mut().ss = Ss::Unconnected;
        let _ = tcp_disconnect(u);
        return Err(if e != 0 { e } else { -ECONNABORTED });
    }
    u.borrow_mut().ss = Ss::Connected;
    Ok(0)
}

/// sk_err を取り出す (Linux の sock_error: 0 にする)
pub fn take_err(u: &InetRef) -> i64 {
    let mut s = u.borrow_mut();
    let e = s.err;
    s.err = 0;
    e
}

fn tcp_v4_connect(u: &InetRef, a: &[u8]) -> Result<(), i64> {
    if a.len() < 16 {
        return Err(crate::why::inval());
    }
    let (fam, dport, daddr) = parse(a);
    if fam != AF_INET {
        return Err(-EAFNOSUPPORT);
    }
    let (netns, saddr0) = {
        let s = u.borrow();
        (s.net, s.saddr)
    };
    if is_multicast(daddr) || is_broadcast(daddr) {
        return Err(-ENETUNREACH);
    }
    // むすんだ口から (だれも受けない口へ出すものは、自分あてと同じく syn が届かなかったことにする)
    let via = via4(netns, daddr, u.borrow().dev_if)?;
    let (daddr, src, local) = match via {
        Via::Drop(_) => (daddr, if saddr0 != 0 { saddr0 } else { eth() }, true),
        _ => route(netns, daddr, saddr0, u.borrow().dev_if)?,
    };
    {
        let mut s = u.borrow_mut();
        if s.saddr == 0 {
            s.saddr = src;
            s.rcv_saddr = src;
        } else {
            s.rcv_saddr = s.saddr;
        }
        s.dport = dport;
        s.daddr = daddr;
        s.state = St::SynSent;
        s.syn_tries = 0;
        s.syn_next = 0;
        s.err = 0;
        // tcp_connect_init: snd_una と snd_nxt は write_seq から (tcp_disconnect が進めたもの)
        s.una = s.wseq;
        s.ti.gap = 0;
    }
    // ポート (Linux の inet_hash_connect: なければ空いているもの、あれば 4 つ組がほかと同じでないこと)。listen して
    // いたものはつながりの表に入れられない (Linux 7.4 の __inet_hash_connect: EINVAL)
    let r = if u.borrow().unhashed == Some(St::Listen) {
        Err(crate::why::inval())
    } else if u.borrow().num == 0 {
        get_port_for(u, 0, Some(dport)).map_err(|_| -EADDRNOTAVAIL)
    } else {
        let (s1, p1) = {
            let s = u.borrow();
            (s.saddr, s.num)
        };
        if tuple_used(u, s1, p1, daddr, dport) { Err(-EADDRNOTAVAIL) } else { Ok(()) }
    };
    if let Err(e) = r {
        connect_failed(u);
        return Err(e);
    }
    {
        let mut s = u.borrow_mut();
        s.sport = s.num;
        s.dst = true;
        // SYN を送るときの MSS (Linux の tcp_connect_init: mss_clamp は TCP_MAXSEG か 536、timestamp の 12 を引く)
        s.mss_cache = if s.user_mss != 0 { s.user_mss } else { MSS_DEFAULT } - 12;
    }
    if !local {
        if let Err(e) = ext_connect(u) {
            connect_failed(u);
            return Err(e);
        }
        return Ok(());
    }
    syn(u, true);
    Ok(())
}

/// AF_INET6 の TCP の connect (Linux の tcp_v6_connect): 長さと family、:: は ::1 (写した番地に bind していれば
/// 127.0.0.1)、multicast は ENETUNREACH、scope のいるものは口がなければ EINVAL。写した番地は v6only なら ENETUNREACH、
/// でなければ IPv4 の connect (名前は写した番地)。IPv6 は、写した番地に bind していれば EAFNOSUPPORT
/// (ip6_dst_lookup_tail)、みち (::1 だけ)、ポート、SYN
fn tcp_v6_connect(u: &InetRef, a: &[u8]) -> Result<(), i64> {
    if a.len() < 24 {
        return Err(crate::why::inval());
    }
    let (fam, dport, mut daddr, scope) = parse6(a);
    if fam != AF_INET6 {
        return Err(-EAFNOSUPPORT);
    }
    let (rcv6, v6only) = {
        let s = u.borrow();
        (s.rcv6, s.v6only)
    };
    if daddr == 0 {
        daddr = if is_mapped(rcv6) { mapped(LOOPBACK) } else { LOOPBACK6 };
    }
    if v6_multicast(daddr) {
        return Err(-ENETUNREACH);
    }
    // link-local は scope id の口にむすぶ (むすんだ口とちがえば EINVAL)。口がなければ EINVAL
    if v6_needs_scope(daddr) {
        let d = u.borrow().dev_if;
        if scope != 0 {
            if d != 0 && d as u32 != scope {
                return Err(crate::why::inval());
            }
            u.borrow_mut().dev_if = scope as i32;
        }
        if u.borrow().dev_if == 0 {
            return Err(crate::why::inval());
        }
    }
    if is_mapped(daddr) {
        if v6only {
            return Err(-ENETUNREACH);
        }
        tcp_v4_connect(u, &sockaddr(daddr as u32, dport))?;
        let mut s = u.borrow_mut();
        s.rcv6 = mapped(s.rcv_saddr);
        s.saddr6 = s.rcv6;
        s.daddr6 = mapped(s.daddr);
        return Ok(());
    }
    if is_mapped(rcv6) {
        return Err(-EAFNOSUPPORT);
    }
    let (netns, prefs, oif) = (u.borrow().net, u.borrow().srcprefs, u.borrow().dev_if);
    let via = via6(netns, daddr, oif)?;
    let (daddr, src, local) = match via {
        Via::Drop(_) => (daddr, rcv6, true),
        _ => route6(netns, daddr, rcv6, oif as u32, prefs)?,
    };
    {
        let mut s = u.borrow_mut();
        if s.rcv6 == 0 {
            s.rcv6 = src;
        }
        s.saddr6 = s.rcv6;
        s.daddr6 = daddr;
        s.v6 = true;
        s.saddr = LOOPBACK4_IPV6;
        s.rcv_saddr = LOOPBACK4_IPV6;
        s.daddr = LOOPBACK4_IPV6;
        s.dport = dport;
        s.state = St::SynSent;
        s.syn_tries = 0;
        s.syn_next = 0;
        s.err = 0;
        s.una = s.wseq;
        s.ti.gap = 0;
    }
    let r = if u.borrow().unhashed == Some(St::Listen) {
        Err(crate::why::inval())
    } else if u.borrow().num == 0 {
        get_port_for(u, 0, Some(dport)).map_err(|_| -EADDRNOTAVAIL)
    } else {
        let p1 = u.borrow().num;
        if tuple_used(u, LOOPBACK4_IPV6, p1, LOOPBACK4_IPV6, dport) { Err(-EADDRNOTAVAIL) } else { Ok(()) }
    };
    if let Err(e) = r {
        connect_failed(u);
        return Err(e);
    }
    {
        let mut s = u.borrow_mut();
        s.sport = s.num;
        s.dst = true;
        s.mss_cache = if s.user_mss != 0 { s.user_mss } else { MSS_DEFAULT } - 12;
    }
    if !local {
        if let Err(e) = ext_connect(u) {
            connect_failed(u);
            return Err(e);
        }
        return Ok(());
    }
    syn(u, true);
    Ok(())
}

/// tcp_v4_connect / tcp_v6_connect がしくじった: CLOSE にもどす (bind で決めていないアドレスとポートは手放す。みちも)
fn connect_failed(u: &InetRef) {
    let lock_port = {
        let mut s = u.borrow_mut();
        s.state = St::Close;
        s.dst = false;
        if !s.lock_addr {
            reset_saddr(&mut s);
        }
        s.daddr6 = 0;
        s.dport = 0;
        s.lock_port
    };
    if !lock_port {
        put_port(u);
    }
}

/// accept (Linux の inet_csk_accept): listen していなければ EINVAL、なければ待つ (SO_RCVTIMEO まで) か EAGAIN
pub fn accept(f: &FileRef, u: &InetRef) -> Result<InetRef, i64> {
    let _p = crate::prof::span("inet:accept");
    let nonblock = f.borrow().flags & file::O_NONBLOCK != 0;
    if !u.borrow().tcp {
        return Err(-EOPNOTSUPP);
    }
    let (mut end, mut stop) = (None, None);
    loop {
        ext_accept(u);
        let (st, c, timeo) = {
            let mut s = u.borrow_mut();
            (s.state, s.acceptq.pop_front(), s.rcvtimeo)
        };
        if st != St::Listen {
            return Err(crate::why::inval());
        }
        if let Some(c) = c {
            {
                let mut x = c.borrow_mut();
                x.dead = false;
                x.has_file = true;
                x.ss = Ss::Connected;
            }
            drop_orphan(&c);
            return Ok(c);
        }
        if let Some(e) = stop {
            return Err(e);
        }
        if nonblock {
            return Err(-EAGAIN);
        }
        stop = proc::one_of(key(u), wait(key(u), timeo, 0, &mut end))?;
    }
}

// ---- TCP: 受ける ----

/// 相手から届いたもの (Linux の tcp_urg、tcp_check_urg、tcp_data_queue)。urg なら最後のバイトが urgent
/// 受けたデータを入れる。答えは (新しい urgent の場所を知らせた、urgent のバイトがここで来た): O_ASYNC の知らせのため
/// (Linux の tcp_urg)
fn rx_data(s: &mut Inet, data: Vec<u8>, urg: bool) -> (bool, bool) {
    let seq = s.rcv_nxt;
    let len = data.len() as u32;
    let mut told = false;
    let mut valid = false;
    if urg && len > 0 {
        told = check_urg(s, seq.wrapping_add(len - 1));
    }
    if s.urg_data == URG_NOTYET {
        let off = s.urg_seq.wrapping_sub(seq) as usize;
        if off < data.len() {
            s.urg_data = URG_VALID | data[off] as u16;
            valid = true;
        }
    }
    if len == 0 {
        return (told, valid);
    }
    let tstamp = if s.sk.netstamp() { crate::timer::epoch_ns() } else { 0 };
    s.rq.push_back(Seg {
        seq,
        data,
        fin: false,
        tstamp,
    });
    s.rcv_nxt = s.rcv_nxt.wrapping_add(len);
    (told, valid)
}

/// 新しい urgent の場所 (Linux の tcp_check_urg)。新しければ true (SIGURG を送るところ: sk_send_sigurg)
fn check_urg(s: &mut Inet, ptr: u32) -> bool {
    if after(s.copied_seq, ptr) || before(ptr, s.rcv_nxt) {
        return false;
    }
    if s.urg_data != 0 && !after(ptr, s.urg_seq) {
        return false;
    }
    // 前の urgent のバイトを読むところだったら、それはとばす
    if s.urg_seq == s.copied_seq && s.urg_data != 0 && !s.oobinline && s.copied_seq != s.rcv_nxt {
        s.copied_seq = s.copied_seq.wrapping_add(1);
        if let Some(seg) = s.rq.front() {
            if !before(s.copied_seq, seg.end()) {
                s.rq.pop_front();
            }
        }
    }
    s.urg_data = URG_NOTYET;
    s.urg_seq = ptr;
    true
}

/// FIN が届いた (Linux の tcp_fin)。FIN_WAIT2 は TIME_WAIT に (fd があれば、それは CLOSE になり、TIME_WAIT は別に残る)
fn rx_fin(u: &InetRef) {
    let st = {
        let mut s = u.borrow_mut();
        let seq = s.rcv_nxt;
        s.rq.push_back(Seg {
            seq,
            data: Vec::new(),
            fin: true,
            tstamp: 0,
        });
        s.rcv_nxt = seq.wrapping_add(1);
        s.shutdown |= RCV;
        s.done = true;
        s.state
    };
    match st {
        St::SynRecv | St::Established => u.borrow_mut().state = St::CloseWait,
        St::FinWait1 => u.borrow_mut().state = St::Closing,
        St::FinWait2 => time_wait(u),
        _ => {}
    }
    notify(u);
    // O_ASYNC (Linux の tcp_fin: 両方閉じたか CLOSE なら POLL_HUP、片方なら POLL_IN。それから tcp_data_queue の
    // sk_data_ready の POLL_IN)
    let hup = {
        let s = u.borrow();
        s.shutdown == BOTH || s.state == St::Close
    };
    wake_async(u, if hup { crate::fasync::POLL_HUP } else { crate::fasync::POLL_IN });
    wake_async(u, crate::fasync::POLL_IN);
}

/// TIME_WAIT の組: NET、自分のポートと相手のポート、自分の番地と相手の番地 (IPv4 は ::ffff:0:0/96 に)
type Tuple = (u64, u16, u16, u128, u128);

/// TIME_WAIT のもの。同じ組は 1 つ (Linux では、同じ組に新しい SYN が来たとき、前のものは消える: TCP_TW_SYN)
static WAITS: Bkl<BTreeMap<Tuple, W>> = Bkl::new(BTreeMap::new());

/// net.ipv4.tcp_max_tw_buckets (0 は、決めていない)
static WAIT_MAX: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// TIME_WAIT の数の上限。既定は Linux と同じく、つながりの表 (RAM の 128 KiB ごとに 1 つ、2 のべき) の半分
pub fn wait_max() -> usize {
    match WAIT_MAX.load(core::sync::atomic::Ordering::Relaxed) {
        0 => (crate::kalloc::npages() * crate::memlayout::PGSIZE >> 17).next_power_of_two() / 2,
        n => n,
    }
}

pub fn set_wait_max(n: usize) {
    WAIT_MAX.store(n, core::sync::atomic::Ordering::Relaxed);
}

/// WAITS の自分のところ (手放すと消える)
struct Waiting(Tuple);

impl Drop for Waiting {
    fn drop(&mut self) {
        WAITS.get().remove(&self.0);
    }
}

/// TIME_WAIT で残ってよければ、その組の場所を (同じ組の前のものは消す)。いっぱいなら None: 残らずに終わる (Linux の inet_twsk_alloc)
fn wait_slot(u: &InetRef) -> Option<Waiting> {
    let t: Tuple = {
        let s = u.borrow();
        let v4 = |a: u32| 0xffff_0000_0000 | a as u128;
        let (a, b) = if s.v6 { (s.rcv6, s.daddr6) } else { (v4(s.rcv_saddr), v4(s.daddr)) };
        (s.net, s.num, s.dport, a, b)
    };
    let old = WAITS.get().get(&t).and_then(|w| w.upgrade());
    if let Some(o) = old {
        kill(&o);
    }
    (WAITS.get().len() < wait_max()).then(|| Waiting(t))
}

/// TIME_WAIT に (Linux の tcp_time_wait)。fd のないものはそのまま TIME_WAIT で残り、fd のあるものは CLOSE になって、
/// 写しが TIME_WAIT で残る (ポートを持つ)
fn time_wait(u: &InetRef) {
    let Some(slot) = wait_slot(u) else {
        tcp_done(u);
        return;
    };
    let dead = u.borrow().dead;
    let until = ticks() + FIN_TIMEOUT * HZ;
    if dead {
        // Linux はここで小さな tw にかわり、ソケットは消える
        gone(u);
        {
            let mut s = u.borrow_mut();
            s.state = St::TimeWait;
            s.expires = until;
            s.peer = None;
            WAITS.get().insert(slot.0, Rc::downgrade(u));
            s.waiting = Some(slot);
        }
        keep_orphan(u);
        arm(u);
        return;
    }
    let tw = {
        let s = u.borrow();
        let tw = new_sock_as(true, s.protocol, s.uid, s.gid, s.net);
        {
            let mut t = tw.borrow_mut();
            t.state = St::TimeWait;
            t.dead = true;
            t.has_file = false;
            t.rcv_saddr = s.rcv_saddr;
            t.saddr = s.saddr;
            t.daddr = s.daddr;
            t.dport = s.dport;
            t.family = s.family;
            t.rcv6 = s.rcv6;
            t.saddr6 = s.saddr6;
            t.daddr6 = s.daddr6;
            t.v6only = s.v6only;
            t.v6 = s.v6;
            t.reuse = s.reuse;
            t.reuseport = s.reuseport;
            t.expires = until;
            t.gone = true;
            WAITS.get().insert(slot.0, Rc::downgrade(&tw));
            t.waiting = Some(slot);
        }
        tw
    };
    let (port, picked) = (u.borrow().num, u.borrow().picked);
    if port != 0 {
        hash_port(&tw, port);
        tw.borrow_mut().picked = picked;
    }
    keep_orphan(&tw);
    arm(&tw);
    tcp_done(u);
}

/// つながりの表から外れる (CLOSE にする前に): そのときの状態を覚える (Linux 7.4 の inet_unhash の unhashed_state)。
/// CLOSE のもの (表にない) は覚えない
fn unhash(s: &mut Inet) {
    if s.tcp && s.state != St::Close {
        s.unhashed = Some(s.state);
    }
}

/// つながりの終わり (Linux の tcp_done): CLOSE、両方の shutdown。fd のないものは消す
fn tcp_done(u: &InetRef) {
    let (dead, lock_port) = {
        let mut s = u.borrow_mut();
        unhash(&mut s);
        s.state = St::Close;
        s.shutdown = BOTH;
        s.peer = None;
        s.syn_next = 0;
        s.fw_clear();
        (s.dead, s.lock_port)
    };
    if !lock_port {
        put_port(u);
    }
    if dead {
        destroy(u);
    } else {
        notify(u);
    }
}

/// 消す (表とのこりものから出す)
fn destroy(u: &InetRef) {
    gone(u);
    put_port(u);
    disarm(u);
    {
        let mut s = u.borrow_mut();
        s.rq.clear();
        s.acceptq.clear();
        s.peer = None;
        s.state = St::Close;
        s.waiting = None;
        s.fw_clear();
    }
    ext_close(u);
    drop_orphan(u);
}

/// TIME_WAIT のものなどを消す
fn kill(u: &InetRef) {
    destroy(u);
}

/// ソケットが消えた (Linux の __sk_free の sock_diag_broadcast_destroy): ss -E の組に知らせる (sockdiag.rs)。1 度だけ。
/// TCP は CLOSE になったとき (fd がないもの) か、TIME_WAIT と fd のない FIN_WAIT2 の小さな tw にかわるとき、UDP は
/// 最後の fd が閉じたとき
fn gone(u: &InetRef) {
    if core::mem::replace(&mut u.borrow_mut().gone, true) {
        return;
    }
    crate::sockdiag::destroyed(u);
}

/// RST が届いた (Linux の tcp_reset): SYN_SENT は ECONNREFUSED、CLOSE_WAIT は EPIPE、ほかは ECONNRESET
fn tcp_reset(u: &InetRef) {
    let st = u.borrow().state;
    let err = match st {
        St::SynSent => ECONNREFUSED,
        St::CloseWait => EPIPE,
        St::Close => return,
        St::TimeWait | St::FinWait2 if u.borrow().dead => {
            kill(u);
            return;
        }
        _ => ECONNRESET,
    };
    u.borrow_mut().err = -err;
    tcp_done(u);
    // O_ASYNC: エラー (Linux の tcp_done_with_error の sk_error_report)
    if !u.borrow().dead {
        wake_async(u, crate::fasync::POLL_ERR);
    }
}

/// 相手に RST を送る
fn send_reset(u: &InetRef) {
    let peer = upgrade(&u.borrow().peer);
    if let Some(p) = peer {
        // RST も tcp_transmit_skb を通る (segs_out と tcp_select_window)
        ti_send(u);
        ct_seg(u, crate::nfhook::RST | crate::nfhook::ACK);
        if !Rc::ptr_eq(&p, u) {
            tcp_reset(&p);
        }
    }
}

/// 相手に FIN を送る (相手が受けて ACK を返す: こちらは FIN_WAIT1 → FIN_WAIT2、LAST_ACK → CLOSE)
fn send_fin(u: &InetRef) {
    let peer = upgrade(&u.borrow().peer);
    let ext = u.borrow().ext;
    if let Some(h) = ext {
        tcp_sock(h).close();
        net::poll();
        return;
    }
    // ファイアウォールが落としたデータが残っていれば、FIN はそのあと (送りなおしが終わってから)
    if !u.borrow().fw_hold.is_empty() {
        u.borrow_mut().fw_fin = true;
        return;
    }
    if let Some(p) = &peer {
        let t0 = crate::tcpinfo::now_ns();
        // conntrack には FIN と、相手の ACK を (ESTABLISHED の相手はおくらせる: ack_due)
        ct_seg(u, crate::nfhook::FIN | crate::nfhook::ACK);
        if !Rc::ptr_eq(p, u) {
            if p.borrow().state == St::Established && crate::nfhook::active() {
                p.borrow_mut().ack_due = ticks() + DELACK_MIN;
                arm(p);
            } else {
                ct_seg(p, crate::nfhook::ACK);
            }
        }
        rx_fin(p);
        ti_fin(u, p, t0);
        wnd_seen(p);
        wnd_seen(u);
    }
    // ACK が届く (自分につないだものは FIN も自分に届いている)
    let st = u.borrow().state;
    match st {
        St::FinWait1 => {
            {
                let mut s = u.borrow_mut();
                s.state = St::FinWait2;
                s.shutdown |= SEND;
            }
            // fd のないものは小さな tw (FIN_WAIT2) にかわる (Linux の tcp_rcv_state_process の tcp_time_wait)
            if is_tw(&u.borrow()) {
                gone(u);
            }
            notify(u);
        }
        St::LastAck | St::Closing => {
            if st == St::Closing {
                time_wait(u);
            } else {
                tcp_done(u);
            }
        }
        _ => {}
    }
}

/// FIN を送る状態の移りかた (Linux の tcp_close_state)。FIN を送るなら true
fn close_state(s: &mut Inet) -> bool {
    let (next, fin) = match s.state {
        St::Established | St::SynRecv => (St::FinWait1, true),
        St::CloseWait => (St::LastAck, true),
        St::SynSent | St::TimeWait | St::Close | St::Listen => (St::Close, false),
        other => (other, false),
    };
    s.state = next;
    fin
}

/// つながりを切る (Linux の tcp_disconnect: connect の AF_UNSPEC、SO_LINGER 0 の close、listen しているものの子)。
/// つながっていたら RST を送り、自分も ECONNRESET
fn tcp_disconnect(u: &InetRef) -> Result<(), i64> {
    let old = u.borrow().state;
    let lock_port = u.borrow().lock_port;
    {
        let mut s = u.borrow_mut();
        s.was_conn = false;
        s.dst = false;
    }
    if old != St::Close {
        unhash(&mut u.borrow_mut());
        {
            let mut s = u.borrow_mut();
            s.state = St::Close;
            s.fw_clear();
        }
        if !lock_port {
            put_port(u);
        }
    }
    if old == St::Listen {
        listen_stop(u);
    } else if matches!(old, St::Established | St::CloseWait | St::FinWait1 | St::FinWait2 | St::SynRecv) {
        send_reset(u);
        u.borrow_mut().err = -ECONNRESET;
    } else if old == St::SynSent {
        u.borrow_mut().err = -ECONNRESET;
    }
    // write_seq を相手の窓 (max_window) と 2 だけ進める (つなぎなおしの番号が前のものと重ならないように)。tcp_info の
    // 数えとオプションははじめに
    {
        let mut s = u.borrow_mut();
        let max_window = match s.ext {
            Some(h) => tcp_sock(h).aios_info().snd_wnd as u32,
            None => s.ti.snd_wnd,
        };
        let gap = max_window.wrapping_add(2);
        s.wseq = s.wseq.wrapping_add(gap);
        if s.wseq == 0 {
            s.wseq = 1;
        }
        s.ti.disconnect(gap);
    }
    ext_close(u);
    {
        let mut s = u.borrow_mut();
        s.rq.clear();
        s.copied_seq = s.rcv_nxt;
        s.urg_data = 0;
        s.peek_off = -1;
        s.dport = 0;
        if !s.lock_addr {
            reset_saddr(&mut s);
        }
        s.daddr6 = 0;
        s.shutdown = 0;
        s.done = false;
        s.user_mss = 0;
        s.window_clamp = 0;
        s.peer = None;
        s.syn_next = 0;
        s.syn_tries = 0;
        // 送っていないもの (tcp_write_queue_purge): TCP_CORK でためたものを、つぎの相手に送らない
        s.cork_buf.clear();
        s.fw_clear();
    }
    notify(u);
    Ok(())
}

/// listen をやめる (Linux の inet_csk_listen_stop): accept されていない子はつながりを切る (相手に RST)
fn listen_stop(u: &InetRef) {
    reuse_detach(u);
    if let Some(w) = &u.borrow().wake {
        w.one.set(false);
    }
    let q: Vec<InetRef> = u.borrow_mut().acceptq.drain(..).collect();
    for c in q {
        let _ = tcp_disconnect(&c);
        destroy(&c);
    }
    let l = u.borrow_mut().ext_listen.take();
    if let Some(n) = net::get() {
        l.into_iter().flatten().for_each(|h| drop(n.sockets.remove(h)));
    }
}

// ---- TCP: 読む ----

/// 受けたもの
pub struct Recv {
    pub data: Vec<u8>,
    /// 返す数 (MSG_TRUNC のデータグラムは入れ物より大きいことがある)
    pub ret: usize,
    /// 送り元の名前 (TCP はなし: msg_namelen は 0)。sockaddr_in か sockaddr_in6
    pub from: Option<Vec<u8>>,
    /// msg_flags
    pub flags: u32,
    /// 付帯データ (level, type, 中身)
    pub cmsgs: Vec<(i32, i32, Vec<u8>)>,
}

impl Recv {
    fn new() -> Recv {
        Recv { data: Vec::new(), ret: 0, from: None, flags: 0, cmsgs: Vec::new() }
    }
}

/// MSG_OOB (Linux の tcp_recv_urg)
fn tcp_recv_urg(s: &mut Inet, len: usize, flags: u64) -> Result<Recv, i64> {
    if s.oobinline || s.urg_data == 0 || s.urg_data == URG_READ {
        return Err(crate::why::inval());
    }
    if s.state == St::Close && !s.done {
        return Err(-ENOTCONN);
    }
    let mut r = Recv::new();
    if s.urg_data & URG_VALID != 0 {
        let c = s.urg_data as u8;
        if flags & MSG_PEEK == 0 {
            s.urg_data = URG_READ;
        }
        r.flags |= MSG_OOB as u32;
        if len > 0 {
            if flags & MSG_TRUNC == 0 {
                r.data.push(c);
            }
            r.ret = 1;
        } else {
            r.flags |= MSG_TRUNC as u32;
        }
        return Ok(r);
    }
    if s.state == St::Close || s.shutdown & RCV != 0 {
        return Ok(r);
    }
    Err(-EAGAIN)
}

/// FIONREAD (Linux の tcp_inq): urgent のバイトが先にあれば、その手前まで。FIN の分は数えない
fn tcp_inq(s: &Inet) -> i32 {
    if matches!(s.state, St::SynSent | St::SynRecv) {
        return 0;
    }
    if s.oobinline || s.urg_data == 0 || before(s.urg_seq, s.copied_seq) || !before(s.urg_seq, s.rcv_nxt) {
        let mut n = s.rcv_nxt.wrapping_sub(s.copied_seq) as i32;
        if n != 0 && s.done {
            n -= 1;
        }
        n
    } else {
        s.urg_seq.wrapping_sub(s.copied_seq) as i32
    }
}

fn rcvlowat(s: &Inet, waitall: bool, len: usize) -> usize {
    let v = if waitall { len } else { (s.rcvlowat.max(0) as usize).min(len) };
    v.max(1)
}

/// TCP の recvmsg (Linux の tcp_recvmsg_locked): 読めるだけ (urgent のバイトの手前で止まる。SO_OOBINLINE でなければ
/// とばす)。読めるものがなければ FIN (0)、エラー、shutdown (0)、つながっていない (ENOTCONN)、EAGAIN か待つ
fn tcp_recv(u: &InetRef, len: usize, flags: u64, nonblock: bool) -> Result<Recv, i64> {
    let _p = crate::prof::span("inet:tcp_recv");
    if flags & MSG_ERRQUEUE != 0 {
        return recv_error(u, len);
    }
    if u.borrow().ext.is_some() {
        return ext_recv(u, len, flags, nonblock);
    }
    let peek = flags & MSG_PEEK != 0;
    let mut r = Recv::new();
    {
        let mut s = u.borrow_mut();
        if s.state == St::Listen {
            return Err(-ENOTCONN);
        }
        if flags & MSG_OOB != 0 {
            return tcp_recv_urg(&mut s, len, flags);
        }
    }
    let (mut peek_seq, peek_offset, target, used_before, cap_before) = {
        let s = u.borrow();
        let off = if peek && s.peek_off >= 0 { s.peek_off as u32 } else { 0 };
        let cap = if s.lock_rcvbuf { s.rcvbuf } else { TCP_QUEUE.max(s.rcvbuf) };
        (s.copied_seq.wrapping_add(off), off, rcvlowat(&s, flags & MSG_WAITALL != 0, len), s.rcv_nxt.wrapping_sub(s.copied_seq) as usize, cap)
    };
    let mut copied = 0usize;
    let mut left = len;
    let mut urg_hole = 0u32;
    let mut consumed = false;
    // 読んだものの最後の時刻 (Linux の tcp_update_recv_tstamps)
    let mut tstamp = 0u64;
    let mut end = None;
    loop {
        let mut s = u.borrow_mut();
        let seq = if peek { peek_seq } else { s.copied_seq };
        if s.urg_data != 0 && s.urg_seq == seq && copied > 0 {
            break;
        }
        // seq をふくむもの
        let mut found = None;
        let mut fin_at = None;
        for (i, seg) in s.rq.iter().enumerate() {
            let off = seq.wrapping_sub(seg.seq) as usize;
            if off < seg.data.len() {
                found = Some((i, off));
                break;
            }
            if seg.fin && off == seg.data.len() {
                fin_at = Some(i);
                break;
            }
        }
        if let Some((i, mut off)) = found {
            let seglen = s.rq[i].data.len();
            let mut used = (seglen - off).min(left);
            let mut seq = seq;
            let mut skip = false;
            if s.urg_data != 0 {
                let urg_off = s.urg_seq.wrapping_sub(seq) as usize;
                if urg_off < used {
                    if urg_off == 0 {
                        if !s.oobinline {
                            seq = seq.wrapping_add(1);
                            urg_hole += 1;
                            off += 1;
                            used -= 1;
                            skip = used == 0;
                        }
                    } else {
                        used = urg_off;
                    }
                }
            }
            if !skip {
                if flags & MSG_TRUNC == 0 {
                    let d = &s.rq[i].data[off..off + used];
                    r.data.extend_from_slice(d);
                }
                seq = seq.wrapping_add(used as u32);
                copied += used;
                left -= used;
                if peek {
                    if s.peek_off >= 0 {
                        s.peek_off += used as i32;
                    }
                } else if s.peek_off >= 0 {
                    s.peek_off = (s.peek_off - used as i32).max(0);
                }
            }
            if peek {
                peek_seq = seq;
            } else {
                s.copied_seq = seq;
                consumed = true;
            }
            if s.urg_data != 0 && after(s.copied_seq, s.urg_seq) {
                s.urg_data = 0;
            }
            if s.rq[i].tstamp != 0 {
                tstamp = s.rq[i].tstamp;
            }
            let done_seg = used + off >= seglen;
            if done_seg {
                // FIN まで読んだ (MSG_PEEK は FIN を残す)
                if s.rq[i].fin {
                    if !peek {
                        s.copied_seq = s.copied_seq.wrapping_add(1);
                        s.rq.remove(i);
                    }
                    break;
                }
                if !peek {
                    s.rq.remove(i);
                }
            }
            if left == 0 {
                break;
            }
            continue;
        }
        if let Some(i) = fin_at {
            if !peek {
                s.copied_seq = s.copied_seq.wrapping_add(1);
                s.rq.remove(i);
                consumed = true;
            }
            break;
        }
        // もうない
        if copied >= target {
            break;
        }
        let timeo_zero = nonblock || flags & MSG_DONTWAIT != 0;
        if copied > 0 {
            if timeo_zero || s.state == St::Close || s.err != 0 || s.shutdown & RCV != 0 {
                break;
            }
        } else {
            if s.done {
                break;
            }
            if s.err != 0 {
                let e = s.err;
                s.err = 0;
                return Err(e);
            }
            if s.shutdown & RCV != 0 {
                break;
            }
            if s.state == St::Close {
                return Err(-ENOTCONN);
            }
            if timeo_zero {
                return Err(-EAGAIN);
            }
        }
        let timeo = s.rcvtimeo;
        let wake_writer = consumed && s.writer_waits;
        if wake_writer {
            s.writer_waits = false;
        }
        drop(s);
        if wake_writer {
            wake_peer(u);
        }
        consumed = false;
        match wait(key(u), timeo, 0, &mut end) {
            Ok(()) => {}
            Err(e) => {
                if copied > 0 {
                    break;
                }
                return Err(e);
            }
        }
        if peek {
            let s = u.borrow();
            if peek_seq.wrapping_sub(peek_offset).wrapping_sub(copied as u32).wrapping_sub(urg_hole) != s.copied_seq {
                peek_seq = s.copied_seq.wrapping_add(peek_offset);
            }
        }
    }
    // 読んであいたら、書く相手を起こす (待っているもの、poll で POLLOUT を待っているもの)
    let wake = {
        let mut s = u.borrow_mut();
        let w = consumed && (s.writer_waits || used_before * 3 > cap_before * 2);
        if w {
            s.writer_waits = false;
        }
        w
    };
    if wake {
        wake_peer(u);
    }
    // Linux の tcp_recv_timestamp: SO_TIMESTAMP* と SCM_TIMESTAMPING (読むときの印で)
    if tstamp != 0 {
        crate::socket::rx_cmsgs(&u.borrow().sk, tstamp, None, None, &mut r.cmsgs);
    }
    r.ret = copied;
    Ok(r)
}

/// 書く相手 (行列があくのを待っている) を起こす
fn wake_peer(u: &InetRef) {
    let peer = upgrade(&u.borrow().peer);
    if let Some(p) = peer {
        notify(&p);
        // O_ASYNC: 書けなかったものが書けるようになった (Linux の sk_stream_write_space)
        crate::fasync::write_space(key(&p));
    }
}

// ---- TCP: 書く ----

/// 送るものの取り出し (ユーザーの iovec か、カーネルの中のもの)
pub use crate::unix::Src;

fn take(src: &Src, at: usize, n: usize) -> Result<Vec<u8>, i64> {
    match src {
        Src::Kernel(b) => Ok(b[at..at + n].to_vec()),
        Src::User(iov) => {
            let mut v = crate::heap::try_vec(n, false)?;
            let (mut off, mut done) = (at, 0);
            let pt = proc::current().pt();
            for &(base, l) in iov.iter() {
                if done == n {
                    break;
                }
                if off >= l {
                    off -= l;
                    continue;
                }
                let k = (l - off).min(n - done);
                pt.copy_in(&mut v[done..done + k], base + off).ok_or(-EFAULT)?;
                done += k;
                off = 0;
            }
            Ok(v)
        }
    }
}

fn sigpipe(flags: u64) {
    if flags & MSG_NOSIGNAL == 0 {
        let info = crate::signal::SigInfo::from(crate::signal::SI_KERNEL);
        crate::signal::send_thread(proc::current(), crate::signal::SIGPIPE, info);
    }
}

/// Linux の sk_stream_error: EPIPE はたまっているエラーを先に、そして SIGPIPE (MSG_NOSIGNAL でなければ)
fn stream_error(u: &InetRef, flags: u64, err: i64) -> i64 {
    let mut e = err;
    if e == -EPIPE {
        let x = take_err(u);
        if x != 0 {
            e = x;
        }
    }
    if e == -EPIPE {
        sigpipe(flags);
    }
    e
}

/// 相手の行列のあき (自分につないだものは自分の行列)
fn room(u: &InetRef) -> Option<usize> {
    let p = upgrade(&u.borrow().peer)?;
    // ファイアウォールが落として送りなおしを待つものも、入れ物を使っている
    let held: usize = if Rc::ptr_eq(&p, u) { 0 } else { u.borrow().fw_hold.iter().map(|x| x.1.len()).sum() };
    let s = p.borrow();
    let cap = if s.lock_rcvbuf { s.rcvbuf } else { TCP_QUEUE.max(s.rcvbuf) };
    let used = s.rcv_nxt.wrapping_sub(s.copied_seq) as usize;
    Some(cap.saturating_sub(used).saturating_sub(held))
}

/// 相手 (aios の中) に届ける。ファイアウォールか相手の SO_ATTACH_FILTER があれば、データの segment (MSS ずつ) を
/// Linux が lo に流すのと同じ形で決まりとフィルターに通し (相手の ACK も)、落ちたものとそのあとのものは送りなおしの
/// 列へ (fw_hold: 200 ms から倍に、120 秒まで。15 回で ETIMEDOUT: Linux の tcp_retries2)。フィルターが切ったものは
/// 残したところまで届き、のこりを送りなおす
fn deliver(u: &InetRef, data: Vec<u8>, urg: bool) {
    tx_ts_sent(u, &data, urg);
    let p = match upgrade(&u.borrow().peer) {
        Some(p) => p,
        None => return deliver_now(u, data, urg),
    };
    let plain = !crate::nfhook::active() && p.borrow().sk.filter.is_none();
    if plain || data.is_empty() || Rc::ptr_eq(&p, u) {
        return deliver_now(u, data, urg);
    }
    // ファイアウォールが入る前につないだもの: ここから数える (conntrack は途中から拾う)
    for x in [u, &p] {
        let mut s = x.borrow_mut();
        if s.ct_seq == 0 {
            s.ct_seq = crate::rand::u32() | 1;
        }
    }
    let mss = (u.borrow().mss_cache.max(536) as usize).min(65483);
    let n = data.len();
    let mut at = 0;
    while at < n {
        let end = (at + mss).min(n);
        let seg = data[at..end].to_vec();
        let surg = urg && end == n;
        let seq = {
            let mut s = u.borrow_mut();
            let q = s.ct_seq;
            s.ct_seq = q.wrapping_add(seg.len() as u32);
            q
        };
        let held = !u.borrow().fw_hold.is_empty();
        let k = if held { 0 } else { seg_pass(u, Some(&p), seq, &seg, surg) };
        if u.borrow().state == St::Close {
            return;
        }
        if k < seg.len() {
            if k > 0 {
                deliver_now(u, seg[..k].to_vec(), false);
                ct_seg(&p, crate::nfhook::ACK);
                if u.borrow().state == St::Close {
                    return;
                }
            }
            fw_hold(u, seq.wrapping_add(k as u32), seg[k..].to_vec(), surg);
        } else {
            deliver_now(u, seg, surg);
            ct_seg(&p, crate::nfhook::ACK);
            if u.borrow().state == St::Close {
                return;
            }
        }
        at = end;
    }
}

/// データの segment を相手へ通す: ファイアウォール (あれば) と、相手の SO_ATTACH_FILTER (tcp_filter)。届く中身の
/// バイト数 (0 なら落ちた)
fn seg_pass(u: &InetRef, p: Option<&InetRef>, seq: u32, seg: &[u8], urg: bool) -> usize {
    if crate::nfhook::active() && !fw_data(u, seq, seg, urg) {
        return 0;
    }
    let p = match p {
        Some(p) if p.borrow().sk.filter.is_some() => p,
        _ => return seg.len(),
    };
    let (pkt, v6, mark) = {
        let s = u.borrow();
        (data_pkt(&s, Some(p), seq, seg, urg), s.v6, s.sk.mark)
    };
    tcp_filter(p, &pkt, v6, mark).map_or(0, |k| k.min(seg.len()))
}

/// Linux が lo に流すデータの segment (IP の頭から。PSH ACK、timestamp つき、窓 512)
fn data_pkt(s: &Inet, peer: Option<&InetRef>, seq: u32, seg: &[u8], urg: bool) -> Vec<u8> {
    use crate::nfhook;
    let ack = peer.map_or(0, |p| p.borrow().ct_seq);
    let ts = (crate::timer::uptime_ns() / 1_000_000) as u32;
    let mut opt = [1u8, 1, 8, 10, 0, 0, 0, 0, 0, 0, 0, 0];
    opt[4..8].copy_from_slice(&ts.to_be_bytes());
    opt[8..12].copy_from_slice(&ts.to_be_bytes());
    let flags = nfhook::PSH | nfhook::ACK | if urg { 0x20 } else { 0 };
    nfhook::tcp_ends(ends(s, false), s.sport, s.dport, seq, ack, flags, 512, &opt, ip_tos(s), ip_ttl(s), 0, seg)
}

/// データの segment を lo の決まりに通す (PSH ACK、timestamp つき、窓 512)。通れば true。reject の RST が届けば
/// つながりはこわれる (ECONNRESET)。ICMP はつながったものにはやわらかいエラーなので何もしない
fn fw_data(u: &InetRef, seq: u32, seg: &[u8], urg: bool) -> bool {
    // データの segment も ACK を運ぶ
    u.borrow_mut().ack_due = 0;
    use crate::nfhook;
    // 中身も (payload の決まりのため)
    let (mut pkt, sk, prio) = {
        let s = u.borrow();
        let peer = upgrade(&s.peer);
        (data_pkt(&s, peer.as_ref(), seq, seg, urg), (s.uid, s.gid), s.priority)
    };
    let reply = match nfhook::lo(&mut pkt, Some(sk), 0, prio) {
        nfhook::Path::Pass => return true,
        nfhook::Path::Out(r, _) | nfhook::Path::In(r, _) => r,
    };
    if let Some(r) = reply
        && (if r[0] >> 4 == 6 { r.get(6) != Some(&58) } else { nfhook::icmp_of(&r).is_none() })
    {
        tcp_reset(u);
    }
    false
}

/// 落ちた segment を送りなおしの列に (はじめのものなら時計をかける)
fn fw_hold(u: &InetRef, seq: u32, seg: Vec<u8>, urg: bool) {
    {
        let mut s = u.borrow_mut();
        if s.fw_hold.is_empty() {
            s.fw_tries = 0;
            s.fw_next = ticks() + HZ / 5;
        }
        // tcp_info: 送ったが届かなかった segment
        s.ti.sent(seg.len() as u32, 1);
        s.ti.segs_out = s.ti.segs_out.wrapping_add(1);
        s.fw_hold.push_back((seq, seg, urg));
    }
    arm(u);
}

/// 送りなおし (tick から): はじめのものから決まりとフィルターに通し、通ったものは届ける。また落ちれば待ちを倍に、
/// 15 回で ETIMEDOUT。フィルターが切ったものは残したところまで届け、のこりは倍にした待ちのあとに (Linux は進んだ
/// ACK でも backoff を戻さない)
fn fw_retransmit(u: &InetRef) {
    let peer = upgrade(&u.borrow().peer);
    loop {
        let front = u.borrow().fw_hold.front().cloned();
        let Some((seq, seg, urg)) = front else { break };
        let k = seg_pass(u, peer.as_ref(), seq, &seg, urg);
        // tcp_info: 送りなおし (届かなければ、また届かなかった segment)
        {
            let mut s = u.borrow_mut();
            s.ti.total_retrans = s.ti.total_retrans.wrapping_add(1);
            s.ti.bytes_retrans += seg.len() as u64;
            if k == 0 {
                s.ti.sent(seg.len() as u32, 1);
                s.ti.segs_out = s.ti.segs_out.wrapping_add(1);
            }
        }
        if k > 0 && k < seg.len() {
            {
                let mut s = u.borrow_mut();
                s.fw_hold.pop_front();
                s.fw_hold.push_front((seq.wrapping_add(k as u32), seg[k..].to_vec(), urg));
                // 進んだので、あきらめるまでの数は 10 回まで
                s.fw_tries = (s.fw_tries + 1).min(10);
                s.fw_next = ticks() + ((HZ / 5) << s.fw_tries).min(120 * HZ);
            }
            deliver_now(u, seg[..k].to_vec(), false);
            if let Some(p) = &peer {
                ct_seg(p, crate::nfhook::ACK);
            }
            if u.borrow().state != St::Close {
                arm(u);
                notify(u);
            }
            return;
        }
        if k == 0 {
            if u.borrow().state == St::Close {
                return;
            }
            let give_up = {
                let mut s = u.borrow_mut();
                s.fw_tries += 1;
                s.fw_tries > 15
            };
            if give_up {
                {
                    let mut s = u.borrow_mut();
                    s.fw_hold.clear();
                    s.fw_next = 0;
                    s.fw_fin = false;
                    s.err = -ETIMEDOUT;
                }
                tcp_done(u);
                return;
            }
            {
                let mut s = u.borrow_mut();
                let rto = (HZ / 5) << s.fw_tries.min(10);
                s.fw_next = ticks() + rto.min(120 * HZ);
            }
            arm(u);
            return;
        }
        u.borrow_mut().fw_hold.pop_front();
        deliver_now(u, seg, urg);
        if let Some(p) = &peer {
            ct_seg(p, crate::nfhook::ACK);
        }
        if u.borrow().state == St::Close {
            return;
        }
    }
    // みな届いた: 待っていた FIN も
    let fin = {
        let mut s = u.borrow_mut();
        s.fw_next = 0;
        s.fw_tries = 0;
        core::mem::take(&mut s.fw_fin)
    };
    arm(u);
    notify(u);
    if fin {
        send_fin(u);
    }
}

/// いますぐ相手に届ける。相手が閉じていて読まない (FIN_WAIT2、TIME_WAIT で fd がない) なら RST が返る。
/// 相手が FIN を送ったあと (FIN_WAIT1 / FIN_WAIT2) で RCV も shutdown していれば、相手はこわれて (ECONNRESET) RST が返る
/// (Linux の tcp_rcv_state_process: RFC 1122 の MUST)
fn deliver_now(u: &InetRef, data: Vec<u8>, urg: bool) {
    let _p = crate::prof::span("inet:deliver");
    let Some(p) = upgrade(&u.borrow().peer) else { return };
    let (gone, abort) = {
        let s = p.borrow();
        let gone = s.dead && (s.shutdown & RCV != 0 || matches!(s.state, St::FinWait2 | St::TimeWait | St::Close));
        (gone, s.shutdown & RCV != 0 && matches!(s.state, St::FinWait1 | St::FinWait2))
    };
    if gone || abort {
        // 閉じたあとに届いたもの: 相手は消え、RST が返る
        if !Rc::ptr_eq(&p, u) {
            if gone {
                kill(&p);
            } else {
                tcp_reset(&p);
            }
        }
        tcp_reset(u);
        return;
    }
    let has = !data.is_empty();
    let n = data.len() as u32;
    let t0 = crate::tcpinfo::now_ns();
    let (told, valid) = rx_data(&mut p.borrow_mut(), data, urg);
    if has {
        ti_data(u, &p, n, t0);
    }
    // 相手が受けた (ACK): 送るときの時刻の SCM_TSTAMP_ACK
    let acked = {
        let mut s = u.borrow_mut();
        s.una = s.una.wrapping_add(n);
        !s.tx_ts.is_empty()
    };
    if acked {
        tx_ts_acked(u);
    }
    // データの segment と、その ACK がたがいの窓を知らせる
    wnd_seen(&p);
    wnd_seen(u);
    notify(&p);
    // O_ASYNC (Linux の tcp_urg: 新しい urgent は sk_send_sigurg、urgent のバイトが来たら sk_data_ready。それから
    // tcp_data_queue の sk_data_ready)
    if told {
        crate::fasync::sigurg(key(&p));
    }
    if valid {
        wake_async(&p, crate::fasync::POLL_IN);
    }
    if has {
        wake_async(&p, crate::fasync::POLL_IN);
    }
    // データを受けた相手は、MSG_MORE でためていたものを送る (Linux の tcp_rcv_established の tcp_data_snd_check:
    // TCP_CORK でなければ。lo の中は送ったものがすぐ ACK されるので、Nagle でも止まらない)
    if has && !Rc::ptr_eq(&p, u) && !*PEER_PUSH.get() {
        let push = {
            let s = p.borrow();
            !s.cork && !s.cork_buf.is_empty() && matches!(s.state, St::Established | St::CloseWait)
        };
        if push {
            *PEER_PUSH.get() = true;
            flush_cork(&p);
            *PEER_PUSH.get() = false;
        }
    }
}

/// tcp_info の数え: u が n バイトを MSS ずつの segment で送り、相手 p が受けて ACK を返した (中どうしの ACK は
/// すぐ返る: RTT は相手の行列に入れるまで。t0 はその前)
fn ti_data(u: &InetRef, p: &InetRef, n: u32, t0: u64) {
    let mss = (u.borrow().mss_cache.max(1) as u32).min(65483);
    let k = n.div_ceil(mss);
    {
        let mut s = u.borrow_mut();
        s.ti.sent(n, k);
        s.ti.segs_out = s.ti.segs_out.wrapping_add(k - 1);
    }
    let w = ti_send(u);
    {
        let mut r = p.borrow_mut();
        r.ti.snd_wnd = w;
        for i in 0..k {
            let len = if i + 1 < k { mss } else { n - mss * (k - 1) };
            r.ti.rcv_seg(len, i + 1 == k);
        }
    }
    let w = ti_send(p);
    let rtt = ((crate::tcpinfo::now_ns().saturating_sub(t0)) / 1000) as u32;
    let mut s = u.borrow_mut();
    s.ti.snd_wnd = w;
    s.ti.acked(n, k, true, rtt);
}

/// tcp_info の数え: u が FIN を送り、相手 p が受けて ACK を返した
fn ti_fin(u: &InetRef, p: &InetRef, t0: u64) {
    let w = ti_send(u);
    {
        let mut r = p.borrow_mut();
        r.ti.snd_wnd = w;
        r.ti.rcv_fin();
    }
    let w = ti_send(p);
    let rtt = ((crate::tcpinfo::now_ns().saturating_sub(t0)) / 1000) as u32;
    let mut s = u.borrow_mut();
    s.ti.snd_wnd = w;
    // FIN の ACK も配った速さを測る (SYN のものは測らない: tcp_rate_gen の prior_mstamp がまだ 0)
    s.ti.acked(1, 1, true, rtt);
}

/// TCP の sendmsg (Linux の tcp_sendmsg_locked): つながるのを待つ (つながっていなければ EPIPE)、付帯データの
/// エラー、自分のエラーか SEND の shutdown で EPIPE、相手の行列があくまで待つ。aios がえらんだちがい (send-notconn):
/// 一度もつないでいない (listen しているものも、connect にしくじったものも、AF_UNSPEC で切ったものも) なら ENOTCONN
/// (POSIX。AF_UNIX の stream は Linux でも ENOTCONN)。Linux は EPIPE と SIGPIPE (send(2) の BUGS)
fn tcp_send(u: &InetRef, src: &Src, len: usize, ctl: &[u8], flags: u64, nonblock: bool) -> R {
    let _p = crate::prof::span("inet:tcp_send");
    let cm = sock_cmsg_check(ctl, false, &u.borrow().sk, true);
    let ctl_err = cm.as_ref().err().copied();
    let nb = nonblock || flags & MSG_DONTWAIT != 0;
    let mut end = None;
    loop {
        ext_sync(u);
        let (st, timeo, next) = {
            let s = u.borrow();
            (s.state, s.sndtimeo, s.syn_next)
        };
        if matches!(st, St::Established | St::CloseWait) {
            break;
        }
        let e = take_err(u);
        if e != 0 {
            return Err(stream_error(u, flags, e));
        }
        if !matches!(st, St::SynSent | St::SynRecv) {
            // つながったことがなければ (connect にしくじったもの、listen しているもの、AF_UNSPEC で切ったもの)。
            // つながってから閉じられたものは、bind しなおしても (相手のポートが 0 にもどっても) EPIPE
            if !u.borrow().was_conn {
                return Err(-ENOTCONN);
            }
            return Err(stream_error(u, flags, -EPIPE));
        }
        if nb {
            return Err(-EAGAIN);
        }
        wait(key(u), timeo, next, &mut end)?;
    }
    if let Some(e) = ctl_err {
        return Err(e);
    }
    {
        let s = u.borrow();
        if s.err != 0 || s.shutdown & SEND != 0 {
            drop(s);
            return Err(stream_error(u, flags, -EPIPE));
        }
    }
    if len == 0 {
        return Ok(0);
    }
    // 送るときの時刻 (Linux の tcp_tx_timestamp): 送る印 (付帯データの SO_TIMESTAMPING があればそれ) があれば、この送りの
    // 最後のバイトを lo に流したとき (eth0 なら出したとき) と相手が受けたときに知らせる。送れたところまでに直す (なにも
    // 送れなければなし)
    let txf = {
        let s = u.borrow();
        let ts = cm.as_ref().ok().and_then(|c| c.ts_tx);
        ts.unwrap_or(s.sk.tsflags & TS_TX_RECORD_MASK) & (TS_TX_SCHED | TS_TX_SOFTWARE | TS_TX_ACK)
    };
    if u.borrow().ext.is_some() {
        return ext_send(u, src, len, flags, nb, txf);
    }
    if txf == 0 {
        return tcp_send_lo(u, src, len, flags, nb);
    }
    let start = {
        let mut s = u.borrow_mut();
        let start = s.wseq;
        s.tx_ts.push_back(TxTs {
            end: start.wrapping_add(len as u32),
            tx: txf,
            sent: false,
            seg: Vec::new(),
            seq: 0,
        });
        start
    };
    let r = tcp_send_lo(u, src, len, flags, nb);
    let fire = {
        let mut s = u.borrow_mut();
        let end = s.wseq;
        let short = end != start.wrapping_add(len as u32);
        if short {
            let last = s.tx_ts.back().is_some_and(|t| !t.sent && t.end == start.wrapping_add(len as u32));
            if last {
                if end == start {
                    s.tx_ts.pop_back();
                } else if let Some(t) = s.tx_ts.back_mut() {
                    t.end = end;
                }
            }
        }
        short
    };
    if fire {
        tx_ts_sent(u, &[], false);
        tx_ts_acked(u);
    }
    r
}

/// TCP の sendmsg の中どうしのもの: 相手の行列のあきだけ、ためるもの (MSG_MORE と TCP_CORK) は cork_buf に
fn tcp_send_lo(u: &InetRef, src: &Src, len: usize, flags: u64, nb: bool) -> R {
    let oob = flags & MSG_OOB != 0;
    // ためる (Linux の TCP_NAGLE_CORK: MSS に満たない終わりは送らない。urgent のものはためない)
    let hold = (flags & MSG_MORE != 0 || u.borrow().cork) && !oob;
    let mut done = 0;
    let mut end = None;
    while done < len {
        let Some(space) = room(u) else {
            // 相手がいない (切れた)
            return if done > 0 { Ok(done as i64) } else { Err(stream_error(u, flags, -EPIPE)) };
        };
        if space == 0 {
            // O_ASYNC: あいたら POLL_OUT (Linux の sk_stream_wait_memory の SOCKWQ_ASYNC_NOSPACE)。読む相手に、あいたら
            // 知らせてもらう
            let fa = crate::fasync::listed(key(u));
            if fa {
                crate::fasync::nospace(key(u));
            }
            if nb && (done > 0 || !fa) {
                if done > 0 {
                    break;
                }
                return Err(-EAGAIN);
            }
            let peer = upgrade(&u.borrow().peer);
            if let Some(p) = peer {
                p.borrow_mut().writer_waits = true;
            }
            if nb {
                if done > 0 {
                    break;
                }
                return Err(-EAGAIN);
            }
            let timeo = u.borrow().sndtimeo;
            if let Err(e) = wait(key(u), timeo, 0, &mut end) {
                return if done > 0 { Ok(done as i64) } else { Err(e) };
            }
            let s = u.borrow();
            if s.err != 0 || s.shutdown & SEND != 0 || !matches!(s.state, St::Established | St::CloseWait) {
                drop(s);
                return if done > 0 { Ok(done as i64) } else { Err(stream_error(u, flags, -EPIPE)) };
            }
            continue;
        }
        let corked = u.borrow().cork_buf.len();
        let n = (len - done).min(space.saturating_sub(corked).max(1)).min(1 << 20);
        let chunk = take(src, done, n)?;
        done += n;
        {
            let mut s = u.borrow_mut();
            s.wseq = s.wseq.wrapping_add(n as u32);
        }
        if hold || corked > 0 {
            let mss = u.borrow().mss_cache.max(1) as usize;
            let out = {
                let mut s = u.borrow_mut();
                s.cork_buf.extend_from_slice(&chunk);
                if !hold {
                    Some(core::mem::take(&mut s.cork_buf))
                } else if s.cork_buf.len() >= mss {
                    let keep = s.cork_buf.len() % mss;
                    let at = s.cork_buf.len() - keep;
                    let rest = s.cork_buf.split_off(at);
                    Some(core::mem::replace(&mut s.cork_buf, rest))
                } else {
                    None
                }
            };
            if let Some(b) = out {
                deliver(u, b, oob && done == len);
            }
        } else {
            deliver(u, chunk, oob && done == len);
        }
        if u.borrow().state == St::Close {
            break;
        }
    }
    Ok(done as i64)
}

/// 送るときの付帯データで決めたもの (IP_TTL、IP_TOS、SO_MARK、SO_PRIORITY)
#[derive(Default)]
struct Cm {
    ttl: Option<u8>,
    tos: Option<u8>,
    mark: Option<u32>,
    prio: Option<u32>,
    /// SO_TIMESTAMPING (送るときの印) と SCM_TS_OPT_ID
    ts_tx: Option<u32>,
    ts_id: Option<u32>,
    /// 待たない (O_NONBLOCK か MSG_DONTWAIT)
    nb: bool,
}

/// 付帯データ (Linux の __sock_cmsg_send と ip_cmsg_send): cmsghdr の形、SOL_SOCKET の知らないものは EINVAL
/// (SCM_RIGHTS と SCM_CREDENTIALS は AF_UNIX のものなので見ない)、ip なら IPPROTO_IP の IP_TTL / IP_TOS /
/// IP_PKTINFO。SCM_TXTIME は SO_TXTIME のあと、SCM_TS_OPT_ID は SOF_TIMESTAMPING_OPT_ID のあとの TCP でないもの
fn sock_cmsg_check(ctl: &[u8], ip: bool, sk: &crate::socket::SkOpts, tcp: bool) -> Result<Cm, i64> {
    const SOL_IP: i32 = 0;
    const SOL_SOCKET: i32 = 1;
    let mut cm = Cm::default();
    let mut off = 0usize;
    while off + 16 <= ctl.len() {
        let clen = u64::from_le_bytes(ctl[off..off + 8].try_into().unwrap()) as usize;
        let level = i32::from_le_bytes(ctl[off + 8..off + 12].try_into().unwrap());
        let typ = i32::from_le_bytes(ctl[off + 12..off + 16].try_into().unwrap());
        if clen < 16 || clen > ctl.len() - off {
            return Err(crate::why::inval());
        }
        let data = &ctl[off + 16..off + clen];
        let int = || if data.len() >= 4 { Some(i32::from_le_bytes(data[..4].try_into().unwrap())) } else { None };
        if level == SOL_SOCKET {
            match typ {
                1 | 2 => {}
                // SO_PRIORITY
                12 => {
                    if clen != 20 {
                        return Err(crate::why::inval());
                    }
                    if int().unwrap_or(0) as u32 > 6 && !crate::cred::net_prio_ok(proc::current_cred_ref()) {
                        return Err(-EPERM);
                    }
                    cm.prio = int().map(|v| v as u32);
                }
                // SO_MARK
                36 => {
                    if !crate::cred::net_prio_ok(proc::current_cred_ref()) {
                        return Err(-EPERM);
                    }
                    if clen != 20 {
                        return Err(crate::why::inval());
                    }
                    cm.mark = int().map(|v| v as u32);
                }
                // SO_TIMESTAMPING: 送るときの印 (SOF_TIMESTAMPING_TX_RECORD_MASK) だけ
                37 | 65 => {
                    if clen != 20 || int().unwrap_or(0) as u32 & !TS_TX_RECORD_MASK != 0 {
                        return Err(crate::why::inval());
                    }
                    cm.ts_tx = int().map(|v| v as u32);
                }
                // SCM_TXTIME (u64)
                61 => {
                    if sk.txtime.is_none() || clen != 24 {
                        return Err(crate::why::inval());
                    }
                }
                // SCM_TS_OPT_ID
                81 => {
                    if tcp || sk.tsflags & TS_OPT_ID == 0 || clen != 20 {
                        return Err(crate::why::inval());
                    }
                    cm.ts_id = int().map(|v| v as u32);
                }
                // SCM_DEVMEM_DMABUF
                79 => {
                    if clen != 20 {
                        return Err(crate::why::inval());
                    }
                }
                _ => return Err(crate::why::inval()),
            }
        } else if level == SOL_IP && ip {
            match typ {
                // IP_TTL
                2 => {
                    if clen != 20 {
                        return Err(crate::why::inval());
                    }
                    let v = int().unwrap_or(0);
                    if !(1..=255).contains(&v) {
                        return Err(crate::why::inval());
                    }
                    cm.ttl = Some(v as u8);
                }
                // IP_TOS
                1 => {
                    let v = if clen == 20 { int().unwrap_or(0) } else if clen == 17 { data[0] as i32 } else { return Err(crate::why::inval()) };
                    if !(0..=255).contains(&v) {
                        return Err(crate::why::inval());
                    }
                    cm.tos = Some(v as u8);
                }
                // IP_PKTINFO
                8 => {
                    if clen != 28 {
                        return Err(crate::why::inval());
                    }
                }
                // IP_RETOPTS
                7 => {}
                _ => return Err(crate::why::inval()),
            }
        }
        off += clen.div_ceil(8) * 8;
    }
    Ok(cm)
}

// ---- UDP ----

/// 受けたものの時刻 (受ける人が SO_TIMESTAMP か SO_TIMESTAMPING の受けた時刻をたのんでいれば、いま。でなければ 0:
/// Linux は netstamp_needed_key のあいだだけ skb の tstamp を書き、なければ読むときの時刻)
fn rx_time(x: &Inet) -> u64 {
    if x.sk.want_rx_time() { crate::timer::epoch_ns() } else { 0 }
}

/// データグラムの数えかた (Linux 7.4 arm64 の skb の truesize): 頭 (ip_append_data の alloclen + hh_len + 15: 中身 +
/// UDP 8 + IP 20 + lo の 16 + 15) が 16064 より小さければ kmalloc の箱 (頭を 64 にそろえて skb_shared_info の 320 を
/// 足したもの。704 までは小さな頭の箱、そのうえは 2 のべき) + struct sk_buff (256)、でなければ小さな頭 (960) と
/// ページの分
fn udp_truesize(len: usize) -> usize {
    skb_truesize(len, 59)
}

/// IPv6 のもの (ip6_append_data は alloclen + hh_len: 中身 + UDP 8 + IPv6 40 + 16)
fn udp_truesize6(len: usize) -> usize {
    skb_truesize(len, 64)
}

/// 中身 len と頭 hdr の skb の truesize
fn skb_truesize(len: usize, hdr: usize) -> usize {
    let head = len + hdr;
    if head >= 16064 {
        return 960 + len;
    }
    let sz = head.div_ceil(64) * 64 + 320;
    let a = if sz <= 704 { 704 } else { sz.next_power_of_two() };
    a + 256
}

/// UDP のものがどこから来たか (SO_ATTACH_FILTER が読む skb の dev、pkt_type、MAC の頭)
#[derive(Clone, Copy)]
enum Rx {
    /// lo の口 (自分あて: MAC の頭は 0 の番地の Ethernet、PACKET_HOST)
    Lo,
    /// eth0 の組あての自分への折りかえし (dev_loopback_xmit: MAC の頭は IP の頭のところ、PACKET_LOOPBACK)
    Loop,
    /// eth0 から (MAC の番地はわからないので 0。pkt_type はあて先から: PACKET_HOST、BROADCAST、MULTICAST)
    Eth(u8),
}

impl Rx {
    fn ifindex(self) -> i32 {
        match self {
            Rx::Lo => crate::netlink::LO_INDEX,
            _ => crate::netlink::ETH_INDEX,
        }
    }
}

/// UDP のソケットの SO_ATTACH_FILTER (udp_queue_rcv_one_skb の sk_filter_trim_cap: rcvbuf を見る前、cap は UDP の
/// 頭の 8 バイト)。skb->data は UDP の頭で、IP の頭がその前。捨てるなら None、ほかは残す中身の長さ (truesize は
/// そのまま)。捨てたものは数えない (Linux は UDP の InErrors と sk_drops)
#[allow(clippy::too_many_arguments)]
fn udp_filter(x: &Inet, e: crate::nfhook::Ends, sport: u16, dport: u16, data: &[u8], tos: u8, ttl: u8, rx: Rx, mark: u32) -> Option<usize> {
    let Some(f) = &x.sk.filter else {
        return Some(data.len());
    };
    let cut = |skb: &crate::sockfilter::Skb| crate::sockfilter::trim(f, skb, 8).map(|n| n - 8);
    with_udp_skb(e, sport, dport, data, tos, ttl, rx, mark, false, cut)
}

/// フィルターに見せる UDP の skb を作って f に。skb->data は UDP の頭、pull なら UDP の頭のうしろ (reuseport の
/// run_bpf_filter)
#[allow(clippy::too_many_arguments)]
fn with_udp_skb<T>(
    e: crate::nfhook::Ends,
    sport: u16,
    dport: u16,
    data: &[u8],
    tos: u8,
    ttl: u8,
    rx: Rx,
    mark: u32,
    pull: bool,
    f: impl FnOnce(&crate::sockfilter::Skb) -> T,
) -> T {
    let v6 = matches!(e, crate::nfhook::Ends::V6(..));
    let pkt = crate::nfhook::udp_ends(e, sport, dport, data, tos, ttl, 0, true);
    let hdr = if v6 { 40 } else { 20 } + if pull { 8 } else { 0 };
    with_ip_skb(&pkt, v6, hdr, rx, mark, f)
}

/// IP の頭からのパケットを、フィルターに見せる skb (MAC の頭 (lo は 0 の番地。折りかえしにはない)、IP の頭から) に
/// して f に。skb->data は IP の頭から hdr バイトうしろ
fn with_ip_skb<T>(pkt: &[u8], v6: bool, hdr: usize, rx: Rx, mark: u32, f: impl FnOnce(&crate::sockfilter::Skb) -> T) -> T {
    let protocol: u16 = if v6 { 0x86dd } else { 0x0800 };
    let mut buf = Vec::with_capacity(14 + pkt.len());
    if !matches!(rx, Rx::Loop) {
        buf.extend_from_slice(&[0u8; 12]);
        buf.extend_from_slice(&protocol.to_be_bytes());
    }
    let net = buf.len();
    buf.extend_from_slice(pkt);
    let (pkttype, hatype) = match rx {
        Rx::Lo => (0, 772),
        Rx::Loop => (5, 1),
        Rx::Eth(t) => (t, 1),
    };
    let dev = Some((rx.ifindex(), hatype));
    let skb = crate::sockfilter::Skb {
        buf: &buf,
        data: net + hdr,
        net,
        mac: Some(0),
        protocol,
        pkttype,
        mark,
        queue: 0,
        hash: 0,
        dev,
    };
    f(&skb)
}

/// 届け先 (Linux の __udp4_lib_lookup: そのアドレスに bind したものを先に、なければ 0.0.0.0 のもの。connect した
/// ものは相手が同じときだけ。点の多いもの、同じなら新しいもの)
fn udp_lookup(netns: u64, saddr: u32, sport: u16, daddr: u32, dport: u16, dif: Option<i32>) -> Option<InetRef> {
    let v = ports().get(&(netns, false, dport))?;
    let score = |o: &Inet, want: u32| -> i32 {
        // v6only の AF_INET6 は IPv4 を受けない
        if o.rcv_saddr != want || o.v6only {
            return -1;
        }
        let mut sc = 2;
        // むすんだ口は受けた口と同じものだけ (udp_sk_bound_dev_eq)。むすんだものを先に
        if let Some(d) = dif.filter(|_| o.dev_if != 0) {
            if o.dev_if != d {
                return -1;
            }
            sc += 4;
        }
        if o.daddr != 0 {
            if o.daddr != saddr {
                return -1;
            }
            sc += 4;
        }
        if o.dport != 0 {
            if o.dport != sport {
                return -1;
            }
            sc += 4;
        }
        sc
    };
    for want in [daddr, 0] {
        let mut best: Option<(i32, InetRef)> = None;
        for o in v.values().rev().filter_map(|w| w.upgrade()) {
            let sc = score(&o.borrow(), want);
            if sc > 0 && best.as_ref().is_none_or(|(b, _)| sc > *b) {
                best = Some((sc, o));
            }
        }
        if let Some((_, o)) = best {
            return Some(o);
        }
    }
    None
}

/// IPv6 のあて先の UDP (udp6_lib_lookup の compute_score: AF_INET6 だけ、その番地のものを先に、なければ ::。
/// connect したものは相手が合うこと)
fn udp_lookup6(netns: u64, saddr: u128, sport: u16, daddr: u128, dport: u16, dif: Option<i32>) -> Option<InetRef> {
    let v = ports().get(&(netns, false, dport))?;
    let score = |o: &Inet, want: u128| -> i32 {
        if o.family != AF_INET6 || o.rcv6 != want {
            return -1;
        }
        let mut sc = 2;
        if let Some(d) = dif.filter(|_| o.dev_if != 0) {
            if o.dev_if != d {
                return -1;
            }
            sc += 4;
        }
        if o.dport != 0 {
            if o.dport != sport {
                return -1;
            }
            sc += 4;
        }
        if o.daddr6 != 0 {
            if o.daddr6 != saddr {
                return -1;
            }
            sc += 4;
        }
        sc
    };
    for want in [daddr, 0] {
        let mut best: Option<(i32, InetRef)> = None;
        for o in v.values().rev().filter_map(|w| w.upgrade()) {
            let sc = score(&o.borrow(), want);
            if sc > 0 && best.as_ref().is_none_or(|(b, _)| sc > *b) {
                best = Some((sc, o));
            }
        }
        if let Some((_, o)) = best {
            return Some(o);
        }
    }
    None
}

fn udp_connect(u: &InetRef, a: &[u8]) -> R {
    if u.borrow().family == AF_INET6 { udp6_connect(u, a) } else { udp_connect4(u, a) }
}

/// AF_INET6 の UDP の connect (Linux の __ip6_datagram_connect): AF_UNSPEC は相手を外す。先に autobind。sockaddr_in
/// も受ける (v6only なら EAFNOSUPPORT)。:: は ::1、写した番地は IPv4 の connect (v6only なら ENETUNREACH)。IPv6 は
/// 写した番地に bind していれば EAFNOSUPPORT、みち (::1 だけ)
fn udp6_connect(u: &InetRef, a: &[u8]) -> R {
    if a.len() < 2 {
        return Err(crate::why::inval());
    }
    let fam = u16::from_le_bytes([a[0], a[1]]);
    if fam == AF_UNSPEC {
        udp_disconnect(u);
        return Ok(0);
    }
    autobind(u)?;
    let (v6only, rcv6) = {
        let s = u.borrow();
        (s.v6only, s.rcv6)
    };
    let v4 = |u: &InetRef, a: &[u8]| -> R {
        udp_connect4(u, a)?;
        let mut s = u.borrow_mut();
        s.daddr6 = mapped(s.daddr);
        if s.saddr6 == 0 || s.saddr6 == mapped(0) {
            s.saddr6 = mapped(s.saddr);
        }
        if s.rcv6 == 0 || s.rcv6 == mapped(0) {
            s.rcv6 = mapped(s.rcv_saddr);
        }
        Ok(0)
    };
    if fam == AF_INET {
        if v6only {
            return Err(-EAFNOSUPPORT);
        }
        return v4(u, a);
    }
    if a.len() < 24 {
        return Err(crate::why::inval());
    }
    if fam != AF_INET6 {
        return Err(-EAFNOSUPPORT);
    }
    let (_, port, mut daddr, scope) = parse6(a);
    if daddr == 0 {
        daddr = if is_mapped(rcv6) { mapped(LOOPBACK) } else { LOOPBACK6 };
    }
    if is_mapped(daddr) {
        if v6only {
            return Err(-ENETUNREACH);
        }
        return v4(u, &sockaddr(daddr as u32, port));
    }
    // ip6_datagram_connect: scope のいる番地は scope id の口にむすぶ (むすんだ口とちがえば EINVAL)、なければ組あては
    // IPV6_MULTICAST_IF の口に。口がなければ EINVAL。道がなければ、むすんだ口はもとにもどす
    let old_dev = u.borrow().dev_if;
    if v6_needs_scope(daddr) {
        if scope != 0 {
            if old_dev != 0 && old_dev as u32 != scope {
                return Err(crate::why::inval());
            }
            u.borrow_mut().dev_if = scope as i32;
        }
        if u.borrow().dev_if == 0 && v6_multicast(daddr) {
            let m = u.borrow().mc_oif6;
            u.borrow_mut().dev_if = m;
        }
        if u.borrow().dev_if == 0 {
            return Err(crate::why::inval());
        }
    }
    if is_mapped(rcv6) {
        u.borrow_mut().dev_if = old_dev;
        return Err(-EAFNOSUPPORT);
    }
    let (netns, prefs, oif) = {
        let s = u.borrow();
        let oif = match s.dev_if {
            0 if v6_multicast(daddr) => s.mc_oif6,
            0 => s.uc_oif6,
            d => d,
        };
        (s.net, s.srcprefs, oif)
    };
    let routed = via6(netns, daddr, oif).and_then(|v| match v {
        Via::Drop(_) => Ok((daddr, rcv6, false)),
        _ => route6(netns, daddr, rcv6, oif as u32, prefs),
    });
    let (daddr, src, _) = match routed {
        Ok(r) => r,
        Err(e) => {
            u.borrow_mut().dev_if = old_dev;
            return Err(e);
        }
    };
    let mut s = u.borrow_mut();
    s.daddr6 = daddr;
    s.dport = port;
    if s.rcv6 == 0 {
        s.rcv6 = src;
        s.rcv_saddr = LOOPBACK4_IPV6;
    }
    if s.saddr6 == 0 {
        s.saddr6 = src;
        s.saddr = LOOPBACK4_IPV6;
    }
    s.daddr = LOOPBACK4_IPV6;
    s.v6 = true;
    s.state = St::Established;
    Ok(0)
}

/// UDP の connect (Linux の inet_dgram_connect と __ip4_datagram_connect): AF_UNSPEC は相手を外す。先に autobind。
/// 送り元のアドレスが決まっていなければ、みちの送り元に。MSG_MORE でためているものは、あて先がこの相手になる
/// (Linux はためたものの流れ inet->cork.fl を、connect のみちしらべに使って書きかえる)
fn udp_connect4(u: &InetRef, a: &[u8]) -> R {
    if a.len() < 2 {
        return Err(crate::why::inval());
    }
    let (fam, port, addr) = parse(a);
    if fam == AF_UNSPEC {
        udp_disconnect(u);
        return Ok(0);
    }
    autobind(u)?;
    if a.len() < 16 {
        return Err(crate::why::inval());
    }
    if fam != AF_INET {
        return Err(-EAFNOSUPPORT);
    }
    // 組あてには IP_MULTICAST_IF の口と番地、ほかは IP_UNICAST_IF の口 (むすんだ口がなければ)
    let (netns, saddr0, bcast, oif) = {
        let s = u.borrow();
        let (i, a) = if is_multicast(addr) { (s.mc_index, s.mc_addr) } else { (s.uc_index, 0) };
        (s.net, if s.saddr != 0 { s.saddr } else { a }, s.broadcast, if s.dev_if != 0 { s.dev_if } else { i })
    };
    let (daddr, src) = if is_multicast(addr) || addr == u32::MAX {
        mcast_route(netns, saddr0, oif)?;
        let own = if netns == 0 { eth() } else { 0 };
        (addr, if saddr0 != 0 { saddr0 } else { own })
    } else if let Via::Drop(_) = via4(netns, addr, oif)? {
        (addr, if saddr0 != 0 { saddr0 } else { eth() })
    } else {
        let (d, s, _) = route(netns, addr, saddr0, oif)?;
        (d, s)
    };
    if is_broadcast(daddr) && !bcast {
        return Err(-EACCES);
    }
    let mut s = u.borrow_mut();
    s.daddr = daddr;
    s.dport = port;
    if s.saddr == 0 {
        s.saddr = src;
    }
    if s.rcv_saddr == 0 {
        s.rcv_saddr = src;
    }
    if let Some(p) = s.pending.as_mut() {
        p.1 = daddr;
        p.2 = port;
    }
    s.state = St::Established;
    Ok(0)
}

/// 相手を外す (Linux の __udp_disconnect: むすんだ口と、bind で決めていないアドレスとポートも手放す)
fn udp_disconnect(u: &InetRef) {
    let unhash = {
        let mut s = u.borrow_mut();
        s.state = St::Close;
        s.daddr = 0;
        s.dport = 0;
        s.daddr6 = 0;
        s.dev_if = 0;
        if !s.lock_addr {
            reset_saddr(&mut s);
        }
        !s.lock_port
    };
    if unhash {
        put_port(u);
        ext_close(u);
        u.borrow_mut().sport = 0;
    } else {
        ext_rebind(u);
    }
}

/// UDP の sendmsg (Linux の udp_sendmsg): 長さ、MSG_OOB、ためているもの (MSG_MORE) につなげる、あて先 (なければ
/// connect したもの: なければ EDESTADDRREQ)、付帯データ、みち、たまっているエラーと SEND の shutdown (EPIPE)
fn udp_send(u: &InetRef, src: &Src, len: usize, to: Option<&[u8]>, ctl: &[u8], flags: u64) -> R {
    if u.borrow().family == AF_INET6 { udp6_send(u, src, len, to, ctl, flags) } else { udp_send4(u, src, len, to, ctl, flags) }
}

/// AF_INET6 の UDP の sendmsg (Linux の udpv6_sendmsg): あて先は sockaddr_in6 (24 バイトから)、sockaddr_in (IPv4 へ)、
/// AF_UNSPEC (connect したものへ)。写した番地と IPv4 は udp_sendmsg (v6only なら ENETUNREACH)。IPv6 は :: が ::1、
/// ポート 0 は EINVAL、みち (::1 だけ)、autobind、届ける (だれもいなければ ICMPv6 の port unreachable: connect した相手
/// なら次に ECONNREFUSED)
/// IPv6 の組の口 (ip6_mc_find_dev): 口の番号があればその口 (ない口は None)、なければ組への道の口 (ff00::/8 は eth0)。
/// 組の表は netns 0 の口のもの (ほかの netns では None)
fn mc6_dev(netns: u64, g: u128, ifindex: i32) -> Option<i32> {
    if netns != 0 {
        None
    } else if ifindex == 0 {
        crate::addrconf::lookup(g).map(|_| crate::netlink::ETH_INDEX)
    } else {
        crate::netlink::links().iter().any(|l| l.index == ifindex).then_some(ifindex)
    }
}

/// ソケットが入っている IPv6 の組 (ipv6_mc_socklist)
struct Mc6 {
    g: u128,
    /// 口 (ip6_mc_find_dev で決まったもの)
    dev: i32,
    /// しぼりかた (mld::EXCLUDE か INCLUDE) と送り元 (sflist: 入れた順。決めていないか空なら None)
    mode: usize,
    sl: Option<Vec<u128>>,
}

/// ソケットがその組のその送り元からのものを受けるか (inet6_mc_check: 口は見ずに、組の合う新しいもの。入っていなければ
/// IPV6_MULTICAST_ALL)
fn mc6_check(v: &[Mc6], all: bool, g: u128, src: u128) -> bool {
    let Some(m) = v.iter().find(|m| m.g == g) else { return all };
    match &m.sl {
        None => m.mode == crate::mld::EXCLUDE,
        Some(l) => l.contains(&src) == (m.mode == crate::mld::INCLUDE),
    }
}

/// ソケットが IPv6 のマルチキャストの組に入る (ipv6_sock_mc_join_ssm): マルチキャストでなければ EINVAL、同じ組 (口が 0
/// か同じ口) にもう入っていれば EADDRINUSE、口がなければ ENODEV。mode は ASM なら EXCLUDE、送り元を入れる前の SSM なら
/// INCLUDE
fn mc6_join(u: &InetRef, ifindex: i32, g: u128, mode: usize) -> Result<(), i64> {
    if !v6_multicast(g) {
        return Err(crate::why::inval());
    }
    if u.borrow().mc6.iter().any(|m| m.g == g && (ifindex == 0 || m.dev == ifindex)) {
        return Err(-EADDRINUSE);
    }
    let dev = mc6_dev(u.borrow().net, g, ifindex).ok_or(-ENODEV)?;
    // 1 つのソケットの組の数 (Linux の sock_kmalloc: struct ipv6_mc_socklist の 64 バイトずつ、optmem_max まで)
    if u.borrow().mc6.len() >= (128 << 10) / 64 {
        return Err(-ENOBUFS);
    }
    crate::netlink::mc6_with(dev, g, || crate::mld::inc(dev, g, mode));
    u.borrow_mut().mc6.insert(0, Mc6 { g, dev, mode, sl: None });
    Ok(())
}

/// 組を出たソケットの送り元を口の組から外す (ip6_mc_leave_src)
fn mc6_leave_src(m: &Mc6) {
    let _ = crate::mld::del_src(m.dev, m.g, m.mode, m.sl.as_deref().unwrap_or(&[]), false);
}

/// 組を出る (ipv6_sock_mc_drop): 口が 0 なら、その組のうち新しく入ったもの。入っていなければ EADDRNOTAVAIL
fn mc6_drop(u: &InetRef, ifindex: i32, g: u128) -> Result<(), i64> {
    if !v6_multicast(g) {
        return Err(crate::why::inval());
    }
    let pos = u.borrow().mc6.iter().position(|m| m.g == g && (ifindex == 0 || m.dev == ifindex)).ok_or(-EADDRNOTAVAIL)?;
    let m = u.borrow_mut().mc6.remove(pos);
    mc6_leave(&m);
    Ok(())
}

fn mc6_leave(m: &Mc6) {
    crate::netlink::mc6_with(m.dev, m.g, || {
        mc6_leave_src(m);
        crate::mld::dec(m.dev, m.g);
    });
}

/// 閉じるときに入っていた組をみな出る (ipv6_sock_mc_close: 新しいものから)
fn mc6_close(u: &InetRef) {
    let v = core::mem::take(&mut u.borrow_mut().mc6);
    for m in v {
        mc6_leave(&m);
    }
}

/// 送り元を 1 つ足す・外す (ip6_mc_source): マルチキャストでなければ EINVAL、口がなければ ENODEV、組に入って (口が 0
/// ならどの口でも、新しいもの) いなければ EINVAL。送り元を決めてあってしぼりかたがちがえば EINVAL (決めていないか空なら
/// しぼりかたを変える)。外すとき、ない送り元は EADDRNOTAVAIL、INCLUDE の最後の 1 つなら組を出る。足すとき、64
/// (mld_max_msf) あれば ENOBUFS、もうあれば EADDRNOTAVAIL。送り元は終わりに足し、口の組は ip6_mc_find_dev の口のもの
fn mc6_source(u: &InetRef, add: bool, mode: usize, g: u128, src: u128, ifindex: i32) -> Result<(), i64> {
    use crate::mld::INCLUDE;
    if !v6_multicast(g) {
        return Err(crate::why::inval());
    }
    let dev = mc6_dev(u.borrow().net, g, ifindex).ok_or(-ENODEV)?;
    let mut s = u.borrow_mut();
    let Some(m) = s.mc6.iter_mut().find(|m| m.g == g && (ifindex == 0 || m.dev == ifindex)) else { return Err(crate::why::inval()) };
    // 外すものがなければ、しぼりかたを変える前に (変えると、しくじったのに組のものが届かなくなる: 7.5 の 2f14be6c9b)
    if !add && m.sl.is_none() {
        return Err(-EADDRNOTAVAIL);
    }
    if m.sl.is_some() {
        if m.mode != mode {
            return Err(crate::why::inval());
        }
    } else if m.mode != mode {
        let _ = crate::mld::add_src(dev, g, mode, &[], false);
        let _ = crate::mld::del_src(dev, g, m.mode, &[], false);
        m.mode = mode;
    }
    if !add {
        let sl = m.sl.as_mut().ok_or(-EADDRNOTAVAIL)?;
        let i = sl.iter().position(|&a| a == src).ok_or(-EADDRNOTAVAIL)?;
        if sl.len() == 1 && mode == INCLUDE {
            drop(s);
            return mc6_drop(u, ifindex, g);
        }
        let _ = crate::mld::del_src(dev, g, mode, &[src], true);
        sl.remove(i);
        if sl.is_empty() {
            m.sl = None;
        }
        return Ok(());
    }
    if m.sl.as_ref().is_some_and(|l| l.len() >= 64) {
        return Err(-ENOBUFS);
    }
    let sl = m.sl.get_or_insert_with(Vec::new);
    if sl.contains(&src) {
        return Err(-EADDRNOTAVAIL);
    }
    sl.push(src);
    let _ = crate::mld::add_src(dev, g, mode, &[src], true);
    Ok(())
}

/// 送り元をまとめて決める (ip6_mc_msfilter): マルチキャストでないか、しぼりかたが 0 (EXCLUDE) と 1 (INCLUDE) でなければ
/// EINVAL、口がなければ ENODEV。INCLUDE で送り元がなければ組を出る。口の番号がそのまま合う組に入っていなければ EINVAL
/// (口が 0 なら合わない)。新しい送り元を口の組に足してから、前のものを外す (同じ送り元が何度あってもよい)
fn mc6_msfilter(u: &InetRef, g: u128, fmode: u32, srcs: Vec<u128>, ifindex: i32) -> Result<(), i64> {
    use crate::mld::{EXCLUDE, INCLUDE};
    if !v6_multicast(g) || fmode > 1 {
        return Err(crate::why::inval());
    }
    let dev = mc6_dev(u.borrow().net, g, ifindex).ok_or(-ENODEV)?;
    let mode = if fmode == 1 { INCLUDE } else { EXCLUDE };
    if mode == INCLUDE && srcs.is_empty() {
        return mc6_drop(u, ifindex, g);
    }
    let mut s = u.borrow_mut();
    let Some(m) = s.mc6.iter_mut().find(|m| m.g == g && m.dev == ifindex) else { return Err(crate::why::inval()) };
    let _ = crate::mld::add_src(dev, g, mode, &srcs, false);
    let _ = crate::mld::del_src(dev, g, m.mode, m.sl.as_deref().unwrap_or(&[]), false);
    m.sl = if srcs.is_empty() { None } else { Some(srcs) };
    m.mode = mode;
    Ok(())
}

/// IPv6 の MCAST_MSFILTER の getsockopt (ip6_mc_msfget): h は 144 バイトの頭。組が AF_INET6 でなければ EADDRNOTAVAIL、
/// マルチキャストでなければ EINVAL、口の番号がそのまま合う組に入っていなければ EADDRNOTAVAIL。頭のしぼりかたと送り元の
/// 数 (みなの数) を書きかえ、たのまれた数までの送り元を sockaddr_in6 (128 バイトずつ) でつづける
fn msfilter_get6(u: &InetRef, h: &[u8]) -> Result<Vec<u8>, i64> {
    if u16::from_le_bytes([h[8], h[9]]) != AF_INET6 {
        return Err(-EADDRNOTAVAIL);
    }
    let g = u128::from_be_bytes(h[16..32].try_into().unwrap());
    if !v6_multicast(g) {
        return Err(crate::why::inval());
    }
    let dev = i32::from_le_bytes(h[..4].try_into().unwrap());
    let want = u32::from_le_bytes(h[140..144].try_into().unwrap());
    let s = u.borrow();
    let m = s.mc6.iter().find(|m| m.g == g && m.dev == dev).ok_or(-EADDRNOTAVAIL)?;
    let sl = m.sl.as_deref().unwrap_or(&[]);
    let mut v = h.to_vec();
    v[136..140].copy_from_slice(&(m.mode as u32).to_le_bytes());
    v[140..144].copy_from_slice(&(sl.len() as u32).to_le_bytes());
    for &a in sl.iter().take(want as usize) {
        let mut ss = [0u8; 128];
        ss[..2].copy_from_slice(&AF_INET6.to_le_bytes());
        ss[8..24].copy_from_slice(&a.to_be_bytes());
        v.extend_from_slice(&ss);
    }
    Ok(v)
}

/// IPv4 の組の口 (ip_mc_find_dev): 口の番号があればその口 (ない口は None)、番地があればその番地の口 (127.0.0.0/8 は lo:
/// __ip_dev_find の local の表)、どちらもなければ組への道の口 (eth0)。分けた NET の中は None
fn mc4_dev(netns: u64, g: u32, addr: u32, ifindex: i32) -> Option<i32> {
    if netns != 0 {
        return None;
    }
    if ifindex != 0 {
        return crate::netlink::links().iter().any(|l| l.index == ifindex).then_some(ifindex);
    }
    if addr != 0 {
        return if addr >> 24 == 127 {
            Some(crate::netlink::LO_INDEX)
        } else if net::is_eth_addr(addr) {
            Some(crate::netlink::ETH_INDEX)
        } else {
            None
        };
    }
    route(0, g, 0, crate::netlink::ETH_INDEX).ok().map(|_| crate::netlink::ETH_INDEX)
}

/// ソケットが入っている IPv4 の組 (ip_mc_socklist)
struct Mc4 {
    g: u32,
    /// 口 (ip_mc_find_dev で決まったもの) と、入るときに言った口の番地 (imr_address)
    dev: i32,
    addr: u32,
    /// しぼりかた (igmp::EXCLUDE か INCLUDE) と送り元 (sflist: 入れた順。決めていなければ None)
    mode: usize,
    sl: Option<Vec<u32>>,
}

/// ソケットが IPv4 の組に入る (__ip_mc_join_group): マルチキャストでなければ EINVAL、口がなければ ENODEV、同じ組と口に
/// もう入っていれば EADDRINUSE、20 (igmp_max_memberships) 入っていれば ENOBUFS。mode は ASM なら EXCLUDE (送り元を
/// しぼらない)、送り元を入れる前の SSM なら INCLUDE (ip_mc_join_group_ssm)
fn mc4_join(u: &InetRef, g: u32, addr: u32, ifindex: i32, mode: usize) -> Result<(), i64> {
    if !is_multicast(g) {
        return Err(crate::why::inval());
    }
    let dev = mc4_dev(u.borrow().net, g, addr, ifindex).ok_or(-ENODEV)?;
    {
        let s = u.borrow();
        if s.mc4.iter().any(|m| m.g == g && m.dev == dev) {
            return Err(-EADDRINUSE);
        }
        if s.mc4.len() >= 20 {
            return Err(-ENOBUFS);
        }
    }
    u.borrow_mut().mc4.insert(0, Mc4 { g, dev, addr, mode, sl: None });
    crate::igmp::inc(dev, g, mode);
    Ok(())
}

/// 組を出たソケットの送り元を口の組から外す (ip_mc_leave_src)
fn mc4_leave_src(m: &Mc4) {
    let _ = crate::igmp::del_src(m.dev, m.g, m.mode, m.sl.as_deref().unwrap_or(&[]), false);
}

/// 送り元を 1 つ足す・外す (ip_mc_source): マルチキャストでなければ EINVAL、口がなければ ENODEV、組に入っていなければ
/// EINVAL。送り元を決めてあってしぼりかたがちがえば EINVAL (決めていなければしぼりかたを変える)。外すとき、ない送り元は
/// EADDRNOTAVAIL、INCLUDE の最後の 1 つなら組を出る。足すとき、10 (igmp_max_msf) あれば ENOBUFS、もうあれば
/// EADDRNOTAVAIL。送り元は終わりに足す
#[allow(clippy::too_many_arguments)]
fn mc4_source(u: &InetRef, add: bool, mode: usize, g: u32, iaddr: u32, src: u32, ifindex: i32) -> Result<(), i64> {
    use crate::igmp::INCLUDE;
    if !is_multicast(g) {
        return Err(crate::why::inval());
    }
    let dev = mc4_dev(u.borrow().net, g, iaddr, ifindex).ok_or(-ENODEV)?;
    let mut s = u.borrow_mut();
    let Some(m) = s.mc4.iter_mut().find(|m| m.g == g && m.dev == dev) else { return Err(crate::why::inval()) };
    // 外すものがなければ、しぼりかたを変える前に (変えると、しくじったのに組のものが届かなくなる: 7.5 の 2f14be6c9b)
    if !add && m.sl.is_none() {
        return Err(-EADDRNOTAVAIL);
    }
    if m.sl.is_some() {
        if m.mode != mode {
            return Err(crate::why::inval());
        }
    } else if m.mode != mode {
        let _ = crate::igmp::add_src(dev, g, mode, &[], false);
        let _ = crate::igmp::del_src(dev, g, m.mode, &[], false);
        m.mode = mode;
    }
    if !add {
        let sl = m.sl.as_mut().ok_or(-EADDRNOTAVAIL)?;
        let i = sl.iter().position(|&a| a == src).ok_or(-EADDRNOTAVAIL)?;
        if sl.len() == 1 && mode == INCLUDE {
            drop(s);
            return mc4_drop(u, g, iaddr, dev);
        }
        let _ = crate::igmp::del_src(dev, g, mode, &[src], true);
        sl.remove(i);
        return Ok(());
    }
    if m.sl.as_ref().is_some_and(|l| l.len() >= 10) {
        return Err(-ENOBUFS);
    }
    let sl = m.sl.get_or_insert_with(Vec::new);
    if sl.contains(&src) {
        return Err(-EADDRNOTAVAIL);
    }
    sl.push(src);
    let _ = crate::igmp::add_src(dev, g, mode, &[src], true);
    Ok(())
}

/// 送り元をまとめて決める (ip_mc_msfilter): マルチキャストでないか、しぼりかたが 0 (EXCLUDE) と 1 (INCLUDE) でなければ
/// EINVAL、口がなければ ENODEV。INCLUDE で送り元がなければ組を出る。組に入っていなければ EINVAL。新しい送り元を口の組に
/// 足してから、前のものを外す (同じ送り元が何度あってもよい)
fn mc4_msfilter(u: &InetRef, g: u32, iaddr: u32, fmode: u32, srcs: Vec<u32>, ifindex: i32) -> Result<(), i64> {
    use crate::igmp::{EXCLUDE, INCLUDE};
    if !is_multicast(g) || fmode > 1 {
        return Err(crate::why::inval());
    }
    let dev = mc4_dev(u.borrow().net, g, iaddr, ifindex).ok_or(-ENODEV)?;
    let mode = if fmode == 1 { INCLUDE } else { EXCLUDE };
    if mode == INCLUDE && srcs.is_empty() {
        return mc4_drop(u, g, iaddr, dev);
    }
    let mut s = u.borrow_mut();
    let Some(m) = s.mc4.iter_mut().find(|m| m.g == g && m.dev == dev) else { return Err(crate::why::inval()) };
    let _ = crate::igmp::add_src(dev, g, mode, &srcs, false);
    mc4_leave_src(m);
    m.sl = if srcs.is_empty() { None } else { Some(srcs) };
    m.mode = mode;
    Ok(())
}

/// IP_MSFILTER (16 バイトの頭: 組、口の番地、しぼりかた、送り元の数) と MCAST_MSFILTER (144 バイトの頭: 口、8 からの
/// 組の sockaddr_storage、136 にしぼりかた、140 に送り元の数) の getsockopt (ip_mc_msfget と ip_mc_gsfget): h は頭。
/// IP_MSFILTER はマルチキャストでなければ EINVAL、口の番地の口 (なければ道の口) がなければ ENODEV、MCAST_MSFILTER は
/// 組が AF_INET のマルチキャストでなければ EINVAL で、口の番号がそのまま合うもの。入っていなければ EADDRNOTAVAIL。
/// 頭のしぼりかたと送り元の数 (みなの数) を書きかえ、たのまれた数までの送り元をつづける。SOL_IPV6 のものは
/// msfilter_get6
pub fn msfilter_get(u: &InetRef, level: i32, opt: i32, h: &[u8]) -> Result<Vec<u8>, i64> {
    if level == 41 {
        return msfilter_get6(u, h);
    }
    let le = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().unwrap());
    let be = |b: &[u8]| u32::from_be_bytes(b[..4].try_into().unwrap());
    let ip = opt == 41;
    let (g, dev, want, at) = if ip {
        let g = be(&h[..4]);
        if !is_multicast(g) {
            return Err(crate::why::inval());
        }
        (g, mc4_dev(u.borrow().net, g, be(&h[4..8]), 0).ok_or(-ENODEV)?, le(&h[12..16]), 8)
    } else {
        let g = be(&h[12..16]);
        if u16::from_le_bytes([h[8], h[9]]) != AF_INET || !is_multicast(g) {
            return Err(crate::why::inval());
        }
        (g, le(&h[..4]) as i32, le(&h[140..144]), 136)
    };
    let s = u.borrow();
    let m = s.mc4.iter().find(|m| m.g == g && m.dev == dev).ok_or(-EADDRNOTAVAIL)?;
    let sl = m.sl.as_deref().unwrap_or(&[]);
    let mut v = h.to_vec();
    v[at..at + 4].copy_from_slice(&(m.mode as u32).to_le_bytes());
    v[at + 4..at + 8].copy_from_slice(&(sl.len() as u32).to_le_bytes());
    for &a in sl.iter().take(want as usize) {
        if ip {
            v.extend_from_slice(&a.to_be_bytes());
        } else {
            let mut ss = [0u8; 128];
            ss[..2].copy_from_slice(&AF_INET.to_le_bytes());
            ss[4..8].copy_from_slice(&a.to_be_bytes());
            v.extend_from_slice(&ss);
        }
    }
    Ok(v)
}

/// 組を出る (ip_mc_leave_group): 口の番号 (番地や道から決まったものも) があればその口のもの、なければ番地の合うもの。
/// 口の番号も番地も 0 で道もなければ ENODEV、入っていなければ EADDRNOTAVAIL
fn mc4_drop(u: &InetRef, g: u32, addr: u32, ifindex: i32) -> Result<(), i64> {
    let dev = mc4_dev(u.borrow().net, g, addr, ifindex);
    if ifindex == 0 && addr == 0 && dev.is_none() {
        return Err(-ENODEV);
    }
    let idx = if ifindex != 0 { ifindex } else { dev.unwrap_or(0) };
    let pos = u.borrow().mc4.iter().position(|m| m.g == g && if idx != 0 { m.dev == idx } else { addr == m.addr }).ok_or(-EADDRNOTAVAIL)?;
    let m = u.borrow_mut().mc4.remove(pos);
    mc4_leave_src(&m);
    crate::igmp::dec(m.dev, g);
    Ok(())
}

/// 閉じるときに入っていた組をみな出る (ip_mc_drop_socket: 新しいものから)
fn mc4_close(u: &InetRef) {
    let v = core::mem::take(&mut u.borrow_mut().mc4);
    for m in v {
        mc4_leave_src(&m);
        crate::igmp::dec(m.dev, m.g);
    }
}

/// IPv4 のマルチキャストを送る (udp_sendmsg と ip_mc_output): TTL は付帯データの IP_TTL、なければ IP_MULTICAST_TTL。
/// 口は IP_MULTICAST_IF (なければ eth0)。口がその組のその送り元を受けるなら (ip_check_mc_rcu の RTCF_LOCAL)、
/// IP_MULTICAST_LOOP で自分にも (dev_loopback_xmit: 受けた口はその口。決まりには通さない)、TTL 0 なら外に出さない。
/// lo の口へのものは ip_mc_output を通らず (__mkroute_output: IFF_LOOPBACK) lo に出して lo で受ける:
/// IP_MULTICAST_LOOP と TTL によらず、lo がその組のその送り元を受けるなら自分に。lo の 4 つのフックを通る
#[allow(clippy::too_many_arguments)]
fn mc4_send(u: &InetRef, cm: &Cm, data: &[u8], saddr: u32, daddr: u32, dport: u16, fw: bool, mp: (u32, u32)) -> Result<(), i64> {
    let (ttl, tos) = (cm.ttl, cm.tos);
    let (sport, my_tos, lp, mttl, oif) = {
        let s = u.borrow();
        (s.sport, s.tos, s.mc_loop, s.mc_ttl, if s.dev_if != 0 { s.dev_if } else { s.mc_index })
    };
    let t = ttl.unwrap_or(mttl);
    let tos = tos.unwrap_or(my_tos);
    let dev = if oif == crate::netlink::LO_INDEX { oif } else { crate::netlink::ETH_INDEX };
    let lo = dev == crate::netlink::LO_INDEX;
    if lo {
        let joined = crate::igmp::accepts(dev, daddr, saddr);
        let pass = !joined || !fw || fw_udp(u, saddr, sport, daddr, dport, data, tos, t, true)?;
        // lo に出た (入っていなくても、受ける側の決まりで落ちても): 送った時刻
        let ends = (saddr as u128, daddr as u128);
        tx_tstamp(u, cm, false, ends, || udp_pkt4(u, saddr, sport, daddr, dport, data, tos, t));
        if joined && pass {
            udp4_mcast_deliver(0, saddr, sport, daddr, dport, data, t, tos, Rx::Lo, mp);
        }
        return Ok(());
    }
    if fw && !fw_udp(u, saddr, sport, daddr, dport, data, tos, t, false)? {
        return Ok(());
    }
    // TTL 0 を外に出さないのも ip_mc_output (口がその組を受けるとき) だけ
    let local = crate::igmp::accepts(dev, daddr, saddr);
    if lp && local {
        udp4_mcast_deliver(0, saddr, sport, daddr, dport, data, t, tos, Rx::Loop, mp);
    }
    if t > 0 || !local {
        ext_udp_send(u, data, daddr, dport, Some(t), cm)?;
    }
    Ok(())
}

/// IPv4 のマルチキャストの UDP を受ける (__udp4_lib_mcast_deliver と __udp_is_mcast_sock、ip_mc_sf_allow): 同じポートの
/// AF_INET と v6only でない AF_INET6 のソケットのうち、bind した番地が 0 かその組で、つないだ相手が合い、受けた口で
/// その組に入っていてその送り元をしぼっていない (入っていなければ IP_MULTICAST_ALL の) もの、みなに。だれもいなくても
/// ICMP は返さない。ブロードキャストも (組は見ない)
#[allow(clippy::too_many_arguments)]
fn udp4_mcast_deliver(netns: u64, src: u32, sport: u16, dst: u32, dport: u16, data: &[u8], ttl: u8, tos: u8, rx: Rx, mp: (u32, u32)) {
    let ifindex = rx.ifindex();
    let Some(v) = ports().get(&(netns, false, dport)) else { return };
    let socks: Vec<InetRef> = v.values().filter_map(|w| w.upgrade()).collect();
    for r in socks {
        let ts = udp_truesize(data.len());
        let ok = {
            let mut x = r.borrow_mut();
            let want = !x.tcp
                && !x.dead
                && !(x.family == AF_INET6 && x.v6only)
                && (x.dev_if == 0 || x.dev_if == ifindex)
                && (x.rcv_saddr == 0 || x.rcv_saddr == dst)
                && (x.dport == 0 || x.dport == sport)
                && (x.daddr == 0 || x.daddr == src)
                && match x.mc4.iter().find(|m| m.g == dst && m.dev == ifindex) {
                    None => x.mc_all || !is_multicast(dst),
                    Some(Mc4 { sl: None, mode, .. }) => *mode == crate::igmp::EXCLUDE,
                    Some(Mc4 { sl: Some(l), mode, .. }) => l.contains(&src) == (*mode == crate::igmp::INCLUDE),
                };
            let keep = want
                .then(|| udp_filter(&x, crate::nfhook::Ends::V4(src, dst), sport, dport, data, tos, ttl, rx, mp.0))
                .flatten();
            let full = x.rmem + ts > x.rcvbuf && x.rmem != 0;
            if let Some(k) = keep.filter(|_| !full) {
                x.rmem += ts;
                let tstamp = rx_time(&x);
                x.dq.push_back(Dgram {
                    data: data[..k].to_vec(),
                    from: (src, sport),
                    to: dst,
                    v6: None,
                    tos,
                    ttl,
                    truesize: ts,
                    ifindex: ifindex as u32,
                    tstamp,
                    mark: mp.0,
                    prio: mp.1,
                });
            }
            keep.is_some() && !full
        };
        if ok {
            notify(&r);
            wake_async(&r, crate::fasync::POLL_IN);
        }
    }
}

/// eth0 から来たマルチキャストの UDP (IPv4 の頭から。eth0 が入っている組あてのもの: net.rs が smoltcp に渡さずに)。
/// チェックサムがおかしいものは捨てる (0 はチェックサムなし)
pub fn udp4_mcast_rx(ip: &[u8]) {
    let ihl = (ip[0] & 15) as usize * 4;
    let tot = u16::from_be_bytes([ip[2], ip[3]]) as usize;
    if tot > ip.len() || tot < ihl + 8 {
        return;
    }
    let udp = &ip[ihl..tot];
    let ulen = u16::from_be_bytes([udp[4], udp[5]]) as usize;
    if ulen < 8 || ulen > udp.len() {
        return;
    }
    let udp = &udp[..ulen];
    if udp[6..8] != [0, 0] {
        let mut sum = crate::nfhook::csum_add(0, &ip[12..20]);
        sum = crate::nfhook::csum_add(sum, &[0, 17]);
        sum = crate::nfhook::csum_add(sum, &(ulen as u16).to_be_bytes());
        if crate::nfhook::csum_fold(crate::nfhook::csum_add(sum, udp)) != 0 {
            return;
        }
    }
    let src = u32::from_be_bytes([ip[12], ip[13], ip[14], ip[15]]);
    let dst = u32::from_be_bytes([ip[16], ip[17], ip[18], ip[19]]);
    let (sport, dport) = (u16::from_be_bytes([udp[0], udp[1]]), u16::from_be_bytes([udp[2], udp[3]]));
    udp4_mcast_deliver(0, src, sport, dst, dport, &udp[8..], ip[8], ip[1], Rx::Eth(2), (0, 0));
}

/// マルチキャストの UDP を受ける (__udp6_lib_mcast_deliver と __udp_v6_is_mcast_sock): 同じポートの AF_INET6 のソケット
/// のうち、bind した番地が :: かその組で、つないだ相手が合い、その組に入っている (入っていなければ IPV6_MULTICAST_ALL
/// の) もの、みなに。ifindex は受けた口 (自分が送ったものの折りかえしも eth0)。だれもいなくても ICMPv6 は返さない
#[allow(clippy::too_many_arguments)]
fn udp6_mcast_deliver(netns: u64, src: u128, sport: u16, dst: u128, dport: u16, data: &[u8], hops: u8, tclass: u8, rx: Rx, mp: (u32, u32)) {
    let ifindex = rx.ifindex();
    let Some(v) = ports().get(&(netns, false, dport)) else { return };
    let socks: Vec<InetRef> = v.values().filter_map(|w| w.upgrade()).collect();
    for r in socks {
        let ts = udp_truesize6(data.len());
        let ok = {
            let mut x = r.borrow_mut();
            let want = x.family == AF_INET6
                && !x.tcp
                && !x.dead
                && (x.dev_if == 0 || x.dev_if == ifindex)
                && (x.rcv6 == 0 || x.rcv6 == dst)
                && (x.dport == 0 || x.dport == sport)
                && (x.daddr6 == 0 || x.daddr6 == src)
                && mc6_check(&x.mc6, x.mc_all6, dst, src);
            let keep = want
                .then(|| udp_filter(&x, crate::nfhook::Ends::V6(src, dst), sport, dport, data, tclass, hops, rx, mp.0))
                .flatten();
            let full = x.rmem + ts > x.rcvbuf && x.rmem != 0;
            if let Some(k) = keep.filter(|_| !full) {
                x.rmem += ts;
                let tstamp = rx_time(&x);
                x.dq.push_back(Dgram {
                    data: data[..k].to_vec(),
                    from: (LOOPBACK4_IPV6, sport),
                    to: LOOPBACK4_IPV6,
                    v6: Some((src, dst)),
                    tos: tclass,
                    ttl: hops,
                    truesize: ts,
                    ifindex: ifindex as u32,
                    tstamp,
                    mark: mp.0,
                    prio: mp.1,
                });
            }
            keep.is_some() && !full
        };
        if ok {
            notify(&r);
            wake_async(&r, crate::fasync::POLL_IN);
        }
    }
}

/// eth0 から来たマルチキャストの UDP (IPv6 の頭から。eth0 が入っている組あてのもの: net.rs が smoltcp に渡さずに)。
/// チェックサムがおかしいもの (0 も) は捨てる
pub fn udp6_mcast_rx(ip: &[u8]) {
    if ip.len() < 48 {
        return;
    }
    let plen = u16::from_be_bytes([ip[4], ip[5]]) as usize;
    let ulen = u16::from_be_bytes([ip[44], ip[45]]) as usize;
    if ulen < 8 || ulen > plen || 40 + plen > ip.len() || ip[46..48] == [0, 0] {
        return;
    }
    let udp = &ip[40..40 + ulen];
    let mut sum = crate::nfhook::csum_add(0, &ip[8..40]);
    sum = crate::nfhook::csum_add(sum, &(ulen as u32).to_be_bytes());
    sum = crate::nfhook::csum_add(sum, &[0, 0, 0, 17]);
    if crate::nfhook::csum_fold(crate::nfhook::csum_add(sum, udp)) != 0 {
        return;
    }
    let src = u128::from_be_bytes(ip[8..24].try_into().unwrap());
    let dst = u128::from_be_bytes(ip[24..40].try_into().unwrap());
    let tclass = ((u16::from_be_bytes([ip[0], ip[1]]) >> 4) & 0xff) as u8;
    let (sport, dport) = (u16::from_be_bytes([udp[0], udp[1]]), u16::from_be_bytes([udp[2], udp[3]]));
    udp6_mcast_deliver(0, src, sport, dst, dport, &udp[8..], ip[7], tclass, Rx::Eth(2), (0, 0));
}

/// sendmsg の付帯データの IPV6_DONTFRAG (ip6_datagram_send_ctl: int でなければ EINVAL)。ほかは見ない
fn cmsg6_dontfrag(ctl: &[u8]) -> Result<Option<bool>, i64> {
    let mut df = None;
    let mut off = 0usize;
    while off + 16 <= ctl.len() {
        let clen = u64::from_le_bytes(ctl[off..off + 8].try_into().unwrap()) as usize;
        let level = i32::from_le_bytes(ctl[off + 8..off + 12].try_into().unwrap());
        let typ = i32::from_le_bytes(ctl[off + 12..off + 16].try_into().unwrap());
        if clen < 16 || clen > ctl.len() - off {
            return Err(crate::why::inval());
        }
        if (level, typ) == (IPPROTO_IPV6, 62) {
            if clen != 20 {
                return Err(crate::why::inval());
            }
            df = Some(i32::from_le_bytes(ctl[off + 16..off + 20].try_into().unwrap()) != 0);
        }
        off += clen.div_ceil(8) * 8;
    }
    Ok(df)
}

/// 送るときに分かったエラーをエラーの行列に (ipv6_local_error / ip_local_error: IPV6_RECVERR / IP_RECVERR のときだけ。
/// sk_err は変えない)
pub fn local_error(u: &InetRef, v6: bool, to: (u128, u16), info: u32) {
    let mut s = u.borrow_mut();
    if if v6 { s.recverr6 } else { s.recverr } {
        s.err_push(ErrMsg {
            errno: EMSGSIZE as u32,
            v6,
            info,
            to,
            origin: EE_ORIGIN_LOCAL,
            ..Default::default()
        });
        drop(s);
        notify(u);
    }
}

/// IPv6 の UDP のデータグラムが MTU に入るか (__ip6_append_data): MTU は ip6_setup_cork の fragsize (IPV6_MTU_DISCOVER
/// が PROBE からは口の MTU、ほかは path MTU。自分あては lo の mtu。IPV6_MTU の frag_size がそれより小さければそれ)。
/// DONTFRAG (ソケットか付帯データ) で入らなければ IPV6_PATHMTU を残して EMSGSIZE、DO・PROBE・INTERFACE で入らないか、
/// 断片にしても IPv6 の 65535 に入らなければ EMSGSIZE (どれも IPV6_RECVERR なら SO_EE_ORIGIN_LOCAL、ee_info は MTU)。
/// 返すのは eth0 の断片のたのみ (断片にするかを決める MTU、断片の大きさの MTU)。いつもどおりなら (0, 0)
fn udp6_mtu_check(u: &InetRef, len: usize, daddr: u128, dport: u16, local: bool, cmsg_df: Option<bool>) -> Result<(u32, u32), i64> {
    let (pmtud, frag, df) = {
        let s = u.borrow();
        (s.pmtudisc6, s.frag_size, cmsg_df.unwrap_or(s.dontfrag6))
    };
    let dev_mtu = if local { crate::addrconf::CONF.get()[crate::addrconf::CONF_LO].mtu as u32 } else { 1500 };
    let limit = if local || pmtud >= 3 { dev_mtu } else { crate::addrconf::path_mtu(daddr) };
    let mtu = if frag != 0 && frag < limit { frag } else { limit };
    let ulen = len + 8;
    if df && ulen > mtu as usize - 40 {
        {
            let mut s = u.borrow_mut();
            if s.rxpmtu_on {
                s.rxpmtu = Some((daddr, if v6_needs_scope(daddr) { crate::netlink::ETH_INDEX as u32 } else { 0 }, mtu));
            }
        }
        local_error(u, true, (daddr, dport), mtu);
        return Err(-EMSGSIZE);
    }
    let ignore_df = pmtud < 2 || pmtud == 5;
    let maxnonfrag = if ignore_df { 40 + 0xffff } else { mtu as usize };
    if ulen > maxnonfrag - 40 {
        local_error(u, true, (daddr, dport), mtu);
        return Err(-EMSGSIZE);
    }
    let dflt = crate::addrconf::path_mtu(daddr);
    Ok(if local || (limit == dflt && mtu == dflt) { (0, 0) } else { (limit, mtu) })
}

fn udp6_send(u: &InetRef, src: &Src, len: usize, to: Option<&[u8]>, ctl: &[u8], flags: u64) -> R {
    let (v6only, saddr6, rcv6, pending) = {
        let s = u.borrow();
        (s.v6only, s.saddr6, s.rcv6, s.pending.is_some())
    };
    let mut dest: Option<(u128, u16)> = None;
    let mut scope = 0;
    if let Some(a) = to {
        if a.len() < 2 {
            return Err(crate::why::inval());
        }
        match u16::from_le_bytes([a[0], a[1]]) {
            AF_INET6 => {
                if a.len() < 24 {
                    return Err(crate::why::inval());
                }
                let (_, port, mut d, sc) = parse6(a);
                if d == 0 && is_mapped(saddr6) {
                    d = mapped(LOOPBACK);
                }
                // scope id は scope のいる番地のときだけ (なくても道のとおり)
                scope = if v6_needs_scope(d) { sc } else { 0 };
                dest = Some((d, port));
            }
            AF_INET => return if v6only { Err(-ENETUNREACH) } else { udp_send4(u, src, len, to, ctl, flags) },
            AF_UNSPEC => {}
            _ => return Err(crate::why::inval()),
        }
    }
    let (daddr, dport) = match dest {
        Some(d) => d,
        None if pending => return udp_send4(u, src, len, None, ctl, flags),
        None => {
            let s = u.borrow();
            if s.state != St::Established {
                return Err(-EDESTADDRREQ);
            }
            (peer6(&s), s.dport)
        }
    };
    if is_mapped(daddr) {
        if v6only {
            return Err(-ENETUNREACH);
        }
        let to4 = sockaddr(daddr as u32, dport);
        return udp_send4(u, src, len, if dest.is_some() { Some(&to4) } else { None }, ctl, flags);
    }
    if flags & MSG_OOB != 0 {
        return Err(-EOPNOTSUPP);
    }
    if dest.is_some() && dport == 0 {
        return Err(crate::why::inval());
    }
    // SOL_SOCKET のもの (ip6_datagram_send_ctl の __sock_cmsg_send)。skb の mark と priority
    let mut cm = sock_cmsg_check(ctl, false, &u.borrow().sk, false)?;
    cm.nb = flags & MSG_DONTWAIT != 0;
    let mp = {
        let s = u.borrow();
        (cm.mark.unwrap_or(s.sk.mark), cm.prio.unwrap_or(s.priority))
    };
    let cmsg_df = cmsg6_dontfrag(ctl)?;
    let daddr = if daddr == 0 { LOOPBACK6 } else { daddr };
    if is_mapped(rcv6) {
        return Err(-EAFNOSUPPORT);
    }
    let netns = u.borrow().net;
    let prefs = u.borrow().srcprefs;
    // 口: scope id、なければむすんだ口、なければ組あては IPV6_MULTICAST_IF、ほかは IPV6_UNICAST_IF (udpv6_sendmsg の
    // np->mcast_oif と np->ucast_oif)
    if scope == 0 {
        let s = u.borrow();
        scope = match s.dev_if {
            0 if v6_multicast(daddr) => s.mc_oif6,
            0 => s.uc_oif6,
            d => d,
        } as u32;
    }
    let src0 = if rcv6 != 0 { rcv6 } else { saddr6 };
    let via = via6(netns, daddr, scope as i32)?;
    let (daddr, src6, local) = match via {
        Via::Drop(_) => (daddr, src0, false),
        _ => route6(netns, daddr, src0, scope, prefs)?,
    };
    let (limit, chunk) = udp6_mtu_check(u, len, daddr, dport, local, cmsg_df)?;
    autobind(u)?;
    let e = take_err(u);
    if e != 0 {
        return Err(e);
    }
    if u.borrow().shutdown & SEND != 0 {
        return Err(-EPIPE);
    }
    let data = take(src, 0, len)?;
    if let Via::Drop(dev) = via {
        net::drop_sent(dev == crate::netlink::LO_INDEX, 62 + data.len());
        return Ok(len as i64);
    }
    let (netns, sport, hops, tclass, sk, prio) = {
        let s = u.borrow();
        (s.net, s.sport, if s.hops6 < 0 { 64 } else { s.hops6 as u8 }, s.tclass as u8, (s.uid, s.gid), s.priority)
    };
    // ファイアウォール (自分あては lo の 4 つのフック、外へは LOCAL_OUT と POST_ROUTING。IPv6 の頭で)。出す側で落ちたら
    // EPERM。返ってきた ICMPv6 の到達不能は connect したもので致命のものなら次に (__udp6_lib_err)
    let fw = netns == 0 && crate::nfhook::active();
    if fw {
        use crate::nfhook;
        let hops = if local {
            hops
        } else if v6_multicast(daddr) {
            u.borrow().mc_hops6 as u8
        } else {
            u.borrow().hops6.try_into().unwrap_or(crate::addrconf::hop_limit())
        };
        let mut pkt = nfhook::udp_ends(nfhook::Ends::V6(src6, daddr), sport, dport, &data, tclass, hops, 0, false);
        let path = if local { nfhook::lo(&mut pkt, Some(sk), 0, prio) } else { nfhook::out_eth(&mut pkt, Some(sk), 0, prio) };
        let (reply, out, why) = match path {
            nfhook::Path::Pass => (None, false, None),
            nfhook::Path::Out(r, w) => (r, true, Some(w)),
            nfhook::Path::In(r, w) => (r, false, Some(w)),
        };
        if let Some(r) = reply.as_deref()
            && let Some(code) = nfhook::icmp6_of(r)
        {
            udp6_icmp(u, &data, src6, daddr, dport, 1, code, u128::from_be_bytes(r[8..24].try_into().unwrap()), 1, 0);
        }
        if let Some(w) = why {
            if out {
                crate::why::firewall(&w.text());
                return Err(-EPERM);
            }
            // lo に出た (受ける側の決まりで落ちた): 送った時刻
            if local && !v6_multicast(daddr) {
                tx_tstamp(u, &cm, true, (src6, daddr), || pkt);
            }
            return Ok(len as i64);
        }
    }
    // マルチキャスト (ip6_finish_output2): hop limit は IPV6_MULTICAST_HOPS。IPV6_MULTICAST_LOOP で eth0 がその組の
    // その送り元からのものを受けるなら自分にも (ipv6_chk_mcast_addr と dev_loopback_xmit: 受けた口は eth0。決まりには
    // 通さない)、そのとき hop limit 0 なら外に出さない。interface-local (ff01::) は外に出さない
    if v6_multicast(daddr) {
        let (lp, mh) = {
            let s = u.borrow();
            (s.mc_loop6, s.mc_hops6 as u8)
        };
        let looped = lp && crate::mld::accepts(crate::netlink::ETH_INDEX, daddr, src6);
        if looped {
            udp6_mcast_deliver(netns, src6, sport, daddr, dport, &data, mh, tclass, Rx::Loop, mp);
        }
        if (daddr >> 112) & 0xf > 1 && (mh != 0 || !looped) {
            if (limit, chunk) != (0, 0) {
                net::frag_hint(src6, daddr, sport, dport, limit, chunk);
            }
            ext_udp_send6(u, &data, src6, daddr, dport, Some(mh), &cm)?;
        }
        return Ok(len as i64);
    }
    // 外へ (eth0): smoltcp の UDP のソケットから
    if !local {
        if (limit, chunk) != (0, 0) {
            net::frag_hint(src6, daddr, sport, dport, limit, chunk);
        }
        let hops = u.borrow().hops6;
        let hops = if hops < 0 { None } else { Some(hops as u8) };
        ext_udp_send6(u, &data, src6, daddr, dport, hops, &cm)?;
        return Ok(len as i64);
    }
    // lo に出た: 送った時刻
    let e6 = crate::nfhook::Ends::V6(src6, daddr);
    tx_tstamp(u, &cm, true, (src6, daddr), || crate::nfhook::udp_ends(e6, sport, dport, &data, tclass, hops, 0, false));
    let iif = if let Via::Local(i) = via { i } else { iif6(netns, daddr) };
    let found = udp_lookup6(netns, src6, sport, daddr, dport, Some(iif));
    match found.map(|r| reuse_pick(r, crate::nfhook::Ends::V6(src6, daddr), sport, dport, &data, tclass, hops, mp.0)) {
        Some(r) => {
            let ts = udp_truesize6(data.len());
            let ok = {
                let mut x = r.borrow_mut();
                let keep = udp_filter(&x, crate::nfhook::Ends::V6(src6, daddr), sport, dport, &data, tclass, hops, Rx::Lo, mp.0);
                let full = x.rmem + ts > x.rcvbuf && x.rmem != 0;
                if let Some(k) = keep.filter(|_| !full) {
                    let mut data = data;
                    data.truncate(k);
                    x.rmem += ts;
                    let tstamp = rx_time(&x);
                    x.dq.push_back(Dgram {
                        data,
                        from: (LOOPBACK4_IPV6, sport),
                        to: LOOPBACK4_IPV6,
                        v6: Some((src6, daddr)),
                        tos: tclass,
                        ttl: hops,
                        truesize: ts,
                        ifindex: iif as u32,
                        tstamp,
                        mark: mp.0,
                        prio: mp.1,
                    });
                }
                keep.is_some() && !full
            };
            if ok {
                notify(&r);
                wake_async(&r, crate::fasync::POLL_IN);
            }
        }
        None => {
            // だれもいない: カーネルの ICMPv6 の port unreachable (ファイアウォールがあれば、それも lo の道を通る)
            if fw {
                use crate::nfhook;
                let mut pkt = nfhook::udp_ends(nfhook::Ends::V6(src6, daddr), sport, dport, &data, tclass, hops, 0, false);
                if let Some(mut icmp) = nfhook::kernel_unreach6(&mut pkt, 4)
                    && matches!(nfhook::lo(&mut icmp, None, 0, 0), nfhook::Path::Pass)
                {
                    udp6_icmp(u, &data, src6, daddr, dport, 1, 4, daddr, 1, 0);
                }
            } else {
                // icmp6_send の送り元は、自分あての番地 (ここではもとのあて先)
                udp6_icmp(u, &data, src6, daddr, dport, 1, 4, daddr, 1, 0);
            }
        }
    }
    Ok(len as i64)
}

/// ICMPv6 のエラーの errno と、致命か (icmpv6_err_convert: 到達不能は code ごと、time exceeded は EHOSTUNREACH、
/// parameter problem は EPROTO)。ほかの種類 (packet too big など) は None
fn icmp6_err(typ: u8, code: u8) -> Option<(i64, bool)> {
    match typ {
        1 => Some(crate::nfhook::icmp6_errno(code)),
        3 => Some((113, false)),
        4 => Some((71, true)),
        _ => None,
    }
}

/// ICMPv6 のエラーを受けた UDP (__udp6_lib_err と ipv6_icmp_error)。data は送ったものの UDP の後ろ、src6 は送り元、
/// offender は ICMPv6 を送ってきた番地、ifindex はそれを受けた口、info は packet too big の MTU。IPV6_RECVERR ならいつも
/// (つないでいなくても) 行列に入れて sk_err にも、でなければ致命のもので connect したものだけ sk_err に。packet too big
/// は EMSGSIZE で、IPV6_MTU_DISCOVER が DONT でなければ致命 (INTERFACE と OMIT は見ない: ip6_sk_accept_pmtu)
#[allow(clippy::too_many_arguments)]
fn udp6_icmp(u: &InetRef, data: &[u8], src6: u128, daddr: u128, dport: u16, typ: u8, code: u8, offender: u128, ifindex: u32, info: u32) {
    let pmtudisc = u.borrow().pmtudisc6;
    let (errno, fatal) = if typ == 2 {
        if pmtudisc >= 4 {
            return;
        }
        (EMSGSIZE, pmtudisc != 0)
    } else {
        let Some(e) = icmp6_err(typ, code) else { return };
        e
    };
    let deliver = {
        let s = u.borrow();
        let connected = s.state == St::Established;
        let peer_ok = !connected || (s.daddr6 == daddr && s.dport == dport);
        peer_ok && (s.recverr6 || (fatal && connected))
    };
    if !deliver {
        return;
    }
    {
        let mut s = u.borrow_mut();
        if s.recverr6 {
            // ICMPv6 のエラーにのるのは 1280 バイトまで (IPv6 と ICMPv6 の頭、送ったものの IPv6 と UDP の頭をのぞいた中身)
            let keep = data.len().min(1280 - 40 - 8 - 40 - 8);
            s.err_push(ErrMsg {
                data: data[..keep].to_vec(),
                errno: errno as u32,
                v6: true,
                typ,
                code,
                info,
                to: (daddr, dport),
                offender,
                ifindex,
                local: src6,
                origin: 3,
                ..Default::default()
            });
        }
        s.err = -errno;
    }
    notify(u);
}

fn udp_send4(u: &InetRef, src: &Src, len: usize, to: Option<&[u8]>, ctl: &[u8], flags: u64) -> R {
    let _p = crate::prof::span("inet:udp_send");
    if len > 0xffff {
        return Err(-EMSGSIZE);
    }
    if flags & MSG_OOB != 0 {
        return Err(-EOPNOTSUPP);
    }
    let corkreq = flags & MSG_MORE != 0;
    let pending = u.borrow().pending.as_ref().map(|p| (p.1, p.2, p.0.len()));
    let (daddr, dport, mut cm) = if let Some((d, p, _)) = pending {
        (d, p, Cm::default())
    } else {
        let (d, p) = match to {
            Some(a) => {
                if a.len() < 16 {
                    return Err(crate::why::inval());
                }
                let (fam, port, addr) = parse(a);
                if fam != AF_INET && fam != AF_UNSPEC {
                    return Err(-EAFNOSUPPORT);
                }
                if port == 0 {
                    return Err(crate::why::inval());
                }
                (addr, port)
            }
            None => {
                let s = u.borrow();
                if s.state != St::Established {
                    return Err(-EDESTADDRREQ);
                }
                (s.daddr, s.dport)
            }
        };
        let cm = sock_cmsg_check(ctl, true, &u.borrow().sk, false)?;
        (d, p, cm)
    };
    cm.nb = flags & MSG_DONTWAIT != 0;
    let (ttl, tos) = (cm.ttl, cm.tos);
    // skb の mark と priority (付帯データの SO_MARK と SO_PRIORITY、なければソケットのもの)
    let mp = {
        let s = u.borrow();
        (cm.mark.unwrap_or(s.sk.mark), cm.prio.unwrap_or(s.priority))
    };
    let (netns, saddr0, bcast, oif) = {
        let s = u.borrow();
        let i = if is_multicast(daddr) { s.mc_index } else { s.uc_index };
        (s.net, s.saddr, s.broadcast, if s.dev_if != 0 { s.dev_if } else { i })
    };
    // 口をわたされたポートに送ってきた相手への答え
    let back = if netns != 0 { heard(u, daddr, dport) } else { None };
    // ユニキャストは決めた口から (むすんだ口、なければ IP_UNICAST_IF)
    let mut via = Via::Normal;
    let (daddr, saddr, local) = if let Some(h) = back {
        (daddr, net::src4(daddr), h.host.is_some())
    } else if is_multicast(daddr) || daddr == u32::MAX {
        // マルチキャストの送り元は bind した番地、なければ IP_MULTICAST_IF の番地、なければ口のもの (inet_select_addr:
        // lo の 127.0.0.1 は scope host なので、lo でもほかの口の eth0 のもの)
        let mc = if is_multicast(daddr) { u.borrow().mc_addr } else { 0 };
        mcast_route(netns, saddr0 | mc, oif)?;
        // 分けた NET にあるのは lo だけで、その組に入っているものはいない (外への口 (gate.rs) は、ひとりあてだけ)
        if netns != 0 {
            via = Via::Drop(crate::netlink::LO_INDEX);
        }
        let src = match (saddr0, mc) {
            (0, 0) => eth(),
            (0, m) => m,
            (s, _) => s,
        };
        (daddr, src, false)
    } else {
        via = via4(netns, daddr, oif)?;
        match via {
            Via::Drop(_) => (daddr, if saddr0 != 0 { saddr0 } else { eth() }, false),
            _ => route(netns, daddr, saddr0, oif)?,
        }
    };
    if is_broadcast(daddr) && !bcast {
        return Err(-EACCES);
    }
    // 送る入れ物を取る (Linux の sock_alloc_send_pskb: たまっているエラー、SEND の shutdown)。ためているものに
    // つなげるときは見ない (__ip_append_data は 2 つめからを alloc_skb でとる: shutdown のあとも足せて送れる)
    if pending.is_none() {
        let e = take_err(u);
        if e != 0 {
            return Err(e);
        }
        if u.borrow().shutdown & SEND != 0 {
            return Err(-EPIPE);
        }
    }
    // __ip_append_data: IP_MTU_DISCOVER が DO・PROBE・INTERFACE なら MTU (自分あては lo の 65536、ほかは eth0 の 1500) に、
    // ほかは断片にしても 65535 に入らなければ EMSGSIZE (IP_RECVERR なら SO_EE_ORIGIN_LOCAL、名前のポートはつないだ相手の)
    let already = pending.map_or(0, |p| p.2);
    let (pmtud, cport) = {
        let s = u.borrow();
        (s.pmtudisc, if s.state == St::Established { s.dport } else { 0 })
    };
    let mtu: usize = if local { 65536 } else { 1500 };
    let maxnonfrag = if pmtud < 2 || pmtud == 5 { 0xffff } else { mtu };
    if already + len + 8 > maxnonfrag - 20 {
        u.borrow_mut().pending = None;
        local_error(u, false, (daddr as u128, cport), mtu as u32);
        return Err(-EMSGSIZE);
    }
    let data = take(src, 0, len)?;
    if corkreq {
        let mut s = u.borrow_mut();
        match s.pending.as_mut() {
            Some(p) => p.0.extend_from_slice(&data),
            None => s.pending = Some((data, daddr, dport)),
        }
        return Ok(len as i64);
    }
    let data = match u.borrow_mut().pending.take() {
        Some((mut p, _, _)) => {
            p.extend_from_slice(&data);
            p
        }
        None => data,
    };
    if let Via::Drop(dev) = via {
        net::drop_sent(dev == crate::netlink::LO_INDEX, 42 + data.len());
        return Ok(len as i64);
    }
    // 分けた NET から外へ出るものも、外のファイアウォールを通る (外のポートで)
    let fw = (netns == 0 || !local) && crate::nfhook::active();
    if netns == 0 && is_multicast(daddr) {
        return mc4_send(u, &cm, &data, saddr, daddr, dport, fw, mp).map(|_| len as i64);
    }
    if !local {
        if fw {
            let (sport, my_tos, my_ttl) = {
                let s = u.borrow();
                (s.sport, s.tos, s.uc_ttl)
            };
            let sport = if netns != 0 { gate_udp(u, daddr, dport)? } else { sport };
            let t = ttl.unwrap_or(if my_ttl < 0 { 64 } else { my_ttl as u8 });
            let src = if saddr >> 24 == 127 || saddr == 0 { net::src4(daddr) } else { saddr };
            if !fw_udp(u, src, sport, daddr, dport, &data, tos.unwrap_or(my_tos), t, false)? {
                return Ok(len as i64);
            }
        }
        ext_udp_send(u, &data, daddr, dport, ttl, &cm)?;
        return Ok(len as i64);
    }
    let (sport, my_tos, my_ttl) = {
        let s = u.borrow();
        (s.sport, s.tos, s.uc_ttl)
    };
    let ttl = ttl.unwrap_or(if my_ttl < 0 { 64 } else { my_ttl as u8 });
    let tos = tos.unwrap_or(my_tos);
    let pass = !fw || fw_udp(u, saddr, sport, daddr, dport, &data, tos, ttl, true)?;
    // lo に出た (受ける側の決まりで落ちても): 送った時刻
    let ends = (saddr as u128, daddr as u128);
    tx_tstamp(u, &cm, false, ends, || udp_pkt4(u, saddr, sport, daddr, dport, &data, tos, ttl));
    if !pass {
        return Ok(len as i64);
    }
    // どの NET へ、だれからに見せて、だれに
    let (to, saddr, sport, daddr) = if let Some((client, asked)) = back.and_then(|h| h.host) {
        // この機械の外の NET へ、聞かれた番地とポートから
        let port = gate_of(netns, false, sport).map_or(sport, |h| h.borrow().num);
        (Some(0), asked, port, client)
    } else if let Some(net) = peer_net(netns, daddr) {
        // つながっているほかの NET へ: 送り元は、いつもこの NET の番地 (127.0.0.1 からのふりはできない)
        (net, crate::gate::seen_as(netns), sport, daddr)
    } else {
        (Some(netns), saddr, sport, daddr)
    };
    let iif = if let Via::Local(i) = via { i } else { iif4(to.unwrap_or(netns), daddr) };
    let found = to.and_then(|n| udp_lookup(n, saddr, sport, daddr, dport, Some(iif)));
    // 分けた NET にわたした口なら、中でそのポートに bind しているものへ
    let gate = found.as_ref().and_then(|r| r.borrow().gate);
    let (found, host, saddr, daddr, dport, iif) = if let Some((net, inner)) = gate {
        let lo = crate::netlink::LO_INDEX;
        let mine = [crate::gate::me(net).unwrap_or(LOOPBACK), LOOPBACK];
        let r = mine.iter().find_map(|&a| udp_lookup(net, crate::gate::HOST, sport, a, inner, Some(lo)).map(|r| (r, a)));
        if let Some((r, to)) = r {
            (Some(r), Some((saddr, daddr)), crate::gate::HOST, to, inner, lo)
        } else {
            (None, None, saddr, daddr, dport, iif)
        }
    } else {
        (found, None, saddr, daddr, dport, iif)
    };
    match found.map(|r| reuse_pick(r, crate::nfhook::Ends::V4(saddr, daddr), sport, dport, &data, tos, ttl, mp.0)) {
        Some(r) => {
            let ts = udp_truesize(data.len());
            let ok = {
                let mut x = r.borrow_mut();
                // 分けた NET にわたした口から: 答えてよい相手として覚える
                if host.is_some() {
                    hear(&mut x, (saddr, sport), host);
                }
                let keep = udp_filter(&x, crate::nfhook::Ends::V4(saddr, daddr), sport, dport, &data, tos, ttl, Rx::Lo, mp.0);
                let full = x.rmem + ts > x.rcvbuf && x.rmem != 0;
                if let Some(k) = keep.filter(|_| !full) {
                    let mut data = data;
                    data.truncate(k);
                    x.rmem += ts;
                    let tstamp = rx_time(&x);
                    let (mark, prio) = mp;
                    x.dq.push_back(Dgram { data, from: (saddr, sport), to: daddr, v6: None, tos, ttl, truesize: ts, ifindex: iif as u32, tstamp, mark, prio });
                    true
                } else {
                    false
                }
            };
            if ok {
                notify(&r);
                wake_async(&r, crate::fasync::POLL_IN);
            }
        }
        // だれもいない: ICMP の port unreachable が返る (Linux の __udp4_lib_err)。connect した相手そのものか、
        // IP_RECVERR なら、エラーを覚える。ファイアウォールがあれば、その ICMP も lo の決まりを通る
        None => {
            if fw {
                let pkt = crate::nfhook::udp(saddr, sport, daddr, dport, &data, tos, ttl, 0, true);
                if let Some(mut icmp) = crate::nfhook::kernel_unreach(&pkt, 3)
                    && matches!(crate::nfhook::lo(&mut icmp, None, 0, 0), crate::nfhook::Path::Pass)
                {
                    icmp_unreach(u, &data, daddr, dport, saddr);
                }
            } else {
                icmp_unreach(u, &data, daddr, dport, saddr);
            }
        }
    }
    Ok(len as i64)
}

/// ICMP の port unreachable を受けた (Linux の __udp4_lib_err と ip_icmp_error)
fn icmp_unreach(u: &InetRef, data: &[u8], daddr: u32, dport: u16, saddr: u32) {
    unreach_udp(u, data, daddr, dport, saddr, 3, daddr, 1);
}

/// 自分あての ICMP のエラー (IP の頭から) の型、code、info と、中の IP の頭から (icmp_unreach と icmp_socket_deliver:
/// 中の IP の頭と 8 バイトのないもの、code が 15 をこえる到達不能、断片の組みたての時間切れ、ほかの型は捨てる。info は
/// frag needed の MTU と parameter problem の場所)
pub fn icmp4_parse(ip: &[u8]) -> Option<(u8, u8, u32, &[u8])> {
    let ihl = (*ip.first()? & 15) as usize * 4;
    let tot = (u16::from_be_bytes([*ip.get(2)?, *ip.get(3)?]) as usize).min(ip.len());
    let icmp = ip.get(ihl..tot)?;
    let iihl = icmp.get(8).map_or(0, |b| (b & 15) as usize * 4);
    if iihl < 20 || icmp.len() < 8 + iihl + 8 {
        return None;
    }
    let (typ, code) = (icmp[0], icmp[1]);
    let info = match (typ, code) {
        (3, 4) => u16::from_be_bytes([icmp[6], icmp[7]]) as u32,
        (3, c) if c > 15 => return None,
        (12, _) => icmp[4] as u32,
        (11, 1) => return None,
        (3 | 4 | 11, _) => 0,
        _ => return None,
    };
    Some((typ, code, info, &icmp[8..]))
}

/// 自分あての ICMP のエラー (IP の頭から。eth0 と lo で受けたもの) を、中のもとのパケットを送ったソケットに
/// (icmp_socket_deliver): UDP (__udp4_lib_err: さがすのは中のあて先と送り元と、受けた口) と、つなぐ途中の TCP (tcp_v4_err:
/// 中の番号が、まだ ACK のないものでなければ見ない)。TCP の frag needed は見ない (MSS は smoltcp が変えられない)。分けた NET の中の
/// ものが外と話しているポートなら、その中のソケットに
pub fn icmp4_sock(ip: &[u8], ifindex: u32) {
    let Some((typ, code, info, inner)) = icmp4_parse(ip) else { return };
    let ihl = (inner[0] & 15) as usize * 4;
    let be32 = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let (sa, da) = (be32(&inner[12..16]), be32(&inner[16..20]));
    let sp = u16::from_be_bytes([inner[ihl], inner[ihl + 1]]);
    let dp = u16::from_be_bytes([inner[ihl + 2], inner[ihl + 3]]);
    if inner[9] == 6 {
        let errno = match (typ, code) {
            (3, 4) | (4, _) => return,
            (3, c) => crate::nfhook::icmp_errno(c).0,
            (12, _) => EPROTO,
            _ => 113, // EHOSTUNREACH
        };
        let hit = |s: &Inet| s.net == 0 && s.tcp && !s.v6 && s.sport == sp && s.saddr == sa && s.daddr == da && s.dport == dp;
        let boxed = out_sock(true, sp).filter(|u| u.borrow().ext.and_then(|h| tcp_sock(h).remote_endpoint()) == Some(IpEndpoint::new(IpAddress::Ipv4(ipv4(da)), dp)));
        if let Some(u) = boxed.or_else(|| all().iter().filter_map(|w| w.upgrade()).find(|u| u.try_borrow().is_ok_and(|s| hit(&s))))
            && tcp_err_seq(&u, be32(&inner[ihl + 4..]))
        {
            tcp_icmp(&u, errno);
        }
        return;
    }
    if inner[9] != 17 {
        return;
    }
    let mut found = udp_lookup(0, da, dp, sa, sp, Some(ifindex as i32)).or_else(|| out_sock(false, sp));
    // 分けた NET にわたした口からの答えなら、中でそのポートに bind しているものに
    let gate = found.as_ref().and_then(|u| u.try_borrow().ok()?.gate);
    if let Some((net, inner)) = gate {
        let mine = [sa, crate::gate::me(net).unwrap_or(LOOPBACK), LOOPBACK];
        found = mine.iter().find_map(|&a| udp_lookup(net, da, dp, a, inner, Some(crate::netlink::LO_INDEX)));
    }
    let Some(u) = found.filter(|u| u.try_borrow_mut().is_ok()) else { return };
    // (中のものが bind している番地は、外の送り元とはちがう)
    let sa = { let s = u.borrow(); if s.net != 0 { s.rcv_saddr } else { sa } };
    let e = IcmpErr {
        v6: false,
        ping: false,
        typ,
        code,
        info,
        to: da as u128,
        offender: be32(&ip[12..16]) as u128,
        local: be32(&ip[16..20]) as u128,
        ifindex,
        data: &inner[ihl + 8..],
    };
    icmp_err_udp(&u, &e, sa, dp);
}

/// raw と ping のソケット (socket.rs の icmp_err と icmp6_err) と UDP (icmp4_sock) が受けた ICMP / ICMPv6 のエラー: ping
/// は ping のソケット (ほかは raw)、to は送ったもののあて先、offender は ICMP を送ってきた番地、local と ifindex はそれ
/// を受けた番地と口、info は frag needed と packet too big の MTU、data は送ったものの IP の頭のうしろ
pub struct IcmpErr<'a> {
    pub v6: bool,
    pub ping: bool,
    pub typ: u8,
    pub code: u8,
    pub info: u32,
    pub to: u128,
    pub offender: u128,
    pub local: u128,
    pub ifindex: u32,
    pub data: &'a [u8],
}

/// ICMP のエラーを raw と ping のソケット (mc_holder の u) に (ping_err、raw_err と rawv6_err)。errno は
/// icmp_err_convert と icmpv6_err_convert から: frag needed は EMSGSIZE で IP_MTU_DISCOVER が DONT でなければ致命
/// (ping は DONT なら知らせない)、packet too big は raw で IPV6_MTU_DISCOVER が DO なら致命 (ping6 は致命でない)、
/// source quench は ping だけ (EREMOTEIO)。
/// IP_RECVERR / IPV6_RECVERR ならエラーの行列に入れて sk_err に、でなければ致命のもので connect したものだけ sk_err に
pub fn sk_icmp_err(u: &InetRef, e: &IcmpErr, connected: bool) {
    let (errno, hard) = {
        let s = u.borrow();
        match (e.v6, e.typ, e.code) {
            (false, 3, 4) if e.ping && s.pmtudisc == 0 => return,
            (false, 3, 4) => (EMSGSIZE, s.pmtudisc != 0),
            (false, 3, c) => crate::nfhook::icmp_errno(c),
            (false, 4, _) if !e.ping => return,
            (false, 4, _) => (121, false), // EREMOTEIO
            (false, 12, _) => (EPROTO, true),
            (false, ..) => (113, false), // EHOSTUNREACH
            // ping6 は icmpv6_err_convert のまま (hard でない)、raw は IPV6_PMTUDISC_DO なら hard
            (true, 2, _) => (EMSGSIZE, !e.ping && s.pmtudisc6 == 2),
            (true, t, c) => icmp6_err(t, c).unwrap_or((EPROTO, false)),
        }
    };
    let mut s = u.borrow_mut();
    let recverr = if e.v6 { s.recverr6 } else { s.recverr };
    if !recverr && !(hard && connected) {
        return;
    }
    if recverr {
        s.err_push(ErrMsg {
            data: e.data.to_vec(),
            errno: errno as u32,
            v6: e.v6,
            typ: e.typ,
            code: e.code,
            info: e.info,
            to: (e.to, 0),
            offender: e.offender,
            ifindex: e.ifindex,
            local: e.local,
            origin: if e.v6 { 3 } else { 2 },
            ..Default::default()
        });
    }
    s.err = -errno;
    drop(s);
    notify(u);
}

/// ICMP の到達不能 (code) を受けた UDP (lo の閉じたポートとファイアウォールが返すもの。data は送ったもので、ICMP に
/// のるのは 576 バイトまで: IP と ICMP の頭、送ったものの IP と UDP の頭をのぞいた中身)。offender は ICMP を送ってきた
/// アドレス
#[allow(clippy::too_many_arguments)]
fn unreach_udp(u: &InetRef, data: &[u8], daddr: u32, dport: u16, saddr: u32, code: u8, offender: u32, ifindex: u32) {
    let keep = data.len().min(576 - 20 - 8 - 20 - 8);
    let e = IcmpErr {
        v6: false,
        ping: false,
        typ: 3,
        code,
        info: 0,
        to: daddr as u128,
        offender: offender as u128,
        local: saddr as u128,
        ifindex,
        data: &data[..keep],
    };
    icmp_err_udp(u, &e, saddr, dport);
}

/// ICMP のエラーを受けた UDP (Linux の __udp4_lib_err と ip_icmp_error)。errno は到達不能が icmp_err_convert (frag
/// needed は EMSGSIZE で致命、IP_MTU_DISCOVER が DONT なら知らせない)、parameter problem が EPROTO (致命)、時間切れが
/// EHOSTUNREACH で、source quench は知らせない。IP_RECVERR ならいつも、でなければ致命のもので connect したものだけ、
/// エラーを覚える。saddr と dport は送ったものの送り元とあて先のポート
fn icmp_err_udp(u: &InetRef, e: &IcmpErr, saddr: u32, dport: u16) {
    let errno = {
        let s = u.borrow();
        let (errno, fatal) = match (e.typ, e.code) {
            (3, 4) if s.pmtudisc == 0 => return,
            (3, 4) => (EMSGSIZE, true),
            (3, c) => crate::nfhook::icmp_errno(c),
            (4 | 5, _) => return,
            (12, _) => (EPROTO, true),
            _ => (113, false), // EHOSTUNREACH
        };
        // 自分あてか (送り元と相手で、このソケットが受けるものか)
        let mine = s.rcv_saddr == 0 || s.rcv_saddr == saddr;
        let daddr = e.to as u32;
        let peer_ok = s.daddr == 0 || (s.daddr == daddr && (s.dport == 0 || s.dport == dport));
        if !(mine && peer_ok && (s.recverr || (fatal && s.state == St::Established))) {
            return;
        }
        errno
    };
    {
        let mut s = u.borrow_mut();
        if s.recverr {
            s.err_push(ErrMsg {
                data: e.data.to_vec(),
                errno: errno as u32,
                typ: e.typ,
                code: e.code,
                info: e.info,
                to: (e.to, dport),
                offender: e.offender,
                ifindex: e.ifindex,
                local: e.local,
                origin: 2,
                ..Default::default()
            });
        }
        s.err = -errno;
    }
    notify(u);
}

/// UDP のデータグラムを決まりに通す (中どうしは lo の 4 つ、外へは eth0 の LOCAL_OUT と POST_ROUTING)。Err は出す側で
/// 落ちた (sendmsg は EPERM)、Ok(false) は受ける側で落ちた (sendmsg はうまくいったことに)。返すもの (reject の ICMP) は
/// 送ったソケットに
#[allow(clippy::too_many_arguments)]
fn fw_udp(u: &InetRef, saddr: u32, sport: u16, daddr: u32, dport: u16, data: &[u8], tos: u8, ttl: u8, local: bool) -> Result<bool, i64> {
    use crate::nfhook;
    let (sk, prio) = {
        let s = u.borrow();
        (Some((s.uid, s.gid)), s.priority)
    };
    let mut pkt = udp_pkt4(u, saddr, sport, daddr, dport, data, tos, ttl);
    let path = if local { nfhook::lo(&mut pkt, sk, 0, prio) } else { nfhook::out_eth(&mut pkt, sk, 0, prio) };
    let (reply, out, why) = match path {
        nfhook::Path::Pass => return Ok(true),
        nfhook::Path::Out(r, w) => (r, true, w),
        nfhook::Path::In(r, w) => (r, false, w),
    };
    if let Some(r) = reply
        && let Some((3, code)) = nfhook::icmp_of(&r)
    {
        let offender = u32::from_be_bytes([r[12], r[13], r[14], r[15]]);
        unreach_udp(u, data, daddr, dport, saddr, code, offender, 1);
    }
    if out {
        crate::why::firewall(&why.text());
        return Err(-EPERM);
    }
    Ok(false)
}

/// Linux が流す UDP のデータグラム (IP の頭から。DF は IP_MTU_DISCOVER が DONT でなければ、id は DF で connect して
/// いなければ 0)
#[allow(clippy::too_many_arguments)]
fn udp_pkt4(u: &InetRef, saddr: u32, sport: u16, daddr: u32, dport: u16, data: &[u8], tos: u8, ttl: u8) -> Vec<u8> {
    let (df, connected) = {
        let s = u.borrow();
        (s.pmtudisc != 0, s.state == St::Established)
    };
    let id = if df && !connected { 0 } else { crate::rand::u32() as u16 };
    crate::nfhook::udp(saddr, sport, daddr, dport, data, tos, ttl, id, df)
}

/// AF_INET6 のソケットに見せる番地 (IPv4 のものは v4 を写した ::ffff:a.b.c.d)
fn err_addr6(m: &ErrMsg, a: u128) -> u128 {
    if m.v6 { a } else { mapped(a as u32) }
}

/// IP_RECVERR / IPV6_RECVERR の付帯データ (struct sock_extended_err と、知らせてきた番地の sockaddr_in か sockaddr_in6)
fn exterr(m: &ErrMsg, fam6: bool, show: bool) -> Vec<u8> {
    let mut b = Vec::with_capacity(44);
    b.extend_from_slice(&m.errno.to_le_bytes());
    // ee_origin、ee_type、ee_code、ee_pad、ee_info (packet too big の MTU、時刻の種類)、ee_data (時刻の番号)
    b.extend_from_slice(&[m.origin, m.typ, m.code, 0]);
    b.extend_from_slice(&m.info.to_le_bytes());
    b.extend_from_slice(&m.ee_data.to_le_bytes());
    // SO_EE_ORIGIN_LOCAL は知らせてきた番地がない (AF_UNSPEC)。送った時刻は付帯データを出すときだけ送り元
    if !show {
        b.resize(b.len() + if fam6 { 28 } else { 16 }, 0);
    } else if fam6 {
        b.extend_from_slice(&sockaddr6(err_addr6(m, m.offender), 0));
    } else {
        b.extend_from_slice(&sockaddr(m.offender as u32, 0));
    }
    b
}

/// MSG_ERRQUEUE (Linux の ip_recv_error と ipv6_recv_error): なければ EAGAIN。名前は送ったあて先、付帯データは
/// IP_PKTINFO / IPV6_PKTINFO (その ICMP を受けた口と番地。たのんでいれば) と IP_RECVERR / IPV6_RECVERR。読んだら
/// sk_err を次のものの errno に
pub fn recv_error(u: &InetRef, len: usize) -> Result<Recv, i64> {
    let mut s = u.borrow_mut();
    let Some(m) = s.errq.pop_front() else { return Err(-EAGAIN) };
    let mut r = Recv::new();
    let n = m.data.len().min(len);
    if n < m.data.len() {
        r.flags |= MSG_TRUNC as u32;
    }
    r.data = m.data[..n].to_vec();
    r.ret = n;
    r.flags |= MSG_ERRQUEUE as u32;
    let local = m.origin == EE_ORIGIN_LOCAL;
    let ts = m.origin == EE_ORIGIN_TIMESTAMPING;
    // 送った時刻と MSG_ZEROCOPY の知らせは名前がない (serr->port が 0)
    let noname = ts || m.origin == EE_ORIGIN_ZEROCOPY;
    // 送った時刻 (sock_recv_timestamp): SO_TIMESTAMP* と SCM_TIMESTAMPING
    if ts {
        crate::socket::err_tstamp_cmsgs(&s.sk, m.tstamp, &mut r.cmsgs);
    }
    // 付帯データの口と、知らせてきた番地 (ipv4_datagram_support_cmsg と ip6_datagram_support_cmsg): ICMP のものは
    // いつも、送った時刻は中身があるとき (口がある。IPv4 のソケットは SOF_TIMESTAMPING_OPT_CMSG も)
    let show = match m.origin {
        EE_ORIGIN_LOCAL | EE_ORIGIN_ZEROCOPY => false,
        EE_ORIGIN_TIMESTAMPING => m.ifindex != 0 && (s.family == AF_INET6 || s.sk.tsflags & TS_OPT_CMSG != 0),
        _ => true,
    };
    if s.family == AF_INET6 {
        let mut name = sockaddr6(err_addr6(&m, m.to.0), m.to.1);
        if local {
            // ipv6_recv_error の scope は受けた口から (送るときのものは 0)
            name[24..28].fill(0);
        }
        if !noname {
            r.from = Some(name.to_vec());
        }
        if s.rx_pktinfo6 && show {
            let mut b = Vec::with_capacity(20);
            b.extend_from_slice(&err_addr6(&m, m.local).to_be_bytes());
            b.extend_from_slice(&m.ifindex.to_le_bytes());
            r.cmsgs.push((41, 50, b));
        }
        r.cmsgs.push((41, 25, exterr(&m, true, show)));
    } else {
        if !noname {
            r.from = Some(sockaddr(m.to.0 as u32, m.to.1).to_vec());
        }
        if s.pktinfo && show {
            // in_pktinfo: 口、ipi_spec_dst (ICMP のものは 0、送った時刻は送り元)、そのあて先
            let spec = if ts { m.offender as u32 } else { 0 };
            let mut b = Vec::with_capacity(12);
            b.extend_from_slice(&m.ifindex.to_le_bytes());
            b.extend_from_slice(&spec.to_be_bytes());
            b.extend_from_slice(&(m.local as u32).to_be_bytes());
            r.cmsgs.push((0, 8, b));
        }
        r.cmsgs.push((0, 11, exterr(&m, false, show)));
    }
    // sock_dequeue_err_skb: 次が ICMP のものならその errno を sk_err に、ICMP のものを読んで次がなければ 0 に (送るときの
    // エラーと送った時刻は sk_err を変えない)
    let icmp = |o: u8| o == 2 || o == 3;
    let icmp_next = s.errq.front().is_some_and(|x| icmp(x.origin));
    if icmp_next {
        s.err = -(s.errq.front().unwrap().errno as i64);
    } else if icmp(m.origin) {
        s.err = 0;
    }
    Ok(r)
}

/// SOF_TIMESTAMPING の送るときの印 (include/uapi/linux/net_tstamp.h。SOF_TIMESTAMPING_TX_RECORD_MASK は HARDWARE、
/// SOFTWARE、SCHED、ACK、COMPLETION)
const TS_TX_HARDWARE: u32 = 1 << 0;
const TS_TX_SOFTWARE: u32 = 1 << 1;
const TS_OPT_ID: u32 = 1 << 7;
const TS_TX_SCHED: u32 = 1 << 8;
const TS_TX_ACK: u32 = 1 << 9;
const TS_OPT_ID_TCP: u32 = 1 << 16;
const TS_OPT_CMSG: u32 = 1 << 10;
const TS_OPT_TSONLY: u32 = 1 << 11;
const TS_TX_COMPLETION: u32 = 1 << 18;
const TS_TX_RECORD_MASK: u32 = 0x40303;

/// 送るものに時刻をたのむか (Linux の sock_tx_timestamp と __ip_append_data の tskey): 送る印 (付帯データの
/// SO_TIMESTAMPING があればソケットのものにかえて) と番号 (OPT_ID なら時刻をたのんだ送りごとに 1 つ進む数。
/// SCM_TS_OPT_ID があればその値で、数は進めない)。lo と eth0 のドライバに機械の時刻 (TX_HARDWARE) と送り終えた時刻
/// (TX_COMPLETION) はないので、TX_SCHED も TX_SOFTWARE もなければ None (番号は進む)
fn tx_want(u: &InetRef, cm: &Cm) -> Option<(u32, u32)> {
    let flags = u.borrow().sk.tsflags;
    let tx = cm.ts_tx.unwrap_or(flags & TS_TX_RECORD_MASK);
    if tx & (TS_TX_HARDWARE | TS_TX_SOFTWARE | TS_TX_SCHED | TS_TX_COMPLETION) == 0 {
        return None;
    }
    let key = match (flags & TS_OPT_ID != 0, cm.ts_id) {
        (false, _) => 0,
        (true, Some(k)) => k,
        (true, None) => {
            let mut s = u.borrow_mut();
            let k = s.sk.tskey;
            s.sk.tskey = k.wrapping_add(1);
            k
        }
    };
    (tx & (TS_TX_SOFTWARE | TS_TX_SCHED) != 0).then_some((tx, key))
}

/// raw と ping のソケット (mc_holder の u) の送るときの時刻 (付帯データなし)。sk はソケットの SOL_SOCKET の値: 進めた
/// 番号を写しもどす
pub fn raw_tx_want(u: &InetRef, sk: &mut crate::socket::SkOpts) -> Option<(u32, u32)> {
    let w = tx_want(u, &Cm::default());
    sk.tskey = u.borrow().sk.tskey;
    w
}

/// 口 dev に出したものの時刻をエラーの行列に (__skb_tstamp_tx): TX_SCHED なら SCM_TSTAMP_SCHED (__dev_queue_xmit)、
/// TX_SOFTWARE なら SCM_TSTAMP_SND (ドライバの skb_tx_timestamp)。中身は出したフレームの MAC の頭からの写し (OPT_TSONLY
/// ならなし。口もなし)。ends は送り元とあて先。入れ物 (rcvbuf) があふれたら捨てる (sock_queue_err_skb)
fn tx_push(u: &InetRef, (tx, key): (u32, u32), v6: bool, ends: (u128, u128), dev: u32, frame: impl FnOnce() -> Vec<u8>) {
    let tsonly = u.borrow().sk.tsflags & TS_OPT_TSONLY != 0;
    let data = if tsonly { Vec::new() } else { frame() };
    let now = crate::timer::epoch_ns();
    {
        let mut s = u.borrow_mut();
        for (bit, info) in [(TS_TX_SCHED, 1), (TS_TX_SOFTWARE, 0)] {
            if tx & bit == 0 {
                continue;
            }
            s.err_push(ErrMsg {
                data: data.clone(),
                errno: 42, // ENOMSG
                v6,
                info,
                ee_data: key,
                to: (ends.1, 0),
                offender: ends.0,
                ifindex: if tsonly { 0 } else { dev },
                local: ends.1,
                origin: EE_ORIGIN_TIMESTAMPING,
                tstamp: now,
                ..Default::default()
            });
        }
    }
    notify(u);
}

/// lo に流したものの時刻 (loopback_xmit の skb_tx_timestamp): フレームは 0 の MAC の頭に pkt (IP の頭からのもの)
fn tx_tstamp(u: &InetRef, cm: &Cm, v6: bool, ends: (u128, u128), pkt: impl FnOnce() -> Vec<u8>) {
    let Some(w) = tx_want(u, cm) else { return };
    tx_push(u, w, v6, ends, crate::netlink::LO_INDEX as u32, || {
        let ip = pkt();
        let mut f = Vec::with_capacity(14 + ip.len());
        f.extend_from_slice(&[0u8; 12]);
        f.extend_from_slice(&(if v6 { 0x86ddu16 } else { 0x0800 }).to_be_bytes());
        f.extend_from_slice(&ip);
        f
    });
}

/// 出るのを待っている送った時刻 (smoltcp に渡したもの: eth0 への UDP と、raw と ping。ARP や近所さがしを待つことも
/// ある): 出たフレームを net.rs の Tx が写して、poll のあとで tx_ts_frame に。近所さがしがしくじって捨てられたものは
/// 5 秒で忘れる。proto は IP のプロトコル、sport は UDP の送り元のポートか ping の echo の id (None は raw: どれでも)
struct TxWait {
    sock: W,
    want: (u32, u32),
    v6: bool,
    proto: u8,
    sport: Option<u16>,
    dst: u128,
    dport: u16,
    at: u64,
}

static TX_WAIT: Bkl<VecDeque<TxWait>> = Bkl::new(VecDeque::new());

fn tx_wait(u: &InetRef, want: Option<(u32, u32)>, v6: bool, dst: u128, dport: u16) {
    let sport = u.borrow().sport;
    tx_wait_for(u, want, (v6, 17, Some(sport)), (dst, dport));
}

/// raw と ping のソケットの送ったもの (mc_holder の u のエラーの行列に): proto は ICMP (1)、IGMP (2) か ICMPv6 (58)、
/// id は ping の echo の id (raw は None)
pub fn raw_tx_wait(u: &InetRef, want: Option<(u32, u32)>, v6: bool, (proto, id): (u8, Option<u16>), dst: u128) {
    tx_wait_for(u, want, (v6, proto, id), (dst, 0));
}

fn tx_wait_for(u: &InetRef, want: Option<(u32, u32)>, (v6, proto, sport): (bool, u8, Option<u16>), (dst, dport): (u128, u16)) {
    let Some(want) = want else { return };
    let at = net::now().total_millis() as u64;
    let w = TxWait {
        sock: Rc::downgrade(u),
        want,
        v6,
        proto,
        sport,
        dst,
        dport,
        at,
    };
    TX_WAIT.get().push_back(w);
    net::TXTS_WAIT.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// net.rs が出したフレーム f (MAC の頭から。断片ならはじめのもの。lo は自分あてのもの) が時刻を待っているものなら、
/// そのソケットのエラーの行列に (口は lo か eth0、送り元とあて先はフレームの IP の頭のもの。lo の MAC の頭は 0)
pub fn tx_ts_frame(f: &[u8], lo: bool) {
    if !lo {
        tcp_ts_frame(f);
    }
    let now = net::now().total_millis() as u64;
    let q = TX_WAIT.get();
    q.retain(|w| w.sock.strong_count() > 0 && now.saturating_sub(w.at) < 5000);
    let hit = match frame_ends(f) {
        Some((v6, proto, src, sport, dst, dport)) => {
            let same = |w: &TxWait| (w.v6, w.proto, w.dst, w.dport) == (v6, proto, dst, dport) && w.sport.is_none_or(|p| p == sport);
            let i = q.iter().position(same);
            i.and_then(|i| q.remove(i)).map(|w| (w, src, dst))
        }
        None => None,
    };
    if q.is_empty() && TCP_TS.get().is_empty() {
        net::TXTS_WAIT.store(false, core::sync::atomic::Ordering::Relaxed);
    }
    let Some((w, src, dst)) = hit else { return };
    let dev = if lo { crate::netlink::LO_INDEX } else { crate::netlink::ETH_INDEX } as u32;
    let frame = || {
        let mut v = f.to_vec();
        if lo {
            v[..12].fill(0);
        }
        v
    };
    if let Some(u) = w.sock.upgrade() {
        tx_push(&u, w.want, w.v6, (src, dst), dev, frame);
    }
}

/// UDP と ICMP / ICMPv6 のフレーム (MAC の頭から) の (IPv6 か, プロトコル, 送り元, そのポート, あて先, そのポート)。
/// ICMP のポートは echo の要求なら (id, 0)、ほかは (0, 0)。IPv4 は断片のはじめのものだけ
fn frame_ends(f: &[u8]) -> Option<(bool, u8, u128, u16, u128, u16)> {
    let ip = f.get(14..)?;
    let ports = |proto: u8, at: usize, echo: u8| {
        let p = ip.get(at..at + 8)?;
        let id = if p[0] == echo { u16::from_be_bytes([p[4], p[5]]) } else { 0 };
        let udp = (u16::from_be_bytes([p[0], p[1]]), u16::from_be_bytes([p[2], p[3]]));
        Some(if proto == 17 { udp } else { (id, 0) })
    };
    match u16::from_be_bytes([f[12], f[13]]) {
        0x0800 if ip.len() >= 20 && matches!(ip[9], 1 | 2 | 17) && u16::from_be_bytes([ip[6], ip[7]]) & 0x1fff == 0 => {
            let (sp, dp) = ports(ip[9], (ip[0] & 15) as usize * 4, 8)?;
            let a = |at: usize| u32::from_be_bytes(ip[at..at + 4].try_into().unwrap()) as u128;
            Some((false, ip[9], a(12), sp, a(16), dp))
        }
        0x86dd if ip.len() >= 40 => {
            let (thoff, proto, _) = crate::nfhook::v6_l4(ip)?;
            if !matches!(proto, 17 | 58) {
                return None;
            }
            let (sp, dp) = ports(proto, thoff, 128)?;
            let a = |at: usize| u128::from_be_bytes(ip[at..at + 16].try_into().unwrap());
            Some((true, proto, a(8), sp, a(24), dp))
        }
        _ => None,
    }
}

/// TCP の送るときの時刻をエラーの行列へ (__skb_tstamp_tx と __skb_complete_tx_timestamp): 番号は OPT_ID なら最後のバイ
/// トの数えから OPT_ID をつけたときのもの (sk_tskey) を引いたもの。SCHED と SND は lo に流したもの (eth0 なら出したも
/// の) の MAC の頭からの写し (口 dev は lo か eth0)、ACK は中身だけ (口なし: dev 0)。OPT_TSONLY なら中身も口もなし
fn tcp_ts_push(u: &InetRef, info: u32, end: u32, data: Vec<u8>, dev: u32) {
    let mut s = u.borrow_mut();
    let flags = s.sk.tsflags;
    let tsonly = flags & TS_OPT_TSONLY != 0;
    let id = flags & TS_OPT_ID != 0;
    let key = if id { end.wrapping_sub(1).wrapping_sub(s.sk.tskey) } else { 0 };
    let data = if tsonly { Vec::new() } else { data };
    let (src, dst) = match ends(&s, false) {
        crate::nfhook::Ends::V4(a, b) => (a as u128, b as u128),
        crate::nfhook::Ends::V6(a, b) => (a, b),
    };
    let v6 = s.v6;
    s.err_push(ErrMsg {
        data,
        errno: 42, // ENOMSG
        v6,
        info,
        ee_data: key,
        to: (dst, 0),
        offender: src,
        ifindex: if tsonly { 0 } else { dev },
        local: dst,
        origin: EE_ORIGIN_TIMESTAMPING,
        tstamp: crate::timer::epoch_ns(),
        ..Default::default()
    });
}

/// TCP の data を lo に流した (deliver。data が空なら数えずに、送り終わったものだけを見る): 最後のバイトまで
/// 流した送りの SCHED (__dev_queue_xmit) と SND (loopback_xmit)。中身はそのバイトをふくむ segment (MSS ずつ)
fn tx_ts_sent(u: &InetRef, data: &[u8], urg: bool) {
    let (start, txd, mss) = {
        let mut s = u.borrow_mut();
        let start = s.txd;
        s.txd = start.wrapping_add(data.len() as u32);
        if s.tx_ts.is_empty() {
            return;
        }
        (start, s.txd, (s.mss_cache.max(536) as usize).min(65483))
    };
    // seq のバイトをふくむ segment (data の中になければ、前に流した最後のもの)
    let seg_of = |seq: u32| -> Vec<u8> {
        let off = seq.wrapping_sub(start) as usize;
        if off < data.len() {
            let at = off / mss * mss;
            data[at..(at + mss).min(data.len())].to_vec()
        } else {
            u.borrow().last_seg.clone()
        }
    };
    loop {
        let next = {
            let s = u.borrow();
            s.tx_ts.iter().position(|t| !t.sent && !after(t.end, txd)).map(|i| (i, s.tx_ts[i].end, s.tx_ts[i].tx))
        };
        let Some((i, end, tx)) = next else { break };
        let seg = seg_of(end.wrapping_sub(1));
        if tx & (TS_TX_SCHED | TS_TX_SOFTWARE) != 0 {
            let frame = {
                let s = u.borrow();
                let peer = upgrade(&s.peer);
                let ip = data_pkt(&s, peer.as_ref(), s.ct_seq, &seg, urg);
                let mut f = Vec::with_capacity(14 + ip.len());
                f.extend_from_slice(&[0u8; 12]);
                f.extend_from_slice(&(if s.v6 { 0x86ddu16 } else { 0x0800 }).to_be_bytes());
                f.extend_from_slice(&ip);
                f
            };
            for (bit, info) in [(TS_TX_SCHED, 1), (TS_TX_SOFTWARE, 0)] {
                if tx & bit != 0 {
                    tcp_ts_push(u, info, end, frame.clone(), crate::netlink::LO_INDEX as u32);
                }
            }
        }
        let mut s = u.borrow_mut();
        s.tx_ts[i].sent = true;
        if tx & TS_TX_ACK != 0 {
            s.tx_ts[i].seg = seg;
        }
    }
    if !data.is_empty() {
        let at = (data.len() - 1) / mss * mss;
        u.borrow_mut().last_seg = data[at..].to_vec();
    }
    notify(u);
}

/// 相手が受けた (deliver_now。eth0 のものは poll のあとの ext_ts_poll): una まで受けた送りの ACK (tcp_ack_tstamp) を
/// 出して、行列から外す (eth0 のものは、出たフレームを見のがしたものも)
fn tx_ts_acked(u: &InetRef) {
    let mut any = false;
    loop {
        let done = {
            let mut s = u.borrow_mut();
            let una = s.una;
            let ext = s.ext.is_some();
            match s.tx_ts.front() {
                Some(t) if (t.sent || ext) && !after(t.end, una) => s.tx_ts.pop_front(),
                _ => None,
            }
        };
        let Some(t) = done else { break };
        if t.tx & TS_TX_ACK != 0 {
            tcp_ts_push(u, 2, t.end, t.seg, 0);
            any = true;
        }
    }
    if u.borrow().tx_ts.is_empty() {
        u.borrow_mut().last_seg = Vec::new();
    }
    if any {
        notify(u);
    }
}

/// UDP の recvmsg (Linux の udp_recvmsg と __skb_recv_udp): たまっているエラーが先、はじめのデータグラム (MSG_PEEK
/// と SO_PEEK_OFF)、入れ物より大きければ MSG_TRUNC (返す数は、MSG_TRUNC を渡せばデータグラムの長さ)
fn udp_recv(u: &InetRef, len: usize, flags: u64, nonblock: bool) -> Result<Recv, i64> {
    let _p = crate::prof::span("inet:udp_recv");
    if flags & MSG_ERRQUEUE != 0 {
        return recv_error(u, len);
    }
    // IPV6_RECVPATHMTU のもの (ipv6_recv_rxpmtu): 中身は 0 バイト、名前はあて先 (port 0)、付帯データ IPV6_PATHMTU
    {
        let mut s = u.borrow_mut();
        if s.rxpmtu_on
            && let Some((addr, scope, mtu)) = s.rxpmtu.take()
        {
            let mut name = [0u8; 28];
            name[..2].copy_from_slice(&AF_INET6.to_le_bytes());
            name[8..24].copy_from_slice(&addr.to_be_bytes());
            name[24..28].copy_from_slice(&scope.to_le_bytes());
            let mut info = name.to_vec();
            info.extend_from_slice(&mtu.to_le_bytes());
            let mut r = Recv::new();
            r.from = Some(name.to_vec());
            r.cmsgs.push((41, 61, info));
            return Ok(r);
        }
    }
    let peek = flags & MSG_PEEK != 0;
    let mut end = None;
    loop {
        ext_udp_pull(u);
        let mut s = u.borrow_mut();
        if s.err != 0 {
            let e = s.err;
            s.err = 0;
            return Err(e);
        }
        // SO_PEEK_OFF: MSG_PEEK はその先から (いくつものデータグラムをまたぐ)
        let mut off = if peek && s.peek_off >= 0 { s.peek_off as usize } else { 0 };
        let mut idx = None;
        for (i, d) in s.dq.iter().enumerate() {
            if peek && off > 0 && off >= d.data.len() {
                off -= d.data.len();
                continue;
            }
            idx = Some(i);
            break;
        }
        if let Some(i) = idx {
            let (pktinfo, recvtos, recvttl) = (s.pktinfo, s.recvtos, s.recvttl);
            let d = &s.dq[i];
            let ulen = d.data.len();
            let mut r = Recv::new();
            let copied = len.min(ulen.saturating_sub(off));
            if copied < ulen - off.min(ulen) {
                r.flags |= MSG_TRUNC as u32;
            }
            r.data = d.data[off..off + copied].to_vec();
            r.from = Some(if s.family == AF_INET6 {
                sockaddr6(d.v6.map_or(mapped(d.from.0), |v| v.0), d.from.1).to_vec()
            } else {
                sockaddr(d.from.0, d.from.1).to_vec()
            });
            let (rx6, rxhl, rxtc) = (s.rx_pktinfo6, s.rx_hoplimit, s.rx_tclass);
            let (pktinfo, recvtos, recvttl) = if d.v6.is_some() { (false, false, false) } else { (pktinfo, recvtos, recvttl) };
            // SOL_SOCKET のもの (sock_recv_cmsgs) が先
            crate::socket::rx_cmsgs(&s.sk, d.tstamp, Some(d.mark), Some(d.prio), &mut r.cmsgs);
            if pktinfo {
                // ipi_spec_dst (fib_compute_spec_dst): マルチキャストは送り元への道の prefsrc (eth0 の番地)
                let spec = if is_multicast(d.to) { net::src4(d.from.0) } else { d.to };
                let mut b = Vec::with_capacity(12);
                b.extend_from_slice(&d.ifindex.to_le_bytes());
                b.extend_from_slice(&spec.to_be_bytes());
                b.extend_from_slice(&d.to.to_be_bytes());
                r.cmsgs.push((0, 8, b));
            }
            if recvttl {
                r.cmsgs.push((0, 2, (d.ttl as i32).to_le_bytes().to_vec()));
            }
            if recvtos {
                r.cmsgs.push((0, 1, alloc::vec![d.tos]));
            }
            // SOL_IPV6 (ip6_datagram_recv_common_ctl と specific_ctl): IPV6_PKTINFO (in6_pktinfo: あて先と口)、
            // IPV6_HOPLIMIT、IPV6_TCLASS
            if rx6 {
                let mut b = Vec::with_capacity(20);
                b.extend_from_slice(&d.v6.map_or(mapped(d.to), |v| v.1).to_be_bytes());
                b.extend_from_slice(&d.ifindex.to_le_bytes());
                r.cmsgs.push((41, 50, b));
            }
            if rxhl && d.v6.is_some() {
                r.cmsgs.push((41, 52, (d.ttl as i32).to_le_bytes().to_vec()));
            }
            if rxtc && d.v6.is_some() {
                r.cmsgs.push((41, 67, (d.tos as i32).to_le_bytes().to_vec()));
            }
            r.ret = if flags & MSG_TRUNC != 0 { ulen } else { copied };
            if peek {
                if s.peek_off >= 0 {
                    s.peek_off += r.ret as i32;
                }
            } else {
                let d = s.dq.remove(i).unwrap();
                s.rmem -= d.truesize;
                if s.peek_off >= 0 {
                    s.peek_off = (s.peek_off - r.ret as i32).max(0);
                }
            }
            return Ok(r);
        }
        if nonblock || flags & MSG_DONTWAIT != 0 {
            return Err(-EAGAIN);
        }
        if s.shutdown & RCV != 0 {
            return Ok(Recv::new());
        }
        let timeo = s.rcvtimeo;
        let chan = s.wake.as_ref().filter(|_| s.ext.is_some()).map_or(key(u), |w| w.key());
        drop(s);
        wait(chan, timeo, 0, &mut end)?;
    }
}

// ---- 送る・受ける (socket.rs から) ----

/// sendmsg / sendto / write
pub fn send(u: &InetRef, src: Src, len: usize, to: Option<&[u8]>, ctl: &[u8], flags: u64, nonblock: bool) -> R {
    let zc = flags & MSG_ZEROCOPY != 0 && u.borrow().sk.zerocopy;
    if u.borrow().tcp {
        // TCP はあて先を見ない (connect したところへ)
        let r = tcp_send(u, &src, len, ctl, flags, nonblock);
        // 送れたバイトがあれば (Linux の tcp_sendmsg_locked: 長さ 0 や、なにも送れなかったものは番号を返す)
        if zc && r.is_ok_and(|n| n > 0) {
            zc_notify(u);
        }
        return r;
    }
    // UDP: 送る前に autobind (Linux の inet_send_prepare)
    autobind(u)?;
    let r = udp_send(u, &src, len, to, ctl, if nonblock { flags | MSG_DONTWAIT } else { flags });
    // UDP は長さ 0 のものも (ip_append_data の長さは UDP の頭をふくむ)
    if zc && r.is_ok() {
        zc_notify(u);
    }
    r
}

/// MSG_ZEROCOPY の知らせ (Linux の msg_zerocopy_realloc と __msg_zerocopy_callback): 番号 (sk_zckey) をひとつとり、
/// 送ったものを手放したことをエラーの行列へ。aios はいつも写すので SO_EE_CODE_ZEROCOPY_COPIED で、すぐに知らせる
/// (Linux の TCP は ACK が来て skb を手放したとき)。行列の最後が続いた番号の知らせなら、それをのばす
/// (skb_zerocopy_notify_extend)
fn zc_notify(u: &InetRef) {
    {
        let mut s = u.borrow_mut();
        let id = s.zckey;
        s.zckey = id.wrapping_add(1);
        let extend = match s.errq.back_mut() {
            Some(t) if t.origin == EE_ORIGIN_ZEROCOPY && t.ee_data.wrapping_add(1) == id && t.ee_data.wrapping_sub(t.info) < u32::MAX - 1 => {
                t.ee_data = id;
                true
            }
            _ => false,
        };
        if !extend {
            s.errq.push_back(ErrMsg {
                origin: EE_ORIGIN_ZEROCOPY,
                code: EE_CODE_ZEROCOPY_COPIED,
                info: id,
                ee_data: id,
                ..Default::default()
            });
        }
    }
    notify(u);
}

/// recvmsg / recvfrom / read
pub fn recv(u: &InetRef, len: usize, flags: u64, nonblock: bool) -> Result<Recv, i64> {
    if u.borrow().tcp { tcp_recv(u, len, flags, nonblock) } else { udp_recv(u, len, flags, nonblock) }
}

pub fn read(u: &InetRef, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
    // read の長さ 0 は何もしない (Linux の sock_read_iter)
    if dst.is_empty() {
        return Ok(0);
    }
    let r = recv(u, dst.len(), 0, nonblock)?;
    dst[..r.data.len()].copy_from_slice(&r.data);
    Ok(r.data.len().min(r.ret))
}

pub fn write(u: &InetRef, src: &[u8], nonblock: bool) -> Result<usize, i64> {
    send(u, Src::Kernel(src), src.len(), None, &[], 0, nonblock).map(|n| n as usize)
}

/// shutdown (Linux の inet_shutdown と tcp_shutdown): how は 0〜2。つながっていなければ ENOTCONN (それでも shutdown
/// の印はつく)。listen しているものは SHUT_RD で listen をやめ、SYN_SENT のものはつなぐのをやめる
pub fn shutdown(u: &InetRef, how: u64) -> R {
    let how = (how as u32 as i32).wrapping_add(1);
    if how & !3 != 0 || how == 0 {
        return Err(crate::why::inval());
    }
    let how = how as u8;
    {
        let mut s = u.borrow_mut();
        if s.ss == Ss::Connecting {
            s.ss = if matches!(s.state, St::SynSent | St::SynRecv | St::Close) { Ss::Disconnecting } else { Ss::Connected };
        }
    }
    let st = u.borrow().state;
    let mut err = 0;
    match st {
        St::Listen => {
            if how & RCV != 0 {
                let r = tcp_disconnect(u);
                u.borrow_mut().ss = if r.is_err() { Ss::Disconnecting } else { Ss::Unconnected };
            }
        }
        St::SynSent => {
            let r = tcp_disconnect(u);
            u.borrow_mut().ss = if r.is_err() { Ss::Disconnecting } else { Ss::Unconnected };
        }
        _ => {
            if st == St::Close {
                err = -ENOTCONN;
            }
            let tcp = {
                let mut s = u.borrow_mut();
                s.shutdown |= how;
                s.tcp
            };
            if tcp && how & SEND != 0 && matches!(st, St::Established | St::CloseWait) {
                flush_cork(u);
                let fin = close_state(&mut u.borrow_mut());
                if fin {
                    send_fin(u);
                }
            }
        }
    }
    notify(u);
    if err != 0 { Err(err) } else { Ok(0) }
}

/// MSG_MORE と TCP_CORK でためたもの (TCP) を送る
fn flush_cork(u: &InetRef) {
    let b = core::mem::take(&mut u.borrow_mut().cork_buf);
    if !b.is_empty() {
        deliver(u, b, false);
    }
}

// ---- poll と ioctl ----

/// poll のビット (Linux の tcp_poll と udp_poll / datagram_poll)
pub fn poll_mask(u: &InetRef) -> u32 {
    ext_sync(u);
    ext_accept(u);
    ext_udp_pull(u);
    let tcp = u.borrow().tcp;
    if !tcp {
        let s = u.borrow();
        let mut m = 0;
        if s.err != 0 || !s.errq.is_empty() {
            m |= POLLERR;
        }
        if s.shutdown & RCV != 0 {
            m |= POLLRDHUP | POLLIN | POLLRDNORM;
        }
        if s.shutdown == BOTH {
            m |= POLLHUP;
        }
        if !s.dq.is_empty() {
            m |= POLLIN | POLLRDNORM;
        }
        return m | POLLOUT | POLLWRNORM | POLLWRBAND;
    }
    let writable = writable(u);
    let s = u.borrow();
    if s.state == St::Listen {
        return if s.acceptq.is_empty() { 0 } else { POLLIN | POLLRDNORM };
    }
    let mut m = 0;
    if s.shutdown == BOTH || s.state == St::Close {
        m |= POLLHUP;
    }
    if s.shutdown & RCV != 0 {
        m |= POLLIN | POLLRDNORM | POLLRDHUP;
    }
    if !matches!(s.state, St::SynSent | St::SynRecv) {
        let mut target = s.rcvlowat.max(1) as i64;
        if s.urg_data != 0 && s.urg_seq == s.copied_seq && !s.oobinline {
            target += 1;
        }
        let avail = s.rcv_nxt.wrapping_sub(s.copied_seq) as i32 as i64;
        if avail > 0 && avail >= target {
            m |= POLLIN | POLLRDNORM;
        }
        if s.ext.is_some() {
            if let Some(h) = s.ext {
                let t = tcp_sock(h);
                if t.recv_queue() as i64 >= target || (!t.may_recv() && t.state() != tcp::State::SynSent) {
                    m |= POLLIN | POLLRDNORM;
                }
            }
        }
        if s.shutdown & SEND == 0 {
            if writable {
                m |= POLLOUT | POLLWRNORM;
            }
        } else {
            m |= POLLOUT | POLLWRNORM;
        }
        if s.urg_data & URG_VALID != 0 {
            m |= POLLPRI;
        }
    }
    if s.err != 0 || !s.errq.is_empty() {
        m |= POLLERR;
    }
    m
}

/// 書けるか (Linux の __sk_stream_is_writeable: 入れ物の 2/3 まで。相手の行列で数える)
fn writable(u: &InetRef) -> bool {
    let ext = u.borrow().ext;
    if let Some(h) = ext {
        return tcp_sock(h).can_send() || !tcp_sock(h).may_send();
    }
    let Some(p) = upgrade(&u.borrow().peer) else { return true };
    let s = p.borrow();
    let cap = if s.lock_rcvbuf { s.rcvbuf } else { TCP_QUEUE.max(s.rcvbuf) };
    let used = s.rcv_nxt.wrapping_sub(s.copied_seq) as usize;
    used * 3 <= cap * 2
}

/// poll で待つときの印: 自分 (外からも受ける UDP は、同じポートのものみなの口も)
pub fn poll_keys(u: &InetRef) -> Vec<usize> {
    let mut v = alloc::vec![key(u)];
    let s = u.borrow();
    if !s.tcp && s.ext.is_some() {
        v.extend(s.wake.as_ref().map(|w| w.key()));
    }
    v
}

/// FIONREAD (SIOCINQ): TCP は読めるバイト (listen しているものは EINVAL)、UDP ははじめのデータグラムの長さ
pub fn inq(u: &InetRef) -> Result<i32, i64> {
    ext_sync(u);
    ext_udp_pull(u);
    let s = u.borrow();
    if !s.tcp {
        return Ok(s.dq.front().map_or(0, |d| d.data.len() as i32));
    }
    if s.state == St::Listen {
        return Err(crate::why::inval());
    }
    if let Some(h) = s.ext {
        return Ok(tcp_sock(h).recv_queue() as i32);
    }
    Ok(tcp_inq(&s))
}

/// SIOCOUTQ: 送って ACK の来ていないもの (aios の中は届いたときに ACK も来ている)
pub fn outq(u: &InetRef) -> Result<i32, i64> {
    let s = u.borrow();
    if s.tcp && s.state == St::Listen {
        return Err(crate::why::inval());
    }
    if let Some(h) = s.ext {
        if s.tcp {
            return Ok(tcp_sock(h).send_queue() as i32);
        }
    }
    // 中どうし: ファイアウォールが落として送りなおしを待つもの (Linux の SIOCOUTQ はまだ ACK のないもの)
    Ok(s.fw_hold.iter().map(|x| x.1.len()).sum::<usize>() as i32)
}

/// SIOCATMARK (TCP だけ: 次に読むところが urgent のバイト)
pub fn atmark(u: &InetRef) -> Result<i32, i64> {
    let s = u.borrow();
    if !s.tcp {
        return Err(-25); // ENOTTY
    }
    Ok((s.urg_data != 0 && s.urg_seq == s.copied_seq) as i32)
}

/// /proc/ai/fd などの、読まれずに残っているもの
pub fn pending(u: &InetRef) -> u64 {
    let s = u.borrow();
    if !s.tcp {
        return s.dq.iter().map(|d| d.data.len() as u64).sum();
    }
    // FIN の分 (rcv_nxt に 1 つ入っている) は読めるバイトではない (Linux の tcp_inq と同じ。相手が閉じたあとの
    // 読みは、入れ物にさわれなくても 0)
    let n = s.rcv_nxt.wrapping_sub(s.copied_seq) as u64;
    if n != 0 && s.done { n - 1 } else { n }
}

// ---- 名前 ----

/// getsockname (peer = false) と getpeername / accept の名前 (peer = 1 は getpeername: CLOSE と SYN_SENT は
/// ENOTCONN。2 は accept: 状態を見ない)
pub fn name(u: &InetRef, peer: u8) -> Result<Vec<u8>, i64> {
    let s = u.borrow();
    if peer != 0 {
        if s.dport == 0 || (matches!(s.state, St::Close | St::SynSent) && peer == 1) {
            return Err(-ENOTCONN);
        }
        return Ok(name_of(&s, s.daddr, peer6(&s), s.dport));
    }
    let a = if s.rcv_saddr != 0 { s.rcv_saddr } else { s.saddr };
    Ok(name_of(&s, a, local6(&s), s.sport))
}

// ---- sockopt ----

const SOL_SOCKET: i32 = 1;
const IPPROTO_IP: i32 = 0;
const IPPROTO_TCP: i32 = 6;
const IPPROTO_UDP: i32 = 17;

fn timeval(ns: u64) -> Vec<u8> {
    let mut b = Vec::with_capacity(16);
    b.extend_from_slice(&((ns / 1_000_000_000) as i64).to_le_bytes());
    b.extend_from_slice(&(((ns % 1_000_000_000) / 1000) as i64).to_le_bytes());
    b
}

/// tcp_rmem[2] (SO_RCVLOWAT の上限は、その半分。Linux 7.3 で 2 GiB のマシン)
pub const TCP_RMEM_MAX: usize = 16282880;

/// getsockopt。len は入れ物の長さ (返すものはそこまでに切る)
pub fn getsockopt(u: &InetRef, level: i32, opt: i32, len: i32) -> Result<Vec<u8>, i64> {
    if len < 0 {
        return Err(crate::why::inval());
    }
    let int = |v: i64| (v as i32).to_le_bytes().to_vec();
    let tcp = u.borrow().tcp;
    // AF_INET6: SOL_IPV6 (do_ipv6_getsockopt)。SOL_IP は IPv4 のもの、ほかの level は ENOPROTOOPT
    if u.borrow().family == AF_INET6 {
        // IPV6_PATHMTU: struct ip6_mtuinfo (番地は 0、つないだあて先への path MTU。つないでいなければ ENOTCONN)
        if level == IPPROTO_IPV6 && opt == 61 {
            if len < 32 {
                return Err(crate::why::inval());
            }
            let s = u.borrow();
            if s.state != St::Established || s.tcp {
                return Err(-ENOTCONN);
            }
            let mut v = alloc::vec![0u8; 32];
            v[28..32].copy_from_slice(&crate::addrconf::path_mtu(if s.v6 { s.daddr6 } else { mapped(s.daddr) }).to_le_bytes());
            return Ok(v);
        }
        if level == IPPROTO_IPV6 {
            // 入れ物が int より短ければ、そこまで
            let mut v = ipv6_get(u, opt)?;
            v.truncate(len as usize);
            return Ok(v);
        }
        if !matches!(level, SOL_SOCKET | IPPROTO_IP | IPPROTO_TCP | IPPROTO_UDP) {
            return Err(-ENOPROTOOPT);
        }
    }
    // SO_PEERNAME (getname の peer 2: SYN_SENT でも相手を)。入れ物が名前より長ければ EINVAL
    if level == SOL_SOCKET && opt == 28 {
        let n = name(u, 2).map_err(|_| -ENOTCONN)?;
        if (n.len() as i32) < len {
            return Err(crate::why::inval());
        }
        return Ok(n[..len as usize].to_vec());
    }
    let mut v = match level {
        SOL_SOCKET => {
            let mut s = u.borrow_mut();
            match opt {
                2 => int(s.reuse as i64),
                3 => int(if s.tcp { 1 } else { 2 }),
                4 => {
                    let e = s.err;
                    s.err = 0;
                    int(-e)
                }
                5 => int(s.dontroute as i64),
                6 => int(s.broadcast as i64),
                7 => int(s.sndbuf as i64),
                8 => int(s.rcvbuf as i64),
                9 => int(s.keepalive as i64),
                10 => int(s.oobinline as i64),
                12 => int(s.priority as i64),
                13 => {
                    let mut b = int(s.linger as i64);
                    b.extend_from_slice(&int(s.linger_secs.min(i32::MAX as u64) as i64));
                    b
                }
                15 => int(s.reuseport as i64),
                16 => return Err(-EOPNOTSUPP),
                // SO_BINDTODEVICE と SO_BINDTOIFINDEX
                25 | 62 => return crate::netlink::bind_dev_get(s.net, s.dev_if, opt, len),
                // SO_PASSPIDFD、SO_PASSPIDFD_THREAD、SO_PEERPIDFD_THREAD、SO_PASSCRED_THREAD は AF_UNIX だけ。SO_PEERPIDFD は相手の pid がない
                // (Linux 7.4 の sk_getsockopt)。入れ物が 4 より短ければ先に EINVAL (7.4-rc5 の sk_getsockopt_peerpidfd)
                76 | 86 | 87 | 88 | 83 => return Err(-EOPNOTSUPP),
                77 if len < 4 => return Err(crate::why::inval()),
                77 => return Err(-61),
                17 => {
                    let mut b = Vec::with_capacity(12);
                    b.extend_from_slice(&0u32.to_le_bytes());
                    b.extend_from_slice(&u32::MAX.to_le_bytes());
                    b.extend_from_slice(&u32::MAX.to_le_bytes());
                    b
                }
                18 => int(s.rcvlowat as i64),
                19 => int(1),
                20 | 66 => timeval(s.rcvtimeo),
                21 | 67 => timeval(s.sndtimeo),
                30 => int((s.state == St::Listen) as i64),
                38 => int(s.protocol as i64),
                39 => int(s.family as i64),
                42 => int(s.peek_off as i64),
                // SO_PEERGROUPS: 相手の資格情報は AF_UNIX だけ
                59 => return Err(-61),
                72 => int(s.lock_sndbuf as i64 | (s.lock_rcvbuf as i64) << 1),
                55 => crate::socket::meminfo(s.rmem, s.rcvbuf, 0, s.sndbuf, len),
                _ => {
                    let k = sk_kind(&s);
                    crate::socket::sk_get(&mut s.sk, k, opt, len).ok_or(-ENOPROTOOPT)??
                }
            }
        }
        IPPROTO_TCP if tcp => {
            match opt {
                // TCP_INFO: 長さは struct tcp_info まで (短ければ切る)
                11 => {
                    let mut b = tcp_info(u);
                    b.truncate(len as usize);
                    return Ok(b);
                }
                // TCP_CONGESTION: TCP_CA_NAME_MAX (16) の入れ物
                13 => {
                    let mut b = tcp_cong(u).as_bytes().to_vec();
                    b.resize(16, 0);
                    b.truncate(len as usize);
                    return Ok(b);
                }
                // TCP_CC_INFO: cubic と reno は見せるものを持たない (長さ 0)
                26 => return Ok(Vec::new()),
                _ => {}
            }
            let s = u.borrow();
            let val = match opt {
                // TCP_MAXSEG: CLOSE と LISTEN は決めたもの
                2 => {
                    if s.user_mss != 0 && matches!(s.state, St::Close | St::Listen) {
                        s.user_mss
                    } else {
                        s.mss_cache
                    }
                }
                1 => s.nodelay as i32,
                3 => s.cork as i32,
                4 => if s.keepidle != 0 { s.keepidle } else { crate::netconf::get(s.net).keepalive[0] },
                5 => if s.keepintvl != 0 { s.keepintvl } else { crate::netconf::get(s.net).keepalive[1] },
                6 => if s.keepcnt != 0 { s.keepcnt } else { crate::netconf::get(s.net).keepalive[2] },
                7 => if s.syncnt != 0 { s.syncnt } else { SYN_RETRIES },
                8 => {
                    if s.linger2 < 0 {
                        -1
                    } else if s.linger2 != 0 {
                        s.linger2
                    } else {
                        FIN_TIMEOUT as i32
                    }
                }
                9 => 0,
                10 => s.window_clamp,
                12 => 1,
                18 => s.user_timeout as i32,
                25 => s.notsent_lowat as i32,
                _ => return Err(-ENOPROTOOPT),
            };
            let n = (len as usize).min(4);
            let mut b = int(val as i64);
            b.truncate(n);
            return Ok(b);
        }
        IPPROTO_UDP if !tcp => return Err(-ENOPROTOOPT),
        IPPROTO_IP => {
            let s = u.borrow();
            // IP_MULTICAST_IF: 番地 (4 バイトまで)
            if opt == 32 {
                let mut b = s.mc_addr.to_be_bytes().to_vec();
                b.truncate((len as usize).min(4));
                return Ok(b);
            }
            let val: i32 = match opt {
                1 => s.tos as i32,
                2 => if s.uc_ttl < 0 { 64 } else { s.uc_ttl },
                // IP_UNICAST_IF (網の順)
                50 => i32::from_le_bytes((s.uc_index as u32).to_be_bytes()),
                3 => 0,
                8 => s.pktinfo as i32,
                10 => s.pmtudisc as i32,
                11 => s.recverr as i32,
                12 => s.recvttl as i32,
                13 => s.recvtos as i32,
                // IP_MTU: みちがなければ ENOTCONN。あて先が自分 (lo のみち) なら 65535 (lo の 65536 を IP_MAX_MTU で
                // おさえる)、ほかは eth0 の 1500。bind した番地にはよらない。TCP はつなぎかけやことわられたあとも
                // (Linux の sk_dst_get)
                14 => {
                    let connected = if s.tcp { s.dst } else { s.state == St::Established };
                    if !connected {
                        return Err(-ENOTCONN);
                    }
                    if s.daddr == 0 || is_local(s.daddr, s.net) { 65535 } else { 1500 }
                }
                15 => s.freebind as i32,
                21 => s.minttl as i32,
                24 => s.bind_no_port as i32,
                51 => s.port_range as i32,
                33 => s.mc_ttl as i32,
                34 => s.mc_loop as i32,
                49 => s.mc_all as i32,
                4 => {
                    // IP_OPTIONS: オプションはない (長さ 0)
                    return Ok(Vec::new());
                }
                _ => return Err(-ENOPROTOOPT),
            };
            // 長さが 1〜3 で 0〜255 なら 1 バイト (Linux の do_ip_getsockopt の copyval)
            if (1..4).contains(&len) && (0..=255).contains(&val) {
                return Ok(alloc::vec![val as u8]);
            }
            let mut b = int(val as i64);
            b.truncate((len as usize).min(4));
            return Ok(b);
        }
        _ => return Err(-EOPNOTSUPP),
    };
    v.truncate(len as usize);
    Ok(v)
}

pub fn setsockopt(u: &InetRef, level: i32, opt: i32, val: &[u8]) -> R {
    let tcp = u.borrow().tcp;
    if u.borrow().family == AF_INET6 && level == IPPROTO_IPV6 {
        return ipv6_set(u, opt, val);
    }
    match level {
        SOL_SOCKET => sol_socket_set(u, opt, val),
        crate::gate::SOL_AIOS => gate_set(u, opt, val),
        // TCP_CONGESTION: 名前 (TCP_CA_NAME_MAX - 1 の 15 バイトまで、NUL で終わる)。cubic と reno のほかは ENOENT
        // (Linux の tcp_set_congestion_control: aios はほかのものを持たない)
        IPPROTO_TCP if tcp && opt == 13 => {
            if val.is_empty() {
                return Err(crate::why::inval());
            }
            let name = &val[..val.len().min(15)];
            let name = &name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())];
            let Some(i) = crate::tcpinfo::CONG.iter().position(|c| c.as_bytes() == name) else {
                return Err(-2); // ENOENT
            };
            u.borrow_mut().ti.cong = i as u8;
            // 外のつながりは、その輻輳制御を変える (窓はそのまま: Linux の tcp_reinit_congestion_control)
            if let Some(h) = u.borrow().ext.filter(|_| net::get().is_some()) {
                tcp_sock(h).set_congestion_control(ext_cong(i as u8));
            }
            Ok(0)
        }
        IPPROTO_TCP if tcp => {
            if val.len() < 4 {
                return Err(crate::why::inval());
            }
            let v = i32::from_le_bytes(val[..4].try_into().unwrap());
            let mut s = u.borrow_mut();
            match opt {
                1 => {
                    s.nodelay = v != 0;
                    drop(s);
                    if v != 0 {
                        flush_cork(u);
                    }
                }
                2 => {
                    if v != 0 && !(88..=32767).contains(&v) {
                        return Err(crate::why::inval());
                    }
                    s.user_mss = v;
                }
                3 => {
                    s.cork = v != 0;
                    drop(s);
                    if v == 0 {
                        flush_cork(u);
                    }
                }
                4 => {
                    if !(1..=32767).contains(&v) {
                        return Err(crate::why::inval());
                    }
                    s.keepidle = v;
                    ext_give_up(&s);
                }
                5 => {
                    if !(1..=32767).contains(&v) {
                        return Err(crate::why::inval());
                    }
                    s.keepintvl = v;
                    ext_give_up(&s);
                }
                6 => {
                    if !(1..=127).contains(&v) {
                        return Err(crate::why::inval());
                    }
                    s.keepcnt = v;
                    ext_give_up(&s);
                }
                7 => {
                    if !(1..=127).contains(&v) {
                        return Err(crate::why::inval());
                    }
                    s.syncnt = v;
                    ext_give_up(&s);
                }
                8 => s.linger2 = if v < 0 { -1 } else { v.min(120) },
                9 => {}
                10 => {
                    if v == 0 {
                        if s.state != St::Close {
                            return Err(crate::why::inval());
                        }
                        s.window_clamp = 0;
                    } else {
                        s.window_clamp = v.max(MIN_RCVBUF as i32 / 2);
                    }
                }
                12 => {}
                18 => {
                    if v < 0 {
                        return Err(crate::why::inval());
                    }
                    s.user_timeout = v as u32;
                    ext_give_up(&s);
                }
                25 => s.notsent_lowat = v as u32,
                _ => return Err(-ENOPROTOOPT),
            }
            Ok(0)
        }
        IPPROTO_IP => ip_set(u, opt, val),
        // Linux の ip_setsockopt: IP でない level は ENOPROTOOPT (getsockopt は EOPNOTSUPP)
        _ => Err(-ENOPROTOOPT),
    }
}

const IPPROTO_IPV6: i32 = 41;

/// SOL_IPV6 の getsockopt (do_ipv6_getsockopt のうち aios が持つもの)
fn ipv6_get(u: &InetRef, opt: i32) -> Result<Vec<u8>, i64> {
    let s = u.borrow();
    let v: i64 = match opt {
        // IPV6_V6ONLY
        26 => s.v6only as i64,
        // IPV6_UNICAST_HOPS (-1 なら口の hop_limit: 64)、IPV6_MULTICAST_HOPS、IPV6_MULTICAST_LOOP
        16 => if s.hops6 < 0 { 64 } else { s.hops6 as i64 },
        18 => s.mc_hops6 as i64,
        19 => s.mc_loop6 as i64,
        29 => s.mc_all6 as i64,
        60 => s.rxpmtu_on as i64,
        62 => s.dontfrag6 as i64,
        // IPV6_ADDR_PREFERENCES: TMP か PUBLIC か PUBTMP_DEFAULT (0x100)、COA か HOME (0x400)
        72 => {
            let p = s.srcprefs;
            (if p & 1 != 0 {
                1
            } else if p & 2 != 0 {
                2
            } else {
                0x100
            }) | if p & 4 != 0 { 4 } else { 0x400 }
        }
        17 => s.mc_oif6 as i64,
        // IPV6_UNICAST_IF (網の順)
        76 => i32::from_le_bytes((s.uc_oif6 as u32).to_be_bytes()) as i64,
        // IPV6_TCLASS、IPV6_RECVPKTINFO、IPV6_RECVHOPLIMIT、IPV6_RECVTCLASS、IPV6_MTU_DISCOVER、IPV6_RECVERR
        67 => s.tclass as i64,
        49 => s.rx_pktinfo6 as i64,
        51 => s.rx_hoplimit as i64,
        66 => s.rx_tclass as i64,
        23 => s.pmtudisc6 as i64,
        // IPV6_MTU: つないだもののあて先への path MTU (みちがなければ ENOTCONN。TCP は IP_MTU と同じく dst)
        24 => {
            if !(if s.tcp { s.dst } else { s.state == St::Established }) {
                return Err(-ENOTCONN);
            }
            crate::addrconf::path_mtu(if s.v6 { s.daddr6 } else { mapped(s.daddr) }) as i64
        }
        25 => s.recverr6 as i64,
        // IPV6_FREEBIND
        78 => s.freebind as i64,
        _ => return Err(-ENOPROTOOPT),
    };
    Ok((v as i32).to_le_bytes().to_vec())
}

/// SOL_IPV6 の setsockopt (do_ipv6_setsockopt のうち aios が持つもの。ほかは ENOPROTOOPT)
fn ipv6_set(u: &InetRef, opt: i32, val: &[u8]) -> R {
    let int = || -> Result<i32, i64> { if val.len() < 4 { Err(crate::why::inval()) } else { Ok(i32::from_le_bytes(val[..4].try_into().unwrap())) } };
    // IPV6_ADD_MEMBERSHIP / DROP_MEMBERSHIP (struct ipv6_mreq: 組と口。TCP は EPROTO) と MCAST_JOIN_GROUP / LEAVE_GROUP
    // (struct group_req: 口と、8 からの sockaddr_storage。AF_INET6 でなければ EADDRNOTAVAIL。TCP も入れる)
    if matches!(opt, 20 | 21 | 42 | 45) {
        let (g, ifindex) = if opt <= 21 {
            if val.len() < 20 {
                return Err(crate::why::inval());
            }
            if u.borrow().tcp {
                return Err(-EPROTO);
            }
            (u128::from_be_bytes(val[..16].try_into().unwrap()), i32::from_le_bytes(val[16..20].try_into().unwrap()))
        } else {
            if val.len() < 136 {
                return Err(crate::why::inval());
            }
            if u16::from_le_bytes([val[8], val[9]]) != AF_INET6 {
                return Err(-EADDRNOTAVAIL);
            }
            (u128::from_be_bytes(val[16..32].try_into().unwrap()), i32::from_le_bytes(val[..4].try_into().unwrap()))
        };
        return if opt == 20 || opt == 42 { mc6_join(u, ifindex, g, crate::mld::EXCLUDE) } else { mc6_drop(u, ifindex, g) }.map(|_| 0);
    }
    // MCAST_BLOCK_SOURCE / UNBLOCK_SOURCE / JOIN_SOURCE_GROUP / LEAVE_SOURCE_GROUP (struct group_source_req: 口と、8 と
    // 136 からの sockaddr_storage: do_ipv6_mcast_group_source): 264 バイトより短ければ EINVAL、組か送り元が AF_INET6
    // でなければ EADDRNOTAVAIL。JOIN は先に INCLUDE で組に入る (もう入っていてもよい)。TCP も
    let fam = |o: usize| u16::from_le_bytes([val[o], val[o + 1]]);
    let a6 = |o: usize| u128::from_be_bytes(val[o..o + 16].try_into().unwrap());
    if matches!(opt, 43 | 44 | 46 | 47) {
        use crate::mld::{EXCLUDE, INCLUDE};
        if val.len() < 264 {
            return Err(crate::why::inval());
        }
        if fam(8) != AF_INET6 || fam(136) != AF_INET6 {
            return Err(-EADDRNOTAVAIL);
        }
        let (g, src, ifindex) = (a6(16), a6(144), i32::from_le_bytes(val[..4].try_into().unwrap()));
        let (add, mode) = match opt {
            43 => (true, EXCLUDE),
            44 => (false, EXCLUDE),
            46 => (true, INCLUDE),
            _ => (false, INCLUDE),
        };
        if opt == 46 {
            match mc6_join(u, ifindex, g, INCLUDE) {
                Err(e) if e != -EADDRINUSE => return Err(e),
                _ => {}
            }
        }
        return mc6_source(u, add, mode, g, src, ifindex).map(|_| 0);
    }
    // MCAST_MSFILTER (struct group_filter: 口、8 からの組、136 にしぼりかた、140 に送り元の数、144 から送り元の
    // sockaddr_storage: ipv6_set_mcast_msfilter): 頭より短ければ EINVAL、optmem_max より長いか送り元が 64 (mld_max_msf)
    // より多ければ ENOBUFS、送り元が入りきらなければ EINVAL。組と送り元の家族は見ない
    if opt == 48 {
        let le = |o: usize| u32::from_le_bytes(val[o..o + 4].try_into().unwrap());
        if val.len() < 144 {
            return Err(crate::why::inval());
        }
        if val.len() > 131072 {
            return Err(-ENOBUFS);
        }
        let n = le(140) as usize;
        if n > 64 {
            return Err(-ENOBUFS);
        }
        if 144 + 128 * n > val.len() {
            return Err(crate::why::inval());
        }
        let srcs = (0..n).map(|i| a6(152 + 128 * i)).collect();
        return mc6_msfilter(u, a6(16), le(136), srcs, le(0) as i32).map(|_| 0);
    }
    let mut s = u.borrow_mut();
    match opt {
        // IPV6_V6ONLY: bind したら変えられない
        26 => {
            let v = int()?;
            if s.num != 0 {
                return Err(crate::why::inval());
            }
            s.v6only = v != 0;
        }
        16 => {
            let v = int()?;
            if !(-1..=255).contains(&v) {
                return Err(crate::why::inval());
            }
            s.hops6 = v;
        }
        // IPV6_MULTICAST_IF: ない口は ENODEV、TCP は ENOPROTOOPT
        17 => {
            if s.tcp {
                return Err(-ENOPROTOOPT);
            }
            let v = int()?;
            if v != 0 && !crate::netlink::dev_exists(s.net, v) {
                return Err(-ENODEV);
            }
            // むすんだ口とちがう口は EINVAL
            if v != 0 && s.dev_if != 0 && s.dev_if != v {
                return Err(crate::why::inval());
            }
            s.mc_oif6 = v;
        }
        // IPV6_UNICAST_IF: 網の順の口の番号 (4 バイトだけ。0 はもとにもどす)。ない口は EADDRNOTAVAIL、口にむすんで
        // いれば EINVAL
        76 => {
            if val.len() != 4 {
                return Err(crate::why::inval());
            }
            let idx = u32::from_be_bytes(val[..4].try_into().unwrap()) as i32;
            if idx != 0 {
                if !crate::netlink::dev_exists(s.net, idx) {
                    return Err(-EADDRNOTAVAIL);
                }
                if s.dev_if != 0 {
                    return Err(crate::why::inval());
                }
            }
            s.uc_oif6 = idx;
        }
        18 => {
            if s.tcp {
                return Err(-ENOPROTOOPT);
            }
            let v = int()?;
            if !(-1..=255).contains(&v) {
                return Err(crate::why::inval());
            }
            s.mc_hops6 = if v == -1 { 1 } else { v };
        }
        19 => {
            let v = int()?;
            if v != 0 && v != 1 {
                return Err(crate::why::inval());
            }
            s.mc_loop6 = v != 0;
        }
        // IPV6_MULTICAST_ALL
        29 => s.mc_all6 = int()? != 0,
        // IPV6_RECVPATHMTU、IPV6_DONTFRAG
        60 => s.rxpmtu_on = int()? != 0,
        62 => s.dontfrag6 = int()? != 0,
        // IPV6_MTU (frag_size): 0 か 1280 から
        24 => {
            let v = int()?;
            if v != 0 && v < 1280 {
                return Err(crate::why::inval());
            }
            s.frag_size = v as u32;
        }
        // IPV6_ADDR_PREFERENCES (__ip6_sock_set_addr_preferences): TMP と PUBLIC と PUBTMP_DEFAULT はどれか 1 つ、HOME と
        // COA、CGA と NONCGA もどちらか (でなければ EINVAL)
        72 => {
            let v = int()? as u32;
            let mut mask = u32::MAX;
            let mut pref = 0;
            match v & 0x103 {
                1 | 2 => {
                    pref |= v & 3;
                    mask &= !3;
                }
                0x100 => mask &= !3,
                0 => {}
                _ => return Err(crate::why::inval()),
            }
            match v & 0x404 {
                0x400 => mask &= !4,
                4 => pref |= 4,
                0 => {}
                _ => return Err(crate::why::inval()),
            }
            if v & 0x808 == 0x808 {
                return Err(crate::why::inval());
            }
            s.srcprefs = (s.srcprefs & mask) | pref;
        }
        // IPV6_TCLASS: -1 は 0、TCP は ECN の 2 ビットを変えない
        67 => {
            let mut v = int()?;
            if !(-1..=0xff).contains(&v) {
                return Err(crate::why::inval());
            }
            if v == -1 {
                v = 0;
            }
            if s.tcp {
                v = (v & !3) | (s.tclass & 3);
            }
            s.tclass = v;
        }
        49 => s.rx_pktinfo6 = int()? != 0,
        51 => s.rx_hoplimit = int()? != 0,
        66 => s.rx_tclass = int()? != 0,
        23 => {
            let v = int()?;
            if !(0..=5).contains(&v) {
                return Err(crate::why::inval());
            }
            s.pmtudisc6 = v;
        }
        25 => {
            s.recverr6 = int()? != 0;
            if !s.recverr6 {
                s.errq.clear();
            }
        }
        78 => s.freebind = int()? != 0,
        _ => return Err(-ENOPROTOOPT),
    }
    Ok(0)
}

fn sol_socket_set(u: &InetRef, opt: i32, val: &[u8]) -> R {
    // SO_BINDTODEVICE (名前は 4 バイトより短くてもよい) と SO_BINDTOIFINDEX: 口が変われば smoltcp のソケットも
    if opt == 25 || opt == 62 {
        let (net, cur) = {
            let s = u.borrow();
            (s.net, s.dev_if)
        };
        let d = crate::netlink::bind_dev_set(net, cur, opt, val)?;
        u.borrow_mut().dev_if = d;
        ext_rebind(u);
        return Ok(0);
    }
    if val.len() < 4 {
        return Err(crate::why::inval());
    }
    // SO_ATTACH_REUSEPORT_CBPF と SO_DETACH_REUSEPORT_BPF: 組のプログラム
    if opt == 51 {
        return reuse_attach(u, val).map(|_| 0);
    }
    if opt == 68 {
        return reuse_detach_prog(u).map(|_| 0);
    }
    let v = i32::from_le_bytes(val[..4].try_into().unwrap());
    let b = v != 0;
    let to_ns = |val: &[u8]| -> Result<u64, i64> {
        if val.len() < 16 {
            return Err(crate::why::inval());
        }
        let sec = i64::from_le_bytes(val[..8].try_into().unwrap());
        let usec = i64::from_le_bytes(val[8..16].try_into().unwrap());
        if !(0..1_000_000).contains(&usec) {
            return Err(-EDOM);
        }
        if sec < 0 {
            return Ok(1);
        }
        Ok((sec as u64).saturating_mul(1_000_000_000) + usec as u64 * 1000)
    };
    {
        let mut s = u.borrow_mut();
        match opt {
            2 => s.reuse = b,
            15 => s.reuseport = b,
            5 => s.dontroute = b,
            6 => s.broadcast = b,
            7 => {
                let n = (v as u32 as usize).min(BUF_MAX).min(i32::MAX as usize / 2);
                s.lock_sndbuf = true;
                s.sndbuf = (n * 2).max(MIN_SNDBUF);
            }
            8 => {
                let n = (v as u32 as usize).min(BUF_MAX).min(i32::MAX as usize / 2);
                s.lock_rcvbuf = true;
                s.rcvbuf = (n * 2).max(MIN_RCVBUF);
            }
            // SO_SNDBUFFORCE と SO_RCVBUFFORCE: CAP_NET_ADMIN、wmem_max / rmem_max を見ない
            32 | 33 => {
                if !proc::current_cred_ref().capable(crate::cred::CAP_NET_ADMIN) {
                    return Err(-EPERM);
                }
                let n = (v.max(0) as usize).min(i32::MAX as usize / 2);
                if opt == 32 {
                    s.lock_sndbuf = true;
                    s.sndbuf = (n * 2).max(MIN_SNDBUF);
                } else {
                    s.lock_rcvbuf = true;
                    s.rcvbuf = (n * 2).max(MIN_RCVBUF);
                }
            }
            // SO_BUF_LOCK: SOCK_SNDBUF_LOCK (1) と SOCK_RCVBUF_LOCK (2)
            72 => {
                if v & !3 != 0 {
                    return Err(crate::why::inval());
                }
                s.lock_sndbuf = v & 1 != 0;
                s.lock_rcvbuf = v & 2 != 0;
            }
            9 => {
                s.keepalive = b;
                ext_give_up(&s);
            }
            10 => s.oobinline = b,
            12 => {
                if !(0..=6).contains(&v) && !crate::cred::net_prio_ok(proc::current_cred_ref()) {
                    return Err(-EPERM);
                }
                s.priority = v as u32;
            }
            13 => {
                if val.len() < 8 {
                    return Err(crate::why::inval());
                }
                s.linger = b;
                if b {
                    s.linger_secs = i32::from_le_bytes(val[4..8].try_into().unwrap()) as i64 as u64;
                }
            }
            16 => return Err(-EOPNOTSUPP),
            // SO_PASSPIDFD、SO_PASSPIDFD_THREAD、SO_PASSCRED_THREAD (7.5)、SO_PASSRIGHTS は AF_UNIX だけ (Linux の sk_setsockopt)
            76 | 86 | 88 | 83 => return Err(-EOPNOTSUPP),
            18 => {
                let v = if v < 0 { i32::MAX } else { v };
                if s.tcp {
                    // Linux の tcp_set_rcvlowat: 上限は rcvbuf (決めたもの) か tcp_rmem[2] の半分。rcvbuf を広げる
                    let cap = if s.lock_rcvbuf { s.rcvbuf / 2 } else { TCP_RMEM_MAX / 2 } as i32;
                    let v = v.min(cap);
                    s.rcvlowat = if v == 0 { 1 } else { v };
                    if !s.lock_rcvbuf {
                        let space = v as usize * 2;
                        if space > s.rcvbuf {
                            s.rcvbuf = space;
                        }
                    }
                } else {
                    s.rcvlowat = if v == 0 { 1 } else { v };
                }
            }
            20 | 66 => s.rcvtimeo = to_ns(val)?,
            21 | 67 => s.sndtimeo = to_ns(val)?,
            42 => s.peek_off = v,
            _ => {
                let k = sk_kind(&s);
                let old = s.sk.tsflags;
                crate::socket::sk_set(&mut s.sk, k, opt, val).ok_or(-ENOPROTOOPT)??;
                // TCP の OPT_ID (Linux の sock_set_timestamping): CLOSE と LISTEN は EINVAL、番号は snd_una から
                // (OPT_ID_TCP なら write_seq から)
                let id_new = s.sk.tsflags & TS_OPT_ID != 0 && old & TS_OPT_ID == 0;
                if s.tcp && (opt == 37 || opt == 65) && id_new {
                    if matches!(s.state, St::Close | St::Listen) {
                        s.sk.tsflags = old;
                        return Err(crate::why::inval());
                    }
                    let una = ext_una(&s);
                    s.sk.tskey = if s.sk.tsflags & TS_OPT_ID_TCP != 0 { s.wseq } else { una };
                }
            }
        }
    }
    notify(u);
    Ok(0)
}

/// socket.rs の sk_set と sk_get にわたす、ソケットの種類
fn sk_kind(s: &Inet) -> crate::socket::SkKind {
    crate::socket::SkKind {
        unix: false,
        tcp: s.tcp,
        udp: !s.tcp && s.protocol == 17,
        tcp_closed: matches!(s.state, St::Close | St::Listen),
        reuseport: s.reuseport,
        bound_dev: s.dev_if,
        netns: s.net,
    }
}

/// IPPROTO_IP の setsockopt (Linux の do_ip_setsockopt: 長さ 1〜3 なら 1 バイトの値)
fn ip_set(u: &InetRef, opt: i32, val: &[u8]) -> R {
    let be = |b: &[u8]| u32::from_be_bytes(b[..4].try_into().unwrap());
    // IP_ADD_MEMBERSHIP / DROP_MEMBERSHIP (ip_mreq か ip_mreqn: 8 バイトから。TCP は EPROTO) と MCAST_JOIN_GROUP /
    // LEAVE_GROUP (struct group_req: 口と、8 からの sockaddr_storage。AF_INET でなければ EINVAL。TCP も入れる)
    if matches!(opt, 35 | 36 | 42 | 45) {
        let (g, addr, ifindex) = if opt <= 36 {
            if u.borrow().tcp {
                return Err(-EPROTO);
            }
            if val.len() < 8 {
                return Err(crate::why::inval());
            }
            (be(&val[..4]), be(&val[4..8]), if val.len() >= 12 { i32::from_le_bytes(val[8..12].try_into().unwrap()) } else { 0 })
        } else {
            if val.len() < 136 || u16::from_le_bytes([val[8], val[9]]) != AF_INET {
                return Err(crate::why::inval());
            }
            (be(&val[12..16]), 0, i32::from_le_bytes(val[..4].try_into().unwrap()))
        };
        return if opt == 35 || opt == 42 { mc4_join(u, g, addr, ifindex, crate::igmp::EXCLUDE) } else { mc4_drop(u, g, addr, ifindex) }.map(|_| 0);
    }
    // IP_UNBLOCK_SOURCE / BLOCK_SOURCE / ADD_SOURCE_MEMBERSHIP / DROP_SOURCE_MEMBERSHIP (struct ip_mreq_source: 組、
    // 口の番地、送り元の 12 バイトちょうど) と MCAST_BLOCK_SOURCE / UNBLOCK_SOURCE / JOIN_SOURCE_GROUP /
    // LEAVE_SOURCE_GROUP (struct group_source_req: 口と、8 と 136 からの sockaddr_storage の 264 バイトちょうど。
    // AF_INET でなければ EADDRNOTAVAIL)。ADD と JOIN は先に INCLUDE で組に入る (もう入っていてもよい)。TCP も
    if matches!(opt, 37..=40 | 43 | 44 | 46 | 47) {
        use crate::igmp::{EXCLUDE, INCLUDE};
        let (g, iaddr, src, ifindex) = if opt <= 40 {
            if val.len() != 12 {
                return Err(crate::why::inval());
            }
            (be(&val[..4]), be(&val[4..8]), be(&val[8..12]), 0)
        } else {
            if val.len() != 264 {
                return Err(crate::why::inval());
            }
            if u16::from_le_bytes([val[8], val[9]]) != AF_INET || u16::from_le_bytes([val[136], val[137]]) != AF_INET {
                return Err(-EADDRNOTAVAIL);
            }
            (be(&val[12..16]), 0, be(&val[140..144]), i32::from_le_bytes(val[..4].try_into().unwrap()))
        };
        let (add, mode) = match opt {
            38 | 43 => (true, EXCLUDE),
            37 | 44 => (false, EXCLUDE),
            39 | 46 => (true, INCLUDE),
            _ => (false, INCLUDE),
        };
        if opt == 39 || opt == 46 {
            match mc4_join(u, g, iaddr, ifindex, INCLUDE) {
                Err(e) if e != -EADDRINUSE => return Err(e),
                _ => {}
            }
        }
        return mc4_source(u, add, mode, g, iaddr, src, ifindex).map(|_| 0);
    }
    // IP_MSFILTER (struct ip_msfilter: 組、口の番地、しぼりかた、送り元の数、送り元) と MCAST_MSFILTER (struct
    // group_filter: 口、8 からの組、136 にしぼりかた、140 に送り元の数、144 から送り元の sockaddr_storage): 頭より
    // 短ければ EINVAL、optmem_max より長いか送り元が 10 (igmp_max_msf) より多ければ ENOBUFS、送り元が入りきらなければ
    // EINVAL。MCAST_MSFILTER の組と送り元が AF_INET でなければ EADDRNOTAVAIL
    if opt == 41 || opt == 48 {
        let le = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().unwrap());
        let (head, each, at) = if opt == 41 { (16, 4, 12) } else { (144, 128, 140) };
        if val.len() < head {
            return Err(crate::why::inval());
        }
        if val.len() > 131072 {
            return Err(-ENOBUFS);
        }
        let n = le(&val[at..at + 4]) as usize;
        if n > 10 {
            return Err(-ENOBUFS);
        }
        if head + each * n > val.len() {
            return Err(crate::why::inval());
        }
        if opt == 41 {
            let srcs = (0..n).map(|i| be(&val[16 + 4 * i..])).collect();
            return mc4_msfilter(u, be(&val[..4]), be(&val[4..8]), le(&val[8..12]), srcs, 0).map(|_| 0);
        }
        let fam = |o: usize| u16::from_le_bytes([val[o], val[o + 1]]);
        if fam(8) != AF_INET || (0..n).any(|i| fam(144 + 128 * i) != AF_INET) {
            return Err(-EADDRNOTAVAIL);
        }
        let srcs = (0..n).map(|i| be(&val[148 + 128 * i..])).collect();
        return mc4_msfilter(u, be(&val[12..16]), 0, le(&val[136..140]), srcs, le(&val[..4]) as i32).map(|_| 0);
    }
    // IP_MULTICAST_IF: ip_mreqn (12 バイトから)、ip_mreq (8: 口の番地)、in_addr (4)。口の番号がなければ番地の口 (0 なら
    // もとにもどす)。ない口と番地は EADDRNOTAVAIL、TCP は EINVAL
    if opt == 32 {
        if u.borrow().tcp || val.len() < 4 {
            return Err(crate::why::inval());
        }
        let (addr, ifindex) = match val.len() {
            12.. => (be(&val[4..8]), i32::from_le_bytes(val[8..12].try_into().unwrap())),
            8.. => (be(&val[4..8]), 0),
            _ => (be(val), 0),
        };
        let mut s = u.borrow_mut();
        if ifindex == 0 && addr == 0 {
            s.mc_index = 0;
            s.mc_addr = 0;
            return Ok(0);
        }
        let lo = crate::netlink::LO_INDEX;
        let dev = if ifindex != 0 {
            (ifindex == lo || (s.net == 0 && crate::netlink::links().iter().any(|l| l.index == ifindex))).then_some(ifindex)
        } else if addr >> 24 == 127 {
            Some(lo)
        } else {
            (s.net == 0 && net::is_eth_addr(addr)).then_some(crate::netlink::ETH_INDEX)
        };
        let dev = dev.ok_or(-EADDRNOTAVAIL)?;
        // むすんだ口とちがう口は EINVAL
        if s.dev_if != 0 && dev != s.dev_if {
            return Err(crate::why::inval());
        }
        s.mc_index = dev;
        s.mc_addr = addr;
        return Ok(0);
    }
    // IP_UNICAST_IF: 網の順の口の番号 (4 バイトだけ。0 はもとにもどす)。ない口は EADDRNOTAVAIL、口にむすんでいれば
    // EINVAL
    if opt == 50 {
        if val.len() != 4 {
            return Err(crate::why::inval());
        }
        let idx = u32::from_be_bytes(val[..4].try_into().unwrap()) as i32;
        let mut s = u.borrow_mut();
        if idx != 0 {
            if !crate::netlink::dev_exists(s.net, idx) {
                return Err(-EADDRNOTAVAIL);
            }
            if s.dev_if != 0 {
                return Err(crate::why::inval());
            }
        }
        s.uc_index = idx;
        return Ok(0);
    }
    let v: i32 = if val.len() >= 4 {
        i32::from_le_bytes(val[..4].try_into().unwrap())
    } else if !val.is_empty() {
        val[0] as i32
    } else {
        0
    };
    let mut s = u.borrow_mut();
    match opt {
        8 => s.pktinfo = v != 0,
        12 => s.recvttl = v != 0,
        13 => s.recvtos = v != 0,
        6 | 7 => {}
        11 => {
            s.recverr = v != 0;
            if v == 0 {
                s.errq.clear();
            }
        }
        15 => {
            if val.is_empty() {
                return Err(crate::why::inval());
            }
            s.freebind = v != 0;
        }
        3 => return Err(-ENOPROTOOPT),
        34 => {
            if val.is_empty() {
                return Err(crate::why::inval());
            }
            s.mc_loop = v != 0;
        }
        49 => {
            if val.is_empty() || (v != 0 && v != 1) {
                return Err(crate::why::inval());
            }
            s.mc_all = v != 0;
        }
        24 => s.bind_no_port = v != 0,
        // IP_LOCAL_PORT_RANGE: 4 バイトだけ。両方あれば、下の端は上の端まで
        51 => {
            let (lo, hi) = (v as u16, (v as u32 >> 16) as u16);
            if val.len() != 4 || lo != 0 && hi != 0 && lo > hi {
                return Err(crate::why::inval());
            }
            s.port_range = v as u32;
        }
        2 => {
            if val.is_empty() {
                return Err(crate::why::inval());
            }
            if v != -1 && !(1..=255).contains(&v) {
                return Err(crate::why::inval());
            }
            s.uc_ttl = v;
        }
        21 => {
            if val.is_empty() {
                return Err(crate::why::inval());
            }
            if !(0..=255).contains(&v) {
                return Err(crate::why::inval());
            }
            s.minttl = v as u8;
        }
        33 => {
            if s.tcp {
                return Err(crate::why::inval());
            }
            if val.is_empty() {
                return Err(crate::why::inval());
            }
            let v = if v == -1 { 1 } else { v };
            if !(0..=255).contains(&v) {
                return Err(crate::why::inval());
            }
            s.mc_ttl = v as u8;
        }
        10 => {
            if !(0..=5).contains(&v) {
                return Err(crate::why::inval());
            }
            s.pmtudisc = v as u8;
        }
        1 => {
            // TCP は ECN の 2 ビットを変えない
            let mut t = v as u8;
            if s.tcp {
                t = (t & !3) | (s.tos & 3);
            }
            s.tos = t;
        }
        _ => return Err(-ENOPROTOOPT),
    }
    Ok(0)
}

// ---- 閉じる ----

/// 最後の fd が閉じた (Linux の inet_release)
pub fn release(u: &InetRef) {
    sweep();
    {
        let mut s = u.borrow_mut();
        s.has_file = false;
        s.dead = true;
    }
    mc6_close(u);
    mc4_close(u);
    if u.borrow().tcp {
        tcp_close(u);
    } else {
        gone(u);
        put_port(u);
        ext_close(u);
        let mut s = u.borrow_mut();
        s.dq.clear();
        s.errq.clear();
        s.pending = None;
        s.state = St::Close;
    }
}

/// Linux の __tcp_close: listen していれば子を切る。読んでいないものがあれば RST、SO_LINGER 0 なら切る、
/// ほかは FIN。FIN_WAIT2 で残る (60 秒か TCP_LINGER2。そのあいだに相手が送ったら RST、FIN なら TIME_WAIT)
fn tcp_close(u: &InetRef) {
    let _p = crate::prof::span("inet:close");
    let st = {
        let mut s = u.borrow_mut();
        s.shutdown = BOTH;
        s.state
    };
    if st == St::Listen {
        u.borrow_mut().state = St::Close;
        listen_stop(u);
        destroy(u);
        return;
    }
    let unread = {
        let s = u.borrow();
        s.rq.iter().any(|seg| {
            let end = if seg.fin { seg.end().wrapping_sub(1) } else { seg.end() };
            after(end, s.copied_seq)
        })
    };
    u.borrow_mut().rq.clear();
    if u.borrow().state == St::Close {
        destroy(u);
        return;
    }
    let ext = u.borrow().ext;
    if let Some(h) = ext {
        // 読んでいないものがあるか SO_LINGER の 0 なら、FIN でなく RST (つなぐ途中はなにも送らない: net::orphan)
        let t = tcp_sock(h);
        let now = {
            let s = u.borrow();
            s.linger && s.linger_secs == 0
        };
        if (t.recv_queue() > 0 || now) && t.state() != tcp::State::SynSent {
            t.abort();
        }
        destroy(u);
        return;
    }
    let (linger, secs, linger2) = {
        let s = u.borrow();
        (s.linger, s.linger_secs, s.linger2)
    };
    if unread {
        u.borrow_mut().state = St::Close;
        send_reset(u);
        destroy(u);
        return;
    }
    if linger && secs == 0 {
        let _ = tcp_disconnect(u);
        destroy(u);
        return;
    }
    flush_cork(u);
    let fin = close_state(&mut u.borrow_mut());
    if fin {
        send_fin(u);
    }
    let st = u.borrow().state;
    match st {
        St::FinWait2 => {}
        St::Close => {
            destroy(u);
            return;
        }
        St::TimeWait => return,
        _ => {
            keep_orphan(u);
            return;
        }
    }
    if linger2 < 0 {
        u.borrow_mut().state = St::Close;
        send_reset(u);
        destroy(u);
        return;
    }
    let t = if linger2 > 0 { linger2 as u64 } else { FIN_TIMEOUT };
    u.borrow_mut().expires = ticks() + t * HZ;
    keep_orphan(u);
    arm(u);
    if is_tw(&u.borrow()) {
        gone(u);
    }
}

// ---- 時刻 (timer.rs から 5 tick ごと) ----

/// SYN のやりなおし (1、2、4 … 秒。TCP_SYNCNT 回やりなおしてだめなら ETIMEDOUT) と、FIN_WAIT2 / TIME_WAIT の終わり
pub fn tick() {
    ext_refill();
    let now = ticks();
    static REST: Bkl<u64> = Bkl::new(0);
    if now >= *REST.get() {
        *REST.get() = crate::timer::ticks_after(1_000_000_000);
        ext_rest();
        net::reap();
    }
    loop {
        let Some((&(at, k), _)) = timed().first_key_value() else { return };
        if at > now {
            return;
        }
        let w = timed().remove(&(at, k));
        let Some(u) = w.and_then(|w| w.upgrade()) else { continue };
        let (st, dead, next, exp, tries, syncnt) = {
            let mut s = u.borrow_mut();
            s.tkey = 0;
            (s.state, s.dead, s.syn_next, s.expires, s.syn_tries, if s.syncnt != 0 { s.syncnt } else { SYN_RETRIES })
        };
        match st {
            St::SynSent if next != 0 && now >= next => {
                if tries >= syncnt {
                    u.borrow_mut().err = -ETIMEDOUT;
                    tcp_done(&u);
                } else {
                    {
                        let mut s = u.borrow_mut();
                        s.syn_tries += 1;
                        s.syn_next = 0;
                    }
                    syn(&u, false);
                    notify(&u);
                }
            }
            St::TimeWait | St::FinWait2 if dead && exp != 0 && now >= exp => kill(&u),
            _ => {}
        }
        let fw_due = {
            let s = u.borrow();
            s.fw_next != 0 && now >= s.fw_next
        };
        if fw_due {
            fw_retransmit(&u);
        }
        let ack_due = {
            let s = u.borrow();
            s.ack_due != 0 && now >= s.ack_due
        };
        if ack_due {
            ct_seg(&u, crate::nfhook::ACK);
        }
        // まだ先の時刻があれば入れなおす (時刻が動いたもの、やりなおしの SYN がまた落とされたもの)
        arm(&u);
    }
}

// ---- fstat など (Linux の sockfs の inode) ----

pub fn stat(u: &InetRef) -> Stat {
    let s = u.borrow();
    Stat { dev: crate::vfs::encode_dev(crate::vfs::SOCK_DEV), ino: s.ino, uid: s.uid, gid: s.gid, atime: s.mtime, mtime: s.mtime, ctime: s.ctime, ..Stat::dev(0o140000 | s.mode, 0) }
}

pub fn touch(u: &InetRef, mtime: Option<u64>) {
    let mut s = u.borrow_mut();
    if let Some(t) = mtime {
        s.mtime = t;
    }
    s.ctime = crate::timer::stamp_ns();
}

pub fn owner(u: &InetRef) -> u32 {
    u.borrow().uid
}

pub fn chmod(u: &InetRef, mode: u32) -> R {
    let c = proc::current_cred_ref();
    let mut s = u.borrow_mut();
    if c.fsuid != s.uid && !c.capable(crate::cred::CAP_FOWNER) {
        return Err(-EPERM);
    }
    s.mode = mode & 0o7777;
    Ok(0)
}

pub fn owner_mode(u: &InetRef) -> (u32, u32, u32) {
    let s = u.borrow();
    (s.uid, s.gid, s.mode)
}

pub fn set_owner_mode(u: &InetRef, uid: Option<u32>, gid: Option<u32>, mode: u32) {
    let mut s = u.borrow_mut();
    if let Some(n) = uid {
        s.uid = n;
    }
    if let Some(g) = gid {
        s.gid = g;
    }
    s.mode = mode & 0o7777;
}

pub fn describe(u: &InetRef) -> String {
    alloc::format!("socket:[{}]", u.borrow().ino)
}

fn dotted(a: u32) -> String {
    alloc::format!("{}.{}.{}.{}", a >> 24, (a >> 16) & 255, (a >> 8) & 255, a & 255)
}

pub fn debug(u: &InetRef) -> String {
    let s = u.borrow();
    alloc::format!(
        "{} {:?} {}:{} -> {}:{} rq {} dq {} acceptq {} shutdown {} err {}{}",
        if s.tcp { "tcp" } else { "udp" },
        s.state,
        dotted(s.rcv_saddr),
        s.sport,
        dotted(s.daddr),
        s.dport,
        s.rcv_nxt.wrapping_sub(s.copied_seq),
        s.dq.len(),
        s.acceptq.len(),
        s.shutdown,
        s.err,
        if s.ext.is_some() { " ext" } else { "" }
    )
}

/// /proc/net/tcp と /proc/net/udp (Linux と同じ形。ss と netstat が読む)。inode は fstat のもの (fd のないもの、
/// TIME_WAIT は 0)
pub fn proc_net(want_tcp: bool) -> Result<String, i64> {
    proc_net_of(want_tcp, false)
}

/// /proc/net/tcp6 と udp6: AF_INET6 のもの (番地は 32 ビットずつ、Linux の s6_addr32 をホストの順で)
pub fn proc_net6(want_tcp: bool) -> Result<String, i64> {
    proc_net_of(want_tcp, true)
}

/// 一覧 (/proc/net/tcp と sock_diag) に見せる状態: 分けた NET にわたした口 (gate.rs) は、外からのつながりを受けるので LISTEN
fn shown_state(s: &Inet) -> St {
    if s.tcp && s.gate.is_some() { St::Listen } else { s.state }
}

fn proc_net_of(want_tcp: bool, v6: bool) -> Result<String, i64> {
    let hex4 = |a: u32| alloc::format!("{:08X}", a.swap_bytes());
    let hex6 = |a: u128| (0..4).map(|i| alloc::format!("{:08X}", ((a >> (96 - 32 * i)) as u32).swap_bytes())).collect::<String>();
    let mut out = String::new();
    // tcp4_seq_show と udp4_seq_show は 1 行を 149 (TMPSZ - 1) と 127 文字に空白でそろえる (seq_setwidth と seq_pad)。
    // tcp6 と udp6 はそろえない
    let width = if v6 { 0 } else if want_tcp { 149 } else { 127 };
    let mut put = |l: &str| crate::heap::line(&mut out, format_args!("{:<width$}\n", l.trim_end_matches('\n'), width = width));
    put(match (want_tcp, v6) {
        (true, false) => "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n",
        (false, false) => "   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n",
        (true, true) => "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n",
        (false, true) => "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n",
    })?;
    let netns = crate::ns::net().unwrap_or(0);
    let mut i = 0;
    for w in all().iter() {
        let Some(u) = w.upgrade() else { continue };
        let s = u.borrow();
        if s.tcp != want_tcp || s.net != netns || (!s.hashed && s.num == 0) || (s.family == AF_INET6) != v6 {
            continue;
        }
        // bind しただけのものと、つながりの終わったものは、Linux では TCP の表 (tcp_hashinfo) にいない
        let state = shown_state(&s);
        if want_tcp && state == St::Close {
            continue;
        }
        let (hex_l, hex_r) = if v6 {
            (hex6(local6(&s)), hex6(peer6(&s)))
        } else {
            (hex4(if s.rcv_saddr != 0 { s.rcv_saddr } else { s.saddr }), hex4(s.daddr))
        };
        let inode = if s.has_file { s.ino } else { 0 };
        // Linux の tw (TIME_WAIT と fd のない FIN_WAIT2) は持ち主を覚えていない
        let uid = if is_tw(&s) { 0 } else { s.uid };
        let line = if want_tcp && is_tw(&s) {
            // Linux の get_timewait4_sock: 待ち行列は 0、タイマは 3 (TIME_WAIT) とのこりの時間 (USER_HZ の tick)、
            // 数は 3、ほかの欄はない。ソケットの番地 (%pK) は Linux 7.4 では root でも 0
            let left = s.expires.saturating_sub(ticks()) * 100 / crate::timer::HZ;
            alloc::format!(
                "{:4}: {}:{:04X} {}:{:04X} {:02X} 00000000:00000000 03:{:08X} 00000000     0        0 0 3 0\n",
                i,
                hex_l,
                s.sport,
                hex_r,
                s.dport,
                s.state as u8,
                left
            )
        } else if want_tcp {
            let (rx, tx) = if state == St::Listen { (s.acceptq.len() as u32, 0) } else { tcp_queues(&s) };
            // get_tcp4_sock のおわりの欄: 数、番地 (0)、rto と ato (USER_HZ の tick)、quick と pingpong、cwnd、ssthresh。
            // listen とつなぎかけ (SYN) の rto ははじめの 1 秒 (TCP_TIMEOUT_INIT)、つながれば TCP_RTO_MIN の 200 ms
            // (aios がもう 1 度送るまでの時間も同じ)。ssthresh は listen なら Fast Open の待ち行列の長さ (0)、
            // ほかははじめの slow start のまま (-1: aios は輻輳の窓を持たない)
            let (rto, ssthresh) = match state {
                St::Listen => (100, 0),
                St::SynSent | St::SynRecv => (100, -1),
                _ => (20, -1),
            };
            alloc::format!(
                "{:4}: {}:{:04X} {}:{:04X} {:02X} {:08X}:{:08X} 00:00000000 00000000 {:5}        0 {} 1 0 {} 0 0 10 {}\n",
                i,
                hex_l,
                s.sport,
                hex_r,
                s.dport,
                state as u8,
                tx,
                rx,
                uid,
                inode,
                rto,
                ssthresh
            )
        } else {
            alloc::format!(
                "{:5}: {}:{:04X} {}:{:04X} {:02X} 00000000:{:08X} 00:00000000 00000000 {:5}        0 {} 2 0 0\n",
                i,
                hex_l,
                s.sport,
                hex_r,
                s.dport,
                s.state as u8,
                s.rmem,
                s.uid,
                inode
            )
        };
        put(&line)?;
        i += 1;
    }
    Ok(out)
}

/// TCP の受ける行列と送る行列のバイト (Linux の get_tcp4_sock と tcp_diag_get_info: まだ読んでいないもの (rcv_nxt -
/// copied_seq、負なら 0) と、相手がまだ受けていないもの (write_seq - snd_una: cork でためているものも))
fn tcp_queues(s: &Inet) -> (u32, u32) {
    ((s.rcv_nxt.wrapping_sub(s.copied_seq) as i32).max(0) as u32, s.wseq.wrapping_sub(ext_una(s)))
}

// ---- sock_diag (sockdiag.rs が ss に見せる inet_diag。Linux の tcp_diag.c と udp_diag.c のソケットの表を歩くところと、
// inet_diag_msg_common_fill、inet_diag_msg_attrs_fill、idiag_get_info) ----

/// sock_diag に見せる 1 つのソケット (inet_diag_msg と属性のもとになるもの)
pub struct Diag {
    pub family: u8,
    /// sk_state (tw は tw_substate: TIME_WAIT か、fd のない FIN_WAIT2)
    pub state: u8,
    /// Linux なら小さな tw になっているもの (属性は INET_DIAG_MARK だけ。uid と inode は 0)
    pub tw: bool,
    /// 自分と相手の番地 (網の順の 4 つの be32。IPv4 は頭の 1 つだけ: sk_rcv_saddr と sk_daddr。AF_INET6 は
    /// sk_v6_rcv_saddr と sk_v6_daddr: IPv4 のものは写した番地)
    pub src: [u32; 4],
    pub dst: [u32; 4],
    /// 表のポート (sk_num) と相手のポート (ホストの順)
    pub sport: u16,
    pub dport: u16,
    /// むすんだ口 (sk_bound_dev_if)
    pub dev_if: u32,
    /// IDIAG_TIMER_* と、やりなおした回数、のこりの ms
    pub timer: u8,
    pub retrans: u8,
    pub expires: u32,
    pub rqueue: u32,
    pub wqueue: u32,
    pub uid: u32,
    pub inode: u32,
    pub shutdown: u8,
    pub tos: u8,
    pub tclass: u8,
    pub v6only: bool,
    pub mark: u32,
    pub priority: u32,
    /// struct inet_diag_sockopt (2 バイトのビット)
    pub sockopt: [u8; 2],
    /// sk_get_meminfo の 9 つ (SO_MEMINFO と同じもの)
    pub skmem: Vec<u8>,
    /// SOCK_BINDPORT_LOCK (bind でポートを決めた: INET_DIAG_BC_AUTO の印)
    pub lock_port: bool,
}

/// IDIAG_TIMER_* (inet_diag.h)
const IDIAG_TIMER_ON: u8 = 1;
const IDIAG_TIMER_TIMEWAIT: u8 = 3;
const IDIAG_TIMER_DELACK: u8 = 5;

/// NET の TCP か UDP のソケット (作った順)。表にいるものだけ (/proc/net/tcp と同じ。TCP の CLOSE は bind した
/// ものだけ: Linux の bhash2 の bound-inactive)
pub fn diag_socks(netns: u64, tcp: bool) -> Vec<InetRef> {
    all()
        .iter()
        .filter_map(|w| w.upgrade())
        .filter(|u| {
            let s = u.borrow();
            s.tcp == tcp && s.net == netns && (s.hashed || s.num != 0) && !(tcp && s.state == St::Close && !s.hashed)
        })
        .collect()
}

/// ソケットの cookie (sock_gen_cookie: はじめて聞かれたときに決める。SO_COOKIE と同じもの)
pub fn diag_cookie(u: &InetRef) -> u64 {
    crate::socket::gen_cookie(&mut u.borrow_mut().sk)
}

/// sock_diag に見せるもの (common_fill、attrs_fill、tcp_diag_get_info と udp_diag_get_info、tcp_twsk_diag_fill)
pub fn diag(u: &InetRef) -> Diag {
    let s = u.borrow();
    let tw = s.tcp && is_tw(&s);
    let (src, dst) = diag_addrs(&s);
    let now = ticks();
    let ms = |t: u64| (t.saturating_sub(now) * 1000 / crate::timer::HZ).min(u32::MAX as u64) as u32;
    // タイマー: tw は TIME_WAIT のもの、listen の行列があふれてやりなおしているつなぎかけは再送、おくらせている ACK は
    // delayed ACK (aios はほかのタイマー (keepalive、再送、probe0) を持たない: /proc/net/tcp と同じ)
    let (timer, retrans, expires) = if tw {
        (IDIAG_TIMER_TIMEWAIT, 0, ms(s.expires))
    } else if s.tcp && s.state == St::SynSent && s.syn_next != 0 {
        (IDIAG_TIMER_ON, s.syn_tries.clamp(0, 255) as u8, ms(s.syn_next))
    } else if s.tcp && s.ack_due != 0 {
        (IDIAG_TIMER_DELACK, 0, ms(s.ack_due))
    } else {
        (0, 0, 0)
    };
    let (rqueue, wqueue) = if tw {
        (0, 0)
    } else if !s.tcp {
        (s.rmem as u32, 0)
    } else if shown_state(&s) == St::Listen {
        (s.acceptq.len() as u32, s.max_backlog)
    } else {
        tcp_queues(&s)
    };
    // inet_diag_sockopt: recverr is_icsk freebind hdrincl mc_loop transparent mc_all nodefrag (下のビットから)、
    // bind_address_no_port recverr_rfc4884 defer_connect
    let b = |v: bool, i: u8| (v as u8) << i;
    let sockopt = [b(s.recverr, 0) | b(s.tcp, 1) | b(s.freebind, 2) | b(s.mc_loop, 4) | b(s.mc_all, 6), b(s.bind_no_port, 0)];
    Diag {
        family: s.family as u8,
        state: shown_state(&s) as u8,
        tw,
        src,
        dst,
        sport: s.num,
        dport: s.dport,
        dev_if: s.dev_if as u32,
        timer,
        retrans,
        expires,
        rqueue,
        wqueue,
        uid: if tw { 0 } else { s.uid },
        inode: if tw || !s.has_file { 0 } else { s.ino as u32 },
        shutdown: s.shutdown,
        tos: s.tos,
        tclass: s.tclass as u8,
        v6only: s.v6only,
        mark: s.sk.mark,
        priority: s.priority,
        sockopt,
        skmem: crate::socket::meminfo(s.rmem, s.rcvbuf, 0, s.sndbuf, 36),
        lock_port: s.lock_port,
    }
}

/// 自分と相手の番地 (inet_diag_msg_common_fill: IPv4 は頭の 1 つだけ、AF_INET6 は IPv4 のものも写した番地)
fn diag_addrs(s: &Inet) -> ([u32; 4], [u32; 4]) {
    if s.family == AF_INET6 {
        let w = |a: u128| [(a >> 96) as u32, (a >> 64) as u32, (a >> 32) as u32, a as u32];
        (w(local6(s)), w(peer6(s)))
    } else {
        ([if s.rcv_saddr != 0 { s.rcv_saddr } else { s.saddr }, 0, 0, 0], [s.daddr, 0, 0, 0])
    }
}

/// 消えるソケットの知らせのもと (Linux の inet_diag_handler_get_info と、tcp_diag_get_info か udp_diag_get_info)
pub struct Gone {
    pub family: u8,
    pub tcp: bool,
    /// sk_state (TCP はみな CLOSE で消える。UDP はつないだものなら ESTABLISHED のまま)
    pub state: u8,
    pub src: [u32; 4],
    pub dst: [u32; 4],
    /// 名前のポート (inet_sport: ポートを手放しても残る) と相手のポート
    pub sport: u16,
    pub dport: u16,
    pub dev_if: u32,
    pub rqueue: u32,
    pub wqueue: u32,
    /// struct tcp_info (TCP だけ)
    pub info: Option<Vec<u8>>,
}

/// 消えたことを知らせる組 (sock_diag_destroy_group: SKNLGRP_INET_TCP_DESTROY から INET6_UDP_DESTROY) とネームスペース
pub fn diag_group(u: &InetRef) -> (u32, u64) {
    let s = u.borrow();
    ((if s.family == AF_INET6 { 3 } else { 1 }) + !s.tcp as u32, s.net)
}

pub fn diag_gone(u: &InetRef) -> Gone {
    let s = u.borrow();
    let (src, dst) = diag_addrs(&s);
    let (state, rqueue, wqueue, info) = if s.tcp {
        // tcp_done で CLOSE。inet_csk_destroy_sock の tcp_write_queue_purge で packets_out と icsk_backoff は 0
        let (r, w) = tcp_queues(&s);
        let mut t = tcp_info_of(&s);
        t.state = St::Close as u8;
        t.unacked = 0;
        t.backoff = 0;
        (St::Close as u8, r, w, Some(t.wire()))
    } else {
        // sk_wmem_alloc_get は消えるとき (sk_wmem_alloc が 0) には -1
        (s.state as u8, s.rmem as u32, u32::MAX, None)
    };
    Gone { family: s.family as u8, tcp: s.tcp, state, src, dst, sport: s.sport, dport: s.dport, dev_if: s.dev_if as u32, rqueue, wqueue, info }
}

/// struct tcp_info (getsockopt の TCP_INFO と NETLINK_SOCK_DIAG の INET_DIAG_INFO: tcpinfo.rs)。listen しているものは
/// accept を待つ数と backlog だけ、外 (eth0) のものは smoltcp の数えから
pub fn tcp_info(u: &InetRef) -> Vec<u8> {
    tcp_info_of(&u.borrow()).wire()
}

fn tcp_info_of(s: &Inet) -> crate::tcpinfo::Info {
    if s.state == St::Listen {
        return crate::tcpinfo::Info::listen(s.acceptq.len() as u32, s.max_backlog);
    }
    if let Some(h) = s.ext {
        return ext_tcp_info(s, h);
    }
    // lo の MTU (IPv4 は IP_MAX_MTU の 65535 まで)
    let pmtu = if s.v6 { 65536 } else { 65535 };
    s.ti.info(s.state as u8, s.mss_cache.max(0) as u32, pmtu, s.fw_hold.len() as u32, s.fw_tries, s.cork_buf.len() as u32)
}

/// TCP_CONGESTION の名前 (INET_DIAG_CONG)
pub fn tcp_cong(u: &InetRef) -> &'static str {
    crate::tcpinfo::CONG[u.borrow().ti.cong as usize]
}

/// 外 (eth0) の TCP の tcp_info: smoltcp の数え (vendor/smoltcp の aios_info)。smoltcp は輻輳の制御を持たない
/// (相手の窓まで送る) ので、cwnd は相手の窓の segment の数
fn ext_tcp_info(s: &Inet, h: SocketHandle) -> crate::tcpinfo::Info {
    use crate::tcpinfo::{Info, OPT_SACK, OPT_TS, OPT_WSCALE};
    let i = tcp_sock(h).aios_info();
    let a = i.stats;
    let mut t = Info::new(s.state as u8);
    t.app_limited = i.not_sent == 0;
    let mss = s.mss_cache.max(1) as u32;
    t.options = if i.timestamps { OPT_TS } else { 0 } | if i.sack { OPT_SACK } else { 0 } | if i.snd_wscale.is_some() { OPT_WSCALE } else { 0 };
    if let Some(ws) = i.snd_wscale {
        t.snd_ws = ws;
        t.rcv_ws = i.rcv_wscale;
    }
    t.rto = (i.rto * 1000).min(u32::MAX as u64) as u32;
    t.backoff = i.backoff;
    t.retransmits = i.backoff;
    t.ca_state = if i.loss { 4 } else if i.recovering { 3 } else if i.sacked > 0 { 1 } else { 0 };
    t.ato = if a.data_segs_in > 0 { 40_000 } else { 0 };
    t.snd_mss = mss;
    t.rcv_mss = if a.rcv_mss != 0 { a.rcv_mss } else { mss.min(536) };
    t.unacked = (i.in_flight as u32).div_ceil(mss);
    t.sacked = (i.sacked as u32).div_ceil(mss);
    // Linux の lost_out と retrans_out: 送りなおして返事を待つものは、両方に入る
    t.lost = if i.loss { t.unacked - t.sacked.min(t.unacked) } else { ((i.lost + if i.recovering { i.again } else { 0 }) as u32).div_ceil(mss) };
    t.retrans = (i.again as u32).div_ceil(mss);
    let now = net::now();
    let ack = a.last_ack_in;
    let ago = |x: Option<smoltcp::time::Instant>| match x.or(ack) {
        Some(x) => (now - x).total_millis().min(u32::MAX as u64) as u32,
        None => crate::tcpinfo::jiffies().wrapping_mul(4),
    };
    t.last_data_sent = ago(a.last_data_out);
    t.last_data_recv = ago(a.last_data_in);
    t.last_ack_recv = ago(a.last_ack_in);
    // eth0 の MTU
    t.pmtu = 1500;
    t.advmss = if a.advmss != 0 { a.advmss } else { mss };
    t.rtt = i.rtt * 1000;
    t.rttvar = i.rttvar * 1000;
    t.min_rtt = if i.min_rtt == u32::MAX { u32::MAX } else { i.min_rtt * 1000 };
    t.snd_wnd = i.snd_wnd as u32;
    t.rcv_wnd = i.rcv_wnd as u32;
    t.rcv_ssthresh = t.rcv_wnd;
    t.rcv_space = t.rcv_wnd;
    t.snd_cwnd = i.cwnd;
    t.snd_ssthresh = i.ssthresh;
    t.total_retrans = a.total_retrans;
    t.bytes_acked = a.bytes_acked;
    t.bytes_received = a.bytes_received + i.fin_received as u64;
    t.segs_out = a.segs_out;
    t.segs_in = a.segs_in;
    t.data_segs_out = a.data_segs_out;
    t.data_segs_in = a.data_segs_in;
    t.notsent_bytes = i.not_sent as u32 + s.cork_buf.len() as u32;
    t.bytes_sent = a.bytes_sent;
    t.bytes_retrans = a.bytes_retrans;
    t.dsack_dups = a.dsack_dups;
    t.reord_seen = i.overtaken;
    t.delivered = (a.data_segs_out.saturating_sub(a.total_retrans)).saturating_sub(t.unacked) + 1;
    if t.rtt != 0 {
        t.pacing_rate = crate::tcpinfo::pacing_rate(mss, t.snd_cwnd, t.unacked, t.rtt << 3);
        t.delivery_rate = mss as u64 * 1_000_000 / t.rtt as u64;
    }
    t
}

/// むすんだ口が合うか (inet_sk_bound_dev_eq: むすんでいなければどれでも)
fn dev_ok(s: &Inet, dif: i32) -> bool {
    s.dev_if == 0 || s.dev_if == dif
}

/// TCP の 1 つ (tcp_diag_find_one_icsk の inet_lookup と inet6_lookup): 自分が src:sport、相手が dst:dport のつながり
/// (TIME_WAIT も) を先に、なければ src:sport で listen しているもの。AF_INET6 で両方が写した番地なら IPv4 のもの
pub fn diag_find_tcp(netns: u64, v6: bool, src: u128, sport: u16, dst: u128, dport: u16, dif: i32) -> Option<InetRef> {
    let four = !v6 || (is_mapped(src) && is_mapped(dst));
    let conn = all().iter().filter_map(|w| w.upgrade()).find(|u| {
        let s = u.borrow();
        if !s.tcp || s.net != netns || matches!(s.state, St::Listen | St::Close) || s.num != sport || s.dport != dport || !dev_ok(&s, dif) {
            return false;
        }
        if four {
            let l = if s.rcv_saddr != 0 { s.rcv_saddr } else { s.saddr };
            !s.v6 && l == src as u32 && s.daddr == dst as u32
        } else {
            s.family == AF_INET6 && s.v6 && local6(&s) == src && peer6(&s) == dst
        }
    });
    conn.or_else(|| if four { lookup_listener(netns, src as u32, sport, dif) } else { lookup_listener6(netns, src, sport, dif) })
}

/// UDP の 1 つ (udp_diag_dump_one の __udp4_lib_lookup と __udp6_lib_lookup: 届いたものの送り元が src:sport、あて先が
/// dst:dport として受けるもの。src と dst は TCP と逆: Linux の昔からのまま)
pub fn diag_find_udp(netns: u64, v6: bool, src: u128, sport: u16, dst: u128, dport: u16, dif: i32) -> Option<InetRef> {
    if v6 {
        udp_lookup6(netns, src, sport, dst, dport, Some(dif))
    } else {
        udp_lookup(netns, src as u32, sport, dst as u32, dport, Some(dif))
    }
}

/// /proc/net/sockstat と snmp の数 (Linux の数えかた)
#[derive(Default)]
pub struct Counts {
    /// TCP: 表にいるもの (listen、つないでいる、つながった。bind しただけと TIME_WAIT はのぞく: sock_prot_inuse)
    pub inuse: usize,
    /// fd がなくなって、まだ終わっていないもの (FIN_WAIT1、CLOSING、LAST_ACK: tcp_orphan_count)
    pub orphan: usize,
    /// TIME_WAIT と、fd のない FIN_WAIT2 (Linux はどちらも小さな tw になる: tcp_time_wait)
    pub tw: usize,
    /// tw でない TCP のソケットすべて (tcp_sockets_allocated)
    pub alloc: usize,
    pub estab: usize,
    /// UDP: bind したもの
    pub udp: usize,
    /// UDP のソケットすべて (sockets: used に)
    pub udp_all: usize,
    /// AF_INET6 の TCP と UDP の inuse (/proc/net/sockstat6。Linux は prot ごとに数える: ほかの数は v4 と v6 で 1 つ)
    pub inuse6: usize,
    pub udp6: usize,
}

/// Linux なら小さな tw になっているもの: TIME_WAIT と、fd のない FIN_WAIT2 (aios ではどちらもふつうのソケット。
/// FIN_WAIT2 ののこる時間が TIME_WAIT より長いものは、Linux でもふつうのソケットのまま: tcp_close)
fn is_tw(s: &Inet) -> bool {
    s.state == St::TimeWait || (s.state == St::FinWait2 && s.dead && s.linger2 <= FIN_TIMEOUT as i32)
}

/// 数える
pub fn counts() -> Counts {
    let mut c = Counts::default();
    for w in all().iter() {
        let Some(u) = w.upgrade() else { continue };
        let s = u.borrow();
        let six = s.family == AF_INET6;
        if !s.tcp {
            c.udp_all += 1;
            if s.hashed {
                if six {
                    c.udp6 += 1;
                } else {
                    c.udp += 1;
                }
            }
            continue;
        }
        if is_tw(&s) {
            c.tw += 1;
            continue;
        }
        c.alloc += 1;
        if s.state != St::Close {
            if six {
                c.inuse6 += 1;
            } else {
                c.inuse += 1;
            }
            if s.dead {
                c.orphan += 1;
            }
        }
        if matches!(s.state, St::Established | St::CloseWait) {
            c.estab += 1;
        }
    }
    // 外への TCP の孤児 (inet のソケットはもうない: net.rs の orphan)
    let (live, tw) = net::orphan_counts();
    c.orphan += live;
    c.inuse += live;
    c.alloc += live;
    c.tw += tw;
    c
}

// ---- 外 (smoltcp) ----

// 箱は、窓として相手に約束する大きさで、メモリは中に入った分だけ (4 KiB から倍に: smoltcp の sized)。つながりかけも、つながって
// だまっているものも、中に何もなければ箱のメモリはない (Linux の sk_buff と同じく、来たものと送るものの分だけ)

/// 外の TCP の受ける箱のはじめの大きさ。相手は 1 往復に箱 1 つ分しか送れないので、遠い相手から速く来るものは広げる
/// (smoltcp の rx_want: Linux の tcp_rcv_space_adjust)
const EXT_RX: usize = 64 * 1024;
/// 送る箱のはじめの大きさ。こちらも 1 往復に箱 1 つ分しか送れないので、いっぱいになったら輻輳の窓に合わせて広げる
/// (ext_grow_tx)
const EXT_TX: usize = 32 * 1024;
/// 送る箱をどこまで広げるか (Linux の tcp_wmem[2])
const EXT_TX_MAX: usize = 4 << 20;
/// 受ける箱をどこまで広げるか (Linux の tcp_rmem[2] の半分が窓になるのと同じくらい: RAM の 256 分の 1 で、8 MiB まで)
const EXT_RX_MAX: usize = 8 << 20;

/// 受ける箱の上限。SO_RCVBUF を決めたソケットは、その半分 (残りの半分は、Linux では sk_buff の分)
fn ext_rx_max(s: &Inet) -> usize {
    let ram = crate::kalloc::npages() * crate::memlayout::PGSIZE;
    let max = if s.lock_rcvbuf { s.rcvbuf / 2 } else { ram / 256 };
    max.clamp(EXT_RX, EXT_RX_MAX)
}

/// 外の TCP のソケット (smoltcp の)
fn ext_socket(s: &Inet) -> tcp::Socket<'static> {
    let mut sock = tcp::Socket::sized(EXT_RX, EXT_TX);
    sock.set_rx_max(ext_rx_max(s));
    sock.set_congestion_control(ext_cong(s.ti.cong));
    sock
}

/// みなの箱をあわせて、広げるのはここまで (Linux の tcp_mem[1]: RAM の 16 分の 1)
fn ext_mem() -> usize {
    crate::kalloc::npages() * crate::memlayout::PGSIZE / 16
}

/// 1 秒ごと: 1 秒だまっているつながりの、からの箱のメモリを返す
fn ext_rest() {
    let Some(n) = net::get() else { return };
    // これをこえたら、どの箱も 1 ページまで (tcp_mem[2] は [1] の 1.5 倍)。来たものは捨てる
    tcp::aios_set_mem_max(ext_mem() / 2 * 3);
    let now = net::now();
    use smoltcp::socket::Socket;
    let quiet = |t: &tcp::Socket| {
        let i = t.aios_info().stats;
        i.last_data_in.max(i.last_data_out).is_none_or(|at| now - at >= smoltcp::time::Duration::from_secs(1))
    };
    n.sockets.change(
        |s| match s {
            Socket::Tcp(t) => t.aios_storage() > 0 && quiet(t),
            Socket::Udp(_) | Socket::Raw(_) | Socket::Icmp(_) => true,
            _ => false,
        },
        |s| match s {
            Socket::Tcp(t) => t.aios_rest(),
            Socket::Udp(s) => s.aios_rest(),
            Socket::Raw(s) => s.aios_rest(),
            Socket::Icmp(s) => s.aios_rest(),
            _ => {}
        },
    );
}

/// TCP_CONGESTION (tcpinfo::CONG の番号) の smoltcp の輻輳制御 (どちらも Linux と同じ、segment で数えるもの)
fn ext_cong(i: u8) -> tcp::CongestionControl {
    if crate::tcpinfo::CONG[i as usize] == "reno" {
        tcp::CongestionControl::Reno
    } else {
        tcp::CongestionControl::Cubic
    }
}

/// 送る箱がいっぱい: 広げる (Linux の tcp_sndbuf_expand: 2 × max(10, cwnd) の segment の大きさで、tcp_wmem[2] の
/// 4 MiB まで。SO_SNDBUF を決めたものは、その半分 (Linux の sk_sndbuf は 2 倍で、半分は sk_buff の分) まで)。みなの
/// 箱のメモリをあわせて RAM の 16 分の 1 まで (ext_grow と同じ)。広げたら true
fn ext_grow_tx(u: &InetRef, h: SocketHandle) -> bool {
    let t = tcp_sock(h);
    let i = t.aios_info();
    let cap = t.send_capacity();
    let seg = i.remote_mss.clamp(1, 1460);
    let nr = (i.cwnd.min(1 << 20) as usize).max(crate::tcpinfo::INIT_CWND as usize);
    let want = {
        let mut s = u.borrow_mut();
        if s.lock_sndbuf {
            (s.sndbuf / 2).min(EXT_TX_MAX)
        } else {
            // Linux の per_mss: 1 segment の skb の大きさ (established と同じ)
            let per = (seg + 576).next_power_of_two() + 256;
            s.sndbuf = s.sndbuf.max((2 * nr * per).min(EXT_TX_MAX));
            (2 * nr * seg).min(EXT_TX_MAX)
        }
    };
    // 4 分の 1 より多く広がるときだけ
    if want < cap + cap / 4 {
        return false;
    }
    if tcp::aios_mem() + want - cap > ext_mem() {
        return false;
    }
    tcp_sock(h).grow_tx(want);
    true
}

/// 受ける箱を、足りなければ広げる (読んだすぐあと)。みなの箱のメモリをあわせて RAM の 16 分の 1 まで (Linux の tcp_mem の pressure)
fn ext_grow(h: SocketHandle) {
    let Some(want) = tcp_sock(h).rx_want() else { return };
    if tcp::aios_mem() + want <= ext_mem() {
        tcp_sock(h).grow_rx(want);
    }
}

fn tcp_sock(h: SocketHandle) -> &'static mut tcp::Socket<'static> {
    net::get().unwrap().sockets.get_mut::<tcp::Socket>(h)
}

fn udp_sock(h: SocketHandle) -> &'static mut udp::Socket<'static> {
    net::get().unwrap().sockets.get_mut::<udp::Socket>(h)
}

/// 外から届きうるか (分けていない NET で、0.0.0.0 か eth0 のアドレスに bind したもの。IPv6 は :: か eth0 の IPv6 の
/// 番地に bind したもの)
fn reachable_from_outside(s: &Inet) -> bool {
    // 分けた NET の中のもの: 外の口をわたされたポートだけ
    if s.net != 0 {
        return gate_of(s.net, s.tcp, s.num).is_some_and(|h| h.try_borrow().is_ok_and(|h| h.net == 0 && reachable_from_outside(&h)));
    }
    if net::get().is_none() || (s.dev_if != 0 && s.dev_if != crate::netlink::ETH_INDEX) {
        return false;
    }
    if s.v6 || (s.family == AF_INET6 && s.v6only) {
        return s.rcv6 == 0 || (s.rcv6 != LOOPBACK6 && crate::addrconf::is_mine(s.rcv6));
    }
    net::is_eth_addr(s.rcv_saddr) || s.rcv_saddr == 0
}

/// smoltcp の番地
fn ip6(a: u128) -> IpAddress {
    IpAddress::Ipv6(Ipv6Address::from_bits(a))
}

fn ext_connect(u: &InetRef) -> Result<(), i64> {
    let n = net::get().ok_or(-ENETUNREACH)?;
    let (netns, daddr, dport, mut sport, v6, saddr6, daddr6) = {
        let s = u.borrow();
        (s.net, s.daddr, s.dport, s.num, s.v6, s.saddr6, s.daddr6)
    };
    if netns != 0 {
        if v6 || !crate::gate::may_send(netns, daddr, Some(dport)) {
            return Err(-ENETUNREACH);
        }
        sport = out_port(u, true)?;
    }
    let h = n.sockets.add(ext_socket(&u.borrow()));
    // IPv6 は送り元も決めて (route6 がえらんだもの)
    let local = IpListenEndpoint { addr: v6.then(|| ip6(saddr6)), port: sport };
    let ep = if v6 { IpEndpoint::new(ip6(daddr6), dport) } else { IpEndpoint::new(IpAddress::Ipv4(ipv4(daddr)), dport) };
    if n.sockets.get_mut::<tcp::Socket>(h).connect(n.iface.context(), ep, local).is_err() {
        n.sockets.remove(h);
        u.borrow_mut().out = None;
        return Err(crate::why::inval());
    }
    net::belongs(h, Some(wake_of(u)));
    {
        let mut s = u.borrow_mut();
        s.ext = Some(h);
        ext_give_up(&s);
        if !s.v6 && (s.saddr == 0 || s.saddr >> 24 == 127) {
            let src = net::src4(daddr);
            s.saddr = src;
            s.rcv_saddr = src;
        }
    }
    net::poll();
    Ok(())
}

/// 相手が答えないとき、いつあきらめるか (Linux の tcp_write_timeout) を smoltcp に: SYN は TCP_SYNCNT、つながったあとは
/// tcp_retries2 (どちらも TCP_USER_TIMEOUT があればその時間)。SO_KEEPALIVE なら、何も来ないときに聞く間と回数も
fn ext_give_up(s: &Inet) {
    let Some(h) = s.ext.filter(|_| s.tcp) else { return };
    let syn_retries = if s.syncnt != 0 { s.syncnt } else { SYN_RETRIES } as u8;
    let user_timeout = (s.user_timeout != 0).then(|| smoltcp::time::Duration::from_millis(s.user_timeout as u64));
    let keepalive = s.keepalive.then(|| {
        let [idle, intvl, cnt] = crate::netconf::get(s.net).keepalive;
        let secs = |v: i32, d: i32| smoltcp::time::Duration::from_secs(if v != 0 { v } else { d } as u64);
        (secs(s.keepidle, idle), secs(s.keepintvl, intvl), if s.keepcnt != 0 { s.keepcnt } else { cnt } as u8)
    });
    tcp_sock(h).set_give_up(Some(tcp::AiosGiveUp { syn_retries, retries: TCP_RETRIES2, orphan: false, user_timeout, keepalive }));
}

/// smoltcp が決めたこちらのアドレスを (IPv4 なら v4 の欄、IPv6 なら v6 の欄)
fn set_local(s: &mut Inet, a: IpAddress) {
    match a {
        IpAddress::Ipv4(a) => {
            s.saddr = u32::from_be_bytes(a.octets());
            s.rcv_saddr = s.saddr;
        }
        IpAddress::Ipv6(a) => {
            s.saddr6 = a.to_bits();
            s.rcv6 = s.saddr6;
        }
    }
}

/// smoltcp の TCP の状態をこちらに映す
fn ext_sync(u: &InetRef) {
    let (h, st) = {
        let s = u.borrow();
        if !s.tcp {
            return;
        }
        let Some(h) = s.ext else { return };
        (h, s.state)
    };
    net::glance();
    let t = tcp_sock(h);
    let ts = t.state();
    let changed = {
        let mut s = u.borrow_mut();
        match (st, ts) {
            (St::SynSent, tcp::State::SynSent | tcp::State::SynReceived) => false,
            (St::SynSent, tcp::State::Closed) => {
                // RST か、答えのないもの (ICMP のエラーで止めたものは、そのエラーのまま)
                if s.err == 0 {
                    s.err = if t.ended() == Some(tcp::AiosEnd::TimedOut) { -ETIMEDOUT } else { -ECONNREFUSED };
                }
                unhash(&mut s);
                s.state = St::Close;
                s.shutdown = BOTH;
                true
            }
            (St::SynSent, _) => {
                s.state = St::Established;
                s.was_conn = true;
                s.mss_cache = if s.v6 { 1440 } else { 1460 } - 12;
                if !s.lock_sndbuf {
                    s.sndbuf = s.sndbuf.max(87040);
                }
                if let Some(ep) = t.local_endpoint() {
                    set_local(&mut s, ep.addr);
                }
                true
            }
            // 相手が答えなくなった (tcp_write_err) か、RST が届いた (tcp_reset)
            (St::Established | St::FinWait1 | St::FinWait2 | St::CloseWait | St::Closing | St::LastAck, tcp::State::Closed) if t.ended().is_some() => {
                // FIN のあと (CLOSE_WAIT) なら EPIPE で、読むほうは 0 のまま
                s.done |= t.aios_info().fin_received;
                s.err = match t.ended() {
                    Some(tcp::AiosEnd::TimedOut) => -ETIMEDOUT,
                    _ if s.done => -EPIPE,
                    _ => -ECONNRESET,
                };
                unhash(&mut s);
                s.state = St::Close;
                s.shutdown = BOTH;
                true
            }
            (St::Established | St::FinWait1 | St::FinWait2 | St::CloseWait, _) if !t.may_recv() && s.shutdown & RCV == 0 => {
                s.shutdown |= RCV;
                s.done = true;
                if s.state == St::Established {
                    s.state = St::CloseWait;
                }
                true
            }
            (St::Established | St::CloseWait, tcp::State::Closed) => {
                unhash(&mut s);
                s.state = St::Close;
                s.shutdown = BOTH;
                true
            }
            _ => false,
        }
    };
    if changed {
        notify(u);
    }
}

/// ext_recv が読んだもの
fn ext_got(u: &InetRef, got: Vec<u8>) -> Recv {
    let mut r = Recv::new();
    r.ret = got.len();
    r.data = got;
    // 受けた時刻 (tcp_recv_timestamp): smoltcp は受けたときの時刻を持たないので、読んだときの時刻
    let s = u.borrow();
    if r.ret > 0 && s.sk.netstamp() {
        crate::socket::rx_cmsgs(&s.sk, crate::timer::epoch_ns(), None, None, &mut r.cmsgs);
    }
    drop(s);
    r
}

fn ext_recv(u: &InetRef, len: usize, flags: u64, nonblock: bool) -> Result<Recv, i64> {
    let nb = nonblock || flags & MSG_DONTWAIT != 0;
    let peek = flags & MSG_PEEK != 0;
    let mut end = None;
    // 待つのは、SO_RCVLOWAT か、MSG_WAITALL ならみなそろうまで (sock_rcvlowat)
    let target = rcvlowat(&u.borrow(), flags & MSG_WAITALL != 0, len).min(len);
    let mut got: Vec<u8> = Vec::new();
    loop {
        ext_sync(u);
        let Some(h) = u.borrow().ext else {
            if got.is_empty() {
                return Err(-ENOTCONN);
            }
            return Ok(ext_got(u, got));
        };
        let t = tcp_sock(h);
        let mut more = false;
        if t.can_recv() {
            let k = got.len();
            // 見るだけなら、はじめから
            let at = if peek { 0 } else { k };
            got.resize(at + (len - at).min(EXT_RX), 0);
            let r = if peek { t.peek_slice(&mut got[at..]) } else { t.recv_slice(&mut got[at..]) };
            let Ok(n) = r else {
                got.truncate(k);
                if k == 0 {
                    return Err(-ECONNRESET);
                }
                return Ok(ext_got(u, got));
            };
            got.truncate(at + n);
            if !peek {
                ext_grow(h);
                net::poll();
            }
            more = !peek && tcp_sock(h).can_recv();
        }
        if got.len() >= target || (peek && got.len() >= t.recv_capacity()) {
            return Ok(ext_got(u, got));
        }
        if more {
            continue;
        }
        if !got.is_empty() {
            // 少しは読めた: つづきが来ないなら、そこまで
            let s = u.borrow();
            let stop = nb || !t.may_recv() || s.err != 0 || s.shutdown & RCV != 0;
            let timeo = s.rcvtimeo;
            drop(s);
            if stop || wait(key(u), timeo, 0, &mut end).is_err() {
                return Ok(ext_got(u, got));
            }
            continue;
        }
        // Linux の tcp_recvmsg_locked の順: FIN が届いていれば 0、エラー、それから shutdown
        if u.borrow().done && !t.may_recv() {
            return Ok(Recv::new());
        }
        let e = take_err(u);
        if e != 0 {
            return Err(e);
        }
        if !t.may_recv() {
            return Ok(Recv::new());
        }
        if nb {
            return Err(-EAGAIN);
        }
        let timeo = u.borrow().rcvtimeo;
        wait(key(u), timeo, 0, &mut end)?;
    }
}

/// eth0 の TCP の sendmsg (smoltcp の送りの行列に書く)。txf は送るときの時刻の印: 書いたところの終わりにつける
/// (ext_ts_mark。みな書けたなら、出す poll の前に)
fn ext_send(u: &InetRef, src: &Src, len: usize, flags: u64, nb: bool, txf: u32) -> R {
    let mut done = 0;
    let mut marked = false;
    let mut end = None;
    let r = loop {
        if done >= len {
            break Ok(done as i64);
        }
        let Some(h) = u.borrow().ext else { break Err(-ENOTCONN) };
        let t = tcp_sock(h);
        if !t.may_send() {
            break if done > 0 { Ok(done as i64) } else { Err(stream_error(u, flags, -EPIPE)) };
        }
        if t.can_send() {
            // 箱の空いているところまで (いちどに写すのは 256 KiB まで)
            let n = (len - done).min((t.send_capacity() - t.send_queue()).clamp(1, 256 << 10));
            let data = match take(src, done, n) {
                Ok(d) => d,
                Err(e) => break Err(e),
            };
            let Ok(k) = t.send_slice(&data) else { break Err(-EPIPE) };
            if k == 0 && !data.is_empty() && t.send_queue() == 0 {
                // 箱のメモリがない
                break if done > 0 { Ok(done as i64) } else { Err(-ENOMEM) };
            }
            done += k;
            {
                let mut s = u.borrow_mut();
                s.wseq = s.wseq.wrapping_add(k as u32);
            }
            if txf != 0 && done == len {
                ext_ts_mark(u, txf);
                marked = true;
            }
            net::poll();
            continue;
        }
        if ext_grow_tx(u, h) {
            continue;
        }
        if nb {
            break if done > 0 { Ok(done as i64) } else { Err(-EAGAIN) };
        }
        let timeo = u.borrow().sndtimeo;
        if let Err(e) = wait(key(u), timeo, 0, &mut end) {
            break if done > 0 { Ok(done as i64) } else { Err(e) };
        }
    };
    if txf != 0 && done > 0 && !marked {
        ext_ts_mark(u, txf);
    }
    r
}

/// eth0 の TCP (smoltcp) の送るときの時刻を待っているソケット (tx_ts に送りがあるもの): 出たフレームは tx_ts_frame から
/// tcp_ts_frame に、相手が受けたかは poll のあとの ext_ts_poll で
static TCP_TS: Bkl<Vec<W>> = Bkl::new(Vec::new());

/// eth0 の TCP の送ったバイトのうち、相手が受けたところまでの数え (smoltcp の送りの行列にのこっているもの (まだ ACK の
/// 来ないもの) を書いた数えから引く)。中どうしのものは una
fn ext_una(s: &Inet) -> u32 {
    match s.ext.filter(|_| s.tcp) {
        Some(h) => s.wseq.wrapping_sub(tcp_sock(h).send_queue() as u32),
        None => s.una,
    }
}

/// eth0 の TCP の送り (smoltcp に書いたところまで) に送るときの時刻の印 (Linux の tcp_tx_timestamp): end は書いた
/// バイトの数え、seq はその TCP の番号 (smoltcp の送りの行列のはじめの番号と長さから)
fn ext_ts_mark(u: &InetRef, txf: u32) {
    let Some(h) = u.borrow().ext else { return };
    let t = tcp_sock(h);
    let seq = t.local_seq_no().wrapping_add(t.send_queue() as u32);
    let end = u.borrow().wseq;
    u.borrow_mut().tx_ts.push_back(TxTs {
        end,
        tx: txf,
        sent: false,
        seg: Vec::new(),
        seq,
    });
    let q = TCP_TS.get();
    if !q.iter().any(|w| w.ptr_eq(&Rc::downgrade(u))) {
        q.push(Rc::downgrade(u));
    }
    net::TXTS_WAIT.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// eth0 に出た TCP のフレーム (MAC の頭から): 送るときの時刻を待っている送りの最後のバイトをふくむものなら SCHED と
/// SND を (__dev_queue_xmit と start_xmit の skb_tx_timestamp: 口は eth0、中身はフレームの写し)。ACK の知らせに写す
/// segment の中身もとっておく
fn tcp_ts_frame(f: &[u8]) {
    let Some((sport, dst, dport, seq, pay)) = tcp_frame(f) else { return };
    if pay.is_empty() {
        return;
    }
    let socks: Vec<InetRef> = TCP_TS.get().iter().filter_map(|w| w.upgrade()).collect();
    for u in socks {
        let Some(h) = u.try_borrow().ok().and_then(|s| s.ext) else { continue };
        let t = tcp_sock(h);
        let ends = t.local_endpoint().zip(t.remote_endpoint());
        let Some((l, r)) = ends else { continue };
        let raddr = match r.addr {
            IpAddress::Ipv4(a) => u32::from_be_bytes(a.octets()) as u128,
            IpAddress::Ipv6(a) => a.to_bits(),
        };
        if (l.port, raddr, r.port) != (sport, dst, dport) {
            continue;
        }
        let mut any = false;
        loop {
            let hit = {
                let s = u.borrow();
                let inside = |x: &TxTs| (x.seq.wrapping_sub(1).wrapping_sub(seq) as usize) < pay.len();
                s.tx_ts.iter().position(|x| !x.sent && inside(x)).map(|i| (i, s.tx_ts[i].end, s.tx_ts[i].tx))
            };
            let Some((i, end, tx)) = hit else { break };
            for (bit, info) in [(TS_TX_SCHED, 1), (TS_TX_SOFTWARE, 0)] {
                if tx & bit != 0 {
                    tcp_ts_push(&u, info, end, f.to_vec(), crate::netlink::ETH_INDEX as u32);
                    any = true;
                }
            }
            let mut s = u.borrow_mut();
            s.tx_ts[i].sent = true;
            if tx & TS_TX_ACK != 0 {
                s.tx_ts[i].seg = pay.to_vec();
            }
        }
        if any {
            notify(&u);
        }
        break;
    }
}

/// TCP のフレーム (MAC の頭から) の (送り元のポート, あて先, そのポート, 番号, 中身)。IPv4 は断片でないものだけ
fn tcp_frame(f: &[u8]) -> Option<(u16, u128, u16, u32, &[u8])> {
    let ip = f.get(14..)?;
    let (dst, l4) = match u16::from_be_bytes([*f.get(12)?, *f.get(13)?]) {
        0x0800 if ip.len() >= 20 && ip[9] == 6 && u16::from_be_bytes([ip[6], ip[7]]) & 0x3fff == 0 => {
            let tot = (u16::from_be_bytes([ip[2], ip[3]]) as usize).min(ip.len());
            let dst = u32::from_be_bytes(ip[16..20].try_into().ok()?) as u128;
            (dst, ip.get((ip[0] & 15) as usize * 4..tot)?)
        }
        0x86dd if ip.len() >= 40 => {
            let (thoff, proto, _) = crate::nfhook::v6_l4(ip)?;
            if proto != 6 {
                return None;
            }
            let tot = (40 + u16::from_be_bytes([ip[4], ip[5]]) as usize).min(ip.len());
            (u128::from_be_bytes(ip[24..40].try_into().ok()?), ip.get(thoff..tot)?)
        }
        _ => return None,
    };
    if l4.len() < 20 {
        return None;
    }
    let pay = l4.get((l4[12] >> 4) as usize * 4..)?;
    let seq = u32::from_be_bytes(l4[4..8].try_into().ok()?);
    Some((u16::from_be_bytes([l4[0], l4[1]]), dst, u16::from_be_bytes([l4[2], l4[3]]), seq, pay))
}

/// poll のあとで (net.rs): eth0 の TCP の送るときの時刻を待っているソケットの、相手が受けたところ (ext_una) までの送り
/// の ACK を出す。閉じたもの (smoltcp のものを手放した) は忘れる
pub fn ext_ts_poll() {
    if TCP_TS.get().is_empty() {
        return;
    }
    let list = core::mem::take(TCP_TS.get());
    let mut keep = Vec::new();
    for w in list {
        let Some(u) = w.upgrade() else { continue };
        let Ok(mut s) = u.try_borrow_mut() else {
            keep.push(w);
            continue;
        };
        if s.ext.is_none() {
            s.tx_ts.clear();
            continue;
        }
        s.una = ext_una(&s);
        drop(s);
        tx_ts_acked(&u);
        if !u.borrow().tx_ts.is_empty() {
            keep.push(w);
        }
    }
    TCP_TS.get().extend(keep);
    if TCP_TS.get().is_empty() && TX_WAIT.get().is_empty() {
        net::TXTS_WAIT.store(false, core::sync::atomic::Ordering::Relaxed);
    }
}

/// smoltcp のものを手放す (TCP は FIN を送り終わるまで net.rs が持つ)
fn ext_close(u: &InetRef) {
    let net;
    let (h, l, tcp) = {
        let mut s = u.borrow_mut();
        net = s.net;
        s.out = None;
        (s.ext.take(), s.ext_listen.take(), s.tcp)
    };
    let Some(n) = net::get() else { return };
    if let Some(h) = h {
        if tcp {
            net::orphan(h, net);
        } else {
            n.sockets.remove(h);
        }
    }
    l.into_iter().flatten().for_each(|h| drop(n.sockets.remove(h)));
}

/// むすぶ口を変えた (Linux の sk_prot->rehash): 外から届くかが変われば、bind した UDP と listen しているものの
/// smoltcp のソケットを作るか閉じる
fn ext_rebind(u: &InetRef) {
    let (tcp, listen, num, reach, has) = {
        let s = u.borrow();
        (s.tcp, s.state == St::Listen, s.num, reachable_from_outside(&s), if s.tcp { s.ext_listen.is_some() } else { s.ext.is_some() })
    };
    if num == 0 || (tcp && !listen) || reach == has {
        return;
    }
    if reach {
        if tcp { ext_listen(u) } else { ext_udp_bind(u) }
        return;
    }
    let h = {
        let mut s = u.borrow_mut();
        if !tcp {
            s.out = None;
        }
        if tcp { s.ext_listen.take().unwrap_or_default() } else { s.ext.take().into_iter().collect() }
    };
    if let Some(n) = net::get() {
        h.into_iter().for_each(|h| drop(n.sockets.remove(h)));
    }
}

/// UDP の外との口: bind したポートで smoltcp の UDP のソケットを
fn ext_udp_bind(u: &InetRef) {
    let (ok, port) = {
        let s = u.borrow();
        (!s.tcp && s.ext.is_none() && s.num != 0 && reachable_from_outside(&s), s.num)
    };
    if ok {
        let gate = { let s = u.borrow(); if s.net != 0 { gate_of(s.net, false, port) } else { None } };
        ext_udp_open(u, gate.map_or(port, |h| h.borrow().num));
    }
}

fn ext_udp_open(u: &InetRef, port: u16) {
    let (ttl, version) = {
        let s = u.borrow();
        let v4 = s.family != AF_INET6 || s.net != 0;
        (s.uc_ttl, if v4 { Some(IpVersion::Ipv4) } else { s.v6only.then_some(IpVersion::Ipv6) })
    };
    let Some(n) = net::get() else { return };
    // どちらも IPv6 のいちばん大きいデータグラム (65527) が入るように。受けるほうは、読み手が起きるまでにつづけて来る分も
    // (Linux の rcvbuf は 212992)。メモリは中に入った分だけ (返すのは ext_rest)
    let sock = udp::Socket::new(udp::PacketBuffer::sized(128, 128 * 1024), udp::PacketBuffer::sized(16, 64 * 1024));
    let h = n.sockets.add(sock);
    if udp_sock(h).bind(IpListenEndpoint { addr: None, port }).is_err() {
        n.sockets.remove(h);
        return;
    }
    udp_sock(h).set_hop_limit(if ttl > 0 { Some(ttl as u8) } else { None });
    udp_sock(h).set_version(version);
    // ポートが変わっていれば、口も (数は、進んだままに)
    {
        let mut s = u.borrow_mut();
        let old = s.wake.take().map_or(0, |w| w.count());
        s.generation += old;
    }
    net::belongs(h, Some(wake_of(u)));
    u.borrow_mut().ext = Some(h);
    // 外との口のないうちから眠っている人は、口でも待つように
    notify(u);
}

/// 外から届いた UDP をこちらの行列に。同じポートのソケットがいくつもあれば、smoltcp はそのどれか 1 つに渡すだけなので、
/// みなの箱を見て、受けるはずのもの (udp_lookup: つないだ相手、bind した番地) に分ける。だれも受けないもの (つないだ
/// 相手でない人からのものなど) は捨てる
fn ext_udp_pull(u: &InetRef) {
    let (netns, port, own, shared) = {
        let s = u.borrow();
        let Some(h) = s.ext.filter(|_| !s.tcp) else { return };
        (s.net, s.num, h, s.net == 0 || reachable_from_outside(&s))
    };
    net::glance();
    // 分けた NET の中のものの外のポートは、そのソケットだけのもの (gate_udp)。口をわたされたポートなら、みなのもの
    let boxes: Vec<SocketHandle> = match ports().get(&(netns, false, port)) {
        _ if !shared => alloc::vec![own],
        Some(v) => v.values().filter_map(|w| w.upgrade()).filter_map(|o| o.borrow().ext).collect(),
        None => return,
    };
    for h in boxes {
        loop {
            let Ok((data, meta)) = udp_sock(h).recv() else { break };
            let (data, sport) = (data.to_vec(), meta.endpoint.port);
            match meta.endpoint.addr {
                IpAddress::Ipv4(a) => {
                    let to = meta.local_address.and_then(|l| if let IpAddress::Ipv4(x) = l { Some(u32::from_be_bytes(x.octets())) } else { None }).unwrap_or_else(eth);
                    let from = u32::from_be_bytes(a.octets());
                    if netns != 0 { gate_udp_rx(u, data, from, sport, to) } else { ext_udp_rx4(data, from, sport, to, port) }
                }
                IpAddress::Ipv6(a) => {
                    let Some(IpAddress::Ipv6(to)) = meta.local_address else { continue };
                    let (from, to) = (a.to_bits(), to.to_bits());
                    let Some(r) = udp_lookup6(0, from, sport, to, port, Some(crate::netlink::ETH_INDEX)) else { continue };
                    let d = Dgram { from: (LOOPBACK4_IPV6, sport), to: LOOPBACK4_IPV6, v6: Some((from, to)), ..ext_dgram(data) };
                    ext_udp_rx(r, d, port);
                }
            }
        }
    }
}

/// 外から届いた IPv4 の UDP を、受けるソケットに。ブロードキャストなら、受けられるものみなに (__udp4_lib_mcast_deliver)
fn ext_udp_rx4(data: Vec<u8>, from: u32, sport: u16, to: u32, port: u16) {
    if is_broadcast(to) {
        return udp4_mcast_deliver(0, from, sport, to, port, &data, 64, 0, Rx::Eth(1), (0, 0));
    }
    if let Some(r) = udp_lookup(0, from, sport, to, port, Some(crate::netlink::ETH_INDEX)) {
        ext_udp_rx(r, Dgram { from: (from, sport), to, ..ext_dgram(data) }, port);
    }
}

/// 外から届いた UDP を、分けた NET の中の u に: 出てよいところからのもので、connect したものは、その相手からのものだけ。口を
/// わたされたポートなら、どこからでも、中でそのポートに bind しているもののうちの受けるはずのものに
fn gate_udp_rx(u: &InetRef, data: Vec<u8>, from: u32, sport: u16, to: u32) {
    let (net, port, ok, shared) = {
        let s = u.borrow();
        let other = s.state == St::Established && s.dport != 0 && (s.daddr, s.dport) != (from, sport);
        (s.net, s.num, !other && crate::gate::may_send(s.net, from, Some(sport)), reachable_from_outside(&s))
    };
    let r = if shared {
        let mine = [to, crate::gate::me(net).unwrap_or(LOOPBACK), LOOPBACK];
        mine.iter().find_map(|&a| udp_lookup(net, from, sport, a, port, Some(crate::netlink::LO_INDEX)))
    } else {
        ok.then(|| u.clone())
    };
    if let Some(r) = r {
        ext_udp_rx(r, Dgram { from: (from, sport), to, ..ext_dgram(data) }, port);
    }
}

/// 外から届いたデータグラム (番地はまだ)
fn ext_dgram(data: Vec<u8>) -> Dgram {
    let truesize = udp_truesize(data.len());
    Dgram { data, from: (0, 0), to: 0, v6: None, tos: 0, ttl: 64, truesize, ifindex: crate::netlink::ETH_INDEX as u32, tstamp: 0, mark: 0, prio: 0 }
}

/// 外から届いたデータグラムを r (SO_REUSEPORT の組なら、そこからえらんだもの) の行列に
fn ext_udp_rx(r: InetRef, mut d: Dgram, port: u16) {
    let e = match d.v6 {
        Some((from, to)) => crate::nfhook::Ends::V6(from, to),
        None => crate::nfhook::Ends::V4(d.from.0, d.to),
    };
    let sport = d.from.1;
    let r = reuse_pick(r, e, sport, port, &d.data, d.tos, d.ttl, 0);
    {
        let mut s = r.borrow_mut();
        let Some(k) = udp_filter(&s, e, sport, port, &d.data, d.tos, d.ttl, Rx::Eth(0), 0) else { return };
        if s.rmem + d.truesize > s.rcvbuf && s.rmem != 0 {
            return;
        }
        // 口をわたされたポートに、出てよいところでないところから: 答えてよい相手として覚える
        if s.net != 0 && !crate::gate::may_send(s.net, d.from.0, Some(sport)) {
            hear(&mut s, d.from, None);
        }
        d.data.truncate(k);
        d.tstamp = rx_time(&s);
        s.rmem += d.truesize;
        s.dq.push_back(d);
    }
    notify(&r);
    wake_async(&r, crate::fasync::POLL_IN);
}

/// 分けた NET の中の UDP が daddr の dport へ出てよければ、外のポートを (送ってはじめて持つ)
fn gate_udp(u: &InetRef, daddr: u32, dport: u16) -> Result<u16, i64> {
    if !crate::gate::may_send(u.borrow().net, daddr, Some(dport)) && heard(u, daddr, dport).is_none() {
        return Err(-ENETUNREACH);
    }
    if u.borrow().ext.is_none() {
        ext_udp_open(u, out_port(u, false)?);
    }
    let h = u.borrow().ext.ok_or(-ENETUNREACH)?;
    Ok(udp_sock(h).endpoint().port)
}

fn ext_udp_send(u: &InetRef, data: &[u8], daddr: u32, dport: u16, ttl: Option<u8>, cm: &Cm) -> Result<(), i64> {
    if u.borrow().net != 0 {
        gate_udp(u, daddr, dport)?;
    } else if u.borrow().ext.is_none() {
        ext_udp_bind(u);
    }
    if u.borrow().ext.is_none() {
        return Ok(());
    }
    let ep = IpEndpoint::new(IpAddress::Ipv4(ipv4(daddr)), dport);
    if ext_udp_put(u, data, ep.into(), ttl.map(Some), cm.nb)? {
        tx_wait(u, tx_want(u, cm), false, daddr as u128, dport);
        net::poll();
    }
    Ok(())
}

/// smoltcp の UDP のソケットの送る列に入れる (hops は、Some なら TTL を決めてから)。いっぱいなら空くのを待つ
/// (sock_alloc_send_skb の sock_wait_for_wmem。nb なら EAGAIN、SO_SNDTIMEO もそこまで)。false は、もう送れない (閉じた) か、
/// 近所さがしのあいだにためきれない (捨てて、送ったことにする: net::tx_room)
fn ext_udp_put(u: &InetRef, data: &[u8], meta: udp::UdpMetadata, hops: Option<Option<u8>>, nb: bool) -> Result<bool, i64> {
    let t0 = ticks();
    loop {
        let Some(h) = u.borrow().ext else { return Ok(false) };
        if let Some(t) = hops {
            udp_sock(h).set_hop_limit(t);
        }
        if udp_sock(h).send_slice(data, meta).is_ok() {
            return Ok(true);
        }
        let timeo = u.borrow().sndtimeo;
        if !net::tx_room(h, nb, t0, timeo)? {
            return Ok(false);
        }
    }
}

/// IPv6 の外への UDP (udpv6_sendmsg の ip6_dst_lookup のあと): 送り元を決めて smoltcp から
fn ext_udp_send6(u: &InetRef, data: &[u8], src: u128, daddr: u128, dport: u16, hops: Option<u8>, cm: &Cm) -> Result<(), i64> {
    if u.borrow().ext.is_none() {
        ext_udp_bind(u);
    }
    if u.borrow().ext.is_none() {
        return Err(-ENETUNREACH);
    }
    let meta = smoltcp::socket::udp::UdpMetadata { endpoint: IpEndpoint::new(ip6(daddr), dport), local_address: Some(ip6(src)), meta: Default::default() };
    if ext_udp_put(u, data, meta, Some(hops), cm.nb)? {
        tx_wait(u, tx_want(u, cm), true, daddr, dport);
        net::poll();
    }
    Ok(())
}

/// eth0 から来た (と、自分あてに送られた) ICMPv6 のエラー (icmpv6_rcv → icmpv6_notify → tcp_v6_err / __udp6_lib_err):
/// 中のもとのパケットの組 (自分の番地とポート、相手の番地とポート) のソケットに。TCP はつなぐ途中ならどのエラーでも
/// 止める。UDP はそれを受けるはずのソケット (つないでいないものも) に、IPV6_RECVERR なら行列に (udp6_icmp)。packet too
/// big (2) は、もとのあて先の path MTU を (addrconf::pmtu_update) 下げて、UDP に EMSGSIZE を (TCP の MSS は smoltcp が
/// 変えられないので、そのまま)。送った覚えのない (ソケットのない) ものは見ない: だれでも送れて、表をうめられる
pub fn icmp6_error(ip: &[u8]) {
    if ip.len() < 48 + 40 + 4 || ip[6] != 58 {
        return;
    }
    let (ty, code) = (ip[40], ip[41]);
    let info = u32::from_be_bytes(ip[44..48].try_into().unwrap());
    let errno = match icmp6_err(ty, code) {
        Some((e, _)) => e,
        None if ty == 2 => EMSGSIZE,
        None => return,
    };
    let offender = u128::from_be_bytes(ip[8..24].try_into().unwrap());
    let inner = &ip[48..];
    let Some((thoff, proto, _)) = crate::nfhook::v6_l4(inner) else { return };
    // 自分あてに送られたもの (送り元が ::1 か自分の番地) は lo で受けた
    let ifindex = if crate::addrconf::to_me(offender) { 1 } else { crate::netlink::ETH_INDEX as u32 };
    // 中が ICMPv6 のものは raw の ICMPv6 のソケットに (raw6_icmp_error)
    if proto == 58 && inner.len() >= thoff + 4 {
        crate::socket::icmp6_err(ip, 48 + thoff, ifindex);
        return;
    }
    if inner.len() < thoff + 4 || !matches!(proto, 6 | 17) {
        return;
    }
    let src = u128::from_be_bytes(inner[8..24].try_into().unwrap());
    let dst = u128::from_be_bytes(inner[24..40].try_into().unwrap());
    let sport = u16::from_be_bytes([inner[thoff], inner[thoff + 1]]);
    let dport = u16::from_be_bytes([inner[thoff + 2], inner[thoff + 3]]);
    if proto == 17 {
        if let Some(u) = udp_lookup6(0, dst, dport, src, sport, None) {
            if ty == 2 {
                crate::addrconf::pmtu_update(dst, info);
            }
            if u.try_borrow_mut().is_ok() {
                let payload = inner.get(thoff + 8..).unwrap_or(&[]);
                udp6_icmp(&u, payload, src, dst, dport, ty, code, offender, ifindex, info);
            }
        }
        return;
    }
    for w in all().iter() {
        let Some(u) = w.upgrade() else { continue };
        let hit = {
            let s = u.borrow();
            s.net == 0 && s.v6 && s.tcp && s.sport == sport && s.saddr6 == src && s.daddr6 == dst && s.dport == dport
        };
        if hit {
            if ty == 2 {
                crate::addrconf::pmtu_update(dst, info);
            } else if inner.get(thoff + 4..thoff + 8).is_some_and(|q| tcp_err_seq(&u, u32::from_be_bytes(q.try_into().unwrap()))) {
                tcp_icmp(&u, errno);
            }
            return;
        }
    }
}

/// listen しているソケットが、外からの SYN を受ける番地 (None はどれでも) と版 (None はどちらでも): bind した番地と、
/// AF_INET なら IPv4 だけ、IPV6_V6ONLY なら IPv6 だけ (Linux の inet_lhash2_lookup の compute_score)
fn ext_door(s: &Inet) -> (Option<IpAddress>, Option<IpVersion>) {
    if s.v6 || (s.family == AF_INET6 && s.v6only) {
        return ((s.rcv6 != 0).then(|| ip6(s.rcv6)), (s.rcv6 != 0 || s.v6only).then_some(IpVersion::Ipv6));
    }
    if s.rcv_saddr != 0 {
        return (Some(IpAddress::Ipv4(ipv4(s.rcv_saddr))), Some(IpVersion::Ipv4));
    }
    (None, (s.family != AF_INET6).then_some(IpVersion::Ipv4))
}

/// つながりかけの数の上限 (segment が来るたびに見るもの)。こえたら SYN cookie で答える (syncookie.rs)
const EXT_HALF: usize = 64;
/// SYN-ACK に答えがなければやめるまで (Linux の tcp_synack_retries の 5 回: 1 + 2 + … + 32 秒)
const SYNACK_SECS: u64 = 63;
/// cookie を出してから、その答えを受けるまで (Linux の TCP_SYNCOOKIE_VALID)
const COOKIE_NS: u64 = 120_000_000_000;

/// listen したものが外からも受けられるように (listen のときと tick ごと)。つながりかけは、SYN が来たときに作る (ext_segment)。
/// 答えのないままやめたものと、RST で待つところに戻ったものは片づける
fn ext_listen(u: &InetRef) {
    let Some(n) = net::get() else { return };
    let Ok(mut s) = u.try_borrow_mut() else { return };
    if s.state != St::Listen || !reachable_from_outside(&s) {
        return;
    }
    let mut l = s.ext_listen.take().unwrap_or_default();
    // つながりかけが半分をこえたら、SYN-ACK を 2 度送りなおしても (7 秒) 答えのないものもやめる (Linux の
    // reqsk_timer_handler: こみあうと古いものの待つ長さを短くして、新しいものの場所をのこす)
    let half = l.iter().filter(|&&h| n.sockets.get::<tcp::Socket>(h).state() == tcp::State::SynReceived).count();
    let crowded = half * 2 > EXT_HALF.min(s.max_backlog as usize + 1).max(8);
    l.retain(|&h| {
        let t = n.sockets.get::<tcp::Socket>(h);
        let dead = match t.state() {
            tcp::State::Closed | tcp::State::Listen => true,
            tcp::State::SynReceived => crowded && t.aios_info().stats.segs_out > 3,
            _ => false,
        };
        if dead {
            n.sockets.remove(h);
        }
        !dead
    });
    s.ext_listen = Some(l);
}

/// local に外から来たつながりを受ける listen。分けた NET にわたした口 (gate.rs) なら、その中のもの。SO_REUSEPORT でいくつも
/// あれば、相手の番地とポートで (Linux の reuseport_select_sock)
fn ext_listener(local: IpEndpoint, remote: IpEndpoint) -> Option<InetRef> {
    let opens = |s: &Inet| {
        let (addr, version) = ext_door(s);
        addr.is_none_or(|a| a == local.addr) && version.is_none_or(|v| v == local.addr.version())
    };
    let gate = gate_at(local.port, opens);
    let m = listeners().get(&gate.unwrap_or((0, local.port)))?;
    let takes = |s: &Inet| s.state == St::Listen && s.ext_listen.is_some() && (gate.is_some() || opens(s));
    let all = || m.values().filter_map(|w| w.upgrade()).filter(|u| u.try_borrow().is_ok_and(|s| takes(&s)));
    let n = all().count();
    all().nth(if n > 1 { conn_hash(local, remote) as usize % n } else { 0 })
}

/// どのソケットのものでもない、外からの TCP の segment (smoltcp の tcp_door: poll の中から呼ばれるので、ソケットはわたされた
/// sockets で)。SYN なら、つながりかけを 1 つ作るか、いっぱいなら SYN cookie で答える (Linux の tcp_conn_request)。ACK なら、
/// cookie に答えたものかを見て、そうならつなぐ (cookie_v4_check)。accept の行列がいっぱいなら、どちらも捨てる (相手が送りなおす)
pub fn ext_segment(sockets: &mut SocketSet<'_>, ip: &IpRepr, t: &TcpRepr) -> TcpDoor {
    let syn = t.control == TcpControl::Syn;
    if syn == t.ack_number.is_some() {
        return TcpDoor::Closed;
    }
    let (local, remote) = (IpEndpoint::new(ip.dst_addr(), t.dst_port), IpEndpoint::new(ip.src_addr(), t.src_port));
    let Some(u) = ext_listener(local, remote) else { return TcpDoor::Closed };
    let Ok(mut s) = u.try_borrow_mut() else { return TcpDoor::Drop };
    let (mode, now) = (syncookie::mode(), crate::timer::uptime_ns());
    let came = if syn {
        None
    } else {
        if mode == 0 || s.cookie_at == 0 || now - s.cookie_at > COOKIE_NS {
            return TcpDoor::Closed;
        }
        let Some(h) = syncookie::check(local, remote, t) else { return TcpDoor::Closed };
        Some(h)
    };
    let (mut half, mut ready) = (0, 0);
    for &h in s.ext_listen.iter().flatten() {
        match sockets.get::<tcp::Socket>(h).state() {
            tcp::State::Closed | tcp::State::Listen => {}
            tcp::State::SynReceived => half += 1,
            _ => ready += 1,
        }
    }
    let counts = syncookie::COUNTS.get();
    if s.acceptq.len() + ready > s.max_backlog as usize {
        counts.overflows += 1;
        counts.drops += 1;
        return TcpDoor::Drop;
    }
    let full = syn && half >= EXT_HALF.min(s.max_backlog.max(1) as usize);
    // ソケットは大きいので、写さずに、表に入れてから決める (スタック: test/framesize.py)
    let made = if mode == 2 && syn || full { None } else { Some(sockets.add(ext_socket(&s))) };
    let Some(h) = made else {
        if !syn || mode == 0 {
            counts.drops += 1;
            return TcpDoor::Drop;
        }
        if s.cookie_at == 0 && mode == 1 {
            println!("TCP: request_sock_TCP: Possible SYN flooding on port {}. Sending cookies.", local);
        }
        s.cookie_at = now.max(1);
        return TcpDoor::Cookie(syncookie::make(local, remote, t, EXT_RX.min(0xffff) as u16, tcp::Socket::aios_window_shift(ext_rx_max(&s))));
    };
    let wake = s.wake.get_or_insert_with(|| net::Wake::new(key(&u))).clone();
    wake.one.set(true);
    net::belongs(h, Some(wake));
    let sock = sockets.get_mut::<tcp::Socket>(h);
    match came {
        Some(h) => {
            if t.timestamp.is_some() {
                sock.set_tsval_generator(Some(syncookie::tsval));
            }
            sock.resume(local, remote, h);
        }
        None => {
            sock.set_timeout(Some(smoltcp::time::Duration::from_secs(SYNACK_SECS)));
            if sock.listen(IpListenEndpoint { addr: Some(local.addr), port: local.port }).is_err() {
                drop(sockets.remove(h));
                return TcpDoor::Drop;
            }
        }
    }
    s.ext_listen.get_or_insert_default().push(h);
    TcpDoor::Socket(h)
}

/// 外への TCP のはじめの番号 (Linux の secure_tcp_seq と secure_tcpv6_seq、RFC 6528): 番地とポートの、ひみつの鍵つきの
/// hash に、64 ns ごとに 1 進む時計を足す。鍵を知らないと、ほかの相手とのつながりの番号は当てられない
pub fn tcp_isn(local: IpEndpoint, remote: IpEndpoint) -> u32 {
    (conn_hash(local, remote) as u32).wrapping_add((crate::timer::epoch_ns() >> 6) as u32)
}

/// 番地とポートの、ひみつの鍵つきの hash
fn conn_hash(local: IpEndpoint, remote: IpEndpoint) -> u64 {
    static KEY: Bkl<Option<(u64, u64)>> = Bkl::new(None);
    let key = *KEY.get().get_or_insert_with(|| (crate::rand::u64(), crate::rand::u64()));
    let wide = |a: IpAddress| match a {
        IpAddress::Ipv4(x) => mapped(x.to_bits()),
        IpAddress::Ipv6(x) => x.to_bits(),
    };
    let mut b = [0u8; 36];
    b[..16].copy_from_slice(&wide(remote.addr).to_be_bytes());
    b[16..32].copy_from_slice(&wide(local.addr).to_be_bytes());
    b[32..34].copy_from_slice(&remote.port.to_be_bytes());
    b[34..].copy_from_slice(&local.port.to_be_bytes());
    crate::rand::siphash(key, &b)
}

/// tick ごと: 外から受ける listen の口を足す (アプリが accept も poll もしていないあいだに来たものの分)
fn ext_refill() {
    let l: Vec<InetRef> = listeners().range((0, 0)..=(0, u16::MAX)).flat_map(|(_, m)| m.values()).filter_map(|w| w.upgrade()).collect();
    for u in l.iter().filter(|u| u.try_borrow().is_ok_and(|s| s.ext_listen.is_some())) {
        ext_listen(u);
    }
}

/// 外からつながったものを accept の行列に。3 つ目の ACK が届いてから (Linux の tcp_v4_syn_recv_sock。SYN-RECEIVED の
/// うちに渡すと、まだ読めないのを相手が閉じたと見る)。行列は backlog + 1 まで
fn ext_accept(u: &InetRef) {
    {
        let s = u.borrow();
        if s.state != St::Listen || s.ext_listen.is_none() {
            return;
        }
    }
    net::glance();
    while let Some(h) = ext_ready(u) {
        ext_child(u, h);
    }
    ext_listen(u);
}

/// accept の行列に入れられる、つながったもの (待つ口から外して返す)
fn ext_ready(u: &InetRef) -> Option<SocketHandle> {
    let mut s = u.borrow_mut();
    if s.acceptq.len() as u32 > s.max_backlog {
        return None;
    }
    let l = s.ext_listen.as_mut()?;
    let k = l.iter().position(|&h| !matches!(tcp_sock(h).state(), tcp::State::Listen | tcp::State::SynReceived | tcp::State::Closed))?;
    Some(l.remove(k))
}

/// つながった smoltcp のソケット h を、u の子にして accept の行列に
fn ext_child(u: &InetRef, h: SocketHandle) {
    let t = tcp_sock(h);
    t.set_timeout(None);
    let (local, remote) = (t.local_endpoint(), t.remote_endpoint());
    let c = {
        let l = u.borrow();
        let c = new_sock_as(true, l.protocol, l.uid, l.gid, l.net);
        {
            let mut x = c.borrow_mut();
            x.has_file = false;
            x.ext = Some(h);
            x.ss = Ss::Connected;
            x.state = St::Established;
            x.was_conn = true;
            x.dst = true;
            x.mss_cache = 1460 - 12;
            x.sndbuf = 87040;
            // 待つ口を閉じて、つながりを残したまま、同じポートで待ちなおせるように (sshd のやりなおし)
            x.reuse = l.reuse;
            x.reuseport = l.reuseport;
            x.nodelay = l.nodelay;
            x.keepalive = l.keepalive;
            (x.keepidle, x.keepintvl, x.keepcnt) = (l.keepidle, l.keepintvl, l.keepcnt);
            x.user_timeout = l.user_timeout;
            ext_give_up(&x);
            x.family = l.family;
            x.v6only = l.v6only;
            if let Some(ep) = remote {
                x.dport = ep.port;
                match ep.addr {
                    IpAddress::Ipv4(a) => x.daddr = u32::from_be_bytes(a.octets()),
                    IpAddress::Ipv6(a) => {
                        // IPv6 のつながり: v4 の欄は LOOPBACK4_IPV6
                        x.v6 = true;
                        x.daddr6 = a.to_bits();
                        x.daddr = LOOPBACK4_IPV6;
                        x.saddr = LOOPBACK4_IPV6;
                        x.rcv_saddr = LOOPBACK4_IPV6;
                        x.mss_cache = 1440 - 12;
                    }
                }
            }
            if let Some(ep) = local {
                set_local(&mut x, ep.addr);
            }
            if !x.v6 {
                x.rcv6 = mapped(x.rcv_saddr);
                x.saddr6 = x.rcv6;
                x.daddr6 = mapped(x.daddr);
            }
        }
        c
    };
    // ここからは、待つ口でなく子のものとして起こす
    net::belongs(h, Some(wake_of(&c)));
    let port = u.borrow().num;
    hash_port(&c, port);
    // (知らせるのは、つながったときに net::Wake が。ここは、起こされて見に来た人が通る)
    u.borrow_mut().acceptq.push_back(c);
}

/// AF_INET の TCP と UDP のソケットの fd の中身 (file::Kind::Ops。Linux の socket_file_ops と inet_stream_ops)
pub struct InetFile(pub InetRef);

impl file::FileOps for InetFile {
    fn describe(&self) -> alloc::string::String {
        describe(&self.0)
    }
    /// O_ASYNC の表の鍵 (fasync.rs: ソケットの番地。Linux の sock_fasync)
    fn fasync_key(&self) -> Option<usize> {
        Some(Rc::as_ptr(&self.0) as *const u8 as usize)
    }
    fn class(&self) -> usize {
        4
    }
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        read(&self.0, dst, nonblock)
    }
    fn write(&self, src: &[u8], nonblock: bool) -> Result<usize, i64> {
        write(&self.0, src, nonblock)
    }
    fn stat(&self) -> Stat {
        stat(&self.0)
    }
    fn mount(&self) -> (u64, bool) {
        (crate::vfs::SOCK_MNT, false)
    }
    fn event_gen(&self) -> u64 {
        let s = self.0.borrow();
        s.generation + s.wake.as_ref().map_or(0, |w| w.count())
    }
    fn debug_state(&self, desc: &str, rw: &str) -> Option<alloc::string::String> {
        Some(alloc::format!("{} {} {}", desc, rw, debug(&self.0)))
    }
    fn pending(&self) -> Option<u64> {
        Some(pending(&self.0))
    }
    fn mask_readiness(&self) -> bool {
        true
    }
    fn poll_mask(&self) -> Option<u32> {
        Some(poll_mask(&self.0))
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(poll_keys(&self.0))
    }
    fn poll_fixed(&self) -> bool {
        true
    }
    fn lockable(&self) -> bool {
        true
    }
    fn nowait(&self) -> bool {
        true
    }
    fn release(&self) {
        release(&self.0);
    }
    fn has_data(&self) -> bool {
        pending(&self.0) > 0
    }
    fn own_sigpipe(&self) -> bool {
        true
    }
    fn splice_stream(&self) -> bool {
        true
    }
    /// SPLICE_F_MORE は MSG_MORE: TCP は MSS に満たない終わりをためて、UDP は 1 つのデータグラムにためる
    fn splice_from_pipe(&self, src: &[u8], nonblock: bool, more: bool) -> Option<Result<usize, i64>> {
        let flags = if more { MSG_MORE } else { 0 };
        Some(send(&self.0, Src::Kernel(src), src.len(), None, &[], flags, nonblock).map(|n| n as usize))
    }
    fn readv(&self, f: &file::FileRef, iov: &[(usize, usize)], nowait: bool) -> Option<Result<i64, i64>> {
        Some(crate::socket::inet_readv(f, &self.0, iov, nowait))
    }
    fn writev(&self, f: &file::FileRef, iov: &[(usize, usize)], nowait: bool, nosignal: bool) -> Option<Result<i64, i64>> {
        Some(crate::socket::inet_writev(f, &self.0, iov, nowait, nosignal))
    }
    fn chmod(&self, mode: u32) -> Option<Result<i64, i64>> {
        Some(chmod(&self.0, mode))
    }
    fn owner(&self) -> Option<u32> {
        Some(owner(&self.0))
    }
    fn owner_mode(&self) -> Option<(u32, u32, u32)> {
        Some(owner_mode(&self.0))
    }
    fn set_owner_mode(&self, uid: Option<u32>, gid: Option<u32>, mode: u32) {
        set_owner_mode(&self.0, uid, gid, mode);
    }
    fn touch(&self, mtime: Option<u64>) {
        touch(&self.0, mtime);
    }
    /// TCP、TCPv6、UDP、UDPv6 (Linux の tcp_prot などの name)
    fn sock_xattrs(&self, f: &mut dyn FnMut(&mut crate::vfs::SockXattrs, &str)) -> bool {
        let mut s = self.0.borrow_mut();
        let proto = match (s.tcp, s.family == AF_INET6) {
            (true, false) => "TCP",
            (true, true) => "TCPv6",
            (false, false) => "UDP",
            (false, true) => "UDPv6",
        };
        f(&mut s.xattrs, proto);
        true
    }
    /// ネットワークのインターフェース (ip、networkd) と、SIOCOUTQ、SIOCATMARK、FIONREAD (Linux の tcp_ioctl と udp_ioctl)
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        const SIOCOUTQ: u64 = 0x5411;
        const SIOCATMARK: u64 = 0x8905;
        const FIONREAD: u64 = 0x541b;
        let out = |b: &[u8]| crate::proc::current().pt().copy_out(arg, b).ok_or(-14).map(|_| 0);
        if crate::netif::handles(req) {
            return Some(crate::netif::ioctl(req, arg));
        }
        let v = match req {
            SIOCOUTQ => outq(&self.0),
            SIOCATMARK => atmark(&self.0),
            FIONREAD => inq(&self.0),
            _ => return None,
        };
        Some(v.and_then(|v| out(&v.to_le_bytes())))
    }
    /// TCP のソケット (Linux の tcp_mmap: 書くもの、実行するものは EPERM。ページはなく、さわると SIGBUS。Linux は
    /// getsockopt の TCP_ZEROCOPY_RECEIVE で受けたものをここに入れる)
    fn mmap(&self, fr: &file::FileRef, off: usize, _len: usize, prot: u64) -> Option<Result<crate::vm::Backing, i64>> {
        if !self.0.borrow().tcp {
            return None;
        }
        const PROT_WRITE: u64 = 2;
        const PROT_EXEC: u64 = 4;
        const EPERM: i64 = 1;
        Some(if prot & (PROT_WRITE | PROT_EXEC) != 0 {
            Err(-EPERM)
        } else {
            Ok(crate::vm::Backing::Pages { pages: Rc::new(Vec::new()), off, ro: false, dev: 0, hold: Some(fr.clone()) })
        })
    }
}
