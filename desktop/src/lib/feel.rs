// 手ごたえ: 窓の絵の、どこが変わったか。AI (aish-desk) が押したり打ったりしたあと、画面を撮らなくても、効いたのか、どこを見れば
// よいのかがわかるように (口は hand.rs の since)
//   聞かれてから WATCH_MS のあいだだけ、窓が新しい絵を出すたびに前の絵とくらべる (ふだんは何もしない)
//   GPU が描いた窓 (ゲームなど) は中を読まないので、絵が来たことだけ
use std::collections::VecDeque;

/// 聞かれてから、くらべつづける時間
const WATCH_MS: u32 = 10_000;
/// 変わったところのあいだが、これだけ (画素) までなら 1 つに
const NEAR: i32 = 12;
/// 1 つの窓の四角の数の上限 (こえたら、みなをかこむ 1 つに)
const MOST: usize = 6;
/// 覚えておく数
const LOG: usize = 4096;

/// 窓の絵: クライアントと surface
pub type Id = (usize, u32);
/// surface の中の [x, y, 幅, 高さ]
pub type At = [i32; 4];

struct Change {
    turn: u32,
    ms: u32,
    id: Id,
    at: Vec<At>,
}

#[derive(Default)]
pub struct Feel {
    turn: u32,
    asked: Option<u32>,
    log: VecDeque<Change>,
    /// GPU の絵が、さいごに来た番号
    drawn: Vec<(Id, u32)>,
    /// くらべるための、前の絵の置き場 (窓の絵ととりかえて使う)
    pub spare: Vec<u32>,
}

/// turn より後の、1 つの surface の変わったところ。GPU が描いた窓なら、場所はわからない
#[derive(Debug, Default, PartialEq)]
pub struct Moved {
    pub at: Vec<At>,
    pub gpu: bool,
}

impl Feel {
    /// 聞かれた: ここからくらべる。いまの番号
    pub fn watch(&mut self, now: u32) -> u32 {
        if !self.on(now) {
            self.log.clear();
            self.drawn.clear();
        }
        self.asked = Some(now);
        self.turn
    }

    /// 口に何か頼まれた: くらべているとちゅうなら、つづける
    pub fn keep(&mut self, now: u32) {
        if self.on(now) {
            self.asked = Some(now);
        }
    }

    /// くらべているか
    pub fn on(&self, now: u32) -> bool {
        self.asked.is_some_and(|t| now.wrapping_sub(t) < WATCH_MS)
    }

    /// GPU の絵が来た
    pub fn drew(&mut self, id: Id) {
        self.turn = self.turn.wrapping_add(1);
        match self.drawn.iter_mut().find(|d| d.0 == id) {
            Some(d) => d.1 = self.turn,
            None => self.drawn.push((id, self.turn)),
        }
    }

    /// 絵のこの四角が変わった
    pub fn changed(&mut self, id: Id, at: Vec<At>, now: u32) {
        self.turn = self.turn.wrapping_add(1);
        if self.log.len() >= LOG {
            self.log.pop_front();
        }
        self.log.push_back(Change { turn: self.turn, ms: now, id, at });
    }

    fn after(&self, turn: u32) -> impl Iterator<Item = &Change> {
        self.log.iter().filter(move |c| later(c.turn, turn))
    }

    /// 番号 turn のあとに変わったところ (surface ごと)
    pub fn since(&self, turn: u32) -> Vec<(Id, Moved)> {
        let drawn = self.drawn.iter().filter(|d| later(d.1, turn));
        let mut out: Vec<(Id, Moved)> = drawn.map(|d| (d.0, Moved { at: vec![], gpu: true })).collect();
        for c in self.after(turn) {
            let i = out.iter().position(|o| o.0 == c.id).unwrap_or_else(|| {
                out.push((c.id, Moved::default()));
                out.len() - 1
            });
            c.at.iter().for_each(|&r| join(&mut out[i].1.at, r));
        }
        out
    }

    /// さいごに変わってからのミリ秒 (GPU の絵は数えない。turn のあとに変わっていなければ None)
    pub fn still(&self, turn: u32, now: u32) -> Option<u32> {
        self.after(turn).last().map(|c| now.wrapping_sub(c.ms))
    }
}

