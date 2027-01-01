// ext2 / ext4。書きかえたブロックは印をつけておき、操作の終わりにまとめて書き出す
//
// 読み書きできるもの: 直接/間接ブロック (ext2)、extents・64bit・flex_bg・
// metadata_csum (crc32c)・未初期化グループ (ext4)、filetype、sparse_super、large_file
// ext4 のジャーナル (jbd2) を使う: メタデータはジャーナルに書いてから本当の場所へ
// (data=ordered: ファイルの中身は先に直接)。マウントのときに残っていれば再生する (jbd2.rs)。
// htree で索引のついたディレクトリは、索引を保ったまま名前を足す (htree.rs)。
use crate::cell::StoreMb;
use crate::kalloc;
use crate::lastwords::Wait;
use crate::memlayout::PGSIZE;
use crate::tmpfs::statfs_bytes;
use crate::vfs::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;
use crate::cell::RefCell;
use core::cell::Cell;
use core::mem::ManuallyDrop;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

// ---- ext4 のロック ----
// ロックそのもの (fs_lock、fs_lock_shared。眠るときに手放す) は smp.rs (大きなロックのとなり: core)。ここはその中の分け方
// 取る順は 大きなロック → ext4 のロック → DIR_LOCKS → ALLOC → BOOK → META_BOOK → NAME_BOOK → fd の表ごとのスピンロック
use crate::smp::{fs_lock, fs_lock_shared};

/// いっしょに持つものどうしの、ディレクトリごとのロック (dir の inode の番号で分ける。同じ箱のほかのディレクトリとは
/// 1 つずつ): そのディレクトリのブロックと inode を、なめてから書きかえるまで
static DIR_LOCKS: [crate::spinlock::SpinLock<()>; 64] = [const { crate::spinlock::SpinLock::new(()) }; 64];

const _: () = assert!(DIR_LOCKS.len() == RESV_SLOTS);

// [lockless]
fn dir_lock(dir: u32) -> crate::spinlock::Guard<'static, ()> {
    DIR_LOCKS[dir as usize % DIR_LOCKS.len()].lock()
}

/// いっしょに持つものどうしのロック (帳簿): ExtFs の Shared をさわるあいだと、inode とブロックを取る・返すあいだ。
/// 持ち主は CPU で、重ねて取れる (中で眠らない)。ひとりで持っているとき (やロックの外) は取らない: いっしょに持つ
/// ものはいない。順 (rank) の小さいものから取る (大きいものを持ったまま小さいものを取ろうとすると panic)
struct BookLock {
    owner: AtomicUsize,
    depth: AtomicUsize,
    rank: usize,
    /// 待っている CPU の数 (放すときに 0 でなければ sev で起こす)
    waiting: AtomicUsize,
}

/// inode とブロックを取る・返すあいだ (ビットマップ、グループディスクリプタ、スーパーブロックの数と、その書き出しの印:
/// 選んでから印をつけるまで)
static ALLOC: BookLock = BookLock::new(1);
/// ブロックのキャッシュの書いた印、ExtInode の数、orphan などの表、ジャーナル、Rc<ExtFs> の数
static BOOK: BookLock = BookLock::new(2);
/// meta() の覚え
static META_BOOK: BookLock = BookLock::new(3);
/// 名前の覚え
static NAME_BOOK: BookLock = BookLock::new(4);

/// CPU ごとの、いま持っている帳簿のロック (rank のビット)
static BOOKS_HELD: [AtomicUsize; crate::smp::MAXCPU] = [const { AtomicUsize::new(0) }; crate::smp::MAXCPU];

struct BookGuard(Option<&'static BookLock>);

impl BookLock {
    const fn new(rank: usize) -> Self {
        BookLock { owner: AtomicUsize::new(0), depth: AtomicUsize::new(0), rank, waiting: AtomicUsize::new(0) }
    }

    fn take(&'static self) -> BookGuard {
        let c = crate::smp::id();
        if !crate::smp::fs_shared_here() {
            // ext4 のロックを持たずに来ると、いっしょに持っているほかの CPU と同じ表をさわる
            debug_assert!(crate::smp::fs_owned_here(), "extfs: book lock {} wanted without the ext4 lock", self.rank);
            return BookGuard(None);
        }
        let me = c + 1;
        if self.owner.load(Ordering::Relaxed) == me {
            self.depth.store(self.depth.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
            return BookGuard(Some(self));
        }
        let held = BOOKS_HELD[c].load(Ordering::Relaxed);
        if held >> self.rank != 0 {
            panic!("extfs: book lock {} taken while holding {:#x}", self.rank, held);
        }
        if self.owner.compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed).is_err() {
            // 待つあいだは wfe で (大きなロックや ext4 のロックと同じ: 回りつづけると、TCG では持っている CPU まで遅くなる)。
            // 数を足してから取りなおし、放す側は 0 にしてから数を見る (どちらかが相手を見る)
            // 中はみな短いので、まず少し回る (wfe で眠ると、起きるまでが持つ時間より長い)。それでも取れなければ wfe で
            let mut got = false;
            for _ in 0..SPIN_BEFORE_WFE {
                core::hint::spin_loop();
                if self.owner.load(Ordering::Relaxed) == 0 && self.owner.compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                    got = true;
                    break;
                }
            }
            if !got {
                self.waiting.fetch_add(1, Ordering::SeqCst);
                let mut w = Wait::new();
                while self.owner.compare_exchange(0, me, Ordering::SeqCst, Ordering::Relaxed).is_err() {
                    w.rest();
                }
                self.waiting.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.depth.store(1, Ordering::Relaxed);
        BOOKS_HELD[c].store(held | 1 << self.rank, Ordering::Relaxed);
        BookGuard(Some(self))
    }
}

// [lockless]
fn book() -> BookGuard {
    BOOK.take()
}

impl BookLock {
    /// この CPU が持っているか
    // [lockless]
    fn mine(&self) -> bool {
        self.owner.load(Ordering::Relaxed) == crate::smp::id() + 1
    }
}

/// 帳簿のロックを待つとき、wfe で眠る前に回る数
const SPIN_BEFORE_WFE: usize = 2000;

/// 帳簿 (BOOK) につける、ブロックのキャッシュの印 (Cache の dirty / data / lazy_csum)。大きなロックなしの書きたし
/// (fast_append) のあいだは CPU ごとにためて、終わりに 1 度だけ BOOK を取ってつける (MarkBatch: 1 回の書きたしで BOOK を
/// 9 度取り、4 つの CPU がそこに並んでいた)。いっしょに持っているあいだは、印を見るもの (書き出し、捨てる) はひとりで
/// 持つときだけなので、おくれても見る人はいない (書き出すころかの数だけ少し古い)
#[derive(Clone, Copy)]
enum Mark {
    /// modify_block: メタデータとして書く (data から外して dirty に。あとで計算するチェックサムも外す)
    Meta(u64),
    /// put_inode: メタデータだが、変わったのは inode の時刻だけ (Cache の times)
    Time(u64),
    /// modify_data_block: 中身として書く (dirty から外して data に)
    Data(u64),
    /// ディレクトリか extent の葉 (ino, generation) のチェックサムは写すときに
    Lazy(u64, u32, u32, Later),
}

const MARKS_MAX: usize = 48;

/// 印といっしょにためる、放したブロックのつづきの数 (根だけの extent の木は 4 つまで)
const GONE_MAX: usize = 4;

struct Marks {
    on: bool,
    n: usize,
    m: [Mark; MARKS_MAX],
    /// 放したブロック (free_blocks): キャッシュの片づけも、印をつけたあとに、同じ 1 度の BOOK で
    gone: (usize, [(u64, u64); GONE_MAX]),
}

/// CPU ごとのためた印 (その CPU だけが、割り込みを止めて、いっしょに持っているあいだにさわる)
struct CpuMarks(core::cell::UnsafeCell<Marks>);
unsafe impl Sync for CpuMarks {}
static MARKS: [CpuMarks; crate::smp::MAXCPU] = [const { CpuMarks(core::cell::UnsafeCell::new(Marks { on: false, n: 0, m: [Mark::Data(0); MARKS_MAX], gone: (0, [(0, 0); GONE_MAX]) })) }; crate::smp::MAXCPU];

// [lockless]
fn my_marks() -> &'static mut Marks {
    unsafe { &mut *MARKS[crate::smp::id()].0.get() }
}

/// ためている印を落とすときにつける (fast_append の書きかえるあいだ)
struct MarkBatch<'a>(&'a ExtFs);

impl<'a> MarkBatch<'a> {
    // [lockless]
    fn new(fs: &'a ExtFs) -> Self {
        let m = my_marks();
        m.on = true;
        m.n = 0;
        MarkBatch(fs)
    }

    /// いっしょに持っているときだけためる (作る・消す): ひとりで持つものは、ブロックを返して印を外し、きれいなブロックを表から捨てる
    // [lockless]
    fn shared(fs: &'a ExtFs) -> Option<Self> {
        shared_here().then(|| MarkBatch::new(fs))
    }
}

impl Drop for MarkBatch<'_> {
    // [lockless]
    fn drop(&mut self) {
        let m = my_marks();
        m.on = false;
        if m.n + m.gone.0 > 0 {
            let mut c = self.0.cache.borrow_mut();
            m.m[..m.n].iter().for_each(|&x| c.apply(x));
            m.gone.1[..m.gone.0].iter().for_each(|&(s, e)| c.freed_all(s, e));
            (m.n, m.gone.0) = (0, 0);
        }
    }
}

impl Drop for BookGuard {
    fn drop(&mut self) {
        if let Some(l) = self.0 {
            let d = l.depth.load(Ordering::Relaxed);
            if d > 1 {
                l.depth.store(d - 1, Ordering::Relaxed);
            } else {
                let c = crate::smp::id();
                BOOKS_HELD[c].store(BOOKS_HELD[c].load(Ordering::Relaxed) & !(1 << l.rank), Ordering::Relaxed);
                l.owner.store_mb(0);
                if l.waiting.load(Ordering::SeqCst) != 0 {
                    crate::smp::sev();
                }
            }
        }
    }
}

/// この CPU が ext4 のロックをいっしょに持っている。そのあいだブロックのキャッシュの表を変えるのは、map_edit の中で、足すのが
/// 大きなロックなしの書きたし (fast_append) の新しくとったブロック、捨てるのがだれも使っていないファイルを消したとき
/// (fast_unlink) の中身のブロックだけ: ほかの CPU が引いて使っているページは、なくならない
// [lockless]
fn shared_here() -> bool {
    crate::smp::fs_shared_here()
}

/// いっしょに持つものが、ブロックのキャッシュの表 (Cache::map) を帳簿のロックなしで引いているか (shared_lookup。CPU
/// ごとに、ほかの CPU とキャッシュの行を分けて: 引くたびに 1 つの数をみなで足し引きすると、行がとびまわる) と、表を
/// 変えている印 (map_edit)。表は BTreeMap なので、変えているあいだに引くと、外した節をたどる
#[repr(align(64))]
struct Reading(AtomicUsize);
static MAP_READERS: [Reading; crate::smp::MAXCPU] = [const { Reading(AtomicUsize::new(0)) }; crate::smp::MAXCPU];
static MAP_EDIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// いっしょに持っているあいだに表を変える (fast_append の新しいブロック。帳簿のロック BOOK の中で: 変えるのは 1 人):
/// 印を立ててから、どの CPU も引いていないのを待ち、終わるまで新しく引かせない
// [lockless]
fn map_edit<T>(f: impl FnOnce() -> T) -> T {
    MAP_EDIT.store_mb(true);
    let mut w = Wait::new();
    for r in &MAP_READERS {
        while r.0.load(Ordering::SeqCst) != 0 {
            w.spin();
        }
    }
    let r = f();
    MAP_EDIT.store(false, Ordering::Release);
    r
}


/// ExtFs の中の、いっしょに持つものも変えるもの (RefCell と同じ使いかた): いっしょに持っているあいだは、借りている
/// あいだ帳簿のロックを持つ
struct Shared<T>(RefCell<T>, &'static BookLock);

struct SharedRef<'a, T> {
    r: crate::cell::Ref<'a, T>,
    _b: BookGuard,
}

struct SharedMut<'a, T> {
    r: crate::cell::RefMut<'a, T>,
    _b: BookGuard,
    /// 表が取るものは、書いた人のものでない
    _c: crate::heap::Common,
}

impl<T> Shared<T> {
    /// 帳簿 (BOOK) で守るもの
    const fn new(v: T) -> Self {
        Shared(RefCell::new(v), &BOOK)
    }

    /// ほかの帳簿のロックで守るもの
    const fn with(v: T, l: &'static BookLock) -> Self {
        Shared(RefCell::new(v), l)
    }

    fn borrow(&self) -> SharedRef<'_, T> {
        let b = self.1.take();
        SharedRef { r: self.0.borrow(), _b: b }
    }

    fn borrow_mut(&self) -> SharedMut<'_, T> {
        let b = self.1.take();
        SharedMut { r: self.0.borrow_mut(), _b: b, _c: crate::heap::common() }
    }

    /// 帳簿のロックなしで見る: 変えるのがひとりで持つものだけの表 (orphans、linkable、swapfiles、cutting) を、ext4 のロックを
    /// (いっしょにでも) 持って
    // [lockless]
    fn still(&self) -> &T {
        debug_assert!(shared_here() || crate::smp::fs_owned_here());
        // SAFETY: 上のとおり、持っているあいだは変わらない
        unsafe { &*self.0.as_ptr() }
    }

    /// borrow_mut と同じだが、だれかが借りている途中なら None (ExtFs::shrink: メモリを空けるところは、ext4 の中から
    /// 来ているかもしれない)
    fn try_borrow_mut(&self) -> Option<SharedMut<'_, T>> {
        let b = self.1.take();
        Some(SharedMut { r: self.0.try_borrow_mut().ok()?, _b: b, _c: crate::heap::common() })
    }
}

impl<T> core::ops::Deref for SharedRef<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.r
    }
}

impl<T> core::ops::Deref for SharedMut<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.r
    }
}

impl<T> core::ops::DerefMut for SharedMut<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.r
    }
}

/// ExtFs の中の数 (Cell と同じ使いかた。いっしょに持つものも足すので atomic)
struct ACell(AtomicU64);

impl ACell {
    const fn new(v: u64) -> Self {
        ACell(AtomicU64::new(v))
    }
    fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
    fn set(&self, v: u64) {
        self.0.store(v, Ordering::Relaxed)
    }
    // [lockless]
    fn inc(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    // [lockless]
    fn dec(&self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// ルートの ext4 (ExtFs::root が 1 度だけ入れる。それからは変えない)
static ROOT_FS: crate::cell::Once<Rc<ExtFs>> = crate::cell::Once::new();

#[path = "htree.rs"]
mod htree;
#[path = "jbd2.rs"]
mod jbd2;
#[path = "extlate.rs"]
mod late;
#[path = "extmount.rs"]
mod more;
use crate::block::FsDisk;
pub use more::mount_dev;
use more::{by_id, others, Want, BAD_ROOT, READ_ERROR, WRITE_ERROR};

const MAGIC: u16 = 0xef53;
const ROOT_INO: u32 = 2;
/// 覚えておくブロックの数: いつも覚えてよい数 (RAM の 1/8 まで)。書いていない中身の上限 (dirty_base の 1/4) もこれから
const CACHE_BLOCKS: usize = 16384;
/// alloc_block_run がさがす、つづいた空きの長さの上限 (ブロック。4 KiB なら 8 MiB: Linux の mballoc の上限と同じ)
const RUN_MAX: u64 = 2048;
/// fallocate と切りつめが、ext4 のロックを放さずにつづける長さ (ExtFs::ext_prealloc、ExtInode::punch_some と cut_blocks)
const HOLD_NS: u64 = 500_000;
/// 切りつめと穴あけが、時刻を見ずに外すブロックの数 (ExtFs::tail と span)
const CUT_BLOCKS: u64 = 4096;
/// alloc_block_run が、つづいた空きをさがして見るグループのビットマップの数
const RUN_GROUPS: u32 = 8;
/// そのうち、ビットマップがキャッシュにあるグループだけからさがすときに、見て回るグループの数 (ExtFs::find_run)
const CACHED_GROUPS: u32 = 256;
/// 小さいファイル (はじめの write がこれより少ないブロックのもの。Linux の mballoc の mb_stream_req) は、inode の場所に
/// よらず、SMALL_RUN つづいて空いたところに作った順に詰める (ExtFs::small)
const SMALL: u32 = 16;
/// およそ 2 MiB (Linux の mb_group_prealloc は 512)。2 のべきでないのは、alloc_block_run がべきならそろえたところだけを見るので
const SMALL_RUN: u32 = 500;
/// ファイルを読むとき、まとめて読むバイト数 (Linux の read_ahead_kb の既定) と、つづけて読むときのその上限 (ExtFs::window)
const AROUND: usize = 128 << 10;
const AHEAD_MAX: usize = 512 << 10;
/// inode の表を、まとめて読むブロックの数
const READ_AHEAD: usize = 32;
/// Blocks のページの札 (kalloc::set_tag) で、先読みしてから 1 度も見ていないブロックの印
const AHEAD: u64 = 1 << 63;
/// 書き出しが、先に読むものを読みなおす回数 (ready_flush)
const FLUSH_READS: usize = 64;
/// ready が、消す・切りつめるファイルのつづいたところを見る数
const READY_RUNS: usize = 1024;
/// noio (RWF_NOWAIT) と io_restart でキャッシュになかったときの答え
const NOIO_EAGAIN: i64 = 11;

// [lockless]
fn dirty_base(bsize: usize) -> usize {
    CACHE_BLOCKS.min(crate::memlayout::ram_size() / 8 / bsize).max(64)
}

/// 書いていない中身 (data) をためてよい数 (ブロック)。こえたら書き出しのスレッドを起こし、1.5 倍から 2 倍で書く人を待たせる。
/// 使えるメモリ (空きのページと、覚えているブロック: Linux の global_dirtyable_memory) の 1/10 (Linux の
/// dirty_background_ratio。2 倍は dirty_ratio の 20%)。少なくとも dirty_base の 1/4 (前はいつもこれ: 16 MiB で、4 つの
/// プロセスが大きく書くと書き出しとディスクを待ってほとんど伸びなかった)。すぐに切りつめたり消したりするもの (一時の
/// ファイル) はディスクに行かずにすむ (切りつめと消すのは、書いていない中身の印を捨てる: forget_blocks)。5 秒たてば
/// いつも書き出す (maybe_flush、dirty_level) のは同じ。使えるメモリがすこししかないときは、その 1/4 まで (書いていないものは
/// 捨てられない)
// [lockless]
fn data_limit(bsize: usize, cached: usize) -> usize {
    let avail = crate::kalloc::nfree() * crate::memlayout::PGSIZE / bsize + cached;
    (avail / 10).max(data_least(bsize).min(avail / 4)).max(64)
}

// [lockless]
fn data_least(bsize: usize) -> usize {
    (dirty_base(bsize) / 4).max(512)
}

/// 書いていない中身がこれまでなら、書く人を待たせない (data_limit の 1.5 倍: Linux の dirty_freerun_ceiling)
// [lockless]
fn no_wait(limit: usize) -> usize {
    limit + limit / 2
}

/// 覚えておくブロックの数の上限: RAM の半分まで (Linux のページキャッシュのように、空いたメモリを使う。前は 64 MiB までで、
/// tar で展開したばかりの木 (zig の 2 万のファイル) を cp -r すると、中身をみなディスクから読みなおしていた)。メモリが
/// 足りなくなれば vm::reclaim の shrinker が捨てる
// [lockless]
fn cache_limit(bsize: usize) -> usize {
    (crate::memlayout::ram_size() / 2 / bsize).max(dirty_base(bsize))
}

/// ブロックを 1 つ足す前に、古いものを 1 つ捨てるか: 上限か、dirty_base をこえていて空きのページが RAM の 1/16 を割った
/// とき (ほかのもの (パイプ、ソケット、ページ表) のために空きを残す: それらは足りなくても回収しない)
// [lockless]
fn cache_full(len: usize, bsize: usize) -> bool {
    len >= cache_limit(bsize) || (len >= dirty_base(bsize) && crate::kalloc::nfree() < crate::memlayout::ram_size() / 16 / crate::memlayout::PGSIZE)
}
/// キャッシュに入れるページを、いまのタスクの memory の入れものに (Linux の filemap_add_folio の charge。上限は見ない:
/// こえたらユーザーへ戻る前に入れものの中を回収する。入れもののないタスクと、カーネルのスレッド (書き出し) はなにもしない)
// [lockless]
fn charge_file(p: *mut u8) {
    crate::memcg::charge(p, crate::memcg::FILE, crate::memcg::Limit::None);
}
const EROFS: i64 = 30;
const EFBIG: i64 = 27;

// 機能の印
const COMPAT_SPARSE_SUPER2: u32 = 0x200;
const INCOMPAT_FILETYPE: u32 = 0x2;
const INCOMPAT_RECOVER: u32 = 0x4;
const INCOMPAT_EXTENTS: u32 = 0x40;
const INCOMPAT_64BIT: u32 = 0x80;
const INCOMPAT_FLEX_BG: u32 = 0x200;
const INCOMPAT_CSUM_SEED: u32 = 0x2000;
const INCOMPAT_LARGEDIR: u32 = 0x4000;
const RO_SPARSE_SUPER: u32 = 0x1;
const RO_LARGE_FILE: u32 = 0x2;
const RO_HUGE_FILE: u32 = 0x8;
const RO_GDT_CSUM: u32 = 0x10;
const RO_DIR_NLINK: u32 = 0x20;
/// リンクの数の上限 (EXT4_LINK_MAX)
const LINK_MAX: u16 = 65000;
const EMLINK: i64 = 31;
const RO_EXTRA_ISIZE: u32 = 0x40;
const RO_METADATA_CSUM: u32 = 0x400;
/// inode の i_projid (Linux で作ったもの。aios は、この印がなくても番号を使う: Raw::projid)
const RO_PROJECT: u32 = 0x2000;
const INCOMPAT_READ: u32 = INCOMPAT_FILETYPE | INCOMPAT_RECOVER | INCOMPAT_EXTENTS | INCOMPAT_64BIT | INCOMPAT_FLEX_BG | INCOMPAT_CSUM_SEED | INCOMPAT_LARGEDIR;
const RO_WRITE: u32 = RO_SPARSE_SUPER | RO_LARGE_FILE | RO_HUGE_FILE | RO_DIR_NLINK | RO_EXTRA_ISIZE | RO_METADATA_CSUM | RO_PROJECT;

// inode の印
const INDEX_FL: u32 = 0x1000;
const HUGE_FILE_FL: u32 = 0x40000;
const EXTENTS_FL: u32 = 0x80000;
const INLINE_DATA_FL: u32 = 0x1000_0000;
const IMMUTABLE_FL: u32 = 0x10;
const APPEND_FL: u32 = 0x20;
// chattr の印 (Linux の fs/ext4/ext4.h)。変えられるもの、見えるもの、新しいものが親から受けつぐもの
const NODUMP_FL: u32 = 0x40;
const NOATIME_FL: u32 = 0x80;
const ENCRYPT_FL: u32 = 0x800;
const JOURNAL_DATA_FL: u32 = 0x4000;
const DIRSYNC_FL: u32 = 0x1_0000;
const TOPDIR_FL: u32 = 0x2_0000;
const VERITY_FL: u32 = 0x10_0000;
const DAX_FL: u32 = 0x200_0000;
const PROJINHERIT_FL: u32 = 0x2000_0000;
const CASEFOLD_FL: u32 = 0x4000_0000;
const FL_USER_MODIFIABLE: u32 = 0x624B_C0FF;
const FL_USER_VISIBLE: u32 = 0x725B_DFFF;
const FL_INHERITED: u32 = 0x6201_C4CF;

/// 種類に合わない印を落とす (Linux の ext4_mask_flags: ディレクトリはみな、ふつうのファイルはディレクトリだけの印のほか、
/// ほかは NODUMP と NOATIME だけ)
// [lockless]
fn mask_flags(mode: u32, flags: u32) -> u32 {
    match mode & S_IFMT {
        S_IFDIR => flags,
        S_IFREG => flags & !(DIRSYNC_FL | TOPDIR_FL | CASEFOLD_FL | PROJINHERIT_FL),
        _ => flags & (NODUMP_FL | NOATIME_FL),
    }
}

// グループの印
const BG_INODE_UNINIT: u16 = 0x1;
const BG_BLOCK_UNINIT: u16 = 0x2;

const EXT_MAGIC: u16 = 0xf30a;
const EXT_INIT_MAX_LEN: u32 = 32768;
/// 大きなロックなしの書きたし (ExtFs::fast_append) の 1 回の長さの上限。Linux と同じく 1 回の write は inode を 1 つずつ
/// 持って (dir_lock) まとめて書く (前は 64 KiB で、それより大きい write (dd bs=1M など) は大きなロックの道: 4 つのプロセス
/// で Linux の 4〜5 倍おそかった)
pub const FAST_APPEND_MAX: usize = 1024 * 1024;

/// 大きなロックなしの unlink が、ext4 のロックをいっしょに持ったまま返すファイルの大きさ (KiB まで)
const SHARED_FREE: u64 = 512;
/// ファイルの先取り (Linux の mballoc の inode の preallocation): 大きなロックなしの書きたし (fast_append) が ALLOC を取って
/// ブロックをとるとき、書く分のすぐあとにつづく空きも RESV_BLOCKS までビットマップでとっておき (グループとスーパーブロック
/// の空きの数も減らす)、次の書きたしはそこから ALLOC なしで使う (4 つの CPU が書きたすと、ALLOC を待つのが CPU の 17%
/// だった)。とってあるのはまだどのファイルのものでもないブロックなので、書き出し (flush_inner) のはじめにみな返す: ディスクに
/// 書くもの (ジャーナルのコミット) には先取りがない (電源が落ちても、だれのものでもないブロックがビットマップにのこらない)。
/// ふつうの道も、そのファイルの次のブロックが先取りのはじめなら、そこを使う (map)。とれなければ (ENOSPC) みな返してから
/// とりなおす
#[derive(Clone, Copy)]
struct Resv {
    ino: u32,
    /// [start, end) (start == end なら空)
    start: u64,
    end: u64,
}

const RESV_SLOTS: usize = 64;
const RESV_BLOCKS: u32 = 64;
/// 先取りのいちばん大きいもの (32 MiB: 1 MiB の write の 32 回分)
const RESV_MAX: u32 = 8192;
/// ディレクトリブロックの末尾にある、チェックサム用の偽のエントリ
const DIR_TAIL: usize = 12;
const DIR_TAIL_FT: u8 = 0xde;

// [lockless]
fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
// [lockless]
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
// [lockless]
fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
// [lockless]
fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

// [lockless]
fn now_secs() -> u32 {
    (now_ns() / SEC) as u32
}

/// こわれているところを見つけた (Linux の EFSCORRUPTED)
const EUCLEAN: i64 = 117;
/// s_state の「こわれている」 (Linux の EXT4_ERROR_FS)
const ERROR_FS: u16 = 2;
/// s_state の「きれいに外した」 (Linux の EXT4_VALID_FS)
const VALID_FS: u16 = 1;
const COMPAT_HAS_JOURNAL: u32 = 4;

/// こわれているところを見つけた数 (まだスーパーブロックに書いていないもの: note_broken) と、さいごのものの場所と時刻
struct Broken(AtomicUsize, core::sync::atomic::AtomicPtr<core::panic::Location<'static>>, core::sync::atomic::AtomicU32);

/// extent の木のいちばん深いもの (Linux の EXT4_MAX_EXTENT_DEPTH)
const EXT_MAX_DEPTH: u16 = 5;

/// スーパーブロックの、形を決めるところ。確かめてから使う (Linux の ext4_load_super、ext4_block_group_meta_init、
/// ext4_geometry_check)。ジャーナルの再生のあとにも、変わっていないかを見る
#[derive(PartialEq)]
struct Geo {
    bsize: usize,
    inode_size: usize,
    desc_size: usize,
    blocks: u64,
    first: u64,
    bpg: u32,
    ipg: u32,
    groups: u32,
    csum: bool,
    extents: bool,
    /// チェックサムの種 (Linux の s_csum_seed)
    seed: u32,
    /// 書けない機能
    strange: u32,
}

/// ジャーナルを再生したら、形が変わった (大きさを変えているとちゅうで止まったもの): もう 1 度はじめからマウントする
const RESHAPED: &str = "the journal changed the shape of the file system";

impl Geo {
    /// sectors は区画の大きさ
    fn of(sb: &[u8], sectors: u64) -> Result<Geo, &'static str> {
        if u16_at(sb, 56) != MAGIC {
            return Err("not ext2/ext4");
        }
        let incompat = u32_at(sb, 96);
        if incompat & !INCOMPAT_READ != 0 {
            return Err("unsupported ext4 features (meta_bg, inline_data, encrypt ...)");
        }
        let csum = u32_at(sb, 100) & RO_METADATA_CSUM != 0;
        if csum && (sb[0x175] != 1 || crc32c(!0, &sb[..0x3fc]) != u32_at(sb, 0x3fc)) {
            return Err("superblock checksum does not match");
        }
        if u32_at(sb, 24) > 2 {
            return Err("block size too large");
        }
        let bsize = 1024usize << u32_at(sb, 24);
        if u32_at(sb, 28) != u32_at(sb, 24) {
            return Err("cluster size is not the block size");
        }
        let inode_size = if u32_at(sb, 76) == 0 { 128 } else { u16_at(sb, 88) as usize };
        if !inode_size.is_power_of_two() || inode_size < 128 || inode_size > bsize {
            return Err("bad inode size");
        }
        if u32_at(sb, 76) != 0 && !(11..=u32_at(sb, 0)).contains(&u32_at(sb, 84)) {
            return Err("bad first inode");
        }
        let bit64 = incompat & INCOMPAT_64BIT != 0;
        let desc_size = if bit64 { u16_at(sb, 0xfe) as usize } else { 32 };
        if !desc_size.is_power_of_two() || desc_size > 1024 || (bit64 && desc_size < 64) {
            return Err("bad group descriptor size");
        }
        let blocks = u32_at(sb, 4) as u64 | if bit64 { (u32_at(sb, 0x150) as u64) << 32 } else { 0 };
        let first = u32_at(sb, 20) as u64;
        let (bpg, ipg) = (u32_at(sb, 32), u32_at(sb, 40));
        if first != (bsize == 1024) as u64 || blocks <= first {
            return Err("bad first data block");
        }
        // 区画より大きい (Linux の "block count exceeds size of device")
        if blocks > sectors / (bsize / crate::block::SECTOR) as u64 {
            return Err("larger than the disk");
        }
        if bpg == 0 || bpg as usize > bsize * 8 || (ipg as usize) < bsize / inode_size || ipg as usize > bsize * 8 {
            return Err("bad group size");
        }
        let groups = (blocks - first).div_ceil(bpg as u64);
        // 数のとおりか、グループの表が 1 つのグループに入るか
        if groups * ipg as u64 != u32_at(sb, 0) as u64 {
            return Err("bad inode count");
        }
        if groups * desc_size as u64 > (bpg as u64).saturating_sub(1) * bsize as u64 || first + 1 + (groups * desc_size as u64).div_ceil(bsize as u64) > blocks {
            return Err("too many groups");
        }
        if u16_at(sb, 0xce) as usize > bsize / 4 {
            return Err("too many reserved GDT blocks");
        }
        let seed = if incompat & INCOMPAT_CSUM_SEED != 0 { u32_at(sb, 0x270) } else { crc32c(!0, &sb[0x68..0x78]) };
        let ro_compat = u32_at(sb, 100);
        let strange = ro_compat & !RO_WRITE & if csum { !RO_GDT_CSUM } else { !0 };
        Ok(Geo { bsize, inode_size, desc_size, blocks, first, bpg, ipg, groups: groups as u32, csum, extents: incompat & INCOMPAT_EXTENTS != 0, seed, strange })
    }
}

/// (はじめ, 終わりの次) を並べて、となりをつなぐ。重なっていれば None
fn join_runs(mut v: Vec<(u64, u64)>) -> Option<Vec<(u64, u64)>> {
    crate::sort::heap(&mut v);
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (s, e) in v {
        match out.last_mut() {
            Some(l) if s < l.1 => return None,
            Some(l) if s == l.1 => l.1 = e,
            _ => out.push((s, e)),
        }
    }
    out.shrink_to_fit();
    Some(out)
}

/// ディレクトリのブロック d の o の項目 (inode、rec_len、名前の長さ、種類)。こわれていれば None (Linux の
/// ext4_check_dir_entry: 短い、4 の倍数でない、名前より短い、ブロックをこえる、のこりが項目に足りない、inode の番号が大きい)
// [lockless]
fn dirent(d: &[u8], o: usize, end: usize, inodes: u32) -> Option<(u32, usize, usize, u8)> {
    if o + 8 > end {
        return None;
    }
    let (i, rl, nl, ft) = (u32_at(d, o), u16_at(d, o + 4) as usize, d[o + 6] as usize, d[o + 7]);
    let next = o + rl;
    let bad = rl < rec_len_for(1) || rl % 4 != 0 || rl < rec_len_for(nl) || next > end || (next != end && next + rec_len_for(1) > end) || i > inodes;
    (!bad).then_some((i, rl, nl, ft))
}

const SEC: u64 = 1_000_000_000;
// inode の時刻の場所 (Raw::time と set_time)
const ATIME: usize = 8;
const CTIME: usize = 12;
const MTIME: usize = 16;
/// i_crtime (作った時刻。大きな inode だけ: 128 + i_extra_isize の中にあれば)
const CRTIME: usize = 0x90;

/// inode につける、いまの時刻 (UNIX ns。粗い時計: tick ごとに進む)
// [lockless]
fn now_ns() -> u64 {
    crate::timer::coarse_epoch_ns()
}

// ---- crc32c (Castagnoli)。Linux の crc32c と同じく、最後の反転はしない ----

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x82f6_3b78 } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static CRC_TABLE: [u32; 256] = crc_table();

/// CRC32C (ext4 と jbd2 のチェックサム。はじめと終わりで反転はしない)。CPU に CRC32 の命令があれば
/// (ARMv8.1 からは必ず。ラズパイ 3/4 の A53/A72、QEMU、Apple の CPU にもある) 8 バイトずつ、なければ表で 1 バイトずつ
/// (表では 1 バイトに命令が 5 つほど: QEMU の TCG で 4 KiB のブロックに 100 us ほど)
// [lockless]
fn crc32c(crc: u32, data: &[u8]) -> u32 {
    if hw_crc() {
        unsafe { crate::arch::crc32c(crc, data) }
    } else {
        crc32c_table(crc, data)
    }
}

// [lockless]
fn crc32c_table(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = CRC_TABLE[((crc ^ b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    crc
}

/// CRC32 の命令を使うか (0: まだ見ていない、1: 使わない、2: 使う)。CPU に命令があるか (arch::has_crc32) を見て、
/// 表と同じ答えになるかも 1 度だけ確かめる (ずれたら ext4 のチェックサムがみなこわれるので)
static HW_CRC: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

// [lockless]
fn hw_crc() -> bool {
    use core::sync::atomic::Ordering::Relaxed;
    match HW_CRC.load(Relaxed) {
        2 => true,
        1 => false,
        _ => {
            // そろっていないところ、u64、のこりのどれも通るように、長さ 61 でずらして
            let probe: [u8; 64] = core::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(11));
            let has = crate::arch::has_crc32();
            let ok = has && unsafe { crate::arch::crc32c(!0, &probe[1..62]) } == crc32c_table(!0, &probe[1..62]);
            HW_CRC.store(if ok { 2 } else { 1 }, Relaxed);
            match (has, ok) {
                (true, true) => println!("extfs: crc32c with the CPU's CRC32 instructions"),
                (true, false) => println!("extfs: crc32c by table (the CPU's CRC32 instructions gave a different answer)"),
                _ => println!("extfs: crc32c by table (no CRC32 instructions)"),
            }
            ok
        }
    }
}

/// あとで計算するチェックサム (Cache::lazy_csum) の種類
#[derive(Clone, Copy)]
enum Later {
    Dir,
    Extent,
}

/// ブロックの番号の集まりを、続いたところ (はじめ → 終わりの次) で覚える (大きなファイルを消しても小さい)
#[derive(Default)]
struct Ranges(BTreeMap<u64, u64>);

impl Ranges {
    fn insert(&mut self, b: u64) {
        self.insert_range(b, b + 1);
    }

    /// [s, e) を足す (重なるもの、となりあうものとはひとつに)
    // [lockless]
    fn insert_range(&mut self, mut s: u64, mut e: u64) {
        if let Some((&ps, &pe)) = self.0.range(..=s).next_back()
            && pe >= s
        {
            s = ps;
            e = e.max(pe);
            self.0.remove(&ps);
        }
        while let Some((&ns, &ne)) = self.0.range(s..=e).next() {
            e = e.max(ne);
            self.0.remove(&ns);
        }
        self.0.insert(s, e);
    }

    /// [s, e) を外す。あったところを had に
    // [lockless]
    fn remove_range(&mut self, s: u64, e: u64, mut had: impl FnMut(u64, u64)) {
        if let Some((&ps, &pe)) = self.0.range(..s).next_back()
            && pe > s
        {
            self.0.insert(ps, s);
            had(s, pe.min(e));
            if pe > e {
                self.0.insert(e, pe);
                return;
            }
        }
        while let Some((&ns, &ne)) = self.0.range(s..e).next() {
            self.0.remove(&ns);
            had(ns, ne.min(e));
            if ne > e {
                self.0.insert(e, ne);
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    fn contains(&self, b: u64) -> bool {
        self.0.range(..=b).next_back().is_some_and(|(_, &e)| b < e)
    }

    /// ブロックの数
    fn blocks(&self) -> u64 {
        self.0.iter().map(|(&s, &e)| e - s).sum()
    }

    /// 番号の順に並んだ (同じものはない) ブロックから (つづいたところを 1 つにして、木はいっぺんに作る)
    fn from_sorted(bs: impl Iterator<Item = u64>) -> Ranges {
        let mut runs: Vec<(u64, u64)> = Vec::new();
        for b in bs {
            match runs.last_mut() {
                Some(r) if r.1 == b => r.1 = b + 1,
                _ => runs.push((b, b + 1)),
            }
        }
        Ranges(runs.into_iter().collect())
    }

    /// [lo, hi) の中のものを、はじめと終わりの次で
    // [lockless]
    fn within(&self, lo: u64, hi: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
        let first = self.0.range(..=lo).next_back().map(|(&s, _)| s).unwrap_or(lo);
        self.0.range(first..hi).filter_map(move |(&s, &e)| (e > lo).then_some((s.max(lo), e.min(hi))))
    }

    /// o のものをみなこちらへ移す
    fn take_from(&mut self, o: &mut Ranges) {
        if self.0.is_empty() {
            core::mem::swap(&mut self.0, &mut o.0);
            return;
        }
        for (s, e) in core::mem::take(&mut o.0) {
            self.insert_range(s, e);
        }
    }
}

/// ブロックの読み書き。1 ブロックを 1 ページに入れて覚えておく
impl Cache {
    /// 放したことがコミットされた (wb なら freed_wb、でなければ freed): そのグループには捨てていない空きができたので、
    /// FITRIM でまた見る (Linux の ext4_free_data_in_buddy の EXT4_MB_GRP_CLEAR_TRIMMED)
    fn untrim(&mut self, wb: bool, first: u64, bpg: u32) {
        if self.trimmed.is_empty() {
            return;
        }
        let r = if wb { &self.freed_wb } else { &self.freed };
        for (&s, &e) in r.0.iter() {
            for g in (s - first) / bpg as u64..=(e - 1 - first) / bpg as u64 {
                self.trimmed.remove(&(g as u32));
            }
        }
    }

    /// freed_wb の放したことがコミットされた: また取ってよい。ジャーナルに残っているもの (logged) は、まだ取らない (再生が、新しい
    /// 持ち主の中身の上に書く)。放したものは、本当の場所へも、もう書かなくてよい
    fn committed(&mut self, first: u64, bpg: u32) {
        self.untrim(true, first, bpg);
        let mut held = Ranges::default();
        if !self.logged.is_empty() {
            for (&s, &e) in &self.freed_wb.0 {
                self.ckpt.extract_if(s..e, |_, _| true).for_each(drop);
                self.logged.range(s..e).for_each(|(&b, _)| held.insert(b));
            }
        }
        self.freed_wb = held;
    }

    /// [start, end) を眠って読みはじめる。番号を返す
    fn read_begin(&mut self, start: u64, end: u64) -> u64 {
        let id = self.reading.iter().map(|r| r.id).max().unwrap_or(0) + 1;
        self.reading.push(InFlight { id, start, end, stale: false });
        id
    }

    /// 読みおわった: 読んだものが、いまもディスクの中身か (表にあるブロックは、そちらのほうが新しい)
    fn read_end(&mut self, id: u64) -> bool {
        let Some(k) = self.reading.iter().position(|r| r.id == id) else { return false };
        !self.reading.swap_remove(k).stale
    }

    /// [start, end) のブロックを表から外す (か、放した): 読んでいるとちゅうのものは使えない
    // [lockless]
    fn unread(&mut self, start: u64, end: u64) {
        for r in self.reading.iter_mut() {
            r.stale |= start < r.end && r.start < end;
        }
    }

    /// 書いていないもの (メタデータもファイルの中身も) でなく、だれも写していない (参照がこの表だけ: ページキャッシュや
    /// mmap の写しが見ているページは、捨てると別のページを読みこんで食いちがう) いちばん古いブロックを 1 つ捨てる。
    /// 捨てられないものは後ろへ回す (また古くなったら見る)。64 こ見て捨てられなければあきらめる (表は上限をこえて
    /// ふくらむ: 写されているページはページキャッシュ (vm.rs) のもので、そちらが手放せば捨てられる)。
    // [lockless]
    fn evict_one(&mut self) -> bool {
        self.evict_within(&mut 64, false)
    }

    /// evict_one の、あと left こまで見るもの (見て捨てられなかったぶんだけ減らす)。spare なら、先読みしたものは 1 度だけ
    /// 見のがす (これから使う)
    // [lockless]
    fn evict_within(&mut self, left: &mut usize, spare: bool) -> bool {
        while let Some((t, p)) = self.map.oldest() {
            let x = t & !AHEAD;
            // 写されているものは、表を引かずに (参照の数だけ見て) 後ろへ: 大きなファイルを写していると、何十万もつづく
            if spare && t != x || kalloc::refs(p) > 1 || self.busy(x) {
                self.map.again(x, p);
                *left = left.saturating_sub(1);
                if *left == 0 {
                    return false;
                }
                continue;
            }
            self.evict(x);
            return true;
        }
        false
    }

    /// ブロック x を、足りないので捨てる (busy でなく、だれも写していないもの)
    // [lockless]
    fn evict(&mut self, x: u64) {
        let Some(p) = self.map.remove(x) else { return };
        self.unread(x, x + 1);
        kalloc::put(p);
        crate::workingset::evicted(self.fs, x);
        self.evictions += 1;
    }

    /// 捨てられるものをみな捨てる (drop_caches: evict_one は、写されているものがつづくとあきらめる)。捨てた数
    fn evict_all(&mut self) -> usize {
        // 言われて捨てたものは、読みなおしても「足りなくて捨てた」のではない (Linux の clear_shadow_entries)
        crate::workingset::clear();
        let had = self.evictions;
        for _ in 0..self.map.len() {
            let Some((t, p)) = self.map.oldest() else { break };
            let x = t & !AHEAD;
            if kalloc::refs(p) > 1 || self.busy(x) {
                self.map.again(x, p);
                continue;
            }
            self.map.remove(x);
            self.unread(x, x + 1);
            kalloc::put(p);
            self.evictions += 1;
        }
        (self.evictions - had) as usize
    }

    /// 入れもの s (memcg.rs の番号) と子孫が charge したブロックで、書いていなくて、だれも写していないものを、古いものから
    /// n こまで捨てる (列は look こまで見る。Linux の入れものの LRU の回収)。みな見るとき (look が MAX) は、先読みしたものを
    /// 1 度だけ見のがす (evict_within と同じ: これから使う)。すこしずつ見るときは、列の順がそのまま古さなので、見のがさない (後ろへ
    /// 回すと、もっと新しいものから捨てることになる)。捨てた数
    fn evict_memcg(&mut self, s: u16, n: usize, look: usize) -> usize {
        let mut freed = 0;
        for (c, len) in self.map.groups(s) {
            for _ in 0..len.min(look) {
                if freed >= n {
                    return freed;
                }
                let Some((t, p)) = self.map.oldest_in(c) else { break };
                let x = t & !AHEAD;
                if (t != x && look == usize::MAX) || kalloc::refs(p) > 1 || self.busy(x) || crate::memcg::owner(p) != c {
                    self.map.again_in_group(x, p);
                    continue;
                }
                self.evict(x);
                freed += 1;
            }
        }
        freed
    }

    /// ps のうち、もうこの表だけが持っていて、書いていないものを捨てる (写しを外したばかりのもの: vm.rs の drop_unmapped_pages)。
    /// 捨てた数
    fn drop_pages(&mut self, ps: &[*mut u8]) -> usize {
        let mut freed = 0;
        for &p in ps {
            // ほかのもののページかもしれない (札は消えない): 表のページと同じときだけ
            let b = kalloc::tag(p) & !AHEAD;
            if self.map.get(&b) != Some(&p) || kalloc::refs(p) > 1 || self.busy(b) {
                continue;
            }
            self.evict(b);
            freed += 1;
        }
        freed
    }

    /// 表から外したブロック b のページを返す。ページは参照で持つ (写しているところがまだ見ているかもしれない)。
    /// 眠って書く書き出しがそのブロックを書いているとちゅうなら、書き終わるまで返さない (wb_held)
    // [lockless]
    fn release_page(&mut self, b: u64, p: *mut u8) {
        if self.writeback.contains(b) {
            self.wb_held.push(p);
        } else if let Some(v) = self.defer_put.as_mut() {
            v.push(p);
        } else {
            kalloc::put(p);
        }
    }

    /// まだディスクに書いていない (dirty、data) か、いま書いている (writeback) か、コミットしただけで本当の場所にない (ckpt)
    /// ブロック: 捨てない
    // [lockless]
    fn busy(&self, b: u64) -> bool {
        self.dirty.contains(&b) || self.data.contains(&b) || self.writeback.contains(b) || self.ckpt.contains_key(&b)
    }

    /// 印をつける (Mark)
    // [lockless]
    fn apply(&mut self, m: Mark) {
        match m {
            Mark::Meta(b) => {
                self.data.remove(&b);
                self.dirty.insert(b);
                self.times.remove(&b);
                // ディレクトリのブロックでなくなった (htree の索引になったなど)、extent の木のノードを書きなおした
                // (write_node が計算する): あとで計算しない
                if !self.lazy_csum.is_empty() {
                    self.lazy_csum.remove(&b);
                }
            }
            Mark::Time(b) => {
                if self.dirty.insert(b) {
                    self.times.insert(b);
                }
            }
            Mark::Data(b) => {
                self.dirty.remove(&b);
                self.times.remove(&b);
                // きれいなブロックを書いて dirty にした: 書いた人の数に
                if self.data.insert(b) {
                    crate::blkcg::dirtied(self.disk, b, self.bsize);
                }
            }
            Mark::Lazy(b, ino, generation, what) => {
                self.lazy_csum.insert(b, (ino, generation, what));
            }
        }
    }

    /// ブロック b を覚えから外す (放したブロックなど)
    // [lockless]
    fn forget(&mut self, b: u64) {
        self.unread(b, b + 1);
        let Some(p) = self.map.remove(b) else { return };
        self.release_page(b, p);
    }

    /// 放した [start, end) は、まだコミットしたことのないものでも、先に書くものでもない。覚えからも外す
    // [lockless]
    fn freed_all(&mut self, start: u64, end: u64) {
        self.fresh.remove_range(start, end, |_, _| ());
        self.must.remove_range(start, end, |_, _| ());
        self.forget_blocks(start, end);
    }

    /// 放したブロック [start, end) を覚えから外す: 書き出さない (印を消す。data に残すと、flush がディスクの古い中身を
    /// 読んで書き戻す) し、表のページも捨てる。覚えているものだけ
    // [lockless]
    fn forget_blocks(&mut self, start: u64, end: u64) {
        self.dirty.extract_if(start..end, |_| true).for_each(drop);
        self.times.extract_if(start..end, |_| true).for_each(drop);
        // 書き出す前の中身を捨てた: 切りつめた人の cancelled_write_bytes に (Linux の folio_account_cleaned)
        let n = self.data.extract_if(start..end, |_| true).count() as u64;
        if n > 0 {
            crate::proc::io_add(crate::proc::IO_CANCELLED, n * self.bsize);
        }
        self.lazy_csum.extract_if(start..end, |_, _| true).for_each(drop);
        self.nodes.extract_if(start..end, |_, _| true).for_each(drop);
        self.forget_range(start, end);
    }

    /// [start, end) のブロックをみな覚えから外す (forget を 1 つずつするのと同じ)
    // [lockless]
    fn forget_range(&mut self, start: u64, end: u64) {
        self.unread(start, end);
        // 範囲のものを木からまとめて抜く (1 つずつ remove して木をたどりなおさない)。いっしょに持っているときは map_edit の
        // 中で (表はロックなしで引かれる)
        let gone: Vec<(u64, *mut u8)> = if shared_here() {
            map_edit(|| self.map.take(start, end))
        } else {
            self.map.take(start, end)
        };
        for (b, p) in gone {
            self.release_page(b, p);
        }
    }
}

/// キャッシュの表: ブロック → ページと、捨てる順の列 (pagelist.rs)。足すのと外すのはここだけ (列と vm::FS_PAGES がずれないように)。引くのは表を
/// そのまま (Deref)
struct Blocks {
    map: BTreeMap<u64, *mut u8>,
    rows: crate::pagelist::Pages,
}

impl core::ops::Deref for Blocks {
    type Target = BTreeMap<u64, *mut u8>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl Blocks {
    fn new() -> Self {
        Blocks { map: BTreeMap::new(), rows: crate::pagelist::Pages::new() }
    }

    /// ブロック b のページを p に (列では、いちばん新しい)。mark は AHEAD か 0。前のページがあれば返す (参照は呼んだほうが返す)
    // [lockless]
    fn insert(&mut self, b: u64, p: *mut u8, mark: u64) -> Option<*mut u8> {
        let old = self.map.insert(b, p);
        match old {
            Some(o) => self.rows.remove(o),
            None => crate::vm::fs_pages_add(1),
        }
        kalloc::set_tag(p, b | mark);
        self.rows.add(p);
        old
    }

    // [lockless]
    fn remove(&mut self, b: u64) -> Option<*mut u8> {
        let p = self.map.remove(&b)?;
        self.rows.remove(p);
        crate::vm::fs_pages_sub(1);
        Some(p)
    }

    /// [start, end) をみな外す (木からまとめて抜く: 1 つずつ remove して木をたどりなおさない)
    // [lockless]
    fn take(&mut self, start: u64, end: u64) -> Vec<(u64, *mut u8)> {
        let gone: Vec<(u64, *mut u8)> = self.map.extract_if(start..end, |_, _| true).collect();
        gone.iter().for_each(|&(_, p)| self.rows.remove(p));
        crate::vm::fs_pages_sub(gone.len());
        gone
    }

    /// いちばん古いものの (札 (ブロックと AHEAD), ページ)
    // [lockless]
    fn oldest(&self) -> Option<(u64, *mut u8)> {
        self.rows.oldest().map(|p| (kalloc::tag(p), p))
    }

    fn groups(&self, s: u16) -> Vec<(u16, usize)> {
        self.rows.groups(s)
    }

    fn oldest_in(&self, c: u16) -> Option<(u64, *mut u8)> {
        self.rows.oldest_in(c).map(|p| (kalloc::tag(p), p))
    }

    /// まだ捨てられない: 後ろへ回す (先読みの印は消す: 見のがすのは 1 度だけ)
    // [lockless]
    fn again(&mut self, b: u64, p: *mut u8) {
        kalloc::set_tag(p, b);
        self.rows.again(p);
    }

    fn again_in_group(&mut self, b: u64, p: *mut u8) {
        kalloc::set_tag(p, b);
        self.rows.again_in_group(p);
    }
}

/// 眠ってディスクから読んでいるところ: ブロック [start, end)。stale は、読んでいるあいだにその中のブロックが表から外れた
/// (放した、書いてから捨てた): 読んだものは古いかもしれないので使わない
struct InFlight {
    id: u64,
    start: u64,
    end: u64,
    stale: bool,
}

/// 書き出しのスレッドと sync の 1 回のコミットに入れる、時刻だけのもの (Cache::times) の数
const TIMES_PASS: usize = 1024;

/// 時刻だけ変わったメタデータ (Cache::times) のどれを、この回のコミットに入れるか。どれがのこっても、ディスクの中身はつじつまが
/// 合う (inode の時刻が古いだけ)
struct Times {
    /// この番号のブロックから
    from: u64,
    /// max こまで (max が 0 なら、入れない)
    max: usize,
    /// このブロックは、いつも (0 なら、なし)
    only: u64,
    /// 答え: 入りきらなかった、はじめのブロック (0 なら、なし)
    next: core::cell::Cell<u64>,
}

impl Times {
    fn all() -> Times {
        Times { from: 0, max: usize::MAX, only: 0, next: core::cell::Cell::new(0) }
    }
}

struct Cache {
    /// ファイルシステムの番号 (捨てたページの影: workingset.rs)
    fs: usize,
    /// ブロックの大きさ (/proc/PID/io の write_bytes と cancelled_write_bytes に足す数)
    bsize: u64,
    /// cgroup の io に数えるディスク (block::io_disk)
    disk: u8,
    map: Blocks,
    /// 眠ってディスクから読んでいるところ (read_begin)
    reading: Vec<InFlight>,
    /// まだディスクに書いていないメタデータのブロック (ジャーナルを通す)
    dirty: BTreeSet<u64>,
    /// dirty のうち、変わったのが inode の時刻だけのもの (fdatasync はこれだけならコミットしない。ほかの書き出しも、急がない
    /// ときはのこす: Times)
    times: BTreeSet<u64>,
    /// まだディスクに書いていないファイルの中身のブロック (直接書く)
    data: BTreeSet<u64>,
    /// チェックサムをまだ計算していないディレクトリと extent の木のブロック → (持ち主の inode, generation, どちらか)。
    /// 書きかえるたびに 4 KiB の crc32c を計算せず、ジャーナルやディスクへ写す直前 (settle_csum) に 1 回だけ。
    /// Linux はブロックを書きかえるたびに計算する (ext4_handle_dirty_dirblock、ext4_extent_block_csum_set)
    lazy_csum: BTreeMap<u64, (u32, u32, Later)>,
    /// /proc/ai/fs の数: 引いたときにあった、なかった (ディスクから読んだ)、まとめて読んだ、捨てた、書き出した回数、
    /// 書いたブロック (メタデータ、中身)、ジャーナルのトランザクション
    hits: u64,
    misses: u64,
    readahead: u64,
    evictions: u64,
    flushes: u64,
    written_meta: u64,
    written_data: u64,
    commits: u64,
    /// 眠って書く書き出し (flush_sleeping) がいま書いているブロック (写しをとったあとの dirty と data)。書き終わるまで
    /// 捨てない (捨ててディスクから読みなおすと、まだ書いていない古い中身が見える)。ファイルの中身はつづいているので、
    /// つづいたところで (1 つずつの木だと、16 MiB の 4096 ブロックを入れるのに大きなロックを 1 ms 持った)
    writeback: Ranges,
    /// writeback のブロックで、書いているあいだに表から外した (放した、別のページにした) ページ。書き終わるまで返さない
    /// (書いているのはそのページの中身)。ページの参照の数は vm.rs が「だれが写しているか」に使うので、書き出しは
    /// 参照を足さず、表の持っていた参照をここへ移す
    wb_held: Vec<*mut u8>,
    /// Some のあいだは、外したページを返さずにためる (切りつめ: ext4 のロックを放してから返す。8 MiB で 2048 枚を返す
    /// あいだ、ほかの CPU の大きなロックなしの書きたしが ext4 のロックを待っていた)
    defer_put: Option<Vec<*mut u8>>,
    /// true のあいだ (切りつめ: ext4 のロックをひとりで持つところ) は、放したブロックのキャッシュを片づけずに forget_later に
    /// ためる (drain_forgets が、ロックを放してから、いっしょに持って少しずつ。8 MiB の切りつめで、片づけが ext4 のロックを
    /// ひとりで持つあいだの 8 割 (1 回 1.8 ms) だった)。放したブロックはコミットまでだれも取らないので、flush のはじめに
    /// 残りを片づければ、新しい持ち主のページや印を消すことはない
    defer_forget: bool,
    forget_later: Vec<(u64, u64)>,
    /// 眠って書いた書き出しの数と、ほかの書き出しのとちゅうだったので回って書かなかった数 (/proc/ai/fs)
    slept_flushes: u64,
    skipped_flushes: u64,
    /// 前の書き出しの写しのあとに放したブロック。放したことがコミットされるまで、また取らない (Linux の ext4 と同じ:
    /// 書き出しはファイルの中身をコミットより先に書くので、放してすぐ別のファイルの中身に使うと、コミットの前に
    /// こわれたとき、ディスクではまだそれを指している古いファイルや extent の葉に、その中身が入る)
    freed: Ranges,
    /// 眠って書く書き出しがいまコミットしている、その写しの前に放したブロック (書き終わったら取れる)。コミットしても、ジャーナルに
    /// 残っているもの (logged) は、ジャーナルの後ろがそこを過ぎるまで、ここに (committed)
    freed_wb: Ranges,
    /// コミットして、まだ本当の場所へ書いていないメタデータ: ブロック → (トランザクションの通し番号, 中身)。いちばん新しいものだけ
    /// (jbd2.rs の ckpt_later)
    ckpt: BTreeMap<u64, (u64, alloc::sync::Arc<Vec<u8>>)>,
    /// ジャーナルに残っているブロック → さいごに入れたトランザクションの通し番号
    logged: BTreeMap<u64, u64>,
    /// FITRIM で空きをみな捨てたグループ (Linux の EXT4_MB_GRP_WAS_TRIMMED)。放したことがコミットされたら外す (untrim)
    trimmed: BTreeSet<u32>,
    /// 前の FITRIM の minlen (ブロック。Linux の s_last_trim_minblks): これより小さい minlen なら、捨てたグループも
    /// また見る
    last_trim_min: u64,
    /// とってから (か、未初期化から初期化ずみにしてから) まだ中身をディスクに書いていないブロック: コミットに入れる写しの
    /// 中では、未初期化の extent にする (extlate.rs)。メタデータに使うブロックは、ジャーナルに入れたら外れる
    fresh: Ranges,
    /// 次のコミットより先に中身を書くブロック: fsync を頼まれたファイルの書き残し、extent でないファイル、シンボリックリンク、
    /// 0 にしたはしのブロック
    must: Ranges,
    /// ジャーナルに入れる extent の葉 → (持ち主の inode, generation)。コミットに入れたら外す
    nodes: BTreeMap<u64, (u32, u32)>,
    /// 眠って書いたもののうち、コミットをしない、中身だけの回の数と、ほかの人のコミットに道をゆずった数、中身を待たずに
    /// コミットした回の数と、そのとき未初期化にしたブロックの数 (/proc/ai/fs)
    data_rounds: u64,
    yields: u64,
    late_commits: u64,
    late_blocks: u64,
}

/// inode とブロックを取る・返すときに書きかえたもの (書き出しで、チェックサムを直して書く)。ALLOC で守る
struct AllocDirty {
    /// スーパーブロック
    sb: bool,
    /// チェックサムを直して書き出すグループ
    gd: BTreeSet<u32>,
    /// ビットマップを書きかえたグループ (チェックサムを直す)
    bb: BTreeSet<u32>,
    ib: BTreeSet<u32>,
}

pub struct ExtFs {
    /// ファイルの先取り (Resv)。inode の番号 % RESV_SLOTS の箱 (DIR_LOCKS と同じ分け方: いっしょに持つものは dir_lock(ino)
    /// の中で、ひとりで持つものはそのまま)
    resv: [Cell<Resv>; RESV_SLOTS],
    /// 次の小さいファイルを置くブロック (0 ならまだない)。プロセスの番号で 16 に分ける (同時に作るものがまざらないように。
    /// Linux の mballoc の locality group は CPU ごと)。前は 1 つずつ inode のグループのはじめからさがしたので、使いこんだ
    /// ディスクでは 1 ブロックの穴に 1 つずつ入り、書き出しが飛び飛びの 4 KiB になった (おそい USB メモリで 30 KB/s)。
    /// めやすだけなので、とるときに空いているかを見る
    small: [AtomicU64; 16],
    fs: usize,
    /// Inode::marks
    marks: core::sync::atomic::AtomicU8,
    bsize: usize,
    inode_size: usize,
    ipg: u32,
    /// はじめのふつうの inode (s_first_ino)
    first_ino: u32,
    bpg: u32,
    first_data_block: u64,
    groups: u32,
    desc_size: usize,
    /// metadata_csum
    csum: bool,
    csum_seed: u32,
    /// 新しいファイルを extents で作る
    extents: bool,
    /// ファイルの大きさの上限 (Linux の ext4_max_size: extent の論理ブロックは 32 ビット。huge_file がなければ
    /// i_blocks (512 バイト単位、32 ビット) でも決まる)
    max_bytes: u64,
    /// ディレクトリのリンクの数があふれてもよい (RO_COMPAT の dir_nlink)
    dir_nlink: bool,
    /// 書けない (未対応の機能、回復の要るジャーナル)
    ro: bool,
    /// 使っている人がいるまま、読むだけにした (Inode::seal)
    sealed: core::sync::atomic::AtomicBool,
    /// こわれを見つけたら (スーパーブロックの s_errors か errors=: extmount.rs) と、それで、もう書かせない印
    errors: core::sync::atomic::AtomicU16,
    halted: core::sync::atomic::AtomicBool,
    /// 見つけたこわれ (まだスーパーブロックに書いていないもの)
    broken: Broken,
    /// 乗っている区画と、その名前 (/dev/sda1)
    disk: FsDisk,
    /// cgroup の io に数えるディスク (block::io_disk)
    io: u8,
    name: String,
    /// 使う人がいなくなった (extmount.rs の reap)
    dead: core::sync::atomic::AtomicBool,
    /// ジャーナルがないもの: マウントしたとき、きれいに外してあった (s_state の EXT4_VALID_FS) と、その印をいま消してある
    /// (jbd2.rs の journal_mark)
    was_valid: bool,
    unclean: Cell<bool>,
    /// ちぎれずに書ける大きさ (Linux の s_awu_min と s_awu_max: ext4_atomic_write_init)。できなければ (0, 0)
    awu: (u32, u32),
    /// sparse_super2 の写しのあるグループ
    backups: Option<[u32; 2]>,
    sparse_super: bool,
    /// スーパーブロックとグループディスクリプタ (いっしょに持つときは ALLOC で: 場所の欄は gd_blk が帳簿なしで読む)
    sb: Shared<Vec<u8>>,
    /// sb の中の、root の分と空きのブロックの数 (note_sizes。空きを変えるのは ALLOC の中で)
    sizes: [AtomicU64; 2],
    gdt: Shared<Vec<u8>>,
    adirty: Shared<AllocDirty>,
    cache: Shared<Cache>,
    journal: Shared<Option<jbd2::Journal>>,
    /// ブロックと inode の数 (マウントしてから変わらない)
    blocks: u64,
    inodes: u32,
    /// ディレクトリの項目に、ファイルの種類がある
    filetype: bool,
    /// ファイルのものではないブロック (スーパーブロック、グループの表、ビットマップ、inode の表) の、並べてつないだ
    /// (はじめ, 終わりの次)。Linux の system zone (block_validity)。zone_log はジャーナルのもの。マウントのときに 1 度だけ置く
    zone: core::cell::OnceCell<Vec<(u64, u64)>>,
    zone_log: core::cell::OnceCell<Vec<(u64, u64)>>,
    /// ディスクの本当の場所にあるスーパーブロック (回復の印を立てる・消すのは、いまのものでなくこれに: jbd2 の set_recover)
    sb_disk: Shared<Vec<u8>>,
    /// 最後に書き出した時刻 (ticks)
    last_flush: ACell,
    /// 時刻だけのもの (Cache::times) をみな書きはじめた時刻 (ticks: 書き出しのスレッドか sync) と、書き出しのスレッドの
    /// つづきのブロック (0 なら、書きおえた)
    times_last: ACell,
    times_at: ACell,
    /// 大きなロックなしの道が、書き出しのスレッドを起こした (fast_room。書き出しのはじめに落とす)
    flush_kicked: core::sync::atomic::AtomicBool,
    /// inode ごとの、いま生きている ExtInode の数 (開いているファイル、mmap、カレントディレクトリ ...)
    users: Shared<BTreeMap<u32, usize>>,
    /// リンクが 0 になったが、まだ使われているので残してある inode (最後の利用者がいなくなったら片付ける)
    orphans: Shared<BTreeSet<u32>>,
    /// 切りつめのとちゅうの inode: 大きさはもう変えて orphan の並びに入れ、その先のブロックをすこしずつ外している (ExtInode::cut)
    cutting: Shared<BTreeSet<u32>>,
    /// O_TMPFILE で O_EXCL なしに作った、まだ名前のない inode (link で一度だけ名前をつけられる)
    linkable: Shared<BTreeSet<u32>>,
    /// いちばんあとに眠って読んでおいたときの、大きなロックの番 (smp::turn) と inode (ExtInode::still_warm)
    warmed: Cell<(usize, u32)>,
    /// project ごとの割りあて (quota.rs)
    quotas: crate::quota::Table,
    /// スワップに使っているファイル (書きかえさせない)
    swapfiles: Shared<BTreeSet<u32>>,
    /// 名前のキャッシュ: (ディレクトリ, 名前) → inode (あったものだけ)。消した名前と指す inode が変わった名前はそれだけ
    /// 消し (name_gone)、ディレクトリの inode を空けたらその分を消す。足した名前は入れない (作ったばかりのものを引くのは
    /// パスの覚えと statc の表: 作るたびに入れると、create が 1 割から 5 割重くなった)
    names: Shared<Names>,
    /// 書く操作 (write_op、消したファイルの片づけ) のたびに増える。ディスクを眠って待った読み (with_block) は、
    /// 起きたときにこれが変わっていたら、読んだものをキャッシュに入れて vfs::ERETRY (読みを頭からやりなおす)。
    /// 眠っているあいだに書かれたら、持っている inode やエクステントの写しはもう古いかもしれない
    wgen: ACell,
    /// いま書く操作の中 (その中の読みは眠らない)
    writing: ACell,
    /// 眠って書く書き出し (flush_sleeping) のとちゅう (1)。そのあいだ、ほかの書き出しは、眠れないところならしない
    /// (あとの書き出しにまかせる)、眠れるところ (fsync など) なら終わるのを待ってから
    flushing: ACell,
    /// 眠って書く書き出しの番号 (写しをとるときに 1 つ進む)
    flush_seq: ACell,
    /// さいごに終わった眠って書く書き出しの番号と、その答え (flush_inner の)
    flush_done: Cell<(u64, Result<bool, i64>)>,
    /// さいごの書き出しのしくじり (errno。0 なら書けた)
    flush_err: Cell<i64>,
    /// ディスクが中身の 1 ブロックを書くのにかかる時間 (ns。ならしたもの。0 はまだ知らない): 書く人を待たせる長さに (brake)
    block_ns: Cell<u64>,
    /// 名前を消すたびに増える (探しているあいだにディスクを待って眠り、そのあいだに消されたら覚えない。増やすのと
    /// くらべるのは names を借りているあいだに)
    names_gen: ACell,
    /// meta() の答え (inode → Meta)。stat や open の 1 回で、たどるディレクトリとファイルの meta が何度も
    /// 引かれ、そのたびに inode を読んで解くのは高い (TCG で 1 回 7 us)。inode を書く (write_inode) ときに書いたものに入れかえる
    metas: Shared<BTreeMap<u32, Meta>>,
    /// metas のどれかを入れかえるたび (write_inode) に進む。ExtInode が自分の meta を覚えているのは、これが同じあいだ
    meta_ver: ACell,
    /// いっしょに持っているあいだに引いて、キャッシュにあった数 (Cache の hits に足して出す)
    shared_hits: AtomicU64,
    /// 中身を待たないコミット (extlate.rs) が覚えておくこと
    late: late::State,
}

/// meta() の答えの覚えの大きさ (こえたら全部捨てる)
const METAS_MAX: usize = 8192;

/// 名前のキャッシュの大きさ (こえたら全部捨てて作りなおす)
const NAMES_MAX: usize = 65536; // 1 つ 100 バイトくらいで 6 MiB ほど

/// ディスク上の inode r (番号 ino) を meta() の答えに
// [lockless]
fn meta_of(ino: u32, r: &Raw, bsize: usize) -> Meta {
    let b = &r.0;
    let uid = u16_at(b, 2) as u32 | (u16_at(b, 120) as u32) << 16;
    let gid = u16_at(b, 24) as u32 | (u16_at(b, 122) as u32) << 16;
    let rdev = if matches!(r.mode() & S_IFMT, S_IFCHR | S_IFBLK) {
        let old = r.block(0);
        // 古い形 (major と minor が 8 ビットずつ) か、新しい形 (new_encode_dev。stat の下の 32 ビットと同じ)
        if old != 0 { (old & 0xffff) as u64 } else { r.block(1) as u64 }
    } else {
        0
    };
    Meta {
        ino: ino as u64,
        mode: r.mode(),
        nlink: r.links() as u32,
        uid,
        gid,
        size: r.size(),
        rdev,
        blocks: r.blocks512(bsize),
        mtime: r.time(MTIME),
        ctime: r.time(CTIME),
        atime: r.time(ATIME),
        btime: r.born(),
    }
}

/// 名前のキャッシュ: ディレクトリごとに 名前 → inode (引くときに文字列を作らずにすむように)
struct Names {
    dirs: BTreeMap<u32, BTreeMap<String, u32>>,
    len: usize,
}

impl Names {
    fn get(&self, dir: u32, name: &str) -> Option<u32> {
        self.dirs.get(&dir)?.get(name).copied()
    }

    /// 入れる (いっぱいなら先に全部捨てる)
    fn insert(&mut self, dir: u32, name: String, ino: u32) {
        if self.len >= NAMES_MAX {
            self.dirs.clear();
            self.len = 0;
        }
        if self.dirs.entry(dir).or_default().insert(name, ino).is_none() {
            self.len += 1;
        }
    }

    // [lockless]
    fn forget(&mut self, dir: u32) {
        if let Some(m) = self.dirs.remove(&dir) {
            self.len -= m.len();
        }
    }

    fn remove(&mut self, dir: u32, name: &str) {
        if let Some(m) = self.dirs.get_mut(&dir)
            && m.remove(name).is_some()
        {
            self.len -= 1;
        }
    }
}

/// ディレクトリの項目を足すすき間: (ブロック, 位置, rec_len, そこの項目が使っている長さ)
type Slot = (u64, usize, usize, usize);
/// ディレクトリの項目の場所: (ブロック, 位置, rec_len, 同じブロックの前の項目 (位置, rec_len))
type Entry = (u64, usize, usize, Option<(usize, usize)>);

// ---- 拡張属性 (Linux の fs/ext4/xattr.c) ----
// inode の中 (128 + i_extra_isize から inode の終わりまで: 頭に 4 バイトの印、値の場所ははじめの項から) と、i_file_acl の
// ブロック (32 バイトの頭: 印、数え (共有の数)、ブロックの数、ハッシュ、チェックサム。値の場所はブロックのはじめから)。
// 項は 16 バイト (名前の長さ、名前空間の番号、値の場所、値の inode、値の大きさ、ハッシュ) と名前 (4 にそろえる)、4 バイトの
// 0 で終わり、値は終わりのほうから (4 にそろえる)。ブロックの項は (番号, 名前の長さ, 名前) の順。手本の Linux の設定では
// user.* (1) と trusted.* (4) だけ (security.* と ACL はなし: EOPNOTSUPP)。値を別の inode に持つもの (ea_inode) は読めない

const XATTR_MAGIC: u32 = 0xEA02_0000;
const ENODATA: i64 = 61;

#[derive(Clone)]
struct Xa {
    index: u8,
    name: Vec<u8>,
    value: Vec<u8>,
}

/// 名前空間つきの名前から (番号, 名前): "user."、"trusted."、"security." (Linux の EXT4_FS_SECURITY: ファイルの
/// capability)。名前空間だけ ("user.") は EINVAL
fn xa_name(name: &str) -> Result<(u8, Vec<u8>), i64> {
    for (p, i) in [("user.", 1u8), ("trusted.", 4), ("security.", 6)] {
        if let Some(s) = name.strip_prefix(p) {
            if s.is_empty() {
                return Err(-EINVAL);
            }
            return Ok((i, s.as_bytes().to_vec()));
        }
    }
    Err(-EOPNOTSUPP)
}

/// 項の大きさ (名前を 4 にそろえて) と値の大きさ (4 にそろえて)
fn xa_size(x: &Xa) -> usize {
    ((16 + x.name.len() + 3) & !3) + ((x.value.len() + 3) & !3)
}

/// 項のハッシュ (Linux の ext4_xattr_hash_entry: 名前はバイトごと、値は 4 バイトの語ごと)
fn xa_hash(x: &Xa) -> u32 {
    let mut h: u32 = 0;
    for &c in &x.name {
        h = (h << 5) ^ (h >> 27) ^ c as u32;
    }
    for w in x.value.chunks(4) {
        let mut b = [0u8; 4];
        b[..w.len()].copy_from_slice(w);
        h = (h << 16) ^ (h >> 16) ^ u32::from_le_bytes(b);
    }
    h
}

/// 項を書く: d をみな 0 にしてから、first から項を、値は d の終わりから下へ (場所は base から)。entry のハッシュも
fn xa_build(d: &mut [u8], first: usize, base: usize, list: &[Xa]) {
    d[first..].fill(0);
    let mut at = first;
    let mut top = d.len();
    for x in list {
        let vl = (x.value.len() + 3) & !3;
        let offs = if x.value.is_empty() {
            0
        } else {
            top -= vl;
            d[top..top + x.value.len()].copy_from_slice(&x.value);
            top - base
        };
        d[at] = x.name.len() as u8;
        d[at + 1] = x.index;
        put16(d, at + 2, offs as u16);
        put32(d, at + 4, 0);
        put32(d, at + 8, x.value.len() as u32);
        put32(d, at + 12, xa_hash(x));
        d[at + 16..at + 16 + x.name.len()].copy_from_slice(&x.name);
        at += (16 + x.name.len() + 3) & !3;
    }
}

/// ディスク上の inode (inode_size バイトまるごと)
#[derive(Clone)]
struct Raw(Vec<u8>);

impl Raw {
    // [lockless]
    fn mode(&self) -> u32 {
        u16_at(&self.0, 0) as u32
    }
    // [lockless]
    fn size(&self) -> u64 {
        let lo = u32_at(&self.0, 4) as u64;
        if self.mode() & S_IFMT == S_IFREG { lo | (u32_at(&self.0, 108) as u64) << 32 } else { lo }
    }
    // [lockless]
    fn set_size(&mut self, s: u64) {
        put32(&mut self.0, 4, s as u32);
        if self.mode() & S_IFMT == S_IFREG {
            put32(&mut self.0, 108, (s >> 32) as u32);
        }
    }
    // [lockless]
    fn links(&self) -> u16 {
        u16_at(&self.0, 26)
    }
    // [lockless]
    fn set_links(&mut self, n: u16) {
        put16(&mut self.0, 26, n);
    }
    /// 512 バイト単位の使用量
    // [lockless]
    fn blocks512(&self, bsize: usize) -> u64 {
        let v = u32_at(&self.0, 28) as u64 | (u16_at(&self.0, 0x74) as u64) << 32;
        if self.flags() & HUGE_FILE_FL != 0 { v * (bsize / 512) as u64 } else { v }
    }
    // [lockless]
    fn add_blocks512(&mut self, delta: i64, bsize: usize) {
        let v = (self.blocks512(bsize) as i64 + delta).max(0) as u64;
        put32(&mut self.0, 28, v as u32);
        put16(&mut self.0, 0x74, (v >> 32) as u16);
        let f = self.flags() & !HUGE_FILE_FL;
        put32(&mut self.0, 32, f);
    }
    // [lockless]
    fn flags(&self) -> u32 {
        u32_at(&self.0, 32)
    }
    /// project の番号 (i_projid。大きな inode だけ: なければ 0)。aios がえらんだちがい (project-no-feature): ファイルシステムに project の
    /// 機能の印がなくても使い、印も立てない (立てると、知らないカーネルが、書けないファイルシステムとして開く)。Linux と e2fsck には見えない
    // [lockless]
    fn projid(&self) -> u32 {
        if self.has_projid() { u32_at(&self.0, 0x9c) } else { 0 }
    }
    // [lockless]
    fn has_projid(&self) -> bool {
        self.0.len() >= 0xa0 && u16_at(&self.0, 0x80) >= 32
    }
    /// 中に作るもの、入れるものが持つはずの project の番号 (PROJINHERIT のディレクトリだけ)
    // [lockless]
    fn heir(&self) -> Option<u32> {
        (self.flags() & PROJINHERIT_FL != 0).then(|| self.projid())
    }
    // [lockless]
    fn set_flags(&mut self, f: u32) {
        put32(&mut self.0, 32, f);
    }
    // [lockless]
    fn block(&self, i: usize) -> u32 {
        u32_at(&self.0, 40 + i * 4)
    }
    // [lockless]
    fn set_block(&mut self, i: usize, v: u32) {
        put32(&mut self.0, 40 + i * 4, v);
    }
    /// i_block (60 バイト): extents の根
    // [lockless]
    fn iblock(&mut self) -> &mut [u8] {
        &mut self.0[40..100]
    }
    // [lockless]
    fn gen_no(&self) -> u32 {
        u32_at(&self.0, 0x64)
    }
    // [lockless]
    fn gid(&self) -> u32 {
        u16_at(&self.0, 24) as u32 | (u16_at(&self.0, 122) as u32) << 16
    }
    /// 許しを決めるもの (mode、uid、gid) だけの Meta (大きなロックなしの作る・消すが、ext4 のロックの中で見る)
    // [lockless]
    fn perm_meta(&self) -> Meta {
        let uid = u16_at(&self.0, 2) as u32 | (u16_at(&self.0, 120) as u32) << 16;
        Meta { mode: self.mode(), uid, gid: self.gid(), ..Meta::default() }
    }
    /// 作ったものの持ち主 (Linux の inode_init_owner): 作るプロセスの fsuid と fsgid。setgid のディレクトリの下なら
    /// そのグループで、ディレクトリなら setgid も受けつぐ。sysfile の own_new は、もう同じなら書きなおさない
    // [lockless]
    fn init_owner(&mut self, parent: &Raw) {
        let c = crate::cred::current();
        let sgid = parent.mode() & crate::cred::S_ISGID != 0;
        let (uid, gid) = (c.fsuid, if sgid { parent.gid() } else { c.fsgid });
        put16(&mut self.0, 2, uid as u16);
        put16(&mut self.0, 120, (uid >> 16) as u16);
        put16(&mut self.0, 24, gid as u16);
        put16(&mut self.0, 122, (gid >> 16) as u16);
        let mode = self.mode();
        if sgid && mode & S_IFMT == S_IFDIR {
            put16(&mut self.0, 0, (mode | crate::cred::S_ISGID) as u16);
        }
    }
    /// 時刻の秒より細かいところ (i_ctime_extra、i_mtime_extra、i_atime_extra、i_crtime_extra) の場所。inode にあれば (大きな inode で、
    /// i_extra_isize がそこまで: Linux の EXT4_FITS_IN_INODE)
    // [lockless]
    fn time_extra(&self, at: usize) -> Option<usize> {
        let o = match at {
            CTIME => 0x84,
            MTIME => 0x88,
            CRTIME => 0x94,
            _ => 0x8c,
        };
        (self.0.len() > 128 && 128 + u16_at(&self.0, 0x80) as usize >= o + 4 && self.0.len() >= o + 4).then_some(o)
    }
    /// 時刻 (UNIX ns)。extra の下の 2 ビットは 2038 年より先の秒の上、のこりが ns (Linux の ext4_decode_extra_time)。
    /// 1970 年より前は 0 に
    // [lockless]
    fn time(&self, at: usize) -> u64 {
        let extra = self.time_extra(at).map_or(0, |o| u32_at(&self.0, o));
        let sec = u32_at(&self.0, at) as i32 as i64 + (((extra & 3) as i64) << 32);
        sec.max(0) as u64 * SEC + ((extra >> 2) as u64).min(SEC - 1)
    }
    /// 作った時刻 (i_crtime)。inode にその場所がなければ None (Linux の ext4_getattr の EXT4_FITS_IN_INODE)
    // [lockless]
    fn born(&self) -> Option<u64> {
        (self.0.len() > 128 && 128 + u16_at(&self.0, 0x80) as usize >= CRTIME + 4).then(|| self.time(CRTIME))
    }
    /// 新しい inode の時刻はみな同じ (Linux の __ext4_new_inode: i_crtime も)
    // [lockless]
    fn set_born(&mut self, ns: u64) {
        [ATIME, CTIME, MTIME].iter().for_each(|&o| self.set_time(o, ns));
        if self.born().is_some() {
            self.set_time(CRTIME, ns);
        }
    }
    /// 入るいちばん先の時刻まで (Linux の timestamp_truncate)
    // [lockless]
    fn set_time(&mut self, at: usize, ns: u64) {
        let extra = self.time_extra(at);
        let max = if extra.is_some() { 0x3_7fff_ffff } else { 0x7fff_ffff };
        let (sec, ns) = if ns / SEC >= max { (max, 0) } else { (ns / SEC, ns % SEC) };
        put32(&mut self.0, at, sec as u32);
        if let Some(o) = extra {
            let epoch = ((sec as i64 - sec as u32 as i32 as i64) >> 32) as u32;
            put32(&mut self.0, o, (ns as u32) << 2 | epoch);
        }
    }
    /// was とくらべて、時刻のほかは同じか
    fn same_but_times(&self, was: &Raw) -> bool {
        let (a, b) = (&self.0[..], &was.0[..]);
        let same = |x: usize, y: usize| a[x..y] == b[x..y];
        same(0, 8) && if self.time_extra(ATIME).is_some() { same(20, 0x84) && same(0x90, a.len()) } else { same(20, a.len()) }
    }
    // [lockless]
    fn touch(&mut self) {
        let t = now_ns();
        self.set_time(CTIME, t);
        self.set_time(MTIME, t);
    }
}

/// ビットマップ d の start から n ビットを 0 に (はしは 1 ビットずつ、まん中は 1 バイトずつ: Linux の bitmap_clear)
// [lockless]
fn clear_bits(d: &mut [u8], start: usize, n: usize) {
    let (mut bit, end) = (start, start + n);
    while bit < end && bit % 8 != 0 {
        d[bit / 8] &= !(1 << (bit % 8));
        bit += 1;
    }
    let whole = (end - bit) / 8;
    d[bit / 8..bit / 8 + whole].fill(0);
    bit += whole * 8;
    while bit < end {
        d[bit / 8] &= !(1 << (bit % 8));
        bit += 1;
    }
}

/// ビットマップ d の start..n で最初の 0 のビット。64 ビットずつ見る (Linux の find_next_zero_bit。1 ビットずつだと、
/// 使っている inode が多いグループで作るたびに何千回もまわる)
// [lockless]
fn first_zero(d: &[u8], start: u32, n: u32) -> Option<u32> {
    let mut bit = start;
    while bit < n {
        if bit % 64 == 0 && bit + 64 <= n {
            let i = (bit / 8) as usize;
            let w = u64::from_le_bytes(d[i..i + 8].try_into().unwrap());
            if w == u64::MAX {
                bit += 64;
                continue;
            }
            return Some(bit + (!w).trailing_zeros());
        }
        if d[(bit / 8) as usize] & (1 << (bit % 8)) == 0 {
            return Some(bit);
        }
        bit += 1;
    }
    None
}

/// ビットマップ d の start..n で最初の 1 のビット (なければ n)。first_zero の逆
// [lockless]
fn first_one(d: &[u8], start: u32, n: u32) -> u32 {
    let mut bit = start;
    while bit < n {
        if bit % 64 == 0 && bit + 64 <= n {
            let i = (bit / 8) as usize;
            let w = u64::from_le_bytes(d[i..i + 8].try_into().unwrap());
            if w == 0 {
                bit += 64;
                continue;
            }
            return (bit + w.trailing_zeros()).min(n);
        }
        if d[(bit / 8) as usize] & (1 << (bit % 8)) != 0 {
            return bit;
        }
        bit += 1;
    }
    n
}

/// ファイルの lb 番目のブロックをとるとき、goal が使われていたら、つづいた空きをさがす長さ
// [lockless]
fn run_want(lb: u64) -> u32 {
    (lb + 1).next_power_of_two().min(RUN_MAX) as u32
}

/// ビットマップ d の start..n で、空いていて held (はじめと終わりの次。並んでいて重ならない) でもないつづき:
/// want こつづいた最初のもの (はじめ, 長さ)。なければ見つかったうちでいちばん長いもの。align なら、はじめが want の
/// 倍のところだけ (Linux の mballoc の buddy が 2 のべきの大きさを、そのべきにそろえてとるのと同じ: ほかのファイルの
/// extent のすぐあとから取ると、そのファイルの次の 1 ブロックを取ってしまい、書きたしのたびにとりあいになる)
// [lockless]
fn free_run(d: &[u8], start: u32, n: u32, want: u32, held: &[(u32, u32)], align: bool) -> Option<(u32, u32)> {
    let mut best: Option<(u32, u32)> = None;
    let mut from = start;
    while let Some(bit) = first_zero(d, from, n) {
        // bit より前ではじまるいちばん後ろの held だけ見る
        let i = held.partition_point(|&(s, _)| s <= bit);
        if i > 0 && bit < held[i - 1].1 {
            from = held[i - 1].1;
            continue;
        }
        if align && bit % want != 0 {
            from = bit.next_multiple_of(want);
            continue;
        }
        // つづきは、次の使っているビットか、次の held のはじめまで (want こあればそこまで見ればよい)
        let lim = held.get(i).map_or(n, |h| h.0.min(n));
        let end = first_one(d, bit, (bit + want).min(lim));
        if end - bit >= want {
            return Some((bit, end - bit));
        }
        if best.is_none_or(|b| end - bit > b.1) {
            best = Some((bit, end - bit));
        }
        from = end;
    }
    best
}

/// はじめの順に並べて、重なるものと、すぐつづくものを 1 つに (free_run の held の形)
// [lockless]
fn merge_bits(v: &mut Vec<(u32, u32)>) {
    crate::sort::heap(v);
    v.dedup_by(|x, last| {
        let joins = x.0 <= last.1;
        if joins {
            last.1 = last.1.max(x.1);
        }
        joins
    });
}

// [lockless]
fn ftype(mode: u32) -> u8 {
    match mode & S_IFMT {
        S_IFREG => 1,
        S_IFDIR => 2,
        S_IFCHR => 3,
        S_IFIFO => 5,
        S_IFSOCK => 6,
        S_IFLNK => 7,
        _ => 0,
    }
}

// [lockless]
fn rec_len_for(name_len: usize) -> usize {
    (8 + name_len + 3) & !3
}

// [lockless]
fn is_fast_symlink(r: &Raw) -> bool {
    r.mode() & S_IFMT == S_IFLNK && r.size() < 60 && r.flags() & EXTENTS_FL == 0 && u32_at(&r.0, 28) == 0
}

/// 3, 5, 7 のべき乗か
// [lockless]
fn is_power_of(mut n: u32, b: u32) -> bool {
    while n > 1 && n % b == 0 {
        n /= b;
    }
    n == 1
}

/// ちぎれずに書ける大きさ (Linux の ext4_atomic_write_init): 区画がちぎれずに書けて (bdev_can_atomic_write)、extents の
/// あるもの。awu_min は ブロックとディスクの unit_min の大きいほう、awu_max はクラスタ (aios は bigalloc がないので
/// ブロック) とディスクの unit_max の小さいほう。min が max をこえれば (0, 0)。いまは 1 つのブロックだけ
fn atomic_units(p: &crate::block::Part, bsize: usize, extents: bool) -> (u32, u32) {
    let Some(a) = crate::block::part_atomic(p).filter(|_| extents) else { return (0, 0) };
    let (min, max) = ((bsize as u32).max(a.unit_min), (bsize as u32).min(a.unit_max));
    if min == 0 || max == 0 || min > max {
        return (0, 0);
    }
    (min, max)
}

/// マウントしている ext4 それぞれのキャッシュを、合わせて n こまで捨てる (多く覚えているものから)。捨てた数。この CPU が ext4 の
/// ロックをいっしょに持っているとき (ひとりで持てない) は何もしない
fn shrink_each(n: usize, f: impl Fn(&ExtFs, usize) -> usize) -> usize {
    if crate::smp::fs_shared_here() && !crate::smp::fs_owned_here() {
        return 0;
    }
    let e = fs_lock();
    let list = || ROOT_FS.get().into_iter().chain(others(&e).iter());
    if others(&e).is_empty() {
        return ROOT_FS.get().map_or(0, |fs| f(fs, n));
    }
    // (メモリが足りないところなので、並べかえるための入れものも取らない)
    let size = |fs: &ExtFs| fs.cache.try_borrow_mut().map_or(0, |c| c.map.len() * fs.bsize);
    let (mut freed, mut last) = (0, (usize::MAX, usize::MAX));
    for _ in 0..1 + others(&e).len() {
        let next = list().map(|fs| (size(fs), fs.fs)).filter(|x| *x < last).max();
        let Some((at, fs)) = next.and_then(|x| Some((x, list().find(|fs| fs.fs == x.1)?))) else { break };
        last = at;
        freed += f(fs, n.saturating_sub(freed));
        if freed >= n {
            break;
        }
    }
    freed
}

impl ExtFs {
    /// ルートの区画の ext2/ext4 を開く
    pub fn mount() -> Result<Rc<ExtFs>, &'static str> {
        ExtFs::open(FsDisk::root(), &|| Some(FsDisk::root()), &Want::ROOT)
    }

    /// disk の頭にある ext2/ext4 を開く。again は、もう 1 度つかむもの
    fn open(disk: FsDisk, again: &dyn Fn() -> Option<FsDisk>, want: &Want) -> Result<Rc<ExtFs>, &'static str> {
        match ExtFs::open_once(disk, want) {
            // 再生したジャーナルは空になっている
            Err(RESHAPED) => ExtFs::open_once(again().ok_or(READ_ERROR)?, want),
            r => r,
        }
    }

    fn open_once(disk: FsDisk, want: &Want) -> Result<Rc<ExtFs>, &'static str> {
        let _e = fs_lock();
        let mut sb = vec![0u8; 1024];
        disk.first_read(2, &mut sb).map_err(|_| READ_ERROR)?;
        let geo = Geo::of(&sb, disk.len)?;
        let (incompat, ro_compat) = (u32_at(&sb, 96), u32_at(&sb, 100));
        let bsize = geo.bsize;
        // ディスクの論理ブロック (4 KiB の LBA の NVMe) より小さいブロックは読み書きできない (Linux の ext4_load_super の
        // sb_set_blocksize: "bad block size")
        if bsize < crate::block::limits(&disk).logical as usize {
            return Err("block size smaller than the disk's logical block");
        }
        let Geo { inode_size, desc_size, blocks, first: first_data_block, bpg, ipg, groups, csum, .. } = geo;
        let csum_seed = geo.seed;
        let backups = (u32_at(&sb, 92) & COMPAT_SPARSE_SUPER2 != 0).then(|| [u32_at(&sb, 0x24c), u32_at(&sb, 0x250)]);
        let strange = ro_compat & !RO_WRITE != 0 || (ro_compat & RO_GDT_CSUM != 0 && !csum);
        want.check(&sb, strange)?;
        let mut ro = want.still;
        if strange {
            println!("extfs: unsupported features for writing ({:#x}), read-only", ro_compat & !RO_WRITE);
            ro = true;
        }
        let (errors, io) = (more::errors_of(&sb), crate::block::io_disk(&disk));
        let id = new_fs_id();
        // stat の st_dev と mountinfo の major:minor は、区画の番号 (Linux の ext4 の s_dev)
        let (ma, mi) = crate::block::dev_of_part(&disk);
        crate::vfs::set_fs_dev(id, ma, mi);
        let fs = Rc::new(ExtFs {
            fs: id,
            marks: core::sync::atomic::AtomicU8::new(0),
            bsize,
            inode_size,
            ipg,
            bpg,
            first_data_block,
            groups,
            desc_size,
            csum,
            csum_seed,
            extents: incompat & INCOMPAT_EXTENTS != 0,
            dir_nlink: ro_compat & RO_DIR_NLINK != 0,
            max_bytes: {
                let bits = bsize.trailing_zeros();
                let res = (u32::MAX as u64) << bits;
                if ro_compat & RO_HUGE_FILE != 0 { res } else { res.min(((u32::MAX as u64) >> (bits - 9)) << bits) }
            },
            ro,
            sealed: core::sync::atomic::AtomicBool::new(false),
            awu: atomic_units(&disk, bsize, incompat & INCOMPAT_EXTENTS != 0),
            sparse_super: ro_compat & RO_SPARSE_SUPER != 0 && u32_at(&sb, 92) & COMPAT_SPARSE_SUPER2 == 0,
            backups,
            was_valid: u32_at(&sb, 92) & COMPAT_HAS_JOURNAL == 0 && u16_at(&sb, 0x3a) & VALID_FS != 0,
            unclean: Cell::new(false),
            first_ino: u32_at(&sb, 84).max(11),
            sb_disk: Shared::new(sb.clone()),
            sb: Shared::with(sb, &ALLOC),
            sizes: [const { AtomicU64::new(0) }; 2],
            gdt: Shared::with(Vec::new(), &ALLOC),
            adirty: Shared::with(AllocDirty { sb: false, gd: BTreeSet::new(), bb: BTreeSet::new(), ib: BTreeSet::new() }, &ALLOC),
            cache: Shared::new(Cache {
                fs: id,
                bsize: bsize as u64,
                disk: io,
                map: Blocks::new(),
                reading: Vec::new(),
                dirty: BTreeSet::new(),
                times: BTreeSet::new(),
                data: BTreeSet::new(),
                lazy_csum: BTreeMap::new(),
                hits: 0,
                misses: 0,
                readahead: 0,
                evictions: 0,
                flushes: 0,
                written_meta: 0,
                written_data: 0,
                commits: 0,
                writeback: Ranges::default(),
                wb_held: Vec::new(),
                defer_put: None,
                defer_forget: false,
                forget_later: Vec::new(),
                slept_flushes: 0,
                skipped_flushes: 0,
                freed: Ranges::default(),
                freed_wb: Ranges::default(),
                ckpt: BTreeMap::new(),
                logged: BTreeMap::new(),
                trimmed: BTreeSet::new(),
                last_trim_min: 0,
                fresh: Ranges::default(),
                must: Ranges::default(),
                nodes: BTreeMap::new(),
                data_rounds: 0,
                yields: 0,
                late_commits: 0,
                late_blocks: 0,
            }),
            late: late::State::new(),
            journal: Shared::new(None),
            blocks,
            inodes: groups * ipg,
            filetype: incompat & INCOMPAT_FILETYPE != 0,
            zone: core::cell::OnceCell::new(),
            zone_log: core::cell::OnceCell::new(),
            last_flush: ACell::new(0),
            times_last: ACell::new(0),
            times_at: ACell::new(0),
            flush_kicked: core::sync::atomic::AtomicBool::new(false),
            users: Shared::new(BTreeMap::new()),
            orphans: Shared::new(BTreeSet::new()),
            cutting: Shared::new(BTreeSet::new()),
            linkable: Shared::new(BTreeSet::new()),
            warmed: Cell::new((0, 0)),
            quotas: crate::quota::Table::new(),
            errors: core::sync::atomic::AtomicU16::new(errors),
            halted: core::sync::atomic::AtomicBool::new(false),
            dead: core::sync::atomic::AtomicBool::new(false),
            name: crate::block::part_name(&disk),
            disk,
            io,
            broken: Broken(AtomicUsize::new(0), core::sync::atomic::AtomicPtr::new(core::ptr::null_mut()), core::sync::atomic::AtomicU32::new(0)),
            swapfiles: Shared::new(BTreeSet::new()),
            names: Shared::with(Names { dirs: BTreeMap::new(), len: 0 }, &NAME_BOOK),
            wgen: ACell::new(0),
            writing: ACell::new(0),
            flushing: ACell::new(0),
            flush_seq: ACell::new(0),
            flush_done: Cell::new((0, Ok(false))),
            flush_err: Cell::new(0),
            block_ns: Cell::new(0),
            names_gen: ACell::new(0),
            metas: Shared::with(BTreeMap::new(), &META_BOOK),
            meta_ver: ACell::new(0),
            shared_hits: AtomicU64::new(0),
            resv: [const { Cell::new(Resv { ino: 0, start: 0, end: 0 }) }; RESV_SLOTS],
            small: [const { AtomicU64::new(0) }; 16],
        });
        fs.note_sizes();
        *fs.gdt.borrow_mut() = vec![0u8; (groups as usize * desc_size).div_ceil(bsize) * bsize];
        fs.read_groups()?;
        let _ = fs.zone.set(fs.meta_zone()?);
        if !fs.ro {
            match fs.journal_open() {
                Ok(j) => {
                    let has = j.is_some();
                    *fs.journal.borrow_mut() = j;
                    // 再生で書きかわったかもしれないので、覚えていたものを捨てて読みなおす
                    fs.drop_cache();
                    if Geo::of(&fs.sb.borrow(), fs.disk.len)? != geo {
                        return Err(RESHAPED);
                    }
                    fs.read_groups()?;
                    if fs.zone.get() != Some(&fs.meta_zone()?) {
                        return Err(RESHAPED);
                    }
                    if has {
                        println!("extfs: journal on");
                    }
                }
                Err(e) => {
                    println!("extfs: journal: {}", e);
                    return Err(e);
                }
            }
        } else if incompat & INCOMPAT_RECOVER != 0 {
            println!("extfs: journal needs recovery");
        }
        // 根がディレクトリでなければ、使いようがない (Linux の "corrupt root inode, run e2fsck")
        let root = fs.read_inode(ROOT_INO).map_err(|e| if e == -EIO { READ_ERROR } else { BAD_ROOT })?;
        if root.mode() & S_IFMT != S_IFDIR || root.size() == 0 {
            return Err(BAD_ROOT);
        }
        if !fs.ro && let Err(e) = fs.process_orphans() {
            println!("extfs: orphan list: error {}", e);
        }
        {
            // 前に見つけたこわれ (note_broken か、ほかの OS)。Linux も "mounting fs with errors, running e2fsck is recommended"
            let sb = fs.sb.borrow();
            if u16_at(&sb, 0x3a) & ERROR_FS != 0 {
                let func: String = sb[0x1e0..0x200].iter().take_while(|&&c| c != 0).map(|&c| if c.is_ascii_graphic() { c as char } else { '?' }).collect();
                println!("extfs: the file system has errors ({} since the last fsck, the last at {}:{}): run e2fsck on {}", u32_at(&sb, 0x194), func, u32_at(&sb, 0x1d4), fs.name);
            }
        }
        let kind = if fs.extents { "ext4" } else { "ext2" };
        println!("extfs: {} on {}: {} MiB, {} groups{}{}", kind, fs.name, blocks * bsize as u64 / (1024 * 1024), groups, if csum { ", metadata_csum" } else { "" }, if fs.ro { ", read-only" } else { "" });
        if fs.awu.0 != 0 {
            println!("extfs: DIO atomic writes awu_min: {}, awu_max: {}", fs.awu.0, fs.awu.1);
        }
        Ok(fs)
    }

    /// グループの表を読んで、確かめる (Linux の ext4_check_descriptors)
    fn read_groups(&self) -> Result<(), &'static str> {
        let table = self.first_data_block + 1;
        for (i, chunk) in self.gdt.borrow_mut().chunks_mut(self.bsize).enumerate() {
            chunk.copy_from_slice(&self.read_block(table + i as u64).map_err(|_| READ_ERROR)?);
        }
        let head = table + (self.groups as usize * self.desc_size).div_ceil(self.bsize) as u64;
        let itb = (self.ipg as usize * self.inode_size).div_ceil(self.bsize) as u64;
        let inside = |b: u64, n: u64| b >= head && b < self.blocks && n <= self.blocks - b;
        for g in 0..self.groups {
            if !inside(self.block_bitmap(g), 1) || !inside(self.inode_bitmap(g), 1) || !inside(self.inode_table(g), itb) {
                println!("extfs: group {}: bitmaps at {} and {}, inode table at {}", g, self.block_bitmap(g), self.inode_bitmap(g), self.inode_table(g));
                return Err("group descriptors corrupted");
            }
        }
        Ok(())
    }

    /// ファイルのものではないブロックを並べる (zone)。重なっていればこわれている (Linux の ext4_setup_system_zone)
    fn meta_zone(&self) -> Result<Vec<(u64, u64)>, &'static str> {
        let table = (self.groups as usize * self.desc_size).div_ceil(self.bsize) as u64 + u16_at(&self.sb.borrow(), 0xce) as u64;
        let itb = (self.ipg as usize * self.inode_size).div_ceil(self.bsize) as u64;
        let mut v = Vec::new();
        for g in 0..self.groups {
            if self.has_super(g) {
                v.push((self.group_start(g), self.group_start(g) + 1 + table));
            }
            v.push((self.block_bitmap(g), self.block_bitmap(g) + 1));
            v.push((self.inode_bitmap(g), self.inode_bitmap(g) + 1));
            v.push((self.inode_table(g), self.inode_table(g) + itb));
        }
        join_runs(v).ok_or("metadata blocks overlap")
    }

    /// ファイルのものになれるブロックか [b, b + n) (Linux の ext4_inode_block_valid)
    // [lockless]
    fn valid(&self, b: u64, n: u64) -> bool {
        if b <= self.first_data_block || b >= self.blocks || n == 0 || n > self.blocks - b {
            return false;
        }
        [&self.zone, &self.zone_log].into_iter().all(|z| {
            z.get().is_none_or(|z| {
                let i = z.partition_point(|&(s, _)| s < b + n);
                i == 0 || z[i - 1].1 <= b
            })
        })
    }

    /// 名前の指す inode の番号として正しいか (Linux の ext4_valid_inum)
    // [lockless]
    fn valid_ino(&self, ino: u32) -> bool {
        ino == ROOT_INO || (ino >= self.first_ino() && ino <= self.inodes)
    }

    /// ディレクトリの項目に書く種類。filetype の機能がなければ書かない (そこは名前の長さの上のバイト。Linux の
    /// ext4_set_de_type)
    // [lockless]
    fn file_type(&self, mode: u32) -> u8 {
        if self.filetype { ftype(mode) } else { 0 }
    }

    // [lockless]
    fn first_ino(&self) -> u32 {
        self.first_ino
    }

    /// 起動のときに読んだルートの、根の inode
    pub fn root(self: &Rc<Self>) -> InodeRef {
        let _e = fs_lock();
        ROOT_FS.set(self.clone());
        // 大きなロックなしの作る・消す・開く・stat (fastdir.rs)
        crate::fastdir::register(|e, id| by_id(e, id).map(|fs| fs as &dyn crate::fastdir::FastFs));
        // 読みたいブロックを眠って読む (proc::io_restart)
        crate::proc::set_io_fetch(|id, b, n| {
            let e = fs_lock();
            let Some(fs) = by_id(&e, id).cloned() else { return false };
            crate::proc::io_sleepable(|| fs.read_ahead(b, n as usize).map_or_else(|e| e == -crate::vfs::ERETRY, |k| k > 0))
        });
        // メモリが足りないときに、だれも写していない古いブロックを捨てる (Linux の super_block の shrinker)
        crate::vm::register_shrinker(|n, keep, look| {
            shrink_each(n, |fs, n| fs.shrink(n, keep, look));
        });
        // memory の入れものの中の回収 (memory.max、memory.high、memory.reclaim) で、その入れもののブロックを捨てる
        crate::vm::register_memcg_shrinker(|s, n, look| shrink_each(n, |fs, n| fs.shrink_memcg(s, n, look)));
        // 写しを外したばかりのページは、列をさがさずに捨てる
        crate::vm::register_dropper(|id, ps| {
            if crate::smp::fs_shared_here() && !crate::smp::fs_owned_here() {
                return;
            }
            let e = fs_lock();
            let fs = ROOT_FS.get().into_iter().chain(others(&e).iter()).find(|fs| fs.fs == id);
            if let Some(mut c) = fs.and_then(|fs| fs.cache.try_borrow_mut()) {
                c.drop_pages(ps);
            }
        });
        ExtInode::make(self, ROOT_INO)
    }

    /// 起動のときのルートのものか
    // [lockless]
    fn is_root(&self) -> bool {
        ROOT_FS.get().is_some_and(|r| r.fs == self.fs)
    }

    /// メモリが足りないとき (vm::reclaim の shrinker): だれも写していない、書いていない古いブロックを n こまで捨てる。ふだんは
    /// キャッシュが上限をこえたときに 1 つずつ捨てるだけなので、写しの表やページキャッシュが手放したページ (写していた
    /// 3.4 GB のモデルの、しばらく触れていないところ) は、ここで捨てないと空かない。この CPU が ext4 のロックを
    /// いっしょに持っているとき (ひとりで持てない) と、キャッシュをさわっている途中なら何もしない。keep 枚は残す。
    /// 捨てられないものは look こまで見る (列の 1 周まで)。捨てた数
    fn shrink(&self, n: usize, keep: usize, look: usize) -> usize {
        let Some(mut c) = self.cache.try_borrow_mut() else { return 0 };
        if n == usize::MAX {
            return c.evict_all();
        }
        let mut freed = 0;
        let mut left = look.min(c.map.len());
        while freed < n && c.map.len() > keep && c.evict_within(&mut left, true) {
            freed += 1;
        }
        freed
    }

    /// memory の入れもの s とその子孫が charge した、写していない書いたあとのブロックを n こまで捨てる (vm::reclaim_memcg の
    /// shrinker)。shrink と同じく、ext4 のロックをいっしょに持っているときと、キャッシュをさわっている途中なら何もしない
    fn shrink_memcg(&self, s: u16, n: usize, look: usize) -> usize {
        let Some(mut c) = self.cache.try_borrow_mut() else { return 0 };
        c.evict_memcg(s, n, look)
    }

    /// まだディスクに書いていないブロック (メタデータと中身) と、いま書いているブロックのバイト数 (/proc/meminfo の
    /// Dirty と Writeback)
    pub fn dirty_bytes(&self) -> (u64, u64) {
        let c = self.cache.borrow();
        let b = self.bsize as u64;
        ((c.dirty.len() + c.data.len()) as u64 * b, c.writeback.blocks() * b)
    }

    /// /proc/ai/fs の、このファイルシステムの中の様子 (1 つの JSON のオブジェクト)
    pub fn stats_json(&self) -> alloc::string::String {
        let _e = fs_lock();
        let c = self.cache.borrow();
        let j = self.journal.borrow();
        let journal = match j.as_ref() {
            Some(j) => alloc::format!("{{\"capacity\":{},\"seq\":{}}}", j.capacity(), j.seq()),
            None => alloc::string::String::from("null"),
        };
        let sb = self.sb.borrow();
        let since = crate::timer::coarse_ticks().saturating_sub(self.last_flush.get()) / crate::timer::HZ;
        alloc::format!(
            "{{\"block_size\":{},\"ro\":{},\"cache\":{{\"blocks\":{},\"limit\":{},\"dirty_meta\":{},\"dirty_data\":{},\"hits\":{},\"misses\":{},\"readahead\":{},\"evictions\":{},\"flushes\":{},\"written_meta\":{},\"written_data\":{},\"commits\":{},\"slept_flushes\":{},\"skipped_flushes\":{},\"data_rounds\":{},\"yields\":{},\"late_commits\":{},\"late_blocks\":{},\"writeback\":{},\"unplaced_meta\":{},\"last_flush_s\":{}}},\"journal\":{},\"metas\":{{\"entries\":{},\"max\":{}}},\"names\":{{\"entries\":{},\"max\":{}}},\"inodes_in_use\":{},\"orphans\":{},\"blocks\":{{\"total\":{},\"free\":{}}},\"inodes\":{{\"total\":{},\"free\":{}}}}}",
            self.bsize,
            self.ro,
            c.map.len(),
            cache_limit(self.bsize),
            c.dirty.len(),
            c.data.len(),
            c.hits + self.shared_hits.load(Ordering::Relaxed),
            c.misses,
            c.readahead,
            c.evictions,
            c.flushes,
            c.written_meta,
            c.written_data,
            c.commits,
            c.slept_flushes,
            c.skipped_flushes,
            c.data_rounds,
            c.yields,
            c.late_commits,
            c.late_blocks,
            c.writeback.blocks(),
            c.ckpt.len(),
            since,
            journal,
            self.metas.borrow().len(),
            METAS_MAX,
            self.names.borrow().len,
            NAMES_MAX,
            self.users.borrow().len(),
            self.orphans.borrow().len(),
            self.blocks_count(),
            self.free_count(),
            u32_at(&sb, 0),
            u32_at(&sb, 16)
        )
    }

    pub fn kind(&self) -> &'static str {
        if self.extents { "ext4" } else { "ext2" }
    }

    fn check_rw(&self) -> Result<(), i64> {
        match () {
            _ if self.disk.gone() => Err(-EIO),
            _ if self.shut() => Err(-EROFS),
            _ => Ok(()),
        }
    }

    /// 新しく書かせない (こわれを見つけて止めたもの (on_error) は、前に書いたものの書き出しだけをつづける)
    // [lockless]
    fn shut(&self) -> bool {
        self.no_write() || self.halted.load(Ordering::Relaxed)
    }

    // [lockless]
    fn no_write(&self) -> bool {
        self.ro || self.sealed.load(Ordering::Relaxed) || self.disk.gone()
    }

    // ---- ブロック ----

    // [lockless]
    fn with_block<T>(&self, b: u64, f: impl FnOnce(&mut [u8]) -> T) -> Result<T, i64> {
        self.with_block_near(b, 0, f)
    }

    /// 番号 ino の inode のある、inode 表のブロック b。キャッシュになければ、まわりの使っているところもいっしょに読む
    /// (Linux の inode_readahead_blks: となりの inode もすぐに要る。ls -l、cp -a、プログラムの起動)
    // [lockless]
    fn with_inode_block<T>(&self, b: u64, ino: u32, f: impl FnOnce(&mut [u8]) -> T) -> Result<T, i64> {
        self.with_block_near(b, ino, f)
    }

    /// inode 表のブロック b (ino の inode のある) を読むときに、いっしょに読むところ: (はじめ, 数)
    // [lockless]
    fn inode_ahead(&self, b: u64, ino: u32) -> (u64, usize) {
        let g = self.group_of(ino);
        let (t, per) = (self.inode_table(g), (self.bsize / self.inode_size) as u32);
        // まだ使われていない残り (itable_unused) は、初期化していないかもしれない
        let used = if self.csum { self.ipg - self.gd_cnt(g, 0x1c, 0x32).min(self.ipg) } else { self.ipg };
        let start = t + (b - t) / READ_AHEAD as u64 * READ_AHEAD as u64;
        let end = (t + used.div_ceil(per) as u64).min(start + READ_AHEAD as u64).max(b + 1);
        (start, (end - start) as usize)
    }

    /// with_block の中身。ino が 0 でなければ、その inode のあるブロック (with_inode_block)
    // [lockless]
    fn with_block_near<T>(&self, b: u64, ino: u32, f: impl FnOnce(&mut [u8]) -> T) -> Result<T, i64> {
        if shared_here() {
            // いっしょに持っているあいだは表が変わらないので、帳簿のロックなしで引く (なければ読まない: 作る・消すは
            // 読むブロックがみなキャッシュにあることを確かめてから)。中身は、ディレクトリのロックと ALLOC が分ける
            let Some(page) = self.shared_lookup(b) else {
                // 大きなロックなしの stat や open: ロックをみな放してから読んで、やりなおす (entry::enter)
                if b < self.blocks {
                    let (start, n) = if ino != 0 { self.inode_ahead(b, ino) } else { (b, 1) };
                    crate::proc::fast_want(self.fs, start, n as u64);
                }
                return Err(-NOIO_EAGAIN);
            };
            self.shared_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(f(unsafe { core::slice::from_raw_parts_mut(page, self.bsize) }));
        }
        let mut c = self.cache.borrow_mut();
        let page = match c.map.get(&b).copied() {
            Some(p) => {
                c.hits += 1;
                p
            }
            // ファイルシステムの外 (こわれた番号。読めたものしかキャッシュにはないので、見るのはここだけでよい)
            None if b >= self.blocks => return Err(self.broken()),
            // ディスクを読まない区間 (proc::noio: preadv2 の RWF_NOWAIT): キャッシュになければ EAGAIN
            None if crate::proc::noio_on() => return Err(-NOIO_EAGAIN),
            // たどりなおせる道 (proc::io_restart): 読みたいところを書きとめて、ほどく
            None if self.writing.get() == 0 && {
                let (start, n) = if ino != 0 { self.inode_ahead(b, ino) } else { (b, 1) };
                // lockless-ok: 大きなロックなしの道は shared_here でもどっている
                crate::proc::io_want(self.fs, start, n as u64)
            } =>
            {
                return Err(-NOIO_EAGAIN);
            }
            None if ino != 0 => {
                drop(c);
                let (start, n) = self.inode_ahead(b, ino);
                // lockless-ok: 上と同じく、大きなロックなしの道は shared_here でもどっている
                match self.read_ahead(start, n) {
                    Err(e) if e == -crate::vfs::ERETRY => return Err(e),
                    // となりのブロックが読めなくても、b は読めるかもしれない
                    _ => return self.with_block(b, f),
                }
            }
            // 読むだけの道 (proc::io_sleepable) で、書く操作の中でなければ、ディスクを眠って待つ
            None if self.writing.get() == 0 && crate::proc::io_sleep_ok() => {
                drop(c);
                // lockless-ok: 大きなロックなしの道 (fastdir、statc) は ext4 のロックをいっしょに持つ (shared_here) ので上で
                // もどる。ディスクを待って眠るのは大きなロックの道だけ
                return self.with_block_sleep(b, f);
            }
            None => {
                c.misses += 1;
                // lockless-ok: 上と同じく、大きなロックなしの道は shared_here でもどっている
                let _m = self.refault(b, 1);
                if cache_full(c.map.len(), self.bsize) {
                    c.evict_one();
                }
                // ページがなければ、書き終わったブロックを捨てて作る (ディスクから全部読むので 0 にしない)
                let p = match kalloc::alloc_dirty() {
                    Some(p) => p,
                    None if c.evict_one() => kalloc::alloc_dirty().ok_or(-ENOSPC)?,
                    None => return Err(-ENOSPC),
                };
                let buf = unsafe { core::slice::from_raw_parts_mut(p, self.bsize) };
                if crate::block::read(&self.disk, b * (self.bsize / crate::block::SECTOR) as u64, buf).is_err() {
                    kalloc::free(p);
                    return Err(-EIO);
                }
                charge_file(p);
                c.map.insert(b, p, 0);
                p
            }
        };
        drop(c);
        Ok(f(unsafe { core::slice::from_raw_parts_mut(page, self.bsize) }))
    }

    /// with_block の、ディスクを眠って待つ道 (キャッシュになかった)。眠るあいだはキャッシュを借りない。
    /// 起きたら: 読んだものはキャッシュに入れる (ほかの人が先に入れていれば、そちらを使う)。そのあいだに書く操作があった
    /// (wgen が変わった) なら、b がまだ読みたかったブロックかわからないので ERETRY: やりなおせば、こんどはキャッシュにある
    /// (前は捨てていた。だれかが書きつづけているあいだ、読みは何度やっても進まなかった)
    fn with_block_sleep<T>(&self, b: u64, f: impl FnOnce(&mut [u8]) -> T) -> Result<T, i64> {
        let g0 = self.wgen.get();
        let p = match kalloc::alloc_dirty() {
            Some(p) => p,
            None => {
                self.cache.borrow_mut().evict_one();
                kalloc::alloc_dirty().ok_or(-ENOSPC)?
            }
        };
        let id = {
            let mut c = self.cache.borrow_mut();
            c.misses += 1;
            c.read_begin(b, b + 1)
        };
        let buf = unsafe { core::slice::from_raw_parts_mut(p, self.bsize) };
        let _m = self.refault(b, 1);
        let r = crate::block::read_wait(&self.disk, b * (self.bsize / crate::block::SECTOR) as u64, buf);
        let mut c = self.cache.borrow_mut();
        let fresh = c.read_end(id);
        if r.is_err() {
            drop(c);
            kalloc::free(p);
            return Err(-EIO);
        }
        let page = match c.map.get(&b) {
            Some(&q) => {
                kalloc::free(p);
                q
            }
            None if !fresh => {
                drop(c);
                kalloc::free(p);
                return Err(-crate::vfs::ERETRY);
            }
            None => {
                if cache_full(c.map.len(), self.bsize) {
                    c.evict_one();
                }
                charge_file(p);
                c.map.insert(b, p, 0);
                p
            }
        };
        drop(c);
        if self.wgen.get() != g0 {
            return Err(-crate::vfs::ERETRY);
        }
        Ok(f(unsafe { core::slice::from_raw_parts_mut(page, self.bsize) }))
    }

    /// ディスクから読まずに、b のページを用意する (中身はゼロ。すでにキャッシュにあればそのまま)。
    /// 新しく作ったブロックや、ブロックまるごと書きかえるときに (読んでもすぐ上書きするので)
    // [lockless]
    fn with_block_new<T>(&self, b: u64, f: impl FnOnce(&mut [u8]) -> T) -> Result<T, i64> {
        self.with_block_new_adopt(b, None, f)
    }

    /// with_block_new で、ファイル ino のブロック lb としてとるとき (adopt): そこを写しているところが穴の 0 のページを
    /// 持っていれば (vm::adopt_hole)、そのページをこのブロックのページにする (写している人にそのまま映る)
    // [lockless]
    fn with_block_new_adopt<T>(&self, b: u64, adopt: Option<(u32, u64)>, f: impl FnOnce(&mut [u8]) -> T) -> Result<T, i64> {
        if b >= self.blocks {
            return Err(self.broken());
        }
        // 写しの表は大きなロックのもの。大きなロックなしの書きたし (fast_append) がとるのは終わりの先のブロックだけで、
        // 終わりの先は写せない (SIGBUS。切りつめたところは drop_file_pages が外す) ので、引きとる穴のページはない
        let adopted = match adopt {
            Some((ino, lb)) if self.bsize == PGSIZE && crate::smp::holding() => crate::vm::adopt_hole((self.fs, ino as u64), lb as usize),
            _ => None,
        };
        // いっしょに持っているとき、もう表にあれば帳簿のロックなしで (fast_append が先に入れた 0 のページ)
        if adopted.is_none()
            && shared_here()
            && let Some(page) = self.shared_lookup(b)
        {
            return Ok(f(unsafe { core::slice::from_raw_parts_mut(page, self.bsize) }));
        }
        // いっしょに持っているとき (fast_append の新しいブロック) は、表に足すのを map_edit の中で。捨てない (ほかの CPU が
        // 引いたページを使っているかもしれない: 表が大きくなりすぎたぶんは、ひとりで持つものが次に足すときに捨てる)
        let shared = shared_here();
        let mut c = self.cache.borrow_mut();
        let have = c.map.get(&b).copied();
        let page = match (have, adopted) {
            (_, Some(p)) => {
                if let Some(old) = c.map.insert(b, p, 0) {
                    c.release_page(b, old);
                }
                p
            }
            (Some(p), None) => p,
            (None, None) => {
                if !shared && cache_full(c.map.len(), self.bsize) {
                    c.evict_one();
                }
                // kalloc::alloc が 0 にしたページ
                let p = match kalloc::alloc() {
                    Some(p) => p,
                    None if !shared && c.evict_one() => kalloc::alloc().ok_or(-ENOSPC)?,
                    None => return Err(-ENOSPC),
                };
                crate::workingset::forget(self.fs, b);
                charge_file(p);
                if shared {
                    map_edit(|| c.map.insert(b, p, 0));
                } else {
                    c.map.insert(b, p, 0);
                }
                p
            }
        };
        drop(c);
        Ok(f(unsafe { core::slice::from_raw_parts_mut(page, self.bsize) }))
    }

    /// ブロック b のページそのもの (参照をひとつ足して。使い終えたら kalloc::put)。なければディスクから読む
    fn frame(&self, b: u64) -> Result<*mut u8, i64> {
        let p = self.with_block(b, |d| d.as_mut_ptr())?;
        kalloc::get(p);
        Ok(p)
    }

    /// ファイル ino を size から upto まで伸ばす: 終わりのブロックの、size からそのブロックの終わり (upto まで) を 0 に
    /// (キャッシュにあるときだけ: 写しで終わりの先に書いたものを消す。Linux の pagecache_isize_extended。キャッシュに
    /// なければ、ディスクの上はもう 0: 切りつめと書き出しが 0 にしている)
    // [lockless]
    fn zero_gap(&self, ino: u32, r: &mut Raw, size: usize, upto: usize) {
        let bs = self.bsize;
        if upto <= size {
            return;
        }
        if bs != PGSIZE {
            // lockless-ok: 大きなロックなしの書きたしは、ブロックが 1 ページのものだけ
            crate::vm::own_zeroed((self.fs, ino as u64), size, upto.min(size.next_multiple_of(PGSIZE)));
        }
        if size % bs == 0 {
            return;
        }
        let Ok(b) = self.map(ino, r, (size / bs) as u64, false) else { return };
        if b == 0 {
            return;
        }
        let end = upto.min((size / bs + 1) * bs) - (size / bs) * bs;
        if let Some(&p) = self.cache.borrow().map.get(&b) {
            unsafe { core::ptr::write_bytes(p.add(size % bs), 0, end - size % bs) };
        }
    }

    /// これから [b, b + n) をディスクから読む。使っているものが入りきらなくて、捨ててはまた読んでいるなら、答えを持っているあいだは
    /// メモリを待っている (psi.rs の memory)
    fn refault(&self, b: u64, n: u64) -> Option<crate::proc::Stall> {
        crate::workingset::refault(self.fs, b, n, crate::workingset::room()).then(crate::proc::memstall)
    }

    /// いまのタスクが、先読みでためてよいブロックの数: 覚えてよい数か、いる入れものの上限の、小さいほうの半分 (それより多くは、
    /// 読んだものをまた捨てることになる)
    fn ahead_room(&self) -> usize {
        let cap = crate::proc::try_current().map_or(u64::MAX, |p| crate::memcg::cap(p.memcg));
        cap.min(cache_limit(self.bsize) as u64) as usize / 2
    }

    /// 先読み: ディスクの b から n ブロックを 1 回で読み、キャッシュにないものを覚える。覚えるページをとってから、そこへじかに
    /// (とれなければ、とれたところまで。空きが min を割っていたら、いるものだけ)。答えは、読んだブロックの数
    fn read_ahead(&self, b: u64, n: usize) -> Result<usize, i64> {
        if b >= self.blocks || n as u64 > self.blocks - b {
            return Err(-EIO);
        }
        struct Pages(Vec<*mut u8>);
        impl Drop for Pages {
            fn drop(&mut self) {
                self.0.iter().for_each(|&p| kalloc::free(p));
            }
        }
        let n = n.min(self.ahead_room() / 4).max(1);
        // やりなおせる道 (proc::io_restart) なら、読まずに書きとめて、ほどく
        if self.writing.get() == 0 && crate::proc::io_want(self.fs, b, n as u64) {
            return Err(-NOIO_EAGAIN);
        }
        let mut pages = Pages(Vec::with_capacity(n));
        {
            let mut c = self.cache.borrow_mut();
            while pages.0.len() < n && (pages.0.is_empty() || !kalloc::below_min()) {
                // 上限をこえていたら 1 つ捨てる (捨てられなくても先読みは続ける: 写されているページで上限をこえているとき)
                if cache_full(c.map.len() + pages.0.len(), self.bsize) {
                    c.evict_one();
                }
                // (ディスクから全部読むので 0 にしない)
                let Some(p) = kalloc::alloc_dirty() else { break };
                pages.0.push(p);
            }
        }
        if pages.0.is_empty() {
            return Ok(0);
        }
        let n = pages.0.len() as u64;
        let _m = self.refault(b, n);
        let read = |sleep| crate::block::read_pages(&self.disk, b * (self.bsize / crate::block::SECTOR) as u64, &pages.0, self.bsize, sleep);
        // 読むだけの道なら眠って待つ (with_block_sleep と同じ: そのあいだに書かれたら、キャッシュに入れてからやりなおす)
        let g0 = self.wgen.get();
        let mut c = if self.writing.get() == 0 && crate::proc::io_sleep_ok() {
            let id = self.cache.borrow_mut().read_begin(b, b + n);
            let r = read(true);
            let mut c = self.cache.borrow_mut();
            let fresh = c.read_end(id);
            r?;
            if !fresh {
                return Err(-crate::vfs::ERETRY);
            }
            c
        } else {
            read(false)?;
            self.cache.borrow_mut()
        };
        // 入れるのは、いまないものだけ
        for (blk, p) in (b..b + n).zip(core::mem::take(&mut pages.0)) {
            if c.map.contains_key(&blk) {
                kalloc::free(p);
                continue;
            }
            charge_file(p);
            c.map.insert(blk, p, AHEAD);
            c.readahead += 1;
        }
        drop(c);
        if self.wgen.get() != g0 { Err(-crate::vfs::ERETRY) } else { Ok(n as usize) }
    }

    /// ファイルのブロック lb がキャッシュになかったとき、どこからどこまで読むか (Linux の page_cache_sync_ra と do_sync_mmap_readahead)。
    /// 開いた口に位置を覚えず、キャッシュを見て決める (Linux の try_context_readahead):
    ///   すぐ前まで読んである      つづけて読んでいる: その長さの 2 倍を、AHEAD_MAX まで
    ///   ファイルのはじめから      AROUND
    ///   ほか                      頼まれた分だけ。写したところのフォルトなら、まわりの AROUND (lb がまん中。プログラムの起動は
    ///                             ファイルのあちこちにさわるので)
    /// 前はどれもまわりの AROUND だったので、つづけて読むと 64 KiB ずつの要求になり、とびとびの 4 KiB の read (データベース) は
    /// 頼んだものの 30 倍を読んだ
    fn window(&self, ino: u32, r: &mut Raw, lb: u64, ra: &crate::vfs::FaultRa) -> (u64, u64) {
        let [around, most, want] = [AROUND, AHEAD_MAX, ra.want.saturating_mul(PGSIZE)].map(|n| (n / self.bsize) as u64);
        let fault = ra.want == 0;
        let last = r.size().div_ceil(self.bsize as u64);
        let to = |n: u64| (lb + n.clamp(1, most)).min(last).max(lb + 1);
        if ra.rand {
            return (lb, to(want));
        }
        let mut before = 0;
        while before < (most / 2).min(lb) && self.map(ino, r, lb - 1 - before, false).is_ok_and(|b| b != 0 && self.cached(b)) {
            before += 1;
        }
        if fault && !ra.seq && before < around / 2 {
            return (lb - lb.min(around / 2), to(around / 2));
        }
        let ahead = if before > 0 { 2 * before } else if lb == 0 || ra.seq { around } else { 0 };
        (lb, to(want.max(ahead)))
    }

    /// ファイルの [fb, end) のうちキャッシュにないものを、ディスクの上でつながっているぶんずつ 1 回で読む。読めなくてもよい
    /// (あとで 1 つずつ)
    fn read_around(&self, ino: u32, r: &mut Raw, (mut fb, end): (u64, u64)) {
        let _p = crate::prof::span("extfs:read_around");
        while fb < end {
            let Ok(b) = self.map(ino, r, fb, false) else { return };
            if b == 0 || self.cached(b) {
                fb += 1;
                continue;
            }
            let mut k = 1;
            while fb + k < end && self.map(ino, r, fb + k, false) == Ok(b + k) && !self.cached(b + k) {
                k += 1;
            }
            match self.read_ahead(b, k as usize) {
                Ok(n) if n > 0 => fb += n as u64,
                _ => return,
            }
        }
    }

    // [lockless]
    fn cached(&self, b: u64) -> bool {
        if shared_here() {
            return self.shared_lookup(b).is_some();
        }
        self.cache.borrow().map.contains_key(&b)
    }

    /// いっしょに持っているあいだの、キャッシュの表の引き (表は、ひとりで持つものか、map_edit の中のものだけが変える。ほかの CPU
    /// が帳簿の中で書く Cache のほかの欄にはさわらない)
    // [lockless]
    fn shared_lookup(&self, b: u64) -> Option<*mut u8> {
        // 表を変えている (map_edit) あいだは待つ。自分の CPU の印を立ててから表の印を見る (map_edit は表の印を立ててから
        // CPU の印を見る)。割り込みは止まっているので、引いているあいだに CPU は替わらない
        let me = &MAP_READERS[crate::smp::id()].0;
        let mut w = Wait::new();
        loop {
            me.store_mb(1);
            if !MAP_EDIT.load(Ordering::SeqCst) {
                break;
            }
            me.store(0, Ordering::Release);
            while MAP_EDIT.load(Ordering::Relaxed) {
                w.spin();
            }
        }
        let p = unsafe { (*core::ptr::addr_of!((*self.cache.0.as_ptr()).map.map)).get(&b).copied() };
        me.store(0, Ordering::Release);
        p
    }

    // [lockless]
    fn read_block(&self, b: u64) -> Result<Vec<u8>, i64> {
        self.with_block(b, |d| d.to_vec())
    }

    /// メタデータのブロックを書きかえる (ディスクへは flush でジャーナルを通して)
    // [lockless]
    fn modify_block<T>(&self, b: u64, f: impl FnOnce(&mut [u8]) -> T) -> Result<T, i64> {
        let r = self.with_block(b, f)?;
        self.mark(Mark::Meta(b));
        Ok(r)
    }

    /// メタデータのブロックを、まるごと書きかえる (キャッシュになくても、ディスクからは読まない)
    // [lockless]
    fn whole_block(&self, b: u64, data: &[u8]) -> Result<(), i64> {
        self.with_block_new(b, |d| d.copy_from_slice(data))?;
        self.mark(Mark::Meta(b));
        Ok(())
    }

    /// キャッシュの印をつける (MarkBatch のあいだはためる。いっぱいならためたものといっしょにいまつける)
    // [lockless]
    fn mark(&self, x: Mark) {
        let m = my_marks();
        if m.on {
            // 同じ inode 表のブロックやビットマップに、続けてつけることが多い
            if let Mark::Meta(b) = x
                && m.m[..m.n].iter().any(|y| matches!(y, Mark::Meta(c) if *c == b))
                && !m.m[..m.n].iter().any(|y| matches!(y, Mark::Lazy(c, ..) | Mark::Data(c) if *c == b))
            {
                return;
            }
            if m.n < MARKS_MAX {
                m.m[m.n] = x;
                m.n += 1;
                return;
            }
            let mut c = self.cache.borrow_mut();
            m.m[..m.n].iter().for_each(|&y| c.apply(y));
            m.n = 0;
            c.apply(x);
            return;
        }
        self.cache.borrow_mut().apply(x);
    }

    /// ブロック b のディレクトリか extent の木のチェックサムがまだなら、いま計算する (ジャーナルやディスクへ写す前に)
    pub(super) fn settle_csum(&self, b: u64) -> Result<(), i64> {
        let e = {
            let mut c = self.cache.borrow_mut();
            if c.lazy_csum.is_empty() { None } else { c.lazy_csum.remove(&b) }
        };
        match e {
            Some((dir, generation, Later::Dir)) => self.with_block(b, |d| self.set_dir_csum(dir, generation, d))?,
            Some((ino, generation, Later::Extent)) => self.with_block(b, |d| self.set_extent_csum(ino, generation, d))?,
            None => {}
        }
        Ok(())
    }

    /// ファイルの中身のブロックを書きかえる (flush で、ジャーナルより先に直接)。
    /// fresh なら、ディスクから読まずにゼロから (新しいブロックか、まるごと書きかえるとき)
    fn modify_data_block<T>(&self, b: u64, f: impl FnOnce(&mut [u8]) -> T) -> Result<T, i64> {
        self.modify_data_block_as(b, false, f)
    }

    fn modify_data_block_as<T>(&self, b: u64, fresh: bool, f: impl FnOnce(&mut [u8]) -> T) -> Result<T, i64> {
        self.modify_data_block_adopt(b, fresh, None, f)
    }

    /// modify_data_block_as で、fresh なら ino のブロック lb として (写しの穴のページを引きとる: with_block_new_adopt)
    // [lockless]
    fn modify_data_block_adopt<T>(&self, b: u64, fresh: bool, adopt: Option<(u32, u64)>, f: impl FnOnce(&mut [u8]) -> T) -> Result<T, i64> {
        let r = if fresh { self.with_block_new_adopt(b, adopt, f)? } else { self.with_block(b, f)? };
        self.mark(Mark::Data(b));
        Ok(r)
    }

    /// 覚えているブロックをぜんぶ捨てる (書いていないものはないこと)
    fn drop_cache(&self) {
        let mut c = self.cache.borrow_mut();
        for (b, p) in c.map.take(0, u64::MAX) {
            c.release_page(b, p);
        }
    }

    /// スーパーブロックの入ったブロックと、その中の場所
    fn sb_block(&self) -> (u64, usize) {
        if self.bsize == 1024 { (1, 0) } else { (0, 1024) }
    }

    /// キャッシュにある、スーパーブロックの入ったブロックの、スーパーブロックのところ (なければ何もしない)
    fn sb_cached(&self, f: impl FnOnce(&mut [u8])) {
        let (b, off) = self.sb_block();
        if let Some(&p) = self.cache.borrow().map.get(&b) {
            // SAFETY: キャッシュのページは 1 ブロック (bsize) ぶんで、off + 1024 はその中。表を借りているあいだは返されない
            f(unsafe { core::slice::from_raw_parts_mut(p.add(off), 1024) });
        }
    }

    /// blk を本当の場所へ書いた。スーパーブロックの入ったものなら、その中身 (d) を覚える (sb_disk)
    fn sb_written(&self, blk: u64, d: &[u8]) {
        let (b, off) = self.sb_block();
        if blk == b {
            *self.sb_disk.borrow_mut() = d[off..off + 1024].to_vec();
        }
    }

    // ---- スーパーブロックとグループディスクリプタ ----

    fn sb_u64(&self, lo: usize, hi: usize) -> u64 {
        let sb = self.sb.borrow();
        u32_at(&sb, lo) as u64 | if self.desc_size >= 64 { (u32_at(&sb, hi) as u64) << 32 } else { 0 }
    }

    // [lockless]
    #[inline]
    fn blocks_count(&self) -> u64 {
        self.blocks
    }

    /// 空いているブロックの数 (スーパーブロックのもの)
    // [lockless]
    #[inline]
    fn free_count(&self) -> u64 {
        self.sizes[1].load(Ordering::Relaxed)
    }

    /// スーパーブロックの、ブロックをとるたびに見る数を写しておく (ALLOC を取らずに読めるように: 4 つの CPU が小さいファイルを
    /// 作ると、変わらない数を読むだけの人が ALLOC に並んで、CPU の 19% をそこで使った)
    pub(super) fn note_sizes(&self) {
        for (i, (lo, hi)) in [(8, 0x154), (12, 0x158)].into_iter().enumerate() {
            self.sizes[i].store(self.sb_u64(lo, hi), Ordering::Relaxed);
        }
    }

    // [lockless]
    fn sb_add_free_blocks(&self, delta: i64) {
        let v = (self.free_count() as i64 + delta) as u64;
        self.sizes[1].store(v, Ordering::Relaxed);
        let mut sb = self.sb.borrow_mut();
        put32(&mut sb, 12, v as u32);
        if self.desc_size >= 64 {
            put32(&mut sb, 0x158, (v >> 32) as u32);
        }
        drop(sb);
        self.adirty.borrow_mut().sb = true;
    }

    // [lockless]
    fn sb_add_free_inodes(&self, delta: i64) {
        let mut sb = self.sb.borrow_mut();
        let v = (u32_at(&sb, 16) as i64 + delta) as u32;
        put32(&mut sb, 16, v);
        drop(sb);
        self.adirty.borrow_mut().sb = true;
    }

    /// こわれているところを見つけるたびに: どこで見つけたかを知らせて (Linux の "EXT4-fs error"。aios health がこの行を見る)、
    /// 次の書き出しでスーパーブロックに書きのこす
    // [lockless]
    #[track_caller]
    fn broken(&self) -> i64 {
        static SAY: crate::kmsg::Ratelimit = crate::kmsg::Ratelimit::new();
        let at = core::panic::Location::caller();
        self.broken.1.store(at as *const _ as *mut _, Ordering::Relaxed);
        self.broken.2.store(now_secs(), Ordering::Relaxed);
        self.broken.0.fetch_add(1, Ordering::Release);
        if SAY.ok("extfs") {
            println!("extfs: error: corrupted file system on {} ({})", self.name, at);
        }
        self.on_error();
        -EUCLEAN
    }

    /// extent の木の節の頭 (Linux の __ext4_ext_check): 印、数、深さ (depth なら、それ)、はじめのキー (key: 親のキーと同じ。
    /// 同じ節を 2 つのところからたどらない)。項目の数
    // [lockless]
    #[track_caller]
    fn ext_head(&self, node: &[u8], depth: Option<u16>, key: Option<u32>) -> Result<usize, i64> {
        let (n, max, d) = (u16_at(node, 2) as usize, u16_at(node, 4) as usize, u16_at(node, 6));
        let bad = u16_at(node, 0) != EXT_MAGIC
            || max == 0
            || max > (node.len() - 12) / 12
            || n > max
            || depth.map_or(d > EXT_MAX_DEPTH, |x| x != d)
            || (n == 0 && d > 0)
            || (n > 0 && key.is_some_and(|k| k != u32_at(node, 12)));
        if bad { Err(self.broken()) } else { Ok(n) }
    }

    /// 節の項目が、重ならずに並んでいるか (書きかえる前に。Linux の ext4_valid_extent_entries)
    // [lockless]
    #[track_caller]
    fn ext_sorted(&self, node: &[u8], n: usize) -> Result<(), i64> {
        let leaf = u16_at(node, 6) == 0;
        let mut next = 0u64;
        for i in 0..n {
            let e = 12 + i * 12;
            let b = u32_at(node, e) as u64;
            let len = u16_at(node, e + 4) as u32;
            let len = if !leaf { 1 } else if len > EXT_INIT_MAX_LEN { len - EXT_INIT_MAX_LEN } else { len };
            if b < next || len == 0 || b + len as u64 > 1 << 32 {
                return Err(self.broken());
            }
            next = b + len as u64;
        }
        Ok(())
    }

    /// 項を読む: first から 4 バイトの 0 まで。値は base からの場所。こわれていれば EUCLEAN、値を別の inode に持つものは EOPNOTSUPP
    fn xa_parse(&self, d: &[u8], first: usize, base: usize) -> Result<Vec<Xa>, i64> {
        let mut out = Vec::new();
        let mut at = first;
        while at + 4 <= d.len() && u32_at(d, at) != 0 {
            if at + 16 > d.len() {
                return Err(self.broken());
            }
            let nl = d[at] as usize;
            let (offs, inum, size) = (u16_at(d, at + 2) as usize, u32_at(d, at + 4), u32_at(d, at + 8) as usize);
            if inum != 0 {
                return Err(-EOPNOTSUPP);
            }
            if at + 16 + nl > d.len() || (size != 0 && base + offs + size > d.len()) {
                return Err(self.broken());
            }
            let value = if size == 0 { Vec::new() } else { d[base + offs..base + offs + size].to_vec() };
            out.push(Xa { index: d[at + 1], name: d[at + 16..at + 16 + nl].to_vec(), value });
            at += (16 + nl + 3) & !3;
        }
        Ok(out)
    }

    /// 見つけたこわれをスーパーブロックに (Linux の ext4_update_super): s_state の EXT4_ERROR_FS、s_error_count、はじめとさいごの
    /// 時刻と場所。次の e2fsck は -f がなくても全部を調べて、直せば消す
    fn note_broken(&self) {
        if self.broken.0.load(Ordering::Relaxed) == 0 || self.ro {
            return;
        }
        if self.halted.load(Ordering::Relaxed) {
            crate::vfs::set_sb_ro(self.fs, true);
        }
        let n = self.broken.0.swap(0, Ordering::Acquire);
        // SAFETY: broken が、数を足す前に入れた 'static の場所
        let Some(at) = (unsafe { self.broken.1.load(Ordering::Relaxed).as_ref() }) else { return };
        let name = at.file().rsplit('/').next().unwrap_or("").as_bytes();
        let mut sb = self.sb.borrow_mut();
        let (state, old) = (u16_at(&sb, 0x3a), u32_at(&sb, 0x194));
        put16(&mut sb, 0x3a, state | ERROR_FS);
        put32(&mut sb, 0x194, old.saturating_add(n as u32));
        // (時刻、行、場所) の置き場: はじめのものと、さいごのもの
        for (time, line, func) in [(0x198, 0x1c8, 0x1a8), (0x1cc, 0x1d4, 0x1e0)].into_iter().skip((old != 0) as usize) {
            put32(&mut sb, time, self.broken.2.load(Ordering::Relaxed));
            put32(&mut sb, line, at.line());
            let f = &mut sb[func..func + 32];
            f.fill(0);
            let k = name.len().min(31);
            f[..k].copy_from_slice(&name[..k]);
        }
        drop(sb);
        self.adirty.borrow_mut().sb = true;
    }

    // ---- orphan リスト ----
    // 消したがまだ使われている inode と、切りつめのとちゅうのものは、superblock の s_last_orphan から i_dtime でつないでおく
    // (ext4 と同じ)。いきなり電源が切れても、次のマウント (や e2fsck) で片付けられる

    fn last_orphan(&self) -> u32 {
        u32_at(&self.sb.borrow(), 0xe8)
    }

    fn set_last_orphan(&self, ino: u32) {
        put32(&mut self.sb.borrow_mut(), 0xe8, ino);
        self.adirty.borrow_mut().sb = true;
    }

    /// リストの頭に足す (r は呼ぶ側が書く)。切りつめのとちゅうのものは、もう入っている
    fn orphan_add(&self, ino: u32, r: &mut Raw) {
        if self.cutting.borrow().contains(&ino) {
            return;
        }
        put32(&mut r.0, 20, self.last_orphan());
        self.set_last_orphan(ino);
    }

    /// リストから外す
    fn orphan_del(&self, ino: u32) -> Result<(), i64> {
        let next = u32_at(&self.read_inode(ino)?.0, 20);
        if self.last_orphan() == ino {
            self.set_last_orphan(next);
            return Ok(());
        }
        let mut cur = self.last_orphan();
        for _ in 0..self.ipg.saturating_mul(self.groups) {
            if cur == 0 {
                break;
            }
            let mut r = self.read_inode(cur)?;
            let d = u32_at(&r.0, 20);
            if d == ino {
                put32(&mut r.0, 20, next);
                return self.write_inode(cur, &r);
            }
            cur = d;
        }
        Ok(())
    }

    /// 切りつめおわった (r は呼ぶ側が書く)。そのあいだに消したもの (orphans) は、リストに残す
    fn cut_done(&self, ino: u32, r: &mut Raw) -> Result<(), i64> {
        if self.cutting.borrow_mut().remove(&ino) && !self.orphans.borrow().contains(&ino) {
            self.orphan_del(ino)?;
            put32(&mut r.0, 20, 0);
        }
        Ok(())
    }

    /// len で切るとき、残るブロックの、その先を 0 にしておく (あとで伸ばしたとき用)
    fn zero_tail(&self, ino: u32, r: &mut Raw, len: usize) -> Result<(), i64> {
        let bs = self.bsize;
        let b = if len % bs != 0 { self.map(ino, r, (len / bs) as u64, false)? } else { 0 };
        if bs != PGSIZE {
            crate::vm::own_zeroed((self.fs, ino as u64), len, len.next_multiple_of(PGSIZE));
        }
        if b != 0 {
            self.modify_data_block(b, |d| d[len % bs..].fill(0))?;
            self.cache.borrow_mut().must.insert(b);
        }
        Ok(())
    }

    /// マウントのとき: 前に残った orphan を片付ける
    fn process_orphans(&self) -> Result<(), i64> {
        if self.last_orphan() == 0 {
            return Ok(());
        }
        let mut n = [0; 2];
        // こわれた並びは、そこまでで捨てる (Linux の ext4_orphan_cleanup。残すと、次に消すものがその先につながる)
        let done = self.walk_orphans(&mut n);
        self.set_last_orphan(0);
        self.flush()?;
        println!("extfs: freed {} orphan inode(s), finished {} truncate(s)", n[0], n[1]);
        done
    }

    /// n: 消した数と、切りつめおわった数
    fn walk_orphans(&self, n: &mut [u32; 2]) -> Result<(), i64> {
        let mut cur = self.last_orphan();
        while cur != 0 && n[0] + n[1] < self.inodes {
            // 番号がおかしいか、使っていないもの (Linux の ext4_orphan_get。もう放したものをまた指す輪も、ここで終わる)
            let (g, bit) = (self.group_of(cur), (cur - 1) % self.ipg);
            if cur == ROOT_INO || !self.valid_ino(cur) || !self.with_block(self.inode_bitmap(g), |d| d[bit as usize / 8] >> (bit % 8) & 1 != 0)? {
                println!("extfs: bad orphan inode {}", cur);
                return Err(self.broken());
            }
            let mut r = self.read_inode(cur)?;
            let next = u32_at(&r.0, 20);
            let live = r.links() != 0;
            if live {
                // 切りつめのとちゅうだった: 大きさの先を外しおわる (Linux の ext4_orphan_cleanup の ext4_truncate)
                let len = r.size() as usize;
                let res = if r.mode() & S_IFMT == S_IFREG && r.flags() & INLINE_DATA_FL == 0 { self.zero_tail(cur, &mut r, len).and_then(|_| self.trunc_blocks(cur, &mut r, len.div_ceil(self.bsize) as u64)) } else { Ok(()) };
                put32(&mut r.0, 20, 0);
                self.write_inode(cur, &r)?;
                res?;
            } else {
                self.release(cur, &mut r)?;
            }
            cur = next;
            n[live as usize] += 1;
        }
        Ok(())
    }

    // [lockless]
    fn gd_off(&self, g: u32) -> usize {
        g as usize * self.desc_size
    }

    /// lo (と 64bit なら hi) の 32 ビットの組
    // [lockless]
    fn gd_blk(&self, g: u32, lo: usize, hi: usize) -> u64 {
        let get = |d: &[u8]| {
            let o = self.gd_off(g);
            u32_at(d, o + lo) as u64 | if self.desc_size >= 64 { (u32_at(d, o + hi) as u64) << 32 } else { 0 }
        };
        if shared_here() {
            // 場所 (ビットマップと inode 表) はマウントしてから変わらない: いっしょに持っているときは帳簿のロックなしで
            // (ほかの CPU が ALLOC の中で書くのは、ほかのところ: 数と印)
            return get(unsafe { &*self.gdt.0.as_ptr() });
        }
        get(&self.gdt.borrow())
    }

    /// lo (と 64bit なら hi) の 16 ビットの組
    // [lockless]
    fn gd_cnt(&self, g: u32, lo: usize, hi: usize) -> u32 {
        let d = self.gdt.borrow();
        let o = self.gd_off(g);
        u16_at(&d, o + lo) as u32 | if self.desc_size >= 64 { (u16_at(&d, o + hi) as u32) << 16 } else { 0 }
    }

    // [lockless]
    fn gd_set_cnt(&self, g: u32, lo: usize, hi: usize, v: u32) {
        let mut d = self.gdt.borrow_mut();
        let o = self.gd_off(g);
        put16(&mut d, o + lo, v as u16);
        if self.desc_size >= 64 {
            put16(&mut d, o + hi, (v >> 16) as u16);
        }
        drop(d);
        self.adirty.borrow_mut().gd.insert(g);
    }

    // [lockless]
    fn gd_add_cnt(&self, g: u32, lo: usize, hi: usize, delta: i32) {
        // 読んで足して書くので、いっしょに持っているものどうしは ALLOC の中で (ビットマップも、スーパーブロックの数も)
        debug_assert!(!shared_here() || ALLOC.mine());
        let v = (self.gd_cnt(g, lo, hi) as i64 + delta as i64).max(0) as u32;
        self.gd_set_cnt(g, lo, hi, v);
    }

    // [lockless]
    fn block_bitmap(&self, g: u32) -> u64 {
        self.gd_blk(g, 0x0, 0x20)
    }
    // [lockless]
    fn inode_bitmap(&self, g: u32) -> u64 {
        self.gd_blk(g, 0x4, 0x24)
    }
    // [lockless]
    fn inode_table(&self, g: u32) -> u64 {
        self.gd_blk(g, 0x8, 0x28)
    }
    // [lockless]
    fn gd_flags(&self, g: u32) -> u16 {
        u16_at(&self.gdt.borrow(), self.gd_off(g) + 0x12)
    }
    // [lockless]
    fn gd_clear_flag(&self, g: u32, f: u16) {
        let mut d = self.gdt.borrow_mut();
        let o = self.gd_off(g) + 0x12;
        let v = u16_at(&d, o) & !f;
        put16(&mut d, o, v);
        drop(d);
        self.adirty.borrow_mut().gd.insert(g);
    }

    // [lockless]
    fn group_start(&self, g: u32) -> u64 {
        self.first_data_block + g as u64 * self.bpg as u64
    }

    /// このグループにある (または最後のグループで足りない) ブロック数
    // [lockless]
    fn blocks_in_group(&self, g: u32) -> u32 {
        (self.blocks_count() - self.group_start(g)).min(self.bpg as u64) as u32
    }

    // [lockless]
    fn has_super(&self, g: u32) -> bool {
        // sparse_super2: 写しは、書いてある 2 つのグループにだけ
        if let Some(b) = self.backups {
            return g == 0 || b.contains(&g);
        }
        !self.sparse_super || g <= 1 || is_power_of(g, 3) || is_power_of(g, 5) || is_power_of(g, 7)
    }

    /// ファイルに使えないブロックの数 (Linux の ext4_calculate_overhead: スーパーブロックとその写し、グループディスクリプタと
    /// そのための空き、ビットマップ 2 つ、inode の表、ジャーナル)。statfs の f_blocks はこれを引いたもの (bsddf)。前は引いて
    /// いなくて、1 TB の作ったばかりのディスクの df が、18 GB 使っていると答えていた
    fn overhead(&self) -> u64 {
        let gdt = (self.groups as u64 * self.desc_size as u64).div_ceil(self.bsize as u64);
        let head = 1 + gdt + u16_at(&self.sb.borrow(), 0xce) as u64;
        let itb = (self.ipg as u64 * self.inode_size as u64).div_ceil(self.bsize as u64);
        let supers = (0..self.groups).filter(|&g| self.has_super(g)).count() as u64;
        self.first_data_block + supers * head + self.groups as u64 * (itb + 2) + self.journal.borrow().as_ref().map_or(0, |j| j.total())
    }

    /// root のためにとってあるブロックの数 (mkfs の -m。既定は 5%)
    // [lockless]
    fn root_blocks(&self) -> u64 {
        self.sizes[0].load(Ordering::Relaxed)
    }

    /// Linux が自分のためにとっておくぶん (ext4_calculate_resv_clusters: 2% か 4096 の小さいほう)。未初期化の extent に書くときの木の
    /// ノードは、ここからもとる (ext_spares は spare を見ない): fallocate したところへの書きこみは、いっぱいでもしくじらない
    // [lockless]
    fn own_blocks(&self) -> u64 {
        if self.extents { (self.blocks_count() / 50).min(4096) } else { 0 }
    }

    /// いまの人が残しておくブロックの数 (Linux の ext4_has_free_clusters)。root のぶんを使えるのは、s_def_resuid の人、s_def_resgid の組の人、
    /// CAP_SYS_RESOURCE の人。aios がえらんだちがい (box-disk-reserve): はじめのでないユーザーの namespace の人 (箱) は、中の root でも
    /// 使えず、外の人のために、もう同じだけ残す (どの箱も、いくつあっても、本体のディスクを使いきれない)。df なら、f_bavail は、だれでも
    /// 一般の人の分 (Linux の ext4_statfs)
    // [lockless]
    fn keep(&self, df: bool) -> u64 {
        let c = crate::cred::current();
        let (root, own) = (self.root_blocks(), self.own_blocks());
        let chief = || {
            let sb = self.sb.borrow();
            let (uid, gid) = (u16_at(&sb, 0x50) as u32, u16_at(&sb, 0x52) as u32);
            c.fsuid == uid || gid != 0 && c.in_group(gid)
        };
        match () {
            _ if c.ns.user.is_some() => root * 2 + own,
            _ if !df && (chief() || c.capable(crate::cred::CAP_SYS_RESOURCE)) => own,
            _ => root + own,
        }
    }

    /// いまの人が、あと取ってよいブロックの数。0 なら ENOSPC (同時に取る人のぶんだけ、少しこえることがある)
    // [lockless]
    fn spare(&self) -> u64 {
        const PLENTY: u64 = 1 << 16;
        let (free, most) = (self.free_count(), self.root_blocks() * 2 + self.own_blocks());
        // たくさんあれば、だれかは見ない
        if free >= most + PLENTY { free - most } else { free.saturating_sub(self.keep(false)) }
    }

    /// 未初期化 (BLOCK_UNINIT) のグループのブロックビットマップの中身 (書かない。Linux の ext4_init_block_bitmap)
    // [lockless]
    fn uninit_bitmap(&self, g: u32) -> Vec<u8> {
        let start = self.group_start(g);
        let n = self.blocks_in_group(g);
        let mut d = vec![0u8; self.bsize];
        // from から many ブロックのうち、このグループにある分を使用中に。(番号をみな集めてから選ぶと、1 TB のディスクで 32 MB の
        // つづいた場所が要り、ヒープが細切れだと取れずに panic した)
        let mut mark = |from: u64, many: u64| {
            for b in from.max(start)..from.saturating_add(many).min(start + n as u64) {
                let bit = (b - start) as usize;
                d[bit / 8] |= 1 << (bit % 8);
            }
        };
        if self.has_super(g) {
            let gdt_blocks = (self.groups as usize * self.desc_size).div_ceil(self.bsize) as u64;
            let reserved = u16_at(&self.sb.borrow(), 0xce) as u64;
            mark(start, 1 + gdt_blocks + reserved);
        }
        // flex_bg なら、ほかのグループのものもここにある
        let itb = (self.ipg as usize * self.inode_size).div_ceil(self.bsize) as u64;
        for h in 0..self.groups {
            mark(self.block_bitmap(h), 1);
            mark(self.inode_bitmap(h), 1);
            mark(self.inode_table(h), itb);
        }
        // グループに無いブロックの分は使用中にしておく
        for bit in n as usize..self.bsize * 8 {
            d[bit / 8] |= 1 << (bit % 8);
        }
        d
    }

    /// uninit_bitmap を、印を信じてよいときだけ: 印がうそなら (中身のあるグループ)、使っているブロックまで空きに見えて、その上に
    /// 書いてしまう (前は動いているプログラムの上にも: test/badext.py の uninit)。はじめのグループにはつかない印で (Linux の
    /// ext4_read_block_bitmap_nowait)、作ったものの空きの数は、グループの覚えている数と同じはず (ext4_mb_generate_buddy)。
    /// ちがえば EUCLEAN (とるほうは、そのグループをとばす)
    // [lockless]
    fn uninit_checked(&self, g: u32) -> Result<Vec<u8>, i64> {
        let d = self.uninit_bitmap(g);
        let free = d.iter().map(|b| b.count_zeros()).sum::<u32>();
        if g == 0 || free != self.gd_cnt(g, 0xc, 0x2c) {
            return Err(self.broken());
        }
        Ok(d)
    }

    /// 未初期化 (BLOCK_UNINIT) のグループのブロックビットマップを作る
    // [lockless]
    fn init_block_bitmap(&self, g: u32) -> Result<(), i64> {
        let bits = self.uninit_checked(g)?;
        self.whole_block(self.block_bitmap(g), &bits)?;
        self.gd_clear_flag(g, BG_BLOCK_UNINIT);
        self.adirty.borrow_mut().bb.insert(g);
        Ok(())
    }

    /// 未初期化 (INODE_UNINIT) のグループの inode ビットマップを作る
    fn init_inode_bitmap(&self, g: u32) -> Result<(), i64> {
        // (はじめのグループには、いつも使っている inode がある。uninit_checked と同じ)
        if g == 0 || self.gd_cnt(g, 0xe, 0x2e) != self.ipg {
            return Err(self.broken());
        }
        let mut d = vec![0u8; self.bsize];
        for bit in self.ipg as usize..self.bsize * 8 {
            d[bit / 8] |= 1 << (bit % 8);
        }
        self.whole_block(self.inode_bitmap(g), &d)?;
        self.gd_clear_flag(g, BG_INODE_UNINIT);
        self.adirty.borrow_mut().ib.insert(g);
        Ok(())
    }

    /// ビットマップ bm の中で、start から n までの空いているビットを 1 つ取る
    // [lockless]
    fn take_in(&self, bm: u64, start: u32, n: u32) -> Result<Option<u32>, i64> {
        self.modify_block(bm, |d| {
            let bit = first_zero(d, start, n)?;
            d[(bit / 8) as usize] |= 1 << (bit % 8);
            Some(bit)
        })
    }

    /// グループ g の start から n までの空いているブロックを 1 つ取る。放したことがまだコミットされていないものはとばして、
    /// あったことを held に
    // [lockless]
    fn take_free(&self, g: u32, start: u32, n: u32, held: &mut bool) -> Result<Option<u32>, i64> {
        let (bm, mut from, mut many) = (self.block_bitmap(g), start, 4);
        while from < n {
            let (some, upto) = self.held_some(g, from, n, many);
            let (mut bit, mut i) = (from, 0);
            let found = self.with_block(bm, |d| {
                loop {
                    bit = first_zero(d, bit, upto)?;
                    while i < some.len() && some[i].1 <= bit {
                        i += 1;
                    }
                    if i == some.len() || bit < some[i].0 {
                        return Some(bit);
                    }
                    (bit, *held) = (some[i].1, true);
                }
            })?;
            if let Some(bit) = found {
                return self.take_in(bm, bit, bit + 1);
            }
            (from, many) = (upto, (many * 8).min(1024));
        }
        Ok(None)
    }

    /// グループ g の [from, to) のビットのうち、放したことがまだコミットされていないつづきを、はじめから many こほど (並んで
    /// いるが、重なることがある) と、どこまで見たか。みなの一覧 (held_in) を作らない: たくさん消したあとは、1 ブロックとる
    /// たびに何百こも集めて並べなおし、大きな書きが大きなロックを何秒も持った
    // [lockless]
    fn held_some(&self, g: u32, from: u32, to: u32, many: usize) -> (Vec<(u32, u32)>, u32) {
        if from >= to || self.none_held() {
            return (Vec::new(), to);
        }
        let gs = self.group_start(g);
        let (mut v, mut upto): (Vec<(u32, u32)>, u32) = (Vec::new(), to);
        self.with_held(|a, b| {
            for r in [a, b] {
                let at = v.len();
                v.extend(r.within(gs + from as u64, gs + to as u64).take(many).map(|(s, e)| ((s - gs) as u32, (e - gs) as u32)));
                if v.len() - at == many {
                    upto = upto.min(v[v.len() - 1].1);
                }
            }
        });
        crate::sort::heap(&mut v);
        (v, upto)
    }

    /// 放したことがまだコミットされていないブロック (freed と freed_wb) を見る
    // [lockless]
    fn with_held<T>(&self, f: impl FnOnce(&Ranges, &Ranges) -> T) -> T {
        // いっしょに持っているとき、ALLOC を持っていれば帳簿のロックなしで (freed を変えるのは、いっしょに持つものは
        // ALLOC の中 (free_blocks) だけ、freed_wb はひとりで持つ書き出しだけ)
        if shared_here() && ALLOC.mine() {
            let c = self.cache.0.as_ptr();
            // SAFETY: 上のとおり、ALLOC を持つあいだ、この 2 つは変わらない
            return f(unsafe { &*core::ptr::addr_of!((*c).freed) }, unsafe { &*core::ptr::addr_of!((*c).freed_wb) });
        }
        let c = self.cache.borrow();
        f(&c.freed, &c.freed_wb)
    }

    /// 放したことがまだコミットされていないブロックが、1 つもない
    // [lockless]
    fn none_held(&self) -> bool {
        self.with_held(|a, b| a.is_empty() && b.is_empty())
    }

    /// グループ g (はじめ gs、n ブロック) の、放したことがまだコミットされていないブロック (グループの中のビットで。
    /// はじめの順に並べ、重なるものはまとめる)
    // [lockless]
    fn held_in(&self, gs: u64, n: u32) -> Vec<(u32, u32)> {
        if self.none_held() {
            return Vec::new();
        }
        let hi = gs + n as u64;
        let mut v: Vec<(u32, u32)> = self.with_held(|a, b| a.within(gs, hi).chain(b.within(gs, hi)).map(|(s, e)| ((s - gs) as u32, (e - gs) as u32)).collect());
        merge_bits(&mut v);
        v
    }

    /// goal のそば (同じグループの goal 以降、なければ他のグループ) にブロックを 1 つ取る。
    /// 放したことがまだコミットされていないブロック (Cache::freed) は、ほかに空きがないときだけ
    // [lockless]
    fn alloc_block(&self, goal: u64) -> Result<u64, i64> {
        self.alloc_block_run(goal, 1)
    }

    /// alloc_block で、goal が使われていれば、want こつづいて空いているところのはじめ (なければ見つかったうちで
    /// いちばん長いところ) をとる: そのあとも goal (ひとつ前の隣) が空いていて、extent がそのまま伸びる。Linux の
    /// mballoc がファイルの大きさにあわせた長さの空きをさがす (ext4_mb_normalize_request) のと同じ。前は goal のあとの
    /// いちばん近い空きをとったので、すき間の 1 ブロックの穴をひろい歩いて、書き足した 16 MiB のファイルが 47 の extent に
    /// なった。空きの数が want より少ないグループは見ない。見るビットマップは RUN_GROUPS こまで
    // [lockless]
    fn alloc_block_run(&self, goal: u64, want: u32) -> Result<u64, i64> {
        match self.alloc_block_run_once(goal, want) {
            // 先取りしてあるものを返せば、とれるかもしれない (ひとりで持っているとき)
            // lockless-ok: unreserve_all はひとりで持っているとき (!shared_here) だけ
            Err(e) if e == -ENOSPC && !shared_here() && self.unreserve_all() => self.alloc_block_run_once(goal, want),
            r => r,
        }
    }

    /// alloc_block_run を、いまの人がまだ取ってよければ (中身と、表のブロック。extent の木のノードは ext_spares)
    // [lockless]
    fn alloc_data(&self, goal: u64, want: u32) -> Result<u64, i64> {
        // 先取りしてあるものも、空きに数えていない
        // lockless-ok: unreserve_all はひとりで持っているとき (!shared_here) だけ
        if self.spare() == 0 && (shared_here() || !self.unreserve_all() || self.spare() == 0) {
            return Err(-ENOSPC);
        }
        self.alloc_block_run(goal, want)
    }

    /// goal のそばで、つづいて空いている want ブロック (なければ、いちばん長いつづき): (グループ, ビット, 長さ)。goal が空いていれば
    /// そこ (長さは most まで見る)。見るグループは RUN_GROUPS こまで。書きかえのとちゅうでは眠れないので、ビットマップがキャッシュにある
    /// グループから (ready がひと組は読んである)。Linux の ext4_mb_good_group_nolock も、まだ読んでいないグループを、はじめは飛ばす
    // [lockless]
    fn find_run(&self, goal: u64, want: u32, most: u32) -> Result<Option<(u32, u32, u32)>, i64> {
        match if self.writing.get() != 0 { self.find_run_in(goal, want, most, true)? } else { None } {
            None => self.find_run_in(goal, want, most, false),
            found => Ok(found),
        }
    }

    // [lockless]
    fn find_run_in(&self, goal: u64, want: u32, most: u32, cached: bool) -> Result<Option<(u32, u32, u32)>, i64> {
        let goal = goal.clamp(self.first_data_block, self.blocks_count() - 1);
        let gg = ((goal - self.first_data_block) / self.bpg as u64) as u32;
        {
            // 2 のべき (書きたすファイルの大きさにあわせたもの) なら、そのべきにそろえたところから
            let align = want.is_power_of_two() && want <= self.bpg;
            let gbit = (goal - self.group_start(gg)) as u32;
            let mut best: Option<(u32, u32, u32)> = None;
            let mut looked = 0;
            for k in 0..self.groups {
                let g = (gg + k) % self.groups;
                let free = self.gd_cnt(g, 0xc, 0x2c);
                // goal のグループは、goal そのものが空いているかも見るので、空きが 1 つでもあれば
                if free == 0 || (k > 0 && free < want) {
                    continue;
                }
                if self.gd_flags(g) & BG_BLOCK_UNINIT != 0 {
                    match self.init_block_bitmap(g) {
                        Err(e) if e == -EUCLEAN => continue,
                        r => r?,
                    }
                } else if cached && !self.cached(self.block_bitmap(g)) {
                    if k >= CACHED_GROUPS {
                        break;
                    }
                    continue;
                }
                let n = self.blocks_in_group(g);
                // goal そのものが空いていれば、それ (いまの extent がそのまま伸びる)
                if k == 0 {
                    let n = self.free_after(g, gbit, most);
                    if n > 0 {
                        return Ok(Some((g, gbit, n)));
                    }
                }
                let held = self.held_in(self.group_start(g), n);
                let bm = self.block_bitmap(g);
                let found = self.with_block(bm, |d| {
                    if k > 0 {
                        return free_run(d, 0, n, want, &held, align);
                    }
                    let a = free_run(d, gbit, n, want, &held, align);
                    if a.is_some_and(|a| a.1 >= want) || gbit == 0 {
                        return a;
                    }
                    let b = free_run(d, 0, gbit, want, &held, align);
                    if b.is_some_and(|b| a.is_none_or(|a| b.1 > a.1)) { b } else { a }
                })?;
                match found {
                    Some((bit, len)) if len >= want => return Ok(Some((g, bit, len))),
                    Some((bit, len)) if best.is_none_or(|b| len > b.2) => best = Some((g, bit, len)),
                    _ => {}
                }
                looked += 1;
                if looked >= RUN_GROUPS {
                    break;
                }
            }
            Ok(best)
        }
    }

    // [lockless]
    fn alloc_block_run_once(&self, goal: u64, want: u32) -> Result<u64, i64> {
        if want > 1
            && let Some((g, bit, _)) = self.find_run(goal, want, 1)?
        {
            return self.take_bit(g, bit);
        }
        // (find_run と同じく、キャッシュにあるグループから)
        match if self.writing.get() != 0 { self.alloc_near(goal, true)? } else { None } {
            None => self.alloc_near(goal, false)?.ok_or(-ENOSPC),
            Some(b) => Ok(b),
        }
    }

    // [lockless]
    fn alloc_near(&self, goal: u64, cached: bool) -> Result<Option<u64>, i64> {
        let goal = goal.clamp(self.first_data_block, self.blocks_count() - 1);
        let gg = ((goal - self.first_data_block) / self.bpg as u64) as u32;
        let mut held_any = false;
        for k in 0..=2 * self.groups + 1 {
            // 2 回目のまわり: 放したばかりのものも (ディスクがいっぱい)
            let last = k > self.groups;
            if last && !held_any || cached && k >= CACHED_GROUPS.min(self.groups) {
                break;
            }
            let g = (gg + k % (self.groups + 1)) % self.groups;
            if self.gd_cnt(g, 0xc, 0x2c) == 0 {
                continue;
            }
            if self.gd_flags(g) & BG_BLOCK_UNINIT != 0 {
                match self.init_block_bitmap(g) {
                    Err(e) if e == -EUCLEAN => continue,
                    r => r?,
                }
            } else if cached && !self.cached(self.block_bitmap(g)) {
                continue;
            }
            let n = self.blocks_in_group(g);
            let from = if k == 0 { (goal - self.group_start(g)) as u32 } else { 0 };
            let mut take = |s, e| if last { self.take_in(self.block_bitmap(g), s, e) } else { self.take_free(g, s, e, &mut held_any) };
            let mut found = take(from, n)?;
            if found.is_none() && from > 0 {
                found = take(0, from)?;
            }
            if let Some(bit) = found {
                return self.took(g, bit).map(Some);
            }
        }
        Ok(None)
    }

    /// ino の先取りの箱
    // [lockless]
    fn resv_slot(&self, ino: u32) -> &Cell<Resv> {
        &self.resv[ino as usize % RESV_SLOTS]
    }

    /// 先取りしてあった [s, e) (1 つのグループの中) を返す: ビットマップの印を消し、数をもどす。まだコミットしたことの
    /// ないものなので、放したばかり (held) にはしない (ALLOC の中か、ひとりで持って)
    // [lockless]
    fn resv_give_back(&self, s: u64, e: u64) -> Result<(), i64> {
        if s >= e {
            return Ok(());
        }
        let rel = s - self.first_data_block;
        let (g, bit) = ((rel / self.bpg as u64) as u32, (rel % self.bpg as u64) as usize);
        let n = (e - s) as usize;
        self.modify_block(self.block_bitmap(g), |d| clear_bits(d, bit, n))?;
        self.cache.borrow_mut().fresh.remove_range(s, e, |_, _| ());
        self.gd_add_cnt(g, 0xc, 0x2c, n as i32);
        self.sb_add_free_blocks(n as i64);
        self.adirty.borrow_mut().bb.insert(g);
        Ok(())
    }

    /// ino を書いていた口を閉じた: その先取りを返す (Linux の ext4_release_file の ext4_discard_preallocations。ほかにも
    /// 書いている口があれば、次の書きたしでまた取る)。次の小さいファイルは、書いたもののすぐあとに置く (返さないと、書き
    /// 出すまで、何回かに分けて書いたファイルのあとが 64 ブロックずつあいて、書き出しが細切れになった)
    // [lockless]
    fn resv_close(&self, ino: u32) {
        let _i = dir_lock(ino);
        let slot = self.resv_slot(ino);
        let r = slot.get();
        if r.ino != ino || r.start >= r.end {
            return;
        }
        let _a = ALLOC.take();
        // 返せなければそのまま (書き出しのはじめに、もう 1 度)
        if crate::proc::noio(|| self.fast_write(|| self.resv_give_back(r.start, r.end))).is_ok() {
            slot.set(Resv { ino: 0, start: 0, end: 0 });
            let _ = self.small_at().compare_exchange(r.end, r.start, Ordering::Relaxed, Ordering::Relaxed);
        }
    }

    /// 先取りをみな返す (ひとりで持って: 書き出しのはじめと、ENOSPC のとき)。返したものがあれば true
    fn unreserve_all(&self) -> bool {
        let mut any = false;
        for c in &self.resv {
            let r = c.get();
            // 返せなければ (ビットマップがキャッシュにない: 書いていない印があれば捨てないので、ないはず) そのまま
            if r.start < r.end && self.resv_give_back(r.start, r.end).is_err() {
                continue;
            }
            any |= r.start < r.end;
            c.set(Resv { ino: 0, start: 0, end: 0 });
        }
        any
    }

    /// ふつうの道 (ひとりで持って): ino の次のブロック goal が先取りのはじめなら、それを 1 つ
    fn resv_take(&self, ino: u32, goal: u64) -> Option<u64> {
        let c = self.resv_slot(ino);
        let r = c.get();
        (r.ino == ino && r.start == goal && r.start < r.end).then(|| {
            c.set(Resv { start: r.start + 1, ..r });
            r.start
        })
    }

    /// グループ g の from から、空いていて放したばかりでないビットがいくつつづくか (max まで。ALLOC の中で)
    // [lockless]
    fn free_after(&self, g: u32, from: u32, max: u32) -> u32 {
        let lim = from.saturating_add(max).min(self.blocks_in_group(g));
        let lim = self.held_some(g, from, lim, 1).0.first().map_or(lim, |h| h.0);
        self.with_block(self.block_bitmap(g), |d| {
            let mut b = from;
            while b < lim && d[(b / 8) as usize] & (1 << (b % 8)) == 0 {
                b += 1;
            }
            b.saturating_sub(from)
        })
        .unwrap_or(0)
    }

    /// グループ g のビットマップの [bit, bit + k) を使っている印にして、数を減らす (fast_append: 空いていることは
    /// 確かめてある。まだコミットしたことがない印 (fresh) とキャッシュのページは adopt_fresh で)。はじめのブロック
    // [lockless]
    fn take_bits(&self, g: u32, bit: u32, k: u32) -> Result<u64, i64> {
        self.may_take(g, bit, k)?;
        self.modify_block(self.block_bitmap(g), |d| (bit..bit + k).for_each(|b| d[(b / 8) as usize] |= 1 << (b % 8)))?;
        self.gd_add_cnt(g, 0xc, 0x2c, -(k as i32));
        self.sb_add_free_blocks(-(k as i64));
        self.adirty.borrow_mut().bb.insert(g);
        Ok(self.group_start(g) + bit as u64)
    }

    /// take_bits でとった [b, b + pages.len()) のブロックのキャッシュのページを、0 のページ (kalloc::alloc) にする (took の
    /// キャッシュのところ。先読みで覚えていた古い中身があれば捨てる)。いまとったものなら、そのあとの先取り (ahead) も入れて、
    /// まだコミットしたことがない印を。表に足すのは map_edit の中で 1 度に
    // [lockless]
    fn adopt_fresh(&self, b: u64, pages: &[*mut u8], ahead: Option<u32>) {
        let mut c = self.cache.borrow_mut();
        if let Some(n) = ahead {
            c.fresh.insert_range(b, b + pages.len() as u64 + n as u64);
        }
        // 前の中身 (表の外で片づける)。ページの数は FAST_APPEND_MAX まで (表はヒープに: カーネルのスタックは 16 KiB)
        let mut old: Vec<Option<*mut u8>> = Vec::new();
        old.resize(pages.len(), None);
        map_edit(|| {
            for (i, &p) in pages.iter().enumerate() {
                old[i] = c.map.insert(b + i as u64, p, 0);
            }
        });
        for (i, o) in old.iter().enumerate() {
            let x = b + i as u64;
            if let Some(o) = *o {
                c.release_page(x, o);
            }
            c.data.remove(&x);
            c.dirty.insert(x);
        }
    }

    /// ビットマップが空いていると言う [bit, bit + k) が、メタデータのところでないか (Linux の ext4_mb_mark_diskspace_used)。
    /// そうなら、このグループのビットマップはこわれている: 空きをないことにして、ほかのグループからとるように
    // [lockless]
    fn may_take(&self, g: u32, bit: u32, k: u32) -> Result<(), i64> {
        if self.valid(self.group_start(g) + bit as u64, k as u64) {
            return Ok(());
        }
        self.gd_set_cnt(g, 0xc, 0x2c, 0);
        Err(self.broken())
    }

    /// グループ g のビットマップで bit を使っている印にして、とる (free_run で見つけたもの)
    // [lockless]
    fn take_bit(&self, g: u32, bit: u32) -> Result<u64, i64> {
        self.modify_block(self.block_bitmap(g), |d| d[(bit / 8) as usize] |= 1 << (bit % 8))?;
        self.took(g, bit)
    }

    /// ビットマップで印をつけたグループ g の bit のブロックを、とったことにする (数とキャッシュ)
    // [lockless]
    fn took(&self, g: u32, bit: u32) -> Result<u64, i64> {
        self.may_take(g, bit, 1)?;
        self.gd_add_cnt(g, 0xc, 0x2c, -1);
        self.sb_add_free_blocks(-1);
        self.adirty.borrow_mut().bb.insert(g);
        let b = self.group_start(g) + bit as u64;
        // 新しいブロックはゼロから (ディスクの古い中身は読まない)。ファイルの中身に使うなら
        // write_data が中身のブロックに付けかえる。先読みで覚えていた古い中身があれば捨ててから (with_block_new は
        // 覚えていないブロックに 0 のページをとる: 0 にするのは kalloc::alloc の 1 度だけ)。いっしょに持っているときは
        // map_edit の中で (空いていたブロックなので、ほかの CPU はそのページを使っていない)
        {
            let mut c = self.cache.borrow_mut();
            if shared_here() {
                if c.map.contains_key(&b) {
                    map_edit(|| c.forget(b));
                }
            } else {
                c.forget(b);
            }
        }
        self.with_block_new(b, |_| ())?;
        let mut c = self.cache.borrow_mut();
        c.data.remove(&b);
        c.dirty.insert(b);
        c.fresh.insert(b);
        Ok(b)
    }

    /// となりあう [start, start + n) を放す (free_block を n 回するのと同じこと)。ビットマップ、グループの数、スーパー
    /// ブロックの数は、グループごとに 1 度だけ書きかえ、キャッシュは覚えているブロックだけ外す (Linux の ext4_free_blocks
    /// も extent 1 つを 1 度に)。前は 1 ブロックごとにみな書きかえたので、64 MiB のファイルを消すと大きなロックを 0.1 秒持った
    // [lockless]
    fn free_blocks(&self, start: u64, n: u64) -> Result<(), i64> {
        // Linux の ext4_free_blocks の "Freeing blocks not in datazone"
        if !self.valid(start, n) {
            return Err(self.broken());
        }
        let end = start + n;
        // 読めないビットマップがあれば、どれも放さない (とちゅうまで放すと、木から外せないブロックが、ほかのファイルにも取られる)
        let group = |b: u64| ((b - self.first_data_block) / self.bpg as u64) as u32;
        for g in group(start)..=group(end - 1) {
            self.with_block(self.block_bitmap(g), |_| ())?;
        }
        // いっしょに持っているとき (fast_unlink) は、ビットマップと数だけ ALLOC の中で。空けたと言う前に、まだ取らないもの
        // (freed) に入れる: キャッシュの片づけは、そのあとゆっくりできる
        let a = ALLOC.take();
        self.cache.borrow_mut().freed.insert_range(start, end);
        let mut b = start;
        while b < end {
            let rel = b - self.first_data_block;
            let (g, bit) = ((rel / self.bpg as u64) as u32, (rel % self.bpg as u64) as usize);
            let run = (end - b).min(self.bpg as u64 - bit as u64);
            let bm = self.block_bitmap(g);
            self.modify_block(bm, |d| clear_bits(d, bit, run as usize))?;
            self.gd_add_cnt(g, 0xc, 0x2c, run as i32);
            self.sb_add_free_blocks(run as i64);
            self.adirty.borrow_mut().bb.insert(g);
            b += run;
        }
        drop(a);
        let m = my_marks();
        if m.on && m.gone.0 < GONE_MAX {
            m.gone.1[m.gone.0] = (start, end);
            m.gone.0 += 1;
            return Ok(());
        }
        let mut c = self.cache.borrow_mut();
        // 切りつめのあいだ: キャッシュの片づけは、ext4 のロックを放してから (drain_forgets)
        if c.defer_forget {
            c.fresh.remove_range(start, end, |_, _| ());
            c.must.remove_range(start, end, |_, _| ());
            c.forget_later.push((start, end));
            return Ok(());
        }
        c.freed_all(start, end);
        Ok(())
    }

    // [lockless]
    fn free_block(&self, b: u64) -> Result<(), i64> {
        if !self.valid(b, 1) {
            return Err(self.broken());
        }
        let rel = b - self.first_data_block;
        let (g, bit) = ((rel / self.bpg as u64) as u32, (rel % self.bpg as u64) as usize);
        let bm = self.block_bitmap(g);
        let _a = ALLOC.take();
        self.modify_block(bm, |d| d[bit / 8] &= !(1 << (bit % 8)))?;
        self.gd_add_cnt(g, 0xc, 0x2c, 1);
        self.sb_add_free_blocks(1);
        self.adirty.borrow_mut().bb.insert(g);
        let mut c = self.cache.borrow_mut();
        // 捨てたブロックは書き出さない (data に残すと、flush がディスクの古い中身を読んで書き戻す)
        c.dirty.remove(&b);
        c.times.remove(&b);
        c.data.remove(&b);
        c.lazy_csum.remove(&b);
        c.nodes.remove(&b);
        c.fresh.remove_range(b, b + 1, |_, _| ());
        c.must.remove_range(b, b + 1, |_, _| ());
        c.forget(b);
        // 放したことがコミットされるまで、また取らない (alloc_block)
        c.freed.insert(b);
        Ok(())
    }

    /// FITRIM (Linux の ext4_trim_fs): start から len バイトのうち、空いていて minlen バイト以上つづくところを
    /// ディスクで捨てる。捨てたブロックの数を返す。空きをみな見たグループは、そこで放したことがコミットされる
    /// まで (Cache::untrim)、前より小さい minlen でなければまた見ない (Linux の EXT4_MB_GRP_WAS_TRIMMED)
    fn trim(&self, start: u64, len: u64, minlen: u64) -> Result<u64, i64> {
        let (bs, bpg, max) = (self.bsize as u64, self.bpg as u64, self.blocks_count());
        let mut s = start / bs;
        let mut min = minlen / bs;
        if min > bpg || s >= max || len < bs {
            return Err(-EINVAL);
        }
        // 捨てる大きさの単位より小さくは捨てない
        let gran = crate::block::limits(&self.disk).discard_gran as u64;
        if minlen < gran {
            min = gran / bs;
            if min > bpg {
                return Ok(0);
            }
        }
        let end = (s.saturating_add(len / bs) - 1).min(max - 1);
        if end <= self.first_data_block {
            return Ok(0);
        }
        s = s.max(self.first_data_block);
        let (g0, mut first) = ((s - self.first_data_block) / bpg, (s - self.first_data_block) % bpg);
        let (g1, last) = ((end - self.first_data_block) / bpg, (end - self.first_data_block) % bpg);
        let mut trimmed = 0;
        for g in g0 as u32..=g1 as u32 {
            let to = if g as u64 == g1 { last } else { bpg - 1 };
            // 放したことがまだコミットされていないブロックは使っているもの (Linux の buddy にまだ戻っていない)
            let held = self.held_in(self.group_start(g), self.blocks_in_group(g));
            let free = (self.gd_cnt(g, 0xc, 0x2c) as u64).saturating_sub(held.iter().map(|&(a, b)| (b - a) as u64).sum());
            let seen = {
                let c = self.cache.borrow();
                c.trimmed.contains(&g) && min >= c.last_trim_min
            };
            if free >= min && !seen {
                trimmed += self.trim_group(g, first as u32, to as u32, min, free, &held)?;
            }
            first = 0;
        }
        self.cache.borrow_mut().last_trim_min = min;
        Ok(trimmed)
    }

    /// trim のグループ g の first から to (ビット、両はし入る) の空きを捨てる (Linux の ext4_try_to_trim_range: 空きの
    /// つづきは to をこえてグループの終わりまで捨てる。ディスクが捨てられなければ、そのグループはそこまで)
    fn trim_group(&self, g: u32, first: u32, to: u32, min: u64, free: u64, held: &[(u32, u32)]) -> Result<u64, i64> {
        let (gs, n) = (self.group_start(g), self.blocks_in_group(g));
        let last = n - 1;
        let mut d = if self.gd_flags(g) & BG_BLOCK_UNINIT != 0 { self.uninit_checked(g)? } else { self.with_block(self.block_bitmap(g), |d| d.to_vec())? };
        for &(a, b) in held {
            for bit in a..b {
                d[(bit / 8) as usize] |= 1 << (bit % 8);
            }
        }
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        let mut all = first == 0 && to >= last;
        let (mut start, mut count, mut seen) = (first, 0u64, 0u64);
        while start <= to {
            let Some(s) = first_zero(&d, start, to + 1) else { break };
            let next = first_one(&d, s, n);
            if first == 0 && next >= last {
                all = true;
            }
            let run = (next - s) as u64;
            if run >= min {
                match crate::block::discard_free(&self.disk, (gs + s as u64) * spb, run * spb) {
                    Err(e) if e != -EOPNOTSUPP => return Ok(count),
                    _ => count += run,
                }
            }
            seen += run;
            start = next + 1;
            if free.saturating_sub(seen) < min {
                break;
            }
        }
        if all {
            self.cache.borrow_mut().trimmed.insert(g);
        }
        Ok(count)
    }

    fn alloc_inode(&self, goal_group: u32, dir: bool) -> Result<u32, i64> {
        let first_ino = self.first_ino();
        for k in 0..self.groups {
            let g = (goal_group + k) % self.groups;
            if self.gd_cnt(g, 0xe, 0x2e) == 0 {
                continue;
            }
            if self.gd_flags(g) & BG_INODE_UNINIT != 0 {
                match self.init_inode_bitmap(g) {
                    Err(e) if e == -EUCLEAN => continue,
                    r => r?,
                }
            }
            // 予約された inode (最初のグループの 1..first_ino) は飛ばす
            let from = if g == 0 { first_ino - 1 } else { 0 };
            let bm = self.inode_bitmap(g);
            let Some(mut bit) = self.take_in(bm, from, self.ipg)? else { continue };
            if !self.fresh_inode_block(g, bit)?
                && let Some(near) = self.near_inode(g, bit)?
            {
                self.modify_block(bm, |d| {
                    d[(bit / 8) as usize] &= !(1 << (bit % 8));
                    d[(near / 8) as usize] |= 1 << (near % 8);
                })?;
                self.fresh_inode_block(g, near)?;
                bit = near;
            }
            return Ok(self.renewed(self.inode_taken(g, bit, dir)));
        }
        Err(-ENOSPC)
    }

    /// グループ g の from から先で、inode 表のブロックを読まずに使える、空いている inode のビット。はじめの空きのブロックは ready が
    /// 読んであるが、そのあとに、大きなロックなしの作る・消すが空きを変えたとき (ここでは眠れず、読むと機械じゅうが待つ)
    fn near_inode(&self, g: u32, from: u32) -> Result<Option<u32>, i64> {
        let (bm, per, mut at) = (self.inode_bitmap(g), (self.bsize / self.inode_size) as u32, from);
        for _ in 0..64 {
            let Some(bit) = self.with_block(bm, |d| first_zero(d, at, self.ipg))? else { break };
            if self.cached(self.inode_loc(g * self.ipg + bit + 1).0) || self.lone_inode(g, bit) {
                return Ok(Some(bit));
            }
            at = (bit / per + 1) * per;
        }
        Ok(None)
    }

    /// 大きなロックなしの作る道 (fast_create): alloc_inode が選ぶ (グループ, ビット) を、何も書きかえずに。初期化して
    /// いないグループか、キャッシュにないビットマップに当たれば None (ふつうの道へ)
    // [lockless]
    fn pick_inode(&self, goal_group: u32) -> Option<(u32, u32)> {
        let first_ino = self.first_ino();
        for k in 0..self.groups {
            let g = (goal_group + k) % self.groups;
            if self.gd_cnt(g, 0xe, 0x2e) == 0 {
                continue;
            }
            let bm = self.inode_bitmap(g);
            if self.gd_flags(g) & BG_INODE_UNINIT != 0 || !self.cached(bm) {
                return None;
            }
            let from = if g == 0 { first_ino - 1 } else { 0 };
            match self.with_block(bm, |d| first_zero(d, from, self.ipg)) {
                Ok(Some(bit)) => return Some((g, bit)),
                Ok(None) => continue,
                Err(_) => return None,
            }
        }
        None
    }

    /// グループ g の inode のビット bit のある inode 表のブロックの、ほかの inode がみな空いているか (ビットマップは
    /// キャッシュにあること)
    // [lockless]
    fn lone_inode(&self, g: u32, bit: u32) -> bool {
        let per = (self.bsize / self.inode_size) as u32;
        let from = bit / per * per;
        self.with_block(self.inode_bitmap(g), |d| (from..(from + per).min(self.ipg)).all(|i| i == bit || d[(i / 8) as usize] >> (i % 8) & 1 == 0)).unwrap_or(false)
    }

    /// 作る inode (グループ g のビット bit) の inode 表のブロックがキャッシュになくて、ほかの inode がみな空いていれば、
    /// ディスクから読まずに 0 から (Linux の __ext4_get_inode_loc と同じ。たくさん作るとき、16 こに 1 度の読みがなくなる)
    /// 答えは、読まずに使えるか
    // [lockless]
    fn fresh_inode_block(&self, g: u32, bit: u32) -> Result<bool, i64> {
        let b = self.inode_loc(g * self.ipg + bit + 1).0;
        if self.cached(b) {
            return Ok(true);
        }
        let lone = self.lone_inode(g, bit);
        if lone {
            self.with_block_new(b, |_| ())?;
        }
        Ok(lone)
    }

    /// alloc_inode が選ぶ (グループ, ビット) を、何も書きかえずに (ready から: ビットマップがなければ読む)。初期化して
    /// いないグループなら None (読むものはない)
    fn peek_inode(&self, goal_group: u32) -> Result<Option<(u32, u32)>, i64> {
        let first_ino = self.first_ino();
        for k in 0..self.groups {
            let g = (goal_group + k) % self.groups;
            if self.gd_cnt(g, 0xe, 0x2e) == 0 {
                continue;
            }
            if self.gd_flags(g) & BG_INODE_UNINIT != 0 {
                return Ok(None);
            }
            let from = if g == 0 { first_ino - 1 } else { 0 };
            if let Some(bit) = self.with_block(self.inode_bitmap(g), |d| first_zero(d, from, self.ipg))? {
                return Ok(Some((g, bit)));
            }
        }
        Ok(None)
    }

    /// ブロック goal のグループから、want こつづいたところをとるときに見るビットマップを (ready から)。見る順と、やめるところは
    /// alloc_block_run_once と同じ
    fn ready_bitmap(&self, goal: u64, want: u32) -> Result<(), i64> {
        let goal = goal.clamp(self.first_data_block, self.blocks_count() - 1);
        let gg = ((goal - self.first_data_block) / self.bpg as u64) as u32;
        let gbit = (goal - self.group_start(gg)) as u32;
        let align = want > 1 && want.is_power_of_two() && want <= self.bpg;
        let mut looked = 0;
        for k in 0..self.groups {
            let g = (gg + k) % self.groups;
            let free = self.gd_cnt(g, 0xc, 0x2c);
            if free == 0 || k > 0 && free < want {
                continue;
            }
            // まだ使っていないグループのものは、読まずに作る。そこから先は、たいてい見ない
            if self.gd_flags(g) & BG_BLOCK_UNINIT != 0 {
                break;
            }
            let n = self.blocks_in_group(g);
            let held = self.held_in(self.group_start(g), n);
            let run = |d: &[u8], s: u32, e: u32, want: u32, align: bool| free_run(d, s, e, want, &held, align).is_some_and(|r| r.1 >= want);
            let from = if k == 0 { gbit } else { 0 };
            let found = self.with_block(self.block_bitmap(g), |d| k == 0 && run(d, gbit, (gbit + 1).min(n), 1, false) || run(d, from, n, want, align) || run(d, 0, from, want, align))?;
            looked += 1;
            if found || want > 1 && looked >= RUN_GROUPS {
                break;
            }
        }
        Ok(())
    }

    /// ディレクトリ ino を 1 ブロック伸ばすときに見るビットマップを (ready から)
    fn ready_tail(&self, ino: u32, r: &mut Raw) -> Result<(), i64> {
        let lb = r.size() / self.bsize as u64;
        let prev = if lb > 0 { self.map(ino, r, lb - 1, false)? } else { 0 };
        self.ready_bitmap(if prev != 0 { prev + 1 } else { self.file_goal(ino) }, run_want(lb))?;
        self.ready_node(ino, r, lb)
    }

    /// ファイルのブロック lb に新しいブロックをつなぐのに、木のノードも足すなら (ext_spares、間接ブロック)、そのブロックをとるときに
    /// 見るビットマップを (ready から)
    fn ready_node(&self, ino: u32, r: &Raw, lb: u64) -> Result<(), i64> {
        if r.flags() & EXTENTS_FL != 0 && self.ext_need(r, lb, 1)?.0 == 0 {
            return Ok(());
        }
        self.ready_bitmap(self.group_start(self.group_of(ino)), 1)
    }

    /// ファイルのブロックと木のノードを、みな返すときに見るビットマップを (ready から)。まだ書いていない extent と、終わりの先にとって
    /// あるもの (fallocate) も: 前は抜けていて、消すときに大きなロックを持ったまま読んでいた。見るのは READY_RUNS かたまりまで。大きい
    /// ファイルは、名前を消したあとに、ゆずりながら返す (shed_later) ので見ない
    fn ready_free(&self, r: &Raw) -> Result<(), i64> {
        if is_fast_symlink(r) || !matches!(r.mode() & S_IFMT, S_IFREG | S_IFDIR | S_IFLNK) || self.heavy(r) {
            return Ok(());
        }
        let mut end = 1 << 32;
        if r.flags() & EXTENTS_FL == 0 {
            end = r.size().div_ceil(self.bsize as u64);
            (12..15).try_for_each(|slot| self.touch_bitmaps(r.block(slot) as u64, 1))?;
        }
        let mut fb = 0;
        for _ in 0..READY_RUNS {
            if fb >= end {
                break;
            }
            fb = self.span(r, fb, end, true)?;
        }
        Ok(())
    }

    /// 名前のなくなった inode を返す (release) のに読むものを (ready から)
    fn ready_gone(&self, ino: u32, r: &Raw) -> Result<(), i64> {
        let g = self.group_of(ino);
        if self.gd_flags(g) & BG_INODE_UNINIT == 0 {
            self.with_block(self.inode_bitmap(g), |_| ())?;
        }
        self.ready_xattr(r)?;
        self.ready_free(r)
    }

    /// 名前のなくなった inode を返すのを、呼び出しの終わりにまわすか (shed_later): 大きいか、読むものがキャッシュになくて、いま返すと
    /// 大きなロックを持ったままディスクを待つか
    fn put_off(&self, ino: u32, r: &Raw) -> bool {
        crate::smp::holding() && (self.heavy(r) || crate::proc::noio(|| self.ready_gone(ino, r)) == Err(-NOIO_EAGAIN))
    }

    /// ブロック [start, start + n) のビットマップをさわる (放す前に。キャッシュになければ、ready なら眠って読む)
    fn touch_bitmaps(&self, start: u64, n: u64) -> Result<(), i64> {
        if n == 0 || !self.valid(start, n) {
            return Ok(());
        }
        let group = |b: u64| ((b - self.first_data_block) / self.bpg as u64) as u32;
        (group(start)..=group(start + n - 1)).filter(|&g| self.gd_flags(g) & BG_BLOCK_UNINIT == 0).try_for_each(|g| self.with_block(self.block_bitmap(g), |_| ()))
    }

    /// 切りつめの 1 回分: 論理ブロック keep から先を外すのに、まずどこから先を外すか (いちばん後ろの葉 1 つの中で、CUT_BLOCKS
    /// まで)。keep から先に何もなければ None。いっしょに、そこのビットマップもさわる
    fn tail(&self, r: &Raw, keep: u64) -> Result<Option<u64>, i64> {
        if r.flags() & EXTENTS_FL == 0 {
            return self.tail_level(r, keep);
        }
        let mut node = r.0[40..100].to_vec();
        loop {
            let n = self.ext_head(&node, None, None)?;
            if n == 0 {
                return Ok(None);
            }
            if u16_at(&node, 6) > 0 {
                // (空になったノードも返す)
                self.touch_bitmaps(ExtFs::ext_index_child(&node[n * 12..n * 12 + 12]), 1)?;
                node = self.ext_child(&node, n - 1)?;
                continue;
            }
            let (mut got, mut cut) = (0, None);
            for i in (0..n).rev() {
                let (b, len, start) = ExtFs::leaf_item(&node, i);
                let end = b + len;
                if end <= keep {
                    // のこりはみな keep より前
                    return Ok(cut.map(|_| keep));
                }
                let take = (end - b.max(keep)).min(CUT_BLOCKS - got);
                self.touch_bitmaps(start + (end - take - b), take)?;
                got += take;
                cut = Some(end - take);
                if got == CUT_BLOCKS {
                    break;
                }
            }
            return Ok(cut);
        }
    }

    /// tail の、ブロックの表のファイル: いちばん後ろの間接ブロック 1 つの受け持つところ
    fn tail_level(&self, r: &Raw, keep: u64) -> Result<Option<u64>, i64> {
        let n = (self.bsize / 4) as u64;
        for (slot, level, first) in [(14, 3, 12 + n + n * n), (13, 2, 12 + n), (12, 1, 12)] {
            let (mut b, mut level, mut first) = (r.block(slot) as u64, level, first);
            while b != 0 {
                if !self.valid(b, 1) {
                    return Err(self.broken());
                }
                let last = self.with_block(b, |d| (0..n as usize).rev().map(|i| (i, u32_at(d, i * 4))).find(|x| x.1 != 0))?;
                match last {
                    Some((i, c)) if level > 1 => {
                        level -= 1;
                        first += i as u64 * n.pow(level);
                        b = c as u64;
                    }
                    _ => {
                        self.touch_table(r, b, first, (keep, u64::MAX))?;
                        return Ok(Some(first.max(keep)));
                    }
                }
            }
        }
        self.touch_table(r, 0, 0, (keep, u64::MAX))?;
        Ok((0..12).any(|i| i as u64 >= keep && r.block(i) != 0).then_some(keep))
    }

    /// 間接ブロック b (first から先を受け持つ。0 なら inode の中の 12 こ) のさすブロックのうち、cut (から, まで) に入るもののビットマップを
    /// さわる
    fn touch_table(&self, r: &Raw, b: u64, first: u64, cut: (u64, u64)) -> Result<(), i64> {
        let n = if b == 0 { 12 } else { self.bsize / 4 };
        let at = |d: &[u8]| -> Vec<u32> { (0..n).filter(|&i| (cut.0..cut.1).contains(&(first + i as u64))).map(|i| u32_at(d, i * 4)).collect() };
        let mut all = if b == 0 { at(&r.0[40..88]) } else { self.with_block(b, |d| at(d))? };
        all.retain(|&x| x != 0);
        all.push(b as u32);
        all.dedup_by_key(|&mut x| (x as u64).saturating_sub(self.first_data_block) / self.bpg as u64);
        all.iter().filter(|&&x| x != 0).try_for_each(|&x| self.touch_bitmaps(x as u64, 1))
    }

    /// 論理ブロック lb を受け持つ、いちばん下の間接ブロックと、その受け持つところ (から, まで)。なければ 0 と、まるごとない間
    fn table_of(&self, r: &Raw, lb: u64) -> Result<(u64, u64, u64), i64> {
        let n = (self.bsize / 4) as u64;
        let mut first = 12;
        for (slot, level) in [(12, 1u32), (13, 2), (14, 3)] {
            let mut span = n.pow(level);
            if lb >= first + span {
                first += span;
                continue;
            }
            let mut b = r.block(slot) as u64;
            while b != 0 && span > n {
                if !self.valid(b, 1) {
                    return Err(self.broken());
                }
                span /= n;
                let i = (lb - first) / span;
                first += i * span;
                b = self.with_block(b, |d| u32_at(d, i as usize * 4))? as u64;
            }
            return if b == 0 || self.valid(b, 1) { Ok((b, first, first + span)) } else { Err(self.broken()) };
        }
        Ok((0, first, u64::MAX))
    }

    /// 穴あけの 1 回分: 論理ブロック [lb, end) のうち、どこまでするか (葉 1 つの受け持つところで、CUT_BLOCKS まで。lb より先)。
    /// いっしょに、そこのビットマップもさわる。free でなければ、返さずに場所を引くだけ (葉 1 つの受け持つところまで)
    fn span(&self, r: &Raw, lb: u64, end: u64, free: bool) -> Result<u64, i64> {
        if r.flags() & EXTENTS_FL == 0 {
            let (b, first, stop) = if lb < 12 { (0, 0, 12) } else { self.table_of(r, lb)? };
            if free && (b != 0 || lb < 12) {
                self.touch_table(r, b, first, (lb, end))?;
            } else if b != 0 {
                self.with_block(b, |_| ())?;
            }
            return Ok(stop.min(end));
        }
        let (mut node, mut bound) = (r.0[40..100].to_vec(), end);
        loop {
            let n = self.ext_head(&node, None, None)?;
            if u16_at(&node, 6) == 0 {
                if !free {
                    return Ok(bound);
                }
                let mut got = 0;
                for (b, len, start) in (0..n).map(|i| ExtFs::leaf_item(&node, i)).filter(|x| x.0 + x.1 > lb).take_while(|x| x.0 < bound) {
                    let from = b.max(lb);
                    let take = ((b + len).min(bound) - from).min(CUT_BLOCKS - got);
                    self.touch_bitmaps(start + (from - b), take)?;
                    got += take;
                    if got == CUT_BLOCKS {
                        return Ok(from + take);
                    }
                }
                return Ok(bound);
            }
            let key = |i: usize| u32_at(&node, 12 + i * 12) as u64;
            let i = (0..n).rev().find(|&i| key(i) <= lb).unwrap_or(0);
            if i + 1 < n {
                bound = bound.min(key(i + 1).max(lb + 1));
            }
            if free {
                self.touch_bitmaps(ExtFs::ext_index_child(&node[12 + i * 12..24 + i * 12]), 1)?;
            }
            node = self.ext_child(&node, i)?;
        }
    }

    /// FIEMAP の 1 回分: 論理ブロック [lb, end) のうち、lb のあたりの葉 1 つの受け持つところの並び (ブロックで) と、その終わり
    fn pieces(&self, r: &Raw, lb: u64, end: u64) -> Result<(Vec<crate::vfs::Piece>, u64), i64> {
        const UNWRITTEN: u32 = 0x800;
        const MERGED: u32 = 0x1000;
        let mut out: Vec<crate::vfs::Piece> = Vec::new();
        let (mut node, mut bound) = (r.0[40..100].to_vec(), end);
        if r.flags() & EXTENTS_FL == 0 {
            // ブロックの表: となりどうしのブロックをつなげる (Linux の ext4_ind_map_blocks。印は MERGED)
            let (b, first, stop) = if lb < 12 { (0, 0, 12) } else { self.table_of(r, lb)? };
            let bound = stop.min(end);
            let mut each = |d: &[u8]| {
                for l in lb..bound {
                    let p = u32_at(d, (l - first) as usize * 4) as u64;
                    match out.last_mut() {
                        _ if p == 0 => {}
                        Some(x) if x.logical + x.len == l && x.physical + x.len == p => x.len += 1,
                        _ => out.push(crate::vfs::Piece { logical: l, physical: p, len: 1, flags: MERGED }),
                    }
                }
            };
            if lb < 12 {
                each(&node);
            } else if b != 0 {
                self.with_block(b, |d| each(d))?;
            }
            return Ok((out, bound));
        }
        loop {
            let n = self.ext_head(&node, None, None)?;
            if u16_at(&node, 6) == 0 {
                for i in 0..n {
                    let (b, len, start) = ExtFs::leaf_item(&node, i);
                    if b + len <= lb || b >= end {
                        continue;
                    }
                    if !self.valid(start, len) {
                        return Err(self.broken());
                    }
                    let from = b.max(lb);
                    let flags = if u16_at(&node, 16 + i * 12) as u32 > EXT_INIT_MAX_LEN { UNWRITTEN } else { 0 };
                    out.push(crate::vfs::Piece { logical: from, physical: start + (from - b), len: (b + len).min(end) - from, flags });
                }
                return Ok((out, bound));
            }
            let key = |i: usize| u32_at(&node, 12 + i * 12) as u64;
            let i = (0..n).rev().find(|&i| key(i) <= lb).unwrap_or(0);
            if i + 1 < n {
                bound = bound.min(key(i + 1).max(lb + 1));
            }
            node = self.ext_child(&node, i)?;
        }
    }

    /// 葉の i 番目の extent: (はじめの論理ブロック, 数, 物理ブロック)
    fn leaf_item(node: &[u8], i: usize) -> (u64, u64, u64) {
        let e = &node[12 + i * 12..24 + i * 12];
        let raw = u16_at(e, 4) as u32;
        (u32_at(e, 0) as u64, if raw > EXT_INIT_MAX_LEN { raw - EXT_INIT_MAX_LEN } else { raw } as u64, ExtFs::ext_leaf_start(e))
    }

    /// 中身を返すのに時間がかかるファイルか (32 MiB より大きいか、extent の葉が 3 つから)。消すときは、すこしずつ返す (vfs::later)
    // [lockless]
    fn heavy(&self, r: &Raw) -> bool {
        let (leaves, depth) = (u16_at(&r.0, 42), u16_at(&r.0, 46));
        r.mode() & S_IFMT == S_IFREG && (r.blocks512(self.bsize) > 32 << 11 || r.flags() & EXTENTS_FL != 0 && (depth > 1 || depth == 1 && leaves > 2))
    }

    /// 拡張属性のブロックと、そのビットマップを (ready から)
    fn ready_xattr(&self, r: &Raw) -> Result<(), i64> {
        let b = Self::xa_block_of(r);
        if self.valid(b, 1) {
            self.with_block(b, |_| ())?;
            self.with_block(self.block_bitmap(((b - self.first_data_block) / self.bpg as u64) as u32), |_| ())?;
        }
        Ok(())
    }

    /// f の読むものを、キャッシュになければ、眠って読む (読めないディスクなら Err)。答えは、眠ったか: 眠ったなら、読んだものが
    /// また捨てられているかもしれない (呼ぶ側が、FLUSH_READS 回までくり返す)
    fn read_first(&self, f: &dyn Fn() -> Result<(), i64>) -> Result<bool, i64> {
        if crate::proc::noio(f) != Err(-NOIO_EAGAIN) {
            return Ok(false);
        }
        match crate::proc::io_sleepable(f) {
            Err(e) if e != -crate::vfs::ERETRY => Err(e),
            _ => Ok(true),
        }
    }

    /// 書き出しが写しをとるまでに読むもの (とちゅうでは眠れない): スーパーブロックの入ったブロックと、late_pick と late_fix の
    /// 見るファイルの inode と extent の葉と、葉がいっぱいなら木に足すノードをとるビットマップ。ほかは、書きかえたものか、まるごと書くもの
    fn ready_flush(&self) -> Result<(), i64> {
        let (b, off) = self.sb_block();
        if off != 0 {
            self.with_block(b, |_| ())?;
        }
        let mut last = u32::MAX;
        self.late_inodes().into_iter().try_for_each(|ino| {
            let g = self.group_of(ino);
            if core::mem::replace(&mut last, g) != g {
                self.ready_bitmap(self.group_start(g), 1)?;
            }
            self.leaves_of(ino, &mut |_| ())
        })?;
        // 写しで書いたページに印をつける (sync_shared) のに、場所を引くもの
        crate::vm::wrote_files(self.fs).into_iter().try_for_each(|(ino, first, last)| self.places(ino as u32, first * PGSIZE, (last + 1) * PGSIZE))
    }

    /// inode ino の [from, to) バイトのブロックの場所を引くのに読むものを (中身は読まない)
    fn places(&self, ino: u32, from: usize, to: usize) -> Result<(), i64> {
        let r = self.read_inode(ino)?;
        let (mut fb, end) = ((from / self.bsize) as u64, to.div_ceil(self.bsize) as u64);
        // (葉が inode の中にあれば、もう読んだ)
        while fb < end && !(r.flags() & EXTENTS_FL != 0 && u16_at(&r.0, 46) == 0) {
            fb = self.span(&r, fb, end, false)?;
        }
        Ok(())
    }

    /// Inode::ready: inode ino にこれから what をするのに読むものを、みな 1 度さわる (proc::io_restart の中で: キャッシュに
    /// なければほどけて、読んでから頭から)。何も書きかえない。しくじってもよい (するものが、自分でたしかめる)
    fn ready(&self, ino: u32, what: Soon) -> Result<(), i64> {
        let mut r = self.read_inode(ino)?;
        // 書く前に、ファイルの capability があるかも見る (vfs::kill_fcaps)
        if matches!(what, Soon::Attr | Soon::Write(..) | Soon::Truncate(_) | Soon::Xattr(_)) {
            self.ready_xattr(&r)?;
        }
        match what {
            Soon::Attr => Ok(()),
            Soon::Gone => self.ready_gone(ino, &r),
            Soon::Xattr(change) => {
                if change && Self::xa_block_of(&r) == 0 { self.ready_bitmap(self.group_start(self.group_of(ino)), 1) } else { Ok(()) }
            }
            Soon::Punch(off, len) => {
                self.ready(ino, Soon::Write(Some(off), len))?;
                self.span(&r, (off / self.bsize) as u64, (off + len).div_ceil(self.bsize) as u64, true).map(|_| ())
            }
            Soon::List | Soon::Read(..) => {
                let n = r.size().div_ceil(self.bsize as u64);
                let (mut fb, end) = match what {
                    Soon::Read(off, ref ra) => self.window(ino, &mut r, (off / self.bsize) as u64, ra),
                    _ => (0, n),
                };
                let most = (AROUND / self.bsize) as u64;
                while fb < end {
                    let b = self.map(ino, &mut r, fb, false)?;
                    let mut k = 1;
                    if b != 0 && !self.cached(b) {
                        while k < most && fb + k < end && self.map(ino, &mut r, fb + k, false) == Ok(b + k) && !self.cached(b + k) {
                            k += 1;
                        }
                        if crate::proc::io_want(self.fs, b, k) {
                            return Err(-NOIO_EAGAIN);
                        }
                    }
                    fb += k;
                }
                Ok(())
            }
            Soon::Look(name) | Soon::Move(name, _) => {
                if let Some((child, _)) = self.entry_at(ino, &r, name)?
                    && self.read_inode(child)?.mode() & S_IFMT == S_IFDIR
                {
                    // (find は名前のキャッシュから答えることがある: set_dotdot はブロックを書く)
                    if let Soon::Move(_, to) = what {
                        self.entry_at(child, &self.read_inode(child)?, "..")?;
                        self.is_under(to as u32, child)?;
                    }
                }
                Ok(())
            }
            Soon::Remove(name) => {
                let Some((child, _)) = self.entry_at(ino, &r, name)? else { return Ok(()) };
                let c = self.read_inode(child)?;
                let dir = c.mode() & S_IFMT == S_IFDIR;
                if dir {
                    self.is_empty_dir(child)?;
                }
                if dir || c.links() == 1 {
                    self.ready_gone(child, &c)?;
                }
                Ok(())
            }
            Soon::Replace(name) => match self.new_slot(ino, &r, name) {
                Err(e) if e == -EEXIST => self.ready(ino, Soon::Remove(name)),
                Ok(None) => self.ready_tail(ino, &mut r),
                s => s.map(|_| ()),
            },
            Soon::Create(name, block) => {
                let slot = match self.new_slot(ino, &r, name) {
                    Err(e) if e == -EEXIST => return Ok(()),
                    s => s?,
                };
                let g = self.group_of(ino);
                if let Some((g, bit)) = self.peek_inode(g)? {
                    let new = g * self.ipg + bit + 1;
                    let b = self.inode_loc(new).0;
                    if !self.cached(b) && !self.lone_inode(g, bit) {
                        self.with_inode_block(b, new, |_| ())?;
                    }
                    if block {
                        self.ready_bitmap(self.file_goal(new), 1)?;
                    }
                }
                if slot.is_none() { self.ready_tail(ino, &mut r) } else { Ok(()) }
            }
            Soon::Write(off, len) => {
                let (bs, size) = (self.bsize as u64, r.size());
                if len == 0 || r.mode() & S_IFMT != S_IFREG || r.flags() & INLINE_DATA_FL != 0 {
                    return Ok(());
                }
                let off = off.map_or(size, |o| o as u64);
                let end = off + len as u64;
                if off > size {
                    self.map(ino, &mut r, size / bs, false)?;
                }
                // まるごとでなく書きかえるのは、はじめと終わりのブロック。あいだは、あるか (extent の木) だけ。新しくとるなら、終わりの
                // ブロックは、はじめのブロックの後ろをさがす
                let mut goal = None;
                for (fb, part) in [(off / bs, off % bs != 0 || end < (off / bs + 1) * bs), ((end - 1) / bs, end % bs != 0)] {
                    let b = self.map(ino, &mut r, fb, false)?;
                    if b != 0 && part {
                        self.with_block(b, |_| ())?;
                    }
                    if b == 0 {
                        let prev = if fb > 0 { self.map(ino, &mut r, fb - 1, false)? } else { 0 };
                        let g = if prev != 0 { prev + 1 } else { goal.unwrap_or_else(|| if fb == 0 { self.first_goal(ino) } else { self.file_goal(ino) }) };
                        self.ready_bitmap(g, if fb == 0 { SMALL_RUN } else { run_want(fb) })?;
                        self.ready_node(ino, &r, fb)?;
                        goal = Some(g);
                    }
                }
                Ok(())
            }
            Soon::Truncate(len) => {
                if r.mode() & S_IFMT != S_IFREG {
                    return Ok(());
                }
                let bs = self.bsize;
                if self.cutting.borrow().contains(&ino) {
                    return self.tail(&r, r.size().div_ceil(bs as u64)).map(|_| ());
                }
                if len as u64 > r.size() {
                    // 伸ばす: いまの終わりのブロックの場所 (zero_gap)
                    let end = r.size() / bs as u64;
                    return self.map(ino, &mut r, end, false).map(|_| ());
                }
                if len % bs != 0 {
                    let b = self.map(ino, &mut r, (len / bs) as u64, false)?;
                    if b != 0 {
                        self.with_block(b, |_| ())?;
                    }
                }
                self.tail(&r, len.div_ceil(bs) as u64).map(|_| ())
            }
        }
    }

    /// グループ g のビット bit の inode を取った (ビットマップはもう立てた): 数を直して番号を返す
    // [lockless]
    fn inode_taken(&self, g: u32, bit: u32, dir: bool) -> u32 {
        self.gd_add_cnt(g, 0xe, 0x2e, -1);
        if dir {
            self.gd_add_cnt(g, 0x10, 0x30, 1);
        }
        // まだ使われていない inode 表の残り (itable_unused) を減らす
        let unused = self.gd_cnt(g, 0x1c, 0x32);
        if self.ipg.saturating_sub(unused) <= bit {
            self.gd_set_cnt(g, 0x1c, 0x32, self.ipg - bit - 1);
        }
        self.sb_add_free_inodes(-1);
        self.adirty.borrow_mut().ib.insert(g);
        g * self.ipg + bit + 1
    }

    /// 前にこの番号だったファイルのページがページキャッシュに残っていたら捨てる (大きなロックなしの read は、表にある
    /// ページと大きさをいまのものとして読む)。番号を取ってから、だれかが引けるようになる前に
    // [lockless]
    fn renewed(&self, ino: u32) -> u32 {
        crate::vm::file_changed((self.fs, ino as u64));
        ino
    }

    // [lockless]
    fn free_inode(&self, ino: u32, dir: bool) -> Result<(), i64> {
        if dir {
            self.forget_names(ino);
        }
        self.late_gone(ino);
        // ページキャッシュの中身も (番号はまた使われる)
        crate::vm::file_changed((self.fs, ino as u64));
        let (g, bit) = ((ino - 1) / self.ipg, ((ino - 1) % self.ipg) as usize);
        let bm = self.inode_bitmap(g);
        let _a = ALLOC.take();
        self.modify_block(bm, |d| d[bit / 8] &= !(1 << (bit % 8)))?;
        self.gd_add_cnt(g, 0xe, 0x2e, 1);
        if dir {
            self.gd_add_cnt(g, 0x10, 0x30, -1);
        }
        self.sb_add_free_inodes(1);
        self.adirty.borrow_mut().ib.insert(g);
        Ok(())
    }

    // ---- 拡張属性 ----

    /// i_file_acl (拡張属性のブロック)
    // [lockless]
    fn xa_block_of(r: &Raw) -> u64 {
        u32_at(&r.0, 0x68) as u64 | (u16_at(&r.0, 0x76) as u64) << 32
    }

    // [lockless]
    fn xa_set_block_of(r: &mut Raw, b: u64) {
        put32(&mut r.0, 0x68, b as u32);
        put16(&mut r.0, 0x76, (b >> 32) as u16);
    }

    /// inode の中の拡張属性のところ (はじめ, 終わり)。なければ None
    // [lockless]
    fn xa_ibody(&self, r: &Raw) -> Option<(usize, usize)> {
        if self.inode_size <= 128 {
            return None;
        }
        let start = 128 + u16_at(&r.0, 0x80) as usize;
        (start + 8 <= self.inode_size).then_some((start, self.inode_size))
    }

    /// 拡張属性があるかもしれないか (inode の中の頭か、xattr のブロック)
    // [lockless]
    fn has_xattrs(&self, r: &Raw) -> bool {
        Self::xa_block_of(r) != 0 || matches!(self.xa_ibody(r), Some((s, _)) if u32_at(&r.0, s) == XATTR_MAGIC)
    }

    /// 拡張属性をみな読む: (inode の中のもの、ブロックのもの、ブロックの (番号, 数え))
    fn xa_load(&self, r: &Raw) -> Result<(Vec<Xa>, Vec<Xa>, Option<(u64, u32)>), i64> {
        let ib = match self.xa_ibody(r) {
            Some((s, e)) if u32_at(&r.0, s) == XATTR_MAGIC => self.xa_parse(&r.0[s..e], 4, 4)?,
            _ => Vec::new(),
        };
        let b = Self::xa_block_of(r);
        if b == 0 {
            return Ok((ib, Vec::new(), None));
        }
        let d = self.read_block(b)?;
        if u32_at(&d, 0) != XATTR_MAGIC || u32_at(&d, 8) != 1 || u32_at(&d, 4) == 0 {
            return Err(self.broken());
        }
        Ok((ib, self.xa_parse(&d, 32, 0)?, Some((b, u32_at(&d, 4)))))
    }

    /// 拡張属性のブロックの中身を作る (頭、項、ブロックのハッシュ、チェックサム。Linux の ext4_xattr_rehash と
    /// ext4_xattr_block_csum)
    fn xa_fill_block(&self, b: u64, d: &mut [u8], refcount: u32, list: &[Xa]) {
        d.fill(0);
        put32(d, 0, XATTR_MAGIC);
        put32(d, 4, refcount);
        put32(d, 8, 1);
        xa_build(d, 32, 0, list);
        let mut h: u32 = 0;
        for x in list {
            let e = xa_hash(x);
            if e == 0 {
                h = 0;
                break;
            }
            h = (h << 16) ^ (h >> 16) ^ e;
        }
        put32(d, 12, h);
        self.xa_csum(b, d);
    }

    /// 拡張属性のブロックのチェックサム (ブロックの番号と、チェックサムを 0 にしたブロック)
    // [lockless]
    fn xa_csum(&self, b: u64, d: &mut [u8]) {
        if !self.csum {
            return;
        }
        put32(d, 16, 0);
        let c = crc32c(crc32c(self.csum_seed, &b.to_le_bytes()), d);
        put32(d, 16, c);
    }

    /// inode の拡張属性のブロックを放す (共有なら数えを 1 つ減らすだけ)。i_file_acl と i_blocks も (消すときは release から:
    /// ext4 のロックの中。Rc にはさわらない)
    // [lockless]
    fn xa_drop_block(&self, r: &mut Raw) -> Result<(), i64> {
        let b = Self::xa_block_of(r);
        if b == 0 {
            return Ok(());
        }
        let shared = self.with_block(b, |d| u32_at(d, 0) == XATTR_MAGIC && u32_at(d, 4) > 1)?;
        if shared {
            self.modify_block(b, |d| {
                put32(d, 4, u32_at(d, 4) - 1);
                self.xa_csum(b, d);
            })?;
        } else {
            self.free_block(b)?;
        }
        Self::xa_set_block_of(r, 0);
        self.add_blocks(r, -((self.bsize / 512) as i64));
        Ok(())
    }

    /// 拡張属性を変える (Linux の ext4_xattr_set_handle): XATTR_CREATE であれば EEXIST、XATTR_REPLACE か消すのでなければ
    /// ENODATA。入れるのは、まず inode の中 (入らなければブロック。ブロックにも入らなければ ENOSPC)、前にあったところからは
    /// 消す。ブロックが空になれば放し、共有のブロックは写してから変える。ctime を進める
    fn xa_set(&self, ino: u32, index: u8, name: &[u8], value: Option<&[u8]>, flags: u32) -> Result<(), i64> {
        let mut r = self.read_inode(ino)?;
        let (mut ib, mut bl, blk) = self.xa_load(&r)?;
        let hit = |l: &Vec<Xa>| l.iter().position(|x| x.index == index && x.name == name);
        let (in_ib, in_bl) = (hit(&ib), hit(&bl));
        let exists = in_ib.is_some() || in_bl.is_some();
        if flags & 1 != 0 && exists {
            return Err(-EEXIST);
        }
        if (flags & 2 != 0 || value.is_none()) && !exists {
            return Err(-ENODATA);
        }
        let ib_room = self.xa_ibody(&r).map_or(0, |(s, e)| e - s - 4);
        let fits_ib = |l: &[Xa]| l.iter().map(xa_size).sum::<usize>() + 4 <= ib_room;
        let fits_bl = |l: &[Xa]| 32 + l.iter().map(xa_size).sum::<usize>() + 4 <= self.bsize;
        match value {
            None => {
                if let Some(i) = in_ib {
                    ib.remove(i);
                } else if let Some(j) = in_bl {
                    bl.remove(j);
                }
            }
            Some(v) => {
                let new = Xa { index, name: name.to_vec(), value: v.to_vec() };
                let mut ib2 = ib.clone();
                match in_ib {
                    Some(i) => ib2[i] = new.clone(),
                    None => ib2.push(new.clone()),
                }
                if ib_room > 0 && fits_ib(&ib2) {
                    ib = ib2;
                    if let Some(j) = in_bl {
                        bl.remove(j);
                    }
                } else {
                    let mut bl2 = bl.clone();
                    match in_bl {
                        Some(j) => bl2[j] = new,
                        None => {
                            let key = |x: &Xa| (x.index, x.name.len(), x.name.clone());
                            let at = bl2.iter().position(|x| key(x) >= key(&new)).unwrap_or(bl2.len());
                            bl2.insert(at, new);
                        }
                    }
                    if !fits_bl(&bl2) {
                        return Err(-ENOSPC);
                    }
                    bl = bl2;
                    if let Some(i) = in_ib {
                        ib.remove(i);
                    }
                }
            }
        }
        // inode の中
        if let Some((s, e)) = self.xa_ibody(&r) {
            if ib.is_empty() {
                r.0[s..e].fill(0);
            } else {
                put32(&mut r.0, s, XATTR_MAGIC);
                xa_build(&mut r.0[s..e], 4, 4, &ib);
            }
        }
        // ブロック
        let per = (self.bsize / 512) as i64;
        if bl.is_empty() {
            self.xa_drop_block(&mut r)?;
        } else {
            match blk {
                Some((b, 1)) => self.modify_block(b, |d| self.xa_fill_block(b, d, 1, &bl))?,
                Some((b, _)) => {
                    // 共有のブロック: 写してから (もとのものは数えを減らす)
                    let nb = self.alloc_data(self.group_start(self.group_of(ino)), 1)?;
                    self.modify_block(b, |d| {
                        put32(d, 4, u32_at(d, 4) - 1);
                        self.xa_csum(b, d);
                    })?;
                    self.modify_block(nb, |d| self.xa_fill_block(nb, d, 1, &bl))?;
                    Self::xa_set_block_of(&mut r, nb);
                }
                None => {
                    self.quota_room(&r)?;
                    let nb = self.alloc_data(self.group_start(self.group_of(ino)), 1)?;
                    self.modify_block(nb, |d| self.xa_fill_block(nb, d, 1, &bl))?;
                    Self::xa_set_block_of(&mut r, nb);
                    self.add_blocks(&mut r, per);
                }
            }
        }
        r.set_time(CTIME, now_ns());
        self.write_inode(ino, &r)
    }

    // ---- チェックサム (metadata_csum) ----

    // [lockless]
    fn inode_seed(&self, ino: u32, generation: u32) -> u32 {
        crc32c(crc32c(self.csum_seed, &ino.to_le_bytes()), &generation.to_le_bytes())
    }

    // [lockless]
    fn set_inode_csum(&self, ino: u32, r: &mut Raw) {
        if !self.csum {
            return;
        }
        let has_hi = self.inode_size > 128 && u16_at(&r.0, 0x80) >= 4;
        put16(&mut r.0, 0x7c, 0);
        if has_hi {
            put16(&mut r.0, 0x82, 0);
        }
        let c = crc32c(self.inode_seed(ino, r.gen_no()), &r.0[..self.inode_size]);
        put16(&mut r.0, 0x7c, c as u16);
        if has_hi {
            put16(&mut r.0, 0x82, (c >> 16) as u16);
        }
    }

    /// extent ブロックの末尾 (12 + 12 * max の位置) のチェックサム
    // [lockless]
    fn set_extent_csum(&self, ino: u32, generation: u32, d: &mut [u8]) {
        if !self.csum {
            return;
        }
        let off = 12 + 12 * u16_at(d, 4) as usize;
        if off + 4 <= d.len() {
            let c = crc32c(self.inode_seed(ino, generation), &d[..off]);
            put32(d, off, c);
        }
    }

    /// ディレクトリブロックの末尾の偽エントリのチェックサム
    fn set_dir_csum(&self, ino: u32, generation: u32, d: &mut [u8]) {
        if !self.csum {
            return;
        }
        let t = d.len() - DIR_TAIL;
        if u32_at(d, t) == 0 && u16_at(d, t + 4) as usize == DIR_TAIL && d[t + 7] == DIR_TAIL_FT {
            let c = crc32c(self.inode_seed(ino, generation), &d[..t]);
            put32(d, t + 8, c);
        }
    }

    fn gd_csum(&self, g: u32) {
        if !self.csum {
            return;
        }
        let mut d = self.gdt.borrow_mut();
        let o = self.gd_off(g);
        put16(&mut d, o + 0x1e, 0);
        let mut c = crc32c(self.csum_seed, &g.to_le_bytes());
        c = crc32c(c, &d[o..o + self.desc_size]);
        put16(&mut d, o + 0x1e, c as u16);
    }

    /// 書きかえたものをディスクへ。となりあうブロックは 1 回の要求にまとめる
    /// たまっていれば (メタデータはジャーナルの 1/4 か 512 ブロック、中身はキャッシュの 1/4)、
    /// または 5 秒たっていれば、書き出しのスレッド (vfs::kick_flusher) に頼む: 書く人はディスクを待たず、書き出しは
    /// 大きなロックを放して眠りながら (Linux の jbd2 の kjournald2 と同じ)。追いつかずに 1.5 倍までたまったら、書いた人を
    /// システムコールの終わりで待たせ (vfs::balance_dirty と brake。Linux の balance_dirty_pages)、メタデータが 2 倍か中身が 3 倍を
    /// こえたら、次に書きかえる操作は、減るまで始めない (make_room)。ここで大きなロックを持ったまま書くのは、スレッドがまだいない (起動のとちゅう) ときと、
    /// メタデータがジャーナルに入りきらなくなりそうなときだけ (前は 3 倍までたまると、おそいディスクでは 20 秒をこえて機械が止まった)。
    /// ほかは sync、暇なとき (vfs::idle_sync)、再起動のときにまとめて 1 つのトランザクションで
    /// メタデータ (ジャーナルを通す) と中身 (直接書く) は別に数える (backlog)。中身は data_limit までためる。
    /// wrote は、この人がきれいなものを書いていないものにした、ブロックの数
    fn maybe_flush(&self, wrote: usize) -> Result<(), i64> {
        self.take_fast_writes();
        let (meta, data, limit) = self.backlog(&self.journal.borrow(), &self.cache.borrow(), 0);
        if meta < 1 && data < limit && crate::timer::coarse_ticks() < self.last_flush.get() + 5 * crate::timer::HZ {
            return Ok(());
        }
        let tight = || {
            let c = self.cache.borrow();
            let n = c.dirty.len() - c.times.len();
            self.journal.borrow().as_ref().is_some_and(|j| !j.fits(n + n / 4, self.bsize))
        };
        if tight() || !crate::vfs::kick_flusher() {
            return self.flush();
        }
        if meta >= 2 || data > no_wait(limit) {
            crate::vfs::throttle_me(self.fs, wrote);
        }
        // ディスクに書けないまま、ためつづけない
        match self.flush_err.get() {
            e if e != 0 && (meta >= 3 || data >= 3 * limit.max(data_least(self.bsize))) => Err(e),
            _ => Ok(()),
        }
    }

    /// 写しで、きれいなページにはじめて書いた (フォルトの中: ここでは書かない): たまっていれば書き出しを頼み、書いた人をユーザーへ戻る
    /// 前に待たせる (Linux の fault_dirty_shared_page の balance_dirty_pages_ratelimited)。前は待たせなかったので、写しに書くだけで
    /// メモリの分だけたまり、少し書くだけのほかの人が、それがディスクに着くまで待った (make_room)
    fn mapped_write(&self) {
        let (_, data, limit) = self.backlog(&self.journal.borrow(), &self.cache.borrow(), 0);
        if data >= limit && crate::vfs::kick_flusher() && data > no_wait(limit) {
            crate::vfs::throttle_me(self.fs, 1);
        }
    }

    /// まだ書いていないブロックの数
    fn unwritten(&self) -> usize {
        let c = self.cache.borrow();
        c.dirty.len() + c.data.len()
    }

    /// wrote ブロック書いた人を待たせるか (vfs::balance_dirty)。中身は、no_wait から上限 (2 倍) までのまん中でディスクの速さと同じに
    /// なるように、上限に近いほど長く (Linux の wb_position_ratio)。上限か、メタデータの 2 倍をこえていれば、下がるまで
    fn brake(&self, wrote: u32) -> Option<crate::vfs::Brake> {
        let (meta, data, limit) = self.backlog(&self.journal.borrow(), &self.cache.borrow(), 0);
        let (free, max) = (no_wait(limit), 2 * limit);
        let full = meta >= 2 || data >= max;
        if !full && data <= free {
            return None;
        }
        // (Linux の INIT_BW: はじめは 100 MB/s と見る)
        let each = match self.block_ns.get() {
            0 => self.bsize as u64 * 10,
            n => n,
        };
        let ns = if full { data.saturating_sub(max) as u64 * each } else { wrote as u64 * each * (max - free) as u64 / (2 * (max - data) as u64) };
        Some(crate::vfs::Brake { ns, full, failing: self.flush_err.get() != 0, idle: self.flushing.get() == 0 && !self.late_writing() })
    }

    /// 書きかえる操作の前に (Inode::ready: 何も借りていないところ): 書き残しが、メタデータは 2 倍 (maybe_flush)、中身は most 倍まで
    /// たまっていれば、減るまで始めない (中身は、書いた人だけが先に balance_dirty で待つので、ここは 3 倍の、さいごの上限)。ほかの書き出しが動いていれば待ち、いなければ自分で、どちらも眠って (Linux の balance_dirty_pages と、
    /// トランザクションが空くのを待つ jbd2 の start_this_handle)。書き出しのスレッドだけを待つと、そのスレッドが FUSE の
    /// デーモンを待ち、デーモンがここで待つことがある
    fn make_room(&self, most: usize) {
        if self.no_write() || !crate::proc::may_throttle() {
            return;
        }
        let _e = fs_lock();
        let heavy = || {
            let (meta, data, data_limit) = self.backlog(&self.journal.borrow(), &self.cache.borrow(), 0);
            meta >= 2 || data >= most * data_limit
        };
        for _ in 0..8 {
            // (中身だけの回をつづけている人がいれば、回と回のあいだも: みなが書き残しの一覧を作りはじめない)
            while heavy() && (self.flushing.get() != 0 || self.late_writing()) && !crate::proc::current().killed {
                crate::proc::sleep_io(self.flush_chan());
            }
            if !heavy() || crate::proc::current().killed || crate::proc::flush_sleepable(|| self.flush()).is_err() {
                break;
            }
        }
    }

    /// これから n ブロックとる (何も借りていないところ): のこりの空きに、放したことがまだコミットされていないもの (取らない) が多くて
    /// 足りないなら、先にコミットする (Linux の ext4_should_retry_alloc)
    fn commit_freed(&self, n: u64) {
        let _e = fs_lock();
        let held = self.held_count();
        if held > 0 && self.free_count().saturating_sub(held) < n && !self.ro && crate::proc::may_throttle() {
            let _ = crate::proc::flush_sleepable(|| self.flush());
            // コミットしても、ジャーナルに残っているので取れないものが
            if !self.cache.borrow().freed_wb.is_empty() && self.free_count().saturating_sub(self.held_count()) < n {
                let _ = self.ckpt_now();
            }
        }
    }

    /// 空きのうち、まだ取らないブロックの数 (freed と freed_wb)
    fn held_count(&self) -> u64 {
        let c = self.cache.borrow();
        c.freed.0.iter().chain(&c.freed_wb.0).map(|(s, e)| e - s).sum()
    }

    /// 書いていないものの、たまりぐあい: (メタデータが、書き出しを頼む数の何倍か, 中身のブロックの数, その頼む数)。メタデータは、
    /// ジャーナルの 1/4 か 512 ブロック。時刻だけのものは急がないので、入れてもジャーナルの 1/4 (と data_limit) まで: ファイルを
    /// たくさん読むだけで、読んだ時刻の入った inode の表のブロックが、512 ブロックごとに (同じブロックを何度も) ジャーナルと
    /// 本当の場所へ書かれていた (25 万のファイルを読むのに 24 万回、2 GB。Linux は 5 秒ためるので 72 MB)。cpus は、いっしょに書くかも
    /// しれない CPU の数: まだ数に見えないぶんを 1 つ 16 ずつ足して数える。ジャーナルが小さくなければ 256 まで (頼む数の 2 倍でも、
    /// ジャーナルの半分より下なので、64 この CPU がみな足しても入る。前は CPU の数の上限で数えたので、上限を 64 にすると、
    /// 1 つも書いていなくても 2 倍になり、ロックなしの作る・消す・書きたしがみな断られた)
    // [lockless]
    fn backlog(&self, j: &Option<jbd2::Journal>, c: &Cache, cpus: usize) -> (usize, usize, usize) {
        let quarter = j.as_ref().map_or(512, |j| j.capacity() / 4).max(1);
        let data_limit = data_limit(self.bsize, c.map.len());
        let all = c.dirty.len() + if quarter < 512 { 16 * cpus } else { (16 * cpus).min(256) };
        let limit = quarter.min(512);
        let meta = (all.saturating_sub(c.times.len()) / limit).max(all / quarter.min(data_limit).max(limit));
        (meta, c.data.len(), data_limit)
    }

    /// 大きなロックなしの pwrite (vm::write_fast) が書いたページに、中身のブロックとして書き出す印 (data) をつける。
    /// いまもそのブロックのキャッシュのページそのものであるものだけ (そのあと切りつめた、捨てたものは、もうファイルのもの
    /// ではない)。Linux の、書いたページにつける PG_dirty にあたる。
    /// inode ごと、ページの順に並べて、inode は 1 度だけ読み、同じ extent の中でつづくページは木をたどりなおさない
    /// (前はページごとに inode を読んで extent の木をたどり、列がいっぱい (4096) になったときの書き出しが 12 ms かかった)
    fn take_fast_writes(&self) {
        let mut written = crate::vm::take_written(self.fs);
        crate::sort::heap_by_key(&mut written, |&(ino, index, ..)| (ino, index));
        // いまの inode と、いまの extent の (はじめの論理ブロック, 物理ブロック, 長さ)
        let mut cur: Option<(u64, Option<Raw>)> = None;
        let mut run = (0u64, 0u64, 0u64);
        let mut last = 0;
        for (ino, index, page, by) in written {
            if cur.as_ref().map(|c| c.0) != Some(ino) {
                cur = Some((ino, self.read_inode(ino as u32).ok()));
                run = (0, 0, 0);
            }
            let lb = index as u64;
            let b = match cur.as_mut().and_then(|c| c.1.as_mut()) {
                None => 0,
                Some(r) if r.flags() & EXTENTS_FL != 0 => {
                    if lb < run.0 || lb >= run.0 + run.2 {
                        let (p, n) = self.ext_run(r, lb).unwrap_or((0, 1));
                        run = (lb, p, n);
                    }
                    if run.1 == 0 { 0 } else { run.1 + (lb - run.0) }
                }
                Some(r) => self.map(ino as u32, r, lb, false).unwrap_or(0),
            };
            if b != 0 {
                let mut c = self.cache.borrow_mut();
                if c.map.get(&b) == Some(&page) && !c.dirty.contains(&b) && c.data.insert(b) {
                    crate::blkcg::dirtied_by(by, c.disk, &mut last, b, self.bsize as u64);
                }
            }
            kalloc::put(page);
        }
    }

    /// 切りつめでためた、放したブロックのキャッシュの片づけ (forget_later)。いっしょに持っているときは BOOK を 64 ブロック
    /// ずつ取りなおす (ロックなしの書きたしは 1 回ごとに BOOK を取る: 長く持つと止まる)。flush のはじめにも (放した
    /// ブロックはコミットのあとにまた取れる: その前に片づける)。切りつめからは大きなロックを放して (smp::unlocked: 中は
    /// ロックなしの道のものだけ。prof::span も atomic と CPU ごとのもの)
    fn drain_forgets(&self) {
        const CHUNK: u64 = 64;
        loop {
            let Some((s, e)) = self.cache.borrow_mut().forget_later.pop() else { break };
            let _p = crate::prof::span("extfs:forget");
            let mut b = s;
            while b < e {
                let k = (e - b).min(CHUNK);
                self.cache.borrow_mut().forget_blocks(b, b + k);
                b += k;
            }
        }
    }

    pub fn flush(&self) -> Result<(), i64> {
        self.flush_for(false, None)
    }

    /// data なら fdatasync: inode の時刻だけのためにはコミットしない (Linux の i_datasync_tid)。who があれば、そのファイルの
    /// fsync: ほかのファイルの中身は待たない (extlate.rs)
    fn flush_for(&self, data: bool, who: Option<u32>) -> Result<(), i64> {
        if self.sealed.load(Ordering::Relaxed) {
            return Ok(());
        }
        if self.disk.gone() {
            return Err(-EIO);
        }
        // 眠って書いてよいところ (proc::flush_sleepable: fsync、sync) か。その印はここで取る: 中で呼ぶ書き出し
        // (MAP_SHARED のページを書くときの maybe_flush など) は眠らせない
        let saved = crate::proc::flush_sleep_take();
        let sleep = saved > 0 && crate::smp::holding();
        if sleep && !crate::vfs::in_flusher() {
            self.late_hurry();
        }
        let r = if sleep { self.write_ahead(who).and_then(|_| self.flush_times(data, who)) } else { self.flush_inner(false, data, &Times::all()) };
        if sleep {
            // コミットを待つ人に番をゆずっていた人 (extlate.rs の data_round) へ: 書かずに終わることもある
            crate::proc::wakeup(self.flush_chan());
        }
        // fsync や sync は、ディスクの書きこみのキャッシュも (Linux の ext4_sync_file の blkdev_issue_flush: 中身だけの
        // もの、ジャーナルのないもの、ディスクに直に書いたもの)。コミットしたなら、そこまでのものはそこでディスクへ
        // 行っている (そのあとのジャーナルを空にする書きこみは、あとでよい: Linux も)
        let r = match r {
            Ok(false) if saved > 0 => self.disk.flush(sleep),
            r => r.map(|_| ()),
        };
        crate::proc::flush_sleep_restore(saved);
        self.flush_err.set(r.err().unwrap_or(0));
        r
    }

    /// 眠って書く書き出し: 時刻だけのもの (Cache::times) を分けて。答えは flush_inner と同じ
    fn flush_times(&self, data: bool, who: Option<u32>) -> Result<bool, i64> {
        const EVERY: u64 = 5 * crate::timer::HZ;
        // 1 つのファイルの fsync: ほかのファイルの時刻は待たない
        if let Some(ino) = who {
            return self.flush_inner(true, data, &Times { max: 0, only: self.inode_loc(ino).0, ..Times::all() });
        }
        if crate::vfs::in_flusher() {
            // 書き出しのスレッド: 5 秒ごと (か、たまったとき) に、TIMES_PASS ずつみな。メモリが足りなければ、すぐにみな
            let now = crate::timer::coarse_ticks();
            let mut t = Times { from: self.times_at.get(), ..Times::all() };
            if crate::vfs::clean_wanted() {
                t.from = 0;
            } else if t.from != 0 || now >= self.times_last.get() + EVERY || self.backlog(&self.journal.borrow(), &self.cache.borrow(), 0).0 >= 1 {
                t.max = TIMES_PASS;
            } else {
                t.max = 0;
            }
            if t.from == 0 && t.max != 0 {
                self.times_last.set(now);
            }
            let r = self.flush_inner(true, data, &t);
            if t.max != 0 {
                self.times_at.set(if r.is_ok() { t.next.get() } else { 0 });
                if self.times_at.get() != 0 {
                    // のこりは、すぐ次の回で
                    crate::vfs::kick_flusher_lockless();
                }
            }
            // コミットだけして、まだ本当の場所へ書いていないものを
            return r.and_then(|x| self.ckpt_pass().map(|_| x));
        }
        // sync: みな。1 つのコミットを大きくしない (写しをとるあいだ、ほかが止まる)
        let mut t = Times { max: TIMES_PASS, ..Times::all() };
        self.times_last.set(crate::timer::coarse_ticks());
        loop {
            let r = self.flush_inner(true, data, &t);
            if r.is_err() || t.next.get() == 0 {
                return r;
            }
            t.from = t.next.get();
        }
    }

    /// 書いていないメタデータがあるか
    fn meta_dirty(&self) -> bool {
        let a = self.adirty.borrow();
        a.sb || !a.gd.is_empty() || !self.cache.borrow().dirty.is_empty()
    }

    /// 書き出し。答えは、ジャーナルにコミットしたか (そこまでの中身は、ディスクの書きこみのキャッシュからも出ている)
    fn flush_inner(&self, sleep: bool, data: bool, times: &Times) -> Result<bool, i64> {
        // 書きかえたものをまとめて書き出す (中の block:write と jbd2:commit は引かれる)
        let _p = crate::prof::span("extfs:flush");
        // ほかの書き出しが眠って書いているとちゅう: 眠れるなら終わるまで待ってから (そのあとに変わったものを書く)。
        // 眠れないところ (書く操作の中の maybe_flush、暇なときの書き出し) ではしない: 写しをとったあとに変わったものは、
        // あとの書き出しが書く。待っているあいだに次の書き出しが始まって終わったら、ここまでに書いたものはみなそれに入って
        // いるので、その答えですませる (Linux の jbd2 と同じく、いっしょに待つ fsync は 1 回のコミットで。前は 1 人ずつ
        // 書いていたので、おそいディスクでは人数ぶん待った)
        if !sleep && self.flushing.get() != 0 {
            self.cache.borrow_mut().skipped_flushes += 1;
            return Ok(false);
        }
        // 読むものは先に眠って読む。そのあいだに、ほかの書き出しが始まるかもしれないので、番からやりなおす。前は、捨てられていると
        // 回って読み、USB のディスクが答えないと、時間切れまで機械ぜんぶが止まった。やりなおすのは FLUSH_READS 回まで (読んでも
        // 捨てられる、メモリのないとき)
        let mut left = FLUSH_READS;
        while sleep {
            if let Some(r) = self.flush_turn(data, times.only) {
                return r;
            }
            if left == 0 {
                break;
            }
            left = match self.read_first(&|| self.ready_flush()) {
                // はじめて書くなら、回復の印も眠って
                Ok(false) if !(self.meta_dirty() && self.journal_mark_wait()) => break,
                Ok(_) => left - 1,
                Err(_) => 0,
            };
        }
        // 切りつめで放したブロックのキャッシュの片づけが残っていれば先に (コミットのあと、放したブロックはまた取れる)
        self.drain_forgets();
        // 先取りはコミットに入れない (どのファイルのものでもないブロックが、ビットマップで使っていることにならないように)
        self.unreserve_all();
        self.flush_kicked.store(false, Ordering::Relaxed);
        self.note_broken();
        self.take_fast_writes();
        if sleep {
            self.late_deepen();
        }
        self.last_flush.set(crate::timer::coarse_ticks());
        self.cache.borrow_mut().flushes += 1;
        // 写し (MAP_SHARED) で書いているページに、書き出す印をつけなおす (写しは書けるままなので、前に書き出したあとも書かれる)
        crate::vm::sync_shared(false, |fs| fs == self.fs);
        let (bb, ib) = {
            let mut a = self.adirty.borrow_mut();
            (core::mem::take(&mut a.bb), core::mem::take(&mut a.ib))
        };
        // ビットマップのチェックサムをグループディスクリプタへ
        if self.csum {
            for g in bb {
                let n = self.bpg as usize / 8;
                let c = self.with_block(self.block_bitmap(g), |d| crc32c(self.csum_seed, &d[..n]))?;
                self.gd_set_cnt(g, 0x18, 0x38, c);
            }
            for g in ib {
                let n = self.ipg as usize / 8;
                let c = self.with_block(self.inode_bitmap(g), |d| crc32c(self.csum_seed, &d[..n]))?;
                self.gd_set_cnt(g, 0x1a, 0x3a, c);
            }
        }
        let (sb_dirty, gd_dirty) = {
            let mut a = self.adirty.borrow_mut();
            (core::mem::take(&mut a.sb), core::mem::take(&mut a.gd))
        };
        // はじめて書くなら、回復の印を (このあとのスーパーブロックの写しに入るように、ここで)
        if (sb_dirty || !gd_dirty.is_empty() || !self.cache.borrow().dirty.is_empty())
            && let Err(e) = self.journal_mark()
        {
            let mut a = self.adirty.borrow_mut();
            a.sb |= sb_dirty;
            a.gd.extend(gd_dirty);
            return Err(e);
        }
        let mut gdt_blocks = BTreeSet::new();
        for g in gd_dirty {
            self.gd_csum(g);
            gdt_blocks.insert(self.gd_off(g) / self.bsize);
        }
        for blk in gdt_blocks {
            let data = self.gdt.borrow()[blk * self.bsize..(blk + 1) * self.bsize].to_vec();
            self.whole_block(self.first_data_block + 1 + blk as u64, &data)?;
        }
        if sb_dirty {
            let mut sb = self.sb.borrow_mut();
            if self.csum {
                let c = crc32c(!0, &sb[..0x3fc]);
                put32(&mut sb, 0x3fc, c);
            }
            let data = sb.clone();
            drop(sb);
            // スーパーブロックもメタデータとして、入っているブロックごとジャーナルを通す
            let (b, off) = self.sb_block();
            if self.bsize == 1024 {
                self.whole_block(b, &data)?;
            } else {
                self.modify_block(b, |d| d[off..off + 1024].copy_from_slice(&data))?;
            }
        }
        let meta = self.meta_to_write(data, times);
        if sleep && let Some(r) = self.flush_sleeping(&meta) {
            return r;
        }
        // ファイルの中身を先に (data=ordered)。印 (data / dirty) は書き終えてから外す: 書いているあいだに
        // キャッシュがいっぱいになると evict_one が印のないページを捨てるので、先に外すと、まだ書いていない
        // ページが捨てられて、ディスクの古い中身 (消したファイルのものなど) が書かれてしまう
        let data: Vec<u64> = self.cache.borrow().data.iter().copied().collect();
        crate::blkcg::paid(|| self.write_blocks(&data))?;
        {
            let mut c = self.cache.borrow_mut();
            for b in &data {
                c.data.remove(b);
            }
            c.written_data += data.len() as u64;
        }
        self.late_all_written(&data);
        if meta.is_empty() {
            let mut c = self.cache.borrow_mut();
            c.untrim(false, self.first_data_block, self.bpg);
            let mut freed = core::mem::take(&mut c.freed);
            c.freed_wb.take_from(&mut freed);
            c.committed(self.first_data_block, self.bpg);
            return Ok(false);
        }
        let committed = self.flush_meta(&meta)?;
        self.late_all_written(&meta);
        let mut c = self.cache.borrow_mut();
        for b in &meta {
            c.dirty.remove(b);
            c.times.remove(b);
        }
        c.written_meta += meta.len() as u64;
        // 放したことはディスクに行った: また取ってよい
        c.untrim(false, self.first_data_block, self.bpg);
        let mut freed = core::mem::take(&mut c.freed);
        c.freed_wb.take_from(&mut freed);
        c.committed(self.first_data_block, self.bpg);
        Ok(committed)
    }

    /// いま書くメタデータのブロック (番号の順)。時刻だけのものは times のぶんだけ
    fn meta_to_write(&self, data: bool, times: &Times) -> Vec<u64> {
        let c = self.cache.borrow();
        times.next.set(0);
        // times は dirty の一部
        if data && c.dirty.len() == c.times.len() {
            return Vec::new();
        }
        let (mut out, mut left) = (Vec::with_capacity(c.dirty.len() - c.times.len() + times.max.min(c.times.len())), times.max);
        let mut late = c.times.iter().peekable();
        for &b in &c.dirty {
            if late.next_if_eq(&&b).is_some() && b != times.only {
                if b < times.from {
                    continue;
                }
                if left == 0 {
                    if times.next.get() == 0 {
                        times.next.set(b);
                    }
                    continue;
                }
                left -= 1;
            }
            out.push(b);
        }
        out
    }

    /// メタデータを書く。答えは、ジャーナルにコミットしたか
    fn flush_meta(&self, meta: &[u64]) -> Result<bool, i64> {
        let mut j = self.journal.borrow_mut();
        if let Some(jr) = j.as_mut() {
            // ここは、コミットしてすぐ本当の場所へも書く: 前のものを、先に
            self.ckpt_all(jr, false)?;
            if self.journal_commit(jr, meta)? {
                self.cache.borrow_mut().commits += 1;
                self.write_blocks(meta)?;
                self.sb_cached_written(meta);
                return self.journal_done(jr, false).map(|_| true);
            }
            self.journal_bypass(jr, false)?;
        }
        // ジャーナルがない (ext2 など) か、1 つのトランザクションに入りきらない
        self.write_blocks(meta)?;
        self.sb_cached_written(meta);
        Ok(false)
    }

    /// meta をキャッシュから本当の場所へ書いた (sb_written)
    fn sb_cached_written(&self, meta: &[u64]) {
        if meta.contains(&self.sb_block().0) {
            self.sb_cached(|img| *self.sb_disk.borrow_mut() = img.to_vec());
        }
    }

    /// みな書いて、ジャーナルを空にし、回復の印を消す (きれいに止める: jbd2 の journal_settle)。書けないものがのこれば、印はのこす
    /// sleep なら、ほかの書き出しも、ディスクも、眠って待つ (そのあいだ、だれも書かないところで: 読むだけにしたあとと、外したあと)
    pub fn settle(&self, sleep: bool) -> Result<(), i64> {
        let _e = fs_lock();
        while sleep && self.flushing.get() != 0 {
            crate::proc::sleep_io(self.flush_chan());
        }
        if self.no_write() || self.flushing.get() != 0 {
            return Ok(());
        }
        self.flush_inner(false, false, &Times::all())?;
        self.journal_settle(sleep)
    }

    /// Inode::seal
    fn seal(&self, on: bool) {
        let _e = fs_lock();
        while on && self.flushing.get() != 0 {
            crate::proc::sleep_io(self.flush_chan());
        }
        // (書けなくても、止める)
        if on && let Err(e) = self.settle(false) {
            println!("extfs: cannot mark {} clean: error {}", self.name, e);
        }
        self.sealed.store(on, Ordering::Relaxed);
    }

    fn flush_chan(&self) -> usize {
        &self.flushing as *const ACell as usize
    }

    /// 眠って書く書き出し (fsync、sync から: flush_sleepable)。前は書き終わるまで大きなロックを持って回っていたので、
    /// おそいディスク (HDD、SD) では fsync のたびに機械ぜんぶが止まった。
    /// 中身 (data) とメタデータ (dirty) の写しを、眠る前に同じときにとる (中身を書いているあいだに、ほかが新しい
    /// ブロックを指す inode をメタデータに足しても、それはこのトランザクションに入らない: まだ書いていないブロック
    /// (前に使っていたファイルの中身) をファイルが指すことはない)。印は外して writeback に移し (捨てさせない)、それから
    /// 眠りながら (大きなロックと ext4 のロックはほかが使う) data=ordered の順に: 中身を本当の場所へ、メタデータを
    /// ジャーナルへ (コミットと回復の印まで)、メタデータを本当の場所へ、ジャーナルを空に。
    /// 書いているあいだにほかが書きかえたブロックには、また印がつく (次の書き出しで書く)。中身は写さずにキャッシュの
    /// ページから書く (writeback にあるあいだは捨てず、表から外したページも書き終わるまで返さない: wb_held。書いて
    /// いるあいだに書きかえられたら、ディスクにはまざったものが行くが、印がまたついているので次で正しくなる: Linux の
    /// 安定ページなしと同じ)。メタデータは写しから (ジャーナルにも本当の場所にも同じものを)。
    /// ジャーナルがない (ext2 など) か、1 つのトランザクションに入りきらないなら、コミットをせずに、写しを本当の場所へ (答えは
    /// false。前は大きなロックを持ったまま回って書いた: ジャーナルのないディスクに 10 MB/s で書きつづけると、ほかの人が 15 秒
    /// 待った。test/slowdisk.py)。写しのメモリがなければ None (呼ぶ側が、回って書く)
    fn flush_sleeping(&self, meta: &[u64]) -> Option<Result<bool, i64>> {
        let commit = self.journal.borrow().as_ref().is_some_and(|j| j.fits(meta.len(), self.bsize));
        // ディレクトリのチェックサムを先に (写しに入るように)。ここまでは何も変えていない
        let mut snap: Vec<(u64, Vec<u8>)> = Vec::new();
        if snap.try_reserve_exact(meta.len()).is_err() {
            return None;
        }
        for &b in meta {
            {
                let mut c = self.cache.borrow_mut();
                if let Some(&(ino, generation, Later::Extent)) = c.lazy_csum.get(&b) {
                    c.nodes.insert(b, (ino, generation));
                }
            }
            if let Err(e) = self.settle_csum(b) {
                return Some(Err(e));
            }
            match self.read_block(b) {
                Ok(d) => snap.push((b, d)),
                Err(e) => return Some(Err(e)),
            }
        }
        // 先に書く中身。みなでなければ、のこすもののブロックが見えないように、写しを直す (extlate.rs)
        let pick = self.late_pick();
        let mut gone = Ranges::default();
        let mut data: Vec<u64> = {
            let mut c = self.cache.borrow_mut();
            let c = &mut *c;
            let data: Vec<u64> = match &pick {
                None => core::mem::take(&mut c.data).into_iter().collect(),
                Some(p) => p.0.iter().flat_map(|(&s, &e)| c.data.extract_if(s..e, |_| true).collect::<Vec<u64>>()).collect(),
            };
            for (s, e) in Ranges::from_sorted(data.iter().copied()).0.into_iter().chain(meta.iter().map(|&b| (b, b + 1))) {
                c.fresh.remove_range(s, e, |s, e| gone.insert_range(s, e));
            }
            data
        };
        let fixed = self.late_fix(&mut snap, pick.is_none());
        let (data, pages) = {
            let mut c = self.cache.borrow_mut();
            if !fixed.extra.is_empty() || !fixed.tail.is_empty() {
                data.extend(fixed.tail.iter().filter(|b| c.data.remove(b)));
                for (&s, &e) in &fixed.extra.0 {
                    data.extend(c.data.extract_if(s..e, |_| true));
                    gone.insert_range(s, e);
                }
                crate::sort::heap(&mut data);
            }
            for b in meta {
                // 直したものは、次のコミットでもまた書く
                if !fixed.blocks.contains(b) {
                    c.dirty.remove(b);
                }
                c.times.remove(b);
            }
            c.late_commits += (!fixed.blocks.is_empty()) as u64;
            c.late_blocks += fixed.late;
            // 中身のページ (writeback にあるあいだは返されない: release_page)。data も表も番号の順なので、ならべて歩く
            // (1 つずつ引くと、4096 ブロックで大きなロックを 1 ms こえて持った)
            let mut pages: Vec<(u64, *mut u8)> = Vec::with_capacity(data.len());
            if let (Some(&lo), Some(&hi)) = (data.first(), data.last()) {
                let mut it = c.map.range(lo..=hi).peekable();
                for &b in &data {
                    while it.next_if(|(k, _)| **k < b).is_some() {}
                    if let Some((_, &p)) = it.next_if(|(k, _)| **k == b) {
                        pages.push((b, p));
                    }
                }
            }
            let mut wb = Ranges::from_sorted(data.iter().copied());
            for &b in meta {
                wb.insert(b);
            }
            c.writeback.take_from(&mut wb);
            // ここまでに放したものは、このトランザクションのコミットのあとに取れる。眠っているあいだに放すものは freed に
            // (次のトランザクション)
            let mut freed = core::mem::take(&mut c.freed);
            c.freed_wb.take_from(&mut freed);
            c.slept_flushes += 1;
            (data, pages)
        };
        let mut jr = self.journal.borrow_mut().take();
        self.flushing.set(1);
        self.flush_seq.inc();
        let t0 = crate::timer::uptime_ns();
        let r = self.flush_sleeping_io(jr.as_mut(), commit, &pages, snap).map(|_| commit && !meta.is_empty());
        *self.journal.borrow_mut() = jr;
        self.flushing.set(0);
        self.commit_done(t0);
        self.flush_done.set((self.flush_seq.get(), r));
        {
            let mut c = self.cache.borrow_mut();
            c.writeback_done();
            if r.is_ok() {
                // 葉の持ち主の覚えは、そのあと書きかえられず、直してもいないものから消す
                for b in meta {
                    if !c.dirty.contains(b) {
                        c.nodes.remove(b);
                    }
                }
                c.written_data += data.len() as u64;
                c.written_meta += meta.len() as u64;
                c.commits += (r == Ok(true)) as u64;
                c.committed(self.first_data_block, self.bpg);
            } else {
                // コミットできなかった: 放したものは次の書き出しまで取らない
                let mut wb = core::mem::take(&mut c.freed_wb);
                c.freed.take_from(&mut wb);
                // 書けなかった: 印を戻す。次の書き出しでまた書き、書けるまで fsync はエラー (fsync-error-sticky)。先に書く
                // ものだったことも
                for &b in &data {
                    c.data_back(b, &gone);
                    if c.data.contains(&b) {
                        c.must.insert(b);
                    }
                }
                self.late_undo(fixed);
                for &b in meta {
                    if c.map.contains_key(&b) {
                        if gone.contains(b) {
                            c.fresh.insert(b);
                        }
                        c.data.remove(&b);
                        c.times.remove(&b);
                        c.dirty.insert(b);
                    }
                }
            }
        }
        crate::proc::wakeup(self.flush_chan());
        Some(r)
    }

    /// 眠って書く書き出しの (並べて出す数, 1 つの要求のブロックの数)。1 つずつ出すなら 1 MiB まで、並べて出すなら 256 KiB まで (並べたぶん
    /// ぜんぶで 2 MiB: あとから来た読みを待たせすぎない)
    fn lanes(&self) -> (usize, usize) {
        match self.disk.lanes() {
            1 => (1, 256),
            n => (n, 64),
        }
    }

    /// flush_sleeping の、眠って書くところ (data=ordered の順に)。コミットしたメタデータを本当の場所へ書くのは、あとで (jbd2.rs の
    /// checkpoint)。commit でなければ、メタデータはジャーナルを通さずに、ここで
    fn flush_sleeping_io(&self, mut jr: Option<&mut jbd2::Journal>, commit: bool, pages: &[(u64, *mut u8)], snap: Vec<(u64, Vec<u8>)>) -> Result<(), i64> {
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        let (lanes, most) = self.lanes();
        // 1. 中身を本当の場所へ。となりあうものは 1 MiB まで 1 回で、キャッシュのページから写さずに (block::write_pages_wait。
        //    前は 1 MiB のバッファをとって写してから書いたので、大きなロックを持ったまま 1 MiB ごとに 0.4 ms、はじめて
        //    さわるメモリ (QEMU) なら 10 ms 写していた)
        let v = crate::blkq::runs(pages.len(), most, |k| pages[k].0);
        crate::blkq::many(v.len(), lanes, &|r| {
            let run = &pages[v[r].clone()];
            let ptrs: Vec<*mut u8> = run.iter().map(|&(_, p)| p).collect();
            crate::blkcg::paid(|| crate::block::write_pages_wait(&self.disk, run[0].0 * spb, &ptrs, self.bsize))
        })?;
        if snap.is_empty() {
            return Ok(());
        }
        // 2. メタデータをジャーナルへ (コミットする)。入りきることは確かめてある
        if let Some(jr) = jr.as_deref_mut() {
            if commit {
                if !self.journal_commit_snap(jr, &snap, true)? {
                    return Err(-EIO);
                }
                self.ckpt_later(jr, snap);
                return Ok(());
            }
            self.journal_bypass(jr, true)?;
        }
        // 3. ジャーナルを通さないなら、メタデータを本当の場所へ (写しから)。写しのスーパーブロックには回復の印がある (journal_mark)
        let v = crate::blkq::runs(snap.len(), most, |k| snap[k].0);
        crate::blkq::many(v.len(), lanes, &|r| {
            let run = &snap[v[r].clone()];
            let mut buf = Vec::new();
            if run.len() > 1 && buf.try_reserve_exact(run.len() * self.bsize).is_ok() {
                run.iter().for_each(|(_, d)| buf.extend_from_slice(d));
                return self.disk.write(run[0].0 * spb, &buf, true);
            }
            run.iter().try_for_each(|(b, d)| self.disk.write(b * spb, d, true))
        })?;
        for (b, d) in &snap {
            self.sb_written(*b, d);
        }
        Ok(())
    }

    /// ブロックをディスクの本当の場所へ。となりあうものは 1 回の要求にまとめる
    fn write_blocks(&self, dirty: &[u64]) -> Result<(), i64> {
        // 1 回に 1 MiB まで (4 KiB のブロックで)
        const RUN: usize = 256;
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        let mut i = 0;
        while i < dirty.len() {
            let mut j = i + 1;
            while j < dirty.len() && j - i < RUN && dirty[j] == dirty[j - 1] + 1 {
                j += 1;
            }
            // ひとまとめに書くバッファ。ヒープに大きなかたまりが無ければ (混んでいる、割れている)、1 ブロックずつ
            // キャッシュのページから直接書く (前は取れずに panic した: memory allocation of 880640 bytes failed)
            let mut buf = Vec::new();
            if j - i > 1 && buf.try_reserve_exact((j - i) * self.bsize).is_ok() {
                buf.resize((j - i) * self.bsize, 0);
                for (k, &b) in dirty[i..j].iter().enumerate() {
                    self.settle_csum(b)?;
                    self.with_block(b, |d| buf[k * self.bsize..(k + 1) * self.bsize].copy_from_slice(d))?;
                }
                crate::block::write(&self.disk, dirty[i] * spb, &buf)?;
            } else {
                // キャッシュを借りたままディスクを待たない (眠るあいだにほかが同じキャッシュを使う)
                let mut one = vec![0u8; self.bsize];
                for &b in &dirty[i..j] {
                    self.settle_csum(b)?;
                    self.with_block(b, |d| one.copy_from_slice(d))?;
                    crate::block::write(&self.disk, b * spb, &one)?;
                }
            }
            i = j;
        }
        Ok(())
    }

    // ---- inode ----

    // [lockless]
    fn inode_loc(&self, ino: u32) -> (u64, usize) {
        let (g, idx) = ((ino - 1) / self.ipg, (ino - 1) % self.ipg);
        let byte = idx as usize * self.inode_size;
        (self.inode_table(g) + (byte / self.bsize) as u64, byte % self.bsize)
    }

    // [lockless]
    fn read_inode(&self, ino: u32) -> Result<Raw, i64> {
        if ino == 0 || ino > self.inodes {
            return Err(self.broken());
        }
        let (b, off) = self.inode_loc(ino);
        let isz = self.inode_size;
        let r = self.with_inode_block(b, ino, |d| Raw(d[off..off + isz].to_vec()))?;
        self.check_inode(&r)?;
        Ok(r)
    }

    /// 使っている inode の、場所や大きさになるところ (Linux の __ext4_iget と ext4_ext_check_inode)
    // [lockless]
    fn check_inode(&self, r: &Raw) -> Result<(), i64> {
        if r.mode() == 0 {
            return Ok(());
        }
        if self.inode_size > 128 {
            let extra = u16_at(&r.0, 0x80) as usize;
            if 128 + extra > self.inode_size || extra % 4 != 0 {
                return Err(self.broken());
            }
        }
        let acl = Self::xa_block_of(r);
        if acl != 0 && !self.valid(acl, 1) {
            return Err(self.broken());
        }
        match r.mode() & S_IFMT {
            S_IFREG | S_IFDIR | S_IFLNK => {
                if r.flags() & EXTENTS_FL != 0 {
                    self.ext_head(&r.0[40..100], None, None)?;
                }
                if r.size() > i64::MAX as u64 { Err(self.broken()) } else { Ok(()) }
            }
            S_IFCHR | S_IFBLK | S_IFIFO | S_IFSOCK => Ok(()),
            _ => Err(self.broken()),
        }
    }

    /// inode の印 (i_flags) だけ (chattr の印を見るたびに inode を写さない)
    fn inode_flags(&self, ino: u32) -> u32 {
        if ino == 0 || ino > self.inodes {
            return 0;
        }
        let (b, off) = self.inode_loc(ino);
        self.with_inode_block(b, ino, |d| u32_at(d, off + 32)).unwrap_or(0)
    }

    // [lockless]
    fn write_inode(&self, ino: u32, r: &Raw) -> Result<(), i64> {
        self.put_inode(ino, r, false)
    }

    /// times なら、変わったのは時刻だけ (fdatasync は、それを書くためにはコミットしない)
    // [lockless]
    fn put_inode(&self, ino: u32, r: &Raw, times: bool) -> Result<(), i64> {
        // meta() の覚えを、書いたものに入れかえる (Linux のメモリの inode と同じく、書いたあとに読みなおして解かない: 作った
        // ばかりのファイルの stat や fstat が、inode のブロックを引いて解いていた)。ExtInode の覚えと、大きなロックなしの
        // stat の覚え (statc.rs) は古くする
        {
            let mut c = self.metas.borrow_mut();
            if c.len() >= METAS_MAX {
                c.clear();
            }
            c.insert(ino, meta_of(ino, r, self.bsize));
        }
        self.meta_ver.inc();
        crate::statc::ino_bump((self.fs, ino as u64));
        // lockless-ok: r は inode のバイトの写し (Rc ではない)
        let mut r = r.clone();
        self.set_inode_csum(ino, &mut r);
        let (b, off) = self.inode_loc(ino);
        self.with_block(b, |d| d[off..off + r.0.len()].copy_from_slice(&r.0))?;
        self.mark(if times { Mark::Time(b) } else { Mark::Meta(b) });
        Ok(())
    }

    // [lockless]
    fn group_of(&self, ino: u32) -> u32 {
        (ino - 1) / self.ipg
    }

    /// ファイルの lb 番目のブロックの場所。alloc なら無いところを作る (0 は穴)。未初期化のブロック (fallocate で
    /// とったもの) は 0 として読むので 0、alloc なら初期化ずみにして (中身は 0) その場所
    // [lockless]
    fn map(&self, ino: u32, r: &mut Raw, lb: u64, alloc: bool) -> Result<u64, i64> {
        if r.flags() & EXTENTS_FL != 0 {
            let (p, _, uninit) = self.ext_lookup(r, lb)?;
            if uninit {
                if !alloc {
                    return Ok(0);
                }
                self.ext_convert(ino, r, lb, p)?;
                return Ok(p);
            }
            if p != 0 || !alloc {
                return Ok(p);
            }
            self.quota_room(r)?;
            // ひとつ前のブロックの隣を狙うとつながりやすい。そこが使われていたら、ファイルのここまでの大きさ (2 のべき)
            // くらいつづいた空きをさがす (書き足していくファイルは、extent が 2 倍ずつ長いものになる)
            let goal = match lb.checked_sub(1).map(|l| self.ext_find(r, l)) {
                Some(Ok(prev)) if prev != 0 => prev + 1,
                None if r.mode() & S_IFMT == S_IFREG => self.first_goal(ino),
                _ => self.file_goal(ino),
            };
            let first = lb == 0 && r.mode() & S_IFMT == S_IFREG;
            // このファイルの先取り (fast_append がとっておいたもの) のはじめなら、それを
            // lockless-ok: resv_take はひとりで持っているとき (!shared_here) だけ
            let b = match (!shared_here()).then(|| self.resv_take(ino, goal)).flatten() {
                Some(b) => b,
                None => self.alloc_data(goal, if first { SMALL_RUN } else { run_want(lb) })?,
            };
            if first {
                self.small_at().store(b + 1, Ordering::Relaxed);
            } else {
                self.small_passed(b, b + 1);
            }
            let per = (self.bsize / 512) as i64;
            self.add_blocks(r, per);
            if let Err(e) = self.ext_insert(ino, r, lb as u32, b) {
                self.free_block(b)?;
                self.add_blocks(r, -per);
                return Err(e);
            }
            if r.mode() & S_IFMT == S_IFLNK {
                self.cache.borrow_mut().must.insert(b);
            }
            return Ok(b);
        }
        let b = self.bmap(ino, r, lb, alloc)?;
        if alloc && r.mode() & S_IFMT != S_IFDIR {
            self.cache.borrow_mut().must.insert(b);
        }
        Ok(b)
    }

    /// ファイルのはじめのブロックの goal: inode のグループの中を 16 に分けた、プロセスごとのところ (Linux の
    /// ext4_inode_to_goal_block の colour。Linux は delalloc なら書き出すときにまとめてとるので colour なし、aios は
    /// delalloc がないので nodelalloc と同じ)。同じディレクトリのファイルに、いくつものプロセスが同時に書きたしても、
    /// たがいの extent のすぐあとをとりあって細切れにならない (大きなロックなしの書きたし fast_append は、最後の extent が
    /// そのまま伸びるときだけ)
    // [lockless]
    fn file_goal(&self, ino: u32) -> u64 {
        let start = self.group_start(self.group_of(ino));
        let last = self.blocks_count() - 1;
        let span = if start + self.bpg as u64 <= last { self.bpg as u64 } else { last - start };
        start + crate::proc::try_current().map_or(0, |p| p.pid as u64) % 16 * (span / 16)
    }

    /// このプロセスの、次の小さいファイルを置くところ
    // [lockless]
    fn small_at(&self) -> &AtomicU64 {
        &self.small[crate::proc::try_current().map_or(0, |p| p.pid as usize) % 16]
    }

    /// ふつうのファイルのはじめのブロックをさがしはじめるところ
    // [lockless]
    fn first_goal(&self, ino: u32) -> u64 {
        match self.small_at().load(Ordering::Relaxed) {
            0 => self.file_goal(ino),
            b => b,
        }
    }

    /// [start, end) をとった: 次の小さいファイルを置くところがその中なら、すぐあとへ
    // [lockless]
    fn small_passed(&self, start: u64, end: u64) {
        let at = self.small_at();
        if (start..end).contains(&at.load(Ordering::Relaxed)) {
            at.store(end, Ordering::Relaxed);
        }
    }

    /// 大きなロックなしの、小さいファイルのはじめの k ブロック: 前の小さいファイルのすぐあと、そこが空いていなければ、
    /// そのグループから SMALL_RUN つづいて空いたところ (キャッシュにあるビットマップで。ALLOC の中で。何も変えない)。
    /// なければ None (ふつうの道 (map) が、ビットマップを読んで、いちばん長いところをさがす)
    // [lockless]
    fn small_free(&self, k: u32) -> Option<(u32, u32)> {
        let at = self.small_at().load(Ordering::Relaxed);
        if at < self.first_data_block || at >= self.blocks_count() {
            return None;
        }
        let g = ((at - self.first_data_block) / self.bpg as u64) as u32;
        let gbit = (at - self.group_start(g)) as u32;
        if gbit + k <= self.blocks_in_group(g) && self.goal_free(g, gbit, k) {
            return Some((g, gbit));
        }
        // ほかの人がこれから置くところ (その SMALL_RUN) はさけて (Linux の mb_group_prealloc は、CPU ごとにとってしまう)。さけ
        // なければ、同じつづきの中で 4 人がたがいのすぐあとをとりあい、作るたびにグループをなめて、ファイルも互いちがいに並んだ
        self.first_free(g, gbit, SMALL_RUN, Some(k)).or_else(|| self.first_free(g, gbit, k, None))
    }

    // ---- 直接/間接ブロック (ext2) ----

    // [lockless]
    fn bmap(&self, ino: u32, r: &mut Raw, fb: u64, alloc: bool) -> Result<u64, i64> {
        let n = (self.bsize / 4) as u64;
        let bsize = self.bsize;
        // さがしはじめるのは、同じ表のすぐ前のブロックの次、なければ near (その表) の次、それもなければ inode のグループの
        // はじめ (Linux の ext4_find_near。前はいつもグループのはじめからで、大きく書くと 1 ブロックごとに使っているところを
        // みな見なおした)
        let fresh = |r: &mut Raw, before: u32, near: u32| -> Result<u32, i64> {
            self.quota_room(r)?;
            let at = [before, near].into_iter().find(|&b| self.valid(b as u64, 1));
            let b = self.alloc_data(at.map_or(self.group_start(self.group_of(ino)), |b| b as u64 + 1), 1)?;
            self.add_blocks(r, (bsize / 512) as i64);
            Ok(b as u32)
        };
        // (i_block の位置, 間接の段数, その中での番号)
        let (slot, level, mut idx) = if fb < 12 {
            (fb as usize, 0, 0)
        } else if fb < 12 + n {
            (12, 1, fb - 12)
        } else if fb < 12 + n + n * n {
            (13, 2, fb - 12 - n)
        } else if fb < 12 + n + n * n + n * n * n {
            (14, 3, fb - 12 - n - n * n)
        } else {
            return Err(-EFBIG);
        };
        let mut b = r.block(slot);
        if b == 0 {
            if !alloc {
                return Ok(0);
            }
            let before = if slot > 0 { r.block(slot - 1) } else { 0 };
            b = fresh(r, before, 0)?;
            r.set_block(slot, b);
        }
        for l in (0..level).rev() {
            if !self.valid(b as u64, 1) {
                return Err(self.broken());
            }
            let span = n.pow(l);
            let i = (idx / span) as usize;
            idx %= span;
            let (mut next, before) = self.with_block(b as u64, |d| (u32_at(d, i * 4), if i > 0 { u32_at(d, i * 4 - 4) } else { 0 }))?;
            if next == 0 {
                if !alloc {
                    return Ok(0);
                }
                next = fresh(r, before, b)?;
                self.modify_block(b as u64, |d| put32(d, i * 4, next))?;
            }
            b = next;
        }
        if self.valid(b as u64, 1) { Ok(b as u64) } else { Err(self.broken()) }
    }

    /// keep 番目以降のブロックを外す
    // [lockless]
    fn trunc_blocks(&self, ino: u32, r: &mut Raw, keep: u64) -> Result<(), i64> {
        if r.flags() & EXTENTS_FL != 0 {
            return self.ext_truncate(ino, r, keep);
        }
        self.table_remove(r, keep, u64::MAX)
    }

    /// ブロックの表のファイルの、論理ブロック [from, to) を外す (切りつめと穴あけ)
    // [lockless]
    fn table_remove(&self, r: &mut Raw, from: u64, to: u64) -> Result<(), i64> {
        let n = (self.bsize / 4) as u64;
        let per = (self.bsize / 512) as i64;
        for i in 0..12 {
            let b = r.block(i);
            if b != 0 && (from..to).contains(&(i as u64)) {
                self.free_block(b as u64)?;
                r.set_block(i, 0);
                self.add_blocks(r, -per);
            }
        }
        let mut first = 12u64;
        for (slot, level) in [(12usize, 1u32), (13, 2), (14, 3)] {
            let b = r.block(slot);
            if self.table_level(r, b, level, first, (from, to))? {
                r.set_block(slot, 0);
            }
            first += n.pow(level);
        }
        Ok(())
    }

    /// blk (level 段の間接ブロック、first から先を受け持つ) の、cut (から, まで) に入るところを外す。全部外したら true
    // [lockless]
    fn table_level(&self, r: &mut Raw, blk: u32, level: u32, first: u64, cut: (u64, u64)) -> Result<bool, i64> {
        let n = (self.bsize / 4) as u64;
        if blk == 0 {
            return Ok(true);
        }
        let end = first + n.pow(level);
        if end <= cut.0 || first >= cut.1 {
            return Ok(false);
        }
        if !self.valid(blk as u64, 1) {
            return Err(self.broken());
        }
        if level > 0 {
            let child_span = n.pow(level - 1);
            for i in 0..n as usize {
                // 外したものは 0 になっているように、1 つずつ読む (輪になった間接ブロックが、いくらでもふえない)
                let c = self.with_block(blk as u64, |d| u32_at(d, i * 4))?;
                if c != 0 && self.table_level(r, c, level - 1, first + i as u64 * child_span, cut)? {
                    self.modify_block(blk as u64, |d| put32(d, i * 4, 0))?;
                }
            }
        }
        if first >= cut.0 && end <= cut.1 {
            self.free_block(blk as u64)?;
            self.add_blocks(r, -((self.bsize / 512) as i64));
            return Ok(true);
        }
        Ok(false)
    }

    // ---- extents (ext4) ----
    //
    // ノード: ヘッダ (magic u16, entries u16, max u16, depth u16, generation u32) に続いて 12 バイトの要素。
    // 葉: (block u32, len u16, start_hi u16, start_lo u32)。len > 32768 は未初期化 (0 として読む)
    // 索引: (block u32, leaf_lo u32, leaf_hi u16, unused u16)

    // [lockless]
    fn ext_leaf_start(e: &[u8]) -> u64 {
        u32_at(e, 8) as u64 | (u16_at(e, 6) as u64) << 32
    }

    // [lockless]
    fn ext_index_child(e: &[u8]) -> u64 {
        u32_at(e, 4) as u64 | (u16_at(e, 8) as u64) << 32
    }

    /// lb の物理ブロック (無い・未初期化なら 0)
    // [lockless]
    fn ext_find(&self, r: &Raw, lb: u64) -> Result<u64, i64> {
        self.ext_run(r, lb).map(|(p, _)| p)
    }

    /// lb の物理ブロックと、そこから同じ extent でつづくブロックの数 (lb を含む)。無い・未初期化なら (0, 1)
    // [lockless]
    fn ext_run(&self, r: &Raw, lb: u64) -> Result<(u64, u64), i64> {
        let (p, n, uninit) = self.ext_lookup(r, lb)?;
        Ok(if uninit { (0, 1) } else { (p, n) })
    }

    /// ファイルの lb 番目のブロックの場所 (未初期化でも)。穴なら 0 (スワップのファイル: 未初期化のブロックも、
    /// ディスクの上の場所があればよい。Linux の iomap_swapfile_activate と同じ)
    fn map_any(&self, ino: u32, r: &mut Raw, lb: u64) -> Result<u64, i64> {
        if r.flags() & EXTENTS_FL != 0 {
            return self.ext_lookup(r, lb).map(|(p, _, _)| p);
        }
        self.map(ino, r, lb, false)
    }

    /// lb の (物理ブロック, そこから同じ extent でつづくブロックの数 (lb を含む), 未初期化か)。無ければ (0, 1, false)。
    /// 木の節はブロックキャッシュの中でそのまま読む (写さない)
    // [lockless]
    fn ext_lookup(&self, r: &Raw, lb: u64) -> Result<(u64, u64, bool), i64> {
        enum Step {
            /// 場所、のこりの長さ、未初期化か、extent のはじめと長さ
            Found(u64, u64, bool, u64, u64),
            Hole,
            /// 子のブロックと、そのキー
            Child(u64, u32),
        }
        // [lockless]
        fn step(fs: &ExtFs, node: &[u8], lb: u64, depth: Option<u16>, key: Option<u32>) -> Result<Step, i64> {
            let n = fs.ext_head(node, depth, key)?;
            if u16_at(node, 6) == 0 {
                for i in 0..n {
                    let e = &node[12 + i * 12..24 + i * 12];
                    let (b, len) = (u32_at(e, 0) as u64, u16_at(e, 4) as u32);
                    let (len, uninit) = if len > EXT_INIT_MAX_LEN { (len - EXT_INIT_MAX_LEN, true) } else { (len, false) };
                    if lb >= b && lb < b + len as u64 {
                        let (rest, start) = (b + len as u64 - lb, ExtFs::ext_leaf_start(e));
                        return Ok(Step::Found(start + (lb - b), rest, uninit, start, len as u64));
                    }
                }
                return Ok(Step::Hole);
            }
            let pick = (0..n).rev().find(|&i| u32_at(node, 12 + i * 12) as u64 <= lb);
            let Some(i) = pick else { return Ok(Step::Hole) };
            Ok(Step::Child(ExtFs::ext_index_child(&node[12 + i * 12..24 + i * 12]), u32_at(node, 12 + i * 12)))
        }
        let root = &r.0[40..100];
        let mut depth = u16_at(root, 6);
        let mut next = step(self, root, lb, None, None)?;
        loop {
            match next {
                Step::Hole => return Ok((0, 1, false)),
                Step::Found(p, n, u, start, len) => return if self.valid(start, len) { Ok((p, n, u)) } else { Err(self.broken()) },
                Step::Child(c, key) => {
                    if depth == 0 || !self.valid(c, 1) {
                        return Err(self.broken());
                    }
                    depth -= 1;
                    next = self.with_block(c, |d| step(self, d, lb, Some(depth), Some(key)))??;
                }
            }
        }
    }

    /// node (木の根か節) の下で、lb から先で最初にデータのある範囲 (論理ブロックの先頭, 数)。先頭は lb より前に
    /// しない。未初期化の extent は穴 (0 として読むので)。なければ None (SEEK_DATA / SEEK_HOLE)
    fn ext_next_data(&self, node: &[u8], lb: u64) -> Result<Option<(u64, u64)>, i64> {
        let n = self.ext_head(node, None, None)?;
        self.ext_sorted(node, n)?;
        let e = |i: usize| &node[12 + i * 12..24 + i * 12];
        if u16_at(node, 6) == 0 {
            for i in 0..n {
                let (b, len) = (u32_at(e(i), 0) as u64, u16_at(e(i), 4) as u32);
                if len > EXT_INIT_MAX_LEN {
                    continue;
                }
                let end = b + len as u64;
                if end > lb {
                    return Ok(Some((b.max(lb), end - b.max(lb))));
                }
            }
            return Ok(None);
        }
        // 索引: i 番目の子は、次の子の始まりの前まで
        for i in 0..n {
            if i + 1 < n && u32_at(e(i + 1), 0) as u64 <= lb {
                continue;
            }
            let child = self.ext_child(node, i)?;
            if let Some(x) = self.ext_next_data(&child, lb)? {
                return Ok(Some(x));
            }
        }
        Ok(None)
    }

    /// 節 node の i 番目の子 (深さとキーを確かめて)
    // [lockless]
    fn ext_child(&self, node: &[u8], i: usize) -> Result<Vec<u8>, i64> {
        let e = &node[12 + i * 12..24 + i * 12];
        let (b, depth) = (ExtFs::ext_index_child(e), u16_at(node, 6));
        if depth == 0 || !self.valid(b, 1) {
            return Err(self.broken());
        }
        let d = self.read_block(b)?;
        self.ext_head(&d, Some(depth - 1), Some(u32_at(e, 0)))?;
        Ok(d)
    }

    // [lockless]
    fn ext_init_root(r: &mut Raw) {
        let ib = r.iblock();
        ib.fill(0);
        put16(ib, 0, EXT_MAGIC);
        put16(ib, 4, 4);
        r.set_flags(r.flags() | EXTENTS_FL);
    }

    /// 葉 (node) で lb → pb (raw は長さ。未初期化なら EXT_INIT_MAX_LEN を足したもの) を、前の同じ種類の extent に
    /// つなげられるならつなげる (長さは初期化ずみ 32768、未初期化 32767 まで)
    // [lockless]
    fn leaf_merge(node: &mut [u8], lb: u32, pb: u64, raw: u32) -> bool {
        let split = |raw: u32| if raw > EXT_INIT_MAX_LEN { (raw - EXT_INIT_MAX_LEN, true) } else { (raw, false) };
        let (cnt, uninit) = split(raw);
        let max = if uninit { EXT_INIT_MAX_LEN - 1 } else { EXT_INIT_MAX_LEN };
        let n = u16_at(node, 2) as usize;
        for i in 0..n {
            let e = 12 + i * 12;
            let b = u32_at(node, e) as u64;
            let (len, u) = split(u16_at(node, e + 4) as u32);
            if u == uninit && len + cnt <= max && b + len as u64 == lb as u64 && ExtFs::ext_leaf_start(&node[e..e + 12]) + len as u64 == pb {
                put16(node, e + 4, (len + cnt + if uninit { EXT_INIT_MAX_LEN } else { 0 }) as u16);
                return true;
            }
        }
        false
    }

    /// 12 バイトの要素をキー (先頭の u32) の順に差し込む。入らなければ false
    // [lockless]
    fn node_put(node: &mut [u8], ent: &[u8; 12]) -> bool {
        let n = u16_at(node, 2) as usize;
        if n >= u16_at(node, 4) as usize {
            return false;
        }
        let key = u32_at(ent, 0);
        let at = (0..n).find(|&i| u32_at(node, 12 + i * 12) > key).unwrap_or(n);
        node.copy_within(12 + at * 12..12 + n * 12, 24 + at * 12);
        node[12 + at * 12..24 + at * 12].copy_from_slice(ent);
        put16(node, 2, (n + 1) as u16);
        true
    }

    /// raw_len は長さ (未初期化なら EXT_INIT_MAX_LEN を足したもの)
    // [lockless]
    fn leaf_ent(lb: u32, pb: u64, raw_len: u32) -> [u8; 12] {
        let mut e = [0u8; 12];
        put32(&mut e, 0, lb);
        put16(&mut e, 4, raw_len as u16);
        put16(&mut e, 6, (pb >> 32) as u16);
        put32(&mut e, 8, pb as u32);
        e
    }

    // [lockless]
    fn index_ent(key: u32, child: u64) -> [u8; 12] {
        let mut e = [0u8; 12];
        put32(&mut e, 0, key);
        put32(&mut e, 4, child as u32);
        put16(&mut e, 8, (child >> 32) as u16);
        e
    }

    /// 木に k 個の extent を、論理ブロック lb のところに足すとき、分かれて要る新しいノードの数 (多めに)。2 つめは、根から
    /// 葉までがいつもいちばん左か。根もあふれて深さが 5 になるなら EFBIG
    // [lockless]
    fn ext_need(&self, r: &Raw, lb: u64, k: usize) -> Result<(usize, bool), i64> {
        let mut rooms = Vec::new();
        let mut left = true;
        let mut node = r.0[40..100].to_vec();
        let depth = u16_at(&node, 6);
        loop {
            let n = self.ext_head(&node, None, None)?;
            self.ext_sorted(&node, n)?;
            rooms.push((u16_at(&node, 4) as usize).saturating_sub(n));
            if u16_at(&node, 6) == 0 {
                break;
            }
            let i = (0..n).rev().find(|&i| u32_at(&node, 12 + i * 12) as u64 <= lb).unwrap_or(0);
            left &= i == 0;
            node = self.ext_child(&node, i)?;
        }
        let (mut k, mut need) = (k, 0);
        for (level, room) in rooms.iter().enumerate().rev() {
            k = k.saturating_sub(*room);
            // 根は、分かれたら中身を新しいノードへ下ろす (ext_deepen)
            need += if level > 0 { k } else { 2 * (k > 0) as usize };
        }
        if k > 0 && depth >= 4 {
            return Err(-EFBIG);
        }
        Ok((need, left && depth > 0))
    }

    /// 新しいノードを n 個、先にとる (木を変えはじめてから ENOSPC になると、とちゅうの extent がなくなる)
    // [lockless]
    fn ext_spares(&self, ino: u32, n: usize) -> Result<Vec<u64>, i64> {
        let mut v = Vec::new();
        for _ in 0..n {
            match self.alloc_block(self.group_start(self.group_of(ino))) {
                Ok(b) => v.push(b),
                Err(e) => {
                    self.ext_unspare(v)?;
                    return Err(e);
                }
            }
        }
        Ok(v)
    }

    /// 使わなかった分を返す
    // [lockless]
    fn ext_unspare(&self, v: Vec<u64>) -> Result<(), i64> {
        v.into_iter().try_for_each(|b| self.free_block(b))
    }

    /// 新しい (空の) ノードブロック (spare: 先にとったもの)
    // [lockless]
    fn new_node(&self, ino: u32, r: &mut Raw, depth: u16, spare: &mut Vec<u64>) -> Result<(u64, Vec<u8>), i64> {
        let b = match spare.pop() {
            Some(b) => b,
            None => self.alloc_block(self.group_start(self.group_of(ino)))?,
        };
        self.add_blocks(r, (self.bsize / 512) as i64);
        let mut d = vec![0u8; self.bsize];
        put16(&mut d, 0, EXT_MAGIC);
        put16(&mut d, 4, ((self.bsize - 12) / 12 - if self.csum { 1 } else { 0 }) as u16);
        put16(&mut d, 6, depth);
        Ok((b, d))
    }

    // [lockless]
    fn write_node(&self, ino: u32, generation: u32, b: u64, node: &[u8]) -> Result<(), i64> {
        self.modify_block(b, |d| {
            d[..node.len()].copy_from_slice(node);
            self.set_extent_csum(ino, generation, d);
        })?;
        self.cache.borrow_mut().nodes.insert(b, (ino, generation));
        Ok(())
    }

    /// node に ent を入れる。あふれたら半分を新しいブロックへ分けて (キー, ブロック) を返す
    // [lockless]
    fn put_or_split(&self, ino: u32, r: &mut Raw, node: &mut [u8], ent: &[u8; 12], spare: &mut Vec<u64>) -> Result<Option<(u32, u64)>, i64> {
        if ExtFs::node_put(node, ent) {
            return Ok(None);
        }
        let n = u16_at(node, 2) as usize;
        let key = u32_at(ent, 0);
        // 後ろに足すだけなら今のノードはいっぱいのままにして、右に新しいノード
        let keep = if key > u32_at(node, 12 + (n - 1) * 12) { n } else { n / 2 };
        let (nb, mut right) = self.new_node(ino, r, u16_at(node, 6), spare)?;
        let moved = n - keep;
        right[12..12 + moved * 12].copy_from_slice(&node[12 + keep * 12..12 + n * 12]);
        put16(&mut right, 2, moved as u16);
        put16(node, 2, keep as u16);
        if moved == 0 || key >= u32_at(&right, 12) {
            ExtFs::node_put(&mut right, ent);
        } else {
            ExtFs::node_put(node, ent);
        }
        let split = u32_at(&right, 12);
        self.write_node(ino, r.gen_no(), nb, &right)?;
        Ok(Some((split, nb)))
    }

    /// node (深さ depth) の下に lb → pb (raw は長さ。未初期化なら EXT_INIT_MAX_LEN を足したもの。その範囲はまだ
    /// どこにもないこと) を入れる。node が分かれたら (キー, 新しいブロック)
    #[allow(clippy::too_many_arguments)]
    // [lockless]
    fn insert_rec(&self, ino: u32, r: &mut Raw, node: &mut [u8], lb: u32, pb: u64, raw: u32, spare: &mut Vec<u64>) -> Result<Option<(u32, u64)>, i64> {
        let n = self.ext_head(node, None, None)?;
        self.ext_sorted(node, n)?;
        if u16_at(node, 6) == 0 {
            if ExtFs::leaf_merge(node, lb, pb, raw) {
                return Ok(None);
            }
            return self.put_or_split(ino, r, node, &ExtFs::leaf_ent(lb, pb, raw), spare);
        }
        let i = (0..n).rev().find(|&i| u32_at(node, 12 + i * 12) <= lb).unwrap_or(0);
        let child = ExtFs::ext_index_child(&node[12 + i * 12..24 + i * 12]);
        let mut cnode = self.ext_child(node, i)?;
        if u32_at(node, 12 + i * 12) > lb {
            put32(node, 12 + i * 12, lb); // 一番左より前に入るので、キーを下げる
        }
        let split = self.insert_rec(ino, r, &mut cnode, lb, pb, raw, spare)?;
        self.write_node(ino, r.gen_no(), child, &cnode)?;
        match split {
            None => Ok(None),
            Some((key, b)) => self.put_or_split(ino, r, node, &ExtFs::index_ent(key, b), spare),
        }
    }

    /// lb → pb を extents に足す
    // [lockless]
    fn ext_insert(&self, ino: u32, r: &mut Raw, lb: u32, pb: u64) -> Result<(), i64> {
        self.ext_insert_run(ino, r, lb, pb, 1)
    }

    /// lb → pb から raw (長さ。未初期化なら EXT_INIT_MAX_LEN を足したもの) を extents に足す。根があふれたら中身を
    /// 新しいブロックへ下ろして 1 段深くする
    // [lockless]
    fn ext_insert_run(&self, ino: u32, r: &mut Raw, lb: u32, pb: u64, raw: u32) -> Result<(), i64> {
        // のばすだけなら、新しいノードはいらない (大きなロックなしの書きたし (fast_append) は、いつもここで終わる: ALLOC を持って
        // いないので、ブロックをとってはいけない)
        let root = &mut r.0[40..100];
        if u16_at(root, 6) == 0 {
            let n = self.ext_head(root, None, None)?;
            self.ext_sorted(root, n)?;
            if ExtFs::leaf_merge(root, lb, pb, raw) {
                return Ok(());
            }
        } else if self.ext_extend_leaf(ino, r, lb, pb, raw)? {
            return Ok(());
        }
        let need = self.ext_need(r, lb as u64, 1)?.0;
        let mut spare = self.ext_spares(ino, need)?;
        let done = self.ext_insert_with(ino, r, lb, pb, raw, &mut spare);
        self.ext_unspare(spare)?;
        done
    }

    /// ext_insert_run の、新しいノードを先にとったあと
    // [lockless]
    fn ext_insert_with(&self, ino: u32, r: &mut Raw, lb: u32, pb: u64, raw: u32, spare: &mut Vec<u64>) -> Result<(), i64> {
        let mut root = r.0[40..100].to_vec();
        let split = self.insert_rec(ino, r, &mut root, lb, pb, raw, spare)?;
        if let Some((key, b)) = split {
            let depth = u16_at(&root, 6);
            if depth >= 4 {
                return Err(-EFBIG);
            }
            self.ext_deepen(ino, r, &mut root, spare)?;
            ExtFs::node_put(&mut root, &ExtFs::index_ent(key, b));
        }
        r.0[40..100].copy_from_slice(&root);
        Ok(())
    }

    /// 根の中身を新しいブロックへ下ろして、1 段深くする
    // [lockless]
    fn ext_deepen(&self, ino: u32, r: &mut Raw, root: &mut [u8], spare: &mut Vec<u64>) -> Result<(), i64> {
        let depth = u16_at(root, 6);
        let (cb, mut child) = self.new_node(ino, r, depth, spare)?;
        let n = u16_at(root, 2) as usize;
        child[12..12 + n * 12].copy_from_slice(&root[12..12 + n * 12]);
        put16(&mut child, 2, n as u16);
        self.write_node(ino, r.gen_no(), cb, &child)?;
        root[12..].fill(0);
        put16(root, 2, 0);
        put16(root, 6, depth + 1);
        ExtFs::node_put(root, &ExtFs::index_ent(u32_at(&child, 12), cb));
        Ok(())
    }

    /// 木が 1 段より深く、lb → pb がとなりの extent をのばすだけ (書き足し) なら、その葉をキャッシュの上でその場で書き
    /// かえて true。チェックサムは写すときに (Cache::lazy_csum)。前は insert_rec が葉の 4 KiB を写して書きもどし、
    /// そのたびに crc32c を計算したので、葉のあるファイルの書き足しが 1 回 15 µs 長かった。索引のキーを変えるもの
    /// (いちばん左より前) や、のばせないものは false (ふつうの道で)
    // [lockless]
    fn ext_extend_leaf(&self, ino: u32, r: &Raw, lb: u32, pb: u64, raw: u32) -> Result<bool, i64> {
        let root = &r.0[40..100];
        if u16_at(root, 0) != EXT_MAGIC || u16_at(root, 6) == 0 {
            return Ok(false);
        }
        // insert_rec と同じく、キーが lb 以下のいちばん後ろの子へ
        let child = |node: &[u8], n: usize| -> Option<u64> {
            let i = (0..n).rev().find(|&i| u32_at(node, 12 + i * 12) <= lb)?;
            Some(ExtFs::ext_index_child(&node[12 + i * 12..24 + i * 12])).filter(|&c| self.valid(c, 1))
        };
        let depth = u16_at(root, 6);
        let Some(mut b) = child(root, self.ext_head(root, None, None)?) else { return Ok(false) };
        for k in 1..depth {
            match self.with_block(b, |d| self.ext_head(d, Some(depth - k), None).map(|n| child(d, n)))?? {
                Some(c) => b = c,
                None => return Ok(false),
            }
        }
        // leaf_merge は、のばせないときは何も変えない
        if !self.with_block(b, |d| self.ext_head(d, Some(0), None).map(|_| ExtFs::leaf_merge(d, lb, pb, raw)))?? {
            return Ok(false);
        }
        self.modify_block(b, |_| ())?;
        // チェックサムのない ext4 でも (set_extent_csum は何もしない): だれの葉かを書き出しが見る (Cache::nodes)
        self.mark(Mark::Lazy(b, ino, r.gen_no(), Later::Extent));
        Ok(true)
    }

    /// 葉/索引のノードを keep に合わせて切る。空になったら true。とちゅうでしくじったら (読めないブロック)、そこからあとは
    /// そのままで、node はそこまでに放したものを外した形: 呼ぶ側は、しくじっても node (と inode) を書く (放したブロックを
    /// 指したままだと、次にそのブロックを取ったファイルと、2 つで持つ)
    // [lockless]
    fn ext_trunc_node(&self, ino: u32, generation: u32, r: &mut Raw, node: &mut Vec<u8>, keep: u64) -> Result<bool, i64> {
        let n = self.ext_head(node, None, None)?;
        self.ext_sorted(node, n)?;
        let mut out = 0;
        let mut done = Ok(());
        for i in 0..n {
            let e = 12 + i * 12;
            let keep_ent = done.is_err()
                || match self.ext_trunc_ent(ino, generation, r, node, i, keep) {
                    Ok(k) => k,
                    Err(e) => {
                        done = Err(e);
                        true
                    }
                };
            if keep_ent {
                let cur: Vec<u8> = node[e..e + 12].to_vec();
                node[12 + out * 12..24 + out * 12].copy_from_slice(&cur);
                out += 1;
            }
        }
        put16(node, 2, out as u16);
        done.map(|_| out == 0)
    }

    /// ext_trunc_node の、i 番目の項。のこすなら true
    // [lockless]
    fn ext_trunc_ent(&self, ino: u32, generation: u32, r: &mut Raw, node: &mut [u8], i: usize, keep: u64) -> Result<bool, i64> {
        let e = 12 + i * 12;
        let per = (self.bsize / 512) as i64;
        if u16_at(node, 6) == 0 {
            let raw_len = u16_at(node, e + 4) as u32;
            let (len, uninit) = if raw_len > EXT_INIT_MAX_LEN { (raw_len - EXT_INIT_MAX_LEN, true) } else { (raw_len, false) };
            let start = ExtFs::ext_leaf_start(&node[e..e + 12]);
            let new_len = keep.saturating_sub(u32_at(node, e) as u64).min(len as u64) as u32;
            if new_len < len {
                self.free_blocks(start + new_len as u64, (len - new_len) as u64)?;
                self.add_blocks(r, -per * (len - new_len) as i64);
                put16(node, e + 4, (if uninit { new_len + EXT_INIT_MAX_LEN } else { new_len }) as u16);
            }
            return Ok(new_len > 0);
        }
        // i 番目の子は、次の子の始まりの前まで: みな keep より前なら、さわらない (前は、切りつめのたびに葉をみな読んで書いた)
        if i + 1 < u16_at(node, 2) as usize && u32_at(node, e + 12) as u64 <= keep {
            return Ok(true);
        }
        let child = ExtFs::ext_index_child(&node[e..e + 12]);
        let mut cnode = self.ext_child(node, i)?;
        let empty = self.ext_trunc_node(ino, generation, r, &mut cnode, keep).and_then(|empty| if empty { self.free_block(child).map(|_| true) } else { Ok(false) });
        if empty == Ok(true) {
            self.add_blocks(r, -per);
            return Ok(false);
        }
        self.write_node(ino, generation, child, &cnode)?;
        empty.map(|_| true)
    }

    /// 葉/索引のノード (node) から論理ブロック [from, to) を外す (free ならブロックも返す)。extent のまん中を外すと
    /// 2 つに分かれる: ノードに入りきらなければ、いちばん後ろの extent を again へ (論理ブロック, 物理ブロック, raw の
    /// 長さ) 出して、あとで入れなおす。索引のキーは子の最初に合わせる (e2fsck が見る)。空になったら true。
    /// とちゅうでしくじったら、ext_trunc_node と同じく、そこまでに外したものを外した形
    #[allow(clippy::too_many_arguments)]
    // [lockless]
    fn ext_remove_node(&self, ino: u32, generation: u32, r: &mut Raw, node: &mut [u8], from: u64, to: u64, free: bool, again: &mut Vec<(u32, u64, u32)>) -> Result<bool, i64> {
        let n = self.ext_head(node, None, None)?;
        self.ext_sorted(node, n)?;
        let max = u16_at(node, 4) as usize;
        let depth = u16_at(node, 6);
        let per = (self.bsize / 512) as i64;
        let mut out: Vec<[u8; 12]> = Vec::with_capacity(n + 1);
        let mut done = Ok(());
        for i in 0..n {
            let e: [u8; 12] = node[12 + i * 12..24 + i * 12].try_into().unwrap();
            let b = u32_at(&e, 0) as u64;
            if done.is_err() {
                out.push(e);
                continue;
            }
            if depth == 0 {
                let raw = u16_at(&e, 4) as u32;
                let (len, uninit) = if raw > EXT_INIT_MAX_LEN { (raw - EXT_INIT_MAX_LEN, true) } else { (raw, false) };
                let end = b + len as u64;
                if end <= from || b >= to {
                    out.push(e);
                    continue;
                }
                let start = ExtFs::ext_leaf_start(&e);
                let (cs, ce) = (b.max(from), end.min(to));
                if free {
                    done = self.free_blocks(start + (cs - b), ce - cs);
                    if done.is_err() {
                        out.push(e);
                        continue;
                    }
                    self.add_blocks(r, -per * (ce - cs) as i64);
                }
                let piece = |lb: u64, len: u64| {
                    let raw = len as u32 + if uninit { EXT_INIT_MAX_LEN } else { 0 };
                    ExtFs::leaf_ent(lb as u32, start + (lb - b), raw)
                };
                if cs > b {
                    out.push(piece(b, cs - b));
                }
                if ce < end {
                    out.push(piece(ce, end - ce));
                }
            } else {
                // i 番目の子は、次の子の始まりの前まで
                let next = if i + 1 < n { u32_at(node, 24 + i * 12) as u64 } else { u64::MAX };
                if next <= from || b >= to {
                    out.push(e);
                    continue;
                }
                let child = ExtFs::ext_index_child(&e);
                let mut cnode = match self.ext_child(node, i) {
                    Ok(c) => c,
                    Err(x) => {
                        done = Err(x);
                        out.push(e);
                        continue;
                    }
                };
                match self.ext_remove_node(ino, generation, r, &mut cnode, from, to, free, again).and_then(|empty| if empty { self.free_block(child).map(|_| true) } else { Ok(false) }) {
                    Ok(true) => self.add_blocks(r, -per),
                    x => {
                        done = x.map(|_| ()).and(self.write_node(ino, generation, child, &cnode));
                        let mut e = e;
                        if u16_at(&cnode, 2) > 0 {
                            put32(&mut e, 0, u32_at(&cnode, 12));
                        }
                        out.push(e);
                    }
                }
            }
        }
        while out.len() > max {
            let x = out.pop().unwrap();
            again.push((u32_at(&x, 0), ExtFs::ext_leaf_start(&x), u16_at(&x, 4) as u32));
        }
        node[12..12 + n.max(out.len()) * 12].fill(0);
        for (i, x) in out.iter().enumerate() {
            node[12 + i * 12..24 + i * 12].copy_from_slice(x);
        }
        put16(node, 2, out.len() as u16);
        done.map(|_| out.is_empty())
    }

    /// 論理ブロック [from, to) を extent の木から外す (free ならブロックも返す)
    fn ext_remove(&self, ino: u32, r: &mut Raw, from: u64, to: u64, free: bool) -> Result<(), i64> {
        // extent のまん中を外すと 1 つふえる
        let need = match self.ext_lookup(r, from)? {
            (p, n, _) if p != 0 && n > to - from => self.ext_need(r, from, 1)?.0,
            _ => 0,
        };
        let mut spare = self.ext_spares(ino, need)?;
        let done = self.ext_remove_with(ino, r, from, to, free, &mut spare);
        self.ext_unspare(spare)?;
        done
    }

    /// ext_remove の、新しいノードを先にとったあと
    #[allow(clippy::too_many_arguments)]
    // [lockless]
    fn ext_remove_with(&self, ino: u32, r: &mut Raw, from: u64, to: u64, free: bool, spare: &mut Vec<u64>) -> Result<(), i64> {
        let generation = r.gen_no();
        let mut root = r.0[40..100].to_vec();
        let mut again = vec![];
        let empty = self.ext_remove_node(ino, generation, r, &mut root, from, to, free, &mut again);
        r.0[40..100].copy_from_slice(&root);
        if empty == Ok(true) {
            ExtFs::ext_init_root(r);
        }
        for (lb, pb, raw) in again {
            self.ext_insert_with(ino, r, lb, pb, raw, spare)?;
        }
        empty.map(|_| ())
    }

    /// 未初期化のブロック lb (場所 pb) を初期化ずみにする (中身は 0): そこへ書くとき。Linux の
    /// ext4_ext_convert_to_initialized と同じく、未初期化の extent は前・このブロック・後ろに分かれる
    // [lockless]
    fn ext_convert(&self, ino: u32, r: &mut Raw, lb: u64, pb: u64) -> Result<(), i64> {
        // 外して入れるあいだにふえるのは 2 つまで。外すと葉のいちばん前のキーが上がって、前の葉に入ることも。その葉が空に
        // なって、いちばん左でもあれば、となりの葉に
        let depth = u16_at(&r.0, 46) as usize;
        let (mut need, left) = self.ext_need(r, lb, 2)?;
        if depth > 0 {
            need = need.max(if left { depth + 2 } else { self.ext_need(r, lb.saturating_sub(1), 2)?.0 });
        }
        let mut spare = self.ext_spares(ino, need)?;
        let done = self.ext_remove_with(ino, r, lb, lb + 1, false, &mut spare).and_then(|_| {
            if self.ext_extend_leaf(ino, r, lb as u32, pb, 1)? { Ok(()) } else { self.ext_insert_with(ino, r, lb as u32, pb, 1, &mut spare) }
        });
        self.ext_unspare(spare)?;
        done?;
        self.cache.borrow_mut().fresh.insert(pb);
        // ディスクの上の中身は古いもの: 0 にしてから書く (写しの穴のページがあればそれをこのブロックのページに)
        self.modify_data_block_adopt(pb, true, Some((ino, lb)), |d| d.fill(0))
    }

    /// 穴の lb から、つぎの extent (未初期化のものも) のはじめまでのブロックの数
    fn ext_hole(&self, r: &Raw, lb: u64) -> Result<u64, i64> {
        let (mut node, mut next) = (r.0[40..100].to_vec(), 1u64 << 32);
        loop {
            let n = self.ext_head(&node, None, None)?;
            let key = |i: usize| u32_at(&node, 12 + i * 12) as u64;
            let i = (0..n).find(|&i| key(i) > lb).inspect(|&i| next = next.min(key(i))).unwrap_or(n);
            if u16_at(&node, 6) == 0 || i == 0 {
                return Ok(next.saturating_sub(lb).max(1));
            }
            node = self.ext_child(&node, i - 1)?;
        }
    }

    /// 未初期化の extent にするブロックを、goal のそばに、つづいて most こまで (さがすのは want こつづいた空き): (はじめ, 数)。キャッシュにページは作らない (書くまで
    /// だれも中身を見ない。書くときに ext_convert が 0 のページを作る)。前は 1 つごとに 0 のページを作って書き出す印をつけたので、
    /// メモリより大きい fallocate 1 回で機械が落ちた
    fn alloc_unwritten(&self, goal: u64, want: u32, most: u32) -> Result<(u64, u32), i64> {
        // (spare が 0 なら、alloc_data が ENOSPC にする)
        let most = most.min(self.spare().clamp(1, u32::MAX as u64) as u32);
        let (b, k) = match self.find_run(goal, want.min(most), most)?.filter(|_| self.spare() > 0) {
            Some((g, bit, len)) => {
                // (free_run は want まで数える)
                let k = if len < want { len } else { self.free_after(g, bit, most) }.clamp(1, most);
                (self.take_bits(g, bit, k)?, k)
            }
            // つづいた空きがない (ほとんどいっぱい): 1 つずつ
            None => (self.alloc_data(goal, 1)?, 1),
        };
        let mut c = self.cache.borrow_mut();
        // (前の持ち主の中身と、alloc_block の 0 のページ)
        c.forget_blocks(b, b + k as u64);
        c.fresh.remove_range(b, b + k as u64, |_, _| ());
        Ok((b, k))
    }

    /// 論理ブロック [from, to) の穴に、未初期化のブロックをとる (fallocate。Linux の EXT4_GET_BLOCKS_CREATE_UNWRIT_EXT:
    /// 0 として読み、SEEK_DATA では穴。書くときに初期化ずみになる)。もうあるものはそのまま。とれなくなったら
    /// ENOSPC (とった分は残す。Linux と同じ)。答えは、どこまでしたか: 長くかかるなら、とちゅうまで (HOLD_NS)
    fn ext_prealloc(&self, ino: u32, r: &mut Raw, from: u64, to: u64) -> Result<u64, i64> {
        let per = (self.bsize / 512) as i64;
        // まだ木に入れていない、つながったもの (論理, 物理, 数)
        let mut run: Option<(u64, u64, u32)> = None;
        let flush = |r: &mut Raw, run: &mut Option<(u64, u64, u32)>| -> Result<(), i64> {
            match run.take() {
                Some((l, b, k)) => {
                    let done = self.ext_insert_run(ino, r, l as u32, b, k + EXT_INIT_MAX_LEN);
                    if done.is_err() {
                        // 木に入れられなかった分は返す
                        self.free_blocks(b, k as u64)?;
                        self.add_blocks(r, -per * k as i64);
                    }
                    done
                }
                None => Ok(()),
            }
        };
        let (mut lb, mut want) = (from, RUN_MAX as u32);
        let until = crate::timer::uptime_ns() + HOLD_NS;
        while lb < to && (lb == from || crate::timer::uptime_ns() < until) {
            let (p, n, _) = self.ext_lookup(r, lb)?;
            if p != 0 {
                flush(r, &mut run)?;
                lb += n;
                continue;
            }
            // つづけてとると、ディスクの上でもつながりやすい
            let goal = match run {
                Some((_, b, k)) => b + k as u64,
                None => match lb.checked_sub(1).map(|l| self.ext_lookup(r, l)) {
                    Some(Ok((p, _, _))) if p != 0 => p + 1,
                    _ => self.group_start(self.group_of(ino)),
                },
            };
            let hole = self.ext_hole(r, lb)?;
            let most = (to - lb).min(hole).min(RUN_MAX).min(self.quota_left(r)) as u32;
            if most == 0 {
                flush(r, &mut run)?;
                return Err(-crate::quota::EDQUOT);
            }
            let (b, k) = match self.alloc_unwritten(goal, want, most) {
                Ok(b) => b,
                Err(e) => {
                    flush(r, &mut run)?;
                    return Err(e);
                }
            };
            // すきまだらけのディスクで、長い空きを毎回さがし回らない: いま見つかった長さのものを、つづけて (次の回に、また長いものから)
            if k < want.min(most) {
                want = k;
            }
            self.add_blocks(r, per * k as i64);
            match &mut run {
                Some((_, rb, n)) if *rb + *n as u64 == b && *n + k < EXT_INIT_MAX_LEN => *n += k,
                _ => {
                    flush(r, &mut run)?;
                    run = Some((lb, b, k));
                }
            }
            lb += k as u64;
        }
        flush(r, &mut run)?;
        Ok(lb.min(to))
    }

    /// ファイル (extent のもの) の [from, to) バイトを 0 にする (fallocate の PUNCH_HOLE と ZERO_RANGE): まるごと入る
    /// ブロックは外して穴に、はしのブロックは、あれば中の分を 0 に (Linux の ext4_zero_partial_blocks)
    fn punch(&self, ino: u32, r: &mut Raw, from: u64, to: u64) -> Result<(), i64> {
        if from >= to {
            return Ok(());
        }
        let bs = self.bsize as u64;
        if self.bsize != PGSIZE {
            crate::vm::own_zeroed((self.fs, ino as u64), from as usize, to as usize);
        }
        let zero = |r: &mut Raw, lb: u64, a: u64, b: u64| -> Result<(), i64> {
            let p = self.map(ino, r, lb, false)?;
            if p != 0 {
                self.modify_data_block(p, |d| d[a as usize..b as usize].fill(0))?;
                self.cache.borrow_mut().must.insert(p);
            }
            Ok(())
        };
        if from / bs == (to - 1) / bs && (from % bs != 0 || to % bs != 0) {
            zero(r, from / bs, from % bs, (to - 1) % bs + 1)?;
        } else {
            if from % bs != 0 {
                zero(r, from / bs, from % bs, bs)?;
            }
            if to % bs != 0 {
                zero(r, to / bs, 0, to % bs)?;
            }
        }
        let (first, last) = (from.div_ceil(bs), to / bs);
        if first >= last {
            Ok(())
        } else if r.flags() & EXTENTS_FL == 0 {
            self.table_remove(r, first, last)
        } else {
            self.ext_remove(ino, r, first, last, true)
        }
    }

    // [lockless]
    fn ext_truncate(&self, ino: u32, r: &mut Raw, keep: u64) -> Result<(), i64> {
        let generation = r.gen_no();
        let mut root = r.0[40..100].to_vec();
        let empty = self.ext_trunc_node(ino, generation, r, &mut root, keep);
        r.0[40..100].copy_from_slice(&root);
        if empty? {
            ExtFs::ext_init_root(r);
        }
        Ok(())
    }

    // ---- 中身の読み書き ----

    fn read_data(&self, ino: u32, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        self.read_data_raw(ino, self.read_inode(ino)?, off, buf, &crate::vfs::FaultRa { want: 1, ..crate::vfs::FaultRa::NONE })
    }

    /// 読んである inode (r) で
    fn read_data_raw(&self, ino: u32, mut r: Raw, off: usize, buf: &mut [u8], ra: &crate::vfs::FaultRa) -> Result<usize, i64> {
        if r.flags() & INLINE_DATA_FL != 0 {
            return Err(-EIO);
        }
        let size = r.size() as usize;
        let len = buf.len().min(size.saturating_sub(off));
        let mut done = 0;
        let extents = r.flags() & EXTENTS_FL != 0;
        let dontcache = crate::proc::dontcache_on();
        // いまの extent (ファイルのブロック fb から n 個が、ディスクの pb から並んでいる)。ブロックごとに木を引かない
        let mut run: (u64, u64, u64) = (0, 0, 0);
        while done < len {
            let pos = off + done;
            let (fb, bo) = ((pos / self.bsize) as u64, pos % self.bsize);
            let n = (self.bsize - bo).min(len - done);
            if !(fb >= run.0 && fb < run.0 + run.2) {
                let next = if extents {
                    self.ext_run(&r, fb).map(|(p, k)| (fb, p, if p == 0 { 1 } else { k }))
                } else {
                    self.map(ino, &mut r, fb, false).map(|p| (fb, p, 1))
                };
                run = match next {
                    Ok(x) => x,
                    // noio でメタデータがキャッシュになかった: ここまでの分 (なければ EAGAIN)
                    Err(e) if e == -NOIO_EAGAIN && done > 0 => return Ok(done),
                    Err(e) => return Err(e),
                };
            }
            let b = if run.1 == 0 { 0 } else { run.1 + (fb - run.0) };
            if b == 0 {
                // 穴 (と未初期化のブロック): ディスクを読まない区間 (RWF_NOWAIT) なら、Linux と同じくキャッシュにないので
                // ここまで (なければ EAGAIN)。写しの表の 0 のページで読めるものは、その前に vm::file_page が読んでいる
                if crate::proc::noio_on() {
                    return if done > 0 { Ok(done) } else { Err(-NOIO_EAGAIN) };
                }
                buf[done..done + n].fill(0);
            } else {
                let mut fresh = 0;
                if !self.cached(b) {
                    // ディスクを読まない区間 (RWF_NOWAIT): ここまでの分 (なければ EAGAIN)
                    if crate::proc::noio_on() {
                        return if done > 0 { Ok(done) } else { Err(-NOIO_EAGAIN) };
                    }
                    let want = if ra.want == 0 { 0 } else { ra.want.max((len - done).div_ceil(PGSIZE)) };
                    let (start, end) = self.window(ino, &mut r, fb, &crate::vfs::FaultRa { want, ..*ra });
                    if start < fb {
                        let g0 = self.wgen.get();
                        self.read_around(ino, &mut r, (start, fb));
                        if self.wgen.get() != g0 {
                            return Err(-crate::vfs::ERETRY);
                        }
                    }
                    // ディスクの上でつながっている後ろのブロックも 1 回で読む
                    let mut k = 1;
                    while fb + (k as u64) < end && self.map(ino, &mut r, fb + k as u64, false)? == b + k as u64 && !self.cached(b + k as u64) {
                        k += 1;
                    }
                    fresh = self.read_ahead(b, k)? as u64;
                }
                self.with_block(b, |d| buf[done..done + n].copy_from_slice(&d[bo..bo + n]))?;
                // RWF_DONTCACHE: いま読んだブロックはキャッシュに残さない (前からあったものは残る: Linux の dropbehind)
                if dontcache && fresh > 0 {
                    let mut c = self.cache.borrow_mut();
                    for j in 0..fresh {
                        if !c.busy(b + j) && c.map.get(&(b + j)).is_some_and(|&p| kalloc::refs(p) <= 1) {
                            c.forget(b + j);
                        }
                    }
                }
            }
            done += n;
        }
        Ok(len)
    }

    /// pages があれば、書いたブロックの (ファイルのブロックの番号, ブロック, ページ) を入れる (参照をひとつ足して:
    /// ページキャッシュに入れる。vm::file_written)
    // [lockless]
    fn write_data(&self, ino: u32, r: &mut Raw, off: usize, buf: &[u8], mut pages: Option<&mut Vec<(u64, u64, *mut u8)>>) -> Result<usize, i64> {
        let mut done = 0;
        // 終わりの先から書く: 終わりとのあいだ (終わりのブロックの中) を 0 に (写しで書いたものがあれば消える)
        if off > r.size() as usize && !buf.is_empty() {
            self.zero_gap(ino, r, r.size() as usize, off);
        }
        while done < buf.len() {
            let pos = off + done;
            let (fb, bo) = ((pos / self.bsize) as u64, pos % self.bsize);
            let n = (self.bsize - bo).min(buf.len() - done);
            // まだないブロック (これから作る) か、まるごと書きかえるなら、ディスクから読まない
            let fresh = (bo == 0 && n == self.bsize) || self.map(ino, r, fb, false)? == 0;
            let b = match self.map(ino, r, fb, true) {
                Ok(b) => b,
                Err(e) if done > 0 => {
                    let _ = e;
                    break;
                }
                Err(e) => return Err(e),
            };
            let p = self.modify_data_block_adopt(b, fresh, Some((ino, fb)), |d| {
                d[bo..bo + n].copy_from_slice(&buf[done..done + n]);
                d.as_mut_ptr()
            })?;
            if let Some(v) = pages.as_deref_mut() {
                kalloc::get(p);
                v.push((fb, b, p));
            }
            done += n;
        }
        if self.bsize != PGSIZE {
            // lockless-ok: 大きなロックなしの書きたしは、ブロックが 1 ページのものだけ
            crate::vm::own_wrote((self.fs, ino as u64), off, &buf[..done]);
        }
        if (off + done) as u64 > r.size() {
            self.late_grow(ino, r.size());
            r.set_size((off + done) as u64);
        }
        r.touch();
        Ok(done)
    }

    // ---- ディレクトリ ----

    /// (ブロック番号, ブロック内の位置, inode, rec_len, name, filetype) を順に。末尾の偽エントリは除く
    fn dir_entries(&self, ino: u32) -> Result<Vec<(u64, usize, u32, usize, String, u8)>, i64> {
        let mut r = self.read_inode(ino)?;
        let nblocks = r.size().div_ceil(self.bsize as u64).min(self.blocks);
        let mut out = vec![];
        for fb in 0..nblocks {
            let b = self.map(ino, &mut r, fb, false)?;
            // 穴は飛ばす。持っているブロックより先まで続くなら、大きさがこわれている (Linux の ext4_readdir)
            if b == 0 {
                if fb * self.bsize as u64 > r.blocks512(self.bsize) * 512 {
                    break;
                }
                continue;
            }
            self.with_block(b, |d| {
                let mut o = 0;
                while o + 8 <= self.bsize {
                    let Some((i, rl, nl, ft)) = dirent(d, o, self.bsize, self.inodes) else {
                    self.broken();
                    break;
                };
                    let tail = i == 0 && rl == DIR_TAIL && nl == 0 && ft == DIR_TAIL_FT && o + rl == self.bsize;
                    if !tail {
                        let name = String::from_utf8_lossy(&d[o + 8..o + 8 + nl.min(rl - 8)]).to_string();
                        out.push((b, o, i, rl, name, ft));
                    }
                    o += rl;
                }
            })?;
        }
        Ok(out)
    }

    /// dir (その inode r) の項目を順に (末尾の偽エントリは除く) f(ブロック番号, ブロック, 位置, 同じブロックの前の項目の
    /// 位置) に。f が Some を返したらそこで終わる。dir_entries とちがい、名前の文字列を作らない (作る・消すたびに引く)
    // [lockless]
    fn scan_dir<T>(&self, ino: u32, mut r: Raw, mut f: impl FnMut(u64, &[u8], usize, Option<usize>) -> Option<T>) -> Result<Option<T>, i64> {
        let nblocks = r.size().div_ceil(self.bsize as u64);
        for fb in 0..nblocks {
            let b = self.map(ino, &mut r, fb, false)?;
            // 穴はこわれている (Linux の ext4_read_dirblock の "Directory hole found")
            if b == 0 {
                return Err(self.broken());
            }
            let hit = self.with_block(b, |d| -> Result<Option<T>, i64> {
                let (mut o, mut prev) = (0, None);
                while o + 8 <= self.bsize {
                    // こわれた項目の先に、同じ名前があるかもしれない: ないことにして足さない (Linux の ext4_find_dest_de)
                    let (i, rl, nl, ft) = dirent(d, o, self.bsize, self.inodes).ok_or_else(|| self.broken())?;
                    let tail = i == 0 && rl == DIR_TAIL && nl == 0 && ft == DIR_TAIL_FT && o + rl == self.bsize;
                    if !tail && let Some(t) = f(b, d, o, prev) {
                        return Ok(Some(t));
                    }
                    prev = Some(o);
                    o += rl;
                }
                Ok(None)
            })??;
            if hit.is_some() {
                return Ok(hit);
            }
        }
        Ok(None)
    }

    /// ディレクトリの項目の種類 (ft) から mode の種類。書かれていなければ inode を読む
    // [lockless]
    fn mode_of_ft(&self, ino: u32, ft: u8) -> u32 {
        match ft {
            1 => S_IFREG,
            2 => S_IFDIR,
            3 => S_IFCHR,
            5 => S_IFIFO,
            6 => S_IFSOCK,
            7 => S_IFLNK,
            _ => self.read_inode(ino).map_or(0, |r| r.mode()),
        }
    }

    /// dir の名前のキャッシュを捨てる
    // [lockless]
    fn forget_names(&self, dir: u32) {
        let mut n = self.names.borrow_mut();
        self.names_gen.inc();
        n.forget(dir);
    }

    /// dir の name を消したか、ほかの inode を指すようにした (ブロックを書きかえたあとに。しくじっても): その名前だけ
    /// 捨てる (前はディレクトリのブロックを書きかえるたびに、そのディレクトリの分をみな捨てていた: 作ったり消したりする
    /// たびに、ほかの名前の引きが索引か全部のブロックをなめなおした。Linux の dcache も名前ごと)。探している途中のもの
    /// (find) が古い答えを入れないように、版を進めるのは借りているあいだに
    // [lockless]
    fn name_gone(&self, dir: u32, name: &str) {
        let mut n = self.names.borrow_mut();
        self.names_gen.inc();
        n.remove(dir, name);
    }

    fn find(&self, dir: u32, name: &str) -> Result<u32, i64> {
        if let Some(ino) = self.names.borrow().get(dir, name) {
            return Ok(ino);
        }
        let generation = self.names_gen.get();
        let ino = self.find_uncached(dir, name)?;
        let mut n = self.names.borrow_mut();
        if self.names_gen.get() == generation {
            n.insert(dir, String::from(name), ino);
        }
        Ok(ino)
    }

    /// 名前で見つけた inode の番号を確かめる (Linux の ext4_lookup の "bad inode number")
    fn named(&self, ino: u32) -> Result<u32, i64> {
        if self.valid_ino(ino) { Ok(ino) } else { Err(self.broken()) }
    }

    fn find_uncached(&self, dir: u32, name: &str) -> Result<u32, i64> {
        // 索引があれば 1 つの葉だけ (決められなければ全部)
        let mut r = self.read_inode(dir)?;
        if r.flags() & INDEX_FL != 0 && name != "." && name != ".." {
            match self.dx_find(dir, name) {
                Ok(Some(ino)) => return self.named(ino),
                Ok(None) => return Err(-ENOENT),
                Err(_) => {}
            }
        }
        // 索引がない: ブロックを順に、その場でくらべる (名前の文字列は作らない)
        let nblocks = r.size().div_ceil(self.bsize as u64);
        for fb in 0..nblocks {
            let b = self.map(dir, &mut r, fb, false)?;
            if b == 0 {
                return Err(self.broken());
            }
            if let Some(ino) = self.block_find(b, name.as_bytes())? {
                return self.named(ino);
            }
        }
        Err(-ENOENT)
    }

    /// ディレクトリのブロック b の中の name の inode
    // [lockless]
    pub(super) fn block_find(&self, b: u64, name: &[u8]) -> Result<Option<u32>, i64> {
        self.with_block(b, |d| {
            let mut o = 0;
            while o + 8 <= self.bsize {
                let Some((i, rl, nl, _)) = dirent(d, o, self.bsize, self.inodes) else {
                    self.broken();
                    break;
                };
                if i != 0 && nl == name.len() && nl <= rl - 8 && &d[o + 8..o + 8 + nl] == name {
                    return Some(i);
                }
                o += rl;
            }
            None
        })
    }

    /// ディレクトリのブロックを書きかえる。チェックサムは写すときに (settle_csum)
    // [lockless]
    fn modify_dir_block(&self, dir: u32, generation: u32, b: u64, f: impl FnOnce(&mut [u8])) -> Result<(), i64> {
        self.modify_block(b, f)?;
        if self.csum {
            self.mark(Mark::Lazy(b, dir, generation, Later::Dir));
        }
        Ok(())
    }

    fn dir_writable(&self, dir: u32) -> Result<Raw, i64> {
        self.check_rw()?;
        self.read_inode(dir)
    }

    /// 空のディレクトリブロック (metadata_csum なら末尾に偽エントリ)
    // [lockless]
    fn init_dir_block(&self, d: &mut [u8]) {
        d.fill(0);
        let end = if self.csum { self.bsize - DIR_TAIL } else { self.bsize };
        put16(d, 4, end as u16);
        if self.csum {
            let t = self.bsize - DIR_TAIL;
            put16(d, t + 4, DIR_TAIL as u16);
            d[t + 7] = DIR_TAIL_FT;
        }
    }

    fn add_entry(&self, dir: u32, name: &str, ino: u32, mode: u32) -> Result<(), i64> {
        if name.len() > 255 {
            return Err(-ENAMETOOLONG);
        }
        let r = self.dir_writable(dir)?;
        // 消したディレクトリ (開いたまま rmdir されたもの) には作れない (Linux の IS_DEADDIR)
        if r.links() == 0 {
            return Err(-ENOENT);
        }
        self.add_entry_in(dir, r, name, ino, mode, None)
    }

    /// 作るところ (create_node) が、名前を足す前に 1 度だけなめる (Linux の ext4_add_entry がすき間を探すのと同じ 1 回):
    /// name がもうあれば EEXIST、なければ入るすき間 (ブロック, 位置, rec_len, 使っている長さ)。入るところがなければ None
    /// (add_entry_in がブロックを足す)。索引つきなら dx_find で確かめるだけ (すき間は dx_add_entry が葉で探す)
    // [lockless]
    fn new_slot(&self, dir: u32, r: &Raw, name: &str) -> Result<Option<Slot>, i64> {
        // 索引つきなら、ハッシュの入る葉のすき間 (なければ None: add_entry_in が葉を分ける)
        if r.flags() & INDEX_FL != 0 {
            match self.dx_new_slot(dir, name) {
                Err(e) if e == -NOIO_EAGAIN => {}
                res => return res,
            }
            return if self.find(dir, name).is_ok() { Err(-EEXIST) } else { Ok(None) };
        }
        let need = rec_len_for(name.len());
        let mut fit = None;
        // lockless-ok: r は inode のバイトの写し (Rc ではない)
        let dup = self.scan_dir(dir, r.clone(), |b, d, o, _| {
            let (i, rl, nl) = (u32_at(d, o), u16_at(d, o + 4) as usize, d[o + 6] as usize);
            if i != 0 && nl <= rl - 8 && &d[o + 8..o + 8 + nl] == name.as_bytes() {
                return Some(());
            }
            let used = if i == 0 { 0 } else { rec_len_for(nl.min(rl - 8)) };
            if fit.is_none() && rl >= used + need {
                fit = Some((b, o, rl, used));
            }
            None
        })?;
        if dup.is_some() { Err(-EEXIST) } else { Ok(fit) }
    }

    /// dir (inode r) に name を足す。slot は new_slot で見つけたすき間 (Some(None) はすき間がない)。None ならここで探す
    // [lockless]
    fn add_entry_in(&self, dir: u32, mut r: Raw, name: &str, ino: u32, mode: u32, slot: Option<Option<Slot>>) -> Result<(), i64> {
        if name.len() > 255 {
            return Err(-ENAMETOOLONG);
        }
        // 索引つきで、葉のすき間 (new_slot) がなければ dx_add_entry (葉を分ける)。あれば下で、索引のないものと同じに
        if r.flags() & INDEX_FL != 0 && !matches!(slot, Some(Some(_))) {
            self.dx_add_entry(dir, &mut r, name, ino, mode)?;
            return self.dir_changed(dir);
        }
        let generation = r.gen_no();
        let need = rec_len_for(name.len());
        let write_entry = |d: &mut [u8], o: usize, rl: usize| {
            put32(d, o, ino);
            put16(d, o + 4, rl as u16);
            d[o + 6] = name.len() as u8;
            d[o + 7] = self.file_type(mode);
            d[o + 8..o + 8 + name.len()].copy_from_slice(name.as_bytes());
        };
        // 既存のすき間を探す
        let fit = match slot {
            Some(s) => s,
            // lockless-ok: r は inode のバイトの写し (Rc ではない)
            None => self.scan_dir(dir, r.clone(), |b, d, o, _| {
                let (i, rl, nl) = (u32_at(d, o), u16_at(d, o + 4) as usize, d[o + 6] as usize);
                let used = if i == 0 { 0 } else { rec_len_for(nl.min(rl - 8)) };
                (rl >= used + need).then_some((b, o, rl, used))
            })?,
        };
        if let Some((b, o, rl, used)) = fit {
            self.modify_dir_block(dir, generation, b, |d| {
                if used == 0 {
                    write_entry(d, o, rl);
                } else {
                    put16(d, o + 4, used as u16);
                    write_entry(d, o + used, rl - used);
                }
            })?;
            r.touch();
            return self.write_inode(dir, &r);
        }
        // 1 ブロックに入りきらなくなったら索引つきに
        if self.make_indexed(dir, &mut r)? {
            self.dx_add_entry(dir, &mut r, name, ino, mode)?;
            return self.dir_changed(dir);
        }
        // 新しいブロックを足す
        let fb = r.size() / self.bsize as u64;
        let b = self.map(dir, &mut r, fb, true)?;
        let end = if self.csum { self.bsize - DIR_TAIL } else { self.bsize };
        self.modify_dir_block(dir, generation, b, |d| {
            self.init_dir_block(d);
            write_entry(d, 0, end);
        })?;
        r.set_size(r.size() + self.bsize as u64);
        r.touch();
        self.write_inode(dir, &r)
    }

    /// 項目 name を、ino (種類 mode) を指すように書きかえる。名前もハッシュも変わらないので、その場で
    /// (RENAME_EXCHANGE。set_dotdot と同じ)
    fn set_entry(&self, dir: u32, name: &str, ino: u32, mode: u32) -> Result<(), i64> {
        let r = self.dir_writable(dir)?;
        let generation = r.gen_no();
        let (b, o) = self.entry_loc(dir, &r, name)?.ok_or(-ENOENT)?;
        let done = self.modify_dir_block(dir, generation, b, |d| {
            put32(d, o, ino);
            d[o + 7] = self.file_type(mode);
        });
        self.name_gone(dir, name);
        done?;
        self.dir_changed(dir)
    }

    fn remove_entry(&self, dir: u32, name: &str) -> Result<(), i64> {
        let r = self.dir_writable(dir)?;
        if r.flags() & INDEX_FL != 0 {
            let res = self.dx_remove(dir, r.gen_no(), name);
            match res {
                Err(e) if e == -11 => {}
                res => {
                    self.name_gone(dir, name);
                    return res.and_then(|_| self.dir_changed(dir));
                }
            }
        }
        let (_, at) = self.entry_at(dir, &r, name)?.ok_or(-ENOENT)?;
        self.remove_at(dir, r, at, name)
    }

    /// dir (inode r) の name の項目の場所 (ブロック, 位置)。索引つきなら葉を 1 つだけ、なければ見つけたところまでなめる
    /// (前の set_entry は、ディレクトリの項目をみな名前の文字列にして並べてから探していた)
    fn entry_loc(&self, dir: u32, r: &Raw, name: &str) -> Result<Option<(u64, usize)>, i64> {
        Ok(self.entry_at(dir, r, name)?.map(|(_, (b, o, _, _))| (b, o)))
    }

    /// ディレクトリ dir (inode r) の name の項目: (inode, 場所)。消すところ (unlink_node、fast_unlink) は、これで引いて
    /// remove_at で消す (前は引くのと消すので 2 度なめていた)。索引つきなら葉を 1 つだけ (決められなければ全部)
    // [lockless]
    fn entry_at(&self, dir: u32, r: &Raw, name: &str) -> Result<Option<(u32, Entry)>, i64> {
        if r.flags() & INDEX_FL != 0 && name != "." && name != ".." {
            match self.dx_entry_at(dir, name) {
                Err(e) if e == -NOIO_EAGAIN => {}
                Ok(Some((i, _))) if !self.valid_ino(i) => return Err(self.broken()),
                res => return res,
            }
        }
        // lockless-ok: r は inode のバイトの写し (Rc ではない)
        let hit = self.scan_dir(dir, r.clone(), |b, d, o, prev| {
            let (i, rl, nl) = (u32_at(d, o), u16_at(d, o + 4) as usize, d[o + 6] as usize);
            (i != 0 && nl <= rl - 8 && &d[o + 8..o + 8 + nl] == name.as_bytes()).then(|| (i, (b, o, rl, prev.map(|p| (p, u16_at(d, p + 4) as usize)))))
        })?;
        match hit {
            Some((i, _)) if !self.valid_ino(i) => Err(self.broken()),
            hit => Ok(hit),
        }
    }

    /// entry_at で見つけた項目 (name) を消す (前のものがあれば吸収させる)
    // [lockless]
    fn remove_at(&self, dir: u32, mut r: Raw, (b, o, rl, prev): Entry, name: &str) -> Result<(), i64> {
        let done = self.modify_dir_block(dir, r.gen_no(), b, |d| match prev {
            // 前のものに吸収させる
            Some((p, prl)) => put16(d, p + 4, (prl + rl) as u16),
            None => put32(d, o, 0),
        });
        self.name_gone(dir, name);
        done?;
        r.touch();
        self.write_inode(dir, &r)
    }

    /// 中身が変わったので時刻を進める
    // [lockless]
    fn dir_changed(&self, dir: u32) -> Result<(), i64> {
        let mut r = self.read_inode(dir)?;
        r.touch();
        self.write_inode(dir, &r)
    }

    fn set_dotdot(&self, dir: u32, parent: u32) -> Result<(), i64> {
        let r = self.read_inode(dir)?;
        // .. ははじめのブロックに (前は、中の名前をみな読んでいた: たくさん入ったディレクトリの mv が、そのぶん長くロックを持った)
        let (_, (b, o, ..)) = self.entry_at(dir, &r, "..")?.ok_or_else(|| self.broken())?;
        let done = self.modify_dir_block(dir, r.gen_no(), b, |d| put32(d, o, parent));
        self.name_gone(dir, "..");
        done
    }

    /// リンクの数を 1 つ足すか引く。ディレクトリの数は、索引つきで LINK_MAX をこえたら 1 (数えられない) にして、そのままに (Linux の
    /// ext4_inc_count と ext4_dec_count)
    fn add_links(&self, ino: u32, delta: i32) -> Result<Raw, i64> {
        let mut r = self.read_inode(ino)?;
        let mut n = r.links() as i32 + delta;
        if r.mode() & S_IFMT == S_IFDIR {
            if delta < 0 && r.links() <= 2 {
                n = r.links() as i32;
            } else if delta > 0 && r.flags() & INDEX_FL != 0 && (n > LINK_MAX as i32 || n == 2) {
                n = 1;
            }
        }
        r.set_links(n.max(0) as u16);
        r.set_time(CTIME, now_ns());
        self.write_inode(ino, &r)?;
        Ok(r)
    }

    /// inode r を、ディレクトリ dir に入れてよいか (Linux の ext4_rename と ext4_link: PROJINHERIT のディレクトリには、同じ project のものだけ)
    fn same_project(&self, dir: u32, r: &Raw) -> Result<(), i64> {
        const EXDEV: i64 = 18;
        if self.read_inode(dir)?.heir().is_some_and(|p| p != r.projid()) { Err(-EXDEV) } else { Ok(()) }
    }

    /// ディレクトリ (inode r) に、もうディレクトリを作れないか (Linux の EXT4_DIR_LINK_MAX: dir_nlink の印があって索引つきなら、
    /// いくつでも)
    fn dir_full(&self, r: &Raw) -> bool {
        r.links() >= LINK_MAX && !(self.dir_nlink && r.flags() & INDEX_FL != 0)
    }

    /// リンクが 0 になった inode を片付ける
    // [lockless]
    fn release(&self, ino: u32, r: &mut Raw) -> Result<(), i64> {
        // こわれた名前が指していた、消してはいけないもの
        if ino == ROOT_INO || !self.valid_ino(ino) {
            return Err(self.broken());
        }
        // ブロックを放す: 眠って待っている読みはやりなおす
        self.wgen.inc();
        let dir = r.mode() & S_IFMT == S_IFDIR;
        // i_block がブロックの番号なのは、ファイルとディレクトリと長いシンボリックリンクだけ (装置は番号。前はブロックの装置の
        // 番号を、ブロックとして放していた)
        let has = matches!(r.mode() & S_IFMT, S_IFREG | S_IFDIR | S_IFLNK) && !is_fast_symlink(r);
        // それから、拡張属性のブロック (Linux の ext4_xattr_delete_inode)
        if let Err(e) = (if has { self.trunc_blocks(ino, r, 0) } else { Ok(()) }).and_then(|_| self.xa_drop_block(r)) {
            // 読めないブロックがあった: 放したところまでを書いて、inode は使っているまま (のこりは e2fsck が片づける)
            self.write_inode(ino, r)?;
            return Err(e);
        }
        put32(&mut r.0, 20, now_secs()); // dtime
        r.set_size(0);
        self.write_inode(ino, r)?;
        self.quotas.add(r.projid(), 0, -1);
        self.free_inode(ino, dir)
    }

    /// inode r のブロックが delta (512 バイト単位) 増えた (減った): i_blocks と、その project の割りあてに
    // [lockless]
    fn add_blocks(&self, r: &mut Raw, delta: i64) {
        r.add_blocks512(delta, self.bsize);
        if self.quotas.on() {
            self.quotas.add(r.projid(), delta * 512, 0);
        }
    }

    /// inode r の project が、あと使ってよいブロックの数。0 なら EDQUOT (同時に書く人のぶんだけ、少しこえることがある)
    // [lockless]
    fn quota_left(&self, r: &Raw) -> u64 {
        if self.quotas.on() { self.quotas.left(r.projid()).0 / self.bsize as u64 } else { u64::MAX }
    }

    // [lockless]
    fn quota_room(&self, r: &Raw) -> Result<(), i64> {
        if self.quota_left(r) == 0 { Err(-crate::quota::EDQUOT) } else { Ok(()) }
    }

    /// ディレクトリ pr の中に、もう 1 つ作ってよいか: project の inode の数 (EDQUOT) と、箱の人 (はじめのでないユーザーの namespace) が
    /// 外の人に残す分 (全部の 1/20。ENOSPC。aios がえらんだちがい: box-disk-reserve。空のファイルでも、本体が何も作れなくなる)
    // [lockless]
    fn inode_room(&self, pr: &Raw) -> Result<(), i64> {
        if self.quotas.on() && pr.heir().is_some_and(|p| self.quotas.left(p).1 == 0) {
            return Err(-crate::quota::EDQUOT);
        }
        if crate::cred::current().ns.user.is_none() {
            return Ok(());
        }
        let sb = self.sb.borrow();
        if u32_at(&sb, 16) < u32_at(&sb, 0) / 20 { Err(-ENOSPC) } else { Ok(()) }
    }

    /// 作るものの inode の中身 (create_node と fast_create。project の割りあての inode の数にも足す: 返すのは release): mode (種類のビットこみ)、持ち主 (pr は親)、時刻、generation
    // [lockless]
    fn new_raw(&self, mode: u32, pr: &Raw) -> Raw {
        let mut r = Raw(vec![0; self.inode_size]);
        put16(&mut r.0, 0, mode as u16);
        r.init_owner(pr);
        // 親の印のうち受けつぐもの (Linux の __ext4_new_inode)
        r.set_flags(mask_flags(mode, pr.flags() & FL_INHERITED));
        if self.inode_size > 128 {
            put16(&mut r.0, 0x80, 32); // i_extra_isize
        }
        r.set_born(now_ns());
        put32(&mut r.0, 0x64, crate::rand::u32()); // i_generation
        if let Some(p) = pr.heir().filter(|_| r.has_projid()) {
            put32(&mut r.0, 0x9c, p);
            self.quotas.add(p, 0, 1);
        }
        r
    }

    /// maybe_flush が書き出すころか。大きなロックなしの作る・消すは書き出さない (ディスクを待つのは大きなロックの中の仕事):
    /// そうなら、ふつうの道に任せる (そちらが書き出す)
    // [lockless]
    /// たまりぐあい: 0 まだ、1 書き出すころ (maybe_flush が書き出しのスレッドを起こすところ)、2 書いた人を待たせるころ、3 上限
    /// (maybe_flush が書いた人を下がるまで待たせるところの手前)
    // [lockless]
    fn dirty_level(&self) -> u8 {
        let level = |j: &Option<jbd2::Journal>, c: &Cache| {
            let (meta, data, data_limit) = self.backlog(j, c, crate::smp::online());
            if meta >= 2 || data >= 2 * data_limit {
                3
            } else if data > no_wait(data_limit) {
                2
            } else if meta >= 1 || data >= data_limit || crate::timer::coarse_ticks() >= self.last_flush.get() + 5 * crate::timer::HZ {
                1
            } else {
                0
            }
        };
        if shared_here() {
            // いっしょに持っているときは、帳簿のロックなしで数だけ読む (ジャーナルはひとりで持つものだけが変える。
            // 書いた印の数はほかの CPU が帳簿の中で足していて、少し古くてもよい: のこりに余裕をとってある)
            return unsafe { level(&*self.journal.0.as_ptr(), &*self.cache.0.as_ptr()) };
        }
        level(&self.journal.borrow(), &self.cache.borrow())
    }

    /// 大きなロックなしの道 (書きたし、作る・消す) が書きかえてよいか (だめなら None): たまりすぎ (dirty_level 3) ならふつうの道へ
    /// (書いた人を待たせる: vfs::balance_dirty)。Some(true) なら、書いたぶんだけ待つ (vfs::throttle_fast)。書き出すころ (1) から
    /// は、書き出しのスレッドを 1 度だけ起こして、そのまま書く
    /// (Linux の dirty_background_ratio をこえたときと同じ: 書く人は止めず、うしろで書き出す。前はここでふつうの道へ
    /// 行き、大きなロックを取って起こすだけだったので、4 つの CPU が書きたすと大きなロックに並んだ)
    // [lockless]
    fn fast_room(&self) -> Option<bool> {
        match self.dirty_level() {
            0 => Some(false),
            3.. => None,
            n => {
                self.kick();
                Some(n == 2)
            }
        }
    }

    /// 書き出しのスレッドを、1 度だけ起こす (次の書き出しが始まるまで)
    // [lockless]
    fn kick(&self) {
        if !self.flush_kicked.swap(true, Ordering::Relaxed) {
            crate::vfs::kick_flusher_lockless();
        }
    }

    /// 大きなロックなしの書きかえ (fast_create、fast_unlink) の中: write_op と同じく、眠って待っている読みに知らせ、
    /// この中の読みは眠らせない (noio なので、キャッシュになければ EAGAIN)。書き出しはしない
    // [lockless]
    fn fast_write<T>(&self, f: impl FnOnce() -> T) -> T {
        self.wgen.inc();
        self.writing.inc();
        let r = f();
        self.writing.dec();
        self.wgen.inc();
        r
    }

    /// 大きなロックなしの write の書きたし (file::fast_write_file。ext4 のロックをいっしょに持って): ふつうのファイル ino の
    /// 終わり (off が None なら O_APPEND で、いまの終わり。Some ならそれが終わりのときだけ) から buf を書く。ふつうの道
    /// (ExtInode::write_at の write_data と write_inode) と同じ書きかたで、同じ答えになるときだけ。書きかえる前にみな確かめ
    /// (append_fits: 最後の extent のすぐあとが空いていて extent がそのまま伸びる、読むブロックがみなキャッシュにある。
    /// ほかに、ふつうのファイルで setuid / setgid がない、書き出すころでない、スワップファイルでない)、どれかがだめなら
    /// 何も変えずに None (ふつうの道へ)。答えは (書いた数, 書いたあとの位置)。同じ inode の書きたしは 1 つずつ (dir_lock を
    /// inode の番号で: Linux の i_rwsem)。ブロックをとるところは ALLOC の中で (fast_create の inode と同じ)
    // [lockless]
    pub fn fast_append(&self, ino: u32, off: Option<usize>, buf: &[u8]) -> Option<(usize, usize)> {
        let refuse = |i: usize| -> Option<(usize, usize)> {
            crate::file::FAST_WRITE.count(i);
            None
        };
        if self.shut() || buf.is_empty() || buf.len() > FAST_APPEND_MAX || self.bsize != PGSIZE || !self.extents {
            return refuse(4);
        }
        // io.max をこえて書いた人は、ふつうの道で待つ (blkcg::wait)
        if crate::proc::try_current().is_some_and(|p| p.io_until != 0) {
            return refuse(2);
        }
        let Some(slow) = self.fast_room() else { return refuse(2) };
        let _i = dir_lock(ino);
        let id = (self.fs, ino as u64);
        let Some(r) = crate::proc::noio(|| self.read_inode(ino).ok()) else { return refuse(1) };
        let size = r.size() as usize;
        let off = off.unwrap_or(size);
        if r.mode() & S_IFMT != S_IFREG || r.mode() & 0o6000 != 0 || self.has_xattrs(&r) || r.links() == 0 || off != size || r.flags() & (IMMUTABLE_FL | APPEND_FL | INLINE_DATA_FL) != 0 || r.flags() & EXTENTS_FL == 0 || !self.cached(self.inode_loc(ino).0) || [&self.swapfiles, &self.cutting].iter().any(|s| s.still().contains(&ino)) {
            // スワップの印 (swapfiles) と切りつめの印 (cutting) を変えるのはひとりで持つときだけなので、帳簿のロックなしで見る
            return refuse(1);
        }
        if self.quota_left(&r) <= (buf.len() / self.bsize) as u64 {
            return refuse(4);
        }
        // ふつうの道の write_at と同じく、書く前に: 大きなロックなしの pwrite (vm::write_fast) の許しを落とし、ページ
        // キャッシュに書きかわることを知らせる
        crate::vm::file_writing(id);
        // とるブロックの 0 のページを先に (ロックの外で。とれなければ何も変えずにふつうの道へ)
        let nb = (off as u64).div_ceil(self.bsize as u64);
        let want = (((off + buf.len() - 1) / self.bsize) as u64 + 1).saturating_sub(nb) as usize;
        let mut pages: Vec<*mut u8> = Vec::new();
        if pages.try_reserve(want).is_err() {
            return refuse(4);
        }
        for _ in 0..want {
            match kalloc::alloc() {
                Some(p) => {
                    charge_file(p);
                    pages.push(p)
                }
                None => {
                    pages.iter().for_each(|&p| kalloc::free(p));
                    return refuse(4);
                }
            }
        }
        let pages = &pages[..];
        let done = crate::proc::noio(|| {
            // extent の木をたどるのは inode だけのもの (ALLOC の外で)。ブロックが空いているかとビットマップは ALLOC の中で
            // (書きたしが終わりのブロックの中だけなら ALLOC はいらない)
            let plan = self.append_fits(ino, &r, off, buf.len()).filter(|f| f.2 as usize == want);
            // このファイルの先取りのはじめからなら、ALLOC なしで (箱は dir_lock(ino) の中)
            let slot = self.resv_slot(ino);
            let mine = plan.is_some_and(|(g, gbit, k, first)| {
                let rv = slot.get();
                k > 0 && !first && rv.ino == ino && rv.start == self.group_start(g) + gbit as u64 && rv.end - rv.start >= k as u64
            });
            // 残しておく分 (spare) に入るなら、ふつうの道へ
            let spare = if mine { u64::MAX } else { self.spare() };
            let plan = plan.filter(|f| f.2 == 0 || spare >= f.2 as u64);
            let a = plan.filter(|f| f.2 > 0 && !mine).map(|_| ALLOC.take());
            // 空のファイルのはじめのブロックは、小さければ前の小さいファイルのあとに (small_free)、でなければ goal からつづいて
            // 空いたところをさがす (first_free)。ほかは goal がみな空いていること
            let plan = plan.and_then(|(g, gbit, k, first)| match () {
                _ if k == 0 || mine => Some((g, gbit, k, false)),
                _ if first && k < SMALL => self.small_free(k).map(|(g, b)| (g, b, k, true)),
                _ if first => self.first_free(g, gbit, k, None).map(|(g, b)| (g, b, k, true)),
                _ => self.goal_free(g, gbit, k).then_some((g, gbit, k, false)),
            });
            let Some((g, gbit, k, first)) = plan else {
                drop(a);
                pages.iter().for_each(|&p| kalloc::free(p));
                crate::file::FAST_WRITE.count(3);
                return None;
            };
            // ここから書きかえる (読むブロックはみなキャッシュにあり、とるブロックは空いているので、しくじらない)
            self.fast_write(|| {
                // キャッシュの印はためて、終わりに 1 度だけ BOOK を取ってつける
                let _m = MarkBatch::new(self);
                // lockless-ok: r は inode のバイトの写し (Rc ではない)
                let mut r = r.clone();
                // ALLOC の中はビットマップと数だけ (fast_create の inode と同じ)。とったブロックはもうこの inode のもの
                // なので、0 のページをキャッシュに入れる (took と同じ) のと、map と同じく i_blocks を足して最後の
                // extent を伸ばす (根か葉をその場で) のは外で: ほかの書きたしや作る・消すといっしょに進む
                let mut ahead = None;
                let took = if k == 0 {
                    Ok(0)
                } else if mine {
                    let rv = slot.get();
                    slot.set(Resv { start: rv.start + k as u64, ..rv });
                    Ok(rv.start)
                } else {
                    // 書く分のあとにつづく空きも先取りして (グループの空きの数の中で)、前の先取り (この箱のもの) は返す。
                    // 空のファイルへのはじめての書きこみはしない (ふつうの道と同じ: 1 度しか書かないファイル (cp や tar の
                    // 小さなもの) の先取りは、消しても次の書き出しまで返らない。2 回目の書きたしから)
                    // 先取りは書く大きさの 8 回分 (RESV_BLOCKS から RESV_MAX まで: Linux の mballoc がファイルの大きさで
                    // 先取りを大きくするのと同じ。決まった大きさだと、それより大きい write は先取りが goal をふさいで
                    // ふつうの道に落ちた)
                    let want_extra = (k * 32).clamp(RESV_BLOCKS, RESV_MAX);
                    let extra = if first && k < RESV_BLOCKS { 0 } else { self.free_after(g, gbit + k, want_extra.min(self.gd_cnt(g, 0xc, 0x2c).saturating_sub(k)).min((spare - k as u64).min(u32::MAX as u64) as u32)) };
                    let b = self.take_bits(g, gbit, k + extra);
                    ahead = Some(extra);
                    if let Ok(b) = b {
                        if first && k < SMALL {
                            self.small_at().store(b + k as u64, Ordering::Relaxed);
                        } else {
                            self.small_passed(b, b + (k + extra) as u64);
                        }
                        let old = slot.get();
                        if old.start < old.end && self.resv_give_back(old.start, old.end).is_err() {
                            println!("extfs: could not give back blocks {}..{} taken ahead", old.start, old.end);
                        }
                        slot.set(Resv { ino, start: b + k as u64, end: b + (k + extra) as u64 });
                    }
                    b
                };
                drop(a);
                let took = match took {
                    Ok(b) if k > 0 => {
                        self.adopt_fresh(b, pages, ahead);
                        self.add_blocks(&mut r, (self.bsize / 512) as i64 * k as i64);
                        self.ext_insert_run(ino, &mut r, nb as u32, b, k)
                    }
                    Ok(_) => Ok(()),
                    Err(e) => {
                        pages.iter().for_each(|&p| kalloc::free(p));
                        Err(e)
                    }
                };
                // しくじっても inode は書く (とったブロックと伸ばした extent をそろえる)
                let n = took.map_err(|e| ("taking blocks", e)).and_then(|_| self.write_data(ino, &mut r, off, buf, None).map_err(|e| ("writing data", e)));
                match (n, self.write_inode(ino, &r)) {
                    (Ok(n), Ok(())) if n > 0 => Some((n, meta_of(ino, &r, self.bsize))),
                    (n, w) => {
                        let (at, e) = match (n, w) {
                            (Err(x), _) => x,
                            (_, Err(e)) => ("writing the inode", e),
                            _ => ("writing data", 0),
                        };
                        println!("extfs: fast append to inode {} broke off {} ({})", ino, at, e);
                        None
                    }
                }
            })
        });
        // 書いたところ (前の終わりから): ページキャッシュの印と版 (write_at の file_written と同じ)。新しくとったブロックの
        // ページは、ふつうの道と同じくページキャッシュの表にも入れる (参照を 1 つ足して: 表が持つ。入れなければ、書いて
        // すぐ読むもの (cp の元、リンクするオブジェクト) が大きなロックの道で読みなおす)。ext4 のロックをいっしょに持って
        // いるので、そのあいだブロックのキャッシュから捨てられない
        let end = off + done.as_ref().map_or(0, |d| d.0);
        let ver = done.as_ref().map_or_else(|| crate::vm::meta_ver(&meta_of(ino, &r, self.bsize)), |d| crate::vm::meta_ver(&d.1));
        let mut fresh = Vec::new();
        if done.is_some() && fresh.try_reserve(pages.len()).is_ok() {
            for (i, &p) in pages.iter().enumerate() {
                kalloc::get(p);
                fresh.push((nb as usize + i, p));
            }
        }
        crate::vm::file_written(id, ver, off / PGSIZE, end.max(off + 1).div_ceil(PGSIZE) - 1, fresh);
        if slow && done.is_some() {
            crate::vfs::throttle_fast(self.fs, want);
        }
        done.map(|(n, _)| (n, off + n))
    }

    /// fast_append の確かめ (noio の中で。何も変えない): r (いまの大きさが off) の終わりから len バイト書くのに、
    /// 最後の extent (木が深ければ、いちばん後ろの葉の。たどる索引と葉がキャッシュにあること) が初期化ずみで終わりの
    /// ブロックで終わり、そのまま伸ばせて (32768 まで)、すぐあとの物理ブロックが同じグループでみな空いていて、放した
    /// ばかり (held) でなく、そのビットマップと、書きはじめのブロック (ブロックの途中から書くなら) がキャッシュにあること。
    /// write_data の map がとる goal (前のブロックの隣) がみな空いているので、ほかを探さない (ほかのグループのビットマップを
    /// 読まない)。extent は根か葉の上でその場で伸びる (ext_insert: 葉なら ext_extend_leaf。新しい葉や索引はとらない)。
    /// 未初期化の extent、先にとってあるブロックはふつうの道。空のファイル (extent がまだない: cp や tar が作ったばかりの
    /// ファイルへのはじめての write) は、ふつうの道の map と同じく file_goal (プロセスごとのところ) をはじめとして、同じ
    /// グループの中でつづいて空いたところに (first が true: ALLOC の中で first_free がさがす)。extent は根に 1 つ足す。
    /// 答えは、とるブロックのグループと、その中のはじめのビット (first なら、さがしはじめるところ) と、数 (0 なら終わりの
    /// ブロックの中だけ) と first。ここは inode のものだけ (dir_lock の中)。ブロックが空いているか (goal_free) は ALLOC の中で
    // [lockless]
    fn append_fits(&self, ino: u32, r: &Raw, off: usize, len: usize) -> Option<(u32, u32, u32, bool)> {
        let bs = self.bsize as u64;
        let root = &r.0[40..100];
        let (n, depth) = (u16_at(root, 2) as usize, u16_at(root, 6));
        if u16_at(root, 0) == EXT_MAGIC && n == 0 && depth == 0 && u16_at(root, 4) > 0 {
            if off != 0 || r.size() != 0 || r.blocks512(self.bsize) != 0 {
                return None;
            }
            let k = (len as u64).div_ceil(bs) as u32;
            let goal = self.file_goal(ino);
            if k == 0 || k > EXT_INIT_MAX_LEN || goal < self.first_data_block || goal >= self.blocks_count() {
                return None;
            }
            let g = ((goal - self.first_data_block) / self.bpg as u64) as u32;
            return Some((g, (goal - self.group_start(g)) as u32, k, true));
        }
        if u16_at(root, 0) != EXT_MAGIC || n == 0 || n > 4 || depth > 4 {
            return None;
        }
        // 最後の extent: 根から、いちばん後ろの子をたどった葉の、いちばん後ろのもの (書きたすところはどのキーよりもあと
        // なので、ext_extend_leaf が伸ばす葉と同じ)。たどるブロックはみなキャッシュにあること
        let mut e = [0u8; 12];
        e.copy_from_slice(&root[12 + (n - 1) * 12..24 + (n - 1) * 12]);
        for level in (0..depth).rev() {
            let b = ExtFs::ext_index_child(&e);
            if !self.cached(b) {
                return None;
            }
            let last = self.with_block(b, |d| {
                let m = u16_at(d, 2) as usize;
                (u16_at(d, 0) == EXT_MAGIC && u16_at(d, 6) == level && m > 0).then(|| {
                    let mut x = [0u8; 12];
                    x.copy_from_slice(&d[12 + (m - 1) * 12..24 + (m - 1) * 12]);
                    x
                })
            });
            match last {
                Ok(Some(x)) => e = x,
                _ => return None,
            }
        }
        let e = &e[..];
        let (eb, elen) = (u32_at(e, 0) as u64, u16_at(e, 4) as u32);
        if elen == 0 || elen > EXT_INIT_MAX_LEN {
            return None;
        }
        let start = ExtFs::ext_leaf_start(e);
        let nblocks = (off as u64).div_ceil(bs);
        if eb + elen as u64 != nblocks {
            return None;
        }
        if off as u64 % bs != 0 && !self.cached(start + elen as u64 - 1) {
            return None;
        }
        let end_fb = (off + len - 1) as u64 / bs;
        let k = (end_fb + 1).saturating_sub(nblocks) as u32;
        if k == 0 {
            return Some((0, 0, 0, false));
        }
        let goal = start + elen as u64;
        if elen + k > EXT_INIT_MAX_LEN || goal < self.first_data_block || goal + k as u64 > self.blocks_count() {
            return None;
        }
        let g = ((goal - self.first_data_block) / self.bpg as u64) as u32;
        let gbit = (goal - self.group_start(g)) as u32;
        (gbit + k <= self.blocks_in_group(g)).then_some((g, gbit, k, false))
    }

    /// 空のファイルのはじめのブロック (append_fits の first): ふつうの道の alloc_block_run と同じ順に、goal のグループ gg の
    /// from から (そのあとグループのはじめから from まで)、それから次のグループ (RUN_GROUPS こまで) のはじめから、k こ
    /// つづいて空いたところ (放したばかり (held) でないもの) をさがす (ALLOC の中で。何も変えない)。答えはグループと、その
    /// 中のはじめのビット。空きの数が足りないグループはとばし、ビットマップが初期化されていないかキャッシュにないグループに
    /// 来たらやめる (None: ふつうの道が読んでさがす)。small があれば小さいファイルのため: ほかのプロセスが次の小さいファイルを置く
    /// ところをさけて、k つづくところがどこにもなければ、いちばん長いところ (small こから) を (細切れのディスクでも、そこがうまる
    /// までは、さがさずに置ける)
    // [lockless]
    fn first_free(&self, gg: u32, from: u32, k: u32, small: Option<u32>) -> Option<(u32, u32)> {
        let mut best: Option<(u32, u32, u32)> = None;
        let need = small.unwrap_or(k);
        for i in 0..RUN_GROUPS.min(self.groups) {
            let g = (gg + i) % self.groups;
            if self.gd_cnt(g, 0xc, 0x2c) < need {
                continue;
            }
            let bm = self.block_bitmap(g);
            if self.gd_flags(g) & BG_BLOCK_UNINIT != 0 || !self.cached(bm) {
                return None;
            }
            let (gs, n) = (self.group_start(g), self.blocks_in_group(g));
            let mut held = self.held_in(gs, n);
            if small.is_some() {
                let mine = self.small_at();
                let near = self.small.iter().filter(|s| !core::ptr::eq(*s, mine)).map(|s| s.load(Ordering::Relaxed)).filter(|&at| at >= gs && at < gs + n as u64);
                held.extend(near.map(|at| ((at - gs) as u32, ((at - gs) as u32 + SMALL_RUN).min(n))));
                merge_bits(&mut held);
            }
            let start = if i == 0 { from.min(n) } else { 0 };
            let found = self
                .with_block(bm, |d| {
                    let a = free_run(d, start, n, k, &held, false);
                    if a.is_some_and(|a| a.1 >= k) || start == 0 {
                        return a;
                    }
                    a.into_iter().chain(free_run(d, 0, start, k, &held, false)).max_by_key(|x| x.1)
                })
                .ok()
                .flatten();
            match found {
                Some((b, l)) if l >= k => return Some((g, b)),
                Some((b, l)) if l >= need && best.is_none_or(|x| l > x.2) => best = Some((g, b, l)),
                _ => {}
            }
        }
        // 小さいファイルを置くところもない: 消したばかりのものがあれば、早くコミットして、また取れるように
        if best.is_none() && small.is_none() && k < SMALL && !self.none_held() {
            self.kick();
        }
        best.map(|x| (x.0, x.1))
    }

    /// append_fits の goal から k ブロックが、とれるか (ALLOC の中で。何も変えない): グループの空きの数が足り、ビット
    /// マップが初期化ずみでキャッシュにあり、放したばかり (held) でなく、みな空いている
    // [lockless]
    fn goal_free(&self, g: u32, gbit: u32, k: u32) -> bool {
        if self.gd_cnt(g, 0xc, 0x2c) < k || self.gd_flags(g) & BG_BLOCK_UNINIT != 0 {
            return false;
        }
        let bm = self.block_bitmap(g);
        if !self.cached(bm) || !self.held_some(g, gbit, gbit + k, 1).0.is_empty() {
            return false;
        }
        self.with_block(bm, |d| (gbit..gbit + k).all(|b| d[(b / 8) as usize] & (1 << (b % 8)) == 0)).unwrap_or(false)
    }

    /// 大きなロックなしの O_CREAT の openat (fastdir.rs。ext4 のロックを持って): ディレクトリ dir に name を、mode (umask の
    /// あと) のふつうのファイルとして作る。ふつうの道 (create_node) と同じ書きかたで、同じ答えになるときだけ。書きかえる前に
    /// みな確かめ (読むブロックがみなキャッシュにある、名前がまだない、すき間がある、inode が取れる、書き出すころでない、
    /// 呼んだ人が書けて通れる)、どれかがだめなら何も変えずに None (ふつうの道へ。しくじりのわけもそちらで)。
    /// 答えは (inode, その stat, statc の inode の版)。stat と版は、inode を書いてから名前を足す前に (まだだれも引けず、
    /// 書けないあいだに) 取る: statc::learn_new が、ext4 のロックをひとりで取って meta を引かずにすむように
    // [lockless]
    pub fn fast_create(self: &Rc<Self>, dir: u32, name: &str, mode: u32, c: &crate::cred::Cred) -> Option<(InodeRef, crate::file::Stat, u64)> {
        if self.shut() || name.len() > 255 || name.is_empty() || name == "." || name == ".." || self.fast_room().is_none() {
            return None;
        }
        // ディレクトリをなめてから書きかえるまで、ほかの作る・消すを入れない (いっしょに持つものどうし: Linux の i_rwsem)
        let _d = dir_lock(dir);
        let ino = crate::proc::noio(|| {
            let pr = self.read_inode(dir).ok()?;
            // 索引つきのディレクトリも、ハッシュの入る葉にすき間があれば (葉を分けるのはふつうの道で)
            if pr.mode() & S_IFMT != S_IFDIR || pr.links() == 0 || pr.flags() & (IMMUTABLE_FL | APPEND_FL) != 0 || !c.may(&pr.perm_meta(), crate::cred::W | crate::cred::X, false) || self.inode_room(&pr).is_err() {
                return None;
            }
            let slot = self.new_slot(dir, &pr, name).ok()??;
            let _marks = MarkBatch::shared(self);
            // inode を選んで印をつける (選んでから印をつけるまで、ほかが同じものを選ばないように)
            let ino = {
                let _a = ALLOC.take();
                let (g, bit) = self.pick_inode(self.group_of(dir))?;
                let ino = g * self.ipg + bit + 1;
                if !self.cached(self.inode_loc(ino).0) && !self.lone_inode(g, bit) {
                    return None;
                }
                // ここから書きかえる (読むブロックはみなキャッシュにあるので、しくじらない)
                self.fast_write(|| {
                    self.fresh_inode_block(g, bit).ok()?;
                    self.modify_block(self.inode_bitmap(g), |d| d[(bit / 8) as usize] |= 1 << (bit % 8)).ok()?;
                    Some(self.inode_taken(g, bit, false))
                })?
            };
            self.renewed(ino);
            self.fast_write(|| {
                let mode = S_IFREG | (mode & 0o7777);
                let mut r = self.new_raw(mode, &pr);
                r.set_links(1);
                if self.extents {
                    ExtFs::ext_init_root(&mut r);
                }
                let done = self.write_inode(ino, &r).map(|_| (meta_of(ino, &r, self.bsize), crate::statc::ino_ver((self.fs, ino as u64)))).and_then(|seen| {
                    self.add_entry_in(dir, pr, name, ino, mode, Some(Some(slot)))?;
                    // 作った名前を名前のキャッシュに (Linux の d_instantiate)。ロックなしで作ったものはパスの覚え (vfs の
                    // PATHS) に入らないので、はじめて開くとき (openat のふつうの道) はここで引く: 前はディレクトリの
                    // ブロックか索引をなめなおしていた (TCG で 23 us)
                    self.names.borrow_mut().insert(dir, String::from(name), ino);
                    Ok(seen)
                });
                match done {
                    Ok((m, v)) => Some((ino, m, v)),
                    Err(_) => {
                        println!("extfs: fast create of {} in {} broke off after taking inode {}", name, dir, ino);
                        None
                    }
                }
            })
        })?;
        let (ino, m, v) = ino;
        let st = crate::file::Stat { dev: crate::vfs::st_dev(self.fs), ino: m.ino, mode: m.mode, nlink: m.nlink, uid: m.uid, gid: m.gid, rdev: m.rdev, size: m.size, blocks: m.blocks, atime: m.atime, mtime: m.mtime, ctime: m.ctime, btime: m.btime, blksize: 4096 };
        Some((ExtInode::make(self, ino), st, v))
    }

    /// 大きなロックなしの unlinkat (fastdir.rs。ext4 のロックを持って): ディレクトリ dir のふつうのファイル name を消す。
    /// ふつうの道 (unlink_node) と同じ書きかたで、同じ答えになるときだけ (fast_create と同じく、書きかえる前にみな確かめる)。
    /// だれも使っていない (開いている fd、パスの覚え、棚、mmap のどれも ExtInode を持っていない) ものだけ: 使っているものは
    /// ふつうの道が、パスの覚えを捨ててから (forget_path) 消す
    // [lockless]
    pub fn fast_unlink(&self, dir: u32, name: &str, c: &crate::cred::Cred) -> FastUnlink {
        if self.shut() || name.is_empty() || name == "." || name == ".." || self.fast_room().is_none() {
            return FastUnlink::No;
        }
        let alone = !shared_here();
        let _d = dir_lock(dir);
        crate::proc::noio(|| {
            let Ok(dr) = self.read_inode(dir) else { return FastUnlink::No };
            if dr.mode() & S_IFMT != S_IFDIR || dr.flags() & (IMMUTABLE_FL | APPEND_FL) != 0 || !c.may(&dr.perm_meta(), crate::cred::W | crate::cred::X, false) {
                return FastUnlink::No;
            }
            let Ok(Some((child, at))) = self.entry_at(dir, &dr, name) else { return FastUnlink::No };
            let Ok(mut r) = self.read_inode(child) else { return FastUnlink::No };
            if r.mode() & S_IFMT != S_IFREG || r.flags() & (IMMUTABLE_FL | APPEND_FL) != 0 || r.links() == 0 {
                return FastUnlink::No;
            }
            // いっしょに持っているときは、リンクが 1 つで小さいものだけ: ほかの名前があれば、ほかのディレクトリで同時に消されて、
            // リンクの数を取りあう。拡張属性のブロックは、ほかのファイルも指す。大きいと、キャッシュの表から外すあいだ
            // (map_edit)、ほかの CPU が引けない。ほかはひとりで持ちなおして
            if !alone && (r.links() != 1 || Self::xa_block_of(&r) != 0 || r.blocks512(self.bsize) > 2 * SHARED_FREE) {
                return FastUnlink::Alone;
            }
            // 中身を返すのに時間がかかるものは、ふつうの道で (すこしずつ返す)
            if r.links() == 1 && self.heavy(&r) {
                return FastUnlink::No;
            }
            // sticky なディレクトリでは、持ち主 (ファイルかディレクトリ) だけ。ほかは CAP_FOWNER を見るふつうの道で (sysfile の sticky_ok)
            let dm = dr.perm_meta();
            if dm.mode & crate::cred::S_ISVTX != 0 && c.fsuid != dm.uid && r.perm_meta().uid != c.fsuid {
                return FastUnlink::No;
            }
            if [&self.orphans, &self.linkable, &self.swapfiles, &self.cutting].iter().any(|s| s.still().contains(&child)) || self.users.borrow().get(&child).is_some_and(|&n| n > 0) {
                return FastUnlink::No;
            }
            if r.links() == 1 && !self.release_cached(child, &r) {
                return FastUnlink::No;
            }
            // statc の (ディレクトリ, 名前) の版は、inode を返す前に進める (ふつうの道の unlink と同じ順。ロックなしの stat は
            // inode の覚えを読んだあとでこの版を見なおすので、返した inode をほかのファイルが使っても、その stat を消した名前の
            // 答えにしない: statc::now_stat)
            crate::statc::name_bump((self.fs, dir as u64), crate::vfs::name_hash(name));
            // ここから書きかえる (ふつうの道の unlink_node と同じ)
            let _marks = MarkBatch::shared(self);
            self.fast_write(|| {
                if self.remove_at(dir, dr, at, name).is_err() {
                    println!("extfs: fast unlink of {} in {} broke off", name, dir);
                    return FastUnlink::No;
                }
                r.set_links(r.links() - 1);
                r.set_time(CTIME, now_ns());
                let done = if r.links() == 0 {
                    // inode とブロックを返す (ビットマップと数は、その中で ALLOC を取って)
                    self.release(child, &mut r)
                } else {
                    self.write_inode(child, &r)
                };
                if done.is_err() {
                    println!("extfs: fast unlink of {} in {} broke off after removing the name", name, dir);
                }
                FastUnlink::Done
            })
        })
    }

    /// ino の meta() の覚え (metas。inode を書くたびに入れかわる) があればそれ。ext4 のロックの中で (いっしょにでもよい)
    // [lockless]
    pub fn cached_meta(&self, ino: u32) -> Option<Meta> {
        self.metas.borrow().get(&ino).copied()
    }

    /// ino の Meta: meta() の覚え (metas) にあればそれ (inode を書くたびに入れかわる)、なければ inode から (覚えには入れない)
    // [lockless]
    pub fn meta_now(&self, ino: u32) -> Option<Meta> {
        let cached = self.metas.borrow().get(&ino).copied();
        cached.or_else(|| self.read_inode(ino).ok().map(|r| meta_of(ino, &r, self.bsize)))
    }

    /// ディレクトリ dir の名前 name が ino をさしていれば Some (名前の覚えになければ、ディレクトリのブロックから。覚えの
    /// 帳簿のロックは、ブロックを読む前に放す)。ディレクトリのロックと noio の中で
    // [lockless]
    fn names_ino(&self, dir: u32, name: &str, ino: u32) -> Option<()> {
        let cached = self.names.borrow().get(dir, name);
        let child = match cached {
            Some(i) => i,
            None => self.entry_at(dir, &self.read_inode(dir).ok()?, name).ok()??.0,
        };
        (child == ino).then_some(())
    }

    /// 大きなロックなしの stat の、表の stat が古いもの (inode を書いたあと: fastdir::fresh_stat): ディレクトリ dir の名前
    /// name がいまも ino をさしていれば、いまの Meta (meta() が答えるものと同じ覚え)。fast_open と同じく、ディレクトリの
    /// ロックの中で引くので、消すものとすれちがわない (消えて別のファイルに使われた inode の stat は答えない)
    // [lockless]
    pub fn fast_meta(&self, dir: u32, name: &str, ino: u32) -> Option<Meta> {
        let _d = dir_lock(dir);
        crate::proc::noio(|| {
            if self.meta_now(dir)?.mode & S_IFMT != S_IFDIR {
                return None;
            }
            self.names_ino(dir, name, ino)?;
            self.meta_now(ino)
        })
    }

    /// 大きなロックなしで名前を 1 つ引く (fastdir::lookup_name): 呼んだ人がディレクトリ dir を通れれば、name がなければ
    /// Some(None)、あれば Some((inode の番号, いまの Meta, Meta を読む前に取った statc の inode の版))。名前の覚えになければ
    /// ディレクトリのブロックから。読むブロックがみなキャッシュにあるときだけ。ディレクトリのロックの中で引くので、作る・
    /// 消すものとすれちがわない (ふつうの道で作る・消す・名前を変えるものは、ext4 のロックをひとりで持つ)
    // [lockless]
    pub fn fast_lookup(&self, dir: u32, name: &str, c: &crate::cred::Cred) -> Option<Option<(u32, Meta, u64)>> {
        let _d = dir_lock(dir);
        crate::proc::noio(|| {
            let dm = self.meta_now(dir)?;
            if dm.mode & S_IFMT != S_IFDIR || !c.may(&dm, crate::cred::X, false) {
                return None;
            }
            let cached = self.names.borrow().get(dir, name);
            let child = match cached {
                Some(i) => Some(i),
                None => self.entry_at(dir, &self.read_inode(dir).ok()?, name).ok()?.map(|(i, _)| i),
            };
            let Some(ino) = child else { return Some(None) };
            let ver = crate::statc::ino_ver((self.fs, ino as u64));
            Some(Some((ino, self.meta_now(ino)?, ver)))
        })
    }

    /// 大きなロックなしの getdents64 (fastdir::readdir): ディレクトリ dir の項目を、ふつうの道 (readdir_hashed) と同じ
    /// 位置と並び (ハッシュの順) で、位置 pos から先を (位置, inode, 種類 (mode)、名前の始まり, 名前の長さ) に。名前は
    /// names に続けて書く。linux_dirent64 で max バイトに入るぶんと、入らなかったはじめの 1 つ (次の位置) まで。
    /// 開いた口はもうあるので、許しは見ない (Linux の getdents
    /// も)。消したディレクトリ (nlink 0: ふつうの道が ENOENT)、ディレクトリでないもの (ENOTDIR)、ハッシュの順に読まない
    /// もの、名前が UTF-8 でないもの、読むブロックがキャッシュにないものは None。ディレクトリのロックの中で読むので、
    /// 作る・消すものとすれちがわない (ふつうの道で作る・消す・名前を変えるものは、ext4 のロックをひとりで持つ)
    // [lockless]
    pub fn fast_readdir(&self, dir: u32, pos: u64, max: usize, names: &mut Vec<u8>) -> Option<crate::fastdir::Entries> {
        let _d = dir_lock(dir);
        crate::proc::noio(|| {
            let dm = self.meta_now(dir)?;
            if dm.mode & S_IFMT != S_IFDIR || dm.nlink == 0 {
                return None;
            }
            let (mut out, mut used, mut odd) = (Vec::new(), 0, false);
            self.dir_from(dir, pos, &mut |p, ino, ft, name| {
                odd |= core::str::from_utf8(name).is_err();
                out.push((p, ino as u64, self.mode_of_ft(ino, ft), names.len() as u32, name.len() as u8));
                names.extend_from_slice(name);
                used += (19 + name.len() + 1 + 7) & !7;
                used <= max && !odd
            })
            .ok()??;
            (!odd).then_some(out)
        })
    }

    /// 大きなロックなしの open (fastdir::fast_open): ディレクトリ dir の名前 name がいまも ino をさす、リンクのあるふつうの
    /// ファイル (want_dir なら、読むだけの口で開くディレクトリ: opendir) で、呼んだ人が dir を通れて ino に perm (cred の R / W) が許されていれば、その ExtInode (数えて)。書くなら、
    /// 読むだけのファイルシステムでも、変えられない・足すだけ (IMMUTABLE / APPEND) のものでもないこと (どれもふつうの道が
    /// 答える)。読むブロックがみなキャッシュにあるときだけ。
    /// ディレクトリのロックの中で引いて数えるので、消すものとすれちがわない (fast_unlink は同じロックの中で、だれも使って
    /// いないことを確かめてから消す。ふつうの道の unlink と rename は、ひとりで持つ ext4 のロックの中)
    // [lockless]
    pub fn fast_open(self: &Rc<Self>, dir: u32, name: &str, ino: u32, perm: u32, want_dir: bool, c: &crate::cred::Cred) -> Option<InodeRef> {
        let write = perm & crate::cred::W != 0;
        if write && (self.shut() || want_dir) {
            return None;
        }
        let _d = dir_lock(dir);
        crate::proc::noio(|| {
            let dm = self.meta_now(dir)?;
            if dm.mode & S_IFMT != S_IFDIR || !c.may(&dm, crate::cred::X, false) {
                return None;
            }
            self.names_ino(dir, name, ino)?;
            let m = self.meta_now(ino)?;
            if m.mode & S_IFMT != if want_dir { S_IFDIR } else { S_IFREG } || m.nlink == 0 || !c.may(&m, perm, false) {
                return None;
            }
            if write && self.read_inode(ino).ok()?.flags() & (IMMUTABLE_FL | APPEND_FL) != 0 {
                return None;
            }
            Some(ExtInode::make(self, ino))
        })
    }

}

pub use crate::fastdir::FastUnlink;

/// ロックなしの作る・消す・開く・stat (fastdir.rs) の相手 (ルートの ext4)
// 番号 (id.1) は、ここへ来るまでに statc の表で ext4 のものと決まっているので、32 ビットに入る
impl crate::fastdir::FastFs for Rc<ExtFs> {
    // [lockless]
    fn fast_create(&self, dir: (usize, u64), name: &str, mode: u32, c: &crate::cred::Cred) -> Option<(InodeRef, crate::file::Stat, u64)> {
        ExtFs::fast_create(self, dir.1 as u32, name, mode, c)
    }
    // [lockless]
    fn fast_unlink(&self, dir: (usize, u64), name: &str, c: &crate::cred::Cred) -> FastUnlink {
        ExtFs::fast_unlink(self, dir.1 as u32, name, c)
    }
    // [lockless]
    fn cached_meta(&self, ino: (usize, u64)) -> Option<Meta> {
        ExtFs::cached_meta(self, ino.1 as u32)
    }
    // [lockless]
    fn inode_meta(&self, ino: (usize, u64)) -> Option<Meta> {
        crate::proc::noio(|| self.meta_now(ino.1 as u32))
    }
    // [lockless]
    fn fast_meta(&self, dir: (usize, u64), name: &str, ino: u64) -> Option<Meta> {
        ExtFs::fast_meta(self, dir.1 as u32, name, ino as u32)
    }
    // [lockless]
    fn fast_lookup(&self, dir: (usize, u64), name: &str, c: &crate::cred::Cred) -> Option<Option<(u64, Meta, u64)>> {
        ExtFs::fast_lookup(self, dir.1 as u32, name, c).map(|r| r.map(|(ino, m, ver)| (ino as u64, m, ver)))
    }
    // [lockless]
    fn fast_open(&self, dir: (usize, u64), name: &str, ino: u64, perm: u32, want_dir: bool, c: &crate::cred::Cred) -> Option<InodeRef> {
        ExtFs::fast_open(self, dir.1 as u32, name, ino as u32, perm, want_dir, c)
    }
    // [lockless]
    fn fast_readdir(&self, dir: (usize, u64), pos: u64, max: usize, names: &mut Vec<u8>) -> Option<crate::fastdir::Entries> {
        ExtFs::fast_readdir(self, dir.1 as u32, pos, max, names)
    }
}

impl ExtFs {
    /// release (消したファイルの後片づけ) が読むブロックがみなキャッシュにあるか: inode のビットマップと、中身のブロックの
    /// ビットマップと、拡張属性のブロックとそのビットマップ。中身は extents の根 (inode の中) にあるものだけ (索引のある木や、ext2 の間接ブロックはふつうの道へ)
    // [lockless]
    fn release_cached(&self, ino: u32, r: &Raw) -> bool {
        if !self.cached(self.inode_bitmap(self.group_of(ino))) {
            return false;
        }
        let group = |b: u64| ((b - self.first_data_block) / self.bpg as u64) as u32;
        // 前は見ていなくて、キャッシュから捨てられていると、release が中身のブロックを放したところでやめた: 名前はもうなく、inode は
        // 放したブロックを持ったまま (そのブロックを、次に作ったファイルも持つ)
        let xa = Self::xa_block_of(r);
        if xa != 0 && !(self.valid(xa, 1) && self.cached(xa) && self.cached(self.block_bitmap(group(xa)))) {
            return false;
        }
        if r.blocks512(self.bsize) == 0 {
            return true;
        }
        if r.flags() & EXTENTS_FL == 0 {
            return false;
        }
        let node = &r.0[40..100];
        if u16_at(node, 0) != EXT_MAGIC || u16_at(node, 6) != 0 {
            return false;
        }
        let n = (u16_at(node, 2) as usize).min(4);
        (0..n).all(|i| {
            let ent = &node[12 + i * 12..24 + i * 12];
            let raw_len = u16_at(ent, 4) as u32;
            let len = if raw_len > EXT_INIT_MAX_LEN { raw_len - EXT_INIT_MAX_LEN } else { raw_len } as u64;
            let start = ExtFs::ext_leaf_start(ent);
            if len == 0 || start < self.first_data_block || start + len > self.blocks_count() {
                return false;
            }
            (group(start)..=group(start + len - 1)).all(|g| self.cached(self.block_bitmap(g)))
        })
    }

    /// 空のディレクトリか: 名前が 1 つあれば、そこまで (Linux の ext4_empty_dir。前は、みな読んでから見ていた)。穴とこわれた項目は
    /// dir_entries と同じに
    fn is_empty_dir(&self, ino: u32) -> Result<bool, i64> {
        let mut r = self.read_inode(ino)?;
        for fb in 0..r.size().div_ceil(self.bsize as u64).min(self.blocks) {
            let b = self.map(ino, &mut r, fb, false)?;
            if b == 0 {
                if fb * self.bsize as u64 > r.blocks512(self.bsize) * 512 {
                    break;
                }
                continue;
            }
            let used = self.with_block(b, |d| {
                let mut o = 0;
                while o + 8 <= self.bsize {
                    let Some((i, rl, nl, _)) = dirent(d, o, self.bsize, self.inodes) else {
                        self.broken();
                        break;
                    };
                    if i != 0 && !matches!(&d[o + 8..o + 8 + nl.min(rl - 8)], b"." | b"..") {
                        return true;
                    }
                    o += rl;
                }
                false
            })?;
            if used {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// dir は ino の子孫か (dir 自身も含む)
    fn is_under(&self, mut dir: u32, ino: u32) -> Result<bool, i64> {
        for _ in 0..4096 {
            if dir == ino {
                return Ok(true);
            }
            if dir == ROOT_INO {
                return Ok(false);
            }
            dir = self.find(dir, "..")?;
        }
        Err(-ELOOP)
    }
}

pub struct ExtInode {
    /// Rc<ExtFs> の数を変えるのは ext4 のロックの中だけ (Drop も、ロックの中で落とす。いっしょに持っているときは帳簿の中で)
    fs: ManuallyDrop<Rc<ExtFs>>,
    ino: u32,
    /// meta() の覚え (ExtFs の meta_ver が同じあいだ)。開いたファイルの fstat、lseek が metas の木を引かないように
    /// (Linux は struct inode に i_size などを持っていて、fstat はそれを読むだけ)
    meta: Cell<Option<(u64, Meta)>>,
    /// 中身はもう返した (shed): 落とすときに、また later に渡さない
    shed: Cell<bool>,
}

/// 消したファイルの中身
impl crate::vfs::Later for ExtInode {
    fn shed(&self, until: u64) -> bool {
        self.shed.set(true);
        self.warm(Soon::Gone);
        if self.fs.read_inode(self.ino).is_ok_and(|r| r.links() == 0 && self.fs.heavy(&r)) {
            while let Ok(false) = self.cut(Some(0)) {
                if crate::timer::uptime_ns() >= until {
                    return false;
                }
                crate::proc::give_way();
                self.touch(Soon::Truncate(0));
            }
            // のこりは、これを落とすときに (Drop)
            self.warm(Soon::Gone);
        }
        true
    }
}

impl Drop for ExtInode {
    fn drop(&mut self) {
        // たいていは数を減らすだけ: ext4 のロックをいっしょに持って (閉じる close と、作る・消す fastdir が同時に動く)
        let quick = {
            let _e = fs_lock_shared();
            let _b = book();
            let quick = {
                let mut u = self.fs.users.borrow_mut();
                let n = u.entry(self.ino).or_insert(1);
                if *n > 1 || !self.fs.orphans.borrow().contains(&self.ino) {
                    *n -= 1;
                    if *n == 0 {
                        u.remove(&self.ino);
                    }
                    true
                } else {
                    false
                }
            };
            if quick {
                let dead = self.fs.dead.load(Ordering::Relaxed);
                // SAFETY: ここでだけ落とし、あとは使わない
                unsafe { ManuallyDrop::drop(&mut self.fs) };
                if !dead {
                    return;
                }
            }
            quick
        };
        if quick {
            // 使う人のいなくなったものの、最後かもしれない (大きなロックの外なら、つぎに見る人が)
            if crate::smp::holding() {
                more::reap();
            }
            return;
        }
        // 消したが使われていたもの (orphan) の最後: 片づけはひとりで持って
        let _e = fs_lock();
        self.release_ref();
        unsafe { ManuallyDrop::drop(&mut self.fs) };
    }
}

impl ExtInode {
    /// 数を減らし、最後のもので、消したが使われていた (orphan) なら片づける (Drop から、ext4 のロックの中で)
    fn release_ref(&mut self) {
        let last = {
            let mut u = self.fs.users.borrow_mut();
            let n = u.entry(self.ino).or_insert(1);
            *n -= 1;
            let last = *n == 0;
            if last {
                u.remove(&self.ino);
            }
            last
        };
        if last && !self.shed.get() && self.fs.orphans.borrow().contains(&self.ino) && self.gone_later() && self.shed_later(self.ino) {
            return;
        }
        if last && self.fs.orphans.borrow_mut().remove(&self.ino) {
            self.fs.linkable.borrow_mut().remove(&self.ino);
            // 消したファイルの後片づけ (ブロックと inode を返す)。最後の参照がなくなったところ (unlinkat の中など) で動く
            let _p = crate::prof::span("extfs:release");
            let fs = &self.fs;
            fs.cutting.borrow_mut().remove(&self.ino);
            let res = fs.orphan_del(self.ino).and_then(|_| fs.read_inode(self.ino)).and_then(|mut r| if r.links() == 0 { fs.release(self.ino, &mut r) } else { Ok(()) });
            if res.is_err() || fs.maybe_flush(0).is_err() {
                println!("extfs: could not free orphan inode {}", self.ino);
            }
        }
    }
}

impl ExtInode {
    /// 名前のないこのファイルを返すのを、あとにまわすか (inode がキャッシュにないときも)
    fn gone_later(&self) -> bool {
        // 休んでいる CPU が、終わったプロセスのものを返すとちゅう (いまのプロセスがない) なら、眠れる人 (書き出しのスレッド) に
        if crate::proc::try_current().is_none() {
            return true;
        }
        let fs = &self.fs;
        match crate::proc::noio(|| fs.read_inode(self.ino)) {
            Ok(r) => r.links() == 0 && fs.put_off(self.ino, &r),
            Err(e) => e == -NOIO_EAGAIN,
        }
    }

    /// 消したファイル ino (orphans に入れた。だれも使っていない) の中身を、あとですこしずつ返してもらう。true ならたのんだ
    fn shed_later(&self, ino: u32) -> bool {
        crate::smp::holding() && !self.fs.ro && {
            crate::vfs::later(Rc::new(ExtInode::counted(&self.fs, ino)));
            true
        }
    }

    /// 作るたびに数え、Drop で減らす
    // [lockless]
    fn make(fs: &Rc<ExtFs>, ino: u32) -> InodeRef {
        // lockless-ok: 新しい Rc (まだだれも持っていない)
        Rc::new(ExtInode::counted(fs, ino))
    }

    // [lockless]
    fn counted(fs: &Rc<ExtFs>, ino: u32) -> ExtInode {
        // Rc<ExtFs> の数も帳簿の中で (いっしょに持つものも数を変える: fast_create と ExtInode の Drop)
        let _b = book();
        *fs.users.borrow_mut().entry(ino).or_insert(0) += 1;
        // lockless-ok: Rc<ExtFs> の数を変えるのは、みな帳簿 (book) の中か ext4 のロックをひとりで持って (ExtInode の Drop)
        ExtInode { fs: ManuallyDrop::new(fs.clone()), ino, meta: Cell::new(None), shed: Cell::new(false) }
    }

    fn at(&self, ino: u32) -> InodeRef {
        ExtInode::make(&self.fs, ino)
    }

    fn other(&self, i: &InodeRef) -> Result<u32, i64> {
        let o = i.as_any().downcast_ref::<ExtInode>().ok_or(-EXDEV)?;
        if o.fs.fs != self.fs.fs {
            return Err(-EXDEV);
        }
        Ok(o.ino)
    }

    fn raw(&self) -> Result<Raw, i64> {
        self.fs.read_inode(self.ino)
    }

    /// ブロックが 1 ページでないファイルを共有で写したもの (読んだ写し) の、foff のページにはじめて書く: 終わりまでの穴に、いま
    /// ブロックをとる (Linux の page_mkwrite。書き出すときにとると、場所がなければ、書いたものがなくなる)。中身は書き出すときに
    fn take_blocks(&self, foff: usize) -> Result<(), i64> {
        let (fs, bs) = (&self.fs, self.fs.bsize);
        self.not_swapfile()?;
        self.write_op(|| {
            let mut r = self.raw()?;
            if r.mode() & S_IFMT != S_IFREG {
                return Err(-ENODEV);
            }
            let end = (r.size() as usize).min(foff + PGSIZE).div_ceil(bs) as u64;
            let took = ((foff / bs) as u64..end).try_for_each(|lb| {
                let fresh = fs.map(self.ino, &mut r, lb, false)? == 0;
                let b = fs.map(self.ino, &mut r, lb, true)?;
                if fresh {
                    fs.modify_data_block_adopt(b, true, None, |_| ())?;
                }
                // 書いたのはいまの人 (書き出すときは、だれでもない)
                crate::blkcg::dirtied(fs.io, b, bs as u64);
                Ok(())
            });
            // とちゅうで場所がなくなっても、とった分は inode に
            r.touch();
            fs.write_inode(self.ino, &r)?;
            took
        })?;
        fs.mapped_write();
        Ok(())
    }

    /// スワップに使っている間は書けない (ETXTBSY)
    fn not_swapfile(&self) -> Result<(), i64> {
        const ETXTBSY: i64 = 26;
        if self.fs.swapfiles.borrow().contains(&self.ino) {
            return Err(-ETXTBSY);
        }
        Ok(())
    }

    /// 乗っている区画
    pub fn part(&self) -> crate::block::Part {
        *self.fs.disk
    }

    /// スワップファイルにする (swapon): ファイルのページがディスク (part の区画) のどこにあるかを
    /// (ファイルのページ, セクタ, ページ数) の並びで返す。穴や、まだ書いていないところ、
    /// 1 ページの中でブロックがとぎれているところがあれば EINVAL。
    /// 書きかけの中身を先にディスクへ出し、覚えているブロックは捨てる (このあとは直接読み書きされる)
    pub fn swap_map(&self) -> Result<Vec<(u64, u64, u64)>, i64> {
        let _e = fs_lock();
        let fs = &self.fs;
        fs.check_rw()?;
        let mut r = self.raw()?;
        if r.mode() & S_IFMT != S_IFREG {
            return Err(crate::why::inval());
        }
        // 眠って書いている書き出しのとちゅうなら、flush は書かずに戻る (まだディスクにないものがある)。ここでは待てない
        // (このあと r を使う): EBUSY
        if fs.flushing.get() != 0 || fs.late_writing() {
            return Err(-16);
        }
        fs.flush()?;
        let per = PGSIZE / fs.bsize;
        let spb = (fs.bsize / crate::block::SECTOR) as u64;
        let pages = r.size() / PGSIZE as u64;
        let mut out: Vec<(u64, u64, u64)> = Vec::new();
        let mut blocks = Vec::new();
        for pg in 0..pages {
            let first = fs.map_any(self.ino, &mut r, pg * per as u64)?;
            if first == 0 {
                return Err(crate::why::inval());
            }
            for k in 1..per as u64 {
                if fs.map_any(self.ino, &mut r, pg * per as u64 + k)? != first + k {
                    return Err(crate::why::inval());
                }
            }
            blocks.extend(first..first + per as u64);
            let sector = first * spb;
            match out.last_mut() {
                Some((p, s, n)) if *p + *n == pg && *s + *n * (PGSIZE / crate::block::SECTOR) as u64 == sector => *n += 1,
                _ => out.push((pg, sector, 1)),
            }
        }
        {
            let mut c = fs.cache.borrow_mut();
            for b in blocks {
                if c.busy(b) {
                    continue;
                }
                c.forget(b);
            }
        }
        Ok(out)
    }

    /// スワップに使っている印 (swapon で true、swapoff で false)
    pub fn set_swapfile(&self, on: bool) {
        let _e = fs_lock();
        // スワップファイルには書けない (ETXTBSY): 大きなロックなしの pwrite の許しも捨てる
        crate::vm::write_permit_drop(self.id());
        let mut s = self.fs.swapfiles.borrow_mut();
        if on {
            s.insert(self.ino);
        } else {
            s.remove(&self.ino);
        }
    }

    fn dir_only(&self) -> Result<(), i64> {
        // meta の覚えから (inode を読みなおさない)。読めなければ raw で EIO などを返す
        let m = self.meta();
        let mode = if m.mode != 0 { m.mode } else { self.raw()?.mode() };
        if mode & S_IFMT != S_IFDIR {
            return Err(-ENOTDIR);
        }
        Ok(())
    }

    fn update(&self, f: impl FnOnce(&mut Raw)) -> Result<(), i64> {
        self.fs.check_rw()?;
        let mut r = self.raw()?;
        f(&mut r);
        self.fs.write_inode(self.ino, &r)
    }

    /// 切りつめか fallocate で、中身を変えおわった: ページキャッシュ (vm.rs) にある分を捨てる。ページで持たない (ブロックが 1 ページで
    /// ない) なら、私有で写して読んだ人の写しも外す (vm::own_changed。どこが変わったかは見ない: ファイルのどこでも)
    fn content_changed(&self) {
        if self.fs.bsize == PGSIZE {
            crate::vm::file_changed(self.id());
        } else {
            crate::vm::own_changed(self.id(), 0, usize::MAX);
        }
    }

    /// fallocate の 1 回分 (ext4 のロックの中で): mode のことを at から、HOLD_NS くらいまで。答えは、どこまでしたか
    fn fallocate_from(&self, mode: u32, off: u64, at: u64, end: u64, modified: &dyn Fn() -> Result<(), i64>) -> Result<u64, i64> {
        const KEEP_SIZE: u32 = 0x01;
        const PUNCH_HOLE: u32 = 0x02;
        const ZERO_RANGE: u32 = 0x10;
        if at == off {
            self.not_swapfile()?;
            modified()?;
        }
        crate::vm::file_changed(self.id());
        let res = self.write_op(|| {
            let mut r = self.raw()?;
            if r.mode() & S_IFMT != S_IFREG {
                return Err(-EOPNOTSUPP);
            }
            self.cut_now(&mut r)?;
            r.touch();
            let (size, bs) = (r.size(), self.fs.bsize as u64);
            // extent のないファイル (ブロックの表) は、穴あけだけ
            if r.flags() & EXTENTS_FL == 0 && mode & PUNCH_HOLE == 0 {
                self.fs.write_inode(self.ino, &r)?;
                return Err(-EOPNOTSUPP);
            }
            let alloc = |r: &mut Raw, at: u64, end: u64| self.fs.ext_prealloc(self.ino, r, at / bs, end.div_ceil(bs)).map(|lb| (lb * bs).min(end));
            let res = match mode & !KEEP_SIZE {
                // 大きさより先は見ない。終わりは大きさのあるページの終わりまで (ext4_punch_hole)
                PUNCH_HOLE => {
                    let to = end.min(size.next_multiple_of(PGSIZE as u64));
                    self.punch_some(&mut r, at, to, |_, _, to| Ok(to)).map(|at| if at >= to { end } else { at })
                }
                // 0 にして (まるごとのブロックは外し、はしは中を 0 に)、穴になったところに未初期化のブロック
                ZERO_RANGE => self.punch_some(&mut r, at, end, alloc),
                _ => alloc(&mut r, at, end),
            };
            if let Ok(to) = res
                && mode & (KEEP_SIZE | PUNCH_HOLE) == 0
                && to > size
            {
                // 伸ばす: 終わりのブロックの、終わりの先を 0 に (写しで書いたものがあれば消える)
                self.fs.zero_gap(self.ino, &mut r, size as usize, to as usize);
                self.fs.late_grow(self.ino, size);
                r.set_size(to);
            }
            self.fs.write_inode(self.ino, &r)?;
            res
        });
        self.content_changed();
        res
    }

    /// [at, to) バイトに、はしから、HOLD_NS くらいまで穴をあける。すこしあけるごとに then (そのはじめと終わり。答えは、どこまで
    /// したか)。答えは、どこまでしたか
    fn punch_some(&self, r: &mut Raw, mut at: u64, to: u64, then: impl Fn(&mut Raw, u64, u64) -> Result<u64, i64>) -> Result<u64, i64> {
        let (fs, bs) = (&self.fs, self.fs.bsize as u64);
        let until = crate::timer::uptime_ns() + HOLD_NS;
        let mut first = true;
        while at < to && (first || crate::timer::uptime_ns() < until) {
            let span = || fs.span(r, at / bs, to.div_ceil(bs), true);
            let end = match if first { span() } else { crate::proc::noio(span) } {
                Ok(lb) => (lb * bs).next_multiple_of(PGSIZE as u64).min(to),
                // つぎに見るものがキャッシュにない: とちゅうまで (ready が、眠って読む)
                Err(e) if !first && e == -NOIO_EAGAIN => break,
                Err(e) => return Err(e),
            };
            // まるごとのページは、写しているところから外す (Linux の truncate_pagecache_range)
            let (a, b) = ((at as usize).div_ceil(PGSIZE), end as usize / PGSIZE);
            if a < b {
                crate::vm::drop_file_pages(self.id(), a, b - 1, false);
            }
            fs.punch(self.ino, r, at, end)?;
            let did = then(r, at, end)?;
            at = did;
            if did < end {
                break;
            }
            first = false;
        }
        Ok(at)
    }

    /// uncache の 1 回分: off から end バイトまでを、HOLD_NS くらい。答えは、つづきのはじめ (終わったら None)
    fn uncache_some(&self, off: u64, end: u64) -> Option<u64> {
        let _e = fs_lock();
        let fs = &self.fs;
        let mut r = self.raw().ok()?;
        if r.mode() & S_IFMT != S_IFREG || r.flags() & INLINE_DATA_FL != 0 {
            return None;
        }
        let (bs, size) = (fs.bsize as u64, r.size());
        // まるごと入るブロックだけ (かかっているだけのものは外さない: Linux と同じ)。終わりのブロックは、ファイルの終わりまで
        let (mut fb, stop) = (off.div_ceil(bs), end.min(size.next_multiple_of(bs)) / bs);
        let root = (r.flags() & EXTENTS_FL != 0).then(|| r.0[40..100].to_vec());
        let until = crate::timer::uptime_ns() + HOLD_NS;
        for k in 1.. {
            // 穴は飛ばし、extent はキャッシュにあるものだけ見る (大きな穴あきのファイルで、ロックを持ったまま回りつづけない)。
            // ブロックの表のファイル (ext2 / 3 の形) は 1 つずつ
            let n = match &root {
                Some(root) => {
                    let (b, n) = fs.ext_next_data(root, fb).ok()??;
                    fb = b;
                    n.min(CUT_BLOCKS / 16)
                }
                None => 1,
            };
            if fb >= stop {
                return None;
            }
            let p = fs.map(self.ino, &mut r, fb, false).ok()?;
            if p != 0 {
                (p..p + n.min(stop - fb)).for_each(|b| crate::workingset::forget(fs.fs, b));
                let mut c = fs.cache.borrow_mut();
                let have: Vec<u64> = c.map.range(p..p + n.min(stop - fb)).filter(|x| kalloc::refs(*x.1) <= 1).map(|x| *x.0).collect();
                for b in have {
                    // 写しているもの (参照が表だけでない) は外さない
                    if !c.busy(b) {
                        c.forget(b);
                    }
                }
            }
            fb += n;
            if (n > 64 || k % 64 == 0) && crate::timer::uptime_ns() >= until {
                break;
            }
        }
        Some(fb * bs)
    }

    /// 書きかえる操作: 終わったらディスクへ書き出す
    fn write_op<T>(&self, f: impl FnOnce() -> Result<T, i64>) -> Result<T, i64> {
        self.fs.check_rw()?;
        // このファイルを変えるあいだは、大きなロックなしの pwrite (vm::write_fast) をさせない (許しは書いたあとに
        // write_at がまた出す)。ロックなしで書いているものは、ここで終わるのを待つ
        crate::vm::write_permit_drop(self.id());
        let fs = &self.fs;
        // 眠ってディスクを待っている読みに、書いたことを知らせる (起きたらやりなおす)。この中の読みは眠らない
        fs.wgen.inc();
        fs.writing.inc();
        let had = fs.unwritten();
        let r = f();
        let fl = fs.maybe_flush(fs.unwritten().saturating_sub(had));
        fs.writing.dec();
        fs.wgen.inc();
        r.and_then(|v| fl.map(|_| v))
    }

    fn create_node(&self, name: &str, mode: u32, node: NewNode) -> Result<InodeRef, i64> {
        self.dir_only()?;
        let fs = &self.fs;
        // あれば EEXIST。なければ名前を入れるすき間も (なめるのは 1 度)
        let pr = fs.read_inode(self.ino)?;
        let slot = fs.new_slot(self.ino, &pr, name)?;
        // 変えられないディレクトリ (chattr +i) には作れない (Linux の may_create の inode_permission。許可が通ったときは
        // ここで: sysfile::parent_writable)
        if pr.flags() & IMMUTABLE_FL != 0 {
            return Err(-EPERM);
        }
        // 消したディレクトリには作れない (inode をとる前に)
        if pr.links() == 0 {
            return Err(-ENOENT);
        }
        let mode = node.type_bits() | (mode & 0o7777);
        let is_dir = matches!(node, NewNode::Dir);
        if is_dir && fs.dir_full(&pr) {
            return Err(-EMLINK);
        }
        fs.inode_room(&pr)?;
        let ino = fs.alloc_inode(fs.group_of(self.ino), is_dir)?;
        let mut r = fs.new_raw(mode, &pr);
        r.set_links(if is_dir { 2 } else { 1 });
        let long_link = matches!(&node, NewNode::Symlink(t) if t.len() >= 60);
        match &node {
            NewNode::Dev(ma, mi) | NewNode::Blk(ma, mi) if *ma < 256 && *mi < 256 => r.set_block(0, (ma << 8) | mi),
            NewNode::Dev(ma, mi) | NewNode::Blk(ma, mi) => r.set_block(1, crate::vfs::encode_dev((*ma, *mi)) as u32),
            NewNode::Symlink(t) if t.len() < 60 => {
                r.0[40..40 + t.len()].copy_from_slice(t.as_bytes());
                r.set_size(t.len() as u64);
            }
            _ => {}
        }
        if fs.extents && (matches!(node, NewNode::File | NewNode::Dir) || long_link) {
            ExtFs::ext_init_root(&mut r);
        }
        let made = (|| {
            fs.write_inode(ino, &r)?;
            match &node {
                NewNode::Dir => {
                    let blk = fs.map(ino, &mut r, 0, true)?;
                    let me = self.ino;
                    let end = if fs.csum { fs.bsize - DIR_TAIL } else { fs.bsize };
                    fs.modify_dir_block(ino, r.gen_no(), blk, |d| {
                        fs.init_dir_block(d);
                        put32(d, 0, ino);
                        put16(d, 4, 12);
                        d[6] = 1;
                        d[7] = fs.file_type(S_IFDIR);
                        d[8] = b'.';
                        put32(d, 12, me);
                        put16(d, 16, (end - 12) as u16);
                        d[18] = 2;
                        d[19] = fs.file_type(S_IFDIR);
                        d[20..22].copy_from_slice(b"..");
                    })?;
                    r.set_size(fs.bsize as u64);
                    fs.write_inode(ino, &r)?;
                }
                NewNode::Symlink(t) if long_link => {
                    fs.write_data(ino, &mut r, 0, t.as_bytes(), None)?;
                    fs.write_inode(ino, &r)?;
                }
                _ => {}
            }
            fs.add_entry_in(self.ino, pr, name, ino, mode, Some(slot))
        })();
        if let Err(e) = made {
            // 名前をつけられなかった (いっぱいなど): とった inode とブロックを返す
            r.set_links(0);
            fs.release(ino, &mut r)?;
            return Err(e);
        }
        if is_dir {
            fs.add_links(self.ino, 1)?;
        }
        Ok(self.at(ino))
    }

    /// O_TMPFILE: 名前のないふつうのファイル。はじめから orphan (消したが開いているもの) にしておくので、
    /// 最後に閉じたとき (や、いきなり電源が切れたあとのマウント) に片付く
    fn tmpfile_node(&self, mode: u32, linkable: bool) -> Result<InodeRef, i64> {
        self.dir_only()?;
        let fs = &self.fs;
        let pr = fs.read_inode(self.ino)?;
        if pr.flags() & IMMUTABLE_FL != 0 {
            return Err(-EPERM);
        }
        fs.inode_room(&pr)?;
        let ino = fs.alloc_inode(fs.group_of(self.ino), false)?;
        let mut r = fs.new_raw(S_IFREG | (mode & 0o7777), &pr);
        r.set_links(0);
        if fs.extents {
            ExtFs::ext_init_root(&mut r);
        }
        fs.orphan_add(ino, &mut r);
        fs.write_inode(ino, &r)?;
        fs.orphans.borrow_mut().insert(ino);
        if linkable {
            fs.linkable.borrow_mut().insert(ino);
        }
        Ok(self.at(ino))
    }

    fn unlink_node(&self, name: &str, rmdir: bool) -> Result<(), i64> {
        self.dir_only()?;
        if name == "." || name == ".." {
            return Err(crate::why::inval());
        }
        let fs = &self.fs;
        // 引いた場所をそのまま消す (なめるのは 1 度。索引つきなら葉を 1 つ)
        let dr = fs.dir_writable(self.ino)?;
        let (child, at) = fs.entry_at(self.ino, &dr, name)?.ok_or(-ENOENT)?;
        // 変えられない・足すだけのディレクトリからは消せない (Linux の may_delete)
        if dr.flags() & (IMMUTABLE_FL | APPEND_FL) != 0 {
            return Err(-EPERM);
        }
        let r = self.victim(child, rmdir)?;
        fs.remove_at(self.ino, dr, at, name)?;
        self.drop_victim(child, r)
    }

    /// このディレクトリの中の、消す (か rename で上書きする) もの child の inode。ディレクトリでないのに rmdir なら ENOTDIR、
    /// ディレクトリなのに rmdir でなければ EISDIR、中身のあるディレクトリは ENOTEMPTY
    fn victim(&self, child: u32, rmdir: bool) -> Result<Raw, i64> {
        let fs = &self.fs;
        let r = fs.read_inode(child)?;
        // 変えられないものと足すだけのものは消せない (Linux の may_delete。種類を見る前)
        if r.flags() & (IMMUTABLE_FL | APPEND_FL) != 0 {
            return Err(-EPERM);
        }
        let is_dir = r.mode() & S_IFMT == S_IFDIR;
        match (is_dir, rmdir) {
            (true, false) => return Err(-EISDIR),
            (false, true) => return Err(-ENOTDIR),
            (true, true) if !fs.is_empty_dir(child)? => return Err(-ENOTEMPTY),
            _ => {}
        }
        Ok(r)
    }

    /// このディレクトリの中の名前をなくした child (inode r) のリンクを減らす (ディレクトリなら、この親のものも)。0 に
    /// なれば、使われていなければ片づけ、使われていれば orphan に
    fn drop_victim(&self, child: u32, mut r: Raw) -> Result<(), i64> {
        let fs = &self.fs;
        let is_dir = r.mode() & S_IFMT == S_IFDIR;
        if is_dir {
            fs.add_links(self.ino, -1)?;
            r.set_links(0);
        } else {
            r.set_links(r.links().saturating_sub(1));
        }
        r.set_time(CTIME, now_ns());
        if r.links() == 0 {
            // 閉じたファイルの棚 (file::Shelf) に残っているものは、もう開きなおせない: 捨てる (ほかに開いている人が
            // いなければ、下で片づく)
            crate::file::shelf_forget((fs.fs, child as u64));
            // パスの覚えも (unlinkat が引けなかった書きかたのもの: 名前を変えたディレクトリの下の古いパスなど)
            crate::vfs::forget_ino((fs.fs, child as u64));
            let used = fs.users.borrow().get(&child).is_some_and(|&n| n > 0);
            if used || fs.put_off(child, &r) || fs.cutting.borrow().contains(&child) {
                // まだ開かれている (実行中のプログラムなど): 最後に閉じられたときに片付ける。すぐ返せないものは、呼び出しの終わりに
                fs.orphans.borrow_mut().insert(child);
                fs.orphan_add(child, &mut r);
                fs.write_inode(child, &r)?;
                if !used {
                    self.shed_later(child);
                }
                Ok(())
            } else {
                fs.release(child, &mut r)
            }
        } else {
            fs.write_inode(child, &r)
        }
    }

    /// white (RENAME_WHITEOUT): 元の項目を消すかわりに、新しい文字の装置の 0:0 に向けかえる (Linux の ext4_rename の
    /// whiteout)。答えはその inode
    fn rename_node(&self, old: &str, newdir: &InodeRef, new: &str, white: bool) -> Result<Option<InodeRef>, i64> {
        self.dir_only()?;
        let nd = self.other(newdir)?;
        let fs = &self.fs;
        let child = fs.find(self.ino, old)?;
        let r = fs.read_inode(child)?;
        let is_dir = r.mode() & S_IFMT == S_IFDIR;
        // 同じディレクトリの中なら、自分の下ではありえない (Linux の lock_rename と同じく、上へたどらない)
        if is_dir && nd != self.ino && fs.is_under(nd, child)? {
            return Err(crate::why::inval());
        }
        // 変えられない・足すだけのもの、そのディレクトリからは動かせず、変えられないディレクトリへは入れられない (Linux の
        // may_delete と may_create。先にあるものは victim が見る)
        if (fs.inode_flags(self.ino) | r.flags()) & (IMMUTABLE_FL | APPEND_FL) != 0 || fs.inode_flags(nd) & IMMUTABLE_FL != 0 {
            return Err(-EPERM);
        }
        // ほかの project のディレクトリへは動かせない (mv は写しなおす: 割りあてをすりぬけない)
        fs.same_project(nd, &r)?;
        // 先にあるものは、その項目をその場で動かすものに向けかえ (Linux の ext4_rename の ext4_setent: 名前もハッシュも
        // 変わらない)、元の項目を消してから、上書きされたもののリンクを減らす。前は先の名前を消して足しなおしていた
        // (すき間をさがして、ディレクトリのブロックを 3 度書く)
        let replaced = match fs.find(nd, new) {
            Ok(existing) if existing == child => return Ok(None),
            Ok(existing) => {
                if fs.inode_flags(nd) & APPEND_FL != 0 {
                    return Err(-EPERM);
                }
                let target = ExtInode::counted(fs, nd);
                let vr = target.victim(existing, is_dir)?;
                Some((target, existing, vr))
            }
            Err(e) if e == -ENOENT => {
                if is_dir && nd != self.ino && fs.dir_full(&fs.read_inode(nd)?) {
                    return Err(-EMLINK);
                }
                None
            }
            Err(e) => return Err(e),
        };
        // 印は先に作る: inode がなければ (ENOSPC)、名前も変えない
        let mut mark = None;
        if white {
            let dr = fs.read_inode(self.ino)?;
            fs.inode_room(&dr)?;
            let ino = fs.alloc_inode(fs.group_of(self.ino), false)?;
            let mut w = fs.new_raw(S_IFCHR, &dr);
            w.set_links(1);
            fs.write_inode(ino, &w)?;
            mark = Some((ino, w));
        }
        let put = if replaced.is_some() { fs.set_entry(nd, new, child, r.mode()) } else { fs.add_entry(nd, new, child, r.mode()) };
        if let Err(e) = put {
            if let Some((ino, w)) = &mut mark {
                w.set_links(0);
                fs.release(*ino, w)?;
            }
            return Err(e);
        }
        match &mark {
            Some((ino, w)) => fs.set_entry(self.ino, old, *ino, w.mode())?,
            None => fs.remove_entry(self.ino, old)?,
        }
        if is_dir && nd != self.ino {
            fs.set_dotdot(child, nd)?;
            fs.add_links(self.ino, -1)?;
            fs.add_links(nd, 1)?;
        }
        match replaced {
            Some((target, existing, vr)) => {
                fs.late_replaced(child);
                target.drop_victim(existing, vr)?;
            }
            None => {}
        }
        Ok(mark.map(|(ino, _)| self.at(ino)))
    }
}

impl ExtInode {
    /// old (このディレクトリ) と new (nd) の項目が指す inode を入れかえる。ディレクトリがほかの親へ移るなら、
    /// その .. と親のリンクの数も
    fn exchange_node(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        self.dir_only()?;
        let nd = self.other(newdir)?;
        let fs = &self.fs;
        let a = fs.find(self.ino, old)?;
        let b = fs.find(nd, new)?;
        if a == b {
            return Ok(());
        }
        let (ar, br) = (fs.read_inode(a)?, fs.read_inode(b)?);
        let (am, bm) = (ar.mode(), br.mode());
        let (adir, bdir) = (am & S_IFMT == S_IFDIR, bm & S_IFMT == S_IFDIR);
        if nd != self.ino && ((adir && fs.is_under(nd, a)?) || (bdir && fs.is_under(self.ino, b)?)) {
            return Err(crate::why::inval());
        }
        // どちらも消して作るのと同じ (Linux の may_delete を両方に)
        if (fs.inode_flags(self.ino) | fs.inode_flags(nd) | ar.flags() | br.flags()) & (IMMUTABLE_FL | APPEND_FL) != 0 {
            return Err(-EPERM);
        }
        fs.same_project(nd, &ar)?;
        fs.same_project(self.ino, &br)?;
        fs.set_entry(self.ino, old, b, bm)?;
        fs.set_entry(nd, new, a, am)?;
        if self.ino != nd {
            if adir {
                fs.set_dotdot(a, nd)?;
            }
            if bdir {
                fs.set_dotdot(b, self.ino)?;
            }
            if adir != bdir {
                let (gain, lose) = if adir { (nd, self.ino) } else { (self.ino, nd) };
                fs.add_links(gain, 1)?;
                fs.add_links(lose, -1)?;
            }
        }
        Ok(())
    }

    /// ブロックを放す操作 f を、ext4 のロックをひとりで持って。放したブロックのキャッシュのページを返すのと、そのキャッシュの片づけは、
    /// ロックを放してから: ext4 のロックはいっしょに持って (ロックなしの書きたしを止めない)、大きなロックも放して
    fn freeing<T>(&self, f: impl FnOnce() -> T) -> T {
        let (r, pages) = {
            let _e = fs_lock();
            {
                let mut c = self.fs.cache.borrow_mut();
                c.defer_put = Some(Vec::new());
                c.defer_forget = true;
            }
            let r = f();
            let mut c = self.fs.cache.borrow_mut();
            c.defer_forget = false;
            (r, c.defer_put.take().unwrap_or_default())
        };
        let fs = &*self.fs;
        crate::smp::unlocked(|| {
            pages.into_iter().for_each(kalloc::put);
            let _e = fs_lock_shared();
            fs.drain_forgets();
        });
        r
    }

    /// len バイトに切りつめる (伸ばす) の 1 回分。切りつめは HOLD_NS くらいまでで、のこりは cut(None) で (cut_blocks)。終わったら true
    fn cut(&self, len: Option<usize>) -> Result<bool, i64> {
        let id = self.id();
        // ページキャッシュ (vm.rs) のこのファイルのページは、ext4 のロックを取る前にいちど捨てておく (8 MiB で 2048 枚を表から
        // 抜くのに 0.9 ms: ロックの中でしていたとき、切りつめのあいだの 8 割)。ロックの中の file_changed はそのまま (書きこみの
        // 許しを取り消し、ロックなしで写しているものを待ち、そのあいだに入ったものだけを捨てる)。大きなロックも放して
        // (ロックなしの道のもの: 32 MiB の切りつめで 3〜4 ms。4 つのプロセスが大きく書いて切りつめると、大きなロックに並んだ)
        crate::smp::unlocked(|| crate::vm::forget_file(id));
        if !self.still_warm() {
            self.warm(Soon::Truncate(len.unwrap_or(0)));
        }
        self.freeing(|| {
            let _p = crate::prof::span("extfs:truncate");
            // 中身が変わる: ページキャッシュ (vm.rs) にある分を、前と後に捨てる
            crate::vm::file_changed(id);
            let r = self.not_swapfile().and_then(|_| self.write_op(|| self.cut_blocks(len)));
            self.content_changed();
            r
        })
    }

    /// cut の中身 (ext4 のロックの中で)。大きな切りつめは、先に大きさを変えて orphan の並びに入れてから、後ろからすこしずつ外す
    /// (Linux の ext4_setattr と ext4_truncate): 見えるのは前か後の大きさだけで、電源が切れても、次のマウントが外しおわる
    fn cut_blocks(&self, len: Option<usize>) -> Result<bool, i64> {
        let (fs, ino) = (&self.fs, self.ino);
        let mut r = self.raw()?;
        if r.mode() & S_IFMT != S_IFREG {
            return Err(if r.mode() & S_IFMT == S_IFDIR { -EISDIR } else { -EINVAL });
        }
        let size = r.size() as usize;
        let len = len.unwrap_or(size);
        if len != size {
            self.cut_now(&mut r)?;
        }
        let on = fs.cutting.borrow().contains(&ino);
        let mut done = Ok(true);
        // 大きさが同じでも、終わりの先にとってあるもの (FALLOC_FL_KEEP_SIZE) は外す (Linux の ext4_setattr と同じ)
        if on || len < size || len == size && r.flags() & EXTENTS_FL != 0 && fs.tail(&r, len.div_ceil(fs.bsize) as u64)?.is_some() {
            if !on {
                // 読めなければ、まだ何も変えていない
                fs.zero_tail(ino, &mut r, len)?;
                fs.late_cut(ino, len as u64);
            }
            done = self.trim(&mut r, len, crate::timer::uptime_ns() + HOLD_NS);
            if done != Ok(false) {
                // しくじっても終わり: 大きさはそのままで、放したところまでを書く (Linux も)
                fs.cut_done(ino, &mut r)?;
            } else if !on {
                if !fs.orphans.borrow().contains(&ino) {
                    fs.orphan_add(ino, &mut r);
                }
                fs.cutting.borrow_mut().insert(ino);
            }
        } else if len > size {
            // 伸ばす: 終わりのブロックの、終わりの先を 0 に (写しで書いたものがあれば消える)
            fs.zero_gap(ino, &mut r, size, len);
            fs.late_grow(ino, size as u64);
        }
        if !on {
            r.set_size(len as u64);
            r.touch();
        }
        fs.write_inode(ino, &r)?;
        done
    }

    /// len バイトから先のブロックを、後ろから、時刻 until まで外す (Linux の ext4_truncate も、葉ごとにトランザクションを分ける)。
    /// みな外したら true
    fn trim(&self, r: &mut Raw, len: usize, until: u64) -> Result<bool, i64> {
        let fs = &self.fs;
        let (keep, per) = (len.div_ceil(fs.bsize) as u64, (PGSIZE / fs.bsize).max(1) as u64);
        for n in 0.. {
            // つぎに見るものがキャッシュになければ、とちゅうまで (touch が、眠って読む)。木がこわれていれば、trunc_blocks が答える
            let tail = || fs.tail(r, keep);
            let k = match if n == 0 || until == u64::MAX { tail() } else { crate::proc::noio(tail) } {
                Ok(k) => k.map_or(keep, |k| (k / per * per).max(keep)),
                Err(e) if n > 0 && e == -NOIO_EAGAIN => break,
                Err(_) => keep,
            };
            // 写しているところから、なくなるページを外す (vm.rs。残るページの終わりの先は、zero_tail が 0 に: 写しにも映る)
            let at = if k == keep { len } else { k as usize * fs.bsize };
            crate::vm::drop_file_pages(self.id(), at.div_ceil(PGSIZE), usize::MAX, true);
            fs.trunc_blocks(self.ino, r, k)?;
            if k == keep {
                return Ok(true);
            }
            if crate::timer::uptime_ns() >= until {
                break;
            }
        }
        Ok(false)
    }

    /// 切りつめのとちゅうなら、のこりを、ゆずりながら外しおわる: 切りつめた人も、そのあいだに中身を変えにきた人も (Linux は、
    /// 切りつめおわるまで i_rwsem で待たせる)
    fn finish(&self) -> Result<(), i64> {
        while self.touch(Soon::Truncate(0)) && !self.cut(None)? {
            crate::proc::give_way();
        }
        Ok(())
    }

    /// finish を、ext4 のロックを持ったまま (中身を変えるところ。ふつうは ready がもう終わらせている)
    fn cut_now(&self, r: &mut Raw) -> Result<(), i64> {
        if !self.fs.cutting.borrow().contains(&self.ino) {
            return Ok(());
        }
        let done = self.trim(r, r.size() as usize, u64::MAX);
        self.fs.cut_done(self.ino, r)?;
        self.fs.write_inode(self.ino, r)?;
        done.map(|_| ())
    }

    /// ready の、読んでおくところ。答えは、切りつめのとちゅうか
    fn touch(&self, what: Soon) -> bool {
        crate::vm::free_room(0);
        if what.changes() {
            if matches!(what, Soon::Write(..)) {
                crate::blkcg::pace(self.fs.io);
            }
            self.fs.make_room(3);
        }
        self.warm(what)
    }

    /// what の読むものを、眠って読んでおく (ExtFs::ready)。読みおわってから大きなロックを放すと、また捨てられるかもしれない: 書きかえる
    /// 操作は、放したあとに、もう 1 度呼ぶ (書きかえているとちゅうでは眠れず、大きなロックを持ったままディスクを待つ。答えないディスク
    /// なら、機械じゅうが何秒も止まる)。答えは touch と同じ
    fn warm(&self, what: Soon) -> bool {
        let on = Cell::new(false);
        crate::proc::io_restart(|| {
            let _e = fs_lock();
            on.set(self.fs.cutting.borrow().contains(&self.ino));
            let _ = self.fs.ready(self.ino, what);
        });
        self.fs.warmed.set((crate::smp::turn(), self.ino));
        on.get()
    }

    /// このファイルを warm してから、自分が大きなロックを 1 度放しただけで、そのあいだにだれも持たなかったか (捨てるのは持つ人だけ)
    fn still_warm(&self) -> bool {
        self.fs.warmed.get() == (crate::smp::turn().wrapping_sub(1), self.ino)
    }

    /// write_at と write_append (off が None: 書きはじめは ext4 のロックの中で読んだ終わり。Linux の generic_write_checks が
    /// i_rwsem の中で O_APPEND の位置を決めるのと同じ)。答えは (書いた数, 書きはじめ)
    /// atomic なら (RWF_ATOMIC: write_atomic がたしかめた、ブロック 1 つにちょうど重なる書きこみ)、ブロックのキャッシュに
    /// 書いたそのブロックを、すぐ 1 つのコマンドでディスクへも書く (Linux の ext4 の DIO の REQ_ATOMIC。キャッシュの
    /// ブロックは書き残しのまま: あとの書き出しは同じ中身をまた書くだけ)
    fn write_impl(&self, off: Option<usize>, buf: &[u8], atomic: bool) -> Result<(usize, usize), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:write");
        // 中身が変わる。ブロックが 1 ページなら、ページキャッシュ (vm.rs) のページはブロックのキャッシュのページそのもので、
        // その場で書きかわる: そのまま版をあたらしくし、書いたページも入れる (Linux と同じく、書いたものはページキャッシュに
        // ある)。でなければ (読んだ写し)、書く前と後に捨てる (書いているあいだに読まれたものも)
        let id = self.id();
        let in_place = self.fs.bsize == PGSIZE;
        if in_place {
            crate::vm::file_writing(id);
        } else {
            crate::vm::file_changed(id);
        }
        let mut pages = Vec::new();
        let mut size0 = 0;
        // 書いたあとの inode が、この tick のうちの書きかえで変わらないもの (setuid / setgid なし) なら、その時刻
        let mut quiet = None;
        // 書きはじめ (O_APPEND なら、ext4 のロックの中で読んだ終わり: 大きなロックなしの書きたしとかさならない)
        let mut at = off.unwrap_or(0);
        let r = self.not_swapfile().and_then(|_| self.write_op(|| {
            let mut r = self.raw()?;
            match r.mode() & S_IFMT {
                S_IFREG => {}
                S_IFDIR => return Err(-EISDIR),
                _ => return Err(crate::why::inval()),
            }
            // 変えられないファイルは、前に開いた口からも書けない (Linux の ext4_generic_write_checks)
            if r.flags() & IMMUTABLE_FL != 0 {
                return Err(-EPERM);
            }
            self.cut_now(&mut r)?;
            size0 = r.size() as usize;
            // 足すだけのファイル (chattr +a) は、どの口のどの位置への書きこみも終わりに足す (Linux の iocb_flags の
            // IS_APPEND: O_APPEND のない前の口も pwrite も)
            at = if r.flags() & APPEND_FL != 0 { size0 } else { off.unwrap_or(size0) };
            let before = r.clone();
            let res = self.fs.write_data(self.ino, &mut r, at, buf, in_place.then_some(&mut pages));
            // inode が 1 バイトも変わらなければ (同じ tick の中で、大きさもブロックの場所も変わらない書きかえ) 書かない:
            // 書くと inode のブロックをジャーナルに入れ、meta の覚え (と stat の覚え、statc.rs) を捨てて読みなおすことになる。
            // Linux も時刻が変わったときだけ inode を書く (file_update_time、inode_needs_update_time)
            if r.0 != before.0 {
                self.fs.put_inode(self.ino, &r, r.same_but_times(&before))?;
            }
            // ちぎれずに書く: 書いたブロック (穴や未初期化なら、いまとったもの) へ。放したブロックはコミットまで取らない
            // (Cache::freed) ので、中身をメタデータより先に書いてよい
            let res = match res {
                Ok(n) if atomic && n == buf.len() => {
                    let b = self.fs.map(self.ino, &mut r, (at / self.fs.bsize) as u64, false)?;
                    if b == 0 {
                        return Err(-EIO);
                    }
                    let w = crate::blkcg::paid(|| crate::block::write_atomic(&self.fs.disk, b * (self.fs.bsize / crate::block::SECTOR) as u64, buf));
                    if w.is_ok() {
                        self.fs.cache.borrow_mut().fresh.remove_range(b, b + 1, |_, _| ());
                    }
                    w.map(|_| n)
                }
                Ok(_) if atomic => Err(-EIO),
                res => res,
            };
            let (ctime, mtime) = (r.time(CTIME), r.time(MTIME));
            if res.is_ok() && r.mode() & 0o6000 == 0 && r.flags() & (IMMUTABLE_FL | APPEND_FL | INLINE_DATA_FL) == 0 && ctime == mtime {
                quiet = Some(mtime);
            }
            res
        }));
        if in_place {
            // まだブロックのキャッシュのページそのものか (書いたあとの flush のあいだに捨てられていないか)
            let pages: Vec<(usize, *mut u8)> = {
                let c = self.fs.cache.borrow();
                pages
                    .into_iter()
                    .filter_map(|(lb, b, p)| {
                        if c.map.get(&b) == Some(&p) {
                            Some((lb as usize, p))
                        } else {
                            kalloc::put(p);
                            None
                        }
                    })
                    .collect()
            };
            // 書きかわったところ: 終わりの先から書いたなら、もとの終わりから (zero_gap が 0 にする)
            let (first, end) = (at.min(size0) / PGSIZE, (at + buf.len()).div_ceil(PGSIZE));
            crate::vm::file_written(id, crate::vm::meta_ver(&self.meta()), first, end.saturating_sub(1), pages);
            // この tick のうちに、いまの大きさの中を書きかえるだけなら、大きなロックなしで書いてよい (vm::write_fast)。
            // IN_MODIFY を見張っているもの (ふつうの道ができごとを出す) や RWF_DONTCACHE があるときはしない
            if let (Ok(_), Some(at)) = (&r, quiet)
                && !crate::proc::dontcache_on()
                && !crate::vfs::notify::modify_watched()
            {
                crate::vm::write_permit(id, at);
            }
        } else {
            // 私有で写して読んだ人にも映るように、読んだ写しを外す (vm::own_changed)。終わりの先から書いたなら、もとの終わりから
            let (first, end) = (at.min(size0) / PGSIZE, (at + buf.len()).div_ceil(PGSIZE));
            crate::vm::own_changed(id, first, end.saturating_sub(1));
        }
        r.map(|n| (n, at))
    }
}

impl Inode for ExtInode {
    fn others(&self, rc: usize) -> bool {
        let _e = fs_lock_shared();
        let _b = book();
        rc > 1 || self.fs.users.borrow().get(&self.ino).is_some_and(|&n| n > 1)
    }

    fn holds_data(&self) -> bool {
        true
    }
    fn ready(&self, what: Soon) {
        if self.touch(what) && matches!(what, Soon::Write(..) | Soon::Truncate(_) | Soon::Punch(..)) && self.finish().is_ok() {
            self.touch(what);
        }
    }

    fn ready_again(&self, what: Soon) {
        self.warm(what);
    }

    fn getxattr(&self, name: &str) -> Result<Vec<u8>, i64> {
        let _e = fs_lock();
        let (index, n) = xa_name(name)?;
        let (ib, bl, _) = self.fs.xa_load(&self.raw()?)?;
        ib.iter().chain(bl.iter()).find(|x| x.index == index && x.name == n).map(|x| x.value.clone()).ok_or(-ENODATA)
    }

    fn setxattr(&self, name: &str, value: Option<&[u8]>, flags: u32) -> Result<(), i64> {
        let _e = fs_lock();
        let (index, n) = xa_name(name)?;
        self.write_op(|| self.fs.xa_set(self.ino, index, &n, value, flags))
    }

    /// inode の中のもの、それからブロックのもの (Linux の ext4_listxattr)。名前空間を持たないもの (system.data など) は出さない
    fn listxattr(&self) -> Result<Vec<String>, i64> {
        let _e = fs_lock();
        let (ib, bl, _) = self.fs.xa_load(&self.raw()?)?;
        Ok(ib
            .iter()
            .chain(bl.iter())
            .filter_map(|x| {
                let p = match x.index {
                    1 => "user.",
                    4 => "trusted.",
                    6 => "security.",
                    _ => return None,
                };
                Some(alloc::format!("{}{}", p, String::from_utf8_lossy(&x.name)))
            })
            .collect())
    }

    fn may_have_xattrs(&self) -> bool {
        let _e = fs_lock();
        self.raw().is_ok_and(|r| self.fs.has_xattrs(&r))
    }

    fn id(&self) -> (usize, u64) {
        (self.fs.fs, self.ino as u64)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn meta(&self) -> Meta {
        let _e = fs_lock();
        let ver = self.fs.meta_ver.get();
        if let Some((v, m)) = self.meta.get()
            && v == ver
        {
            return m;
        }
        if let Some(m) = self.fs.metas.borrow().get(&self.ino) {
            self.meta.set(Some((ver, *m)));
            return *m;
        }
        // 覚え (metas) になかったものだけ (あれば BTreeMap を 1 度引くだけ)
        let _p = crate::prof::span("extfs:meta");
        let Ok(r) = self.raw() else {
            return Meta { ino: self.ino as u64, mode: 0, nlink: 0, uid: 0, gid: 0, size: 0, rdev: 0, blocks: 0, mtime: 0, ctime: 0, atime: 0, btime: None };
        };
        let m = meta_of(self.ino, &r, self.fs.bsize);
        let mut c = self.fs.metas.borrow_mut();
        if c.len() >= METAS_MAX {
            c.clear();
        }
        c.insert(self.ino, m);
        self.meta.set(Some((ver, m)));
        m
    }

    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        let n = self.fault_read(off, buf, &crate::vfs::FaultRa { want: 1, ..crate::proc::read_hint() })?;
        if self.fs.bsize != PGSIZE {
            crate::vm::own_read(self.id(), off, &mut buf[..n]);
        }
        Ok(n)
    }

    /// WILLNEED: off から len バイト (0 なら終わりまで) を、眠って読んでおく (Linux の force_page_cache_ra)。ahead_room まで。
    /// 入れものの memory.max と io.max は、とちゅうでも守る (1 度に頼んで、上限より多く先に読まない)
    fn fadvise(&self, advice: u64, off: u64, len: u64) {
        const WILLNEED: u64 = 3;
        if advice != WILLNEED {
            return;
        }
        let bs = self.fs.bsize as u64;
        let end = if len == 0 { u64::MAX } else { off.saturating_add(len) }.div_ceil(bs);
        let (mut fb, step) = (off / bs, AHEAD_MAX as u64 / bs);
        for _ in 0..(self.fs.ahead_room() as u64).div_ceil(step) {
            crate::vm::free_room(AHEAD_MAX);
            let more = crate::proc::io_sleepable(|| {
                let _e = fs_lock();
                let mut r = self.raw().ok()?;
                let to = end.min(r.size().div_ceil(bs)).min(fb + step);
                (r.mode() & S_IFMT == S_IFREG && r.flags() & INLINE_DATA_FL == 0 && fb < to).then(|| self.fs.read_around(self.ino, &mut r, (fb, to)))
            });
            crate::proc::give_way();
            let me = crate::proc::current();
            if more.is_none() || me.killed || crate::signal::fatal_pending(me) {
                break;
            }
            fb += step;
        }
    }

    fn fault_read(&self, off: usize, buf: &mut [u8], ra: &crate::vfs::FaultRa) -> Result<usize, i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:read");
        if self.fs.disk.gone() {
            return Err(-EIO);
        }
        let r = self.raw()?;
        match r.mode() & S_IFMT {
            S_IFREG => self.fs.read_data_raw(self.ino, r, off, buf, ra),
            S_IFDIR => Err(-EISDIR),
            _ => Err(crate::why::inval()),
        }
    }

    // [lockless]
    fn fast_stat(&self) -> bool {
        true
    }

    // [lockless]
    fn marks(&self) -> Option<&core::sync::atomic::AtomicU8> {
        Some(&self.fs.marks)
    }

    /// いまの Meta (覚えか、キャッシュにある inode のブロックから。ディスクを読むなら None)。ext4 のロックをいっしょに持って
    // [lockless]
    fn fast_meta(&self) -> Option<Meta> {
        let _e = fs_lock_shared();
        crate::proc::noio(|| self.fs.meta_now(self.ino))
    }

    /// 同じ inode の新しい ExtInode (数は帳簿の中で: ExtInode::counted) と、いまの Meta (覚えか、キャッシュにある inode の
    /// ブロックから。ディスクを読むなら None)。作る・消すの fastdir と同じく ext4 のロックをいっしょに持って
    // [lockless]
    fn fast_dup(&self) -> Option<(InodeRef, Meta)> {
        let _e = fs_lock_shared();
        let m = crate::proc::noio(|| self.fs.meta_now(self.ino))?;
        Some((ExtInode::make(&self.fs, self.ino), m))
    }

    /// 書きたし (ExtFs::fast_append)。作る・消すの fastdir と同じく ext4 のロックをいっしょに持って。IN_MODIFY の見張りの
    /// 数と、終わりを読んでから書くもの (file::SlowAppend) の数はロックを取ってから見る (どちらも数を足してから ext4 の
    /// ロックをひとりで取り、いっしょに持っているものが終わるのを待つ: あとから来るものはふつうの道へ)。O_APPEND の
    /// write のふつうの道は、ext4 のロックの中で終わりを読む (write_append) ので、かさならない
    // [lockless]
    fn fast_append(&self, off: Option<usize>, buf: &[u8]) -> Option<(usize, usize)> {
        let _e = fs_lock_shared();
        if crate::file::MODIFY_WATCHED.load(Ordering::SeqCst) != 0 || crate::file::SLOW_APPENDS.load(Ordering::SeqCst) != 0 {
            crate::file::FAST_WRITE.count(4);
            return None;
        }
        self.fs.fast_append(self.ino, off, buf)
    }

    /// 落とすとき (Drop for ExtInode) にすることが、数を減らすだけのもの。消した名前 (orphans) は、ひとりで持つ ext4 の
    /// ロックの中か、だれも使っていないときだけ増える (fast_unlink) ので、いっしょに持っているあいだは変わらない
    // [lockless]
    fn fast_release(&self) -> Option<crate::smp::FsGuard> {
        let e = fs_lock_shared();
        (!self.fs.orphans.still().contains(&self.ino)).then_some(e)
    }

    // [lockless]
    fn write_closed(&self) {
        let _e = fs_lock_shared();
        self.fs.resv_close(self.ino);
        self.fs.late_closed(self.ino);
    }

    fn path_cacheable(&self) -> bool {
        true
    }

    // [lockless]
    fn page_cacheable(&self) -> bool {
        true
    }

    /// foff のブロックがブロックのキャッシュにあるか (mincore。読みこまない)。穴は false
    /// FILEID_INO32_GEN (1: inode の番号と generation の 8 バイト)。親つきは FILEID_INO32_GEN_PARENT (2: 親のものも 16
    /// バイト)。Linux の export_encode_fh
    fn encode_fh(&self, parent: Option<&InodeRef>) -> Option<(i32, Vec<u8>)> {
        let _e = fs_lock();
        let mut v = Vec::with_capacity(16);
        v.extend_from_slice(&self.ino.to_le_bytes());
        v.extend_from_slice(&self.raw().ok()?.gen_no().to_le_bytes());
        let Some(p) = parent else { return Some((1, v)) };
        let pino = self.other(p).ok()?;
        v.extend_from_slice(&pino.to_le_bytes());
        v.extend_from_slice(&self.fs.read_inode(pino).ok()?.gen_no().to_le_bytes());
        Some((2, v))
    }

    fn can_decode_fh(&self) -> (bool, bool) {
        (true, true)
    }

    /// Linux の ext4_fh_to_dentry と ext4_nfs_get_inode (EXT4_IGET_HANDLE): 種類は 1 か 2、予約された番号 (根の 2 は
    /// よい) と数をこえるもの、使っていない・消したもの (リンクが 0)、generation がちがうものは ESTALE
    fn decode_fh(&self, _me: &InodeRef, ty: i32, fh: &[u8]) -> Result<(InodeRef, Option<String>), i64> {
        const ESTALE: i64 = 116;
        if !matches!(ty, 1 | 2) || fh.len() < 8 {
            return Err(-ESTALE);
        }
        let ino = u32::from_le_bytes(fh[0..4].try_into().unwrap());
        let generation = u32::from_le_bytes(fh[4..8].try_into().unwrap());
        let _e = fs_lock();
        let (first, count) = {
            let sb = self.fs.sb.borrow();
            (u32_at(&sb, 84).max(11), u32_at(&sb, 0))
        };
        if ino == 0 || (ino < first && ino != 2) || ino > count {
            return Err(-ESTALE);
        }
        let r = self.fs.read_inode(ino).map_err(|_| -ESTALE)?;
        if r.mode() == 0 || r.links() == 0 || (generation != 0 && r.gen_no() != generation) {
            return Err(-ESTALE);
        }
        Ok((self.at(ino), None))
    }

    fn resident(&self, foff: usize) -> Option<bool> {
        let _e = fs_lock();
        let mut r = self.raw().ok()?;
        if r.mode() & S_IFMT != S_IFREG || r.flags() & INLINE_DATA_FL != 0 {
            return None;
        }
        let bs = self.fs.bsize;
        let (lb, last) = ((foff / bs) as u64, r.size().div_ceil(bs as u64));
        for lb in lb..(lb + (PGSIZE / bs).max(1) as u64).min(last).max(lb + 1) {
            let b = self.fs.map(self.ino, &mut r, lb, false).ok()?;
            if b == 0 || !self.fs.cached(b) {
                return Some(false);
            }
        }
        Some(true)
    }

    fn cache_bits(&self, w: &mut crate::vfs::CacheBits) -> u64 {
        use crate::vfs::CacheBits;
        let _e = fs_lock();
        let Ok(mut r) = self.raw() else { return u64::MAX };
        if r.mode() & S_IFMT != S_IFREG || r.flags() & INLINE_DATA_FL != 0 {
            return u64::MAX;
        }
        let per = (PGSIZE / self.fs.bsize).max(1) as u64;
        let (mut lb, end, eof) = (w.from * per, w.end() * per, r.size().div_ceil(self.fs.bsize as u64));
        let (ext, room) = (r.flags() & EXTENTS_FL != 0, crate::workingset::room());
        while lb < end {
            // 次のデータ (穴と未初期化の extent は飛ばす)。ブロックの表のものは 1 つずつ
            let data = if ext { self.fs.ext_next_data(&r.0[40..100], lb).ok().flatten() } else { (lb < eof).then_some((lb, 1)) };
            let Some((b, _)) = data else { return u64::MAX };
            if b >= end {
                return b / per;
            }
            let run = if ext { self.fs.ext_lookup(&r, b).map(|(p, n, _)| (p, n.min(end - b))) } else { self.fs.map(self.ino, &mut r, b, false).map(|p| (p, 1)) };
            let Ok((p, n)) = run else { return u64::MAX };
            if p != 0 {
                let c = self.fs.cache.borrow();
                let page = |k: u64| (k - p + b) / per;
                c.map.range(p..p + n).for_each(|(&k, _)| w.set(CacheBits::HAVE, page(k)));
                if crate::workingset::any() {
                    for (k, recent) in (p..p + n).filter_map(|k| crate::workingset::shadow(self.fs.fs, k, room).map(|r| (k, r))) {
                        w.set(CacheBits::EVICTED, page(k));
                        if recent {
                            w.set(CacheBits::RECENT, page(k));
                        }
                    }
                }
                c.data.range(p..p + n).for_each(|&k| w.set(CacheBits::DIRTY, page(k)));
                c.writeback.within(p, p + n).flat_map(|(s, e)| s..e).for_each(|k| w.set(CacheBits::WRITEBACK, page(k)));
            }
            lb = b + n.max(1);
        }
        end / per
    }

    /// ファイルの foff のページそのもの: ブロックのキャッシュのページ (ブロックが 1 ページのとき。参照をひとつ足して)。
    /// 穴 (と未初期化のブロック) は None。alloc なら、ブロックをとって (写しの穴のページを引きとって: adopt_hole)
    /// 書き出す印をつけ、更新時刻をいまに (写しに書くとき: Linux の page_mkwrite)。終わりの先 (同じページの中) は 0 に
    fn page_frame(&self, foff: usize, alloc: bool, ra: &crate::vfs::FaultRa) -> Result<Option<*mut u8>, i64> {
        let _p = crate::prof::span("extfs:page_frame");
        let _e = fs_lock();
        if self.fs.bsize != PGSIZE || foff % PGSIZE != 0 {
            return Err(-ENODEV);
        }
        let lb = (foff / PGSIZE) as u64;
        if !alloc {
            let g0 = self.fs.wgen.get();
            let mut r = self.raw()?;
            if r.mode() & S_IFMT != S_IFREG || r.flags() & INLINE_DATA_FL != 0 {
                return Err(-ENODEV);
            }
            let b = self.fs.map(self.ino, &mut r, lb, false)?;
            if b == 0 {
                return Ok(None);
            }
            if !crate::proc::noio_on() && !self.fs.cached(b) {
                let w = self.fs.window(self.ino, &mut r, lb, ra);
                self.fs.read_around(self.ino, &mut r, w);
            }
            // まわりを読んで眠っているあいだに書かれていたら、b がまだこのファイルのものかわからない
            if self.fs.wgen.get() != g0 {
                return Err(-crate::vfs::ERETRY);
            }
            let p = self.fs.frame(b)?;
            let size = r.size() as usize;
            if foff < size && size - foff < PGSIZE {
                unsafe { core::ptr::write_bytes(p.add(size - foff), 0, PGSIZE - (size - foff)) };
            }
            return Ok(Some(p));
        }
        self.not_swapfile()?;
        self.write_op(|| {
            let mut r = self.raw()?;
            if r.mode() & S_IFMT != S_IFREG || r.flags() & INLINE_DATA_FL != 0 {
                return Err(-ENODEV);
            }
            let fresh = self.fs.map(self.ino, &mut r, lb, false)? == 0;
            let b = self.fs.map(self.ino, &mut r, lb, true)?;
            let p = self.fs.modify_data_block_adopt(b, fresh, Some((self.ino, lb)), |d| d.as_mut_ptr())?;
            kalloc::get(p);
            r.touch();
            self.fs.write_inode(self.ino, &r)?;
            Ok(Some(p))
        })
    }

    /// 書きたし (fast_append) は ext4 のロックをいっしょに持つ
    fn size_held(&self, f: &mut dyn FnMut(usize)) {
        let _e = fs_lock();
        f(self.meta().size as usize)
    }

    /// 写しで foff のページに書いた: そのブロックに書き出す印 (ディスクへは flush で直接)。touch なら更新時刻もいまに。
    /// flush の中 (vm::sync_shared) からも呼ばれるので、ここでは flush しない
    fn page_written(&self, foff: usize, touch: bool) -> Result<(), i64> {
        let _e = fs_lock();
        self.fs.check_rw()?;
        if self.fs.bsize != PGSIZE {
            return if touch { self.take_blocks(foff) } else { Ok(()) };
        }
        let mut r = self.raw()?;
        if r.mode() & S_IFMT != S_IFREG {
            return Err(-ENODEV);
        }
        let b = self.fs.map(self.ino, &mut r, (foff / PGSIZE) as u64, false)?;
        if b != 0 {
            let mut c = self.fs.cache.borrow_mut();
            if c.map.contains_key(&b) {
                c.dirty.remove(&b);
                c.times.remove(&b);
                // きれいなページに、写しではじめて書いた (touch): 書いた人の数に
                if c.data.insert(b) && touch {
                    crate::blkcg::dirtied(c.disk, b, c.bsize);
                }
            }
        }
        if touch {
            r.touch();
            self.fs.put_inode(self.ino, &r, true)?;
            self.fs.mapped_write();
        }
        Ok(())
    }

    /// posix_fadvise の DONTNEED: off から len バイト (0 なら終わりまで) のブロックを、まだ書いていなければキャッシュから
    /// 外す (そのあとの RWF_NOWAIT は EAGAIN: Linux と同じ)
    fn uncache(&self, off: u64, len: u64) {
        // ブロックの表のファイルは、はじめの 4 GiB まで (穴を飛ばせない)
        let most = {
            let _e = fs_lock();
            if self.raw().is_ok_and(|r| r.flags() & EXTENTS_FL != 0) { u64::MAX } else { 4 << 30 }
        };
        let end = off.saturating_add(if len == 0 { most } else { len.min(most) });
        let mut at = off;
        while let Some(next) = self.uncache_some(at, end) {
            at = next;
            crate::proc::give_way();
        }
    }

    /// Linux の ext4_fiemap (iomap_fiemap の、ディスクの木を読むところ)。ふつうのファイルとディレクトリだけ
    fn fiemap(&self, xattr: bool, from: u64, to: u64) -> Option<Result<(Vec<crate::vfs::Piece>, u64), i64>> {
        const INLINE: u32 = 0x200;
        let fs = &self.fs;
        let bs = fs.bsize as u64;
        let r = crate::proc::io_restart(|| {
            let _e = fs_lock();
            let r = self.raw()?;
            if !matches!(r.mode() & S_IFMT, S_IFREG | S_IFDIR) {
                return Ok(None);
            }
            // inode の中のもの (拡張属性、inline_data) の場所。拡張属性のは、Linux の ext4_iomap_xattr_fiemap と同じく、
            // ブロックの中の inode の位置を足さない
            let (b, off) = fs.inode_loc(self.ino);
            let one = |physical: u64, len: u64, flags: u32| if from < len { vec![crate::vfs::Piece { logical: 0, physical, len, flags }] } else { Vec::new() };
            if xattr {
                return Ok(Some((match fs.xa_ibody(&r) {
                    Some((s, e)) if u32_at(&r.0, s) == XATTR_MAGIC => one(b * bs + s as u64, (e - s) as u64, INLINE),
                    _ if ExtFs::xa_block_of(&r) != 0 => one(ExtFs::xa_block_of(&r) * bs, bs, 0),
                    _ => Vec::new(),
                }, to)));
            }
            if r.flags() & INLINE_DATA_FL != 0 {
                return Ok(Some((one(b * bs + off as u64 + 40, r.size(), INLINE), to)));
            }
            let (mut out, next) = fs.pieces(&r, from / bs, to.div_ceil(bs))?;
            for p in &mut out {
                (p.logical, p.physical, p.len) = (p.logical * bs, p.physical * bs, p.len * bs);
            }
            Ok(Some((out, next * bs)))
        });
        r.transpose()
    }

    /// FIBMAP (Linux の ext4_bmap): 書き残しをディスクへ書いてから。未初期化のところと穴と、しくじったときは 0
    fn bmap(&self, block: u64) -> Option<Result<u64, i64>> {
        if crate::vfs::sync_one_wait(&self.at(self.ino), Some(true)).is_err() {
            return Some(Ok(0));
        }
        let find = || {
            let _e = fs_lock();
            let mut r = self.raw()?;
            if r.flags() & INLINE_DATA_FL != 0 || block >= 1 << 32 { Ok(0) } else { self.fs.map(self.ino, &mut r, block, false) }
        };
        Some(Ok(crate::proc::io_restart(find).unwrap_or(0)))
    }

    /// aios がえらんだちがい (seek-unwritten): fallocate でとってまだ書いていないところ (未初期化の extent) は、いつも
    /// 穴 (ext_next_data が飛ばす)。Linux の ext4 は、そこのページがキャッシュにあれば (読んだあと) データとするので、
    /// 答えがキャッシュのぐあいで変わる。doc/linux.md の「aios がえらんだちがい」
    fn seek_data(&self, off: u64, hole: bool) -> Option<Result<u64, i64>> {
        let _e = fs_lock();
        const ENXIO: i64 = 6;
        let r = match self.raw() {
            Ok(r) => r,
            Err(e) => return Some(Err(e)),
        };
        // extent のないもの (ext2/3 のブロックの表) は、全部がデータとして
        if r.flags() & EXTENTS_FL == 0 || r.mode() & S_IFMT != S_IFREG {
            return None;
        }
        let (size, bs) = (r.size(), self.fs.bsize as u64);
        if off >= size {
            return Some(Err(-ENXIO));
        }
        let root = &r.0[40..100];
        let res = (|| -> Result<u64, i64> {
            if !hole {
                // データ: その範囲の初め (off がデータの中なら off)。ファイルの終わりより先なら ENXIO
                return match self.fs.ext_next_data(root, off / bs)? {
                    Some((b, _)) if (b * bs).max(off) < size => Ok((b * bs).max(off)),
                    _ => Err(-ENXIO),
                };
            }
            // 穴: off が穴の中なら off、データの中なら続くデータの終わり (終わりはファイルの大きさまで)
            let mut cur = off / bs;
            while let Some((b, n)) = self.fs.ext_next_data(root, cur)?
                && b == cur
            {
                cur = b + n;
            }
            Ok((cur * bs).max(off).min(size))
        })();
        Some(res)
    }

    fn write_at(&self, off: usize, buf: &[u8]) -> Result<usize, i64> {
        self.write_impl(Some(off), buf, false).map(|(n, _)| n)
    }

    fn write_append(&self, buf: &[u8]) -> Result<(usize, usize), i64> {
        self.write_impl(None, buf, false)
    }

    fn atomic_unit(&self) -> Option<(u32, u32)> {
        let (min, max) = self.fs.awu;
        if min == 0 {
            return None;
        }
        // ext4_inode_can_atomic_write: ふつうのファイルで extents のもの
        let _e = fs_lock();
        let r = self.raw().ok()?;
        (r.mode() & S_IFMT == S_IFREG && r.flags() & EXTENTS_FL != 0).then_some((min, max))
    }

    /// Linux の ext4_file_write_iter の RWF_ATOMIC の順: 長さが awu_min から awu_max でない (EINVAL)、O_DIRECT でない
    /// (バッファ書き: EOPNOTSUPP)、変えられないファイル (EPERM)、スワップファイル (ETXTBSY)、位置 (足すだけのファイルか
    /// append なら終わり) が RLIMIT_FSIZE か大きさの上限から先 (EFBIG) かそれで短くなる (EINVAL)、入れ物が 1 つでない・
    /// 長さが 2 のべきでない・位置が長さにそろわない (EINVAL: generic_atomic_write_valid)、file_modified (modified)、
    /// メモリがディスクの dma_alignment にそろわない (EINVAL: iomap)、さわれない (EFAULT)。位置と長さはブロックに
    /// ちょうど重なる (awu はブロック 1 つ) ので、そのブロックを write_impl が 1 つのコマンドで書く
    fn write_atomic(
        &self,
        pos: u64,
        segs: usize,
        addr: usize,
        len: usize,
        direct: bool,
        append: bool,
        modified: &dyn Fn() -> Result<(), i64>,
        fill: &mut dyn FnMut(&mut [u8]) -> Result<(), i64>,
    ) -> Result<(usize, u64), i64> {
        const EFBIG: i64 = 27;
        let einval = crate::why::inval;
        let (min, max) = self.fs.awu;
        if (len as u64) < min as u64 || len as u64 > max as u64 {
            return Err(einval());
        }
        if !direct {
            return Err(-EOPNOTSUPP);
        }
        // 中身は先に 4 バイトにそろったバッファへ写しておく (len はブロックまで。ユーザーのメモリにさわるのはロックの外で):
        // さわれなかったことは、Linux がページをつかむところで言う
        let mut words = crate::heap::try_vec_u64(len.div_ceil(8))?;
        let buf = &mut unsafe { core::slice::from_raw_parts_mut(words.as_mut_ptr() as *mut u8, words.len() * 8) }[..len];
        let copied = fill(buf);
        let _e = fs_lock();
        let r = self.raw()?;
        if r.flags() & IMMUTABLE_FL != 0 {
            return Err(-EPERM);
        }
        self.not_swapfile()?;
        let pos = if append || r.flags() & APPEND_FL != 0 { r.size() } else { pos };
        // generic_write_check_limits: RLIMIT_FSIZE、それから大きさの上限
        let n = crate::vfs::fsize_limit(pos as usize, len)?;
        if pos >= self.fs.max_bytes {
            return Err(-EFBIG);
        }
        let n = n.min((self.fs.max_bytes - pos) as usize);
        if n != len || segs != 1 || !len.is_power_of_two() || pos % len as u64 != 0 {
            return Err(einval());
        }
        modified()?;
        let l = crate::block::limits(&self.fs.disk);
        if (pos | len as u64) & (l.logical as u64 - 1) != 0 || addr as u64 & l.dma_align as u64 != 0 {
            return Err(einval());
        }
        copied?;
        self.write_impl(Some(pos as usize), buf, true).map(|(n, at)| (n, at as u64))
    }

    fn fallocate(&self, mode: u32, off: u64, len: u64, modified: &dyn Fn() -> Result<(), i64>) -> Result<(), i64> {
        const KEEP_SIZE: u32 = 0x01;
        const PUNCH_HOLE: u32 = 0x02;
        const ZERO_RANGE: u32 = 0x10;
        const EINTR: i64 = 4;
        // Linux の ext4_fallocate の順: できない mode (COLLAPSE_RANGE と INSERT_RANGE はまだ) は EOPNOTSUPP、
        // file_modified (setuid と setgid を落とし、時刻をいまに)、それから mode ごと。場所をとるとき (mode 0) と
        // ZERO_RANGE は、Linux と同じく未初期化のブロックをとる (0 として読み、SEEK_DATA では穴、書くと初期化ずみ)
        if mode & !(KEEP_SIZE | PUNCH_HOLE | ZERO_RANGE) != 0 {
            return Err(-EOPNOTSUPP);
        }
        // すこしずつ (HOLD_NS): あいだに ext4 のロックを放してゆずる (Linux の ext4_alloc_file_blocks も、
        // extent ごとにトランザクションを分けて、大きさもそこまでに)
        let (end, bs) = (off + len, self.fs.bsize as u64);
        let mut at = off;
        // (cut と同じく)
        let id = self.id();
        crate::smp::unlocked(|| crate::vm::forget_file(id));
        while at < end {
            if mode & PUNCH_HOLE == 0 {
                self.fs.commit_freed((end - at) / bs);
            }
            let n = (end - at) as usize;
            // (はじめの分は、呼ぶ前の ready が読んである)
            if at != off || !self.still_warm() {
                self.warm(if mode & (PUNCH_HOLE | ZERO_RANGE) != 0 { Soon::Punch(at as usize, n) } else { Soon::Write(Some(at as usize), n.min(bs as usize)) });
            }
            at = self.freeing(|| {
                let _p = crate::prof::span("extfs:fallocate");
                self.fallocate_from(mode, off, at, end, modified)
            })?;
            crate::proc::give_way();
            let me = crate::proc::current();
            if at < end && (me.killed || crate::signal::fatal_pending(me)) {
                return Err(-EINTR);
            }
            if at < end {
                let n = (end - at) as usize;
                self.ready(if mode & (PUNCH_HOLE | ZERO_RANGE) != 0 { crate::vfs::Soon::Punch(at as usize, n) } else { crate::vfs::Soon::Write(Some(at as usize), n.min(bs as usize)) });
            }
        }
        Ok(())
    }

    fn truncate(&self, len: usize) -> Result<(), i64> {
        if self.cut(Some(len))? {
            return Ok(());
        }
        crate::proc::give_way();
        self.finish()
    }

    fn readlink(&self) -> Result<String, i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:readlink");
        let r = self.raw()?;
        if r.mode() & S_IFMT != S_IFLNK {
            return Err(crate::why::inval());
        }
        let size = r.size() as usize;
        if is_fast_symlink(&r) {
            return Ok(String::from_utf8_lossy(&r.0[40..40 + size]).to_string());
        }
        // 1 つのブロックまで (Linux の ext4_symlink も page_get_link も)
        let mut buf = vec![0u8; size.min(self.fs.bsize)];
        let n = self.fs.read_data(self.ino, 0, &mut buf)?;
        buf.truncate(n);
        Ok(String::from_utf8_lossy(&buf).to_string())
    }

    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:lookup");
        self.dir_only()?;
        Ok(self.at(self.fs.find(self.ino, name)?))
    }

    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:readdir");
        self.dir_only()?;
        let generation = self.fs.names_gen.get();
        let ents = self.fs.dir_entries(self.ino)?;
        // 一覧を読んだら、あとで名前で引かれる (find、ls -l): 名前のキャッシュにも入れておく
        {
            let mut n = self.fs.names.borrow_mut();
            if self.fs.names_gen.get() == generation && ents.len() <= NAMES_MAX / 2 {
                if n.len + ents.len() > NAMES_MAX {
                    n.dirs.clear();
                    n.len = 0;
                }
                for e in ents.iter().filter(|e| e.2 != 0) {
                    n.insert(self.ino, e.4.clone(), e.2);
                }
            }
        }
        let mut out = vec![];
        for e in ents {
            if e.2 == 0 || e.4 == "." || e.4 == ".." {
                continue;
            }
            out.push(DirEntry { mode: self.fs.mode_of_ft(e.2, e.5), name: e.4, ino: e.2 as u64 });
        }
        Ok(out)
    }

    fn readdir_hashed(&self, pos: u64, f: &mut dyn FnMut(u64, &str, u64, u32) -> bool) -> Option<Result<(), i64>> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:readdir");
        if let Err(e) = self.dir_only() {
            return Some(Err(e));
        }
        self.fs.dir_from(self.ino, pos, &mut |p, ino, ft, name| f(p, &String::from_utf8_lossy(name), ino as u64, self.fs.mode_of_ft(ino, ft))).transpose()
    }

    fn create(&self, name: &str, mode: u32, node: NewNode) -> Result<InodeRef, i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:create");
        crate::vfs::name_changed(self.id(), name);
        self.write_op(|| self.create_node(name, mode, node))
    }

    fn link(&self, name: &str, target: &InodeRef) -> Result<(), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:link");
        crate::vfs::name_changed(self.id(), name);
        self.write_op(|| {
            self.dir_only()?;
            let t = self.other(target)?;
            let r = self.fs.read_inode(t)?;
            if r.mode() & S_IFMT == S_IFDIR {
                return Err(-EPERM);
            }
            // 変えられないディレクトリには作れず、変えられないもの・足すだけのものにはリンクを作れない (Linux の vfs_link)
            if self.fs.inode_flags(self.ino) & IMMUTABLE_FL != 0 || r.flags() & (IMMUTABLE_FL | APPEND_FL) != 0 {
                return Err(-EPERM);
            }
            // リンクが 0 (消したが開いているもの) は、O_TMPFILE の linkable なものだけ (Linux の vfs_link)
            let tmp = r.links() == 0;
            if tmp && !self.fs.linkable.borrow().contains(&t) {
                return Err(-ENOENT);
            }
            if self.fs.find(self.ino, name).is_ok() {
                return Err(-EEXIST);
            }
            if r.links() >= LINK_MAX {
                return Err(-EMLINK);
            }
            self.fs.same_project(self.ino, &r)?;
            self.fs.add_entry(self.ino, name, t, r.mode())?;
            self.fs.add_links(t, 1)?;
            // 名前がついた: もう orphan ではない (リストから外し、i_dtime のつなぎも消す)
            if tmp {
                self.fs.linkable.borrow_mut().remove(&t);
                if self.fs.orphans.borrow_mut().remove(&t) && !self.fs.cutting.borrow().contains(&t) {
                    self.fs.orphan_del(t)?;
                    let mut r = self.fs.read_inode(t)?;
                    put32(&mut r.0, 20, 0);
                    self.fs.write_inode(t, &r)?;
                }
            }
            Ok(())
        })
    }

    fn tmpfile(&self, mode: u32, linkable: bool) -> Result<InodeRef, i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:create");
        self.write_op(|| self.tmpfile_node(mode, linkable))
    }

    fn unlink(&self, name: &str, rmdir: bool) -> Result<(), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:unlink");
        crate::vfs::name_changed(self.id(), name);
        self.write_op(|| self.unlink_node(name, rmdir))
    }

    fn rename(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:rename");
        crate::vfs::name_changed(self.id(), old);
        crate::vfs::name_changed(newdir.id(), new);
        self.write_op(|| self.rename_node(old, newdir, new, false)).map(|_| ())
    }

    fn rename_whiteout(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<Option<InodeRef>, i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:rename");
        crate::vfs::name_changed(self.id(), old);
        crate::vfs::name_changed(newdir.id(), new);
        self.write_op(|| self.rename_node(old, newdir, new, true))
    }

    fn exchange(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:rename");
        crate::vfs::name_changed(self.id(), old);
        crate::vfs::name_changed(newdir.id(), new);
        self.write_op(|| self.exchange_node(old, newdir, new))
    }

    fn immutable(&self) -> bool {
        let _e = fs_lock();
        self.fs.inode_flags(self.ino) & IMMUTABLE_FL != 0
    }

    fn append_only(&self) -> bool {
        let _e = fs_lock();
        self.fs.inode_flags(self.ino) & APPEND_FL != 0
    }

    fn guard_flags(&self) -> u32 {
        let _e = fs_lock();
        self.fs.inode_flags(self.ino) & (IMMUTABLE_FL | APPEND_FL)
    }

    /// FITRIM (Linux の ext4_ioctl: CAP_SYS_ADMIN、捨てられないディスクは EOPNOTSUPP。struct fstrim_range の len に
    /// 捨てたバイト数を返す)。ほかの ioctl は vfs へ
    fn ioctl(&self, cmd: u64, arg: usize) -> Option<Result<i64, i64>> {
        const FITRIM: u64 = 0xc018_5879;
        const EFAULT: i64 = 14;
        if cmd != FITRIM {
            return None;
        }
        if !crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) {
            return Some(Err(-EPERM));
        }
        if crate::block::limits(&self.fs.disk).discard_max == 0 {
            return Some(Err(-EOPNOTSUPP));
        }
        let pt = crate::proc::current().pt();
        let mut b = [0u8; 24];
        if pt.copy_in(&mut b, arg).is_none() {
            return Some(Err(-EFAULT));
        }
        let at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        let r = {
            let _e = fs_lock();
            self.fs.trim(at(0), at(8), at(16))
        };
        Some(r.and_then(|n| {
            b[8..16].copy_from_slice(&(n * self.fs.bsize as u64).to_le_bytes());
            pt.copy_out(arg, &b).ok_or(-EFAULT).map(|_| 0)
        }))
    }

    /// Linux の ext4_fileattr_get: 見える印 (ふつうのファイルは PROJINHERIT を落とす)。ふつうのファイルとディレクトリだけ
    /// (リンクと装置は ENOTTY: Linux の ext4 もその inode_operations に fileattr がない)
    fn fs_flags(&self) -> Result<u32, i64> {
        // ext4 のロックの中で (ロックなしの作る・消す (fastdir) が、いっしょに持ってブロックのキャッシュを使っている)
        let _e = fs_lock();
        let r = self.raw()?;
        match r.mode() & S_IFMT {
            S_IFREG => Ok(r.flags() & FL_USER_VISIBLE & !PROJINHERIT_FL),
            S_IFDIR => Ok(r.flags() & FL_USER_VISIBLE),
            _ => Err(-25),
        }
    }

    /// Linux の ext4_fileattr_set と ext4_ioctl_setflags の順: 見えない印は EOPNOTSUPP、変えられない印は落とし、種類に
    /// 合わない印は EOPNOTSUPP、+i のあいだにほかの印を変えるのは EPERM、JOURNAL_DATA を変えるのは CAP_SYS_RESOURCE (なければ
    /// EPERM)、DAX と合わない印は EOPNOTSUPP。それから変えられる印を入れて ctime をいまに。projid (fsx) を変えると、使っている
    /// ブロックと inode は新しい番号のものに (入らなければ EDQUOT: Linux の ext4_ioctl_setproject と dquot_transfer)。
    /// aios にないもの: ファイルごとのデータのジャーナル (JOURNAL_DATA を変える) と、extent とブロックの表の入れかえ
    /// (EXTENTS を変える: Linux の ext4_ext_migrate) は EOPNOTSUPP、大文字と小文字を分けないディレクトリ (casefold の機能
    /// がない: Linux も EOPNOTSUPP)
    fn set_fs_flags(&self, flags: u32, fsx: Option<u32>) -> Result<(), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:setattr");
        let r = self.raw()?;
        let mode = r.mode();
        if !matches!(mode & S_IFMT, S_IFREG | S_IFDIR) {
            return Err(-25);
        }
        if flags & !FL_USER_VISIBLE != 0 {
            return Err(-EOPNOTSUPP);
        }
        let flags = flags & FL_USER_MODIFIABLE;
        if mask_flags(mode, flags) != flags {
            return Err(-EOPNOTSUPP);
        }
        let old = r.flags();
        if old & IMMUTABLE_FL != 0 && flags & IMMUTABLE_FL != 0 && old & !IMMUTABLE_FL != flags & !IMMUTABLE_FL {
            return Err(-EPERM);
        }
        if (flags ^ old) & JOURNAL_DATA_FL != 0 {
            if !crate::cred::current().capable(crate::cred::CAP_SYS_RESOURCE) {
                return Err(-EPERM);
            }
            return Err(-EOPNOTSUPP);
        }
        // DAX と合わない印 (Linux の dax_compatible。ディレクトリの INLINE_DATA は見ない)
        let (o, n) = if mode & S_IFMT == S_IFDIR { (old & !INLINE_DATA_FL, flags & !INLINE_DATA_FL) } else { (old, flags) };
        let excl = VERITY_FL | ENCRYPT_FL | JOURNAL_DATA_FL | INLINE_DATA_FL;
        if (n & DAX_FL != 0 && o & excl != 0) || (n & excl != 0 && o & DAX_FL != 0) {
            return Err(-EOPNOTSUPP);
        }
        if (flags ^ old) & (EXTENTS_FL | CASEFOLD_FL) != 0 {
            return Err(-EOPNOTSUPP);
        }
        if mode & S_IFMT == S_IFDIR {
            crate::vfs::dir_changed(self.id());
        }
        let set = FL_USER_MODIFIABLE & !(JOURNAL_DATA_FL | EXTENTS_FL);
        let (space, from, to) = (r.blocks512(self.fs.bsize) * 512, r.projid(), fsx.unwrap_or(r.projid()));
        if to != from {
            if !r.has_projid() {
                return Err(-EOPNOTSUPP);
            }
            let left = self.fs.quotas.left(to);
            if left.0 < space || left.1 == 0 {
                return Err(-crate::quota::EDQUOT);
            }
        }
        self.write_op(|| {
            self.update(|r| {
                r.set_flags((r.flags() & !set) | (flags & set));
                if to != from {
                    put32(&mut r.0, 0x9c, to);
                }
                r.set_time(CTIME, now_ns());
            })
        })?;
        if to != from {
            self.fs.quotas.add(from, -(space as i64), -1);
            self.fs.quotas.add(to, space as i64, 1);
        }
        Ok(())
    }

    fn projid(&self) -> u32 {
        let _e = fs_lock();
        self.raw().map_or(0, |r| r.projid())
    }

    fn project_quota(&self, id: u32, next: bool, set: Option<&dyn Fn(&mut crate::vfs::Quota)>) -> Option<(u32, crate::vfs::Quota)> {
        self.fs.quotas.ask(id, next, set)
    }

    fn set_mode(&self, mode: u32) -> Result<(), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:setattr");
        if self.meta().is_dir() {
            crate::vfs::dir_changed(self.id());
        }
        self.write_op(|| {
            self.update(|r| {
                let m = (r.mode() & S_IFMT) | (mode & 0o7777);
                put16(&mut r.0, 0, m as u16);
                r.set_time(CTIME, now_ns());
            })
        })
    }

    fn set_owner(&self, uid: Option<u32>, gid: Option<u32>) -> Result<(), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:setattr");
        if self.meta().is_dir() {
            crate::vfs::dir_changed(self.id());
        }
        self.write_op(|| {
            self.update(|r| {
                if let Some(u) = uid {
                    put16(&mut r.0, 2, u as u16);
                    put16(&mut r.0, 120, (u >> 16) as u16);
                }
                if let Some(g) = gid {
                    put16(&mut r.0, 24, g as u16);
                    put16(&mut r.0, 122, (g >> 16) as u16);
                }
                r.set_time(CTIME, now_ns());
            })
        })
    }

    fn init_owner(&self, uid: u32, gid: u32) -> Result<(), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:setattr");
        if self.meta().is_dir() {
            crate::vfs::dir_changed(self.id());
        }
        self.write_op(|| {
            self.update(|r| {
                put16(&mut r.0, 2, uid as u16);
                put16(&mut r.0, 120, (uid >> 16) as u16);
                put16(&mut r.0, 24, gid as u16);
                put16(&mut r.0, 122, (gid >> 16) as u16);
            })
        })
    }

    fn set_mtime(&self, ns: u64) -> Result<(), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:setattr");
        self.write_op(|| self.update(|r| r.set_time(MTIME, ns)))
    }

    fn set_atime(&self, ns: u64) -> Result<(), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:setattr");
        self.write_op(|| {
            self.fs.check_rw()?;
            let mut r = self.raw()?;
            r.set_time(ATIME, ns);
            self.fs.put_inode(self.ino, &r, true)
        })
    }

    /// 128 バイトの inode には、秒しか入らない
    // [lockless]
    fn atime_gran(&self) -> u64 {
        if self.fs.inode_size > 128 { 1 } else { SEC }
    }

    /// utimensat: 1 度に書く (ctime はいまに)
    fn set_times(&self, atime: Option<u64>, mtime: Option<u64>) -> Result<(), i64> {
        let _e = fs_lock();
        let _p = crate::prof::span("extfs:setattr");
        self.write_op(|| {
            self.update(|r| {
                if let Some(a) = atime {
                    r.set_time(ATIME, a);
                }
                if let Some(m) = mtime {
                    r.set_time(MTIME, m);
                }
                r.set_time(CTIME, now_ns());
            })
        })
    }

    fn sync(&self) -> Result<(), i64> {
        let _e = fs_lock();
        self.fs.flush()
    }

    fn sync_this(&self, data: bool) -> Result<(), i64> {
        let _e = fs_lock();
        self.fs.flush_for(data, Some(self.ino))
    }

    fn sync_place(&self) -> Result<(), i64> {
        let _e = fs_lock();
        if self.fs.disk.gone() || self.fs.no_write() {
            return Ok(());
        }
        self.fs.ckpt_sync()
    }

    fn sync_alone(&self) -> bool {
        true
    }

    fn unmounted(&self) {
        self.last_unmount();
    }

    fn reconfigure(&self, data: &str) -> Result<(), i64> {
        self.fs.reconfigure(data)
    }

    /// 装置が読むだけなら EACCES (Linux の reconfigure_super)、aios の書けない形なら EROFS
    fn may_write(&self) -> Result<(), i64> {
        match self.fs.ro {
            _ if self.fs.disk.gone() => Err(-EIO),
            false => Ok(()),
            true if crate::block::read_only(&self.fs.disk) => Err(-13),
            true => Err(-EROFS),
        }
    }

    fn always_ro(&self) -> bool {
        self.fs.ro
    }

    fn own_flusher(&self) -> bool {
        !self.fs.is_root()
    }

    fn gone(&self) -> bool {
        self.fs.disk.gone()
    }

    fn settle(&self) {
        let sleep = crate::proc::flush_sleep_take();
        let r = self.fs.settle(sleep != 0);
        crate::proc::flush_sleep_restore(sleep);
        if let Err(e) = r {
            println!("extfs: cannot mark {} clean: error {}", self.fs.name, e);
        }
    }

    fn seal(&self, on: bool) -> bool {
        self.fs.seal(on);
        true
    }

    fn max_bytes(&self) -> u64 {
        self.fs.max_bytes
    }

    fn fs_stats(&self) -> Option<String> {
        let _e = fs_lock();
        Some(self.fs.stats_json())
    }

    fn fs_dirty(&self) -> (u64, u64) {
        let _e = fs_lock();
        self.fs.dirty_bytes()
    }

    fn brake(&self, wrote: u32) -> Option<crate::vfs::Brake> {
        let _e = fs_lock();
        self.fs.brake(wrote)
    }

    fn write_closed_data(&self) -> bool {
        self.fs.write_closed_data()
    }

    fn make_room(&self) {
        self.fs.make_room(2);
    }

    fn statfs(&self) -> [u8; 120] {
        let _e = fs_lock();
        // Linux の ext4_statfs と同じ: 全部の数から使えないぶんを引き、一般のユーザーの空き (f_bavail) から root のぶんを引く
        let (blocks, free) = (self.fs.blocks_count().saturating_sub(self.fs.overhead()), self.fs.free_count());
        let avail = free.saturating_sub(self.fs.keep(true));
        let sb = self.fs.sb.borrow();
        let mut b = statfs_bytes(MAGIC as u64, self.fs.bsize as u64, blocks, free, u32_at(&sb, 0) as u64, u32_at(&sb, 16) as u64);
        b[32..40].copy_from_slice(&avail.to_le_bytes());
        // f_fsid は s_uuid の前と後ろの 8 バイトの xor (Linux の ext4_statfs。fanotify の FID もこれ)
        let half = |o: usize| u64::from_le_bytes(sb[o..o + 8].try_into().unwrap());
        b[56..64].copy_from_slice(&(half(0x68) ^ half(0x70)).to_le_bytes());
        b
    }

    /// 割りあてのあるディレクトリでは、その上限と残り (Linux の ext4_statfs_project)。inode を読むので statfs ではしない: open も種類を見るのに
    /// 呼ぶので、大きなロックを持ったままディスクを待った
    fn try_statfs(&self) -> Result<[u8; 120], i64> {
        let mut b = self.statfs();
        if !self.fs.quotas.on() {
            return Ok(b);
        }
        self.ready(Soon::Attr);
        let _e = fs_lock();
        if let Some(q) = self.raw().ok().and_then(|r| r.heir()).and_then(|p| self.fs.quotas.get(p)) {
            let mut least = |i: usize, v: u64| {
                let now = u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
                b[i..i + 8].copy_from_slice(&now.min(v).to_le_bytes());
            };
            let lim = |soft: u64, hard: u64| if soft == 0 || hard != 0 && hard < soft { hard } else { soft };
            let (bl, il, bs) = (lim(q.bsoft, q.bhard), lim(q.isoft, q.ihard), self.fs.bsize as u64);
            if bl != 0 {
                let rest = bl.saturating_sub(q.space) / bs;
                [(16, bl / bs), (24, rest), (32, rest)].into_iter().for_each(|(i, v)| least(i, v));
            }
            if il != 0 {
                [(40, il), (48, il.saturating_sub(q.inodes))].into_iter().for_each(|(i, v)| least(i, v));
            }
        }
        Ok(b)
    }
}
