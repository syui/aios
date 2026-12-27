//! aios: Linux's CUBIC (net/ipv4/tcp_cubic.c, RFC 9438), in integers as Linux computes it, with HZ 1000. After a loss
//! the window grows back along a cubic curve: slowly near the window where the loss was (`last_max_cwnd`), fast away
//! from it; never slower than Reno would (TCP friendliness). HyStart ends slow start before the first loss: when the ACKs
//! of one round come for longer than half the round trip (as much is out as the path holds), or the round trip grows (a
//! queue builds up).

use super::{Controller, Sample, Window};
use crate::wire::TcpSeqNumber;

const BICTCP_BETA_SCALE: u32 = 1024;
/// BIC HZ: time is counted in 1/1024 s
const BICTCP_HZ: u32 = 10;
const HZ: u64 = 1000;
/// Linux's module parameters (the defaults): beta = 717/1024, C = 41/1024 * 10
const BETA: u32 = 717;
const BIC_SCALE: u64 = 41;
/// Linux's cubictcp_register
const BETA_SCALE: u32 = 8 * (BICTCP_BETA_SCALE + BETA) / 3 / (BICTCP_BETA_SCALE - BETA);
const CUBE_RTT_SCALE: u64 = BIC_SCALE * 10;
/// HyStart: from this window on; the ACKs of a train come at most this far apart (µs); as many samples of a round trip in
/// each round; and how much longer the round trip may get, an eighth of it but within these (µs)
const HYSTART_LOW_WINDOW: u32 = 16;
const HYSTART_ACK_DELTA: u64 = 2000;
const HYSTART_MIN_SAMPLES: u8 = 8;
const HYSTART_DELAY_MIN: u32 = 4000;
const HYSTART_DELAY_MAX: u32 = 16000;
/// Linux's sk_gso_max_size
const GSO_MAX_SIZE: u64 = 65536;
const CUBE_FACTOR: u64 = (1u64 << (10 + 3 * BICTCP_HZ)) / CUBE_RTT_SCALE;

/// Linux's struct bictcp
#[derive(Debug, Default)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Cubic {
    /// Increase cwnd by 1 after this many ACKed segments
    cnt: u32,
    /// The window before the last loss
    last_max_cwnd: u32,
    /// The window and the time (ms) when cnt was last computed
    last_cwnd: u32,
    last_time: u64,
    /// The top of the curve, and the time to reach it (1/1024 s)
    bic_origin_point: u32,
    bic_k: u32,
    /// The least RTT (µs)
    delay_min: u32,
    /// When this curve began (ms; 0: not yet)
    epoch_start: u64,
    /// ACKed segments, and the window Reno would have
    ack_cnt: u32,
    tcp_cwnd: u32,
    /// HyStart: when this round began and its last ACK came (µs), where it ends, the least RTT in it (µs) of how many
    /// samples, and whether slow start should end
    round_start: u64,
    last_ack: u64,
    end_seq: Option<TcpSeqNumber>,
    curr_rtt: u32,
    sample_cnt: u8,
    found: bool,
}

impl Cubic {
    pub fn new() -> Cubic {
        Cubic::default()
    }

