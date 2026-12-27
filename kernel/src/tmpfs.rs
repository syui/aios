// tmpfs: メモリ上のファイルシステム。
// inode (Body) は Arc で持ち、中身 (Inner) は inode ごとの読み書きのロック (RwSpin) の中。ほかの人に渡す InodeRef は、引くたびに作る
// 手形 (TmpInode) で、手形の Rc の数を変えるのは持っている人だけ。読み書きと stat は、そのロックだけで (大きなロックなしでも)。名前を
// 作る・消す・変えるふつうの道は、大きなロックの中で、ファイルシステムのロック (smp::fs_lock) もひとりで持つ。大きなロックなしの作る・
// 消す・開く・引く・並べる (fastdir.rs) は、それをいっしょに持って、ディレクトリのロックの中で。
// 順: ページ表の門 (PageTable::reading) → fs_lock → 親の inode → 子の inode → ページと memcg。inode のロックを持って、眠らない・
// ゆずらない・fs_lock を取らない・門に入らない (写しを外す vm::drop_file_pages は、門の人が出るのを待つので、持たずに呼ぶ)
use crate::cell::{Bkl, RefCell};
use crate::file;
use crate::smp::{fs_lock, fs_lock_shared};
use crate::spinlock::{RGuard, RwSpin, SpinLock, WGuard};
use crate::vfs::*;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use crate::memlayout::PGSIZE;

/// tmpfs のファイルが持っているページの数 (ぜんぶの tmpfs と memfd で)
static USED: AtomicUsize = AtomicUsize::new(0);
/// 共有の無名の写しのページの数 (tmpfs の上限には数えない)
static ANON: AtomicUsize = AtomicUsize::new(0);

/// tmpfs に使えるのは、どの tmpfs と memfd もあわせて RAM の半分まで (Linux は 1 つごとにだけ)。
/// それより書くと ENOSPC (メモリを使いきって止まらないように。tmpfs のページはスワップへ出せない)
fn limit() -> usize {
    crate::memlayout::ram_size() / PGSIZE / 2
}

/// 1 つの tmpfs (Linux の shmem_sb_info)。上限が 0 なら限りなし
pub struct Sb {
    id: usize,
    /// Inode::marks
    marks: AtomicU8,
    /// size / nr_blocks (ページ)
    max_blocks: AtomicUsize,
    blocks: AtomicUsize,
    /// nr_inodes。つけたしたリンクも 1 つに数える (Linux の shmem_link)
    max_inodes: AtomicUsize,
    inodes: AtomicUsize,
    /// 共有の無名の写しのもの: tmpfs みなの上限を見ない (無名のメモリと同じ。Linux のカーネルの中の shm_mnt)
    anon: bool,
}

impl Drop for Sb {
    fn drop(&mut self) {
        if !self.anon {
            fs_gone(self.id);
        }
    }
}

impl Sb {
    /// 言わなければ、どちらも RAM のページの半分 (Linux の shmem_default_max_blocks と max_inodes)
    fn new(max_blocks: usize, max_inodes: usize) -> Arc<Sb> {
        Self::with(max_blocks, max_inodes, false)
    }

    fn with(max_blocks: usize, max_inodes: usize, anon: bool) -> Arc<Sb> {
        Arc::new(Sb { anon, id: new_fs_id(), marks: AtomicU8::new(0), max_blocks: AtomicUsize::new(max_blocks), blocks: AtomicUsize::new(0), max_inodes: AtomicUsize::new(max_inodes), inodes: AtomicUsize::new(0) })
    }

    /// n を 1 つふやす。上限までなら
    fn take(n: &AtomicUsize, max: &AtomicUsize) -> Result<(), i64> {
        let max = max.load(Ordering::Relaxed);
        n.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| (max == 0 || v < max).then_some(v + 1)).map(|_| ()).map_err(|_| -ENOSPC)
    }

    /// inode かリンクを 1 つ (Linux の shmem_reserve_inode)
    // [lockless]
    fn take_inode(&self) -> Result<(), i64> {
        Self::take(&self.inodes, &self.max_inodes)
    }

    fn put_inode(&self) {
        self.inodes.fetch_sub(1, Ordering::Relaxed);
    }

    /// 付けなおし (Linux の shmem_reconfigure): 限りのなかったものにはつけられず、使っているより小さくはできない
    fn change(&self, o: &Options) -> Result<(), i64> {
        for (want, max, n) in [(o.blocks, &self.max_blocks, &self.blocks), (o.inodes, &self.max_inodes, &self.inodes)] {
            let Some(want) = want.map(|w| w as usize) else { continue };
            if want != 0 && (max.load(Ordering::Relaxed) == 0 || n.load(Ordering::Relaxed) > want) {
                return Err(crate::why::inval());
            }
        }
        for (want, max) in [(o.blocks, &self.max_blocks), (o.inodes, &self.max_inodes)] {
            if let Some(w) = want {
                max.store(w as usize, Ordering::Relaxed);
            }
        }
        Ok(())
    }
}

impl Sb {
    fn used(&self) -> &'static AtomicUsize {
        if self.anon { &ANON } else { &USED }
    }
}

const ENOMEM: i64 = 12;

/// ページを 1 枚。whole なら、すぐにまるごと書く (0 にしない)
// [lockless]
fn take_page(p: &Pages, whole: bool) -> Result<*mut u8, i64> {
    let sb = &p.sb;
    if !sb.anon && USED.load(Ordering::Relaxed) >= limit() {
        return Err(-ENOSPC);
    }
    // 残りはカーネルのもの (vm の alloc_page と同じところまで。空けるのは、呼ぶ人が先に: free_room)
    let least = crate::kalloc::wmark_min() / 2;
    if crate::kalloc::nfree_near() < least && crate::kalloc::nfree() < least && !crate::oom::may_dip() {
        return Err(-ENOMEM);
    }
    Sb::take(&sb.blocks, &sb.max_blocks)?;
    let Some(page) = (if whole { crate::kalloc::alloc_dirty() } else { crate::kalloc::alloc() }) else {
        sb.blocks.fetch_sub(1, Ordering::Relaxed);
        return Err(-ENOMEM);
    };
    sb.used().fetch_add(1, Ordering::Relaxed);
    // 約束してあった分から
    if p.paid.is_some() {
        crate::commit::add(-1);
    }
    // 書いた人の memory の入れものの shmem (file にも数える)。上限は見ない (aios は tmpfs で OOM を起こさない)
    crate::memcg::charge(page, crate::memcg::SHMEM, crate::memcg::Limit::None);
    Ok(page)
}

fn put_page(sb: &Sb, paid: bool, f: Frame) {
    sb.blocks.fetch_sub(1, Ordering::Relaxed);
    if paid {
        crate::commit::add(1);
    }
    // ページは参照で持つ (写しているところがまだ見ているかもしれない)
    crate::kalloc::put(f.at());
    sb.used().fetch_sub(1, Ordering::Relaxed);
}

/// ファイルのページ。下の 1 ビットは、場所をとっただけ (fallocate) で、まだだれも書いていない印 (Linux の uptodate でない
/// folio): 中身は 0、SEEK_DATA と mincore では穴、場所をとるのをとちゅうでやめたら返す
#[derive(Clone, Copy)]
struct Frame(usize);

impl Frame {
    fn new(p: *mut u8, blank: bool) -> Frame {
        Frame(p as usize | blank as usize)
    }

    fn at(self) -> *mut u8 {
        (self.0 & !1) as *mut u8
    }

    fn blank(self) -> bool {
        self.0 & 1 != 0
    }
}

/// (いま使っているページ, 上限)。ぜんぶの tmpfs と memfd で。/proc/ai/mem と /proc/ai/fs
pub fn stats() -> (usize, usize) {
    (USED.load(Ordering::Relaxed), limit())
}

/// tmpfs、memfd、共有の無名の写しのページの数 (Linux の NR_SHMEM: /proc/meminfo の Shmem、sysinfo の sharedram)
pub fn shmem_pages() -> usize {
    USED.load(Ordering::Relaxed) + ANON.load(Ordering::Relaxed)
}

/// ファイルの中身をページ (4KiB) で持つ。書いたページだけを番号で引く表に入れ、ないところ (穴) は 0 として読む
/// (Linux の tmpfs の xarray と同じく、1 TiB 先に 1 バイト書いても表は 1 つ。前は番号の並び (Vec) を
/// そこまで伸ばしたので、ヒープを使いきって止まった)
pub struct Pages {
    sb: Arc<Sb>,
    pages: BTreeMap<usize, Frame>,
    len: usize,
    /// 先にした、大きさぶんのメモリの約束 (共有の無名の写し)
    paid: Option<crate::commit::Shared>,
}

impl Pages {
    fn new(sb: &Arc<Sb>) -> Self {
        Pages { sb: sb.clone(), pages: BTreeMap::new(), len: 0, paid: None }
    }

    /// off から多くて max バイトを、ページごとに f へ (はじめからの場所, 中身。穴は None で、長さだけ)。false で、やめて None
    // [lockless]
    fn each_part(&self, off: usize, max: usize, mut f: impl FnMut(usize, Option<&[u8]>, usize) -> bool) -> Option<usize> {
        let n = max.min(self.len.saturating_sub(off));
        let mut done = 0;
        while done < n {
            let pos = off + done;
            let (pi, po) = (pos / PGSIZE, pos % PGSIZE);
            let k = (PGSIZE - po).min(n - done);
            // SAFETY: ページは、この表にあるあいだ返されない
            let part = self.pages.get(&pi).map(|p| unsafe { core::slice::from_raw_parts(p.at().add(po), k) });
            if !f(done, part, k) {
                return None;
            }
            done += k;
        }
        Some(n)
    }

    /// [from, upto) のうち、ページ pi の中を 0 に (ページがあれば)
    // [lockless]
    fn zero_in(&self, pi: usize, from: usize, upto: usize) {
        if let Some(f) = self.pages.get(&pi) {
            let (a, b) = (from.max(pi * PGSIZE) - pi * PGSIZE, upto.min((pi + 1) * PGSIZE) - pi * PGSIZE);
            if a < b {
                unsafe { core::ptr::write_bytes(f.at().add(a), 0, b - a) };
            }
        }
    }

