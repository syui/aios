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
    /// Linux's sacked_out for a peer without SACK (tcp_add_reno_sack): the duplicate ACKs, each a segment that left
    pub sacked_out: u32,
    /// In Linux's TCP_CA_Loss: sending again after the timer ran out
    pub loss: bool,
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
            sacked_out: 0,
            loss: false,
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
    }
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

    /// Linux's pkts_acked: an RTT sample (ms)
    fn acked(&mut self, w: &Window, now: u64, rtt: u32) {}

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