    /// Linux's bictcp_update
    fn update(&mut self, cwnd: u32, acked: u32, now: u64) {
        self.ack_cnt = self.ack_cnt.wrapping_add(acked);

        if self.last_cwnd == cwnd && now.wrapping_sub(self.last_time) <= HZ / 32 {
            return;
        }

        // The cubic function can update cnt at most once a jiffy; a cut sets epoch_start to 0, which computes it again.
        if !(self.epoch_start != 0 && now == self.last_time) {
            self.last_cwnd = cwnd;
            self.last_time = now;

            if self.epoch_start == 0 {
                self.epoch_start = now;
                self.ack_cnt = acked;
                self.tcp_cwnd = cwnd;

                if self.last_max_cwnd <= cwnd {
                    self.bic_k = 0;
                    self.bic_origin_point = cwnd;
                } else {
                    // (wmax - cwnd) * (srtt>>3 / HZ) / c * 2^(3*bictcp_HZ)
                    self.bic_k = cubic_root(CUBE_FACTOR * (self.last_max_cwnd - cwnd) as u64);
                    self.bic_origin_point = self.last_max_cwnd;
                }
            }

            // c/rtt * (t - K)^3, t in 1/1024 s
            let mut t = now.wrapping_sub(self.epoch_start) as u32 as u64;
            t += self.delay_min.div_ceil(1000) as u64;
            t <<= BICTCP_HZ;
            t /= HZ;

            let k = self.bic_k as u64;
            let offs = if t < k { k - t } else { t - k };
            let delta = (CUBE_RTT_SCALE.wrapping_mul(offs).wrapping_mul(offs).wrapping_mul(offs) >> (10 + 3 * BICTCP_HZ)) as u32;
            let bic_target = if t < k {
                self.bic_origin_point.wrapping_sub(delta)
            } else {
                self.bic_origin_point.wrapping_add(delta)
            };

            self.cnt = if bic_target > cwnd {
                cwnd / (bic_target - cwnd)
            } else {
                // a very small increment
                100u32.wrapping_mul(cwnd)
            };

            // The first curve may be too slow while the bandwidth is not known: 5% each RTT.
            if self.last_max_cwnd == 0 && self.cnt > 20 {
                self.cnt = 20;
            }
        }

        // TCP friendliness: not slower than Reno
        let delta = cwnd.wrapping_mul(BETA_SCALE) >> 3;
        if delta > 0 {
            while self.ack_cnt > delta {
                self.ack_cnt -= delta;
                self.tcp_cwnd = self.tcp_cwnd.wrapping_add(1);
            }
        }
        if self.tcp_cwnd > cwnd {
            let max_cnt = cwnd / (self.tcp_cwnd - cwnd);
            if self.cnt > max_cnt {
                self.cnt = max_cnt;
            }
        }

        // At most 1 segment for 2 ACKed: 1.5 times each RTT
        self.cnt = self.cnt.max(2);
    }

    /// Linux's hystart_update
    fn hystart(&mut self, w: &mut Window, s: &Sample) {
        if self.end_seq.map_or(true, |e| s.una > e) {
            self.round_start = s.now;
            self.last_ack = s.now;
            self.end_seq = Some(s.nxt);
            self.curr_rtt = u32::MAX;
            self.sample_cnt = 0;
        }
        if w.cwnd < HYSTART_LOW_WINDOW {
            return;
        }
        // The train of ACKs
        if s.now.wrapping_sub(self.last_ack) <= HYSTART_ACK_DELTA {
            self.last_ack = s.now;
            // Linux's hystart_ack_delay: the segments and ACKs may come in lumps (the rate is what Linux would pace at,
            // twice the window in each round trip)
            let rate = (2 * s.mss as u64 * w.cwnd as u64 * 1_000_000 / s.srtt.max(1) as u64).max(1);
            let lump = (GSO_MAX_SIZE * 4 * 1_000_000 / rate).min(1000);
            // (half: nothing is paced here)
            if s.now.wrapping_sub(self.round_start) > (self.delay_min as u64 + lump) / 2 {
                self.found = true;
            }
        }
        // The round trip grows
        if let Some(delay) = s.rtt.or(s.echo) {
            self.curr_rtt = self.curr_rtt.min(delay);
            if self.sample_cnt < HYSTART_MIN_SAMPLES {
                self.sample_cnt += 1;
            } else if self.curr_rtt > self.delay_min + (self.delay_min >> 3).clamp(HYSTART_DELAY_MIN, HYSTART_DELAY_MAX) {
                self.found = true;
            }
        }
        if self.found {
            w.ssthresh = w.cwnd;
        }
    }
}

/// Linux's cubic_root: a table, then one Newton-Raphson step
fn cubic_root(a: u64) -> u32 {
    // cbrt(x) MSB values for x MSB values in [0..63]: v = cbrt(x << 18) - 1, cbrt(x) = (v[x] + 10) >> 6
    const V: [u8; 64] = [
        0, 54, 54, 54, 118, 118, 118, 118, 123, 129, 134, 138, 143, 147, 151, 156, 157, 161, 164, 168, 170, 173, 176,
        179, 181, 185, 187, 190, 192, 194, 197, 199, 200, 202, 204, 206, 209, 211, 213, 215, 217, 219, 221, 222, 224,
        225, 227, 229, 231, 232, 234, 236, 237, 239, 240, 242, 244, 245, 246, 248, 250, 251, 252, 254,
    ];
    let b = 64 - a.leading_zeros();
    if b < 7 {
        return (V[a as usize] as u32 + 35) >> 6;
    }
    let b = ((b * 84) >> 8) - 1;
    let shift = (a >> (b * 3)) as usize;
    let mut x = ((V[shift] as u32 + 10) << b) >> 6;
    // x = (2x + a/x^2) / 3
    x = 2 * x + (a / (x as u64 * (x as u64 - 1))) as u32;
    ((x as u64 * 341) >> 10) as u32
}