    /// 書くか写すページ pi (なければとる。whole なら、まるごと書く)。もう穴ではない
    // [lockless]
    fn frame(&mut self, pi: usize, whole: bool) -> Result<*mut u8, i64> {
        if let Some(f) = self.pages.get_mut(&pi) {
            *f = Frame::new(f.at(), false);
            return Ok(f.at());
        }
        let p = take_page(self, whole)?;
        self.pages.insert(pi, Frame::new(p, false));
        Ok(p)
    }

    /// 場所をとる (Linux の shmem_fallocate): ページ [from, to) のうち、ないものを多くて max 枚。次に見るところ
    fn reserve(&mut self, from: usize, to: usize, max: usize) -> Result<usize, i64> {
        let to = to.min(from.saturating_add(max));
        for pi in from..to {
            if !self.pages.contains_key(&pi) {
                let p = take_page(self, false)?;
                self.pages.insert(pi, Frame::new(p, true));
            }
        }
        Ok(to)
    }

    /// ページ [from, to) のうち、場所をとっただけのものを返す (Linux の shmem_undo_range の unfalloc)
    fn unreserve(&mut self, from: usize, to: usize) {
        let blank: Vec<usize> = self.pages.range(from..to).filter(|(_, f)| f.blank()).map(|(&pi, _)| pi).collect();
        for pi in blank {
            let f = self.pages.remove(&pi).unwrap();
            put_page(&self.sb, self.paid.is_some(), f);
        }
    }

    /// 書けたバイト数。ページがとれなくなったら、そこまで (はじめからなら ENOSPC: Linux の generic_perform_write)
    // [lockless]
    fn put_bytes(&mut self, off: usize, buf: &[u8]) -> Result<usize, i64> {
        let mut done = 0;
        // 終わりの先から書く: 終わりとのあいだ (終わりのページの中) を 0 に (写しで終わりの先に書いたものは残らない:
        // ext4 と同じ。Linux の tmpfs は残す)
        if off > self.len && !buf.is_empty() {
            self.zero_in(self.len / PGSIZE, self.len, off);
        }
        while done < buf.len() {
            let pos = off + done;
            let (pi, po) = (pos / PGSIZE, pos % PGSIZE);
            let k = (PGSIZE - po).min(buf.len() - done);
            let p = match self.frame(pi, k == PGSIZE) {
                Ok(p) => p,
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            };
            unsafe { core::ptr::copy_nonoverlapping(buf[done..].as_ptr(), p.add(po), k) };
            done += k;
        }
        if done > 0 {
            self.len = self.len.max(off + done);
        }
        Ok(done)
    }

    /// 大きさを len に。外したページは、ロックを放してから Gone::go
    fn truncate(&mut self, len: usize) -> Option<Gone> {
        let mut gone = None;
        if len > self.len {
            // 伸ばす: 終わりのページの、終わりの先を 0 に (写しで書いたものがあれば消える)
            self.zero_in(self.len / PGSIZE, self.len, len);
        }
        // 同じ大きさでも、終わりの先にとってある場所 (KEEP_SIZE の fallocate) は返す (Linux の shmem_setattr)
        if len <= self.len {
            let keep = len.div_ceil(PGSIZE);
            gone = self.gone(|p| p.split_off(&keep));
        }
        if len < self.len {
            // 残ったページの後ろを 0 に
            self.zero_in(len / PGSIZE, len, usize::MAX);
        }
        self.len = len;
        gone
    }

    /// [from, to) を 0 に (fallocate の PUNCH_HOLE。Linux の shmem_truncate_range): まるごと入るページは捨てて穴に、
    /// はしのページは、あれば中の分を 0 に。外したページは truncate と同じく
    fn punch(&mut self, from: usize, to: usize) -> Option<Gone> {
        if from >= to {
            return None;
        }
        if from % PGSIZE != 0 {
            self.zero_in(from / PGSIZE, from, to);
        }
        if to % PGSIZE != 0 {
            self.zero_in(to / PGSIZE, from, to);
        }
        let (first, last) = (from.div_ceil(PGSIZE), to / PGSIZE);
        if first >= last {
            return None;
        }
        self.gone(|p| {
            let mut mid = p.split_off(&first);
            let mut rest = mid.split_off(&last);
            p.append(&mut rest);
            mid
        })
    }

    /// SEEK_DATA / SEEK_HOLE (Linux の mapping_seek_hole_data: 書いたページがあればデータ)。off はファイルの中
    fn seek(&self, off: usize, hole: bool) -> Result<usize, i64> {
        const ENXIO: i64 = 6;
        let pi = off / PGSIZE;
        if !hole {
            return match self.pages.range(pi..).find(|(_, f)| !f.blank()) {
                Some((&k, _)) if (k * PGSIZE).max(off) < self.len => Ok((k * PGSIZE).max(off)),
                _ => Err(-ENXIO),
            };
        }
        let mut cur = pi;
        while self.pages.get(&cur).is_some_and(|f| !f.blank()) {
            cur += 1;
        }
        Ok((cur * PGSIZE).max(off).min(self.len))
    }
}

/// その場で返してよいページの数
const MANY: usize = 4096;

impl Drop for Pages {
    fn drop(&mut self) {
        if let Some(g) = self.gone(core::mem::take) {
            g.go();
        }
    }
}

impl Pages {
    fn gone(&mut self, take: impl FnOnce(&mut BTreeMap<usize, Frame>) -> BTreeMap<usize, Frame>) -> Option<Gone> {
        let pages = take(&mut self.pages);
        (!pages.is_empty()).then(|| Gone { sb: self.sb.clone(), paid: self.paid.is_some(), pages: RefCell::new(pages.into_iter()) })
    }
}

/// ファイルから外して、まだ返していないページ
struct Gone {
    sb: Arc<Sb>,
    paid: bool,
    pages: RefCell<alloc::collections::btree_map::IntoIter<usize, Frame>>,
}

impl Gone {
    /// 外したページを返す。たくさんなら、呼び出しの終わりに、すこしずつ (vfs::later: 768 MiB で、ほかの人が 9 ms 待った)
    fn go(self) {
        if self.pages.borrow().len() > MANY && crate::smp::holding() {
            crate::vfs::later(Rc::new(self));
        }
    }

    /// n こまで返す。もうなければ false
    fn put(&self, n: usize) -> bool {
        let mut left = self.pages.borrow_mut();
        (0..n).all(|_| left.next().map(|(_, f)| put_page(&self.sb, self.paid, f)).is_some())
    }
}

impl crate::vfs::Later for Gone {
    fn shed(&self, until: u64) -> bool {
        while self.put(256) {
            if crate::timer::uptime_ns() >= until {
                return false;
            }
            crate::proc::give_way();
        }
        true
    }
}

impl Drop for Gone {
    fn drop(&mut self) {
        self.put(usize::MAX);
    }
}

/// ファイルの中身。initramfs から来たものは書くまでそのまま参照する
pub enum Data {
    Static(&'static [u8]),
    Owned(Pages),
}

impl Data {
    fn len(&self) -> usize {
        match self {
            Data::Static(b) => b.len(),
            Data::Owned(p) => p.len,
        }
    }

    /// Pages::each_part と同じ
    // [lockless]
    fn each_part(&self, off: usize, max: usize, mut f: impl FnMut(usize, Option<&[u8]>, usize) -> bool) -> Option<usize> {
        match self {
            Data::Static(b) => {
                let part = &b[off.min(b.len())..];
                let n = max.min(part.len());
                (n == 0 || f(0, Some(&part[..n]), n)).then_some(n)
            }
            Data::Owned(p) => p.each_part(off, max, f),
        }
    }

    // [lockless]
    fn owned(&mut self, sb: &Arc<Sb>) -> Result<&mut Pages, i64> {
        if let Data::Static(b) = self {
            let mut p = Pages::new(sb);
            if p.put_bytes(0, b)? < b.len() {
                return Err(-ENOSPC);
            }
            *self = Data::Owned(p);
        }
        match self {
            Data::Owned(p) => Ok(p),
            Data::Static(_) => unreachable!(),
        }
    }
}

enum Node {
    File(Data),
    Dir(Dir),
    Symlink(String),
    Dev(u32, u32),
    Fifo,
}

/// ディレクトリの中の名前 1 つ
struct Kid {
    body: Arc<Body>,
    /// 読む位置 (Linux 6.18 の tmpfs の simple_offset の offset) と、並びの番号 (大きいほど新しい)
    off: u64,
    seq: u64,
}

/// ディレクトリの中身と、項目の読む位置と順 (Linux 6.18 の tmpfs: simple_offset の offset と、d_children の並び)。
/// offset は名前を入れたときに 3 から順に決まり、読む順は新しく入ったものから (d_children の頭に足す)。
/// readdir は位置 (lseek) の名前、つまり offset がそれより大きくない最後のものから、並びの順に読む
#[derive(Default)]
struct Dir {
    kids: BTreeMap<Arc<str>, Kid>,
    by_off: BTreeMap<u64, Arc<str>>,
    by_seq: BTreeMap<u64, Arc<str>>,
    next_off: u64,
    next_seq: u64,
    /// 親の inode の番号 (.. の)。根と、消したものは 0
    up: u64,
}

/// 名前につける offset の始まり (0 と 1 は . と ..、2 は「最初の名前から」)
const DIR_OFFSET_MIN: u64 = 3;
/// 終わりまで読んだときの位置 (Linux の DIR_OFFSET_EOD)
pub const DIR_OFFSET_EOD: u64 = i32::MAX as u64;

impl Dir {
    /// name (まだないもの) を並びの先頭に入れる。off があればその offset で (上書きする rename は、上書きされた名前の offset を
    /// 引きつぐ: simple_offset_rename)、なければ次の空いた offset (終わりまで来たら 3 から: mtree_alloc_cyclic)
    // [lockless]
    fn put_name(&mut self, name: &str, body: Arc<Body>, off: Option<u64>) {
        let off = off.unwrap_or_else(|| {
            let wrap = |o: u64| if o + 1 >= DIR_OFFSET_EOD { DIR_OFFSET_MIN } else { o + 1 };
            let mut o = self.next_off.max(DIR_OFFSET_MIN);
            while self.by_off.contains_key(&o) {
                o = wrap(o);
            }
            self.next_off = wrap(o);
            o
        });
        self.next_seq += 1;
        let (seq, name) = (self.next_seq, Arc::<str>::from(name));
        self.by_off.insert(off, Arc::clone(&name));
        self.by_seq.insert(seq, Arc::clone(&name));
        self.kids.insert(name, Kid { body, off, seq });
    }

