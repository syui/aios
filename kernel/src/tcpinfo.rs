// struct tcp_info (Linux の include/uapi/linux/tcp.h と net/ipv4/tcp.c の tcp_get_info): getsockopt の TCP_INFO と
// NETLINK_SOCK_DIAG の INET_DIAG_INFO (ss -i) で見せるもの。TCP_CONGESTION の名前 (INET_DIAG_CONG) も
//
// - 中どうし (lo) の TCP は segment を作らずに相手の行列へじかに入れる (inet.rs) ので、Linux が lo で数えるものを
//   ここで数える (Stats): 送った・受けた・ACK されたバイトと segment、届いた (delivered)、最後に送った・受けた時刻、
//   受ける側の MSS の見積もり (tcp_measure_rcv_mss)、窓 (tcp_select_initial_window、tcp_init_buffer_space、
//   tcp_select_window)。RTT は相手の行列に入れて ACK が返るまでの時間 (中どうしの ACK はすぐ返る) を Linux と同じ
//   見積もり (tcp_rtt_estimator) に入れ、RTO (TCP_RTO_MIN の 200 ms から)、ペースの速さ (tcp_update_pacing_rate) と
//   届く速さもそこから
// - 外 (eth0) のものは smoltcp の数え (vendor/smoltcp の aios_info: RTT、RTO、窓、segment、送りなおし) から
// - 時刻と RTO は Linux の jiffies (手本と同じ HZ 250、起きたときに 300 秒前から数える INITIAL_JIFFIES) で
// - まだ見ないもの: 窓が広がること (tcp_grow_window と tcp_rcv_space_adjust: Linux は受けた skb の truesize で決める)、
//   SACK と reordering の数え、受ける側の RTT (tcpi_rcv_rtt)、送りが詰まっていた時間 (busy、rwnd_limited、
//   sndbuf_limited)。中どうしのものは輻輳の制御を持たない (cwnd は Linux のはじめの 10 のまま): 名前は TCP_CONGESTION で
//   決めたもの (cubic か reno) を見せるだけ。外のものは smoltcp の輻輳制御 (Linux と同じ CUBIC か Reno) の cwnd と ssthresh

use alloc::vec::Vec;

pub const SIZE: usize = 280;

/// Linux の CONFIG_HZ (手本の Linux と同じ)。tcpi_rto や時刻は jiffies の刻み
const HZ: u64 = 250;
const US_PER_JIFFY: u32 = 1_000_000 / HZ as u32;
/// TCP_TIMEOUT_INIT (1 秒)、TCP_RTO_MIN (200 ms)、TCP_RTO_MAX (120 秒)、TCP_ATO_MIN (HZ / 25)
const TIMEOUT_INIT_US: u32 = 1_000_000;
const RTO_MIN_US: u32 = 200_000;
const RTO_MAX_US: u32 = 120_000_000;
const ATO_MIN_US: u32 = 40_000;
/// TCP_INIT_CWND、TCP_INFINITE_SSTHRESH、TCP_MSS_DEFAULT、TCP_MIN_MSS、timestamp のオプションの長さ
pub const INIT_CWND: u32 = 10;
pub const INFINITE_SSTHRESH: u32 = 0x7fff_ffff;
const MSS_DEFAULT: u32 = 536;
const MIN_MSS: u32 = 88;
pub const TS_LEN: u32 = 12;
/// TCPI_OPT_TIMESTAMPS | SACK | WSCALE
pub const OPT_TS: u8 = 1;
pub const OPT_SACK: u8 = 2;
pub const OPT_WSCALE: u8 = 4;
/// net.ipv4.tcp_rmem[2] と net.core.rmem_max (窓の倍率を決める)
const RMEM2: u32 = 16_282_880;
const RMEM_MAX: u32 = 212_992;

/// TCP_CONGESTION で選べるもの (net.ipv4.tcp_allowed_congestion_control の既定: reno と既定の cubic)
pub const CONG: [&str; 2] = ["cubic", "reno"];

/// Linux の jiffies (tcp_jiffies32): 起きたときに 300 秒前 (INITIAL_JIFFIES) から
pub fn jiffies() -> u32 {
    ((crate::timer::uptime_ns() / (1_000_000_000 / HZ)) as u32).wrapping_sub(300 * HZ as u32)
}

