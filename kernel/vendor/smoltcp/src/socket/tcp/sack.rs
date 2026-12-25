//! aios: what the peer says it has past a hole (SACK, RFC 2018), and what that says is lost. As RFC 6675 and Linux's
//! tcp_input.c do it, but in octets and ranges: the socket keeps one buffer, not a queue of segments.

use crate::wire::TcpSeqNumber;
use alloc::vec::Vec;

/// The most ranges kept, so that no peer makes an ACK cost much: every function here goes over them once. Past it a new
/// one is not noted: it is sent again, no harm but the octets.
const MAX: usize = 64;

/// Linux's tcp_reordering: this many segments past a hole say that it is a loss, not a segment that comes late
const REORDERING: usize = 3;

#[derive(Debug, Default)]
pub(super) struct Board {
    /// What the peer has: in order, apart, all above what it acknowledged
    has: Vec<(TcpSeqNumber, TcpSeqNumber)>,
    /// What went out again and has not been seen: in order, apart, with the highest sequence number sent until then
    again: Vec<(TcpSeqNumber, TcpSeqNumber, TcpSeqNumber)>,
}

fn len(r: &(TcpSeqNumber, TcpSeqNumber)) -> usize {
    r.1 - r.0
}

impl Board {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.has.is_empty()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Octets the peer has past the first hole
    pub fn total(&self) -> usize {
        self.has.iter().map(len).sum()
    }

    /// Octets that went out again and have not been seen
    pub fn again(&self) -> usize {
        self.again.iter().map(|g| g.1 - g.0).sum()
    }

    /// An ACK up to `una` with these blocks came; `max` is the highest sequence number sent
    pub fn update(&mut self, una: TcpSeqNumber, max: TcpSeqNumber, blocks: &[Option<(u32, u32)>]) {
        // The peer acknowledged up to the middle of what it said it has: it dropped that (RFC 2018 8, Linux's
        // tcp_check_sack_reneging). Nothing it said counts.
        if self.has.iter().any(|r| r.0 <= una && una < r.1) {
            self.clear();
        }
        self.has.retain(|r| r.1 > una);
        for &(a, b) in blocks.iter().flatten() {
            let (a, b) = (TcpSeqNumber(a as i32), TcpSeqNumber(b as i32));
            // Only what was sent and not acknowledged (below it is a D-SACK)
            if una < a && a < b && b <= max {
                self.add(a, b);
            }
        }
        // What was sent again arrived, in whole or up to somewhere
        let mut has = self.has.iter().peekable();
        self.again.retain_mut(|g| {
            g.0 = g.0.max(una);
            while has.next_if(|r| r.1 < g.1).is_some() {}
            g.0 < g.1 && !has.peek().map_or(false, |r| r.0 <= g.0)
        });
        if self.has.is_empty() && self.again.is_empty() {
            self.clear();
        }
    }

    fn add(&mut self, mut a: TcpSeqNumber, mut b: TcpSeqNumber) {
        let from = self.has.iter().take_while(|r| r.1 < a).count();
        let to = from + self.has[from..].iter().take_while(|r| r.0 <= b).count();
        if from < to {
            a = a.min(self.has[from].0);
            b = b.max(self.has[to - 1].1);
            self.has[from] = (a, b);
            self.has.drain(from + 1..to);
        } else if self.has.len() < MAX && self.has.try_reserve(1).is_ok() {
            self.has.insert(from, (a, b));
        }
    }

    /// Octets the peer has between `from` and `to`
    pub fn between(&self, from: TcpSeqNumber, to: TcpSeqNumber) -> usize {
        self.has.iter().map(|r| (r.0.max(from), r.1.min(to))).filter(|r| r.0 < r.1).map(|r| len(&r)).sum()
    }

    /// If the peer has what is at `seq`: where that ends
    pub fn end_of(&self, seq: TcpSeqNumber) -> Option<TcpSeqNumber> {
        self.has.iter().find(|r| r.0 <= seq && seq < r.1).map(|r| r.1)
    }

    /// Where the next octet after `seq` is that the peer has
    pub fn next(&self, seq: TcpSeqNumber) -> Option<TcpSeqNumber> {
        self.has.iter().find(|r| r.0 > seq).map(|r| r.0)
    }