    // [lockless]
    fn take_name(&mut self, name: &str) -> Option<Kid> {
        let k = self.kids.remove(name)?;
        self.by_off.remove(&k.off);
        self.by_seq.remove(&k.seq);
        Some(k)
    }

    /// name のさすものを body に入れかえる。offset はそのままで、並びの先頭へ (RENAME_EXCHANGE: d_exchange は両方を
    /// d_children の頭に)
    fn swap_in(&mut self, name: &str, body: Arc<Body>) {
        if let Some(k) = self.take_name(name) {
            self.put_name(name, body, Some(k.off));
        }
    }

    /// 位置 pos (2 から) から読む順に
    // [lockless]
    fn from_pos(&self, pos: u64) -> impl Iterator<Item = (&Arc<str>, &Kid)> {
        // pos の名前 (offset が pos より大きくない最後のもの) から並びの順に。なければ (2 か、どれよりも前) 先頭から
        let start = if pos <= 2 { None } else { self.by_off.range(..=pos).next_back().and_then(|(_, n)| self.kids.get(n)).map(|k| k.seq) };
        self.by_seq.range(..=start.unwrap_or(u64::MAX)).rev().filter_map(|(_, n)| self.kids.get(n).map(|k| (n, k)))
    }
}

struct Attr {
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u32,
    mtime: u64,
    ctime: u64,
    atime: u64,
    btime: u64,
}

/// inode の、変わるもの
struct Inner {
    attr: Attr,
    node: Node,
    /// memfd の封 (F_SEAL_*)。memfd でなければ None
    seals: Option<u32>,
    /// O_TMPFILE で O_EXCL なしに作った、まだ名前のないもの (link で一度だけ名前をつけられる)
    linkable: bool,
    /// ページを vm.rs に渡したことがある (page_frame)。なければ、ページキャッシュの表にこのファイルのものはない: 書いても
    /// 知らせない (表のロックは機械に 1 つ)
    framed: AtomicBool,
    /// いまの時刻をだれかが見た (stat の答え: meta_in)。つぎに変えるときは細かい時計で、見ていなければ粗い時計で (Linux の mgtime)
    asked: AtomicBool,
}

impl Inner {
    // [lockless]
    fn names(&self) -> Result<&Dir, i64> {
        if let Node::Dir(d) = &self.node { Ok(d) } else { Err(-ENOTDIR) }
    }

    // [lockless]
    fn names_mut(&mut self) -> Result<&mut Dir, i64> {
        if let Node::Dir(d) = &mut self.node { Ok(d) } else { Err(-ENOTDIR) }
    }

    fn touch(&mut self) {
        self.attr.ctime = self.stamp();
        self.attr.mtime = self.attr.ctime;
    }
}

/// inode
pub struct Body {
    sb: Arc<Sb>,
    ino: u64,
    /// 種類 (S_IFMT)。変わらない
    ty: u32,
    inner: RwSpin<Inner>,
}

/// inode を変えているあいだ (変えたなら、放す前に、大きなロックなしの stat の答え (statc.rs) を古くする)
struct Edit<'a> {
    id: (usize, u64),
    changed: bool,
    g: WGuard<'a, Inner>,
}

impl core::ops::Deref for Edit<'_> {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.g
    }
}

impl core::ops::DerefMut for Edit<'_> {
    fn deref_mut(&mut self) -> &mut Inner {
        self.changed = true;
        &mut self.g
    }
}

impl Drop for Edit<'_> {
    // [lockless]
    fn drop(&mut self) {
        if self.changed {
            crate::statc::ino_bump(self.id);
        }
    }
}

/// inode の手形 (InodeRef の中身): 引くたびに、開くたびに作る
pub struct TmpInode(Arc<Body>);

pub const F_SEAL_SEAL: u32 = 1;
pub const F_SEAL_SHRINK: u32 = 2;
pub const F_SEAL_GROW: u32 = 4;
pub const F_SEAL_WRITE: u32 = 8;
pub const F_SEAL_FUTURE_WRITE: u32 = 0x10;
pub const F_SEAL_EXEC: u32 = 0x20;

/// 次の inode の番号 (ぜんぶの tmpfs で 1 つ。使いまわさない)
static NEXT_INO: AtomicU64 = AtomicU64::new(2);

/// inode の数 (/proc/ai/mem の tmpfs)
static INODES: AtomicUsize = AtomicUsize::new(0);

pub fn inodes() -> usize {
    INODES.load(Ordering::Relaxed)
}

/// 番号からディレクトリを (大きなロックなしの作る・消す・開く・引く・並べるが、親を引く)
static DIRS: [SpinLock<BTreeMap<u64, Weak<Body>>>; 16] = [const { SpinLock::new(BTreeMap::new()) }; 16];

// [lockless]
fn dirs_box(ino: u64) -> &'static SpinLock<BTreeMap<u64, Weak<Body>>> {
    &DIRS[ino as usize % DIRS.len()]
}

// [lockless]
fn dir_at(id: (usize, u64)) -> Option<Arc<Body>> {
    let d = dirs_box(id.1).lock().get(&id.1).and_then(Weak::upgrade)?;
    (d.sb.id == id.0).then_some(d)
}

/// 名前か inode を 1 つふやしてよいか: 名前もリンク先もヒープにあり、消すまでのこる (heap::keep)。だめなら ENOSPC
// [lockless]
fn name_room() -> Result<(), i64> {
    crate::heap::keep(crate::memlayout::PGSIZE).map_err(|_| -ENOSPC)
}

impl Drop for Body {
    // 大きなロックの外でも
    fn drop(&mut self) {
        INODES.fetch_sub(1, Ordering::Relaxed);
        self.sb.put_inode();
        if self.ty != S_IFDIR {
            // 写したページ (MAP_PRIVATE) がページキャッシュに残っていれば捨てる (番号はまた使わないが、残ったままになる)
            if *self.inner.get_mut().framed.get_mut() {
                crate::vm::file_changed((self.sb.id, self.ino));
            }
            return;
        }
        dirs_box(self.ino).lock().remove(&self.ino);
        // 中のものは 1 つずつ (ふつうに落とすと、深いディレクトリでカーネルのスタックがあふれる)
        let mut kids = crate::heap::Bag::new();
        if let Node::Dir(d) = &mut self.inner.get_mut().node {
            kids.extend(core::mem::take(&mut d.kids).into_values().map(|k| k.body));
        }
        while let Some(c) = kids.pop() {
            if Arc::strong_count(&c) == 1
                && let Node::Dir(d) = &mut c.inner.wlock().node
            {
                kids.extend(core::mem::take(&mut d.kids).into_values().map(|k| k.body));
            }
        }
    }
}

/// 新しい inode。数の上限 (Linux の nr_inodes) は、ここで見る
// [lockless]
fn new_body(sb: &Arc<Sb>, mode: u32, owner: (u32, u32), nlink: u32, node: Node) -> Result<Arc<Body>, i64> {
    sb.take_inode()?;
    INODES.fetch_add(1, Ordering::Relaxed);
    let ino = NEXT_INO.fetch_add(1, Ordering::Relaxed);
    let t = crate::timer::coarse_epoch_ns();
    let attr = Attr { mode, uid: owner.0, gid: owner.1, nlink, mtime: t, ctime: t, atime: t, btime: t };
    let b = Arc::new(Body { sb: Arc::clone(sb), ino, ty: mode & S_IFMT, inner: RwSpin::new(Inner { attr, node, seals: None, linkable: false, framed: AtomicBool::new(false), asked: AtomicBool::new(false) }) });
    if b.ty == S_IFDIR {
        dirs_box(ino).lock().insert(ino, Arc::downgrade(&b));
    }
    Ok(b)
}