/// いまからの ns の時間 (RTT を測る)
pub fn now_ns() -> u64 {
    crate::timer::uptime_ns()
}

/// 中どうしの TCP の数え (Linux の tcp_sock と inet_connection_sock のうち tcp_info に出るもの)
#[derive(Clone)]
pub struct Stats {
    /// TCP_CONGESTION (CONG の番号)
    pub cong: u8,
    /// つながった (tcp_info の窓や MSS を見せる)
    pub est: bool,
    // RTT の見積もり (us。srtt は 8 倍、tcp_rtt_estimator)
    srtt: u32,
    mdev: u32,
    mdev_max: u32,
    rttvar: u32,
    min_rtt: u32,
    pub bytes_sent: u64,
    pub bytes_retrans: u64,
    pub bytes_acked: u64,
    pub bytes_received: u64,
    pub segs_out: u32,
    pub segs_in: u32,
    pub data_segs_out: u32,
    pub data_segs_in: u32,
    pub delivered: u32,
    pub total_retrans: u32,
    /// 最後にデータを送った・受けた、ACK を受けた jiffies (lsndtime、icsk_ack.lrcvtime、rcv_tstamp)
    lsnd: u32,
    lrcv: u32,
    lack: u32,
    /// 受ける側の MSS の見積もり (icsk_ack.rcv_mss と last_seg_size)、ACK をおくらせる時間 (icsk_ack.ato)
    rcv_mss: u32,
    lss: u32,
    ato: u32,
    /// 最後に ACK されたデータの segment の数と、そのときの時間 (tcp_rate の rate_delivered と rate_interval_us)
    rate_segs: u32,
    rate_us: u32,
    // 窓 (バイト)
    pub advmss: u32,
    pub rcv_wnd: u32,
    rcv_wup: u32,
    pub rcv_ssthresh: u32,
    pub rcv_space: u32,
    pub window_clamp: u32,
    pub snd_wnd: u32,
    pub snd_ws: u8,
    pub rcv_ws: u8,
    /// ペースの速さを決めた srtt (sk_pacing_rate は tcp_disconnect でも消えない)
    pace8: u32,
    /// tcp_disconnect で切った (rx_opt が 0 に: オプションと窓の倍率を見せない)
    cut: bool,
    /// tcp_disconnect が write_seq を進めたぶん (max_window + 2: まだ送っていないバイトに見える)
    pub gap: u32,
}

impl Default for Stats {
    fn default() -> Self {
        Stats::new(0)
    }
}

impl Stats {
    /// cong は net.ipv4.tcp_congestion_control (CONG の番号)
    pub fn new(cong: u8) -> Self {
        Stats {
            cong,
            est: false,
            srtt: 0,
            mdev: TIMEOUT_INIT_US,
            mdev_max: 0,
            rttvar: 0,
            min_rtt: u32::MAX,
            bytes_sent: 0,
            bytes_retrans: 0,
            bytes_acked: 0,
            bytes_received: 0,
            segs_out: 0,
            segs_in: 0,
            data_segs_out: 0,
            data_segs_in: 0,
            delivered: 0,
            total_retrans: 0,
            lsnd: 0,
            lrcv: 0,
            lack: 0,
            rcv_mss: 0,
            lss: 0,
            ato: 0,
            rate_segs: 0,
            rate_us: 0,
            advmss: 0,
            rcv_wnd: 0,
            rcv_wup: 0,
            rcv_ssthresh: 0,
            rcv_space: 0,
            window_clamp: 0,
            snd_wnd: 0,
            snd_ws: 0,
            rcv_ws: 0,
            pace8: 0,
            cut: false,
            gap: 0,
        }
    }
}

/// 窓の倍率と、はじめに知らせる窓 (Linux の tcp_select_initial_window)。full は tcp_full_space (sk_rcvbuf の半分)、
/// clamp は window_clamp (0 は決めていない)。答えは (窓、倍率、window_clamp)
pub fn initial_window(full: u32, mss: u32, clamp: u32) -> (u32, u8, u32) {
    let clamp = if clamp == 0 { 0xffff << 14 } else { clamp };
    let mut space = full.min(clamp);
    if space > mss && mss > 0 {
        space -= space % mss;
    }
    let big = space.max(RMEM2).max(RMEM_MAX).min(clamp);
    let ws = (31 - big.max(1).leading_zeros() as i32 - 15).clamp(0, 14) as u8;
    (space, ws, clamp.min(0xffff << ws))
}

