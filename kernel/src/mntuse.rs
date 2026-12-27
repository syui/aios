// マウントごとの、使っている数 (Linux の mnt_count): 開いたもの、cwd、根、写したもの、動かしているプログラムのところ (home::Spot) は、
// 作るときに足し、手放すときに引く。umount は、0 かを見るだけですむ。
//
// 前は、umount のたびに、みなの開いているものと写しているものをなめて、使っている人をさがしていた: 眠っているだけの人が多いと、だれが
// 何を umount しても、マウントの namespace が 1 つ終わっても、そのあいだ大きなロックの中。
//
// 数は、マウントの番号 (使いまわさない) で引く表に: 大きなロックなしの open と close、mmap からも足し引きする。その道が持っているのは番号
// だけ (vfs::mount_word) なので、数の場所を Spot に持たせられない。
use alloc::boxed::Box;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};

struct Slot {
    /// マウントの番号。0 は、まだ使ったことがない
    id: AtomicU32,
    /// その番号の Mount の数 (書きなおすあいだは 2 つある)。これも uses も 0 なら、ほかの番号に使ってよい
    mounts: AtomicU32,
    uses: AtomicUsize,
}

const EMPTY: Slot = Slot { id: AtomicU32::new(0), mounts: AtomicU32::new(0), uses: AtomicUsize::new(0) };
/// はじめの表 (長さは、どれも 2 のべき)
static FIRST: [Slot; 64] = [EMPTY; 64];
static TABLE: AtomicPtr<Slot> = AtomicPtr::new((&raw const FIRST).cast_mut().cast());
static LEN: AtomicUsize = AtomicUsize::new(64);
/// Mount の数
static ALL: AtomicUsize = AtomicUsize::new(0);

// [lockless]
fn table() -> &'static [Slot] {
    // SAFETY: 表は返さない。入れかえるあいだ、ほかの CPU は止まっている (grow)
    unsafe { core::slice::from_raw_parts(TABLE.load(Relaxed), LEN.load(Relaxed)) }
}

/// 表の、番号 id の n 回めに見るところ。となりの番号 (同じ箱のマウント) の数が、同じキャッシュの行に来ないように
// [lockless]
fn spot(t: &'static [Slot], id: u32, n: usize) -> &'static Slot {
    &t[(id as usize * 5 + n) & (t.len() - 1)]
}

// [lockless]
fn slot(id: u32) -> Option<&'static Slot> {
    let t = table();
    for n in 0..t.len() {
        let s = spot(t, id, n);
        match s.id.load(Acquire) {
            0 => return None,
            x if x == id => return Some(s),
            _ => {}
        }
    }
    None
}

/// t に、新しい番号 id を (mounts と uses は 0 でない)
fn put(t: &'static [Slot], id: u32, mounts: u32, uses: usize) {
    let s = (0..t.len()).map(|n| spot(t, id, n)).find(|s| s.mounts.load(Relaxed) == 0 && s.uses.load(Relaxed) == 0).expect("mntuse: full");
    s.mounts.store(mounts, Relaxed);
    s.uses.store(uses, Relaxed);
    s.id.store(id, Release);
}

/// 倍の表に。古い表は返さない (ぜんぶ足しても、いまの表より小さい)
#[cold]
fn grow() {
    let (old, _kernel) = (table(), crate::heap::as_tag(0));
    let new: &'static [Slot] = Box::leak((0..old.len() * 2).map(|_| EMPTY).collect());
    // 足し引きは、番号で引いてから数を変えるまで、割り込みを止めているか、大きなロックの中: 写すあいだに途中のものはいない
    crate::membarrier::stopped(|| {
        for s in old {
            let (mounts, uses) = (s.mounts.load(Relaxed), s.uses.load(Relaxed));
            if mounts != 0 || uses != 0 {
                put(new, s.id.load(Relaxed), mounts, uses);
            }
        }
        TABLE.store(new.as_ptr().cast_mut(), Relaxed);
        LEN.store(new.len(), Relaxed);
    });
}

/// Mount の数 (どの namespace のものも)
pub fn all() -> usize {
    ALL.load(Relaxed)
}

/// 新しいマウント id ができた
pub fn born(id: u32) {
    // 半分までしか入れない (外したマウントも、使っている人がいるあいだは Mount がある: vfs の LIMBO)
    if ALL.fetch_add(1, Relaxed) * 2 >= table().len() {
        grow();
    }
    put(table(), id, 1, 0);
}

/// マウント id の Mount を、もう 1 つ
pub fn again(id: u32) {
    ALL.fetch_add(1, Relaxed);
    if let Some(s) = slot(id) {
        s.mounts.fetch_add(1, Relaxed);
    }
}

/// マウント id の Mount が 1 つなくなった
pub fn gone(id: u32) {
    ALL.fetch_sub(1, Relaxed);
    if let Some(s) = slot(id) {
        s.mounts.fetch_sub(1, Relaxed);
    }
}

/// マウント id のものを 1 つ持った (Spot)。0 (マウントの表にいないもの) と、もうないマウントのものは数えない
// [lockless]
pub fn hold(id: u32) {
    if id != 0
        && let Some(s) = slot(id)
    {
        s.uses.fetch_add(1, Relaxed);
    }
}

/// 1 つ手放した
// [lockless]
pub fn free(id: u32) {
    if id != 0
        && let Some(s) = slot(id)
    {
        s.uses.fetch_sub(1, Release);
    }
}

/// マウント id のものを持っている人がいるか。いないと見たあとに持つ人が出ないようにするのは、呼ぶ人 (file::Quiet)
pub fn used(id: u32) -> bool {
    slot(id).is_some_and(|s| s.uses.load(Acquire) != 0)
}
