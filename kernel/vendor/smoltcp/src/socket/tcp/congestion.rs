//! aios: congestion control counted in segments, as Linux does it (net/ipv4/tcp_cong.c and tcp_output.c). The socket
//! keeps the window ([Window]: Linux's snd_cwnd, snd_ssthresh and snd_cwnd_cnt, and how much of it was used), and asks
//! the algorithm ([Controller]: Linux's tcp_congestion_ops) how to grow it and how far to cut it after a loss. Changing
//! the algorithm keeps the window (Linux's tcp_reinit_congestion_control).

use crate::time::Instant;
use crate::wire::TcpSeqNumber;

pub(super) mod no_control;

#[cfg(feature = "socket-tcp-cubic")]
pub(super) mod cubic;

#[cfg(feature = "socket-tcp-reno")]
pub(super) mod reno;

/// Linux's TCP_INIT_CWND (RFC 6928) and TCP_INFINITE_SSTHRESH
pub const INIT_CWND: u32 = 10;
pub const INFINITE_SSTHRESH: u32 = 0x7fff_ffff;

/// The congestion window and what goes with it (in segments)
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub(super) struct Window {
    /// Linux's snd_cwnd, snd_ssthresh and snd_cwnd_cnt (the ACKed segments toward the next one)
    pub cwnd: u32,
    pub ssthresh: u32,
    pub cnt: u32,
    /// Linux's is_cwnd_limited, max_packets_out and cwnd_usage_seq (tcp_cwnd_validate): whether the window was all
    /// used in this round trip, else the most that was out
    pub is_cwnd_limited: bool,
    pub max_packets_out: u32,
    pub usage_seq: Option<TcpSeqNumber>,
    /// Linux's snd_cwnd_used and snd_cwnd_stamp: the most that was out since the window was last all used, or last looked
    /// at, and when that was (ms)
    pub used: u32,
    pub stamp: Option<u64>,
    /// Linux's sacked_out for a peer without SACK (tcp_add_reno_sack): the duplicate ACKs, each a segment that left
    pub sacked_out: u32,
    /// In Linux's TCP_CA_Loss: sending again after the timer ran out
    pub loss: bool,
    /// Linux's prior_cwnd, prr_delivered and prr_out: the window before the cut, and what arrived and went out since.
    /// more: how many ACKs let one more out
    pub prior: u32,
    pub delivered: u32,
    pub more: u32,
    pub out: u32,
}

impl Window {
    pub fn new() -> Self {
        Window {
            cwnd: INIT_CWND,
            ssthresh: INFINITE_SSTHRESH,
            cnt: 0,
            is_cwnd_limited: false,
            max_packets_out: 0,
            usage_seq: None,
            used: 0,
            stamp: None,
            sacked_out: 0,
            loss: false,
            prior: 0,
            delivered: 0,
            more: 0,
            out: 0,
        }
    }

    /// Linux's tcp_in_slow_start
    pub fn in_slow_start(&self) -> bool {
        self.cwnd < self.ssthresh
    }

    /// Linux's tcp_is_cwnd_limited: the window was all used, or in slow start more than half of it (so that it grows
    /// to twice what was ACKed)
    pub fn is_limited(&self) -> bool {
        self.is_cwnd_limited || (self.in_slow_start() && self.cwnd < 2 * self.max_packets_out)
    }

    /// Linux's tcp_init_cwnd_reduction: a loss was found, and `ssthresh` is what the algorithm says. `spare`: segments
    /// that the window lets out and that did not go yet (Linux sends after each ACK, we after all that came)
    pub fn cut(&mut self, ssthresh: u32, spare: u32) {
        self.ssthresh = ssthresh;
        self.prior = self.cwnd;
        self.delivered = spare;
        self.more = 0;
        self.out = 0;
        self.cnt = 0;
        self.loss = false;
    }