impl Stats {
    /// つながった (Linux の tcp_init_buffer_space と tcp_initialize_rcv_mss と tcp_init_transfer)。wnd は知らせた
    /// はじめの窓、advmss は timestamp を引いた自分の MSS、mss は送る MSS (mss_cache)、full は tcp_full_space
    pub fn established(&mut self, wnd: u32, ws: u8, clamp: u32, advmss: u32, mss: u32, full: u32, rcv_nxt: u32) {
        self.est = true;
        self.cut = false;
        self.advmss = advmss;
        self.rcv_wnd = wnd;
        self.rcv_wup = rcv_nxt;
        self.rcv_ssthresh = wnd;
        self.rcv_ws = ws;
        let mut clamp = clamp;
        if clamp >= full {
            clamp = full;
            // tcp_app_win (31): maxwin - (maxwin >> 31) は maxwin
            if full > 4 * advmss {
                clamp = full.max(4 * advmss);
            }
        }
        // 1 つの segment の分をとっておく
        if clamp > 2 * advmss && clamp + advmss > full {
            clamp = (2 * advmss).max(full.saturating_sub(advmss));
        }
        self.window_clamp = clamp;
        self.rcv_ssthresh = self.rcv_ssthresh.min(clamp);
        self.rcv_space = self.rcv_ssthresh.min(wnd).min(INIT_CWND * advmss);
        // tcp_initialize_rcv_mss
        let hint = advmss.min(mss).min(wnd / 2).min(MSS_DEFAULT).max(MIN_MSS);
        self.rcv_mss = hint;
        let now = jiffies();
        self.lsnd = now;
        self.lrcv = now;
        self.lack = now;
    }

    /// RTT を 1 つ測った (Linux の tcp_rtt_estimator: us)
    pub fn rtt_sample(&mut self, us: u32) {
        let m = us.max(1) as i64;
        let mut srtt = self.srtt as i64;
        if srtt != 0 {
            let mut m = m - (srtt >> 3);
            srtt += m;
            let mdev = self.mdev as i64;
            if m < 0 {
                m = -m - (mdev >> 2);
                if m > 0 {
                    m >>= 3;
                }
            } else {
                m -= mdev >> 2;
            }
            self.mdev = (mdev + m).max(0) as u32;
            if self.mdev > self.mdev_max {
                self.mdev_max = self.mdev;
                if self.mdev_max > self.rttvar {
                    self.rttvar = self.mdev_max;
                }
            }
            // 1 往復ごとに rttvar を mdev_max に近づける (ACK はすぐ返るので、測るたびに 1 往復)
            if self.mdev_max < self.rttvar {
                self.rttvar -= (self.rttvar - self.mdev_max) >> 2;
            }
            self.mdev_max = RTO_MIN_US;
        } else {
            srtt = m << 3;
            self.mdev = (m << 1) as u32;
            self.rttvar = self.mdev.max(RTO_MIN_US);
            self.mdev_max = self.rttvar;
        }
        self.srtt = (srtt.max(1)).min(u32::MAX as i64) as u32;
        self.pace8 = self.srtt;
        self.min_rtt = self.min_rtt.min(us.max(1));
    }

    /// つながりを切った (Linux の tcp_disconnect: RTT の見積もり、受ける MSS、ACK のおくれ、数え、オプションを
    /// はじめに。窓、MSS、いちばん短い RTT、最後に送った・ACK を受けた時刻、ペースと配った速さはそのまま)。gap は
    /// write_seq を進めたぶん (max_window + 2)
    pub fn disconnect(&mut self, gap: u32) {
        self.cut = true;
        self.gap = gap;
        self.srtt = 0;
        self.mdev = TIMEOUT_INIT_US;
        self.rcv_mss = MIN_MSS;
        self.lss = 0;
        self.ato = 0;
        self.lrcv = 0;
        self.bytes_sent = 0;
        self.bytes_retrans = 0;
        self.bytes_acked = 0;
        self.bytes_received = 0;
        self.segs_out = 0;
        self.segs_in = 0;
        self.data_segs_out = 0;
        self.data_segs_in = 0;
        self.delivered = 0;
        self.total_retrans = 0;
        self.snd_ws = 0;
        self.rcv_ws = 0;
    }

