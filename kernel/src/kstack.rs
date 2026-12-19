// カーネルのスタックの出し入れ (Linux の kernel/fork.c の alloc_thread_stack_node と VMAP_STACK)
//
// スレッドの表 (proc.rs) の i 番のスタックの番地は、いつも KSTACK_VA + i * KSTACK_STRIDE (memlayout.rs)。下の同じ大きさは
// 写さない (ガード)。番地だけを NPROC こ分とっておき、続いた KSTACK_SIZE のページを、はじめて使うときに取って写す
// (続いているので、スタックの上の入れものも DMA に使える: v2p)。前は NPROC こ分を bss に置いていたので、上限を大きく
// できなかった (UEFI の起動で、カーネルは BSS まで 64 MiB より小さく)
//
// 終わったスレッドのスタックは写したまま、次のスレッドに渡す (Linux の cached_stacks)。余りが KEEP + BATCH こになったら、
// 番号の大きいほうから KEEP こまで外して、ページを返す。外したところを使う人はいないので、ページはすぐ返してよい。番地の
// ほうは、どの CPU の TLB からも前の写しが消えてから、また使う (STALE: paging.rs の flush_kstacks と kstacks_flushed)
use crate::cell::{Bkl, Raw};
use crate::memlayout::{KSTACK_SIZE, KSTACK_STRIDE, KSTACK_VA, PGSIZE, kstack_attr, p2v, set_kstack_dirs, v2p};
use crate::arch::paging::{flush_kstacks, kstacks_flushed, pte_new};
use crate::proc::NPROC;

/// スロットの印 (1 ビットが 1 つ) の語の数
pub const WORDS: usize = NPROC / 64;
/// スタックの番地のはば (ガードもふくむ)
pub const SPAN: usize = NPROC * KSTACK_STRIDE;
/// SPAN を写すのに要る、2 MiB ずつの表 (1 つで 1 GiB)
pub const DIRS: usize = SPAN.div_ceil(1 << 30);
/// 使っていなくても写しておく数と、それをこえてたまったら外す数
const KEEP: usize = 256;
const BATCH: usize = 64;
const _: () = assert!(NPROC.is_multiple_of(64) && NPROC < u16::MAX as usize && KSTACK_SIZE.is_multiple_of(PGSIZE));

#[repr(C, align(4096))]
pub struct Dirs(pub [[u64; 512]; DIRS]);
/// 2 MiB ずつの表。その下の、4 KiB ずつの表は、はじめて使うときに取る (返さない)
static TABLES: Raw<Dirs> = Raw::new(Dirs([[0; 512]; DIRS]));
/// 項目の中の物理アドレス
const ADDR: u64 = 0x0000_ffff_ffff_f000;

struct Stacks {
    /// 写してあるスロット
    mapped: [u64; WORDS],
    n: usize,
    /// 外したが、どこかの CPU の TLB にまだあるかもしれないスロットと、その外した番号 (flush_kstacks)
    stale: [u64; WORDS],
    nstale: usize,
    epoch: u64,
}

static STACKS: Bkl<Stacks> = Bkl::new(Stacks { mapped: [0; WORDS], n: 0, stale: [0; WORDS], nstale: 0, epoch: 0 });

/// 番地のはばを、カーネルの写像につなぐ (まだ何も写さない)。KPTI を決めたあと、最初の Proc の前に 1 度
pub fn init() {
    set_kstack_dirs(unsafe { &(*TABLES.ptr()).0 });
}

/// KSTACK_VA から k バイトめの、4 KiB のページの項目 (表がまだなければ None)
// [lockless]
fn entry(k: usize) -> Option<*mut u64> {
    // SAFETY: k < SPAN。表は 1 度つないだら、外さない
    unsafe {
        let d = (TABLES.ptr() as *const u64).add(k >> 21).read_volatile();
        (d & 1 != 0).then(|| (p2v((d & ADDR) as usize) as *mut u64).add(k >> 12 & 511))
    }
}

/// KSTACK_VA から k バイトめの物理アドレス (v2p から)
// [lockless]
pub fn pa(k: usize) -> usize {
    let e = entry(k).map_or(0, |e| unsafe { e.read_volatile() });
    assert!(e & 1 != 0, "v2p of an unmapped kernel stack");
    (e & ADDR) as usize + k % PGSIZE
}