    /// Linux's tcp_cwnd_reduction (PRR, RFC 6937): in the recovery the window goes down to ssthresh as `delivered`
    /// segments arrive, not at once, and what is lost in one piece does not go out again in one burst. `clean`: something
    /// new was acknowledged, and nothing more is lost.
    pub fn reduce(&mut self, in_flight: u32, delivered: u32, clean: bool) {
        if delivered == 0 || self.prior == 0 {
            return;
        }
        self.delivered += delivered;
        let go = if in_flight > self.ssthresh {
            let due = (self.ssthresh as u64 * self.delivered as u64).div_ceil(self.prior as u64) as u32;
            due.saturating_sub(self.out)
        } else {
            // (kept, not only for the ACK at hand: what several let out goes after the last of them)
            self.more += clean as u32;
            let go = (self.delivered + self.more).saturating_sub(self.out).max(delivered);
            go.min(self.ssthresh - in_flight)
        };
        // The first one goes at once
        self.cwnd = in_flight + go.max((self.out == 0) as u32);
    }

    /// Linux's tcp_slow_start: one segment more for each one ACKed, up to ssthresh. Returns the ACKed segments left.
    pub fn slow_start(&mut self, acked: u32) -> u32 {
        let cwnd = self.cwnd.saturating_add(acked).min(self.ssthresh).max(self.cwnd);
        let left = acked - (cwnd - self.cwnd);
        self.cwnd = cwnd;
        left
    }

    /// Linux's tcp_cong_avoid_ai: one segment more for each `w` ACKed
    pub fn cong_avoid_ai(&mut self, w: u32, acked: u32) {
        let w = w.max(1);
        if self.cnt >= w {
            self.cnt = 0;
            self.cwnd = self.cwnd.saturating_add(1);
        }
        self.cnt = self.cnt.saturating_add(acked);
        if self.cnt >= w {
            let delta = self.cnt / w;
            self.cnt -= delta * w;
            self.cwnd = self.cwnd.saturating_add(delta);
        }
    }

    /// Linux's tcp_current_ssthresh: at least 3/4 of the window (in a cut, the one before it)
    pub fn current_ssthresh(&self) -> u32 {
        self.ssthresh.max((self.cwnd >> 1) + (self.cwnd >> 2))
    }

    /// Linux's tcp_cwnd_restart (RFC 2861): nothing was sent for `idle`, longer than an RTO: halve the window for each
    /// RTO, down to the initial one
    pub fn restart(&mut self, idle: u64, rto: u64) {
        self.ssthresh = self.current_ssthresh();
        let restart = INIT_CWND.min(self.cwnd);
        let mut cwnd = self.cwnd;
        let mut delta = idle as i64;
        loop {
            delta -= rto.max(1) as i64;
            if delta <= 0 || cwnd <= restart {
                break;
            }
            cwnd >>= 1;
        }
        self.cwnd = cwnd.max(restart);
        self.used = 0;
        self.stamp = None;
    }

    /// The end of Linux's tcp_cwnd_validate, and tcp_cwnd_application_limited (RFC 2861): `packets_out` are out at `now`
    /// (ms). Not all of the window was used for an RTO: go half the way down to what was, as nobody knows whether the path
    /// still holds the rest. `open`: nothing is missing, and the application does not wait for room (Linux's TCP_CA_Open
    /// and SOCK_NOSPACE).
    pub fn starved(&mut self, packets_out: u32, now: u64, rto: u64, open: bool) {
        let since = *self.stamp.get_or_insert(now);
        if self.is_limited() {
            self.used = 0;
            self.stamp = Some(now);
            return;
        }
        self.used = self.used.max(packets_out);
        if now.saturating_sub(since) < rto {
            return;
        }
        if open {
            let used = self.used.max(INIT_CWND);
            if used < self.cwnd {
                self.ssthresh = self.current_ssthresh();
                self.cwnd = (self.cwnd + used) >> 1;
            }
            self.used = 0;
        }
        self.stamp = Some(now);
    }
}

