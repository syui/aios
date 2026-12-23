// 要求をいくつも並べて出すディスクのドライバ (virtio_blk.rs、nvme.rs、ahci.rs) の帳面。Linux の blk-mq の札 (tag) にあたる。
//   札      出ている要求ごとに 1 つ。ドライバは、札ごとに要求の置き場 (記述子の表や PRP の表) を持つ
//   順番    重なるところを触る要求 (どちらかが書き) は、来た順に 1 つずつ出す: 前の書きの終わる前に同じところを読むと古い中身が、
//           書きを 2 つ並べると、どちらが後に入るかわからない。重ならないものは、どの順に終わってもよい (順がいるもの (ジャーナル)
//           は、書いた人が終わるのを待ってから flush を出し、それから次を書く)
//   書き    は札の 3/4 まで (ひとりで回って待つものをのぞく): 書きがいくつたまっても、読みの札がのこる
//   待ち方  2 通り。眠る (終わりの割り込みで起こされる) か、眠れないところは大きなロックを持ったまま回って、終わったものを自分で
//           受けとる (reap)。回る人は、眠って順を待っている人より先に出る (その人は大きなロックがないと出せない)
// 前は、どのドライバも 1 度に 1 つしか出さなかった: 4 つのスレッドが読んでも 1 つのときと同じ速さで、おそい書きのあいだは読みが
// みな待った。
// みな大きなロックの中で動く。終わったときに書く印 (done) は、待つ人のスタックの上
use alloc::vec::Vec;
use core::ptr::read_volatile;

/// 要求が触るセクタ
#[derive(Clone, Copy)]
pub struct Span {
    start: u64,
    end: u64,
    write: bool,
    alone: bool,
}

impl Span {
    /// 中身のない要求 (flush)
    pub const NONE: Span = Span { start: 0, end: 0, write: false, alone: false };
    /// ほかの要求と並べられないもの (AHCI の、NCQ でないコマンド)
    pub const ALONE: Span = Span { alone: true, ..Span::NONE };

    /// sector から n セクタ。write は、書く、捨てる、0 にする
    pub fn new(sector: u64, n: u64, write: bool) -> Span {
        Span { start: sector, end: sector + n, write, alone: false }
    }

    /// ほかの要求と並べて出せるか
    pub fn is_shared(&self) -> bool {
        !self.alone
    }

    fn meets(&self, o: &Span) -> bool {
        self.alone || o.alone || (self.write || o.write) && self.start < o.end && o.start < self.end
    }
}

struct Out<T> {
    span: Span,
    done: *mut Option<T>,
}

/// T は、ドライバの答え
pub struct BlkQ<T> {
    /// 札ごとの、出ている要求
    out: Vec<Option<Out<T>>>,
    writes: usize,
    /// 眠って順を待っている人の (来た順の番号, 触るところ)
    waiting: Vec<(u64, Span)>,
    turn: u64,
}

impl<T> BlkQ<T> {
    /// depth は、並べて出せる数 (1 から)
    pub fn new(depth: usize) -> BlkQ<T> {
        BlkQ { out: (0..depth.max(1)).map(|_| None).collect(), writes: 0, waiting: Vec::new(), turn: 0 }
    }

    /// 順を待つ人の眠るところ
    fn chan(&self) -> usize {
        &raw const *self as usize
    }

    /// いま出せるなら札をとる。turn は、眠って待つ人の番号 (先に来て待っている人とも重ならないこと)。None は回る人
    fn pick(&mut self, span: Span, done: *mut Option<T>, turn: Option<u64>) -> Option<usize> {
        if self.out.iter().flatten().any(|o| o.span.meets(&span)) {
            return None;
        }
        if let Some(t) = turn
            && (self.waiting.iter().any(|w| w.0 < t && w.1.meets(&span)) || span.write && self.writes >= (self.out.len() - self.out.len() / 4))
        {
            return None;
        }
        let tag = self.out.iter().position(Option::is_none)?;
        self.out[tag] = Some(Out { span, done });
        self.writes += span.write as usize;
        Some(tag)
    }

    /// 札 tag の要求が終わった (st は答え): 札を空けて、待つ人を起こす
    pub fn finish(&mut self, tag: usize, st: T) {
        let Some(o) = self.out.get_mut(tag).and_then(Option::take) else { return };
        self.writes -= o.span.write as usize;
        // SAFETY: done は待つ人 (wait) のスタックの上で、印がつくまで待っている
        unsafe { core::ptr::write_volatile(o.done, Some(st)) };
        crate::proc::wakeup(o.done as usize);
        if !self.waiting.is_empty() {
            crate::proc::wakeup(self.chan());
        }
    }

    /// 出ている要求の札
    pub fn tags(&self) -> impl Iterator<Item = usize> + '_ {
        self.out.iter().enumerate().filter(|o| o.1.is_some()).map(|o| o.0)
    }
}

/// span の要求を出せるまで待って、札をとる (とった札の要求は、すぐ出すこと)。q はドライバの帳面、reap は終わったものを受けとる
/// (あれば true)。終わると done に状態が入る (wait で待つ)
pub fn enter<T: 'static>(q: impl Fn() -> &'static mut BlkQ<T>, span: Span, done: *mut Option<T>, sleep: bool, reap: impl Fn() -> bool) -> usize {
    if !sleep {
        loop {
            if let Some(tag) = q().pick(span, done, None) {
                return tag;
            }
            if !reap() {
                core::hint::spin_loop();
            }
        }
    }
    let turn = q().turn;
    q().turn += 1;
    if let Some(tag) = q().pick(span, done, Some(turn)) {
        return tag;
    }
    q().waiting.push((turn, span));
    loop {
        crate::proc::sleep_nointr(q().chan());
        if let Some(tag) = q().pick(span, done, Some(turn)) {
            q().waiting.retain(|w| w.0 != turn);
            return tag;
        }
    }
}

/// done に状態が入るまで待つ。眠るのはシグナルで起きない眠り: シグナルで戻ると、大きなロックを持ったまま回り、終わりを受ける
/// 割り込みもタイマもロックを待って止まる
pub fn wait<T: Copy>(done: *mut Option<T>, sleep: bool, reap: impl Fn() -> bool) -> T {
    loop {
        // SAFETY: 呼ぶ人のスタックの上
        if let Some(st) = unsafe { read_volatile(done) } {
            return st;
        }
        if sleep {
            crate::proc::sleep_nointr(done as usize);
        } else if !reap() {
            core::hint::spin_loop();
        }
    }
}
