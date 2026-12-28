// 中身を待たないコミット (ext4): 1 つのファイルの fsync が、ほかのファイルの書き残しを待たないように
//
// data=ordered では、コミットに入る extent の指すブロックの中身を、先に書いておかないといけない (書かないと、落ちたあとに、
// そのブロックの前の持ち主の中身がファイルに見える)。Linux は、ブロックを取るのを書き出しのときまで遅らせて (delalloc)、ほかの
// ファイルの新しいブロックがコミットに入らないようにする。aios は write のときにブロックを取るので、かわりに、コミットに入れる
// 写しのほうを直す: 中身がまだのブロック (Cache::fresh) は、写しの中では未初期化の extent (0 として読む) にし、ファイルの大きさも
// 中身のあるところまでにする。落ちたあとに見えるのは、Linux と同じ、短いファイル。メモリの中の木はそのまま。
//
// - 直したブロック (extent の葉と inode) は dirty のままにして、中身を書いたあとのコミットで、ほんとうのものを書く
// - 先に中身を書くもの (Cache::must と State::replaced): fsync を頼まれたファイル、extent でないファイル、シンボリックリンク、
//   切りつめと穴あけで 0 にしたはし、先にあった名前に rename で置いたファイルと、0 に切りつめて書きなおして閉じたファイル
//   (Linux の auto_da_alloc: fsync をしないで書きかえる人の中身がなくならないように)
// - ジャーナルがなければ、直した写しを、そのまま本当の場所へ書く (flush_sleeping)。書いているとちゅうで落ちれば e2fsck の要る
//   ものだが、コミットのあいだに落ちたときに見えるものは同じ
// - 先に書くものがたまると、ほかの人の fsync がそれをみな待つ (50 MB/s のディスクで、10 MiB のファイルを書きなおしつづける人が
//   いると、1 行の fsync に平均 2.1 秒)。さいきん fsync をした人がいれば、書きなおして閉じた人が、そこで書く (write_closed_data)。Linux は、
//   閉じるときに出し (filemap_flush)、ディスクの列がいっぱいなら閉じる人が待つ (同じことをすると平均 0.5 秒)
// - 書き残しが少なければ (FEW_BLOCKS と FEW_RUNS)、みな先に書く
// - たくさん書くとき (sync、書き出しのスレッド、大きいファイルの fsync) は、中身だけの回 (data_round) に分けて書き、あいだに
//   ほかの人のコミットを通す (順番は State::turn)
use super::*;
use core::sync::atomic::{AtomicU32, AtomicU64};

/// 書き残しがこれより少なければ (ブロックの数と、つづいたところの数)、コミットの前にみな書く
const FEW_BLOCKS: usize = 256;
const FEW_RUNS: usize = 8;
/// 中身だけの 1 回に書くブロックの数
const ROUND: usize = 2048;
/// コミットを待っている人がいても、中身だけの回は、前にゆずったコミットにかかった時間だけつづける (この間で。ns)。書いたすぐあとの
/// コミットは、ディスクの中のキャッシュを出しきるのを待つ (SSD で 8 MB のあと 130 ms): 短く切ってゆずると、その回数だけかかる
const TURN_MIN: u64 = 20_000_000;
const TURN_MAX: u64 = 200_000_000;
/// 書きなおして閉じたファイルの書き残しは、ディスクがこれだけの間 (ns) に書けるぶんまで。fsync をした人がいたら、これだけのあいだ (tick)
const CLOSED_NS: u64 = 100_000_000;
const HURRY: u64 = 10 * crate::timer::HZ;

/// 中身だけの回で書くもの: みな (あいだにコミットもする)、fsync をされたファイル、書きなおして閉じたファイル (SIGKILL でやめる)
#[derive(PartialEq, Clone, Copy)]
enum Ahead {
    All,
    File,
    Closed,
}