    /// RTO (Linux の __tcp_set_rto: srtt + rttvar を jiffies に切り上げ、TCP_RTO_MAX まで)
    pub fn rto_us(&self) -> u32 {
        if self.srtt == 0 {
            return TIMEOUT_INIT_US;
        }
        let us = (self.srtt >> 3) as u64 + self.rttvar as u64;
        let j = us.div_ceil(US_PER_JIFFY as u64);
        ((j * US_PER_JIFFY as u64) as u32).min(RTO_MAX_US)
    }

    /// 送った segment (データか、ACK か FIN)。答えは知らせる窓 (Linux の tcp_select_window)
    pub fn send_seg(&mut self, free: u32, full: u32, rcv_nxt: u32) -> u32 {
        self.segs_out = self.segs_out.wrapping_add(1);
        if self.est {
            self.select_window(free, full, rcv_nxt);
        }
        self.rcv_wnd
    }

    /// 知らせる窓 (Linux の __tcp_select_window と tcp_select_window: 窓をせばめない)。free は tcp_space
    fn select_window(&mut self, free: u32, full: u32, rcv_nxt: u32) {
        let full_space = self.window_clamp.min(full);
        let mss = self.rcv_mss.min(full_space);
        let a = 1u32 << self.rcv_ws;
        let mut free = free;
        let mut new = 'w: {
            if free < full_space / 2 {
                free -= free % a;
                if free < full / 16 || free < mss {
                    break 'w 0;
                }
            }
            let free = free.min(self.rcv_ssthresh);
            if self.rcv_ws != 0 {
                break 'w free.div_ceil(a) * a;
            }
            // 倍率がなければ MSS の倍数に (いまの窓が 1 MSS のうちなら、そのまま)
            let w = self.rcv_wnd;
            if w + mss <= free || w > free {
                if mss > 0 { free - free % mss } else { free }
            } else if mss == full_space && free > w + full_space / 2 {
                free
            } else {
                w
            }
        };
        let cur = (self.rcv_wup.wrapping_add(self.rcv_wnd).wrapping_sub(rcv_nxt) as i32).max(0) as u32;
        if new < cur {
            new = cur.div_ceil(a) * a;
        }
        self.rcv_wnd = new;
        self.rcv_wup = rcv_nxt;
    }

    /// データを送った (n バイト、k の segment)
    pub fn sent(&mut self, n: u32, k: u32) {
        self.bytes_sent += n as u64;
        self.data_segs_out = self.data_segs_out.wrapping_add(k);
        self.lsnd = jiffies();
    }

    /// 送ったものが ACK された (n バイト (SYN と FIN は 1)、segment の数 k、データか、RTT (us))
    pub fn acked(&mut self, n: u32, k: u32, data: bool, rtt_us: u32) {
        self.segs_in = self.segs_in.wrapping_add(1);
        self.bytes_acked += n as u64;
        self.delivered = self.delivered.wrapping_add(k);
        self.lack = jiffies();
        self.rtt_sample(rtt_us);
        if data {
            self.rate_segs = k;
            self.rate_us = rtt_us.max(1);
        }
    }

    /// データの segment を受けた (len バイト。last は書いたものの終わり: PSH)。Linux の tcp_measure_rcv_mss と
    /// tcp_event_data_recv の ato
    pub fn rcv_seg(&mut self, len: u32, last: bool) {
        self.segs_in = self.segs_in.wrapping_add(1);
        self.data_segs_in = self.data_segs_in.wrapping_add(1);
        self.bytes_received += len as u64;
        let now = jiffies();
        self.lrcv = now;
        self.lack = now;
        if self.ato == 0 {
            self.ato = ATO_MIN_US;
        }
        let lss = self.lss;
        self.lss = 0;
        if len >= self.rcv_mss {
            self.rcv_mss = len.min(self.advmss.max(1));
        } else {
            // 頭 (20) と timestamp (12) をつけた長さで見る
            let full = len + 20 + TS_LEN;
            if full >= MSS_DEFAULT + 20 || (full >= MIN_MSS + 20 && !last) {
                self.lss = len;
                if len == lss {
                    self.rcv_mss = len;
                }
            }
        }
    }

    /// FIN を受けた (rcv_nxt が 1 つ進む)
    pub fn rcv_fin(&mut self) {
        self.segs_in = self.segs_in.wrapping_add(1);
        self.bytes_received += 1;
        self.lack = jiffies();
    }

    /// tcp_info の時刻 (ms 前)
    fn ago(t: u32) -> u32 {
        jiffies().wrapping_sub(t).wrapping_mul(1000 / HZ as u32)
    }

    /// 中どうしの TCP の tcp_info。state は Linux の番号、mss は mss_cache、pmtu は口の MTU、unacked と retrans は
    /// 送りなおしを待つ segment (ファイアウォールが落としたもの)、tries は続けて送りなおした回数、notsent はためている
    /// バイト
    pub fn info(&self, state: u8, mss: u32, pmtu: u32, unacked: u32, tries: u32, notsent: u32) -> Info {
        let mut t = Info::new(state);
        t.app_limited = true;
        t.rto = self.rto_us() << tries.min(16);
        t.rto = t.rto.min(RTO_MAX_US);
        t.ato = self.ato.min(RTO_MIN_US);
        t.snd_mss = mss;
        t.rcv_mss = self.rcv_mss;
        t.unacked = unacked;
        t.lost = if tries > 0 { unacked } else { 0 };
        t.retrans = if tries > 0 { unacked.min(1) } else { 0 };
        t.retransmits = tries.min(255) as u8;
        t.backoff = tries.min(255) as u8;
        t.ca_state = if tries > 0 { 4 } else { 0 };
        t.last_data_sent = Self::ago(self.lsnd);
        t.last_data_recv = Self::ago(self.lrcv);
        t.last_ack_recv = Self::ago(self.lack);
        t.rtt = self.srtt >> 3;
        t.rttvar = self.mdev >> 2;
        t.min_rtt = self.min_rtt;
        t.total_retrans = self.total_retrans;
        t.bytes_acked = self.bytes_acked;
        t.bytes_received = self.bytes_received;
        t.segs_out = self.segs_out;
        t.segs_in = self.segs_in;
        t.notsent_bytes = notsent.wrapping_add(self.gap);
        t.data_segs_in = self.data_segs_in;
        t.data_segs_out = self.data_segs_out;
        t.delivered = self.delivered;
        t.bytes_sent = self.bytes_sent;
        t.bytes_retrans = self.bytes_retrans;
        if self.est {
            if !self.cut {
                t.options = OPT_TS | OPT_SACK | OPT_WSCALE;
            }
            t.snd_ws = self.snd_ws;
            t.rcv_ws = self.rcv_ws;
            t.pmtu = pmtu;
            t.rcv_ssthresh = self.rcv_ssthresh;
            t.advmss = self.advmss;
            t.rcv_space = self.rcv_space;
            t.snd_wnd = self.snd_wnd;
            t.rcv_wnd = self.rcv_wnd;
            t.pacing_rate = pacing_rate(mss, t.snd_cwnd, unacked, self.pace8);
            if self.rate_segs != 0 && self.rate_us != 0 {
                t.delivery_rate = self.rate_segs as u64 * mss as u64 * 1_000_000 / self.rate_us as u64;
            }
        }
        t
    }
}

