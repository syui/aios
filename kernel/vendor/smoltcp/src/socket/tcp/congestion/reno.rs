//! aios: Linux's reno (net/ipv4/tcp_cong.c: tcp_reno_ssthresh and tcp_reno_cong_avoid, the defaults of [Controller]):
//! one segment more for each one ACKed up to ssthresh, then one more for a window ACKed; half the window after a loss.

use super::Controller;

#[derive(Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Reno;

impl Reno {
    pub fn new() -> Self {
        Reno
    }
}

impl Controller for Reno {}

#[cfg(test)]
mod test {
    use super::super::Window;
    use super::*;

    #[test]
    fn test_reno() {
        let mut r = Reno::new();
        let mut w = Window::new();
        // Slow start: twice as much each round trip
        r.cong_avoid(&mut w, 1, 10);
        assert_eq!(w.cwnd, 20);
        // A loss: half
        w.ssthresh = r.ssthresh(&w);
        w.cwnd = w.ssthresh;
        assert_eq!(w.cwnd, 10);
        // One more for a window ACKed
        r.cong_avoid(&mut w, 2, 10);
        assert_eq!(w.cwnd, 11);
        w.cwnd = 3;
        assert_eq!(r.ssthresh(&w), 2);
    }
}