    /// Below this, what the peer does not have is lost (RFC 6675's IsLost: the peer has 3 segments or 3 ranges past it).
    /// `late`: there was time enough for what comes late (Linux's RACK), so any is enough.
    fn edge(&self, mss: usize, late: bool) -> Option<TcpSeqNumber> {
        let (mut octets, mut ranges) = (0, 0);
        self.has.iter().rev().find_map(|r| {
            octets += len(r);
            ranges += 1;
            (late || ranges >= REORDERING || octets > (REORDERING - 1) * mss).then_some(r.0)
        })
    }

    /// Something is lost that was not sent again yet: the first such range
    pub fn hole(&self, una: TcpSeqNumber, mss: usize, late: bool) -> Option<(TcpSeqNumber, TcpSeqNumber)> {
        self.holes(una, mss, late).next()
    }

    /// How many octets are lost and were not sent again
    pub fn lost(&self, una: TcpSeqNumber, mss: usize, late: bool) -> usize {
        self.holes(una, mss, late).map(|h| len(&h)).sum()
    }

    fn holes(&self, una: TcpSeqNumber, mss: usize, late: bool) -> impl Iterator<Item = (TcpSeqNumber, TcpSeqNumber)> + '_ {
        let edge = self.edge(mss, late).unwrap_or(una);
        let (mut has, mut again) = (self.has.iter().peekable(), self.again.iter().peekable());
        let mut at = una;
        core::iter::from_fn(move || loop {
            if at >= edge {
                return None;
            }
            // Past what the peer has and what is on its way again, whichever comes first
            let first = match (has.peek(), again.peek()) {
                (Some(h), Some(g)) if g.0 < h.0 => again.next().map(|g| (g.0, g.1)),
                (Some(_), _) => has.next().copied(),
                (None, _) => again.next().map(|g| (g.0, g.1)),
            };
            let (from, to) = first.unwrap_or((edge, edge));
            let start = at;
            at = at.max(to);
            if from > start {
                return Some((start, from.min(edge)));
            }
        })
    }

    /// `from` to `to` went out again, when `max` was the highest sequence number sent
    pub fn sent_again(&mut self, from: TcpSeqNumber, to: TcpSeqNumber, max: TcpSeqNumber) {
        let i = self.again.iter().take_while(|g| g.0 < from).count();
        let full = self.again.len() >= 2 * MAX || self.again.try_reserve(1).is_err();
        if let Some(g) = i.checked_sub(1).map(|i| &mut self.again[i]) {
            // (full: what is between them has to wait for the timer)
            if g.1 == from && g.2 == max || full {
                (g.1, g.2) = (g.1.max(to), max);
                return;
            }
        }
        if !full {
            self.again.insert(i, (from, to, max));
        }
    }

    /// What went out again is lost once more if the peer has 3 segments that were sent after it (Linux's
    /// tcp_mark_lost_retrans and RACK)
    pub fn lost_again(&mut self, mss: usize) {
        // Where the last 2 segments that the peer has begin
        let mut left = (REORDERING - 1) * mss;
        let two = self.has.iter().rev().find_map(|r| {
            let n = len(r);
            let found = (n > left).then(|| r.1 - left);
            left = left.saturating_sub(n);
            found
        });
        if let Some(two) = two {
            self.again.retain(|g| g.2 >= two);
        }
    }

    /// Both tables are in order, apart, short, and above what the peer acknowledged
    #[cfg(test)]
    pub fn check(&self, una: TcpSeqNumber) {
        assert!(self.has.len() <= MAX && self.again.len() <= 2 * MAX, "{:?}", self);
        assert!(self.has.iter().all(|r| una < r.0 && r.0 < r.1), "{:?} {:?}", una, self);
        assert!(self.has.windows(2).all(|w| w[0].1 < w[1].0), "{:?}", self);
        assert!(self.again.iter().all(|g| una <= g.0 && g.0 < g.1), "{:?} {:?}", una, self);
        assert!(self.again.windows(2).all(|w| w[0].1 <= w[1].0), "{:?}", self);
    }

    /// The timer ran out: everything that the peer does not have is lost
    pub fn all_lost(&mut self) {
        self.again = Vec::new();
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::vec;

    fn s(n: i32) -> TcpSeqNumber {
        // Around the wrap
        TcpSeqNumber(i32::MAX - 50) + n as usize
    }

    fn block(a: i32, b: i32) -> Option<(u32, u32)> {
        Some((s(a).0 as u32, s(b).0 as u32))
    }

    fn holes(b: &Board, una: i32, late: bool) -> Vec<(usize, usize)> {
        b.holes(s(una), 10, late).map(|h| (h.0 - s(0), h.1 - s(0))).collect()
    }

    #[test]
    fn ranges_merge() {
        let mut b = Board::new();
        b.update(s(0), s(200), &[block(20, 30), None, None]);
        b.update(s(0), s(200), &[block(50, 60), block(20, 30), None]);
        assert_eq!((b.total(), b.between(s(25), s(55))), (20, 10));
        b.update(s(0), s(200), &[block(30, 50), None, None]);
        assert_eq!(b.has, vec![(s(20), s(60))]);
        assert_eq!((b.end_of(s(20)), b.end_of(s(60)), b.next(s(0))), (Some(s(60)), None, Some(s(20))));
        // Not sent, acknowledged already, turned around: not noted
        b.update(s(0), s(200), &[block(190, 201), block(0, 10), block(90, 80)]);
        assert_eq!(b.total(), 40);
        b.update(s(60), s(200), &[None, None, None]);
        assert!(b.is_empty());
    }

    #[test]
    fn a_peer_that_drops_what_it_had() {
        let mut b = Board::new();
        b.update(s(0), s(200), &[block(20, 60), block(80, 90), None]);
        b.update(s(20), s(200), &[None, None, None]);
        assert!(b.is_empty());
        // Past the first range, into the second
        b.update(s(0), s(200), &[block(20, 60), block(80, 90), None]);
        b.update(s(85), s(200), &[None, None, None]);
        assert!(b.is_empty());
    }

    #[test]
    fn what_is_lost() {
        let mut b = Board::new();
        b.update(s(0), s(200), &[block(10, 20), None, None]);
        assert_eq!((holes(&b, 0, false), holes(&b, 0, true)), (vec![], vec![(0, 10)]));
        b.update(s(0), s(200), &[block(10, 30), None, None]);
        assert_eq!(holes(&b, 0, false), vec![]);
        b.update(s(0), s(200), &[block(10, 40), None, None]);
        assert_eq!(holes(&b, 0, false), vec![(0, 10)]);
        // Only below what has 3 segments past it
        b.update(s(0), s(200), &[block(60, 70), block(90, 100), None]);
        assert_eq!((holes(&b, 0, false), b.lost(s(0), 10, false)), (vec![(0, 10)], 10));
        b.update(s(0), s(200), &[block(90, 110), None, None]);
        assert_eq!(holes(&b, 0, false), vec![(0, 10), (40, 60)]);
        assert_eq!(holes(&b, 0, true), vec![(0, 10), (40, 60), (70, 90)]);
    }

    #[test]
    fn what_went_again() {
        let mut b = Board::new();
        b.update(s(0), s(200), &[block(30, 40), block(60, 100), None]);
        assert_eq!(holes(&b, 0, false), vec![(0, 30), (40, 60)]);
        b.sent_again(s(0), s(10), s(200));
        assert_eq!(holes(&b, 0, false), vec![(10, 30), (40, 60)]);
        b.sent_again(s(10), s(20), s(200));
        assert_eq!(b.again.len(), 1);
        b.sent_again(s(20), s(30), s(210));
        b.sent_again(s(40), s(50), s(210));
        assert_eq!(holes(&b, 0, false), vec![(50, 60)]);
        // The first 15 and the last arrived
        b.update(s(15), s(230), &[block(40, 50), None, None]);
        assert_eq!(b.again, vec![(s(15), s(20), s(200)), (s(20), s(30), s(210))]);
        // 3 segments that were sent after the first copy
        b.update(s(15), s(230), &[block(190, 230), None, None]);
        b.lost_again(10);
        assert_eq!(holes(&b, 15, false), vec![(15, 20), (50, 60), (100, 190)]);
        b.all_lost();
        assert_eq!(b.hole(s(15), 10, false), Some((s(15), s(30))));
    }

    #[test]
    fn a_peer_that_says_too_much() {
        let mut b = Board::new();
        for i in 0..200 {
            b.update(s(0), s(1000), &[block(4 * i + 2, 4 * i + 4), None, None]);
        }
        assert_eq!(b.has.len(), MAX);
        b.update(s(0), s(1000), &[block(1, 900), None, None]);
        assert_eq!(b.has, vec![(s(1), s(900))]);
    }
}