/// ペースの速さ (Linux の tcp_update_pacing_rate: slow start なので mss × cwnd / srtt の 200 %)。srtt は 8 倍の us
pub fn pacing_rate(mss: u32, cwnd: u32, packets_out: u32, srtt8: u32) -> u64 {
    if srtt8 == 0 {
        return u64::MAX;
    }
    let rate = mss as u64 * ((1_000_000 / 100) << 3) * 200 * cwnd.max(packets_out) as u64;
    rate / srtt8 as u64
}

/// struct tcp_info の中身 (並べる前)
#[derive(Clone, Default)]
pub struct Info {
    pub state: u8,
    pub ca_state: u8,
    pub retransmits: u8,
    pub probes: u8,
    pub backoff: u8,
    pub options: u8,
    pub snd_ws: u8,
    pub rcv_ws: u8,
    pub app_limited: bool,
    pub rto: u32,
    pub ato: u32,
    pub snd_mss: u32,
    pub rcv_mss: u32,
    pub unacked: u32,
    pub sacked: u32,
    pub lost: u32,
    pub retrans: u32,
    pub last_data_sent: u32,
    pub last_data_recv: u32,
    pub last_ack_recv: u32,
    pub pmtu: u32,
    pub rcv_ssthresh: u32,
    pub rtt: u32,
    pub rttvar: u32,
    pub snd_ssthresh: u32,
    pub snd_cwnd: u32,
    pub advmss: u32,
    pub reordering: u32,
    pub rcv_space: u32,
    pub total_retrans: u32,
    pub pacing_rate: u64,
    pub max_pacing_rate: u64,
    pub bytes_acked: u64,
    pub bytes_received: u64,
    pub segs_out: u32,
    pub segs_in: u32,
    pub notsent_bytes: u32,
    pub min_rtt: u32,
    pub data_segs_in: u32,
    pub data_segs_out: u32,
    pub delivery_rate: u64,
    pub delivered: u32,
    pub bytes_sent: u64,
    pub bytes_retrans: u64,
    pub dsack_dups: u32,
    pub reord_seen: u32,
    pub snd_wnd: u32,
    pub rcv_wnd: u32,
}