pub(super) struct State {
    /// 次のコミットより先に中身を書く inode
    replaced: Shared<BTreeSet<u32>>,
    /// 0 に切りつめて、まだ閉じていない inode と、その数 (閉じるたびに BOOK を取らないように)
    rewrites: Shared<BTreeSet<u32>>,
    rewriting: AtomicUsize,
    /// 前のコミットからあとに replaced に入れたファイルの大きさの合計 (ブロック。hurry のあいだだけ数える) と、その上限 (CLOSED_NS のぶん)
    closed: AtomicUsize,
    closed_most: AtomicUsize,
    /// この tick まで、fsync を待つ人がいると見る
    hurry: AtomicU64,
    /// 大きさの変わった inode の、もうディスクで見せた大きさ (コミットできたもの。そのあと切りつめていれば、その大きさ)。
    /// ここより先は、書いた順でなくても (書き出しはディスクの並びの順)、コミットに入る大きさでかくしてよい
    shown: Shared<BTreeMap<u32, u64>>,
    /// shown にあることがわかっている inode (つづけて足していくとき、1 回ごとに BOOK を取らないように)。0 ならない
    grown: AtomicU32,
    /// inode の表のはじめのブロックとグループ (ブロックの順)
    itables: Shared<Vec<(u64, u32)>>,
    /// コミットしようとして待っている数 (flush_turn の中) と、中身だけの回をつづけている数 (write_ahead の中)
    waiters: ACell,
    writers: ACell,
    /// 次に書くのはどちらか: 1 なら中身だけの回 (いれば)、0 ならコミット (待っていれば)。コミットが終わると 1、中身だけの回が
    /// until (uptime_ns) をすぎて終わると 0。どちらかだけがつづかないように
    turn: ACell,
    until: Cell<u64>,
}

impl State {
    pub fn new() -> State {
        State {
            replaced: Shared::new(BTreeSet::new()),
            rewrites: Shared::new(BTreeSet::new()),
            rewriting: AtomicUsize::new(0),
            closed: AtomicUsize::new(0),
            closed_most: AtomicUsize::new(10 * FEW_BLOCKS),
            hurry: AtomicU64::new(0),
            shown: Shared::new(BTreeMap::new()),
            grown: AtomicU32::new(0),
            itables: Shared::new(Vec::new()),
            waiters: ACell::new(0),
            writers: ACell::new(0),
            turn: ACell::new(0),
            until: Cell::new(0),
        }
    }
}

/// コミットに入れる写しを直したこと
#[derive(Default)]
pub(super) struct Fixed {
    /// 直したブロック: 次のコミットでまた書く
    pub blocks: BTreeSet<u64>,
    /// 未初期化にしたブロックの数
    pub late: u64,
    /// かくせないので、先に中身を書くことにしたブロック (fresh だったもの)
    pub extra: Ranges,
    /// 同じく、fresh でないもの: もう見せたところと、足したところが、同じブロックにある
    pub tail: Vec<u64>,
    /// 写しを作るまでの State::shown (コミットできなかったら戻す)
    was: BTreeMap<u32, u64>,
}

/// extent の要素の (論理ブロック, 物理ブロック, 長さ, 未初期化か)
fn ent(e: &[u8]) -> (u64, u64, u64, bool) {
    let len = u16_at(e, 4) as u32;
    let uninit = len > EXT_INIT_MAX_LEN;
    (u32_at(e, 0) as u64, ExtFs::ext_leaf_start(e), if uninit { len - EXT_INIT_MAX_LEN } else { len } as u64, uninit)
}

/// 節の要素の数
fn count(node: &[u8]) -> usize {
    (u16_at(node, 2) as usize).min((node.len() - 12) / 12)
}

/// 葉の要素を、fresh のところを未初期化に分けたもの。未初期化にしたブロックの数も
fn split(node: &[u8], fresh: &Ranges) -> (Vec<[u8; 12]>, u64) {
    let (mut out, mut late) = (Vec::new(), 0);
    let mut put = |lb: u64, pb: u64, mut n: u64, uninit: bool| {
        let max = if uninit { EXT_INIT_MAX_LEN as u64 - 1 } else { EXT_INIT_MAX_LEN as u64 };
        let (mut lb, mut pb) = (lb, pb);
        while n > 0 {
            let k = n.min(max);
            out.push(ExtFs::leaf_ent(lb as u32, pb, k as u32 + if uninit { EXT_INIT_MAX_LEN } else { 0 }));
            (lb, pb, n) = (lb + k, pb + k, n - k);
        }
    };
    for i in 0..count(node) {
        let (lb, pb, len, uninit) = ent(&node[12 + i * 12..24 + i * 12]);
        let mut at = pb;
        if !uninit {
            for (s, e) in fresh.within(pb, pb + len) {
                put(lb + (at - pb), at, s - at, false);
                put(lb + (s - pb), s, e - s, true);
                late += e - s;
                at = e;
            }
        }
        put(lb + (at - pb), at, pb + len - at, uninit);
    }
    (out, late)
}

/// 葉 (inode の根か、葉のブロックの写し) を分けたものが入りきらなければ、途中まで書いてある extent ののこりは、先に中身を書くことに
/// する (extra)。それでも入らなければ (いちばん長い extent を 2 つに分けるぶん) みな
fn room(node: &[u8], fresh: &mut Ranges, extra: &mut Ranges) {
    if u16_at(node, 0) != EXT_MAGIC || u16_at(node, 6) != 0 {
        return;
    }
    for whole in [false, true] {
        if split(node, fresh).0.len() <= u16_at(node, 4) as usize {
            return;
        }
        for i in 0..count(node) {
            let (_, pb, len, uninit) = ent(&node[12 + i * 12..24 + i * 12]);
            let has: u64 = fresh.within(pb, pb + len).map(|(s, e)| e - s).sum();
            if !uninit && has > 0 && (whole || has < len) {
                fresh.remove_range(pb, pb + len, |s, e| extra.insert_range(s, e));
            }
        }
    }
}