/// What an ACK that acknowledged something new says (Linux's struct ack_sample and what cubictcp_acked reads from the
/// socket). Times are in microseconds.
#[derive(Debug, Clone, Copy)]
pub(super) struct Sample {
    /// The clock
    pub now: u64,
    /// The round trip of the segment that is timed (one in each round trip), measured to the microsecond
    pub rtt: Option<u32>,
    /// The round trip of what was acknowledged, as the peer's echo of our timestamp tells it (to the millisecond)
    pub echo: Option<u32>,
    /// The smoothed round trip
    pub srtt: u32,
    pub mss: u32,
    /// Linux's snd_una, with this ACK, and snd_nxt
    pub una: TcpSeqNumber,
    pub nxt: TcpSeqNumber,
}

/// An algorithm (Linux's tcp_congestion_ops). Times are in milliseconds (Linux's jiffies with HZ 1000).
#[allow(unused_variables)]
pub(super) trait Controller {
    /// Linux's ssthresh: the slow start threshold after a loss
    fn ssthresh(&mut self, w: &Window) -> u32 {
        (w.cwnd >> 1).max(2)
    }

    /// Linux's cong_avoid: `acked` segments were ACKed while the window was used (Linux's tcp_reno_cong_avoid)
    fn cong_avoid(&mut self, w: &mut Window, now: u64, acked: u32) {
        let mut acked = acked;
        if w.in_slow_start() {
            acked = w.slow_start(acked);
            if acked == 0 {
                return;
            }
        }
        let cwnd = w.cwnd;
        w.cong_avoid_ai(cwnd, acked);
    }

    /// Linux's pkts_acked
    fn acked(&mut self, w: &mut Window, s: &Sample) {}

    /// Linux's CA_EVENT_TX_START: data goes out with nothing in flight, `idle` ms after the last data
    fn tx_start(&mut self, now: u64, idle: u64) {}

    /// Linux's set_state(TCP_CA_Loss) and init: start again
    fn reset(&mut self) {}
}

#[derive(Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub(super) enum AnyController {
    None(no_control::NoControl),

    #[cfg(feature = "socket-tcp-reno")]
    Reno(reno::Reno),

    #[cfg(feature = "socket-tcp-cubic")]
    Cubic(cubic::Cubic),
}

impl AnyController {
    /// Create a new congestion controller.
    /// `AnyController::new()` selects the best congestion controller based on the features.
    ///
    /// - If `socket-tcp-cubic` feature is enabled, it will use `Cubic`.
    /// - If `socket-tcp-reno` feature is enabled, it will use `Reno`.
    /// - If both `socket-tcp-cubic` and `socket-tcp-reno` features are enabled, it will use `Cubic`.
    /// - If no congestion controller is available, it will use `NoControl`.
    ///
    /// Users can also select a congestion controller manually by [`super::Socket::set_congestion_control()`]
    /// method at run-time.
    #[allow(unreachable_code)]
    #[inline]
    pub fn new() -> Self {
        #[cfg(feature = "socket-tcp-cubic")]
        {
            return AnyController::Cubic(cubic::Cubic::new());
        }

        #[cfg(feature = "socket-tcp-reno")]
        {
            return AnyController::Reno(reno::Reno::new());
        }

        AnyController::None(no_control::NoControl)
    }

    /// aios: no window at all (`CongestionControl::None`)
    pub fn unlimited(&self) -> bool {
        matches!(self, AnyController::None(_))
    }

    #[inline]
    pub fn inner_mut(&mut self) -> &mut dyn Controller {
        match self {
            AnyController::None(n) => n,

            #[cfg(feature = "socket-tcp-reno")]
            AnyController::Reno(r) => r,

            #[cfg(feature = "socket-tcp-cubic")]
            AnyController::Cubic(c) => c,
        }
    }