/// [va, va + len) が写したカーネルのスタックの中 (ガードでも、写していないところでもない) か
pub fn contains(va: usize, len: usize) -> bool {
    let k = va.wrapping_sub(KSTACK_VA);
    k < SPAN && k % KSTACK_STRIDE + len <= KSTACK_SIZE && entry(k).is_some_and(|e| unsafe { e.read_volatile() } & 1 != 0)
}

/// 次のスレッドのスロット: 使っていない (live にない) もののうち、写してあるもの。なければ、これから写すもの。どちらも番号の
/// 小さいものから。n は live の数 (live のものは、みな写してある)
pub fn pick(live: &[u64; WORDS], n: usize) -> Option<usize> {
    let s = STACKS.get();
    if s.nstale != 0 && kstacks_flushed(s.epoch) {
        s.stale.fill(0);
        s.nstale = 0;
    }
    let first = |free: &dyn Fn(usize) -> u64| (0..WORDS).find_map(|w| (free(w) != 0).then(|| w * 64 + free(w).trailing_zeros() as usize));
    if s.n > n
        && let Some(i) = first(&|w| s.mapped[w] & !live[w])
    {
        return Some(i);
    }
    first(&|w| !(live[w] | s.mapped[w] | s.stale[w]))
}

/// スロット i のスタックを使えるように (写していなければ、ページを取って写す)。メモリがなければ false
pub fn map(i: usize) -> bool {
    let s = STACKS.get();
    if s.mapped[i / 64] >> (i % 64) & 1 != 0 {
        return true;
    }
    let at = i * KSTACK_STRIDE;
    // 1 つのスタックは 2 MiB の境目をまたがない
    if entry(at).is_none() {
        let Some(t) = crate::kalloc::alloc() else { return false };
        unsafe { (TABLES.ptr() as *mut u64).add(at >> 21).write_volatile(v2p(t as usize) as u64 | 3) };
        pte_new();
    }
    let Some(stack) = pages() else { return false };
    let e = entry(at).expect("kstack: no table");
    for k in 0..KSTACK_SIZE / PGSIZE {
        unsafe { e.add(k).write_volatile((v2p(stack as usize) + k * PGSIZE) as u64 | kstack_attr()) };
    }
    pte_new();
    s.mapped[i / 64] |= 1 << (i % 64);
    s.n += 1;
    true
}

/// 続いた KSTACK_SIZE のページ。そろった空きがなければ、ページキャッシュを捨てて、もう何度か
fn pages() -> Option<*mut u8> {
    const N: usize = KSTACK_SIZE / PGSIZE;
    for _ in 0..4 {
        if let Some(p) = crate::kalloc::alloc_run(N) {
            return Some(p);
        }
        if crate::vm::shrink_cache_try(1024) == 0 {
            break;
        }
    }
    None
}

/// 余りがたまっていれば、KEEP こまで外してページを返す (スロットが空いたときに)
pub fn trim(live: &[u64; WORDS], n: usize) {
    let s = STACKS.get();
    if s.n < n + KEEP + BATCH {
        return;
    }
    let mut left = s.n - n - KEEP;
    for w in (0..WORDS).rev() {
        while left > 0 && s.mapped[w] & !live[w] != 0 {
            let b = 63 - (s.mapped[w] & !live[w]).leading_zeros() as usize;
            let e = entry((w * 64 + b) * KSTACK_STRIDE).expect("kstack: no table");
            for k in 0..KSTACK_SIZE / PGSIZE {
                unsafe {
                    let old = e.add(k).read_volatile();
                    e.add(k).write_volatile(0);
                    crate::kalloc::free(p2v((old & ADDR) as usize) as *mut u8);
                }
            }
            s.mapped[w] &= !(1 << b);
            s.stale[w] |= 1 << b;
            s.n -= 1;
            s.nstale += 1;
            left -= 1;
        }
    }
    s.epoch = flush_kstacks();
}

/// 写してあるスタックの全部のバイト (使っていないものも。/proc/ai/mem)
pub fn mapped_bytes() -> usize {
    STACKS.get().n * KSTACK_SIZE
}