impl Controller for Cubic {
    /// Linux's cubictcp_recalc_ssthresh, with fast convergence
    fn ssthresh(&mut self, w: &Window) -> u32 {
        self.epoch_start = 0;
        self.last_max_cwnd = if w.cwnd < self.last_max_cwnd {
            ((w.cwnd as u64 * (BICTCP_BETA_SCALE + BETA) as u64) / (2 * BICTCP_BETA_SCALE) as u64) as u32
        } else {
            w.cwnd
        };
        ((w.cwnd as u64 * BETA as u64 / BICTCP_BETA_SCALE as u64) as u32).max(2)
    }

    /// Linux's cubictcp_cong_avoid
    fn cong_avoid(&mut self, w: &mut Window, now: u64, acked: u32) {
        let mut acked = acked;
        if w.in_slow_start() {
            acked = w.slow_start(acked);
            if acked == 0 {
                return;
            }
        }
        self.update(w.cwnd, acked, now);
        let cnt = self.cnt;
        w.cong_avoid_ai(cnt, acked);
    }

    /// Linux's cubictcp_acked
    fn acked(&mut self, w: &mut Window, s: &Sample) {
        // Not right after a cut
        if self.epoch_start != 0 && (s.now / 1000).wrapping_sub(self.epoch_start) < HZ {
            return;
        }
        if let Some(delay) = s.rtt.map(|r| r.max(1)) {
            if self.delay_min == 0 || self.delay_min > delay {
                self.delay_min = delay;
            }
        }
        if !self.found && w.in_slow_start() && self.delay_min != 0 {
            self.hystart(w, s);
        }
    }

    /// Linux's cubictcp_cwnd_event_tx_start: idle for a while: move the curve on, so that the window does not jump
    fn tx_start(&mut self, now: u64, idle: u64) {
        if self.epoch_start != 0 && idle > 0 {
            self.epoch_start += idle;
            if self.epoch_start > now {
                self.epoch_start = now;
            }
        }
    }

    /// Linux's bictcp_reset (cubictcp_init and TCP_CA_Loss)
    fn reset(&mut self) {
        *self = Cubic::default();
    }
}

#[cfg(test)]
mod test {
    use super::super::INFINITE_SSTHRESH;
    use super::*;

    #[test]
    fn constants() {
        assert_eq!(BETA_SCALE, 15);
        assert_eq!(CUBE_RTT_SCALE, 410);
        assert_eq!(CUBE_FACTOR, 2681735677);
    }

    #[test]
    fn test_cubic_root() {
        for a in [0u64, 1, 7, 8, 63, 64, 1000, 27_000_000, 1 << 40, 123_456_789_012] {
            let x = cubic_root(a) as f64;
            let want = (a as f64).cbrt();
            assert!((x - want).abs() <= want * 0.02 + 1.0, "cbrt({a}) = {x}, not {want}");
        }
    }

    fn sample(now: u64, rtt: Option<u32>, una: i32, nxt: i32) -> Sample {
        Sample { now, rtt, echo: None, srtt: 100_000, mss: 1000, una: TcpSeqNumber(una), nxt: TcpSeqNumber(nxt) }
    }

