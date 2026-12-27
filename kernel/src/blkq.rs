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
    pub fn pick(&mut self, span: Span, done: *mut Option<T>, turn: Option<u64>) -> Option<usize> {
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

    /// 眠って待つ人の列に並ぶ (enter を使わずに、自分で pick をくり返すドライバ: uas.rs)。番号を。終わったら leave
    pub fn line_up(&mut self, span: Span) -> u64 {
        self.turn += 1;
        self.waiting.push((self.turn - 1, span));
        self.turn - 1
    }

    pub fn leave(&mut self, turn: u64) {
        self.waiting.retain(|w| w.0 != turn);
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
        crate::proc::sleep_io(q().chan());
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
            crate::proc::sleep_io(done as usize);
        } else if !reap() {
            core::hint::spin_loop();
        }
    }
}

// ---- 書き出しから、いくつも並べて ----
//
// 1 つの書き出し (fsync、書き出しのスレッド) は、離れたところへの書きをいくつも持っている (飛び飛びに書きかえた大きいファイル、散らばった
// inode の表)。1 つ書いて待ってから次を書くと、往復の時間がその数だけかかる。Linux は blk_plug でためてまとめて出し、みな終わるのを待つ。
// ここは、手つだうスレッド (Linux の kblockd や writeback の kworker) が 1 つずつ受けもち、それぞれがいつもの眠って待つ書き (write_wait、
// write_pages_wait) をする: やりなおし、しくじり、数えかたは、どのドライバでも 1 つずつのときと同じ。
// 並べる数は LANES まで: 書きをたくさん並べると、そのあとに来た読みが、みなの終わるまで待つ (Linux の blk-wbt も、書き出しの数をしぼる)

/// 1 つの書き出しが、いっしょに出しておく数
const LANES: usize = 8;

/// 並べて出す人のスタックの上
struct Many<'a> {
    go: &'a dyn Fn(usize) -> bool,
    f: &'a dyn Fn(usize) -> Result<(), i64>,
    n: usize,
    next: usize,
    width: usize,
    /// いま f の中にいる数 (0 になるまで、出した人は戻らない)
    inside: usize,
    err: Option<i64>,
}

static MANY: crate::cell::Bkl<Vec<*mut Many<'static>>> = crate::cell::Bkl::new(Vec::new());
/// 手つだうスレッドの数
static HELPERS: crate::cell::Bkl<usize> = crate::cell::Bkl::new(0);

fn helpers_chan() -> usize {
    &raw const HELPERS as usize
}

/// depth (札の数) のディスクに、1 つの書き出しが並べて出す数
pub fn lanes(depth: u32) -> usize {
    (depth as usize / 4).clamp(1, LANES)
}

/// f(0) から f(n - 1) (それぞれ、眠って待つ書き) を、width ずつ並べてする。みな終わってから戻る。しくじったら、そのあとのものは始めずに、
/// はじめのエラーを。どの順に終わるかはわからないので、順のいるものは分けて呼ぶ。何も借りていない、眠ってよいところで
pub fn many(n: usize, width: usize, f: &dyn Fn(usize) -> Result<(), i64>) -> Result<(), i64> {
    many_while(n, width, &|_| true, f).map(|_| ())
}

/// many の、i を始める前に go(i) が false なら、そこでやめるもの。始めた (みな終わった) 数を
pub fn many_while(n: usize, width: usize, go: &dyn Fn(usize) -> bool, f: &dyn Fn(usize) -> Result<(), i64>) -> Result<usize, i64> {
    let width = if n < 2 { 1 } else { width };
    let mut m = Many { go, f, n, next: 0, width, inside: 1, err: None };
    // SAFETY: 名簿 (MANY) にあるのも、だれかが中にいる (inside) のも、この関数が戻るまで。みな大きなロックの中で触る
    let m = &raw mut m as *mut Many<'static>;
    if width > 1 {
        MANY.get().push(m);
        crate::proc::wakeup(helpers_chan());
    }
    unsafe { work(m) };
    MANY.get().retain(|&o| o != m);
    while unsafe { (*m).inside } != 0 {
        crate::proc::sleep_io(m as usize);
    }
    unsafe { (*m).err.map_or(Ok((*m).next), Err) }
}

/// 番号 at(0) から at(n - 1) (増える順) の、となりあうもののかたまり。1 つは most こまで
pub fn runs(n: usize, most: usize, at: impl Fn(usize) -> u64) -> Vec<core::ops::Range<usize>> {
    let mut v: Vec<core::ops::Range<usize>> = Vec::new();
    for i in 0..n {
        match v.last_mut() {
            Some(r) if r.len() < most && at(i) == at(i - 1) + 1 => r.end += 1,
            _ => v.push(i..i + 1),
        }
    }
    v
}

/// のこりを 1 つずつ受けもつ。inside は、呼ぶ前に足してある
/// # Safety
/// m は、inside が 0 でないあいだ生きている
unsafe fn work(m: *mut Many<'static>) {
    unsafe {
        while (*m).next < (*m).n && (*m).err.is_none() {
            let (i, go, f) = ((*m).next, (*m).go, (*m).f);
            if !go(i) {
                (*m).n = i;
                break;
            }
            (*m).next += 1;
            if let Err(e) = f(i) {
                (*m).err.get_or_insert(e);
            }
        }
        (*m).inside -= 1;
        if (*m).inside == 0 {
            crate::proc::wakeup(m as usize);
        }
    }
}

/// width ずつ並べるディスクを使いはじめる: 手つだうスレッドを、まだいなければ作る (足りなくても、many は進む)
pub fn hire(width: usize) {
    while *HELPERS.get() + 1 < width && crate::proc::kthread(b"flush-io", helper).is_some() {
        *HELPERS.get() += 1;
    }
}

extern "C" fn helper() -> ! {
    loop {
        // SAFETY: 名簿にあるものは、まだ戻っていない (many)
        let more = |&m: &*mut Many<'static>| unsafe { (*m).next < (*m).n && (*m).inside < (*m).width && (*m).err.is_none() };
        match MANY.get().iter().copied().find(more) {
            Some(m) => unsafe {
                (*m).inside += 1;
                work(m);
            },
            None => crate::proc::sleep_nointr(helpers_chan()),
        }
    }
}