/// 葉の、中身がまだのところを未初期化にする (入りきることは room が確かめた)。未初期化にしたブロックの数
fn hide(node: &mut [u8], fresh: &Ranges) -> u64 {
    if u16_at(node, 0) != EXT_MAGIC || u16_at(node, 6) != 0 {
        return 0;
    }
    let (v, late) = split(node, fresh);
    if late > 0 {
        for (i, e) in v.iter().enumerate() {
            node[12 + i * 12..24 + i * 12].copy_from_slice(e);
        }
        put16(node, 2, v.len() as u16);
    }
    late
}

impl ExtFs {
    /// node (木の根か節) の下の葉をみな
    fn each_leaf(&self, node: &[u8], depth: u32, f: &mut dyn FnMut(&[u8])) -> Result<(), i64> {
        if u16_at(node, 0) != EXT_MAGIC || depth > 8 {
            return Err(-EIO);
        }
        if u16_at(node, 6) == 0 {
            f(node);
            return Ok(());
        }
        for i in 0..count(node) {
            let child = self.with_block(ExtFs::ext_index_child(&node[12 + i * 12..24 + i * 12]), |d| d.to_vec())?;
            self.each_leaf(&child, depth + 1, f)?;
        }
        Ok(())
    }

    /// ファイル ino の木の葉をみな (extent のふつうのファイルでなければ、何もしない)
    pub(super) fn leaves_of(&self, ino: u32, f: &mut dyn FnMut(&[u8])) -> Result<(), i64> {
        let r = self.read_inode(ino)?;
        if r.mode() & S_IFMT != S_IFREG || r.flags() & (EXTENTS_FL | INLINE_DATA_FL) != EXTENTS_FL { Ok(()) } else { self.each_leaf(&r.0[40..100], 0, f) }
    }

    /// late_pick と late_fix が木を見るファイル
    pub(super) fn late_inodes(&self) -> Vec<u32> {
        self.late.replaced.borrow().iter().chain(self.late.shown.borrow().keys()).copied().collect()
    }

    /// ファイル ino の中身のブロックを p に。わからなければ (extent でない) false
    fn file_blocks(&self, ino: u32, p: &mut Ranges) -> bool {
        let Ok(r) = self.read_inode(ino) else { return true };
        if r.mode() & S_IFMT != S_IFREG || r.flags() & INLINE_DATA_FL != 0 {
            return true;
        }
        r.flags() & EXTENTS_FL != 0
            && self
                .each_leaf(&r.0[40..100], 0, &mut |node| {
                    for i in 0..count(node) {
                        let (_, pb, len, uninit) = ent(&node[12 + i * 12..24 + i * 12]);
                        if !uninit {
                            p.insert_range(pb, pb + len);
                        }
                    }
                })
                .is_ok()
    }

    // ---- 覚えておくこと ----

    /// ino の大きさが old から大きくなる
    // [lockless]
    pub(super) fn late_grow(&self, ino: u32, old: u64) {
        // 前にも大きくしたもの: そのときより old は小さくない (小さくなるのは late_cut だけで、grown を消す)
        if self.late.grown.load(Ordering::Relaxed) == ino {
            return;
        }
        let mut c = self.late.shown.borrow_mut();
        let x = c.entry(ino).or_insert(old);
        *x = old.min(*x);
        self.late.grown.store(ino, Ordering::Relaxed);
    }

