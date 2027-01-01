// ユーザー空間 (4 KiB のページ、L3 まで。上の段は arch の paging.rs の ROOT_LEVEL: aarch64 は TTBR0 の L0 から 48 ビット、
// x86_64 は PML4 から 47 ビット。どちらも Linux の既定と同じ) とデマンドページング
//
// アドレス空間は「領域」(Vma: 範囲、PROT_*、無名かファイルか) の並びとページテーブルからなる。
// ページは最初に触れたときに作る (ページフォールト):
//   無名      0 で埋めたページ
//   ファイル  そのときにファイルから読む (ファイルの終わりより先は 0)
// fork はページを写さずに共有し、書けるページは両方で読み取り専用 + COW の印にする。
// 書こうとしたときに、まだ共有されていれば写し、自分だけなら書けるように戻す (コピーオンライト)。
// ページの共有の数は kalloc が持つ。
//
// ファイルのページは 1 枚: ファイルの (ファイルシステム, inode, ページ番号) のページは、ファイルシステムが持っている
// その 1 枚 (ext4 ならブロックのキャッシュのページ、tmpfs ならファイルのページそのもの: Inode::page_frame) を、
// read()/write() も、MAP_SHARED の写しも、MAP_PRIVATE の読むだけの写しも、ページキャッシュ (PRIV) も、みなそのまま見る
// (Linux のページキャッシュと同じ)。だから write() で書いたものは写しにすぐ映り、写しに書いたものは read() にすぐ見える。
// 写しているファイルのページの表 (SHARED_FILE) は、MAP_SHARED で写しているページと、書いたか (dirty) を覚える: 最初は
// 読み取り専用で写し、書かれたら印をつけて書けるようにし (そのときブロックをとり、更新時刻をいまに: Linux の page_mkwrite)、
// msync、munmap、プロセスの終わり、sync、ファイルシステムの書き出しで、ディスクに書き出す印をつけなおす (page_written。
// ファイルの終わりの先に書いたものはそのとき 0 にする: Linux の書き出しと同じ)。穴 (ブロックのないところ) の写しは表が
// 0 のページを持ち (MAP_PRIVATE でも)、ブロックをとるときにファイルシステムがそのページをそのまま使う (adopt_hole)。
// mmap で写したファイルの終わりより先のページに触れると SIGBUS (伸びればまた写せる)、切りつめたところは写しからみな外す
// (drop_file_pages。Linux の unmap_mapping_range)。ページで持たないファイルシステムのものは、前のように写しを読む (own)
//
// PTE のうち、ハードウェアが見ないビットを使う:
//   COW       (55) 書けるはずだが共有しているので読み取り専用にしてあるページ
//   PROTNONE  (56) PROT_NONE にしたので無効にしてあるが、中身は持っているページ (VALID は 0)
//   SWAP      (57) スワップへ追い出したページ (VALID は 0)。アドレスのところにスロットの番号 (swap.rs)
//
// スワップ: 自分だけの領域 (MAP_SHARED でない) の、ほかと共有していないページを追い出せる。
// 選ぶのは clock: AF (アクセスフラグ) を落としておき、次に見たときにまだ落ちていれば追い出す。
// AF が落ちたページに触れるとアクセスフラグのフォールトになり、fault_page が立てなおす。
use crate::cell::StoreMb;
use crate::cell::Bkl;
use crate::heap::Bag;
use crate::home::Spot;
use crate::lastwords::Wait;
use crate::kalloc;
use crate::smp::MAXCPU;
use crate::spinlock::SpinLock;
use crate::memlayout::{p2v, v2p, PGSIZE};
use crate::vfs::{FaultRa, InodeRef};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{fence, AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::arch::paging::*;
pub use crate::arch::paging::MAXVA;
pub mod collapse;
pub mod huge;
mod hugefork;

pub const PROT_READ: u8 = 1;
pub const PROT_WRITE: u8 = 2;
pub const PROT_EXEC: u8 = 4;
pub const PROT_RW: u8 = PROT_READ | PROT_WRITE;

// [lockless]
pub const fn pg_down(a: usize) -> usize {
    a & !(PGSIZE - 1)
}

// [lockless]
pub const fn pg_up(a: usize) -> usize {
    (a + PGSIZE - 1) & !(PGSIZE - 1)
}

// ---- MAP_SHARED のファイルのページ ----

type FileKey = (usize, u64, usize);

struct Cached {
    page: *mut u8,
    dirty: bool,
    /// 穴の 0 のページ (ブロックがない)。表だけが持ち、ファイルシステムがブロックをとるときにそのまま使う (adopt_hole)
    hole: bool,
    /// ファイルシステムのページでなく、読んだ写し (ページで持たないもの)。書き戻しは write_at で
    own: bool,
    ino: InodeRef,
    /// 書きはじめた時 (tick: dirty になったとき。ときどきの書き出しが DIRTY_EXPIRE とくらべる)
    dirtied: u64,
}

impl Cached {
    /// 書いた印をつける (k は、この鍵)
    fn wrote(&mut self, k: &FileKey) {
        if !self.dirty {
            (self.dirty, self.dirtied) = (true, crate::timer::ticks());
            WROTE.get().insert(*k);
        }
    }

    fn cleaned(&mut self, k: &FileKey) {
        if core::mem::take(&mut self.dirty) {
            WROTE.get().remove(k);
        }
    }
}

/// 写しの表のうち、書いた印のあるものの鍵 (Linux の xarray の PAGECACHE_TAG_DIRTY)。前は、だれのどのファイルの fsync でも、書いたものを
/// さがして表をみな見た: 1 人が大きなファイルを共有で写すだけで (4 GiB で 100 万ページ)、みなの fsync が大きなロックを何十 ms も持った
static WROTE: Bkl<alloc::collections::BTreeSet<FileKey>> = Bkl::new(alloc::collections::BTreeSet::new());

/// 写しの表から外す
fn unshare(k: &FileKey) -> Option<Cached> {
    let mut c = shared_file().remove(k)?;
    c.cleaned(k);
    Some(c)
}

/// 書きはじめてからこれ (1/100 秒) をすぎたページを、ときどきの書き出しが書く (Linux の vm.dirty_expire_centisecs。
/// aios では FUSE の写しのページだけ: ほかは vfs の書き出しのスレッドが 5 秒ごとに)
pub static DIRTY_EXPIRE: AtomicUsize = AtomicUsize::new(3000);
/// ときどきの書き出しの間 (1/100 秒。0 なら書かない: Linux の vm.dirty_writeback_centisecs)
pub static DIRTY_WRITEBACK: AtomicUsize = AtomicUsize::new(500);
/// 無名のページをどれだけスワップへ出すか (0 から 200: Linux の vm.swappiness)。aios の回収は、cgroup v1 の根の
/// memory.swappiness と、v1 の入れものを作るときの初めの値に使う (入れものの回収は、その入れものの値が 0 なら
/// 無名のページを追い出さない)
pub static SWAPPINESS: AtomicUsize = AtomicUsize::new(60);

/// MAP_32BIT で写すところ (Linux の find_start_end)
pub const LOW_AREA: (usize, usize) = (0x4000_0000, 0x8000_0000);

/// 番地 0 の近くには、CAP_SYS_RAWIO のない人は写せない (/proc/sys/vm/mmap_min_addr。Linux の cap_mmap_addr): カーネルが
/// まちがって番地 0 の近くを読んでも、ユーザーの置いたものを読まない
pub static MMAP_MIN_ADDR: AtomicUsize = AtomicUsize::new(65536);

/// 1 つのアドレス空間の領域の数の上限 (/proc/sys/vm/max_map_count)。aios はとなりあう領域をまとめないので、Linux の既定の
/// 65530 ではなく、いまのディストリビューション (Arch、Fedora、Ubuntu) が置く 1048576
pub static MAX_MAP_COUNT: AtomicUsize = AtomicUsize::new(1 << 20);

/// 表も 1 つ参照を持つ。だれも写さなくなったら (参照が表とファイルシステムとページキャッシュだけになったら) 書き戻して捨てる
static SHARED_FILE: Bkl<BTreeMap<FileKey, Cached>> = Bkl::new(BTreeMap::new());

#[track_caller]
// [lockless]
fn shared_file() -> &'static mut BTreeMap<FileKey, Cached> {
    SHARED_FILE.get()
}

// [lockless]
fn file_key(ino: &InodeRef, off: usize) -> FileKey {
    let (fs, i) = ino.id();
    (fs, i, off / PGSIZE)
}

/// 写しで書いたページをファイルへ。ファイルシステムのページそのものなら中身はもうある: 終わりの先 (同じページの中) を
/// 0 にして (Linux の書き出しと同じ: 写しで終わりの先に書いたものはファイルに残らない)、ディスクに書き出す印をつけなおす。
/// 読んだ写し (own) なら write_at で書く
/// 読んだ写し (own) は write_page で書く (FUSE の WRITE_CACHE の WRITE: 答えを待って眠る)。なので、表を借りたまま書かない:
/// 書く 1 枚の (鍵、ページ (参照をひとつ足して: 落とすと返す)、inode) を写してから (WriteJob::of)、表を放して書く (run。
/// 続いた読んだ写しは run_batch でまとめて)
struct WriteJob {
    key: FileKey,
    page: *mut u8,
    ino: InodeRef,
    own: bool,
}

impl WriteJob {
    fn of(key: &FileKey, c: &Cached) -> Option<WriteJob> {
        if c.hole {
            return None;
        }
        kalloc::get(c.page);
        Some(WriteJob { key: *key, page: c.page, ino: c.ino.clone(), own: c.own })
    }

    /// 書く前に、書くのに要るブロックを眠って読む (page_written のものは、書いたときにもう取ってある)
    fn ready(&self) {
        if self.own {
            crate::blkcg::paid(|| self.ino.ready(crate::vfs::Soon::Write(Some(self.key.2 * PGSIZE), PGSIZE)));
        }
    }

    /// sleep なら、ページの場所 (extent の葉) が捨てられていても、大きなロックを放して読む (page_written は、読むだけなので、やりなおせる)
    fn run(&self, sleep: bool) -> Result<(), i64> {
        let off = self.key.2 * PGSIZE;
        let write = || {
            let mut n = 0;
            self.ino.size_held(&mut |size| {
                n = size.saturating_sub(off).min(PGSIZE);
                if !self.own && n > 0 && n < PGSIZE {
                    unsafe { core::ptr::write_bytes(self.page.add(n), 0, PGSIZE - n) };
                }
            });
            if n == 0 {
                return Ok(());
            }
            if self.own {
                return writing_back(|| crate::blkcg::paid(|| self.ino.write_page(off, unsafe { core::slice::from_raw_parts(self.page, n) })));
            }
            self.ino.page_written(off, false)
        };
        let r = if sleep && !self.own { crate::proc::io_restart(write) } else { write() };
        if r.is_err() {
            println!("vm: write back of a shared mapping failed");
        }
        r
    }

    /// next が、このまとまり (同じ口の読んだ写しの続いたページ) の続きか
    fn joins(&self, last: &WriteJob, next: &WriteJob) -> bool {
        self.own
            && next.own
            && (next.key.0, next.key.1) == (self.key.0, self.key.1)
            && next.key.2 == last.key.2 + 1
            && alloc::rc::Rc::ptr_eq(&next.ino, &self.ino)
    }
}

impl Drop for WriteJob {
    fn drop(&mut self) {
        kalloc::put(self.page);
        // 眠って書くあいだに写す人がいなくなっていると、その人の release_shared は、ここの参照を見て表に残している。片づけるのは
        // ここ (残ると、表の inode の参照で、消したファイルのブロックがずっと空きに戻らない)。まだ書いていない印があれば、次の
        // 書き出しのあとで
        if shared_file().get(&self.key).is_some_and(|c| c.page == self.page && !c.dirty) {
            forget_unmapped(&self.key);
        }
    }
}

/// 読んだ写しの続いたページを 1 つの write_page で書く (FUSE の WRITE: Linux の fuse_writepages がまとめるように。大きさは
/// ファイルの終わりまで)。入れ物がとれなければ 1 ページずつ
fn run_batch(b: &[WriteJob], sleep: bool) -> Result<(), i64> {
    if b.len() == 1 {
        return b[0].run(sleep);
    }
    let size = b[0].ino.meta().size as usize;
    let off = b[0].key.2 * PGSIZE;
    if off >= size {
        return Ok(());
    }
    let n = (size - off).min(b.len() * PGSIZE);
    let mut buf = Vec::new();
    if buf.try_reserve_exact(n).is_err() {
        return b.iter().map(|j| j.run(sleep)).fold(Ok(()), |a, r| a.and(r));
    }
    for j in b {
        let take = (n - buf.len()).min(PGSIZE);
        if take == 0 {
            break;
        }
        buf.extend_from_slice(unsafe { core::slice::from_raw_parts(j.page, take) });
    }
    let r = writing_back(|| crate::blkcg::paid(|| b[0].ino.write_page(off, &buf)));
    if r.is_err() {
        println!("vm: write back of a shared mapping failed");
    }
    r
}

/// ファイルシステム fs の、書いた印のあるファイルの (inode の番号, はじめのページ, 終わりのページ)
pub fn wrote_files(fs: usize) -> Vec<(u64, usize, usize)> {
    let (mut v, mut from) = (Vec::new(), (fs, 0, 0));
    while let Some(k) = WROTE.get().range(from..=(fs, u64::MAX, usize::MAX)).next() {
        let last = WROTE.get().range(*k..=(fs, k.1, usize::MAX)).next_back().map_or(k.2, |l| l.2);
        v.push((k.1, k.2, last));
        let Some(next) = k.1.checked_add(1) else { break };
        from = (fs, next, 0);
    }
    v
}

/// 書いた印のある鍵を、ファイル id のページ first から last まで (多くても max こ)
fn wrote(id: (usize, u64), first: usize, last: usize, max: usize) -> Vec<FileKey> {
    WROTE.get().range((id.0, id.1, first)..=(id.0, id.1, last)).take(max).copied().collect()
}

/// ファイル id のページ [first, last] のうち書いたものを、ファイルシステムへ書く。sleep なら、書くのに要るブロックを先に眠って読み
/// (WriteJob::ready)、ときどきゆずる。1 度に取るのは SOME ページ。書いた印をもどしてから渡しおわるまでは、cuts::Cutting::writing の印がある:
/// とちゅうで来たほかの人の fsync は、のこりの印も書くか、それが終わるのを待つ (cuts::written)。はじめのエラー
fn write_back(id: (usize, u64), first: usize, last: usize, sleep: bool) -> Result<(), i64> {
    const SOME: usize = 2048;
    let (mut err, mut at) = (None, first);
    loop {
        let mut keys = wrote(id, at, last, SOME);
        let Some(end) = keys.last().map(|k| k.2) else { break };
        let slow = shared_file().get(&keys[0]).is_some_and(|c| c.own && c.ino.sleeps());
        // 同じページの前の WRITE の答えを待ってから、つぎを送る (サーバーが 2 つを逆に片づけると、古いほうがのこる)
        if slow && sleep && crate::cuts::written(|w| w == id, true) {
            continue;
        }
        if sleep {
            // 印は、まだそのまま: もどしてから眠ると、そのあいだのほかの人の fsync が、まだ書いていないページを、もう書いたと思って帰る
            let own: Vec<WriteJob> = keys.iter().filter_map(|k| shared_file().get(k).filter(|c| c.own).and_then(|c| WriteJob::of(k, c))).collect();
            if !own.is_empty() {
                own.iter().for_each(|j| j.ready());
                keys = wrote(id, at, end, usize::MAX);
            }
        }
        let turn = if sleep { crate::cuts::Cutting::writing(id, at, end, slow) } else { None };
        if let Err(e) = run_jobs(take_dirty(id, &keys, turn.as_ref()), sleep) {
            err.get_or_insert(e);
        }
        drop(turn);
        if end >= last {
            break;
        }
        at = end + 1;
        if sleep {
            crate::proc::give_way();
        }
    }
    err.map_or(Ok(()), Err)
}

/// 眠れるところからの write_back で、ほかの人が書いているとちゅうのものも待つ (fsync、msync)。その人がしくじれば、印はもどっているので、もう 1 度
fn write_out(id: (usize, u64), first: usize, last: usize) -> Result<(), i64> {
    let r = write_back(id, first, last, true);
    if crate::cuts::written(|w| w == id, true) { r.and(write_back(id, first, last, true)) } else { r }
}

/// ファイル id のページ keys (順にならんだ鍵) を、書いていないことにして (どの写しも書きこみ禁止にもどす: 次に書けばまたフォルトで
/// 印がつく。Linux の clear_page_dirty_for_io と page_mkclean)、書くものを返す。turn があれば、ゆずりながら
fn take_dirty(id: (usize, u64), keys: &[FileKey], turn: Option<&crate::cuts::Cutting>) -> Vec<WriteJob> {
    // 続いたページの (はじめ, おわり)。写しごとに、この数だけ見るので、たくさんに分かれていれば、さいごの 1 つにのこりをみな入れる
    const RUNS: usize = 16;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut jobs = Vec::new();
    for k in keys {
        let Some(c) = shared_file().get_mut(k) else { continue };
        let Some(j) = WriteJob::of(k, c) else { continue };
        c.cleaned(k);
        jobs.push(j);
        let full = runs.len() == RUNS;
        match runs.last_mut() {
            Some(r) if full || r.1 + 1 == k.2 => r.1 = k.2,
            _ => runs.push((k.2, k.2)),
        }
    }
    if !runs.is_empty() && mapped(id) {
        crate::mappers::each(id, turn.is_some(), |pt, from| pt.wrprotect_file(id, &runs, from));
        if turn.is_some_and(|t| t.walked()) {
            crate::mappers::each(id, false, |pt, from| pt.wrprotect_file(id, &runs, from));
        }
        // ゆずったあいだに切られたものは、もう書かない
        jobs.retain(|j| shared_file().get(&j.key).is_some_and(|c| c.page == j.page));
    }
    jobs
}

/// 書くものを (鍵の順に) 書く。同じ口の読んだ写しの続いたページは、Inode::write_pages_max までまとめて 1 回で。しくじった
/// ものは、まだ書いていない印にもどす (aios がえらんだちがい fsync-error-sticky と同じく、次にまた書く)。はじめのエラー
fn run_jobs(jobs: Vec<WriteJob>, sleep: bool) -> Result<(), i64> {
    let mut err = None;
    let mut jobs = jobs.into_iter().peekable();
    while let Some(first) = jobs.next() {
        let max = if first.own { first.ino.write_pages_max().max(1) } else { 1 };
        let mut batch = alloc::vec![first];
        while batch.len() < max
            && let Some(next) = jobs.peek()
            && batch[0].joins(&batch[batch.len() - 1], next)
        {
            batch.extend(jobs.next());
        }
        if let Err(e) = run_batch(&batch, sleep) {
            err.get_or_insert(e);
            // 切れた FUSE (ENOTCONN、ECONNABORTED) はもう書けないので、印をもどさない
            if e == -107 || e == -103 {
                continue;
            }
            for j in &batch {
                if let Some(c) = shared_file().get_mut(&j.key).filter(|c| c.page == j.page) {
                    c.wrote(&j.key);
                }
            }
        }
    }
    err.map_or(Ok(()), Err)
}

/// ファイル id の、写し (MAP_SHARED) で書いたページをみな書き出す (Linux の write_inode_now: FUSE の close の FLUSH と
/// fsync の前)
pub fn write_back_file(id: (usize, u64)) -> Result<(), i64> {
    write_out(id, 0, usize::MAX)
}

/// 書くのに眠るもの (FUSE の読んだ写し) の、写しで書いたページを書き出す (sync(2)、syncfs、ときどきの書き出し: Linux の
/// writeback。sync_shared は眠れないので書かない)。fs があればそのファイルシステムだけ。older があれば、その tick までに
/// 書きはじめたページのあるファイルだけ (Linux の inode の dirtied_when: ファイルのどれかが古ければ、そのファイルのものを
/// みな)。眠るので、表を借りたまま呼ばないこと
pub fn write_back_sleepy(fs: Option<usize>, older: Option<u64>) -> Result<(), i64> {
    let mut ids = alloc::collections::BTreeSet::new();
    for k in WROTE.get().iter() {
        if shared_file().get(k).is_some_and(|c| c.own && c.ino.sleeps() && fs.is_none_or(|f| k.0 == f) && older.is_none_or(|t| c.dirtied <= t)) {
            ids.insert((k.0, k.1));
        }
    }
    let mut err = None;
    for id in ids {
        if let Err(e) = write_back_file(id) {
            err.get_or_insert(e);
        }
    }
    err.map_or(Ok(()), Err)
}

/// 書くのに眠るファイルシステムのキャッシュを書き出すもの (FUSE の書き戻しのキャッシュ: main.rs が fuse::sync_fs を置く)
type SleepySync = fn(Option<usize>) -> Result<(), i64>;
static SLEEPY_SYNC: crate::cell::Early<Option<SleepySync>> = crate::cell::Early::new(None);

pub fn register_sleepy_sync(f: SleepySync) {
    SLEEPY_SYNC.set(Some(f));
}

/// sync(2) と syncfs から: 眠るもの (FUSE) の写しで書いたページと書き戻しのキャッシュを書き出す (fs があればその
/// ファイルシステムだけ)。しくじれば、はじめのエラー
pub fn sync_sleepy(fs: Option<usize>) -> Result<(), i64> {
    let mut err = write_back_sleepy(fs, None).err();
    if let Some(f) = *SLEEPY_SYNC.get()
        && let Err(e) = f(fs)
    {
        err.get_or_insert(e);
    }
    err.map_or(Ok(()), Err)
}

/// msync の前半 (PageTable::msync) が集めたもの: 書き出す (ファイル, はじめのページ, 終わりのページ)、fsync するファイル
pub struct Msync {
    ranges: Bag<((usize, u64), usize, usize)>,
    inos: BTreeMap<(usize, u64), InodeRef>,
    gap: bool,
    einval: bool,
}

/// msync の後半: 書いたページを書き出し、ファイルを fsync (datasync: Linux の msync は vfs_fsync_range(.., 1))。書けな
/// ければそのエラー (Linux も vfs_fsync_range のエラーを先に。aios は書けるまで毎回: fsync-error-sticky)、それから EINVAL、
/// すきまの ENOMEM
pub fn msync_finish(m: Msync) -> Result<(), i64> {
    let mut serr = None;
    for (id, first, last) in m.ranges {
        if let Err(e) = write_out(id, first, last) {
            serr.get_or_insert(e);
        }
    }
    for i in m.inos.into_values() {
        if let Err(e) = i.fsync_file(true).unwrap_or_else(|| crate::vfs::sync_wait(&i, Some(true))) {
            serr.get_or_insert(e);
        }
    }
    if let Some(e) = serr {
        Err(e)
    } else if m.einval {
        Err(-22)
    } else if m.gap {
        Err(-12)
    } else {
        Ok(())
    }
}

/// 読んだ写し (own: ページで持たないファイルシステム) のページ index があれば、そのページで f を呼ぶ (眠らないこと)。
/// FUSE の read と write が写しと同じページを見るように (Linux はページキャッシュが 1 つ)
pub fn with_own_page<R>(id: (usize, u64), index: usize, f: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
    let c = shared_file().get(&(id.0, id.1, index)).filter(|c| c.own && !c.hole)?;
    Some(f(unsafe { core::slice::from_raw_parts_mut(c.page, PGSIZE) }))
}

/// ファイル id のページ index をだれかが写している (ページキャッシュの表で使っているか、写しの表にある)。FUSE の
/// posix_fadvise の DONTNEED が、写しているページをのこす (Linux の mapping_try_invalidate は写しているページを外さない)
pub fn page_held(id: (usize, u64), index: usize) -> bool {
    let key = (id.0, id.1, index);
    PRIV.lock().pages.get(&key).is_some_and(|p| !p.idle()) || shared_file().contains_key(&key)
}

/// ファイル id の [from, to) にかかる、共有の読んだ写し (own) の切れはし (番地と長さ) と、from からの位置を f に
fn own_parts(id: (usize, u64), from: usize, to: usize, mut f: impl FnMut(*mut u8, usize, usize)) {
    if from >= to {
        return;
    }
    for (k, c) in shared_file().range((id.0, id.1, from / PGSIZE)..=(id.0, id.1, (to - 1) / PGSIZE)).filter(|(_, c)| c.own) {
        let base = k.2 * PGSIZE;
        let (a, b) = (from.max(base), to.min(base + PGSIZE));
        f(unsafe { c.page.add(a - base) }, b - a, a - from);
    }
}

/// ページで持たないファイルシステム (ブロックが 1 ページでない ext4、vfat) が、ファイル id の off から buf を書いた: 共有の写し
/// (はじめに読んだもの) にも同じものを。しないと、写している人には見えず、あとで写しを書き出すと、前の中身にもどる
pub fn own_wrote(id: (usize, u64), off: usize, buf: &[u8]) {
    // 写しの書き出しなら、buf は写しそのもの
    own_parts(id, off, off + buf.len(), |p, n, at| unsafe { core::ptr::copy(buf[at..].as_ptr(), p, n) });
}

/// own_wrote と同じ。[from, to) を 0 に (穴あけ、切りつめ、伸ばすとき)
pub fn own_zeroed(id: (usize, u64), from: usize, to: usize) {
    own_parts(id, from, to, |p, n, _| unsafe { core::ptr::write_bytes(p, 0, n) });
}

/// 写しで書いたページを書き出している人 (write_page を呼んでいるタスク。0 は空き)。書き出す中身は写しのページそのものなので、そこから
/// 来た own_changed は、写しからページを外さない: 書き出しは、表から領域を外しているとちゅう (munmap、プロセスの終わり) からも来る
/// ので、同じ表にもう 1 度入らない
static WRITING_BACK: Bkl<[usize; 16]> = Bkl::new([0; 16]);

fn writer_id() -> usize {
    crate::proc::cur_index().unwrap_or(crate::proc::NPROC + crate::smp::id()) + 1
}

/// f (write_page) のあいだ、いまのタスクは書き出している人 (眠ってもよい: タスクごとに覚える)
fn writing_back<R>(f: impl FnOnce() -> R) -> R {
    let me = writer_id();
    let slot = WRITING_BACK.get().iter().position(|&w| w == 0);
    if let Some(i) = slot {
        WRITING_BACK.get()[i] = me;
    }
    let r = f();
    if let Some(i) = slot {
        WRITING_BACK.get()[i] = 0;
    }
    r
}

/// ページで持たないファイルシステム (ブロックが 1 ページでない ext4、vfat) が、ファイル id のページ [first, last] の中身を変えおわった
/// (書いた、切りつめた、穴をあけた。変える前の file_changed と組で、その「後」のかわりに): 表にあるそのファイルのページを捨て
/// (file_changed)、私有 (MAP_PRIVATE) で写して読んだだけのページ (読んだ写し) を、どの写しからも外す。次に触れたら、新しい中身を
/// 読む。Linux では、まだ書いていない私有の写しはページキャッシュのページそのものなので、write はすぐ映る。前は、写している
/// ところは古い中身の写しを持ったままだった (表から先に外れたものも)。共有の写しのページは own_wrote がその場で書きかえている。
/// 私有の写しに書いたページ (コピーオンライト) は、その人のものなので残す。変えているあいだ (眠ったとき) に読まれて写されたものも
/// あるので、変えおわってから呼ぶ。読んだのに、まだ写していない人は、OWN_CHANGES を見て読みなおす (file_page_or_hole、Sleepy::take)
pub fn own_changed(id: (usize, u64), first: usize, last: usize) {
    file_changed(id);
    OWN_CHANGES.fetch_add(1, Ordering::SeqCst);
    if first > last || !mapped(id) || WRITING_BACK.get().contains(&writer_id()) {
        return;
    }
    crate::mappers::each(id, false, |pt, from| pt.drop_some(id, first, last, from, Cut::Stale, &mut false));
}

/// ページで持たないファイルシステムの read_at が読んだ buf (ファイル id の off から) を、共有の写しにあるところは、写しの中身に
/// (まだ書き出していないものも見える)
pub fn own_read(id: (usize, u64), off: usize, buf: &mut [u8]) {
    let (n, dst) = (buf.len(), buf.as_mut_ptr());
    own_parts(id, off, off + n, |p, n, at| unsafe { core::ptr::copy(p, dst.add(at), n) });
}

/// 新しく写すとき (mmap): ファイルの off から len を写し、そこに終わりのページがあって写したことがあれば、終わりの先
/// (同じページの中) を 0 にする (ほかの人が写しで書いたごみが見えない。その人の写しにも映る)。書き出すとき
/// (WriteJob::run) とあわせて、いつ写しても終わりの先は 0: aios がえらんだちがい (mmap-eof-zero)。
/// Linux は終わりの先に書いたものがページキャッシュに残り、あとの写しに見える (mmap(2) の BUGS)
pub fn zero_eof_tail(ino: &InodeRef, off: usize, len: usize) {
    let size = ino.meta().size as usize;
    if size % PGSIZE == 0 || size < off || size >= off.saturating_add(len) {
        return;
    }
    // 大きさは、0 にするところで読みなおす (いまもこのページが終わりのときだけ)
    let zero = |page: *mut u8| {
        ino.size_held(&mut |now| {
            if pg_down(now) == pg_down(size) {
                let n = now % PGSIZE;
                unsafe { core::ptr::write_bytes(page.add(n), 0, PGSIZE - n) };
            }
        })
    };
    if !ino.mapped_writeback() {
        // 共有メモリ (tmpfs) は写しの表を通らない (Vma::shmem): ファイルのページがあれば、それ
        if let Ok(Some(page)) = crate::proc::noio(|| ino.page_frame(pg_down(size), false, &FaultRa::NONE)) {
            zero(page);
            kalloc::put(page);
        }
    } else if let Some(c) = shared_file().get(&file_key(ino, size)).filter(|c| !c.hole) {
        zero(c.page);
    }
}

/// ファイルシステムが id のページ index のブロックをとる: 写しの表が穴の 0 のページを持っていれば、それをそのまま
/// ブロックのページにしてもらう (参照をひとつ足して返す。写している人のページがそのままブロックになるので、書いたものが映る)
// [lockless]
pub fn adopt_hole(id: (usize, u64), index: usize) -> Option<*mut u8> {
    let c = shared_file().get_mut(&(id.0, id.1, index))?;
    if !c.hole {
        return None;
    }
    c.hole = false;
    kalloc::get(c.page);
    Some(c.page)
}

/// ファイル id のページ [first, last] がなくなる (切りつめ、穴あけ。ファイルシステムが、ブロックを外す前に呼ぶ): 写している
/// ところからみな外し (次に触れたら SIGBUS か作りなおし)、表のページも捨てる (書いたものも: 切りつめたところは消える)。
/// private の写しに書いたものは、切りつめ (cows) のときだけ (Linux の unmap_mapping_range の even_cows): 穴をあけても残る
/// (前は消えた: ファイルに書ける人が、それを private に写しているほかの人のメモリを 0 にできた)
pub fn drop_file_pages(id: (usize, u64), first: usize, last: usize, cows: bool) {
    if first > last {
        return;
    }
    // もう、ゆずりながら外してあれば (cuts.rs)、見て回らない
    if mapped(id) && !crate::cuts::done(id, first, last, cows) {
        crate::mappers::each(id, false, |pt, from| pt.drop_file(id, first, last, from, cows, &mut false));
    }
    each_key(id, first, last, |k| {
        if let Some(c) = unshare(k) {
            kalloc::put(c.page);
        }
    });
}

/// 写しの表にある、ファイル id のページ [first, last] の鍵をみな f に。64 ずつ取り出す: f は表から消してよく、ゆずってもよい
fn each_key(id: (usize, u64), first: usize, last: usize, mut f: impl FnMut(&FileKey)) {
    let (mut from, hi) = (first, (id.0, id.1, last));
    loop {
        let (mut buf, mut n) = ([(0usize, 0u64, 0usize); 64], 0);
        for (k, _) in shared_file().range((id.0, id.1, from)..=hi).take(buf.len()) {
            buf[n] = *k;
            n += 1;
        }
        buf[..n].iter().for_each(&mut f);
        if n < buf.len() || buf[n - 1].2 >= last {
            break;
        }
        from = buf[n - 1].2 + 1;
    }
}

/// ファイル id のページ [first, last] のうち、もうだれも写していなくて、書いてもいないものを、ゆずりながら写しの表から捨てる (cuts.rs)
pub fn forget_clean(id: (usize, u64), first: usize, last: usize) {
    let mut n = 0;
    each_key(id, first, last, |k| {
        if shared_file().get(k).is_some_and(|c| !c.dirty) {
            forget_unmapped(k);
        }
        n += 1;
        if n % 64 == 0 {
            crate::proc::give_way();
        }
    });
}

// ---- 読むだけのファイルのページ (ページキャッシュ) ----
// MAP_PRIVATE のファイル (プログラムやライブラリ) のページは、読むだけのあいだはここの 1 枚をみんなで写す
// (書きこみ禁止で写し、書いたときに fault_page のコピーオンライトで自分のものに)。同じプログラムを何度
// 動かしても、ファイルを読みなおさない。ファイルが変わったら (更新時刻か大きさ) 読みなおす。
// 表も 1 つ参照を持つ。priv_max をこえたら、だれも写していないもの (参照が表だけ) から捨てる。
// 大きなロックなしのページフォルト (fast_fault) も読むので、表はスピンロックで守る。そちらはファイルに
// さわれないので、領域を写したときの版 (Backing::File の ver) と同じ版のファイルのページだけを使う。
// 版はファイルに 1 つ (Linux の i_size と同じ: 書いて伸びても、ページごとに書きなおさない)

struct PrivPage {
    page: *mut u8,
    /// ファイルシステムのページそのもの (ファイルシステムも 1 つ参照を持つ)。でなければ読んだ写し
    owned: bool,
    /// owned のうち、ブロックのキャッシュ (FS_PAGES) に数えてあるもの (ext4)。tmpfs のページは owned でも、これではない
    block: bool,
    /// 命令キャッシュをあわせた (sync_icache)。実行できるように写すときに一度 (Linux の PG_dcache_clean)。
    /// 読むだけのページ (read のページキャッシュ) はしない
    synced: bool,
    /// 大きなロックなしの pwrite (write_fast) が書いて、ファイルシステムにまだ渡していない (PageCache の written にある)
    written: bool,
    /// 入れものごとの列 (PageCache::rows) の鍵。入れもののないページは (0, 0)
    row: (u16, u64),
}

/// 大きなロックなしの pwrite (write_fast) を許すしるし。ファイルシステムが大きなロックの中で書いたあと (ext4 の write_at)、
/// 粗い時計が at のうちに、いまの大きさの中の、表にあるファイルシステムのページそのもの (owned) を書きかえるだけなら、
/// inode は 1 バイトも変わらない (ext4 の時刻は粗い時計のもの。setuid / setgid もない) と知らせたもの。inode が書きかわった
/// (statc の箱の版 ino)、IN_MODIFY の見張りが置かれた (WRITE_EPOCH)、ファイルシステムが書きはじめた (file_writing) か
/// 変わった (file_changed) ら使わない
#[derive(Clone, Copy)]
struct WritePermit {
    at: u64,
    ino: u64,
    epoch: u64,
}

struct PageCache {
    pages: BTreeMap<FileKey, PrivPage>,
    /// pages のうち block のものの数 (cached_pages が 2 度数えないように)
    blocks: usize,
    /// ファイルごとの版 (更新時刻と大きさ)。表にあるそのファイルのページは、みなこの版のいまの中身
    vers: BTreeMap<(usize, u64), (u64, u64)>,
    permits: BTreeMap<(usize, u64), WritePermit>,
    /// write_fast が書いたページ (参照をひとつ持つ)。ファイルシステムが書き出す前に受けとって (take_written)、
    /// 中身のブロックに書き出す印をつける。since は列が空でなくなったときの ticks
    written: Vec<Written>,
    written_since: u64,
    /// read で読んだ穴のページ (ページは持たない: 読めば 0)。Linux は穴も 0 のページとしてページキャッシュに入れる
    /// ので、RWF_NOWAIT の読みは、一度読んだ穴を EAGAIN にしない。版は vers (穴だけのファイルも vers を持つ)。書いた
    /// ところ (file_written)、捨てたところ (uncache、file_changed、drop_caches) は外す。pages とかさならない
    holes: alloc::collections::BTreeSet<FileKey>,
    /// memory の入れものに charge したページの列 (shrink_cache_memcg): (入れもの, 入った順の番号) → 鍵。番号は PrivPage の row にも
    rows: BTreeMap<(u16, u64), FileKey>,
    /// つぎの番号
    turn: u64,
    /// shrink_cache の針: つぎに見る鍵
    hand: FileKey,
}

/// holes に入れるのはここまで (ページを持たないので、捨てるのは drop_caches と書いたときだけ)
const HOLES_MAX: usize = 1 << 16;

/// written の列の 1 つ: (鍵, ページ, 書いた人の io の入れもの (blkcg::dirtier))
struct Written(FileKey, *mut u8, u16);

// ページはカーネルのもの (どの CPU からでも)
unsafe impl Send for Written {}

impl PageCache {
    /// key のページを入れる。前のもの (参照は呼んだほうが返す)
    // [lockless]
    fn put(&mut self, key: FileKey, mut p: PrivPage) -> Option<PrivPage> {
        p.row = self.join(key, p.page);
        self.blocks += p.block as usize;
        let old = self.pages.insert(key, p);
        if let Some(o) = &old {
            self.rows.remove(&o.row);
            self.blocks -= o.block as usize;
        }
        old
    }

    /// 入れもの (memcg.rs) の列の後ろへ
    // [lockless]
    fn join(&mut self, key: FileKey, page: *mut u8) -> (u16, u64) {
        let g = crate::memcg::owner(page);
        if g == 0 {
            return (0, 0);
        }
        self.turn += 1;
        self.rows.insert((g, self.turn), key);
        (g, self.turn)
    }

    /// key のページを外す (参照は呼んだほうが返す)
    // [lockless]
    fn take(&mut self, key: &FileKey) -> Option<PrivPage> {
        let p = self.pages.remove(key)?;
        self.rows.remove(&p.row);
        self.blocks -= p.block as usize;
        Some(p)
    }

    /// keys の範囲のページを、n 枚まで外す (木からまとめて抜く: 1 つずつ外すと、大きなファイルで木を何万回もたどる)
    fn take_range(&mut self, keys: core::ops::RangeInclusive<FileKey>, n: usize) -> Vec<*mut u8> {
        let PageCache { pages, rows, blocks, .. } = self;
        pages
            .extract_if(keys, |_, _| true)
            .take(n)
            .map(|(_, p)| {
                rows.remove(&p.row);
                *blocks -= p.block as usize;
                p.page
            })
            .collect()
    }

    /// key のページ (ファイルの版が ver のとき)
    fn get_mut(&mut self, key: &FileKey, ver: (u64, u64)) -> Option<&mut PrivPage> {
        if self.vers.get(&(key.0, key.1)) != Some(&ver) {
            return None;
        }
        self.pages.get_mut(key)
    }

    /// ページを外したあとに: ファイルのページがもうなければ、版も
    // [lockless]
    fn forget_if_empty(&mut self, id: (usize, u64)) {
        if self.pages.range((id.0, id.1, 0)..=(id.0, id.1, usize::MAX)).next().is_none() && !self.has_holes(id) {
            self.vers.remove(&id);
            self.permits.remove(&id);
        }
    }

    /// ファイル id のページをみな外して、参照を返す (大きなファイルのこともあるので、一覧にはしない)
    // [lockless]
    fn remove_file(&mut self, id: (usize, u64)) {
        let PageCache { pages, rows, blocks, .. } = self;
        for (_, p) in pages.extract_if((id.0, id.1, 0)..=(id.0, id.1, usize::MAX), |_, _| true) {
            rows.remove(&p.row);
            *blocks -= p.block as usize;
            kalloc::put(p.page);
        }
        self.drop_holes(id, 0, usize::MAX);
        self.vers.remove(&id);
        self.permits.remove(&id);
    }

    // [lockless]
    fn has_holes(&self, id: (usize, u64)) -> bool {
        !self.holes.is_empty() && self.holes.range((id.0, id.1, 0)..=(id.0, id.1, usize::MAX)).next().is_some()
    }

    /// ファイル id のページ [first, last] の穴の印を外す
    // [lockless]
    fn drop_holes(&mut self, id: (usize, u64), first: usize, last: usize) {
        if self.holes.is_empty() || first > last {
            return;
        }
        self.holes.extract_if((id.0, id.1, first)..=(id.0, id.1, last), |_| true).for_each(drop);
    }
}

impl PrivPage {
    /// だれも写していない (参照が表 (とファイルシステム) だけ)
    // [lockless]
    fn idle(&self) -> bool {
        kalloc::refs(self.page) <= 1 + self.owned as u32
    }
}

// ページはカーネルのもの (どの CPU からでも)
unsafe impl Send for PrivPage {}

/// 表の大きさの目安: メモリの 1/4 (少なくとも 64 MiB)。Firefox の libxul (170 MB) のように、写されたままで
/// 捨てられないページが多くても、読みなおしを繰りかえさないように。メモリが足りなくなったら、
/// こことは別にスワップの側から捨てる (swap.rs)
// [lockless]
fn priv_max() -> usize {
    // 表は 1 枚につきヒープを 160 バイトほど使う (入れもののもの。でなければ 100) (BTreeMap)。ヒープは決まった大きさなので、その 1/4 まで
    // (メモリの多いマシンでも、表がヒープを使いきらないように: 2 GiB で 340 MB ほど)
    (crate::memlayout::ram_size() / PGSIZE / 4).max(16384).min(crate::heap::size() / 4 / PRIV_ENTRY_BYTES)
}

/// 表の 1 枚がヒープを使うおおよそのバイト (はかったもの)
const PRIV_ENTRY_BYTES: usize = 160;

/// 次に捨てる (表をなめる) のは、表がこの数をこえたとき。捨てても減らなければ (みな写されている)、
/// しばらく (priv_max / 8 枚ふえるまで) なめない: 読みこむたびに表をなめると、それだけで重い
static NEXT_SHRINK: AtomicUsize = AtomicUsize::new(0);

static PRIV: SpinLock<PageCache> = SpinLock::new(PageCache {
    pages: BTreeMap::new(),
    blocks: 0,
    vers: BTreeMap::new(),
    permits: BTreeMap::new(),
    written: Vec::new(),
    written_since: 0,
    holes: alloc::collections::BTreeSet::new(),
    rows: BTreeMap::new(),
    turn: 0,
    hand: (0, 0, 0),
});

/// ファイル id を写した領域のうち want に合うものの数 (アドレス空間ごとに 1 度: スレッドは同じ空間を持つ)
pub fn file_maps(id: (usize, u64), want: impl Fn(&Vma) -> bool) -> usize {
    let mut n = 0;
    if !mapped(id) {
        return n;
    }
    crate::mappers::each(id, false, |pt, _| {
        // ロックなしの mmap / munmap が領域の木を変えている途中でないように
        let _h = pt.hold();
        n += pt.vmas_iter().filter(|(_, v)| v.file_id() == Some(id) && want(v)).count();
        None
    });
    n
}

/// ino のページ at から last (含む) のうち、メモリにあるもの、汚れたもの、書いているもの、捨てたもの、さっき捨てたものの数を、まど (CacheBits) 1 つぶん
/// sum に足す (cachestat)。答えは次に見るところ (なければ None)
pub fn cache_step(ino: &InodeRef, first: u64, last: u64, at: u64, sum: &mut [u64; crate::vfs::CacheBits::KINDS]) -> Option<u64> {
    use crate::vfs::CacheBits;
    let mut w = CacheBits::new(at, first, last);
    let mut next = ino.cache_bits(&mut w);
    let (fs, i) = ino.id();
    let key = |p: u64| (fs, i, p.min(usize::MAX as u64) as usize);
    let (here, ahead) = (key(w.from)..key(w.end()), key(w.end())..=key(u64::MAX));
    let mut seen = |k: &FileKey| next = next.min(k.2 as u64);
    for (k, c) in shared_file().range(here.clone()) {
        w.set(CacheBits::HAVE, k.2 as u64);
        if c.dirty {
            w.set(CacheBits::DIRTY, k.2 as u64);
        }
    }
    shared_file().range(ahead.clone()).next().map(|(k, _)| seen(k));
    let c = PRIV.lock();
    for (k, p) in c.pages.range(here.clone()) {
        w.set(CacheBits::HAVE, k.2 as u64);
        if p.written {
            w.set(CacheBits::DIRTY, k.2 as u64);
        }
    }
    c.holes.range(here).for_each(|k| w.set(CacheBits::HAVE, k.2 as u64));
    c.pages.range(ahead.clone()).next().map(|(k, _)| seen(k));
    c.holes.range(ahead).next().map(seen);
    drop(c);
    (0..CacheBits::KINDS).for_each(|k| sum[k] += w.count(k));
    (next <= last && next != u64::MAX).then_some(next)
}

/// ファイルシステムがブロックのキャッシュ (extfs.rs の Blocks) に持つページの数。表にもあるもの (block) も入れて
static FS_PAGES: AtomicUsize = AtomicUsize::new(0);

/// ブロックのキャッシュに n 枚入れた
// [lockless]
pub fn fs_pages_add(n: usize) {
    FS_PAGES.fetch_add(n, Ordering::Relaxed);
}

/// ブロックのキャッシュから n 枚外した
// [lockless]
pub fn fs_pages_sub(n: usize) {
    FS_PAGES.fetch_sub(n, Ordering::Relaxed);
}

/// ファイルのキャッシュのページの数 (/proc/meminfo の Cached と MemAvailable)。表のものと、表にはなくてファイルシステムだけが
/// 持つもの (表の上限をこえたぶん、表からだけ外したぶん、メタデータ)。前は表のものだけで、RAM の 1/4 をこえて読むと、のこりが
/// だれのものでもない RAM に見えた。どちらも、足りなくなれば捨てる (reclaim: 表から、つぎに shrinker)
pub fn cached_pages() -> usize {
    all_cached(&PRIV.lock())
}

/// 落ちたときに: ロックを待たない (lastwords.rs)
pub fn cached_pages_try() -> Option<usize> {
    Some(all_cached(&*PRIV.try_lock()?))
}

/// (ファイルシステムが先に入れて、あとに外すので、FS_PAGES のほうが少ないのは、ちょうど動かしているあいだだけ)
fn all_cached(c: &PageCache) -> usize {
    c.pages.len() + FS_PAGES.load(Ordering::Relaxed).saturating_sub(c.blocks)
}

/// 表のページの数だけ。ヒープの遅い道 (shrink_cache_try) が捨てられるのは、これだけ
pub fn table_cached() -> usize {
    PRIV.lock().pages.len()
}

/// shrink_cache で捨てたページの数
static SHRUNK: AtomicUsize = AtomicUsize::new(0);

/// /proc/ai/mem の page_cache: 表のページの数と上限、ファイルシステムが持つページの数 (fs_pages) と、そのうち表にないもの (fs_only)、変わった数、読みそこね (ページキャッシュになかった) の数と時間、
/// 捨てた数、ファイルごとのページの数 (多い順に 20 まで。大きさと、名前はパスの覚えにあれば)
pub fn page_cache_json() -> alloc::string::String {
    use alloc::format;
    let mut files: Vec<((usize, u64), usize)> = Vec::new();
    let (total, fs, only) = {
        let c = PRIV.lock();
        // 鍵は (fs, ino, ページ) の順なので、同じファイルは並ぶ
        for (k, _) in c.pages.iter() {
            match files.last_mut() {
                Some((id, n)) if *id == (k.0, k.1) => *n += 1,
                _ => files.push(((k.0, k.1), 1)),
            }
        }
        (c.pages.len(), FS_PAGES.load(Ordering::Relaxed), all_cached(&c) - c.pages.len())
    };
    files.sort_by_key(|(_, n)| core::cmp::Reverse(*n));
    files.truncate(20);
    let mut list = Vec::new();
    for ((fs, ino), n) in files {
        let size = PRIV.lock().vers.get(&(fs, ino)).map_or(0, |v| v.1);
        let name = crate::vfs::path_of_id((fs, ino)).map_or(alloc::string::String::new(), |p| format!(",\"name\":\"{}\"", crate::debug::esc(&p)));
        list.push(format!("{{\"fs\":{},\"ino\":{},\"pages\":{},\"size\":{}{}}}", fs, ino, n, size, name));
    }
    let (miss, ns) = (FAULT_KIND[9].0.load(Ordering::Relaxed), FAULT_KIND[9].1.load(Ordering::Relaxed));
    format!(
        "{{\"pages\":{},\"max\":{},\"fs_pages\":{},\"fs_only\":{},\"changes\":{},\"misses\":{},\"miss_ns\":{},\"shrunk\":{},\"files\":[{}]}}",
        total,
        priv_max(),
        fs,
        only,
        CHANGES.load(Ordering::Relaxed),
        miss,
        ns,
        SHRUNK.load(Ordering::Relaxed),
        list.join(",")
    )
}

/// posix_fadvise の DONTNEED: ino の off から len バイト (0 なら終わりまで) にまるごと入るページを、だれも写していなければ
/// 表から外す (かかっているだけのページは外さない: Linux と同じ)。何も借りていないところで: すこしずつ、ゆずりながら
pub fn uncache(ino: &InodeRef, off: usize, len: usize) {
    let id = ino.id();
    let first = off.div_ceil(PGSIZE);
    let last = if len == 0 { usize::MAX } else { ((off + len) / PGSIZE).saturating_sub(1) };
    if last < first {
        return;
    }
    let mut at = first;
    loop {
        let mut c = PRIV.lock();
        let some: Vec<(FileKey, bool)> = c.pages.range((id.0, id.1, at)..=(id.0, id.1, last)).take(SOME).map(|(k, p)| (*k, p.idle())).collect();
        for (k, _) in some.iter().filter(|x| x.1) {
            if let Some(p) = c.take(k) {
                kalloc::put(p.page);
            }
        }
        let end = some.last().map_or(last, |x| x.0.2);
        if some.len() < SOME || end == last {
            c.drop_holes(id, first, last);
            c.forget_if_empty(id);
            break;
        }
        at = end + 1;
        drop(c);
        crate::proc::give_way();
    }
    // 穴の 0 のページも、だれも写していなければ (参照が表だけ)
    let mut at = first;
    loop {
        let some: Vec<(FileKey, bool)> = shared_file().range((id.0, id.1, at)..=(id.0, id.1, last)).take(SOME).map(|(k, s)| (*k, s.hole && kalloc::refs(s.page) <= 1)).collect();
        for (k, _) in some.iter().filter(|x| x.1) {
            if let Some(s) = unshare(k) {
                kalloc::put(s.page);
            }
        }
        match some.last() {
            Some(x) if some.len() == SOME && x.0.2 < last => at = x.0.2 + 1,
            _ => break,
        }
        crate::proc::give_way();
    }
}

/// だれも写していないページを捨てる (n 枚まで)。捨てた数
// [lockless]
pub fn shrink_cache(n: usize) -> usize {
    shrink_cache_look(n, usize::MAX).0
}

/// shrink_cache の、針のところから look 枚まで見るものと、だれかが写しているファイルシステムのページのおよその数 (見たところの
/// 割合から)。前は毎回はじめから見たので、大きなモデルを写したままメモリが足りなくなると、回収のたびに何十万枚もめぐった
///
/// 捨てるものの一覧は、決まった大きさ (LOT) に分けて: メモリを空ける道なので、ここで大きなものを取ってはいけない。前は n 枚の一覧を
/// 1 本の Vec にならべたので、RAM の多いマシン (表に 100 万枚) では 1 度に 3 MB の続いた場所がいり、空きがたくさんあっても
/// 割れていれば panic した。表のロックも、そのあいだ持ったままだった
// [lockless]
fn shrink_cache_look(n: usize, look: usize) -> (usize, usize) {
    const LOT: usize = 64;
    let (mut freed, mut mapped, mut seen, mut len) = (0, 0, 0, None);
    loop {
        let mut keys: [FileKey; LOT] = [(0, 0, 0); LOT];
        let mut pages = [core::ptr::null_mut(); LOT];
        let (mut m, mut at) = (0, 0);
        let end;
        {
            let mut c = PRIV.lock();
            // 見るのは、はじめにあった数だけ (ひとまわり) まで
            let look = look.min(*len.get_or_insert(c.pages.len()));
            let (hand, mut next) = (c.hand, None);
            for (k, p) in c.pages.range(hand..) {
                if m == LOT || at == 16 * LOT || freed + m >= n || seen >= look {
                    next = Some(*k);
                    break;
                }
                (at, seen) = (at + 1, seen + 1);
                if p.idle() {
                    keys[m] = *k;
                    m += 1;
                } else {
                    mapped += p.owned as usize;
                }
            }
            // おわりまで来たら、はじめへ
            c.hand = next.unwrap_or((0, 0, 0));
            // 鍵の順なので、同じファイルは並ぶ
            for i in 0..m {
                let k = keys[i];
                pages[i] = c.take(&k).map_or(core::ptr::null_mut(), |p| p.page);
                if i + 1 == m || (keys[i + 1].0, keys[i + 1].1) != (k.0, k.1) {
                    c.forget_if_empty((k.0, k.1));
                }
            }
            end = freed + m >= n || seen >= look || at == 0 && hand == (0, 0, 0);
        }
        for &p in pages[..m].iter().filter(|p| !p.is_null()) {
            kalloc::put(p);
        }
        freed += m;
        if end {
            break;
        }
    }
    SHRUNK.fetch_add(freed, Ordering::Relaxed);
    (freed, (mapped as u64 * len.unwrap_or(0) as u64 / seen.max(1) as u64) as usize)
}

/// 入れもの s (memcg.rs の番号) と子孫が charge したページを、だれも写していなければ表から n 枚まで外す (入れものの中の
/// 回収: reclaim_memcg)。ファイルシステムのページそのもの (ext4) はファイルシステムがまだ持つので、その shrinker が
/// あとで捨てる。列は look こまで見る。外して空いた (読んだ写しの) 数
fn shrink_cache_memcg(s: u16, n: usize, look: usize) -> usize {
    let mut gone = Vec::new();
    {
        let mut c = PRIV.lock();
        let mut files = alloc::collections::BTreeSet::new();
        let mut from = 0;
        // 列のある入れものを、番号の順に
        while let Some(g) = c.rows.range((from, 0)..).next().map(|(r, _)| r.0) {
            from = g + 1;
            if !crate::memcg::descends(g, s) {
                continue;
            }
            // 後ろへ回すと番号が変わる (turn): いまあるものだけを、1 度ずつ。列は長いことがあるので、すこしずつ写して
            let (end, mut after, mut left) = (c.turn, 0, look);
            while gone.len() < n && left > 0 && after <= end {
                let row: Vec<((u16, u64), FileKey)> = c.rows.range((g, after)..=(g, end)).take(left.min(256)).map(|(r, k)| (*r, *k)).collect();
                let Some(last) = row.last() else { break };
                (after, left) = (last.0.1 + 1, left - row.len());
                for (r, k) in row {
                    if gone.len() >= n {
                        break;
                    }
                    let Some(p) = c.pages.get(&k) else { continue };
                    if p.idle() && !p.written && crate::memcg::owner(p.page) == g {
                        gone.push((p.page, p.owned));
                        c.take(&k);
                        files.insert((k.0, k.1));
                    } else {
                        let page = p.page;
                        c.rows.remove(&r);
                        let row = c.join(k, page);
                        if let Some(p) = c.pages.get_mut(&k) {
                            p.row = row;
                        }
                    }
                }
            }
        }
        for id in files {
            c.forget_if_empty(id);
        }
    }
    let freed = gone.iter().filter(|g| !g.1).count();
    for (p, _) in gone {
        kalloc::put(p);
    }
    SHRUNK.fetch_add(freed, Ordering::Relaxed);
    freed
}

/// 写しを外したページ (鍵とそのページ。同じファイルのものは並ぶ) を、もうだれも写していなければ、表からも、ファイルシステムの
/// キャッシュからもすぐ捨てる。前は、外したあとで表と ext4 の列をはじめからさがした: 写したページの多い小さな入れものでは、32 枚
/// 空けるたびに何千枚もめぐり、列の順で先に見つかる、先読みしたばかりのページのほうを捨てた
fn drop_unmapped_pages(gone: &[(FileKey, *mut u8)]) {
    if gone.is_empty() {
        return;
    }
    let mut freed = Vec::new();
    {
        let mut c = PRIV.lock();
        for (i, (k, page)) in gone.iter().enumerate() {
            if c.pages.get(k).is_some_and(|p| p.page == *page && p.idle() && !p.written) {
                c.take(k);
                freed.push(*page);
            }
            if gone.get(i + 1).is_none_or(|(n, _)| (n.0, n.1) != (k.0, k.1)) {
                c.forget_if_empty((k.0, k.1));
            }
        }
    }
    for &p in &freed {
        kalloc::put(p);
    }
    SHRUNK.fetch_add(freed.len(), Ordering::Relaxed);
    let f = DROPPER.load(Ordering::Acquire);
    if f == 0 {
        return;
    }
    // SAFETY: register_dropper が fn(usize, &[*mut u8]) だけを置く
    let f: fn(usize, &[*mut u8]) = unsafe { core::mem::transmute::<usize, fn(usize, &[*mut u8])>(f) };
    for run in gone.chunk_by(|a, b| a.0.0 == b.0.0) {
        let ps: Vec<*mut u8> = run.iter().map(|g| g.1).collect();
        f(run[0].0.0, &ps);
    }
}

/// ヒープの遅い道 (heap::reclaim) から: 表のロックが取れれば、だれも写していないページを n 枚まで捨てる。
/// ヒープを使わない (使うと、またそこへ来る)。捨てた数
pub fn shrink_cache_try(n: usize) -> usize {
    let Some(mut c) = PRIV.try_lock() else { return 0 };
    let mut freed = 0;
    let mut from: Option<FileKey> = None;
    while freed < n {
        let next = match from {
            None => c.pages.iter().find(|(_, p)| p.idle()).map(|(k, _)| *k),
            Some(k) => c.pages.range(k..).find(|(_, p)| p.idle()).map(|(k, _)| *k),
        };
        let Some(k) = next else { break };
        if let Some(p) = c.take(&k) {
            kalloc::put(p.page);
            freed += 1;
        }
        c.forget_if_empty((k.0, k.1));
        from = Some(k);
    }
    SHRUNK.fetch_add(freed, Ordering::Relaxed);
    freed
}

/// file_changed の数 (読みこんでいるあいだに変わったら、表に入れない)
static CHANGES: AtomicUsize = AtomicUsize::new(0);
/// own_changed の数 (ページで持たないファイルの中身が変わって、私有の写しから読んだページを外した)。読んでいるあいだに変わったら、
/// その読んだ写しは写さずに読みなおす。CHANGES (どのファイルのどの書きこみでも進む) で見ると、FUSE の私有の写しが、ほかの人が
/// 何か書くたびに読みなおすことになる
static OWN_CHANGES: AtomicUsize = AtomicUsize::new(0);

/// 表のロックを放さずに見るページの数 (forget_file と uncache: ほかの CPU のフォルトと read も取る)
const SOME: usize = 512;

/// file_changed の前に (何も借りず、大きなロックは持たなくてよい): 表にあるそのファイルのページを、すこしずつ捨てておく。あいだに
/// 入ったものは、file_changed が捨てる
pub fn forget_file(id: (usize, u64)) {
    loop {
        let some: Vec<*mut u8> = PRIV.lock().take_range((id.0, id.1, 0)..=(id.0, id.1, usize::MAX), SOME);
        some.iter().for_each(|&p| kalloc::put(p));
        if some.len() < SOME {
            break;
        }
    }
}

/// ファイルシステム fs を外した: 表にある、そのファイルのページをみな、すこしずつ捨てる (Linux の evict_inodes)。umount -l のあとで
/// まだ写している人のページはのこす (書いたものは、その人が外すときと、ときどきの書き出しで)
pub fn forget_fs(fs: usize) {
    let all = (fs, 0, 0)..=(fs, u64::MAX, usize::MAX);
    loop {
        let some: Vec<*mut u8> = PRIV.lock().take_range(all.clone(), SOME);
        some.iter().for_each(|&p| kalloc::put(p));
        if some.len() < SOME {
            break;
        }
        crate::proc::give_way();
    }
    {
        let mut c = PRIV.lock();
        c.holes.retain(|k| k.0 != fs);
        c.vers.retain(|k, _| k.0 != fs);
        c.permits.retain(|k, _| k.0 != fs);
    }
    let keys: Vec<FileKey> = shared_file().range(all).map(|(k, _)| *k).collect();
    release_shared(&keys, false);
}

/// ファイル (id) の中身が変わる (書く、切りつめる): 表にあるそのファイルのページを捨てる。
/// 写しているところは自分の参照を持っているのでそのまま (MAP_PRIVATE で、写したあとの変更が見えるかは決まっていない)。
/// 更新時刻は秒までなので、版 (ver) だけでは同じ秒の同じ大きさの書きかえを見分けられない
// [lockless]
pub fn file_changed(id: (usize, u64)) {
    CHANGES.fetch_add(1, Ordering::SeqCst);
    // 大きなロックなしの pwrite がいま写しているものは、終わるのを待つ (写しているページは参照を持っている)
    let _w = write_lock(id);
    PRIV.lock().remove_file(id);
}

/// ファイルシステムが id に書く前に (file_written とくみで。表にあるそのファイルのページが、みなファイルシステムの
/// ページそのもの (owned) で、その場で書きかえるとき: ext4)。いま読みこんでいるものは表に入れない
// [lockless]
pub fn file_writing(id: (usize, u64)) {
    CHANGES.fetch_add(1, Ordering::SeqCst);
    // 大きなロックなしの pwrite は、書きおわる (write_permit) まで待たせる: 同じところへの書きこみが、まざらないように
    // (Linux も i_rwsem で 1 つずつ)。いま書いているもの (表のロックの中) は、ロックを取ったときには終わっている
    write_permit_drop(id);
}

/// write_fast の数: [0] 書いた、ふつうの道へ行ったわけ: [1] 許しがない・古い、[2] 大きさの外かページが表にない、
/// [3] ユーザーのページが写っていない、[4] 書いたページの列が長いか古い (ファイルシステムに書き出させる)。/proc/bkl に出す
pub static WRITE_FAST: crate::cell::Tally<5> = crate::cell::Tally::new();

/// IN_MODIFY の見張りが置かれるたびに増える: それより前の write_fast の許しは使わない
static WRITE_EPOCH: AtomicU64 = AtomicU64::new(0);

/// write_fast が書いたページの列の長さと、古さ (ticks) の上限。こえたらふつうの道へ (そこでファイルシステムが書き出す)。
/// いっぱいになった 1 回は、列のページにみな書き出す印をつけるあいだ止まる (Linux は書くたびにページに PG_dirty を
/// つけるので止まらない): 4096 (16 MiB) では 7 ms 止まったので 512 (2 MiB) ずつ
const WRITTEN_MAX: usize = 512;
const WRITTEN_AGE: u64 = 5 * crate::timer::HZ;

/// 大きなロックなしの pwrite (write_fast) が写すあいだ持つ、ファイルごとのロック (id で 64 に分ける: 同じ箱のほかの
/// ファイルとは 1 つずつ)。同じファイルへの書きこみはまざらない (Linux の i_rwsem)。ファイルシステムが書きはじめるとき
/// (write_permit_drop)、ページを捨てるとき (file_changed)、許しをみな古くするとき (write_permits_revoke) も取って、写して
/// いる途中のものが終わるのを待つ。取る順は WRITE_LOCKS → PRIV
static WRITE_LOCKS: [SpinLock<()>; 64] = [const { SpinLock::new(()) }; 64];

// [lockless]
fn write_lock(id: (usize, u64)) -> crate::spinlock::Guard<'static, ()> {
    WRITE_LOCKS[(id.0.wrapping_mul(31) ^ id.1 as usize) % WRITE_LOCKS.len()].lock()
}

/// ファイルシステムが id に書いて、時刻を at にした (大きなロックの中で): 粗い時計が at のうちは、write_fast で書いてよい
/// (WritePermit)
pub fn write_permit(id: (usize, u64), at: u64) {
    let p = WritePermit { at, ino: crate::statc::ino_ver(id), epoch: WRITE_EPOCH.load(Ordering::SeqCst) };
    let mut c = PRIV.lock();
    if c.vers.contains_key(&id) {
        c.permits.insert(id, p);
    }
}

// [lockless]
pub fn write_permit_drop(id: (usize, u64)) {
    let _w = write_lock(id);
    let mut c = PRIV.lock();
    if !c.permits.is_empty() {
        c.permits.remove(&id);
    }
}

/// IN_MODIFY の見張りが置かれた: write_fast の許しをみな古くする (inotify のできごとはふつうの道が出す)
pub fn write_permits_revoke() {
    WRITE_EPOCH.fetch_add(1, Ordering::SeqCst);
    // いま write_fast の中で写しているもの (ファイルごとのロックを持っている) が終わるのを待つ
    for l in WRITE_LOCKS.iter() {
        drop(l.lock());
    }
}

/// 大きなロックなしの pwrite64 (file::fast_pwrite): ファイル id の off から len バイトを、ユーザーの va から、表にある
/// ファイルシステムのページそのもの (ext4 のブロックのキャッシュのページ) へ写す。許し (WritePermit) がいまの tick で新しく、
/// 大きさの中で、ページがみな表にあるときだけ。書いたページは written の列に入れ、ファイルシステムが書き出す前に
/// 受けとる (take_written)。Linux の generic_perform_write と同じく、ページキャッシュに書くだけ (書き出しはあとで)。
/// ほかは None でふつうの道へ (書きかけでやめたら、そこまでのページも列に入れてから: ふつうの道がもう一度書く)
// [lockless]
pub fn write_fast(pt: &PageTable, id: (usize, u64), off: usize, va: usize, len: usize) -> Option<usize> {
    let end = off.checked_add(len)?;
    // ユーザーのところが写っていなければ、ページにさわる前にふつうの道へ (フォルトで写す)
    if !pt.readable_nofault(va, len) {
        WRITE_FAST.count(3);
        return None;
    }
    // ext4 の時刻も粗い時計: 進んでいなければ、ふつうの道が書いても時刻は変わらない (時計は読まない)
    let at = crate::timer::coarse_epoch_ns();
    let ino = crate::statc::ino_ver(id);
    let (first, last) = (off / PGSIZE, (end - 1) / PGSIZE);
    // 写すあいだは、このファイルのロックだけを持つ (表のロック PRIV は、確かめるあいだと印をつけるあいだだけ: ちがう
    // ファイルなら、いくつもの CPU で同時に写す)。写すページは参照を持っておく (表から外されても捨てられない)
    let _w = write_lock(id);
    let mut held = [core::mem::MaybeUninit::<(FileKey, *mut u8)>::uninit(); WRITE_PAGES];
    let mut n = 0;
    // 書いた印がみなもうついていて (written の列にある)、写すあいだにファイルシステムが列を受けとらなければ
    // (TAKEN が同じ)、あとで表のロックを取りなおさなくてよい
    let mut all_written = true;
    let taken = TAKEN.load(Ordering::Acquire);
    let now = crate::timer::coarse_ticks();
    {
        let mut g = PRIV.lock();
        let c = &mut *g;
        let ok = c.permits.get(&id).is_some_and(|w| w.at == at && w.ino == ino && w.epoch == WRITE_EPOCH.load(Ordering::SeqCst));
        if !ok {
            WRITE_FAST.count(1);
            return None;
        }
        if !c.written.is_empty() && (c.written.len() >= WRITTEN_MAX || now >= c.written_since + WRITTEN_AGE) {
            WRITE_FAST.count(4);
            return None;
        }
        let have = c.pages.range((id.0, id.1, first)..=(id.0, id.1, last)).filter(|(_, p)| p.owned).count();
        if c.vers.get(&id).is_none_or(|v| (v.1 as usize) < end) || have != last - first + 1 || have > WRITE_PAGES {
            WRITE_FAST.count(2);
            return None;
        }
        for (k, p) in c.pages.range_mut((id.0, id.1, first)..=(id.0, id.1, last)) {
            // 書きかわるページは、実行するときに命令キャッシュをあわせなおす
            p.synced = false;
            all_written &= p.written;
            kalloc::get(p.page);
            held[n].write((*k, p.page));
            n += 1;
        }
    }
    let held = unsafe { core::slice::from_raw_parts(held.as_ptr() as *const (FileKey, *mut u8), n) };
    let mut done = 0;
    let mut copied = true;
    for &(k, page) in held {
        let pos = k.2 * PGSIZE;
        let (from, to) = (off.max(pos), end.min(pos + PGSIZE));
        let dst = unsafe { core::slice::from_raw_parts_mut(page.add(from - pos), to - from) };
        copied = pt.copy_in_nofault(va + (from - off), dst);
        done += 1;
        if !copied {
            break;
        }
    }
    // 書いたページに印をつけて written の列へ (持っていた参照を列にわたす。書きかけでやめたら、そこまでのページも:
    // ふつうの道がもう一度書く)。ほかの道 (file_page) が表から外していても、列には入れる (take_written はそのまま
    // ファイルシステムに渡し、まだブロックのキャッシュのページなら書き出す印がつく)
    if !(copied && all_written && TAKEN.load(Ordering::Acquire) == taken) {
        let mut put = [core::ptr::null_mut::<u8>(); WRITE_PAGES];
        let mut np = 0;
        let by = crate::blkcg::dirtier();
        {
            let mut g = PRIV.lock();
            let PageCache { pages, written, written_since, .. } = &mut *g;
            for (i, &(k, page)) in held.iter().enumerate() {
                let in_table = pages.get_mut(&k).filter(|p| p.page == page);
                if i >= done || in_table.as_ref().is_some_and(|p| p.written) {
                    put[np] = page;
                    np += 1;
                    continue;
                }
                if let Some(p) = in_table {
                    p.written = true;
                }
                if written.is_empty() {
                    *written_since = now;
                }
                written.push(Written(k, page, by));
            }
        }
        for &p in &put[..np] {
            kalloc::put(p);
        }
    } else {
        // みな列にあるまま: 持っていた参照を返すだけ
        for &(_, page) in held {
            kalloc::put(page);
        }
    }
    if !copied {
        WRITE_FAST.count(3);
        return None;
    }
    WRITE_FAST.count(0);
    Some(len)
}

/// take_written がページを受けとった回数 (write_fast が、写すあいだに列から出されたかを見る)
static TAKEN: AtomicU64 = AtomicU64::new(0);

/// write_fast が 1 度に写すページの数の上限 (fast_pwrite の 256 KiB と、端のページ)
const WRITE_PAGES: usize = 256 * 1024 / PGSIZE + 1;

/// ファイルシステム fs が書き出す前に (大きなロックの中で): write_fast が書いたページ (ino, ページの番号, ページ,
/// 書いた人の入れもの)。ページの参照をひとつずつ持ったもの (呼んだほうが、書き出す印をつけてから返す)
pub fn take_written(fs: usize) -> Vec<(u64, usize, *mut u8, u16)> {
    let mut g = PRIV.lock();
    let c = &mut *g;
    if c.written.is_empty() {
        return Vec::new();
    }
    let PageCache { pages, written, written_since, .. } = c;
    let mut out = Vec::new();
    TAKEN.fetch_add(1, Ordering::Release);
    written.retain(|Written(k, page, by)| {
        if k.0 != fs {
            return true;
        }
        // 印を落とすのは書き出す前: このあと write_fast がまた書いたら、また列に入る (次に書き出す)
        if let Some(p) = pages.get_mut(k)
            && p.page == *page
        {
            p.written = false;
        }
        out.push((k.1, k.2, *page, *by));
        false
    });
    if !written.is_empty() && !out.is_empty() {
        *written_since = crate::timer::coarse_ticks();
    }
    out
}

/// ファイルシステムが id のページ [first, last] に書いた (file_writing のあと): 表にあるそのファイルのページはそのまま
/// (その場で書きかわった)、版を ver (書いたあとの更新時刻と大きさ) に。pages (書いたページの (番号, ファイルシステムの
/// ページ)。参照をひとつずつ持ったもの) も表に入れる: Linux と同じく、書いたものはページキャッシュにある (書いて
/// すぐ読むとき、ファイルシステムを引きなおさない)。表がいっぱいか、RWF_DONTCACHE なら入れない
// [lockless]
pub fn file_written(id: (usize, u64), ver: (u64, u64), first: usize, last: usize, pages: Vec<(usize, *mut u8)>) {
    CHANGES.fetch_add(1, Ordering::SeqCst);
    // その場で書きかえただけ (書いたページはどれも、もう表にあるファイルシステムのページそのもので、版も同じ。
    // 上書きをくりかえすデータベースやログ): 命令キャッシュの印を落とし、書くために足した参照を返すだけ
    if !pages.is_empty() && !crate::proc::dontcache_on() {
        let mut c = PRIV.lock();
        if c.vers.get(&id) == Some(&ver) && pages.iter().all(|(i, p)| c.pages.get(&(id.0, id.1, *i)).is_some_and(|e| e.owned && e.page == *p)) {
            if first <= last {
                for (_, p) in c.pages.range_mut((id.0, id.1, first)..=(id.0, id.1, last)) {
                    p.synced = false;
                }
            }
            c.drop_holes(id, first, last);
            drop(c);
            for (_, p) in pages {
                kalloc::put(p);
            }
            return;
        }
    }
    let room = !pages.is_empty() && !crate::proc::dontcache_on() && make_room();
    let max = priv_max();
    let mut freed = Vec::new();
    {
        let mut c = PRIV.lock();
        // 書きかわったページは、実行するときに命令キャッシュをあわせなおす
        if first <= last {
            for (_, p) in c.pages.range_mut((id.0, id.1, first)..=(id.0, id.1, last)) {
                p.synced = false;
            }
        }
        // 書いたところはもう穴でない (かもしれない)。のこる穴の印も版をいまに (穴だけのファイルも)
        c.drop_holes(id, first, last);
        let have = c.pages.range((id.0, id.1, 0)..=(id.0, id.1, usize::MAX)).next().is_some() || c.has_holes(id);
        if have || room {
            c.vers.insert(id, ver);
        }
        for (index, page) in pages {
            let key = (id.0, id.1, index);
            if !room || c.pages.len() >= max || crate::heap::tight() {
                if !c.pages.get(&key).is_some_and(|p| p.page == page) {
                    // 表に入れられない。前の版のページが残っていたら (ないはず) それも
                    if let Some(o) = c.take(&key) {
                        freed.push(o.page);
                    }
                }
                freed.push(page);
                continue;
            }
            c.holes.remove(&key);
            if let Some(o) = c.put(key, PrivPage { page, owned: true, block: true, synced: false, written: false, row: (0, 0) }) {
                freed.push(o.page);
            }
        }
        if !have {
            c.forget_if_empty(id);
        }
    }
    for p in freed {
        kalloc::put(p);
    }
    // RWF_DONTCACHE: 書いたところのページは、だれも写していなければ外す (Linux は書き出したあとに捨てる。pages の参照を
    // 返したあとで: 返す前はだれかが持っているように見える)
    if crate::proc::dontcache_on() && first <= last {
        let mut c = PRIV.lock();
        let keys: Vec<FileKey> = c.pages.range((id.0, id.1, first)..=(id.0, id.1, last)).filter(|(_, p)| p.idle()).map(|(k, _)| *k).collect();
        let mut gone = Vec::new();
        for k in keys {
            if let Some(p) = c.take(&k) {
                gone.push(p.page);
            }
        }
        c.forget_if_empty(id);
        drop(c);
        for p in gone {
            kalloc::put(p);
        }
    }
}

/// 表に入れる前に: 上限をこえていたら、だれも写していないものを捨てる。ヒープが混んでいて入れられなければ false
// [lockless]
fn make_room() -> bool {
    let max = priv_max();
    if PRIV.lock().pages.len() >= max.max(NEXT_SHRINK.load(Ordering::Relaxed)) {
        shrink_cache(max / 8);
        NEXT_SHRINK.store(PRIV.lock().pages.len() + max / 8, Ordering::Relaxed);
    }
    // ヒープが混んでいたら、写されていないものを捨てる。それでも混んでいれば表に入れない
    if crate::heap::crowded() {
        shrink_cache(max / 8);
    }
    !crate::heap::tight()
}

/// read が読んだ穴のページ foff を holes に (版は (mtime, size)。読んでいるあいだにどこかのファイルが変わった
/// (changes がちがう)、RWF_DONTCACHE、ほかの版のページがあれば、そのファイルの印をみな外してこの版で)
fn note_hole(ino: &InodeRef, foff: usize, ver: (u64, u64), changes: usize) {
    if CHANGES.load(Ordering::SeqCst) != changes || crate::proc::dontcache_on() || crate::proc::noio_on() {
        return;
    }
    let key = file_key(ino, foff);
    let id = (key.0, key.1);
    let mut c = PRIV.lock();
    if c.holes.len() >= HOLES_MAX || c.holes.contains(&key) && c.vers.get(&id) == Some(&ver) {
        return;
    }
    if c.vers.get(&id).is_some_and(|v| *v != ver) {
        c.remove_file(id);
    }
    c.vers.insert(id, ver);
    if !c.pages.contains_key(&key) {
        c.holes.insert(key);
    }
}

/// ページキャッシュを通して読む (大きなロックを持って。ino は page_cacheable なもの)。ふつうのファイルでなければ
/// そのまま read_at。読んだページは表に残るので、次からは read_fast (ロックなし) で読める
pub fn read_cached(ino: &InodeRef, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
    let _p = crate::debug::span("vm:read_cached");
    let m = ino.meta();
    if m.mode & crate::vfs::S_IFMT != crate::vfs::S_IFREG {
        return ino.read_at(off, buf);
    }
    let size = m.size as usize;
    if off >= size {
        return Ok(0);
    }
    let n = buf.len().min(size - off);
    let hint = crate::proc::read_hint();
    let last = (off / PGSIZE + hint.want).max((off + n).div_ceil(PGSIZE));
    let mut done = 0;
    while done < n {
        let pos = off + done;
        let po = pos % PGSIZE;
        let k = (PGSIZE - po).min(n - done);
        let changes = CHANGES.load(Ordering::SeqCst);
        match file_page_or_hole(ino, pos - po, &FaultRa { want: last - pos / PGSIZE, ..hint }) {
            Some(Some(page)) => {
                unsafe { core::ptr::copy_nonoverlapping(page.add(po), buf[done..].as_mut_ptr(), k) };
                kalloc::put(page);
                done += k;
            }
            // 穴: 0 を写すだけ (写しの表の 0 のページは inode を持つので、read で作ると、だれも写していないのに
            // 残って、消したファイルが片づかない。Linux も穴の read は 0 を写すだけで inode を持たない)
            Some(None) => {
                note_hole(ino, pos - po, meta_ver(&m), changes);
                buf[done..done + k].fill(0);
                done += k;
            }
            // ページがとれない (メモリが足りない、または noio でキャッシュになかった): 残りはじかに
            // (noio なら EAGAIN か、ここまでの分)
            None => {
                return match ino.read_at(pos, &mut buf[done..n]) {
                    Ok(k) => Ok(done + k),
                    // 覚えておくページがとれなかった: 空けてから、頭から (file::read_sleepable)
                    Err(e) if e == -crate::vfs::ENOSPC => Err(e),
                    // 書かれたのでやりなおし (file::read_sleepable) は、ここまでの分にしない: ふつうのファイルの read が、
                    // 終わりでもないのに短く返ることになる (Linux では起きないので、読めなかったとするプログラムがある)
                    Err(e) if done > 0 && e != -crate::vfs::ERETRY => Ok(done),
                    Err(e) => Err(e),
                };
            }
        }
    }
    Ok(n)
}

/// ページキャッシュが記録しているファイル id の大きさ (大きなロックなしの lseek の SEEK_END。read_fast と同じもの)
// [lockless]
pub fn cached_size(id: (usize, u64)) -> Option<u64> {
    PRIV.lock().vers.get(&id).map(|v| v.1)
}

/// 大きなロックなしで、ページキャッシュから読む (syscall::fast の read)。ファイル id の off から len バイトの
/// ページが全部表にあり、ユーザーのページも写っているときだけ Some(読んだ数)。表にあるページはいまの中身で
/// (書けばその場で書きかわる (file_written) か捨てる (file_changed))、記録した大きさもいまの大きさ。
/// ページ表の門 (reading) は、表のロックより先に入る: フォルト (fast_fault) は門の中で表のロックを取る。表のロックを持って
/// 門で待つと、門の中の人が出るのを待つ書き手 (write_enter) と 3 人で輪になり、みな止まった
// [lockless]
pub fn read_fast(pt: &PageTable, id: (usize, u64), off: usize, va: usize, len: usize) -> Option<usize> {
    let r = pt.reading();
    let c = PRIV.lock();
    let size = c.vers.get(&id)?.1 as usize;
    if off >= size {
        return Some(0);
    }
    let n = len.min(size - off);
    let mut done = 0;
    while done < n {
        let pos = off + done;
        let po = pos % PGSIZE;
        let k = (PGSIZE - po).min(n - done);
        let p = c.pages.get(&(id.0, id.1, pos / PGSIZE))?;
        let src = unsafe { core::slice::from_raw_parts(p.page.add(po), k) };
        if !r.copy_out(va + done, src) {
            return None;
        }
        done += k;
    }
    Some(n)
}

/// 大きなロックなしで、ページキャッシュの off から len バイト (ファイルの終わりまで) を f に渡す
/// (syscall::fast の splice: ファイル → パイプ)。ページが全部表にあるときだけ、表のロックを持ったまま
/// f(ページの切れはしの並び、ユーザーのメモリに書くもの) を呼ぶ。f が false なら None。ファイルの終わりより先なら Some(0)。
/// f の中で、ページ表の門に入りなおしてはいけない (read_fast と同じ)
// [lockless]
pub fn with_cached(pt: &PageTable, id: (usize, u64), off: usize, len: usize, f: impl FnOnce(&[&[u8]], &Reading) -> bool) -> Option<usize> {
    let r = pt.reading();
    let c = PRIV.lock();
    let size = c.vers.get(&id)?.1 as usize;
    if off >= size {
        return Some(0);
    }
    let n = len.min(size - off);
    let mut parts: alloc::vec::Vec<&[u8]> = alloc::vec::Vec::with_capacity(n / PGSIZE + 2);
    let mut done = 0;
    while done < n {
        let pos = off + done;
        let po = pos % PGSIZE;
        let k = (PGSIZE - po).min(n - done);
        let p = c.pages.get(&(id.0, id.1, pos / PGSIZE))?;
        parts.push(unsafe { core::slice::from_raw_parts(p.page.add(po), k) });
        done += k;
    }
    if f(&parts, &r) { Some(n) } else { None }
}

/// 表にある、版が ver のページ (参照をひとつ足して)。exec (実行できるように写す) なら命令キャッシュもあわせて。
/// ロックなしでも呼べる
// [lockless]
fn cached_page(key: &FileKey, ver: (u64, u64), exec: bool) -> Option<*mut u8> {
    let mut c = PRIV.lock();
    let p = c.get_mut(key, ver)?;
    if exec && !p.synced {
        sync_icache(p.page as usize, PGSIZE);
        p.synced = true;
    }
    kalloc::get(p.page);
    Some(p.page)
}

/// ファイルの版 (更新時刻と大きさ)
/// 大きなロックなしの mmap (syscall::fast) の、ふつうのファイルの写し (MAP_PRIVATE、MAP_FIXED でないもの): fd の表も
/// アドレス空間も自分だけで、ファイルシステムが同じ inode の新しい InodeRef を作れる (Inode::fast_dup: ext4) とき。領域には
/// その新しい InodeRef と新しい名前を入れる (開いたファイルの Rc は写さない: 大きなロックなしで、分けている Rc の数を
/// 変えないため)。読めない口、ふつうのファイルでないもの、場所がないものなどは None (ふつうの道がエラーを返す)。
/// LSM の mmap_file (AppArmor) は、syscall::fast がラベルのあるプロセスをふつうの道へ回すので見なくてよい (landlock に
/// mmap のフックはない: Linux と同じ)
// [lockless]
pub fn fast_mmap_file(me: &crate::proc::Proc, fd: u64, len: usize, prot: u64, off: usize, noreserve: bool) -> Option<i64> {
    use crate::file::{Kind, O_ACCMODE, O_PATH, O_RDONLY, O_RDWR};
    let files = me.files.as_ref().filter(|f| f.private())?;
    let m = me.mm.as_ref().filter(|m| m.private())?.get();
    let t = files.get();
    let fr = &t.fds.get(fd as usize)?.as_ref()?.file;
    // 表は自分だけなので、借りずに読む (ほかの大きなロックなしの道と同じ)
    let of = unsafe { &*fr.as_ptr() };
    let acc = of.flags & O_ACCMODE;
    if of.flags & O_PATH != 0 || (acc != O_RDONLY && acc != O_RDWR) {
        return None;
    }
    let Kind::Inode(ino, path) = &of.kind else { return None };
    // 中身の前の許し (fanotify の FAN_PRE_ACCESS) を聞く口は、ふつうの道 (答えを待って眠る)。開く・閉じるの見張り、
    // flock か OFD ロック、リースがあれば、写しが開いたものを持つ (Vma::file。閉じるのは写しを外したとき) ので、ふつうの道
    let held = |n: &core::sync::atomic::AtomicUsize| n.load(core::sync::atomic::Ordering::Relaxed) != 0;
    if of.hsm || of.locked || held(&crate::file::OPEN_WATCHED) || held(&crate::file::LEASES) {
        return None;
    }
    // 名前で見えないもの (home.rs) は、写しに開いたものを持たせる (Vma::file): ふつうの道
    if !path.clear(crate::vfs::mnt_tag(me), crate::vfs::dirs_ver()) || path.text().len() > crate::home::LONG {
        return None;
    }
    // 実行できるように写すなら、noexec のマウントのものか (EPERM) はふつうの道で
    if prot & PROT_EXEC as u64 != 0 && ino.marks().is_none_or(|m| m.load(Ordering::Relaxed) & crate::vfs::MARK_NOEXEC != 0) {
        return None;
    }
    // 写すと atime を変えるかもしれなければ、ふつうの道 (file_accessed) へ
    if !crate::vfs::atime_fresh(ino, of.flags) {
        return None;
    }
    let (dup, meta) = ino.fast_dup()?;
    if meta.mode & crate::vfs::S_IFMT != crate::vfs::S_IFREG {
        return None;
    }
    // lockless-ok: 新しい Rc (まだだれも持っていない)
    let name = alloc::rc::Rc::new(path.clone());
    let len = pg_up(len);
    // ファイルの終わりはふれたときの大きさで見る (sys_mmap と同じく fend は終わりなし)
    let back = Backing::File { ino: dup, off, fend: usize::MAX, ver: meta_ver(&meta) };
    let va = m.pt.fast_map_with(m.mmap_next, len, (prot & 7) as u8, noreserve, back, Some(name)).ok()?;
    m.mmap_next = va + len;
    Some(va as i64)
}

pub fn file_ver(ino: &InodeRef) -> (u64, u64) {
    meta_ver(&ino.meta())
}

// [lockless]
pub fn meta_ver(m: &crate::vfs::Meta) -> (u64, u64) {
    (m.mtime, m.size)
}

/// ino の foff (ページの境目) からの 1 ページ (ファイルの終わりのあとは 0)、参照をひとつ足して。
/// ページの境目でなければ None
/// 調べもの用: ページキャッシュに無かったものをシリアルに出す (/proc/strace に "pcmiss")
pub static MISS_LOG: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// exec なら、実行できるように写すページ (命令キャッシュもあわせる)
fn file_page(ino: &InodeRef, foff: usize, ra: &FaultRa) -> Option<*mut u8> {
    let exec = ra.exec;
    match file_page_or_hole(ino, foff, ra)? {
        Some(page) => Some(page),
        None => hole_page(ino, foff, exec),
    }
}

/// file_page と同じ。ただし穴 (ブロックがない) なら Some(None) で、写しの表に 0 のページを作らない
/// (read から。0 のページは写す file_page だけが作る: 写すのをやめるときに表から外れる)
fn file_page_or_hole(ino: &InodeRef, foff: usize, ra: &FaultRa) -> Option<Option<*mut u8>> {
    file_page_or_hole_n(ino, foff, ra, 0)
}

/// file_page_or_hole の中身。tries は、読みなおした数
fn file_page_or_hole_n(ino: &InodeRef, foff: usize, ra: &FaultRa, tries: u8) -> Option<Option<*mut u8>> {
    let exec = ra.exec;
    if foff % PGSIZE != 0 {
        return None;
    }
    let ver = file_ver(ino);
    let key = file_key(ino, foff);
    if let Some(p) = cached_page(&key, ver, exec) {
        return Some(Some(p));
    }
    // ディスクを読まない区間 (RWF_NOWAIT): 写しの表にある (穴の 0 のページか、写しているページ) ものだけ。なければ、
    // ファイルシステムがキャッシュにあるブロックだけで読む (read_cached の None。穴もキャッシュになければ EAGAIN: Linux は
    // ページキャッシュにないページを NOWAIT で読まない)
    if crate::proc::noio_on() {
        if let Some(c) = shared_file().get(&key) {
            kalloc::get(c.page);
            return Some(Some(c.page));
        }
        // 前に読んだ穴 (Linux のページキャッシュの 0 のページ)
        let c = PRIV.lock();
        return (c.vers.get(&(key.0, key.1)) == Some(&ver) && c.holes.contains(&key)).then_some(None);
    }
    let t0 = crate::timer::uptime_ns();
    struct Miss(u64);
    impl Drop for Miss {
        fn drop(&mut self) {
            FAULT_KIND[9].0.fetch_add(1, Ordering::Relaxed);
            FAULT_KIND[9].1.fetch_add(crate::timer::uptime_ns().saturating_sub(self.0), Ordering::Relaxed);
        }
    }
    let _miss = Miss(t0);
    if MISS_LOG.load(Ordering::Relaxed) {
        let c = PRIV.lock();
        let have = c.pages.get(&key).and(c.vers.get(&ino.id()).copied());
        let n = c.pages.len();
        drop(c);
        crate::println!("pcmiss ino {:?} off {:#x} ver {:?} had {:?} n {}", ino.id(), foff, ver, have, n);
    }
    let (changes, own_changes) = (CHANGES.load(Ordering::SeqCst), OWN_CHANGES.load(Ordering::SeqCst));
    // ファイルのページそのもの (ファイルシステムが持っている 1 枚)。穴なら、写しの表が持つ 0 のページ (表には入れない)。
    // ページで持たないものなら読んだ写し
    let (page, owned) = match ino.page_frame(foff, false, ra) {
        Ok(Some(p)) => (p, true),
        Ok(None) => return Some(None),
        // 共有の写しがあれば、そのページを (書き出す前のものも、read と私有の写しに見える)
        Err(e) if e == -crate::vfs::ENODEV && shared_file().get(&key).is_some_and(|c| c.own) => {
            let page = shared_file()[&key].page;
            kalloc::get(page);
            (page, false)
        }
        Err(e) if e == -crate::vfs::ENODEV => {
            let page = alloc_file()?;
            let size = ver.1 as usize;
            if foff < size {
                let buf = unsafe { core::slice::from_raw_parts_mut(page, (size - foff).min(PGSIZE)) };
                if ino.fault_read(foff, buf, ra).is_err() {
                    kalloc::free(page);
                    return None;
                }
            }
            (page, false)
        }
        Err(_) => return None,
    };
    let page = keep_page(key, ver, page, (owned, owned && ino.page_cacheable()), exec, changes);
    // 読んだ写し: 読んでいるあいだ (ディスクを待って眠ったとき) に、ページで持たないどこかのファイルが変わったら、読みなおす。ファイルを
    // 変えた人が写しから外したあと (own_changed) で、その前に読んだ中身を写さない。いつも変わっているときのために、8 回まで
    // (Sleepy::take と同じ)
    if !owned && tries < 8 && OWN_CHANGES.load(Ordering::SeqCst) != own_changes {
        kalloc::put(page);
        return file_page_or_hole_n(ino, foff, ra, tries + 1);
    }
    Some(Some(page))
}

/// fault-around のまわりのページ: ページキャッシュか、ファイルシステムのキャッシュにあるものだけ (ディスクは読まない。
/// 穴と、ページで持たないファイルのものは None)。ver はファイルの版。参照をひとつ足して
fn file_page_cached(ino: &InodeRef, foff: usize, ver: (u64, u64), exec: bool) -> Option<*mut u8> {
    let key = file_key(ino, foff);
    if let Some(p) = cached_page(&key, ver, exec) {
        return Some(p);
    }
    let changes = CHANGES.load(Ordering::SeqCst);
    let page = match crate::proc::noio(|| ino.page_frame(foff, false, &FaultRa::NONE)) {
        Ok(Some(p)) => p,
        _ => return None,
    };
    Some(keep_page(key, ver, page, (true, ino.page_cacheable()), exec, changes))
}

/// ファイルシステムからもらったページ (参照をひとつ持って) を、ページキャッシュの表にも入れて返す。(owned, block) は PrivPage の
fn keep_page(key: FileKey, ver: (u64, u64), page: *mut u8, (owned, block): (bool, bool), exec: bool, changes: usize) -> *mut u8 {
    // 実行するなら命令キャッシュも (表に入れるものは、その印をつけて一度だけ)
    if exec {
        sync_icache(page as usize, PGSIZE);
    }
    let room = make_room();
    // 読んでいるあいだ (ディスクを待って眠ったとき) にどこかのファイルが変わったら、表には入れずにこのまま使う。
    // RWF_DONTCACHE (proc::dontcache) も、新しく読んだものは入れない
    if CHANGES.load(Ordering::SeqCst) != changes || !room || crate::proc::dontcache_on() {
        return page;
    }
    kalloc::get(page);
    let old = {
        let mut c = PRIV.lock();
        // ファイルの版がちがう (file_changed なしで更新時刻か大きさが変わった: utimensat など): そのファイルのページは
        // みな外して、この版で
        let id = (key.0, key.1);
        if c.vers.get(&id).is_some_and(|v| *v != ver) {
            c.remove_file(id);
        }
        c.vers.insert(id, ver);
        c.holes.remove(&key);
        // ほかが先に入れたものは外す。写しているところは自分の参照を持っている
        c.put(key, PrivPage { page, owned, block, synced: exec, written: false, row: (0, 0) })
    };
    if let Some(o) = old {
        kalloc::put(o.page);
    }
    page
}

/// 写しのためのページ (穴の 0 のページと、ページで持たないファイルの読んだ写し): ファイルのページとして、いまのタスクの memory の
/// 入れものに (extfs.rs の charge_file と同じ)。前は数えていなかったので、すかすかのファイルを写して読むだけで、memory.max の
/// 何十倍も持てた
fn alloc_file() -> Option<*mut u8> {
    let page = kalloc::alloc()?;
    crate::memcg::charge(page, crate::memcg::FILE, crate::memcg::Limit::None);
    Some(page)
}

/// 穴 (ブロックのないところ) の写しの 0 のページ: 写しの表が持つ (なければ作る)。参照をひとつ足して。
/// ファイルシステムがそこにブロックをとるとき、このページをそのまま使う (adopt_hole) ので、書いたものが写しに映る
fn hole_page(ino: &InodeRef, foff: usize, exec: bool) -> Option<*mut u8> {
    let key = file_key(ino, foff);
    let page = match shared_file().get(&key) {
        Some(c) => c.page,
        None => {
            let page = alloc_file()?;
            shared_file().insert(key, Cached { page, dirty: false, hole: true, own: false, ino: ino.clone(), dirtied: 0 });
            page
        }
    };
    // 0 のページでも、写しで書いたものかもしれない (MAP_SHARED の穴は書けないので、ないはず)
    if exec {
        sync_icache(page as usize, PGSIZE);
    }
    kalloc::get(page);
    Some(page)
}

/// 写しているファイルのページ (参照をひとつ足して): 表にあればそれ。なければファイルシステムのページそのもの
/// (穴なら 0 のページ、ページで持たないものなら読んだ写し) を表に入れて
fn shared_page(ino: &InodeRef, key: &FileKey, foff: usize, ra: &FaultRa) -> Result<*mut u8, FaultErr> {
    let exec = ra.exec;
    if let Some(c) = shared_file().get(key) {
        // ほかが実行しないで写したものかもしれない
        if exec {
            sync_icache(c.page as usize, PGSIZE);
        }
        kalloc::get(c.page);
        return Ok(c.page);
    }
    let (page, hole, own) = match ino.page_frame(foff, false, ra) {
        Ok(Some(p)) => (p, false, false),
        Ok(None) => (alloc_file().ok_or(FaultErr::NoMem)?, true, false),
        // read か私有の写しが読んだページがあれば、それを (みな同じページを見る: file_page_or_hole も)
        Err(e) if e == -crate::vfs::ENODEV && let Some(page) = cached_page(key, file_ver(ino), false) => (page, false, true),
        Err(e) if e == -crate::vfs::ENODEV => {
            let page = alloc_file().ok_or(FaultErr::NoMem)?;
            let size = ino.meta().size as usize;
            if foff < size {
                let buf = unsafe { core::slice::from_raw_parts_mut(page, (size - foff).min(PGSIZE)) };
                if ino.fault_read(foff, buf, ra).is_err() {
                    kalloc::free(page);
                    return Err(FaultErr::Bus);
                }
            }
            (page, false, true)
        }
        Err(_) => return Err(FaultErr::Bus),
    };
    if exec {
        sync_icache(page as usize, PGSIZE);
    }
    kalloc::get(page);
    shared_file().insert(*key, Cached { page, dirty: false, hole, own, ino: ino.clone(), dirtied: 0 });
    Ok(page)
}

/// (MAP_SHARED のページの数, そのうち書いてまだファイルに書き戻していないもの)。/proc/ai/mem
pub fn shared_stats() -> (usize, usize) {
    let m = shared_file();
    (m.len(), WROTE.get().len())
}

/// 書いたページをファイルに書き戻す (sync)。書き戻すページは、先に書いていないことにして、どの写しも書きこみ禁止に
/// もどす (take_dirty: 次に書けばフォルトでまた印がつき、更新時刻も進む。Linux の clear_page_dirty_for_io と
/// page_mkclean)。前は印をそのままにしていたので、一度書いたページを、写しているあいだずっと、ときどきの書き出しと
/// だれかの fsync のたびにディスクへ書きなおしていた (ゲームの中の Chromium が写す 4 MB で、USB のスティックが
/// いつも埋まり、ほかの fsync が何十秒も待った)。書き戻すところのないもの (tmpfs: mapped_writeback) と、書くのに
/// 眠るもの (FUSE) はしない (ここは眠れないところからも呼ばれる。msync、fsync、close、munmap、sync(2)、syncfs、
/// ときどきの書き出しで write_back_sleepy が書く)。sleep なら、書くのに要るブロックを先に眠って読む、ときどきゆずる (write_back)。
/// which(ファイルシステム) が true のものだけ
pub fn sync_shared(sleep: bool, which: impl Fn(usize) -> bool) {
    let mut from = (0, 0, 0);
    while let Some(&k) = WROTE.get().range(from..).next() {
        let mut next = k.1.checked_add(1).map(|i| (k.0, i, 0));
        if !which(k.0) {
            next = None;
        } else if shared_file().get(&k).is_some_and(|c| !(c.own && c.ino.sleeps()) && c.ino.mapped_writeback()) {
            let _ = write_back((k.0, k.1), 0, usize::MAX, sleep);
        }
        from = next.unwrap_or((k.0 + 1, 0, 0));
    }
}

/// keys のページを書き戻し、もうだれも写していないものは捨てる。sleep なら、眠ってもよいところ
fn release_shared(keys: &[FileKey], sleep: bool) {
    // 書いたものを先に (続いた読んだ写しはまとめて: run_jobs。印はそのまま: まだほかの写しが書けるように写しているかも)
    let jobs: Vec<WriteJob> = keys.iter().filter_map(|k| shared_file().get(k).filter(|c| c.dirty).and_then(|c| WriteJob::of(k, c))).collect();
    jobs.iter().for_each(|j| j.ready());
    let _ = run_jobs(jobs, sleep);
    keys.iter().for_each(forget_unmapped);
}

/// k のページを、もうだれも写していなければ、表から捨てる
fn forget_unmapped(k: &FileKey) {
    // 書くあいだに (FUSE は眠る) 表が変わったかもしれない
    let Some(c) = shared_file().get(k) else { return };
    // 表のほかに持っているのは、ファイルシステム (そのページそのものなら) と、ページキャッシュ (同じページを入れていれば)
    let mut others = 1u32;
    if !c.hole && !c.own {
        others += 1;
    }
    if PRIV.lock().pages.get(k).is_some_and(|p| p.page == c.page) {
        others += 1;
    }
    if kalloc::refs(c.page) <= others {
        let Some(c) = unshare(k) else { return };
        kalloc::put(c.page);
    }
}

/// release_shared を鍵の範囲 (PageTable::shared_ranges) ごとに、表から 64 ずつ取り出して。鍵をみな Vec に並べない:
/// 3.4 GB のモデルを写したものの munmap では何十万もの鍵になり、メモリが足りないときにその 12 MB がヒープから
/// 取れずにカーネルが止まった。way なら、すこしごとにゆずる (512 MiB を写したものの munmap で、ほかの人が 23 ms 待った): 何も
/// 借りておらず、いまのプロセスのアドレス空間がそろっているところだけ
fn release_shared_ranges(ranges: impl IntoIterator<Item = (FileKey, FileKey)>, way: bool) {
    let mut buf = [(0usize, 0u64, 0usize); 64];
    for (lo, hi) in ranges {
        let mut from = lo;
        loop {
            let mut n = 0;
            for (k, _) in shared_file().range(from..hi).take(buf.len()) {
                buf[n] = *k;
                n += 1;
            }
            if n == 0 {
                break;
            }
            release_shared(&buf[..n], way);
            if way {
                crate::proc::give_way();
            }
            if n < buf.len() {
                break;
            }
            let last = buf[n - 1];
            from = (last.0, last.1, last.2 + 1);
        }
    }
}

/// 大きなロックなしの munmap (PageTable::fast_unmap) が外した、Rc を持つ領域 (写したファイルの inode、名前) と、
/// 写しの表 (SHARED_FILE: MAP_PRIVATE の穴の 0 のページ) で返すかもしれない鍵の範囲。Rc の数と写しの表は大きなロックの
/// 中でだけ変えるので、捨てて返すのは、次に大きなロックを取ったシステムコールかフォルトの入口で (drop_unmapped)
struct Unmapped {
    vmas: Vec<Vma>,
    ranges: Vec<(FileKey, FileKey)>,
}
// 中の Rc は動かすだけで、数を変えるのは大きなロックの中 (drop_unmapped) だけ
unsafe impl Send for Unmapped {}
static UNMAPPED: SpinLock<Unmapped> = SpinLock::new(Unmapped { vmas: Vec::new(), ranges: Vec::new() });
/// UNMAPPED の領域の数 (0 なら drop_unmapped は何もしない。多すぎれば fast_unmap はふつうの道へ)
static UNMAPPED_N: AtomicUsize = AtomicUsize::new(0);
const UNMAPPED_MAX: usize = 1024;

/// fast_unmap が外したものを捨てる。大きなロックを持って、プロセスの中から (trap.rs: inode を最後に放すと、消した
/// ファイルを片づけるのでディスクにさわる)
pub fn drop_unmapped() {
    if UNMAPPED_N.load(Ordering::Relaxed) == 0 {
        return;
    }
    let (vmas, ranges) = {
        let mut u = UNMAPPED.lock();
        UNMAPPED_N.store(0, Ordering::Relaxed);
        (core::mem::take(&mut u.vmas), core::mem::take(&mut u.ranges))
    };
    release_shared_ranges(ranges, false);
    if crate::heap::POISON.load(Ordering::Relaxed) {
        let files = vmas.iter().filter(|v| matches!(v.back, Backing::File { .. })).count();
        DROPPED_UNMAPPED[crate::smp::id()].fetch_add(files, Ordering::Relaxed);
    }
    drop(vmas);
}

/// 調べもの用: この CPU が大きなロックを持つあいだに drop_unmapped が捨てたファイルの領域の数 (heap::quar_check が見る)
pub static DROPPED_UNMAPPED: [AtomicUsize; MAXCPU] = [const { AtomicUsize::new(0) }; MAXCPU];

/// 外したページを少しずつまとめて返す (Linux の mmu_gather)。PTE を 0 にしたページを GATHER 枚ためたら、TLB を消して、
/// ほかの CPU が使い終わるのを待ってから返す。ヒープを使わない (外すページの数だけの Vec は、何 GiB もの領域では
/// 何 MB にもなり、メモリが足りないときに取れない)
const GATHER: usize = 128;

struct Gather {
    root: usize,
    pages: [*mut u8; GATHER],
    np: usize,
    vas: [usize; GATHER],
    nv: usize,
}

impl Gather {
    fn new(root: usize) -> Self {
        Gather { root, pages: [core::ptr::null_mut(); GATHER], np: 0, vas: [0; GATHER], nv: 0 }
    }

    /// PTE を 0 にする前に (持っているページの数から引く)。いっぱいなら先に返す
    fn add(&mut self, pt: &PageTable, e: u64, va: usize) {
        if self.np == GATHER || self.nv == GATHER {
            self.flush(pt);
        }
        pt.recount(e, 0);
        if e & PTE_DEVICE == 0 {
            self.pages[self.np] = page_of(e);
            self.np += 1;
        }
        if e & PTE_VALID != 0 {
            self.vas[self.nv] = va;
            self.nv += 1;
        }
    }

    fn flush(&mut self, pt: &PageTable) {
        flush_pages_in(self.root, &self.vas[..self.nv]);
        if self.nv != 0 {
            pt.quiesce();
        }
        for &p in &self.pages[..self.np] {
            kalloc::put(p);
        }
        self.np = 0;
        self.nv = 0;
    }
}

/// 領域の中身のもと
#[derive(Clone)]
pub enum Backing {
    Anon,
    /// 領域の先頭がファイルの off。va が fend 以上のところは 0 (ELF の .bss の始まりなど)。fend が MAX なら mmap で
    /// 写したもの: ファイルの終わりは触れたときの大きさで見る (その先のページは SIGBUS、伸びればまた写せる)
    /// ver は写したときのファイルの版 (file_ver。ロックなしのページフォルトがページキャッシュをくらべる)
    File { ino: InodeRef, off: usize, fend: usize, ver: (u64, u64) },
    /// カーネルが持っているページをそのまま見せる (/dev/fb0 のフレームバッファ)。off はバイト。hold は写しが持つ
    /// 開いたファイル (TCP のソケット: Linux の vma の vm_file と同じく、fd を閉じても写しがあるあいだは閉じない)
    Pages {
        pages: alloc::rc::Rc<Vec<*mut u8>>,
        off: usize,
        /// 書ける写しにはしない (NVIDIA の RM が読むだけと決めたもの: Linux の VM_MAYWRITE を外したもの)
        ro: bool,
        /// 装置のメモリ (BAR) なら、PTE_DEVICE とキャッシュのしかた。RAM のページなら 0
        dev: u64,
        #[allow(dead_code)]
        hold: Option<alloc::rc::Rc<dyn core::any::Any>>,
    },
}

/// カーネルが置いたページの領域 (Linux の special mapping: vm_ops が special_mapping_vmops か vdso_vvar のもの)。捨てる madvise
/// でも中身はなくならず、見張りは置けない (VM_DONTEXPAND なので VM_SPECIAL)
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Special {
    No,
    Vdso,
    /// 書けるようにもできない
    Vvar,
}

#[derive(Clone)]
pub struct Vma {
    pub end: usize,
    pub prot: u8,
    /// MAP_SHARED (fork しても共有のまま)
    pub shared: bool,
    pub back: Backing,
    /// 写したファイルのところ (/proc/PID/maps と、落ちたときの知らせ)。写しがあるあいだ、そのマウントは外せない
    pub name: Option<alloc::rc::Rc<Spot>>,
    /// 写したときの開いたもの (Linux の vm_file): fd を閉じても、写しがあるあいだは閉じない (CLOSE のできごと、flock と
    /// OFD ロックとリースを外すのは、最後の写しを外したとき)。sys_mmap がふつうのファイルを写したときだけ。大きなロック
    /// なしの mmap (fast_mmap_file) は持たない (Rc の数を変えない): 開く・閉じるの見張りもロックもリースもないときだけ
    /// なので、閉じるのが fd を閉じたときでも見えない
    pub file: Option<crate::file::FileRef>,
    /// fork した子には中身を写さない (0 のページから: Linux の VM_WIPEONFORK。MAP_DROPPABLE と MADV_WIPEONFORK)
    pub wipe: bool,
    /// MAP_DROPPABLE で作った (MADV_KEEPONFORK で wipe を外せない: VM_DROPPABLE)
    pub droppable: bool,
    /// fork した子に領域ごと写さない (MADV_DONTFORK: VM_DONTCOPY)
    pub dontcopy: bool,
    /// mlock をかけた (VM_LOCKED: スワップへ出さず、ファイルのページも外さない。fork した子には受けつがない)
    pub locked: bool,
    /// MLOCK_ONFAULT / MCL_ONFAULT (VM_LOCKONFAULT: かけても先には写さない)
    pub onfault: bool,
    /// mseal で封じた (VM_SEALED: 外す、prot を変える、動かす、上に写す、読むだけの無名のものを捨てる madvise は EPERM。
    /// fork した子もそのまま。exec で消える)
    pub sealed: bool,
    /// mprotect で書けるようにできない (VM_MAYWRITE のないもの: 読むだけで開いたファイル、封じた memfd、SHM_RDONLY の共有の写し)
    pub nowrite: bool,
    /// Committed_AS に数えている (VM_ACCOUNT: commit.rs。私有で書けるようにしたもの)
    pub acct: bool,
    /// MAP_NORESERVE か MAP_DROPPABLE で写した (VM_NORESERVE: あとで書けるようにしても数えない)
    pub noreserve: bool,
    /// 共有で写した tmpfs のファイル (memfd、System V の共有メモリ、共有の無名も): 書き戻すところがなく、ページはいつも
    /// ファイルシステムのものなので、写しの表 (SHARED_FILE) を通さずに写す (PTE_SHMEM)。fork した子は、さわったときに写す
    pub shmem: bool,
    /// 大きなページの知らせ (MADV_HUGEPAGE で huge::ADVISED、MADV_NOHUGEPAGE で huge::REFUSED。0 はなし)
    pub huge: u8,
    /// 先読みの知らせ (MADV_RANDOM で RA_RANDOM: VM_RAND_READ、MADV_SEQUENTIAL で RA_SEQ: VM_SEQ_READ、MADV_NORMAL で 0)
    pub ra: u8,
    /// static-PIE の再配置 (reloc.rs): これのあるページは、ファイルから写すときに書きかえて、自分のものにする
    pub fix: Option<crate::reloc::Fix>,
    /// 見張りのところ (MADV_GUARD_INSTALL)。1 度でも置いたら Some のまま (Linux の VM_MAYBE_GUARD も外れない)
    pub guard: Option<alloc::boxed::Box<Guards>>,
    pub special: Special,
    /// ファイルを写していれば、その印 (mapped)
    _seen: Counted,
}

/// ファイルを写している領域の数。inode の番号の hash ごと (同じ hash のほかのファイルのものも入る)
static MAPPED: [AtomicU32; 4096] = [const { AtomicU32::new(0) }; 4096];

/// ファイル id を写している領域が、どこかにあるか (ないと言えば、ない。あると言っても、ほかのファイルのものかもしれない)。写して
/// いないファイルを短くするたびに、すべてのアドレス空間をなめないように (Linux の mapping_mapped)
pub fn mapped(id: (usize, u64)) -> bool {
    MAPPED[Counted::slot(id)].load(Ordering::SeqCst) != 0
}

/// 領域の、MAPPED に数えた印 (写せばふえ、落とせばへる)
struct Counted(Option<u16>);

impl Counted {
    // [lockless]
    fn slot(id: (usize, u64)) -> usize {
        (crate::vfs::ino_hash(crate::vfs::ino_key(id)) >> 52) as usize
    }

    // [lockless]
    fn new(back: &Backing) -> Counted {
        let i = match back {
            Backing::File { ino, .. } => Some(Counted::slot(ino.id()) as u16),
            _ => None,
        };
        Counted::count(i)
    }

    // [lockless]
    fn count(i: Option<u16>) -> Counted {
        if let Some(i) = i {
            MAPPED[i as usize].fetch_add(1, Ordering::SeqCst);
        }
        Counted(i)
    }
}

impl Clone for Counted {
    // [lockless]
    fn clone(&self) -> Counted {
        Counted::count(self.0)
    }
}

impl Drop for Counted {
    // [lockless]
    fn drop(&mut self) {
        if let Some(i) = self.0 {
            MAPPED[i as usize].fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// 見張りのところ (はじめ → 終わり。重ならず、となりあうものはつなぐ): さわれば SEGV_MAPERR で、中身はない (Linux の
/// guard region)。領域を分けずにおけるので、PROT_NONE の領域をはさむより軽い (glibc のスレッドのスタックの端)。
/// Linux は PTE に印を置く。ここは領域が覚え、ページを作るところ (フォルト、fault-around) が見る: 置くときにページを
/// 捨てるので、見張りのところに PTE はない
#[derive(Clone, Default)]
pub struct Guards(BTreeMap<usize, usize>);

impl Guards {
    // [lockless]
    fn has(&self, va: usize) -> bool {
        self.0.range(..=va).next_back().is_some_and(|(_, &e)| va < e)
    }

    /// [s, e) を外す (はみ出るものは残す)
    // [lockless]
    fn cut(&mut self, s: usize, e: usize) {
        if let Some((&a, &b)) = self.0.range(..s).next_back().filter(|(_, b)| **b > s) {
            self.0.insert(a, s);
            if b > e {
                self.0.insert(e, b);
            }
        }
        while let Some((&a, &b)) = self.0.range(s..e).next() {
            self.0.remove(&a);
            if b > e {
                self.0.insert(e, b);
            }
        }
    }

    fn add(&mut self, mut s: usize, mut e: usize) {
        self.cut(s, e);
        if let Some((&a, _)) = self.0.range(..s).next_back().filter(|(_, b)| **b == s) {
            s = a;
        }
        if let Some(b) = self.0.remove(&e) {
            e = b;
        }
        self.0.insert(s, e);
    }

    /// [s, e) のものだけを、to からに動かしたもの
    fn moved(&self, s: usize, e: usize, to: usize) -> Guards {
        let mut g = self.clone();
        g.cut(0, s);
        g.cut(e, usize::MAX);
        Guards(g.0.into_iter().map(|(a, b)| (a - s + to, b - s + to)).collect())
    }
}

pub const RA_RANDOM: u8 = 1;
pub const RA_SEQ: u8 = 2;

impl Vma {
    /// 外したら、そのまま捨ててよい (名前も、写したものも、開いたものも、見張りも持たない)
    // [lockless]
    fn bare(&self) -> bool {
        self.name.is_none() && self.file.is_none() && self.guard.is_none() && matches!(self.back, Backing::Anon)
    }

    /// 写しているファイル
    pub fn file_id(&self) -> Option<(usize, u64)> {
        let Backing::File { ino, .. } = &self.back else { return None };
        Some(ino.id())
    }

    /// start から始まるこの領域の中で、ファイル id のページ [first, last] にあたるところ
    fn part(&self, start: usize, id: (usize, u64), first: usize, last: usize) -> Option<(usize, usize)> {
        let Backing::File { ino, off, .. } = &self.back else { return None };
        if ino.id() != id {
            return None;
        }
        let lo = start + first.saturating_mul(PGSIZE).saturating_sub(*off);
        let hi = match last.checked_add(1).and_then(|l| l.checked_mul(PGSIZE)) {
            Some(e) if e > *off => start.saturating_add(e - off),
            Some(_) => start,
            None => self.end,
        };
        Some((lo.max(start), hi.min(self.end))).filter(|(lo, hi)| lo < hi)
    }

    /// start から始まるこの領域のページの、写しの表での鍵の範囲 (MAP_SHARED のものと、MAP_PRIVATE の穴の 0 のページ)。
    /// release_shared_ranges で、表にあるものだけを返す (領域のページをみな数えると、大きな MAP_SHARED があれば、munmap と exec
    /// (fork した写しを捨てる) のたびに何万もの鍵を作って 1 つずつ表を引く)
    // [lockless]
    fn keys(&self, start: usize) -> Option<(FileKey, FileKey)> {
        let Backing::File { ino, off, .. } = &self.back else { return None };
        let (fs, id) = ino.id();
        Some(((fs, id, off / PGSIZE), (fs, id, (off + (self.end - PGSIZE - start)) / PGSIZE + 1)))
    }

    /// カーネルか装置のページの領域か (Linux の VM_SPECIAL。ない印が vma_is_mm_backed)
    pub fn is_special(&self) -> bool {
        self.special != Special::No || matches!(self.back, Backing::Pages { .. })
    }

    /// va は見張りのところか (Guards)
    // [lockless]
    fn guarded(&self, va: usize) -> bool {
        self.guard.as_ref().is_some_and(|g| g.has(va))
    }

    /// ページのない [s, e) を、見張りのところとそうでないところに分けて f(はじめ, 終わり, 見張りか) に。false なら止める
    fn holes(&self, mut s: usize, e: usize, f: &mut impl FnMut(usize, usize, bool) -> bool) -> bool {
        if let Some(g) = &self.guard {
            let first = g.0.range(..=s).next_back().map_or(s, |(&a, _)| a);
            for (&a, &b) in g.0.range(first..e) {
                let (a, b) = (a.max(s), b.min(e));
                if a < b {
                    if s < a && !f(s, a, false) || !f(a, b, true) {
                        return false;
                    }
                    s = b;
                }
            }
        }
        s >= e || f(s, e, false)
    }

    /// PTE e (s から始まるこの領域の va) のページは、ファイルのものか (kind は page_use の答え): ページキャッシュのものか共有
    /// メモリか、ファイルの領域でまだ写していない (書けない PTE の) もの (aios はページで持たないファイルの私有の写しを、
    /// はじめから自分のページに読む)
    fn file_page(&self, file: bool, e: u64) -> bool {
        file || self.shared || (matches!(self.back, Backing::File { .. }) && !writable(e))
    }

    /// start から始まるこの領域の、file の off から写したところのフォルトの先読みの知らせ
    fn fault_ra(&self, start: usize, off: usize) -> FaultRa {
        FaultRa {
            rand: self.ra == RA_RANDOM,
            seq: self.ra == RA_SEQ,
            exec: self.prot & PROT_EXEC != 0,
            first: (off / PGSIZE) as u64,
            end: ((off + (self.end - start)) / PGSIZE) as u64,
            want: 0,
        }
    }
}

/// 写すときの、メモリの約束の数えかた (commit.rs)
#[derive(Clone, Copy, PartialEq)]
pub enum Commit {
    /// 私有で書けるなら数える
    Count,
    /// 数えない印をつける (MAP_NORESERVE、MAP_DROPPABLE)
    NoReserve,
    /// 数えない (はじめのスタック: 先に広く置くので)
    Skip,
    /// 書けなくても数える (mremap で動かす、もう数えているもの)
    Force,
}

/// ページフォールトの結果
pub enum FaultErr {
    /// 領域がない (SEGV_MAPERR)
    NoMap,
    /// 見張りのところ (Guards。Linux の VM_FAULT_SIGSEGV: SEGV_MAPERR)
    Guard,
    /// 権限がない (SEGV_ACCERR)
    Access,
    NoMem,
    /// 写したファイルの終わりより先、またはそのページがとれない (SIGBUS)
    Bus,
    /// cgroup の memory.max をこえた (上限をこえた入れもの): fault_page が回収か OOM をしてやりなおす
    Memcg(u16),
    /// cgroup の memory.max をこえて、空けられなかった (いまのタスクが OOM で殺されたか、殺せるものがない): シグナルの
    /// 道へ (殺されていなければ、少し待って同じ命令から)
    Killed,
    /// 読むのに眠るファイル (FUSE、USB の vfat) のページがいる: fault_page が、表を変えていないところで読んで
    /// (Sleepy::fetch) やりなおす。外へは出ない
    Sleep,
}

/// 読むのに眠るファイル (Inode::sleeps) のページを、フォルトの外で読むための受けわたし。眠るあいだは大きなロックを放すので、
/// ほかのスレッドが領域やページ表 (途中のテーブルも) を外して返せる。だから fault_page_inner の中 (PTE へのポインタを
/// 持っている) では眠らず、ほしいもの (want) を書いて FaultErr::Sleep で出て、読んでから (have)、領域をさがすところから
/// やりなおす
#[derive(Default)]
struct Sleepy {
    /// ext4 のファイルのページと、スワップのページも、眠って読んでよい
    wait: bool,
    /// メモリになくて読んだ (Linux の VM_FAULT_MAJOR)
    major: bool,
    /// ページは足りなかったが、すこし空いたか、もうすぐ空く: ゆずって、やりなおす (alloc_page)
    again: bool,
    /// ほしいもの: ファイルの版だけか (None)、このページも
    want: Option<(InodeRef, Option<(usize, FaultRa)>)>,
    /// 読んだ版 (更新時刻と大きさ。vfat は、大きさを知るのにもディスクを読むことがある)
    ver: Option<((usize, u64), (u64, u64))>,
    have: Option<SleepyPage>,
    /// 読んでいるあいだに変わったので読みなおした回数
    stale: u8,
    /// 触ったファイルの、そのページを切っている: 終わるのを待つ (cuts.rs)
    cut: bool,
    /// ほかのスレッドが、長い変えかたをしている: 終わるのを待つ (PageTable::alone)
    alone: bool,
    /// スワップから読むスロットと、そのためにとったページ (swap::load が、足りなくて読めなかったとき)
    slot: Option<(Slot, *mut u8)>,
}

/// 読んだページ (使わなければ返す)
struct SleepyPage {
    key: ((usize, u64), usize),
    changes: usize,
    /// 読みはじめたときの OWN_CHANGES
    own_changes: usize,
    page: *mut u8,
}

impl Drop for SleepyPage {
    fn drop(&mut self) {
        kalloc::put(self.page);
    }
}

impl Sleepy {
    /// want を読む (眠る)。ファイルの終わりのあとは 0
    fn fetch(&mut self) -> Result<(), FaultErr> {
        let p = crate::proc::current();
        let slot = self.slot.take();
        if p.killed || crate::signal::fatal_pending(p) {
            slot.into_iter().for_each(|(_, page)| kalloc::put(page));
            return Err(FaultErr::Killed);
        }
        if let Some((slot, page)) = slot {
            return swap::load_to(slot, page).map_err(|_| FaultErr::Bus);
        }
        if core::mem::take(&mut self.cut) {
            return crate::cuts::wait().map_err(|_| FaultErr::Killed);
        }
        let Some((ino, page)) = self.want.take() else { return Err(FaultErr::Bus) };
        self.have = None;
        let (changes, own_changes) = (CHANGES.load(Ordering::SeqCst), OWN_CHANGES.load(Ordering::SeqCst));
        let ver = file_ver(&ino);
        self.ver = Some((ino.id(), ver));
        let Some((foff, ra)) = page else { return Ok(()) };
        let got = SleepyPage { key: (ino.id(), foff), changes, own_changes, page: alloc_file().ok_or(FaultErr::NoMem)? };
        let size = ver.1 as usize;
        if foff < size {
            let buf = unsafe { core::slice::from_raw_parts_mut(got.page, (size - foff).min(PGSIZE)) };
            ino.fault_read(foff, buf, &ra).map_err(|_| FaultErr::Bus)?;
        }
        self.have = Some(got);
        Ok(())
    }

    /// ino の版 (更新時刻と大きさ)。眠るファイルなら、読んであるもの
    fn ver(&mut self, ino: &InodeRef) -> Result<(u64, u64), FaultErr> {
        match self.ver {
            Some((id, ver)) if id == ino.id() => Ok(ver),
            _ => {
                self.want = Some((ino.clone(), None));
                Err(FaultErr::Sleep)
            }
        }
    }

    /// 読んであれば渡す。なければ、ほしいと書いて Sleep。fresh (みなで見る写しの表に入れる) なら、読んでいるあいだに
    /// ファイルが変わったものは読みなおす (ほかの人が書いて書き戻したあとに、前の中身を入れない)。fresh でなくても、ページで
    /// 持たないどこかのファイルが変わって、私有の写しから読んだページが外された (own_changed) なら読みなおす (外したあとで、
    /// 前の中身を写さない)。いつも変わっているときのために、8 回まで
    fn take(&mut self, ino: &InodeRef, foff: usize, ra: &FaultRa, fresh: bool) -> Result<SleepyPage, FaultErr> {
        if let Some(h) = self.have.take().filter(|h| h.key == (ino.id(), foff)) {
            let same = (!fresh || h.changes == CHANGES.load(Ordering::SeqCst)) && h.own_changes == OWN_CHANGES.load(Ordering::SeqCst);
            if same || self.stale >= 8 {
                return Ok(h);
            }
            self.stale += 1;
        }
        self.want = Some((ino.clone(), Some((foff, *ra))));
        Err(FaultErr::Sleep)
    }
}

/// 参照をひとつ持っているページ (take しなければ返す)
struct Held(*mut u8);

impl Held {
    fn take(self) -> *mut u8 {
        let p = self.0;
        core::mem::forget(self);
        p
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        kalloc::put(self.0);
    }
}

/// 無名のページ (フォルトで作ったもの) を、いまのタスクの memory の入れものに charge する。memory.max をこえるなら
/// ページを返して Memcg (大きなロックの道)
fn charged(page: *mut u8) -> Result<*mut u8, FaultErr> {
    if crate::memcg::charge(page, crate::memcg::ANON, crate::memcg::Limit::Max) {
        return Ok(page);
    }
    kalloc::free(page);
    Err(FaultErr::Memcg(crate::memcg::over_max(crate::proc::current().memcg)))
}

/// fast_fault の kalloc と charge (memory.high もこえないときだけ。こえるなら返して大きなロックの道へ)
// [lockless]
fn alloc_charged_fast() -> Option<*mut u8> {
    // 空きが min を割っていれば、大きなロックの道で、空けてから (alloc_page)
    if kalloc::below_min() {
        return None;
    }
    let page = kalloc::alloc()?;
    if crate::memcg::charge(page, crate::memcg::ANON, crate::memcg::Limit::High) {
        return Some(page);
    }
    kalloc::free(page);
    None
}

/// fork の前半 (PageTable::prefork): PTE を写した表 (領域はまだ空) と、写した領域、写しはじめる前の PageTable::edits
pub struct Prefork {
    pt: PageTable,
    edits: usize,
    areas: Vec<Area>,
}

/// PageTable::areas の 1 つ
type Area = (usize, usize, u8, bool, bool);

/// copy_ptes の答え
enum Copied {
    All,
    /// まだある
    More,
    /// 写せなかった (at は、そのページ)
    Stuck,
}

/// ページ表を大きなロックなしで読んでいるしるし (PageTable::reading)
pub struct Reading<'a>(&'a PageTable);

impl Reading<'_> {
    /// もう写っていて書けるページにだけ書く (PageTable::copy_out_nofault)
    // [lockless]
    pub fn copy_out(&self, dst: usize, src: &[u8]) -> bool {
        self.0.copy_out_entered(dst, src)
    }
}

impl Drop for Reading<'_> {
    // [lockless]
    fn drop(&mut self) {
        self.0.fast_users.fetch_sub(1, Ordering::SeqCst);
    }
}

/// ルートは kalloc したページ (カーネル仮想アドレス)
pub struct PageTable {
    root: *mut u64,
    vmas: BTreeMap<usize, Vma>,
    /// 大きなロックなしでこの表を読み書きしている CPU の数 (copy_out_nofault、fast_fault)。
    /// ページを手放す前に 0 になるのを待つ (quiesce)
    fast_users: AtomicUsize,
    /// 大きなロックを持ってこの表 (領域か PTE) を変えている途中の数。0 でないあいだ fast_fault は
    /// ふつうの道 (大きなロック) へ回る。変える側は増やしてから quiesce する (Mutating)
    mutators: AtomicUsize,
    /// 大きなロックを持ってこの表を変えた数 (Mutating。かならず mutators を増やしてから): ロックの外で写した表 (prefork) が、まだ
    /// いまのものか
    edits: AtomicUsize,
    /// 領域の許しは変えて、ページのほうを少しずつそろえているとちゅうの mprotect の数 (resync)。そのあいだ、PTE をそのまま写す・
    /// 動かすもの (fork、mremap) は待つ (settled)
    uneven: AtomicUsize,
    /// スレッドで分けた表を、大きなロックなしで変えている途中 (1。write_enter): そのあいだ、ほかのロックなしで読む人
    /// (read_enter) は入らずに待ち、この表のスレッドが大きなロックを取ったとき (smp::own_user_pt) も待つ
    fwriter: AtomicUsize,
    /// clock の針 (次にスワップへ追い出すページを探しはじめる va)
    clock: usize,
    /// reclaim_file の針 (次に外す、写したファイルのページを探しはじめる va)
    fclock: usize,
    /// 最近の map / protect / unmap (操作, 始め, 終わり, prot)。落ちたときに、そのアドレスにかかわったものを出す (調べもの用)
    hist: alloc::collections::VecDeque<(u8, usize, usize, u8)>,
    /// いちばん新しく写した領域の終わり (つぎの mmap が来るところ)。そこの 2 MiB のテーブルは、空になっても返さずに
    /// とっておく (unlink_tables: 小さな mmap と munmap をくりかえすたびに、テーブルを返して作りなおさないように)
    last_end: usize,
    /// とっておいたテーブルの 2 MiB のまど (つぎの unlink_tables で、もう last_end のものでなければ返す)
    kept: usize,
    /// 持っているページの数 (PTE がページを指しているもの。Linux の mm の rss の数) と、外す前に
    /// 合わせるいちばん多かったときの数 (Linux の hiwater_rss: munmap、MADV_DONTNEED、切りつめで外す前に
    /// update_hiwater_rss)。/proc の VmHWM と getrusage の ru_maxrss。ロックなしのフォルトと munmap も足し引きするので atomic
    /// 種類ごと (RSS_ANON から: Linux の rss_stat)。フォルトが PTE を置いてから足すまでに、ほかの CPU が外して先に引くことが
    /// あるので、とちゅうでは負にもなる
    rss: [AtomicIsize; RSS_KINDS],
    hiwater: AtomicUsize,
    /// この表の、数えている (Vma::acct) ページの数。捨てるときに commit.rs の合計から引く
    commit: usize,
    /// 見張り (Guards) と領域の数の和の、見つもり (guard_room)
    guards: usize,
    /// 写しているファイルの印 (mappers.rs)
    pub files: crate::mappers::Seat,
    /// まるごと外したテーブル (Loose) で、まだ返していないもの (tidy)
    loose: Vec<Loose>,
    /// 長い変えかた (fork、mremap) を、ゆずりながらしている人の pid (Alone。0 はなし)
    alone: AtomicU32,
    /// その人が動かしている行き先 (mremap)
    moving: (usize, usize),
    /// 領域の組をかえた数 (ゆずっているあいだに変わったか)
    shape: usize,
    /// prctl の PR_SET_THP_DISABLE (Mm::thp_disable の写し)
    pub nohuge: u8,
    /// 大きなページを fork で分けあうあいだ、小さくもどすときのために持っておく表 (hugefork.rs)
    spare: hugefork::Spare,
    /// alone のあいだに、写しているファイルを切った人が見に来たもの (drop_some の引数: ファイル, はじめ, おわり, 外しかた)
    dropped: Vec<((usize, u64), usize, usize, Cut)>,
    /// exec が作っているとちゅう: まだだれの mm でもなく、作っている人だけがさわる (building)
    fresh: bool,
}

/// 親から外した L3 のテーブル (2 MiB ぶん) の並び。中のページは写ったまま。TLB を消し、ロックなしでたどる CPU も待ったので、もうだれも
/// 見ない。munmap などは、ここまでを一息にして (テーブルの数だけですむ)、中のページは、あとで大きなロックの外で返す (PageTable::tidy)
struct Loose {
    tables: Bag<*mut u64>,
    /// ページを返したあとに、だれも写していなければ写しの表からも捨てるもの (release_shared_ranges)
    keys: Bag<(FileKey, FileKey)>,
}

/// これより多いテーブルは、その場で (大きなロックを持ったまま) は返さない
const LOOSE_NOW: usize = 8;
/// 大きなロックを放して 1 度に返す・写すテーブルの数 (1 つが 512 ページで、数 us)
const LOOSE_STEP: usize = 16;
/// ロックの外の速い道 (fast_unmap、prefork) と、CPU が次にロックを放すとき (free_deferred) は、割り込みを止めたまま終わりまで進むので、
/// これより多いページは、ゆずれる道で
const QUICK: usize = 8192;

/// まだ返していない Loose と ORPHANS の数 (0 なら tidy は何もしない)
static LOOSE_N: AtomicUsize = AtomicUsize::new(0);
/// 捨てられた大きなページ表の根 (Drop で。借りているものがあるかもしれないので、そこではゆずれない)
static ORPHANS: Bkl<Vec<(usize, Bag<(FileKey, FileKey)>)>> = Bkl::new(Vec::new());

/// 長い変えかたを、ひとりで (PageTable::alone)。落とすと終わり
struct Alone {
    pt: *const PageTable,
    _m: Mutating,
}

impl Drop for Alone {
    fn drop(&mut self) {
        // SAFETY: Mutating と同じく、表はそのあいだ動かない
        let pt = unsafe { &*self.pt };
        pt.alone.store_mb(0);
        crate::proc::wakeup(&raw const pt.uneven as usize);
    }
}

/// rss の番号 (Linux の MM_ANONPAGES、MM_FILEPAGES、MM_SHMEMPAGES、MM_SWAPENTS)
const RSS_ANON: usize = 0;
const RSS_FILE: usize = 1;
const RSS_SHMEM: usize = 2;
const RSS_SWAP: usize = 3;
const RSS_KINDS: usize = 4;

/// hist に覚える数
const HIST: usize = 512;

/// 写しているファイルのページの外しかた (PageTable::drop_some)
#[derive(Clone, Copy, PartialEq)]
enum Cut {
    /// 穴あけ: private に書いたもの (無名のページか、スワップ) は残す
    Hole,
    /// 切りつめ: private に書いたものも
    Trunc,
    /// 中身が変わった (own_changed): 私有の写しの、読んだだけのページだけ
    Stale,
}

/// 表を変えている途中 (PageTable::mutating)。落とすと終わり。
/// &mut self のメソッドの中で持つので、表そのものではなく数えるところだけを指す (表はそのあいだ動かない)
pub struct Mutating(*const AtomicUsize);

impl Drop for Mutating {
    fn drop(&mut self) {
        unsafe { (*self.0).fetch_sub(1, Ordering::SeqCst) };
    }
}

/// L3 のテーブル 1 つぶんの番地の広さ
const L3_SPAN: usize = 1 << 21;

// [lockless]
fn index(va: usize, level: usize) -> usize {
    (va >> (12 + 9 * (3 - level))) & 0x1ff
}

/// level 段目の表の、ユーザーの項目の数 (いちばん上の段は、上の半分をカーネルと分けあうことがある)
// [lockless]
fn entries(level: usize) -> usize {
    if level == ROOT_LEVEL { ROOT_ENTRIES } else { 512 }
}

/// 項目 e の下の表 (大きなページなら、影: huge.rs)
// [lockless]
fn table_at(e: u64) -> *mut u64 {
    if is_huge(e) { huge::shadow(e) } else { p2v((e & PTE_ADDR) as usize) as *mut u64 }
}

/// ページを持っている PTE か (PROT_NONE で無効にしてあるものも)
// [lockless]
fn has_page(e: u64) -> bool {
    e & PTE_VALID != 0 || e & PTE_PROTNONE != 0
}

// ---- スワップの入り口 (Linux の include/linux/swap.h: CONFIG_SWAP がなければ何もしない) ----
// スワップの区画とスロット (swap.rs) は、ここの Swap を通して呼ぶ (main.rs の register_swap)。回収 (reclaim、balance) は
// ここ (Linux の vmscan.c と同じく core): ページキャッシュ、写しているファイルのページ、ファイルシステムのキャッシュ
// (shrinker)、それでも足りなければスワップへ追い出す

/// スロットの番号 (Linux の swp_entry_t): 区画の番号 << 32 | 区画の中のページ。追い出したページの PTE に入れる
pub type Slot = u64;

/// スワップの区画とスロット (swap.rs)
pub trait Swap: Sync {
    /// 空いているスロットを 1 つ (参照 1)。どこにもなければ None
    fn alloc(&self) -> Option<Slot> {
        None
    }
    /// スロットを共有する人が増える (fork)
    fn dup(&self, _slot: Slot) {}
    /// スロットの共有をやめる (だれも使わなくなったら、charge した入れものから外す)
    fn free(&self, _slot: Slot) {}
    /// 追い出すページの持ち主の memory の入れもの (memcg.rs の番号) にスロットを charge する。memory.swap.max をこえる
    /// なら false
    fn charge(&self, _slot: Slot, _s: u16) -> bool {
        true
    }
    /// スロットからページ (カーネルの仮想アドレス) へ読む
    fn read(&self, _slot: Slot, _page: *mut u8) -> Result<(), i64> {
        Err(-5)
    }
    /// 追い出すページを渡す (ページの参照も)。書き終わったら空く。みな渡したら kick
    fn put(&self, _slot: Slot, _page: *mut u8) {}
    fn kick(&self) {}
    /// いま追い出してよい数と、書き終わるのを待っている (もうすぐ空く) 数
    fn room(&self) -> usize {
        0
    }
    fn leaving(&self) -> usize {
        0
    }
    /// 書き終わるのを、すこし眠って待つ (何も借りていないところから)。待つものがなければ false
    fn wait_out(&self) -> bool {
        false
    }
    /// だれかを殺す前に: swapoff の途中なら、やめてもらう。やめる途中なら true
    fn give_up(&self) -> bool {
        false
    }
    /// 眠れないところで: 待っているものを want 枚くらいまでその場で書いて空ける。空けた数
    fn push_now(&self, _want: usize) -> usize {
        0
    }
    /// まだ (か、もう) メモリにあるスロットのページと、そのまま自分のものにしてよいか
    fn find(&self, _slot: Slot) -> Option<(*mut u8, bool)> {
        None
    }
    /// 読んだまま写していないページを n 枚まで捨てる。捨てた数
    fn shrink(&self, _n: usize) -> usize {
        0
    }
    /// 眠って待って、メモリに読んでおく (何も借りていないところから)
    fn load(&self, _slot: Slot) {}
    /// load を、もうとってあるページ (参照ごと渡す) に。読めなければ Err
    fn load_to(&self, _slot: Slot, page: *mut u8) -> Result<(), i64> {
        kalloc::put(page);
        Ok(())
    }
    /// 追い出す余地があるか
    fn has_room(&self) -> bool {
        false
    }
    /// (全体のページ数, 空いているページ数)
    fn totals(&self) -> (usize, usize) {
        (0, 0)
    }
}

struct NoSwap;

impl Swap for NoSwap {}

static SWAP: crate::cell::Early<&'static dyn Swap> = crate::cell::Early::new(&NoSwap);

/// 起動のとき (main.rs) にスワップをつなぐ。aios.off=swap でもつなぐ (切るのは swapon と swapoff だけ)
pub fn register_swap(s: &'static dyn Swap) {
    SWAP.set(s);
}

/// ここの中から呼ぶ名前 (swap::alloc() など)
mod swap {
    use super::{Slot, SWAP};
    pub fn alloc() -> Option<Slot> {
        SWAP.val().alloc()
    }
    pub fn dup(slot: Slot) {
        SWAP.val().dup(slot);
    }
    pub fn free(slot: Slot) {
        SWAP.val().free(slot);
    }
    pub fn charge(slot: Slot, s: u16) -> bool {
        SWAP.val().charge(slot, s)
    }
    pub fn read(slot: Slot, page: *mut u8) -> Result<(), i64> {
        SWAP.val().read(slot, page)
    }
    pub fn put(slot: Slot, page: *mut u8) {
        SWAP.val().put(slot, page);
    }
    pub fn load_to(slot: Slot, page: *mut u8) -> Result<(), i64> {
        SWAP.val().load_to(slot, page)
    }
    pub fn kick() {
        SWAP.val().kick();
    }
    pub fn room() -> usize {
        SWAP.val().room()
    }
    pub fn leaving() -> usize {
        SWAP.val().leaving()
    }
    pub fn wait_out() -> bool {
        SWAP.val().wait_out()
    }
    pub fn push_now(want: usize) -> usize {
        SWAP.val().push_now(want)
    }
    pub fn find(slot: Slot) -> Option<(*mut u8, bool)> {
        SWAP.val().find(slot)
    }
    pub fn shrink(n: usize) -> usize {
        SWAP.val().shrink(n)
    }
    pub fn load(slot: Slot) {
        SWAP.val().load(slot);
    }
    pub fn has_room() -> bool {
        SWAP.val().has_room()
    }
    /// スロットの区画の番号 (Linux の swp_type)
    pub fn area_of(slot: Slot) -> usize {
        (slot >> 32) as usize
    }
}

/// スワップの (全体のページ数, 空いているページ数) (sysinfo、/proc/meminfo。Linux の si_swapinfo)
pub fn swap_totals() -> (usize, usize) {
    SWAP.val().totals()
}

/// スワップへ追い出しているものが書き終わる (ページが空く) のを、すこし眠って待つ。何も借りていないところから。待つものがないか、
/// 殺されたなら false
pub fn swap_wait() -> bool {
    swap::wait_out()
}

/// swapoff の途中なら、やめてもらう (oom.rs)。やめる途中なら true
pub fn swapoff_give_up() -> bool {
    SWAP.val().give_up()
}

/// ページが作れなかったときに回収する数
pub const RECLAIM_BATCH: usize = 256;

/// ファイルシステムなどのキャッシュを捨てるもの (Linux の register_shrinker): 回収のときに、n 枚くらいを、keep 枚は残して、
/// 古いものから look 枚まで見て。
/// マウントしたときに置く (extfs のルート)
const NR_SHRINKERS: usize = 4;
static SHRINKERS: [AtomicUsize; NR_SHRINKERS] = [const { AtomicUsize::new(0) }; NR_SHRINKERS];
static SHRINKERS_LOCK: SpinLock<()> = SpinLock::new(());

pub fn register_shrinker(f: fn(usize, usize, usize)) {
    let g = SHRINKERS_LOCK.lock();
    let Some(s) = SHRINKERS.iter().find(|s| s.load(Ordering::Relaxed) == 0) else { panic!("vm: more than {} shrinkers", NR_SHRINKERS) };
    s.store(f as usize, Ordering::Release);
    drop(g);
}

fn shrink_all(n: usize, keep: usize, look: usize) {
    for s in &SHRINKERS {
        let f = s.load(Ordering::Acquire);
        if f == 0 {
            break;
        }
        // SAFETY: register_shrinker が fn(usize, usize, usize) だけを置く
        let f: fn(usize, usize, usize) = unsafe { core::mem::transmute::<usize, fn(usize, usize, usize)>(f) };
        f(n, keep, look);
    }
}

/// memory の入れもの (memcg.rs の番号) ごとにキャッシュを捨てるもの (Linux の memcg_aware な shrinker と、入れものの
/// LRU の回収): (入れもの, n, look) で、その入れものと子孫が charge したページを n 枚くらいまで (古いものから look 枚まで見て)
/// 捨てて、捨てた数を返す。ext4 の
/// ルートをマウントしたときに置く (1 つ)
static MEMCG_SHRINKER: AtomicUsize = AtomicUsize::new(0);

pub fn register_memcg_shrinker(f: fn(u16, usize, usize) -> usize) {
    MEMCG_SHRINKER.store(f as usize, Ordering::Release);
}

/// (ファイルシステムの番号, ページ) で、写しを外したばかりのページを、だれも持っていなければキャッシュから捨てるもの (extfs)
static DROPPER: AtomicUsize = AtomicUsize::new(0);

pub fn register_dropper(f: fn(usize, &[*mut u8])) {
    DROPPER.store(f as usize, Ordering::Release);
}

fn shrink_memcg(s: u16, n: usize, look: usize) -> usize {
    let f = MEMCG_SHRINKER.load(Ordering::Acquire);
    if f == 0 || n == 0 {
        return 0;
    }
    // SAFETY: register_memcg_shrinker が fn(u16, usize, usize) -> usize だけを置く
    let f: fn(u16, usize, usize) -> usize = unsafe { core::mem::transmute::<usize, fn(u16, usize, usize) -> usize>(f) };
    f(s, n, look)
}

/// 入れもの s と子孫の、だれも写していないキャッシュのページ (表と ext4) を want 枚まで、列を古いものから look こまで見て捨てる
fn shrink_unmapped_memcg(s: u16, want: usize, look: usize) -> usize {
    let got = shrink_cache_memcg(s, want, look);
    got + shrink_memcg(s, want.saturating_sub(got), look)
}

/// memory.max をこえたフォルトの回収 (cgroup.rs の mem_oom) のあいだ、そのフォルトの表 (ルート): reclaim_memcg が触らない
static FAULTING: Bkl<usize> = Bkl::new(0);

/// 入れもの s (と子孫) の charge したページを want 枚くらい空ける (Linux の try_to_free_mem_cgroup_pages)。まず写して
/// いないキャッシュのページ (表と ext4)、足りなければ入れものの中のプロセスの表から、しばらく触れていないファイルのページの
/// 写しを外して (AF を落とすだけのことが多いので何周か) 捨てる。それでも足りなくて anon (memory.reclaim の swappiness=0
/// でない) なら、その入れもののページを中のプロセスの表からスワップへ追い出す (memory.swap.max ののこりがあれば)。空けた数
pub fn reclaim_memcg(s: u16, want: usize, anon: bool) -> usize {
    let _s = crate::proc::memstall();
    // はじめは古いものからすこしだけ見る: みな写しているページなら、いくら見ても空かない
    let mut freed = shrink_unmapped_memcg(s, want, want * 4);
    if freed >= want {
        return freed;
    }
    let mut pts = Vec::new();
    let skip = *FAULTING.get();
    crate::proc::each_pagetable_of(
        |p| crate::memcg::descends(p.memcg, s),
        |pt| {
            if pt.id() != skip {
                pts.push(pt as *mut PageTable)
            }
        },
    );
    if pts.is_empty() {
        // 先読みしたばかりのものは、はじめは見のがす (extfs.rs の evict_memcg) ので、2 周
        for _ in 0..2 {
            freed += shrink_unmapped_memcg(s, want.saturating_sub(freed), usize::MAX);
        }
        return freed;
    }
    // 外したページはその場で捨てる (drop_unmapped_pages)。空かなければ、列をだんだん深く、おわりはみな
    for look in [want * 16, want * 128, usize::MAX, usize::MAX] {
        for &p in &pts {
            // SAFETY: 大きなロックを持って (each_pagetable_of が集めた、生きているプロセスの表)
            let pt = unsafe { &mut *p };
            let had = crate::memcg::usage(s);
            pt.reclaim_file_all((want - freed).min(RECLAIM_BATCH), s);
            freed += had.saturating_sub(crate::memcg::usage(s)) as usize;
            if freed >= want {
                return freed;
            }
        }
        freed += shrink_unmapped_memcg(s, want.saturating_sub(freed), look);
        if freed >= want {
            return freed;
        }
    }
    if !anon || !swap::has_room() || crate::memcg::swap_room(s) == 0 {
        return freed;
    }
    for _ in 0..3 {
        for &p in &pts {
            // SAFETY: 上と同じ
            let pt = unsafe { &mut *p };
            freed += pt.swap_out_of((want - freed).min(RECLAIM_BATCH), s);
            if freed >= want {
                return freed;
            }
        }
    }
    freed
}

/// /proc/sys/vm/drop_caches の 1: ページキャッシュの表を空けてから (表が持つあいだ、ext4 はそのブロックを捨てられない)、
/// shrinker みなに、捨てられるだけ捨ててもらう
pub fn drop_caches() {
    shrink_cache(usize::MAX);
    shrink_all(usize::MAX, 0, usize::MAX);
    let mut c = PRIV.lock();
    let ids: alloc::collections::BTreeSet<(usize, u64)> = c.holes.iter().map(|k| (k.0, k.1)).collect();
    c.holes.clear();
    for id in ids {
        c.forget_if_empty(id);
    }
}

/// 次に回収をはじめるページ表 (順番に回す)
static HAND: Bkl<usize> = Bkl::new(0);

/// want 枚くらいを空ける (Linux の vmscan.c: ページキャッシュ、写しているファイルのページ、それでも足りなければスワップへ
/// 追い出す)。ページ表のルートが exclude のものは触らない。空けた数を返す
pub fn reclaim(want: usize, exclude: usize) -> usize {
    reclaim_from(want, exclude, true)
}

/// hard なら、写しているファイルのページを、空くまで何周も (reclaim_file)
fn reclaim_from(want: usize, exclude: usize, hard: bool) -> usize {
    let _s = crate::proc::memstall();
    // まずだれも写していないものから (読みなおせばよいので、スワップより安い)。表から外しても、ページはまだファイルシステムの
    // キャッシュのもの (ext4) なので、そこからも。前は、そこを見る前に、動いているプログラムのページを捨てていた。
    // 写していないものがすこし (写しているものの 1/4 と 1 MiB まで) なら残す: 先読みしたばかりで、これから使うもの
    let before = kalloc::nfree();
    let (dropped, mapped) = shrink_cache_look(want, want * 8);
    // want 枚もあったなら、写していないものはたくさんある
    let mapped = if dropped < want { mapped + shared_file().len() } else { 0 };
    shrink_all(want, mapped + mapped / 4 + 256, want * 16);
    swap::shrink(want);
    let mut cached = kalloc::nfree().saturating_sub(before);
    if cached >= want {
        return cached;
    }
    // 次に、写しているファイルのページで、しばらく触れていないものを外して捨てる (これも読みなおせばよい。
    // Linux もスワップより先にファイルのページを捨てる)
    cached += reclaim_file(want - cached, exclude, hard);
    if cached >= want {
        return cached;
    }
    let want = want - cached;
    if !swap::has_room() {
        return cached;
    }
    let mut pts = Vec::new();
    crate::proc::each_pagetable(|pt| {
        if pt.id() != exclude {
            pts.push(pt as *mut PageTable);
        }
    });
    if pts.is_empty() {
        return cached;
    }
    let mut freed = 0;
    // 1 周目は AF を落とすだけのことが多いので、何周か
    for _ in 0..3 {
        for k in 0..pts.len() {
            let hand = *HAND.get();
            let p: *mut PageTable = pts[(hand + k) % pts.len()];
            let pt = unsafe { &mut *p };
            // 1 つのアドレス空間から取りすぎないよう、少しずつ
            freed += pt.swap_out((want - freed).min(RECLAIM_BATCH));
            if freed >= want {
                *HAND.get() = hand + k + 1;
                return cached + freed;
            }
        }
        *HAND.get() += 1;
    }
    cached + freed
}

/// ファイルを bytes 読み書きする前に、何も借りていないところから (眠る): 使うページが取れるように、空きを min と使うぶんまで
/// 空けておく (Linux は、ページを 1 枚取るたびにその場で回収して待つ。aios の ext4 は、とちゅうでは待てない)。答えは、いちどに
/// 使ってよいバイト数: ぜんぶが入らないほど足りなければ、分けて。cgroup の memory.max にも入るように (memcg::free_room)
pub fn free_room(bytes: usize) -> usize {
    let bytes = crate::memcg::free_room(bytes);
    let (min, need) = (kalloc::wmark_min(), bytes.div_ceil(PGSIZE) + 1);
    if kalloc::nfree_near() >= min + need || crate::proc::try_current().is_none_or(|p| p.kthread) || !crate::smp::holding() {
        return bytes;
    }
    let mut waits = 0;
    loop {
        let free = kalloc::nfree();
        if free >= min + need {
            return bytes;
        }
        // スワップへ追い出している途中のもので足りるなら、それを待つ (もっと追い出さない)
        let short = min + need - free;
        if swap::leaving() >= short && swap::wait_out() {
            continue;
        }
        if reclaim(short.max(RECLAIM_BATCH), 0) > 0 || swap::wait_out() {
            // 1 回に数枚しか空かないこともある: そのあいだ大きなロックを持ちつづけない
            crate::proc::give_way();
            continue;
        }
        // 足りていないのが使うぶんだけなら、書き出しを少し待っても空かなければ、分けて。min も割っているなら、空くまで (殺しても)
        let more = if kalloc::nfree() < min { crate::oom::relieve() } else { waits < 2 && crate::oom::wait_writeback() };
        waits += 1;
        if !more || crate::oom::may_dip() {
            return bytes.min(kalloc::nfree().saturating_sub(min) / 2 * PGSIZE).max(ROOM_LEAST.min(bytes));
        }
    }
}

/// free_room が、足りなくても使ってよいというバイト数 (min ののこりから)
const ROOM_LEAST: usize = 64 << 10;

/// 次に reclaim_file がはじめるページ表
static FHAND: Bkl<usize> = Bkl::new(0);

/// 写しているファイルのページを外して空ける (PageTable::reclaim_file を順に)。hard なら、AF を落とすだけのことが多いので何周か
/// (空かなければ、だれかを殺すことになるので、みな見てから)。でなければ、すこしだけ見る。空いた数 (空きのページの数のふえた分)
fn reclaim_file(want: usize, exclude: usize, hard: bool) -> usize {
    let before = crate::kalloc::nfree();
    let mut pts = Vec::new();
    crate::proc::each_pagetable(|pt| {
        if pt.id() != exclude {
            pts.push(pt as *mut PageTable);
        }
    });
    let got = || crate::kalloc::nfree().saturating_sub(before);
    let rounds = if hard { 3 } else { 1 };
    for _ in 0..rounds {
        // 前にやめたつぎの表から、足りるまで (前は、足りても残りの表からも同じだけ外した)
        for _ in 0..pts.len() {
            let hand = FHAND.get();
            *hand = hand.wrapping_add(1);
            let p: *mut PageTable = pts[*hand % pts.len()];
            // SAFETY: 大きなロックを持って (each_pagetable が集めた、生きているプロセスの表)
            let pt = unsafe { &mut *p };
            // 外したページは、だれも写していなければ、その場で捨てる (drop_unmapped_pages)
            if hard {
                pt.reclaim_file_all(want.min(RECLAIM_BATCH), 0);
            } else {
                pt.reclaim_file(want.min(4 * RECLAIM_BATCH), 0);
            }
            if got() >= want {
                return got();
            }
        }
    }
    // 空かなければ、だれも写していないものをみなさがす。先読みしたばかりのもの (これから使う) も
    if hard {
        shrink_cache(want);
        shrink_all(want, 0, usize::MAX);
    }
    got()
}

/// つづけて何も空かなかったら、空けられるものはないとみる回数 (Linux の MAX_RECLAIM_RETRIES)
const RECLAIM_RETRIES: u32 = 16;
/// balance が、つづけて何も空けられなかった回数と、さいごに試した時刻
static STUCK: Bkl<(u32, u64)> = Bkl::new((0, 0));

/// カーネルに入ったところで (Linux の kswapd の役): 空きが low を割っていれば、high になるまで回収しておく。何も空かないのが
/// つづいたら、1 秒に 10 回だけ (Linux は kswapd を止めて、取る人にまかせる)
pub fn balance() {
    let free = kalloc::nfree() + swap::leaving();
    if free >= kalloc::wmark_low() {
        return;
    }
    let (fails, last) = *STUCK.get();
    let now = crate::timer::coarse_ticks();
    if fails >= RECLAIM_RETRIES && now < last + crate::timer::HZ / 10 {
        return;
    }
    // 写しているページは 1 度だけ: AF を落としてから次に見るまでに、使っているものは、また触れられる (Linux の inactive の列)。
    // それで足りなくなれば、取る人が、空くまで (alloc_page、free_room)
    // 1 回に少なくとも、配るページの 1/64 (4 MiB まで): 1 回ごとに表をみな見るので、小さい機械で high までの何十枚かずつでは重い
    let want = kalloc::wmark_high().saturating_sub(free).max((kalloc::managed() / 64).min(1024));
    let got = reclaim_from(want, 0, false);
    // 空けられるものがなければ、書いていないものを書き出してもらう (Linux の kswapd の wakeup_flusher_threads)
    if got == 0 && crate::vfs::dirty_bytes().0 > 0 {
        crate::vfs::kick_flusher_clean();
    }
    *STUCK.get() = (if got == 0 { fails.saturating_add(1) } else { 0 }, now);
}

/// スワップへ追い出したページの PTE か
// [lockless]
fn is_swap(e: u64) -> bool {
    e & PTE_VALID == 0 && e & PTE_SWAP != 0
}

/// PTE の種類の印 (CPU が見ないビット) だけ。0 は無名、PTE_FILE はページキャッシュのページ、PTE_SHMEM は共有メモリ (Vma::shmem)、両方は
/// カーネルのページ (フレームバッファ、vDSO: 数えない)。作りなおすときに残す
const PTE_KIND: u64 = PTE_FILE | PTE_SHMEM;

/// 写っているページを、別のページに入れかえている途中の PTE (コピーオンライト)。無効で、ページもスロットも持たない。
/// 入れかえは「この印にする → みなの TLB を消す → 新しいページを置く」の順 (Linux の wp_page_copy の ptep_clear_flush、
/// aarch64 の break-before-make)。新しいページを先に置くと、消しおわるまで、ある CPU は新しいページに書き、ほかの CPU (x86 は
/// 同じ CPU も) は古いページを読む: スレッドのあるプロセスが fork すると、書いたものが消えた。
/// ロックなしの道 (fast_fault) は、これを見たら待つ (門の中で置くので、すぐ終わる。待つ CPU はカーネルの中なので、TLB を
/// 消す人 (shootdown) はそれを待たない)。大きなロックを持つ側は、mutating で門の中の人を待つか、entry で読む
const PTE_BUSY: u64 = PTE_KIND;

/// e を rss のどれに数えるか。ページもスロットもないもの、カーネルのページ、装置のメモリは数えない
// [lockless]
fn rss_kind(e: u64) -> Option<usize> {
    if is_swap(e) {
        return Some(RSS_SWAP);
    }
    if !has_page(e) || e & PTE_DEVICE != 0 {
        return None;
    }
    match e & PTE_KIND {
        0 => Some(RSS_ANON),
        PTE_FILE => Some(RSS_FILE),
        PTE_SHMEM => Some(RSS_SHMEM),
        _ => None,
    }
}

/// ページの様子 (scan_pages。Linux の PAGE_IS_*)
pub const PAGE_FILE: u64 = 1 << 2;
pub const PAGE_PRESENT: u64 = 1 << 3;
pub const PAGE_SWAPPED: u64 = 1 << 4;
pub const PAGE_HUGE: u64 = 1 << 6;
pub const PAGE_GUARD: u64 = 1 << 8;

/// smaps の VmFlags (Linux の show_smap_vma_flags と同じ 2 文字。aios の領域から分かるもの)
fn vm_flags(v: &Vma) -> alloc::string::String {
    let w = v.prot & PROT_WRITE != 0;
    let pages = matches!(v.back, Backing::Pages { .. });
    let vvar = v.special == Special::Vvar;
    let all = [
        (v.prot & PROT_READ != 0, "rd"),
        (w, "wr"),
        (v.prot & PROT_EXEC != 0, "ex"),
        (v.shared, "sh"),
        (true, "mr"),
        ((!v.shared || w) && !vvar, "mw"),
        (!vvar, "me"),
        (v.shared, "ms"),
        (pages, "pf"),
        (v.guard.is_some(), "gu"),
        (v.locked, "lo"),
        (pages, "io"),
        (v.ra == RA_SEQ, "sr"),
        (v.ra == RA_RANDOM, "rr"),
        (v.huge == huge::ADVISED, "hg"),
        (v.huge == huge::REFUSED, "nh"),
        (v.dontcopy, "dc"),
        (v.is_special(), "de"),
        (v.onfault, "lf"),
        (v.acct || !v.shared && w && !v.noreserve, "ac"),
        (v.noreserve, "nr"),
        (v.wipe, "wf"),
        (pages || vvar, "dd"),
        (vvar, "mm"),
        (v.sealed, "sl"),
    ];
    let mut f = alloc::string::String::from("VmFlags: ");
    for (_, name) in all.iter().filter(|x| x.0) {
        f.push_str(name);
        f.push(' ');
    }
    f
}

/// 領域のページの数 (smaps と smaps_rollup。バイト。pss は 1 ページを写している数で割って、12 ビットの端数つき: Linux と同じ)
#[derive(Default)]
struct Usage {
    rss: u64,
    shared: [u64; 2],
    private: [u64; 2],
    referenced: u64,
    anon: u64,
    swap: u64,
    pss: u64,
    pss_dirty: u64,
    pss_anon: u64,
    pss_shmem: u64,
    pss_locked: u64,
    /// 大きなページで写しているぶん (huge.rs)
    huge: u64,
}

impl Usage {
    /// s から始まる領域 v の、va の PTE e を数える。何人で写しているか (mapcount) は kalloc の参照の数から (page_use): 2 以上なら
    /// Shared、1 なら Private (others は、大きなページをいっしょに写しているほかの人: huge_others)。dirty は、無名のページ (と、ファイルを写した領域で COW したページ) はいつも、ファイルのページは
    /// キャッシュの dirty か書ける PTE。Referenced は PTE の AF
    fn add(&mut self, v: &Vma, s: usize, va: usize, e: u64, others: u64) {
        let pg = PGSIZE as u64;
        if is_swap(e) {
            self.swap += pg;
            return;
        }
        let (file, mapcount, dirty) = page_use(v, s, va, e);
        let mapcount = mapcount + others;
        let share = (pg << 12) / mapcount;
        self.rss += pg;
        self.pss += share;
        *(if mapcount >= 2 { &mut self.shared } else { &mut self.private }).get_mut(dirty as usize).unwrap() += pg;
        if !file {
            self.anon += pg;
            self.pss_anon += share;
        } else if v.shmem {
            self.pss_shmem += share;
        }
        if e & PTE_AF != 0 {
            self.referenced += pg;
        }
        if dirty {
            self.pss_dirty += share;
        }
        if v.locked {
            self.pss_locked += share;
        }
    }

    /// kB の行 (Linux の __show_smap)。roll (smaps_rollup) なら Pss を無名 / ファイル / 共有メモリにも分ける。透明な大きいページ、
    /// KSM、hugetlb、MADV_FREE で捨てられるページ (aios の MADV_FREE は何もしない) は aios にないので 0。redis は起きるとき、fork した
    /// 子で書いた無名のページの Shared_Dirty を見て (arm64 の古いカーネルのバグを調べる)、読めなければ起きない
    fn rows(&self, roll: bool) -> alloc::string::String {
        use core::fmt::Write;
        let (kb, pss) = (|b: u64| b >> 10, |b: u64| b >> 22);
        let head = [("Rss:", kb(self.rss)), ("Pss:", pss(self.pss)), ("Pss_Dirty:", pss(self.pss_dirty))];
        let split = [
            ("Pss_Anon:", pss(self.pss_anon)),
            ("Pss_File:", pss(self.pss - self.pss_anon - self.pss_shmem)),
            ("Pss_Shmem:", pss(self.pss_shmem)),
        ];
        let rest = [
            ("Shared_Clean:", kb(self.shared[0])),
            ("Shared_Dirty:", kb(self.shared[1])),
            ("Private_Clean:", kb(self.private[0])),
            ("Private_Dirty:", kb(self.private[1])),
            ("Referenced:", kb(self.referenced)),
            ("Anonymous:", kb(self.anon)),
            ("KSM:", 0),
            ("LazyFree:", 0),
            ("AnonHugePages:", kb(self.huge)),
            ("ShmemPmdMapped:", 0),
            ("FilePmdMapped:", 0),
            ("Shared_Hugetlb:", 0),
            ("Private_Hugetlb:", 0),
            ("Swap:", kb(self.swap)),
            ("SwapPss:", kb(self.swap)),
            // mlock した領域は Pss (Linux の pss_locked)
            ("Locked:", pss(self.pss_locked)),
        ];
        let mut out = alloc::string::String::new();
        for (k, n) in head.iter().chain(split.iter().filter(|_| roll)).chain(&rest) {
            let _ = writeln!(out, "{:<16}{:>8} kB", k, n);
        }
        out
    }
}

type Mapped = crate::proc::Shared<crate::proc::Mm>;

/// mm の領域を番地 from から順に見て、each へ (表、頭、領域、数えたもの)。each が true を返したら、つづきの番地を返して止まる
/// (None なら、終わりまで見た)。pages ならページを数える (sum なら、領域をまたいで足していく)。
/// 少し見るたびに表を放し、長ければ大きなロックをゆずる (proc::give_way): 領域が何万もあるもの、大きなものを見るあいだ、ほかを
/// 止めない。そのあいだに外された領域は、見たところまで (Linux の m_next も、領域ごとに引きなおす)
fn walk(mm: &Mapped, from: usize, (pages, sum): (bool, bool), mut each: impl FnMut(&PageTable, usize, &Vma, &Usage) -> Result<bool, i64>) -> Result<Option<usize>, i64> {
    let (mut next, mut s, mut va, mut u) = (from, usize::MAX, 0, Usage::default());
    loop {
        {
            let pt = &mm.get().pt;
            let _h = pt.hold();
            // 1 度に見るもの (ページの数で。領域 1 つは 16 ページぶん)
            let mut room = 4096usize;
            while room > 0 {
                let Some((&a, v)) = pt.vmas.range(next..).next() else { return Ok(None) };
                if a != s {
                    (next, s, va) = (a, a, a);
                    if !sum {
                        u = Usage::default();
                    }
                }
                if pages && !matches!(v.back, Backing::Pages { .. }) && pt.next_table(&mut va, v.end).is_some() {
                    let end = v.end.min(va + room * PGSIZE);
                    let mut others = pt.huge_others();
                    pt.each_entry(va, end, |va, pte| u.add(v, a, va, unsafe { *pte }, others(va)));
                    u.huge += pt.huge_in(va, end);
                    room -= (end - va) / PGSIZE;
                    va = end;
                    if va < v.end {
                        continue;
                    }
                }
                let stop = each(pt, a, v, &u)?;
                (next, s) = (v.end, usize::MAX);
                room = room.saturating_sub(16);
                if stop {
                    return Ok(Some(next));
                }
            }
        }
        crate::proc::give_way();
    }
}

/// maps と smaps を 1 度に作る長さ (これをこえたら、つづきは次に読むときに)
const MAPS_PART: usize = 32 << 10;

/// /proc/PID/maps の、番地 from からの行と、つづきの番地 (None なら終わり)
pub fn maps_text(mm: &Mapped, n: MapNames, from: usize) -> Result<(alloc::string::String, Option<usize>), i64> {
    let mut out = alloc::string::String::new();
    let more = walk(mm, from, (false, false), |pt, s, v, _| {
        crate::heap::line(&mut out, format_args!("{}\n", pt.map_line(s, v, n)))?;
        Ok(out.len() >= MAPS_PART)
    })?;
    Ok((out, more))
}

/// /proc/PID/smaps (Linux の fs/proc/task_mmu.c の show_smap と同じ形): maps の行のあとに、領域のページの数を kB で。ページを
/// 持たないもの (/dev/fb0 などの Pages: Linux の VM_PFNMAP) は 0
pub fn smaps_text(mm: &Mapped, n: MapNames, from: usize) -> Result<(alloc::string::String, Option<usize>), i64> {
    let mut out = alloc::string::String::new();
    let more = walk(mm, from, (true, false), |pt, s, v, u| {
        let size = (v.end - s) >> 10;
        crate::heap::line(
            &mut out,
            format_args!(
                "{}\n{:<16}{:>8} kB\n{:<16}{:>8} kB\n{:<16}{:>8} kB\n{}{:<16}{:>8}\n{}\n",
                pt.map_line(s, v, n),
                "Size:",
                size,
                "KernelPageSize:",
                4,
                "MMUPageSize:",
                4,
                u.rows(false),
                "THPeligible:",
                pt.huge_can(s, v) as u8,
                vm_flags(v)
            ),
        )?;
        Ok(out.len() >= MAPS_PART)
    })?;
    Ok((out, more))
}

/// /proc/PID/smaps_rollup (Linux の show_smaps_rollup): はじめの領域のはじめから終わりの領域の終わりまでを 1 行目
/// (---p 00000000 00:00 0 と [rollup])、smaps の数をみな足したもの
pub fn smaps_rollup_text(mm: &Mapped) -> Result<alloc::string::String, i64> {
    let (mut first, mut last, mut rows) = (None, 0, alloc::string::String::new());
    walk(mm, 0, (true, true), |pt, s, v, u| {
        first.get_or_insert(s);
        last = v.end;
        if pt.vmas.range(v.end..).next().is_none() {
            rows = u.rows(true);
        }
        Ok(false)
    })?;
    let Some(first) = first else { return Ok(rows) };
    Ok(alloc::format!("{:<73}[rollup]\n{}", alloc::format!("{:08x}-{:08x} ---p 00000000 00:00 0 ", first, last), rows))
}

/// PTE e (s から始まる領域 v の va) のページの (ファイルのページか、いくつの写しにあるか、書いてあるか)。写しの数は、参照から、
/// 写しの表とページキャッシュとファイルシステムの持つぶんを引いたもの
fn page_use(v: &Vma, s: usize, va: usize, e: u64) -> (bool, u64, bool) {
    let page = page_of(e);
    let refs = kalloc::refs(page) as u64;
    match (e & PTE_KIND, &v.back) {
        (PTE_SHMEM, _) => (true, refs.saturating_sub(1).max(1), true),
        (PTE_FILE, Backing::File { ino, off, .. }) => {
            let key = file_key(ino, off + (va - s));
            let (mut held, mut fs, mut dirty) = (0, false, writable(e));
            if let Some(c) = shared_file().get(&key).filter(|c| c.page == page) {
                held += 1;
                fs |= !c.hole && !c.own;
                dirty |= c.dirty;
            }
            if let Some(p) = PRIV.lock().pages.get(&key).filter(|p| p.page == page) {
                held += 1;
                fs |= p.owned;
            }
            (true, refs.saturating_sub(held + fs as u64).max(1), dirty)
        }
        _ => (false, refs.max(1), true),
    }
}

fn swap_pte(slot: Slot) -> u64 {
    absent(slot << 12) | PTE_SWAP
}

// [lockless]
fn slot_of(e: u64) -> Slot {
    pte_pa(e) >> 12
}

// [lockless]
fn page_of(e: u64) -> *mut u8 {
    p2v(pte_pa(e) as usize) as *mut u8
}

/// prot の、書けないほう (まだ書いていない共有のファイルのページ、ページキャッシュのページ、COW の前)。
/// PROT_WRITE だけの領域も読める (arm64 の Linux と同じ: 書けるページは読める) ので、READ を足してから WRITE を外す
/// (外すだけだと PROT_NONE になり、読むたびにフォルトして止まらない)
// [lockless]
fn ro(prot: u8) -> u8 {
    (if prot & PROT_WRITE != 0 { prot | PROT_READ } else { prot }) & !PROT_WRITE
}

/// mprotect で、まだページの許しをそろえていないところ (resync)
#[must_use]
pub struct Resync {
    at: usize,
    end: usize,
}

/// 共有のぐあいを見て PTE を作りなおす (private で他と共有していれば COW)
// [lockless]
#[inline]
fn remake_pte(e: u64, prot: u8, shared_vma: bool) -> u64 {
    let pa = pte_pa(e);
    if e & PTE_DEVICE != 0 {
        return make_pte(pa, prot, false) | e & PTE_DEVICE_BITS;
    }
    let cow = !shared_vma && sharers(page_of(e)) > 1;
    make_pte(pa, prot, cow) | e & PTE_KIND
}

/// 装置に見せているページ (番号) と、見せている数 (Linux の FOLL_PIN)。参照もそれぞれ 1 つ持つ
#[cfg(aios_nvidia)]
static PINS: SpinLock<BTreeMap<usize, u32>> = SpinLock::new(BTreeMap::new());
/// PINS にあるページの数 (0 ならロックを取らない)
#[cfg(aios_nvidia)]
static NPINS: AtomicUsize = AtomicUsize::new(0);

/// 装置に見せている数
// [lockless]
fn pins(_page: *mut u8) -> u32 {
    #[cfg(aios_nvidia)]
    if NPINS.load(Ordering::Acquire) != 0 {
        return PINS.lock().get(&kalloc::page_index(_page)).copied().unwrap_or(0);
    }
    0
}

/// 写している人の数 (コピーオンライトが見るもの)。装置は数えない: 見せているページを持つ人が 1 人なら、写さずにそこへ書く
/// (写すと、装置が見ているページと分かれてしまう)
// [lockless]
fn sharers(page: *mut u8) -> u32 {
    let n = kalloc::refs(page);
    if n > 1 { n - pins(page).min(n - 1) } else { n }
}

/// pin の答えの 1 ページを返す
#[cfg(aios_nvidia)]
pub fn unpin(page: *mut u8) {
    let mut p = PINS.lock();
    let i = kalloc::page_index(page);
    if let Some(n) = p.get_mut(&i) {
        *n -= 1;
        if *n == 0 {
            p.remove(&i);
            NPINS.fetch_sub(1, Ordering::Release);
        }
    }
    drop(p);
    kalloc::put(page);
}

/// 調べもの用: ページフォルトの種類ごとの (回数, ns。ns は SAMPLE 回に 1 回測った見つもり)。/proc/bkl に出す。
/// 1 その他 (権限だけ) 2 共有ファイル 3 カーネルのページ 4 スワップ 5 ページキャッシュ 6 無名の新しいページ
/// 7 ファイルから読む新しいページ 8 コピーオンライトで写す 9 (5 のうち) ページキャッシュになくて読んだもの
/// 10 fault-around でいっしょに写したページ (フォルトではない。ns は 0)
/// 11 static-PIE の再配置をしたページ (reloc.rs。大きなロックなしのフォルトのものも。ns は 0)
/// 12 順に触っているので、先に置いた無名のページ (anon_ahead)、13 先に、書けるようにもどしたページ (reuse_ahead)。どちらも ns は 0
pub static FAULT_KIND: [(core::sync::atomic::AtomicU64, core::sync::atomic::AtomicU64); 14] =
    [const { (core::sync::atomic::AtomicU64::new(0), core::sync::atomic::AtomicU64::new(0)) }; 14];

/// Linux の fault_around_bytes (64 KiB) のページの数: ファイルを読むフォルトで、まわりのページもキャッシュにあれば
/// いっしょに写す (ディスクは読まない)。プログラムの起動は写したファイルをつぎつぎにさわるので、フォルトが 1/16 に
const FAULT_AROUND: usize = 16;

/// 順に触っているとみるページの数と、まとめて置くまど (PageTable::anon_ahead、reuse_ahead)
const AHEAD: usize = 16;

/// fault-around のまど: page_va をふくむ FAULT_AROUND ページの境目のまど (同じ PTE の表の中) を、領域 [start, end) と、
/// ファイルのページがまるごと写せるところ (fend の前) に切ったもの。どこかのファイルを切っているとちゅうなら (cuts.rs)、このページだけ
// [lockless]
fn around(start: usize, end: usize, fend: usize, page_va: usize) -> (usize, usize) {
    if crate::cuts::any() {
        return (page_va, page_va);
    }
    let w = FAULT_AROUND * PGSIZE;
    let lo = (page_va & !(w - 1)).max(start);
    let hi = ((page_va & !(w - 1)) + w).min(end).min(pg_down(fend));
    (lo, hi)
}

/// すべての CPU に 1 ページずつ消させるのは、これより多くのページまで (TLBI_BATCH。calibrate_tlbi が決める)
static TLBI_BATCH: AtomicUsize = AtomicUsize::new(64);

/// すべての CPU で動いてから 1 度: すべての CPU に 1 ページ消させる (tlbi vaae1is) のにかかる時間を測る。本物の CPU では
/// 1 µs もかからないので、いままでどおり 64 ページまでは 1 ページずつ (全部消すと、ASID を使わない aios では、すべての
/// CPU のすべてのプロセスの TLB を捨てる)。QEMU の TCG では 1 回ごとに全部の CPU を止めて合わせるので 40〜60 µs かかり、
/// 全部消す 1 回 (100 µs ほど) のほうが 2 ページから安い (スレッドのあるプロセスの 64 ページの munmap が 2.8 ms だった)
pub fn calibrate_tlbi() {
    const N: u64 = 8;
    let t0 = crate::timer::uptime_ns();
    for _ in 0..N {
        tlb_probe();
    }
    let each = crate::timer::uptime_ns().saturating_sub(t0) / N;
    let batch = if each > 5_000 { 1 } else { 64 };
    TLBI_BATCH.store(batch, Ordering::Relaxed);
    println!("vm: a TLB invalidation on every CPU takes {} ns: more than {} {} at once flush the whole TLB", each, batch, if batch == 1 { "page" } else { "pages" });
}

/// 消した (無効にした) ページの TLB を消す: 少なければ 1 つずつ、多ければ全部。
/// 全部消す (vmalle1is) はすべての CPU のすべてのプロセスの TLB を捨てるので、小さな munmap のたびにはしない
// [lockless]
fn flush_pages(root: usize, vas: &[usize]) {
    if vas.is_empty() {
        return;
    }
    if vas.len() <= TLBI_BATCH.load(Ordering::Relaxed) {
        flush_list(root, vas);
    } else {
        flush_all(root);
    }
}

// ---- この CPU だけの TLB ----
// aios は ASID を使わず、ページ表を載せるたび (activate) と外すたび (deactivate) にこの CPU の TLB をみな消す。
// なので、あるページ表の古い中身が TLB に残っているのは、いまそれを載せている CPU だけ。ほかの CPU が載せて
// いなければ、すべての CPU に消させる (…is: QEMU の TCG では全部の CPU を止めて合わせるので重い。Firefox の
// munmap の半分がこれだった) かわりに、この CPU の分だけ消せばよい。載せる・外すは大きなロックの中なので、
// 大きなロックを持って PTE を変えるところ (local_ok) からはずれない (ロックなしの fast_fault は flush_va_unlocked)

/// CPU ごとの、いま TTBR0 に載せているページ表 (物理アドレス。0 は何も)
static ACTIVE_ROOT: [AtomicUsize; MAXCPU] = [const { AtomicUsize::new(0) }; MAXCPU];
/// ACTIVE_ROOT の、載せかえている途中の印: 前の表も、次の表も載っているかもしれない
const SWITCHING: usize = usize::MAX;

/// CPU c が root (0 なら「何も載せていない」) を載せているかもしれないか。PTE を書いてから見る (flush_va_unlocked)
// [lockless]
pub fn may_be_loaded(c: usize, root: usize) -> bool {
    let r = ACTIVE_ROOT[c].load(Ordering::Relaxed);
    r == root || r == SWITCHING && root != 0
}

/// root を載せているのがこの CPU だけ (かどこにもない) か。大きなロックを持って呼ぶこと (持たないなら flush_va_unlocked)
// [lockless]
fn local_ok(root: usize) -> bool {
    let me = crate::smp::id();
    (0..crate::smp::online()).all(|c| c == me || !may_be_loaded(c, root))
}

// [lockless]
fn flush_va_in(root: usize, va: usize) {
    if local_ok(root) {
        flush_va_local(va);
    } else {
        flush_va(root, va);
    }
}

/// old (変える前の PTE) が TLB に入っているかもしれないときだけ消す。無効な PTE と、アクセスフラグの落ちた PTE は
/// TLB に入らない (arm64 のきまり。Linux も新しいページで TLB を消さない): 書いたものを表を読む側に見せるだけ。
/// TCG では …is がすべての CPU を止めるので、スレッドのあるプロセス (Firefox) でページごとに消すと重い
fn flush_changed(root: usize, va: usize, old: u64) {
    if old & PTE_VALID == 0 || old & PTE_AF == 0 {
        pte_new();
    } else {
        flush_va_in(root, va);
    }
}

/// 大きなロックなしで PTE を変えたあと (fast_fault): local_ok を、PTE を書いてから見る。載せる CPU (activate) は
/// ACTIVE_ROOT を書いてから TLB を消し (dsb) て表を読むので、ここで載せていないと見えた CPU は新しい PTE を読む。
/// 外す CPU (deactivate) は、TLB を消してから ACTIVE_ROOT を 0 にする
// [lockless]
fn flush_va_unlocked(root: usize, va: usize) {
    fence(Ordering::SeqCst);
    flush_va_in(root, va);
}

/// TLB から消すもの。多ければ (flush_pages) みな消すので、覚えるのは、そうと分かるところまで
struct Vas {
    list: [usize; Vas::MAX + 1],
    n: usize,
}

impl Vas {
    /// flush_pages_in と TLBI_BATCH の、1 つずつ消す数の上限
    const MAX: usize = 64;

    // [lockless]
    fn new() -> Self {
        Vas { list: [0; Vas::MAX + 1], n: 0 }
    }

    // [lockless]
    fn push(&mut self, va: usize) {
        if self.n <= Vas::MAX {
            self.list[self.n] = va;
            self.n += 1;
        }
    }

    // [lockless]
    fn flush(&self, root: usize) {
        flush_pages_in(root, &self.list[..self.n]);
    }
}

// [lockless]
fn flush_pages_in(root: usize, vas: &[usize]) {
    if vas.is_empty() {
        return;
    }
    if !local_ok(root) {
        return flush_pages(root, vas);
    }
    if vas.len() <= 64 {
        flush_list_local(vas);
    } else {
        flush_all_local();
    }
}

// [lockless]
fn flush_all_in(root: usize) {
    if local_ok(root) {
        flush_all_local();
    } else {
        flush_all(root);
    }
}

/// この CPU の TTBR0 からプロセスのページ表を外す
pub fn deactivate() {
    set_user_root(empty_root());
    ACTIVE_ROOT[crate::smp::id()].store(0, Ordering::Release);
}

impl PageTable {
    pub fn new() -> Option<Self> {
        let root = kalloc::alloc()? as *mut u64;
        init_root(root);
        TABLES.fetch_add(1, Ordering::Relaxed);
        Some(Self { root, vmas: BTreeMap::new(), fast_users: AtomicUsize::new(0), mutators: AtomicUsize::new(0), edits: AtomicUsize::new(0), uneven: AtomicUsize::new(0), fwriter: AtomicUsize::new(0), clock: 0, fclock: 0, hist: alloc::collections::VecDeque::new(), last_end: 0, kept: usize::MAX, rss: [const { AtomicIsize::new(0) }; RSS_KINDS], hiwater: AtomicUsize::new(0), commit: 0, guards: 0, files: crate::mappers::Seat::new(), loose: Vec::new(), alone: AtomicU32::new(0), moving: (0, 0), shape: 0, nohuge: 0, spare: hugefork::Spare::new(), dropped: Vec::new(), fresh: false })
    }

    /// exec がこの表を作りはじめた (true) か、作り終えた (false。だれかの mm になる前に)。そのあいだ、カーネルが写すときの
    /// フォルトは、自分の表のものと同じに、ディスクも、空くのも、眠って待つ。前は、足りないと、スワップへ追い出したものを大きな
    /// ロックを持ったままその場で書いた (swap::push_now): 遅いディスクでは、exec 1 回で、どの CPU も 1 秒カーネルに入れなかった
    pub fn building(&mut self, on: bool) {
        self.fresh = on;
    }

    /// 眠っているあいだに、なくならない表か: いまのプロセスのものか、いま作っているもの (building)。ほかの人の表 (ptrace など) は、
    /// その人が終わればなくなる
    fn stays(&self) -> bool {
        if self.fresh { crate::proc::may_throttle() } else { crate::proc::try_current().is_some_and(|p| p.pt().id() == self.id()) }
    }

    /// exit で (大きなロックを持って、自分だけの表に。このあとすぐ捨てること): ページとテーブルを返すのは、この CPU が
    /// 大きなロックを放してから (free_deferred。Linux が exit した mm を次の切りかえのあとで捨てるのと同じ)。返すのが
    /// exit でいちばん長い (fork と exit をくりかえすと、4 つの CPU で 1 回 70 µs ほど)。表はここで外すので、もうだれにも
    /// たどれない。領域 (ファイルの Rc) はこのあと Drop がロックの中で捨てる。この表をいま使っている人 (mutating のまま
    /// 眠っているもの、fast_users) がいるか、写しの表にこの写しのページ (MAP_SHARED のファイル) があれば何もしない
    /// (release_slowly か、いつもの Drop で: 写しの表はページを返したあとに release_shared がいる)。外したら true
    pub fn release_deferred(&mut self) -> bool {
        if self.mutators.load(Ordering::SeqCst) != 0 || self.fast_users.load(Ordering::SeqCst) != 0 {
            return false;
        }
        if self.pages() > QUICK || !self.loose.is_empty() || self.shared_ranges().any(|(lo, hi)| shared_file().range(lo..hi).next().is_some()) {
            return false;
        }
        let root = core::mem::replace(&mut self.root, core::ptr::null_mut());
        unload(v2p(root as usize));
        RELEASING.fetch_add(1, Ordering::Relaxed);
        // 前に置いたものがまだあれば (ロックを放さずに続けて exit した)、それはここで
        let old = DEFERRED[crate::smp::id()].swap(root as usize, Ordering::Relaxed);
        if old != 0 {
            free_level(old as *mut u64, ROOT_LEVEL, false);
            RELEASING.fetch_sub(1, Ordering::Relaxed);
        }
        true
    }

    /// release_deferred が外さなかったものを、ゆずりながら (書き戻しに眠ることも)。もうだれの mm でもない、自分だけの表に。この
    /// あとすぐ捨てること
    pub fn release_slowly(&mut self) {
        if self.root.is_null() || self.mutators.load(Ordering::SeqCst) != 0 || self.fast_users.load(Ordering::SeqCst) != 0 {
            return;
        }
        self.files.leave();
        unload(self.root_pa());
        free_slowly(core::mem::replace(&mut self.root, core::ptr::null_mut()));
        self.tidy_loose();
        release_shared_ranges(self.shared_ranges(), true);
    }

    /// 持っているページと、スワップのスロットの数
    // [lockless]
    fn pages(&self) -> usize {
        self.rss() + self.rss_of(RSS_SWAP)
    }

    /// [start, end) にまるごと入る 2 MiB のまどの L3 のテーブルを、親から外して out へ
    fn detach(&self, start: usize, end: usize, out: &mut Bag<*mut u64>) {
        let mut va = start.next_multiple_of(L3_SPAN);
        while let Some(t) = self.next_table(&mut va, end & !(L3_SPAN - 1)) {
            let Some(slot) = self.walk_to(va, 2, false) else { break };
            // SAFETY: この表の L2 の項目 (mutating のあいだ、ほかはだれも変えない)
            let e = unsafe { core::ptr::replace(slot, 0) };
            if is_huge(e) {
                huge::gone(t);
                if !writable(e) {
                    self.spare.settle();
                }
            }
            out.push(t);
            va += L3_SPAN;
        }
        self.spare.trim();
    }

    /// 外したテーブルを TLB からも消し、ロックなしでたどる CPU を待ってから、返す。多ければとっておく: いまのシステムコールのおわりに
    /// keys は、ページを返したあとに release_shared_ranges へ渡すもの。まだなら返す (とっておいたら空)
    fn cast_off(&mut self, tables: Bag<*mut u64>, keys: Bag<(FileKey, FileKey)>) -> Bag<(FileKey, FileKey)> {
        if tables.is_empty() {
            return keys;
        }
        flush_all_in(self.root_pa());
        self.quiesce();
        if tables.len() > LOOSE_NOW && crate::proc::try_current().is_some_and(|p| !p.kthread && p.mm.is_some() && p.pt().id() == self.id()) {
            LOOSE_N.fetch_add(1, Ordering::Relaxed);
            self.loose.push(Loose { tables, keys });
            Bag::new()
        } else {
            tables.into_iter().for_each(|t| self.free_loose(t, false));
            keys
        }
    }

    /// 外したテーブル 1 つの、中のページと、テーブルを返す (大きなロックの外でも)
    fn free_loose(&self, t: *mut u64, unlocked: bool) {
        if !kalloc::last(t as *mut u8) {
            // fork で分けた影: ページも、のこりの人のもの (hugefork.rs)
            self.rss[RSS_ANON].fetch_sub(512, Ordering::Relaxed);
            return;
        }
        let mut n = [0isize; RSS_KINDS];
        free_leaf(t, unlocked, |e| {
            if let Some(k) = rss_kind(e) {
                n[k] += 1;
            }
        });
        for (r, n) in self.rss.iter().zip(n).filter(|x| x.1 != 0) {
            r.fetch_sub(n, Ordering::Relaxed);
        }
        TABLES.fetch_sub(1, Ordering::Relaxed);
        retire_table(t as *mut u8);
    }

    /// とっておいたテーブルを、ゆずりながら返す (何も借りていないところで)
    fn tidy_loose(&mut self) {
        while let Some(loose) = self.loose.pop() {
            LOOSE_N.fetch_sub(1, Ordering::Relaxed);
            let me = &*self;
            in_steps(loose.tables.into_iter(), |t| me.free_loose(t, true));
            release_shared_ranges(loose.keys, true);
        }
    }

    /// TTBR0 に載せる物理アドレス
    // [lockless]
    pub fn root_pa(&self) -> usize {
        v2p(self.root as usize)
    }

    /// L3 の PTE へのポインタ。alloc なら途中のテーブルを作る
    // [lockless]
    fn walk(&self, va: usize, alloc: bool) -> Option<*mut u64> {
        self.walk_to(va, 3, alloc)
    }

    /// 段 last (3 がページ、2 が 2 MiB ぶんのテーブルをさすところ) の項目へのポインタ
    // [lockless]
    #[inline]
    fn walk_to(&self, va: usize, last: usize, alloc: bool) -> Option<*mut u64> {
        if va >= MAXVA {
            return None;
        }
        let mut table = self.root;
        for level in ROOT_LEVEL..last {
            let pte = unsafe { table.add(index(va, level)) };
            let e = unsafe { *pte };
            if e & PTE_VALID != 0 {
                table = table_at(e);
            } else {
                if !alloc {
                    return None;
                }
                let next = kalloc::alloc()? as *mut u64;
                TABLES.fetch_add(1, Ordering::Relaxed);
                // ページ表は memory の入れものの pagetables (上限は見ない)
                crate::memcg::charge(next as *mut u8, crate::memcg::PGTABLE, crate::memcg::Limit::None);
                // 0 にした中身が見えてから、ほかの CPU (copy_out_nofault) にたどらせる
                crate::arch::smp_wmb();
                unsafe { *pte = table_pte(v2p(next as usize)) };
                table = next;
            }
        }
        Some(unsafe { table.add(index(va, last)) })
    }

    /// walk (alloc) の、大きなロックなしのもの (fast_fault): 途中のテーブルがなければ作って compare-exchange でつなぐ
    /// (同じ表のスレッドが同時に作れば、負けたほうは返す)。テーブルは表を捨てるまで返さない (free_level) ので、
    /// つないだものはそのまま使える。大きなロックを持って表を変えるもの (mutating) とは fast_users ですれちがう
    // [lockless]
    fn walk_fast(&self, va: usize) -> Option<*mut u64> {
        self.walk_fast_to(va, 3)
    }

    /// walk_fast の、段 last までのもの (walk_to)
    // [lockless]
    #[inline]
    fn walk_fast_to(&self, va: usize, last: usize) -> Option<*mut u64> {
        if va >= MAXVA {
            return None;
        }
        let mut table = self.root;
        for level in ROOT_LEVEL..last {
            let slot = unsafe { AtomicU64::from_ptr(table.add(index(va, level))) };
            let mut e = slot.load(Ordering::Acquire);
            if e & PTE_VALID == 0 {
                // kalloc::alloc は 0 にしたページ。0 の中身が (表をたどる CPU にも) 見えてからつなぐ (walk と同じ)
                let next = kalloc::alloc()?;
                crate::memcg::charge(next, crate::memcg::PGTABLE, crate::memcg::Limit::None);
                crate::arch::smp_wmb();
                let new = table_pte(v2p(next as usize));
                match slot.compare_exchange(e, new, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => {
                        TABLES.fetch_add(1, Ordering::Relaxed);
                        e = new;
                    }
                    Err(cur) => {
                        kalloc::free(next);
                        e = cur;
                        if e & PTE_VALID == 0 {
                            return None;
                        }
                    }
                }
            }
            table = table_at(e);
        }
        Some(unsafe { table.add(index(va, last)) })
    }

    /// munmap のあと (Linux の free_pgtables): [start, end) にかかる 2 MiB のまど (L3 のテーブル) と 1 GiB のまど (L2) の
    /// うち、どの領域もかからないものを親から外し、外したテーブルのページを返す (返すのは呼ぶほう: TLB と、ロックなしで
    /// たどる CPU を待ってから)。PTE があるのは領域の中だけなので、領域のかからないまどのテーブルは空 (念のため中を見て、
    /// 空でなければ残す)。前はテーブルを表を捨てるまで返さず、mmap はいつも先へ写すので、mmap と munmap をくりかえす
    /// プロセスは 2 MiB ごとにテーブルをふやしていた
    // [lockless]
    fn unlink_tables(&mut self, start: usize, end: usize) -> Vec<*mut u8> {
        // つぎの mmap が来る 2 MiB のテーブルはとっておく。前にとっておいたものが、もうそこでなければ見なおす
        let keep = self.last_end & !(L3_SPAN - 1);
        let old = core::mem::replace(&mut self.kept, keep);
        let mut freed = self.unlink_tables_in(start, end, keep);
        if old != keep && old != usize::MAX && !(start..end).contains(&old) {
            freed.extend(self.unlink_tables_in(old, old + L3_SPAN, keep));
        }
        freed
    }

    // [lockless]
    fn unlink_tables_in(&self, start: usize, end: usize, keep: usize) -> Vec<*mut u8> {
        const L2_SPAN: usize = 1 << 30;
        const L1_SPAN: usize = 1 << 39;
        let empty = |t: *mut u64| (0..512).all(|i| unsafe { *t.add(i) } == 0);
        let mut freed = Vec::new();
        let mut g = start & !(L2_SPAN - 1);
        while g < end.min(MAXVA) {
            let Some(l1e) = self.l1_slot(g) else {
                g = (g & !(L1_SPAN - 1)) + L1_SPAN;
                continue;
            };
            let e1 = unsafe { *l1e };
            if e1 & PTE_VALID != 0 {
                let l2 = table_at(e1);
                if !self.overlaps(g, g + L2_SPAN) && !(g..g + L2_SPAN).contains(&keep) {
                    // 1 GiB にどの領域もない: L2 と、その下の L3 をみな
                    let l3s: Vec<*mut u64> = (0..512).map(|i| unsafe { *l2.add(i) }).filter(|e| e & PTE_VALID != 0).map(table_at).collect();
                    if l3s.iter().all(|&t| empty(t)) {
                        unsafe { *l1e = 0 };
                        freed.extend(l3s.into_iter().map(|t| t as *mut u8));
                        freed.push(l2 as *mut u8);
                    }
                } else {
                    let mut m = start.max(g) & !(L3_SPAN - 1);
                    while m < end.min(g + L2_SPAN) {
                        let l2e = unsafe { l2.add(index(m, 2)) };
                        let e2 = unsafe { *l2e };
                        if e2 & PTE_VALID != 0 && m != keep && !self.overlaps(m, m + L3_SPAN) && empty(table_at(e2)) {
                            unsafe { *l2e = 0 };
                            freed.push(table_at(e2) as *mut u8);
                        }
                        m += L3_SPAN;
                    }
                }
            }
            g += L2_SPAN;
        }
        freed
    }

    /// [start, end) のページを持っている PTE ごとに f (途中のテーブルがないところは飛ばす)
    #[inline]
    fn each_pte(&self, start: usize, end: usize, mut f: impl FnMut(usize, *mut u64)) {
        self.each_slot(start, end, |va, pte| {
            if has_page(unsafe { *pte }) {
                f(va, pte);
            }
        });
    }

    /// each_pte と同じだが、スワップへ追い出したページの PTE も
    // [lockless]
    #[inline]
    fn each_entry(&self, start: usize, end: usize, mut f: impl FnMut(usize, *mut u64)) {
        self.each_slot(start, end, |va, pte| {
            let e = unsafe { *pte };
            if has_page(e) || is_swap(e) {
                f(va, pte);
            }
        });
    }

    /// va の L1 の項目 (1 GiB ぶん) の場所。L1 より上の段があって、そこに表がなければ None (512 GiB に何もない)
    // [lockless]
    fn l1_slot(&self, va: usize) -> Option<*mut u64> {
        let mut t = self.root;
        for level in ROOT_LEVEL..1 {
            let e = unsafe { *t.add(index(va, level)) };
            if e & PTE_VALID == 0 {
                return None;
            }
            t = table_at(e);
        }
        Some(unsafe { t.add(index(va, 1)) })
    }

    /// va から end までで、はじめの L3 のテーブル (2 MiB ぶん、512 個)。va は、その中のはじめの番地へ。なければ None。
    /// テーブルのないところは飛ばす: L2 のテーブルがなければ 1 GiB を、L3 のがなければ 2 MiB をまとめて (JS や wasm の
    /// 何 GiB もの予約を外すとき、2 MiB ずつたどらない)
    // [lockless]
    #[inline]
    fn next_table(&self, va: &mut usize, end: usize) -> Option<*mut u64> {
        while *va < end && *va < MAXVA {
            let Some(l1) = self.l1_slot(*va).map(|p| unsafe { *p }) else {
                *va = (*va & !0x7f_ffff_ffff) + 0x80_0000_0000;
                continue;
            };
            if l1 & PTE_VALID == 0 {
                *va = (*va & !0x3fff_ffff) + 0x4000_0000;
                continue;
            }
            let l2 = unsafe { *table_at(l1).add(index(*va, 2)) };
            if l2 & PTE_VALID != 0 {
                return Some(table_at(l2));
            }
            *va = (*va & !0x1f_ffff) + 0x20_0000;
        }
        None
    }

    /// [start, end) の L3 の PTE の場所をみな (空のものも)。L3 のテーブルは 1 度だけたどって、その中は並びのまま見る
    /// (ページごとに上から 4 段たどると、Firefox の大きな munmap が 1 回 0.5 ms かかった)
    // [lockless]
    #[inline]
    fn each_slot(&self, start: usize, end: usize, mut f: impl FnMut(usize, *mut u64)) {
        let mut va = pg_down(start);
        while let Some(first) = self.next_table(&mut va, end) {
            let chunk = va & !0x1f_ffff;
            let next = chunk + 0x20_0000;
            let stop = end.min(next);
            let mut i = (va - chunk) / PGSIZE;
            while chunk + i * PGSIZE < stop {
                f(chunk + i * PGSIZE, unsafe { first.add(i) });
                i += 1;
            }
            va = next;
        }
    }

    /// ユーザーのページを 1 枚。足りなければ、ほかのアドレス空間のページをスワップへ追い出して作る
    /// (自分のページ表は借りられているので触らない)。空きが min を割っていれば回収してから (Linux の GFP_USER)。それでも min まで
    /// 空かなければ、min の半分までは取る: ユーザーのフォルトは min まで空けてから来る (entry::fault) ので、来るのはカーネルが
    /// ユーザーのメモリに写すとちゅうで、待つことも殺すこともできず、取れなければ EFAULT になる。のこりはカーネルが、ディスクや
    /// ページ表に使う。殺されて片づけているもの (と、ほかに殺すもののない init) は、みな取ってよい (Linux の ALLOC_OOM)
    /// sleepy.wait なら、回収するのは 1 回だけ: まだ足りなくても、すこし空いたか、スワップへ追い出しているものがあれば、呼ぶ人が
    /// ページ表から手をはなし、ほかの人にゆずるか書き終わるのを待つかして、やりなおす (again。fault_page_awake)
    fn alloc_page(&self, sleepy: &mut Sleepy) -> Option<*mut u8> {
        if !kalloc::below_min() || crate::oom::may_dip() {
            if let Some(p) = kalloc::alloc() {
                return Some(p);
            }
        }
        // 空けられるものがなければ、くりかえさない: 大きなロックを持ったままなので、だれも返せず、書き出しも進まない (前は 16 回
        // くりかえして、空けられるもののない機械では、キャッシュをみな何十周も見るあいだ、だれもが何秒も待った)
        while kalloc::nfree() < kalloc::wmark_min() {
            if sleepy.wait && kalloc::nfree() + swap::leaving() >= kalloc::wmark_min() {
                sleepy.again = true;
                return None;
            }
            let got = reclaim(RECLAIM_BATCH, self.root as usize);
            if kalloc::nfree() >= kalloc::wmark_min() {
                break;
            }
            if sleepy.wait && (got > 0 || swap::leaving() > 0) {
                sleepy.again = true;
                return None;
            }
            // 追い出したものが書き終わるのを、ここでは待てない (この表を借りている): その場で書く
            if (sleepy.wait || swap::push_now(RECLAIM_BATCH / 8) == 0) && got == 0 {
                break;
            }
        }
        if kalloc::nfree() < kalloc::wmark_min() / 2 { None } else { kalloc::alloc() }
    }

    // ---- 領域 ----

    /// va を含む領域 (先頭, 領域)
    // [lockless]
    pub fn find(&self, va: usize) -> Option<(usize, &Vma)> {
        self.vmas.range(..=va).next_back().filter(|(_, v)| va < v.end).map(|(&s, v)| (s, v))
    }

    /// [start, end) にかかる領域。領域は重ならないので、start より前に始まるものは start にかかりうる最後の 1 つだけ
    /// (Linux の vma_find。頭から見ていたら、領域が何千もある Firefox で munmap のたびに 60 µs かかっていた)
    // [lockless]
    pub fn vmas_in(&self, start: usize, end: usize) -> impl Iterator<Item = (&usize, &Vma)> {
        let from = self.vmas.range(..=start).next_back().filter(|(_, v)| v.end > start).map_or(start, |(&s, _)| s);
        self.vmas.range(from.min(end)..end)
    }

    /// [start, end) の端で領域を分けてよいか (分けて増える数を足して、/proc/sys/vm/max_map_count の中か。Linux の split_vma の
    /// map_count のたしかめ)。変えはじめる前に見る
    fn can_cut(&self, start: usize, end: usize) -> bool {
        let inside = |a: usize| self.find(a).is_some_and(|(s, _)| s != a) as usize;
        let cuts = inside(start) + if end != start { inside(end) } else { 0 };
        cuts == 0 || self.vmas.len() + cuts <= MAX_MAP_COUNT.load(Ordering::Relaxed)
    }

    /// [start, end) を外してよいか: 1 つの領域のまん中を外すと領域がふえるので、もういっぱいなら外せない (Linux の munmap の ENOMEM)
    // [lockless]
    pub fn can_unmap(&self, start: usize, end: usize) -> bool {
        self.vmas.len() < MAX_MAP_COUNT.load(Ordering::Relaxed) || !self.find(start).is_some_and(|(s, v)| s < start && end < v.end)
    }

    /// 領域をもう n こ作れるか (Linux の do_mmap は、もう max_map_count をこえていれば ENOMEM: n は 0)
    // [lockless]
    pub fn has_room(&self, n: usize) -> bool {
        self.vmas.len() + n <= MAX_MAP_COUNT.load(Ordering::Relaxed)
    }

    /// addr で領域を 2 つに分ける (addr が領域の始めなら何もしない)。分けるときだけ Vma を写す: 大きなロックなしの
    /// munmap (fast_unmap) も呼ぶので、分けない領域の Rc (ファイルの inode、名前) の数にさわらない (前は分けなくても
    /// 写して落としていた。ほかの CPU が大きなロックの中で同じ数を変えると片方が消え、まだ持っている inode が返った:
    /// todo の mem-corrupt-stress)。fast_unmap が分けるのは名前のない無名の領域 (Rc を持たない) だけ
    // [lockless]
    fn split(&mut self, addr: usize) {
        let Some(start) = self.find(addr).map(|(s, _)| s) else { return };
        if start == addr {
            return;
        }
        // lockless-ok: fast_unmap が分けるのは Rc を持たない名前のない無名の領域だけ (plain のたしかめ)。ほかは大きなロックの中
        let mut hi = self.vmas[&start].clone();
        match &mut hi.back {
            Backing::File { off, .. } | Backing::Pages { off, .. } => *off += addr - start,
            Backing::Anon => {}
        }
        let lo = self.vmas.get_mut(&start).unwrap();
        lo.end = addr;
        if let (Some(a), Some(b)) = (&mut lo.guard, &mut hi.guard) {
            a.cut(addr, hi.end);
            b.cut(start, addr);
        }
        self.vmas.insert(addr, hi);
        self.shape += 1;
    }

    /// 写しているファイルのページの、写しの表での鍵の範囲 (Vma::keys) をみな
    fn shared_ranges(&self) -> impl Iterator<Item = (FileKey, FileKey)> + '_ {
        self.vmas.iter().filter_map(|(&s, v)| v.keys(s))
    }

    /// msync の前半 (表を借りて): 範囲の写したファイルの、書いたページを書いていないことにして書くもの (Msync) を集める。
    /// MS_SYNC のときだけ (Linux も MS_ASYNC では何もしない: 書き出しはふだんの sync で)。後半は msync_finish (表を
    /// 放して: FUSE は答えを待って眠る)。すきまがあれば ENOMEM、MS_SYNC で共有のカーネルのページ (フレームバッファ、音、
    /// TCP: Linux では fsync のないファイル) にあたれば EINVAL (Linux の vfs_fsync_range)
    pub fn msync(&self, start: usize, end: usize, sync: bool) -> Msync {
        let mut m = Msync { ranges: Bag::new(), inos: BTreeMap::new(), gap: false, einval: false };
        let mut va = start;
        while va < end {
            let Some((s, v)) = self.find(va) else {
                m.gap = true;
                match self.vmas.range(va..end).next() {
                    Some((&n, _)) => {
                        va = n;
                        continue;
                    }
                    None => break,
                }
            };
            if sync && v.shared && matches!(v.back, Backing::Pages { .. }) {
                m.einval = true;
                break;
            }
            if sync && v.shared && let Backing::File { ino, off, .. } = &v.back {
                let first = (off + (va - s)) / PGSIZE;
                let last = (off + (v.end.min(end) - s) - 1) / PGSIZE;
                m.ranges.push((ino.id(), first, last));
                // fsync はその写しの開いたもので (FUSE の FSYNC の fh)
                m.inos.entry(ino.id()).or_insert_with(|| ino.clone());
            }
            va = v.end;
        }
        m
    }

    /// ファイル id のページ runs (はじめ, おわり。順にならんだもの) を写しているところ (shared なら、共有で写したものだけ) の PTE をみな f に、番地
    /// from から SOME こほど。つづきがあれば、そのはじめ (mappers::each が、あいだでゆずる)。変えている印を持って呼ぶ
    fn file_some(&self, id: (usize, u64), runs: &[(usize, usize)], from: usize, shared: bool, mut f: impl FnMut(&Vma, usize, *mut u64)) -> Option<usize> {
        const SOME: usize = 4096;
        let start = self.vmas.range(..=from).next_back().filter(|(_, v)| v.end > from).map_or(from, |(&s, _)| s);
        let (mut did, mut seen) = (0, false);
        for (&s, v) in self.vmas.range(start..) {
            if did >= SOME {
                return Some(s);
            }
            did += 1;
            if shared && !v.shared || v.part(s, id, runs[0].0, runs[runs.len() - 1].1).is_none() {
                continue;
            }
            seen = true;
            for (lo, hi) in runs.iter().filter_map(|&(a, b)| v.part(s, id, a, b)) {
                let mut va = lo.max(from);
                // 2 MiB (1 つのテーブル) ずつ
                while self.next_table(&mut va, hi).is_some() {
                    if did >= SOME {
                        return Some(va);
                    }
                    let end = ((va | 0x1f_ffff) + 1).min(hi);
                    did += (end - va) / PGSIZE / 8 + 1;
                    self.each_entry(va, end, |va, pte| {
                        did += 1;
                        f(v, va, pte);
                    });
                    va = end;
                }
            }
        }
        if !seen && from == 0 {
            self.files.only(self.vmas.values().filter_map(|v| v.file_id()));
        }
        None
    }

    /// 共有で写しているところを、書きこみ禁止にもどす (take_dirty: 書き出したページにまた書けばフォルトで印がつく。Linux の page_mkclean)。
    /// 引数と答えは file_some
    fn wrprotect_file(&mut self, id: (usize, u64), runs: &[(usize, usize)], from: usize) -> Option<usize> {
        let _m = self.mutating();
        let mut vas = Vas::new();
        let next = self.file_some(id, runs, from, true, |_, va, pte| unsafe {
            if *pte & PTE_VALID != 0 && writable(*pte) {
                *pte = read_only(*pte);
                vas.push(va);
            }
        });
        fence(Ordering::SeqCst);
        vas.flush(self.root_pa());
        next
    }

    /// ファイル id のページ [first, last] を写しているところを外す (領域は残す。次に触れたら作りなおすか SIGBUS)。private に書いたもの (無名の
    /// ページか、スワップ) は、cows のときだけ。のこしたら left に。引数と答えは file_some
    pub fn drop_file(&mut self, id: (usize, u64), first: usize, last: usize, from: usize, cows: bool, left: &mut bool) -> Option<usize> {
        self.drop_some(id, first, last, from, if cows { Cut::Trunc } else { Cut::Hole }, left)
    }

    /// drop_file の中身。how が Stale なら (vm::own_changed: ページで持たないファイルの中身が変わった)、私有の写しの、読んだだけのページ
    /// (ページキャッシュの読んだ写し) だけを外す: 共有の写しのページはその場で書きかわっていて、private に書いたものはその人のもの
    fn drop_some(&mut self, id: (usize, u64), first: usize, last: usize, from: usize, how: Cut, left: &mut bool) -> Option<usize> {
        let _m = self.mutating();
        if self.alone.load(Ordering::SeqCst) != 0 && self.dropped.last() != Some(&(id, first, last, how)) {
            self.dropped.push((id, first, last, how));
        }
        self.update_hiwater();
        let mut g = Gather::new(self.root_pa());
        let next = self.file_some(id, &[(first, last)], from, false, |v, va, pte| unsafe {
            if how == Cut::Stale {
                if v.shared || is_swap(*pte) || *pte & PTE_KIND != PTE_FILE {
                    return;
                }
            } else {
                // 共有なら、写したページの PTE にはかならず種類の印がある
                let own = !v.shared && (is_swap(*pte) || *pte & PTE_KIND == 0);
                if own && how == Cut::Hole {
                    *left = true;
                    return;
                }
            }
            if is_swap(*pte) {
                swap::free(slot_of(*pte));
                self.recount(*pte, 0);
            } else {
                g.add(self, *pte, va);
            }
            *pte = 0;
        });
        g.flush(self);
        next
    }

    /// ファイル id を写しているか
    fn maps(&self, id: (usize, u64)) -> bool {
        self.files.may_map(id) && self.vmas.values().any(|v| v.file_id() == Some(id))
    }

    /// 番地 va が、いま切っているファイルの、なくなるページなら、待つか (cuts::meet)
    fn being_cut(&self, va: usize, can: bool) -> bool {
        let Some((s, v)) = self.find(va) else { return false };
        crate::cuts::meet(can, false, |id, first, last| v.part(s, id, first, last).is_some_and(|(lo, hi)| lo <= va && va < hi))
    }

    /// 数えている (Vma::acct) ページを足し引きする
    // [lockless]
    fn charge(&mut self, by: isize) {
        self.commit = self.commit.saturating_add_signed(by);
        crate::commit::add(by);
    }

    /// あと pages ページ約束してよいか (commit::enough)
    pub fn commit_ok(&self, pages: usize) -> bool {
        crate::commit::enough(pages, || self.vsize() / PGSIZE)
    }

    /// [start, end) に領域を置く (前にあったものは外す)。中身は触れたときに作る
    pub fn map(&mut self, start: usize, end: usize, prot: u8, shared: bool, back: Backing) -> Option<()> {
        self.map_commit(start, end, prot, shared, back, Commit::Count)
    }

    /// map の、メモリの約束の数えかた (commit.rs) を決めるもの
    pub fn map_commit(&mut self, start: usize, end: usize, prot: u8, shared: bool, back: Backing, commit: Commit) -> Option<()> {
        let _m = self.mutating();
        if start >= end || end > MAXVA || !self.has_room(0) {
            return None;
        }
        let noreserve = commit == Commit::NoReserve && crate::commit::noreserve();
        let acct = !shared && !noreserve && (commit == Commit::Force || prot & PROT_WRITE != 0 && commit != Commit::Skip);
        let pages = (end - start) / PGSIZE;
        let anon = shared && matches!(back, Backing::Anon);
        // 外すものの分は、先に引く (Linux の __mmap_region)
        if (acct || anon && !noreserve) && !self.commit_ok(pages) {
            let old: usize = self.vmas_in(start, end).filter(|(_, v)| v.acct).map(|(&s, v)| (v.end.min(end) - s.max(start)) / PGSIZE).sum();
            if pages > old && !self.commit_ok(pages - old) {
                return None;
            }
        }
        self.shape += 1;
        self.unmap_inner(start, end, false);
        // 外したものを放すあいだに眠ると (FUSE に書き出す、閉じる)、ほかのスレッドがそこに写しているかもしれない。
        // 領域を重ねない
        while self.overlaps(start, end) {
            self.unmap_inner(start, end, false);
        }
        let nowrite = matches!(back, Backing::Pages { ro: true, .. });
        let prot = if nowrite { prot & !PROT_WRITE } else { prot };
        self.note(b'm', start, end, prot);
        self.last_end = end;
        // 共有の無名は、名前のない tmpfs のファイル (Linux の shmem_zero_setup)。ページは、さわったときに
        let (back, name) = if anon {
            let ino = crate::tmpfs::shared_anon(end - start, !noreserve);
            (Backing::File { ver: file_ver(&ino), ino, off: 0, fend: usize::MAX }, Some(Spot::nowhere("dev/zero (deleted)".into()).into()))
        } else {
            (back, None)
        };
        let shmem = shared && matches!(&back, Backing::File { ino, .. } if !ino.mapped_writeback());
        self.map_file(&back);
        self.vmas.insert(start, Vma { _seen: Counted::new(&back), end, prot, shared, back, name, file: None, wipe: false, droppable: false, dontcopy: false, locked: false, onfault: false, sealed: false, nowrite, acct, noreserve, shmem, huge: 0, ra: 0, fix: None, guard: None, special: Special::No });
        if acct {
            self.charge(pages as isize);
        }
        Some(())
    }

    /// [start, end) の領域とページを外す
    pub fn unmap(&mut self, start: usize, end: usize) {
        self.unmap_with(start, end, false);
    }

    /// unmap を、写していたファイルのページを返すあいだ、ゆずりながら (munmap の終わり: そのあとに、空けたところを使わないとき)
    pub fn unmap_giving_way(&mut self, start: usize, end: usize) {
        self.unmap_with(start, end, true);
    }

    fn unmap_with(&mut self, start: usize, end: usize, way: bool) {
        let _p = crate::debug::span("vm:unmap");
        let (s, e) = (pg_down(start), pg_up(end));
        if s < e {
            self.note(b'u', s, e, 0);
        }
        self.unmap_inner(start, end, way);
        // 空になったテーブル: 外して、表をたどる CPU のキャッシュ (walk cache) から消し、ロックなしでたどっている CPU を
        // 待ってから返す
        if s < e {
            let _m = self.mutating();
            let freed = self.unlink_tables(s, e);
            if !freed.is_empty() {
                flush_all_in(self.root_pa());
                self.quiesce();
                for t in freed {
                    retire_table(t);
                    TABLES.fetch_sub(1, Ordering::Relaxed);
                }
            }
        }
    }

    /// [start, end) の領域を表から外して、持つもののある (Vma::bare でない) ものを返す
    #[inline(never)]
    fn take_areas(&mut self, start: usize, end: usize) -> Bag<(usize, Vma)> {
        let (mut gone, mut held) = (0, Bag::new());
        self.shape += 1;
        for (s, v) in self.vmas.extract_if(start..end, |_, _| true) {
            gone += if v.acct { (v.end - s) / PGSIZE } else { 0 };
            if !v.bare() {
                held.push((s, v));
            }
        }
        self.charge(-(gone as isize));
        held
    }

    fn unmap_inner(&mut self, start: usize, end: usize, way: bool) {
        let _m = self.mutating();
        let (start, end) = (pg_down(start), pg_up(end));
        if start >= end {
            return;
        }
        // 範囲に領域が 1 つもなければ (mmap が新しい場所に写すときはいつもそう)、することがない。
        // 領域は重ならないので、end より前で最後のものだけ見ればよい
        if !self.vmas.range(..end).next_back().is_some_and(|(_, v)| v.end > start) {
            return;
        }
        self.split(start);
        self.split(end);
        // 領域が持つもの (開いたファイル、装置のメモリの写し) は、PTE と TLB を消したあと、いちばんおしまいに放す: 最後の
        // 1 つなら閉じるので眠ることがあり (FUSE)、途中で眠ると、ほかのスレッドが変えた表を古い鍵で変えてしまう
        let held = self.take_areas(start, end);
        // PTE を消して TLB を消してから、ページを返す (ほかの CPU がまだ使っているかもしれない)。GATHER 枚ずつ
        self.update_hiwater();
        let mut loose = Bag::new();
        self.detach(start, end, &mut loose);
        self.split_edges(start, end);
        let mut g = Gather::new(self.root_pa());
        self.each_entry(start, end, |va, pte| unsafe {
            if is_swap(*pte) {
                swap::free(slot_of(*pte));
                self.recount(*pte, 0);
            } else {
                g.add(self, *pte, va);
            }
            *pte = 0;
        });
        g.flush(self);
        let mut keys = Bag::new();
        held.iter().filter_map(|(s, v)| v.keys(*s)).for_each(|k| keys.push(k));
        let keys = self.cast_off(loose, keys);
        drop(_m);
        release_shared_ranges(keys, way);
        drop(held);
    }

    /// [start, end) のページを捨てる (領域は残す。次に触れたら作りなおす: MADV_DONTNEED)。共有のものは、中身が残るので、
    /// tmpfs のページを写しから外すだけ
    pub fn discard(&mut self, start: usize, end: usize) {
        let _m = self.mutating();
        self.update_hiwater();
        // 共有のメモリ (ほかのプロセスが使っている) と、カーネルのページは捨てない
        self.zap(start, end, |v| (!v.shared || v.shmem) && v.special == Special::No);
    }

    /// [start, end) のうち own の領域のページを写しから外す (中身のあるファイルのページは、ファイルに残る)
    fn zap(&mut self, start: usize, end: usize, own: impl Fn(&Vma) -> bool) {
        let mut g = Gather::new(self.root_pa());
        let mut loose = Bag::new();
        for (&s, v) in self.vmas_in(start, end).filter(|(_, v)| own(v)) {
            self.detach(s.max(start), v.end.min(end), &mut loose);
            self.split_edges(s.max(start), v.end.min(end));
            self.each_entry(s.max(start), v.end.min(end), |va, pte| unsafe {
                if is_swap(*pte) {
                    swap::free(slot_of(*pte));
                    self.recount(*pte, 0);
                } else {
                    g.add(self, *pte, va);
                }
                *pte = 0;
            });
        }
        g.flush(self);
        self.cast_off(loose, Bag::new());
    }

    /// 見張りを置く (MADV_GUARD_INSTALL。Linux の madvise_guard_install): [start, end) のページを捨て、さわれば SIGSEGV に
    /// する (共有で写したファイルのものは、この写しから外すだけ)。mlock をかけたところと、カーネルのページの写しには置けない
    /// (EINVAL)。領域は分けない。写していないところがあれば true
    pub fn guard(&mut self, start: usize, end: usize) -> Result<bool, i64> {
        let _m = self.mutating();
        let gap = self.check_areas(start, end, |v| if v.locked || v.is_special() { Err(crate::why::inval()) } else { Ok(()) })?;
        self.guard_room()?;
        self.update_hiwater();
        let first = self.find(start).map_or(start, |(s, _)| s);
        for (&s, v) in self.vmas.range_mut(first..end) {
            v.guard.get_or_insert_default().add(s.max(start), v.end.min(end));
        }
        self.zap(start, end, |_| true);
        Ok(gap)
    }

    /// 見張りを外す (MADV_GUARD_REMOVE): 次にさわれば、まだ触れていないところとして作る。mlock をかけたところでもよい
    pub fn unguard(&mut self, start: usize, end: usize) -> Result<bool, i64> {
        let _m = self.mutating();
        let gap = self.check_areas(start, end, |v| if v.is_special() { Err(crate::why::inval()) } else { Ok(()) })?;
        self.guard_room()?;
        let first = self.find(start).map_or(start, |(s, _)| s);
        for (_, v) in self.vmas.range_mut(first..end) {
            if let Some(g) = &mut v.guard {
                g.cut(start, end);
            }
        }
        Ok(gap)
    }

    /// 見張りをもう 1 つふやせるか (置く。外すと、切れて 2 つになることがある)。見張りの数と領域の数の和は max_map_count まで
    /// で、こえれば ENOMEM (Linux はページ表に置くので、そのメモリの分だけ)。数えなおすのは、前に数えてから max に
    /// 届くほどふやしたときだけ (1 つ置くたびに領域をみな見ない)
    fn guard_room(&mut self) -> Result<(), i64> {
        const ENOMEM: i64 = 12;
        let max = MAX_MAP_COUNT.load(Ordering::Relaxed);
        self.guards += 1;
        if self.guards >= max {
            self.guards = self.vmas.values().map(|v| 1 + v.guard.as_ref().map_or(0, |g| g.0.len())).sum();
            if self.guards >= max {
                return Err(-ENOMEM);
            }
        }
        Ok(())
    }

    /// mprotect の前半: 領域の許しを変える。ページのほうは、返したもので resync が少しずつ (終わったら resynced)。領域でないところが
    /// 混じっていれば ENOMEM (Err)
    pub fn protect(&mut self, start: usize, end: usize, prot: u8) -> Result<Resync, ()> {
        let _m = self.mutating();
        let (start, end) = (pg_down(start), pg_up(end));
        self.note(b'p', start, end, prot);
        // すき間がないか
        let mut va = start;
        while va < end {
            let (_, v) = self.find(va).ok_or(())?;
            va = v.end;
        }
        if !self.can_cut(start, end) {
            return Err(());
        }
        // 私有のものがはじめて書けるようになる分の約束 (Linux の mprotect_fixup。こえるなら ENOMEM)
        let fresh = |v: &Vma| prot & PROT_WRITE != 0 && !v.shared && !v.acct && !v.noreserve && v.prot & PROT_WRITE == 0;
        let grow: usize = self.vmas_in(start, end).filter(|(_, v)| fresh(v)).map(|(&s, v)| (v.end.min(end) - s.max(start)) / PGSIZE).sum();
        if grow != 0 && !self.commit_ok(grow) {
            return Err(());
        }
        self.split(start);
        self.split(end);
        self.charge(grow as isize);
        for (_, v) in self.vmas.range_mut(start..end) {
            v.acct |= fresh(v);
            v.prot = prot;
        }
        self.uneven.fetch_add(1, Ordering::SeqCst);
        Ok(Resync { at: start, end })
    }

    /// mprotect の後半: ページの許しを、いまの領域の許しにそろえる。4096 ページか 512 の領域までで、まだあれば true (あいだに大きな
    /// ロックをゆずってよい: ほかのスレッドが領域を変えても、そのときの領域に合わせるだけ)
    pub fn resync(&mut self, r: &mut Resync) -> bool {
        const TABLES: usize = 8;
        const AREAS: usize = 512;
        let _m = self.mutating();
        let (mut tables, mut areas) = (0, 0);
        let (mut vas, mut n) = ([0usize; GATHER], 0);
        while tables < TABLES && areas < AREAS {
            let Some((&s, v)) = self.vmas_in(r.at, r.end).next() else {
                r.at = r.end;
                break;
            };
            areas += 1;
            let (from, e) = (s.max(r.at), v.end.min(r.end));
            let (prot, shared, acct) = (v.prot, v.shared, v.acct && matches!(v.back, Backing::Anon));
            // ファイルを写したところが実行できるようになる: 写っているページの命令キャッシュをあわせる (ページキャッシュの
            // ページは、実行できるように写すときにだけあわせている: file_page)
            let exec = prot & PROT_EXEC != 0 && matches!(v.back, Backing::File { .. });
            let file = match &v.back {
                Backing::File { ino, off, .. } if prot & PROT_WRITE != 0 && shared && !v.shmem => Some((ino.clone(), *off)),
                _ => None,
            };
            let mut any = false;
            let mut va = from;
            while tables < TABLES
                && let Some(t) = self.next_table(&mut va, e)
            {
                tables += 1;
                let stop = e.min((va & !0x1f_ffff) + 0x20_0000);
                let t = if huge::any() { self.small(va) } else { t };
                while va < stop {
                    // SAFETY: t は va の L3 のテーブル (mutating のあいだ、なくならない)
                    let pte = unsafe { &mut *t.add(index(va, 3)) };
                    if has_page(*pte) {
                        any = true;
                        let mut new = remake_pte(*pte, prot, shared);
                        // 共有のファイルのページが書けるようになった: 写っているものはもう書いたものとして扱う (書き出す印と更新時刻)。
                        // 穴の 0 のページは書けないままに (書いたときにブロックをとる: fault_page)
                        if let Some((ino, off)) = &file
                            && let foff = off + (va - s)
                            && let Some(c) = shared_file().get_mut(&file_key(ino, foff))
                        {
                            if c.hole {
                                new = make_pte(pte_pa(*pte), ro(prot), false) | *pte & PTE_KIND;
                            } else if !c.dirty {
                                c.wrote(&file_key(ino, foff));
                                let _ = ino.page_written(foff, true);
                            }
                        }
                        if new != *pte {
                            if exec {
                                sync_icache(page_of(*pte) as usize, PGSIZE);
                            }
                            *pte = new;
                            if n < GATHER {
                                vas[n] = va;
                            }
                            n += 1;
                        }
                    }
                    va += PGSIZE;
                }
            }
            r.at = va.min(e);
            // 書けなくした無名のところに、ページがまだ 1 つもなければ、約束を返す (Linux は anon_vma がまだないもの)
            if r.at == e && prot & PROT_WRITE == 0 && acct && !any {
                self.each_entry(s, e, |_, _| any = true);
                if !any
                    && let Some(v) = self.vmas.get_mut(&s)
                    && v.end == e
                {
                    v.acct = false;
                    self.charge(-(((e - s) / PGSIZE) as isize));
                }
            }
        }
        if n > GATHER {
            flush_all_in(self.root_pa());
        } else {
            flush_pages_in(self.root_pa(), &vas[..n]);
        }
        if n != 0 {
            self.quiesce();
        }
        r.at < r.end
    }

    /// resync が終わった
    pub fn resynced(&self) {
        self.uneven.fetch_sub(1, Ordering::SeqCst);
        crate::proc::wakeup(&raw const self.uneven as usize);
    }

    /// ほかのスレッドの mprotect のとちゅうでも、写しているファイルを切っているとちゅう (cuts.rs) でもなくなるまで待つ (PTE をそのまま
    /// 写す・動かす前に)
    pub fn settled(&self) -> Result<(), i64> {
        crate::cell::may_sleep("may wait for the address space");
        loop {
            self.undisturbed()?;
            if self.uneven.load(Ordering::SeqCst) != 0 {
                crate::proc::sleep_killable(&raw const self.uneven as usize)?;
            } else if crate::cuts::meet(true, true, |id, _, _| self.maps(id)) {
                crate::cuts::wait()?;
            } else {
                return Ok(());
            }
        }
    }

    /// 長い変えかた (alone) をしているほかのスレッドがいれば、その pid
    pub fn alone_by(&self) -> Option<u32> {
        let who = self.alone.load(Ordering::SeqCst);
        (who != 0 && crate::proc::try_current().is_none_or(|p| p.pid != who)).then_some(who)
    }

    /// ほかのスレッドの長い変えかたが終わるまで待つ (領域を変える前と、触ったところにページを置く前に。Linux の mmap_lock)
    pub fn undisturbed(&self) -> Result<(), i64> {
        crate::cell::may_sleep("may wait for the address space");
        while self.alone_by().is_some() {
            crate::proc::sleep_killable(&raw const self.uneven as usize)?;
        }
        Ok(())
    }

    /// 長い変えかたを始める (settled のあと、眠らずに): 落とすまで、ほかのスレッドのフォルトと、領域を変えるシステムコールは待ち、
    /// ロックなしの道は入らない。だから、とちゅうでゆずってよい (outside、breathe)
    fn alone(&mut self) -> Alone {
        let _m = self.mutating();
        self.dropped = Vec::new();
        self.alone.store_mb(crate::proc::try_current().map_or(0, |p| p.pid));
        Alone { pt: self, _m }
    }

    /// alone のあいだに、大きなロックを放して f (この表の PTE を変えてよい)。ロックを持ってこの表にさわる人 (回収、切りつめ、/proc) は、
    /// f が終わるのを待つ (quiesce)
    fn outside<R>(&self, f: impl FnOnce() -> R) -> R {
        self.read_enter();
        crate::smp::unlocked(|| {
            let r = f();
            // ロックを取りなおす前に: 持っている人が、これを待っているかもしれない
            self.fast_leave();
            r
        })
    }

    /// alone のあいだにゆずる。写しているファイルをだれかが切っているとちゅうなら、終わるまで待つ (もう見おわったところへ、ページを
    /// 動かさないように)。殺されたら Err
    fn breathe(&self) -> Result<(), i64> {
        crate::proc::give_way();
        while crate::cuts::meet(true, true, |id, _, _| self.maps(id)) {
            if let Err(e) = crate::cuts::wait() {
                crate::cuts::meet(false, true, |id, _, _| self.maps(id));
                return Err(e);
            }
        }
        if crate::proc::try_current().is_some_and(|p| p.killed) { Err(-4) } else { Ok(()) }
    }

    /// 領域の終わり (brk で伸ばす)。start から始まる領域を end まで伸ばすか縮める
    pub fn resize(&mut self, start: usize, old_end: usize, new_end: usize) -> Option<()> {
        let _m = self.mutating();
        self.shape += 1;
        if new_end > old_end {
            // 伸ばす先に別の領域があればだめ
            let pages = (new_end - old_end) / PGSIZE;
            if self.vmas.range(old_end..new_end).next().is_some() || !self.has_room(0) || !self.commit_ok(pages) {
                return None;
            }
            match self.vmas.get_mut(&start) {
                Some(v) if v.end == old_end => {
                    v.end = new_end;
                    if v.acct {
                        self.charge(pages as isize);
                    }
                }
                _ => {
                    self.vmas.insert(old_end, Vma { _seen: Counted(None), end: new_end, prot: PROT_RW, shared: false, back: Backing::Anon, name: None, file: None, wipe: false, droppable: false, dontcopy: false, locked: false, onfault: false, sealed: false, nowrite: false, acct: true, noreserve: false, shmem: false, huge: 0, ra: 0, fix: None, guard: None, special: Special::No });
                    self.charge(pages as isize);
                }
            }
        } else if new_end < old_end {
            self.unmap(new_end, old_end);
        }
        Some(())
    }

    /// start から始まる領域に名前 (写したファイルのところ) をつける
    pub fn set_name(&mut self, start: usize, name: alloc::rc::Rc<Spot>) {
        let _m = self.mutating();
        // 長い名前は、同じファイルを写したものと分けあう
        let same = || self.vmas.values().filter_map(|v| v.name.as_ref()).find(|n| n.same(&name)).cloned();
        let name = if name.text().len() > crate::home::LONG { same().unwrap_or(name) } else { name };
        if let Some(v) = self.vmas.get_mut(&start) {
            v.name = Some(name);
        }
    }

    /// 番地 from からの n この領域の、写したものの名前 (と、写しが持っている開いたもの Vma::file) が古ければ r.0 を true に、apply なら直す
    /// (file::settle と同じ)。つづきがあれば、そのはじめの番地
    pub fn settle(&mut self, from: usize, n: usize, apply: bool, r: &mut (bool, bool)) -> Option<usize> {
        let _m = self.mutating();
        // 続きの領域は、直した名前も分けあう
        let mut last: Option<alloc::rc::Rc<Spot>> = None;
        let mut rest = self.vmas.range_mut(from..);
        for (_, v) in rest.by_ref().take(n) {
            if let Some(name) = v.name.as_mut().filter(|n| n.stale()) {
                r.0 = true;
                if apply {
                    let new = name.now().into_owned();
                    *name = last.take().filter(|l| l.same(&new)).unwrap_or_else(|| new.into());
                    last = Some(name.clone());
                }
            }
            if let Some(f) = &v.file {
                crate::file::settle(f, apply, r);
            }
        }
        rest.next().map(|(&at, _)| at)
    }

    /// start から始まる、まだふれていないファイルの領域に、再配置 (Vma::fix) をつける
    pub fn set_fix(&mut self, start: usize, fix: crate::reloc::Fix) {
        let _m = self.mutating();
        if let Some(v) = self.vmas.get_mut(&start) {
            v.fix = Some(fix);
        }
    }

    /// start から始まる領域に、写したときの開いたもの (Vma::file) を持たせる
    pub fn set_file(&mut self, start: usize, file: crate::file::FileRef) {
        let _m = self.mutating();
        if let Some(v) = self.vmas.get_mut(&start) {
            v.file = Some(file);
        }
    }

    /// back の領域を置く前に: ファイルなら、写している印を (mappers.rs)
    // [lockless]
    fn map_file(&self, back: &Backing) {
        if let Backing::File { ino, .. } = back {
            self.files.add(ino.id());
        }
    }

    /// va のある領域の (名前, ファイルの中の場所)
    pub fn name_at(&self, va: usize) -> Option<(alloc::rc::Rc<Spot>, usize)> {
        let (s, v) = self.find(va)?;
        let off = match &v.back {
            Backing::File { off, .. } => *off,
            _ => 0,
        };
        Some((v.name.clone()?, off + (va - s)))
    }

    fn note(&mut self, op: u8, start: usize, end: usize, prot: u8) {
        if self.hist.len() >= HIST {
            self.hist.pop_front();
        }
        self.hist.push_back((op, start, end, prot));
    }

    /// va のページにかかわった最近の map / protect / unmap (古い順。落ちたときの知らせ)
    pub fn hist_text(&self, va: usize) -> alloc::vec::Vec<alloc::string::String> {
        let page = pg_down(va);
        let n = self.hist.len();
        self.hist
            .iter()
            .enumerate()
            .filter(|(_, (_, s, e, _))| *s <= page && page < *e)
            .map(|(i, &(op, s, e, prot))| {
                let p = |b: u8, c: char| if prot & b != 0 { c } else { '-' };
                let what = match op {
                    b'm' => "map",
                    b'p' => "protect",
                    _ => "unmap",
                };
                let pr = if op == b'u' { alloc::string::String::new() } else { alloc::format!(" {}{}{}", p(PROT_READ, 'r'), p(PROT_WRITE, 'w'), p(PROT_EXEC, 'x')) };
                alloc::format!("-{} {} [{:#x}-{:#x}){}", n - i, what, s, e, pr)
            })
            .collect()
    }

    /// va がどの領域か (落ちたときの知らせ): 中なら「[始め-終わり) 権限 名前」、外なら上と下の近い領域からの距離
    pub fn region_text(&self, va: usize) -> alloc::string::String {
        let desc = |s: usize, v: &Vma| {
            let p = |b: u8, c: char| if v.prot & b != 0 { c } else { '-' };
            alloc::format!(
                "[{:#x}-{:#x}) {}{}{}{} {}",
                s,
                v.end,
                p(PROT_READ, 'r'),
                p(PROT_WRITE, 'w'),
                p(PROT_EXEC, 'x'),
                if v.shared { 's' } else { 'p' },
                v.name.as_deref().map_or("(anon)".into(), |n| n.name())
            )
        };
        if let Some((s, v)) = self.find(va) {
            let guard = if v.prot & (PROT_READ | PROT_WRITE | PROT_EXEC) == 0 { " (PROT_NONE: stack guard?)" } else { "" };
            return alloc::format!("inside {}{}", desc(s, v), guard);
        }
        let below = self.vmas.range(..=va).next_back().map(|(&s, v)| alloc::format!("{:#x} above the end of {}", va - v.end, desc(s, v)));
        let above = self.vmas.range(va..).next().map(|(&s, v)| alloc::format!("{:#x} below {}", s - va, desc(s, v)));
        match (below, above) {
            (Some(b), Some(a)) => alloc::format!("unmapped: {}; {}", b, a),
            (Some(x), None) | (None, Some(x)) => alloc::format!("unmapped: {}", x),
            (None, None) => "unmapped".into(),
        }
    }

    /// 領域を頭の番地の順に (頭と領域)
    pub fn vmas_iter(&self) -> impl Iterator<Item = (usize, &Vma)> {
        self.vmas.iter().map(|(&s, v)| (s, v))
    }

    /// perf の MMAP の記録のための領域 (at があればそれを含むものだけ)
    pub fn map_recs(&self, n: MapNames, at: Option<usize>) -> alloc::vec::Vec<MapRec> {
        let mut out = alloc::vec::Vec::new();
        for (&s, v) in self.vmas.iter() {
            if at.is_some_and(|a| a < s || a >= v.end) {
                continue;
            }
            let (pgoff, dev, ino, file) = match &v.back {
                Backing::File { off, ino, .. } => (*off as u64, crate::vfs::fs_dev(ino.id().0), ino.meta().ino, Some(ino.clone())),
                Backing::Pages { off, .. } => (*off as u64, (0, 0), 0, None),
                Backing::Anon => (s as u64, (0, 0), 0, None),
            };
            let name = match v.name.as_deref() {
                Some(f) => alloc::format!("/{}", f.name()),
                None if s < n.brk && v.end > n.start_brk => "[heap]".into(),
                None if s <= n.start_stack && v.end >= n.start_stack && n.start_stack != 0 => "[stack]".into(),
                None if s == n.vdso && n.vdso != 0 => "[vdso]".into(),
                None if s == n.vvar && n.vvar != 0 => "[vvar]".into(),
                None => "//anon".into(),
            };
            out.push(MapRec { start: s, end: v.end, prot: v.prot, shared: v.shared, pgoff, name, dev, ino, file });
        }
        out
    }

    /// /proc/PID/maps の 1 行 (Linux の show_map_vma と同じ形): パスは / から (中では先頭の / なしで持っている。VLC などは自分の
    /// 行の最初の / から先を自分のディレクトリと見る)。ファイルを写した領域は major:minor と inode の番号、名前の前は
    /// 73 けた目までそろえる。名前のない領域は n の [heap] (brk の範囲にかかるもの)、[stack] (はじめのスタックの番地を
    /// ふくむもの)、[vdso]
    pub fn map_line(&self, s: usize, v: &Vma, n: MapNames) -> alloc::string::String {
        let (off, dev, ino) = match &v.back {
            Backing::File { off, ino, .. } => (*off, crate::vfs::fs_dev(ino.id().0), ino.meta().ino),
            _ => (0, (0, 0), 0),
        };
        let r = if v.prot & PROT_READ != 0 { 'r' } else { '-' };
        let w = if v.prot & PROT_WRITE != 0 { 'w' } else { '-' };
        let x = if v.prot & PROT_EXEC != 0 { 'x' } else { '-' };
        let p = if v.shared { 's' } else { 'p' };
        let name = match v.name.as_deref() {
            Some(f) => crate::vfs::seen(&f.here()),
            None if s < n.brk && v.end > n.start_brk => "[heap]".into(),
            None if s <= n.start_stack && v.end >= n.start_stack && n.start_stack != 0 => "[stack]".into(),
            None if s == n.vdso && n.vdso != 0 => "[vdso]".into(),
            None if s == n.vvar && n.vvar != 0 => "[vvar]".into(),
            None => alloc::string::String::new(),
        };
        let mut l = alloc::format!("{:08x}-{:08x} {}{}{}{} {:08x} {:02x}:{:02x} {} ", s, v.end, r, w, x, p, off, dev.0, dev.1, ino);
        if !name.is_empty() {
            while l.len() < 72 {
                l.push(' ');
            }
            l.push(' ');
            l.push_str(&name);
        }
        l
    }

    /// /proc/PID/mem (Linux の access_remote_vm。FOLL_FORCE なし: 手本の Linux の PROC_MEM_NO_FORCE と同じ): 領域の許しの
    /// とおり、読めるところだけ読み、書けるところだけ書く。止まったところまでのバイト数
    pub fn read_remote(&mut self, mut va: usize, buf: &mut [u8]) -> usize {
        let mut done = 0;
        while done < buf.len() {
            if !self.find(va).is_some_and(|(_, v)| v.prot & PROT_READ != 0) {
                break;
            }
            let n = (PGSIZE - (va & (PGSIZE - 1))).min(buf.len() - done);
            let got = self.with_page(va, false, |pa| unsafe { core::ptr::copy_nonoverlapping(p2v(pa) as *const u8, buf[done..].as_mut_ptr(), n) });
            if got.is_none() {
                break;
            }
            done += n;
            va += n;
        }
        done
    }

    pub fn write_remote(&mut self, mut va: usize, buf: &[u8]) -> usize {
        let mut done = 0;
        while done < buf.len() {
            if !self.find(va).is_some_and(|(_, v)| v.prot & PROT_WRITE != 0) {
                break;
            }
            let n = (PGSIZE - (va & (PGSIZE - 1))).min(buf.len() - done);
            let put = self.with_page(va, true, |pa| unsafe {
                core::ptr::copy_nonoverlapping(buf[done..].as_ptr(), p2v(pa) as *mut u8, n);
                sync_icache(p2v(pa), n);
            });
            if put.is_none() {
                break;
            }
            done += n;
            va += n;
        }
        done
    }

    /// ptrace の POKETEXT / POKEDATA (Linux の FOLL_FORCE): 書けない写し (コード) にも、MAP_PRIVATE ならそのページを
    /// 写しなおして書く (ブレークポイント)。共有で書けない領域には書かない。書けたバイト数
    pub fn poke_remote(&mut self, mut va: usize, buf: &[u8]) -> usize {
        let mut done = 0;
        while done < buf.len() {
            let Some(force) = self.find(va).and_then(|(_, v)| if v.prot & PROT_WRITE != 0 { Some(false) } else if !v.shared { Some(true) } else { None }) else { break };
            let Some(pa) = self.user_pa(va, true, force) else { break };
            let n = (PGSIZE - (va & (PGSIZE - 1))).min(buf.len() - done);
            unsafe {
                core::ptr::copy_nonoverlapping(buf[done..].as_ptr(), p2v(pa) as *mut u8, n);
                sync_icache(p2v(pa), n);
            }
            done += n;
            va += n;
        }
        done
    }

    /// /proc/PID/pagemap の 1 ページの 8 バイト (Linux の pte_to_pagemap_entry): 63 present、62 swapped、61 file (ページ
    /// キャッシュのページか共有メモリ)、58 guard (見張りのところ)、56 exclusive (写しているのが 1 つだけ)、PFN は show_pfn のときだけ (CAP_SYS_ADMIN)
    pub fn pagemap_entry(&self, va: usize, show_pfn: bool) -> u64 {
        let Some((s, v)) = self.find(va) else { return 0 };
        if matches!(v.back, Backing::Pages { .. }) {
            return 0;
        }
        let mut out = 0u64;
        let va = va & !(PGSIZE - 1);
        if v.guarded(va) {
            return 1 << 58;
        }
        self.each_entry(va, va + PGSIZE, |_, pte| {
            let e = unsafe { *pte };
            if is_swap(e) {
                out = 1 << 62;
                return;
            }
            let (file, mapcount, _) = page_use(v, s, va, e);
            out = 1 << 63;
            if v.file_page(file, e) {
                out |= 1 << 61;
            }
            if mapcount + self.huge_others()(va) == 1 {
                out |= 1 << 56;
            }
            if show_pfn {
                out |= (pte_pa(e) >> 12) & ((1 << 55) - 1);
            }
        });
        out
    }

    /// [start, end) に領域があるか
    pub fn has_area(&self, start: usize, end: usize) -> bool {
        start < end && (self.find(start).is_some() || self.vmas.range(start..end).next().is_some())
    }

    /// [start, end) のページの様子を、下から順に f(はじめ, 終わり, 様子) へ (PAGEMAP_SCAN)。様子は Linux の PAGE_IS_* (PAGE_FILE
    /// ほか。ないページは 0)。領域でないところと、装置のページの領域は飛ばす。f が false を返せば止める
    pub fn scan_pages(&self, start: usize, end: usize, mut f: impl FnMut(usize, usize, u64) -> bool) {
        // 1 度にたどる広さ (止めたあとも、残りの PTE をたどってしまうので)
        const STEP: usize = 32 << 20;
        let hole = |f: &mut dyn FnMut(usize, usize, u64) -> bool, v: &Vma, s, e| v.holes(s, e, &mut |a, b, g| f(a, b, if g { PAGE_SWAPPED | PAGE_GUARD } else { 0 }));
        let first = self.find(start).map_or(start, |(s, _)| s);
        for (&s, v) in self.vmas.range(first..end) {
            if matches!(v.back, Backing::Pages { .. }) {
                continue;
            }
            let (mut at, stop) = (s.max(start), v.end.min(end));
            while at < stop {
                let to = (at + STEP).min(stop);
                let mut go = true;
                // 大きなページで写しているか (いまの 2 MiB の窓が)
                let mut huge = (usize::MAX, 0);
                self.each_entry(at, to, |va, pte| {
                    if huge.0 != va / L3_SPAN {
                        huge = (va / L3_SPAN, if huge::any() && self.huge_slot(va).is_some() { PAGE_HUGE } else { 0 });
                    }
                    if !go || at < va && !hole(&mut f, v, at, va) {
                        go = false;
                        return;
                    }
                    let e = unsafe { *pte };
                    let cat = match is_swap(e) {
                        true => PAGE_SWAPPED,
                        false => PAGE_PRESENT | huge.1 | if v.file_page(page_use(v, s, va, e).0, e) { PAGE_FILE } else { 0 },
                    };
                    go = f(va, va + PGSIZE, cat);
                    at = va + PGSIZE;
                });
                if !go || at < to && !hole(&mut f, v, at, to) {
                    return;
                }
                at = to;
            }
        }
    }

    /// ファイルを写した領域の (はじめ, 終わり) (/proc/PID/map_files の中)
    pub fn file_maps(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.vmas.iter().filter(|(_, v)| matches!(v.back, Backing::File { .. })).map(|(&s, v)| (s, v.end))
    }

    /// ちょうど s から e の、ファイルを写した領域 (map_files の 1 つ): (読める, 書ける (共有で書ける), いまのプロセスの文字でのパス,
    /// inode)。領域は番地で引く (1 つ見るたびにみなを並べると、写したものの数の 2 乗かかる)
    pub fn file_map(&self, s: usize, e: usize) -> Option<(bool, bool, alloc::string::String, InodeRef)> {
        let v = self.vmas.get(&s).filter(|v| v.end == e)?;
        let Backing::File { ino, .. } = &v.back else { return None };
        let path = match v.file.as_ref().and_then(|f| f.try_borrow().ok()?.node().map(|(_, s)| s.here().into_owned())) {
            Some(p) => p,
            None => v.name.as_ref()?.here().into_owned(),
        };
        Some((v.prot & PROT_READ != 0, v.shared && v.prot & PROT_WRITE != 0, path, ino.clone()))
    }

    /// mremap で動かす (Linux の move_vma と move_page_tables): [old, old + old_len) (1 つの領域の中) を dst へ。dst からの
    /// new_len バイトの領域は古いものの写し (写したファイルと位置、開いたもの、名前、許し、共有か、mlock) で、もうあるページ
    /// (書いたもの、スワップへ出したもの) は PTE ごと移す。伸びたところとまだ触れていないところは、触れたときに作る。
    /// dst には何もないこと (呼ぶほうが外しておく)。古い領域は空になって残る: 外すのは呼ぶほう。keep (MREMAP_DONTUNMAP)
    /// なら残すので、mlock は外す。old_len が 0 なら、old からの共有の写しをもう 1 つ (ページはどちらからも見える)。
    /// ページ表のメモリか約束 (commit.rs) が足りなければ None (何も変えない)。長ければゆずる: そのあいだ、ほかのスレッドは待つ (alone)
    pub fn move_area(&mut self, old: usize, old_len: usize, dst: usize, new_len: usize, keep: bool) -> Option<()> {
        let _a = self.alone();
        let (start, v) = self.find(old)?;
        let mut new = v.clone();
        new.end = dst + new_len;
        // 見張りもページといっしょに移る (写しをもう 1 つ作るだけなら移らない)
        if let Some(g) = &mut new.guard {
            **g = g.moved(old, old + old_len, dst);
        }
        match &mut new.back {
            Backing::File { off, fend, .. } => {
                *off += old - start;
                if *fend != usize::MAX {
                    *fend = fend.saturating_sub(old).saturating_add(dst);
                }
            }
            Backing::Pages { off, .. } => *off += old - start,
            Backing::Anon => {}
        }
        let dup = old_len == 0;
        let span = if dup { new_len.min(v.end - old) } else { old_len };
        // 古いところの分は、外すときに返る
        let pages = new_len / PGSIZE;
        if new.acct && !self.commit_ok(if keep || dup { pages } else { pages - old_len / PGSIZE }) {
            return None;
        }
        // 2 MiB の中の位置が同じなら、まん中はテーブルごと動かせる (Linux の move_normal_pmd)
        let end = old + span;
        let (a, b) = if dup || (old ^ dst) % L3_SPAN != 0 { (end, end) } else { (old.next_multiple_of(L3_SPAN).min(end), end & !(L3_SPAN - 1)) };
        let whole = a..b.max(a);
        // 写しをもう 1 つ (dup) は、共有のファイルだけ: 触ったときに写す (Linux も、長さ 0 はページを動かさない)
        let parts = if dup { [(end, end); 2] } else { [(old, whole.start), (whole.end, end)] };
        // 途中で足りなくならないように、行き先の表を先に
        let mut room = true;
        for (from, to) in parts {
            self.by_tables(from, to, |s, e, _| {
                room = room && [s, e - PGSIZE].iter().all(|va| self.walk(dst + (va - old), true).is_some());
                room
            });
        }
        let mut va = whole.start;
        while room && self.next_table(&mut va, whole.end).is_some() {
            room = self.walk_to(dst + (va - old), 2, true).is_some();
            va += L3_SPAN;
        }
        if !room {
            return None;
        }
        // 行き先の領域は、動かす前に置く: 回収や切りつめは、領域からページをさがす。ほかの人が触るのは、動かしおわってから (moving)
        self.moving = (dst, new.end);
        self.note(b'm', dst, new.end, new.prot);
        self.last_end = new.end;
        let acct = new.acct;
        self.vmas.insert(dst, new);
        self.shape += 1;
        if acct {
            self.charge(pages as isize);
        }
        let shape = self.shape;
        let within = |s: usize, e: usize| self.find(s).is_some_and(|(_, v)| v.end >= e);
        // (行き先にあるテーブルは空: 古いところへ)
        let mut va = whole.start;
        let mut moved = false;
        while self.next_table(&mut va, whole.end).is_some() {
            if let (Some(x), Some(y)) = (self.walk_to(va, 2, false), self.walk_to(dst + (va - old), 2, false)) {
                // SAFETY: どちらもこの表の L2 の項目で、mutating のあいだ、ほかはだれも変えない
                unsafe { core::ptr::swap(x, y) };
                moved = true;
            }
            va += L3_SPAN;
        }
        if moved {
            flush_all_in(self.root_pa());
        }
        for (from, to) in parts {
            self.by_tables(from, to, |s, e, from| {
                // ゆずっているあいだに、ほかのスレッド (領域を変えるとちゅうで眠っていた) がそこを外していれば、動かさない
                if self.shape != shape && !(within(s, e) && within(dst + (s - old), dst + (e - old))) {
                    return true;
                }
                for va in (s..e).step_by(PGSIZE) {
                    // SAFETY: from は [s, e) の L3 のテーブル。行き先のテーブルは、上で作った
                    let pte = unsafe { from.add(index(va, 3)) };
                    let e = unsafe { *pte };
                    if (has_page(e) || is_swap(e))
                        && let Some(to) = self.walk(dst + (va - old), false)
                    {
                        // ほかの CPU がアクセスフラグを立てるかもしれないので、1 度に取る。ページの数 (rss) は変わらない
                        unsafe { *to = AtomicU64::from_ptr(pte).swap(0, Ordering::SeqCst) };
                    }
                }
                true
            });
        }
        pte_new();
        self.moving = (0, 0);
        if keep && let Some(v) = self.vmas.get_mut(&start) {
            (v.locked, v.onfault) = (false, false);
            if let Some(g) = &mut v.guard {
                g.cut(old, old + old_len);
            }
        }
        Some(())
    }

    /// alone のあいだに、[from, to) の L3 のテーブルごとに f(はじめ, 終わり, テーブル) を、false までくりかえす。多ければ、大きなロックを
    /// 放して LOOSE_STEP こずつ、あいだでゆずる。変えたところの TLB は、ここで消す
    fn by_tables(&self, from: usize, to: usize, mut f: impl FnMut(usize, usize, *mut u64) -> bool) {
        let (mut va, mut go) = (from, true);
        let far = to.saturating_sub(from) > LOOSE_STEP * L3_SPAN;
        while go && va < to {
            let mut some = || {
                for _ in 0..LOOSE_STEP {
                    let Some(t) = self.next_table(&mut va, to) else { return };
                    let e = to.min((va & !(L3_SPAN - 1)) + L3_SPAN);
                    let t = if huge::any() { self.small(va) } else { t };
                    go = f(va, e, t);
                    va = e;
                    if !go {
                        return;
                    }
                }
            };
            if far { self.outside(some) } else { some() }
            flush_all_in(self.root_pa());
            self.quiesce();
            if far && va < to {
                // 殺されても、とちゅうではやめない: 動かしたものと、まだのものが分かれたままになる
                _ = self.breathe();
            }
        }
    }

    /// [va, end) にかかるはじめの領域の (かかるはじめ, 終わり) (mremap でいくつもの領域を動かすとき)
    pub fn next_area(&self, va: usize, end: usize) -> Option<(usize, usize)> {
        self.vmas_in(va, end).next().map(|(&s, v)| (s.max(va), v.end.min(end)))
    }

    /// start から始まる領域の終わりを new_end まで伸ばす (その先が空いているときだけ。mremap)
    pub fn extend(&mut self, start: usize, new_end: usize) -> Option<()> {
        let _m = self.mutating();
        let old_end = self.vmas.get(&start)?.end;
        if new_end <= old_end || new_end > MAXVA || self.vmas.range(old_end..new_end).next().is_some() {
            return None;
        }
        let pages = (new_end - old_end) / PGSIZE;
        let acct = self.vmas.get(&start)?.acct;
        if acct && !self.commit_ok(pages) {
            return None;
        }
        self.vmas.get_mut(&start)?.end = new_end;
        self.shape += 1;
        if acct {
            self.charge(pages as isize);
        }
        Some(())
    }

    /// 次に mmap に渡せる、hint 以上で len のすき間。上の端 (MAXVA) までになければ、aslr::MMAP からさがしなおす
    /// (mmap と munmap をくりかえすプログラムが、外したところを使えないまま上の端に着いて ENOMEM にならないように。
    /// Linux はいつも空いているところからさがす)。どこにもなければ MAXVA より先 (map が断る)。MAP_32BIT は low_area
    // [lockless]
    pub fn free_area(&self, hint: usize, len: usize) -> usize {
        let va = self.gap_from(hint, len);
        if va.checked_add(len).is_some_and(|e| e <= MAXVA) || hint <= crate::aslr::MMAP {
            return va;
        }
        self.gap_from(crate::aslr::MMAP, len)
    }

    /// free_area の、無名の領域のもの: 大きなページを置けるように、2 MiB の倍数なら境目にそろえる (そろえる場所がなければ、ふつうに)
    // [lockless]
    pub fn free_area_anon(&self, hint: usize, len: usize) -> usize {
        if huge::wants_aligned(len) {
            let va = self.free_area(hint, len + huge::HUGE).next_multiple_of(huge::HUGE);
            if va.checked_add(len).is_some_and(|e| e <= MAXVA) {
                return va;
            }
        }
        self.free_area(hint, len)
    }

    /// MAP_32BIT の mmap に渡せる、下から 1 GiB と 2 GiB のあいだの len のすき間 (Linux の find_start_end)。なければ None
    pub fn low_area(&self, len: usize) -> Option<usize> {
        let va = self.gap_from(LOW_AREA.0, len);
        va.checked_add(len).is_some_and(|e| e <= LOW_AREA.1).then_some(va)
    }

    /// [start, end) に領域がかかっているか
    // [lockless]
    pub fn overlaps(&self, start: usize, end: usize) -> bool {
        self.vmas.range(..end).next_back().is_some_and(|(_, v)| v.end > start)
    }

    /// hint 以上で len の、はじめのすき間
    // [lockless]
    fn gap_from(&self, hint: usize, len: usize) -> usize {
        let mut va = hint;
        // hint より前の領域は、hint にかかりうる最後の 1 つ (領域は重ならない) から見ればよい
        let from = self.vmas.range(..=hint).next_back().map_or(hint, |(&s, _)| s);
        for (&s, v) in self.vmas.range(from..) {
            if v.end <= va {
                continue;
            }
            if s >= va + len {
                break;
            }
            va = pg_up(v.end);
        }
        va
    }

    // ---- ページフォールト ----

    /// va がスワップへ追い出したページで、ディスクから読むなら、そのスロット
    fn fault_swaps(&mut self, va: usize) -> Option<Slot> {
        let e = self.walk(pg_down(va), false).map(|p| unsafe { *p }).filter(|&e| is_swap(e))?;
        Some(slot_of(e)).filter(|&s| swap::find(s).is_none())
    }

    /// va のフォルトがディスクから読むなら、先に、眠って待って読んでおく (大きなロックを放して。Linux の filemap_fault が mmap_lock を
    /// 放して待ち、やりなおすのと同じ)。フォルトの中はページ表を変えている途中なので眠れず、読みおわるまで大きなロックを持ったまま
    /// になる: USB メモリの 1 回の読みが 200 ms かかって、そのあいだどの CPU もカーネルに入れず、音が途切れた。
    /// 読めなくても、書かれてやりなおしになっても (読んだものはキャッシュに入っているので、たいてい次で終わる)、あとは
    /// フォルトが自分で読む。スワップへ追い出したページも同じに (フォルトは、置き場のものを写すだけになる)。読んだら major。返すのは、読んだファイルのページ
    fn read_first(&mut self, va: usize, write: bool, major: &mut bool) -> Option<Held> {
        if let Some(slot) = self.fault_swaps(va) {
            *major = true;
            swap::load(slot);
            return None;
        }
        let mut page = None;
        for _ in 0..16 {
            let Some((ino, foff, ra)) = self.fault_reads(va) else { break };
            *major = true;
            match crate::proc::io_sleepable(|| ino.page_frame(foff, false, &ra)) {
                // 眠っているあいだに inode のブロックが捨てられていないかも、もう 1 度見る
                Ok(Some(p)) => page = Some(Held(p)),
                Err(e) if e == -crate::vfs::ERETRY => {}
                Err(e) if e == -crate::vfs::ENODEV => {
                    ino.ready(crate::vfs::Soon::Read(foff, ra));
                    break;
                }
                _ => break,
            }
        }
        // 穴に書くなら、ブロックをとる (page_frame の alloc) のに読むものも
        if write && let Some((ino, foff)) = self.fault_fills(va) {
            ino.ready(crate::vfs::Soon::Write(Some(foff), PGSIZE));
        }
        page
    }

    /// va に書くフォルトが、MAP_SHARED のファイルの穴を埋めるかもしれないなら、その inode と位置
    fn fault_fills(&mut self, va: usize) -> Option<(InodeRef, usize)> {
        let page_va = pg_down(va);
        let (start, v) = self.find(va)?;
        let Backing::File { ino, off, .. } = &v.back else { return None };
        let foff = off + (page_va - start);
        (v.shared && !v.shmem && ino.page_cacheable() && shared_file().get(&file_key(ino, foff)).is_none_or(|c| c.hole)).then(|| (ino.clone(), foff))
    }

    /// va が、まだ写していないファイルのページで、キャッシュにもない (フォルトがディスクから読む) なら、その inode と位置
    fn fault_reads(&mut self, va: usize) -> Option<(InodeRef, usize, FaultRa)> {
        let page_va = pg_down(va);
        if self.walk(page_va, false).is_some_and(|p| unsafe { *p } != 0) {
            return None;
        }
        let (start, v) = self.find(va)?;
        let Backing::File { ino, off, .. } = &v.back else { return None };
        let (foff, ra) = (off + (page_va - start), v.fault_ra(start, *off));
        if !ino.page_cacheable() || foff % PGSIZE != 0 || PRIV.lock().pages.contains_key(&file_key(ino, foff)) {
            return None;
        }
        match crate::proc::noio(|| ino.page_frame(foff, false, &FaultRa::NONE)) {
            Ok(Some(p)) => {
                kalloc::put(p);
                None
            }
            Ok(None) => None,
            // ページで持たないもの (ブロックが 1 ページより小さい ext4)
            Err(e) if e == -crate::vfs::ENODEV && shared_file().contains_key(&file_key(ino, foff)) => None,
            Err(_) => Some((ino.clone(), foff, ra)),
        }
    }

    /// ユーザーが va で write / exec しようとして止まった。ext4 のファイルのページがキャッシュになければ、眠って読む (fault_page_awake):
    /// 呼ぶのは、借りも、変わるものへの参照も持っていないところ (フォルト、populate)
    pub fn fault(&mut self, va: usize, write: bool, exec: bool) -> Result<(), FaultErr> {
        self.fault_as(va, write, exec, true)
    }

    fn fault_as(&mut self, va: usize, write: bool, exec: bool, wait: bool) -> Result<(), FaultErr> {
        crate::debug::trace_fault(va, write);
        let (_, v) = self.find(va).ok_or(FaultErr::NoMap)?;
        let ok = if write {
            v.prot & PROT_WRITE != 0
        } else if exec {
            v.prot & PROT_EXEC != 0
        } else {
            v.prot & (PROT_READ | PROT_WRITE | PROT_EXEC) != 0
        };
        if !ok {
            return Err(FaultErr::Access);
        }
        self.fault_page(va, write, false, wait)
    }

    /// ファイルを読むフォルトで page_va を写したあと: まど (around) の、まだ何もない PTE に、キャッシュにあるページを
    /// 書きこみ禁止で (Linux の do_fault_around。ファイルの終わりより先は写さない)。大きなロックを持って (mutating の中)
    /// ver は、読むのに眠るファイルなら、外で読んだ版 (ここでは眠らない)
    fn map_around(&mut self, start: usize, back: &Backing, prot: u8, page_va: usize, pte: *mut u64, ver: Option<(u64, u64)>) {
        let _p = crate::debug::span("vm:around");
        let Backing::File { ino, off, fend, .. } = back else { return };
        let Some((_, v)) = self.find(page_va).filter(|(_, v)| v.guard.is_none()) else { return };
        let (lo, hi) = around(start, v.end, *fend, page_va);
        let ver = ver.unwrap_or_else(|| file_ver(ino));
        let size = pg_up(ver.1 as usize);
        let mut n = 0;
        for va in (lo..hi).step_by(PGSIZE) {
            let foff = off + (va - start);
            if foff >= size {
                break;
            }
            // 同じ PTE の表の中 (まどは表をまたがない)
            let p = unsafe { pte.offset((va as isize - page_va as isize) / PGSIZE as isize) };
            // 再配置のあるページ (Vma::fix) は、キャッシュの 1 枚をそのまま見せない
            if va == page_va || unsafe { *p } != 0 || v.fix.as_ref().is_some_and(|f| f.has(foff)) {
                continue;
            }
            let Some(page) = file_page_cached(ino, foff, ver, prot & PROT_EXEC != 0) else { continue };
            unsafe { *p = make_pte(v2p(page as usize) as u64, ro(prot), false) | PTE_FILE };
            n += 1;
        }
        if n > 0 {
            self.rss[RSS_FILE].fetch_add(n as isize, Ordering::Relaxed);
            FAULT_KIND[10].0.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// MAP_SHARED のファイルを読むフォルトの fault-around (map_around と同じまど): 写しの表にあるか、ファイルシステムの
    /// キャッシュにあるページだけを、写しの表に入れて (書いたものは書けるように、まだなら書きこみ禁止で)
    fn map_around_shared(&mut self, start: usize, back: &Backing, prot: u8, page_va: usize, pte: *mut u64, ver: Option<(u64, u64)>) {
        let _p = crate::debug::span("vm:around");
        let Backing::File { ino, off, fend, .. } = back else { return };
        let Some((_, v)) = self.find(page_va).filter(|(_, v)| v.guard.is_none()) else { return };
        let (lo, hi) = around(start, v.end, *fend, page_va);
        let size = pg_up(ver.unwrap_or_else(|| file_ver(ino)).1 as usize);
        let exec = prot & PROT_EXEC != 0;
        let mut n = 0;
        for va in (lo..hi).step_by(PGSIZE) {
            let foff = off + (va - start);
            if foff >= size || foff % PGSIZE != 0 {
                break;
            }
            let p = unsafe { pte.offset((va as isize - page_va as isize) / PGSIZE as isize) };
            if va == page_va || unsafe { *p } != 0 {
                continue;
            }
            let key = file_key(ino, foff);
            let page = match shared_file().get(&key) {
                Some(c) => {
                    if exec {
                        sync_icache(c.page as usize, PGSIZE);
                    }
                    kalloc::get(c.page);
                    c.page
                }
                None => {
                    // ファイルのページそのもの (キャッシュにあるときだけ。穴やページで持たないものは、フォルトで)
                    let Ok(Some(page)) = crate::proc::noio(|| ino.page_frame(foff, false, &FaultRa::NONE)) else { continue };
                    if exec {
                        sync_icache(page as usize, PGSIZE);
                    }
                    kalloc::get(page);
                    shared_file().insert(key, Cached { page, dirty: false, hole: false, own: false, ino: ino.clone(), dirtied: 0 });
                    page
                }
            };
            let dirty = shared_file().get(&key).is_some_and(|c| c.dirty);
            unsafe { *p = make_pte(v2p(page as usize) as u64, if dirty { prot } else { ro(prot) }, false) | PTE_FILE };
            n += 1;
        }
        if n > 0 {
            self.rss[RSS_FILE].fetch_add(n as isize, Ordering::Relaxed);
            FAULT_KIND[10].0.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// 共有メモリのフォルトの fault-around: まど (around) のうち、もうあるページだけを (穴のページは作らない)
    fn map_around_shmem(&mut self, start: usize, ino: &InodeRef, off: usize, prot: u8, page_va: usize, pte: *mut u64) {
        let Some((_, v)) = self.find(page_va).filter(|(_, v)| v.guard.is_none()) else { return };
        let (lo, hi) = around(start, v.end, usize::MAX, page_va);
        let size = pg_up(ino.meta().size as usize);
        let mut n = 0;
        for va in (lo..hi).step_by(PGSIZE) {
            let foff = off + (va - start);
            if foff >= size {
                break;
            }
            // 同じ PTE の表の中 (まどは表をまたがない)
            let p = unsafe { pte.offset((va as isize - page_va as isize) / PGSIZE as isize) };
            if va == page_va || unsafe { *p } != 0 {
                continue;
            }
            let Ok(Some(page)) = crate::proc::noio(|| ino.page_frame(foff, false, &FaultRa::NONE)) else { continue };
            if prot & PROT_EXEC != 0 {
                sync_icache(page as usize, PGSIZE);
            }
            unsafe { *p = make_pte(v2p(page as usize) as u64, prot, false) | PTE_SHMEM };
            n += 1;
        }
        if n > 0 {
            self.rss[RSS_SHMEM].fetch_add(n as isize, Ordering::Relaxed);
            FAULT_KIND[10].0.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// va のページを用意する。write なら自分だけのものにして書けるように。
    /// force はカーネルが書く (exec で読み取り専用の領域に読み込む): 権限は変えずに自分だけのものに。wait なら、ディスクを眠って
    /// 待ってよい (fault)
    fn fault_page(&mut self, va: usize, write: bool, force: bool, wait: bool) -> Result<(), FaultErr> {
        // 時間は SAMPLE 回に 1 回だけ時計で測って SAMPLE 倍 (大きなロックの統計と同じ。TCG では時計を読むのが重く、
        // いくつもの CPU が同時に読むと 1 つずつになる: timer の粗い時計)
        let _p = crate::debug::span("vm:fault");
        let timed = crate::smp::draw_here();
        let t0 = if timed { crate::timer::uptime_ns() } else { 0 };
        let mut kind = 0usize;
        let mut sleepy = Sleepy { wait: wait && self.stays(), ..Sleepy::default() };
        let mut r = self.fault_page_awake(va, write, force, &mut kind, &mut sleepy);
        // cgroup の memory.max をこえた: 回収するか、入れものの中のものを OOM で殺して、やりなおす (Linux の try_charge の
        // retry。いまのタスクが殺されたか、殺せるものがなければ Killed)
        let mut tries = 0;
        while let Err(FaultErr::Memcg(over)) = r {
            tries += 1;
            // まずこの表から (ほかの表は mem_oom の回収。そちらはこの表に触らない: いま借りている)
            self.reclaim_own(over);
            let was = core::mem::replace(FAULTING.get(), self.id());
            let ok = tries <= 64 && crate::memcg::oom(over);
            *FAULTING.get() = was;
            if !ok {
                r = Err(FaultErr::Killed);
                break;
            }
            r = self.fault_page_awake(va, write, force, &mut kind, &mut sleepy);
        }
        FAULT_KIND[kind].0.fetch_add(1, Ordering::Relaxed);
        if timed {
            FAULT_KIND[kind].1.fetch_add(crate::timer::uptime_ns().saturating_sub(t0) * crate::smp::SAMPLE, Ordering::Relaxed);
        }
        r
    }

    /// memory.max をこえたフォルトの回収のうち、この表の分 (Linux の try_charge の回収は入れものの LRU 全体から: aios は
    /// 表ごとに)。入れもの over の写していないキャッシュのページを捨て、足りなければこの表が写しているファイルのページ、それでも
    /// 足りなければこの表の over のページをスワップへ追い出す (32 ページまで。memory.stat の pgscan_direct と pgsteal_direct)。スワップに空きはあるのに memory.swap.max
    /// で追い出せなければ、memory.swap.events の max と fail を数える (Linux は 32 ページずつ追い出しにかかって、こえた
    /// ところで charge がしくじる)
    fn reclaim_own(&mut self, over: u16) {
        const WANT: usize = 32;
        let _s = crate::proc::memstall();
        let mut got = shrink_unmapped_memcg(over, WANT, WANT * 4);
        // 前は、ここを見なかった: 写したファイルで上限までいった 1 つのプロセスが、ほかのページを触ると、捨てられるものがあるのに
        // 殺された
        for look in [WANT * 16, WANT * 128, usize::MAX, usize::MAX] {
            if got >= WANT {
                break;
            }
            let had = crate::memcg::usage(over);
            self.reclaim_file_all(WANT - got, over);
            got += had.saturating_sub(crate::memcg::usage(over)) as usize;
            got += shrink_unmapped_memcg(over, WANT.saturating_sub(got), look);
        }
        if got < WANT && swap::has_room() && crate::memcg::may_swap(over) {
            if crate::memcg::swap_room(over) == 0 {
                crate::memcg::notify(over, crate::memcg::E_SWAP_MAX);
                crate::memcg::notify(over, crate::memcg::E_SWAP_FAIL);
            } else {
                for _ in 0..3 {
                    got += self.swap_out_of(WANT - got, over);
                    if got >= WANT {
                        break;
                    }
                }
            }
        }
        if got > 0 {
            crate::memcg::vm_event(over, crate::memcg::V_PGSCAN_DIRECT, got as u64);
            crate::memcg::vm_event(over, crate::memcg::V_PGSTEAL_DIRECT, got as u64);
        }
    }

    /// fault_page_inner を、眠って読むページがいるあいだは、外で読んではやりなおす。ext4 も (sleepy.wait なら): 先に read_first が
    /// 読んでおき、それでもなかったもの (眠っているあいだに、足りなくて捨てられた inode のブロックなど) は io_restart が読む
    fn fault_page_awake(&mut self, va: usize, write: bool, force: bool, kind: &mut usize, sleepy: &mut Sleepy) -> Result<(), FaultErr> {
        let (wait, turn) = (sleepy.wait, crate::smp::turn());
        loop {
            // 終わるまで持っている (読んだそばから捨てられないように)
            let _page = if wait { self.read_first(va, write || force, &mut sleepy.major) } else { None };
            let mut go = || {
                // 眠っているあいだに領域が変わったかもしれない (書けなくなっていれば、書くフォルトではない)
                if write && !force && crate::smp::turn() != turn && self.find(va).is_some_and(|(_, v)| v.prot & PROT_WRITE == 0) {
                    return Err(FaultErr::Access);
                }
                if self.alone_by().is_some() {
                    if wait {
                        sleepy.alone = true;
                        return Err(FaultErr::Sleep);
                    }
                    // 動かしているとちゅうの行き先は、まだ写していないところ
                    if (self.moving.0..self.moving.1).contains(&va) {
                        return Err(FaultErr::Access);
                    }
                }
                if crate::cuts::any() && self.being_cut(va, wait) {
                    sleepy.cut = true;
                    return Err(FaultErr::Sleep);
                }
                self.fault_page_inner(va, write, force, kind, sleepy)
            };
            match if wait { crate::proc::io_restart(go) } else { go() } {
                Err(FaultErr::Sleep) if core::mem::take(&mut sleepy.alone) => self.undisturbed().map_err(|_| FaultErr::Killed)?,
                Err(FaultErr::Sleep) => sleepy.fetch()?,
                // 追い出しているものが書き終わるまで、眠って待つ。なければ、大きなロックを持ちつづけないように、ゆずって
                Err(FaultErr::NoMem) if core::mem::take(&mut sleepy.again) => {
                    if !swap::wait_out() {
                        crate::proc::give_way();
                    }
                }
                r => {
                    if r.is_ok() && sleepy.major {
                        let p = crate::proc::current();
                        p.maj_flt += 1;
                        crate::smp::MAJFAULTS.fetch_add(1, Ordering::Relaxed);
                        if p.memcg != 0 {
                            crate::memcg::vm_event(p.memcg, crate::memcg::V_PGMAJFAULT, 1);
                        }
                    }
                    return r;
                }
            }
        }
    }

    fn fault_page_inner(&mut self, va: usize, write: bool, force: bool, kind: &mut usize, sleepy: &mut Sleepy) -> Result<(), FaultErr> {
        let _m = self.mutating();
        *kind = 1;
        let (start, v) = self.find(va).ok_or(FaultErr::NoMap)?;
        if v.guarded(va) {
            return Err(FaultErr::Guard);
        }
        let (prot, shared, shmem, back) = (v.prot, v.shared, v.shmem, v.back.clone());
        let fault_ra = match &back {
            Backing::File { off, .. } => v.fault_ra(start, *off),
            _ => FaultRa::default(),
        };
        let page_va = pg_down(va);
        // 再配置のあるページ (reloc.rs) なら、それ
        let fix = match (&v.fix, &back) {
            (Some(f), Backing::File { off, .. }) if f.has(off + (page_va - start)) => Some(f.clone()),
            _ => None,
        };
        if huge::any()
            && let Some(slot) = self.huge_slot(page_va)
        {
            if self.huge_fault(page_va, slot, write) {
                return Ok(());
            }
            self.split_huge(page_va, page_va + 1);
        }
        let pte = self.walk(page_va, true).ok_or(FaultErr::NoMem)?;
        let e = unsafe { *pte };
        // 読むのに眠るファイルの、まだないページ: ファイルの版 (大きさも) から、外で読んだもので
        let ver = match &back {
            Backing::File { ino, .. } if ino.sleeps() && !has_page(e) && !is_swap(e) => Some(sleepy.ver(ino)?),
            _ => None,
        };
        let size_of = |ino: &InodeRef| ver.map_or_else(|| ino.meta().size, |v| v.1) as usize;
        if let (true, Backing::File { ino, off, .. }) = (shmem, &back) {
            // 共有メモリ: tmpfs のページそのものを、はじめから prot のとおりに (Linux の shmem_fault: 書いた印はいらない。
            // 更新時刻は、書くフォルトでだけ進む: fault_dirty_shared_page)
            *kind = 2;
            let foff = off + (page_va - start);
            let page = if has_page(e) {
                page_of(e)
            } else {
                if foff >= pg_up(size_of(ino)) {
                    return Err(FaultErr::Bus);
                }
                const ENOMEM: i64 = 12;
                match ino.page_frame(foff, true, &FaultRa::NONE) {
                    Ok(Some(p)) => p,
                    Err(e) if e == -ENOMEM => return Err(FaultErr::NoMem),
                    _ => return Err(FaultErr::Bus),
                }
            };
            if prot & PROT_EXEC != 0 {
                sync_icache(page as usize, PGSIZE);
            }
            if write {
                let _ = ino.page_written(foff, true);
            }
            self.set_pte(pte, e, make_pte(v2p(page as usize) as u64, prot, false) | PTE_SHMEM);
            flush_changed(self.root_pa(), page_va, e);
            if !has_page(e) {
                self.map_around_shmem(start, ino, *off, prot, page_va, pte);
            }
            return Ok(());
        }
        if let (true, Backing::File { ino, off, fend, .. }) = (shared, &back) {
            // MAP_SHARED のファイル: ファイルのページそのもの (1 枚) をみんなで。書くときに印をつける
            *kind = 2;
            let foff = off + (page_va - start);
            let key = file_key(ino, foff);
            let wr = write || force;
            let page = if has_page(e) {
                page_of(e)
            } else {
                // mmap で写したもの (fend が MAX) は、ファイルの終わりより先のページなら SIGBUS (伸びればまた写せる)
                if *fend == usize::MAX && foff >= pg_up(size_of(ino)) {
                    return Err(FaultErr::Bus);
                }
                if let Some(ver) = ver && !shared_file().contains_key(&key) {
                    // read か私有の写しが読んだページがあれば、それを (shared_page と同じ)
                    let page = match cached_page(&key, ver, false) {
                        Some(page) => page,
                        None => {
                            let got = sleepy.take(ino, foff, &fault_ra, true)?;
                            kalloc::get(got.page);
                            got.page
                        }
                    };
                    shared_file().insert(key, Cached { page, dirty: false, hole: false, own: true, ino: ino.clone(), dirtied: 0 });
                }
                shared_page(ino, &key, foff, &fault_ra)?
            };
            // 写せなかった: 自分の参照と、だれも写していなければ表のものも返す (表は inode を持つので、残すと、消したファイルの
            // ブロックがいつまでももどらない)
            let give_up = |f: FaultErr| {
                if !has_page(e) {
                    kalloc::put(page);
                    forget_unmapped(&key);
                }
                f
            };
            if wr {
                let (hole, dirty) = shared_file().get(&key).map_or((false, false), |c| (c.hole, c.dirty));
                if hole {
                    // 穴に書く: ブロックをとる。表の 0 のページがそのままブロックのページになる (adopt_hole)。とれなければ SIGBUS
                    match ino.page_frame(foff, true, &FaultRa::NONE) {
                        Ok(Some(p)) => {
                            kalloc::put(p);
                            if p != page {
                                println!("vm: the block for a hole did not take the mapped page");
                            }
                            if let Some(c) = shared_file().get_mut(&key) {
                                c.hole = false;
                            }
                        }
                        _ => return Err(give_up(FaultErr::Bus)),
                    }
                } else if !dirty && ino.page_written(foff, true).is_err() {
                    // はじめて書く: 書き出す印と更新時刻 (Linux の page_mkwrite。読んだ写し (FUSE) は時刻だけ)
                    return Err(give_up(FaultErr::Bus));
                }
            }
            let c = shared_file().get_mut(&key).ok_or_else(|| give_up(FaultErr::NoMem))?;
            if wr {
                c.wrote(&key);
                // 読んだ写しは、書いた写しの開いたもので書き出す (FUSE の WRITE の fh: Linux の fuse_write_file_get は、
                // 書けるように共有で写した口)
                if c.own && !alloc::rc::Rc::ptr_eq(&c.ino, ino) {
                    c.ino = ino.clone();
                }
            }
            let p = if c.dirty { prot } else { ro(prot) };
            self.set_pte(pte, e, make_pte(v2p(page as usize) as u64, p, false) | PTE_FILE);
            flush_changed(self.root_pa(), page_va, e);
            if !wr && !has_page(e) {
                self.map_around_shared(start, &back, prot, page_va, pte, ver);
            }
            return Ok(());
        }
        if let (false, Backing::File { ino, off, fend, .. }) = (shared, &back)
            && *fend == usize::MAX
            && !has_page(e)
            && !is_swap(e)
            && off + (page_va - start) >= pg_up(size_of(ino))
        {
            // mmap で写したファイル (MAP_PRIVATE) の、終わりより先のページ: SIGBUS
            return Err(FaultErr::Bus);
        }
        // 読むのに眠るファイルの私有の写し: ページキャッシュにあるか、外で読んだもの (Sleepy)
        let mut slept = None;
        if let (Some(ver), Backing::File { ino, off, fend, .. }) = (ver, &back)
            && *fend > page_va
        {
            let foff = off + (page_va - start);
            let key = file_key(ino, foff);
            let whole = foff % PGSIZE == 0;
            // 共有の写しがあれば、そのページを (file_page_or_hole と同じ)
            let hit = match shared_file().get(&key).filter(|c| c.own && whole).map(|c| c.page) {
                Some(page) => {
                    if fault_ra.exec {
                        sync_icache(page as usize, PGSIZE);
                    }
                    kalloc::get(page);
                    Some(page)
                }
                None if whole => cached_page(&key, ver, fault_ra.exec),
                None => None,
            };
            slept = Some(match hit {
                Some(page) => Held(page),
                None => {
                    let got = sleepy.take(ino, foff, &fault_ra, false)?;
                    kalloc::get(got.page);
                    Held(if whole { keep_page(key, ver, got.page, (false, false), fault_ra.exec, got.changes) } else { got.page })
                }
            });
        }
        if let (false, Backing::Pages { pages, off, dev, .. }) = (has_page(e), &back)
            && *dev != 0
        {
            // 装置のメモリ: 領域ののこりも、みな写す (Linux の io_remap_pfn_range は mmap のときに)
            *kind = 3;
            let end = self.vmas[&start].end;
            if (off + (page_va - start)) / PGSIZE >= pages.len() {
                return Err(FaultErr::Bus);
            }
            for (va, page) in (start..end).step_by(PGSIZE).zip(&pages[off / PGSIZE..]) {
                let pte = self.walk(va, true).ok_or(FaultErr::NoMem)?;
                if unsafe { *pte } == 0 {
                    unsafe { *pte = make_pte(v2p(*page as usize) as u64, prot, false) | dev };
                }
            }
            flush_changed(self.root_pa(), page_va, e);
            return Ok(());
        }
        if let (false, Backing::Pages { pages, off, .. }) = (has_page(e), &back) {
            // カーネルのページ (フレームバッファ) をそのまま。共有で、外すときに参照を返す
            *kind = 3;
            // ページのないところ (TCP のソケットの写しなど) は SIGBUS
            let page = *pages.get((off + (page_va - start)) / PGSIZE).ok_or(FaultErr::Bus)?;
            kalloc::get(page);
            self.set_pte(pte, e, make_pte(v2p(page as usize) as u64, prot, false) | PTE_KIND);
            flush_changed(self.root_pa(), page_va, e);
            return Ok(());
        }
        if is_swap(e) {
            // スワップから読み戻す。スロットはほかのアドレス空間 (fork) とまだ共有しているかもしれない。まだ書いている途中か、先に
            // 読んである (read_first) ものは、そのページを
            *kind = 4;
            let slot = slot_of(e);
            let page = match swap::find(slot) {
                Some((page, true)) => {
                    if !crate::memcg::charge(page, crate::memcg::ANON, crate::memcg::Limit::Max) {
                        return Err(FaultErr::Memcg(crate::memcg::over_max(crate::proc::current().memcg)));
                    }
                    kalloc::get(page);
                    page
                }
                Some((from, false)) => {
                    // (取るあいだに捨てられないように)
                    kalloc::get(from);
                    let page = self.alloc_page(sleepy).ok_or(FaultErr::NoMem).and_then(charged);
                    if let Ok(p) = page {
                        unsafe { core::ptr::copy_nonoverlapping(from, p, PGSIZE) };
                    }
                    kalloc::put(from);
                    page?
                }
                None if sleepy.wait => {
                    // メモリが足りなくて、読んでおけなかった (read_first)。空けてとったこのページに、眠って読む
                    sleepy.slot = Some((slot, self.alloc_page(sleepy).ok_or(FaultErr::NoMem)?));
                    return Err(FaultErr::Sleep);
                }
                None => {
                    let page = charged(self.alloc_page(sleepy).ok_or(FaultErr::NoMem)?)?;
                    if swap::read(slot, page).is_err() {
                        kalloc::free(page);
                        return Err(FaultErr::Bus);
                    }
                    page
                }
            };
            swap::free(slot);
            let s = crate::proc::current().memcg;
            if s != 0 {
                crate::memcg::vm_event(s, crate::memcg::V_PSWPIN, 1);
            }
            if prot & PROT_EXEC != 0 {
                sync_icache(page as usize, PGSIZE);
            }
            self.set_pte(pte, e, make_pte(v2p(page as usize) as u64, prot, false));
        } else if let (false, false, false, Backing::File { ino, off, fend, .. }) = (has_page(e), write, force, &back)
            && fix.is_none()
            && fend.saturating_sub(page_va) >= PGSIZE
            && let Some(page) = match slept.take() {
                Some(p) => Some(p.take()),
                None => file_page(ino, off + (page_va - start), &fault_ra),
            }
        {
            // 読むだけ: ページキャッシュの 1 枚を書きこみ禁止で (書いたらコピーオンライト)。まわりもキャッシュにあれば
            *kind = 5;
            self.set_pte(pte, e, make_pte(v2p(page as usize) as u64, ro(prot), false) | PTE_FILE);
            self.map_around(start, &back, prot, page_va, pte, ver);
        } else if !has_page(e) {
            *kind = 6;
            let page = charged(self.alloc_page(sleepy).ok_or(FaultErr::NoMem)?)?;
            if let Backing::File { ino, off, fend, .. } = &back {
                *kind = 7;
                let foff = off + (page_va - start);
                let n = PGSIZE.min(fend.saturating_sub(page_va));
                // 書くとき (コピーオンライト) も、ファイルのページ (ページキャッシュ) をとってから写す (Linux の
                // do_cow_fault の __do_fault。tmpfs の穴はそこでファイルにページができる: shmem_fault の SGP_CACHE)。
                // ページの途中で終わる領域 (ELF の bss の前) と、ページがとれないものはじかに読む
                let src = match slept.take() {
                    Some(p) => Some(Some(p.take())),
                    None if n == PGSIZE => file_page_or_hole(ino, foff, &fault_ra),
                    None => None,
                };
                match src {
                    // 外で読んだもの (Sleepy) は、領域が途中で終わるなら、そこまで
                    Some(Some(src)) if n < PGSIZE => {
                        unsafe { core::ptr::copy_nonoverlapping(src, page, n) };
                        kalloc::put(src);
                    }
                    Some(Some(src)) => {
                        unsafe { core::ptr::copy_nonoverlapping(src, page, PGSIZE) };
                        kalloc::put(src);
                    }
                    // 穴: 0 のまま
                    Some(None) => {}
                    None if n > 0 => {
                        let buf = unsafe { core::slice::from_raw_parts_mut(page, n) };
                        if ino.read_at(foff, buf).is_err() {
                            kalloc::free(page);
                            return Err(FaultErr::NoMem);
                        }
                    }
                    None => {}
                }
                if let Some(f) = &fix {
                    f.apply(foff, page);
                    FAULT_KIND[11].0.fetch_add(1, Ordering::Relaxed);
                }
                if prot & PROT_EXEC != 0 {
                    sync_icache(page as usize, PGSIZE);
                }
            }
            self.set_pte(pte, e, make_pte(v2p(page as usize) as u64, prot, false));
        } else if write || force {
            let old = page_of(e);
            if !shared && sharers(old) > 1 {
                // 共有しているので写す
                *kind = 8;
                let page = charged(self.alloc_page(sleepy).ok_or(FaultErr::NoMem)?)?;
                unsafe { core::ptr::copy_nonoverlapping(old, page, PGSIZE) };
                if prot & PROT_EXEC != 0 {
                    sync_icache(page as usize, PGSIZE);
                }
                // 先に外して TLB を消してから、新しいページを (PTE_BUSY)
                unsafe { *pte = PTE_BUSY };
                flush_changed(self.root_pa(), page_va, e);
                self.set_pte(pte, e, make_pte(v2p(page as usize) as u64, prot, false));
                pte_new();
                self.quiesce();
                kalloc::put(old);
                return Ok(());
            } else {
                // 自分だけになった、ページキャッシュのだったページ (private) に書けば、もう無名のもの
                let kind = if !shared && e & PTE_KIND == PTE_FILE { 0 } else { e & PTE_KIND };
                self.set_pte(pte, e, make_pte(pte_pa(e), prot, false) | e & PTE_DEVICE_BITS | kind);
            }
        } else {
            unsafe { *pte = remake_pte(e, prot, shared) };
        }
        flush_changed(self.root_pa(), page_va, e);
        Ok(())
    }

    // ---- カーネルからユーザー空間へ ----

    /// va の PTE (なければ 0)。大きなロックを持っていて mutating や hold ではないところで: ほかのスレッドが、ロックなしの道で
    /// ページを入れかえている途中 (PTE_BUSY) なら、終わるのを待つ
    fn entry(&self, va: usize) -> u64 {
        let Some(p) = self.walk(va, false) else { return 0 };
        let mut w = Wait::new();
        loop {
            let e = unsafe { core::ptr::read_volatile(p) };
            if e != PTE_BUSY {
                return e;
            }
            w.spin();
        }
    }

    /// va のページ (なければ作る。write なら書けるように) の物理アドレスで f を。門の中で呼ぶので、そのあいだにほかの
    /// スレッドがロックなしの道でページを入れかえたり外したりしても、ページは手放されない (手放す側が quiesce で待つ)
    fn with_page(&mut self, va: usize, write: bool, f: impl FnOnce(usize)) -> Option<()> {
        #[cfg(aios_yield)]
        crate::debug::uaccess_yield();
        crate::proc::copied_page();
        loop {
            {
                let _r = self.reading();
                let e = self.walk(va, false).map_or(0, |p| unsafe { core::ptr::read_volatile(p) });
                if e & PTE_VALID != 0 && e & PTE_USER != 0 && e & PTE_DEVICE == 0 && (!write || writable(e)) {
                    f((e & PTE_ADDR) as usize + (va & (PGSIZE - 1)));
                    return Some(());
                }
            }
            self.user_page(va, write, false, true)?;
        }
    }

    /// ユーザーの va の物理アドレス。まだページがなければ作る (write なら書けるように)
    fn user_pa(&mut self, va: usize, write: bool, force: bool) -> Option<usize> {
        self.user_page(va, write, force, false)
    }

    /// ユーザーのメモリを写しているとちゅうのフォルトが、メモリ (か入れものの上限) が足りなくてできなかったとき、空くのを少し待つ:
    /// true ならやりなおす。待つのは、ユーザーが自分でさわったとき (entry.rs) と同じ。前は EFAULT にしていて、上限までいった入れものの
    /// 中では、スワップへ追い出されたバッファからの write が「Bad address」になった
    fn wait_room(&self, e: &FaultErr) -> bool {
        let alive = crate::proc::try_current().is_some_and(|p| !p.killed && !crate::signal::fatal_pending(p));
        if !alive || !self.stays() || !crate::proc::may_throttle() {
            return false;
        }
        let _s = crate::proc::memstall();
        match e {
            FaultErr::Killed => {
                let _ = crate::proc::sleep_killable_until(0, crate::timer::ticks_after(10_000_000));
                true
            }
            FaultErr::NoMem => crate::kalloc::below_min() && (swap::wait_out() || crate::oom::on_fault()),
            _ => false,
        }
    }

    /// user_pa。wait なら、ディスクを眠って待ってよい (fault)
    fn user_page(&mut self, va: usize, write: bool, force: bool, wait: bool) -> Option<usize> {
        let ready = |e: u64| e & PTE_VALID != 0 && e & PTE_USER != 0 && (!write || writable(e) || (force && sharers(page_of(e)) == 1 && self.huge_others()(va) == 0));
        if !ready(self.entry(va)) {
            if force {
                self.fault_page(va, true, true, wait).ok()?;
            } else {
                while let Err(e) = self.fault_as(va, write, false, wait) {
                    if !(wait && self.wait_room(&e)) {
                        return None;
                    }
                }
            }
        }
        let e = self.entry(va);
        // 装置のメモリは、カーネルの中の RAM の写しにはない (EFAULT に)
        if e & PTE_VALID == 0 || e & PTE_DEVICE != 0 {
            return None;
        }
        Some((e & PTE_ADDR) as usize + (va & (PGSIZE - 1)))
    }

    /// [va, va + n ページ) を装置に見せる (Linux の pin_user_pages の FOLL_LONGTERM)。返すのは unpin で 1 枚ずつ。装置のメモリ、
    /// 許しのないところ、書きもどす先のあるファイルに書くのは None (Linux と同じ: 装置が書いたことを、ファイルに知らせられない)。
    /// 自分だけの領域は、ほかの人と分けてから (これより先は、そのページを写さない: sharers)
    #[cfg(aios_nvidia)]
    pub fn pin(&mut self, va: usize, n: usize, write: bool) -> Option<Vec<*mut u8>> {
        let _m = self.mutating();
        let mut out = Vec::new();
        let end = n.checked_mul(PGSIZE).and_then(|l| va.checked_add(l)).filter(|&e| e <= MAXVA && va % PGSIZE == 0)?;
        out.try_reserve(n).ok()?;
        for va in (va..end).step_by(PGSIZE) {
            let page = self.pin_one(va, write);
            let Some(page) = page else {
                out.into_iter().for_each(unpin);
                return None;
            };
            kalloc::get(page);
            let mut p = PINS.lock();
            let k = p.entry(kalloc::page_index(page)).or_insert(0);
            *k += 1;
            if *k == 1 {
                NPINS.fetch_add(1, Ordering::Release);
            }
            drop(p);
            out.push(page);
        }
        Some(out)
    }

    #[cfg(aios_nvidia)]
    fn pin_one(&mut self, va: usize, write: bool) -> Option<*mut u8> {
        let (_, v) = self.find(va)?;
        let (can, shared) = (v.prot, v.shared);
        // 書きもどす先のあるファイル (tmpfs と memfd にはない)
        let file = matches!(&v.back, Backing::File { ino, .. } if !ino.as_any().is::<crate::tmpfs::TmpInode>());
        if can & (PROT_READ | PROT_WRITE) == 0 || (write && can & PROT_WRITE == 0) || (write && shared && file) {
            return None;
        }
        let pa = if shared { self.user_pa(va, write, false) } else { self.user_pa(va, true, can & PROT_WRITE == 0) }?;
        let page = p2v(pa) as *mut u8;
        // 参照の数があふれないうちだけ (kalloc::REF_SAT)
        (kalloc::refs(page) < 1 << 30).then_some(page)
    }

    /// [va, va + n ページ) が装置のメモリなら、その物理の番地 (Linux の follow_pfn)
    #[cfg(aios_nvidia)]
    pub fn device_pages(&mut self, va: usize, n: usize) -> Option<Vec<u64>> {
        let _m = self.mutating();
        let mut out = Vec::new();
        out.try_reserve(n).ok()?;
        for i in 0..n {
            let va = va.checked_add(i.checked_mul(PGSIZE)?)?;
            let (s, v) = self.find(va)?;
            let Backing::Pages { pages, off, dev, .. } = &v.back else { return None };
            if *dev == 0 {
                return None;
            }
            out.push(v2p(*pages.get((off + va - s) / PGSIZE)? as usize) as u64);
        }
        Some(out)
    }

    /// 共有の領域 (MAP_SHARED) なら va の物理アドレス。プロセスをまたぐ futex は、同じページを
    /// 違うアドレスに写していても会えるように、これで待ち合わせる
    pub fn shared_pa(&mut self, va: usize) -> Option<usize> {
        if !self.find(va)?.1.shared {
            return None;
        }
        self.user_pa(va, false, false)
    }

    /// ユーザーの 32 ビットの語 (futex) を、カーネルから原子的にさわれるところ。写して (write なら書けるように:
    /// 共有のページは写しなおす)、そろっていなければ None
    pub fn user_u32(&mut self, va: usize, write: bool) -> Option<&'static core::sync::atomic::AtomicU32> {
        if va % 4 != 0 {
            return None;
        }
        let pa = self.user_pa(va, write, false)?;
        Some(unsafe { &*(p2v(pa) as *const core::sync::atomic::AtomicU32) })
    }

    /// ユーザー空間 src から dst へコピー
    pub fn copy_in(&mut self, dst: &mut [u8], src: usize) -> Option<()> {
        self.each_chunk(src, dst.len(), false, false, |pa, off, n| unsafe {
            core::ptr::copy_nonoverlapping(p2v(pa) as *const u8, dst[off..].as_mut_ptr(), n);
        })
    }

    /// src をユーザー空間 dst へコピー (書けない領域なら None)
    pub fn copy_out(&mut self, dst: usize, src: &[u8]) -> Option<()> {
        self.each_chunk(dst, src.len(), true, false, |pa, off, n| unsafe {
            core::ptr::copy_nonoverlapping(src[off..].as_ptr(), p2v(pa) as *mut u8, n);
        })
    }

    /// va から len バイトのうち、頭からつづけて読める (write なら書ける) 長さ (Linux の fault_in_readable と fault_in_writeable)。
    /// 中身にはさわらない: 読んで書きもどすと、同じところに書いているほかのスレッドの分を消す
    pub fn reachable(&mut self, va: usize, len: usize, write: bool) -> usize {
        let mut done = 0;
        while done < len {
            let at = va + done;
            if self.with_page(at, write, |_| ()).is_none() {
                break;
            }
            done += (PGSIZE - (at & (PGSIZE - 1))).min(len - done);
        }
        done
    }

    /// 書けない領域にも書く (exec が ELF を読み込むとき)
    pub fn copy_out_force(&mut self, dst: usize, src: &[u8]) -> Option<()> {
        // ELF のコードかもしれないので、命令キャッシュも合わせる
        self.each_chunk(dst, src.len(), true, true, |pa, off, n| unsafe {
            core::ptr::copy_nonoverlapping(src[off..].as_ptr(), p2v(pa) as *mut u8, n);
            sync_icache(p2v(pa), n);
        })
    }

    fn each_chunk(&mut self, mut va: usize, len: usize, write: bool, force: bool, mut f: impl FnMut(usize, usize, usize)) -> Option<()> {
        let mut done = 0;
        while done < len {
            let n = (PGSIZE - (va & (PGSIZE - 1))).min(len - done);
            if force {
                f(self.user_page(va, write, force, true)?, done, n);
            } else {
                self.with_page(va, write, |pa| f(pa, done, n))?;
            }
            done += n;
            va += n;
        }
        Some(())
    }

    /// NUL 終端の文字列を max バイトまで読む
    pub fn copy_in_str(&mut self, mut va: usize, max: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let n = PGSIZE - (va & (PGSIZE - 1));
            let mut end = false;
            self.with_page(va, false, |pa| {
                let page = unsafe { core::slice::from_raw_parts(p2v(pa) as *const u8, n) };
                let nul = page.iter().position(|&c| c == 0);
                end = nul.is_some();
                out.extend_from_slice(&page[..nul.unwrap_or(n)]);
            })?;
            if end {
                return (out.len() <= max).then_some(out);
            }
            if out.len() > max {
                return None;
            }
            va += n;
        }
    }

    /// va から始まる領域に、決まったページを写す (vDSO)。ページはカーネルも持ちつづける
    pub fn install(&mut self, va: usize, page: *mut u8, prot: u8, special: Special) -> Option<()> {
        let _m = self.mutating();
        let v = self.vmas.get_mut(&va)?;
        (v.special, v.nowrite) = (special, special == Special::Vvar);
        let pte = self.walk(va, true)?;
        kalloc::get(page);
        self.set_pte(pte, unsafe { *pte }, make_pte(v2p(page as usize) as u64, prot, false) | PTE_KIND);
        Some(())
    }

    /// この表を読む門 (read_enter) に入る。落とすと出る。持ったまま、もう 1 度入ってはいけない (書き手が待っていれば、
    /// 2 度目はその書き手を待ち、書き手は 1 度目が出るのを待つ)
    // [lockless]
    pub fn reading(&self) -> Reading<'_> {
        self.read_enter();
        Reading(self)
    }

    /// 大きなロックなしで、もう写っていて書けるページにだけ書く (clock_gettime などの速い道)。
    /// ページが写っていない・書けないなら false (ロックを取ってふつうの道で)
    // [lockless]
    pub fn copy_out_nofault(&self, dst: usize, src: &[u8]) -> bool {
        self.reading().copy_out(dst, src)
    }

    /// copy_out_nofault を、長くても (1 ページずつ)、まだ写っていなくても (fast_fault で写して)。false なら、はじめのほうは書いたかもしれない
    // [lockless]
    pub fn copy_out_fast(&self, dst: usize, src: &[u8]) -> bool {
        let mut done = 0;
        while done < src.len() {
            let at = dst + done;
            let part = &src[done..src.len().min(done + PGSIZE - at % PGSIZE)];
            if !self.copy_out_nofault(at, part) && !(self.fast_fault(at, true, false) && self.copy_out_nofault(at, part)) {
                return false;
            }
            done += part.len();
        }
        true
    }

    /// copy_out_nofault の、門に入っているもの (Reading::copy_out)
    // [lockless]
    fn copy_out_entered(&self, dst: usize, src: &[u8]) -> bool {
        let mut pas = [(0usize, 0usize); 2];
        let mut n = 0;
        let mut ok = true;
        let (mut va, mut done) = (dst, 0);
        while done < src.len() {
            let e = self.walk(va, false).map_or(0, |p| unsafe { core::ptr::read_volatile(p) });
            let len = (PGSIZE - (va & (PGSIZE - 1))).min(src.len() - done);
            if e & PTE_VALID == 0 || e & PTE_USER == 0 || e & PTE_DEVICE != 0 || !writable(e) || n == pas.len() {
                ok = false;
                break;
            }
            pas[n] = ((e & PTE_ADDR) as usize + (va & (PGSIZE - 1)), len);
            n += 1;
            done += len;
            va += len;
        }
        if ok {
            let mut off = 0;
            for &(pa, len) in &pas[..n] {
                unsafe { core::ptr::copy_nonoverlapping(src[off..].as_ptr(), p2v(pa) as *mut u8, len) };
                off += len;
            }
        }
        ok
    }

    /// ほかのプロセスの表を、大きなロックを持って読むとき (procfs、oom、aiproc)。そのプロセスが大きなロックなしで
    /// 領域や PTE を変えている (fast_mmap、fast_munmap、fast_fault) のが終わるのを待ち、落とすまで止めておく。
    /// 表を変えるメソッドは中でとる (mutating) ので、読むだけのときに
    pub fn hold(&self) -> Mutating {
        self.mutating()
    }

    /// 領域か PTE を変えはじめる (大きなロックを持って)。fast_fault を止めて、ロックなしで触っている CPU が
    /// いなくなるのを待つ。返ったものを持っているあいだが「変えている途中」
    fn mutating(&self) -> Mutating {
        self.mutators.fetch_add(1, Ordering::SeqCst);
        self.edits.fetch_add(1, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        self.quiesce();
        Mutating(&self.mutators)
    }

    /// 大きなロックなしのページフォルト。自分だけの (MAP_SHARED でない) 無名の領域で、
    ///   ページがまだない / 共有していて書く (コピーオンライト) / アクセスフラグが落ちている
    /// ものを、途中のテーブルがもうあるときだけ、PTE の compare-exchange で片づける。
    /// それ以外 (ファイル、スワップ、共有、テーブルがない、だれかが表を変えている途中) は false で、
    /// 呼んだほうが大きなロックを取ってふつうの道 (fault) へ。
    /// 同じ表のほかのスレッドと同時に走ってよい: PTE は compare-exchange で、負けたら false (やりなおし)
    // [lockless]
    pub fn fast_fault(&self, va: usize, write: bool, exec: bool) -> bool {
        if va >= MAXVA {
            return false;
        }
        let (mut waited, mut tried) = (false, false);
        loop {
            self.read_enter();
            if self.mutators.load(Ordering::SeqCst) == 0 {
                if !tried && self.huge_wanted(va) {
                    // 門から出て、2 MiB を 0 にしてから。置けなければ、やりなおし
                    self.fast_users.fetch_sub(1, Ordering::SeqCst);
                    if self.put_huge_at(va) {
                        return true;
                    }
                    tried = true;
                    continue;
                }
                let (ok, put) = self.fast_fault_inner(va, write, exec);
                self.fast_users.fetch_sub(1, Ordering::SeqCst);
                if let Some(old) = put {
                    // 写しとった元のページを手放す。ロックなしで元のページを読んでいる CPU がいなくなってから
                    self.quiesce();
                    kalloc::put(old);
                }
                return ok;
            }
            self.fast_users.fetch_sub(1, Ordering::SeqCst);
            // だれかが大きなロックを持って変えている途中: すぐに大きなロックの道へ行くと、こんどは自分が mutating で
            // ほかのスレッドのロックなしのフォルトを止め、行列がつづく (スレッドが多いと、ほとんどのフォルトがそうなった)。
            // しばらく (SPIN_NS まで) 終わるのを待ってからやりなおす
            // 長い変えかた (alone) なら、ふつうの道で眠って待つ
            if waited || !spin_until(|| self.mutators.load(Ordering::SeqCst) == 0 || self.alone.load(Ordering::SeqCst) != 0) {
                return false;
            }
            waited = true;
        }
    }

    /// (片づいたか, あとで手放すページ)
    // [lockless]
    fn fast_fault_inner(&self, va: usize, write: bool, exec: bool) -> (bool, Option<*mut u8>) {
        use core::sync::atomic::AtomicU64;
        let Some((start, v)) = self.find(va) else { return (false, None) };
        // 無名と、MAP_PRIVATE のファイル (まだないページはページキャッシュにあるときだけ)
        if v.shared || !matches!(v.back, Backing::Anon | Backing::File { .. }) {
            return (false, None);
        }
        let prot = v.prot;
        if (write && prot & PROT_WRITE == 0) || (exec && prot & PROT_EXEC == 0) || prot & (PROT_READ | PROT_WRITE | PROT_EXEC) == 0 {
            return (false, None);
        }
        let page_va = pg_down(va);
        if v.guarded(va) {
            return (false, None);
        }
        // まだテーブルのないところ (mmap はいつも先へ写すので、2 MiB ごとに) も、ここで作る
        let Some(pte) = self.walk_fast(page_va) else { return (false, None) };
        if huge::any()
            && let Some(slot) = self.huge_slot(page_va)
        {
            return (self.huge_fault(page_va, slot, write), None);
        }
        let slot = unsafe { AtomicU64::from_ptr(pte) };
        let mut e = slot.load(Ordering::Acquire);
        let mut w = Wait::new();
        while e == PTE_BUSY {
            w.spin();
            e = slot.load(Ordering::Acquire);
        }
        if is_swap(e) {
            return (false, None);
        }
        let mut around_file = false;
        // 自分だけのものになったページを、書けるようにもどすだけ
        let mut reuse = false;
        let (new, fresh, put) = if let (false, Backing::File { ino, off, fend, ver }) = (has_page(e), &v.back) {
            if crate::cuts::any() {
                return (false, None);
            }
            // 読むだけで、ページキャッシュに同じ版があるとき (ないか書くなら大きなロックを持って読みこむ)
            let foff = off + (page_va - start);
            if fend.saturating_sub(page_va) < PGSIZE || foff % PGSIZE != 0 {
                return (false, None);
            }
            let Some(page) = cached_page(&file_key(ino, foff), *ver, !write && prot & PROT_EXEC != 0) else { return (false, None) };
            let fix = v.fix.as_ref().filter(|f| f.has(foff));
            if write || fix.is_some() {
                // 書く (.data など) か、再配置のあるページ (reloc.rs): はじめから自分のものに写す
                let Some(mine) = alloc_charged_fast() else {
                    kalloc::put(page);
                    return (false, None);
                };
                unsafe { core::ptr::copy_nonoverlapping(page, mine, PGSIZE) };
                kalloc::put(page);
                if let Some(f) = fix {
                    f.apply(foff, mine);
                    FAULT_KIND[11].0.fetch_add(1, Ordering::Relaxed);
                }
                if prot & PROT_EXEC != 0 {
                    sync_icache(mine as usize, PGSIZE);
                }
                (make_pte(v2p(mine as usize) as u64, prot, false), Some(mine), None)
            } else {
                around_file = true;
                (make_pte(v2p(page as usize) as u64, ro(prot), false) | PTE_FILE, Some(page), None)
            }
        } else if !has_page(e) {
            let Some(page) = alloc_charged_fast() else { return (false, None) };
            (make_pte(v2p(page as usize) as u64, prot, false), Some(page), None)
        } else if write {
            if writable(e) && e & PTE_AF != 0 {
                // もう書ける (ほかの CPU が先に片づけた)。この CPU の TLB が古いだけ
                flush_va_local(page_va);
                return (true, None);
            }
            let old = page_of(e);
            if sharers(old) > 1 {
                // 共有しているので写す
                let Some(page) = alloc_charged_fast() else { return (false, None) };
                unsafe { core::ptr::copy_nonoverlapping(old, page, PGSIZE) };
                (make_pte(v2p(page as usize) as u64, prot, false), Some(page), Some(old))
            } else {
                reuse = e & PTE_KIND == 0;
                (make_pte(pte_pa(e), prot, false), None, None)
            }
        } else {
            // 読む: アクセスフラグが落ちているだけ
            (remake_pte(e, prot, false), None, None)
        };
        // TLB に入っているかもしれない (flush_changed)
        let seen = e & PTE_VALID != 0 && e & PTE_AF != 0;
        // ほかのページに入れかえるなら、外して TLB を消してから (PTE_BUSY)
        let swap = seen && put.is_some();
        if slot.compare_exchange(e, if swap { PTE_BUSY } else { new }, Ordering::AcqRel, Ordering::Acquire).is_err() {
            // ほかの CPU (同じ表のスレッド) が先に変えた。もらったページは返して、やりなおし
            if let Some(page) = fresh {
                // ページキャッシュのページなら参照を返すだけ (新しいページはこれで 0 になって空く)
                kalloc::put(page);
            }
            return (false, None);
        }
        self.recount(e, new);
        // TLB に入っているかもしれない PTE を変えたときだけ消す (flush_changed。いつも …is で消していたころは、
        // ファイルを写したところのフォルトが 1 ページ 40 µs だった)
        if around_file {
            self.map_around_fast(start, v, page_va, pte);
        } else if e == 0 && fresh.is_some() && matches!(v.back, Backing::Anon) {
            self.anon_ahead(start, v, page_va, pte);
        }
        if swap {
            flush_va_unlocked(self.root_pa(), page_va);
        } else if seen {
            // 許しがふえるだけ: ほかの CPU は、古い項目でフォルトしたときに自分で消す (Linux の flush_tlb_fix_spurious_fault)
            flush_va_local(page_va);
            if reuse {
                self.reuse_ahead(start, v, page_va, pte);
            }
        }
        if swap {
            slot.store(new, Ordering::Release);
        }
        if swap || !seen {
            pte_new();
        }
        (true, put)
    }

    /// 無名のメモリを下から順に触っているとき (すぐ前の AHEAD ページがみなある)、page_va (いま置いた) のうしろの、AHEAD ページの
    /// 境目までの空きにも、0 のページを置く: 順に触るものは、つぎの 15 ページのフォルトがいらない。飛び飛びに触るもの、小さいもの、
    /// 上から下へ触るもの (スタック) は、いままでどおり 1 ページずつ。触らないかもしれないので、空きの少ないときはしない
    /// (もっと大きくつづくものは、2 MiB ずつ: huge.rs)
    // [lockless]
    fn anon_ahead(&self, start: usize, v: &Vma, page_va: usize, pte: *mut u64) {
        use core::sync::atomic::AtomicU64;
        let (i, end) = (index(page_va, 3), ((page_va & !(AHEAD * PGSIZE - 1)) + AHEAD * PGSIZE).min(v.end));
        let n = (end - page_va) / PGSIZE;
        if n < 2 || page_va - start < AHEAD * PGSIZE || v.guard.is_some() || kalloc::nfree_near() < kalloc::wmark_high() + AHEAD {
            return;
        }
        // 前の AHEAD ページ (2 MiB の表のはじめのほうなら、前の表のおわりも)
        let near = i.min(AHEAD);
        let had = |p: *mut u64, n: usize| (1..=n).all(|k| has_page(unsafe { AtomicU64::from_ptr(p.sub(k)) }.load(Ordering::Relaxed)));
        if !had(pte, near) {
            return;
        }
        if near < AHEAD {
            let last = page_va - (near + 1) * PGSIZE;
            if !self.walk(last, false).is_some_and(|p| had(unsafe { p.add(1) }, AHEAD - near)) {
                return;
            }
        }
        let mut got = 0;
        for k in 1..n {
            let slot = unsafe { AtomicU64::from_ptr(pte.add(k)) };
            if slot.load(Ordering::Relaxed) != 0 {
                break;
            }
            let Some(page) = alloc_charged_fast() else { break };
            if slot.compare_exchange(0, make_pte(v2p(page as usize) as u64, v.prot, false), Ordering::AcqRel, Ordering::Relaxed).is_err() {
                kalloc::free(page);
                break;
            }
            got += 1;
        }
        if got > 0 {
            self.rss[RSS_ANON].fetch_add(got, Ordering::Relaxed);
            FAULT_KIND[12].0.fetch_add(got as u64, Ordering::Relaxed);
        }
    }

    /// fork した子がいなくなって、自分だけのものになったページを、順に書いているとき (となりの前のページはもう書ける)、page_va の
    /// うしろの、AHEAD ページの境目までのものも、みな書けるようにもどす。写さないので、メモリはふえない
    // [lockless]
    fn reuse_ahead(&self, start: usize, v: &Vma, page_va: usize, pte: *mut u64) {
        use core::sync::atomic::AtomicU64;
        let end = ((page_va & !(AHEAD * PGSIZE - 1)) + AHEAD * PGSIZE).min(v.end);
        if page_va == start || index(page_va, 3) == 0 || !writable(unsafe { AtomicU64::from_ptr(pte.sub(1)) }.load(Ordering::Relaxed)) {
            return;
        }
        for k in 1..(end - page_va) / PGSIZE {
            let slot = unsafe { AtomicU64::from_ptr(pte.add(k)) };
            let e = slot.load(Ordering::Acquire);
            if !has_page(e) || writable(e) || e & (PTE_KIND | PTE_DEVICE) != 0 || e & PTE_AF == 0 || sharers(page_of(e)) > 1 {
                break;
            }
            if slot.compare_exchange(e, make_pte(pte_pa(e), v.prot, false), Ordering::AcqRel, Ordering::Relaxed).is_err() {
                break;
            }
            flush_va_local(page_va + k * PGSIZE);
            FAULT_KIND[13].0.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// fast_fault の fault-around (map_around と同じまど): まだ何もない PTE に、ページキャッシュに同じ版があるページを
    /// compare-exchange で (負けたら参照を返して次へ)。表のロックは 1 回で、まどのページを木の 1 回の range で引く
    /// (ページごとに引くと、いくつものプロセスが同時に起動するとき表のロックで並ぶ)
    // [lockless]
    fn map_around_fast(&self, start: usize, v: &Vma, page_va: usize, pte: *mut u64) {
        use core::sync::atomic::AtomicU64;
        let Backing::File { ino, off, fend, ver } = &v.back else { return };
        // 見張りのあるところ (Guards) は、まわりを写さない
        if off % PGSIZE != 0 || v.guard.is_some() {
            return;
        }
        let (lo, hi) = around(start, v.end, *fend, page_va);
        // ファイルのページの番号で [first, last)。ファイルの終わりより先は写さない
        let first = (off + (lo - start)) / PGSIZE;
        let last = ((off + (hi - start)) / PGSIZE).min(pg_up(ver.1 as usize) / PGSIZE);
        if first >= last {
            return;
        }
        let exec = v.prot & PROT_EXEC != 0;
        let (fs, id) = ino.id();
        let mut n = 0;
        let mut c = PRIV.lock();
        if c.vers.get(&(fs, id)) != Some(ver) {
            return;
        }
        for (k, p) in c.pages.range_mut((fs, id, first)..(fs, id, last)) {
            let va = start + k.2 * PGSIZE - off;
            if va == page_va {
                continue;
            }
            // 同じ PTE の表の中 (まどは表をまたがない)
            let slot = unsafe { AtomicU64::from_ptr(pte.offset((va as isize - page_va as isize) / PGSIZE as isize)) };
            // 再配置のあるページ (Vma::fix) は、キャッシュの 1 枚をそのまま見せない
            if slot.load(Ordering::Acquire) != 0 || v.fix.as_ref().is_some_and(|f| f.has(k.2 * PGSIZE)) {
                continue;
            }
            if exec && !p.synced {
                sync_icache(p.page as usize, PGSIZE);
                p.synced = true;
            }
            kalloc::get(p.page);
            if slot.compare_exchange(0, make_pte(v2p(p.page as usize) as u64, ro(v.prot), false) | PTE_FILE, Ordering::AcqRel, Ordering::Acquire).is_err() {
                kalloc::put(p.page);
                continue;
            }
            n += 1;
        }
        drop(c);
        if n > 0 {
            self.rss[RSS_FILE].fetch_add(n as isize, Ordering::Relaxed);
            FAULT_KIND[10].0.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// 大きなロックなしで、もう写っているページからだけ読む (futex の速い道)。写っていなければ false
    // [lockless]
    pub fn copy_in_nofault(&self, src: usize, dst: &mut [u8]) -> bool {
        self.read_enter();
        let mut ok = true;
        let (mut va, mut done) = (src, 0);
        while done < dst.len() {
            let e = self.walk(va, false).map_or(0, |p| unsafe { core::ptr::read_volatile(p) });
            let len = (PGSIZE - (va & (PGSIZE - 1))).min(dst.len() - done);
            if e & PTE_VALID == 0 || e & PTE_USER == 0 || e & PTE_DEVICE != 0 {
                ok = false;
                break;
            }
            let pa = (e & PTE_ADDR) as usize + (va & (PGSIZE - 1));
            unsafe { core::ptr::copy_nonoverlapping(p2v(pa) as *const u8, dst[done..].as_mut_ptr(), len) };
            done += len;
            va += len;
        }
        self.fast_users.fetch_sub(1, Ordering::SeqCst);
        ok
    }

    /// 大きなロックなしの mremap (syscall::fast): 動かさずに伸ばす (flags 0) もので、伸ばせないと表を読むだけで分かるもの。
    /// 古い場所 [old, old_end) が 1 つの領域に入っていなければ EFAULT、領域の終わりでないか、その先 new_end までに
    /// ほかの領域があれば ENOMEM (sys_mremap と extend と同じ答え)。伸ばせるもの (表を変える) と、だれかが表を変えている
    /// 途中なら None (ふつうの道へ)。Firefox はページを読みこむたびに、1 ページの領域を 2 ページにできるかを何万回も
    /// たずねる (みな ENOMEM)。表は fast_fault と同じく、変える人がいないときだけ読む
    // [lockless]
    pub fn fast_mremap_fail(&self, old: usize, old_end: usize, new_end: usize) -> Option<i64> {
        const EFAULT: i64 = 14;
        const ENOMEM: i64 = 12;
        self.read_enter();
        let r = if self.mutators.load(Ordering::SeqCst) != 0 {
            None
        } else {
            match self.find(old) {
                // 封じた領域はふつうの道で (EPERM)
                Some((_, v)) if v.sealed => None,
                None => Some(-EFAULT),
                Some((_, v)) if v.end < old_end => Some(-EFAULT),
                Some((_, v)) if v.end == old_end && self.vmas.range(old_end..new_end).next().is_none() => None,
                Some(_) => Some(-ENOMEM),
            }
        };
        self.fast_users.fetch_sub(1, Ordering::SeqCst);
        r
    }

    /// 大きなロックなしで表を変えはじめる (fast_map、fast_unmap): fast_users に入ってから mutators を見る (fast_fault と
    /// 同じ: 大きなロックを持って変える側 (mutating、hold) は mutators を増やしてから fast_users が 0 になるのを待つ)。
    /// だれかが変えている途中なら入らずに false
    // [lockless]
    fn fast_enter(&self) -> bool {
        self.read_enter();
        if self.mutators.load(Ordering::SeqCst) == 0 {
            return true;
        }
        self.fast_users.fetch_sub(1, Ordering::SeqCst);
        false
    }

    // [lockless]
    fn fast_leave(&self) {
        self.fast_users.fetch_sub(1, Ordering::SeqCst);
    }

    /// 大きなロックなしでこの表を読みはじめる (fast_users に入る)。スレッドで分けた表をだれかがロックなしで変えている
    /// 途中 (fwriter) なら、入らずに終わるのを待ってから (変える人は、すでに入っている人が出るのを待つだけ)
    // [lockless]
    fn read_enter(&self) {
        let mut w = Wait::new();
        loop {
            self.fast_users.fetch_add(1, Ordering::SeqCst);
            fence(Ordering::SeqCst);
            if self.fwriter.load(Ordering::SeqCst) == 0 {
                return;
            }
            self.fast_users.fetch_sub(1, Ordering::SeqCst);
            while self.fwriter.load(Ordering::SeqCst) != 0 {
                w.spin();
            }
        }
    }

    /// スレッドで分けた表を、大きなロックなしで変えはじめる (fast_map、fast_unmap の threads)。ひとりで変える:
    ///   - fast_users に入ってから mutators を見る (大きなロックを持って変える・読む側 (mutating、hold) とは fast_enter と
    ///     同じくすれちがう)
    ///   - fwriter を立てる (ほかのロックなしの書き手とは、立てられたほうだけが入る。負けたら出て、終わるのを待ってから
    ///     やりなおす)
    ///   - 立ててから、この表のスレッドが大きなロックを持っていないか (smp::bkl_pt) を見る。持っていれば下りて、ふつうの
    ///     道へ (大きなロックの側は bkl_pt を置いてから fwriter を見て待つ: どちらかがかならず相手を見る)。大きなロックの
    ///     側が読む領域の木や、物理アドレスを引いて書いているユーザーのページを、ここで外して返さないため
    ///   - ほかのロックなしで読む人 (read_enter: fast_fault、copy_*_nofault ...) がみな出るのを待つ (新しく来た人は
    ///     fwriter を見て待つ)
    /// これで、変えているあいだ、この表をたどる人はほかにいない (PTE を消して TLB を消せば、ページもテーブルもすぐに
    /// 返せる: 自分だけの表と同じ)。だれかが大きなロックで変えている途中か、大きなロックを持っていれば false
    // [lockless]
    fn write_enter(&self) -> bool {
        let me = self as *const PageTable as usize;
        // 大きなロックの側が終わるのを待つのは 1 度だけ (fast_fault と同じく、すぐにふつうの道へ行くと行列がつづく)
        let mut waited = false;
        let mut w = Wait::new();
        loop {
            if !self.fast_enter() {
                if waited || !spin_until(|| self.mutators.load(Ordering::SeqCst) == 0) {
                    return false;
                }
                waited = true;
                continue;
            }
            if self.fwriter.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
                // ほかのスレッドがロックなしで変えている途中 (すぐ終わる)
                self.fast_leave();
                while self.fwriter.load(Ordering::SeqCst) != 0 {
                    w.spin();
                }
                continue;
            }
            fence(Ordering::SeqCst);
            if crate::smp::bkl_pt() == me {
                self.write_leave();
                if waited || !spin_until(|| crate::smp::bkl_pt() != me) {
                    return false;
                }
                waited = true;
                continue;
            }
            while self.fast_users.load(Ordering::SeqCst) != 1 {
                w.spin();
            }
            return true;
        }
    }

    // [lockless]
    fn write_leave(&self) {
        self.fwriter.store(0, Ordering::Release);
        self.fast_users.fetch_sub(1, Ordering::SeqCst);
    }

    /// 大きなロックなしの mmap (syscall::fast): 名前のない自分だけの (MAP_PRIVATE の) 無名の領域を、hint から空いている
    /// ところに作る (sys_mmap の MAP_FIXED でないものと同じ場所と答え)。スレッドで分けていない表だけ (呼ぶほうが見る):
    /// 同じ表をいっしょに変えうるのは、大きなロックを持ってほかから来るもの (回収のスワップ、procfs: mutating か hold)
    /// だけで、それとは fast_enter ですれちがう。場所がない (ENOMEM) か、だれかが変えている途中なら None (ふつうの道へ)
    // [lockless]
    pub fn fast_map(&mut self, hint: usize, len: usize, prot: u8, noreserve: bool) -> Option<usize> {
        self.fast_map_with(hint, len, prot, noreserve, Backing::Anon, None).ok()
    }

    /// fast_map の、写すもの (back) と名前のあるもの (vm::fast_mmap_file のファイルの写し)。back と name の Rc は、
    /// だれとも分けていない新しいものだけ (動かして領域に入れる)。できなければ返す (呼んだほうが落とす)
    // [lockless]
    pub fn fast_map_with(&mut self, hint: usize, len: usize, prot: u8, noreserve: bool, back: Backing, name: Option<alloc::rc::Rc<Spot>>) -> Result<usize, (Backing, Option<alloc::rc::Rc<Spot>>)> {
        if !self.fast_enter() {
            return Err((back, name));
        }
        let r = self.map_free(hint, len, prot, noreserve, back, name);
        self.fast_leave();
        r
    }

    /// fast_map の、スレッドで分けた表のもの (write_enter でひとりで変える)。next は Mm::mmap_next: 探しはじめる場所を読み、
    /// 作った領域の終わりを書く (どちらも、ひとりで変えているあいだに)
    // [lockless]
    pub fn fast_map_threads(&mut self, next: *mut usize, len: usize, prot: u8, noreserve: bool) -> Option<usize> {
        if !self.write_enter() {
            return None;
        }
        let hint = unsafe { next.read_volatile() };
        let r = self.map_free(hint, len, prot, noreserve, Backing::Anon, None).ok();
        if let Some(va) = r {
            unsafe { next.write_volatile(va + len) };
        }
        self.write_leave();
        r
    }

    /// hint から空いているところに、len バイトの自分だけの (MAP_PRIVATE の) 領域を作る (fast_map のなかみ。呼ぶほうが
    /// fast_enter か write_enter で入っている)
    // [lockless]
    fn map_free(&mut self, hint: usize, len: usize, prot: u8, noreserve: bool, back: Backing, name: Option<alloc::rc::Rc<Spot>>) -> Result<usize, (Backing, Option<alloc::rc::Rc<Spot>>)> {
        let noreserve = noreserve && crate::commit::noreserve();
        let acct = prot & PROT_WRITE != 0 && !noreserve;
        let va = if matches!(back, Backing::Anon) { self.free_area_anon(hint, len) } else { self.free_area(hint, len) };
        match va.checked_add(len) {
            Some(end) if end <= MAXVA && len != 0 && self.has_room(0) && (!acct || crate::commit::surely(len / PGSIZE)) => {
                // 空いているところなので、外すもの (unmap_inner) はない
                self.note(b'm', va, end, prot);
                self.last_end = end;
                self.map_file(&back);
                self.vmas.insert(va, Vma { _seen: Counted::new(&back), end, prot, shared: false, back, name, file: None, wipe: false, droppable: false, dontcopy: false, locked: false, onfault: false, sealed: false, nowrite: false, acct, noreserve, shmem: false, huge: 0, ra: 0, fix: None, guard: None, special: Special::No });
                if acct {
                    self.charge((len / PGSIZE) as isize);
                }
                Ok(va)
            }
            _ => Err((back, name)),
        }
    }

    /// 大きなロックなしの munmap (syscall::fast): [start, end) にかかる領域がみな自分だけの (MAP_PRIVATE の) 無名か
    /// ファイルの写しで、スワップへ出したページがないとき (共有のページとスワップのスロットは大きなロックで守っている)。
    /// ファイルの写しと名前のある領域は、まるごと外すときだけ (分けると Rc を写すことになる)。外した Rc と写しの表の鍵は
    /// drop_unmapped にまかせる。threads でなければスレッドで分けていない表だけ (fast_map と同じ)。ほかのスレッドがいない
    /// ので、PTE を消して TLB を消したら、ロックなしでページを読む CPU は待たずに手放せる (unmap_inner の Gather は quiesce
    /// で fast_users を待つが、ここでは自分がそれ)。ページキャッシュのページも参照を返すだけ。できないものと、だれかが変えている途中なら
    /// None (ふつうの道へ)。threads: スレッドで分けた表 (write_enter でひとりで変える。ほかのスレッドのロックなしの読み
    /// と、大きなロックを持ったこの表のスレッドがいないので、PTE を消して TLB を消せば、ページもテーブルもすぐに返せる)
    // [lockless]
    pub fn fast_unmap(&mut self, start: usize, end: usize, threads: bool) -> Option<()> {
        let (start, end) = (pg_down(start), pg_up(end));
        if start >= end || end > MAXVA || !(if threads { self.write_enter() } else { self.fast_enter() }) {
            return None;
        }
        let r = self.unmap_fast_inner(start, end);
        if threads {
            self.write_leave();
        } else {
            self.fast_leave();
        }
        r
    }

    /// fast_unmap のなかみ (呼ぶほうが fast_enter か write_enter で入っている)
    // [lockless]
    fn unmap_fast_inner(&mut self, start: usize, end: usize) -> Option<()> {
        let whole = |s: usize, v: &Vma| s >= start && v.end <= end;
        // drop_unmapped に渡すものが多ければ、ふつうの道で
        let mut left = 64;
        let plain = self.vmas_in(start, end).all(|(&s, v)| {
            left -= !v.bare() as i32;
            left >= 0
                && !v.shared
                && !v.sealed
                && match v.back {
                    Backing::Anon => v.name.is_none() || whole(s, v),
                    // 開いたものを持つ写し (Vma::file) は、ふつうの道で外す (閉じるのが、外したときになるように: CLOSE の
                    // できごとや flock を外すのを、次に大きなロックを取るときまで遅らせない)
                    Backing::File { .. } => whole(s, v) && v.file.is_none() && UNMAPPED_N.load(Ordering::Relaxed) < UNMAPPED_MAX,
                    Backing::Pages { .. } => false,
                }
        });
        let mut swapped = false;
        if plain {
            // 割り込みを止めたまま終わりまで進むので、テーブルが多ければ、ふつうの道で (cast_off)
            let (mut va, mut n) = (start, 0);
            while self.next_table(&mut va, end).is_some() {
                n += 1;
                // 大きなページは、ふつうの道で (表ごと外す)
                if n > QUICK / 512 || self.huge_slot(va).is_some() {
                    return None;
                }
                va = (va & !(L3_SPAN - 1)) + L3_SPAN;
            }
            self.each_entry(start, end, |_, pte| swapped |= is_swap(unsafe { *pte }));
        }
        if !plain || swapped || !self.can_unmap(start, end) {
            return None;
        }
        self.note(b'u', start, end, 0);
        // 範囲に領域が 1 つもなければ、ページもない (unmap_inner と同じ)
        if self.vmas.range(..end).next_back().is_some_and(|(_, v)| v.end > start) {
            self.split(start);
            self.split(end);
            // Rc を持つもの (ファイル、名前) は、捨てずに drop_unmapped へ
            let (mut gone, mut held, mut ranges) = (0, Vec::new(), Vec::new());
            for (s, v) in self.vmas.extract_if(start..end, |_, _| true) {
                if v.acct {
                    gone += (v.end - s) / PGSIZE;
                }
                if !v.bare() {
                    ranges.extend(v.keys(s));
                    held.push(v);
                }
            }
            self.charge(-(gone as isize));
            let mut pages: Bag<*mut u8> = Bag::new();
            let mut vas = Vas::new();
            self.update_hiwater();
            self.each_entry(start, end, |va, pte| unsafe {
                pages.push(page_of(*pte));
                if *pte & PTE_VALID != 0 {
                    vas.push(va);
                }
                self.set_pte(pte, *pte, 0);
            });
            // PTE を消してから、どの CPU が表を載せているかを見る (flush_va_unlocked と同じ)
            fence(Ordering::SeqCst);
            vas.flush(self.root_pa());
            for p in pages {
                kalloc::put(p);
            }
            // 空になったテーブルも (ほかのスレッドはいないので、TLB を消せば待たずに返せる: ページと同じ)
            let tables = self.unlink_tables(start, end);
            if !tables.is_empty() {
                fence(Ordering::SeqCst);
                flush_all_in(self.root_pa());
                for t in tables {
                    retire_table(t);
                    TABLES.fetch_sub(1, Ordering::Relaxed);
                }
            }
            if !held.is_empty() || !ranges.is_empty() {
                let mut u = UNMAPPED.lock();
                UNMAPPED_N.fetch_add(held.len().max(1), Ordering::Relaxed);
                u.vmas.append(&mut held);
                u.ranges.extend(ranges);
            }
        }
        Some(())
    }

    /// 大きなロックなしで、va から len バイトがみな写っているか (読める) だけを見る (write_fast が、ページを書きかえる前に)
    // [lockless]
    pub fn readable_nofault(&self, va: usize, len: usize) -> bool {
        self.read_enter();
        let end = va.saturating_add(len);
        let mut ok = end <= MAXVA;
        let mut v = va & !(PGSIZE - 1);
        while ok && v < end {
            let e = self.walk(v, false).map_or(0, |p| unsafe { core::ptr::read_volatile(p) });
            ok = e & PTE_VALID != 0 && e & PTE_USER != 0;
            v += PGSIZE;
        }
        self.fast_users.fetch_sub(1, Ordering::SeqCst);
        ok
    }

    /// PTE を消した (TLB も消した) あと、ページを手放す前に: ロックなしで書いている CPU を待つ
    // [lockless]
    fn quiesce(&self) {
        fence(Ordering::SeqCst);
        let mut w = Wait::new();
        while self.fast_users.load(Ordering::SeqCst) != 0 {
            w.spin();
        }
    }

    /// 同じ中身の新しいアドレス空間 (fork)。ページは写さずに共有し、書けるものは COW にする
    pub fn fork(&mut self) -> Option<PageTable> {
        // ゆずっているあいだに領域の組が変われば (ほかのスレッドが、変えるとちゅうで眠っていた)、はじめから、ゆずらずに
        match self.fork_with(self.pages() > QUICK / 4) {
            Err(true) => self.fork_with(false).ok(),
            r => r.ok(),
        }
    }

    /// yields なら、大きなロックを放して、LOOSE_STEP テーブルずつ写す。そのあいだ、ほかのスレッドは待つ (alone): 写したところに書いて
    /// から、まだのところに書いて、子にあとのものだけが見える、ということはない。しくじったら Err (領域の組が変わったからなら true)
    fn fork_with(&mut self, yields: bool) -> Result<PageTable, bool> {
        let _a = self.alone();
        let mut new = PageTable::new().ok_or(false)?;
        new.adopt(self.child_vmas().ok_or(false)?, self).ok_or(false)?;
        let areas = self.areas().ok_or(false)?;
        let shape = self.shape;
        let mut at = (0, 0);
        loop {
            // 装置のページは、持ちぬしの写し (Backing::Pages の hold) と同じときに
            let r = match yields && areas.get(at.0).is_some_and(|a| !a.4) {
                true => match self.outside(|| self.copy_ptes(&new, &areas, &mut at, LOOSE_STEP, true)) {
                    // スワップに出したページか、メモリが足りない: そこは、ロックの中で
                    Copied::Stuck => self.copy_ptes(&new, &areas, &mut at, 1, false),
                    r => r,
                },
                false => self.copy_ptes(&new, &areas, &mut at, LOOSE_STEP, false),
            };
            flush_all_in(self.root_pa());
            self.quiesce();
            match r {
                Copied::Stuck => return Err(false),
                Copied::All => break,
                Copied::More if yields => {
                    crate::proc::give_way();
                    if self.shape != shape {
                        return Err(true);
                    }
                    if crate::proc::try_current().is_some_and(|p| p.killed) {
                        return Err(false);
                    }
                }
                Copied::More => {}
            }
        }
        // そのあいだに、写しているファイルをだれかが切った: 子は、まだだれも見に来ないので、同じところをここで外す。切っているとちゅうなら、
        // その人がもう 1 度みなを見る
        let mut n = 0;
        while let Some(&(id, first, last, how)) = self.dropped.get(n) {
            let mut from = Some(0);
            while let Some(at) = from {
                from = new.drop_some(id, first, last, at, how, &mut false);
                crate::proc::give_way();
            }
            n += 1;
        }
        if self.shape != shape {
            return Err(true);
        }
        crate::cuts::meet(false, true, |id, _, _| self.maps(id));
        Ok(new)
    }

    /// fork した子の表に領域を入れて、その分も約束する (Linux の dup_mmap は領域ごとに見る: 0 と 1 なら、もう親にあるものは
    /// 断らない)。だめなら None (ENOMEM)
    fn adopt(&mut self, vmas: BTreeMap<usize, Vma>, parent: &PageTable) -> Option<()> {
        let pages: usize = vmas.iter().filter(|(_, v)| v.acct).map(|(&s, v)| (v.end - s) / PGSIZE).sum();
        if !crate::commit::noreserve() && !parent.commit_ok(pages) {
            return None;
        }
        self.files.inherit(&parent.files);
        self.nohuge = parent.nohuge;
        self.vmas = vmas;
        self.guards = parent.guards;
        self.charge(pages as isize);
        Some(())
    }

    /// 領域ごとの (先頭, 終わり, prot, 共有か, 装置などカーネルのページか) (fork が PTE を写すときに見るもの。カーネルのページのものを先に)。fork でこわす領域 (wipe) は入れない:
    /// 子は 0 のページから。共有で写したファイル (shmem も) も: 子は、さわったときに写す (Linux の vma_needs_copy)。前は写していて、
    /// fsync や穴あけと重なると、書いた印のつかない書ける写しや、もうないページが、子にのこった (test/forkmap.c)
    // [lockless]
    fn areas(&self) -> Option<Vec<Area>> {
        let mut v = Vec::new();
        crate::heap::room_in(&mut v, self.vmas.len()).ok()?;
        let lent = |v: &Vma| matches!(v.back, Backing::Pages { .. });
        let copied = || self.vmas.iter().filter(|(_, v)| !v.wipe && !v.dontcopy && !(v.shared && matches!(v.back, Backing::File { .. })));
        for first in [true, false] {
            v.extend(copied().filter(|(_, v)| lent(v) == first).map(|(&s, v)| (s, v.end, v.prot, v.shared, first)));
        }
        Some(v)
    }

    /// fork した子に渡す領域 (MADV_DONTFORK のものはのぞく)。mlock は受けつがない (Linux の dup_mmap も VM_LOCKED と
    /// VM_LOCKONFAULT を落とす)
    fn child_vmas(&self) -> Option<BTreeMap<usize, Vma>> {
        crate::heap::may(self.vmas.len() * core::mem::size_of::<Vma>()).ok()?;
        // (collect は、並べなおすための大きなひとかたまりを取る)
        let mut new = self.vmas.clone();
        new.retain(|_, v| {
            (v.locked, v.onfault) = (false, false);
            // 中身を写さない領域は、見張りも写さない (Linux は dup_mmap の copy_page_range で写すので)
            if v.wipe && let Some(g) = &mut v.guard {
                g.0.clear();
            }
            !v.dontcopy
        });
        Some(new)
    }

    /// /proc/PID/status と statm の数 (Linux の task_mem。ページの数): [RssAnon, RssFile, RssShmem, VmData, VmStk, VmExe,
    /// VmLib, VmPTE, VmSwap, ファイルの写しの (はじめ, 終わり) は別に]。stack をふくむ領域が VmStk、私有で書けるほかの領域が
    /// VmData、実行できて書けない領域のうち exe (動かしているプログラム) のものが VmExe、ほかが VmLib (vDSO も)。
    /// RssFile はページキャッシュのページを写しているもの、RssShmem は共有メモリ (Vma::shmem)、ほかは RssAnon (数えておいたもの:
    /// recount)。カーネルと装置のページは数えない (Linux の VM_PFNMAP)。VmPTE は根より下のテーブルのページ
    pub fn status_mem(&self, stack: usize, exe: &Spot) -> [usize; 9] {
        let mut m = [self.rss_of(RSS_ANON), self.rss_of(RSS_FILE), self.rss_of(RSS_SHMEM), 0, 0, 0, 0, 0, self.rss_of(RSS_SWAP)];
        for (&s, v) in &self.vmas {
            let pages = (v.end - s) / PGSIZE;
            let is_stack = s <= stack && stack < v.end;
            let (w, x) = (v.prot & PROT_WRITE != 0, v.prot & PROT_EXEC != 0);
            if is_stack {
                m[4] += pages;
            } else if w && !v.shared {
                m[3] += pages;
            }
            if x && !w && !is_stack {
                if v.name.as_deref().is_some_and(|n| n.same(exe)) {
                    m[5] += pages;
                } else {
                    m[6] += pages;
                }
            }
        }
        fn tables(t: *mut u64, level: usize) -> usize {
            if level >= 3 {
                return 0;
            }
            let mut n = 0;
            for i in 0..entries(level) {
                let e = unsafe { *t.add(i) };
                if e & PTE_VALID != 0 {
                    n += 1 + tables(table_at(e), level + 1);
                }
            }
            n
        }
        m[7] = if self.root.is_null() { 0 } else { tables(self.root, ROOT_LEVEL) };
        m
    }

    /// 動かしているプログラムの写し (Linux の start_code、end_code、start_data、end_data のかわり): exe のパスの領域の
    /// うち、実行できるもののはじめと終わり、書けるもののはじめと終わり
    pub fn exe_ranges(&self, exe: &Spot) -> (usize, usize, usize, usize) {
        let (mut sc, mut ec, mut sd, mut ed) = (usize::MAX, 0, 0, 0);
        for (&s, v) in &self.vmas {
            if !v.name.as_deref().is_some_and(|n| n.same(exe)) {
                continue;
            }
            if v.prot & PROT_EXEC != 0 {
                sc = sc.min(s);
                ec = ec.max(v.end);
            } else if v.prot & PROT_WRITE != 0 {
                if sd == 0 {
                    sd = s;
                }
                ed = ed.max(v.end);
            }
        }
        if sc == usize::MAX {
            sc = 0;
        }
        (sc, ec, sd, ed)
    }

    /// mincore (Linux の do_mincore): start から n ページの、ページがあるか (1) ないか (0)。あるのは PTE にページのあるもの
    /// (PROT_NONE にしたものも) と、ファイルの写しでページキャッシュにあるもの。スワップへ出したものと装置のページは 0。
    /// 書けないファイル (持ち主でもない: may_write が false) の写しはみな 1 (Linux の can_do_mincore: ほかの人のページ
    /// キャッシュをのぞかせない)。領域のないところに来たら、そこまでを返して true (呼ぶほうは ENOMEM)
    pub fn mincore(&self, start: usize, n: usize, may_write: impl Fn(&InodeRef) -> bool) -> (Vec<u8>, bool) {
        let mut out = Vec::with_capacity(n);
        let mut va = start;
        while out.len() < n {
            let Some((s, v)) = self.find(va) else { return (out, true) };
            let vend = v.end.min(start + n * PGSIZE);
            let all = match &v.back {
                Backing::File { ino, .. } => !may_write(ino),
                _ => false,
            };
            while va < vend {
                let e = self.entry(va);
                let have = all
                    || match &v.back {
                        Backing::Pages { .. } => false,
                        _ if has_page(e) => true,
                        Backing::File { ino, off, .. } if e == 0 => {
                            let foff = off + (va - s);
                            let key = file_key(ino, foff);
                            PRIV.lock().pages.contains_key(&key) || shared_file().contains_key(&key) || ino.resident(foff).unwrap_or(false)
                        }
                        _ => false,
                    };
                out.push(have as u8);
                va += PGSIZE;
            }
        }
        (out, false)
    }

    /// [start, end) を封じる (Linux の do_mseal: はじめに見て、すきまがあれば ENOMEM でどこも封じない)
    pub fn seal(&mut self, start: usize, end: usize) -> Result<(), i64> {
        const ENOMEM: i64 = 12;
        let _m = self.mutating();
        let mut va = start;
        while va < end {
            let Some((_, v)) = self.find(va) else { return Err(-ENOMEM) };
            va = v.end;
        }
        if !self.can_cut(start, end) {
            return Err(-ENOMEM);
        }
        self.split(start);
        self.split(end);
        for v in self.vmas.range_mut(start..end).map(|(_, v)| v) {
            v.sealed = true;
        }
        Ok(())
    }

    /// [start, end) に封じた領域があるか (外す・変える前に: Linux の can_modify_mm)
    pub fn sealed_in(&self, start: usize, end: usize) -> bool {
        start < end && self.vmas_in(start, end).any(|(_, v)| v.sealed)
    }

    /// [start, end) の、書けるようにできない領域 (nowrite) のうち、いちばん前のもののはじまり
    pub fn nowrite_in(&self, start: usize, end: usize) -> Option<usize> {
        if start >= end {
            return None;
        }
        self.vmas_in(start, end).find(|(_, v)| v.nowrite).map(|(s, _)| start.max(*s))
    }

    /// [start, end) を prot にするとき、PR_SET_MDWE が断るはじめの番地 (Linux の map_deny_write_exec): 書けて実行もできるようにする
    /// か、実行できなかったところを実行できるようにする。すき間まで
    pub fn mdwe_in(&self, start: usize, end: usize, prot: u8) -> Option<usize> {
        if prot & PROT_EXEC == 0 {
            return None;
        }
        let mut va = start;
        while va < end {
            let (_, v) = self.find(va)?;
            if prot & PROT_WRITE != 0 || v.prot & PROT_EXEC == 0 {
                return Some(va);
            }
            va = v.end;
        }
        None
    }

    /// 書けて実行もできる領域があるか (スタックのほかに)
    pub fn has_wx(&self, stack: usize) -> bool {
        self.vmas.iter().any(|(&s, v)| v.prot & (PROT_WRITE | PROT_EXEC) == PROT_WRITE | PROT_EXEC && !(s..v.end).contains(&stack))
    }

    /// start から始まる領域を、あとからも書けるようにできないものに
    pub fn set_nowrite(&mut self, start: usize) {
        if let Some(v) = self.vmas.get_mut(&start) {
            v.nowrite = true;
        }
    }

    /// [start, end) に、封じた読むだけの私有の無名の領域があるか (捨てる madvise を断る: Linux の is_ro_anon)
    pub fn sealed_ro_anon_in(&self, start: usize, end: usize) -> bool {
        start < end && self.vmas_in(start, end).any(|(_, v)| v.sealed && matches!(v.back, Backing::Anon) && !v.shared && v.prot & PROT_WRITE == 0)
    }

    /// mlock をかけた領域のページの数 (Linux の mm->locked_vm: /proc の VmLck)
    pub fn locked_pages(&self) -> usize {
        self.vmas.iter().filter(|(_, v)| v.locked).map(|(&s, v)| (v.end - s) / PGSIZE).sum()
    }

    /// [start, end) のうち、もう mlock をかけたページの数 (Linux の count_mm_mlocked_page_nr)
    pub fn locked_in(&self, start: usize, end: usize) -> usize {
        if end <= start {
            return 0;
        }
        self.vmas_in(start, end).filter(|(_, v)| v.locked).map(|(&s, v)| (v.end.min(end) - s.max(start)) / PGSIZE).sum()
    }

    /// mlock をかけない領域 (Linux の mlock_fixup が飛ばすもの: 装置のページ (VM_PFNMAP / VM_IO)、MAP_DROPPABLE)
    fn unlockable(v: &Vma) -> bool {
        matches!(v.back, Backing::Pages { .. }) || v.droppable
    }

    /// [start, end) の領域に mlock をかける・外す (Linux の apply_vma_lock_flags と mlock_fixup)。start に領域がなければ
    /// ENOMEM。すきまに来たら、そこまでのものは変えて ENOMEM。かけない領域 (unlockable) はそのまま
    pub fn set_locked(&mut self, start: usize, end: usize, locked: bool, onfault: bool) -> Result<(), i64> {
        const ENOMEM: i64 = 12;
        let _m = self.mutating();
        let onfault = locked && onfault;
        let mut va = start;
        while va < end {
            let Some((_, v)) = self.find(va) else { return Err(-ENOMEM) };
            let piece = v.end.min(end);
            if !Self::unlockable(v) && (v.locked != locked || v.onfault != onfault) {
                if !self.can_cut(va, piece) {
                    return Err(-ENOMEM);
                }
                self.split(va);
                self.split(piece);
                if let Some(v) = self.vmas.get_mut(&va) {
                    v.locked = locked;
                    v.onfault = onfault;
                }
            }
            va = piece;
        }
        Ok(())
    }

    /// すべての領域に mlock をかける・外す (mlockall の MCL_CURRENT、munlockall)
    pub fn set_locked_all(&mut self, locked: bool, onfault: bool) {
        let _m = self.mutating();
        for v in self.vmas.values_mut() {
            if !Self::unlockable(v) {
                v.locked = locked;
                v.onfault = locked && onfault;
            }
        }
    }

    /// mlock をかけたところのページを先に写す (Linux の __mm_populate と populate_vma_page_range)。領域のないところ、
    /// 装置のページ、ONFAULT の領域は飛ばす。私有で書ける領域は書いて (COW を分けて)、ほかは読んで (実行だけのものは
    /// 実行として) 写す。写せなければ (PROT_NONE など) false (ignore_errors ならその領域を飛ばして続ける)
    pub fn populate_locked(&mut self, start: usize, end: usize, ignore_errors: bool) -> bool {
        let mut va = start;
        while va < end && !crate::proc::current().killed {
            let Some((_, v)) = self.find(va) else {
                match self.vmas.range(va..end).next() {
                    Some((&s, _)) => {
                        va = s;
                        continue;
                    }
                    None => break,
                }
            };
            let vend = v.end.min(end);
            if matches!(v.back, Backing::Pages { .. }) || v.onfault {
                va = vend;
                continue;
            }
            let write = v.prot & PROT_WRITE != 0 && !v.shared;
            let exec = v.prot & PROT_READ == 0 && v.prot & PROT_EXEC != 0;
            let none = v.prot & (PROT_READ | PROT_WRITE | PROT_EXEC) == 0;
            while va < vend && !crate::proc::current().killed {
                let ok = !none && {
                    let e = self.entry(va);
                    (e & PTE_VALID != 0 && e & PTE_USER != 0 && (!write || writable(e)))
                        || self.huge_wanted(va) && self.put_huge_at(va)
                        || self.fault(va, write, exec).is_ok()
                };
                if !ok {
                    if !ignore_errors {
                        return false;
                    }
                    va = vend;
                    break;
                }
                va += PGSIZE;
                crate::proc::copied_page();
            }
        }
        true
    }

    /// start から始まる領域を、fork した子に中身を写さないものに (MAP_DROPPABLE)
    pub fn set_wipe(&mut self, start: usize) {
        if let Some(v) = self.vmas.get_mut(&start) {
            v.wipe = true;
            v.droppable = true;
        }
    }

    /// madvise の領域ごとのもの (Linux の madvise_walk_vmas): [start, end) の領域をみな check で見て (だめならそのエラー)、
    /// 範囲の端で分けてから apply する。写していないところがあれば true (呼ぶほうは写したところにしてから ENOMEM)。
    /// 分けると max_map_count をこえるなら EAGAIN (Linux の madvise_vma_behavior の ENOMEM → EAGAIN)
    pub fn advise(&mut self, start: usize, end: usize, check: impl Fn(&Vma) -> Result<(), i64>, mut apply: impl FnMut(&mut Vma)) -> Result<bool, i64> {
        let _m = self.mutating();
        let gap = self.check_areas(start, end, check)?;
        if !self.can_cut(start, end) {
            return Err(-11);
        }
        self.split(start);
        self.split(end);
        for (_, v) in self.vmas.range_mut(start..end) {
            apply(v);
        }
        Ok(gap)
    }

    /// advise の、領域の印を変えないもの (DONTNEED など): 見るだけで、分けない (くりかえす madvise で領域がふえないように)
    pub fn check_areas(&self, start: usize, end: usize, check: impl Fn(&Vma) -> Result<(), i64>) -> Result<bool, i64> {
        // (process_madvise の相手は、大きなロックなしで領域を変えていることがある)
        let _h = self.hold();
        let mut gap = false;
        let mut va = start;
        while va < end {
            match self.find(va) {
                Some((_, v)) => {
                    check(v)?;
                    va = v.end;
                }
                None => {
                    gap = true;
                    match self.vmas.range(va..).next() {
                        Some((&s, _)) if s < end => va = s,
                        _ => break,
                    }
                }
            }
        }
        Ok(gap)
    }

    /// [start, end) の、ファイルを写した領域のところ (ファイル, ファイルの off, 長さ)。MADV_WILLNEED がそのファイルに
    /// 先読みを頼む (Linux の madvise_willneed の vfs_fadvise)
    pub fn file_parts(&self, start: usize, end: usize) -> Vec<(InodeRef, usize, usize)> {
        let _h = self.hold();
        let first = self.vmas.range(..=start).next_back().filter(|(_, v)| v.end > start).map_or(start, |(&s, _)| s);
        let mut parts = Vec::new();
        for (&s, v) in self.vmas.range(first..end) {
            if let Backing::File { ino, off, .. } = &v.back {
                let (a, b) = (s.max(start), v.end.min(end));
                parts.push((ino.clone(), off + (a - s), b - a));
            }
        }
        parts
    }

    /// [start, end) のページを写しておく (MADV_POPULATE_READ / WRITE。Linux の madvise_populate)。写していないところか
    /// メモリが足りなければ ENOMEM、ファイルの終わりより先など SIGBUS になるところは EFAULT (そこまでは写す)
    pub fn populate(&mut self, start: usize, end: usize, write: bool) -> Result<(), i64> {
        const EINTR: i64 = 4;
        const ENOMEM: i64 = 12;
        const EFAULT: i64 = 14;
        for va in (start..end).step_by(PGSIZE) {
            if self.user_page(va, write, false, true).is_none() && !(self.huge_wanted(va) && self.put_huge_at(va)) {
                match self.fault(va, write, false) {
                    Ok(()) => {}
                    Err(FaultErr::Bus | FaultErr::Access | FaultErr::Guard) => return Err(-EFAULT),
                    Err(_) => return Err(-ENOMEM),
                }
            }
            crate::proc::copied_page();
            if crate::proc::current().killed {
                return Err(-EINTR);
            }
        }
        Ok(())
    }

    /// fork: areas[at.0..] の、番地 at.1 からの PTE を、L3 のテーブル tables こぶんまで new へ写す (private の領域は両方とも COW に)。
    /// TLB は呼ぶほうが消す。unlocked (大きなロックの外) なら、スワップへ出したページ (swap.rs は大きなロックの中) にあたったら Stuck。
    /// それまでに写したものは new を捨てれば返る
    // [lockless]
    fn copy_ptes(&self, new: &PageTable, areas: &[Area], at: &mut (usize, usize), tables: usize, unlocked: bool) -> Copied {
        let mut left = tables;
        while let Some(&(s, e, prot, shared, _)) = areas.get(at.0) {
            let mut va = at.1.max(s);
            while let Some(from) = self.next_table(&mut va, e) {
                if left == 0 {
                    at.1 = va;
                    return Copied::More;
                }
                left -= 1;
                let stop = e.min((va & !(L3_SPAN - 1)) + L3_SPAN);
                let mut from = from;
                if huge::any()
                    && let Some(slot) = self.huge_slot(va)
                {
                    // 大きなページは、大きいまま分ける (領域が窓のみなをふくむなら)
                    if stop - va == L3_SPAN && self.share_huge(new, va, slot) {
                        va = stop;
                        continue;
                    }
                    from = self.small(va);
                }
                let mut to = core::ptr::null_mut::<u64>();
                while va < stop {
                    let i = index(va, 3);
                    // SAFETY: from は va の L3 のテーブルで、この表を使っているあいだ (fast_users か、mutating) なくならない
                    let pte = unsafe { from.add(i) };
                    let e = unsafe { *pte };
                    if has_page(e) || is_swap(e) {
                        // 行き先のテーブルは、写すものがあってから
                        if to.is_null() {
                            let Some(p) = new.walk(va, true) else {
                                at.1 = va;
                                return Copied::Stuck;
                            };
                            to = unsafe { p.sub(i) };
                        }
                        if !self.copy_pte(new, pte, unsafe { to.add(i) }, prot, shared, unlocked) {
                            at.1 = va;
                            return Copied::Stuck;
                        }
                    }
                    va += PGSIZE;
                }
            }
            *at = (at.0 + 1, 0);
        }
        Copied::All
    }

    /// ページかスロットのある PTE 1 つを、子の表の to へ
    // [lockless]
    #[inline]
    fn copy_pte(&self, new: &PageTable, pte: *mut u64, to: *mut u64, prot: u8, shared: bool, unlocked: bool) -> bool {
        // SAFETY: pte はこの表の、to は子の表の L3 の項目
        unsafe {
            if is_swap(*pte) {
                if unlocked {
                    return false;
                }
                // スワップのスロットも共有する (先に読み戻した方が自分のページを作る)
                // lockless-ok: unlocked なら上でやめる。ここは大きなロックの中だけ
                swap::dup(slot_of(*pte));
            } else if *pte & PTE_DEVICE != 0 {
            } else if !shared && pins(page_of(*pte)) != 0 {
                // 装置に見せているページは、子のほうを今写す (Linux の copy_present_page): COW にすると、親が書いたときに
                // 親のページが、装置の見ているものと分かれてしまう
                if unlocked {
                    return false;
                }
                // lockless-ok: unlocked なら上でやめる
                let Some(mine) = self.alloc_page(&mut Sleepy::default()).and_then(|p| charged(p).ok()) else { return false };
                core::ptr::copy_nonoverlapping(page_of(*pte), mine, PGSIZE);
                if prot & PROT_EXEC != 0 {
                    sync_icache(mine as usize, PGSIZE);
                }
                new.set_pte(to, 0, make_pte(v2p(mine as usize) as u64, prot, false));
                return true;
            } else {
                kalloc::get(page_of(*pte));
                // 共有の領域はそのまま (書いた印はページの表にある)。private は COW に
                if !shared {
                    *pte = remake_pte(*pte, prot, false);
                }
            }
            new.set_pte(to, 0, *pte);
        }
        true
    }

    /// fork の前半を大きなロックの外で (syscall::fast から、自分だけの表に): PTE を写した新しい表 (領域はまだ空) を作る。
    /// clone は大きなロックを取ってから、領域 (ファイルの Rc) を写して使う (fork_from)。fork で大きなロックを持つ時間の
    /// 半分ほどが PTE を写す時間だった (4 つの CPU で 1 回 75 µs ほど)。表を変えている人 (mutators) がいる、スワップへ出した
    /// ページがある、メモリが足りないときは None (大きなロックの中の fork で)。そのあいだに大きなロックを持ってこの表を
    /// 変えたり読んだりするもの (スワップの追い出し、/proc) は、fast_users が 0 になるのを待つ (quiesce)
    // [lockless]
    pub fn prefork(&mut self) -> Option<Prefork> {
        // 割り込みを止めたまま、ひと息に写すので、小さなものだけ。大きければ、大きなロックの道で、ゆずりながら (fork_with)
        if self.pages() > QUICK {
            return None;
        }
        // 入る前に見る: このあとに変えはじめた人は、mutators のあとに edits を増やす
        let edits = self.edits.load(Ordering::SeqCst);
        if !self.fast_enter() {
            return None;
        }
        let r = PageTable::new().and_then(|new| {
            if self.uneven.load(Ordering::SeqCst) != 0 {
                return None;
            }
            let areas = self.areas()?;
            let ok = matches!(self.copy_ptes(&new, &areas, &mut (0, 0), usize::MAX, true), Copied::All);
            // 親の PTE を書きこみ禁止にしたので、しくじっても消す
            fence(Ordering::SeqCst);
            flush_all_in(self.root_pa());
            ok.then_some(Prefork { pt: new, edits, areas })
        });
        self.fast_leave();
        r
    }

    /// prefork で作っておいた表を使って fork を終える (大きなロックの中で)。ロックを待つあいだに、だれかがこの表を変えていれば
    /// (ファイルの切りつめ、穴あけ、スワップ) 捨てて、いつもの fork
    pub fn fork_from(&mut self, pre: Prefork) -> Option<PageTable> {
        if self.edits.load(Ordering::SeqCst) != pre.edits || self.areas()? != pre.areas {
            drop(pre);
            return self.fork();
        }
        let mut new = pre.pt;
        new.adopt(self.child_vmas()?, self)?;
        Some(new)
    }

    /// この CPU に載っていなければ載せる。同じアドレス空間のスレッドへの切りかえでは、TTBR0 も TLB もそのまま
    /// (Linux も同じ mm なら switch_mm しない)。載っている印は、ページ表を捨てるときに消す (Drop) ので、同じ場所に
    /// 作りなおされた別のページ表をまちがえない
    pub fn activate_lazy(&self) {
        if ACTIVE_ROOT[crate::smp::id()].load(Ordering::Relaxed) != self.root_pa() {
            self.activate();
        }
    }

    pub fn activate(&self) {
        let a = &ACTIVE_ROOT[crate::smp::id()];
        a.store_mb(SWITCHING);
        set_user_root(self.root_pa());
        a.store(self.root_pa(), Ordering::Release);
        // ほかのアドレス空間へ: Spectre v2 のファームウェアの手当て (Linux の switch_mm の arm64_apply_bp_hardening)
        crate::cpuvuln::bp_harden();
    }

    /// 領域の大きさの合計 (/proc の VmSize)
    pub fn vsize(&self) -> usize {
        self.vmas.iter().map(|(&s, v)| v.end - s).sum()
    }

    /// RLIMIT_AS と RLIMIT_DATA のための大きさ (バイト): [領域の合計、書けるプライベートのもの (stack の領域はのぞく:
    /// Linux の data_vm、/proc の VmData)、[s, e) と重なるところ、そのうち書けるプライベートのもの、書けないプライベートの
    /// もの]
    pub fn rlimit_usage(&self, s: usize, e: usize, stack: usize) -> [usize; 5] {
        let mut u = [0usize; 5];
        for (&vs, v) in &self.vmas {
            let len = v.end - vs;
            let data = v.prot & PROT_WRITE != 0 && !v.shared && !(vs <= stack && stack < v.end);
            let over = e.min(v.end).saturating_sub(s.max(vs));
            u[0] += len;
            u[2] += over;
            if data {
                u[1] += len;
                u[3] += over;
            } else if !v.shared && v.prot & PROT_WRITE == 0 {
                u[4] += over;
            }
        }
        u
    }

    // ---- スワップ ----

    /// clock の針から、追い出せるページを want 枚までスワップへ書き出す。追い出した数を返す。
    /// 見たページの AF が立っていれば落とすだけ (次に回ってきたときまで触れられなければ追い出す)
    /// 写しているファイルのページで、しばらく触れていないものを外す (Linux もメモリが足りなければファイルのページから
    /// 捨てる: ディスクにあるので、書いていなければ書き出さずに捨てられる)。選ぶのは swap_out と同じ clock: AF の
    /// 立っているものは落とすだけ、次に見てまだ落ちていれば外す。外すのは、写しの表にあって書いていないページ (穴の 0 の
    /// ページも) と、MAP_PRIVATE で書きこみ禁止のまま写したページキャッシュのページ (同じ鍵の同じページ) だけ。
    /// 外したページは、ほかに写しているものがなければ、その場で捨てる (写しの表は release_shared、ページキャッシュと
    /// ファイルシステムのキャッシュは drop_unmapped_pages)。次に触れればフォルトで読みなおす。前は写しているあいだ捨てなかったので、3.4 GB の
    /// モデルを写した llama-server が RAM を使いきり、init のスタックのページも取れずにカーネルが止まった。
    /// 1 回に見る PTE は want の 64 倍まで (大きな写しの AF を落とすだけで長くかからないように。続きは針から)。1 枚も
    /// 外さずにそこで止まった (まだ見るところがある) なら true。only が 0 でなければ、その memory の入れものと子孫が charge したページだけ
    /// (Linux の入れものの LRU)。前は、よその入れものにつけた、自分のプログラムのページまで捨てて、memory.high をこえているあいだ、
    /// 読みなおすたびに 2 秒待った
    pub fn reclaim_file(&mut self, want: usize, only: u16) -> bool {
        let _m = self.mutating();
        let hand = self.fclock;
        let file = |v: &Vma| matches!(v.back, Backing::File { .. }) && !v.locked && !v.shmem;
        // ファイルを写した領域を、針のところから一周 (領域の先頭, 見はじめ, 終わり)
        let mut ranges = Bag::new();
        for (&s, v) in &self.vmas {
            if file(v) && v.end > hand {
                ranges.push((s, s.max(hand), v.end));
            }
        }
        for (&s, v) in &self.vmas {
            if file(v) && s < hand {
                ranges.push((s, s, v.end.min(hand)));
            }
        }
        // (PTE, 外す前の PTE, 鍵, 写しの表のものか)
        let mut victims: Vec<(*mut u64, u64, FileKey, bool)> = Vec::new();
        let (mut aged, mut next, mut seen) = (false, 0, 0);
        let budget = want * 64;
        for (vs, s, e) in ranges {
            let v = &self.vmas[&vs];
            let Backing::File { ino, off, .. } = &v.back else { continue };
            let shared = v.shared;
            self.each_pte(s, e, |va, pte| unsafe {
                if victims.len() >= want || seen >= budget {
                    return;
                }
                seen += 1;
                next = va + PGSIZE;
                let ent = *pte;
                if ent & PTE_VALID == 0 || writable(ent) {
                    return;
                }
                if only != 0 && !crate::memcg::descends(crate::memcg::owner(page_of(ent)), only) {
                    return;
                }
                // 使われているページは、どの表のものかを見なくてよい (みな使われていれば、ほとんどがこれ)
                if ent & PTE_AF != 0 && ent & PTE_KIND == PTE_FILE {
                    *pte = ent & !PTE_AF;
                    aged = true;
                    return;
                }
                let page = page_of(ent);
                let key = file_key(ino, off + (va - vs));
                // 穴の 0 のページは、MAP_PRIVATE でも写しの表のもの (hole_page)
                let table = shared_file().get(&key).is_some_and(|c| c.page == page && !c.dirty);
                if !table && (shared || PRIV.lock().pages.get(&key).is_none_or(|p| p.page != page)) {
                    return;
                }
                if ent & PTE_AF != 0 {
                    *pte = ent & !PTE_AF;
                    aged = true;
                } else {
                    victims.push((pte, ent, key, table));
                }
            });
            if victims.len() >= want || seen >= budget {
                break;
            }
        }
        // 一周したら針は先頭へ
        self.fclock = if victims.len() >= want || seen >= budget { next } else { 0 };
        for &(pte, ent, ..) in &victims {
            self.set_pte(pte, ent, 0);
        }
        // PTE を外してから (ほかの CPU のスレッドがもう触れないようにして) 参照を返す
        if aged || !victims.is_empty() {
            flush_all(self.root_pa());
            self.quiesce();
        }
        let keys: Vec<FileKey> = victims.iter().filter(|v| v.3).map(|v| v.2).collect();
        let gone: Vec<(FileKey, *mut u8)> = victims.iter().map(|v| (v.2, page_of(v.1))).collect();
        for &(_, page) in &gone {
            kalloc::put(page);
        }
        release_shared(&keys, false);
        drop_unmapped_pages(&gone);
        victims.is_empty() && seen >= budget
    }

    /// reclaim_file を、1 枚でも外すか、みな 2 周見るまで (はじめの周は、AF を落とすだけのことが多い)。前は、写したページが
    /// 1 回に見る数より多くてみな使われていると、空けられるものはないとみて、いちばん大きいものを殺すことがあった。
    fn reclaim_file_all(&mut self, want: usize, only: u16) {
        let mut ends = 0;
        while ends < 3 {
            let from = self.fclock;
            if !self.reclaim_file(want, only) {
                return;
            }
            ends += (self.fclock <= from) as u32;
        }
    }

    pub fn swap_out(&mut self, want: usize) -> usize {
        self.swap_out_of(want, 0)
    }

    /// swap_out の、memory の入れもの only (0 でなければ) と子孫が charge したページだけのもの (入れものの中の回収)。
    /// スロットはページの持ち主の入れものに charge し (memory.swap.current)、memory.swap.max をこえるページは追い出さない
    /// 追い出したページが空くのは、書き終わってから (swap.rs の kswapd0)。答えは、追い出した数
    pub fn swap_out_of(&mut self, want: usize, only: u16) -> usize {
        let want = want.min(swap::room());
        if want == 0 {
            return 0;
        }
        let _m = self.mutating();
        // 自分だけの領域を、針のところから一周
        let mut ranges = Bag::new();
        let hand = self.clock;
        for (&s, v) in &self.vmas {
            if !v.shared && !v.locked && v.end > hand {
                ranges.push((s.max(hand), v.end));
            }
        }
        for (&s, v) in &self.vmas {
            if !v.shared && !v.locked && s < hand {
                ranges.push((s, v.end.min(hand)));
            }
        }
        let mut victims = Vec::new();
        let mut aged = false;
        let mut next = 0;
        'all: for (s, e) in ranges {
            let mut at = s;
            while self.next_table(&mut at, e).is_some() {
                let s = at;
                at = e.min((s & !(L3_SPAN - 1)) + L3_SPAN);
                if self.age_huge(s, only) {
                    (aged, next) = (true, at);
                    continue;
                }
                self.each_pte(s, at, |va, pte| unsafe {
                    if victims.len() >= want {
                        return;
                    }
                    let e = *pte;
                    // PROT_NONE のものや、fork や vDSO で共有しているものは追い出さない
                    if e & PTE_VALID == 0 || kalloc::refs(page_of(e)) != 1 {
                        return;
                    }
                    if only != 0 && !crate::memcg::descends(crate::memcg::owner(page_of(e)), only) {
                        return;
                    }
                    if e & PTE_AF != 0 {
                        *pte = e & !PTE_AF;
                        aged = true;
                    } else {
                        victims.push((va, pte, e));
                    }
                    next = va + PGSIZE;
                });
                if victims.len() >= want {
                    break 'all;
                }
            }
        }
        // 一周したら針は先頭へ
        self.clock = if victims.len() >= want { next } else { 0 };
        self.put_out(&victims, aged)
    }

    /// 選んだページ (番地、PTE の場所、中身) をスワップへ。空きがなくなれば、そこまで。aged は、アクセスフラグを落としたものがあるか
    fn put_out(&self, victims: &[(usize, *mut u64, u64)], aged: bool) -> usize {
        // PTE を外してから (ほかの CPU のスレッドがもう触れないようにして) 書き出す
        let mut out = Vec::new();
        for &(_, pte, e) in victims {
            let Some(slot) = swap::alloc() else { break };
            let owner = crate::memcg::owner(page_of(e));
            if !swap::charge(slot, owner) {
                swap::free(slot);
                continue;
            }
            self.set_pte(pte, e, swap_pte(slot));
            out.push((e, slot, owner));
        }
        if aged || !out.is_empty() {
            flush_all(self.root_pa());
            self.quiesce();
        }
        let n = out.len();
        for (e, slot, owner) in out {
            swap::put(slot, page_of(e));
            if owner != 0 {
                crate::memcg::vm_event(owner, crate::memcg::V_PSWPOUT, 1);
            }
        }
        if n > 0 {
            swap::kick();
        }
        n
    }

    /// [from, end) の、共有でない領域のページを、もう使わないものとして (MADV_COLD: アクセスフラグを落とすので、回収は先にここから)。out なら
    /// (MADV_PAGEOUT)、ほかにだれも使っていない無名のページを、いまスワップへ出す。スワップがなければ何もしない
    pub fn cool(&mut self, from: usize, end: usize, out: bool) -> Result<(), i64> {
        let mut at = self.cool_some(from, end, out);
        while let Some(va) = at {
            // 書くのを待っているものがいっぱいなら、空くまで
            if swap::room() == 0 && !swap::wait_out() {
                break;
            }
            crate::proc::give_way();
            self.undisturbed()?;
            at = self.cool_some(va, end, out);
        }
        Ok(())
    }

    /// LOOSE_STEP テーブル見たか、いま出せるだけ (swap::room) 出したら、つづきの番地
    fn cool_some(&mut self, from: usize, end: usize, out: bool) -> Option<usize> {
        if !swap::has_room() {
            return None;
        }
        let _m = self.mutating();
        let (room, mut victims, mut aged, mut left, mut next) = (swap::room(), Vec::new(), false, LOOSE_STEP, None);
        'all: for (&s, v) in self.vmas_in(from, end).filter(|(_, v)| !v.shared && !v.locked) {
            let (mut va, stop) = (s.max(from), v.end.min(end));
            while let Some(t) = self.next_table(&mut va, stop) {
                if left == 0 {
                    next = Some(va);
                    break 'all;
                }
                left -= 1;
                if !out && stop - va >= L3_SPAN && self.cold_huge(va) {
                    (aged, va) = (true, va + L3_SPAN);
                    continue;
                }
                let t = if huge::any() { self.small(va) } else { t };
                while va < stop {
                    // SAFETY: t は va の L3 のテーブル (mutating のあいだ、ほかはだれも変えない)
                    let pte = unsafe { t.add(index(va, 3)) };
                    let e = unsafe { *pte };
                    if e & PTE_VALID != 0 && e & PTE_DEVICE == 0 {
                        if out && kalloc::refs(page_of(e)) == 1 {
                            if victims.len() >= room {
                                next = Some(va);
                                break 'all;
                            }
                            victims.push((va, pte, e));
                        } else if !out && e & PTE_AF != 0 {
                            unsafe { *pte = e & !PTE_AF };
                            aged = true;
                        }
                    }
                    va += PGSIZE;
                    if va & (L3_SPAN - 1) == 0 {
                        break;
                    }
                }
            }
        }
        self.put_out(&victims, aged);
        next
    }

    /// va から先の、スワップの区画 area に追い出したページのスロットを、max こまで out に。もっとあれば、次の番地 (swapoff)
    pub fn swapped_in_area(&self, area: usize, va: usize, max: usize, out: &mut Vec<Slot>) -> Option<usize> {
        let mut next = None;
        for (&s, v) in self.vmas.iter().filter(|(_, v)| v.end > va) {
            self.each_entry(s.max(va), v.end, |at, pte| {
                let e = unsafe { *pte };
                if next.is_some() || !is_swap(e) || swap::area_of(slot_of(e)) != area {
                    return;
                }
                if out.len() < max {
                    out.push(slot_of(e));
                } else {
                    next = Some(at);
                }
            });
            if next.is_some() {
                break;
            }
        }
        next
    }

    /// [start, end) の、スワップの区画 area に追い出したページを、ぜんぶ読み戻す (swapoff)。足りなければ Err
    pub fn swap_in_area(&mut self, area: usize, start: usize, end: usize) -> Result<(), ()> {
        let _m = self.mutating();
        let vmas: Vec<(usize, usize, u8)> = self.vmas.iter().filter(|&(&s, v)| v.end > start && s < end).map(|(&s, v)| (s.max(start), v.end.min(end), v.prot)).collect();
        let mut ok = true;
        for (s, e, prot) in vmas {
            self.each_entry(s, e, |_, pte| unsafe {
                let e = *pte;
                if !ok || !is_swap(e) || swap::area_of(slot_of(e)) != area {
                    return;
                }
                let slot = slot_of(e);
                let page = match swap::find(slot) {
                    Some((page, true)) => {
                        kalloc::get(page);
                        page
                    }
                    held => {
                        let Some(page) = kalloc::alloc() else {
                            ok = false;
                            return;
                        };
                        if let Some((from, _)) = held {
                            core::ptr::copy_nonoverlapping(from, page, PGSIZE);
                        } else if swap::read(slot, page).is_err() {
                            kalloc::free(page);
                            ok = false;
                            return;
                        }
                        page
                    }
                };
                swap::free(slot);
                self.set_pte(pte, e, make_pte(v2p(page as usize) as u64, prot, false));
            });
        }
        if ok { Ok(()) } else { Err(()) }
    }

    /// ページ表のルート (スワップの回収で、自分を除くのに使う)
    pub fn id(&self) -> usize {
        self.root as usize
    }

    /// 持っているページの数 (数えておいたもの: Linux の get_mm_rss)
    // [lockless]
    pub fn rss(&self) -> usize {
        self.rss_of(RSS_ANON) + self.rss_of(RSS_FILE) + self.rss_of(RSS_SHMEM)
    }

    // [lockless]
    fn rss_of(&self, kind: usize) -> usize {
        self.rss[kind].load(Ordering::Relaxed).max(0) as usize
    }

    /// いちばん多く持っていたときのページの数 (いまの数も入れて: Linux の get_mm_hiwater_rss)
    pub fn hiwater(&self) -> usize {
        self.hiwater.load(Ordering::Relaxed).max(self.rss())
    }

    /// ページを外す前に、いちばん多かったときの数を合わせる (Linux の update_hiwater_rss)
    // [lockless]
    fn update_hiwater(&self) {
        self.hiwater.fetch_max(self.rss(), Ordering::Relaxed);
    }

    /// PTE が old から new に変わったぶんを、rss に足し引きする
    // [lockless]
    fn recount(&self, old: u64, new: u64) {
        let (o, n) = (rss_kind(old), rss_kind(new));
        if o == n {
            return;
        }
        if let Some(o) = o {
            self.rss[o].fetch_sub(1, Ordering::Relaxed);
        }
        if let Some(n) = n {
            self.rss[n].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// PTE を old から new に書きかえて、rss もあわせる (TLB は呼ぶほうが)
    // [lockless]
    fn set_pte(&self, pte: *mut u64, old: u64, new: u64) {
        unsafe { *pte = new };
        self.recount(old, new);
    }
}

impl Drop for PageTable {
    fn drop(&mut self) {
        crate::commit::add(-(self.commit as isize));
        // 表はもう外した (release_deferred)
        if self.root.is_null() {
            return;
        }
        unload(self.root_pa());
        let _m = self.mutating();
        for loose in core::mem::take(&mut self.loose) {
            LOOSE_N.fetch_sub(1, Ordering::Relaxed);
            loose.tables.into_iter().for_each(|t| self.free_loose(t, false));
            release_shared_ranges(loose.keys, false);
        }
        if self.pages() > QUICK && crate::smp::holding() {
            let mut keys = Bag::new();
            self.shared_ranges().for_each(|k| keys.push(k));
            LOOSE_N.fetch_add(1, Ordering::Relaxed);
            ORPHANS.get().push((self.root as usize, keys));
        } else {
            free_level(self.root, ROOT_LEVEL, false);
            release_shared_ranges(self.shared_ranges(), false);
        }
    }
}

/// maps の名前のない領域の名前の手がかり (Linux の get_vma_name: [heap] は brk の範囲、[stack] ははじめのスタック、
/// [vdso])。0 はなし。exec と vDSO を知っている procfs が渡す
#[derive(Clone, Copy, Default)]
pub struct MapNames {
    pub start_brk: usize,
    pub brk: usize,
    pub start_stack: usize,
    pub vdso: usize,
    pub vvar: usize,
}

/// perf の PERF_RECORD_MMAP / MMAP2 のための領域のようす (Linux の perf_event_mmap_event が vma から読むもの): 始めと
/// 終わり、prot、共有か、pgoff (バイト: ファイルならその位置、無名なら番地)、名前 (ファイルは / からのパス、ほかは
/// [heap]、[stack]、[vdso]、[vvar]、//anon)、(maj、min)、inode の番号
pub struct MapRec {
    pub start: usize,
    pub end: usize,
    pub prot: u8,
    pub shared: bool,
    pub pgoff: u64,
    pub name: alloc::string::String,
    pub dev: (u32, u32),
    pub ino: u64,
    /// 写したファイル (perf の build id を読む)
    pub file: Option<crate::vfs::InodeRef>,
}

/// ページ表のテーブルのページの数 (根もふくむ。/proc/meminfo の PageTables)
static TABLES: AtomicUsize = AtomicUsize::new(0);

pub fn table_pages() -> usize {
    TABLES.load(Ordering::Relaxed)
}

/// どの CPU にも「載っている」と思わせない (activate_lazy が、同じ場所に作りなおされたものを載せなおすように)
fn unload(root: usize) {
    for a in ACTIVE_ROOT.iter() {
        let _ = a.compare_exchange(root, 0, Ordering::Relaxed, Ordering::Relaxed);
    }
}

/// CPU ごとの、exit で外してまだ返していないページ表の根 (PageTable::release_deferred。0 はなし)
static DEFERRED: [AtomicUsize; MAXCPU] = [const { AtomicUsize::new(0) }; MAXCPU];

/// exit で外して、ページをまだ返しきっていない表の数 (DEFERRED に置いたものと、free_deferred が返している途中のもの)
static RELEASING: AtomicUsize = AtomicUsize::new(0);

/// 終わったプロセスのページが、まだ返している途中か (oom.rs: 殺したものがゾンビになっても、そのページが戻るまでは
/// 次を殺さずに待つ。Linux の oom_evaluate_task が、殺したものの mm が片づく (MMF_OOM_SKIP) まで次を選ばないのと同じ)
pub fn releasing() -> bool {
    RELEASING.load(Ordering::Relaxed) != 0
}

/// この CPU が大きなロックを放したところで (ユーザーへ戻る、新しい子が走りだす、暇で眠る): exit で外した表を返す
#[inline]
// [lockless]
pub fn free_deferred() {
    free_retired();
    let a = &DEFERRED[crate::smp::id()];
    if a.load(Ordering::Relaxed) != 0 {
        let root = a.swap(0, Ordering::Relaxed);
        if root != 0 {
            free_level(root as *mut u64, ROOT_LEVEL, true);
            RELEASING.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// ロックなしの道が、大きなロックの側 (mutating、同じ表のスレッドが持つ大きなロック) が終わるのを待つ長さの上限
const SPIN_NS: u64 = 500_000;

/// cond が真になるまで回って待つ (SPIN_NS まで。時計は 64 回に 1 回だけ読む: TCG では読むのが重い)。こえたら false
/// (file::fast_close_shared も使う)
// [lockless]
pub fn spin_until(mut cond: impl FnMut() -> bool) -> bool {
    let mut deadline = 0;
    let mut i = 0u32;
    loop {
        if cond() {
            return true;
        }
        core::hint::spin_loop();
        i = i.wrapping_add(1);
        if i % 64 == 0 {
            let now = crate::timer::uptime_ns();
            if deadline == 0 {
                deadline = now + SPIN_NS;
            } else if now > deadline {
                return false;
            }
        }
    }
}

/// 大きなロックを取った CPU が、プロセスの中でこの表 (pt はアドレス) を使う前に (smp::own_user_pt): この表をロックなしで
/// 変えている途中のスレッド (PageTable::write_enter) が終わるのを待つ。書き手は割り込みを止めて走り、眠らず、大きな
/// ロックも取らないので、すぐ終わる
pub fn wait_writer(pt: usize) {
    let pt = unsafe { &*(pt as *const PageTable) };
    let mut w = Wait::new();
    while pt.fwriter.load(Ordering::SeqCst) != 0 {
        w.spin();
    }
}

/// table (level 段目) から下を返す: 写っているページとスワップのスロットと、テーブルそのもの。unlocked なら大きなロックを
/// 持たずに呼ばれている: ページは kalloc (スピンロックと atomic) だけで返せるが、スワップのスロット (swap.rs は大きなロックの中)
/// を返すときだけ取る。取るのは葉の表ごとに 1 度 (スロットごとに取ると、ほかの CPU のフォルトと順番を待ちあって、スワップに
/// 1 GiB 出したプロセスの片づけに 15 分かかっていた)
// [lockless]
fn free_level(table: *mut u64, level: usize, unlocked: bool) {
    if !kalloc::last(table as *mut u8) {
        // fork で分けた影: ページも、のこりの人のもの (hugefork.rs)
        return;
    }
    if level == 3 {
        free_leaf(table, unlocked, |_| {});
    } else {
        for i in 0..entries(level) {
            let e = unsafe { *table.add(i) };
            if e & PTE_VALID != 0 {
                if is_huge(e) {
                    huge::gone(table_at(e));
                }
                free_level(table_at(e), level + 1, unlocked);
            }
        }
    }
    kalloc::free(table as *mut u8);
    TABLES.fetch_sub(1, Ordering::Relaxed);
}

/// free_level を、すこしずつ、大きなロックを放して (もうだれもたどれない表に、何も借りていないところで)
fn free_slowly(root: *mut u64) {
    fn leaves(t: *mut u64, level: usize, step: &mut dyn FnMut(*mut u64)) {
        for e in (0..entries(level)).map(|i| unsafe { *t.add(i) }).filter(|e| e & PTE_VALID != 0) {
            if is_huge(e) {
                huge::gone(table_at(e));
            }
            if level == 2 { step(table_at(e)) } else { leaves(table_at(e), level + 1, step) }
        }
        kalloc::free(t as *mut u8);
        TABLES.fetch_sub(1, Ordering::Relaxed);
    }
    let mut buf = [core::ptr::null_mut(); LOOSE_STEP];
    let mut n = 0;
    let some = |ts: &[*mut u64]| in_steps(ts.iter().copied(), |t| free_level(t, 3, true));
    leaves(root, ROOT_LEVEL, &mut |t| {
        buf[n] = t;
        n += 1;
        if n == buf.len() {
            some(&buf);
            n = 0;
        }
    });
    some(&buf[..n]);
}

/// ts のテーブルを、LOOSE_STEP こずつ、大きなロックを放して f に。あいだでゆずる
fn in_steps(mut ts: impl Iterator<Item = *mut u64>, f: impl Fn(*mut u64)) {
    let mut more = true;
    while more {
        crate::smp::unlocked(|| {
            for _ in 0..LOOSE_STEP {
                match ts.next() {
                    Some(t) => f(t),
                    None => {
                        more = false;
                        break;
                    }
                }
            }
        });
        crate::proc::give_way();
    }
}

/// システムコールのおわりに (大きなロックを持って、何も借りていない): 外しておいたテーブルのページを返す
#[inline]
pub fn tidy() {
    if LOOSE_N.load(Ordering::Relaxed) != 0 {
        tidy_now();
    }
}

#[cold]
fn tidy_now() {
    while let Some((root, keys)) = ORPHANS.get().pop() {
        LOOSE_N.fetch_sub(1, Ordering::Relaxed);
        free_slowly(root as *mut u64);
        release_shared_ranges(keys, true);
    }
    if let Some(m) = crate::proc::try_current().and_then(|p| p.mm.as_ref()) {
        m.get().pt.tidy_loose();
    }
}

/// L3 のテーブルが、続いた 2 MiB をまるごと写していれば (大きなページの影か、小さくもどしたもの)、その頭のページ
// [lockless]
fn whole_block(table: *mut u64) -> Option<*mut u8> {
    // SAFETY: table は、外した L3 のテーブル
    let ram = |i: usize| Some(unsafe { *table.add(i) }).filter(|&e| has_page(e) && e & PTE_DEVICE == 0).map(page_of);
    let first = ram(0).filter(|&p| kalloc::block(p))?;
    (1..512).all(|i| ram(i) == Some(first.wrapping_add(i * PGSIZE))).then_some(first)
}

/// L3 のテーブルの中のページとスロットを返す (seen には、その項目)
// [lockless]
#[inline]
fn free_leaf(table: *mut u64, unlocked: bool, mut seen: impl FnMut(u64)) {
    if let Some(first) = whole_block(table) {
        // lockless-ok: 渡すのは、数えるだけの閉包 (free_leaf を呼ぶところ)
        (0..512).for_each(|i| seen(unsafe { *table.add(i) }));
        kalloc::put_block(first);
        return;
    }
    let mut swapped = false;
    for i in 0..512 {
        let e = unsafe { *table.add(i) };
        // lockless-ok: 渡すのは、数えるだけの閉包 (free_leaf を呼ぶところ)
        seen(e);
        if has_page(e) {
            if e & PTE_DEVICE == 0 {
                kalloc::put(page_of(e));
            }
        } else if is_swap(e) {
            swapped = true;
        }
    }
    if swapped {
        if unlocked {
            // lockless-ok: ここで大きなロックを取る (スワップのスロットは大きなロックの中で)
            crate::smp::lock();
        }
        for i in 0..512 {
            let e = unsafe { *table.add(i) };
            if is_swap(e) {
                // lockless-ok: スワップのスロットは大きなロックを取ってから
                swap::free(slot_of(e));
            }
        }
        if unlocked {
            // lockless-ok: 取ったものを放す
            crate::smp::unlock();
        }
    }
}
