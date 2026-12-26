// workingset.rs: 捨てたファイルのページの影 (Linux の mm/workingset.c)。捨ててすぐ読みなおしたか (refault) がわかる。
//
// ファイルのページを捨てるとき、そのブロックと、それまでに捨てた数を、小さな表に書いておく。また読むとき、そのあいだに捨てた数
// (refault distance) が、ファイルのページの入る数 (RAM か、いる入れものの上限) より少なければ、「もうすこしメモリがあれば
// 捨てずにすんだ」もの (Linux は active のページの数とくらべる)。そうして読みなおしたものをまた捨てて、また読みなおすなら、
// 使っているものが入りきっていない (thrashing): そのとき読むのを待つのは、ディスクでなくメモリのせいなので、待ちの目もり
// (psi.rs) の memory にも数える。
//
// 表は起動のときに決めた大きさ (RAM の 4 ページに 1 つ、8 バイトずつ。64 KiB から 8 MiB) で、捨てるときにメモリは取らない。
// ぶつかれば新しいほうがのこる。だれのロックもなしに読み書きする (まちがっても、数がすこしずれるだけ)
use crate::cell::Early;
use crate::kalloc;
use crate::memlayout::PGSIZE;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

/// 1 ページに入る影の数
const PER_PAGE: usize = PGSIZE / 8;

/// 影の表 (ページごと) と、その数の対数
static TABLE: Early<(Vec<usize>, u32)> = Early::new((Vec::new(), 0));
/// ここまでに捨てた数
static CLOCK: AtomicU32 = AtomicU32::new(1);

/// 影を書いたことがあるか (clear のあとで)
static LIVE: AtomicBool = AtomicBool::new(false);

/// /proc/vmstat の workingset_refault_file、activate、restore: 読みなおしたもの、そのうちすぐのもの、そのうち 2 度目からのもの
static REFAULT: AtomicU64 = AtomicU64::new(0);
static ACTIVATE: AtomicU64 = AtomicU64::new(0);
static RESTORE: AtomicU64 = AtomicU64::new(0);

/// 影 1 つ: 上から、しるし 31 ビット、前にもすぐ読みなおした (HOT)、捨てたときの CLOCK (0 は、いまメモリにある)
const HOT: u64 = 1 << 32;

/// 起動のとき (ほかの CPU を起こす前)
pub fn init() {
    let n = (kalloc::managed() / 4).clamp(8192, 1 << 20).next_power_of_two();
    let pages: Option<Vec<usize>> = (0..n / PER_PAGE).map(|_| kalloc::alloc().map(|p| p as usize)).collect();
    if let Some(p) = pages {
        *TABLE.get_mut() = (p, n.trailing_zeros());
    }
}

/// ファイルシステム fs のブロック b の影の場所と、しるし
// [lockless]
fn slot(fs: usize, b: u64) -> Option<(&'static AtomicU64, u64)> {
    let (pages, bits) = TABLE.get();
    if *bits == 0 {
        return None;
    }
    let h = (b ^ (fs as u64) << 44).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let i = (h >> (64 - bits)) as usize;
    let p = pages.get(i / PER_PAGE)?;
    // SAFETY: init で取った、この表だけのページ。放さない
    let s = unsafe { &*(*p as *const AtomicU64).add(i % PER_PAGE) };
    Some((s, (h ^ h >> 31) << 33))
}

/// 1 つでも影があるかもしれないか
pub fn any() -> bool {
    LIVE.load(Relaxed)
}

/// 影をみな消す (言われてキャッシュを捨てたとき)
pub fn clear() {
    if !LIVE.swap(false, Relaxed) {
        return;
    }
    for p in &TABLE.get().0 {
        // SAFETY: slot と同じ
        unsafe { core::slice::from_raw_parts(*p as *const AtomicU64, PER_PAGE) }.iter().for_each(|s| s.store(0, Relaxed));
    }
}

/// fs のブロック b の影を消す: 新しい中身になるか、言われて捨てた
// [lockless]
pub fn forget(fs: usize, b: u64) {
    if LIVE.load(Relaxed)
        && let Some((s, tag)) = slot(fs, b)
        && s.load(Relaxed) >> 33 == tag >> 33
    {
        s.store(0, Relaxed);
    }
}

/// いまのタスクのファイルのページが、ほかに何もなければ入る枚数: RAM か、いる入れものの上限
pub fn room() -> usize {
    let cap = crate::proc::try_current().map_or(u64::MAX, |p| crate::memcg::cap(p.memcg));
    cap.min(kalloc::managed() as u64) as usize
}

/// ぜんぶの数: 読みなおしたもの、すぐのもの、2 度目からのもの
pub fn totals() -> [u64; 3] {
    [&REFAULT, &ACTIVATE, &RESTORE].map(|n| n.load(Relaxed))
}

/// メモリが足りなくて、fs のブロック b を捨てた
// [lockless]
pub fn evicted(fs: usize, b: u64) {
    let Some((s, tag)) = slot(fs, b) else { return };
    let now = CLOCK.fetch_add(1, Relaxed).max(1);
    let old = s.load(Relaxed);
    let hot = if old >> 33 == tag >> 33 { old & HOT } else { 0 };
    s.store(tag | hot | now as u64, Relaxed);
    if !LIVE.load(Relaxed) {
        LIVE.store(true, Relaxed);
    }
}

/// メモリにない b を、捨てたことがあるか。Some(true) は、捨ててから room 枚まで捨てていない (cachestat の nr_recently_evicted)
pub fn shadow(fs: usize, b: u64, room: usize) -> Option<bool> {
    let (s, tag) = slot(fs, b)?;
    let v = s.load(Relaxed);
    let at = v as u32;
    (v >> 33 == tag >> 33 && at != 0).then(|| CLOCK.load(Relaxed).wrapping_sub(at) as usize <= room)
}

/// fs の b から n ブロックを、これからディスクから読む (room は room())。true なら、使って
/// いるものが入りきらなくて読みなおしている: 待つあいだは、メモリを待っている
pub fn refault(fs: usize, b: u64, n: u64, room: usize) -> bool {
    if !any() {
        return false;
    }
    let (mut all, mut soon, mut again) = (0, 0, 0);
    for b in b..b + n {
        let Some(recent) = shadow(fs, b, room) else { continue };
        let Some((s, tag)) = slot(fs, b) else { continue };
        let hot = s.load(Relaxed) & HOT != 0;
        all += 1;
        soon += recent as u64;
        again += (recent && hot) as u64;
        s.store(if recent { tag | HOT } else { 0 }, Relaxed);
    }
    if all == 0 {
        return false;
    }
    REFAULT.fetch_add(all, Relaxed);
    ACTIVATE.fetch_add(soon, Relaxed);
    RESTORE.fetch_add(again, Relaxed);
    if let Some(p) = crate::proc::try_current() {
        use crate::memcg::*;
        for (k, n) in [(V_WS_REFAULT, all), (V_WS_ACTIVATE, soon), (V_WS_RESTORE, again)] {
            if n > 0 {
                vm_event(p.memcg, k, n);
            }
        }
    }
    again * 2 >= n
}