impl Info {
    /// どの状態でも見せるもの (tcp_get_info のはじめ: listen しているものはここまで)
    pub fn new(state: u8) -> Info {
        Info {
            state,
            pacing_rate: u64::MAX,
            max_pacing_rate: u64::MAX,
            reordering: 3,
            snd_cwnd: INIT_CWND,
            snd_ssthresh: if state == 10 { 0 } else { INFINITE_SSTHRESH },
            ..Default::default()
        }
    }

    /// listen しているもの: unacked は accept を待つ数、sacked は backlog
    pub fn listen(queued: u32, backlog: u32) -> Info {
        let mut t = Info::new(10);
        t.unacked = queued;
        t.sacked = backlog;
        t
    }

    /// 280 バイトの struct tcp_info
    pub fn wire(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(SIZE);
        b.extend_from_slice(&[
            self.state,
            self.ca_state,
            self.retransmits,
            self.probes,
            self.backoff,
            self.options,
            self.snd_ws | self.rcv_ws << 4,
            self.app_limited as u8,
        ]);
        let mut w = |v: u32| b.extend_from_slice(&v.to_le_bytes());
        for v in [self.rto, self.ato, self.snd_mss, self.rcv_mss, self.unacked, self.sacked, self.lost, self.retrans, 0] {
            w(v);
        }
        // last_data_sent、last_ack_sent (おぼえない)、last_data_recv、last_ack_recv
        for v in [self.last_data_sent, 0, self.last_data_recv, self.last_ack_recv] {
            w(v);
        }
        for v in [
            self.pmtu,
            self.rcv_ssthresh,
            self.rtt,
            self.rttvar,
            self.snd_ssthresh,
            self.snd_cwnd,
            self.advmss,
            self.reordering,
            0,
            self.rcv_space,
            self.total_retrans,
        ] {
            w(v);
        }
        let q = |b: &mut Vec<u8>, v: u64| b.extend_from_slice(&v.to_le_bytes());
        q(&mut b, self.pacing_rate);
        q(&mut b, self.max_pacing_rate);
        q(&mut b, self.bytes_acked);
        q(&mut b, self.bytes_received);
        let w = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
        for v in [self.segs_out, self.segs_in, self.notsent_bytes, self.min_rtt, self.data_segs_in, self.data_segs_out] {
            w(&mut b, v);
        }
        // delivery_rate、busy_time、rwnd_limited、sndbuf_limited
        q(&mut b, self.delivery_rate);
        for _ in 0..3 {
            q(&mut b, 0);
        }
        w(&mut b, self.delivered);
        w(&mut b, 0);
        q(&mut b, self.bytes_sent);
        q(&mut b, self.bytes_retrans);
        // つぎの 0 は rcv_ooopack
        for v in [self.dsack_dups, self.reord_seen, 0] {
            w(&mut b, v);
        }
        w(&mut b, self.snd_wnd);
        w(&mut b, self.rcv_wnd);
        // rehash、total_rto と total_rto_recoveries (u16 2 つ)、total_rto_time、received_ce、ECN のバイトの数え 6 つ、
        // ecn_mode など
        b.resize(SIZE, 0);
        b
    }
}