    /// ino が len に切りつめられた
    pub(super) fn late_cut(&self, ino: u32, len: u64) {
        self.late.grown.store(0, Ordering::Relaxed);
        self.late_grow(ino, len);
        if len == 0 && self.late.rewrites.borrow_mut().insert(ino) {
            self.late.rewriting.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// ino を書いていた口が閉じた: 0 に切りつめて書きなおしたものなら、次のコミットより先に中身を
    // [lockless]
    pub(super) fn late_closed(&self, ino: u32) {
        if self.late.rewriting.load(Ordering::Relaxed) > 0 && self.late.rewrites.borrow_mut().remove(&ino) {
            self.late.rewriting.fetch_sub(1, Ordering::Relaxed);
            self.late_replaced(ino);
        }
    }

    /// ino は、ほかのものの中身のかわりになった
    // [lockless]
    pub(super) fn late_replaced(&self, ino: u32) {
        self.late.replaced.borrow_mut().insert(ino);
        if crate::timer::coarse_ticks() < self.late.hurry.load(Ordering::Relaxed)
            && let Ok(r) = self.read_inode(ino)
        {
            let n = r.size().div_ceil(self.bsize as u64) as usize;
            if self.late.closed.fetch_add(n, Ordering::Relaxed) + n > self.late.closed_most.load(Ordering::Relaxed) {
                crate::vfs::write_at_exit(self.fs, n);
            }
        }
    }

    /// inode を空けた
    // [lockless]
    pub(super) fn late_gone(&self, ino: u32) {
        // (3 つの表を、1 度のロックで)
        let _b = book();
        if self.late.rewrites.borrow_mut().remove(&ino) {
            self.late.rewriting.fetch_sub(1, Ordering::Relaxed);
        }
        self.late.replaced.borrow_mut().remove(&ino);
        let mut shown = self.late.shown.borrow_mut();
        shown.remove(&ino);
        self.late.grown.store(0, Ordering::Relaxed);
    }

    /// 中身もメタデータもみな書いた (眠らない書き出し)
    pub(super) fn late_all_written(&self, blocks: &[u64]) {
        let mut c = self.cache.borrow_mut();
        blocks.iter().for_each(|&b| c.fresh.remove_range(b, b + 1, |_, _| ()));
        c.must.clear();
        c.nodes.clear();
        drop(c);
        self.late.replaced.borrow_mut().clear();
        self.late.closed.store(0, Ordering::Relaxed);
        self.late.shown.borrow_mut().clear();
        self.late.grown.store(0, Ordering::Relaxed);
    }

    // ---- コミットに入れるもの ----

    /// 大きくなったファイルの根 (extent 4 つまで) に、中身のまだのところを分ける場所がなければ、1 段深くしておく。しないと、
    /// 途中まで書いた extent ののこり (128 MiB まで) を先に書くことになる (256 MiB の書き足しの後ろの fsync が、ときどき 1.7 秒)。
    /// ブロックがとれなければ、そのまま (先に書く)
    pub(super) fn late_deepen(&self) {
        if self.cache.borrow().data.len() <= FEW_BLOCKS {
            return;
        }
        let grown: Vec<u32> = self.late.shown.borrow().keys().copied().collect();
        for ino in grown {
            let Ok(mut r) = self.read_inode(ino) else { continue };
            let mut root = r.0[40..100].to_vec();
            if r.mode() & S_IFMT != S_IFREG || r.flags() & (EXTENTS_FL | INLINE_DATA_FL) != EXTENTS_FL || u16_at(&root, 6) != 0 {
                continue;
            }
            let full = split(&root, &self.cache.borrow().fresh).0.len() > u16_at(&root, 4) as usize;
            if full && self.ext_deepen(ino, &mut r, &mut root, &mut Vec::new()).is_ok() {
                r.0[40..100].copy_from_slice(&root);
                if let Err(e) = self.write_inode(ino, &r) {
                    println!("extfs: could not write inode {} with a deeper tree ({})", ino, e);
                }
            }
        }
    }

    /// このコミットより先に中身を書くブロック。None ならみな
    pub(super) fn late_pick(&self) -> Option<Ranges> {
        let replaced = core::mem::take(&mut *self.late.replaced.borrow_mut());
        self.late.closed.store(0, Ordering::Relaxed);
        let mut p = {
            let mut c = self.cache.borrow_mut();
            let p = core::mem::take(&mut c.must);
            let runs = |d: &BTreeSet<u64>| {
                let mut last = u64::MAX - 1;
                d.iter().filter(|&&b| core::mem::replace(&mut last, b) + 1 != b).count()
            };
            if c.data.len() <= FEW_BLOCKS && runs(&c.data) <= FEW_RUNS {
                return None;
            }
            p
        };
        replaced.iter().all(|&ino| self.file_blocks(ino, &mut p)).then_some(p)
    }

    /// 写し snap を直す (fresh はこの回で先に書くものを除いたもの)。all なら、中身はみな先に書く: 直さない
    pub(super) fn late_fix(&self, snap: &mut [(u64, Vec<u8>)], all: bool) -> Fixed {
        // メタデータのコミットをしない回 (fdatasync で、変わったのが時刻だけ): 見せた大きさは変わらない
        if snap.is_empty() {
            return Fixed::default();
        }
        let mut fixed = Fixed { was: core::mem::take(&mut *self.late.shown.borrow_mut()), ..Fixed::default() };
        self.late.grown.store(0, Ordering::Relaxed);
        if all {
            return fixed;
        }
        let mut fresh = core::mem::take(&mut self.cache.borrow_mut().fresh);
        let owners: Vec<Option<(u32, u32)>> = {
            let c = self.cache.borrow();
            snap.iter().map(|(b, _)| c.nodes.get(b).copied()).collect()
        };
        // 先に書くものを決める。1 つ足すと、ほかのもののかくし方も変わるので、足すものがなくなるまで
        let mut sizes = BTreeMap::new();
        loop {
            let n = fixed.extra.blocks();
            sizes.clear();
            let was = core::mem::take(&mut fixed.was);
            for (&ino, &floor) in &was {
                if let Some(size) = self.late_order(ino, floor, &mut fresh, &mut fixed) {
                    sizes.insert(ino, size);
                }
            }
            fixed.was = was;
            if fresh.is_empty() {
                break;
            }
            for ((b, d), owner) in snap.iter().zip(&owners) {
                if owner.is_some() {
                    room(d, &mut fresh, &mut fixed.extra);
                } else if self.itable_at(*b).is_some() {
                    self.each_file(*b, d, |_, off| room(&d[off + 40..off + 100], &mut fresh, &mut fixed.extra));
                } else if u16_at(d, 0) == EXT_MAGIC && u16_at(d, 6) == 0 {
                    // 持ち主のわからない葉らしいもの (ないはず): 直せないので、指すものの中身を先に
                    for i in 0..count(d) {
                        let (_, pb, len, _) = ent(&d[12 + i * 12..24 + i * 12]);
                        fresh.remove_range(pb, pb + len, |s, e| fixed.extra.insert_range(s, e));
                    }
                }
            }
            if fixed.extra.blocks() == n {
                break;
            }
        }
        // 直す
        for ((b, d), owner) in snap.iter_mut().zip(&owners) {
            let mut late = 0;
            if let &Some((ino, generation)) = owner {
                late = hide(d, &fresh);
                if late > 0 {
                    self.set_extent_csum(ino, generation, d);
                    fixed.blocks.insert(*b);
                }
            } else if self.itable_at(*b).is_some() {
                let mut files = Vec::new();
                self.each_file(*b, d, |ino, off| files.push((ino, off)));
                for (ino, off) in files {
                    let raw = &mut d[off..off + self.inode_size];
                    let n = hide(&mut raw[40..100], &fresh);
                    let size = sizes.get(&ino);
                    if n == 0 && size.is_none() {
                        continue;
                    }
                    let mut r = Raw(raw.to_vec());
                    if let Some(&size) = size {
                        r.set_size(size);
                    }
                    self.set_inode_csum(ino, &mut r);
                    raw.copy_from_slice(&r.0);
                    fixed.blocks.insert(*b);
                    late += n;
                }
            }
            fixed.late += late;
        }
        self.cache.borrow_mut().fresh = fresh;
        *self.late.shown.borrow_mut() = sizes;
        fixed
    }

    /// inode の表のブロック b の写し d にある、extent のファイルをみな f へ (番号と、ブロックの中の場所)
    fn each_file(&self, b: u64, d: &[u8], mut f: impl FnMut(u32, usize)) {
        let Some((g, nth)) = self.itable_at(b) else { return };
        let per = self.bsize / self.inode_size;
        for k in 0..per {
            let (n, off) = (nth as usize * per + k, k * self.inode_size);
            if n < self.ipg as usize && u16_at(d, off) as u32 & S_IFMT == S_IFREG && u32_at(d, off + 32) & (EXTENTS_FL | INLINE_DATA_FL) == EXTENTS_FL {
                f(g * self.ipg + n as u32 + 1, off);
            }
        }
    }

    /// floor までは見せた (コミットした) ファイル ino の、その先を、書いた順に見えるようにする: 中身のまだのところより後ろに、もう
    /// 書いたところがあれば、そのあいだは先に書く (extra)。コミットに入れる大きさ (はじめの中身のまだのところまで) を答える
    /// (ほんとうの大きさでよければ None)
    fn late_order(&self, ino: u32, floor: u64, fresh: &mut Ranges, fixed: &mut Fixed) -> Option<u64> {
        let (r, bs) = (self.read_inode(ino).ok()?, self.bsize as u64);
        if r.mode() & S_IFMT != S_IFREG || r.flags() & (EXTENTS_FL | INLINE_DATA_FL) != EXTENTS_FL || floor >= r.size() {
            return None;
        }
        // floor のブロックから先の、初期化ずみの extent
        let (first, mut v) = (floor / bs, Vec::new());
        let _ = self.each_leaf(&r.0[40..100], 0, &mut |node| {
            for i in 0..count(node) {
                let (lb, pb, len, uninit) = ent(&node[12 + i * 12..24 + i * 12]);
                if !uninit && lb + len > first {
                    let skip = first.saturating_sub(lb);
                    v.push((lb + skip, pb + skip, len - skip));
                }
            }
        });
        // 1 度書いて、また書きかえたところも、まだ見せていないので、かくしてよい。見せたところと同じブロックだけは先に書く
        let mut again = Vec::new();
        {
            let c = self.cache.borrow();
            for &(lb, pb, len) in &v {
                let mut at = pb;
                for (s, e) in fresh.within(pb, pb + len).chain([(pb + len, pb + len)]) {
                    again.extend(c.data.range(at..s).map(|&b| (lb + (b - pb), b)));
                    at = e;
                }
            }
        }
        let shared = |lb: u64| lb == first && floor % bs != 0;
        for (lb, b) in again {
            if fixed.extra.contains(b) {
                // 先に書くと決めたもの (印はまだある)
            } else if !shared(lb) {
                fresh.insert(b);
            } else if !fixed.tail.contains(&b) {
                fixed.tail.push(b);
            }
        }
        // 書いてあるところの、いちばん後ろ (の次)
        let mut last = if floor % bs != 0 { first + 1 } else { first };
        for &(lb, pb, len) in v.iter().rev() {
            let end = fresh.within(pb, pb + len).last().filter(|x| x.1 == pb + len).map_or(pb + len, |x| x.0);
            if end > pb {
                last = last.max(lb + (end - pb));
                break;
            }
        }
        for &(lb, pb, len) in v.iter().take_while(|x| x.0 < last) {
            fresh.remove_range(pb, pb + len.min(last - lb), |s, e| fixed.extra.insert_range(s, e));
        }
        // 木が 3 段から (extent が 1360 こほどから) なら、ほんとうの大きさで: 大きさより先に中の節があると、e2fsck がまちがいと見て、
        // そこから先を消す。中身のまだのところは未初期化なので、0 に見えるだけ
        if u16_at(&r.0, 46) > 1 {
            return None;
        }
        let head = v.iter().find_map(|&(lb, pb, len)| fresh.within(pb, pb + len).next().map(|(s, _)| lb + (s - pb)))?;
        Some((head * bs).max(floor)).filter(|&s| s < r.size())
    }

    /// ブロック b が inode の表の中なら、(グループ, その表の中で何番目のブロックか)
    fn itable_at(&self, b: u64) -> Option<(u32, u64)> {
        let mut t = self.late.itables.borrow_mut();
        if t.is_empty() {
            *t = (0..self.groups).map(|g| (self.inode_table(g), g)).collect();
            crate::sort::heap(&mut t);
        }
        let &(s, g) = t.get(t.partition_point(|x| x.0 <= b).checked_sub(1)?)?;
        let n = (self.ipg as u64 * self.inode_size as u64).div_ceil(self.bsize as u64);
        (b < s + n).then_some((g, b - s))
    }

    /// コミットできなかった: 見せた大きさを、前のものに
    pub(super) fn late_undo(&self, fixed: Fixed) {
        for (ino, size) in fixed.was {
            self.late.grown.store(0, Ordering::Relaxed);
            self.late_grow(ino, size);
        }
    }

    // ---- 中身だけの回 ----

    /// コミットの前に: いまの書き残し (who があれば、そのファイルのだけ) を、中身だけの回に分けて書く。少なければ、コミットと
    /// いっしょに書くように覚えておくだけ (Cache::must)
    pub(super) fn write_ahead(&self, who: Option<u32>) -> Result<(), i64> {
        // そのファイルの木は、先に眠って読む (下でたどるときは眠れない)
        who.inspect(|&ino| self.read_tree(ino));
        // 切りつめで放したブロックの片づけが先 (放したものの中身は書かない)
        self.drain_forgets();
        self.take_fast_writes();
        let mut p = Ranges::default();
        let one = who.is_some_and(|ino| self.file_blocks(ino, &mut p));
        let mut todo = self.unwritten_in(one.then_some(&p));
        if todo.blocks() <= FEW_BLOCKS as u64 {
            self.cache.borrow_mut().must.take_from(&mut todo);
            return Ok(());
        }
        self.data_rounds(todo, if who.is_none() { Ahead::All } else { Ahead::File })
    }

    /// ファイル ino の木を、眠って読む
    fn read_tree(&self, ino: u32) {
        let mut left = FLUSH_READS;
        while left > 0 && self.read_first(&|| self.leaves_of(ino, &mut |_| ())) == Ok(true) {
            left -= 1;
        }
    }

    /// まだ書いていない中身のブロック (p があれば、その中の)。ほかの人が書いているところ (writeback) も: 途中でやめてゆずるか、しくじると、
    /// 書き残しにもどる
    fn unwritten_in(&self, p: Option<&Ranges>) -> Ranges {
        let c = self.cache.borrow();
        let Some(p) = p else {
            let mut t = Ranges::from_sorted(c.data.iter().copied());
            c.writeback.0.iter().for_each(|(&s, &e)| t.insert_range(s, e));
            return t;
        };
        let mut t = Ranges::from_sorted(p.0.iter().flat_map(|(&s, &e)| c.data.range(s..e).copied()));
        p.0.iter().for_each(|(&s, &e)| c.writeback.within(s, e).for_each(|(s, e)| t.insert_range(s, e)));
        t
    }

    /// 書きなおして閉じた人が、ユーザーへ戻る前に (Inode::write_closed_data): 次のコミットより先に書くものがたまりすぎていれば、書く
    pub(super) fn write_closed_data(&self) -> bool {
        if self.no_write() || self.late.closed.load(Ordering::Relaxed) <= self.late.closed_most.load(Ordering::Relaxed) || !crate::proc::may_throttle() {
            return false;
        }
        let _e = fs_lock();
        let inos: Vec<u32> = self.late.replaced.borrow().iter().copied().collect();
        let mut p = Ranges::default();
        for ino in inos {
            // (extent でないものと、読めないものは、次のコミットが書く)
            self.read_tree(ino);
            self.file_blocks(ino, &mut p);
        }
        self.drain_forgets();
        self.take_fast_writes();
        self.late.closed.store(0, Ordering::Relaxed);
        // (しくじったら、書き出しのスレッドがまた書いて、そこで知らせる)
        let _ = self.data_rounds(self.unwritten_in(Some(&p)), Ahead::Closed);
        true
    }

    /// だれかが fsync か sync をした: しばらく、先に書くものをためすぎない
    pub(super) fn late_hurry(&self) {
        self.late.hurry.store(crate::timer::coarse_ticks() + HURRY, Ordering::Relaxed);
    }

    /// todo を、中身だけの回に分けて書く
    fn data_rounds(&self, mut todo: Ranges, what: Ahead) -> Result<(), i64> {
        let mut last = crate::timer::coarse_ticks();
        self.late.writers.inc();
        let mut r = Ok(());
        while !todo.is_empty() && r.is_ok() && !(what == Ahead::Closed && crate::proc::current().killed) {
            r = self.data_round(&mut todo);
            // みなを書くのが長くかかるあいだも、5 秒ごとにコミットする (Linux の jbd2 の j_commit_interval)
            // (メタデータがたまって、書く人が待っているなら、もっと早く)
            let every = if self.backlog(&self.journal.borrow(), &self.cache.borrow(), 0).0 >= 2 { crate::timer::HZ / 5 } else { 5 * crate::timer::HZ };
            if r.is_ok() && what == Ahead::All && !todo.is_empty() && crate::timer::coarse_ticks() >= last + every {
                self.late.writers.dec();
                r = self.flush_inner(true, false, &Times { max: 0, ..Times::all() }).map(|_| ());
                self.late.writers.inc();
                last = crate::timer::coarse_ticks();
            }
        }
        self.late.writers.dec();
        // 中身だけの回が終わるのを待っているコミットへ (このあとすぐ自分もコミットする)
        crate::proc::wakeup(self.flush_chan());
        r
    }

    /// 中身だけの回をつづけている人がいるか
    pub(super) fn late_writing(&self) -> bool {
        self.late.writers.get() > 0
    }

    /// コミットしようとして待っている人がいるか
    pub(super) fn late_waiting(&self) -> bool {
        self.late.waiters.get() > 0
    }

    /// todo のはじめから ROUND ブロックまでの、まだ書いていない中身を、眠って書く。コミットはしない。書いたものは todo から外す。
    /// コミットを待っている人がいれば、State::until でやめてゆずる
    fn data_round(&self, todo: &mut Ranges) -> Result<(), i64> {
        while self.flushing.get() != 0 || self.late.turn.get() == 0 && self.late.waiters.get() > 0 {
            crate::proc::sleep_io(self.flush_chan());
        }
        let mut gone = Ranges::default();
        let mut pages: Vec<(u64, *mut u8)> = Vec::new();
        {
            let mut c = self.cache.borrow_mut();
            let c = &mut *c;
            while pages.len() < ROUND
                && let Some((s, e)) = todo.0.pop_first()
            {
                let at = pages.len();
                let mut next = e;
                let mut map = c.map.range(s..e).peekable();
                for &b in c.data.range(s..e) {
                    if pages.len() == ROUND {
                        next = b;
                        break;
                    }
                    while map.next_if(|(k, _)| **k < b).is_some() {}
                    if let Some((_, &p)) = map.next_if(|(k, _)| **k == b) {
                        pages.push((b, p));
                    }
                }
                if next < e {
                    todo.0.insert(next, e);
                }
                for r in pages[at..].chunk_by(|a, b| a.0 + 1 == b.0) {
                    let (s, e) = (r[0].0, r[0].0 + r.len() as u64);
                    c.data.extract_if(s..e, |_| true).for_each(drop);
                    c.writeback.insert_range(s, e);
                    c.fresh.remove_range(s, e, |s, e| gone.insert_range(s, e));
                }
            }
        }
        if pages.is_empty() {
            return Ok(());
        }
        self.flushing.set(1);
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        let t0 = crate::timer::uptime_ns();
        let (lanes, most) = self.lanes();
        let runs = crate::blkq::runs(pages.len(), most, |k| pages[k].0);
        let r = crate::blkq::many_while(
            runs.len(),
            lanes,
            &|i| i == 0 || self.late.waiters.get() == 0 || crate::timer::uptime_ns() < self.late.until.get(),
            &|i| {
                let run = &pages[runs[i].clone()];
                let ptrs: Vec<*mut u8> = run.iter().map(|&(_, p)| p).collect();
                crate::blkcg::paid(|| crate::block::write_pages_wait(&self.disk, run[0].0 * spb, &ptrs, self.bsize))
            },
        );
        // (しくじったら、書けたものもまた書く)
        let done = r.map_or(0, |n| runs[..n].last().map_or(0, |r| r.end));
        if done > 0 {
            // ディスクの速さ (Linux の wb_update_write_bandwidth): 8 回ほどでならす
            let ns = (crate::timer::uptime_ns() - t0) / done as u64;
            self.block_ns.set(if self.block_ns.get() == 0 { ns } else { (self.block_ns.get() * 7 + ns) / 8 }.max(1));
            self.late.closed_most.store(((CLOSED_NS / self.block_ns.get()) as usize).max(FEW_BLOCKS), Ordering::Relaxed);
        }
        self.flushing.set(0);
        if crate::timer::uptime_ns() >= self.late.until.get() {
            self.late.turn.set(0);
        }
        {
            let mut c = self.cache.borrow_mut();
            c.writeback_done();
            c.yields += (self.late.waiters.get() > 0 && self.late.turn.get() == 0) as u64;
            c.written_data += done as u64;
            c.data_rounds += 1;
            // 書かなかったもの: 印を戻す
            for &(b, _) in &pages[done..] {
                c.data_back(b, &gone);
                todo.insert(b);
            }
        }
        crate::proc::wakeup(self.flush_chan());
        r.map(|_| ())
    }

    /// コミットが終わった (t0 に始めた): 中身だけの回の番に。かかった時間だけ
    pub(super) fn commit_done(&self, t0: u64) {
        let now = crate::timer::uptime_ns();
        self.late.until.set(now + (now - t0).clamp(TURN_MIN, TURN_MAX));
        self.late.turn.set(1);
    }

    /// ほかの書き出しが終わるのを待つ (眠って)。待つあいだに、ここまでに書いたものがみな入る書き出しが終わったら、その答え
    /// (時刻だけのもの (Cache::times) は、入っていないことがある: only のブロックか、0 ならみな、のこっていないこと)
    pub(super) fn flush_turn(&self, data: bool, only: u64) -> Option<Result<bool, i64>> {
        let next = self.flush_seq.get() + 1;
        let mut r = None;
        self.late.waiters.inc();
        while self.flushing.get() != 0 || self.late.turn.get() == 1 && self.late.writers.get() > 0 {
            crate::proc::sleep_io(self.flush_chan());
            let (seq, done) = self.flush_done.get();
            let clean = |t: &BTreeSet<u64>| if only == 0 { t.is_empty() } else { !t.contains(&only) };
            if seq >= next && (data || clean(&self.cache.borrow().times)) {
                r = Some(done);
                break;
            }
        }
        self.late.waiters.dec();
        r
    }
}

impl Cache {
    /// 眠って書く書き出しが終わった: writeback に入れるのはそれだけで、1 度に 1 つ (みなそれのもの)
    pub(super) fn writeback_done(&mut self) {
        self.writeback.clear();
        for p in core::mem::take(&mut self.wb_held) {
            kalloc::put(p);
        }
    }

    /// 書けなかった (書かなかった) 中身のブロック b の印を戻す (中身はキャッシュにある。そのあと書きかえられたものには、もう印が
    /// ついている。捨てたブロックは戻さない)。gone は、そのときに fresh から外したもの
    pub(super) fn data_back(&mut self, b: u64, gone: &Ranges) {
        if self.map.contains_key(&b) && !self.dirty.contains(&b) {
            self.data.insert(b);
            if gone.contains(b) {
                self.fresh.insert(b);
            }
        }
    }
}