    #[test]
    fn hystart_sees_a_long_train() {
        // 100 ms away, 40 segments out: an ACK each ms, from 1 s on
        let (mut c, mut w) = (Cubic::new(), Window::new());
        c.acked(&mut w, &sample(900_000, Some(100_000), 0, 1));
        w.cwnd = 40;
        let end = |c: &mut Cubic, w: &mut Window, n: u64, gap: u64| {
            for i in 0..n {
                c.acked(w, &sample(1_000_000 + i * gap, None, 2 + i as i32, 1000));
                if c.found {
                    return Some(i * gap);
                }
            }
            None
        };
        assert_eq!(end(&mut c, &mut w, 40, 1000), None);
        // 60 of them take more than half the round trip (and half of the 1 ms for lumps): slow start is over
        let (mut c, mut w) = (Cubic::new(), Window::new());
        c.acked(&mut w, &sample(900_000, Some(100_000), 0, 1));
        w.cwnd = 60;
        assert_eq!(end(&mut c, &mut w, 60, 1000), Some(51_000));
        assert_eq!((w.ssthresh, w.in_slow_start()), (60, false));
        // Not a train: more than 2 ms apart
        let (mut c, mut w) = (Cubic::new(), Window::new());
        c.acked(&mut w, &sample(900_000, Some(100_000), 0, 1));
        w.cwnd = 60;
        assert_eq!(end(&mut c, &mut w, 60, 3000), None);
    }

    #[test]
    fn hystart_sees_a_queue() {
        let (mut c, mut w) = (Cubic::new(), Window::new());
        c.acked(&mut w, &sample(900_000, Some(40_000), 0, 1));
        w.cwnd = 30;
        // All of a round come at once: 5 ms later than the first round trip is fine, 6 not (an eighth of 40 ms), and it
        // takes 8 samples
        let round = |c: &mut Cubic, w: &mut Window, at: u64, una: i32, echo: u32| {
            for i in 0..9 {
                c.acked(w, &Sample { echo: Some(echo), ..sample(at, None, una + i, una + 9) });
                assert!(!c.found || i == 8);
            }
        };
        round(&mut c, &mut w, 1_000_000, 2, 45_000);
        assert!(!c.found && w.in_slow_start());
        round(&mut c, &mut w, 1_050_000, 12, 46_000);
        assert!(c.found && w.ssthresh == 30);
        // A small window goes on
        let (mut c, mut w) = (Cubic::new(), Window::new());
        c.acked(&mut w, &sample(900_000, Some(40_000), 0, 1));
        w.cwnd = 15;
        round(&mut c, &mut w, 1_000_000, 2, 90_000);
        assert!(!c.found);
    }

    #[test]
    fn slow_start_then_cut() {
        let mut c = Cubic::new();
        let mut w = Window::new();
        c.acked(&mut w, &sample(1_000, Some(100_000), 1, 2));
        c.cong_avoid(&mut w, 100, 10);
        assert_eq!(w.cwnd, 20);
        // A loss at 100 segments: 70, and the curve aims back at 100
        w.cwnd = 100;
        w.ssthresh = c.ssthresh(&w);
        assert_eq!(w.ssthresh, 70);
        assert_eq!(c.last_max_cwnd, 100);
        // A second loss below the first: fast convergence
        w.cwnd = 80;
        c.ssthresh(&w);
        assert_eq!(c.last_max_cwnd, 80 * 1741 / 2048);
    }

    #[test]
    fn grows_back_along_the_curve() {
        let mut c = Cubic::new();
        let mut w = Window::new();
        c.acked(&mut w, &sample(1_000, Some(100_000), 1, 2));
        w.cwnd = 100;
        w.ssthresh = c.ssthresh(&w);
        w.cwnd = w.ssthresh;
        // A window of ACKs every 100 ms
        let mut now = 1000;
        let mut at = Vec::new();
        for _ in 0..100 {
            let n = w.cwnd;
            for _ in 0..n {
                c.cong_avoid(&mut w, now, 1);
            }
            at.push(w.cwnd);
            now += 100;
        }
        // Fast at first, then flat around 100 (K = cbrt(30 / 0.4) = 4.2 s: the curve is within 2 segments of it from
        // 2.6 s to 5.8 s), then faster again
        assert!(at[4] >= 80, "{:?}", at);
        let near = at.iter().position(|&x| x >= 99).unwrap();
        assert!((20..=35).contains(&near), "{:?}", at);
        assert!(at[near + 20] <= 102, "{:?}", at);
        assert!(*at.last().unwrap() > 150, "{:?}", at);
        assert!(w.ssthresh < INFINITE_SSTHRESH);
    }
}