/// 番号 a は b より後か (ひとまわりしても)
fn later(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

/// 四角 r を並びに足す。近いものとは 1 つに
fn join(all: &mut Vec<At>, mut r: At) {
    let near = |a: &At, b: &At| (0..2).all(|i| a[i] <= b[i] + b[i + 2] + NEAR && b[i] <= a[i] + a[i + 2] + NEAR);
    while let Some(i) = all.iter().position(|a| near(a, &r)) {
        r = around(all.swap_remove(i), r);
    }
    all.push(r);
    if all.len() > MOST {
        *all = vec![all.iter().copied().reduce(around).unwrap()];
    }
}

/// 2 つをかこむ四角
fn around(a: At, b: At) -> At {
    let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
    [x, y, (a[0] + a[2]).max(b[0] + b[2]) - x, (a[1] + a[3]).max(b[1] + b[3]) - y]
}

/// 幅 w の絵 old と new の、ちがうところ。行のかたまりごとに 1 つ
pub fn diff(old: &[u32], new: &[u32], w: usize) -> Vec<At> {
    let mut out: Vec<At> = vec![];
    if w == 0 || old.len() != new.len() {
        return vec![[0, 0, w as i32, (new.len() / w.max(1)) as i32]];
    }
    for (y, (a, b)) in old.chunks_exact(w).zip(new.chunks_exact(w)).enumerate() {
        if a == b {
            continue;
        }
        let x = a.iter().zip(b).position(|(a, b)| a != b).unwrap_or(0) as i32;
        let end = a.iter().zip(b).rposition(|(a, b)| a != b).map_or(w, |x| x + 1) as i32;
        let r = [x, y as i32, end - x, 1];
        match out.last_mut().filter(|l| r[1] - (l[1] + l[3]) <= NEAR) {
            Some(l) => *l = around(*l, r),
            None => out.push(r),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_differs() {
        let (w, old) = (100, vec![0u32; 100 * 80]);
        assert!(diff(&old, &old, w).is_empty());
        let mut new = old.clone();
        // 近い 2 つの行は 1 つに、遠いものはべつに
        for (x, y) in [(10, 5), (20, 9), (15, 60)] {
            new[y * w + x] = 1;
        }
        assert_eq!(diff(&old, &new, w), [[10, 5, 11, 5], [15, 60, 1, 1]]);
        // 大きさが変わったら、まるごと
        assert_eq!(diff(&old[..100], &new, w), [[0, 0, 100, 80]]);
        assert_eq!(diff(&[], &new[..200], w), [[0, 0, 100, 2]]);
    }

    #[test]
    fn since_a_turn() {
        let mut f = Feel::default();
        assert!(!f.on(5));
        let t = f.watch(1000);
        assert!(f.on(1000 + WATCH_MS - 1) && !f.on(1000 + WATCH_MS));
        assert_eq!((f.since(t).len(), f.still(t, 1100)), (0, None));
        f.changed((1, 5), vec![[0, 0, 10, 10]], 1100);
        let mid = f.watch(1150);
        f.changed((1, 5), vec![[15, 5, 10, 10], [200, 0, 5, 5]], 1200);
        f.drew((2, 7));
        // はじめから: 近いものはつながる
        assert_eq!(f.since(t), [((2, 7), Moved { at: vec![], gpu: true }), ((1, 5), Moved { at: vec![[0, 0, 25, 15], [200, 0, 5, 5]], gpu: false })]);
        // とちゅうから。静かになってからの時間に、GPU の絵は入らない
        assert_eq!(f.since(mid)[1].1.at, [[15, 5, 10, 10], [200, 0, 5, 5]]);
        let end = f.watch(1400);
        assert_eq!((f.still(t, 1350), f.still(end, 1400), f.since(end).len()), (Some(150), None, 0));
        // 頼みがつづくあいだは、くらべつづける
        f.keep(1400 + WATCH_MS - 1);
        assert!(f.on(1400 + WATCH_MS) && f.since(mid).len() == 2);
        // 見るのをやめていたあいだのものは、残さない
        f.keep(1400 + 2 * WATCH_MS);
        assert!(!f.on(1400 + 2 * WATCH_MS));
        let t = f.watch(1400 + 2 * WATCH_MS);
        assert!(f.log.is_empty() && f.since(t).is_empty() && f.since(mid).is_empty());
    }

    #[test]
    fn many_places_become_one() {
        let mut all = vec![];
        for i in 0..=MOST as i32 {
            join(&mut all, [i * 100, 0, 10, 10]);
        }
        assert_eq!(all, [[0, 0, MOST as i32 * 100 + 10, 10]]);
    }
}
