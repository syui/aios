// Heads up! Before working on this file you should read, at least, RFC 793 and
// the parts of RFC 1122 that discuss TCP, as well as RFC 7323 for some of the TCP options.
// Consult RFC 7414 when implementing a new feature.

use core::fmt::Display;
#[cfg(feature = "async")]
use core::task::Waker;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::{fmt, mem};

#[cfg(feature = "async")]
use crate::socket::WakerRegistration;
use crate::socket::{Context, PollAt};
use crate::storage::{Assembler, RingBuffer};
use crate::time::{Duration, Instant};
use crate::wire::{
    IpAddress, IpEndpoint, IpListenEndpoint, IpProtocol, IpRepr, IpVersion, TcpControl, TcpRepr,
    TcpSeqNumber, TcpTimestampGenerator, TcpTimestampRepr, TCP_HEADER_LEN,
};

mod congestion;
mod sack;

macro_rules! tcp_trace {
    ($($arg:expr),*) => (net_log!(trace, $($arg),*));
}

/// Error returned by [`Socket::listen`]
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum ListenError {
    InvalidState,
    Unaddressable,
}

impl Display for ListenError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            ListenError::InvalidState => write!(f, "invalid state"),
            ListenError::Unaddressable => write!(f, "unaddressable destination"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for ListenError {}

/// Error returned by [`Socket::connect`]
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum ConnectError {
    InvalidState,
    Unaddressable,
}

impl Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            ConnectError::InvalidState => write!(f, "invalid state"),
            ConnectError::Unaddressable => write!(f, "unaddressable destination"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for ConnectError {}

/// Error returned by [`Socket::send`]
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum SendError {
    InvalidState,
}

impl Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            SendError::InvalidState => write!(f, "invalid state"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for SendError {}

/// Error returned by [`Socket::recv`]
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum RecvError {
    InvalidState,
    Finished,
}

impl Display for RecvError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            RecvError::InvalidState => write!(f, "invalid state"),
            RecvError::Finished => write!(f, "operation finished"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for RecvError {}

/// A TCP socket ring buffer.
pub type SocketBuffer<'a> = RingBuffer<'a, u8>;

/// The state of a TCP socket, according to [RFC 793].
///
/// [RFC 793]: https://tools.ietf.org/html/rfc793
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum State {
    Closed,
    Listen,
    SynSent,
    SynReceived,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            State::Closed => write!(f, "CLOSED"),
            State::Listen => write!(f, "LISTEN"),
            State::SynSent => write!(f, "SYN-SENT"),
            State::SynReceived => write!(f, "SYN-RECEIVED"),
            State::Established => write!(f, "ESTABLISHED"),
            State::FinWait1 => write!(f, "FIN-WAIT-1"),
            State::FinWait2 => write!(f, "FIN-WAIT-2"),
            State::CloseWait => write!(f, "CLOSE-WAIT"),
            State::Closing => write!(f, "CLOSING"),
            State::LastAck => write!(f, "LAST-ACK"),
            State::TimeWait => write!(f, "TIME-WAIT"),
        }
    }
}

// aios: Linux's values. The RTO before the first RTT sample (TCP_TIMEOUT_INIT), the least safety margin over the RTT
// (TCP_RTO_MIN: a peer may delay its ACKs by that much) and the largest RTO (TCP_RTO_MAX).
const RTTE_INITIAL_RTO: u32 = 1000;
const RTTE_MIN_MARGIN: u32 = 200;
const RTTE_MAX_RTO: u32 = 120_000;
/// aios: the least margin of a loss probe over two round trips, with more than one segment out (Linux's TCP_TIMEOUT_MIN: 2
/// ticks at 1000 a second. The host looks at its sockets 100 times a second.)
const PROBE_MIN_MARGIN: u32 = 10;

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
struct RttEstimator {
    // Using u32 instead of Duration to save space (Duration is i64)
    rtt: u32,
    deviation: u32,
    timestamp: Option<(Instant, TcpSeqNumber)>,
    max_seq_sent: Option<TcpSeqNumber>,
    /// aios: rtt and deviation hold a measurement
    sampled: bool,
    /// How many times the RTO was doubled since the last sample (aios: RFC 6298 5.5)
    rto_count: u8,
    /// aios: the least RTT sample (ms; u32::MAX before any)
    min: u32,
    /// aios: rtt, in µs (for HyStart, which looks at paths shorter than a millisecond too)
    fine: u32,
}

impl Default for RttEstimator {
    fn default() -> Self {
        Self {
            rtt: 0,
            deviation: 0,
            timestamp: None,
            max_seq_sent: None,
            sampled: false,
            rto_count: 0,
            min: u32::MAX,
            fine: 0,
        }
    }
}

/// aios: what the socket counted, for TCP_INFO (Linux's tcp_get_info)
#[derive(Debug, Clone, Copy, Default)]
pub struct AiosStats {
    /// Segments sent and received (all of them, keep-alives too), and those with data
    pub segs_out: u32,
    pub segs_in: u32,
    pub data_segs_out: u32,
    pub data_segs_in: u32,
    /// Data octets sent (again too), sent again, and taken in order (Linux's bytes_received, without the FIN)
    pub bytes_sent: u64,
    pub bytes_retrans: u64,
    pub bytes_received: u64,
    /// Octets acknowledged (the SYN and FIN too: Linux's bytes_acked)
    pub bytes_acked: u64,
    /// Segments sent again, and those that the peer says it had already (Linux's dsack_dups)
    pub total_retrans: u32,
    pub dsack_dups: u32,
    /// The receiver's guess of the sender's MSS (Linux's icsk_ack.rcv_mss: the largest segment so far)
    pub rcv_mss: u32,
    /// The MSS sent in our SYN
    pub advmss: u32,
    /// When data was last sent and received, and an ACK received
    pub last_data_out: Option<Instant>,
    pub last_data_in: Option<Instant>,
    pub last_ack_in: Option<Instant>,
    /// The highest sequence number sent (what is sent below it is sent again)
    snd_max: Option<TcpSeqNumber>,
    /// Up to where something unacknowledged was sent more than once (Linux's TCPCB_EVER_RETRANS)
    resent: Option<TcpSeqNumber>,
}

/// aios: what the window was before the timer ran out, to go back to if the timer was wrong (Linux's prior_cwnd,
/// prior_ssthresh, retrans_stamp and frto)
#[derive(Debug, Clone, Copy)]
struct Undo {
    cwnd: u32,
    ssthresh: u32,
    /// Our timestamp when the first segment went out again: an ACK that echoes an older one answers the original
    stamp: Option<u32>,
    frto: Frto,
}

/// aios: F-RTO (RFC 5682 2.1): what the next ACK says about the timeout
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frto {
    /// The loss was real, or nothing can be told
    Off,
    /// Only the first segment went out again
    Sent,
    /// It was acknowledged, and what was never sent went out from here
    New(TcpSeqNumber),
}

/// aios: what the window was before a fast recovery, to go back to if nothing was lost but only came late (Linux's
/// undo_marker, undo_retrans and retrans_stamp)
#[derive(Debug, Clone, Copy)]
struct Cut {
    cwnd: u32,
    ssthresh: u32,
    /// The first hole began here
    from: TcpSeqNumber,
    /// How many segments went again that the peer does not say it had (None: none went yet)
    again: Option<u32>,
    /// When the first of them went, and our timestamp then: an ACK that echoes an older one, or that comes sooner than
    /// any round trip took, answers the original
    at: Option<Instant>,
    stamp: Option<u32>,
    /// The recovery is over: once this is acknowledged, no ACK is about it any more
    until: Option<TcpSeqNumber>,
}

/// aios: a loss probe is out (Linux's tlp_high_seq and tlp_retrans)
#[derive(Debug, Clone, Copy)]
struct Probe {
    /// The highest sequence number sent then
    high: TcpSeqNumber,
    /// It was the last segment once more, not new data
    again: bool,
}

/// aios: the state of a connection, for TCP_INFO
#[derive(Debug, Clone, Copy)]
pub struct AiosInfo {
    pub stats: AiosStats,
    /// Smoothed RTT and its deviation (ms; 0 before a sample), the least sample (ms; u32::MAX before any), the RTO (ms)
    /// and how many times it was doubled
    pub rtt: u32,
    pub rttvar: u32,
    pub min_rtt: u32,
    pub rto: u64,
    pub backoff: u8,
    /// The peer's MSS and window (octets), the window scale both ways (None: not agreed), SACK and timestamps agreed
    pub remote_mss: usize,
    pub snd_wnd: usize,
    pub snd_wscale: Option<u8>,
    pub rcv_wscale: u8,
    pub sack: bool,
    pub timestamps: bool,
    /// The window we last sent (octets)
    pub rcv_wnd: usize,
    /// Octets sent and not acknowledged, and not sent yet
    pub in_flight: usize,
    pub not_sent: usize,
    /// In fast recovery, or sending again after the timer ran out
    pub recovering: bool,
    pub loss: bool,
    /// Octets that the peer has past a hole, that are lost and not sent again yet, and that are on their way again
    pub sacked: usize,
    pub lost: usize,
    pub again: usize,
    /// The congestion window and the slow start threshold (segments; Linux's snd_cwnd and snd_ssthresh)
    pub cwnd: u32,
    pub ssthresh: u32,
    /// How often what had only come late was taken for lost (Linux's reord_seen)
    pub overtaken: u32,
    /// The FIN arrived (it counts in Linux's bytes_received)
    pub fin_received: bool,
}

/// aios: when a connection gives up sending again (Linux's tcp_write_timeout)
#[derive(Debug, Clone, Copy)]
pub struct AiosGiveUp {
    /// For a SYN (TCP_SYNCNT, tcp_syn_retries), and for the rest (tcp_retries2, tcp_orphan_retries)
    pub syn_retries: u8,
    pub retries: u8,
    /// Nobody here has the socket any more (Linux's SOCK_DEAD): with the peer's window closed, give up too when the
    /// probes have become as rare as they get, even if the peer answers them
    pub orphan: bool,
    /// TCP_USER_TIMEOUT, in place of the time the retries take
    pub user_timeout: Option<Duration>,
    /// SO_KEEPALIVE: after this long without a word from the peer (TCP_KEEPIDLE) ask, then again after TCP_KEEPINTVL,
    /// and give up when TCP_KEEPCNT of them went unanswered
    pub keepalive: Option<(Duration, Duration, u8)>,
}

/// aios: how a connection ended, when nobody here closed it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiosEnd {
    TimedOut,
    Reset,
}

/// aios: never send smaller segments, whatever the peer asks for (Linux's tcp_min_snd_mss)
const MIN_SND_MSS: usize = 48;

/// aios: the first SYNs are sent again without waiting longer each time (Linux's tcp_syn_linear_timeouts)
const SYN_LINEAR: u8 = 4;

/// aios: how long it takes until the timer has run out `retries` times, if it starts with `base` ms (Linux's
/// tcp_model_timeout)
fn model_timeout(retries: u8, base: u64) -> Duration {
    let (retries, max) = (retries as u64, RTTE_MAX_RTO as u64);
    let doubled = retries.min((max / base).ilog2() as u64);
    Duration::from_millis(((2 << doubled) - 1) * base + (retries - doubled) * max)
}

impl RttEstimator {
    fn retransmission_timeout(&self) -> Duration {
        let base = if self.sampled {
            self.rtt + RTTE_MIN_MARGIN.max(self.deviation * 4)
        } else {
            RTTE_INITIAL_RTO
        };
        let ms = ((base as u64) << self.rto_count.min(16)).min(RTTE_MAX_RTO as u64);
        Duration::from_millis(ms)
    }

    fn sample(&mut self, new_rtt: u32) {
        self.min = self.min.min(new_rtt);
        // "Congestion Avoidance and Control", Van Jacobson, Michael J. Karels, 1988
        if self.sampled {
            self.rtt = (self.rtt * 7 + new_rtt + 7) / 8;
            let diff = (self.rtt as i32 - new_rtt as i32).unsigned_abs();
            self.deviation = (self.deviation * 3 + diff + 3) / 4;
        } else {
            // aios: RFC 6298 2.2
            self.rtt = new_rtt;
            self.deviation = new_rtt / 2;
            self.sampled = true;
        }

        self.rto_count = 0;

        let rto = self.retransmission_timeout().total_millis();
        tcp_trace!(
            "rtte: sample={:?} rtt={:?} dev={:?} rto={:?}",
            new_rtt,
            self.rtt,
            self.deviation,
            rto
        );
    }

    fn on_send(&mut self, timestamp: Instant, seq: TcpSeqNumber) {
        if self
            .max_seq_sent
            .map(|max_seq_sent| seq > max_seq_sent)
            .unwrap_or(true)
        {
            self.max_seq_sent = Some(seq);
            if self.timestamp.is_none() {
                self.timestamp = Some((timestamp, seq));
                tcp_trace!("rtte: sampling at seq={:?}", seq);
            }
        }
    }

    /// aios: returns the sample (µs), for the congestion control
    fn on_ack(&mut self, timestamp: Instant, seq: TcpSeqNumber) -> Option<u32> {
        if let Some((sent_timestamp, sent_seq)) = self.timestamp {
            if seq >= sent_seq {
                let took = timestamp - sent_timestamp;
                let us = took.total_micros().min(u32::MAX as u64) as u32;
                self.fine = if self.sampled { (self.fine as u64 * 7 + us as u64).div_ceil(8) as u32 } else { us };
                self.sample(took.total_millis() as u32);
                self.timestamp = None;
                return Some(us);
            }
        }
        None
    }

    fn on_retransmit(&mut self) {
        if self.timestamp.is_some() {
            tcp_trace!("rtte: abort sampling due to retransmit");
        }
        self.timestamp = None;
    }

    // aios: the retransmission timer expired: wait twice as long the next time, until there is a new sample (a
    // sample can't be taken from what was sent again, so a longer RTT is found this way).
    fn on_timeout(&mut self) {
        self.on_retransmit();
        self.rto_count = self.rto_count.saturating_add(1);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
enum Timer {
    Idle {
        keep_alive_at: Option<Instant>,
    },
    Retransmit {
        expires_at: Instant,
        delay: Duration,
    },
    FastRetransmit,
    Close {
        expires_at: Instant,
    },
}

const ACK_DELAY_DEFAULT: Duration = Duration::from_millis(10);
const CLOSE_DELAY: Duration = Duration::from_millis(10_000);

impl Timer {
    fn new() -> Timer {
        Timer::Idle {
            keep_alive_at: None,
        }
    }

    fn should_keep_alive(&self, timestamp: Instant) -> bool {
        match *self {
            Timer::Idle {
                keep_alive_at: Some(keep_alive_at),
            } if timestamp >= keep_alive_at => true,
            _ => false,
        }
    }

    fn should_retransmit(&self, timestamp: Instant) -> Option<Duration> {
        match *self {
            Timer::Retransmit { expires_at, delay } if timestamp >= expires_at => {
                Some(timestamp - expires_at + delay)
            }
            Timer::FastRetransmit => Some(Duration::from_millis(0)),
            _ => None,
        }
    }

    fn should_close(&self, timestamp: Instant) -> bool {
        match *self {
            Timer::Close { expires_at } if timestamp >= expires_at => true,
            _ => false,
        }
    }

    fn poll_at(&self) -> PollAt {
        match *self {
            Timer::Idle {
                keep_alive_at: Some(keep_alive_at),
            } => PollAt::Time(keep_alive_at),
            Timer::Idle {
                keep_alive_at: None,
            } => PollAt::Ingress,
            Timer::Retransmit { expires_at, .. } => PollAt::Time(expires_at),
            Timer::FastRetransmit => PollAt::Now,
            Timer::Close { expires_at } => PollAt::Time(expires_at),
        }
    }

    fn set_for_idle(&mut self, timestamp: Instant, interval: Option<Duration>) {
        *self = Timer::Idle {
            keep_alive_at: interval.map(|interval| timestamp + interval),
        }
    }

    fn set_keep_alive(&mut self) {
        if let Timer::Idle { keep_alive_at } = self {
            if keep_alive_at.is_none() {
                *keep_alive_at = Some(Instant::from_millis(0))
            }
        }
    }

    fn rewind_keep_alive(&mut self, timestamp: Instant, interval: Option<Duration>) {
        if let Timer::Idle { keep_alive_at } = self {
            *keep_alive_at = interval.map(|interval| timestamp + interval)
        }
    }

    fn set_for_retransmit(&mut self, timestamp: Instant, delay: Duration) {
        match *self {
            Timer::Idle { .. } | Timer::FastRetransmit { .. } => {
                *self = Timer::Retransmit {
                    expires_at: timestamp + delay,
                    delay,
                }
            }
            Timer::Retransmit { expires_at, delay } if timestamp >= expires_at => {
                *self = Timer::Retransmit {
                    expires_at: timestamp + delay,
                    delay: delay * 2,
                }
            }
            Timer::Retransmit { .. } => (),
            Timer::Close { .. } => (),
        }
    }

    fn set_for_fast_retransmit(&mut self) {
        *self = Timer::FastRetransmit
    }

    fn set_for_close(&mut self, timestamp: Instant) {
        *self = Timer::Close {
            expires_at: timestamp + CLOSE_DELAY,
        }
    }

    fn is_retransmit(&self) -> bool {
        match *self {
            Timer::Retransmit { .. } | Timer::FastRetransmit => true,
            _ => false,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum AckDelayTimer {
    Idle,
    Waiting(Instant),
    Immediate,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
struct Tuple {
    local: IpEndpoint,
    remote: IpEndpoint,
}

impl Display for Tuple {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.local, self.remote)
    }
}

/// A congestion control algorithm.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum CongestionControl {
    None,

    #[cfg(feature = "socket-tcp-reno")]
    Reno,

    #[cfg(feature = "socket-tcp-cubic")]
    Cubic,
}

/// A Transmission Control Protocol socket.
///
/// A TCP socket may passively listen for connections or actively connect to another endpoint.
/// Note that, for listening sockets, there is no "backlog"; to be able to simultaneously
/// accept several connections, as many sockets must be allocated, or any new connection
/// attempts will be reset.
#[derive(Debug)]
pub struct Socket<'a> {
    state: State,
    timer: Timer,
    rtte: RttEstimator,
    assembler: Assembler,
    rx_buffer: SocketBuffer<'a>,
    rx_fin_received: bool,
    tx_buffer: SocketBuffer<'a>,
    /// aios: how much the buffers may hold. The window we offer is this one: the storage of the buffers is only as large as
    /// what was in them needed (see [sized](struct.Socket.html#method.sized))
    rx_cap: usize,
    tx_cap: usize,
    /// aios: there was no memory for more than the send buffer has now
    tx_short: bool,
    /// Interval after which, if no inbound packets are received, the connection is aborted.
    timeout: Option<Duration>,
    /// Interval at which keep-alive packets will be sent.
    keep_alive: Option<Duration>,
    /// The time-to-live (IPv4) or hop limit (IPv6) value used in outgoing packets.
    hop_limit: Option<u8>,
    /// Address passed to listen(). Listen address is set when listen() is called and
    /// used every time the socket is reset back to the LISTEN state.
    listen_endpoint: IpListenEndpoint,
    /// Current 4-tuple (local and remote endpoints).
    tuple: Option<Tuple>,
    /// The sequence number corresponding to the beginning of the transmit buffer.
    /// I.e. an ACK(local_seq_no+n) packet removes n bytes from the transmit buffer.
    local_seq_no: TcpSeqNumber,
    /// The sequence number corresponding to the beginning of the receive buffer.
    /// I.e. userspace reading n bytes adds n to remote_seq_no.
    remote_seq_no: TcpSeqNumber,
    /// The last sequence number sent.
    /// I.e. in an idle socket, local_seq_no+tx_buffer.len().
    remote_last_seq: TcpSeqNumber,
    /// The last acknowledgement number sent.
    /// I.e. in an idle socket, remote_seq_no+rx_buffer.len().
    remote_last_ack: Option<TcpSeqNumber>,
    /// The last window length sent.
    remote_last_win: u16,
    /// The sending window scaling factor advertised to remotes which support RFC 1323.
    /// It is zero if the window <= 64KiB and/or the remote does not support it.
    remote_win_shift: u8,
    /// The remote window size, relative to local_seq_no
    /// I.e. we're allowed to send octets until local_seq_no+remote_win_len
    remote_win_len: usize,
    /// The receive window scaling factor for remotes which support RFC 1323, None if unsupported.
    remote_win_scale: Option<u8>,
    /// Whether or not the remote supports selective ACK as described in RFC 2018.
    remote_has_sack: bool,
    /// The maximum number of data octets that the remote side may receive.
    remote_mss: usize,
    /// The timestamp of the last packet received.
    remote_last_ts: Option<Instant>,
    /// The sequence number of the last packet received, used for sACK
    local_rx_last_seq: Option<TcpSeqNumber>,
    /// The ACK number of the last packet received.
    local_rx_last_ack: Option<TcpSeqNumber>,
    /// The number of packets received directly after
    /// each other which have the same ACK number.
    local_rx_dup_acks: u8,
    /// aios: the highest sequence number sent when the last loss was found (RFC 6582's recover): duplicate ACKs up to
    /// it are echoes of what was sent again, not another loss. None once something above it is acknowledged.
    recover: Option<TcpSeqNumber>,
    /// aios: in fast recovery: an ACK below recover means that the segment after it is lost as well
    recovering: bool,
    /// aios: dispatch sends the first unacknowledged segment once more, then goes on from here
    resume: Option<TcpSeqNumber>,
    /// aios: the timer ran out, and it is not known yet whether that was right
    undo: Option<Undo>,
    /// aios: what the peer has past a hole, and what of the holes went out again
    board: sack::Board,
    /// aios: dispatch sends only this much: the hole at remote_last_seq
    piece: Option<usize>,
    /// aios: a hole that few segments passed is a loss from then on (Linux's ICSK_TIME_REO_TIMEOUT)
    reorder_at: Option<Instant>,
    /// aios: no ACK until then: send the last segment again, to see what is lost before the timer runs out (Linux's
    /// ICSK_TIME_LOSS_PROBE, RFC 8985 7)
    probe_at: Option<Instant>,
    probe: Option<Probe>,
    cut: Option<Cut>,
    /// aios: how often a recovery was undone, as segments overtake one another on this path: from then on it is the time
    /// that says what is lost, not how many came past the hole (Linux's reord_seen and reo_wnd_steps)
    overtaken: u32,
    /// aios: after as many recoveries more in which something was lost, no longer than at first (Linux's reo_wnd_persist)
    overtaken_for: u8,
    /// aios: what just came, though we had it: the next ACK says so (a D-SACK, RFC 2883), so that the peer sees that it was
    /// wrong to send it again
    twice: Option<(TcpSeqNumber, TcpSeqNumber)>,

    /// Duration for Delayed ACK. If None no ACKs will be delayed.
    ack_delay: Option<Duration>,
    /// Delayed ack timer. If set, packets containing exclusively
    /// ACK or window updates (ie, no data) won't be sent until expiry.
    ack_delay_timer: AckDelayTimer,

    /// Used for rate-limiting: No more challenge ACKs will be sent until this instant.
    challenge_ack_timer: Instant,

    /// Nagle's Algorithm enabled.
    nagle: bool,

    /// The congestion control algorithm.
    congestion_controller: congestion::AnyController,
    /// aios: the congestion window (in segments: Linux's snd_cwnd and the rest)
    cwnd: congestion::Window,

    /// tsval generator - if some, tcp timestamp is enabled
    tsval_generator: Option<TcpTimestampGenerator>,

    /// 0 if not seen or timestamp not enabled
    last_remote_tsval: u32,

    /// aios: how large the receive buffer may get, and what we measured to choose its size.
    rx_max: usize,
    rx_tune: RxTune,

    /// aios: counts for TCP_INFO
    aios: AiosStats,

    /// aios: when to give up (None: never), how many times the timer ran out since the peer last acknowledged
    /// something new, and since when it did not (Linux's icsk_retransmits and retrans_stamp)
    give_up: Option<AiosGiveUp>,
    /// aios: for SO_KEEPALIVE: when the peer was last heard (or SO_KEEPALIVE set), when it was last asked, and how many
    /// of those questions have had no answer
    keep_heard: Option<Instant>,
    keep_asked: Instant,
    keep_probes: u8,
    timeouts: u8,
    unanswered: Instant,
    ended: Option<AiosEnd>,
    /// aios: window probes the peer did not answer, and since when its window has been closed (Linux's icsk_probes_out
    /// and icsk_probes_tstamp)
    probes: u8,
    probe_since: Option<Instant>,
    /// aios: listen on this IP version only (an AF_INET socket, or an AF_INET6 one with IPV6_V6ONLY)
    version: Option<IpVersion>,

    #[cfg(feature = "async")]
    rx_waker: WakerRegistration,
    #[cfg(feature = "async")]
    tx_waker: WakerRegistration,
}

/// aios: what the SYN and the SYN-ACK of a connection settled (see [resume](struct.Socket.html#method.resume))
#[derive(Debug, Clone, Copy)]
pub struct AiosHandshake {
    /// The sequence number of our SYN-ACK, and of the peer's SYN
    pub seq: u32,
    pub peer_seq: u32,
    /// The peer's MSS, the scale of its window, and whether it takes SACK
    pub mss: u16,
    pub window_scale: Option<u8>,
    pub sack: bool,
}

/// aios: receive buffer auto-tuning (Linux: tcp_rcv_rtt_measure and tcp_rcv_space_adjust). The peer can send one
/// window per round trip, so the window has to be larger than what the application reads in one.
#[derive(Debug)]
struct RxTune {
    /// The shortest time one whole window took to arrive: the round trip, or a little more.
    rtt: Option<Duration>,
    /// Since when, and up to which sequence number, we are measuring `rtt`. What is past the window we offered
    /// can only be sent after the peer saw a newer one.
    win_at: Instant,
    win_end: Option<TcpSeqNumber>,
    /// The application had read up to `seq` at `at`.
    at: Instant,
    seq: TcpSeqNumber,
    /// The most it read in one round trip.
    space: usize,
    /// The size the buffer should have.
    want: usize,
}

impl RxTune {
    const fn new() -> RxTune {
        RxTune {
            rtt: None,
            win_at: Instant::ZERO,
            win_end: None,
            at: Instant::ZERO,
            seq: TcpSeqNumber(0),
            space: 10 * 1460,
            want: 0,
        }
    }
}

const DEFAULT_MSS: usize = 536;

/// aios: the storage of the buffers of all sockets, and the most it may be (Linux's tcp_mem)
static MEM: AtomicUsize = AtomicUsize::new(0);
static MEM_MAX: AtomicUsize = AtomicUsize::new(usize::MAX);

#[cfg(test)]
std::thread_local!(static FULL: core::cell::Cell<bool> = const { core::cell::Cell::new(false) });

/// aios: the storage of the buffers of all sockets
pub fn aios_mem() -> usize {
    MEM.load(Ordering::Relaxed)
}

/// aios: from now on, no buffer grows past its first page if all of them together would have more than `max`
pub fn aios_set_mem_max(max: usize) {
    MEM_MAX.store(max, Ordering::Relaxed);
}

impl Drop for Socket<'_> {
    fn drop(&mut self) {
        MEM.fetch_sub(self.aios_storage(), Ordering::Relaxed);
    }
}

impl<'a> Socket<'a> {
    #[allow(unused_comparisons)] // small usize platforms always pass rx_capacity check
    /// Create a socket using the given buffers.
    pub fn new<T>(rx_buffer: T, tx_buffer: T) -> Socket<'a>
    where
        T: Into<SocketBuffer<'a>>,
    {
        let (rx_buffer, tx_buffer) = (rx_buffer.into(), tx_buffer.into());
        let rx_capacity = rx_buffer.capacity();

        // From RFC 1323:
        // [...] the above constraints imply that 2 * the max window size must be less
        // than 2**31 [...] Thus, the shift count must be limited to 14 (which allows
        // windows of 2**30 = 1 Gbyte).
        #[cfg(not(target_pointer_width = "16"))] // Prevent overflow
        if rx_capacity > (1 << 30) {
            panic!("receiving buffer too large, cannot exceed 1 GiB")
        }

        MEM.fetch_add(rx_capacity + tx_buffer.capacity(), Ordering::Relaxed);
        Socket {
            state: State::Closed,
            timer: Timer::new(),
            rtte: RttEstimator::default(),
            assembler: Assembler::new(),
            tx_cap: tx_buffer.capacity(),
            rx_cap: rx_capacity,
            tx_short: false,
            tx_buffer,
            rx_buffer,
            rx_fin_received: false,
            timeout: None,
            keep_alive: None,
            hop_limit: None,
            listen_endpoint: IpListenEndpoint::default(),
            tuple: None,
            local_seq_no: TcpSeqNumber::default(),
            remote_seq_no: TcpSeqNumber::default(),
            remote_last_seq: TcpSeqNumber::default(),
            remote_last_ack: None,
            remote_last_win: 0,
            remote_win_len: 0,
            remote_win_shift: Self::win_shift_for(rx_capacity),
            remote_win_scale: None,
            remote_has_sack: false,
            remote_mss: DEFAULT_MSS,
            remote_last_ts: None,
            local_rx_last_ack: None,
            local_rx_last_seq: None,
            local_rx_dup_acks: 0,
            recover: None,
            recovering: false,
            resume: None,
            undo: None,
            board: sack::Board::new(),
            piece: None,
            reorder_at: None,
            probe_at: None,
            probe: None,
            cut: None,
            overtaken: 0,
            overtaken_for: 0,
            twice: None,
            ack_delay: Some(ACK_DELAY_DEFAULT),
            ack_delay_timer: AckDelayTimer::Idle,
            challenge_ack_timer: Instant::from_secs(0),
            nagle: true,
            tsval_generator: None,
            last_remote_tsval: 0,
            rx_max: rx_capacity,
            rx_tune: RxTune::new(),
            aios: AiosStats::default(),
            give_up: None,
            keep_heard: None,
            keep_asked: Instant::ZERO,
            keep_probes: 0,
            timeouts: 0,
            unanswered: Instant::ZERO,
            ended: None,
            probes: 0,
            probe_since: None,
            version: None,
            congestion_controller: congestion::AnyController::new(),
            cwnd: congestion::Window::new(),

            #[cfg(feature = "async")]
            rx_waker: WakerRegistration::new(),
            #[cfg(feature = "async")]
            tx_waker: WakerRegistration::new(),
        }
    }

    /// aios: a socket whose buffers hold up to `rx` and `tx` octets, but have no storage until something is in them (a
    /// connection that is half open or silent costs only this struct, as in Linux, where the memory belongs to what
    /// arrived and what is to be sent)
    pub fn sized(rx: usize, tx: usize) -> Socket<'a> {
        let mut s = Self::new(Self::storage(0).unwrap(), Self::storage(0).unwrap());
        s.tx_cap = tx;
        s.rx_cap = rx;
        s.set_rx_max(rx);
        s
    }

    /// aios: empty storage of `n` octets (None: no memory)
    fn storage(n: usize) -> Option<SocketBuffer<'a>> {
        let mut v = alloc::vec::Vec::new();
        v.try_reserve_exact(n).ok()?;
        v.resize(n, 0u8);
        Some(SocketBuffer::new(v))
    }

    /// aios: `b` with room for `need` octets (at most `cap`), the first `held` of them moved. false: no memory, or all
    /// sockets together have the most they may have, and this is not the first page of it (Linux's tcp_mem and tcp_rmem[0])
    fn make_room(b: &mut SocketBuffer<'a>, need: usize, held: usize, cap: usize) -> bool {
        let need = need.min(cap);
        if need <= b.capacity() {
            return true;
        }
        let size = need.next_power_of_two().max(4096).min(cap);
        let more = size - b.capacity();
        let full = MEM.load(Ordering::Relaxed).saturating_add(more) > MEM_MAX.load(Ordering::Relaxed);
        #[cfg(test)]
        let full = full || FULL.get();
        if size > 4096 && full {
            return false;
        }
        let Some(mut new) = Self::storage(size) else {
            return false;
        };
        MEM.fetch_add(more, Ordering::Relaxed);
        let len = b.len();
        b.copy_to(&mut new, held);
        new.enqueue_unallocated(len);
        *b = new;
        true
    }

    /// aios: how much more fits in the receive buffer: the window
    fn rx_window(&self) -> usize {
        self.rx_cap - self.rx_buffer.len()
    }

    /// aios: storage for the receive buffer to hold `need` octets. What has arrived (also after a hole) is moved.
    fn rx_room(&mut self, need: usize) -> bool {
        let held = self.rx_buffer.len() + self.assembler.iter_data(0).last().map_or(0, |(_, right)| right);
        Self::make_room(&mut self.rx_buffer, need, held, self.rx_cap)
    }

    /// aios: storage for the send buffer to hold `more` octets more, or a page if there is no memory for that
    fn tx_room(&mut self, more: usize) {
        let (len, cap) = (self.tx_buffer.len(), self.tx_cap);
        self.tx_short = !Self::make_room(&mut self.tx_buffer, len.saturating_add(more), len, cap);
        if self.tx_short {
            Self::make_room(&mut self.tx_buffer, 4096, len, cap);
        }
    }

    /// aios: the storage the buffers have now
    pub fn aios_storage(&self) -> usize {
        self.rx_buffer.capacity() + self.tx_buffer.capacity()
    }

    /// aios: give back the storage of buffers with nothing in them
    pub fn aios_rest(&mut self) {
        let before = self.aios_storage();
        if self.rx_buffer.capacity() > 0 && self.rx_buffer.is_empty() && self.assembler.is_empty() {
            self.rx_buffer = SocketBuffer::new(alloc::vec::Vec::new());
        }
        if self.tx_buffer.capacity() > 0 && self.tx_buffer.is_empty() {
            self.tx_buffer = SocketBuffer::new(alloc::vec::Vec::new());
        }
        MEM.fetch_sub(before - self.aios_storage(), Ordering::Relaxed);
    }

    /// Enable or disable TCP Timestamp.
    pub fn set_tsval_generator(&mut self, generator: Option<TcpTimestampGenerator>) {
        self.tsval_generator = generator;
    }

    /// Return whether TCP Timestamp is enabled.
    pub fn timestamp_enabled(&self) -> bool {
        self.tsval_generator.is_some()
    }

    /// Set an algorithm for congestion control.
    ///
    /// `CongestionControl::None` indicates that no congestion control is applied.
    /// Options `CongestionControl::Cubic` and `CongestionControl::Reno` are also available.
    /// To use Reno and Cubic, please enable the `socket-tcp-reno` and `socket-tcp-cubic` features
    /// in the `smoltcp` crate, respectively.
    ///
    /// `CongestionControl::Reno` is a classic congestion control algorithm valued for its simplicity.
    /// Despite having a lower algorithmic complexity than `Cubic`,
    /// it is less efficient in terms of bandwidth usage.
    ///
    /// `CongestionControl::Cubic` represents a modern congestion control algorithm designed to
    /// be more efficient and fair compared to `CongestionControl::Reno`.
    /// It is the default choice for Linux, Windows, and macOS.
    ///
    /// aios: both count the window in segments, in integers, as Linux does. Changing the algorithm keeps the window
    /// (Linux's tcp_reinit_congestion_control).
    pub fn set_congestion_control(&mut self, congestion_control: CongestionControl) {
        use congestion::*;

        self.congestion_controller = match congestion_control {
            CongestionControl::None => AnyController::None(no_control::NoControl),

            #[cfg(feature = "socket-tcp-reno")]
            CongestionControl::Reno => AnyController::Reno(reno::Reno::new()),

            #[cfg(feature = "socket-tcp-cubic")]
            CongestionControl::Cubic => AnyController::Cubic(cubic::Cubic::new()),
        }
    }

    /// Return the current congestion control algorithm.
    pub fn congestion_control(&self) -> CongestionControl {
        use congestion::*;

        match self.congestion_controller {
            AnyController::None(_) => CongestionControl::None,

            #[cfg(feature = "socket-tcp-reno")]
            AnyController::Reno(_) => CongestionControl::Reno,

            #[cfg(feature = "socket-tcp-cubic")]
            AnyController::Cubic(_) => CongestionControl::Cubic,
        }
    }

    /// Register a waker for receive operations.
    ///
    /// The waker is woken on state changes that might affect the return value
    /// of `recv` method calls, such as receiving data, or the socket closing.
    ///
    /// Notes:
    ///
    /// - Only one waker can be registered at a time. If another waker was previously registered,
    ///   it is overwritten and will no longer be woken.
    /// - The Waker is woken only once. Once woken, you must register it again to receive more wakes.
    /// - "Spurious wakes" are allowed: a wake doesn't guarantee the result of `recv` has
    ///   necessarily changed.
    #[cfg(feature = "async")]
    pub fn register_recv_waker(&mut self, waker: &Waker) {
        self.rx_waker.register(waker)
    }

    /// Register a waker for send operations.
    ///
    /// The waker is woken on state changes that might affect the return value
    /// of `send` method calls, such as space becoming available in the transmit
    /// buffer, or the socket closing.
    ///
    /// Notes:
    ///
    /// - Only one waker can be registered at a time. If another waker was previously registered,
    ///   it is overwritten and will no longer be woken.
    /// - The Waker is woken only once. Once woken, you must register it again to receive more wakes.
    /// - "Spurious wakes" are allowed: a wake doesn't guarantee the result of `send` has
    ///   necessarily changed.
    #[cfg(feature = "async")]
    pub fn register_send_waker(&mut self, waker: &Waker) {
        self.tx_waker.register(waker)
    }

    /// Return the timeout duration.
    ///
    /// See also the [set_timeout](#method.set_timeout) method.
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// Return the ACK delay duration.
    ///
    /// See also the [set_ack_delay](#method.set_ack_delay) method.
    pub fn ack_delay(&self) -> Option<Duration> {
        self.ack_delay
    }

    /// Return whether Nagle's Algorithm is enabled.
    ///
    /// See also the [set_nagle_enabled](#method.set_nagle_enabled) method.
    pub fn nagle_enabled(&self) -> bool {
        self.nagle
    }

    /// Return the current window field value, including scaling according to RFC 1323.
    ///
    /// Used in internal calculations as well as packet generation.
    #[inline]
    fn scaled_window(&self) -> u16 {
        u16::try_from(self.rx_window() >> self.remote_win_shift).unwrap_or(u16::MAX)
    }

    /// Return the last window field value, including scaling according to RFC 1323.
    ///
    /// Used in internal calculations as well as packet generation.
    ///
    /// Unlike `remote_last_win`, we take into account new packets received (but not acknowledged)
    /// since the last window update and adjust the window length accordingly. This ensures a fair
    /// comparison between the last window length and the new window length we're going to
    /// advertise.
    #[inline]
    fn last_scaled_window(&self) -> Option<u16> {
        let last_ack = self.remote_last_ack?;
        let next_ack = self.remote_seq_no + self.rx_buffer.len();

        let last_win = (self.remote_last_win as usize) << self.remote_win_shift;
        // aios: the peer may send past the window we advertised (a zero window probe, or a shrunk window):
        // the edge is then behind what we have, and there is no window left (SeqNumber's subtraction panics)
        let edge = last_ack + last_win;
        let last_win_adjusted = if edge > next_ack { edge - next_ack } else { 0 };

        Some(u16::try_from(last_win_adjusted >> self.remote_win_shift).unwrap_or(u16::MAX))
    }

    /// Set the timeout duration.
    ///
    /// A socket with a timeout duration set will abort the connection if either of the following
    /// occurs:
    ///
    ///   * After a [connect](#method.connect) call, the remote endpoint does not respond within
    ///     the specified duration;
    ///   * After establishing a connection, there is data in the transmit buffer and the remote
    ///     endpoint exceeds the specified duration between any two packets it sends;
    ///   * After enabling [keep-alive](#method.set_keep_alive), the remote endpoint exceeds
    ///     the specified duration between any two packets it sends.
    pub fn set_timeout(&mut self, duration: Option<Duration>) {
        self.timeout = duration
    }

    /// Set the ACK delay duration.
    ///
    /// By default, the ACK delay is set to 10ms.
    pub fn set_ack_delay(&mut self, duration: Option<Duration>) {
        self.ack_delay = duration
    }

    /// Enable or disable Nagle's Algorithm.
    ///
    /// Also known as "tinygram prevention". By default, it is enabled.
    /// Disabling it is equivalent to Linux's TCP_NODELAY flag.
    ///
    /// When enabled, Nagle's Algorithm prevents sending segments smaller than MSS if
    /// there is data in flight (sent but not acknowledged). In other words, it ensures
    /// at most only one segment smaller than MSS is in flight at a time.
    ///
    /// It ensures better network utilization by preventing sending many very small packets,
    /// at the cost of increased latency in some situations, particularly when the remote peer
    /// has ACK delay enabled.
    pub fn set_nagle_enabled(&mut self, enabled: bool) {
        self.nagle = enabled
    }

    /// Return the keep-alive interval.
    ///
    /// See also the [set_keep_alive](#method.set_keep_alive) method.
    pub fn keep_alive(&self) -> Option<Duration> {
        self.keep_alive
    }

    /// Set the keep-alive interval.
    ///
    /// An idle socket with a keep-alive interval set will transmit a "keep-alive ACK" packet
    /// every time it receives no communication during that interval. As a result, three things
    /// may happen:
    ///
    ///   * The remote endpoint is fine and answers with an ACK packet.
    ///   * The remote endpoint has rebooted and answers with an RST packet.
    ///   * The remote endpoint has crashed and does not answer.
    ///
    /// The keep-alive functionality together with the timeout functionality allows to react
    /// to these error conditions.
    pub fn set_keep_alive(&mut self, interval: Option<Duration>) {
        self.keep_alive = interval;
        if self.keep_alive.is_some() {
            // If the connection is idle and we've just set the option, it would not take effect
            // until the next packet, unless we wind up the timer explicitly.
            self.timer.set_keep_alive();
        }
    }

    /// Return the time-to-live (IPv4) or hop limit (IPv6) value used in outgoing packets.
    ///
    /// See also the [set_hop_limit](#method.set_hop_limit) method
    pub fn hop_limit(&self) -> Option<u8> {
        self.hop_limit
    }

    /// Set the time-to-live (IPv4) or hop limit (IPv6) value used in outgoing packets.
    ///
    /// A socket without an explicitly set hop limit value uses the default [IANA recommended]
    /// value (64).
    ///
    /// # Panics
    ///
    /// This function panics if a hop limit value of 0 is given. See [RFC 1122 § 3.2.1.7].
    ///
    /// [IANA recommended]: https://www.iana.org/assignments/ip-parameters/ip-parameters.xhtml
    /// [RFC 1122 § 3.2.1.7]: https://tools.ietf.org/html/rfc1122#section-3.2.1.7
    pub fn set_hop_limit(&mut self, hop_limit: Option<u8>) {
        // A host MUST NOT send a datagram with a hop limit value of 0
        if let Some(0) = hop_limit {
            panic!("the time-to-live value of a packet must not be zero")
        }

        self.hop_limit = hop_limit
    }

    /// Return the listen endpoint
    #[inline]
    pub fn listen_endpoint(&self) -> IpListenEndpoint {
        self.listen_endpoint
    }

    /// Return the local endpoint, or None if not connected.
    #[inline]
    pub fn local_endpoint(&self) -> Option<IpEndpoint> {
        Some(self.tuple?.local)
    }

    /// Return the remote endpoint, or None if not connected.
    #[inline]
    pub fn remote_endpoint(&self) -> Option<IpEndpoint> {
        Some(self.tuple?.remote)
    }

    /// Return the connection state, in terms of the TCP state machine.
    #[inline]
    pub fn state(&self) -> State {
        self.state
    }

    /// The window scale that lets us offer a window of `capacity` octets.
    fn win_shift_for(capacity: usize) -> u8 {
        let log2 = mem::size_of::<usize>() * 8 - capacity.leading_zeros() as usize;
        log2.saturating_sub(16) as u8
    }

    /// aios: the window scale a socket with `set_rx_max(max)` offers
    pub fn aios_window_shift(max: usize) -> u8 {
        Self::win_shift_for(max)
    }

    /// aios: let the receive buffer grow up to `max` octets (see [rx_want](#method.rx_want)). The window scale is
    /// settled in the handshake, so this has to be called before `connect` or `listen`.
    pub fn set_rx_max(&mut self, max: usize) {
        debug_assert!(matches!(self.state, State::Closed));
        self.rx_max = max.min(1 << 30).max(self.rx_cap);
        self.remote_win_shift = Self::win_shift_for(self.rx_max);
    }

    /// aios: is this sequence number one that we may have sent and the peer has not acknowledged? An ICMP error is
    /// about this connection only then.
    pub fn unacked_seq(&self, seq: u32) -> bool {
        let seq = TcpSeqNumber(seq as i32);
        seq >= self.local_seq_no && seq <= self.local_seq_no + self.tx_buffer.len()
    }

    /// aios: the state of the connection and what it counted, for TCP_INFO (Linux's tcp_get_info)
    pub fn aios_info(&self) -> AiosInfo {
        let sent = (self.remote_last_seq - self.local_seq_no) as usize;
        let syn_fin = matches!(
            self.state,
            State::SynSent | State::SynReceived | State::FinWait1 | State::LastAck | State::Closing
        ) as usize;
        let in_flight = sent.min(self.tx_buffer.len() + syn_fin);
        AiosInfo {
            stats: self.aios,
            rtt: if self.rtte.sampled { self.rtte.rtt } else { 0 },
            rttvar: if self.rtte.sampled { self.rtte.deviation } else { 0 },
            min_rtt: self.rtte.min,
            rto: self.rtte.retransmission_timeout().total_millis(),
            backoff: self.rtte.rto_count,
            remote_mss: self.remote_mss,
            snd_wnd: self.remote_win_len,
            snd_wscale: self.remote_win_scale,
            rcv_wscale: self.remote_win_shift,
            sack: self.remote_has_sack,
            timestamps: self.tsval_generator.is_some(),
            rcv_wnd: (self.remote_last_win as usize) << self.remote_win_shift,
            in_flight,
            not_sent: self.tx_buffer.len().saturating_sub(in_flight.saturating_sub(syn_fin)),
            recovering: self.recovering,
            loss: self.rtte.rto_count > 0,
            sacked: self.board.total(),
            lost: if self.recovering { self.board.lost(self.local_seq_no, self.remote_mss, true) } else { 0 },
            again: self.board.again(),
            cwnd: if self.congestion_controller.unlimited() { u32::MAX } else { self.cwnd.cwnd },
            ssthresh: self.cwnd.ssthresh,
            overtaken: self.overtaken,
            fin_received: self.rx_fin_received,
        }
    }

    /// aios: the size the receive buffer should have, if it is too small for how fast the application reads what
    /// the peer sends in one round trip. Tell [grow_rx](#method.grow_rx).
    pub fn rx_want(&self) -> Option<usize> {
        (self.rx_tune.want > self.rx_cap).then_some(self.rx_tune.want)
    }

    /// aios: from now on the receive buffer holds up to `cap` octets (never less than before)
    pub fn grow_rx(&mut self, cap: usize) {
        self.rx_cap = self.rx_cap.max(cap);
    }

    /// aios: go on with a larger send buffer (Linux's tcp_sndbuf_expand: the application wants to send more than one
    /// round trip takes)
    pub fn grow_tx(&mut self, cap: usize) {
        self.tx_cap = self.tx_cap.max(cap);
    }

    /// aios: the segment size the congestion window is counted in: the peer's MSS, and what fits in the MTU
    fn effective_mss(&self, cx: &Context) -> usize {
        let ip_header_len = match self.tuple.map(|t| t.local.addr) {
            #[cfg(feature = "proto-ipv4")]
            Some(IpAddress::Ipv4(_)) => crate::wire::IPV4_HEADER_LEN,
            #[cfg(feature = "proto-ipv6")]
            Some(IpAddress::Ipv6(_)) => crate::wire::IPV6_HEADER_LEN,
            None => return self.remote_mss.max(1),
        };
        self.payload_max((cx.ip_mtu() - ip_header_len - TCP_HEADER_LEN).min(self.remote_mss))
    }

    /// aios: how much data fits in a segment of `mss` octets with the options that every segment has (RFC 6691): the
    /// timestamp (Linux's tcp_current_mss)
    fn payload_max(&self, mss: usize) -> usize {
        let options = if self.tsval_generator.is_some() { 12 } else { 0 };
        mss.saturating_sub(options).max(1)
    }

    /// aios: segments sent and not acknowledged (Linux's packets_out: what was sent again too)
    fn packets_out(&self, mss: usize) -> u32 {
        match self.aios.snd_max {
            Some(max) if max > self.local_seq_no => (max - self.local_seq_no).div_ceil(mss) as u32,
            _ => 0,
        }
    }

    /// aios: segments in the network (Linux's tcp_packets_in_flight): sent and not acknowledged, less those that the
    /// peer has or are lost, or (without SACK) that the duplicate ACKs say have arrived. After the timer ran out, what
    /// was sent before counts as lost.
    fn packets_in_flight(&self, mss: usize) -> u32 {
        let from = match self.undo {
            Some(Undo { frto: Frto::New(new), .. }) if new > self.local_seq_no => new,
            _ => self.local_seq_no,
        };
        let out = if self.remote_last_seq > from {
            self.remote_last_seq - from
        } else {
            0
        };
        if self.remote_has_sack {
            let lost = if self.recovering { self.board.lost(self.local_seq_no, mss, true) } else { 0 };
            let gone = self.board.between(from, self.remote_last_seq) + lost;
            return out.saturating_sub(gone).div_ceil(mss) as u32;
        }
        (out.div_ceil(mss) as u32).saturating_sub(self.cwnd.sacked_out)
    }

    /// aios: how many octets the congestion window lets out now (Linux's tcp_cwnd_test, in whole segments)
    fn cwnd_quota(&self, mss: usize) -> usize {
        if self.congestion_controller.unlimited() {
            return usize::MAX;
        }
        (self.cwnd.cwnd.saturating_sub(self.packets_in_flight(mss)) as usize).saturating_mul(mss)
    }

    /// aios: data went out (Linux's tcp_cwnd_validate): remember whether the window was all used in this round trip,
    /// else the most that was out, so that it grows only while it is used, and shrinks when it is not
    fn cwnd_validate(&mut self, now: Instant, mss: usize) {
        let packets_out = self.packets_out(mss);
        let limited = self.packets_in_flight(mss) >= self.cwnd.cwnd;
        let w = &mut self.cwnd;
        if w.usage_seq.map_or(true, |seq| self.local_seq_no >= seq)
            || limited
            || (!w.is_cwnd_limited && packets_out > w.max_packets_out)
        {
            w.is_cwnd_limited = limited;
            w.max_packets_out = packets_out;
            w.usage_seq = self.aios.snd_max;
        }
        let open = !self.recovering && !w.loss && w.sacked_out == 0 && self.board.is_empty() && !self.tx_buffer.is_full();
        let rto = self.rtte.retransmission_timeout().total_millis();
        w.starved(packets_out, congestion::ms(now), rto, open);
    }

    /// aios: measure the round trip and how much the application reads in one (called when data has arrived).
    fn tune_rx(&mut self, now: Instant) {
        let capacity = self.rx_cap;
        // No window scaling: more than 64 KiB cannot be offered.
        let max = self.rx_max.min((u16::MAX as usize) << self.remote_win_shift);
        if capacity >= max {
            return;
        }
        let Some(last_ack) = self.remote_last_ack else {
            return;
        };
        let next = self.remote_seq_no + self.rx_buffer.len();
        let offered = last_ack + ((self.remote_last_win as usize) << self.remote_win_shift);
        let t = &mut self.rx_tune;
        match t.win_end {
            None => {
                t.at = now;
                t.seq = self.remote_seq_no;
            }
            Some(end) if next >= end => {
                let took = (now - t.win_at).max(Duration::from_millis(1));
                t.rtt = Some(t.rtt.map_or(took, |r| r.min(took)));
            }
            Some(_) => {}
        }
        if t.win_end.map_or(true, |end| next >= end) {
            t.win_at = now;
            t.win_end = Some(offered.max(next + 1));
        }
        let Some(rtt) = t.rtt else { return };
        if now - t.at < rtt {
            return;
        }
        let read = self.remote_seq_no - t.seq;
        if read > t.space {
            // Twice as much: a sender that is still getting faster sends twice as much in the next round trip.
            let want = 2 * read + 16 * 1460;
            if want > capacity {
                t.want = want.max(2 * capacity).min(max);
            }
            t.space = read;
        }
        t.at = now;
        t.seq = self.remote_seq_no;
    }

    fn reset(&mut self) {
        self.state = State::Closed;
        self.timer = Timer::new();
        self.rtte = RttEstimator::default();
        self.aios = AiosStats::default();
        self.timeouts = 0;
        self.ended = None;
        self.assembler = Assembler::new();
        self.tx_buffer.clear();
        self.rx_buffer.clear();
        self.rx_fin_received = false;
        self.listen_endpoint = IpListenEndpoint::default();
        self.tuple = None;
        self.local_seq_no = TcpSeqNumber::default();
        self.remote_seq_no = TcpSeqNumber::default();
        self.remote_last_seq = TcpSeqNumber::default();
        self.remote_last_ack = None;
        self.remote_last_win = 0;
        self.remote_win_len = 0;
        self.remote_win_scale = None;
        self.remote_win_shift = Self::win_shift_for(self.rx_max);
        self.rx_tune = RxTune::new();
        self.remote_mss = DEFAULT_MSS;
        self.remote_last_ts = None;
        self.recover = None;
        self.recovering = false;
        self.resume = None;
        self.board.clear();
        self.piece = None;
        self.reorder_at = None;
        self.probe_at = None;
        self.probe = None;
        self.cut = None;
        self.overtaken = 0;
        self.overtaken_for = 0;
        self.twice = None;
        self.undo = None;
        self.cwnd = congestion::Window::new();
        self.congestion_controller.inner_mut().reset();
        self.ack_delay_timer = AckDelayTimer::Idle;
        self.challenge_ack_timer = Instant::from_secs(0);

        #[cfg(feature = "async")]
        {
            self.rx_waker.wake();
            self.tx_waker.wake();
        }
    }

    /// Start listening on the given endpoint.
    ///
    /// This function returns `Err(Error::InvalidState)` if the socket was already open
    /// (see [is_open](#method.is_open)), and `Err(Error::Unaddressable)`
    /// if the port in the given endpoint is zero.
    pub fn listen<T>(&mut self, local_endpoint: T) -> Result<(), ListenError>
    where
        T: Into<IpListenEndpoint>,
    {
        let local_endpoint = local_endpoint.into();
        if local_endpoint.port == 0 {
            return Err(ListenError::Unaddressable);
        }

        if self.is_open() {
            // If we were already listening to same endpoint there is nothing to do; exit early.
            //
            // In the past listening on an socket that was already listening was an error,
            // however this makes writing an acceptor loop with multiple sockets impossible.
            // Without this early exit, if you tried to listen on a socket that's already listening you'll
            // immediately get an error. The only way around this is to abort the socket first
            // before listening again, but this means that incoming connections can actually
            // get aborted between the abort() and the next listen().
            if matches!(self.state, State::Listen) && self.listen_endpoint == local_endpoint {
                return Ok(());
            } else {
                return Err(ListenError::InvalidState);
            }
        }

        self.reset();
        self.listen_endpoint = local_endpoint;
        self.tuple = None;
        self.set_state(State::Listen);
        Ok(())
    }

    /// aios: take a connection whose SYN and SYN-ACK this socket did not see (a SYN cookie came back): SYN-RECEIVED, as
    /// if it had. The host sets the timestamp generator before, if the peer uses timestamps.
    pub fn resume(&mut self, local: IpEndpoint, remote: IpEndpoint, h: AiosHandshake) {
        self.reset();
        self.tuple = Some(Tuple { local, remote });
        self.local_seq_no = TcpSeqNumber(h.seq as i32);
        self.remote_last_seq = self.local_seq_no + 1;
        self.remote_seq_no = TcpSeqNumber(h.peer_seq as i32) + 1;
        self.remote_last_ack = Some(self.remote_seq_no);
        self.remote_mss = h.mss as usize;
        self.remote_has_sack = h.sack;
        self.remote_win_scale = h.window_scale;
        if h.window_scale.is_none() {
            self.remote_win_shift = 0;
        }
        self.remote_last_win = u16::try_from(self.rx_window()).unwrap_or(u16::MAX) >> self.remote_win_shift;
        self.set_state(State::SynReceived);
    }

    /// Connect to a given endpoint.
    ///
    /// The local port must be provided explicitly. Assuming `fn get_ephemeral_port() -> u16`
    /// allocates a port between 49152 and 65535, a connection may be established as follows:
    ///
    /// ```no_run
    /// # #[cfg(all(
    /// #     feature = "medium-ethernet",
    /// #     feature = "proto-ipv4",
    /// # ))]
    /// # {
    /// # use smoltcp::socket::tcp::{Socket, SocketBuffer};
    /// # use smoltcp::iface::Interface;
    /// # use smoltcp::wire::IpAddress;
    /// #
    /// # fn get_ephemeral_port() -> u16 {
    /// #     49152
    /// # }
    /// #
    /// # let mut socket = Socket::new(
    /// #     SocketBuffer::new(vec![0; 1200]),
    /// #     SocketBuffer::new(vec![0; 1200])
    /// # );
    /// #
    /// # let mut iface: Interface = todo!();
    /// #
    /// socket.connect(
    ///     iface.context(),
    ///     (IpAddress::v4(10, 0, 0, 1), 80),
    ///     get_ephemeral_port()
    /// ).unwrap();
    /// # }
    /// ```
    ///
    /// The local address may optionally be provided.
    ///
    /// This function returns an error if the socket was open; see [is_open](#method.is_open).
    /// It also returns an error if the local or remote port is zero, or if the remote address
    /// is unspecified.
    pub fn connect<T, U>(
        &mut self,
        cx: &mut Context,
        remote_endpoint: T,
        local_endpoint: U,
    ) -> Result<(), ConnectError>
    where
        T: Into<IpEndpoint>,
        U: Into<IpListenEndpoint>,
    {
        let remote_endpoint: IpEndpoint = remote_endpoint.into();
        let local_endpoint: IpListenEndpoint = local_endpoint.into();

        if self.is_open() {
            return Err(ConnectError::InvalidState);
        }
        if remote_endpoint.port == 0 || remote_endpoint.addr.is_unspecified() {
            return Err(ConnectError::Unaddressable);
        }
        if local_endpoint.port == 0 {
            return Err(ConnectError::Unaddressable);
        }

        // If local address is not provided, choose it automatically.
        let local_endpoint = IpEndpoint {
            addr: match local_endpoint.addr {
                Some(addr) => {
                    if addr.is_unspecified() {
                        return Err(ConnectError::Unaddressable);
                    }
                    addr
                }
                None => cx
                    .get_source_address(&remote_endpoint.addr)
                    .ok_or(ConnectError::Unaddressable)?,
            },
            port: local_endpoint.port,
        };

        if local_endpoint.addr.version() != remote_endpoint.addr.version() {
            return Err(ConnectError::Unaddressable);
        }

        self.reset();
        let tuple = Tuple {
            local: local_endpoint,
            remote: remote_endpoint,
        };
        self.tuple = Some(tuple);
        self.set_state(State::SynSent);

        let seq = Self::random_seq_no(cx, tuple);
        self.local_seq_no = seq;
        self.remote_last_seq = seq;
        Ok(())
    }

    #[cfg(test)]
    fn random_seq_no(_cx: &mut Context, _tuple: Tuple) -> TcpSeqNumber {
        TcpSeqNumber(10000)
    }

    #[cfg(not(test))]
    fn random_seq_no(cx: &mut Context, tuple: Tuple) -> TcpSeqNumber {
        TcpSeqNumber(cx.tcp_isn(tuple.local, tuple.remote) as i32)
    }

    /// Close the transmit half of the full-duplex connection.
    ///
    /// Note that there is no corresponding function for the receive half of the full-duplex
    /// connection; only the remote end can close it. If you no longer wish to receive any
    /// data and would like to reuse the socket right away, use [abort](#method.abort).
    pub fn close(&mut self) {
        match self.state {
            // In the LISTEN state there is no established connection.
            State::Listen => self.set_state(State::Closed),
            // In the SYN-SENT state the remote endpoint is not yet synchronized and, upon
            // receiving an RST, will abort the connection.
            State::SynSent => self.set_state(State::Closed),
            // In the SYN-RECEIVED, ESTABLISHED and CLOSE-WAIT states the transmit half
            // of the connection is open, and needs to be explicitly closed with a FIN.
            State::SynReceived | State::Established => self.set_state(State::FinWait1),
            State::CloseWait => self.set_state(State::LastAck),
            // In the FIN-WAIT-1, FIN-WAIT-2, CLOSING, LAST-ACK, TIME-WAIT and CLOSED states,
            // the transmit half of the connection is already closed, and no further
            // action is needed.
            State::FinWait1
            | State::FinWait2
            | State::Closing
            | State::TimeWait
            | State::LastAck
            | State::Closed => (),
        }
    }

    /// Aborts the connection, if any.
    ///
    /// This function instantly closes the socket. One reset packet will be sent to the remote
    /// endpoint.
    ///
    /// In terms of the TCP state machine, the socket may be in any state and is moved to
    /// the `CLOSED` state.
    pub fn abort(&mut self) {
        self.set_state(State::Closed);
    }

    /// aios: drop the connection without sending anything (Linux's tcp_done when an ICMP error ends a
    /// connection in SYN-SENT). `abort` and `close` leave the endpoint set, so the socket then sends an RST.
    pub fn forget(&mut self) {
        self.reset();
    }

    /// aios: when listening, leave SYNs of the other IP version to the next socket on the same port
    pub fn set_version(&mut self, version: Option<IpVersion>) {
        self.version = version;
    }

    /// aios: give up after this many tries (None: never)
    pub fn set_give_up(&mut self, give_up: Option<AiosGiveUp>) {
        self.give_up = give_up;
        if self.keepalive().is_none() {
            self.keep_heard = None;
            self.keep_probes = 0;
        }
    }

    fn keepalive(&self) -> Option<(Duration, Duration, u8)> {
        self.give_up.and_then(|g| g.keepalive)
    }

    /// aios: when to ask an idle peer whether it is still there (Linux's tcp_keepalive_timer: not with data under way,
    /// which has its own timers)
    fn keep_due(&self) -> Option<Instant> {
        let (idle, interval, _) = self.keepalive()?;
        let heard = self.keep_heard?;
        let open = !matches!(
            self.state,
            State::Closed | State::Listen | State::SynSent | State::SynReceived | State::TimeWait
        );
        (open && self.tx_buffer.is_empty() && self.remote_last_seq == self.local_seq_no)
            .then(|| if self.keep_probes == 0 { heard + idle } else { self.keep_asked + interval })
    }

    /// aios: what `set_give_up` set
    pub fn give_up(&self) -> Option<AiosGiveUp> {
        self.give_up
    }

    /// aios: how the connection ended, if it was not closed here
    pub fn ended(&self) -> Option<AiosEnd> {
        self.ended
    }

    /// aios: the retransmission timer ran out, `since` after it was set: is it enough? (Linux's tcp_write_timeout and
    /// retransmits_timed_out)
    fn gives_up(&mut self, now: Instant, since: Duration) -> bool {
        let Some(g) = self.give_up else { return false };
        let syn = self.state == State::SynSent;
        if self.timeouts == 0 {
            self.unanswered = now - since;
            return false;
        }
        let limit = g.user_timeout.unwrap_or_else(|| if syn { model_timeout(g.syn_retries, RTTE_INITIAL_RTO as u64) } else { model_timeout(g.retries, RTTE_MIN_MARGIN as u64) });
        (syn && self.timeouts >= g.syn_retries.saturating_add(SYN_LINEAR)) || now >= self.unanswered + limit
    }

    /// aios: a window probe is due: has the peer's window been closed for too long? (Linux's tcp_probe_timer)
    fn probes_give_up(&self, now: Instant) -> bool {
        let Some(g) = self.give_up else { return false };
        self.probes >= g.retries
            || (g.orphan && self.rtte.retransmission_timeout() >= Duration::from_millis(RTTE_MAX_RTO as u64))
            || matches!((g.user_timeout, self.probe_since), (Some(t), Some(since)) if now >= since + t)
    }

    /// aios: the peer is gone: nothing more is sent, not even an RST (Linux's tcp_write_err and tcp_done). What arrived
    /// can still be read.
    fn gone(&mut self, cx: &mut Context) {
        self.set_state(State::Closed);
        self.timer = Timer::new();
        self.tx_buffer.clear();
        self.tuple = None;
        self.ended = Some(AiosEnd::TimedOut);
    }

    /// aios: how long to wait for the peer's answer: not past TCP_USER_TIMEOUT (Linux's tcp_clamp_rto_to_user_timeout)
    fn answer_wait(&self, now: Instant) -> Duration {
        let rto = self.rtte.retransmission_timeout();
        match self.give_up.and_then(|g| g.user_timeout) {
            Some(t) if self.timeouts > 0 => {
                let end = self.unanswered + t;
                rto.min(if end > now { end - now } else { Duration::from_millis(1) })
            }
            _ => rto,
        }
    }

    /// Return whether the socket is passively listening for incoming connections.
    ///
    /// In terms of the TCP state machine, the socket must be in the `LISTEN` state.
    #[inline]
    pub fn is_listening(&self) -> bool {
        match self.state {
            State::Listen => true,
            _ => false,
        }
    }

    /// Return whether the socket is open.
    ///
    /// This function returns true if the socket will process incoming or dispatch outgoing
    /// packets. Note that this does not mean that it is possible to send or receive data through
    /// the socket; for that, use [can_send](#method.can_send) or [can_recv](#method.can_recv).
    ///
    /// In terms of the TCP state machine, the socket must not be in the `CLOSED`
    /// or `TIME-WAIT` states.
    #[inline]
    pub fn is_open(&self) -> bool {
        match self.state {
            State::Closed => false,
            State::TimeWait => false,
            _ => true,
        }
    }

    /// Return whether a connection is active.
    ///
    /// This function returns true if the socket is actively exchanging packets with
    /// a remote endpoint. Note that this does not mean that it is possible to send or receive
    /// data through the socket; for that, use [can_send](#method.can_send) or
    /// [can_recv](#method.can_recv).
    ///
    /// If a connection is established, [abort](#method.close) will send a reset to
    /// the remote endpoint.
    ///
    /// In terms of the TCP state machine, the socket must not be in the `CLOSED`, `TIME-WAIT`,
    /// or `LISTEN` state.
    #[inline]
    pub fn is_active(&self) -> bool {
        match self.state {
            State::Closed => false,
            State::TimeWait => false,
            State::Listen => false,
            _ => true,
        }
    }

    /// Return whether the transmit half of the full-duplex connection is open.
    ///
    /// This function returns true if it's possible to send data and have it arrive
    /// to the remote endpoint. However, it does not make any guarantees about the state
    /// of the transmit buffer, and even if it returns true, [send](#method.send) may
    /// not be able to enqueue any octets.
    ///
    /// In terms of the TCP state machine, the socket must be in the `ESTABLISHED` or
    /// `CLOSE-WAIT` state.
    #[inline]
    pub fn may_send(&self) -> bool {
        match self.state {
            State::Established => true,
            // In CLOSE-WAIT, the remote endpoint has closed our receive half of the connection
            // but we still can transmit indefinitely.
            State::CloseWait => true,
            _ => false,
        }
    }

    /// Return whether the receive half of the full-duplex connection is open.
    ///
    /// This function returns true if it's possible to receive data from the remote endpoint.
    /// It will return true while there is data in the receive buffer, and if there isn't,
    /// as long as the remote endpoint has not closed the connection.
    ///
    /// In terms of the TCP state machine, the socket must be in the `ESTABLISHED`,
    /// `FIN-WAIT-1`, or `FIN-WAIT-2` state, or have data in the receive buffer instead.
    #[inline]
    pub fn may_recv(&self) -> bool {
        match self.state {
            State::Established => true,
            // In FIN-WAIT-1/2, we have closed our transmit half of the connection but
            // we still can receive indefinitely.
            State::FinWait1 | State::FinWait2 => true,
            // If we have something in the receive buffer, we can receive that.
            _ if !self.rx_buffer.is_empty() => true,
            _ => false,
        }
    }

    /// Check whether the transmit half of the full-duplex connection is open
    /// (see [may_send](#method.may_send)), and the transmit buffer is not full.
    #[inline]
    pub fn can_send(&self) -> bool {
        if !self.may_send() {
            return false;
        }

        self.tx_buffer.len() < self.tx_cap && !(self.tx_short && self.tx_buffer.is_full())
    }

    /// Return the maximum number of bytes inside the recv buffer.
    #[inline]
    pub fn recv_capacity(&self) -> usize {
        self.rx_cap
    }

    /// Return the maximum number of bytes inside the transmit buffer.
    #[inline]
    pub fn send_capacity(&self) -> usize {
        self.tx_cap
    }

    /// Check whether the receive half of the full-duplex connection buffer is open
    /// (see [may_recv](#method.may_recv)), and the receive buffer is not empty.
    #[inline]
    pub fn can_recv(&self) -> bool {
        if !self.may_recv() {
            return false;
        }

        !self.rx_buffer.is_empty()
    }

    fn send_impl<'b, F, R>(&'b mut self, f: F) -> Result<R, SendError>
    where
        F: FnOnce(&'b mut SocketBuffer<'a>) -> (usize, R),
    {
        if !self.may_send() {
            return Err(SendError::InvalidState);
        }

        let old_length = self.tx_buffer.len();
        let (size, result) = f(&mut self.tx_buffer);
        if size > 0 {
            // The connection might have been idle for a long time, and so remote_last_ts
            // would be far in the past. Unless we clear it here, we'll abort the connection
            // down over in dispatch() by erroneously detecting it as timed out.
            if old_length == 0 {
                self.remote_last_ts = None
            }

            #[cfg(any(test, feature = "verbose"))]
            tcp_trace!(
                "tx buffer: enqueueing {} octets (now {})",
                size,
                old_length + size
            );
        }
        Ok(result)
    }

    /// Call `f` with the largest contiguous slice of octets in the transmit buffer,
    /// and enqueue the amount of elements returned by `f`.
    ///
    /// This function returns `Err(Error::Illegal)` if the transmit half of
    /// the connection is not open; see [may_send](#method.may_send).
    pub fn send<'b, F, R>(&'b mut self, f: F) -> Result<R, SendError>
    where
        F: FnOnce(&'b mut [u8]) -> (usize, R),
    {
        if self.may_send() {
            self.tx_room(self.tx_cap);
        }
        self.send_impl(|tx_buffer| tx_buffer.enqueue_many_with(f))
    }

    /// Enqueue a sequence of octets to be sent, and fill it from a slice.
    ///
    /// This function returns the amount of octets actually enqueued, which is limited
    /// by the amount of free space in the transmit buffer; down to zero.
    ///
    /// See also [send](#method.send).
    pub fn send_slice(&mut self, data: &[u8]) -> Result<usize, SendError> {
        // aios: without memory, what fits (0 if nothing does)
        if self.may_send() {
            self.tx_room(data.len());
        }
        self.send_impl(|tx_buffer| {
            let size = tx_buffer.enqueue_slice(data);
            (size, size)
        })
    }

    fn recv_error_check(&mut self) -> Result<(), RecvError> {
        // We may have received some data inside the initial SYN, but until the connection
        // is fully open we must not dequeue any data, as it may be overwritten by e.g.
        // another (stale) SYN. (We do not support TCP Fast Open.)
        if !self.may_recv() {
            if self.rx_fin_received {
                return Err(RecvError::Finished);
            }
            return Err(RecvError::InvalidState);
        }

        Ok(())
    }

    fn recv_impl<'b, F, R>(&'b mut self, f: F) -> Result<R, RecvError>
    where
        F: FnOnce(&'b mut SocketBuffer<'a>) -> (usize, R),
    {
        self.recv_error_check()?;

        let _old_length = self.rx_buffer.len();
        let (size, result) = f(&mut self.rx_buffer);
        self.remote_seq_no += size;
        if size > 0 {
            #[cfg(any(test, feature = "verbose"))]
            tcp_trace!(
                "rx buffer: dequeueing {} octets (now {})",
                size,
                _old_length - size
            );
        }
        Ok(result)
    }

    /// Call `f` with the largest contiguous slice of octets in the receive buffer,
    /// and dequeue the amount of elements returned by `f`.
    ///
    /// This function errors if the receive half of the connection is not open.
    ///
    /// If the receive half has been gracefully closed (with a FIN packet), `Err(Error::Finished)`
    /// is returned. In this case, the previously received data is guaranteed to be complete.
    ///
    /// In all other cases, `Err(Error::Illegal)` is returned and previously received data (if any)
    /// may be incomplete (truncated).
    pub fn recv<'b, F, R>(&'b mut self, f: F) -> Result<R, RecvError>
    where
        F: FnOnce(&'b mut [u8]) -> (usize, R),
    {
        self.recv_impl(|rx_buffer| rx_buffer.dequeue_many_with(f))
    }

    /// Dequeue a sequence of received octets, and fill a slice from it.
    ///
    /// This function returns the amount of octets actually dequeued, which is limited
    /// by the amount of occupied space in the receive buffer; down to zero.
    ///
    /// See also [recv](#method.recv).
    pub fn recv_slice(&mut self, data: &mut [u8]) -> Result<usize, RecvError> {
        self.recv_impl(|rx_buffer| {
            let size = rx_buffer.dequeue_slice(data);
            (size, size)
        })
    }

    /// Peek at a sequence of received octets without removing them from
    /// the receive buffer, and return a pointer to it.
    ///
    /// This function otherwise behaves identically to [recv](#method.recv).
    pub fn peek(&mut self, size: usize) -> Result<&[u8], RecvError> {
        self.recv_error_check()?;

        let buffer = self.rx_buffer.get_allocated(0, size);
        if !buffer.is_empty() {
            #[cfg(any(test, feature = "verbose"))]
            tcp_trace!("rx buffer: peeking at {} octets", buffer.len());
        }
        Ok(buffer)
    }

    /// Peek at a sequence of received octets without removing them from
    /// the receive buffer, and fill a slice from it.
    ///
    /// This function otherwise behaves identically to [recv_slice](#method.recv_slice).
    pub fn peek_slice(&mut self, data: &mut [u8]) -> Result<usize, RecvError> {
        Ok(self.rx_buffer.read_allocated(0, data))
    }

    /// Return the amount of octets queued in the transmit buffer.
    ///
    /// Note that the Berkeley sockets interface does not have an equivalent of this API.
    pub fn send_queue(&self) -> usize {
        self.tx_buffer.len()
    }

    /// aios: the sequence number of the first octet in the transmit buffer (snd_una once the SYN is
    /// acknowledged), so that local_seq_no() + send_queue() is the end of the written data
    pub fn local_seq_no(&self) -> u32 {
        self.local_seq_no.0 as u32
    }

    /// Return the amount of octets queued in the receive buffer. This value can be larger than
    /// the slice read by the next `recv` or `peek` call because it includes all queued octets,
    /// and not only the octets that may be returned as a contiguous slice.
    ///
    /// Note that the Berkeley sockets interface does not have an equivalent of this API.
    pub fn recv_queue(&self) -> usize {
        self.rx_buffer.len()
    }

    fn set_state(&mut self, state: State) {
        if self.state != state {
            tcp_trace!("state={}=>{}", self.state, state);
        }

        self.state = state;

        #[cfg(feature = "async")]
        {
            // Wake all tasks waiting. Even if we haven't received/sent data, this
            // is needed because return values of functions may change depending on the state.
            // For example, a pending read has to fail with an error if the socket is closed.
            self.rx_waker.wake();
            self.tx_waker.wake();
        }
    }

    pub(crate) fn reply(ip_repr: &IpRepr, repr: &TcpRepr) -> (IpRepr, TcpRepr<'static>) {
        let reply_repr = TcpRepr {
            src_port: repr.dst_port,
            dst_port: repr.src_port,
            control: TcpControl::None,
            seq_number: TcpSeqNumber(0),
            ack_number: None,
            window_len: 0,
            window_scale: None,
            max_seg_size: None,
            sack_permitted: false,
            sack_ranges: [None, None, None],
            timestamp: None,
            payload: &[],
        };
        let ip_reply_repr = IpRepr::new(
            ip_repr.dst_addr(),
            ip_repr.src_addr(),
            IpProtocol::Tcp,
            reply_repr.buffer_len(),
            64,
        );
        (ip_reply_repr, reply_repr)
    }

    pub(crate) fn rst_reply(ip_repr: &IpRepr, repr: &TcpRepr) -> (IpRepr, TcpRepr<'static>) {
        debug_assert!(repr.control != TcpControl::Rst);

        let (ip_reply_repr, mut reply_repr) = Self::reply(ip_repr, repr);

        // See https://www.snellman.net/blog/archive/2016-02-01-tcp-rst/ for explanation
        // of why we sometimes send an RST and sometimes an RST|ACK
        reply_repr.control = TcpControl::Rst;
        reply_repr.seq_number = repr.ack_number.unwrap_or_default();
        if repr.control == TcpControl::Syn && repr.ack_number.is_none() {
            reply_repr.ack_number = Some(repr.seq_number + repr.segment_len());
        }

        (ip_reply_repr, reply_repr)
    }

    /// aios: the SYN-ACK of a SYN cookie. What the SYN offered is not kept anywhere: the host finds the MSS in the number
    /// that comes back, and the scale and SACK in the timestamp, so without a timestamp there is neither (Linux's
    /// tcp_clear_options in tcp_conn_request)
    pub(crate) fn cookie_reply(
        cx: &Context,
        ip_repr: &IpRepr,
        repr: &TcpRepr,
        cookie: crate::iface::TcpCookie,
    ) -> (IpRepr, TcpRepr<'static>) {
        let (mut ip_reply_repr, mut reply_repr) = Self::reply(ip_repr, repr);
        reply_repr.control = TcpControl::Syn;
        reply_repr.seq_number = TcpSeqNumber(cookie.seq as i32);
        reply_repr.ack_number = Some(repr.seq_number + 1);
        reply_repr.window_len = cookie.window;
        reply_repr.max_seg_size =
            Some((cx.ip_mtu() - ip_reply_repr.header_len() - TCP_HEADER_LEN) as u16);
        if let Some(ts) = repr.timestamp {
            reply_repr.timestamp = Some(TcpTimestampRepr::new(cookie.tsval, ts.tsval));
            reply_repr.sack_permitted = repr.sack_permitted;
            reply_repr.window_scale = repr.window_scale.map(|_| cookie.window_shift);
        }
        ip_reply_repr.set_payload_len(reply_repr.buffer_len());
        (ip_reply_repr, reply_repr)
    }

    fn ack_reply(&mut self, ip_repr: &IpRepr, repr: &TcpRepr) -> (IpRepr, TcpRepr<'static>) {
        let (mut ip_reply_repr, mut reply_repr) = Self::reply(ip_repr, repr);
        reply_repr.timestamp = repr
            .timestamp
            .and_then(|tcp_ts| tcp_ts.generate_reply(self.tsval_generator));

        // From RFC 793:
        // [...] an empty acknowledgment segment containing the current send-sequence number
        // and an acknowledgment indicating the next sequence number expected
        // to be received.
        reply_repr.seq_number = self.remote_last_seq;
        reply_repr.ack_number = Some(self.remote_seq_no + self.rx_buffer.len());
        self.remote_last_ack = reply_repr.ack_number;

        // From RFC 1323:
        // The window field [...] of every outgoing segment, with the exception of SYN
        // segments, is right-shifted by [advertised scale value] bits[...]
        reply_repr.window_len = self.scaled_window();
        self.remote_last_win = reply_repr.window_len;

        // If the remote supports selective acknowledgement, add the option to the outgoing
        // segment.
        let twice = self.twice.take();
        if self.remote_has_sack {
            net_debug!("sending sACK option with current assembler ranges");

            // RFC 2018: The first SACK block (i.e., the one immediately following the kind and
            // length fields in the option) MUST specify the contiguous block of data containing
            // the segment which triggered this ACK, unless that segment advanced the
            // Acknowledgment Number field in the header.
            reply_repr.sack_ranges[0] = None;

            if let Some(last_seg_seq) = self.local_rx_last_seq.map(|s| s.0 as u32) {
                reply_repr.sack_ranges[0] = self
                    .assembler
                    .iter_data(reply_repr.ack_number.map(|s| s.0 as usize).unwrap_or(0))
                    .map(|(left, right)| (left as u32, right as u32))
                    .find(|(left, right)| *left <= last_seg_seq && *right >= last_seg_seq);
            }

            if reply_repr.sack_ranges[0].is_none() {
                // The matching segment was removed from the assembler, meaning the acknowledgement
                // number has advanced, or there was no previous sACK.
                //
                // While the RFC says we SHOULD keep a list of reported sACK ranges, and iterate
                // through those, that is currently infeasible. Instead, we offer the range with
                // the lowest sequence number (if one exists) to hint at what segments would
                // most quickly advance the acknowledgement number.
                reply_repr.sack_ranges[0] = self
                    .assembler
                    .iter_data(reply_repr.ack_number.map(|s| s.0 as usize).unwrap_or(0))
                    .map(|(left, right)| (left as u32, right as u32))
                    .next();
            }

            // aios: and two more (Linux sends up to four), so that the sender can fill several holes at once.
            let first = reply_repr.sack_ranges[0];
            let ack = reply_repr.ack_number.map(|s| s.0 as usize).unwrap_or(0);
            let mut others = self
                .assembler
                .iter_data(ack)
                .map(|(left, right)| (left as u32, right as u32))
                .filter(|r| Some(*r) != first);
            reply_repr.sack_ranges[1] = others.next();
            reply_repr.sack_ranges[2] = others.next();
            // aios: what came twice goes first, before the range that it is in, if any
            if let Some((from, to)) = twice {
                let [a, b, _] = reply_repr.sack_ranges;
                reply_repr.sack_ranges = [Some((from.0 as u32, to.0 as u32)), a, b];
            }
        }

        // Since the sACK option may have changed the length of the payload, update that.
        ip_reply_repr.set_payload_len(reply_repr.buffer_len());
        (ip_reply_repr, reply_repr)
    }

    fn challenge_ack_reply(
        &mut self,
        cx: &mut Context,
        ip_repr: &IpRepr,
        repr: &TcpRepr,
    ) -> Option<(IpRepr, TcpRepr<'static>)> {
        if cx.now() < self.challenge_ack_timer {
            return None;
        }

        // Rate-limit to 1 per second max.
        self.challenge_ack_timer = cx.now() + Duration::from_secs(1);

        Some(self.ack_reply(ip_repr, repr))
    }

    pub(crate) fn accepts(&self, _cx: &mut Context, ip_repr: &IpRepr, repr: &TcpRepr) -> bool {
        if self.state == State::Closed {
            return false;
        }

        // If we're still listening for SYNs and the packet has an ACK, it cannot
        // be destined to this socket, but another one may well listen on the same
        // local endpoint.
        if self.state == State::Listen && repr.ack_number.is_some() {
            return false;
        }

        if let Some(tuple) = &self.tuple {
            // Reject packets not matching the 4-tuple
            ip_repr.dst_addr() == tuple.local.addr
                && repr.dst_port == tuple.local.port
                && ip_repr.src_addr() == tuple.remote.addr
                && repr.src_port == tuple.remote.port
        } else {
            // We're listening, reject packets not matching the listen endpoint.
            let addr_ok = match self.listen_endpoint.addr {
                Some(addr) => ip_repr.dst_addr() == addr,
                None => true,
            };
            addr_ok
                && self.version.is_none_or(|v| v == ip_repr.version())
                && repr.dst_port != 0 && repr.dst_port == self.listen_endpoint.port
        }
    }

    pub(crate) fn process(
        &mut self,
        cx: &mut Context,
        ip_repr: &IpRepr,
        repr: &TcpRepr,
    ) -> Option<(IpRepr, TcpRepr<'static>)> {
        debug_assert!(self.accepts(cx, ip_repr, repr));
        self.aios.segs_in = self.aios.segs_in.wrapping_add(1);
        if repr.ack_number.is_some() {
            self.aios.last_ack_in = Some(cx.now());
        }

        // Consider how much the sequence number space differs from the transmit buffer space.
        let (sent_syn, sent_fin) = match self.state {
            // In SYN-SENT or SYN-RECEIVED, we've just sent a SYN.
            State::SynSent | State::SynReceived => (true, false),
            // In FIN-WAIT-1, LAST-ACK, or CLOSING, we've just sent a FIN.
            State::FinWait1 | State::LastAck | State::Closing => (false, true),
            // In all other states we've already got acknowledgements for
            // all of the control flags we sent.
            _ => (false, false),
        };
        let control_len = (sent_syn as usize) + (sent_fin as usize);

        // Reject unacceptable acknowledgements.
        match (self.state, repr.control, repr.ack_number) {
            // An RST received in response to initial SYN is acceptable if it acknowledges
            // the initial SYN.
            (State::SynSent, TcpControl::Rst, None) => {
                net_debug!("unacceptable RST (expecting RST|ACK) in response to initial SYN");
                return None;
            }
            (State::SynSent, TcpControl::Rst, Some(ack_number)) => {
                if ack_number != self.local_seq_no + 1 {
                    net_debug!("unacceptable RST|ACK in response to initial SYN");
                    return None;
                }
            }
            // Any other RST need only have a valid sequence number.
            (_, TcpControl::Rst, _) => (),
            // The initial SYN cannot contain an acknowledgement.
            (State::Listen, _, None) => (),
            // This case is handled in `accepts()`.
            (State::Listen, _, Some(_)) => unreachable!(),
            // SYN|ACK in the SYN-SENT state must have the exact ACK number.
            (State::SynSent, TcpControl::Syn, Some(ack_number)) => {
                if ack_number != self.local_seq_no + 1 {
                    net_debug!("unacceptable SYN|ACK in response to initial SYN");
                    return Some(Self::rst_reply(ip_repr, repr));
                }
            }
            // TCP simultaneous open.
            // This is required by RFC 9293, which states "A TCP implementation MUST support
            // simultaneous open attempts (MUST-10)."
            (State::SynSent, TcpControl::Syn, None) => (),
            // ACKs in the SYN-SENT state are invalid.
            (State::SynSent, TcpControl::None, Some(ack_number)) => {
                // If the sequence number matches, ignore it instead of RSTing.
                // I'm not sure why, I think it may be a workaround for broken TCP
                // servers, or a defense against reordering. Either way, if Linux
                // does it, we do too.
                if ack_number == self.local_seq_no + 1 {
                    net_debug!(
                        "expecting a SYN|ACK, received an ACK with the right ack_number, ignoring."
                    );
                    return None;
                }

                net_debug!(
                    "expecting a SYN|ACK, received an ACK with the wrong ack_number, sending RST."
                );
                return Some(Self::rst_reply(ip_repr, repr));
            }
            // Anything else in the SYN-SENT state is invalid.
            (State::SynSent, _, _) => {
                net_debug!("expecting a SYN|ACK");
                return None;
            }
            // Every packet after the initial SYN must be an acknowledgement.
            (_, _, None) => {
                net_debug!("expecting an ACK");
                return None;
            }
            // ACK in the SYN-RECEIVED state must have the exact ACK number, or we RST it.
            (State::SynReceived, _, Some(ack_number)) => {
                if ack_number != self.local_seq_no + 1 {
                    net_debug!("unacceptable ACK in response to SYN|ACK");
                    return Some(Self::rst_reply(ip_repr, repr));
                }
            }
            // Every acknowledgement must be for transmitted but unacknowledged data.
            (_, _, Some(ack_number)) => {
                let unacknowledged = self.tx_buffer.len() + control_len;

                // Acceptable ACK range (both inclusive)
                let mut ack_min = self.local_seq_no;
                let ack_max = self.local_seq_no + unacknowledged;

                // If we have sent a SYN, it MUST be acknowledged.
                if sent_syn {
                    ack_min += 1;
                }

                if ack_number < ack_min {
                    net_debug!(
                        "duplicate ACK ({} not in {}...{})",
                        ack_number,
                        ack_min,
                        ack_max
                    );
                    return None;
                }

                if ack_number > ack_max {
                    net_debug!(
                        "unacceptable ACK ({} not in {}...{})",
                        ack_number,
                        ack_min,
                        ack_max
                    );
                    return self.challenge_ack_reply(cx, ip_repr, repr);
                }
            }
        }

        let window_start = self.remote_seq_no + self.rx_buffer.len();
        let window_end = self.remote_seq_no + self.rx_cap;
        let segment_start = repr.seq_number;
        let segment_end = repr.seq_number + repr.payload.len();

        let (payload, payload_offset) = match self.state {
            // In LISTEN and SYN-SENT states, we have not yet synchronized with the remote end.
            State::Listen | State::SynSent => (&[][..], 0),
            _ => {
                // https://www.rfc-editor.org/rfc/rfc9293.html#name-segment-acceptability-tests
                let segment_in_window = match (
                    segment_start == segment_end,
                    window_start == window_end,
                ) {
                    (true, _) if segment_end == window_start - 1 => {
                        net_debug!(
                            "received a keep-alive or window probe packet, will send an ACK"
                        );
                        false
                    }
                    (true, true) => {
                        if window_start == segment_start {
                            true
                        } else {
                            net_debug!(
                                "zero-length segment not inside zero-length window, will send an ACK."
                            );
                            false
                        }
                    }
                    (true, false) => {
                        if window_start <= segment_start && segment_start < window_end {
                            true
                        } else {
                            net_debug!("zero-length segment not inside window, will send an ACK.");
                            false
                        }
                    }
                    (false, true) => {
                        net_debug!(
                            "non-zero-length segment with zero receive window, will only send an ACK"
                        );
                        false
                    }
                    (false, false) => {
                        if (window_start <= segment_start && segment_start < window_end)
                            || (window_start < segment_end && segment_end <= window_end)
                        {
                            true
                        } else {
                            net_debug!(
                                "segment not in receive window ({}..{} not intersecting {}..{}), will send challenge ACK",
                                segment_start,
                                segment_end,
                                window_start,
                                window_end
                            );
                            false
                        }
                    }
                };

                // aios: a RST that is in the window but not the next octet may come from someone who guesses: the real
                // peer answers our ACK with an exact one (RFC 5961 3.2, Linux's tcp_validate_incoming)
                if segment_in_window
                    && repr.control == TcpControl::Rst
                    && self.state != State::SynReceived
                    && segment_start != window_start
                {
                    return self.challenge_ack_reply(cx, ip_repr, repr);
                }

                if segment_in_window {
                    let overlap_start = window_start.max(segment_start);
                    let overlap_end = window_end.min(segment_end);

                    // the checks done above imply this.
                    debug_assert!(overlap_start <= overlap_end);

                    self.local_rx_last_seq = Some(repr.seq_number);

                    (
                        &repr.payload[overlap_start - segment_start..overlap_end - segment_start],
                        overlap_start - window_start,
                    )
                } else {
                    // If we're in the TIME-WAIT state, restart the TIME-WAIT timeout, since
                    // the remote end may not have realized we've closed the connection.
                    if self.state == State::TimeWait {
                        self.timer.set_for_close(cx.now());
                    } else if segment_start < segment_end && !matches!(repr.control, TcpControl::Syn | TcpControl::Rst) {
                        // aios: data that we had: an ACK each time (Linux's tcp_send_dupack; only what has no data
                        // can go back and forth for ever), and it says so
                        if segment_end <= window_start {
                            self.twice = Some((segment_start, segment_end));
                        }
                        return Some(self.ack_reply(ip_repr, repr));
                    }

                    return self.challenge_ack_reply(cx, ip_repr, repr);
                }
            }
        };

        // aios: the peer has said FIN: nothing can come after it, and what claims to is not data (RFC 9293 3.10.7.4).
        // Its ACK still counts. The rx buffer would take it, the reader would see bytes after the end of the stream, and
        // closing would send a RST for what was not read (Linux 7.5's 0b6f54c904)
        let payload = match self.state {
            State::CloseWait | State::Closing | State::LastAck | State::TimeWait => &[][..],
            _ => payload,
        };

        // aios: storage for the payload. Without memory the segment is lost, and the peer sends it again (Linux's
        // tcp_try_rmem_schedule)
        if !payload.is_empty() && !self.rx_room(self.rx_buffer.len() + payload_offset + payload.len()) {
            return None;
        }

        // Compute the amount of acknowledged octets, removing the SYN and FIN bits
        // from the sequence space.
        let mut ack_len = 0;
        let mut ack_of_fin = false;
        let mut ack_all = false;
        if repr.control != TcpControl::Rst {
            if let Some(ack_number) = repr.ack_number {
                // Sequence number corresponding to the first byte in `tx_buffer`.
                // This normally equals `local_seq_no`, but is 1 higher if we have sent a SYN,
                // as the SYN occupies 1 sequence number "before" the data.
                let tx_buffer_start_seq = self.local_seq_no + (sent_syn as usize);

                if ack_number >= tx_buffer_start_seq {
                    ack_len = ack_number - tx_buffer_start_seq;

                    // We could've sent data before the FIN, so only remove FIN from the sequence
                    // space if all of that data is acknowledged.
                    if sent_fin && self.tx_buffer.len() + 1 == ack_len {
                        ack_len -= 1;
                        tcp_trace!("received ACK of FIN");
                        ack_of_fin = true;
                    }

                    // aios: or more, when what was lost arrived while it was being sent again
                    ack_all = self.remote_last_seq <= ack_number
                }

                let rtt = self.rtte.on_ack(cx.now(), ack_number);
                if ack_len > 0 || rtt.is_some() {
                    let echo = repr.timestamp.zip(self.tsval_generator).map(|(t, now)| now().wrapping_sub(t.tsecr));
                    let sample = congestion::Sample {
                        now: cx.now().total_micros().max(0) as u64,
                        rtt,
                        // (an answer to something older than an hour is none)
                        echo: echo.filter(|&ms| ms < 3_600_000).map(|ms| ms * 1000),
                        srtt: self.rtte.fine,
                        mss: self.effective_mss(cx) as u32,
                        una: ack_number,
                        nxt: self.remote_last_seq.max(ack_number),
                    };
                    self.congestion_controller.inner_mut().acked(&mut self.cwnd, &sample);
                }
            }
        }

        // Disregard control flags we don't care about or shouldn't act on yet.
        let mut control = repr.control;
        control = control.quash_psh();

        // If a FIN is received at the end of the current segment, but
        // we have a hole in the assembler before the current segment, disregard this FIN.
        if control == TcpControl::Fin && window_start < segment_start {
            tcp_trace!("ignoring FIN because we don't have full data yet. window_start={} segment_start={}", window_start, segment_start);
            control = TcpControl::None;
        }

        // Validate and update the state.
        match (self.state, control) {
            // RSTs are not accepted in the LISTEN state.
            (State::Listen, TcpControl::Rst) => return None,

            // RSTs in SYN-RECEIVED flip the socket back to the LISTEN state.
            // Here we need to additionally check `listen_endpoint`, because we want to make sure
            // that SYN-RECEIVED was actually converted from the LISTEN state (another possible
            // reason is TCP simultaneous open).
            (State::SynReceived, TcpControl::Rst) if self.listen_endpoint.port != 0 => {
                tcp_trace!("received RST");
                self.tuple = None;
                self.set_state(State::Listen);
                return None;
            }

            // RSTs in any other state close the socket.
            (_, TcpControl::Rst) => {
                tcp_trace!("received RST");
                self.set_state(State::Closed);
                self.tuple = None;
                self.ended = Some(AiosEnd::Reset);
                return None;
            }

            // SYN packets in the LISTEN state change it to SYN-RECEIVED.
            (State::Listen, TcpControl::Syn) => {
                tcp_trace!("received SYN");
                if let Some(max_seg_size) = repr.max_seg_size {
                    if max_seg_size == 0 {
                        tcp_trace!("received SYNACK with zero MSS, ignoring");
                        return None;
                    }
                    self.remote_mss = (max_seg_size as usize).max(MIN_SND_MSS)
                }

                let tuple = Tuple {
                    local: IpEndpoint::new(ip_repr.dst_addr(), repr.dst_port),
                    remote: IpEndpoint::new(ip_repr.src_addr(), repr.src_port),
                };
                self.tuple = Some(tuple);
                self.local_seq_no = Self::random_seq_no(cx, tuple);
                self.remote_seq_no = repr.seq_number + 1;
                self.remote_last_seq = self.local_seq_no;
                self.remote_has_sack = repr.sack_permitted;
                self.remote_win_scale = repr.window_scale;
                // Remote doesn't support window scaling, don't do it.
                if self.remote_win_scale.is_none() {
                    self.remote_win_shift = 0;
                }
                // Remote doesn't support timestamping, don't do it.
                if repr.timestamp.is_none() {
                    self.tsval_generator = None;
                }
                self.set_state(State::SynReceived);
                self.timer.set_for_idle(cx.now(), self.keep_alive);
            }

            // ACK packets in the SYN-RECEIVED state change it to ESTABLISHED.
            (State::SynReceived, TcpControl::None) => {
                self.set_state(State::Established);
                self.timer.set_for_idle(cx.now(), self.keep_alive);
            }

            // FIN packets in the SYN-RECEIVED state change it to CLOSE-WAIT.
            // It's not obvious from RFC 793 that this is permitted, but
            // 7th and 8th steps in the "SEGMENT ARRIVES" event describe this behavior.
            (State::SynReceived, TcpControl::Fin) => {
                self.remote_seq_no += 1;
                self.rx_fin_received = true;
                self.set_state(State::CloseWait);
                self.timer.set_for_idle(cx.now(), self.keep_alive);
            }

            // SYN|ACK packets in the SYN-SENT state change it to ESTABLISHED.
            // SYN packets in the SYN-SENT state change it to SYN-RECEIVED.
            (State::SynSent, TcpControl::Syn) => {
                if repr.ack_number.is_some() {
                    tcp_trace!("received SYN|ACK");
                } else {
                    tcp_trace!("received SYN");
                }
                if let Some(max_seg_size) = repr.max_seg_size {
                    if max_seg_size == 0 {
                        tcp_trace!("received SYNACK with zero MSS, ignoring");
                        return None;
                    }
                    self.remote_mss = (max_seg_size as usize).max(MIN_SND_MSS);
                }

                self.remote_seq_no = repr.seq_number + 1;
                self.remote_last_seq = self.local_seq_no + 1;
                self.remote_last_ack = Some(repr.seq_number);
                self.remote_has_sack = repr.sack_permitted;
                self.remote_win_scale = repr.window_scale;
                // Remote doesn't support window scaling, don't do it.
                if self.remote_win_scale.is_none() {
                    self.remote_win_shift = 0;
                }
                // Remote doesn't support timestamping, don't do it.
                if repr.timestamp.is_none() {
                    self.tsval_generator = None;
                }

                if repr.ack_number.is_some() {
                    self.set_state(State::Established);
                } else {
                    self.set_state(State::SynReceived);
                }
                self.timer.set_for_idle(cx.now(), self.keep_alive);
            }

            // ACK packets in ESTABLISHED state reset the retransmit timer,
            // except for duplicate ACK packets which preserve it.
            (State::Established, TcpControl::None) => {
                if !self.timer.is_retransmit() || ack_all {
                    self.timer.set_for_idle(cx.now(), self.keep_alive);
                }
            }

            // FIN packets in ESTABLISHED state indicate the remote side has closed.
            (State::Established, TcpControl::Fin) => {
                self.remote_seq_no += 1;
                self.rx_fin_received = true;
                self.set_state(State::CloseWait);
                self.timer.set_for_idle(cx.now(), self.keep_alive);
            }

            // ACK packets in FIN-WAIT-1 state change it to FIN-WAIT-2, if we've already
            // sent everything in the transmit buffer. If not, they reset the retransmit timer.
            (State::FinWait1, TcpControl::None) => {
                if ack_of_fin {
                    self.set_state(State::FinWait2);
                }
                if ack_all {
                    self.timer.set_for_idle(cx.now(), self.keep_alive);
                }
            }

            // FIN packets in FIN-WAIT-1 state change it to CLOSING, or to TIME-WAIT
            // if they also acknowledge our FIN.
            (State::FinWait1, TcpControl::Fin) => {
                self.remote_seq_no += 1;
                self.rx_fin_received = true;
                if ack_of_fin {
                    self.set_state(State::TimeWait);
                    self.timer.set_for_close(cx.now());
                } else {
                    self.set_state(State::Closing);
                    self.timer.set_for_idle(cx.now(), self.keep_alive);
                }
            }

            // Data packets in FIN-WAIT-2 reset the idle timer.
            (State::FinWait2, TcpControl::None) => {
                self.timer.set_for_idle(cx.now(), self.keep_alive);
            }

            // FIN packets in FIN-WAIT-2 state change it to TIME-WAIT.
            (State::FinWait2, TcpControl::Fin) => {
                self.remote_seq_no += 1;
                self.rx_fin_received = true;
                self.set_state(State::TimeWait);
                self.timer.set_for_close(cx.now());
            }

            // ACK packets in CLOSING state change it to TIME-WAIT.
            (State::Closing, TcpControl::None) => {
                if ack_of_fin {
                    self.set_state(State::TimeWait);
                    self.timer.set_for_close(cx.now());
                } else {
                    self.timer.set_for_idle(cx.now(), self.keep_alive);
                }
            }

            // ACK packets in CLOSE-WAIT state reset the retransmit timer.
            (State::CloseWait, TcpControl::None) => {
                self.timer.set_for_idle(cx.now(), self.keep_alive);
            }

            // ACK packets in LAST-ACK state change it to CLOSED.
            (State::LastAck, TcpControl::None) => {
                if ack_of_fin {
                    // Clear the remote endpoint, or we'll send an RST there.
                    self.set_state(State::Closed);
                    self.tuple = None;
                } else {
                    self.timer.set_for_idle(cx.now(), self.keep_alive);
                }
            }

            _ => {
                net_debug!("unexpected packet {}", repr);
                return None;
            }
        }

        // Update remote state.
        self.remote_last_ts = Some(cx.now());
        if self.keepalive().is_some() {
            self.keep_heard = Some(cx.now());
            self.keep_probes = 0;
        }
        if repr.ack_number.is_some() {
            self.probes = 0;
        }

        // RFC 1323: The window field (SEG.WND) in the header of every incoming segment, with the
        // exception of SYN segments, is left-shifted by Snd.Wind.Scale bits before updating SND.WND.
        let scale = match repr.control {
            TcpControl::Syn => 0,
            _ => self.remote_win_scale.unwrap_or(0),
        };
        let new_remote_win_len = (repr.window_len as usize) << (scale as usize);
        let is_window_update = new_remote_win_len != self.remote_win_len;
        self.remote_win_len = new_remote_win_len;

        if ack_len > 0 {
            // Dequeue acknowledged octets.
            debug_assert!(self.tx_buffer.len() >= ack_len);
            tcp_trace!(
                "tx buffer: dequeueing {} octets (now {})",
                ack_len,
                self.tx_buffer.len() - ack_len
            );
            self.tx_buffer.dequeue_allocated(ack_len);

            // There's new room available in tx_buffer, wake the waiting task if any.
            #[cfg(feature = "async")]
            self.tx_waker.wake();
        }

        if let Some(ack_number) = repr.ack_number {
            // aios: for the congestion window
            let mss = self.effective_mss(cx);
            let prior_sacked = self.cwnd.sacked_out;
            let was_recovering = self.recovering;
            let mut duplicate = false;

            // TODO: When flow control is implemented,
            // refractor the following block within that implementation

            // Detect and react to duplicate ACKs by:
            // 1. Check if duplicate ACK and change self.local_rx_dup_acks accordingly
            // 2. If exactly 3 duplicate ACKs received, set for fast retransmit
            // 3. Update the last received ACK (self.local_rx_last_ack)
            match self.local_rx_last_ack {
                // Duplicate ACK if payload empty and ACK doesn't move send window ->
                // Increment duplicate ACK count and set for retransmit if we just received
                // the third duplicate ACK
                Some(last_rx_ack)
                    if repr.payload.is_empty()
                        && last_rx_ack == ack_number
                        && ack_number < self.remote_last_seq
                        && !is_window_update =>
                {
                    duplicate = true;
                    // Increment duplicate ACK count
                    self.local_rx_dup_acks = self.local_rx_dup_acks.saturating_add(1);

                    // aios: a segment has arrived (Linux's tcp_add_reno_sack), but not more than are out, less the
                    // one that is lost
                    if !self.remote_has_sack {
                        self.cwnd.sacked_out = (self.cwnd.sacked_out + 1).min(self.packets_out(mss).saturating_sub(1));
                    }

                    net_debug!(
                        "received duplicate ACK for seq {} (duplicate nr {}{})",
                        ack_number,
                        self.local_rx_dup_acks,
                        if self.local_rx_dup_acks == u8::MAX {
                            "+"
                        } else {
                            ""
                        }
                    );

                    // aios: RFC 6582 3.2: only for a loss after the last one. With SACK, find_loss says what is lost.
                    if self.local_rx_dup_acks == 3
                        && !self.remote_has_sack
                        && self.recover.map_or(true, |r| ack_number > r)
                    {
                        self.recover = self.rtte.max_seq_sent;
                        self.recovering = true;
                        self.timer.set_for_fast_retransmit();
                        net_debug!("started fast retransmit");
                        // aios: Linux's tcp_init_cwnd_reduction: the algorithm cuts the window (here at once, to
                        // ssthresh; Linux gets there by PRR), and it does not grow until the recovery ends
                        let w = &mut self.cwnd;
                        w.ssthresh = self.congestion_controller.inner_mut().ssthresh(w);
                        w.cwnd = w.ssthresh;
                        w.cnt = 0;
                        w.loss = false;
                        self.undo = None;
                    }
                }
                // No duplicate ACK -> Reset state and update last received ACK
                _ => {
                    if self.local_rx_dup_acks > 0 {
                        self.local_rx_dup_acks = 0;
                        net_debug!("reset duplicate ACK count");
                    }
                    self.local_rx_last_ack = Some(ack_number);
                }
            };
            // We've processed everything in the incoming segment, so advance the local
            // sequence number past it.
            let advanced = ack_number > self.local_seq_no;
            if advanced {
                self.aios.bytes_acked += (ack_number - self.local_seq_no) as u64;
            }
            let prior = self.local_seq_no;
            self.local_seq_no = ack_number;
            // During retransmission, if an earlier segment got lost but later was
            // successfully received, self.local_seq_no can move past self.remote_last_seq.
            // Do not attempt to retransmit the latter segments; not only this is pointless
            // in theory but also impossible in practice, since they have been already
            // deallocated from the buffer.
            if self.remote_last_seq < self.local_seq_no {
                self.remote_last_seq = self.local_seq_no
            }
            // aios: what the peer has now, in segments (Linux's tcp_sacktag_write_queue and tp->delivered)
            let (mut delivered, mut more_lost) = (0, false);
            if let (true, Some(max)) = (self.remote_has_sack, self.rtte.max_seq_sent) {
                let (had, lost) = (self.board.total(), self.board.lost(prior, mss, true));
                self.board.update(ack_number, max, &repr.sack_ranges);
                self.board.lost_again(mss);
                delivered = (ack_len + self.board.total()).saturating_sub(had).div_ceil(mss) as u32;
                more_lost = self.board.lost(ack_number, mss, true) > lost;
            }
            self.process_loss(prior, advanced, duplicate, repr.timestamp.map(|t| t.tsecr), mss);
            self.rearm_retransmit(cx.now(), ack_number, advanced);
            // (nothing in it but that ACK: Linux's FLAG_NOT_DUP)
            let bare = !advanced && repr.payload.is_empty() && !is_window_update;
            self.probe_answered(ack_number, bare, repr.sack_ranges[0]);
            self.undo_cut(cx.now(), advanced, repr.timestamp.map(|t| t.tsecr), &repr.sack_ranges, mss);
            if self.remote_has_sack {
                if self.board.is_empty() || advanced {
                    self.reorder_at = None;
                }
                self.find_loss(cx.now(), mss);
                self.on_sack_cwnd(cx.now(), delivered, mss, advanced, more_lost, was_recovering);
                if advanced {
                    self.schedule_probe(cx.now(), mss);
                }
            } else if advanced {
                self.on_ack_cwnd(cx.now(), ack_len, mss, prior_sacked, was_recovering);
            }
        }

        // update last remote tsval
        if let Some(timestamp) = repr.timestamp {
            self.last_remote_tsval = timestamp.tsval;
        }

        let payload_len = payload.len();
        if payload_len == 0 {
            return None;
        }
        // aios: Linux's data_segs_in and tcp_measure_rcv_mss
        self.aios.data_segs_in = self.aios.data_segs_in.wrapping_add(1);
        self.aios.last_data_in = Some(cx.now());
        if payload_len as u32 >= self.aios.rcv_mss {
            self.aios.rcv_mss = payload_len as u32;
        }

        let assembler_was_empty = self.assembler.is_empty();
        // aios: past a hole, and we had it (Linux's tcp_data_queue_ofo)
        if self.assembler.iter_data(0).any(|(from, to)| from <= payload_offset && payload_offset + payload_len <= to) {
            self.twice = Some((window_start + payload_offset, window_start + payload_offset + payload_len));
        }

        // Try adding payload octets to the assembler.
        let Ok(contig_len) = self
            .assembler
            .add_then_remove_front(payload_offset, payload_len)
        else {
            net_debug!(
                "assembler: too many holes to add {} octets at offset {}",
                payload_len,
                payload_offset
            );
            return None;
        };

        // Place payload octets into the buffer.
        tcp_trace!(
            "rx buffer: receiving {} octets at offset {}",
            payload_len,
            payload_offset
        );
        let len_written = self.rx_buffer.write_unallocated(payload_offset, payload);
        debug_assert!(len_written == payload_len);

        if contig_len != 0 {
            self.aios.bytes_received += contig_len as u64;
            // Enqueue the contiguous data octets in front of the buffer.
            tcp_trace!(
                "rx buffer: enqueueing {} octets (now {})",
                contig_len,
                self.rx_buffer.len() + contig_len
            );
            self.rx_buffer.enqueue_unallocated(contig_len);
            self.tune_rx(cx.now());

            // There's new data in rx_buffer, notify waiting task if any.
            #[cfg(feature = "async")]
            self.rx_waker.wake();
        }

        if !self.assembler.is_empty() {
            // Print the ranges recorded in the assembler.
            tcp_trace!("assembler: {}", self.assembler);
        }

        // Handle delayed acks
        if let Some(ack_delay) = self.ack_delay {
            if self.ack_to_transmit() {
                self.ack_delay_timer = match self.ack_delay_timer {
                    AckDelayTimer::Idle => {
                        tcp_trace!("starting delayed ack timer");
                        AckDelayTimer::Waiting(cx.now() + ack_delay)
                    }
                    AckDelayTimer::Waiting(_) if self.immediate_ack_to_transmit() => {
                        tcp_trace!("delayed ack timer already started, forcing expiry");
                        AckDelayTimer::Immediate
                    }
                    timer @ AckDelayTimer::Waiting(_) => {
                        tcp_trace!("waiting until delayed ack timer expires");
                        timer
                    }
                    AckDelayTimer::Immediate => {
                        tcp_trace!("delayed ack timer already force-expired");
                        AckDelayTimer::Immediate
                    }
                };
            }
        }

        // Per RFC 5681, we should send an immediate ACK when either:
        //  1) an out-of-order segment is received, or
        //  2) a segment arrives that fills in all or part of a gap in sequence space.
        if !self.assembler.is_empty() || !assembler_was_empty {
            // Note that we change the transmitter state here.
            // This is fine because smoltcp assumes that it can always transmit zero or one
            // packets for every packet it receives.
            tcp_trace!("ACKing incoming segment");
            Some(self.ack_reply(ip_repr, repr))
        } else {
            None
        }
    }

    /// aios: something new was acknowledged (`acked` data octets): take back the duplicate ACKs it covers (Linux's
    /// tcp_remove_reno_sacks: one ACK fills the hole, the rest were counted already), and grow the window if it was
    /// used, not in fast recovery (Linux's tcp_cong_control and tcp_may_raise_cwnd)
    fn on_ack_cwnd(&mut self, now: Instant, acked: usize, mss: usize, prior_sacked: u32, was_recovering: bool) {
        let segs = acked.div_ceil(mss) as u32;
        let w = &mut self.cwnd;
        w.sacked_out = w.sacked_out.saturating_sub(segs.saturating_sub(1));
        if was_recovering && !self.recovering {
            w.sacked_out = 0;
        }
        // Out of TCP_CA_Loss once all that was out when the timer ran out is acknowledged
        if self.recover.is_none() {
            w.loss = false;
            self.undo = None;
        }
        let delivered = segs.saturating_sub(prior_sacked).max(1);
        if acked > 0 && !self.recovering && w.is_limited() {
            self.congestion_controller
                .inner_mut()
                .cong_avoid(w, congestion::ms(now), delivered);
        }
    }

    /// aios: does the peer's SACK show a loss (Linux's tcp_fastretrans_alert and RACK)? Then the recovery begins: dispatch
    /// sends the holes again, as fast as the window lets it. With few segments past the hole, only if they do not
    /// show in a quarter of the round trip that the hole was a segment that came late.
    fn find_loss(&mut self, now: Instant, mss: usize) {
        if self.recovering || self.board.is_empty() || self.recover.map_or(false, |r| self.local_seq_no < r) {
            return;
        }
        // (a loss probe goes out so late that what it finds missing does not come any more)
        let late = self.reorder_at.map_or(false, |t| now >= t)
            || self.probe.map_or(false, |p| self.board.end_of(p.high - 1).is_some());
        let hole = self.board.hole(self.local_seq_no, mss, late).filter(|_| late || self.overtaken == 0);
        if hole.is_none() {
            let wait = match self.rtte.sampled {
                true => (self.rtte.min.max(1).saturating_mul(self.overtaken.max(1)) / 4).min(self.rtte.rtt),
                false => 0,
            };
            self.reorder_at.get_or_insert(now + Duration::from_millis(wait.max(1) as u64));
            return;
        }
        net_debug!("a hole at {}: started recovery", self.local_seq_no);
        let spare = if self.remote_last_seq < self.local_seq_no + self.tx_buffer.len() {
            self.cwnd.cwnd.saturating_sub(self.packets_in_flight(mss))
        } else {
            0
        };
        self.recover = self.rtte.max_seq_sent;
        self.recovering = true;
        self.reorder_at = None;
        self.probe_at = None;
        self.probe = None;
        self.undo = None;
        self.cut = Some(Cut {
            cwnd: self.cwnd.cwnd,
            ssthresh: self.cwnd.current_ssthresh(),
            from: self.local_seq_no,
            again: None,
            at: None,
            stamp: None,
            until: None,
        });
        let ssthresh = self.congestion_controller.inner_mut().ssthresh(&self.cwnd);
        self.cwnd.cut(ssthresh, spare);
    }

    /// aios: may a loss probe go out? One at a time, when all that was sent is out and nothing shows a loss (Linux's
    /// TCP_CA_Open)
    fn may_probe(&self, now: Instant) -> bool {
        self.remote_has_sack
            && self.probe.is_none()
            && !self.recovering
            && self.board.is_empty()
            && self.recover.map_or(true, |r| self.local_seq_no >= r)
            && self.remote_last_seq > self.local_seq_no
            && self.rtte.max_seq_sent.map_or(false, |m| self.remote_last_seq == m)
            && !matches!(self.state, State::SynSent | State::SynReceived | State::Closed)
            && !self.timed_out(now)
    }

    /// aios: all that may go out went out, or something was acknowledged: if nothing is heard for two round trips, a
    /// probe goes out, at the latest when the timer runs out, which then starts again (Linux's tcp_schedule_loss_probe).
    /// If only one segment is out, the peer may delay its ACK.
    fn schedule_probe(&mut self, now: Instant, mss: usize) {
        self.probe_at = match self.timer {
            Timer::Retransmit { expires_at, .. } if self.may_probe(now) => {
                let one = self.remote_last_seq - self.local_seq_no <= mss;
                let wait = match self.rtte.sampled {
                    true => 2 * self.rtte.rtt + if one { RTTE_MIN_MARGIN } else { PROBE_MIN_MARGIN },
                    false => RTTE_INITIAL_RTO,
                };
                Some(expires_at.min(now + Duration::from_millis(wait as u64)))
            }
            _ => None,
        };
    }

    /// aios: what a loss probe sends: a segment of new data, whatever the congestion window says, or the last one again
    /// (Linux's tcp_send_loss_probe). Where it starts, its length, and whether it goes again.
    fn probe_segment(&self, mss: usize) -> Option<(TcpSeqNumber, usize, bool)> {
        let (next, end) = (self.remote_last_seq, self.local_seq_no + self.tx_buffer.len());
        let edge = self.local_seq_no + self.remote_win_len;
        if next < end {
            let n = (end - next).min(mss);
            if next + n <= edge {
                return Some((next, n, false));
            }
        }
        // (the FIN goes with the data before it)
        let last = if next < end { next } else { end };
        let n = (last - self.local_seq_no).min(mss);
        (last <= edge).then(|| (last - n, n, true))
    }

    /// aios: an ACK, maybe for the loss probe (Linux's tcp_process_tlp_ack). If the peer had all but the probe's segment,
    /// it says nothing about a loss: when nothing says that it had that one too, the window is cut for it.
    fn probe_answered(&mut self, ack_number: TcpSeqNumber, bare: bool, first: Option<(u32, u32)>) {
        let Some(p) = self.probe.filter(|p| ack_number >= p.high) else {
            return;
        };
        // It came twice (a D-SACK, or an ACK with nothing new)
        let twice = first.map_or(false, |f| TcpSeqNumber(f.1 as i32) == p.high) || (bare && ack_number == p.high);
        if p.again && ack_number > p.high && !twice {
            let w = &mut self.cwnd;
            w.ssthresh = self.congestion_controller.inner_mut().ssthresh(w);
            w.cwnd = w.ssthresh;
            w.cnt = 0;
        } else if p.again && !twice {
            return;
        }
        self.probe = None;
    }

    /// aios: an ACK during a fast recovery or soon after it: if the peer had all that went again (it says so with
    /// D-SACKs), or this answers something older, nothing was lost but only came late: back to the window before
    /// (Linux's tcp_check_dsack, tcp_try_undo_dsack and tcp_try_undo_partial)
    fn undo_cut(&mut self, now: Instant, advanced: bool, tsecr: Option<u32>, blocks: &[Option<(u32, u32)>; 3], mss: usize) {
        let una = self.local_seq_no;
        let block = |i: usize| blocks[i].map(|(a, b)| (TcpSeqNumber(a as i32), TcpSeqNumber(b as i32)));
        // Below what is acknowledged, or in the second block
        let twice = block(0).filter(|f| f.0 < f.1 && (f.0 < una || block(1).map_or(false, |s| s.0 <= f.0 && f.1 <= s.1)));
        let dups = twice.map_or(0, |(a, b)| (b - a).div_ceil(mss) as u32);
        self.aios.dsack_dups = self.aios.dsack_dups.saturating_add(dups);
        let Some(mut c) = self.cut else { return };
        if twice.map_or(false, |t| t.1 > c.from) {
            c.again = c.again.map(|n| n.saturating_sub(dups));
        }
        let least = if self.rtte.sampled { (self.rtte.min - self.rtte.min / 4) as u64 } else { 0 };
        let older = match (tsecr, c.stamp) {
            (Some(echo), Some(stamp)) => echo != 0 && (echo.wrapping_sub(stamp) as i32) < 0,
            // (nothing went again yet: then too)
            _ => c.at.map_or(true, |at| (now - at).total_millis() < least),
        };
        if c.again == Some(0) || (advanced && older) {
            net_debug!("nothing was lost: back to a window of {} segments", c.cwnd);
            let w = &mut self.cwnd;
            w.cwnd = w.cwnd.max(c.cwnd);
            w.ssthresh = w.ssthresh.max(c.ssthresh);
            w.prior = 0;
            self.recovering = false;
            self.recover = None;
            self.overtaken = self.overtaken.saturating_add(1);
            self.overtaken_for = 16;
            self.cut = None;
            return;
        }
        if !self.recovering && c.until.is_none() {
            c.until = self.rtte.max_seq_sent;
        }
        self.cut = Some(c).filter(|c| c.until.map_or(true, |u| una <= u));
    }

    /// aios: with SACK: `delivered` segments more arrived. In the recovery the window goes down in step with them, else
    /// it grows if it was used (Linux's tcp_cong_control).
    fn on_sack_cwnd(&mut self, now: Instant, delivered: u32, mss: usize, advanced: bool, more_lost: bool, was_recovering: bool) {
        if self.recover.is_none() {
            self.cwnd.loss = false;
            self.undo = None;
        }
        if self.recovering {
            let in_flight = self.packets_in_flight(mss);
            self.cwnd.reduce(in_flight, delivered, advanced && !more_lost);
            return;
        }
        // Linux's tcp_end_cwnd_reduction (not if undo_cut took the cut back)
        if was_recovering && self.cwnd.prior > 0 {
            self.cwnd.cwnd = self.cwnd.ssthresh;
            self.cwnd.prior = 0;
            self.overtaken_for = self.overtaken_for.saturating_sub(1);
            if self.overtaken_for == 0 {
                self.overtaken = self.overtaken.min(1);
            }
        }
        // (where segments overtake one another, also for what came past a hole: Linux's tcp_may_raise_cwnd)
        if (advanced || self.overtaken > 0) && delivered > 0 && self.cwnd.is_limited() {
            self.congestion_controller
                .inner_mut()
                .cong_avoid(&mut self.cwnd, congestion::ms(now), delivered);
        }
    }

    /// aios: the next hole that the peer's SACK shows, if it may go out now
    fn hole(&self, now: Instant, mss: usize) -> Option<(TcpSeqNumber, TcpSeqNumber)> {
        if !self.recovering
            || !self.remote_has_sack
            || self.resume.is_some()
            || self.timer.should_retransmit(now).is_some()
            || self.timed_out(now)
            || self.cwnd_quota(mss) < mss
        {
            return None;
        }
        self.board
            .hole(self.local_seq_no, mss, true)
            .filter(|h| h.0 < self.local_seq_no + self.remote_win_len)
    }

    /// aios: an ACK after the timer ran out (Linux's tcp_process_loss): if it is for something that was sent only once,
    /// or older than what was sent again, nothing was lost and the timer was wrong (a peer, or the way to it, that
    /// stood still for longer than the RTO). Then the window goes back to what it was, and nothing more is sent again.
    /// To tell, the first ACK lets new data out in place of the old (F-RTO, RFC 5682 2.1).
    fn process_loss(&mut self, prior: TcpSeqNumber, advanced: bool, duplicate: bool, tsecr: Option<u32>, mss: usize) {
        let again = self.aios.resent.map_or(false, |r| prior < r);
        if self.aios.resent.map_or(false, |r| self.local_seq_no >= r) {
            self.aios.resent = None;
        }
        let (Some(mut u), Some(max)) = (self.undo, self.rtte.max_seq_sent) else {
            return;
        };
        let delayed = match (tsecr, u.stamp) {
            (Some(echo), Some(stamp)) => echo != 0 && (echo.wrapping_sub(stamp) as i32) < 0,
            _ => false,
        };
        if advanced && (delayed || (u.frto != Frto::Off && !again)) {
            net_debug!("the timer was wrong: back to a window of {} segments", u.cwnd);
            let w = &mut self.cwnd;
            w.cwnd = w.cwnd.max(u.cwnd);
            w.ssthresh = w.ssthresh.max(u.ssthresh);
            w.sacked_out = 0;
            w.loss = false;
            self.recover = None;
            self.undo = None;
            if self.remote_last_seq < max {
                self.remote_last_seq = max;
            }
            return;
        }
        match u.frto {
            // Step 2: a whole new segment, if there is one that the peer's window takes
            Frto::Sent if advanced => {
                let edge = self.local_seq_no + self.remote_win_len.min(self.tx_buffer.len());
                u.frto = if self.local_seq_no < max && edge >= max + mss {
                    self.remote_last_seq = max;
                    Frto::New(max)
                } else {
                    Frto::Off
                };
            }
            // Step 3: the new data left a hole before it: the loss was real, so send what was out again
            Frto::New(_) if advanced || duplicate => {
                u.frto = Frto::Off;
                self.remote_last_seq = self.local_seq_no;
                self.cwnd.sacked_out = 0;
                self.rtte.on_retransmit();
            }
            _ => return,
        }
        self.undo = Some(u);
    }

    /// aios: after an ACK (Linux's tcp_rearm_rto and tcp_try_undo_partial, RFC 6298 5.2 and 5.3, RFC 6582 3.2): the
    /// retransmission timer runs as long as anything is unacknowledged, in every state, and starts again whenever
    /// something new is acknowledged.
    fn rearm_retransmit(&mut self, now: Instant, ack_number: TcpSeqNumber, advanced: bool) {
        if advanced {
            self.timeouts = 0;
            let partial = self.recovering && self.recover.map_or(false, |r| ack_number < r);
            self.recovering = partial;
            if self.recover.map_or(false, |r| ack_number > r) {
                self.recover = None;
            }
            if partial && self.remote_last_seq > self.local_seq_no && !self.remote_has_sack {
                self.timer.set_for_fast_retransmit();
                return;
            }
        }
        if self.state == State::Closed
            || matches!(self.timer, Timer::Close { .. })
            || (!advanced && self.timer == Timer::FastRetransmit)
        {
            return;
        }
        if self.remote_last_seq > self.local_seq_no {
            if advanced {
                self.timer.set_for_idle(now, None);
            }
            self.timer
                .set_for_retransmit(now, self.answer_wait(now));
        } else if self.timer.is_retransmit() {
            self.timer.set_for_idle(now, self.keep_alive);
        }
    }

    /// aios: the peer's window is closed and there is data to send: ask now and then whether it has opened, as the
    /// segment that said so may be lost (Linux's tcp_send_probe0). The probe is the same as a keep-alive.
    fn window_probe(&self) -> Option<Duration> {
        (self.remote_win_len == 0
            && !self.tx_buffer.is_empty()
            && self.remote_last_seq == self.local_seq_no
            && !matches!(self.state, State::SynSent | State::SynReceived | State::Closed))
        .then(|| self.rtte.retransmission_timeout())
    }

    fn timed_out(&self, timestamp: Instant) -> bool {
        match (self.remote_last_ts, self.timeout) {
            (Some(remote_last_ts), Some(timeout)) => timestamp >= remote_last_ts + timeout,
            (_, _) => false,
        }
    }

    fn seq_to_transmit(&self, cx: &mut Context) -> bool {
        let ip_header_len = match self.tuple.unwrap().local.addr {
            #[cfg(feature = "proto-ipv4")]
            IpAddress::Ipv4(_) => crate::wire::IPV4_HEADER_LEN,
            #[cfg(feature = "proto-ipv6")]
            IpAddress::Ipv6(_) => crate::wire::IPV6_HEADER_LEN,
        };

        // Max segment size we're able to send due to MTU limitations.
        let local_mss = cx.ip_mtu() - ip_header_len - TCP_HEADER_LEN;

        // The effective max segment size, taking into account our and remote's limits.
        let effective_mss = self.payload_max(local_mss.min(self.remote_mss));

        if self.piece.is_some() || self.hole(cx.now(), effective_mss).is_some() {
            return true;
        }

        // Have we sent data that hasn't been ACKed yet?
        let data_in_flight = self.remote_last_seq != self.local_seq_no;

        // If we want to send a SYN and we haven't done so, do it!
        if matches!(self.state, State::SynSent | State::SynReceived) && !data_in_flight {
            return true;
        }

        // max sequence number we can send.
        let max_send_seq =
            self.local_seq_no + core::cmp::min(self.remote_win_len, self.tx_buffer.len());

        // Max amount of octets we can send.
        let max_send = if max_send_seq >= self.remote_last_seq {
            max_send_seq - self.remote_last_seq
        } else {
            0
        };

        // Compare max_send with the congestion window.
        let max_send = max_send.min(self.cwnd_quota(effective_mss));

        // Can we send at least 1 octet?
        let mut can_send = max_send != 0;
        // Can we send at least 1 full segment?
        let can_send_full = max_send >= effective_mss;

        // Do we have to send a FIN?
        let want_fin = match self.state {
            State::FinWait1 => true,
            State::Closing => true,
            State::LastAck => true,
            _ => false,
        };

        // If we're applying the Nagle algorithm we don't want to send more
        // until one of:
        // * There's no data in flight
        // * We can send a full packet
        // * We have all the data we'll ever send (we're closing send)
        // aios: * It goes out again
        let again = self.rtte.max_seq_sent.map_or(false, |m| self.remote_last_seq < m);
        if self.nagle && data_in_flight && !can_send_full && !want_fin && !again {
            can_send = false;
        }

        // Can we actually send the FIN? We can send it if:
        // 1. We have unsent data that fits in the remote window.
        // 2. We have no unsent data.
        // This condition matches only if #2, because #1 is already covered by can_data and we're ORing them.
        let can_fin = want_fin && self.remote_last_seq == self.local_seq_no + self.tx_buffer.len();

        can_send || can_fin
    }

    fn delayed_ack_expired(&self, timestamp: Instant) -> bool {
        match self.ack_delay_timer {
            AckDelayTimer::Idle => true,
            AckDelayTimer::Waiting(t) => t <= timestamp,
            AckDelayTimer::Immediate => true,
        }
    }

    fn ack_to_transmit(&self) -> bool {
        if let Some(remote_last_ack) = self.remote_last_ack {
            remote_last_ack < self.remote_seq_no + self.rx_buffer.len()
        } else {
            false
        }
    }

    /// Return whether to send ACK immediately due to the amount of unacknowledged data.
    ///
    /// RFC 9293 states "An ACK SHOULD be generated for at least every second full-sized segment or
    /// 2*RMSS bytes of new data (where RMSS is the MSS specified by the TCP endpoint receiving the
    /// segments to be acknowledged, or the default value if not specified) (SHLD-19)."
    ///
    /// Note that the RFC above only says "at least 2*RMSS bytes", which is not a hard requirement.
    /// In practice, we follow the Linux kernel's empirical value of sending an ACK for every RMSS
    /// byte of new data. For details, see
    /// <https://elixir.bootlin.com/linux/v6.11.4/source/net/ipv4/tcp_input.c#L5747>.
    fn immediate_ack_to_transmit(&self) -> bool {
        if let Some(remote_last_ack) = self.remote_last_ack {
            remote_last_ack + self.remote_mss < self.remote_seq_no + self.rx_buffer.len()
        } else {
            false
        }
    }

    /// Return whether we should send ACK immediately due to significant window updates.
    ///
    /// ACKs with significant window updates should be sent immediately to let the sender know that
    /// more data can be sent. According to the Linux kernel implementation, "significant" means
    /// doubling the receive window. The Linux kernel implementation can be found at
    /// <https://elixir.bootlin.com/linux/v6.9.9/source/net/ipv4/tcp.c#L1472>.
    fn window_to_update(&self) -> bool {
        match self.state {
            // aios: not while the SYN is out: that would send it again.
            State::Established
            | State::FinWait1
            | State::FinWait2 => {
                let new_win = self.scaled_window();
                if let Some(last_win) = self.last_scaled_window() {
                    new_win > 0 && new_win / 2 >= last_win
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    pub(crate) fn dispatch<F, E>(&mut self, cx: &mut Context, emit: F) -> Result<(), E>
    where
        F: FnOnce(&mut Context, (IpRepr, TcpRepr)) -> Result<(), E>,
    {
        // aios: first the holes that the peer's SACK shows. After the timer ran out, not what the peer has.
        let mut from = self.remote_last_seq;
        if !self.board.is_empty() {
            let mss = self.effective_mss(cx);
            if self.reorder_at.map_or(false, |t| cx.now() >= t) {
                self.find_loss(cx.now(), mss);
                if self.recovering {
                    let in_flight = self.packets_in_flight(mss);
                    self.cwnd.reduce(in_flight, 1, false);
                }
            }
            if let Some(h) = self.hole(cx.now(), mss) {
                self.resume = Some(self.remote_last_seq);
                self.piece = Some(h.1 - h.0);
                self.remote_last_seq = h.0;
            } else if let Some(end) = self.board.end_of(self.remote_last_seq) {
                self.remote_last_seq = end;
            }
            from = self.remote_last_seq;
        }
        // aios: or a loss probe. The timer may be due as well: it starts again after the probe.
        let mut probe = None;
        if self.probe_at.map_or(false, |t| cx.now() >= t) {
            let mss = self.effective_mss(cx);
            let segment = if self.may_probe(cx.now()) { self.probe_segment(mss) } else { None };
            if let Some((seq, n, again)) = segment {
                probe = Some((again, self.timer));
                self.timer.set_for_idle(cx.now(), None);
                self.piece = Some(n);
                if again {
                    self.resume = Some(self.remote_last_seq);
                    self.remote_last_seq = seq;
                }
                from = seq;
            } else {
                self.probe_at = None;
            }
        }
        let result = self.dispatch_one(cx, emit);
        // aios: the lost segment is out: go on from where we were (or try again, if the device did not take it).
        if let Some(seq) = self.resume.take() {
            let to = self.remote_last_seq;
            if self.remote_last_seq < seq {
                self.remote_last_seq = seq;
            }
            if self.piece.take().is_some() {
                if let (true, Some(max)) = (to > from, self.rtte.max_seq_sent) {
                    self.board.sent_again(from, to, max);
                    self.rtte.on_retransmit();
                    if let Some(c) = &mut self.cut {
                        c.again = Some(c.again.unwrap_or(0) + 1);
                        if c.at.is_none() {
                            c.at = Some(cx.now());
                            c.stamp = self.tsval_generator.map(|now| now());
                        }
                    }
                    // The timer is about the first one
                    if from == self.local_seq_no {
                        self.timer.set_for_idle(cx.now(), None);
                    }
                    self.timer
                        .set_for_retransmit(cx.now(), self.answer_wait(cx.now()));
                }
            } else if result.is_err() {
                self.timer.set_for_fast_retransmit();
            } else {
                self.timer
                    .set_for_retransmit(cx.now(), self.answer_wait(cx.now()));
            }
        }
        if let Some((again, timer)) = probe {
            self.piece = None;
            match self.rtte.max_seq_sent {
                Some(high) if result.is_ok() => {
                    net_debug!("sent a loss probe at {}", from);
                    self.probe = Some(Probe { high, again });
                    self.probe_at = None;
                    self.timer
                        .set_for_retransmit(cx.now(), self.answer_wait(cx.now()));
                }
                // (the device did not take it)
                _ => self.timer = timer,
            }
        }
        result
    }

    fn dispatch_one<F, E>(&mut self, cx: &mut Context, emit: F) -> Result<(), E>
    where
        F: FnOnce(&mut Context, (IpRepr, TcpRepr)) -> Result<(), E>,
    {
        if self.tuple.is_none() {
            return Ok(());
        }

        if self.remote_last_ts.is_none() {
            // We get here in exactly two cases:
            //  1) This socket just transitioned into SYN-SENT.
            //  2) This socket had an empty transmit buffer and some data was added there.
            // Both are similar in that the socket has been quiet for an indefinite
            // period of time, it isn't anymore, and the local endpoint is talking.
            // So, we start counting the timeout not from the last received packet
            // but from the first transmitted one.
            self.remote_last_ts = Some(cx.now());
        }
        if self.keep_heard.is_none() && self.keepalive().is_some() {
            self.keep_heard = Some(cx.now());
        }

        // Check if any state needs to be changed because of a timer.
        if self.timed_out(cx.now()) {
            // If a timeout expires, we should abort the connection.
            net_debug!("timeout exceeded");
            self.set_state(State::Closed);
        } else if let Some(retransmit_delta) = self.timer.should_retransmit(cx.now()) {
            if self.timer != Timer::FastRetransmit && self.gives_up(cx.now(), retransmit_delta) {
                net_debug!("gave up after {} tries", self.timeouts);
                self.gone(cx);
                return Ok(());
            }
            // aios: before any new data, and after duplicate ACKs only the segment that is missing.
            net_debug!("retransmitting at t+{}", retransmit_delta);
            if self.timer == Timer::FastRetransmit {
                if self.remote_last_seq > self.local_seq_no {
                    self.resume = Some(self.remote_last_seq);
                }
                self.rtte.on_retransmit();
            } else {
                // aios: Linux's tcp_enter_loss: the algorithm cuts the window once for a loss (not again while the
                // same one is being sent again), then one segment goes out and slow start begins again
                if !matches!(self.state, State::SynSent | State::SynReceived) {
                    let first = (!self.recovering && !self.cwnd.loss)
                        || self.recover.map_or(true, |r| self.local_seq_no >= r)
                        || (self.cwnd.loss && self.timeouts == 0);
                    let w = &mut self.cwnd;
                    if first {
                        self.undo = Some(Undo {
                            cwnd: w.cwnd,
                            ssthresh: w.current_ssthresh(),
                            stamp: self.tsval_generator.map(|now| now()),
                            frto: Frto::Off,
                        });
                    }
                    if let Some(u) = &mut self.undo {
                        u.frto = if first || self.timeouts > 0 { Frto::Sent } else { Frto::Off };
                    }
                    if first {
                        w.ssthresh = self.congestion_controller.inner_mut().ssthresh(w);
                    }
                    w.cwnd = 1;
                    w.cnt = 0;
                    w.sacked_out = 0;
                    w.loss = true;
                    self.board.all_lost();
                    self.reorder_at = None;
                    self.congestion_controller.inner_mut().reset();
                }
                // If a retransmit timer expired, we should resend data starting at the last ACK.
                // The duplicate ACKs that this causes are no new loss.
                self.recover = self.rtte.max_seq_sent;
                self.recovering = false;
                self.probe_at = None;
                self.probe = None;
                self.cut = None;
                self.timeouts = self.timeouts.saturating_add(1);
                if self.state == State::SynSent && self.timeouts <= SYN_LINEAR {
                    self.rtte.on_retransmit();
                } else {
                    self.rtte.on_timeout();
                }
            }

            // Rewind "last sequence number sent", as if we never
            // had sent them. This will cause all data in the queue
            // to be sent again.
            self.remote_last_seq = self.local_seq_no;

            // Clear the `should_retransmit` state. If we can't retransmit right
            // now for whatever reason (like zero window), this avoids an
            // infinite polling loop where `poll_at` returns `Now` but `dispatch`
            // can't actually do anything.
            self.timer.set_for_idle(cx.now(), self.keep_alive);
        }

        // aios: the window is closed: ask after a while
        if let (Some(wait), Timer::Idle { keep_alive_at: None }) = (self.window_probe(), self.timer) {
            self.timer.set_for_idle(cx.now(), Some(wait));
        }
        if self.window_probe().is_none() {
            self.probes = 0;
            self.probe_since = None;
        } else if self.timer.should_keep_alive(cx.now()) && self.probes_give_up(cx.now()) {
            net_debug!("gave up after {} window probes", self.probes);
            self.gone(cx);
            return Ok(());
        }

        // aios: SO_KEEPALIVE: ask, or give up with an RST (tcp_send_active_reset and tcp_write_err)
        let keep = self.keep_due().is_some_and(|t| cx.now() >= t);
        if let (true, Some((_, _, count))) = (keep, self.keepalive()) {
            let user_timeout = self.give_up.and_then(|g| g.user_timeout);
            let enough = match (user_timeout, self.keep_heard) {
                (Some(t), Some(heard)) => self.keep_probes > 0 && cx.now() >= heard + t,
                _ => self.keep_probes >= count,
            };
            if enough {
                net_debug!("gave up after {} keep-alives", self.keep_probes);
                self.set_state(State::Closed);
                self.timer = Timer::new();
                self.ended = Some(AiosEnd::TimedOut);
            }
        }

        // Decide whether we're sending a packet.
        if self.seq_to_transmit(cx) {
            // If we have data to transmit and it fits into partner's window, do it.
            tcp_trace!("outgoing segment will send data or flags");
        } else if self.ack_to_transmit() && self.delayed_ack_expired(cx.now()) {
            // If we have data to acknowledge, do it.
            tcp_trace!("outgoing segment will acknowledge");
        } else if self.window_to_update() {
            // If we have window length increase to advertise, do it.
            tcp_trace!("outgoing segment will update window");
        } else if self.state == State::Closed {
            // If we need to abort the connection, do it.
            tcp_trace!("outgoing segment will abort connection");
        } else if self.timer.should_keep_alive(cx.now()) || keep {
            // If we need to transmit a keep-alive packet, do it.
            tcp_trace!("keep-alive timer expired");
        } else if self.timer.should_close(cx.now()) {
            // If we have spent enough time in the TIME-WAIT state, close the socket.
            tcp_trace!("TIME-WAIT timer expired");
            self.reset();
            return Ok(());
        } else {
            return Ok(());
        }

        // NOTE(unwrap): we check tuple is not None the first thing in this function.
        let tuple = self.tuple.unwrap();

        // Construct the lowered IP representation.
        // We might need this to calculate the MSS, so do it early.
        let mut ip_repr = IpRepr::new(
            tuple.local.addr,
            tuple.remote.addr,
            IpProtocol::Tcp,
            0,
            self.hop_limit.unwrap_or(64),
        );

        // Construct the basic TCP representation, an empty ACK packet.
        // We'll adjust this to be more specific as needed.
        let mut repr = TcpRepr {
            src_port: tuple.local.port,
            dst_port: tuple.remote.port,
            control: TcpControl::None,
            seq_number: self.remote_last_seq,
            ack_number: Some(self.remote_seq_no + self.rx_buffer.len()),
            window_len: self.scaled_window(),
            window_scale: None,
            max_seg_size: None,
            sack_permitted: false,
            sack_ranges: [None, None, None],
            timestamp: TcpTimestampRepr::generate_reply_with_tsval(
                self.tsval_generator,
                self.last_remote_tsval,
            ),
            payload: &[],
        };

        match self.state {
            // We transmit an RST in the CLOSED state. If we ended up in the CLOSED state
            // with a specified endpoint, it means that the socket was aborted.
            State::Closed => {
                repr.control = TcpControl::Rst;
            }

            // We never transmit anything in the LISTEN state.
            State::Listen => return Ok(()),

            // We transmit a SYN in the SYN-SENT state.
            // We transmit a SYN|ACK in the SYN-RECEIVED state.
            State::SynSent | State::SynReceived => {
                repr.control = TcpControl::Syn;
                repr.seq_number = self.local_seq_no;
                // window len must NOT be scaled in SYNs.
                repr.window_len = u16::try_from(self.rx_window()).unwrap_or(u16::MAX);
                if self.state == State::SynSent {
                    repr.ack_number = None;
                    repr.window_scale = Some(self.remote_win_shift);
                    repr.sack_permitted = true;
                } else {
                    repr.sack_permitted = self.remote_has_sack;
                    repr.window_scale = self.remote_win_scale.map(|_| self.remote_win_shift);
                }
            }

            // We transmit data in all states where we may have data in the buffer,
            // or the transmit half of the connection is still open.
            State::Established
            | State::FinWait1
            | State::Closing
            | State::CloseWait
            | State::LastAck => {
                // Extract as much data as the remote side can receive in this packet
                // from the transmit buffer.

                // Right edge of window, ie the max sequence number we're allowed to send.
                let win_right_edge = self.local_seq_no + self.remote_win_len;

                // Max amount of octets we're allowed to send according to the remote window.
                let win_limit = if win_right_edge >= self.remote_last_seq {
                    win_right_edge - self.remote_last_seq
                } else {
                    // This can happen if we've sent some data and later the remote side
                    // has shrunk its window so that data is no longer inside the window.
                    // This should be very rare and is strongly discouraged by the RFCs,
                    // but it does happen in practice.
                    // http://www.tcpipguide.com/free/t_TCPWindowManagementIssues.htm
                    0
                };

                // Maximum size we're allowed to send. This can be limited by 3 factors:
                // 1. remote window
                // 2. MSS the remote is willing to accept, probably determined by their MTU
                // 3. MSS we can send, determined by our MTU.
                let mss = self.payload_max(
                    self.remote_mss
                        .min(cx.ip_mtu() - ip_repr.header_len() - TCP_HEADER_LEN),
                );
                // aios: and the congestion window, or the hole. Not what the peer has, after the timer ran out.
                let size = match self.piece {
                    Some(n) => win_limit.min(mss).min(n),
                    None => {
                        let next = self.board.next(self.remote_last_seq).map_or(mss, |n| n - self.remote_last_seq);
                        win_limit.min(mss).min(next).min(self.cwnd_quota(mss.max(1)))
                    }
                };

                let offset = self.remote_last_seq - self.local_seq_no;
                repr.payload = self.tx_buffer.get_allocated(offset, size);

                // If we've sent everything we had in the buffer, follow it with the PSH or FIN
                // flags, depending on whether the transmit half of the connection is open.
                if offset + repr.payload.len() == self.tx_buffer.len() {
                    match self.state {
                        State::FinWait1 | State::LastAck | State::Closing => {
                            repr.control = TcpControl::Fin
                        }
                        State::Established | State::CloseWait if !repr.payload.is_empty() => {
                            repr.control = TcpControl::Psh
                        }
                        _ => (),
                    }
                }
            }

            // In FIN-WAIT-2 and TIME-WAIT states we may only transmit ACKs for incoming data or FIN
            State::FinWait2 | State::TimeWait => {}
        }

        // There might be more than one reason to send a packet. E.g. the keep-alive timer
        // has expired, and we also have data in transmit buffer. Since any packet that occupies
        // sequence space will elicit an ACK, we only need to send an explicit packet if we
        // couldn't fill the sequence space with anything.
        let is_keep_alive;
        if (self.timer.should_keep_alive(cx.now()) || keep) && self.state != State::Closed && repr.is_empty() {
            repr.seq_number = repr.seq_number - 1;
            repr.payload = b"\x00"; // RFC 1122 says we should do this
            is_keep_alive = true;
        } else {
            is_keep_alive = false;
        }

        // Trace a summary of what will be sent.
        if is_keep_alive {
            tcp_trace!("sending a keep-alive");
        } else if !repr.payload.is_empty() {
            tcp_trace!(
                "tx buffer: sending {} octets at offset {}",
                repr.payload.len(),
                self.remote_last_seq - self.local_seq_no
            );
        }
        if repr.control != TcpControl::None || repr.payload.is_empty() {
            let flags = match (repr.control, repr.ack_number) {
                (TcpControl::Syn, None) => "SYN",
                (TcpControl::Syn, Some(_)) => "SYN|ACK",
                (TcpControl::Fin, Some(_)) => "FIN|ACK",
                (TcpControl::Rst, Some(_)) => "RST|ACK",
                (TcpControl::Psh, Some(_)) => "PSH|ACK",
                (TcpControl::None, Some(_)) => "ACK",
                _ => "<unreachable>",
            };
            tcp_trace!("sending {}", flags);
        }

        if repr.control == TcpControl::Syn {
            // Fill the MSS option. See RFC 6691 for an explanation of this calculation.
            let max_segment_size = cx.ip_mtu() - ip_repr.header_len() - TCP_HEADER_LEN;
            repr.max_seg_size = Some(max_segment_size as u16);
        }

        // Actually send the packet. If this succeeds, it means the packet is in
        // the device buffer, and its transmission is imminent. If not, we might have
        // a number of problems, e.g. we need neighbor discovery.
        //
        // Bailing out if the packet isn't placed in the device buffer allows us
        // to not waste time waiting for the retransmit timer on packets that we know
        // for sure will not be successfully transmitted.
        ip_repr.set_payload_len(repr.buffer_len());
        let (seq, plen, max_seg) = (repr.seq_number, repr.payload.len(), repr.max_seg_size);
        let mss = self.effective_mss(cx);
        emit(cx, (ip_repr, repr))?;

        // aios: data goes out with nothing out: after a long while, from a smaller window (Linux's
        // tcp_slow_start_after_idle_check), and the algorithm moves on its clock (CA_EVENT_TX_START)
        if plen > 0 && !is_keep_alive && self.packets_out(mss) == 0 {
            if let Some(last) = self.aios.last_data_out {
                let idle = (cx.now() - last).total_millis();
                let rto = self.rtte.retransmission_timeout().total_millis();
                if idle > rto {
                    self.cwnd.restart(idle, rto);
                }
                self.congestion_controller
                    .inner_mut()
                    .tx_start(congestion::ms(cx.now()), idle);
            }
        }

        // aios: count what went out (Linux's segs_out, data_segs_out, bytes_sent, total_retrans)
        self.aios.segs_out = self.aios.segs_out.wrapping_add(1);
        if let Some(m) = max_seg {
            self.aios.advmss = m as u32;
        }
        if plen > 0 && !is_keep_alive {
            let a = &mut self.aios;
            a.data_segs_out = a.data_segs_out.wrapping_add(1);
            a.bytes_sent += plen as u64;
            a.last_data_out = Some(cx.now());
            let end = seq + plen;
            match a.snd_max {
                Some(max) if seq < max => {
                    a.total_retrans = a.total_retrans.wrapping_add(1);
                    a.bytes_retrans += ((max - seq) as usize).min(plen) as u64;
                    let to = if end < max { end } else { max };
                    a.resent = Some(a.resent.filter(|r| *r > to).unwrap_or(to));
                    if end > max {
                        a.snd_max = Some(end);
                    }
                }
                _ => a.snd_max = Some(end),
            }
        }

        if keep && is_keep_alive {
            self.keep_asked = cx.now();
            self.keep_probes = self.keep_probes.saturating_add(1);
        }

        // We've sent something, whether useful data or a keep-alive packet, so rewind
        // the keep-alive timer.
        match self.window_probe() {
            None => self.timer.rewind_keep_alive(cx.now(), self.keep_alive),
            // aios: with the window closed, the next probe comes later each time.
            Some(_) if is_keep_alive => {
                self.probes = self.probes.saturating_add(1);
                self.probe_since.get_or_insert(cx.now());
                self.rtte.on_timeout();
                let wait = self.window_probe();
                self.timer.rewind_keep_alive(cx.now(), wait);
            }
            Some(_) => {}
        }

        // Reset delayed-ack timer
        match self.ack_delay_timer {
            AckDelayTimer::Idle => {}
            AckDelayTimer::Waiting(_) => {
                tcp_trace!("stop delayed ack timer")
            }
            AckDelayTimer::Immediate => {
                tcp_trace!("stop delayed ack timer (was force-expired)")
            }
        }
        self.ack_delay_timer = AckDelayTimer::Idle;

        // Leave the rest of the state intact if sending a keep-alive packet, since those
        // carry a fake segment.
        if is_keep_alive {
            return Ok(());
        }

        // We've sent a packet successfully, so we can update the internal state now.
        self.remote_last_seq = repr.seq_number + repr.segment_len();
        self.remote_last_ack = repr.ack_number;
        // aios: the window of a SYN is not scaled.
        self.remote_last_win = match repr.control {
            TcpControl::Syn => repr.window_len >> self.remote_win_shift,
            _ => repr.window_len,
        };

        let segment_len = repr.segment_len();
        if segment_len > 0 {
            self.rtte
                .on_send(cx.now(), repr.seq_number + segment_len);
        }
        if plen > 0 {
            self.cwnd_validate(cx.now(), mss);
            if self.recovering {
                self.cwnd.out += 1;
            }
        }

        if !self.seq_to_transmit(cx) && segment_len > 0 {
            // If we've transmitted all data we could (and there was something at all,
            // data or flag, to transmit, not just an ACK), wind up the retransmit timer.
            self.timer
                .set_for_retransmit(cx.now(), self.answer_wait(cx.now()));
            self.schedule_probe(cx.now(), mss);
        }

        if self.state == State::Closed {
            // When aborting a connection, forget about it after sending a single RST packet.
            self.tuple = None;
            #[cfg(feature = "async")]
            {
                // Wake tx now so that async users can wait for the RST to be sent
                self.tx_waker.wake();
            }
        }

        Ok(())
    }

    #[allow(clippy::if_same_then_else)]
    pub(crate) fn poll_at(&self, cx: &mut Context) -> PollAt {
        // The logic here mirrors the beginning of dispatch() closely.
        if self.tuple.is_none() {
            // No one to talk to, nothing to transmit.
            PollAt::Ingress
        } else if self.remote_last_ts.is_none() {
            // Socket stopped being quiet recently, we need to acquire a timestamp.
            PollAt::Now
        } else if self.state == State::Closed {
            // Socket was aborted, we have an RST packet to transmit.
            PollAt::Now
        } else if self.seq_to_transmit(cx) {
            // We have a data or flag packet to transmit.
            PollAt::Now
        } else if self.window_to_update() {
            // The receive window has been raised significantly.
            PollAt::Now
        } else if self.timer.poll_at() == PollAt::Ingress && self.window_probe().is_some() {
            // aios: the window is closed: dispatch winds up the timer that asks about it.
            PollAt::Now
        } else {
            let want_ack = self.ack_to_transmit();

            let delayed_ack_poll_at = match (want_ack, self.ack_delay_timer) {
                (false, _) => PollAt::Ingress,
                (true, AckDelayTimer::Idle) => PollAt::Now,
                (true, AckDelayTimer::Waiting(t)) => PollAt::Time(t),
                (true, AckDelayTimer::Immediate) => PollAt::Now,
            };

            let timeout_poll_at = match (self.remote_last_ts, self.timeout) {
                // If we're transmitting or retransmitting data, we need to poll at the moment
                // when the timeout would expire.
                (Some(remote_last_ts), Some(timeout)) => PollAt::Time(remote_last_ts + timeout),
                // Otherwise we have no timeout.
                (_, _) => PollAt::Ingress,
            };

            let keep_poll_at = match (self.keep_due(), self.keep_heard) {
                (Some(t), _) => PollAt::Time(t),
                (None, None) if self.keepalive().is_some() => PollAt::Now,
                _ => PollAt::Ingress,
            };

            let reorder_poll_at = self.reorder_at.map_or(PollAt::Ingress, PollAt::Time);
            let probe_poll_at = self.probe_at.map_or(PollAt::Ingress, PollAt::Time);

            // We wait for the earliest of our timers to fire.
            *[self.timer.poll_at(), timeout_poll_at, delayed_ack_poll_at, keep_poll_at, reorder_poll_at, probe_poll_at]
                .iter()
                .min()
                .unwrap_or(&PollAt::Ingress)
        }
    }
}

impl<'a> fmt::Write for Socket<'a> {
    fn write_str(&mut self, slice: &str) -> fmt::Result {
        let slice = slice.as_bytes();
        if self.send_slice(slice) == Ok(slice.len()) {
            Ok(())
        } else {
            Err(fmt::Error)
        }
    }
}

// TODO: TCP should work for all features. For now, we only test with the IP feature. We could do
// it for other features as well with rstest, however, this means we have to modify a lot of the
// tests in here, which I didn't had the time for at the moment.
#[cfg(all(test, feature = "medium-ip"))]
mod test {
    use super::*;
    use crate::wire::IpRepr;
    use std::ops::{Deref, DerefMut};
    use std::vec::Vec;

    // =========================================================================================//
    // Constants
    // =========================================================================================//

    const LOCAL_PORT: u16 = 80;
    const REMOTE_PORT: u16 = 49500;
    const LISTEN_END: IpListenEndpoint = IpListenEndpoint {
        addr: None,
        port: LOCAL_PORT,
    };
    const TUPLE: Tuple = Tuple {
        local: LOCAL_END,
        remote: REMOTE_END,
    };
    const LOCAL_SEQ: TcpSeqNumber = TcpSeqNumber(10000);
    const REMOTE_SEQ: TcpSeqNumber = TcpSeqNumber(-10001);

    cfg_if::cfg_if! {
        if #[cfg(feature = "proto-ipv4")] {
            use crate::wire::Ipv4Address as IpvXAddress;
            use crate::wire::Ipv4Repr as IpvXRepr;
            use IpRepr::Ipv4 as IpReprIpvX;

            const LOCAL_ADDR: IpvXAddress = IpvXAddress::new(192, 168, 1, 1);
            const REMOTE_ADDR: IpvXAddress = IpvXAddress::new(192, 168, 1, 2);
            const OTHER_ADDR: IpvXAddress = IpvXAddress::new(192, 168, 1, 3);

            const BASE_MSS: u16 = 1460;

            const LOCAL_END: IpEndpoint = IpEndpoint {
                addr: IpAddress::Ipv4(LOCAL_ADDR),
                port: LOCAL_PORT,
            };
            const REMOTE_END: IpEndpoint = IpEndpoint {
                addr: IpAddress::Ipv4(REMOTE_ADDR),
                port: REMOTE_PORT,
            };
        } else {
            use crate::wire::Ipv6Address as IpvXAddress;
            use crate::wire::Ipv6Repr as IpvXRepr;
            use IpRepr::Ipv6 as IpReprIpvX;

            const LOCAL_ADDR: IpvXAddress = IpvXAddress::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);
            const REMOTE_ADDR: IpvXAddress = IpvXAddress::new(0xfe80, 0, 0, 0, 0, 0, 0, 2);
            const OTHER_ADDR: IpvXAddress = IpvXAddress::new(0xfe80, 0, 0, 0, 0, 0, 0, 3);

            const BASE_MSS: u16 = 1440;

            const LOCAL_END: IpEndpoint = IpEndpoint {
                addr: IpAddress::Ipv6(LOCAL_ADDR),
                port: LOCAL_PORT,
            };
            const REMOTE_END: IpEndpoint = IpEndpoint {
                addr: IpAddress::Ipv6(REMOTE_ADDR),
                port: REMOTE_PORT,
            };
        }
    }

    const SEND_IP_TEMPL: IpRepr = IpReprIpvX(IpvXRepr {
        src_addr: LOCAL_ADDR,
        dst_addr: REMOTE_ADDR,
        next_header: IpProtocol::Tcp,
        payload_len: 20,
        hop_limit: 64,
    });
    const SEND_TEMPL: TcpRepr<'static> = TcpRepr {
        src_port: REMOTE_PORT,
        dst_port: LOCAL_PORT,
        control: TcpControl::None,
        seq_number: TcpSeqNumber(0),
        ack_number: Some(TcpSeqNumber(0)),
        window_len: 256,
        window_scale: None,
        max_seg_size: None,
        sack_permitted: false,
        sack_ranges: [None, None, None],
        timestamp: None,
        payload: &[],
    };
    const _RECV_IP_TEMPL: IpRepr = IpReprIpvX(IpvXRepr {
        src_addr: LOCAL_ADDR,
        dst_addr: REMOTE_ADDR,
        next_header: IpProtocol::Tcp,
        payload_len: 20,
        hop_limit: 64,
    });
    const RECV_TEMPL: TcpRepr<'static> = TcpRepr {
        src_port: LOCAL_PORT,
        dst_port: REMOTE_PORT,
        control: TcpControl::None,
        seq_number: TcpSeqNumber(0),
        ack_number: Some(TcpSeqNumber(0)),
        window_len: 64,
        window_scale: None,
        max_seg_size: None,
        sack_permitted: false,
        sack_ranges: [None, None, None],
        timestamp: None,
        payload: &[],
    };

    // =========================================================================================//
    // Helper functions
    // =========================================================================================//

    struct TestSocket {
        socket: Socket<'static>,
        cx: Context,
    }

    impl Deref for TestSocket {
        type Target = Socket<'static>;
        fn deref(&self) -> &Self::Target {
            &self.socket
        }
    }

    impl DerefMut for TestSocket {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.socket
        }
    }

    fn send(
        socket: &mut TestSocket,
        timestamp: Instant,
        repr: &TcpRepr,
    ) -> Option<TcpRepr<'static>> {
        socket.cx.set_now(timestamp);

        let ip_repr = IpReprIpvX(IpvXRepr {
            src_addr: REMOTE_ADDR,
            dst_addr: LOCAL_ADDR,
            next_header: IpProtocol::Tcp,
            payload_len: repr.buffer_len(),
            hop_limit: 64,
        });
        net_trace!("send: {}", repr);

        assert!(socket.socket.accepts(&mut socket.cx, &ip_repr, repr));

        match socket.socket.process(&mut socket.cx, &ip_repr, repr) {
            Some((_ip_repr, repr)) => {
                net_trace!("recv: {}", repr);
                Some(repr)
            }
            None => None,
        }
    }

    fn recv<F>(socket: &mut TestSocket, timestamp: Instant, mut f: F)
    where
        F: FnMut(Result<TcpRepr, ()>),
    {
        socket.cx.set_now(timestamp);

        let mut sent = 0;
        let result = socket
            .socket
            .dispatch(&mut socket.cx, |_, (ip_repr, tcp_repr)| {
                assert_eq!(ip_repr.next_header(), IpProtocol::Tcp);
                assert_eq!(ip_repr.src_addr(), LOCAL_ADDR.into());
                assert_eq!(ip_repr.dst_addr(), REMOTE_ADDR.into());
                assert_eq!(ip_repr.payload_len(), tcp_repr.buffer_len());

                net_trace!("recv: {}", tcp_repr);
                sent += 1;
                Ok(f(Ok(tcp_repr)))
            });
        match result {
            Ok(()) => assert_eq!(sent, 1, "Exactly one packet should be sent"),
            Err(e) => f(Err(e)),
        }
    }

    fn recv_nothing(socket: &mut TestSocket, timestamp: Instant) {
        socket.cx.set_now(timestamp);

        let result: Result<(), ()> = socket
            .socket
            .dispatch(&mut socket.cx, |_, (_ip_repr, _tcp_repr)| {
                panic!("Should not send a packet")
            });

        assert_eq!(result, Ok(()))
    }

    macro_rules! send {
        ($socket:ident, $repr:expr) =>
            (send!($socket, time 0, $repr));
        ($socket:ident, $repr:expr, $result:expr) =>
            (send!($socket, time 0, $repr, $result));
        ($socket:ident, time $time:expr, $repr:expr) =>
            (send!($socket, time $time, $repr, None));
        ($socket:ident, time $time:expr, $repr:expr, $result:expr) =>
            (assert_eq!(send(&mut $socket, Instant::from_millis($time), &$repr), $result));
    }

    macro_rules! recv {
        ($socket:ident, [$( $repr:expr ),*]) => ({
            $( recv!($socket, Ok($repr)); )*
            recv_nothing!($socket)
        });
        ($socket:ident, $result:expr) =>
            (recv!($socket, time 0, $result));
        ($socket:ident, time $time:expr, $result:expr) =>
            (recv(&mut $socket, Instant::from_millis($time), |result| {
                // Most of the time we don't care about the PSH flag.
                let result = result.map(|mut repr| {
                    repr.control = repr.control.quash_psh();
                    repr
                });
                assert_eq!(result, $result)
            }));
        ($socket:ident, time $time:expr, $result:expr, exact) =>
            (recv(&mut $socket, Instant::from_millis($time), |repr| assert_eq!(repr, $result)));
    }

    macro_rules! recv_nothing {
        ($socket:ident) => (recv_nothing!($socket, time 0));
        ($socket:ident, time $time:expr) => (recv_nothing(&mut $socket, Instant::from_millis($time)));
    }

    macro_rules! sanity {
        ($socket1:expr, $socket2:expr) => {{
            let (s1, s2) = ($socket1, $socket2);
            assert_eq!(s1.state, s2.state, "state");
            assert_eq!(s1.tuple, s2.tuple, "tuple");
            assert_eq!(s1.local_seq_no, s2.local_seq_no, "local_seq_no");
            assert_eq!(s1.remote_seq_no, s2.remote_seq_no, "remote_seq_no");
            assert_eq!(s1.remote_last_seq, s2.remote_last_seq, "remote_last_seq");
            assert_eq!(s1.remote_last_ack, s2.remote_last_ack, "remote_last_ack");
            assert_eq!(s1.remote_last_win, s2.remote_last_win, "remote_last_win");
            assert_eq!(s1.remote_win_len, s2.remote_win_len, "remote_win_len");
            assert_eq!(s1.timer, s2.timer, "timer");
        }};
    }

    fn socket() -> TestSocket {
        socket_with_buffer_sizes(64, 64)
    }

    fn socket_with_buffer_sizes(tx_len: usize, rx_len: usize) -> TestSocket {
        let (iface, _, _) = crate::tests::setup(crate::phy::Medium::Ip);

        let rx_buffer = SocketBuffer::new(vec![0; rx_len]);
        let tx_buffer = SocketBuffer::new(vec![0; tx_len]);
        let mut socket = Socket::new(rx_buffer, tx_buffer);
        socket.set_ack_delay(None);
        TestSocket {
            socket,
            cx: iface.inner,
        }
    }

    fn socket_syn_received_with_buffer_sizes(tx_len: usize, rx_len: usize) -> TestSocket {
        let mut s = socket_with_buffer_sizes(tx_len, rx_len);
        s.state = State::SynReceived;
        s.tuple = Some(TUPLE);
        s.local_seq_no = LOCAL_SEQ;
        s.remote_seq_no = REMOTE_SEQ + 1;
        s.remote_last_seq = LOCAL_SEQ;
        s.remote_win_len = 256;
        s
    }

    fn socket_syn_received() -> TestSocket {
        socket_syn_received_with_buffer_sizes(64, 64)
    }

    fn socket_syn_sent_with_buffer_sizes(tx_len: usize, rx_len: usize) -> TestSocket {
        let mut s = socket_with_buffer_sizes(tx_len, rx_len);
        s.state = State::SynSent;
        s.tuple = Some(TUPLE);
        s.local_seq_no = LOCAL_SEQ;
        s.remote_last_seq = LOCAL_SEQ;
        s
    }

    fn socket_syn_sent() -> TestSocket {
        socket_syn_sent_with_buffer_sizes(64, 64)
    }

    fn socket_established_with_buffer_sizes(tx_len: usize, rx_len: usize) -> TestSocket {
        let mut s = socket_syn_received_with_buffer_sizes(tx_len, rx_len);
        s.state = State::Established;
        s.local_seq_no = LOCAL_SEQ + 1;
        s.remote_last_seq = LOCAL_SEQ + 1;
        s.remote_last_ack = Some(REMOTE_SEQ + 1);
        s.remote_last_win = s.scaled_window();
        s
    }

    fn socket_established() -> TestSocket {
        socket_established_with_buffer_sizes(64, 64)
    }

    fn socket_fin_wait_1() -> TestSocket {
        let mut s = socket_established();
        s.state = State::FinWait1;
        s
    }

    fn socket_fin_wait_2() -> TestSocket {
        let mut s = socket_fin_wait_1();
        s.state = State::FinWait2;
        s.local_seq_no = LOCAL_SEQ + 1 + 1;
        s.remote_last_seq = LOCAL_SEQ + 1 + 1;
        s
    }

    fn socket_closing() -> TestSocket {
        let mut s = socket_fin_wait_1();
        s.state = State::Closing;
        s.remote_last_seq = LOCAL_SEQ + 1 + 1;
        s.remote_seq_no = REMOTE_SEQ + 1 + 1;
        s
    }

    fn socket_time_wait(from_closing: bool) -> TestSocket {
        let mut s = socket_fin_wait_2();
        s.state = State::TimeWait;
        s.remote_seq_no = REMOTE_SEQ + 1 + 1;
        if from_closing {
            s.remote_last_ack = Some(REMOTE_SEQ + 1 + 1);
        }
        s.timer = Timer::Close {
            expires_at: Instant::from_secs(1) + CLOSE_DELAY,
        };
        s
    }

    fn socket_close_wait() -> TestSocket {
        let mut s = socket_established();
        s.state = State::CloseWait;
        s.remote_seq_no = REMOTE_SEQ + 1 + 1;
        s.remote_last_ack = Some(REMOTE_SEQ + 1 + 1);
        s
    }

    fn socket_last_ack() -> TestSocket {
        let mut s = socket_close_wait();
        s.state = State::LastAck;
        s
    }

    fn socket_recved() -> TestSocket {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 58,
                ..RECV_TEMPL
            }]
        );
        s
    }

    // =========================================================================================//
    // Tests for the CLOSED state.
    // =========================================================================================//
    #[test]
    fn test_closed_reject() {
        let mut s = socket();
        assert_eq!(s.state, State::Closed);

        let tcp_repr = TcpRepr {
            control: TcpControl::Syn,
            ..SEND_TEMPL
        };
        assert!(!s.socket.accepts(&mut s.cx, &SEND_IP_TEMPL, &tcp_repr));
    }

    #[test]
    fn test_closed_reject_after_listen() {
        let mut s = socket();
        s.listen(LOCAL_END).unwrap();
        s.close();

        let tcp_repr = TcpRepr {
            control: TcpControl::Syn,
            ..SEND_TEMPL
        };
        assert!(!s.socket.accepts(&mut s.cx, &SEND_IP_TEMPL, &tcp_repr));
    }

    #[test]
    fn test_closed_close() {
        let mut s = socket();
        s.close();
        assert_eq!(s.state, State::Closed);
    }

    // =========================================================================================//
    // Tests for the LISTEN state.
    // =========================================================================================//
    fn socket_listen() -> TestSocket {
        let mut s = socket();
        s.state = State::Listen;
        s.listen_endpoint = LISTEN_END;
        s
    }

    #[test]
    fn test_listen_sack_option() {
        let mut s = socket_listen();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                sack_permitted: false,
                ..SEND_TEMPL
            }
        );
        assert!(!s.remote_has_sack);
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                ..RECV_TEMPL
            }]
        );

        let mut s = socket_listen();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                sack_permitted: true,
                ..SEND_TEMPL
            }
        );
        assert!(s.remote_has_sack);
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_listen_syn_win_scale_buffers() {
        for (buffer_size, shift_amt) in &[
            (64, 0),
            (128, 0),
            (1024, 0),
            (65535, 0),
            (65536, 1),
            (65537, 1),
            (131071, 1),
            (131072, 2),
            (524287, 3),
            (524288, 4),
            (655350, 4),
            (1048576, 5),
        ] {
            let mut s = socket_with_buffer_sizes(64, *buffer_size);
            s.state = State::Listen;
            s.listen_endpoint = LISTEN_END;
            assert_eq!(s.remote_win_shift, *shift_amt);
            send!(
                s,
                TcpRepr {
                    control: TcpControl::Syn,
                    seq_number: REMOTE_SEQ,
                    ack_number: None,
                    window_scale: Some(0),
                    ..SEND_TEMPL
                }
            );
            assert_eq!(s.remote_win_shift, *shift_amt);
            recv!(
                s,
                [TcpRepr {
                    control: TcpControl::Syn,
                    seq_number: LOCAL_SEQ,
                    ack_number: Some(REMOTE_SEQ + 1),
                    max_seg_size: Some(BASE_MSS),
                    window_scale: Some(*shift_amt),
                    window_len: u16::try_from(*buffer_size).unwrap_or(u16::MAX),
                    ..RECV_TEMPL
                }]
            );
        }
    }

    #[test]
    fn test_listen_sanity() {
        let mut s = socket();
        s.listen(LOCAL_PORT).unwrap();
        sanity!(s, socket_listen());
    }

    #[test]
    fn test_listen_validation() {
        let mut s = socket();
        assert_eq!(s.listen(0), Err(ListenError::Unaddressable));
    }

    #[test]
    fn test_listen_twice() {
        let mut s = socket();
        assert_eq!(s.listen(80), Ok(()));
        // multiple calls to listen are okay if its the same local endpoint and the state is still in listening
        assert_eq!(s.listen(80), Ok(()));
        s.set_state(State::SynReceived); // state change, simulate incoming connection
        assert_eq!(s.listen(80), Err(ListenError::InvalidState));
    }

    #[test]
    fn test_listen_syn() {
        let mut s = socket_listen();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                ..SEND_TEMPL
            }
        );
        sanity!(s, socket_syn_received());
    }

    #[test]
    fn test_listen_syn_reject_ack() {
        let mut s = socket_listen();

        let tcp_repr = TcpRepr {
            control: TcpControl::Syn,
            seq_number: REMOTE_SEQ,
            ack_number: Some(LOCAL_SEQ),
            ..SEND_TEMPL
        };
        assert!(!s.socket.accepts(&mut s.cx, &SEND_IP_TEMPL, &tcp_repr));

        assert_eq!(s.state, State::Listen);
    }

    #[test]
    fn test_listen_rst() {
        let mut s = socket_listen();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Listen);
    }

    #[test]
    fn test_listen_close() {
        let mut s = socket_listen();
        s.close();
        assert_eq!(s.state, State::Closed);
    }

    // =========================================================================================//
    // Tests for the SYN-RECEIVED state.
    // =========================================================================================//

    #[test]
    fn test_syn_received_ack() {
        let mut s = socket_syn_received();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Established);
        sanity!(s, socket_established());
    }

    #[test]
    fn test_syn_received_ack_too_low() {
        let mut s = socket_syn_received();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ), // wrong
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                control: TcpControl::Rst,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                window_len: 0,
                ..RECV_TEMPL
            })
        );
        assert_eq!(s.state, State::SynReceived);
    }

    #[test]
    fn test_syn_received_ack_too_high() {
        let mut s = socket_syn_received();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 2), // wrong
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                control: TcpControl::Rst,
                seq_number: LOCAL_SEQ + 2,
                ack_number: None,
                window_len: 0,
                ..RECV_TEMPL
            })
        );
        assert_eq!(s.state, State::SynReceived);
    }

    #[test]
    fn test_syn_received_fin() {
        let mut s = socket_syn_received();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6 + 1),
                window_len: 58,
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.state, State::CloseWait);

        let mut s2 = socket_close_wait();
        s2.remote_last_ack = Some(REMOTE_SEQ + 1 + 6 + 1);
        s2.remote_last_win = 58;
        sanity!(s, s2);
    }

    #[test]
    fn test_syn_received_rst() {
        let mut s = socket_syn_received();
        s.listen_endpoint = LISTEN_END;
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Listen);
        assert_eq!(s.listen_endpoint, LISTEN_END);
        assert_eq!(s.tuple, None);
    }

    #[test]
    fn test_syn_received_no_window_scaling() {
        let mut s = socket_listen();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state(), State::SynReceived);
        assert_eq!(s.tuple, Some(TUPLE));
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                window_scale: None,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                window_scale: None,
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.remote_win_shift, 0);
        assert_eq!(s.remote_win_scale, None);
    }

    #[test]
    fn test_syn_received_window_scaling() {
        for scale in 0..14 {
            let mut s = socket_listen();
            send!(
                s,
                TcpRepr {
                    control: TcpControl::Syn,
                    seq_number: REMOTE_SEQ,
                    ack_number: None,
                    window_scale: Some(scale),
                    ..SEND_TEMPL
                }
            );
            assert_eq!(s.state(), State::SynReceived);
            assert_eq!(s.tuple, Some(TUPLE));
            recv!(
                s,
                [TcpRepr {
                    control: TcpControl::Syn,
                    seq_number: LOCAL_SEQ,
                    ack_number: Some(REMOTE_SEQ + 1),
                    max_seg_size: Some(BASE_MSS),
                    window_scale: Some(0),
                    ..RECV_TEMPL
                }]
            );
            send!(
                s,
                TcpRepr {
                    seq_number: REMOTE_SEQ + 1,
                    ack_number: Some(LOCAL_SEQ + 1),
                    window_scale: None,
                    ..SEND_TEMPL
                }
            );
            assert_eq!(s.remote_win_scale, Some(scale));
        }
    }

    #[test]
    fn test_syn_received_close() {
        let mut s = socket_syn_received();
        s.close();
        assert_eq!(s.state, State::FinWait1);
    }

    // =========================================================================================//
    // Tests for the SYN-SENT state.
    // =========================================================================================//

    #[test]
    fn test_connect_validation() {
        let mut s = socket();
        assert_eq!(
            s.socket
                .connect(&mut s.cx, REMOTE_END, (IpvXAddress::UNSPECIFIED, 0)),
            Err(ConnectError::Unaddressable)
        );
        assert_eq!(
            s.socket
                .connect(&mut s.cx, REMOTE_END, (IpvXAddress::UNSPECIFIED, 1024)),
            Err(ConnectError::Unaddressable)
        );
        assert_eq!(
            s.socket
                .connect(&mut s.cx, (IpvXAddress::UNSPECIFIED, 0), LOCAL_END),
            Err(ConnectError::Unaddressable)
        );
        s.socket
            .connect(&mut s.cx, REMOTE_END, LOCAL_END)
            .expect("Connect failed with valid parameters");
        assert_eq!(s.tuple, Some(TUPLE));
    }

    #[test]
    fn test_connect() {
        let mut s = socket();
        s.local_seq_no = LOCAL_SEQ;
        s.socket
            .connect(&mut s.cx, REMOTE_END, LOCAL_END.port)
            .unwrap();
        assert_eq!(s.tuple, Some(TUPLE));
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 1),
                max_seg_size: Some(BASE_MSS - 80),
                window_scale: Some(0),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.tuple, Some(TUPLE));
    }

    #[test]
    fn test_connect_unspecified_local() {
        let mut s = socket();
        assert_eq!(s.socket.connect(&mut s.cx, REMOTE_END, 80), Ok(()));
    }

    #[test]
    fn test_connect_specified_local() {
        let mut s = socket();
        assert_eq!(
            s.socket.connect(&mut s.cx, REMOTE_END, (REMOTE_ADDR, 80)),
            Ok(())
        );
    }

    #[test]
    fn test_connect_twice() {
        let mut s = socket();
        assert_eq!(s.socket.connect(&mut s.cx, REMOTE_END, 80), Ok(()));
        assert_eq!(
            s.socket.connect(&mut s.cx, REMOTE_END, 80),
            Err(ConnectError::InvalidState)
        );
    }

    #[test]
    fn test_syn_sent_sanity() {
        let mut s = socket();
        s.local_seq_no = LOCAL_SEQ;
        s.socket.connect(&mut s.cx, REMOTE_END, LOCAL_END).unwrap();
        sanity!(s, socket_syn_sent());
    }

    #[test]
    fn test_syn_sent_syn_ack() {
        let mut s = socket_syn_sent();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 1),
                max_seg_size: Some(BASE_MSS - 80),
                window_scale: Some(0),
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            }]
        );
        recv_nothing!(s, time 1000);
        assert_eq!(s.state, State::Established);
        sanity!(s, socket_established());
    }

    #[test]
    fn test_syn_sent_syn_received_ack() {
        let mut s = socket_syn_sent();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );

        // A SYN packet changes the SYN-SENT state to SYN-RECEIVED.
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS - 80),
                window_scale: Some(0),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::SynReceived);

        // The socket will then send a SYN|ACK packet.
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                ..RECV_TEMPL
            }]
        );
        recv_nothing!(s);

        // The socket may retransmit the SYN|ACK packet.
        recv!(
            s,
            time 1001,
            Ok(TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                ..RECV_TEMPL
            })
        );

        // An ACK packet changes the SYN-RECEIVED state to ESTABLISHED.
        send!(
            s,
            TcpRepr {
                control: TcpControl::None,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Established);
        sanity!(s, socket_established());
    }

    #[test]
    fn test_syn_sent_syn_ack_not_incremented() {
        let mut s = socket_syn_sent();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ), // WRONG
                max_seg_size: Some(BASE_MSS - 80),
                window_scale: Some(0),
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                control: TcpControl::Rst,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                window_len: 0,
                ..RECV_TEMPL
            })
        );
        assert_eq!(s.state, State::SynSent);
    }

    #[test]
    fn test_syn_sent_syn_received_rst() {
        let mut s = socket_syn_sent();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );

        // A SYN packet changes the SYN-SENT state to SYN-RECEIVED.
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS - 80),
                window_scale: Some(0),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::SynReceived);

        // A RST packet changes the SYN-RECEIVED state to CLOSED.
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_syn_sent_rst() {
        let mut s = socket_syn_sent();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_syn_sent_rst_no_ack() {
        let mut s = socket_syn_sent();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::SynSent);
    }

    #[test]
    fn test_syn_sent_rst_bad_ack() {
        let mut s = socket_syn_sent();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ,
                ack_number: Some(TcpSeqNumber(1234)),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::SynSent);
    }

    #[test]
    fn test_syn_sent_bad_ack() {
        let mut s = socket_syn_sent();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::None, // Unexpected
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 1), // Correct
                ..SEND_TEMPL
            }
        );

        // It should trigger no response and change no state
        recv!(s, []);
        assert_eq!(s.state, State::SynSent);
    }

    #[test]
    fn test_syn_sent_bad_ack_seq_1() {
        let mut s = socket_syn_sent();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::None,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ), // WRONG
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                control: TcpControl::Rst,
                seq_number: LOCAL_SEQ, // matching the ack_number of the unexpected ack
                ack_number: None,
                window_len: 0,
                ..RECV_TEMPL
            })
        );

        // It should trigger a RST, and change no state
        assert_eq!(s.state, State::SynSent);
    }

    #[test]
    fn test_syn_sent_bad_ack_seq_2() {
        let mut s = socket_syn_sent();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::None,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 123456), // WRONG
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                control: TcpControl::Rst,
                seq_number: LOCAL_SEQ + 123456, // matching the ack_number of the unexpected ack
                ack_number: None,
                window_len: 0,
                ..RECV_TEMPL
            })
        );

        // It should trigger a RST, and change no state
        assert_eq!(s.state, State::SynSent);
    }

    #[test]
    fn test_syn_sent_close() {
        let mut s = socket();
        s.close();
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_syn_sent_sack_option() {
        let mut s = socket_syn_sent();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 1),
                max_seg_size: Some(BASE_MSS - 80),
                window_scale: Some(0),
                sack_permitted: true,
                ..SEND_TEMPL
            }
        );
        assert!(s.remote_has_sack);

        let mut s = socket_syn_sent();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 1),
                max_seg_size: Some(BASE_MSS - 80),
                window_scale: Some(0),
                sack_permitted: false,
                ..SEND_TEMPL
            }
        );
        assert!(!s.remote_has_sack);
    }

    #[test]
    fn test_syn_sent_win_scale_buffers() {
        for (buffer_size, shift_amt) in &[
            (64, 0),
            (128, 0),
            (1024, 0),
            (65535, 0),
            (65536, 1),
            (65537, 1),
            (131071, 1),
            (131072, 2),
            (524287, 3),
            (524288, 4),
            (655350, 4),
            (1048576, 5),
        ] {
            let mut s = socket_with_buffer_sizes(64, *buffer_size);
            s.local_seq_no = LOCAL_SEQ;
            assert_eq!(s.remote_win_shift, *shift_amt);
            s.socket.connect(&mut s.cx, REMOTE_END, LOCAL_END).unwrap();
            recv!(
                s,
                [TcpRepr {
                    control: TcpControl::Syn,
                    seq_number: LOCAL_SEQ,
                    ack_number: None,
                    max_seg_size: Some(BASE_MSS),
                    window_scale: Some(*shift_amt),
                    window_len: u16::try_from(*buffer_size).unwrap_or(u16::MAX),
                    sack_permitted: true,
                    ..RECV_TEMPL
                }]
            );
        }
    }

    #[test]
    fn test_syn_sent_syn_ack_no_window_scaling() {
        let mut s = socket_syn_sent_with_buffer_sizes(1048576, 1048576);
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                // scaling does NOT apply to the window value in SYN packets
                window_len: 65535,
                window_scale: Some(5),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.remote_win_shift, 5);
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 1),
                max_seg_size: Some(BASE_MSS - 80),
                window_scale: None,
                window_len: 42,
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Established);
        assert_eq!(s.remote_win_shift, 0);
        assert_eq!(s.remote_win_scale, None);
        assert_eq!(s.remote_win_len, 42);
    }

    #[test]
    fn test_syn_sent_syn_ack_window_scaling() {
        let mut s = socket_syn_sent();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 1),
                max_seg_size: Some(BASE_MSS - 80),
                window_scale: Some(7),
                window_len: 42,
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Established);
        assert_eq!(s.remote_win_scale, Some(7));
        // scaling does NOT apply to the window value in SYN packets
        assert_eq!(s.remote_win_len, 42);
    }

    // =========================================================================================//
    // Tests for the ESTABLISHED state.
    // =========================================================================================//

    #[test]
    fn test_established_recv() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 58,
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.rx_buffer.dequeue_many(6), &b"abcdef"[..]);
    }

    #[test]
    fn test_peek_slice() {
        const BUF_SIZE: usize = 10;

        let send_buf = b"0123456";

        let mut s = socket_established_with_buffer_sizes(BUF_SIZE, BUF_SIZE);

        // Populate the recv buffer
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &send_buf[..],
                ..SEND_TEMPL
            }
        );

        // Peek into the recv buffer
        let mut peeked_buf = [0u8; BUF_SIZE];
        let actually_peeked = s.peek_slice(&mut peeked_buf[..]).unwrap();
        let mut recv_buf = [0u8; BUF_SIZE];
        let actually_recvd = s.recv_slice(&mut recv_buf[..]).unwrap();
        assert_eq!(
            &mut peeked_buf[..actually_peeked],
            &mut recv_buf[..actually_recvd]
        );
    }

    #[test]
    fn test_peek_slice_buffer_wrap() {
        const BUF_SIZE: usize = 10;

        let send_buf = b"0123456789";

        let mut s = socket_established_with_buffer_sizes(BUF_SIZE, BUF_SIZE);

        let _ = s.rx_buffer.enqueue_slice(&send_buf[..8]);
        let _ = s.rx_buffer.dequeue_many(6);
        let _ = s.rx_buffer.enqueue_slice(&send_buf[..5]);

        let mut peeked_buf = [0u8; BUF_SIZE];
        let actually_peeked = s.peek_slice(&mut peeked_buf[..]).unwrap();
        let mut recv_buf = [0u8; BUF_SIZE];
        let actually_recvd = s.recv_slice(&mut recv_buf[..]).unwrap();
        assert_eq!(
            &mut peeked_buf[..actually_peeked],
            &mut recv_buf[..actually_recvd]
        );
    }

    fn setup_rfc2018_cases() -> (TestSocket, Vec<u8>) {
        // This is a utility function used by the tests for RFC 2018 cases. It configures a socket
        // in a particular way suitable for those cases.
        //
        // RFC 2018: Assume the left window edge is 5000 and that the data transmitter sends [...]
        // segments, each containing 500 data bytes.
        let mut s = socket_established_with_buffer_sizes(4000, 4000);
        s.remote_has_sack = true;

        // create a segment that is 500 bytes long
        let mut segment: Vec<u8> = Vec::with_capacity(500);

        // move the last ack to 5000 by sending ten of them
        for _ in 0..50 {
            segment.extend_from_slice(b"abcdefghij")
        }
        for offset in (0..5000).step_by(500) {
            send!(
                s,
                TcpRepr {
                    seq_number: REMOTE_SEQ + 1 + offset,
                    ack_number: Some(LOCAL_SEQ + 1),
                    payload: &segment,
                    ..SEND_TEMPL
                }
            );
            recv!(
                s,
                [TcpRepr {
                    seq_number: LOCAL_SEQ + 1,
                    ack_number: Some(REMOTE_SEQ + 1 + offset + 500),
                    window_len: 3500,
                    ..RECV_TEMPL
                }]
            );
            s.recv(|data| {
                assert_eq!(data.len(), 500);
                assert_eq!(data, segment.as_slice());
                (500, ())
            })
            .unwrap();
        }
        assert_eq!(s.remote_last_win, 3500);
        (s, segment)
    }

    #[test]
    fn test_established_rfc2018_cases() {
        // This test case verifies the exact scenarios described on pages 8-9 of RFC 2018. Please
        // ensure its behavior does not deviate from those scenarios.

        let (mut s, segment) = setup_rfc2018_cases();
        // RFC 2018:
        //
        // Case 2: The first segment is dropped but the remaining 7 are received.
        //
        // Upon receiving each of the last seven packets, the data receiver will return a TCP ACK
        // segment that acknowledges sequence number 5000 and contains a SACK option specifying one
        // block of queued data:
        //
        //   Triggering   ACK      Left Edge  Right Edge
        //   Segment
        //
        //   5000         (lost)
        //   5500         5000     5500       6000
        //   6000         5000     5500       6500
        //   6500         5000     5500       7000
        //   7000         5000     5500       7500
        //   7500         5000     5500       8000
        //   8000         5000     5500       8500
        //   8500         5000     5500       9000
        //
        for offset in (500..3500).step_by(500) {
            send!(
                s,
                TcpRepr {
                    seq_number: REMOTE_SEQ + 1 + offset + 5000,
                    ack_number: Some(LOCAL_SEQ + 1),
                    payload: &segment,
                    ..SEND_TEMPL
                },
                Some(TcpRepr {
                    seq_number: LOCAL_SEQ + 1,
                    ack_number: Some(REMOTE_SEQ + 1 + 5000),
                    window_len: 4000,
                    sack_ranges: [
                        Some((
                            REMOTE_SEQ.0 as u32 + 1 + 5500,
                            REMOTE_SEQ.0 as u32 + 1 + 5500 + offset as u32
                        )),
                        None,
                        None
                    ],
                    ..RECV_TEMPL
                })
            );
        }
    }

    #[test]
    fn test_established_sliding_window_recv() {
        let mut s = socket_established();
        // Update our scaling parameters for a TCP with a scaled buffer.
        assert_eq!(s.rx_buffer.len(), 0);
        s.rx_buffer = SocketBuffer::new(vec![0; 262143]);
        s.rx_cap = 262143;
        s.assembler = Assembler::new();
        s.remote_win_scale = Some(0);
        s.remote_last_win = 65535;
        s.remote_win_shift = 2;

        // Create a TCP segment that will mostly fill an IP frame.
        let mut segment: Vec<u8> = Vec::with_capacity(1400);
        for _ in 0..100 {
            segment.extend_from_slice(b"abcdefghijklmn")
        }
        assert_eq!(segment.len(), 1400);

        // Send the frame
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &segment,
                ..SEND_TEMPL
            }
        );

        // Ensure that the received window size is shifted right by 2.
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1400),
                window_len: 65185,
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_established_send() {
        let mut s = socket_established();
        // First roundtrip after establishing.
        s.send_slice(b"abcdef").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.tx_buffer.len(), 6);
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 6),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.tx_buffer.len(), 0);
        // Second roundtrip.
        s.send_slice(b"foobar").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 6,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"foobar"[..],
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 6 + 6),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.tx_buffer.len(), 0);
    }

    #[test]
    fn test_established_send_no_ack_send() {
        let mut s = socket_established();
        s.set_nagle_enabled(false);
        s.send_slice(b"abcdef").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            }]
        );
        s.send_slice(b"foobar").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 6,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"foobar"[..],
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_established_send_buf_gt_win() {
        let mut data = [0; 32];
        for (i, elem) in data.iter_mut().enumerate() {
            *elem = i as u8
        }

        let mut s = socket_established();
        s.remote_win_len = 16;
        s.send_slice(&data[..]).unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &data[0..16],
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_established_send_window_shrink() {
        let mut s = socket_established();

        // 6 octets fit on the remote side's window, so we send them.
        s.send_slice(b"abcdef").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.tx_buffer.len(), 6);

        println!(
            "local_seq_no={} remote_win_len={} remote_last_seq={}",
            s.local_seq_no, s.remote_win_len, s.remote_last_seq
        );

        // - Peer doesn't ack them yet
        // - Sends data so we need to reply with an ACK
        // - ...AND and sends a window announcement that SHRINKS the window, so data we've
        //   previously sent is now outside the window. Yes, this is allowed by TCP.
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                window_len: 3,
                payload: &b"xyzxyz"[..],
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.tx_buffer.len(), 6);

        println!(
            "local_seq_no={} remote_win_len={} remote_last_seq={}",
            s.local_seq_no, s.remote_win_len, s.remote_last_seq
        );

        // More data should not get sent since it doesn't fit in the window
        s.send_slice(b"foobar").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 6,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 64 - 6,
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_established_receive_partially_outside_window() {
        let mut s = socket_established();

        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );

        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();

        // Peer decides to retransmit (perhaps because the ACK was lost)
        // and also pushed data.
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            }
        );

        s.recv(|data| {
            assert_eq!(data, b"def");
            (3, ())
        })
        .unwrap();
    }

    #[test]
    fn test_established_receive_partially_outside_window_fin() {
        let mut s = socket_established();

        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );

        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();

        // Peer decides to retransmit (perhaps because the ACK was lost)
        // and also pushed data, and sent a FIN.
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                control: TcpControl::Fin,
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            }
        );

        s.recv(|data| {
            assert_eq!(data, b"def");
            (3, ())
        })
        .unwrap();

        // We should accept the FIN, because even though the last packet was partially
        // outside the receive window, there is no hole after adding its data to the assembler.
        assert_eq!(s.state, State::CloseWait);
    }

    #[test]
    fn test_established_send_wrap() {
        let mut s = socket_established();
        let local_seq_start = TcpSeqNumber(i32::MAX - 1);
        s.local_seq_no = local_seq_start + 1;
        s.remote_last_seq = local_seq_start + 1;
        s.send_slice(b"abc").unwrap();
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: local_seq_start + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abc"[..],
            ..RECV_TEMPL
        }));
    }

    #[test]
    fn test_established_no_ack() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: None,
                ..SEND_TEMPL
            }
        );
    }

    #[test]
    fn test_established_bad_ack() {
        let mut s = socket_established();
        // Already acknowledged data.
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(TcpSeqNumber(LOCAL_SEQ.0 - 1)),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.local_seq_no, LOCAL_SEQ + 1);
        // Data not yet transmitted.
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 10),
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            })
        );
        assert_eq!(s.local_seq_no, LOCAL_SEQ + 1);
    }

    #[test]
    fn test_established_bad_seq() {
        let mut s = socket_established();
        // Data outside of receive window.
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 256,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            })
        );
        assert_eq!(s.remote_seq_no, REMOTE_SEQ + 1);

        // Challenge ACKs are rate-limited, we don't get a second one immediately.
        send!(
            s,
            time 100,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 256,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );

        // If we wait a bit, we do get a new one.
        send!(
            s,
            time 2000,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 256,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            })
        );
        assert_eq!(s.remote_seq_no, REMOTE_SEQ + 1);
    }

    #[test]
    fn test_established_fin() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.state, State::CloseWait);
        sanity!(s, socket_close_wait());
    }

    #[test]
    fn test_established_fin_after_missing() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1 + 6,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"123456"[..],
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            })
        );
        assert_eq!(s.state, State::Established);
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6 + 6),
                window_len: 52,
                ..RECV_TEMPL
            })
        );
        assert_eq!(s.state, State::Established);
    }

    #[test]
    fn test_established_send_fin() {
        let mut s = socket_established();
        s.send_slice(b"abcdef").unwrap();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::CloseWait);
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_established_rst() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_established_rst_no_ack() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ + 1,
                ack_number: None,
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_established_close() {
        let mut s = socket_established();
        s.close();
        assert_eq!(s.state, State::FinWait1);
        sanity!(s, socket_fin_wait_1());
    }

    #[test]
    fn test_established_abort() {
        let mut s = socket_established();
        s.abort();
        assert_eq!(s.state, State::Closed);
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Rst,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_established_rst_bad_seq() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ, // Wrong seq
                ack_number: None,
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            })
        );

        assert_eq!(s.state, State::Established);

        // Send something to advance seq by 1
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1, // correct seq
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"a"[..],
                ..SEND_TEMPL
            }
        );

        // Send wrong rst again, check that the challenge ack is correctly updated
        // The ack number must be updated even if we don't call dispatch on the socket
        // See https://github.com/smoltcp-rs/smoltcp/issues/338
        send!(
            s,
            time 2000,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ, // Wrong seq
                ack_number: None,
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 2), // this has changed
                window_len: 63,
                ..RECV_TEMPL
            })
        );
    }

    // =========================================================================================//
    // Tests for the FIN-WAIT-1 state.
    // =========================================================================================//

    #[test]
    fn test_fin_wait_1_fin_ack() {
        let mut s = socket_fin_wait_1();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::FinWait2);
        sanity!(s, socket_fin_wait_2());
    }

    #[test]
    fn test_fin_wait_1_fin_fin() {
        let mut s = socket_fin_wait_1();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closing);
        // aios: our FIN is not acknowledged yet, so the retransmission timer goes on
        assert!(s.timer.is_retransmit());
        s.timer = Timer::new();
        sanity!(s, socket_closing());
    }

    #[test]
    fn test_fin_wait_1_fin_with_data_queued() {
        let mut s = socket_established();
        s.remote_win_len = 6;
        s.send_slice(b"abcdef123456").unwrap();
        s.close();
        recv!(
            s,
            Ok(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            })
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 6),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::FinWait1);
    }

    #[test]
    fn test_fin_wait_1_recv() {
        let mut s = socket_fin_wait_1();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::FinWait1);
        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();
    }

    #[test]
    fn test_fin_wait_1_close() {
        let mut s = socket_fin_wait_1();
        s.close();
        assert_eq!(s.state, State::FinWait1);
    }

    // =========================================================================================//
    // Tests for the FIN-WAIT-2 state.
    // =========================================================================================//

    #[test]
    fn test_fin_wait_2_fin() {
        let mut s = socket_fin_wait_2();
        send!(s, time 1_000, TcpRepr {
            control: TcpControl::Fin,
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 1),
            ..SEND_TEMPL
        });
        assert_eq!(s.state, State::TimeWait);
        sanity!(s, socket_time_wait(false));
    }

    #[test]
    fn test_fin_wait_2_recv() {
        let mut s = socket_fin_wait_2();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::FinWait2);
        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 3),
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_fin_wait_2_close() {
        let mut s = socket_fin_wait_2();
        s.close();
        assert_eq!(s.state, State::FinWait2);
    }

    // =========================================================================================//
    // Tests for the CLOSING state.
    // =========================================================================================//

    #[test]
    fn test_closing_ack_fin() {
        let mut s = socket_closing();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
        send!(s, time 1_000, TcpRepr {
            seq_number: REMOTE_SEQ + 1 + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 1),
            ..SEND_TEMPL
        });
        assert_eq!(s.state, State::TimeWait);
        sanity!(s, socket_time_wait(true));
    }

    #[test]
    fn test_closing_close() {
        let mut s = socket_closing();
        s.close();
        assert_eq!(s.state, State::Closing);
    }

    // =========================================================================================//
    // Tests for the TIME-WAIT state.
    // =========================================================================================//

    #[test]
    fn test_time_wait_from_fin_wait_2_ack() {
        let mut s = socket_time_wait(false);
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_time_wait_from_closing_no_ack() {
        let mut s = socket_time_wait(true);
        recv!(s, []);
    }

    #[test]
    fn test_time_wait_close() {
        let mut s = socket_time_wait(false);
        s.close();
        assert_eq!(s.state, State::TimeWait);
    }

    #[test]
    fn test_time_wait_retransmit() {
        let mut s = socket_time_wait(false);
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
        send!(s, time 5_000, TcpRepr {
            control: TcpControl::Fin,
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 1),
            ..SEND_TEMPL
        }, Some(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 1,
            ack_number: Some(REMOTE_SEQ + 1 + 1),
            ..RECV_TEMPL
        }));
        assert_eq!(
            s.timer,
            Timer::Close {
                expires_at: Instant::from_secs(5) + CLOSE_DELAY
            }
        );
    }

    #[test]
    fn test_time_wait_timeout() {
        let mut s = socket_time_wait(false);
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.state, State::TimeWait);
        recv_nothing!(s, time 60_000);
        assert_eq!(s.state, State::Closed);
    }

    // =========================================================================================//
    // Tests for the CLOSE-WAIT state.
    // =========================================================================================//

    // aios: nothing comes after the FIN
    #[test]
    fn test_close_wait_data_after_fin() {
        let mut s = socket_close_wait();
        for back in 0..2 {
            send!(
                s,
                TcpRepr {
                    seq_number: REMOTE_SEQ + 1 + 1 - back,
                    ack_number: Some(LOCAL_SEQ + 1),
                    payload: &b"after"[..],
                    ..SEND_TEMPL
                }
            );
            assert_eq!(s.state, State::CloseWait);
            assert_eq!(s.rx_buffer.len(), 0);
            assert_eq!(s.remote_seq_no, REMOTE_SEQ + 1 + 1);
        }
    }

    #[test]
    fn test_close_wait_ack() {
        let mut s = socket_close_wait();
        s.send_slice(b"abcdef").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 6),
                ..SEND_TEMPL
            }
        );
    }

    #[test]
    fn test_close_wait_close() {
        let mut s = socket_close_wait();
        s.close();
        assert_eq!(s.state, State::LastAck);
        sanity!(s, socket_last_ack());
    }

    // =========================================================================================//
    // Tests for the LAST-ACK state.
    // =========================================================================================//
    #[test]
    fn test_last_ack_fin_ack() {
        let mut s = socket_last_ack();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.state, State::LastAck);
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_last_ack_ack_not_of_fin() {
        let mut s = socket_last_ack();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.state, State::LastAck);

        // ACK received that doesn't ack the FIN: socket should stay in LastAck.
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::LastAck);

        // ACK received of fin: socket should change to Closed.
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_last_ack_close() {
        let mut s = socket_last_ack();
        s.close();
        assert_eq!(s.state, State::LastAck);
    }

    // =========================================================================================//
    // Tests for transitioning through multiple states.
    // =========================================================================================//

    #[test]
    fn test_listen() {
        let mut s = socket();
        s.listen(LISTEN_END).unwrap();
        assert_eq!(s.state, State::Listen);
    }

    #[test]
    fn test_three_way_handshake() {
        let mut s = socket_listen();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state(), State::SynReceived);
        assert_eq!(s.tuple, Some(TUPLE));
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state(), State::Established);
        assert_eq!(s.local_seq_no, LOCAL_SEQ + 1);
        assert_eq!(s.remote_seq_no, REMOTE_SEQ + 1);
    }

    #[test]
    fn test_remote_close() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::CloseWait);
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
        s.close();
        assert_eq!(s.state, State::LastAck);
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_local_close() {
        let mut s = socket_established();
        s.close();
        assert_eq!(s.state, State::FinWait1);
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::FinWait2);
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::TimeWait);
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_simultaneous_close() {
        let mut s = socket_established();
        s.close();
        assert_eq!(s.state, State::FinWait1);
        recv!(
            s,
            [TcpRepr {
                // due to reordering, this is logically located...
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closing);
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
        // ... at this point
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::TimeWait);
        recv!(s, []);
    }

    #[test]
    fn test_simultaneous_close_combined_fin_ack() {
        let mut s = socket_established();
        s.close();
        assert_eq!(s.state, State::FinWait1);
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::TimeWait);
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_simultaneous_close_raced() {
        let mut s = socket_established();
        s.close();
        assert_eq!(s.state, State::FinWait1);

        // Socket receives FIN before it has a chance to send its own FIN
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closing);

        // FIN + ack-of-FIN
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.state, State::Closing);

        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::TimeWait);
        recv!(s, []);
    }

    #[test]
    fn test_simultaneous_close_raced_with_data() {
        let mut s = socket_established();
        s.send_slice(b"abcdef").unwrap();
        s.close();
        assert_eq!(s.state, State::FinWait1);

        // Socket receives FIN before it has a chance to send its own data+FIN
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closing);

        // data + FIN + ack-of-FIN
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.state, State::Closing);

        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 6 + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::TimeWait);
        recv!(s, []);
    }

    #[test]
    fn test_fin_with_data() {
        let mut s = socket_established();
        s.send_slice(b"abcdef").unwrap();
        s.close();
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            }]
        )
    }

    #[test]
    fn test_mutual_close_with_data_1() {
        let mut s = socket_established();
        s.send_slice(b"abcdef").unwrap();
        s.close();
        assert_eq!(s.state, State::FinWait1);
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 6 + 1),
                ..SEND_TEMPL
            }
        );
    }

    #[test]
    fn test_mutual_close_with_data_2() {
        let mut s = socket_established();
        s.send_slice(b"abcdef").unwrap();
        s.close();
        assert_eq!(s.state, State::FinWait1);
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Fin,
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 6 + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::FinWait2);
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 6 + 1),
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 6 + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 1),
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.state, State::TimeWait);
    }

    // =========================================================================================//
    // Tests for retransmission on packet loss.
    // =========================================================================================//

    #[test]
    fn test_duplicate_seq_ack() {
        let mut s = socket_recved();
        // remote retransmission
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 58,
                ..RECV_TEMPL
            })
        );
    }

    #[test]
    fn test_data_retransmit() {
        let mut s = socket_established();
        s.send_slice(b"abcdef").unwrap();
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }));
        recv_nothing!(s, time 1050);
        recv!(s, time 2000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }));
    }

    #[test]
    fn test_data_retransmit_bursts() {
        let mut s = socket_established();
        // aios: without a congestion window (after the timer, CUBIC and Reno send one segment)
        s.set_congestion_control(CongestionControl::None);
        s.remote_mss = 6;
        s.send_slice(b"abcdef012345").unwrap();

        recv!(s, time 0, Ok(TcpRepr {
            control:    TcpControl::None,
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }), exact);
        recv!(s, time 0, Ok(TcpRepr {
            control:    TcpControl::Psh,
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"012345"[..],
            ..RECV_TEMPL
        }), exact);
        recv_nothing!(s, time 0);

        recv_nothing!(s, time 50);

        recv!(s, time 1000, Ok(TcpRepr {
            control:    TcpControl::None,
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }), exact);
        recv!(s, time 1500, Ok(TcpRepr {
            control:    TcpControl::Psh,
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"012345"[..],
            ..RECV_TEMPL
        }), exact);
        recv_nothing!(s, time 1550);
    }

    #[test]
    fn test_data_retransmit_bursts_half_ack() {
        let mut s = socket_established();
        s.remote_mss = 6;
        s.send_slice(b"abcdef012345").unwrap();

        recv!(s, time 0, Ok(TcpRepr {
            control:    TcpControl::None,
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }), exact);
        recv!(s, time 0, Ok(TcpRepr {
            control:    TcpControl::Psh,
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"012345"[..],
            ..RECV_TEMPL
        }), exact);
        // Acknowledge the first packet
        send!(s, time 5, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 6),
            window_len: 6,
            ..SEND_TEMPL
        });
        // The second packet should be re-sent.
        recv!(s, time 1500, Ok(TcpRepr {
            control:    TcpControl::Psh,
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"012345"[..],
            ..RECV_TEMPL
        }), exact);

        recv_nothing!(s, time 1550);
    }

    #[test]
    fn test_data_retransmit_bursts_half_ack_close() {
        let mut s = socket_established();
        s.remote_mss = 6;
        s.send_slice(b"abcdef012345").unwrap();
        s.close();

        recv!(s, time 0, Ok(TcpRepr {
            control:    TcpControl::None,
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }), exact);
        recv!(s, time 0, Ok(TcpRepr {
            control:    TcpControl::Fin,
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"012345"[..],
            ..RECV_TEMPL
        }), exact);
        // Acknowledge the first packet
        send!(s, time 5, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 6),
            window_len: 6,
            ..SEND_TEMPL
        });
        // The second packet should be re-sent.
        recv!(s, time 1500, Ok(TcpRepr {
            control:    TcpControl::Fin,
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"012345"[..],
            ..RECV_TEMPL
        }), exact);

        recv_nothing!(s, time 1550);
    }

    #[test]
    fn test_send_data_after_syn_ack_retransmit() {
        let mut s = socket_syn_received();
        recv!(s, time 50, Ok(TcpRepr {
            control:    TcpControl::Syn,
            seq_number: LOCAL_SEQ,
            ack_number: Some(REMOTE_SEQ + 1),
            max_seg_size: Some(BASE_MSS),
            ..RECV_TEMPL
        }));
        recv!(s, time 1050, Ok(TcpRepr { // retransmit
            control:    TcpControl::Syn,
            seq_number: LOCAL_SEQ,
            ack_number: Some(REMOTE_SEQ + 1),
            max_seg_size: Some(BASE_MSS),
            ..RECV_TEMPL
        }));
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state(), State::Established);
        s.send_slice(b"abcdef").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            }]
        )
    }

    #[test]
    fn test_established_retransmit_for_dup_ack() {
        let mut s = socket_established();
        // Duplicate ACKs do not replace the retransmission timer
        s.send_slice(b"abc").unwrap();
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abc"[..],
            ..RECV_TEMPL
        }));
        // Retransmit timer is on because all data was sent
        assert_eq!(s.tx_buffer.len(), 3);
        // ACK nothing new
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        // Retransmit
        recv!(s, time 4000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abc"[..],
            ..RECV_TEMPL
        }));
    }

    #[test]
    fn test_established_retransmit_reset_after_ack() {
        let mut s = socket_established();
        s.remote_win_len = 6;
        s.send_slice(b"abcdef").unwrap();
        s.send_slice(b"123456").unwrap();
        s.send_slice(b"ABCDEF").unwrap();
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }));
        send!(s, time 1005, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 6),
            window_len: 6,
            ..SEND_TEMPL
        });
        recv!(s, time 1010, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"123456"[..],
            ..RECV_TEMPL
        }));
        send!(s, time 1015, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 6 + 6),
            window_len: 6,
            ..SEND_TEMPL
        });
        recv!(s, time 1020, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 6 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"ABCDEF"[..],
            ..RECV_TEMPL
        }));
    }

    #[test]
    fn test_established_queue_during_retransmission() {
        let mut s = socket_established();
        s.remote_mss = 6;
        s.send_slice(b"abcdef123456ABCDEF").unwrap();
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        })); // this one is dropped
        recv!(s, time 1005, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"123456"[..],
            ..RECV_TEMPL
        })); // this one is received
        recv!(s, time 1010, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 6 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"ABCDEF"[..],
            ..RECV_TEMPL
        })); // also dropped
        recv!(s, time 2010, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        })); // retransmission
        send!(s, time 2015, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 6 + 6),
            ..SEND_TEMPL
        }); // acknowledgement of both segments
        recv!(s, time 2020, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 6 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"ABCDEF"[..],
            ..RECV_TEMPL
        })); // retransmission of only unacknowledged data
    }

    #[test]
    fn test_close_wait_retransmit_reset_after_ack() {
        let mut s = socket_close_wait();
        s.remote_win_len = 6;
        s.send_slice(b"abcdef").unwrap();
        s.send_slice(b"123456").unwrap();
        s.send_slice(b"ABCDEF").unwrap();
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1 + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }));
        send!(s, time 1005, TcpRepr {
            seq_number: REMOTE_SEQ + 1 + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 6),
            window_len: 6,
            ..SEND_TEMPL
        });
        recv!(s, time 1010, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1 + 1),
            payload:    &b"123456"[..],
            ..RECV_TEMPL
        }));
        send!(s, time 1015, TcpRepr {
            seq_number: REMOTE_SEQ + 1 + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 6 + 6),
            window_len: 6,
            ..SEND_TEMPL
        });
        recv!(s, time 1020, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 6 + 6,
            ack_number: Some(REMOTE_SEQ + 1 + 1),
            payload:    &b"ABCDEF"[..],
            ..RECV_TEMPL
        }));
    }

    #[test]
    fn test_fin_wait_1_retransmit_reset_after_ack() {
        let mut s = socket_established();
        s.remote_win_len = 6;
        s.send_slice(b"abcdef").unwrap();
        s.send_slice(b"123456").unwrap();
        s.send_slice(b"ABCDEF").unwrap();
        s.close();
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }));
        send!(s, time 1005, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 6),
            window_len: 6,
            ..SEND_TEMPL
        });
        recv!(s, time 1010, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"123456"[..],
            ..RECV_TEMPL
        }));
        send!(s, time 1015, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 6 + 6),
            window_len: 6,
            ..SEND_TEMPL
        });
        recv!(s, time 1020, Ok(TcpRepr {
            control:    TcpControl::Fin,
            seq_number: LOCAL_SEQ + 1 + 6 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"ABCDEF"[..],
            ..RECV_TEMPL
        }));
    }

    #[test]
    fn test_fast_retransmit_after_triple_duplicate_ack() {
        let mut s = socket_established();
        s.remote_mss = 6;

        // Normal ACK of previously received segment
        send!(s, time 0, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });

        // Send a long string of text divided into several packets
        // because of previously received "window_len"
        s.send_slice(b"xxxxxxyyyyyywwwwwwzzzzzz").unwrap();
        // This packet is lost
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"xxxxxx"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1005, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"yyyyyy"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1010, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 2),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"wwwwww"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1015, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 3),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"zzzzzz"[..],
            ..RECV_TEMPL
        }));

        // First duplicate ACK
        send!(s, time 1050, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });
        // Second duplicate ACK
        send!(s, time 1055, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });
        // Third duplicate ACK
        // Should trigger a fast retransmit of dropped packet
        send!(s, time 1060, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });

        // Fast retransmit packet
        recv!(s, time 1100, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"xxxxxx"[..],
            ..RECV_TEMPL
        }));

        // aios: only the missing one
        recv_nothing!(s, time 1105);
        recv_nothing!(s, time 1115);

        // After it was send out, enter *normal* retransmission,
        // don't stay in fast retransmission.
        assert!(match s.timer {
            Timer::Retransmit { expires_at, .. } => expires_at > Instant::from_millis(1115),
            _ => false,
        });

        // ACK all received segments
        send!(s, time 1120, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 4)),
            ..SEND_TEMPL
        });
    }

    // aios: what the retransmission does (RFC 6298, RFC 6582)

    #[test]
    fn test_ack_restarts_retransmit_timer() {
        let mut s = socket_established();
        s.remote_mss = 6;
        s.rtte.sample(1);
        s.send_slice(b"aaaaaabbbbbbccccccdddddd").unwrap();
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 0),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"aaaaaa"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1001, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 1),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"bbbbbb"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1002, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 2),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"cccccc"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1003, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 3),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"dddddd"[..],
            ..RECV_TEMPL
        }));
        // Each ACK of something new comes late, but within the RTO (201 ms) after the one before
        send!(s, time 1150, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 1)),
            ..SEND_TEMPL
        });
        recv_nothing!(s, time 1250);
        send!(s, time 1300, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 2)),
            ..SEND_TEMPL
        });
        recv_nothing!(s, time 1450);
        send!(s, time 1450, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 3)),
            ..SEND_TEMPL
        });
        recv_nothing!(s, time 1600);
        recv!(s, time 1700, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 3),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"dddddd"[..],
            ..RECV_TEMPL
        }));
        send!(s, time 1710, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 4)),
            ..SEND_TEMPL
        });
        recv_nothing!(s, time 5000);
        assert!(!s.timer.is_retransmit());
    }

    #[test]
    fn test_retransmit_echo_is_no_loss() {
        let mut s = socket_established();
        // aios: without a congestion window (after the timer, CUBIC and Reno send one segment)
        s.set_congestion_control(CongestionControl::None);
        s.remote_mss = 6;
        s.rtte.sample(1);
        s.send_slice(b"aaaaaabbbbbbccccccdddddd").unwrap();
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 0),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"aaaaaa"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1001, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 1),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"bbbbbb"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1002, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 2),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"cccccc"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1003, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 3),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"dddddd"[..],
            ..RECV_TEMPL
        }));
        // The peer got all of it, but its ACKs were late: everything is sent again, once
        recv!(s, time 1300, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 0),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"aaaaaa"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1301, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 1),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"bbbbbb"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1302, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 2),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"cccccc"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1303, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 3),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"dddddd"[..],
            ..RECV_TEMPL
        }));
        send!(s, time 1310, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 2)),
            ..SEND_TEMPL
        });
        send!(s, time 1311, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 2)),
            ..SEND_TEMPL
        });
        send!(s, time 1312, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 2)),
            ..SEND_TEMPL
        });
        send!(s, time 1313, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 2)),
            ..SEND_TEMPL
        });
        send!(s, time 1314, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 2)),
            ..SEND_TEMPL
        });
        send!(s, time 1315, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 2)),
            ..SEND_TEMPL
        });
        recv_nothing!(s, time 1320);
        send!(s, time 1330, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 4)),
            ..SEND_TEMPL
        });
        recv_nothing!(s, time 5000);

        // A loss after that is found again
        s.send_slice(b"eeeeeeffffffgggggghhhhhhiiiiii").unwrap();
        recv!(s, time 6000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 4),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"eeeeee"[..],
            ..RECV_TEMPL
        }));
        send!(s, time 6001, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 5)),
            ..SEND_TEMPL
        });
        recv!(s, time 6002, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 5),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"ffffff"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 6003, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 6),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"gggggg"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 6004, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 7),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"hhhhhh"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 6005, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 8),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"iiiiii"[..],
            ..RECV_TEMPL
        }));
        send!(s, time 6006, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 5)),
            ..SEND_TEMPL
        });
        send!(s, time 6007, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 5)),
            ..SEND_TEMPL
        });
        send!(s, time 6008, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 5)),
            ..SEND_TEMPL
        });
        recv!(s, time 6010, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 5),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"ffffff"[..],
            ..RECV_TEMPL
        }));
        recv_nothing!(s, time 6011);
    }

    #[test]
    fn test_fast_recovery_partial_ack() {
        let mut s = socket_established();
        s.remote_mss = 6;
        s.rtte.sample(1);
        send!(s, time 999, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 0)),
            ..SEND_TEMPL
        });
        s.send_slice(b"aaaaaabbbbbbccccccddddddeeeeeeffffff").unwrap();
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 0),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"aaaaaa"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1001, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 1),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"bbbbbb"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1002, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 2),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"cccccc"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1003, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 3),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"dddddd"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1004, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 4),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"eeeeee"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1005, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 5),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"ffffff"[..],
            ..RECV_TEMPL
        }));
        // a and c are lost
        send!(s, time 1010, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 0)),
            ..SEND_TEMPL
        });
        send!(s, time 1011, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 0)),
            ..SEND_TEMPL
        });
        send!(s, time 1012, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 0)),
            ..SEND_TEMPL
        });
        recv!(s, time 1020, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 0),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"aaaaaa"[..],
            ..RECV_TEMPL
        }));
        recv_nothing!(s, time 1021);
        send!(s, time 1022, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 2)),
            ..SEND_TEMPL
        });
        recv!(s, time 1023, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 2),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"cccccc"[..],
            ..RECV_TEMPL
        }));
        recv_nothing!(s, time 1024);
        send!(s, time 1025, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 6)),
            ..SEND_TEMPL
        });
        recv_nothing!(s, time 5000);
        assert!(!s.recovering);
    }

    #[test]
    fn test_zero_window_probe() {
        let mut s = socket_established();
        s.rtte.sample(1);
        send!(s, time 1000, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 0)),
            window_len: 0,
            ..SEND_TEMPL
        });
        s.send_slice(b"aaaaaa").unwrap();
        // The first dispatch winds up the timer, so it must be asked for
        assert_eq!(s.socket.poll_at(&mut s.cx), PollAt::Now);
        recv_nothing!(s, time 1000);
        assert!(matches!(s.socket.poll_at(&mut s.cx), PollAt::Time(_)));
        recv_nothing!(s, time 1100);
        // The update of the window was lost: ask, later and later
        for t in [1201, 1603, 2407] {
            recv_nothing!(s, time t - 1);
            recv!(s, time t, Ok(TcpRepr {
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                payload:    &b"\x00"[..],
                ..RECV_TEMPL
            }));
        }
        send!(s, time 2408, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 0)),
            window_len: 100,
            ..SEND_TEMPL
        });
        recv!(s, time 2408, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 0),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"aaaaaa"[..],
            ..RECV_TEMPL
        }));
    }

    #[test]
    fn test_fast_retransmit_duplicate_detection_with_data() {
        let mut s = socket_established();

        s.send_slice(b"abc").unwrap(); // This is lost
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abc"[..],
            ..RECV_TEMPL
        }));

        // Normal ACK of previously received segment
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        // First duplicate
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        // Second duplicate
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );

        assert_eq!(s.local_rx_dup_acks, 2, "duplicate ACK counter is not set");

        // This packet has content, hence should not be detected
        // as a duplicate ACK and should reset the duplicate ACK count
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"xxxxxx"[..],
                ..SEND_TEMPL
            }
        );

        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 3,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 58,
                ..RECV_TEMPL
            }]
        );

        assert_eq!(
            s.local_rx_dup_acks, 0,
            "duplicate ACK counter is not reset when receiving data"
        );
    }

    #[test]
    fn test_fast_retransmit_duplicate_detection_with_window_update() {
        let mut s = socket_established();

        s.send_slice(b"abc").unwrap(); // This is lost
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abc"[..],
            ..RECV_TEMPL
        }));

        // Normal ACK of previously received segment
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        // First duplicate
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        // Second duplicate
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );

        assert_eq!(s.local_rx_dup_acks, 2, "duplicate ACK counter is not set");

        // This packet has a window update, hence should not be detected
        // as a duplicate ACK and should reset the duplicate ACK count
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                window_len: 400,
                ..SEND_TEMPL
            }
        );

        assert_eq!(
            s.local_rx_dup_acks, 0,
            "duplicate ACK counter is not reset when receiving a window update"
        );
    }

    #[test]
    fn test_fast_retransmit_duplicate_detection() {
        let mut s = socket_established();
        s.remote_mss = 6;

        // Normal ACK of previously received segment
        send!(s, time 0, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });

        // First duplicate, should not be counted as there is nothing to resend
        send!(s, time 0, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });

        assert_eq!(
            s.local_rx_dup_acks, 0,
            "duplicate ACK counter is set but wound not transmit data"
        );

        // Send a long string of text divided into several packets
        // because of small remote_mss
        s.send_slice(b"xxxxxxyyyyyywwwwwwzzzzzz").unwrap();

        // This packet is reordered in network
        recv!(s, time 1000, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"xxxxxx"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1005, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"yyyyyy"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1010, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 2),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"wwwwww"[..],
            ..RECV_TEMPL
        }));
        recv!(s, time 1015, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1 + (6 * 3),
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"zzzzzz"[..],
            ..RECV_TEMPL
        }));

        // First duplicate ACK
        send!(s, time 1050, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });
        // Second duplicate ACK
        send!(s, time 1055, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });
        // Reordered packet arrives which should reset duplicate ACK count
        send!(s, time 1060, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 3)),
            ..SEND_TEMPL
        });

        assert_eq!(
            s.local_rx_dup_acks, 0,
            "duplicate ACK counter is not reset when receiving ACK which updates send window"
        );

        // ACK all received segments
        send!(s, time 1120, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + (6 * 4)),
            ..SEND_TEMPL
        });
    }

    #[test]
    fn test_fast_retransmit_dup_acks_counter() {
        let mut s = socket_established();

        s.send_slice(b"abc").unwrap(); // This is lost
        recv!(s, time 0, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abc"[..],
            ..RECV_TEMPL
        }));

        send!(s, time 0, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });

        // A lot of retransmits happen here
        s.local_rx_dup_acks = u8::MAX - 1;

        // Send 3 more ACKs, which could overflow local_rx_dup_acks,
        // but intended behaviour is that we saturate the bounds
        // of local_rx_dup_acks
        send!(s, time 0, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });
        send!(s, time 0, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });
        send!(s, time 0, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });
        assert_eq!(
            s.local_rx_dup_acks,
            u8::MAX,
            "duplicate ACK count should not overflow but saturate"
        );
    }

    #[test]
    fn test_fast_retransmit_zero_window() {
        let mut s = socket_established();

        send!(s, time 1000, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });

        s.send_slice(b"abc").unwrap();

        recv!(s, time 0, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abc"[..],
            ..RECV_TEMPL
        }));

        // 3 dup acks
        send!(s, time 1050, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });
        send!(s, time 1050, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });
        send!(s, time 1050, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            window_len: 0, // boom
            ..SEND_TEMPL
        });

        // even though we're in "fast retransmit", we shouldn't
        // force-send anything because the remote's window is full.
        recv_nothing!(s);
    }

    // =========================================================================================//
    // Tests for window management.
    // =========================================================================================//

    #[test]
    fn test_maximum_segment_size() {
        let mut s = socket_listen();
        s.tx_buffer = SocketBuffer::new(vec![0; 32767]);
        s.tx_cap = 32767;
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                max_seg_size: Some(1000),
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                window_len: 32767,
                ..SEND_TEMPL
            }
        );
        s.send_slice(&[0; 1200][..]).unwrap();
        recv!(
            s,
            Ok(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &[0; 1000][..],
                ..RECV_TEMPL
            })
        );
    }

    #[test]
    fn test_close_wait_no_window_update() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &[1, 2, 3, 4],
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::CloseWait);

        // we ack the FIN, with the reduced window size.
        recv!(
            s,
            Ok(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 6),
                window_len: 60,
                ..RECV_TEMPL
            })
        );

        let rx_buf = &mut [0; 32];
        assert_eq!(s.recv_slice(rx_buf), Ok(4));

        // check that we do NOT send a window update even if it has changed.
        recv_nothing!(s);
    }

    #[test]
    fn test_time_wait_no_window_update() {
        let mut s = socket_fin_wait_2();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 2),
                payload: &[1, 2, 3, 4],
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::TimeWait);

        // we ack the FIN, with the reduced window size.
        recv!(
            s,
            Ok(TcpRepr {
                seq_number: LOCAL_SEQ + 2,
                ack_number: Some(REMOTE_SEQ + 6),
                window_len: 60,
                ..RECV_TEMPL
            })
        );

        let rx_buf = &mut [0; 32];
        assert_eq!(s.recv_slice(rx_buf), Ok(4));

        // check that we do NOT send a window update even if it has changed.
        recv_nothing!(s);
    }

    // =========================================================================================//
    // Tests for flow control.
    // =========================================================================================//

    #[test]
    fn test_psh_transmit() {
        let mut s = socket_established();
        s.remote_mss = 6;
        s.send_slice(b"abcdef").unwrap();
        s.send_slice(b"123456").unwrap();
        recv!(s, time 0, Ok(TcpRepr {
            control:    TcpControl::None,
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }), exact);
        recv!(s, time 0, Ok(TcpRepr {
            control:    TcpControl::Psh,
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"123456"[..],
            ..RECV_TEMPL
        }), exact);
    }

    #[test]
    fn test_psh_receive() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Psh,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 58,
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_zero_window_ack() {
        let mut s = socket_established();
        s.rx_buffer = SocketBuffer::new(vec![0; 6]);
        s.rx_cap = 6;
        s.assembler = Assembler::new();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 0,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 6,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"123456"[..],
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 0,
                ..RECV_TEMPL
            })
        );
    }

    #[test]
    fn test_zero_window_fin() {
        let mut s = socket_established();
        s.rx_buffer = SocketBuffer::new(vec![0; 6]);
        s.rx_cap = 6;
        s.assembler = Assembler::new();
        s.ack_delay = None;

        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 0,
                ..RECV_TEMPL
            }]
        );

        // Even though the sequence space for the FIN itself is outside the window,
        // it is not data, so FIN must be accepted when window full.
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 6,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &[],
                control: TcpControl::Fin,
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::CloseWait);

        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 7),
                window_len: 0,
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_zero_window_ack_on_window_growth() {
        let mut s = socket_established();
        s.rx_buffer = SocketBuffer::new(vec![0; 6]);
        s.rx_cap = 6;
        s.assembler = Assembler::new();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 0,
                ..RECV_TEMPL
            }]
        );
        recv_nothing!(s, time 0);
        s.recv(|buffer| {
            assert_eq!(&buffer[..3], b"abc");
            (3, ())
        })
        .unwrap();
        recv!(s, time 0, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1 + 6),
            window_len: 3,
            ..RECV_TEMPL
        }));
        recv_nothing!(s, time 0);
        s.recv(|buffer| {
            assert_eq!(buffer, b"def");
            (buffer.len(), ())
        })
        .unwrap();
        recv!(s, time 0, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1 + 6),
            window_len: 6,
            ..RECV_TEMPL
        }));
    }

    #[test]
    fn test_window_update_with_delay_ack() {
        let mut s = socket_established_with_buffer_sizes(6, 6);
        s.ack_delay = Some(Duration::from_millis(10));

        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            }
        );

        recv_nothing!(s, time 5);

        s.recv(|buffer| {
            assert_eq!(&buffer[..2], b"ab");
            (2, ())
        })
        .unwrap();
        recv!(
            s,
            time 5,
            Ok(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 2,
                ..RECV_TEMPL
            })
        );

        s.recv(|buffer| {
            assert_eq!(&buffer[..1], b"c");
            (1, ())
        })
        .unwrap();
        recv_nothing!(s, time 5);

        s.recv(|buffer| {
            assert_eq!(&buffer[..1], b"d");
            (1, ())
        })
        .unwrap();
        recv!(
            s,
            time 5,
            Ok(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 4,
                ..RECV_TEMPL
            })
        );
    }

    #[test]
    fn test_fill_peer_window() {
        let mut s = socket_established();
        s.remote_mss = 6;
        s.send_slice(b"abcdef123456!@#$%^").unwrap();
        recv!(
            s,
            [
                TcpRepr {
                    seq_number: LOCAL_SEQ + 1,
                    ack_number: Some(REMOTE_SEQ + 1),
                    payload: &b"abcdef"[..],
                    ..RECV_TEMPL
                },
                TcpRepr {
                    seq_number: LOCAL_SEQ + 1 + 6,
                    ack_number: Some(REMOTE_SEQ + 1),
                    payload: &b"123456"[..],
                    ..RECV_TEMPL
                },
                TcpRepr {
                    seq_number: LOCAL_SEQ + 1 + 6 + 6,
                    ack_number: Some(REMOTE_SEQ + 1),
                    payload: &b"!@#$%^"[..],
                    ..RECV_TEMPL
                }
            ]
        );
    }

    #[test]
    fn test_announce_window_after_read() {
        let mut s = socket_established();
        s.rx_buffer = SocketBuffer::new(vec![0; 6]);
        s.rx_cap = 6;
        s.assembler = Assembler::new();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 3),
                window_len: 3,
                ..RECV_TEMPL
            }]
        );
        // Test that `dispatch` updates `remote_last_win`
        assert_eq!(s.remote_last_win, s.rx_buffer.window() as u16);
        s.recv(|buffer| (buffer.len(), ())).unwrap();
        assert!(s.window_to_update());
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 3),
                window_len: 6,
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.remote_last_win, s.rx_buffer.window() as u16);
        // Provoke immediate ACK to test that `process` updates `remote_last_win`
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 6,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"def"[..],
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 3),
                window_len: 6,
                ..RECV_TEMPL
            })
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 3,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 9),
                window_len: 0,
                ..RECV_TEMPL
            })
        );
        assert_eq!(s.remote_last_win, s.rx_buffer.window() as u16);
        s.recv(|buffer| (buffer.len(), ())).unwrap();
        assert!(s.window_to_update());
    }

    // =========================================================================================//
    // Tests for timeouts.
    // =========================================================================================//

    #[test]
    fn test_listen_timeout() {
        let mut s = socket_listen();
        s.set_timeout(Some(Duration::from_millis(100)));
        assert_eq!(s.socket.poll_at(&mut s.cx), PollAt::Ingress);
    }

    #[test]
    fn test_connect_timeout() {
        let mut s = socket();
        s.local_seq_no = LOCAL_SEQ;
        s.socket
            .connect(&mut s.cx, REMOTE_END, LOCAL_END.port)
            .unwrap();
        s.set_timeout(Some(Duration::from_millis(100)));
        recv!(s, time 150, Ok(TcpRepr {
            control:    TcpControl::Syn,
            seq_number: LOCAL_SEQ,
            ack_number: None,
            max_seg_size: Some(BASE_MSS),
            window_scale: Some(0),
            sack_permitted: true,
            ..RECV_TEMPL
        }));
        assert_eq!(s.state, State::SynSent);
        assert_eq!(
            s.socket.poll_at(&mut s.cx),
            PollAt::Time(Instant::from_millis(250))
        );
        recv!(s, time 250, Ok(TcpRepr {
            control:    TcpControl::Rst,
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(TcpSeqNumber(0)),
            window_scale: None,
            ..RECV_TEMPL
        }));
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_established_timeout() {
        let mut s = socket_established();
        s.set_timeout(Some(Duration::from_millis(1500)));
        recv_nothing!(s, time 250);
        assert_eq!(
            s.socket.poll_at(&mut s.cx),
            PollAt::Time(Instant::from_millis(1750))
        );
        s.send_slice(b"abcdef").unwrap();
        assert_eq!(s.socket.poll_at(&mut s.cx), PollAt::Now);
        recv!(s, time 255, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }));
        assert_eq!(
            s.socket.poll_at(&mut s.cx),
            PollAt::Time(Instant::from_millis(1255))
        );
        recv!(s, time 1255, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }));
        assert_eq!(
            s.socket.poll_at(&mut s.cx),
            PollAt::Time(Instant::from_millis(1755))
        );
        recv!(s, time 1755, Ok(TcpRepr {
            control:    TcpControl::Rst,
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            ..RECV_TEMPL
        }));
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_established_keep_alive_timeout() {
        let mut s = socket_established();
        s.set_keep_alive(Some(Duration::from_millis(50)));
        s.set_timeout(Some(Duration::from_millis(100)));
        recv!(s, time 100, Ok(TcpRepr {
            seq_number: LOCAL_SEQ,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &[0],
            ..RECV_TEMPL
        }));
        recv_nothing!(s, time 100);
        assert_eq!(
            s.socket.poll_at(&mut s.cx),
            PollAt::Time(Instant::from_millis(150))
        );
        send!(s, time 105, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });
        assert_eq!(
            s.socket.poll_at(&mut s.cx),
            PollAt::Time(Instant::from_millis(155))
        );
        recv!(s, time 155, Ok(TcpRepr {
            seq_number: LOCAL_SEQ,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &[0],
            ..RECV_TEMPL
        }));
        recv_nothing!(s, time 155);
        assert_eq!(
            s.socket.poll_at(&mut s.cx),
            PollAt::Time(Instant::from_millis(205))
        );
        recv_nothing!(s, time 200);
        recv!(s, time 205, Ok(TcpRepr {
            control:    TcpControl::Rst,
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            ..RECV_TEMPL
        }));
        recv_nothing!(s, time 205);
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_fin_wait_1_timeout() {
        let mut s = socket_fin_wait_1();
        s.set_timeout(Some(Duration::from_millis(1000)));
        recv!(s, time 100, Ok(TcpRepr {
            control:    TcpControl::Fin,
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            ..RECV_TEMPL
        }));
        recv!(s, time 1100, Ok(TcpRepr {
            control:    TcpControl::Rst,
            seq_number: LOCAL_SEQ + 1 + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            ..RECV_TEMPL
        }));
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_last_ack_timeout() {
        let mut s = socket_last_ack();
        s.set_timeout(Some(Duration::from_millis(1000)));
        recv!(s, time 100, Ok(TcpRepr {
            control:    TcpControl::Fin,
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1 + 1),
            ..RECV_TEMPL
        }));
        recv!(s, time 1100, Ok(TcpRepr {
            control:    TcpControl::Rst,
            seq_number: LOCAL_SEQ + 1 + 1,
            ack_number: Some(REMOTE_SEQ + 1 + 1),
            ..RECV_TEMPL
        }));
        assert_eq!(s.state, State::Closed);
    }

    #[test]
    fn test_closed_timeout() {
        let mut s = socket_established();
        s.set_timeout(Some(Duration::from_millis(200)));
        s.remote_last_ts = Some(Instant::from_millis(100));
        s.abort();
        assert_eq!(s.socket.poll_at(&mut s.cx), PollAt::Now);
        recv!(s, time 100, Ok(TcpRepr {
            control:    TcpControl::Rst,
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            ..RECV_TEMPL
        }));
        assert_eq!(s.socket.poll_at(&mut s.cx), PollAt::Ingress);
    }

    // =========================================================================================//
    // Tests for keep-alive.
    // =========================================================================================//

    #[test]
    fn test_responds_to_keep_alive() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            })
        );
    }

    #[test]
    fn test_sends_keep_alive() {
        let mut s = socket_established();
        s.set_keep_alive(Some(Duration::from_millis(100)));

        // drain the forced keep-alive packet
        assert_eq!(s.socket.poll_at(&mut s.cx), PollAt::Now);
        recv!(s, time 0, Ok(TcpRepr {
            seq_number: LOCAL_SEQ,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &[0],
            ..RECV_TEMPL
        }));

        assert_eq!(
            s.socket.poll_at(&mut s.cx),
            PollAt::Time(Instant::from_millis(100))
        );
        recv_nothing!(s, time 95);
        recv!(s, time 100, Ok(TcpRepr {
            seq_number: LOCAL_SEQ,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &[0],
            ..RECV_TEMPL
        }));

        assert_eq!(
            s.socket.poll_at(&mut s.cx),
            PollAt::Time(Instant::from_millis(200))
        );
        recv_nothing!(s, time 195);
        recv!(s, time 200, Ok(TcpRepr {
            seq_number: LOCAL_SEQ,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &[0],
            ..RECV_TEMPL
        }));

        send!(s, time 250, TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            ..SEND_TEMPL
        });
        assert_eq!(
            s.socket.poll_at(&mut s.cx),
            PollAt::Time(Instant::from_millis(350))
        );
        recv_nothing!(s, time 345);
        recv!(s, time 350, Ok(TcpRepr {
            seq_number: LOCAL_SEQ,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"\x00"[..],
            ..RECV_TEMPL
        }));
    }

    // =========================================================================================//
    // Tests for time-to-live configuration.
    // =========================================================================================//

    #[test]
    fn test_set_hop_limit() {
        let mut s = socket_syn_received();

        s.set_hop_limit(Some(0x2a));
        assert_eq!(
            s.socket.dispatch(&mut s.cx, |_, (ip_repr, _)| {
                assert_eq!(ip_repr.hop_limit(), 0x2a);
                Ok::<_, ()>(())
            }),
            Ok(())
        );

        // assert that user-configurable settings are kept,
        // see https://github.com/smoltcp-rs/smoltcp/issues/601.
        s.reset();
        assert_eq!(s.hop_limit(), Some(0x2a));
    }

    #[test]
    #[should_panic(expected = "the time-to-live value of a packet must not be zero")]
    fn test_set_hop_limit_zero() {
        let mut s = socket_syn_received();
        s.set_hop_limit(Some(0));
    }

    // =========================================================================================//
    // Tests for reassembly.
    // =========================================================================================//

    #[test]
    fn test_out_of_order() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 3,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"def"[..],
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                ..RECV_TEMPL
            })
        );
        s.recv(|buffer| {
            assert_eq!(buffer, b"");
            (buffer.len(), ())
        })
        .unwrap();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abcdef"[..],
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 6),
                window_len: 58,
                ..RECV_TEMPL
            })
        );
        s.recv(|buffer| {
            assert_eq!(buffer, b"abcdef");
            (buffer.len(), ())
        })
        .unwrap();
    }

    #[test]
    fn test_buffer_wraparound_rx() {
        let mut s = socket_established();
        s.rx_buffer = SocketBuffer::new(vec![0; 6]);
        s.rx_cap = 6;
        s.assembler = Assembler::new();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );
        s.recv(|buffer| {
            assert_eq!(buffer, b"abc");
            (buffer.len(), ())
        })
        .unwrap();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 3,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"defghi"[..],
                ..SEND_TEMPL
            }
        );
        let mut data = [0; 6];
        assert_eq!(s.recv_slice(&mut data[..]), Ok(6));
        assert_eq!(data, &b"defghi"[..]);
    }

    #[test]
    fn test_buffer_wraparound_tx() {
        let mut s = socket_established();
        s.set_nagle_enabled(false);

        s.tx_buffer = SocketBuffer::new(vec![b'.'; 9]);
        s.tx_cap = 9;
        assert_eq!(s.send_slice(b"xxxyyy"), Ok(6));
        assert_eq!(s.tx_buffer.dequeue_many(3), &b"xxx"[..]);
        assert_eq!(s.tx_buffer.len(), 3);

        // "abcdef" not contiguous in tx buffer
        assert_eq!(s.send_slice(b"abcdef"), Ok(6));
        recv!(
            s,
            Ok(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"yyyabc"[..],
                ..RECV_TEMPL
            })
        );
        recv!(
            s,
            Ok(TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 6,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"def"[..],
                ..RECV_TEMPL
            })
        );
    }

    // =========================================================================================//
    // Tests for graceful vs ungraceful rx close
    // =========================================================================================//

    #[test]
    fn test_rx_close_fin() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );
        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();
        assert_eq!(s.recv(|_| (0, ())), Err(RecvError::Finished));
    }

    #[test]
    fn test_rx_close_fin_in_fin_wait_1() {
        let mut s = socket_fin_wait_1();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::Closing);
        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();
        assert_eq!(s.recv(|_| (0, ())), Err(RecvError::Finished));
    }

    #[test]
    fn test_rx_close_fin_in_fin_wait_2() {
        let mut s = socket_fin_wait_2();
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state, State::TimeWait);
        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();
        assert_eq!(s.recv(|_| (0, ())), Err(RecvError::Finished));
    }

    #[test]
    fn test_rx_close_fin_with_hole() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Fin,
                seq_number: REMOTE_SEQ + 1 + 6,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"ghi"[..],
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 3),
                window_len: 61,
                ..RECV_TEMPL
            })
        );
        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();
        s.recv(|data| {
            assert_eq!(data, b"");
            (0, ())
        })
        .unwrap();
        // aios: not the next octet: the real peer is asked (RFC 5961 3.2)
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ + 1 + 9,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 3),
                window_len: 64,
                ..RECV_TEMPL
            })
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ + 1 + 3,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        // Error must be `Illegal` even if we've received a FIN,
        // because we are missing data.
        assert_eq!(s.recv(|_| (0, ())), Err(RecvError::InvalidState));
    }

    #[test]
    fn test_rx_close_rst() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ + 1 + 3,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();
        assert_eq!(s.recv(|_| (0, ())), Err(RecvError::InvalidState));
    }

    #[test]
    fn test_rx_close_rst_with_hole() {
        let mut s = socket_established();
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + 6,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"ghi"[..],
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 3),
                window_len: 61,
                ..RECV_TEMPL
            })
        );
        // aios: not the next octet: the real peer is asked (RFC 5961 3.2)
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ + 1 + 9,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            },
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 3),
                window_len: 61,
                ..RECV_TEMPL
            })
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Rst,
                seq_number: REMOTE_SEQ + 1 + 3,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();
        assert_eq!(s.recv(|_| (0, ())), Err(RecvError::InvalidState));
    }

    // =========================================================================================//
    // Tests for delayed ACK
    // =========================================================================================//

    #[test]
    fn test_delayed_ack() {
        let mut s = socket_established();
        s.set_ack_delay(Some(ACK_DELAY_DEFAULT));
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );

        // No ACK is immediately sent.
        recv_nothing!(s);

        // After 10ms, it is sent.
        recv!(s, time 11, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1 + 3),
            window_len: 61,
            ..RECV_TEMPL
        }));
    }

    #[test]
    fn test_delayed_ack_win() {
        let mut s = socket_established();
        s.set_ack_delay(Some(ACK_DELAY_DEFAULT));
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );

        // Reading the data off the buffer should cause a window update.
        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();

        // However, no ACK or window update is immediately sent.
        recv_nothing!(s);

        // After 10ms, it is sent.
        recv!(s, time 11, Ok(TcpRepr {
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1 + 3),
            ..RECV_TEMPL
        }));
    }

    #[test]
    fn test_delayed_ack_reply() {
        let mut s = socket_established();
        s.set_ack_delay(Some(ACK_DELAY_DEFAULT));
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"abc"[..],
                ..SEND_TEMPL
            }
        );

        s.recv(|data| {
            assert_eq!(data, b"abc");
            (3, ())
        })
        .unwrap();

        s.send_slice(&b"xyz"[..]).unwrap();

        // Writing data to the socket causes ACK to not be delayed,
        // because it is immediately sent with the data.
        recv!(
            s,
            Ok(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + 3),
                payload: &b"xyz"[..],
                ..RECV_TEMPL
            })
        );
    }

    #[test]
    fn test_delayed_ack_every_rmss() {
        let mut s = socket_established_with_buffer_sizes(DEFAULT_MSS * 2, DEFAULT_MSS * 2);
        s.set_ack_delay(Some(ACK_DELAY_DEFAULT));
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &[0; DEFAULT_MSS - 1],
                ..SEND_TEMPL
            }
        );

        // No ACK is immediately sent.
        recv_nothing!(s);

        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + (DEFAULT_MSS - 1),
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"a"[..],
                ..SEND_TEMPL
            }
        );

        // No ACK is immediately sent.
        recv_nothing!(s);

        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + DEFAULT_MSS,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"a"[..],
                ..SEND_TEMPL
            }
        );

        // RMSS+1 bytes of data has been received, so ACK is sent without delay.
        recv!(
            s,
            Ok(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + (DEFAULT_MSS + 1)),
                window_len: (DEFAULT_MSS - 1) as u16,
                ..RECV_TEMPL
            })
        );
    }

    #[test]
    fn test_delayed_ack_every_rmss_or_more() {
        let mut s = socket_established_with_buffer_sizes(DEFAULT_MSS * 2, DEFAULT_MSS * 2);
        s.set_ack_delay(Some(ACK_DELAY_DEFAULT));
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &[0; DEFAULT_MSS],
                ..SEND_TEMPL
            }
        );

        // No ACK is immediately sent.
        recv_nothing!(s);

        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + DEFAULT_MSS,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"a"[..],
                ..SEND_TEMPL
            }
        );

        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1 + (DEFAULT_MSS + 1),
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &b"b"[..],
                ..SEND_TEMPL
            }
        );

        // RMSS+2 bytes of data has been received, so ACK is sent without delay.
        recv!(
            s,
            Ok(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + (DEFAULT_MSS + 2)),
                window_len: (DEFAULT_MSS - 2) as u16,
                ..RECV_TEMPL
            })
        );
    }

    // =========================================================================================//
    // Tests for Nagle's Algorithm
    // =========================================================================================//

    #[test]
    fn test_nagle() {
        let mut s = socket_established();
        s.remote_mss = 6;

        s.send_slice(b"abcdef").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                ..RECV_TEMPL
            }]
        );

        // If there's data in flight, full segments get sent.
        s.send_slice(b"foobar").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 6,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"foobar"[..],
                ..RECV_TEMPL
            }]
        );

        s.send_slice(b"aaabbbccc").unwrap();
        // If there's data in flight, not-full segments don't get sent.
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 6 + 6,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"aaabbb"[..],
                ..RECV_TEMPL
            }]
        );

        // Data gets ACKd, so there's no longer data in flight
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 6 + 6 + 6),
                ..SEND_TEMPL
            }
        );

        // Now non-full segment gets sent.
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 6 + 6 + 6,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"ccc"[..],
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_final_packet_in_stream_doesnt_wait_for_nagle() {
        let mut s = socket_established();
        s.remote_mss = 6;
        s.send_slice(b"abcdef0").unwrap();
        s.socket.close();

        recv!(s, time 0, Ok(TcpRepr {
            control:    TcpControl::None,
            seq_number: LOCAL_SEQ + 1,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"abcdef"[..],
            ..RECV_TEMPL
        }), exact);
        recv!(s, time 0, Ok(TcpRepr {
            control:    TcpControl::Fin,
            seq_number: LOCAL_SEQ + 1 + 6,
            ack_number: Some(REMOTE_SEQ + 1),
            payload:    &b"0"[..],
            ..RECV_TEMPL
        }), exact);
    }

    // =========================================================================================//
    // Tests for packet filtering.
    // =========================================================================================//

    #[test]
    fn test_doesnt_accept_wrong_port() {
        let mut s = socket_established();
        s.rx_buffer = SocketBuffer::new(vec![0; 6]);
        s.rx_cap = 6;
        s.assembler = Assembler::new();

        let tcp_repr = TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            dst_port: LOCAL_PORT + 1,
            ..SEND_TEMPL
        };
        assert!(!s.socket.accepts(&mut s.cx, &SEND_IP_TEMPL, &tcp_repr));

        let tcp_repr = TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            src_port: REMOTE_PORT + 1,
            ..SEND_TEMPL
        };
        assert!(!s.socket.accepts(&mut s.cx, &SEND_IP_TEMPL, &tcp_repr));
    }

    #[test]
    fn test_doesnt_accept_wrong_ip() {
        let mut s = socket_established();

        let tcp_repr = TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1),
            payload: &b"abcdef"[..],
            ..SEND_TEMPL
        };

        let ip_repr = IpReprIpvX(IpvXRepr {
            src_addr: REMOTE_ADDR,
            dst_addr: LOCAL_ADDR,
            next_header: IpProtocol::Tcp,
            payload_len: tcp_repr.buffer_len(),
            hop_limit: 64,
        });
        assert!(s.socket.accepts(&mut s.cx, &ip_repr, &tcp_repr));

        let ip_repr_wrong_src = IpReprIpvX(IpvXRepr {
            src_addr: OTHER_ADDR,
            dst_addr: LOCAL_ADDR,
            next_header: IpProtocol::Tcp,
            payload_len: tcp_repr.buffer_len(),
            hop_limit: 64,
        });
        assert!(!s.socket.accepts(&mut s.cx, &ip_repr_wrong_src, &tcp_repr));

        let ip_repr_wrong_dst = IpReprIpvX(IpvXRepr {
            src_addr: REMOTE_ADDR,
            dst_addr: OTHER_ADDR,
            next_header: IpProtocol::Tcp,
            payload_len: tcp_repr.buffer_len(),
            hop_limit: 64,
        });
        assert!(!s.socket.accepts(&mut s.cx, &ip_repr_wrong_dst, &tcp_repr));
    }

    // =========================================================================================//
    // Timer tests
    // =========================================================================================//

    #[test]
    fn test_timer_retransmit() {
        const RTO: Duration = Duration::from_millis(100);
        let mut r = Timer::new();
        assert_eq!(r.should_retransmit(Instant::from_secs(1)), None);
        r.set_for_retransmit(Instant::from_millis(1000), RTO);
        assert_eq!(r.should_retransmit(Instant::from_millis(1000)), None);
        assert_eq!(r.should_retransmit(Instant::from_millis(1050)), None);
        assert_eq!(
            r.should_retransmit(Instant::from_millis(1101)),
            Some(Duration::from_millis(101))
        );
        r.set_for_retransmit(Instant::from_millis(1101), RTO);
        assert_eq!(r.should_retransmit(Instant::from_millis(1101)), None);
        assert_eq!(r.should_retransmit(Instant::from_millis(1150)), None);
        assert_eq!(r.should_retransmit(Instant::from_millis(1200)), None);
        assert_eq!(
            r.should_retransmit(Instant::from_millis(1301)),
            Some(Duration::from_millis(300))
        );
        r.set_for_idle(Instant::from_millis(1301), None);
        assert_eq!(r.should_retransmit(Instant::from_millis(1350)), None);
    }

    #[test]
    fn test_rtt_estimator() {
        // aios: RFC 6298 with Linux's limits
        let mut r = RttEstimator::default();
        assert_eq!(r.retransmission_timeout(), Duration::from_millis(1000));
        r.on_timeout();
        assert_eq!(r.retransmission_timeout(), Duration::from_millis(2000));
        r.on_timeout();
        assert_eq!(r.retransmission_timeout(), Duration::from_millis(4000));

        // The first sample, then a smooth average
        r.sample(100);
        assert_eq!(r.retransmission_timeout(), Duration::from_millis(300));
        r.sample(500);
        assert_eq!(r.retransmission_timeout(), Duration::from_millis(150 + 4 * 125));
        for _ in 0..50 {
            r.sample(1);
        }
        assert!(r.retransmission_timeout() >= Duration::from_millis(201));
        assert!(r.retransmission_timeout() <= Duration::from_millis(210));
        for _ in 0..200 {
            r.on_timeout();
        }
        assert_eq!(r.retransmission_timeout(), Duration::from_secs(120));
    }

    #[test]
    fn test_set_get_congestion_control() {
        let mut s = socket_established();

        #[cfg(feature = "socket-tcp-reno")]
        {
            s.set_congestion_control(CongestionControl::Reno);
            assert_eq!(s.congestion_control(), CongestionControl::Reno);
        }

        #[cfg(feature = "socket-tcp-cubic")]
        {
            s.set_congestion_control(CongestionControl::Cubic);
            assert_eq!(s.congestion_control(), CongestionControl::Cubic);
        }

        s.set_congestion_control(CongestionControl::None);
        assert_eq!(s.congestion_control(), CongestionControl::None);
    }

    // aios: the congestion window, in segments as Linux counts it
    #[cfg(feature = "socket-tcp-cubic")]
    fn seg(i: usize) -> TcpRepr<'static> {
        TcpRepr {
            seq_number: LOCAL_SEQ + 1 + 6 * i,
            ack_number: Some(REMOTE_SEQ + 1),
            payload: &b"xxxxxx"[..],
            ..RECV_TEMPL
        }
    }

    #[cfg(feature = "socket-tcp-cubic")]
    fn ack(n: usize) -> TcpRepr<'static> {
        TcpRepr {
            seq_number: REMOTE_SEQ + 1,
            ack_number: Some(LOCAL_SEQ + 1 + 6 * n),
            ..SEND_TEMPL
        }
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_cwnd_slow_start_and_timeout() {
        let mut s = socket_established_with_buffer_sizes(256, 64);
        s.set_congestion_control(CongestionControl::Cubic);
        s.remote_mss = 6;
        s.send_slice(&[b'x'; 96]).unwrap();
        // Ten segments at first (RFC 6928), though the peer's window takes more
        for i in 0..10 {
            recv!(s, time 0, Ok(seg(i)));
        }
        recv_nothing!(s, time 0);
        // Two ACKed: two more for them, and two for the window that grew
        send!(s, time 100, ack(2));
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh), (12, congestion::INFINITE_SSTHRESH));
        for i in 10..14 {
            recv!(s, time 100, Ok(seg(i)));
        }
        recv_nothing!(s, time 100);
        // The timer runs out: one segment, and slow start up to 70% of the window
        recv!(s, time 5000, Ok(seg(2)));
        recv_nothing!(s, time 5000);
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh, s.cwnd.loss), (1, 8, true));
        // Not cut again for the same loss
        recv!(s, time 20000, Ok(seg(2)));
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh), (1, 8));
        send!(s, time 20100, ack(3));
        assert_eq!(s.cwnd.cwnd, 2);
        // New data first, to see whether the rest was lost (F-RTO). It was: the new data left a hole
        recv!(s, time 20100, Ok(seg(14)));
        recv!(s, time 20100, Ok(seg(15)));
        recv_nothing!(s, time 20100);
        send!(s, time 20150, ack(3));
        recv!(s, time 20150, Ok(seg(3)));
        recv!(s, time 20150, Ok(seg(4)));
        recv_nothing!(s, time 20150);
        // The peer had the rest: slow start up to ssthresh. In loss until something above what was out is
        // acknowledged (Linux's tcp_try_undo_recovery for a peer without SACK).
        send!(s, time 20200, ack(14));
        assert_eq!((s.cwnd.cwnd, s.cwnd.loss), (8, true));
        recv!(s, time 20200, Ok(seg(14)));
        recv!(s, time 20200, Ok(seg(15)));
        send!(s, time 20300, ack(16));
        assert!(!s.cwnd.loss);
    }

    /// Ten segments out, and the timer ran out: the first went again
    #[cfg(feature = "socket-tcp-cubic")]
    fn after_a_timeout(data: usize) -> TestSocket {
        let mut s = socket_established_with_buffer_sizes(256, 64);
        s.set_congestion_control(CongestionControl::Cubic);
        s.remote_mss = 6;
        s.send_slice(&[b'x'; 192][..6 * data]).unwrap();
        for i in 0..10 {
            recv!(s, time 0, Ok(seg(i)));
        }
        recv!(s, time 5000, Ok(seg(0)));
        recv_nothing!(s, time 5000);
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh, s.cwnd.loss), (1, 7, true));
        s
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_frto_the_timer_was_wrong() {
        let mut s = after_a_timeout(30);
        // The ACK of the first two may be for either copy: new data, not the old
        send!(s, time 5001, ack(2));
        for i in 10..13 {
            recv!(s, time 5001, Ok(seg(i)));
        }
        recv_nothing!(s, time 5001);
        // The next were sent only once: they had arrived, so the window is what it was, and a little more
        send!(s, time 5002, ack(4));
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh, s.cwnd.loss), (12, congestion::INFINITE_SSTHRESH, false));
        for i in 13..16 {
            recv!(s, time 5002, Ok(seg(i)));
        }
        recv_nothing!(s, time 5002);
        // The copy of the first makes one duplicate ACK, which is no loss
        send!(s, time 5200, ack(13));
        send!(s, time 5201, ack(13));
        assert!(!s.recovering && !s.cwnd.loss && s.cwnd.cwnd > 12);
        assert_eq!(s.aios.total_retrans, 1);
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_frto_after_two_timeouts() {
        let mut s = after_a_timeout(30);
        recv!(s, time 15000, Ok(seg(0)));
        recv_nothing!(s, time 15000);
        send!(s, time 15001, ack(1));
        recv!(s, time 15001, Ok(seg(10)));
        recv!(s, time 15001, Ok(seg(11)));
        recv_nothing!(s, time 15001);
        send!(s, time 15002, ack(2));
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh), (11, congestion::INFINITE_SSTHRESH));
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_frto_nothing_new_to_send() {
        // As before F-RTO: the old data, by slow start
        let mut s = after_a_timeout(10);
        send!(s, time 5001, ack(1));
        recv!(s, time 5001, Ok(seg(1)));
        recv!(s, time 5001, Ok(seg(2)));
        recv_nothing!(s, time 5001);
        // What was sent twice proves nothing
        send!(s, time 5002, ack(2));
        assert_eq!((s.cwnd.ssthresh, s.cwnd.loss), (7, true));
        recv!(s, time 5002, Ok(seg(3)));
        // All of it arrived in the end
        send!(s, time 5300, ack(10));
        recv_nothing!(s, time 5300);
        s.send_slice(&[b'x'; 6]).unwrap();
        recv!(s, time 5300, Ok(seg(10)));
        send!(s, time 5400, ack(11));
        assert!(!s.cwnd.loss && s.undo.is_none());
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_frto_the_first_was_lost_alone() {
        // Nothing but the first was missing: the ACK of the copy covers all, and the window stays cut
        let mut s = after_a_timeout(30);
        send!(s, time 5200, ack(10));
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh), (7, 7));
        recv!(s, time 5200, Ok(seg(10)));
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_undo_by_timestamp() {
        let mut s = after_a_timeout(30);
        // As if with timestamps: the copy went out at 5000
        s.undo.as_mut().unwrap().stamp = Some(5000);
        let answer = |tsecr| TcpRepr { timestamp: Some(TcpTimestampRepr::new(1, tsecr)), ..ack(1) };
        let mut late = after_a_timeout(30);
        late.undo.as_mut().unwrap().stamp = Some(5000);
        // An ACK of the original
        send!(s, time 5001, answer(4000));
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh, s.cwnd.loss), (11, congestion::INFINITE_SSTHRESH, false));
        recv!(s, time 5001, Ok(seg(10)));
        // An ACK of the copy
        send!(late, time 5200, answer(5000));
        assert_eq!((late.cwnd.cwnd, late.cwnd.ssthresh, late.cwnd.loss), (2, 7, true));
    }

    /// The peer knows SACK and is 100 ms away. At 100, segments 1 to `n` went out.
    #[cfg(feature = "socket-tcp-cubic")]
    fn before_a_probe(n: usize) -> TestSocket {
        let mut s = socket_established_with_buffer_sizes(256, 64);
        s.set_congestion_control(CongestionControl::Cubic);
        s.remote_mss = 6;
        s.remote_has_sack = true;
        s.send_slice(&[b'x'; 6]).unwrap();
        recv!(s, time 0, Ok(seg(0)));
        send!(s, time 100, ack(1));
        s.cwnd.cwnd = 10;
        s.send_slice(&vec![b'x'; 6 * n]).unwrap();
        for i in 1..=n.min(10) {
            recv!(s, time 100, Ok(seg(i)));
        }
        recv_nothing!(s, time 100);
        s
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_loss_probe() {
        // Two round trips and a little later the last one goes again, once
        let probed = || {
            let mut s = before_a_probe(3);
            recv_nothing!(s, time 309);
            assert_eq!(s.socket.poll_at(&mut s.cx), PollAt::Time(Instant::from_millis(310)));
            recv!(s, time 310, Ok(seg(3)));
            recv_nothing!(s, time 310);
            s
        };
        // No answer to that either: the timer, counted from the probe
        let mut s = probed();
        recv_nothing!(s, time 609);
        assert_eq!(s.cwnd.cwnd, 10);
        recv!(s, time 610, Ok(seg(1)));
        recv_nothing!(s, time 610);
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh, s.probe.is_none()), (1, 7, true));
        // The peer had all but the last: that was a loss, as it does not say that it had it already
        let mut s = probed();
        send!(s, time 410, ack(4));
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh), (10, congestion::INFINITE_SSTHRESH));
        s.send_slice(&[b'x'; 12]).unwrap();
        recv!(s, time 500, Ok(seg(4)));
        recv!(s, time 500, Ok(seg(5)));
        // (one probe at a time)
        recv_nothing!(s, time 750);
        send!(s, time 751, ack(6));
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh, s.probe.is_none()), (7, 7, true));
        // It says so with an ACK that has nothing new, or with a D-SACK: no loss
        let twice = TcpRepr {
            sack_ranges: [Some(((LOCAL_SEQ + 1 + 18).0 as u32, (LOCAL_SEQ + 1 + 24).0 as u32)), None, None],
            ..ack(4)
        };
        for (first, second) in [(ack(4), Some(ack(4))), (ack(3), Some(twice)), (twice, None)] {
            let mut s = probed();
            send!(s, time 410, first);
            if let Some(second) = second {
                send!(s, time 411, second);
            }
            assert!(s.probe.is_none());
            s.send_slice(&[b'x'; 6]).unwrap();
            recv!(s, time 500, Ok(seg(4)));
            send!(s, time 600, ack(5));
            assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh), (10, congestion::INFINITE_SSTHRESH));
        }
        // It lacks more than that: they go again at once
        let mut s = probed();
        send!(s, time 410, TcpRepr { ack_number: Some(LOCAL_SEQ + 1 + 6), ..twice });
        assert!(s.recovering);
        recv!(s, time 410, Ok(seg(1)));
        send!(s, time 510, TcpRepr { ack_number: Some(LOCAL_SEQ + 1 + 12), ..twice });
        recv!(s, time 510, Ok(seg(2)));
        send!(s, time 610, ack(4));
        recv_nothing!(s, time 5000);
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh), (7, 7));
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_loss_probe_of_what() {
        // One segment out: the peer may delay its ACK. So no sooner than the timer, but the window stays
        let mut s = before_a_probe(1);
        recv_nothing!(s, time 399);
        recv!(s, time 400, Ok(seg(1)));
        assert_eq!(s.cwnd.cwnd, 10);
        recv_nothing!(s, time 699);
        recv!(s, time 700, Ok(seg(1)));
        assert_eq!(s.cwnd.cwnd, 1);
        // New data, if there is any, though the window is full
        let mut s = before_a_probe(12);
        recv!(s, time 310, Ok(seg(11)));
        recv_nothing!(s, time 609);
        send!(s, time 609, ack(12));
        assert!(s.probe.is_none() && s.cwnd.ssthresh == congestion::INFINITE_SSTHRESH);
        recv!(s, time 609, Ok(seg(12)));
        // Also what Nagle held back
        let mut s = before_a_probe(2);
        s.send_slice(b"xxx").unwrap();
        recv_nothing!(s, time 309);
        recv!(s, time 310, Ok(TcpRepr { payload: &b"xxx"[..], ..seg(3) }));
        // But only what the peer's window takes
        let mut s = before_a_probe(12);
        s.remote_win_len = 60;
        recv!(s, time 310, Ok(seg(10)));
        let mut s = before_a_probe(3);
        s.remote_win_len = 12;
        recv_nothing!(s, time 399);
        recv!(s, time 400, Ok(seg(1)));
        // The FIN goes with the data before it, or alone
        let mut s = before_a_probe(2);
        s.close();
        let fin = |i, n| TcpRepr { control: TcpControl::Fin, payload: &b"xxxxxx"[..n], ..seg(i) };
        recv!(s, time 101, Ok(fin(3, 0)));
        recv!(s, time 311, Ok(fin(2, 6)));
        recv_nothing!(s, time 311);
        let mut s = before_a_probe(1);
        s.close();
        recv!(s, time 101, Ok(fin(2, 0)));
        send!(s, time 200, ack(2));
        recv_nothing!(s, time 499);
        recv!(s, time 500, Ok(fin(2, 0)));
        assert!(s.probe.is_some() && s.cwnd.cwnd == 10);
        // Not to a peer without SACK
        let mut s = before_a_probe(3);
        s.remote_has_sack = false;
        recv_nothing!(s, time 399);
        recv!(s, time 400, Ok(seg(1)));
        // The device does not take it: again the next time
        let mut s = before_a_probe(3);
        for _ in 0..2 {
            s.cx.set_now(Instant::from_millis(400));
            let TestSocket { socket, cx } = &mut s;
            assert_eq!(socket.dispatch(cx, |_, (_, r)| Err(r.seq_number)), Err(seg(3).seq_number));
            assert!(socket.poll_at(cx) <= PollAt::Time(Instant::from_millis(400)));
            assert_eq!(socket.remote_last_seq, seg(4).seq_number);
        }
        recv!(s, time 401, Ok(seg(3)));
        recv_nothing!(s, time 700);
        recv!(s, time 701, Ok(seg(1)));
    }

    /// Segments 1 to 10 went out at 100. At 200 the peer has 2 to 4, not 1: that goes again
    #[cfg(feature = "socket-tcp-cubic")]
    fn in_a_recovery() -> TestSocket {
        let mut s = before_a_probe(30);
        send!(s, time 200, sacked(1, &[(2, 5)]));
        assert!(s.recovering && s.cwnd.ssthresh == 7);
        recv!(s, time 200, Ok(seg(1)));
        s
    }

    /// An ACK of `n` segments, with these ranges of segments as its SACK
    #[cfg(feature = "socket-tcp-cubic")]
    fn sacked(n: usize, has: &[(usize, usize)]) -> TcpRepr<'static> {
        let mut sack_ranges = [None; 3];
        for (r, h) in sack_ranges.iter_mut().zip(has) {
            *r = Some((seg(h.0).seq_number.0 as u32, seg(h.1).seq_number.0 as u32));
        }
        TcpRepr { sack_ranges, ..ack(n) }
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_undo_when_nothing_was_lost() {
        let undone = |s: &TestSocket| !s.recovering && s.cwnd.cwnd >= 10 && s.cwnd.ssthresh == congestion::INFINITE_SSTHRESH && s.overtaken == 1;
        // The first came late: the ACK is there sooner than the segment that went again can be
        let mut s = in_a_recovery();
        send!(s, time 274, ack(5));
        assert!(undone(&s) && s.cwnd.cwnd < 20, "{:?}", s.cwnd);
        // It takes longer, and then the first comes once more: the peer says so, during the recovery or after it
        let mut s = in_a_recovery();
        send!(s, time 275, ack(5));
        assert!(s.recovering);
        send!(s, time 300, sacked(5, &[(1, 2)]));
        assert!(undone(&s) && s.cwnd.cwnd < 20, "{:?}", s.cwnd);
        let mut s = in_a_recovery();
        send!(s, time 275, ack(11));
        assert_eq!((s.recovering, s.cwnd.cwnd, s.cwnd.ssthresh), (false, 8, 7));
        send!(s, time 300, sacked(11, &[(1, 2)]));
        assert!(undone(&s) && s.cwnd.cwnd < 20, "{:?}", s.cwnd);
        // From then on, three segments past a hole are not enough: it is lost a quarter of the round trip later
        s.send_slice(&[b'x'; 60]).unwrap();
        while s.remote_last_seq < seg(21).seq_number {
            recv(&mut s, Instant::from_millis(300), |r| assert!(r.is_ok()));
        }
        send!(s, time 400, sacked(11, &[(12, 17)]));
        assert!(!s.recovering && s.reorder_at == Some(Instant::from_millis(425)));
        s.cx.set_now(Instant::from_millis(425));
        let TestSocket { socket, cx } = &mut s;
        socket.dispatch(cx, |_, (_, r)| Ok::<_, ()>(assert_eq!(r.seq_number, seg(11).seq_number))).unwrap();
        assert!(s.recovering);
        // A D-SACK of something else, or one for only a part of what went again
        let mut s = in_a_recovery();
        send!(s, time 201, sacked(1, &[(0, 1), (2, 5)]));
        send!(s, time 202, sacked(1, &[(2, 5), (6, 9)]));
        assert!(s.recovering);
        recv!(s, time 202, Ok(seg(5)));
        send!(s, time 300, sacked(9, &[(5, 6)]));
        assert!(s.recovering && s.cut.unwrap().again == Some(1));
        send!(s, time 301, sacked(9, &[(1, 2)]));
        assert!(undone(&s));
        // Long after the recovery a D-SACK says nothing about it
        let mut s = in_a_recovery();
        send!(s, time 300, ack(11));
        for i in 11..18 {
            recv!(s, time 300, Ok(seg(i)));
        }
        send!(s, time 400, ack(12));
        assert!(s.cut.is_none());
        send!(s, time 401, sacked(12, &[(1, 2)]));
        assert!(!undone(&s));
        // A path where segments overtook one another is taken for one that keeps the order again after enough losses
        for (left, then) in [(2, 5), (1, 1)] {
            let mut s = in_a_recovery();
            (s.overtaken, s.overtaken_for) = (5, left);
            send!(s, time 275, ack(11));
            assert!(!s.recovering);
            assert_eq!((s.overtaken, s.overtaken_for), (then, left - 1));
            send!(s, time 300, sacked(11, &[(1, 2)]));
            assert_eq!((s.overtaken, s.overtaken_for), (then + 1, 16));
        }
        // An ACK of the original, by its timestamp
        for (echo, undo) in [(199, true), (200, false), (0, false)] {
            let mut s = in_a_recovery();
            s.cut.as_mut().unwrap().stamp = Some(200);
            send!(s, time 299, TcpRepr { timestamp: Some(TcpTimestampRepr::new(1, echo)), ..ack(5) });
            assert_eq!(undone(&s), undo);
        }
    }

    #[test]
    fn test_says_what_came_twice() {
        let mut s = socket_established();
        s.remote_has_sack = true;
        let data = |at: usize, payload| TcpRepr {
            seq_number: REMOTE_SEQ + 1 + at,
            ack_number: Some(LOCAL_SEQ + 1),
            payload,
            ..SEND_TEMPL
        };
        let block = |a: usize, b: usize| Some(((REMOTE_SEQ + 1 + a).0 as u32, (REMOTE_SEQ + 1 + b).0 as u32));
        let answer = |n: usize, win, sack_ranges| {
            Some(TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1 + n),
                window_len: win,
                sack_ranges,
                ..RECV_TEMPL
            })
        };
        send!(s, data(0, b"abcdef"));
        recv!(s, Ok(answer(6, 58, [None; 3]).unwrap()));
        // Each time, not once a second: the peer waits for it
        for _ in 0..3 {
            send!(s, data(0, b"abcdef"), answer(6, 58, [block(0, 6), None, None]));
        }
        // Past a hole
        send!(s, data(9, b"jkl"), answer(6, 58, [block(9, 12), None, None]));
        send!(s, data(9, b"jk"), answer(6, 58, [block(9, 11), block(9, 12), None]));
        send!(s, data(15, b"p"), answer(6, 58, [block(15, 16), block(9, 12), None]));
        send!(s, data(2, b"cd"), answer(6, 58, [block(2, 4), block(15, 16), block(9, 12)]));
        send!(s, data(6, b"ghi"), answer(12, 52, [block(15, 16), None, None]));
        // (not to a peer that does not know SACK)
        s.remote_has_sack = false;
        send!(s, data(0, b"abcdef"), answer(12, 52, [None; 3]));
        // What has no data still gets one answer in a second
        send!(s, data(0, b""), answer(12, 52, [None; 3]));
        send!(s, data(0, b""));
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_cwnd_fast_recovery() {
        let mut s = socket_established_with_buffer_sizes(256, 64);
        s.set_congestion_control(CongestionControl::Cubic);
        s.remote_mss = 6;
        send!(s, time 0, ack(0));
        s.send_slice(&[b'x'; 96]).unwrap();
        for i in 0..10 {
            recv!(s, time 0, Ok(seg(i)));
        }
        // The first is lost: three duplicate ACKs cut the window to 70%
        for t in [50, 51, 52] {
            send!(s, time t, ack(0));
        }
        assert_eq!((s.cwnd.cwnd, s.cwnd.ssthresh, s.cwnd.sacked_out), (7, 7, 3));
        recv!(s, time 60, Ok(seg(0)));
        // 10 out, 3 arrived: 7 in flight, the window is full
        recv_nothing!(s, time 60);
        // Each one more that arrives lets one new one out
        send!(s, time 61, ack(0));
        recv!(s, time 61, Ok(seg(10)));
        recv_nothing!(s, time 61);
        send!(s, time 62, ack(0));
        recv!(s, time 62, Ok(seg(11)));
        recv_nothing!(s, time 62);
        // The hole is filled
        send!(s, time 100, ack(10));
        assert!(!s.recovering);
        assert_eq!((s.cwnd.ssthresh, s.cwnd.sacked_out), (7, 0));
        assert!((7..=8).contains(&s.cwnd.cwnd));
    }

    /// Sends `total` octets to a receiver `rtt` ms away that answers as Linux does (an ACK for every second segment or
    /// after 40 ms, at once when there is a hole, with the three newest SACK blocks if `sack`). `lose(n, again)`: whether
    /// the segment at n (in segments) is lost, sent for the again-th time (0: the first). Returns the ms it took, the
    /// segments sent and those that the receiver had already.
    #[cfg(feature = "socket-tcp-cubic")]
    fn far_receiver(total: usize, rtt: i64, sack: bool, lose: impl Fn(usize, usize) -> bool) -> (i64, usize, usize) {
        far_path(total, rtt, sack, |n, a| if lose(n, a) { None } else { Some(0) })
    }

    /// The same, but `late` says how much later than the others a segment arrives (None: never)
    #[cfg(feature = "socket-tcp-cubic")]
    fn far_path(total: usize, rtt: i64, sack: bool, late: impl Fn(usize, usize) -> Option<i64>) -> (i64, usize, usize) {
        far_link(total, rtt, sack, (0, 0), late)
    }

    /// The same, through a line that takes `line.0` segments each ms (0: any number) and lets `line.1` wait
    #[cfg(feature = "socket-tcp-cubic")]
    fn far_link(total: usize, rtt: i64, sack: bool, line: (i64, i64), late: impl Fn(usize, usize) -> Option<i64>) -> (i64, usize, usize) {
        std::thread_local!(static CLOCK: core::cell::Cell<u32> = const { core::cell::Cell::new(0) });
        const MSS: usize = 1000;
        let mut s = socket_established_with_buffer_sizes(4 << 20, 64);
        s.set_congestion_control(CongestionControl::Cubic);
        s.remote_win_scale = Some(8);
        s.remote_win_len = 4 << 20;
        s.remote_has_sack = sack;
        s.set_tsval_generator(Some(|| CLOCK.with(|c| c.get())));
        // (with room for the timestamp)
        s.remote_mss = MSS + 12;
        let byte = |i: usize| (i * 7 / 3) as u8;
        let (mut wire, mut acks) = (std::collections::VecDeque::new(), std::collections::VecDeque::new());
        // When the line is free again (in the times that it takes for a segment), and the timestamp to echo
        let (mut free, mut echo, mut last) = (0i64, None, 0);
        let (mut given, mut sent, mut wasted, mut owed, mut owed_at) = (0, 0, 0, 0, 0);
        let mut tries = std::collections::HashMap::new();
        // What the receiver has: (from, to), the newest first
        let mut have: Vec<(usize, usize)> = vec![];
        for now in 0..600_000 {
            s.cx.set_now(Instant::from_millis(now));
            CLOCK.with(|c| c.set(now as u32));
            while given < total && s.can_send() {
                let more: Vec<u8> = (given..total.min(given + 65536)).map(byte).collect();
                given += s.send_slice(&more).unwrap();
            }
            while acks.front().map_or(false, |a: &(i64, usize, [Option<(u32, u32)>; 3], u32)| a.0 <= now) {
                let (_, to, ranges, tsecr) = acks.pop_front().unwrap();
                let ack = TcpRepr {
                    seq_number: REMOTE_SEQ + 1,
                    ack_number: Some(LOCAL_SEQ + 1 + to),
                    window_len: 16384,
                    sack_ranges: ranges,
                    timestamp: Some(TcpTimestampRepr::new(1, tsecr)),
                    ..SEND_TEMPL
                };
                send(&mut s, Instant::from_millis(now), &ack);
            }
            loop {
                let mut out = None;
                let TestSocket { socket, cx } = &mut s;
                socket.dispatch(cx, |_, (_, r)| {
                    out = Some((r.seq_number - (LOCAL_SEQ + 1), r.payload.to_vec()));
                    Ok::<_, ()>(())
                })
                .unwrap();
                let Some((at, data)) = out else { break };
                if data.is_empty() {
                    continue;
                }
                assert!(data.iter().enumerate().all(|(i, b)| *b == byte(at + i)));
                sent += 1;
                let n = tries.entry(at).or_insert(0);
                free = free.max(now * line.0);
                let full = free - now * line.0 >= line.1 && line.0 > 0;
                if let (Some(late), false) = (late(at / MSS, *n), full) {
                    free += 1;
                    let leaves = if line.0 > 0 { (free + line.0 - 1) / line.0 } else { now };
                    let then = leaves + rtt / 2 + late;
                    let i = wire.iter().take_while(|w: &&(i64, usize, usize, u32)| w.0 <= then).count();
                    wire.insert(i, (then, at, at + data.len(), now as u32));
                }
                *n += 1;
            }
            while wire.front().map_or(false, |w: &(i64, usize, usize, u32)| w.0 <= now) {
                let (_, from, to, stamp) = wire.pop_front().unwrap();
                let twice = have.iter().any(|h| h.0 <= from && to <= h.1);
                // (RFC 7323 4.3: the oldest that is not answered yet, and the last in order before a hole)
                if have.iter().find(|h| h.0 == 0).map_or(0, |h| h.1) >= from {
                    echo = echo.or(Some(stamp));
                }
                wasted += twice as usize;
                let (mut r, old) = ((from, to), have.len());
                have.retain(|h| {
                    let apart = h.1 < r.0 || r.1 < h.0;
                    if !apart {
                        r = (r.0.min(h.0), r.1.max(h.1));
                    }
                    apart
                });
                have.insert(0, r);
                let next = have.iter().find(|h| h.0 == 0).map_or(0, |h| h.1);
                owed += 1;
                owed_at = now;
                if twice || have.len() > 1 || have[0].0 > 0 || old > 1 || owed > 1 || next == total {
                    let mut ranges = [None; 3];
                    if sack {
                        let seq = |at: usize| (LOCAL_SEQ + 1 + at).0 as u32;
                        let block = (from, to);
                        let blocks = twice.then_some(&block).into_iter().chain(have.iter().filter(|h| h.0 != 0));
                        blocks.zip(ranges.iter_mut()).for_each(|(h, r)| *r = Some((seq(h.0), seq(h.1))));
                    }
                    acks.push_back((now + rtt - rtt / 2, next, ranges, echo.unwrap_or(last)));
                    last = echo.take().unwrap_or(last);
                    owed = 0;
                }
            }
            if owed > 0 && now >= owed_at + 40 {
                acks.push_back((now + rtt - rtt / 2, have.iter().find(|h| h.0 == 0).map_or(0, |h| h.1), [None; 3], echo.unwrap_or(last)));
                last = echo.take().unwrap_or(last);
                owed = 0;
            }
            if s.send_queue() == 0 && given == total {
                return (now, sent, wasted);
            }
        }
        panic!("not done in 600 s");
    }

    /// A peer that says anything in its ACKs and SACK blocks: nothing panics, and the socket sends only what it has
    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_sack_of_any_kind() {
        for seed in 0..if cfg!(debug_assertions) { 60 } else { 600 } {
            let mut x = 0x9e3779b97f4a7c15 ^ 0x2545f4914f6cdd1d_u64.wrapping_mul(seed);
            let mut random = move |n: usize| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 11) as usize % n
            };
            let mut s = socket_established_with_buffer_sizes(1 << 20, 64);
            s.remote_mss = 1000;
            s.remote_win_len = 1 << 20;
            s.remote_has_sack = true;
            s.set_congestion_control(CongestionControl::Cubic);
            s.send_slice(&[7; 1 << 20][..1 << (12 + random(9))]).unwrap();
            let (start, mut now, mut una) = (LOCAL_SEQ + 1, 0, LOCAL_SEQ + 1);
            for _ in 0..400 {
                s.cx.set_now(Instant::from_millis(now));
                let end = s.local_seq_no + s.tx_buffer.len();
                for _ in 0..200 {
                    let mut out = None;
                    let TestSocket { socket, cx } = &mut s;
                    let _ = socket.dispatch(cx, |_, (_, repr)| {
                        out = Some((repr.seq_number, repr.payload.len()));
                        // (sometimes the device takes nothing)
                        if random(20) == 0 { Err(()) } else { Ok(()) }
                    });
                    let Some((seq, n)) = out else { break };
                    assert!(seq >= s.local_seq_no && seq + n <= end || n == 0);
                }
                s.board.check(s.local_seq_no);
                now += [0, 1, 10, 50, 200, 3000][random(6)];
                let max = s.rtte.max_seq_sent.unwrap_or(start);
                una = una.max(s.local_seq_no);
                // Near what is out, now and then far from it
                let at = |r: usize, far: usize| if far == 0 { una + r * 7919 % (1 << 31) } else { una + r % (max - una + 3000) };
                let block = |a: usize, b: usize, f: usize| Some((at(a, f).0 as u32, (at(a, f) + b).0 as u32));
                let mut sack = [None; 3];
                for b in &mut sack {
                    if random(3) > 0 {
                        let long = [1, 1000, 1000, 3000, 40_000][random(5)];
                        *b = block(random(1 << 20) / 500 * 500, long, random(30));
                    }
                }
                let ack = match random(4) {
                    0 => una + random(max - una + 1),
                    1 => una + (max - una).min(random(3) * 1000),
                    _ => una,
                };
                let repr = TcpRepr {
                    seq_number: REMOTE_SEQ + 1,
                    ack_number: Some(ack),
                    window_len: [0, 500, 60_000, 60_000][random(4)],
                    sack_ranges: sack,
                    ..SEND_TEMPL
                };
                send(&mut s, Instant::from_millis(now), &repr);
                s.board.check(s.local_seq_no);
                let w = &s.cwnd;
                assert!(w.cwnd >= 1 && w.cwnd < 1 << 20, "{:?}", w);
            }
        }
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_far_receiver() {
        let took = |sack, lose: &dyn Fn(usize, usize) -> bool| {
            let (ms, sent, wasted) = far_receiver(4_000_000, 200, sack, lose);
            (ms, sent, wasted)
        };
        assert_eq!(took(false, &|_, _| false), (1800, 4000, 0));
        assert_eq!(took(true, &|_, _| false), (1800, 4000, 0));
        // A whole window is lost: as fast as after a timeout, not one segment for each round trip (61200 without SACK)
        assert_eq!(took(true, &|n, a| (300..600).contains(&n) && a == 0), (4800, 4300, 0));
        // Ten holes in two windows, one round trip each
        assert_eq!(took(true, &|n, a| (300..320).contains(&n) && n % 2 == 0 && a == 0), (5200, 4010, 0));
        // What went again is lost again, twice: no timeout
        assert_eq!(took(true, &|n, a| n == 300 && a < 2), (4200, 4002, 0));
        let (ms, sent, wasted) = took(true, &|n, a| n == 300 && a < 3);
        assert!(ms <= 4600 && (sent, wasted) == (4003, 0), "{} ms, {}, {}", ms, sent, wasted);
        // Only what was lost goes again, also when it is every 20th
        let (_, sent, wasted) = took(true, &|n, a| (n * 7919 + a * 104729) % 20 == 3);
        assert_eq!((sent, wasted), (4200, 0));
        // The last segments are lost: a probe after two round trips shows it, long before the timer would (320, 380 and
        // 420 ms with the timer only, 700 when the last is lost twice)
        assert_eq!(far_receiver(5000, 20, true, |n, a| n >= 2 && a == 0), (130, 8, 0));
        assert_eq!(far_receiver(100_000, 20, true, |n, a| n >= 98 && a == 0), (170, 102, 0));
        assert_eq!(far_receiver(100_000, 20, true, |n, a| n >= 90 && a == 0), (230, 110, 0));
        assert_eq!(far_receiver(5000, 20, true, |n, a| n == 4 && a < 2), (480, 7, 0));
        // Two segments past the hole: the recovery begins after a quarter of the round trip (1000 without SACK)
        assert_eq!(far_receiver(5000, 200, true, |n, a| n == 2 && a == 0), (450, 6, 0));
        // Nothing is lost, but some come late, after others: once that was seen, nothing goes again for it (38 and 13 s
        // when each of them was taken for a loss)
        let (ms, sent, _) = far_path(4_000_000, 100, true, |n, a| Some(if n % 50 == 49 && a == 0 { 10 } else { 0 }));
        assert!(ms < 1500 && sent <= 4001, "{} ms, {}", ms, sent);
        let (ms, sent, _) = far_path(4_000_000, 20, true, |n, a| Some(if n % 20 == 3 && a == 0 { 5 } else { 0 }));
        assert!(ms < 500 && sent <= 4001, "{} ms, {}", ms, sent);
        // And what is lost there is still found
        let (ms, sent, _) = far_path(400_000, 20, true, |n, a| if n % 100 == 77 && a == 0 { None } else { Some(if n % 20 == 3 && a == 0 { 5 } else { 0 }) });
        assert!(ms < 400 && sent < 430, "{} ms, {}", ms, sent);
        // A line of 80 Mbit/s, 40 ms away, with room for 400 segments (as much as is on its way): slow start ends before it
        // overflows (HyStart; without it 1938 go again, and 130 of them twice)
        let line = |per_ms, room| far_link(20_000_000, 40, true, (per_ms, room), |_, _| Some(0));
        let (ms, sent, wasted) = line(10, 400);
        assert!(ms < 2400 && sent < 20_100 && wasted == 0, "{} ms, {}, {}", ms, sent, wasted);
        // 16 Mbit/s (258 and 26 without)
        let (ms, sent, wasted) = line(2, 80);
        assert!(ms < 10_400 && sent < 20_050 && wasted == 0, "{} ms, {}, {}", ms, sent, wasted);
        // Too little room for what goes out at once
        let (ms, sent, _) = line(10, 100);
        assert!(ms < 2600 && sent < 20_300, "{} ms, {}", ms, sent);
        // More holes than we note: some goes again that the peer has
        let (ms, _, wasted) = took(true, &|n, a| (300..700).contains(&n) && n % 2 == 0 && a == 0);
        assert!(ms < 10_000 && wasted < 100, "{} ms, {}", ms, wasted);
        // After the timer: not what the peer has
        let (ms, sent, wasted) = far_receiver(400_000, 200, true, |n, a| (n < 9 || (20..25).contains(&n)) && a == 0);
        assert!(ms < 9000 && sent < 430 && wasted <= 2, "{} ms, {}, {}", ms, sent, wasted);
    }

    #[test]
    #[cfg(feature = "socket-tcp-cubic")]
    fn test_cwnd_grow_tx() {
        let mut s = socket_established_with_buffer_sizes(12, 64);
        s.remote_mss = 6;
        s.send_slice(b"aaaaaabbbbbb").unwrap();
        recv!(s, time 0, Ok(TcpRepr { payload: &b"aaaaaa"[..], ..seg(0) }));
        s.grow_tx(24);
        assert_eq!(s.send_capacity(), 24);
        s.send_slice(b"cccccc").unwrap();
        recv!(s, time 0, Ok(TcpRepr { payload: &b"bbbbbb"[..], ..seg(1) }));
        recv!(s, time 0, Ok(TcpRepr { payload: &b"cccccc"[..], ..seg(2) }));
        send!(s, time 10, ack(3));
        assert_eq!(s.send_queue(), 0);
    }

    // =========================================================================================//
    // Timestamp tests
    // =========================================================================================//

    #[test]
    fn test_tsval_established_connection() {
        let mut s = socket_established();
        s.set_tsval_generator(Some(|| 1));

        assert!(s.timestamp_enabled());

        // First roundtrip after establishing.
        s.send_slice(b"abcdef").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                timestamp: Some(TcpTimestampRepr::new(1, 0)),
                ..RECV_TEMPL
            }]
        );
        assert_eq!(s.tx_buffer.len(), 6);
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 6),
                timestamp: Some(TcpTimestampRepr::new(500, 1)),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.tx_buffer.len(), 0);
        // Second roundtrip.
        s.send_slice(b"foobar").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1 + 6,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"foobar"[..],
                timestamp: Some(TcpTimestampRepr::new(1, 500)),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1 + 6 + 6),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.tx_buffer.len(), 0);
    }

    #[test]
    fn test_tsval_disabled_in_remote_client() {
        let mut s = socket_listen();
        s.set_tsval_generator(Some(|| 1));
        assert!(s.timestamp_enabled());
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state(), State::SynReceived);
        assert_eq!(s.tuple, Some(TUPLE));
        assert!(!s.timestamp_enabled());
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state(), State::Established);
        assert_eq!(s.local_seq_no, LOCAL_SEQ + 1);
        assert_eq!(s.remote_seq_no, REMOTE_SEQ + 1);
    }

    #[test]
    fn test_tsval_disabled_in_local_server() {
        let mut s = socket_listen();
        // s.set_timestamp(false); // commented to alert if the default state changes
        assert!(!s.timestamp_enabled());
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: None,
                timestamp: Some(TcpTimestampRepr::new(500, 0)),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state(), State::SynReceived);
        assert_eq!(s.tuple, Some(TUPLE));
        assert!(!s.timestamp_enabled());
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: Some(REMOTE_SEQ + 1),
                max_seg_size: Some(BASE_MSS),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                seq_number: REMOTE_SEQ + 1,
                ack_number: Some(LOCAL_SEQ + 1),
                ..SEND_TEMPL
            }
        );
        assert_eq!(s.state(), State::Established);
        assert_eq!(s.local_seq_no, LOCAL_SEQ + 1);
        assert_eq!(s.remote_seq_no, REMOTE_SEQ + 1);
    }

    #[test]
    fn test_tsval_disabled_in_remote_server() {
        let mut s = socket();
        s.set_tsval_generator(Some(|| 1));
        assert!(s.timestamp_enabled());
        s.local_seq_no = LOCAL_SEQ;
        s.socket
            .connect(&mut s.cx, REMOTE_END, LOCAL_END.port)
            .unwrap();
        assert_eq!(s.tuple, Some(TUPLE));
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                timestamp: Some(TcpTimestampRepr::new(1, 0)),
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 1),
                max_seg_size: Some(BASE_MSS - 80),
                window_scale: Some(0),
                timestamp: None,
                ..SEND_TEMPL
            }
        );
        assert!(!s.timestamp_enabled());
        s.send_slice(b"abcdef").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                timestamp: None,
                ..RECV_TEMPL
            }]
        );
    }

    #[test]
    fn test_tsval_disabled_in_local_client() {
        let mut s = socket();
        // s.set_timestamp(false); // commented to alert if the default state changes
        assert!(!s.timestamp_enabled());
        s.local_seq_no = LOCAL_SEQ;
        s.socket
            .connect(&mut s.cx, REMOTE_END, LOCAL_END.port)
            .unwrap();
        assert_eq!(s.tuple, Some(TUPLE));
        recv!(
            s,
            [TcpRepr {
                control: TcpControl::Syn,
                seq_number: LOCAL_SEQ,
                ack_number: None,
                max_seg_size: Some(BASE_MSS),
                window_scale: Some(0),
                sack_permitted: true,
                ..RECV_TEMPL
            }]
        );
        send!(
            s,
            TcpRepr {
                control: TcpControl::Syn,
                seq_number: REMOTE_SEQ,
                ack_number: Some(LOCAL_SEQ + 1),
                max_seg_size: Some(BASE_MSS - 80),
                window_scale: Some(0),
                timestamp: Some(TcpTimestampRepr::new(500, 0)),
                ..SEND_TEMPL
            }
        );
        assert!(!s.timestamp_enabled());
        s.send_slice(b"abcdef").unwrap();
        recv!(
            s,
            [TcpRepr {
                seq_number: LOCAL_SEQ + 1,
                ack_number: Some(REMOTE_SEQ + 1),
                payload: &b"abcdef"[..],
                timestamp: None,
                ..RECV_TEMPL
            }]
        );
    }

    // =========================================================================================//
    // aios: buffers without storage until something is in them.
    // =========================================================================================//

    #[test]
    fn test_sized() {
        let mut s = socket_established();
        s.socket.rx_buffer = SocketBuffer::new(vec![]);
        s.socket.tx_buffer = SocketBuffer::new(vec![]);
        (s.socket.rx_cap, s.socket.tx_cap) = (20000, 10000);
        s.remote_win_len = 65535;
        assert_eq!((s.recv_capacity(), s.send_capacity(), s.aios_storage()), (20000, 10000, 0));
        assert_eq!(s.scaled_window(), 20000);
        assert!(s.can_send() && !s.can_recv());
        // After a hole: storage up to its end, and what arrived there stays when it grows
        let seg = |at: usize, payload: &'static [u8]| TcpRepr { seq_number: REMOTE_SEQ + 1 + at, ack_number: Some(LOCAL_SEQ + 1), payload, ..SEND_TEMPL };
        send(&mut s, Instant::from_millis(0), &seg(3, b"def"));
        assert_eq!(s.aios_storage(), 4096);
        s.aios_rest();
        assert_eq!(s.aios_storage(), 4096);
        send(&mut s, Instant::from_millis(0), &seg(9000, b"z"));
        assert_eq!(s.aios_storage(), 16384);
        send(&mut s, Instant::from_millis(0), &seg(0, b"abc"));
        assert_eq!(s.recv_queue(), 6);
        assert_eq!(s.scaled_window(), 19994);
        send(&mut s, Instant::from_millis(0), &seg(19999, b"y"));
        assert_eq!(s.aios_storage(), 20000);
        let mut b = [0; 8];
        assert_eq!(s.recv_slice(&mut b), Ok(6));
        assert_eq!(&b[..6], b"abcdef");
        // Sending: only up to the capacity
        assert_eq!(s.send_slice(&[1; 5000]), Ok(5000));
        assert_eq!(s.aios_storage(), 20000 + 8192);
        assert_eq!(s.send_slice(&[2; 9000]), Ok(5000));
        assert!(!s.can_send());
        assert_eq!(s.send_slice(&[3; 1]), Ok(0));
        assert_eq!(s.aios_storage(), 30000);
        // What is held stays, what is empty goes
        s.aios_rest();
        assert_eq!(s.aios_storage(), 30000);
        s.assembler = Assembler::new();
        s.aios_rest();
        assert_eq!((s.aios_storage(), s.send_queue()), (10000, 10000));
        assert_eq!(s.scaled_window(), 20000);
    }

    #[test]
    fn test_sized_without_memory() {
        let mut s = socket_established();
        s.socket.rx_buffer = SocketBuffer::new(vec![]);
        s.socket.tx_buffer = SocketBuffer::new(vec![]);
        (s.socket.rx_cap, s.socket.tx_cap) = (65536, 32768);
        let seg = |at: usize, payload: &'static [u8]| TcpRepr { seq_number: REMOTE_SEQ + 1 + at, ack_number: Some(LOCAL_SEQ + 1), payload, ..SEND_TEMPL };
        FULL.set(true);
        // The first page is always there; what does not fit is lost, and comes again
        send(&mut s, Instant::from_millis(0), &seg(0, &[1; 1000]));
        send(&mut s, Instant::from_millis(0), &seg(1000, &[2; 4000]));
        assert_eq!((s.recv_queue(), s.recv_capacity()), (1000, 65536));
        assert_eq!(s.send_slice(&[3; 5000]), Ok(4096));
        assert!(!s.can_send());
        assert_eq!(s.aios_storage(), 8192);
        FULL.set(false);
        send(&mut s, Instant::from_millis(0), &seg(1000, &[2; 4000]));
        assert_eq!(s.recv_queue(), 5000);
    }

    // =========================================================================================//
    // aios: receive buffer auto-tuning.
    // =========================================================================================//

    /// A peer that always fills the window we offered `rtt` ms ago, over a link of `rate` octets per ms.
    /// Returns the size of the receive buffer in the end.
    fn far_peer(s: &mut TestSocket, rtt: i64, rate: usize, rounds: usize) -> usize {
        let shift = s.remote_win_shift;
        let data = [7u8; 1460];
        let (mut sent, mut now) = (0usize, 1000);
        let mut edge = s.rx_window().min(65535);
        for _ in 0..rounds {
            let (start, mut room, mut next) = (now, 0, edge);
            while sent + 1460 <= edge {
                if room < 1460 {
                    now += 1;
                    room += rate;
                    continue;
                }
                room -= 1460;
                let seg = TcpRepr {
                    seq_number: REMOTE_SEQ + 1 + sent,
                    ack_number: Some(LOCAL_SEQ + 1),
                    payload: &data,
                    ..SEND_TEMPL
                };
                send(s, Instant::from_millis(now), &seg);
                sent += 1460;
                assert_eq!(s.recv_slice(&mut [0; 1460]), Ok(1460));
                if let Some(want) = s.rx_want() {
                    s.grow_rx(want);
                    assert_eq!(s.recv_capacity(), want);
                }
                let cx = &mut s.cx;
                cx.set_now(Instant::from_millis(now));
                s.socket
                    .dispatch(cx, |_, (_, r)| {
                        let ack = (r.ack_number.unwrap() - (REMOTE_SEQ + 1)) as usize;
                        next = next.max(ack + ((r.window_len as usize) << shift));
                        Ok::<_, ()>(())
                    })
                    .unwrap();
            }
            now = now.max(start + rtt);
            edge = next;
        }
        s.recv_capacity()
    }

    fn tuned(max: usize) -> TestSocket {
        let mut s = socket_established_with_buffer_sizes(64, 65536);
        s.state = State::Closed;
        s.set_rx_max(max);
        s.state = State::Established;
        s.remote_last_win = s.scaled_window();
        s
    }

    #[test]
    fn test_rx_tune_far_peer_gets_the_whole_buffer() {
        // 200 ms away, 125 MB/s: one window per round trip, so as much as we may.
        assert_eq!(far_peer(&mut tuned(8 << 20), 200, 125_000, 16), 8 << 20);
        // Without window scaling there is nothing to offer past 64 KiB.
        let mut s = tuned(8 << 20);
        s.remote_win_shift = 0;
        s.remote_last_win = s.scaled_window();
        assert_eq!(far_peer(&mut s, 200, 125_000, 16), 65536);
        // Not allowed to grow: as before.
        assert_eq!(far_peer(&mut tuned(65536), 200, 125_000, 16), 65536);
    }

    #[test]
    fn test_rx_tune_stops_where_the_link_is_full() {
        // 100 Mbit/s and 1 ms: 64 KiB are already more than the link holds.
        assert!(far_peer(&mut tuned(8 << 20), 1, 12_500, 400) <= 512 << 10);
        // 10 Mbit/s and 100 ms hold 125 KB: no more than a few times that.
        assert!(far_peer(&mut tuned(8 << 20), 100, 1_250, 40) <= 1 << 20);
    }

    #[test]
    fn test_grow_rx_keeps_what_came_after_a_hole() {
        let mut s = tuned(1 << 20);
        let bytes: Vec<u8> = (0..110_000u32).map(|i| (i * 7 / 3) as u8).collect();
        let seg = |s: &mut TestSocket, a: usize, b: usize| {
            let r = TcpRepr {
                seq_number: REMOTE_SEQ + 1 + a,
                ack_number: Some(LOCAL_SEQ + 1),
                payload: &bytes[a..b],
                ..SEND_TEMPL
            };
            send(s, Instant::from_millis(0), &r);
        };
        // Read a part first, so that the ring starts in the middle and what comes later wraps around.
        for a in (0..40_000).step_by(1000) {
            seg(&mut s, a, a + 1000);
        }
        let mut got = vec![0; 39_000];
        assert_eq!(s.recv_slice(&mut got), Ok(39_000));
        assert_eq!(got[..], bytes[..39_000]);
        seg(&mut s, 42_000, 45_000);
        seg(&mut s, 50_000, 60_000);
        s.grow_rx(1 << 20);
        assert_eq!((s.recv_capacity(), s.recv_queue()), (1 << 20, 1000));
        // Past the end of the storage: the storage grows, and what is in it moves
        let before = s.aios_storage();
        seg(&mut s, 105_000, 110_000);
        assert!(s.aios_storage() > before);
        seg(&mut s, 45_000, 50_000);
        seg(&mut s, 40_000, 42_000);
        let mut got = vec![0; 30_000];
        assert_eq!(s.recv_slice(&mut got), Ok(21_000));
        assert_eq!(got[..21_000], bytes[39_000..60_000]);
    }
}
