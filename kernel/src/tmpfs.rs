// tmpfs: メモリ上のファイルシステム
use crate::cell::{Bkl, RefCell};
use crate::vfs::*;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicUsize, Ordering};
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
        Arc::new(Sb { anon, id: new_fs_id(), max_blocks: AtomicUsize::new(max_blocks), blocks: AtomicUsize::new(0), max_inodes: AtomicUsize::new(max_inodes), inodes: AtomicUsize::new(0) })
    }

    /// n を 1 つふやす。上限までなら
    fn take(n: &AtomicUsize, max: &AtomicUsize) -> Result<(), i64> {
        let max = max.load(Ordering::Relaxed);
        n.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| (max == 0 || v < max).then_some(v + 1)).map(|_| ()).map_err(|_| -ENOSPC)
    }

    /// inode かリンクを 1 つ (Linux の shmem_reserve_inode)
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

fn take_page(p: &Pages) -> Result<*mut u8, i64> {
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
    let Some(page) = crate::kalloc::alloc() else {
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

    fn read(&self, off: usize, buf: &mut [u8]) -> usize {
        let n = buf.len().min(self.len.saturating_sub(off));
        let mut done = 0;
        while done < n {
            let pos = off + done;
            let (pi, po) = (pos / PGSIZE, pos % PGSIZE);
            let k = (PGSIZE - po).min(n - done);
            match self.pages.get(&pi) {
                Some(f) => unsafe { core::ptr::copy_nonoverlapping(f.at().add(po), buf[done..].as_mut_ptr(), k) },
                None => buf[done..done + k].fill(0),
            }
            done += k;
        }
        n
    }

    /// [from, upto) のうち、ページ pi の中を 0 に (ページがあれば)
    fn zero_in(&self, pi: usize, from: usize, upto: usize) {
        if let Some(f) = self.pages.get(&pi) {
            let (a, b) = (from.max(pi * PGSIZE) - pi * PGSIZE, upto.min((pi + 1) * PGSIZE) - pi * PGSIZE);
            if a < b {
                unsafe { core::ptr::write_bytes(f.at().add(a), 0, b - a) };
            }
        }
    }

    /// 書くか写すページ pi (なければとる)。もう穴ではない
    fn frame(&mut self, pi: usize) -> Result<*mut u8, i64> {
        if let Some(f) = self.pages.get_mut(&pi) {
            *f = Frame::new(f.at(), false);
            return Ok(f.at());
        }
        let p = take_page(self)?;
        self.pages.insert(pi, Frame::new(p, false));
        Ok(p)
    }

    /// 場所をとる (Linux の shmem_fallocate): ページ [from, to) のうち、ないものを多くて max 枚。次に見るところ
    fn reserve(&mut self, from: usize, to: usize, max: usize) -> Result<usize, i64> {
        let to = to.min(from.saturating_add(max));
        for pi in from..to {
            if !self.pages.contains_key(&pi) {
                let p = take_page(self)?;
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
    fn write(&mut self, off: usize, buf: &[u8]) -> Result<usize, i64> {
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
            let p = match self.frame(pi) {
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

    fn truncate(&mut self, len: usize) {
        if len > self.len {
            // 伸ばす: 終わりのページの、終わりの先を 0 に (写しで書いたものがあれば消える)
            self.zero_in(self.len / PGSIZE, self.len, len);
        }
        // 同じ大きさでも、終わりの先にとってある場所 (KEEP_SIZE の fallocate) は返す (Linux の shmem_setattr)
        if len <= self.len {
            let keep = len.div_ceil(PGSIZE);
            let gone = self.pages.split_off(&keep);
            self.let_go(gone);
        }
        if len < self.len {
            // 残ったページの後ろを 0 に
            self.zero_in(len / PGSIZE, len, usize::MAX);
        }
        self.len = len;
    }

    /// [from, to) を 0 に (fallocate の PUNCH_HOLE。Linux の shmem_truncate_range): まるごと入るページは捨てて穴に、
    /// はしのページは、あれば中の分を 0 に
    fn punch(&mut self, from: usize, to: usize) {
        if from >= to {
            return;
        }
        if from % PGSIZE != 0 {
            self.zero_in(from / PGSIZE, from, to);
        }
        if to % PGSIZE != 0 {
            self.zero_in(to / PGSIZE, from, to);
        }
        let (first, last) = (from.div_ceil(PGSIZE), to / PGSIZE);
        if first < last {
            let mut mid = self.pages.split_off(&first);
            let mut rest = mid.split_off(&last);
            self.pages.append(&mut rest);
            self.let_go(mid);
        }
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

impl Drop for Pages {
    fn drop(&mut self) {
        let gone = core::mem::take(&mut self.pages);
        self.let_go(gone);
    }
}

impl Pages {
    /// 外したページを返す。たくさんなら、呼び出しの終わりに、すこしずつ (vfs::later: 768 MiB で、ほかの人が 9 ms 待った)
    fn let_go(&self, gone: BTreeMap<usize, Frame>) {
        if gone.is_empty() {
            return;
        }
        let many = gone.len() > 4096 && crate::smp::holding();
        let gone = Gone { sb: self.sb.clone(), paid: self.paid.is_some(), pages: RefCell::new(gone.into_iter()) };
        if many {
            crate::vfs::later(Rc::new(gone));
        }
    }
}

/// ファイルから外して、まだ返していないページ
struct Gone {
    sb: Arc<Sb>,
    paid: bool,
    pages: RefCell<alloc::collections::btree_map::IntoIter<usize, Frame>>,
}

impl Gone {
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

    fn read(&self, off: usize, buf: &mut [u8]) -> usize {
        match self {
            Data::Static(b) => {
                let off = off.min(b.len());
                let n = buf.len().min(b.len() - off);
                buf[..n].copy_from_slice(&b[off..off + n]);
                n
            }
            Data::Owned(p) => p.read(off, buf),
        }
    }

    fn owned(&mut self, sb: &Arc<Sb>) -> Result<&mut Pages, i64> {
        if let Data::Static(b) = self {
            let mut p = Pages::new(sb);
            if p.write(0, b)? < b.len() {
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
    Dir(BTreeMap<String, Rc<TmpInode>>),
    Symlink(String),
    Dev(u32, u32),
    Fifo,
}

/// ディレクトリの項目の読む位置と順 (Linux 6.18 の tmpfs: simple_offset の offset と、d_children の並び)。
/// offset は名前を入れたときに 3 から順に決まり、読む順は新しく入ったものから (d_children の頭に足す)。
/// readdir は位置 (lseek) の名前、つまり offset がそれより大きくない最後のものから、並びの順に読む
#[derive(Default)]
struct DirPos {
    /// 名前 → (offset, 並びの番号: 大きいほど新しい)
    names: BTreeMap<String, (u64, u64)>,
    by_off: BTreeMap<u64, String>,
    by_seq: BTreeMap<u64, String>,
    next_off: u64,
    next_seq: u64,
}

/// 名前につける offset の始まり (0 と 1 は . と ..、2 は「最初の名前から」)
const DIR_OFFSET_MIN: u64 = 3;
/// 終わりまで読んだときの位置 (Linux の DIR_OFFSET_EOD)
pub const DIR_OFFSET_EOD: u64 = i32::MAX as u64;

impl DirPos {
    /// name を並びの先頭に入れる。off があればその offset で (上書きする rename は、上書きされた名前の offset を
    /// 引きつぐ: simple_offset_rename)、なければ次の空いた offset (終わりまで来たら 3 から: mtree_alloc_cyclic)
    fn add(&mut self, name: &str, off: Option<u64>) {
        self.remove(name);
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
        self.names.insert(name.into(), (off, self.next_seq));
        self.by_off.insert(off, name.into());
        self.by_seq.insert(self.next_seq, name.into());
    }

    fn remove(&mut self, name: &str) -> Option<u64> {
        let (off, seq) = self.names.remove(name)?;
        self.by_off.remove(&off);
        self.by_seq.remove(&seq);
        Some(off)
    }

    /// 名前と offset はそのままで、並びの先頭へ (RENAME_EXCHANGE: d_exchange は両方を d_children の頭に)
    fn to_front(&mut self, name: &str) {
        if let Some(&(off, _)) = self.names.get(name) {
            self.add(name, Some(off));
        }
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

pub struct TmpInode {
    sb: Arc<Sb>,
    ino: u64,
    attr: RefCell<Attr>,
    node: RefCell<Node>,
    /// memfd の封 (F_SEAL_*)。memfd でなければ None
    seals: core::cell::Cell<Option<u32>>,
    /// O_TMPFILE で O_EXCL なしに作った、まだ名前のないもの (link で一度だけ名前をつけられる)
    linkable: core::cell::Cell<bool>,
    /// ディレクトリ: 項目の読む位置と順
    pos: RefCell<DirPos>,
}

pub const F_SEAL_SEAL: u32 = 1;
pub const F_SEAL_SHRINK: u32 = 2;
pub const F_SEAL_GROW: u32 = 4;
pub const F_SEAL_WRITE: u32 = 8;
pub const F_SEAL_FUTURE_WRITE: u32 = 0x10;
pub const F_SEAL_EXEC: u32 = 0x20;

static NEXT_INO: Bkl<u64> = Bkl::new(1);

/// inode の数 (/proc/ai/mem の tmpfs)
static INODES: Bkl<usize> = Bkl::new(0);

pub fn inodes() -> usize {
    *INODES.get()
}

/// 名前か inode を 1 つふやしてよいか: 名前もリンク先もヒープにあり、消すまでのこる (heap::keep)。だめなら ENOSPC
fn room() -> Result<(), i64> {
    crate::heap::keep(crate::memlayout::PGSIZE).map_err(|_| -ENOSPC)
}

impl Drop for TmpInode {
    fn drop(&mut self) {
        *INODES.get() -= 1;
        self.sb.put_inode();
        // 中のものは 1 つずつ (ふつうに落とすと、深いディレクトリでカーネルのスタックがあふれる)
        let mut kids = crate::heap::Bag::new();
        if let Node::Dir(m) = self.node.get_mut() {
            kids.extend(core::mem::take(m).into_values());
        }
        while let Some(c) = kids.pop() {
            if Rc::strong_count(&c) == 1
                && let Node::Dir(m) = &mut *c.node.borrow_mut()
            {
                kids.extend(core::mem::take(m).into_values());
            }
        }
        // 写したページ (MAP_PRIVATE) がページキャッシュに残っていれば捨てる (番号はまた使わないが、残ったままになる)
        crate::vm::file_changed((self.sb.id, self.ino));
    }
}

/// tmpfs の時刻は細かい時計で (床に覚える: timer の粗い時計)
fn now() -> u64 {
    crate::timer::stamp_ns()
}

impl TmpInode {
    /// 数の上限 (Linux の nr_inodes) は、ここで見る
    fn new(sb: &Arc<Sb>, mode: u32, node: Node) -> Result<Rc<TmpInode>, i64> {
        sb.take_inode()?;
        *INODES.get() += 1;
        let ino = {
            let n = NEXT_INO.get();
            *n += 1;
            *n
        };
        let nlink = if matches!(node, Node::Dir(_)) { 2 } else { 1 };
        let t = now();
        Ok(Rc::new(TmpInode { sb: sb.clone(), ino, attr: RefCell::new(Attr { mode, uid: 0, gid: 0, nlink, mtime: t, ctime: t, atime: t, btime: t }), node: RefCell::new(node), seals: core::cell::Cell::new(None), linkable: core::cell::Cell::new(false), pos: RefCell::new(DirPos::default()) }))
    }

    fn touch(&self) {
        let mut a = self.attr.borrow_mut();
        a.mtime = now();
        a.ctime = a.mtime;
    }

    /// 同じ tmpfs の inode か
    fn downcast(i: &InodeRef, sb: &Arc<Sb>) -> Result<Rc<TmpInode>, i64> {
        let t = i.as_any().downcast_ref::<TmpInode>().ok_or(-EXDEV)?;
        if !Arc::ptr_eq(&t.sb, sb) {
            return Err(-EXDEV);
        }
        // 中身が TmpInode だと確かめたので、同じ Rc を具体的な型で取り出す
        let raw = Rc::into_raw(i.clone()) as *const TmpInode;
        Ok(unsafe { Rc::from_raw(raw) })
    }

    fn with_dir<T>(&self, f: impl FnOnce(&mut BTreeMap<String, Rc<TmpInode>>) -> Result<T, i64>) -> Result<T, i64> {
        match &mut *self.node.borrow_mut() {
            Node::Dir(m) => f(m),
            _ => Err(-ENOTDIR),
        }
    }

    /// 起動時に initramfs の中身を置く
    pub fn add_static(&self, name: &str, mode: u32, data: &'static [u8], mtime: u64) -> Result<(), i64> {
        let node = match mode & S_IFMT {
            S_IFDIR => Node::Dir(BTreeMap::new()),
            S_IFLNK => Node::Symlink(String::from_utf8_lossy(data).to_string()),
            _ => Node::File(Data::Static(data)),
        };
        let child = TmpInode::new(&self.sb, mode, node)?;
        child.attr.borrow_mut().mtime = mtime;
        // ほかのものと同じく (パスの覚えは、ないという答えも覚えている)
        crate::vfs::name_changed(self.id(), name);
        self.insert(name, child)
    }

    fn insert(&self, name: &str, child: Rc<TmpInode>) -> Result<(), i64> {
        self.insert_at(name, child, None)
    }

    /// off: 読む位置 (なければ新しく。上書きする rename は、上書きされた名前のものを)
    fn insert_at(&self, name: &str, child: Rc<TmpInode>, off: Option<u64>) -> Result<(), i64> {
        // 消したディレクトリ (開いたまま rmdir されたもの) には作れない (Linux の IS_DEADDIR)
        if self.attr.borrow().nlink == 0 {
            return Err(-ENOENT);
        }
        let is_dir = matches!(*child.node.borrow(), Node::Dir(_));
        self.with_dir(|m| {
            if m.contains_key(name) {
                return Err(-EEXIST);
            }
            m.insert(name.to_string(), child);
            Ok(())
        })?;
        self.pos.borrow_mut().add(name, off);
        if is_dir {
            self.attr.borrow_mut().nlink += 1;
        }
        self.touch();
        Ok(())
    }

    /// rename の中身。mark (RENAME_WHITEOUT) は、動かしたあとの元の名前に置くもの
    fn rename_in(&self, old: &str, newdir: &InodeRef, new: &str, mark: Option<Rc<TmpInode>>) -> Result<(), i64> {
        crate::vfs::name_changed(self.id(), old);
        crate::vfs::name_changed(newdir.id(), new);
        let nd = TmpInode::downcast(newdir, &self.sb)?;
        let child = self.with_dir(|m| m.get(old).cloned().ok_or(-ENOENT))?;
        let is_dir = matches!(*child.node.borrow(), Node::Dir(_));
        if is_dir && contains(&child, nd.ino) {
            return Err(crate::why::inval());
        }
        // 上書きするなら、その名前の読む位置を引きつぐ (Linux の simple_offset_rename)
        let mut keep = None;
        if let Ok(existing) = nd.with_dir(|m| m.get(new).cloned().ok_or(-ENOENT)) {
            if existing.ino == child.ino {
                return Ok(());
            }
            keep = nd.pos.borrow().names.get(new).map(|e| e.0);
            nd.unlink(new, is_dir)?;
        }
        self.with_dir(|m| Ok(m.remove(old)))?;
        self.pos.borrow_mut().remove(old);
        if is_dir {
            self.attr.borrow_mut().nlink -= 1;
        }
        if let Some(w) = mark {
            self.insert(old, w)?;
        }
        nd.insert_at(new, child, keep)?;
        self.touch();
        Ok(())
    }
}

/// どのディレクトリにも入っていないファイル (memfd_create)。みんな同じ見えない tmpfs のもの。
/// 作ったプロセスのもので、封は seals から始まる
pub fn anon_file(uid: u32, gid: u32, mode: u32, seals: u32) -> InodeRef {
    static SB: Bkl<Option<Arc<Sb>>> = Bkl::new(None);
    let sb = SB.get().get_or_insert_with(|| Sb::new(0, 0));
    let t = TmpInode::new(sb, S_IFREG | mode, Node::File(Data::Owned(Pages::new(sb)))).unwrap_or_else(|_| unreachable!());
    {
        let mut a = t.attr.borrow_mut();
        a.uid = uid;
        a.gid = gid;
        a.nlink = 0;
    }
    t.seals.set(Some(seals));
    t
}

/// 共有の無名の写し (MAP_SHARED | MAP_ANONYMOUS と、/dev/zero の MAP_SHARED) の中身: 名前のないファイル (Linux の
/// shmem_zero_setup)。ページはさわったときに作り、fork しても、mremap で動かしても、もう 1 つ写しても、同じもの。reserve なら
/// 大きさぶんを先に約束する (VM_NORESERVE でないもの)
pub fn shared_anon(len: usize, reserve: bool) -> InodeRef {
    static SB: Bkl<Option<Arc<Sb>>> = Bkl::new(None);
    let sb = SB.get().get_or_insert_with(|| Sb::with(0, 0, true));
    let mut pages = Pages::new(sb);
    pages.len = len;
    pages.paid = reserve.then(|| crate::commit::Shared::new(len / PGSIZE));
    let t = TmpInode::new(sb, S_IFREG | 0o777, Node::File(Data::Owned(pages))).unwrap_or_else(|_| unreachable!());
    {
        let mut a = t.attr.borrow_mut();
        let c = &crate::proc::current().cred;
        (a.uid, a.gid, a.nlink) = (c.fsuid, c.fsgid, 0);
    }
    t
}

pub fn new_root() -> Rc<TmpInode> {
    sized_root(None, None)
}

fn sized_root(blocks: Option<u64>, inodes: Option<u64>) -> Rc<TmpInode> {
    let sb = Sb::new(blocks.map_or(limit(), |b| b as usize), inodes.map_or(limit(), |n| n as usize));
    // 1 つめなので、上限には当たらない
    TmpInode::new(&sb, S_IFDIR | 0o755, Node::Dir(BTreeMap::new())).unwrap_or_else(|_| unreachable!())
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
fn memparse(s: &str) -> Option<(u64, &str)> {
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
    root.as_any().downcast_ref::<TmpInode>().map_or(Ok(()), |t| reconfigure_sb(&t.sb, o))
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
    /// ファイルのページ [first, last) の場所をとる (fallocate)。長いので少しずつ: あいだでは何も借りずに、空きをつくり、
    /// memory.max を見て、大きなロックをゆずる
    fn reserve(&self, first: usize, last: usize) -> Result<(), i64> {
        const EINTR: i64 = 4;
        const STEP: usize = 64;
        let max = self.sb.max_blocks.load(Ordering::Relaxed);
        if last - first > limit() || (max != 0 && last - first > max) {
            return Err(-ENOSPC);
        }
        let with = |f: &mut dyn FnMut(&mut Pages) -> Result<usize, i64>| match &mut *self.node.borrow_mut() {
            Node::File(d) => f(d.owned(&self.sb)?),
            _ => Err(-EOPNOTSUPP),
        };
        let mut at = first;
        while at < last {
            crate::vm::free_room(STEP * PGSIZE);
            let mut r = with(&mut |p| p.reserve(at, last, STEP));
            let me = crate::proc::current();
            crate::proc::give_way();
            if me.killed || crate::signal::fatal_pending(me) {
                r = Err(-EINTR);
            }
            match r {
                Ok(next) => at = next,
                Err(e) => {
                    let _ = with(&mut |p| {
                        p.unreserve(first, last.min(at + STEP));
                        Ok(0)
                    });
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}

impl Inode for TmpInode {
    fn reconfigure(&self, data: &str) -> Result<(), i64> {
        reconfigure_sb(&self.sb, &parse_data(data)?)
    }

    // ディレクトリの中の 1 つと、呼ぶ人の 1 つ (リンクがいくつもあれば、いつも true)
    fn others(&self, rc: usize) -> bool {
        rc > 2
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

    fn id(&self) -> (usize, u64) {
        (self.sb.id, self.ino)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn meta(&self) -> Meta {
        let a = self.attr.borrow();
        // blocks は持っているページの数 (Linux の tmpfs と同じ。穴は数えない)
        let pages = match &*self.node.borrow() {
            Node::File(Data::Owned(p)) => p.pages.len() as u64,
            Node::File(Data::Static(b)) => b.len().div_ceil(PGSIZE) as u64,
            _ => 0,
        };
        let (size, rdev) = match &*self.node.borrow() {
            Node::File(d) => (d.len() as u64, 0),
            Node::Symlink(t) => (t.len() as u64, 0),
            // ディレクトリの大きさは Linux の tmpfs と同じ: . と .. で 40、名前ごとに 20 (BOGO_DIRENT_SIZE)
            Node::Dir(m) => (40 + 20 * m.len() as u64, 0),
            Node::Dev(ma, mi) => (0, crate::vfs::encode_dev((*ma, *mi))),
            Node::Fifo => (0, 0),
        };
        Meta { ino: self.ino, mode: a.mode, nlink: a.nlink, uid: a.uid, gid: a.gid, size, rdev, blocks: pages * 8, mtime: a.mtime, ctime: a.ctime, atime: a.atime, btime: Some(a.btime) }
    }

    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        match &*self.node.borrow() {
            Node::File(d) => Ok(d.read(off, buf)),
            Node::Dir(_) => Err(-EISDIR),
            _ => Err(crate::why::inval()),
        }
    }

    /// ページを持っているか (mincore。tmpfs の中身はみなメモリ: 穴は持たない)
    /// Linux の shmem_encode_fh: 12 バイト (generation、番号の下と上) で種類 1。親つき (connectable) は解けないので作らない
    fn encode_fh(&self, parent: Option<&InodeRef>) -> Option<(i32, Vec<u8>)> {
        if parent.is_some() {
            return None;
        }
        let mut v = Vec::with_capacity(12);
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(&(self.ino as u32).to_le_bytes());
        v.extend_from_slice(&((self.ino >> 32) as u32).to_le_bytes());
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
        if self.ino == ino {
            return Ok((me.clone(), Some(String::new())));
        }
        let kids = |n: &TmpInode, at: &str| -> Vec<(Rc<TmpInode>, String)> {
            match &*n.node.borrow() {
                Node::Dir(m) => m.iter().map(|(name, c)| (c.clone(), if at.is_empty() { name.clone() } else { alloc::format!("{}/{}", at, name) })).collect(),
                _ => Vec::new(),
            }
        };
        let mut stack = kids(self, "");
        while let Some((n, p)) = stack.pop() {
            if n.ino == ino {
                return Ok((n as InodeRef, Some(p)));
            }
            stack.extend(kids(&n, &p));
        }
        Err(-ESTALE)
    }

    fn resident(&self, foff: usize) -> Option<bool> {
        match &*self.node.borrow() {
            Node::File(Data::Static(b)) => Some(foff < b.len()),
            Node::File(Data::Owned(p)) => Some(p.pages.get(&(foff / PGSIZE)).is_some_and(|f| !f.blank())),
            _ => None,
        }
    }

    // Linux の tmpfs と同じく、書いたページも DIRTY にはしない (noop_dirty_folio: 書き出すところがない)
    fn cache_bits(&self, w: &mut crate::vfs::CacheBits) -> u64 {
        let have = crate::vfs::CacheBits::HAVE;
        match &*self.node.borrow() {
            Node::File(Data::Static(b)) => {
                let n = b.len().div_ceil(PGSIZE) as u64;
                (w.from..w.end().min(n)).for_each(|p| w.set(have, p));
                if n > w.end() { w.end() } else { u64::MAX }
            }
            Node::File(Data::Owned(d)) => {
                let end = w.end() as usize;
                d.pages.range(w.from as usize..end).filter(|(_, f)| !f.blank()).for_each(|(&p, _)| w.set(have, p as u64));
                d.pages.range(end..).next().map_or(u64::MAX, |(&p, _)| p as u64)
            }
            _ => u64::MAX,
        }
    }

    /// ファイルの foff のページそのもの (参照をひとつ足して)。Linux の tmpfs (shmem_fault) と同じく、読むだけでも
    /// ページをとる (穴は 0 のページに。上限なら ENOSPC: SIGBUS)。まわりのページ (fault-around: noio で呼ぶ) の穴は
    /// None で、ページを作らない (Linux の filemap_map_pages はページキャッシュにあるものだけを写す)
    fn page_frame(&self, foff: usize, _alloc: bool, _ra: &crate::vfs::FaultRa) -> Result<Option<*mut u8>, i64> {
        if foff % PGSIZE != 0 {
            return Err(crate::why::inval());
        }
        match &mut *self.node.borrow_mut() {
            Node::File(d) => {
                let p = d.owned(&self.sb)?;
                let pi = foff / PGSIZE;
                if crate::proc::noio_on() && p.pages.get(&pi).is_none_or(|f| f.blank()) {
                    return Ok(None);
                }
                let frame = p.frame(pi)?;
                crate::kalloc::get(frame);
                Ok(Some(frame))
            }
            _ => Err(-ENODEV),
        }
    }

    /// 写しで書いた: 中身はもうページにある。更新時刻をいまに
    fn page_written(&self, _foff: usize, touch: bool) -> Result<(), i64> {
        if touch {
            self.touch();
        }
        Ok(())
    }

    /// 写しで書いたページは、もうファイルの中身 (書き戻すところがない)
    fn mapped_writeback(&self) -> bool {
        false
    }

    fn write_at(&self, off: usize, buf: &[u8]) -> Result<usize, i64> {
        // 中身が変わる: ページキャッシュ (vm.rs) にある分を捨てる
        crate::vm::file_changed(self.id());
        let n = match &mut *self.node.borrow_mut() {
            Node::File(d) => d.owned(&self.sb)?.write(off, buf)?,
            Node::Dir(_) => return Err(-EISDIR),
            _ => return Err(crate::why::inval()),
        };
        self.touch();
        Ok(n)
    }

    fn truncate(&self, len: usize) -> Result<(), i64> {
        // 中身が変わる: ページキャッシュ (vm.rs) にある分を捨てる
        crate::vm::file_changed(self.id());
        if let Some(s) = self.seals.get() {
            let size = self.meta().size as usize;
            if (len < size && s & F_SEAL_SHRINK != 0) || (len > size && s & F_SEAL_GROW != 0) {
                return Err(-EPERM);
            }
        }
        let same = match &mut *self.node.borrow_mut() {
            Node::File(d) => {
                let same = d.len() == len;
                if len < d.len() {
                    // 写しているところから、なくなるページを外す (vm.rs)
                    crate::vm::drop_file_pages(self.id(), len.div_ceil(PGSIZE), usize::MAX, true);
                }
                d.owned(&self.sb)?.truncate(len);
                same
            }
            Node::Dir(_) => return Err(-EISDIR),
            _ => return Err(crate::why::inval()),
        };
        // 大きさが変わらなければ時刻も変えない (Linux の shmem_setattr。truncate(2) はそれだけ。ftruncate(2) は
        // ATTR_MTIME | ATTR_CTIME も渡すので、sysfile::ftruncate が変える)
        if !same {
            self.touch();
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
        let seals = self.seals.get().unwrap_or(0);
        let end = off.checked_add(len).ok_or_else(|| crate::why::inval())? as usize;
        crate::vm::file_changed(self.id());
        // 穴をあける (0 にする) ところのまるごとのページは、写しているところから外す (Linux の unmap_mapping_range)
        let drop_pages = |from: usize, to: usize| {
            let (first, last) = (from.div_ceil(PGSIZE), to / PGSIZE);
            if from < to && first < last {
                crate::vm::drop_file_pages(self.id(), first, last - 1, false);
            }
        };
        match &mut *self.node.borrow_mut() {
            Node::File(d) if mode & PUNCH_HOLE != 0 => {
                if seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 {
                    return Err(-EPERM);
                }
                drop_pages(off as usize, end);
                d.owned(&self.sb)?.punch(off as usize, end);
            }
            Node::File(d) => {
                if mode & ZERO_RANGE != 0 && seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 {
                    return Err(-EPERM);
                }
                if seals & F_SEAL_GROW != 0 && end > d.len() {
                    return Err(-EPERM);
                }
                if mode & ZERO_RANGE != 0 {
                    drop_pages(off as usize, end);
                    d.owned(&self.sb)?.punch(off as usize, end);
                }
            }
            _ => return Err(-EOPNOTSUPP),
        }
        if mode & PUNCH_HOLE == 0 {
            self.reserve(off as usize / PGSIZE, end.div_ceil(PGSIZE))?;
            if let Node::File(d) = &mut *self.node.borrow_mut()
                && mode & KEEP_SIZE == 0
                && end > d.len()
            {
                d.owned(&self.sb)?.truncate(end);
            }
        }
        crate::vm::file_changed(self.id());
        modified()?;
        self.touch();
        Ok(())
    }

    fn seals(&self) -> Option<u32> {
        // memfd でない tmpfs のファイルは、もう何も足せない (Linux の shmem_get_inode の F_SEAL_SEAL)
        self.seals.get().or(matches!(&*self.node.borrow(), Node::File(_)).then_some(F_SEAL_SEAL))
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
        if s & F_SEAL_EXEC != 0 && self.attr.borrow().mode & 0o111 != 0 {
            s |= F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE;
        }
        // 書ける (mprotect で書けるようにできる) 共有の写しが残っていれば EBUSY: 封のあとに中身が変わってはいけない
        if s & F_SEAL_WRITE != 0 && cur & F_SEAL_WRITE == 0 && crate::vm::file_maps(|i, v| v.shared && !v.nowrite && i.id() == self.id()) > 0 {
            return Err(-16); // EBUSY
        }
        self.seals.set(Some(cur | s));
        Ok(())
    }

    fn readlink(&self) -> Result<String, i64> {
        match &*self.node.borrow() {
            Node::Symlink(t) => Ok(t.clone()),
            _ => Err(crate::why::inval()),
        }
    }

    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        self.with_dir(|m| m.get(name).map(|c| c.clone() as InodeRef).ok_or(-ENOENT))
    }

    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        self.with_dir(|m| {
            Ok(m.iter()
                .map(|(name, c)| DirEntry { name: name.clone(), ino: c.ino, mode: c.attr.borrow().mode })
                .collect())
        })
    }

    fn readdir_offsets(&self, pos: u64, f: &mut dyn FnMut(u64, &str, u64, u32) -> bool) -> Option<Result<(), i64>> {
        let node = self.node.borrow();
        let Node::Dir(m) = &*node else { return Some(Err(-ENOTDIR)) };
        let p = self.pos.borrow();
        // pos の名前 (offset が pos より大きくない最後のもの) から並びの順に。なければ (2 か、どれよりも前) 先頭から
        let start = if pos <= 2 { None } else { p.by_off.range(..=pos).next_back().map(|(_, n)| p.names[n].1) };
        let mut it: alloc::boxed::Box<dyn Iterator<Item = (&u64, &String)>> = match start {
            Some(s) => alloc::boxed::Box::new(p.by_seq.range(..=s).rev()),
            None => alloc::boxed::Box::new(p.by_seq.iter().rev()),
        };
        for (_, name) in &mut it {
            let Some(c) = m.get(name) else { continue };
            if !f(p.names[name].0, name, c.ino, c.attr.borrow().mode) {
                break;
            }
        }
        Some(Ok(()))
    }

    fn create(&self, name: &str, mode: u32, node: NewNode) -> Result<InodeRef, i64> {
        room()?;
        crate::vfs::name_changed(self.id(), name);
        let mode = node.type_bits() | (mode & 0o7777);
        let node = match node {
            NewNode::File => Node::File(Data::Owned(Pages::new(&self.sb))),
            NewNode::Dir => Node::Dir(BTreeMap::new()),
            NewNode::Symlink(t) => Node::Symlink(t),
            NewNode::Dev(ma, mi) | NewNode::Blk(ma, mi) => Node::Dev(ma, mi),
            // 中身のない特別なもの (種類は mode で見分ける)
            NewNode::Fifo | NewNode::Sock => Node::Fifo,
        };
        let child = TmpInode::new(&self.sb, mode, node)?;
        self.insert(name, child.clone())?;
        Ok(child)
    }

    fn seek_data(&self, off: u64, hole: bool) -> Option<Result<u64, i64>> {
        match &*self.node.borrow() {
            Node::File(Data::Owned(p)) => Some(p.seek(off as usize, hole).map(|x| x as u64)),
            _ => None,
        }
    }

    fn tmpfile(&self, mode: u32, linkable: bool) -> Result<InodeRef, i64> {
        if !matches!(*self.node.borrow(), Node::Dir(_)) {
            return Err(-ENOTDIR);
        }
        room()?;
        let t = TmpInode::new(&self.sb, S_IFREG | (mode & 0o7777), Node::File(Data::Owned(Pages::new(&self.sb))))?;
        t.attr.borrow_mut().nlink = 0;
        t.linkable.set(linkable);
        Ok(t)
    }

    fn link(&self, name: &str, target: &InodeRef) -> Result<(), i64> {
        crate::vfs::name_changed(self.id(), name);
        let t = TmpInode::downcast(target, &self.sb)?;
        if matches!(*t.node.borrow(), Node::Dir(_)) {
            return Err(-EPERM);
        }
        // リンクが 0 (消したが開いているもの) は、O_TMPFILE の linkable なものだけ (Linux の vfs_link)
        if t.attr.borrow().nlink == 0 && !t.linkable.get() {
            return Err(-ENOENT);
        }
        // つけたしたリンクも 1 つに数える (Linux の shmem_link。はじめの名前は inode の分)
        let more = t.attr.borrow().nlink > 0;
        room()?;
        if more {
            self.sb.take_inode()?;
        }
        if let Err(e) = self.insert(name, t.clone()) {
            if more {
                self.sb.put_inode();
            }
            return Err(e);
        }
        t.linkable.set(false);
        t.attr.borrow_mut().nlink += 1;
        Ok(())
    }

    fn unlink(&self, name: &str, rmdir: bool) -> Result<(), i64> {
        crate::vfs::name_changed(self.id(), name);
        let child = self.with_dir(|m| m.get(name).cloned().ok_or(-ENOENT))?;
        let is_dir = match &*child.node.borrow() {
            Node::Dir(m) if rmdir && !m.is_empty() => return Err(-ENOTEMPTY),
            Node::Dir(_) if !rmdir => return Err(-EISDIR),
            Node::Dir(_) => true,
            _ if rmdir => return Err(-ENOTDIR),
            _ => false,
        };
        self.with_dir(|m| Ok(m.remove(name)))?;
        self.pos.borrow_mut().remove(name);
        {
            let mut a = child.attr.borrow_mut();
            if !is_dir && a.nlink > 1 {
                self.sb.put_inode();
            }
            a.nlink = a.nlink.saturating_sub(if is_dir { 2 } else { 1 });
            a.ctime = now();
        }
        if is_dir {
            self.attr.borrow_mut().nlink -= 1;
        }
        self.touch();
        // unlinkat が引けなかった書きかたのパスの覚え (名前を変えたディレクトリの下の古いパスなど) も捨てる: 持ったままだと、
        // 消したファイルのページと inode が返らない (ext4 の unlink_node と同じ)
        if child.attr.borrow().nlink == 0 {
            crate::vfs::forget_ino(child.id());
        }
        Ok(())
    }

    fn rename(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        self.rename_in(old, newdir, new, None)
    }

    fn rename_whiteout(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<Option<InodeRef>, i64> {
        // 先に作る: 数の上限 (ENOSPC) なら、名前も変えない
        let mark = TmpInode::new(&self.sb, crate::vfs::S_IFCHR, Node::Dev(0, 0))?;
        self.rename_in(old, newdir, new, Some(mark.clone()))?;
        Ok(Some(mark))
    }

    fn exchange(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        crate::vfs::name_changed(self.id(), old);
        crate::vfs::name_changed(newdir.id(), new);
        let nd = TmpInode::downcast(newdir, &self.sb)?;
        let a = self.with_dir(|m| m.get(old).cloned().ok_or(-ENOENT))?;
        let b = nd.with_dir(|m| m.get(new).cloned().ok_or(-ENOENT))?;
        if a.ino == b.ino {
            return Ok(());
        }
        let adir = matches!(*a.node.borrow(), Node::Dir(_));
        let bdir = matches!(*b.node.borrow(), Node::Dir(_));
        // 自分の下のものとは入れかえられない
        if (adir && contains(&a, nd.ino)) || (bdir && contains(&b, self.ino)) {
            return Err(crate::why::inval());
        }
        self.with_dir(|m| Ok(m.insert(old.to_string(), b.clone())))?;
        nd.with_dir(|m| Ok(m.insert(new.to_string(), a.clone())))?;
        // 名前の読む位置はそのままで、どちらも並びの先頭へ (new が先: d_exchange)
        self.pos.borrow_mut().to_front(old);
        nd.pos.borrow_mut().to_front(new);
        // ディレクトリがほかの親へ移ったら、親のリンクの数 (.. の分) も
        if self.ino != nd.ino && adir != bdir {
            let (gain, lose) = if adir { (&nd.attr, &self.attr) } else { (&self.attr, &nd.attr) };
            gain.borrow_mut().nlink += 1;
            lose.borrow_mut().nlink -= 1;
        }
        self.touch();
        nd.touch();
        Ok(())
    }

    fn set_mode(&self, mode: u32) -> Result<(), i64> {
        if self.attr.borrow().mode & S_IFMT == S_IFDIR {
            crate::vfs::dir_changed(self.id());
        }
        let mut a = self.attr.borrow_mut();
        // 実行のビットを封じた memfd (Linux の shmem_setattr)
        if self.seals.get().is_some_and(|s| s & F_SEAL_EXEC != 0) && (mode ^ a.mode) & 0o111 != 0 {
            return Err(-EPERM);
        }
        a.mode = (a.mode & S_IFMT) | (mode & 0o7777);
        a.ctime = now();
        Ok(())
    }

    fn init_owner(&self, uid: u32, gid: u32) -> Result<(), i64> {
        if self.attr.borrow().mode & S_IFMT == S_IFDIR {
            crate::vfs::dir_changed(self.id());
        }
        let mut a = self.attr.borrow_mut();
        a.uid = uid;
        a.gid = gid;
        Ok(())
    }

    fn set_owner(&self, uid: Option<u32>, gid: Option<u32>) -> Result<(), i64> {
        if self.attr.borrow().mode & S_IFMT == S_IFDIR {
            crate::vfs::dir_changed(self.id());
        }
        let mut a = self.attr.borrow_mut();
        if let Some(u) = uid {
            a.uid = u;
        }
        if let Some(g) = gid {
            a.gid = g;
        }
        a.ctime = now();
        Ok(())
    }

    fn set_mtime(&self, ns: u64) -> Result<(), i64> {
        self.attr.borrow_mut().mtime = ns;
        Ok(())
    }

    fn set_atime(&self, ns: u64) -> Result<(), i64> {
        self.attr.borrow_mut().atime = ns;
        Ok(())
    }

    // [lockless]
    fn atime_gran(&self) -> u64 {
        1
    }

    fn set_times(&self, atime: Option<u64>, mtime: Option<u64>) -> Result<(), i64> {
        let mut a = self.attr.borrow_mut();
        if let Some(t) = atime {
            a.atime = t;
        }
        if let Some(t) = mtime {
            a.mtime = t;
        }
        a.ctime = now();
        Ok(())
    }

    fn fs_stats(&self) -> Option<String> {
        let (used, limit) = stats();
        Some(alloc::format!("{{\"pages\":{},\"limit\":{}}}", used, limit))
    }

    fn statfs(&self) -> [u8; 120] {
        // df に出る大きさは、この tmpfs の上限 (Linux の shmem_statfs: 限りなしなら 0)。空きは、みなの上限と RAM の空きまで
        let (max, used) = (self.sb.max_blocks.load(Ordering::Relaxed), self.sb.blocks.load(Ordering::Relaxed));
        let free = max.saturating_sub(used).min(limit().saturating_sub(USED.load(Ordering::Relaxed))).min(crate::kalloc::nfree());
        let (files, inodes) = (self.sb.max_inodes.load(Ordering::Relaxed), self.sb.inodes.load(Ordering::Relaxed));
        let mut b = statfs_bytes(0x0102_1994, PGSIZE as u64, max as u64, free as u64, files as u64, files.saturating_sub(inodes) as u64);
        b[56..64].copy_from_slice(&fsid(self.sb.id).to_le_bytes());
        b
    }
}

/// f_fsid (fanotify の FID もこれ): Linux の shmem_statfs はマウントのときに作った乱数の uuid から。aios は起動ごとの
/// 乱数とファイルシステムの番号から (同じファイルシステムなら同じ、0 にはしない)
fn fsid(fs: usize) -> u64 {
    use core::sync::atomic::AtomicU64;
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

/// dir の中 (自分も含む) に ino のディレクトリがあるか
fn contains(dir: &Rc<TmpInode>, ino: u64) -> bool {
    // 深くてもカーネルのスタックを使わない
    let mut todo = alloc::vec![dir.clone()];
    while let Some(d) = todo.pop() {
        if d.ino == ino {
            return true;
        }
        if let Node::Dir(m) = &*d.node.borrow() {
            todo.extend(m.values().filter(|c| matches!(*c.node.borrow(), Node::Dir(_))).cloned());
        }
    }
    false
}

pub fn statfs_bytes(magic: u64, bsize: u64, blocks: u64, bfree: u64, files: u64, ffree: u64) -> [u8; 120] {
    let mut b = [0u8; 120];
    let fields = [(0, magic), (8, bsize), (16, blocks), (24, bfree), (32, bfree), (40, files), (48, ffree), (64, 255), (72, bsize)];
    for (off, v) in fields {
        b[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    b
}