impl Body {
    // [lockless]
    fn see(&self) -> RGuard<'_, Inner> {
        self.inner.rlock()
    }

    // [lockless]
    fn edit(&self) -> Edit<'_> {
        Edit { id: self.id(), changed: false, g: self.inner.wlock() }
    }

    // [lockless]
    fn id(&self) -> (usize, u64) {
        (self.sb.id, self.ino)
    }

    fn is_dir(&self) -> bool {
        self.ty == S_IFDIR
    }

    /// 手形
    // [lockless]
    fn ticket(self: &Arc<Self>) -> InodeRef {
        // lockless-ok: だれとも分けていない新しい Rc (数は Arc のほうで)
        Rc::new(TmpInode(Arc::clone(self)))
    }

    /// 中身が変わった: ページキャッシュ (vm.rs) にある分を捨てる
    fn told(&self) {
        if self.see().framed.load(Ordering::Relaxed) {
            crate::vm::file_changed(self.id());
        }
    }

    // [lockless]
    fn meta_in(&self, i: &Inner) -> Meta {
        if !i.asked.load(Ordering::Relaxed) {
            i.asked.store(true, Ordering::Relaxed);
        }
        self.meta_kept(i)
    }

    /// meta_in の、時刻を見たことにしないもの (カーネルの中で使うだけ)
    // [lockless]
    fn meta_kept(&self, i: &Inner) -> Meta {
        let a = &i.attr;
        // blocks は持っているページの数 (Linux の tmpfs と同じ。穴は数えない)
        let (size, pages, rdev) = match &i.node {
            Node::File(Data::Owned(p)) => (p.len as u64, p.pages.len() as u64, 0),
            Node::File(Data::Static(b)) => (b.len() as u64, b.len().div_ceil(PGSIZE) as u64, 0),
            Node::Symlink(t) => (t.len() as u64, 0, 0),
            // ディレクトリの大きさは Linux の tmpfs と同じ: . と .. で 40、名前ごとに 20 (BOGO_DIRENT_SIZE)
            Node::Dir(d) => (40 + 20 * d.kids.len() as u64, 0, 0),
            Node::Dev(ma, mi) => (0, 0, crate::vfs::encode_dev((*ma, *mi))),
            Node::Fifo => (0, 0, 0),
        };
        Meta { ino: self.ino, mode: a.mode, nlink: a.nlink, uid: a.uid, gid: a.gid, size, rdev, blocks: pages * 8, mtime: a.mtime, ctime: a.ctime, atime: a.atime, btime: Some(a.btime) }
    }

    /// このディレクトリに作るものの mode と持ち主 (Linux の inode_init_owner): setgid のディレクトリの下ならそのグループで、
    /// ディレクトリなら setgid も受けつぐ
    fn heir(&self, mode: u32) -> (u32, (u32, u32)) {
        let c = crate::cred::current();
        let i = self.see();
        match i.attr.mode & crate::cred::S_ISGID != 0 {
            true => (if mode & S_IFMT == S_IFDIR { mode | crate::cred::S_ISGID } else { mode }, (c.fsuid, i.attr.gid)),
            false => (mode, (c.fsuid, c.fsgid)),
        }
    }

    fn kid(&self, name: &str) -> Result<Arc<Body>, i64> {
        self.see().names()?.kids.get(name).map(|k| k.body.clone()).ok_or(-ENOENT)
    }

    /// name に child を入れる。off: 読む位置 (なければ新しく。上書きする rename は、上書きされた名前のものを)
    fn insert_at(&self, name: &str, child: &Arc<Body>, off: Option<u64>) -> Result<(), i64> {
        {
            let mut i = self.edit();
            // 消したディレクトリ (開いたまま rmdir されたもの) には作れない (Linux の IS_DEADDIR)
            if i.attr.nlink == 0 {
                return Err(-ENOENT);
            }
            if i.names()?.kids.contains_key(name) {
                return Err(-EEXIST);
            }
            i.names_mut()?.put_name(name, child.clone(), off);
            if child.is_dir() {
                i.attr.nlink += 1;
            }
            i.touch();
        }
        if child.is_dir() {
            child.edit().names_mut()?.up = self.ino;
        }
        Ok(())
    }

    /// 名前を消す (rmdir ならディレクトリを)
    fn drop_name(&self, name: &str, rmdir: bool) -> Result<(), i64> {
        let child = self.kid(name)?;
        let is_dir = match &child.see().node {
            Node::Dir(d) if rmdir && !d.kids.is_empty() => return Err(-ENOTEMPTY),
            Node::Dir(_) if !rmdir => return Err(-EISDIR),
            Node::Dir(_) => true,
            _ if rmdir => return Err(-ENOTDIR),
            _ => false,
        };
        self.take_out(name, is_dir)?;
        let last = {
            let mut c = child.edit();
            if !is_dir && c.attr.nlink > 1 {
                self.sb.put_inode();
            }
            c.attr.nlink = c.attr.nlink.saturating_sub(if is_dir { 2 } else { 1 });
            c.attr.ctime = c.stamp();
            if let Node::Dir(d) = &mut c.node {
                d.up = 0;
            }
            c.attr.nlink == 0
        };
        // 棚のものと、unlinkat が引けなかった書きかたのパスの覚え (名前を変えたディレクトリの下の古いパスなど) も捨てる:
        // 持ったままだと、消したファイルのページと inode が返らない (ext4 の unlink_node と同じ)
        if last {
            file::shelf_forget(child.id());
            crate::vfs::forget_ino(child.id());
        }
        Ok(())
    }

    /// 名前をはずすだけ (is_dir: ディレクトリの名前)
    fn take_out(&self, name: &str, is_dir: bool) -> Result<(), i64> {
        let mut i = self.edit();
        let gone = i.names_mut()?.take_name(name);
        if is_dir && gone.is_some() {
            i.attr.nlink -= 1;
        }
        i.touch();
        drop(i);
        // 子は、ロックを放してから
        drop(gone);
        Ok(())
    }

    /// rename の中身。mark (RENAME_WHITEOUT) は、動かしたあとの元の名前に置くもの
    fn rename_in(&self, old: &str, nd: &Arc<Body>, new: &str, mark: Option<Arc<Body>>) -> Result<(), i64> {
        let child = self.kid(old)?;
        if child.is_dir() && inside(nd, &child) {
            return Err(crate::why::inval());
        }
        // 上書きするなら、その名前の読む位置を引きつぐ (Linux の simple_offset_rename)
        let there = nd.see().names()?.kids.get(new).map(|k| (k.body.ino, k.off));
        if let Some((ino, _)) = there {
            if ino == child.ino {
                return Ok(());
            }
            nd.drop_name(new, child.is_dir())?;
        }
        self.take_out(old, child.is_dir())?;
        if let Some(w) = mark {
            self.insert_at(old, &w, None)?;
        }
        nd.insert_at(new, &child, there.map(|t| t.1))
    }

    /// 起動時に initramfs の中身を置く
    fn put_static(&self, name: &str, mode: u32, data: &'static [u8], mtime: u64) -> Result<(), i64> {
        let (node, nlink) = match mode & S_IFMT {
            S_IFDIR => (Node::Dir(Dir::default()), 2),
            S_IFLNK => (Node::Symlink(String::from_utf8_lossy(data).to_string()), 1),
            _ => (Node::File(Data::Static(data)), 1),
        };
        let child = new_body(&self.sb, mode, (0, 0), nlink, node)?;
        child.edit().attr.mtime = mtime;
        self.insert_at(name, &child, None)
    }
}

/// ディレクトリ d が top の中か (top 自身も): 親をたどる
fn inside(d: &Arc<Body>, top: &Arc<Body>) -> bool {
    let mut at = d.clone();
    loop {
        if at.ino == top.ino {
            return true;
        }
        let up = at.see().names().map_or(0, |d| d.up);
        let Some(next) = dir_at((d.sb.id, up)) else { return false };
        at = next;
    }
}

impl TmpInode {
    /// 同じ tmpfs の inode か
    fn peer(&self, i: &InodeRef) -> Result<Arc<Body>, i64> {
        let t = i.as_any().downcast_ref::<TmpInode>().ok_or(-EXDEV)?;
        if Arc::ptr_eq(&t.0.sb, &self.0.sb) { Ok(t.0.clone()) } else { Err(-EXDEV) }
    }

    /// 起動時に initramfs の中身を置く
    pub fn add_static(&self, name: &str, mode: u32, data: &'static [u8], mtime: u64) -> Result<(), i64> {
        let _e = fs_lock();
        // ほかのものと同じく (パスの覚えは、ないという答えも覚えている)
        crate::vfs::name_changed(self.id(), name);
        self.0.put_static(name, mode, data, mtime)
    }
}

/// どのディレクトリにも入っていないファイル (memfd_create)。みんな同じ見えない tmpfs のもの。
/// 作ったプロセスのもので、封は seals から始まる
pub fn anon_file(uid: u32, gid: u32, mode: u32, seals: u32) -> InodeRef {
    static SB: Bkl<Option<Arc<Sb>>> = Bkl::new(None);
    let sb = SB.get().get_or_insert_with(|| Sb::new(0, 0));
    let b = new_body(sb, S_IFREG | mode, (uid, gid), 0, Node::File(Data::Owned(Pages::new(sb)))).unwrap_or_else(|_| unreachable!());
    b.edit().seals = Some(seals);
    b.ticket()
}

/// 共有の無名の写し (MAP_SHARED | MAP_ANONYMOUS と、/dev/zero の MAP_SHARED) の中身: 名前のないファイル (Linux の
/// shmem_zero_setup)。ページはさわったときに作り、fork しても、mremap で動かしても、もう 1 つ写しても、同じもの。reserve なら
/// 大きさぶんを先に約束する (VM_NORESERVE でないもの)
pub fn shared_anon(len: usize, reserve: bool) -> InodeRef {
    static SB: Bkl<Option<Arc<Sb>>> = Bkl::new(None);
    let sb = SB.get().get_or_insert_with(|| Sb::with(0, 0, true));
    let mut pages = Pages::new(sb);
    pages.len = len;
    pages.paid = reserve.then(|| crate::commit::Shared::new(len.div_ceil(PGSIZE)));
    let c = &crate::proc::current().cred;
    new_body(sb, S_IFREG | 0o777, (c.fsuid, c.fsgid), 0, Node::File(Data::Owned(pages))).unwrap_or_else(|_| unreachable!()).ticket()
}

pub fn new_root() -> InodeRef {
    sized_root(None, None)
}

fn sized_root(blocks: Option<u64>, inodes: Option<u64>) -> InodeRef {
    let sb = Sb::new(blocks.map_or(limit(), |b| b as usize), inodes.map_or(limit(), |n| n as usize));
    // 1 つめなので、上限には当たらない
    new_body(&sb, S_IFDIR | 0o755, (0, 0), 2, Node::Dir(Dir::default())).unwrap_or_else(|_| unreachable!()).ticket()
}

/// tmpfs のマウントのオプション (Linux の shmem_options と shmem_parse_one): わたされたものだけ。mount(2) の data と
/// fsconfig の両方から。覚えて、mountinfo と statmount に Linux の shmem_show_options と同じに出す
#[derive(Default, Clone)]
pub struct Options {
    /// size / nr_blocks (ページ)
    pub blocks: Option<u64>,
    pub inodes: Option<u64>,
    /// 根の mode (既定 1777)
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub noswap: bool,
}

/// Linux の memparse: 数 (0x は 16 進、0 から始まれば 8 進) と、k m g t p e (大文字も) の倍。(数, のこり)
pub fn memparse(s: &str) -> Option<(u64, &str)> {
    let (radix, body) = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (16, h)
    } else if s.len() > 1 && s.starts_with('0') {
        (8, &s[1..])
    } else {
        (10, s)
    };
    let end = body.find(|c: char| !c.is_digit(radix)).unwrap_or(body.len());
    if end == 0 && radix != 8 {
        return None;
    }
    let mut n = if end == 0 { 0 } else { u64::from_str_radix(&body[..end], radix).ok()? };
    let mut rest = &body[end..];
    let shift = match rest.chars().next().map(|c| c.to_ascii_lowercase()) {
        Some('k') => 10,
        Some('m') => 20,
        Some('g') => 30,
        Some('t') => 40,
        Some('p') => 50,
        Some('e') => 60,
        _ => 0,
    };
    if shift != 0 {
        n = n.checked_shl(shift)?;
        rest = &rest[1..];
    }
    Some((n, rest))
}