    #[inline]
    pub fn inner(&self) -> &dyn Controller {
        match self {
            AnyController::None(n) => n,

            #[cfg(feature = "socket-tcp-reno")]
            AnyController::Reno(r) => r,

            #[cfg(feature = "socket-tcp-cubic")]
            AnyController::Cubic(c) => c,
        }
    }
}

/// Milliseconds, never 0 (0 is Linux's "no epoch")
pub(super) fn ms(now: Instant) -> u64 {
    (now.total_millis().max(0) as u64).max(1)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn slow_start_stops_at_ssthresh() {
        let mut w = Window::new();
        w.ssthresh = 14;
        assert_eq!(w.slow_start(3), 0);
        assert_eq!(w.cwnd, 13);
        assert_eq!(w.slow_start(3), 2);
        assert_eq!(w.cwnd, 14);
    }

    #[test]
    fn cong_avoid_ai() {
        let mut w = Window::new();
        for _ in 0..10 {
            w.cong_avoid_ai(10, 1);
        }
        assert_eq!((w.cwnd, w.cnt), (11, 0));
        w.cong_avoid_ai(11, 25);
        assert_eq!((w.cwnd, w.cnt), (13, 3));
    }

    #[test]
    fn prr() {
        let mut w = Window::new();
        w.cwnd = 100;
        w.cut(70, 0);
        assert_eq!((w.cwnd, w.prior, w.ssthresh), (100, 100, 70));
        // One goes at once, then 7 for 10 that arrive
        w.reduce(96, 1, false);
        assert_eq!(w.cwnd, 97);
        w.out = 1;
        for i in 0..10 {
            w.reduce(96 - i, 1, false);
            w.out += w.cwnd - (96 - i);
        }
        assert_eq!((w.delivered, w.out), (11, 8));
        // Much is lost: as many as arrive (one more if the hole is being filled), up to ssthresh
        w.out = w.delivered;
        w.reduce(20, 2, false);
        assert_eq!(w.cwnd, 22);
        w.out += 2;
        w.reduce(20, 2, true);
        assert_eq!(w.cwnd, 23);
        // Two ACKs before anything goes out
        w.reduce(18, 2, true);
        assert_eq!(w.cwnd, 18 + 6);
        w.reduce(69, 9, true);
        assert_eq!(w.cwnd, 70);
    }

    #[test]
    fn a_window_not_used() {
        let mut w = Window::new();
        (w.cwnd, w.ssthresh, w.max_packets_out) = (100, 50, 3);
        w.starved(3, 1000, 200, true);
        w.starved(20, 1100, 200, true);
        assert_eq!(w.cwnd, 100);
        // An RTO with at most 20 out
        w.starved(3, 1200, 200, true);
        assert_eq!((w.cwnd, w.ssthresh), (60, 75));
        // The next one with 3 out, which counts as the initial window
        w.starved(3, 1399, 200, true);
        assert_eq!(w.cwnd, 60);
        w.starved(3, 1400, 200, true);
        assert_eq!((w.cwnd, w.ssthresh), (35, 75));
        // The application waits for room
        w.starved(3, 1600, 200, false);
        assert_eq!(w.cwnd, 35);
        // All used: from here on again
        w.is_cwnd_limited = true;
        w.starved(35, 1750, 200, true);
        w.is_cwnd_limited = false;
        (w.ssthresh, w.max_packets_out) = (30, 3);
        w.starved(3, 1900, 200, true);
        assert_eq!(w.cwnd, 35);
    }

    #[test]
    fn restart_after_idle() {
        let mut w = Window::new();
        w.cwnd = 100;
        w.restart(1000, 300);
        // 3 RTOs: 100 -> 50 -> 25 -> 12
        assert_eq!(w.cwnd, 12);
        assert_eq!(w.ssthresh, INFINITE_SSTHRESH);
        let mut w = Window::new();
        w.cwnd = 40;
        w.ssthresh = 20;
        w.restart(10_000, 200);
        assert_eq!((w.cwnd, w.ssthresh), (10, 30));
    }
}