impl Options {
    /// 1 つの値 (Linux の shmem_parse_one)。tmpfs のものでなければ Ok(false)、値がまちがっていれば Err(())
    pub fn param(&mut self, key: &str, val: Option<&str>) -> Result<bool, ()> {
        let v = || val.ok_or(());
        match key {
            "size" => {
                let (n, rest) = memparse(v()?).ok_or(())?;
                let bytes = match rest {
                    "" => n,
                    "%" => n.saturating_mul(crate::memlayout::ram_size() as u64) / 100,
                    _ => return Err(()),
                };
                self.blocks = Some(bytes.div_ceil(PGSIZE as u64));
            }
            "nr_blocks" | "nr_inodes" => {
                let (n, rest) = memparse(v()?).ok_or(())?;
                if !rest.is_empty() || n > i64::MAX as u64 {
                    return Err(());
                }
                if key == "nr_blocks" { self.blocks = Some(n) } else { self.inodes = Some(n) }
            }
            "mode" => self.mode = Some(u32::from_str_radix(v()?, 8).map_err(|_| ())? & 0o7777),
            "uid" => self.uid = Some(crate::ns::take_uid(v()?.parse().map_err(|_| ())?).map_err(|_| ())?),
            "gid" => self.gid = Some(crate::ns::take_gid(v()?.parse().map_err(|_| ())?).map_err(|_| ())?),
            "noswap" => self.noswap = true,
            "huge" | "mpol" | "inode32" | "inode64" | "quota" | "usrquota" | "grpquota" | "usrquota_block_hardlimit" | "usrquota_inode_hardlimit" | "grpquota_block_hardlimit"
            | "grpquota_inode_hardlimit" | "casefold" | "strict_encoding" => {}
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Linux の shmem_show_options の文字 (それぞれ "," から。mountinfo の終わりの欄と /proc/mounts に足し、statmount は
    /// はじめの "," を落とす)。owner は根の持ち主 (Linux の sbinfo->uid / gid: わたされなければマウントした人)
    pub fn show(&self, owner: (u32, u32)) -> String {
        let mut s = String::new();
        if let Some(b) = self.blocks {
            s.push_str(&alloc::format!(",size={}k", b * (PGSIZE as u64 / 1024)));
        }
        if let Some(n) = self.inodes {
            s.push_str(&alloc::format!(",nr_inodes={}", n));
        }
        let mode = self.mode.unwrap_or(0o1777);
        if mode != 0o1777 {
            s.push_str(&alloc::format!(",mode={:03o}", mode));
        }
        let (uid, gid) = (self.uid.unwrap_or(owner.0), self.gid.unwrap_or(owner.1));
        if uid != 0 {
            s.push_str(&alloc::format!(",uid={}", uid));
        }
        if gid != 0 {
            s.push_str(&alloc::format!(",gid={}", gid));
        }
        if self.noswap {
            s.push_str(",noswap");
        }
        s
    }

    /// 新しい tmpfs の根 (mode と持ち主はオプションか、1777 とマウントした人) を作り、オプションをそのファイル
    /// システムに覚える
    pub fn new_root(&self) -> Result<InodeRef, i64> {
        let r: InodeRef = sized_root(self.blocks, self.inodes);
        r.set_mode(self.mode.unwrap_or(0o1777))?;
        let c = crate::cred::current();
        let owner = (self.uid.unwrap_or(c.fsuid), self.gid.unwrap_or(c.fsgid));
        r.set_owner(Some(owner.0), Some(owner.1))?;
        set_fs_opts(r.id().0, self.show(owner));
        set_fs_owner(r.id().0);
        Ok(r)
    }
}

/// 付けなおし (mount -o remount,size=…): size と nr_inodes を変え、見せる文字もそのとおりに (Linux の shmem_reconfigure:
/// mode と uid、gid は、はじめのまま)
pub fn reconfigure(root: &InodeRef, o: &Options) -> Result<(), i64> {
    root.as_any().downcast_ref::<TmpInode>().map_or(Ok(()), |t| reconfigure_sb(&t.0.sb, o))
}

fn reconfigure_sb(sb: &Sb, o: &Options) -> Result<(), i64> {
    sb.change(o)?;
    let old = crate::vfs::fs_opts(sb.id);
    let keep = |k: &str| old.split(',').find(|s| s.starts_with(k)).map(|s| alloc::format!(",{}", s)).unwrap_or_default();
    let mut s = o.blocks.map_or_else(|| keep("size="), |b| alloc::format!(",size={}k", b * (PGSIZE as u64 / 1024)));
    s.push_str(&o.inodes.map_or_else(|| keep("nr_inodes="), |n| alloc::format!(",nr_inodes={}", n)));
    for kv in old.split(',').filter(|s| !s.is_empty() && !s.starts_with("size=") && !s.starts_with("nr_inodes=")) {
        s.push(',');
        s.push_str(kv);
    }
    set_fs_opts(sb.id, s);
    Ok(())
}

/// mount(2) の data (Linux の generic_parse_monolithic: "," で分けた key か key=value)。ro / rw などファイルシステムによらない
/// ものは受けるだけ (mount の flags が決める)。知らないものは EINVAL
pub fn parse_data(data: &str) -> Result<Options, i64> {
    let mut o = Options::default();
    for kv in data.split(',').filter(|s| !s.is_empty()) {
        let (k, v) = match kv.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (kv, None),
        };
        if crate::vfs::generic_opt(k) {
            continue;
        }
        match o.param(k, v) {
            Ok(true) => {}
            _ => return Err(crate::why::inval()),
        }
    }
    Ok(o)
}

impl TmpInode {
    /// ファイルの中身を変える (ふつうのファイルでなければ EISDIR か EINVAL)
    fn with_pages<T>(&self, f: impl FnOnce(&mut Inner) -> Result<T, i64>) -> Result<T, i64> {
        match self.0.ty {
            S_IFREG => f(&mut self.0.edit()),
            S_IFDIR => Err(-EISDIR),
            _ => Err(crate::why::inval()),
        }
    }

    /// ファイルのページ [first, last) の場所をとる (fallocate)。長いので少しずつ: あいだでは何も持たずに、空きをつくり、
    /// memory.max を見て、大きなロックをゆずる
    fn reserve(&self, first: usize, last: usize) -> Result<(), i64> {
        const EINTR: i64 = 4;
        const STEP: usize = 64;
        let max = self.0.sb.max_blocks.load(Ordering::Relaxed);
        if last - first > limit() || (max != 0 && last - first > max) {
            return Err(-ENOSPC);
        }
        let mut at = first;
        while at < last {
            crate::vm::free_room(STEP * PGSIZE);
            let mut r = self.with_pages(|i| i.own_pages(&self.0.sb)?.reserve(at, last, STEP));
            let me = crate::proc::current();
            crate::proc::give_way();
            if me.killed || crate::signal::fatal_pending(me) {
                r = Err(-EINTR);
            }
            match r {
                Ok(next) => at = next,
                Err(e) => {
                    let _ = self.with_pages(|i| {
                        i.own_pages(&self.0.sb)?.unreserve(first, last.min(at + STEP));
                        Ok(())
                    });
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}

impl Inner {
    /// 書けるようにした中身 (ふつうのファイルだけ)
    // [lockless]
    fn own_pages(&mut self, sb: &Arc<Sb>) -> Result<&mut Pages, i64> {
        if let Node::File(d) = &mut self.node { d.owned(sb) } else { Err(-EOPNOTSUPP) }
    }

    /// いま変えるものにつける時刻
    fn stamp(&mut self) -> u64 {
        match core::mem::take(self.asked.get_mut()) {
            true => crate::timer::stamp_ns(),
            false => crate::timer::coarse_epoch_ns(),
        }
    }

    // [lockless]
    fn bytes(&self) -> Option<&Data> {
        if let Node::File(d) = &self.node { Some(d) } else { None }
    }

    /// off (None なら終わり) から書く。答えは (書いた数, 書きはじめ)。写したページ (vm.rs) にある分は、書いてから、inode の
    /// ロックの中で捨てる: 読んでから表に入れる人は、入れる前に、変わったかを見る
    // [lockless]
    fn write_into(&mut self, b: &Body, off: Option<usize>, buf: &[u8]) -> Result<(usize, usize), i64> {
        let p = self.own_pages(&b.sb)?;
        let at = off.unwrap_or(p.len);
        let n = p.put_bytes(at, buf)?;
        self.touch();
        if *self.framed.get_mut() {
            crate::vm::file_changed(b.id());
        }
        Ok((n, at))
    }
}

impl Inode for TmpInode {
    fn reconfigure(&self, data: &str) -> Result<(), i64> {
        reconfigure_sb(&self.0.sb, &parse_data(data)?)
    }

    // 持っているのは、ディレクトリの中の 1 つと、呼ぶ人の手形の 1 つ (リンクがいくつもあれば、いつも true)
    fn others(&self, rc: usize) -> bool {
        rc > 1 || Arc::strong_count(&self.0) > 2
    }

    fn holds_data(&self) -> bool {
        true
    }
    fn sync_alone(&self) -> bool {
        true
    }

    fn path_cacheable(&self) -> bool {
        true
    }

    // 持ち主は、作るときに決める (heir)
    fn owns_new(&self) -> bool {
        true
    }

    // [lockless]
    fn fast_stat(&self) -> bool {
        true
    }

    // [lockless]
    fn marks(&self) -> Option<&AtomicU8> {
        Some(&self.0.sb.marks)
    }

    // [lockless]
    fn fast_meta(&self) -> Option<Meta> {
        Some(self.0.meta_in(&self.0.see()))
    }

    // [lockless]
    fn peek_meta(&self) -> Option<Meta> {
        Some(self.0.meta_kept(&self.0.see()))
    }

    /// 落とすとき (Drop for TmpInode) にすることが、数を減らすだけのもの: ほかにも持つ人がいて、名前もある。名前のあるものを消す
    /// ふつうの道は、fs_lock をひとりで持ち、大きなロックなしの道は、ほかに持つ人のいるものは消さない
    // [lockless]
    fn fast_release(&self) -> Option<crate::smp::FsGuard> {
        let e = fs_lock_shared();
        (Arc::strong_count(&self.0) > 1 && self.0.see().attr.nlink != 0).then_some(e)
    }

    /// 読むところを、ユーザーの va へじかに
    // [lockless]
    fn fast_read(&self, pt: &crate::vm::PageTable, off: usize, va: usize, len: usize) -> Option<usize> {
        static ZEROS: [u8; PGSIZE] = [0; PGSIZE];
        let gate = pt.reading();
        self.0.see().bytes()?.each_part(off, len, |at, part, n| gate.copy_out(va + at, part.unwrap_or(&ZEROS[..n])))
    }

    /// 書く (どの位置でも)。ふつうの道と同じ答えになるときだけ: setuid と setgid を落とすもの、封のあるもの、箱の上限に
    /// 当たっているときは、何も変えずにふつうの道へ
    // [lockless]
    fn fast_append(&self, off: Option<usize>, buf: &[u8]) -> Option<(usize, usize)> {
        let _e = fs_lock_shared();
        // 見張りと、終わりを読んでから書くものは、数を足してから fs_lock をひとりで取って、ここを出るのを待つ
        if file::MODIFY_WATCHED.load(Ordering::SeqCst) != 0 || file::SLOW_APPENDS.load(Ordering::SeqCst) != 0 {
            file::FAST_WRITE.count(4);
            return None;
        }
        if self.0.ty != S_IFREG || off.is_some_and(|o| o >= 1 << 42) || crate::memcg::over_limit(crate::proc::current().memcg) {
            return None;
        }
        let mut i = self.0.edit();
        let closed = F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE;
        if i.attr.mode & 0o6000 != 0 || i.seals.unwrap_or(0) & closed != 0 || !matches!(i.node, Node::File(Data::Owned(_))) {
            return None;
        }
        i.write_into(&self.0, off, buf).ok().map(|(n, at)| (n, at + n))
    }

    fn id(&self) -> (usize, u64) {
        self.0.id()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn meta(&self) -> Meta {
        self.0.meta_kept(&self.0.see())
    }

    fn stat_meta(&self) -> Meta {
        self.0.meta_in(&self.0.see())
    }

    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        let i = self.0.see();
        let Some(d) = i.bytes() else { return Err(if self.0.is_dir() { -EISDIR } else { crate::why::inval() }) };
        let len = buf.len();
        let n = d.each_part(off, len, |at, part, n| {
            match part {
                Some(p) => buf[at..at + n].copy_from_slice(p),
                None => buf[at..at + n].fill(0),
            }
            true
        });
        Ok(n.unwrap_or(0))
    }

    /// Linux の shmem_encode_fh: 12 バイト (generation、番号の下と上) で種類 1。親つき (connectable) は解けないので作らない
    fn encode_fh(&self, parent: Option<&InodeRef>) -> Option<(i32, Vec<u8>)> {
        if parent.is_some() {
            return None;
        }
        let mut v = Vec::with_capacity(12);
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(&(self.0.ino as u32).to_le_bytes());
        v.extend_from_slice(&((self.0.ino >> 32) as u32).to_le_bytes());
        Some((1, v))
    }

    fn can_decode_fh(&self) -> (bool, bool) {
        (true, false)
    }

    /// Linux の shmem_fh_to_dentry (種類は見ない。12 バイトより短ければ ESTALE): aios の tmpfs の番号は使いまわさない
    /// ので generation は 0。根から名前のあるものをさがす (パスもわかる。消して名前のないものは見つからない)
    fn decode_fh(&self, me: &InodeRef, _ty: i32, fh: &[u8]) -> Result<(InodeRef, Option<String>), i64> {
        const ESTALE: i64 = 116;
        if fh.len() < 12 {
            return Err(-ESTALE);
        }
        let w = |i: usize| u32::from_le_bytes(fh[i..i + 4].try_into().unwrap());
        let ino = w(4) as u64 | (w(8) as u64) << 32;
        if w(0) != 0 {
            return Err(-ESTALE);
        }
        if self.0.ino == ino {
            return Ok((me.clone(), Some(String::new())));
        }
        let kids = |n: &Body, at: &str| -> Vec<(Arc<Body>, String)> {
            match n.see().names() {
                Ok(d) => d.kids.iter().map(|(name, k)| (k.body.clone(), if at.is_empty() { name.to_string() } else { alloc::format!("{}/{}", at, name) })).collect(),
                _ => Vec::new(),
            }
        };
        let mut stack = kids(&self.0, "");
        while let Some((n, p)) = stack.pop() {
            if n.ino == ino {
                return Ok((n.ticket(), Some(p)));
            }
            stack.extend(kids(&n, &p));
        }
        Err(-ESTALE)
    }

    /// ページを持っているか (mincore。tmpfs の中身はみなメモリ: 穴は持たない)
    fn resident(&self, foff: usize) -> Option<bool> {
        Some(match self.0.see().bytes()? {
            Data::Static(b) => foff < b.len(),
            Data::Owned(p) => p.pages.get(&(foff / PGSIZE)).is_some_and(|f| !f.blank()),
        })
    }

    // Linux の tmpfs と同じく、書いたページも DIRTY にはしない (noop_dirty_folio: 書き出すところがない)
    fn cache_bits(&self, w: &mut crate::vfs::CacheBits) -> u64 {
        let have = crate::vfs::CacheBits::HAVE;
        match self.0.see().bytes() {
            Some(Data::Static(b)) => {
                let n = b.len().div_ceil(PGSIZE) as u64;
                (w.from..w.end().min(n)).for_each(|p| w.set(have, p));
                if n > w.end() { w.end() } else { u64::MAX }
            }
            Some(Data::Owned(d)) => {
                let end = w.end() as usize;
                d.pages.range(w.from as usize..end).filter(|(_, f)| !f.blank()).for_each(|(&p, _)| w.set(have, p as u64));
                d.pages.range(end..).next().map_or(u64::MAX, |(&p, _)| p as u64)
            }
            None => u64::MAX,
        }
    }

    /// ファイルの foff のページそのもの (参照をひとつ足して)。Linux の tmpfs (shmem_fault) と同じく、読むだけでも
    /// ページをとる (穴は 0 のページに。上限なら ENOSPC: SIGBUS)。まわりのページ (fault-around: noio で呼ぶ) の穴は
    /// None で、ページを作らない (Linux の filemap_map_pages はページキャッシュにあるものだけを写す)
    fn page_frame(&self, foff: usize, _alloc: bool, _ra: &crate::vfs::FaultRa) -> Result<Option<*mut u8>, i64> {
        if foff % PGSIZE != 0 {
            return Err(crate::why::inval());
        }
        if self.0.ty != S_IFREG {
            return Err(-ENODEV);
        }
        let pi = foff / PGSIZE;
        // もうあれば、変えずに
        let have = {
            let i = self.0.see();
            i.framed.store(true, Ordering::Relaxed);
            match i.bytes() {
                Some(Data::Owned(p)) => p.pages.get(&pi).filter(|f| !f.blank()).map(|f| {
                    crate::kalloc::get(f.at());
                    f.at()
                }),
                _ => None,
            }
        };
        if have.is_some() || crate::proc::noio_on() {
            return Ok(have);
        }
        let mut i = self.0.edit();
        let frame = i.own_pages(&self.0.sb)?.frame(pi, false)?;
        crate::kalloc::get(frame);
        Ok(Some(frame))
    }

    fn size_held(&self, f: &mut dyn FnMut(usize)) {
        let i = self.0.see();
        f(i.bytes().map_or(0, Data::len))
    }

    /// 写しで書いた: 中身はもうページにある。更新時刻をいまに
    fn page_written(&self, _foff: usize, touch: bool) -> Result<(), i64> {
        if touch {
            self.0.edit().touch();
        }
        Ok(())
    }

    /// 写しで書いたページは、もうファイルの中身 (書き戻すところがない)
    fn mapped_writeback(&self) -> bool {
        false
    }

    fn write_at(&self, off: usize, buf: &[u8]) -> Result<usize, i64> {
        self.with_pages(|i| i.write_into(&self.0, Some(off), buf)).map(|r| r.0)
    }

    fn write_append(&self, buf: &[u8]) -> Result<(usize, usize), i64> {
        self.with_pages(|i| i.write_into(&self.0, None, buf))
    }

    fn truncate(&self, len: usize) -> Result<(), i64> {
        // 中身が変わる: ページキャッシュ (vm.rs) にある分を捨てる
        self.0.told();
        let size = self.meta().size as usize;
        if let Some(s) = self.0.see().seals
            && ((len < size && s & F_SEAL_SHRINK != 0) || (len > size && s & F_SEAL_GROW != 0))
        {
            return Err(-EPERM);
        }
        if len < size && self.0.ty == S_IFREG {
            // 写しているところから、なくなるページを外す (vm.rs)
            crate::vm::drop_file_pages(self.id(), len.div_ceil(PGSIZE), usize::MAX, true);
        }
        let gone = self.with_pages(|i| {
            let p = i.own_pages(&self.0.sb)?;
            let same = p.len == len;
            let gone = p.truncate(len);
            // 大きさが変わらなければ時刻も変えない (Linux の shmem_setattr。truncate(2) はそれだけ。ftruncate(2) は
            // ATTR_MTIME | ATTR_CTIME も渡すので、sysfile::ftruncate が変える)
            if !same {
                i.touch();
            }
            Ok(gone)
        })?;
        if let Some(g) = gone {
            g.go();
        }
        Ok(())
    }

    fn fallocate(&self, mode: u32, off: u64, len: u64, modified: &dyn Fn() -> Result<(), i64>) -> Result<(), i64> {
        const KEEP_SIZE: u32 = 0x01;
        const PUNCH_HOLE: u32 = 0x02;
        const ZERO_RANGE: u32 = 0x10;
        // Linux の shmem_fallocate: できるのは KEEP_SIZE と PUNCH_HOLE だけ。封を見て、うまくいったら file_modified。
        // 場所をとるときは、ページをほんとうにとる (Frame::blank: 書くまで穴として読む)。とれなければ、とっただけのものを返して
        // ENOSPC か ENOMEM: posix_fallocate ができたと言えば、あとから写しで書いても SIGBUS にならない (PostgreSQL は
        // /dev/shm の共有メモリをそうして作る)
        // aios がえらんだちがい (zero-range-tmpfs): ZERO_RANGE もできる (ext4 と同じく 0 にして、KEEP_SIZE でなければ
        // 大きくする)。穴をあけてから場所をとるのと同じで、封は先に両方 (書く、大きくする) を見る。Linux の tmpfs は
        // EOPNOTSUPP で、使う人は穴をあけて場所をとりなおす。doc/linux.md の「aios がえらんだちがい」
        if mode & !(KEEP_SIZE | PUNCH_HOLE | ZERO_RANGE) != 0 {
            return Err(-EOPNOTSUPP);
        }
        let end = off.checked_add(len).ok_or_else(|| crate::why::inval())? as usize;
        self.0.told();
        let zero = mode & (PUNCH_HOLE | ZERO_RANGE) != 0;
        {
            let i = self.0.see();
            let Some(d) = i.bytes() else { return Err(-EOPNOTSUPP) };
            let seals = i.seals.unwrap_or(0);
            if zero && seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 || mode & PUNCH_HOLE == 0 && seals & F_SEAL_GROW != 0 && end > d.len() {
                return Err(-EPERM);
            }
        }
        if zero {
            // まるごとのページは、写しているところから外す (Linux の unmap_mapping_range)
            let (first, last) = ((off as usize).div_ceil(PGSIZE), end / PGSIZE);
            if first < last {
                crate::vm::drop_file_pages(self.id(), first, last - 1, false);
            }
            if let Some(g) = self.with_pages(|i| Ok(i.own_pages(&self.0.sb)?.punch(off as usize, end)))? {
                g.go();
            }
        }
        if mode & PUNCH_HOLE == 0 {
            self.reserve(off as usize / PGSIZE, end.div_ceil(PGSIZE))?;
            if mode & KEEP_SIZE == 0 {
                // 伸ばすだけなので、外すページはない
                self.with_pages(|i| {
                    let p = i.own_pages(&self.0.sb)?;
                    if end > p.len {
                        p.truncate(end);
                    }
                    Ok(())
                })?;
            }
        }
        self.0.told();
        modified()?;
        self.0.edit().touch();
        Ok(())
    }

    fn seals(&self) -> Option<u32> {
        // memfd でない tmpfs のファイルは、もう何も足せない (Linux の shmem_get_inode の F_SEAL_SEAL)
        self.0.see().seals.or((self.0.ty == S_IFREG).then_some(F_SEAL_SEAL))
    }

    // Linux の memfd_add_seals
    fn add_seals(&self, mut s: u32) -> Result<(), i64> {
        let cur = self.seals().ok_or_else(|| crate::why::inval())?;
        if s & !(F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE | F_SEAL_EXEC) != 0 {
            return Err(crate::why::inval());
        }
        if cur & F_SEAL_SEAL != 0 {
            return Err(-EPERM);
        }
        // 実行できるものを封じれば、中身も (はじめから W^X に)
        if s & F_SEAL_EXEC != 0 && self.meta().mode & 0o111 != 0 {
            s |= F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE;
        }
        // 書ける (mprotect で書けるようにできる) 共有の写しが残っていれば EBUSY: 封のあとに中身が変わってはいけない
        if s & F_SEAL_WRITE != 0 && cur & F_SEAL_WRITE == 0 && crate::vm::file_maps(self.id(), |v| v.shared && !v.nowrite) > 0 {
            return Err(-16); // EBUSY
        }
        self.0.edit().seals = Some(cur | s);
        Ok(())
    }

    fn readlink(&self) -> Result<String, i64> {
        match &self.0.see().node {
            Node::Symlink(t) => Ok(t.clone()),
            _ => Err(crate::why::inval()),
        }
    }

    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        self.0.kid(name).map(|k| k.ticket())
    }

    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        Ok(self.0.see().names()?.kids.iter().map(|(name, k)| DirEntry { name: name.to_string(), ino: k.body.ino, mode: k.body.ty }).collect())
    }

    fn readdir_offsets(&self, pos: u64, f: &mut dyn FnMut(u64, &str, u64, u32) -> bool) -> Option<Result<(), i64>> {
        let i = self.0.see();
        let d = match i.names() {
            Ok(d) => d,
            Err(e) => return Some(Err(e)),
        };
        let _ = d.from_pos(pos).all(|(name, k)| f(k.off, name, k.body.ino, k.body.ty));
        Some(Ok(()))
    }

    fn create(&self, name: &str, mode: u32, node: NewNode) -> Result<InodeRef, i64> {
        name_room()?;
        let _e = fs_lock();
        crate::vfs::name_changed(self.id(), name);
        let (mode, owner) = self.0.heir(node.type_bits() | (mode & 0o7777));
        let (node, nlink) = match node {
            NewNode::File => (Node::File(Data::Owned(Pages::new(&self.0.sb))), 1),
            NewNode::Dir => (Node::Dir(Dir::default()), 2),
            NewNode::Symlink(t) => (Node::Symlink(t), 1),
            NewNode::Dev(ma, mi) | NewNode::Blk(ma, mi) => (Node::Dev(ma, mi), 1),
            // 中身のない特別なもの (種類は mode で見分ける)
            NewNode::Fifo | NewNode::Sock => (Node::Fifo, 1),
        };
        let child = new_body(&self.0.sb, mode, owner, nlink, node)?;
        self.0.insert_at(name, &child, None)?;
        Ok(child.ticket())
    }

    fn seek_data(&self, off: u64, hole: bool) -> Option<Result<u64, i64>> {
        match self.0.see().bytes() {
            Some(Data::Owned(p)) => Some(p.seek(off as usize, hole).map(|x| x as u64)),
            _ => None,
        }
    }

    fn tmpfile(&self, mode: u32, linkable: bool) -> Result<InodeRef, i64> {
        if !self.0.is_dir() {
            return Err(-ENOTDIR);
        }
        name_room()?;
        let (mode, owner) = self.0.heir(S_IFREG | (mode & 0o7777));
        let t = new_body(&self.0.sb, mode, owner, 0, Node::File(Data::Owned(Pages::new(&self.0.sb))))?;
        t.edit().linkable = linkable;
        Ok(t.ticket())
    }

    fn link(&self, name: &str, target: &InodeRef) -> Result<(), i64> {
        let _e = fs_lock();
        crate::vfs::name_changed(self.id(), name);
        let t = self.peer(target)?;
        if t.is_dir() {
            return Err(-EPERM);
        }
        let more = {
            let i = t.see();
            // リンクが 0 (消したが開いているもの) は、O_TMPFILE の linkable なものだけ (Linux の vfs_link)
            if i.attr.nlink == 0 && !i.linkable {
                return Err(-ENOENT);
            }
            // つけたしたリンクも 1 つに数える (Linux の shmem_link。はじめの名前は inode の分)
            i.attr.nlink > 0
        };
        name_room()?;
        if more {
            self.0.sb.take_inode()?;
        }
        if let Err(e) = self.0.insert_at(name, &t, None) {
            if more {
                self.0.sb.put_inode();
            }
            return Err(e);
        }
        let mut i = t.edit();
        i.linkable = false;
        i.attr.nlink += 1;
        Ok(())
    }

    fn unlink(&self, name: &str, rmdir: bool) -> Result<(), i64> {
        let _e = fs_lock();
        crate::vfs::name_changed(self.id(), name);
        self.0.drop_name(name, rmdir)
    }

    fn rename(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        let _e = fs_lock();
        crate::vfs::name_changed(self.id(), old);
        crate::vfs::name_changed(newdir.id(), new);
        self.0.rename_in(old, &self.peer(newdir)?, new, None)
    }

    fn rename_whiteout(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<Option<InodeRef>, i64> {
        let _e = fs_lock();
        crate::vfs::name_changed(self.id(), old);
        crate::vfs::name_changed(newdir.id(), new);
        // 先に作る: 数の上限 (ENOSPC) なら、名前も変えない
        let (mode, owner) = self.0.heir(crate::vfs::S_IFCHR);
        let mark = new_body(&self.0.sb, mode, owner, 1, Node::Dev(0, 0))?;
        self.0.rename_in(old, &self.peer(newdir)?, new, Some(mark.clone()))?;
        Ok(Some(mark.ticket()))
    }

    fn exchange(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        let _e = fs_lock();
        crate::vfs::name_changed(self.id(), old);
        crate::vfs::name_changed(newdir.id(), new);
        let nd = self.peer(newdir)?;
        let (a, b) = (self.0.kid(old)?, nd.kid(new)?);
        if a.ino == b.ino {
            return Ok(());
        }
        // 自分の下のものとは入れかえられない
        if (a.is_dir() && inside(&nd, &a)) || (b.is_dir() && inside(&self.0, &b)) {
            return Err(crate::why::inval());
        }
        // ディレクトリがほかの親へ移ったら、親のリンクの数 (.. の分) と、親の番号も
        for (d, name, came, went) in [(&self.0, old, &b, &a), (&nd, new, &a, &b)] {
            let mut i = d.edit();
            i.names_mut()?.swap_in(name, came.clone());
            i.attr.nlink = i.attr.nlink + came.is_dir() as u32 - went.is_dir() as u32;
            i.touch();
            drop(i);
            if came.is_dir() {
                came.edit().names_mut()?.up = d.ino;
            }
        }
        Ok(())
    }

    fn set_mode(&self, mode: u32) -> Result<(), i64> {
        let _e = fs_lock();
        {
            let mut i = self.0.edit();
            // 実行のビットを封じた memfd (Linux の shmem_setattr)
            if i.seals.is_some_and(|s| s & F_SEAL_EXEC != 0) && (mode ^ i.attr.mode) & 0o111 != 0 {
                return Err(-EPERM);
            }
            i.attr.mode = self.0.ty | (mode & 0o7777);
            i.attr.ctime = i.stamp();
        }
        if self.0.is_dir() {
            crate::vfs::dir_changed(self.id());
        }
        Ok(())
    }

    fn set_owner(&self, uid: Option<u32>, gid: Option<u32>) -> Result<(), i64> {
        let _e = fs_lock();
        {
            let mut i = self.0.edit();
            i.attr.uid = uid.unwrap_or(i.attr.uid);
            i.attr.gid = gid.unwrap_or(i.attr.gid);
            i.attr.ctime = i.stamp();
        }
        if self.0.is_dir() {
            crate::vfs::dir_changed(self.id());
        }
        Ok(())
    }

    fn set_mtime(&self, ns: u64) -> Result<(), i64> {
        self.0.edit().attr.mtime = ns;
        Ok(())
    }

    fn set_atime(&self, ns: u64) -> Result<(), i64> {
        self.0.edit().attr.atime = ns;
        Ok(())
    }

    // [lockless]
    fn atime_gran(&self) -> u64 {
        1
    }

    fn set_times(&self, atime: Option<u64>, mtime: Option<u64>) -> Result<(), i64> {
        let mut i = self.0.edit();
        i.attr.atime = atime.unwrap_or(i.attr.atime);
        i.attr.mtime = mtime.unwrap_or(i.attr.mtime);
        i.attr.ctime = i.stamp();
        Ok(())
    }

    fn fs_stats(&self) -> Option<String> {
        let (used, limit) = stats();
        Some(alloc::format!("{{\"pages\":{},\"limit\":{}}}", used, limit))
    }

    fn statfs(&self) -> [u8; 120] {
        // df に出る大きさは、この tmpfs の上限 (Linux の shmem_statfs: 限りなしなら 0)。空きは、みなの上限と RAM の空きまで
        let sb = &self.0.sb;
        let (max, used) = (sb.max_blocks.load(Ordering::Relaxed), sb.blocks.load(Ordering::Relaxed));
        let free = max.saturating_sub(used).min(limit().saturating_sub(USED.load(Ordering::Relaxed))).min(crate::kalloc::nfree());
        let (files, inodes) = (sb.max_inodes.load(Ordering::Relaxed), sb.inodes.load(Ordering::Relaxed));
        let mut b = statfs_bytes(0x0102_1994, PGSIZE as u64, max as u64, free as u64, files as u64, files.saturating_sub(inodes) as u64);
        b[56..64].copy_from_slice(&fsid(sb.id).to_le_bytes());
        b
    }
}

/// 大きなロックなしの作る・消す・開く・引く・並べる (fastdir.rs) の相手: どの tmpfs も。ディレクトリは番号から引く (DIRS)
pub struct Fast;

impl crate::fastdir::FastFs for Fast {
    // [lockless]
    fn fast_create(&self, dir: (usize, u64), name: &str, mode: u32, c: &crate::cred::Cred) -> Option<(InodeRef, file::Stat, u64)> {
        // setgid のものは、作る人のグループを見るふつうの道で (Linux の mode_strip_sgid)
        if name.len() > 255 || name.is_empty() || name == "." || name == ".." || mode & crate::cred::S_ISGID != 0 {
            return None;
        }
        name_room().ok()?;
        let d = dir_at(dir)?;
        let mut i = d.edit();
        let pm = d.meta_kept(&i);
        if pm.nlink == 0 || !c.may(&pm, crate::cred::W | crate::cred::X, false) || i.names().ok()?.kids.contains_key(name) {
            return None;
        }
        let gid = if pm.mode & crate::cred::S_ISGID != 0 { pm.gid } else { c.fsgid };
        let b = new_body(&d.sb, S_IFREG | (mode & 0o7777), (c.fsuid, gid), 1, Node::File(Data::Owned(Pages::new(&d.sb)))).ok()?;
        // 版と stat は、まだだれも引けないあいだに
        let ver = crate::statc::ino_ver(b.id());
        let st = file::Stat::of_meta(&b.meta_in(&b.see()), d.sb.id);
        i.names_mut().ok()?.put_name(name, Arc::clone(&b), None);
        i.touch();
        drop(i);
        Some((b.ticket(), st, ver))
    }

    /// だれも持っていない (開いている、写している、パスの覚えにある、ほかの名前のある) ふつうのファイルだけ
    // [lockless]
    fn fast_unlink(&self, dir: (usize, u64), name: &str, c: &crate::cred::Cred) -> crate::fastdir::FastUnlink {
        use crate::fastdir::FastUnlink::{Done, No};
        let Some(d) = dir_at(dir) else { return No };
        let mut i = d.edit();
        let pm = d.meta_kept(&i);
        if pm.nlink == 0 || !c.may(&pm, crate::cred::W | crate::cred::X, false) {
            return No;
        }
        {
            let Some(k) = i.names().ok().and_then(|d| d.kids.get(name)) else { return No };
            // ディレクトリのロックの中なので、いま 1 なら、ふえない
            if k.body.ty != S_IFREG || Arc::strong_count(&k.body) != 1 {
                return No;
            }
            let m = k.body.meta_kept(&k.body.see());
            // スティッキーなディレクトリでは、持ち主だけ (ほかは CAP_FOWNER を見るふつうの道で)。たくさんのページは、すこしずつ返す道で
            if pm.mode & crate::cred::S_ISVTX != 0 && c.fsuid != pm.uid && c.fsuid != m.uid || m.blocks > 8 * MANY as u64 {
                return No;
            }
        }
        let gone = i.names_mut().ok().and_then(|d| d.take_name(name));
        i.touch();
        drop(i);
        // 中身は、ロックを放してから
        drop(gone);
        Done
    }

    // 名前と合わせて引く (fast_meta) ので、ディレクトリのものだけ
    // [lockless]
    fn cached_meta(&self, id: (usize, u64)) -> Option<Meta> {
        self.inode_meta(id)
    }

    // [lockless]
    fn inode_meta(&self, id: (usize, u64)) -> Option<Meta> {
        let d = dir_at(id)?;
        let m = d.meta_in(&d.see());
        Some(m)
    }

    // [lockless]
    fn fast_meta(&self, dir: (usize, u64), name: &str, ino: u64) -> Option<Meta> {
        let d = dir_at(dir)?;
        let i = d.see();
        let b = &i.names().ok()?.kids.get(name).filter(|k| k.body.ino == ino)?.body;
        let m = b.meta_in(&b.see());
        Some(m)
    }

    // [lockless]
    fn fast_lookup(&self, dir: (usize, u64), name: &str, c: &crate::cred::Cred) -> Option<Option<(u64, Meta, u64)>> {
        let d = dir_at(dir)?;
        let i = d.see();
        if !c.may(&d.meta_kept(&i), crate::cred::X, false) {
            return None;
        }
        let Some(k) = i.names().ok()?.kids.get(name) else { return Some(None) };
        let ver = crate::statc::ino_ver(k.body.id());
        let m = k.body.meta_in(&k.body.see());
        Some(Some((k.body.ino, m, ver)))
    }

    // [lockless]
    fn fast_open(&self, dir: (usize, u64), name: &str, ino: u64, perm: u32, want_dir: bool, c: &crate::cred::Cred) -> Option<InodeRef> {
        if want_dir && perm & crate::cred::W != 0 {
            return None;
        }
        let d = dir_at(dir)?;
        let i = d.see();
        if !c.may(&d.meta_kept(&i), crate::cred::X, false) {
            return None;
        }
        let b = &i.names().ok()?.kids.get(name).filter(|k| k.body.ino == ino)?.body;
        let ok = b.ty == if want_dir { S_IFDIR } else { S_IFREG } && c.may(&b.meta_kept(&b.see()), perm, false);
        ok.then(|| b.ticket())
    }

    // [lockless]
    fn dir_end(&self) -> u64 {
        DIR_OFFSET_EOD
    }

    // [lockless]
    fn fast_readdir(&self, dir: (usize, u64), pos: u64, max: usize, names: &mut Vec<u8>) -> Option<crate::fastdir::Entries> {
        let b = dir_at(dir)?;
        let i = b.see();
        let d = i.names().ok()?;
        // 根の .. は、マウント先の親 (ふつうの道が答える)
        if i.attr.nlink == 0 || pos < 2 && d.up == 0 {
            return None;
        }
        let (mut out, mut used) = (Vec::new(), 0);
        let mut put = |pos: u64, ino: u64, ty: u32, name: &str| {
            out.push((pos, ino, ty, names.len() as u32, name.len() as u8));
            names.extend_from_slice(name.as_bytes());
            used += (19 + name.len() + 1 + 7) & !7;
            used <= max
        };
        let _ = (pos != 0 || put(0, b.ino, S_IFDIR, ".")) && (pos > 1 || put(1, d.up, S_IFDIR, "..")) && (pos >= DIR_OFFSET_EOD || d.from_pos(pos).all(|(name, k)| put(k.off, k.body.ino, k.body.ty, name)));
        Some(out)
    }
}

/// f_fsid (fanotify の FID もこれ): Linux の shmem_statfs はマウントのときに作った乱数の uuid から。aios は起動ごとの
/// 乱数とファイルシステムの番号から (同じファイルシステムなら同じ、0 にはしない)
fn fsid(fs: usize) -> u64 {
    static SALT: AtomicU64 = AtomicU64::new(0);
    let mut salt = SALT.load(Ordering::Relaxed);
    if salt == 0 {
        let v = ((crate::rand::u32() as u64) << 32 | crate::rand::u32() as u64) | 1;
        salt = match SALT.compare_exchange(0, v, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => v,
            Err(old) => old,
        };
    }
    // splitmix64
    let mut z = salt ^ (fs as u64).wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (z ^ (z >> 31)) | 1
}

pub fn statfs_bytes(magic: u64, bsize: u64, blocks: u64, bfree: u64, files: u64, ffree: u64) -> [u8; 120] {
    let mut b = [0u8; 120];
    let fields = [(0, magic), (8, bsize), (16, blocks), (24, bfree), (32, bfree), (40, files), (48, ffree), (64, 255), (72, bsize)];
    for (off, v) in fields {
        b[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    b
}
