// 大きなページ (Linux の透明な大きいページ、THP): 自分だけの無名のメモリを、2 MiB ずつ、2 段目の 1 つの項目で写す。
// TLB の 1 つで 512 ページぶんとどき、触るたびのフォルトも 512 分の 1 になる。
//
// 作りかた (Linux とちがうところ):
//   - 中身は、続いた 512 枚のふつうのページ。1 枚ずつの参照の数も、memory の charge も、ふつうのページと同じ
//   - 4 KiB の表 (512 の項目がみなうまっている) も、いつもいっしょに持つ (影)。2 段目には大きな項目を置き、影の場所は、はじめの
//     ページの札 (kalloc::tag) に書いておく。table_at が、大きな項目なら影を返すので、読むだけのもの (/proc、カーネルが写すとき)
//     は、大きなページを知らなくてよい
//   - 項目を変えるもの (munmap、mprotect、スワップ) は、その前に split_huge で小さくもどす: 2 段目を影の表に
//     かえるだけなので、メモリはいらず、しくじらない (Linux の deposit した表に、はじめから中身を入れてあるのと同じ)
//   - fork は、大きいまま分けあう (hugefork.rs)
// CPU は大きな項目だけを見る。影の項目の AF と、2 段目の AF は別 (回収は 2 段目のものを見る: age_huge)
//
// いつ置くか (huge_room): 2 MiB の窓がまるごと 1 つの領域の中で、まだ何もなく、空きが足りていて、
//   - MADV_HUGEPAGE の領域なら、はじめて触ったとき
//   - ほかは (/sys/kernel/mm/transparent_hugepage/enabled が always)、順に触って前の窓から来たとき (前の 16 ページがある)。
//     飛び飛びに触るものには置かない: Linux の always は、1 バイト触るたびに 2 MiB を持つ
// そのときに置けなかった窓は、あとで collapse.rs がまとめる
use super::*;
use core::sync::atomic::{AtomicU8, AtomicU64 as A64};

/// 大きなページ 1 つの大きさと、ページの数
pub(super) const HUGE: usize = L3_SPAN;
pub(super) const PAGES: usize = HUGE / PGSIZE;

/// /sys/kernel/mm/transparent_hugepage/enabled: 0 never、1 madvise、2 always
pub static MODE: AtomicU8 = AtomicU8::new(2);

/// Vma::huge: MADV_HUGEPAGE (VM_HUGEPAGE) と MADV_NOHUGEPAGE (VM_NOHUGEPAGE)
pub const ADVISED: u8 = 1;
pub const REFUSED: u8 = 2;

/// いま写っている大きなページの数 (/proc/meminfo の AnonHugePages)
static LIVE: AtomicIsize = AtomicIsize::new(0);
/// 置いた数、置こうとしてメモリがなかった数、小さくもどした数 (/proc/vmstat の thp_fault_alloc、thp_fault_fallback、thp_split_pmd)
static ALLOCS: A64 = A64::new(0);
static FAILS: A64 = A64::new(0);
static SPLITS: A64 = A64::new(0);

/// 写っている大きなページのページの数
pub fn pages() -> usize {
    LIVE.load(Ordering::Relaxed).max(0) as usize * PAGES
}

/// (thp_fault_alloc、thp_fault_fallback、thp_split_pmd)
pub fn counts() -> [u64; 3] {
    [&ALLOCS, &FAILS, &SPLITS].map(|c| c.load(Ordering::Relaxed))
}

/// len (ページの倍数) の無名の領域を、2 MiB の境目にそろえて置くか (Linux の __get_unmapped_area: 2 MiB の倍数のときだけ)
// [lockless]
pub fn wants_aligned(len: usize) -> bool {
    len != 0 && len % HUGE == 0 && len < MAXVA / 2 && MODE.load(Ordering::Relaxed) != 0
}

/// 大きな項目の影の表
// [lockless]
pub(super) fn shadow(e: u64) -> *mut u64 {
    kalloc::tag(page_of(e)) as *mut u64
}

/// 影 t の大きなページを、はじめて写した。写している人の数は、影のページの札に
// [lockless]
pub(super) fn joined(t: *mut u64) {
    kalloc::set_tag(t as *mut u8, 1);
    LIVE.fetch_add(1, Ordering::Relaxed);
    crate::memcg::thp(head(t), PAGES as i64);
}

/// 影 t の大きなページを写す人が、もう 1 人 (fork)
// [lockless]
pub(super) fn shared(t: *mut u64) {
    kalloc::tag_add(t as *mut u8, 1);
}

/// 影 t の、はじめのページ
// [lockless]
fn head(t: *mut u64) -> *mut u8 {
    // SAFETY: t は影 (みなうまっている)
    page_of(unsafe { *t })
}

/// 影 t の大きなページを、1 人が写すのをやめた (外した、小さくもどした)。影の参照を放す前に
// [lockless]
pub(super) fn gone(t: *mut u64) {
    if kalloc::tag_add(t as *mut u8, -1) == 0 {
        LIVE.fetch_sub(1, Ordering::Relaxed);
        crate::memcg::thp(head(t), -(PAGES as i64));
    }
}

/// 大きなページが、どこかに写っているか (なければ、2 段目を見なくてよい)
// [lockless]
#[inline]
pub(super) fn any() -> bool {
    LIVE.load(Ordering::Relaxed) > 0
}

/// 続いた 512 ページ (中身は 0 でない) を、入れもの to (None なら、いまのタスクのもの) に charge して
// [lockless]
pub(super) fn alloc_run(to: Option<u16>) -> Option<*mut u8> {
    let head = kalloc::alloc_huge()?;
    if !crate::memcg::charge_run(to, head, PAGES, crate::memcg::ANON, crate::memcg::Limit::High) {
        free_run(head);
        return None;
    }
    Some(head)
}

// [lockless]
pub(super) fn free_run(head: *mut u8) {
    (0..PAGES).for_each(|i| kalloc::free(unsafe { head.add(i * PGSIZE) }));
}

/// 表 t を、head からの続いた 512 ページの影にする (t は、まだだれにも見えないか、呼ぶほうだけが変えるもの)。cow なら、書けないものに
// [lockless]
pub(super) fn shadow_fill(t: *mut u64, head: *mut u8, cow: bool) {
    for i in 0..PAGES {
        // SAFETY: t は 512 の項目
        unsafe { *t.add(i) = make_pte(v2p(head as usize + i * PGSIZE) as u64, PROT_RW, cow) };
    }
    kalloc::set_tag(head, t as u64);
}

/// これから置くもの
struct Block {
    head: *mut u8,
    /// 影
    table: *mut u64,
}

impl Block {
    /// 0 にした続いた 512 ページと影を、いまのタスクの memory の入れものに charge して。なければ None
    // [lockless]
    fn new() -> Option<Block> {
        let head = alloc_run(None)?;
        let Some(table) = kalloc::alloc_dirty().map(|t| t as *mut u64) else {
            free_run(head);
            return None;
        };
        crate::memcg::charge(table as *mut u8, crate::memcg::PGTABLE, crate::memcg::Limit::None);
        crate::arch::clear_page(head, HUGE);
        shadow_fill(table, head, false);
        Some(Block { head, table })
    }

    // [lockless]
    fn free(self) {
        free_run(self.head);
        kalloc::free(self.table as *mut u8);
    }
}

impl PageTable {
    /// va の大きな項目の場所 (なければ None)
    // [lockless]
    #[inline]
    pub(super) fn huge_slot(&self, va: usize) -> Option<*mut u64> {
        self.walk_to(va, 2, false).filter(|&s| is_huge(unsafe { core::ptr::read_volatile(s) }))
    }

    /// va のフォルト (許しはもう見た) が、大きなページの中 (2 段目の slot) なら片づける: 書けるようにもどす、落ちていた AF を立てなおす、
    /// この CPU の TLB の古い項目を消す。ほかの人と分けていて書くなら false (小さくもどしてから)
    // [lockless]
    pub(super) fn huge_fault(&self, va: usize, slot: *mut u64, write: bool) -> bool {
        if write && !self.reuse_huge(slot) {
            return false;
        }
        // SAFETY: この表の 2 段目の項目 (外す人とは mutating ですれちがう)
        let slot = unsafe { A64::from_ptr(slot) };
        let e = slot.load(Ordering::Acquire);
        if is_huge(e) && e & PTE_AF == 0 {
            let _ = slot.compare_exchange(e, e | PTE_AF, Ordering::AcqRel, Ordering::Relaxed);
        }
        flush_va_local(va);
        true
    }

    /// 領域 v に、大きなページを置いてよいか
    // [lockless]
    pub(super) fn huge_may(&self, v: &Vma) -> bool {
        // prctl(PR_SET_THP_DISABLE) の 3 は、MADV_HUGEPAGE したところのほか
        self.huge_could(v) && (v.huge == ADVISED || self.nohuge == 0 && MODE.load(Ordering::Relaxed) == 2)
    }

    /// 領域 v を、言われれば大きなページにできるか (MADV_COLLAPSE: enabled は見ない)
    // [lockless]
    pub(super) fn huge_could(&self, v: &Vma) -> bool {
        let plain = matches!(v.back, Backing::Anon) && !v.shared && v.prot & (PROT_RW | PROT_EXEC) == PROT_RW && v.guard.is_none() && v.special == Special::No;
        // prctl(PR_SET_THP_DISABLE) の 1 は、みな
        plain && self.nohuge != 1 && v.huge != REFUSED
    }

    /// va に、いま大きなページを置いてよければ、その窓のはじめ (門の中で)
    // [lockless]
    fn huge_room(&self, va: usize) -> Option<usize> {
        let base = va & !(HUGE - 1);
        // もう表があるなら、4 KiB ずつの窓
        if self.walk_to(va, 2, false).is_some_and(|s| unsafe { core::ptr::read_volatile(s) } != 0) {
            return None;
        }
        let (start, v) = self.find(va)?;
        if start > base || v.end - base < HUGE || !self.huge_may(v) {
            return None;
        }
        if v.huge != ADVISED {
            // 前の窓から、順に来た
            let near = AHEAD * PGSIZE;
            if va - base >= near || base - start < near {
                return None;
            }
            let last = self.walk(base - PGSIZE, false)?;
            // SAFETY: last は L3 の表のおしまいの項目
            if !(0..AHEAD).all(|k| has_page(unsafe { A64::from_ptr(last.sub(k)) }.load(Ordering::Relaxed))) {
                return None;
            }
        }
        // 足りなくなりそうなら、小さいままで
        kalloc::plenty(PAGES).then_some(base)
    }

    /// va のフォルトで、大きなページを置くか (fast_fault が、門の中で)
    // [lockless]
    #[inline]
    pub(super) fn huge_wanted(&self, va: usize) -> bool {
        MODE.load(Ordering::Relaxed) != 0 && self.huge_room(va).is_some()
    }

    /// va のフォルトで、大きなページを置く (大きなロックなしで、門の外から)。だめなら、いつもの 4 KiB の道へ
    // [lockless]
    pub(super) fn put_huge_at(&self, va: usize) -> bool {
        // 0 にするのは、門の外で (長い)
        let Some(b) = Block::new() else {
            FAILS.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        self.read_enter();
        let ok = self.mutators.load(Ordering::SeqCst) == 0 && self.huge_room(va).is_some_and(|base| self.put_huge(base, &b));
        self.fast_users.fetch_sub(1, Ordering::SeqCst);
        if ok { pte_new() } else { b.free() }
        ok
    }

    /// 何もない窓 base に、b を置く (門の中で)
    // [lockless]
    fn put_huge(&self, base: usize, b: &Block) -> bool {
        let Some(slot) = self.walk_fast_to(base, 2) else { return false };
        let e = huge_pte(unsafe { *b.table });
        // 影の中身が見えてから
        crate::arch::smp_wmb();
        // 見えたら、すぐ外す人がいてもよいように、先に数える
        joined(b.table);
        // SAFETY: この表の 2 段目の項目
        if unsafe { A64::from_ptr(slot) }.compare_exchange(0, e, Ordering::AcqRel, Ordering::Relaxed).is_err() {
            gone(b.table);
            return false;
        }
        TABLES.fetch_add(1, Ordering::Relaxed);
        self.rss[RSS_ANON].fetch_add(PAGES as isize, Ordering::Relaxed);
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        crate::memcg::vm_event(crate::memcg::owner(head(b.table)), crate::memcg::V_THP_FAULT, 1);
        true
    }

    /// [start, end) にかかる大きなページごとに f (窓のはじめ, 2 段目の項目)
    // [lockless]
    fn each_huge(&self, start: usize, end: usize, mut f: impl FnMut(usize, *mut u64)) {
        let mut va = start & !(HUGE - 1);
        while va < end.min(MAXVA) {
            let Some(l1) = self.l1_slot(va).map(|p| unsafe { *p }) else {
                va = (va & !0x7f_ffff_ffff) + 0x80_0000_0000;
                continue;
            };
            let g = (va & !0x3fff_ffff) + 0x4000_0000;
            if l1 & PTE_VALID != 0 {
                let l2 = table_at(l1);
                while va < end.min(g) {
                    // SAFETY: 2 段目の表の中
                    let slot = unsafe { l2.add(index(va, 2)) };
                    if is_huge(unsafe { *slot }) {
                        // lockless-ok: 渡すのは、split_huge の閉包
                        f(va, slot);
                    }
                    va += HUGE;
                }
            }
            va = g;
        }
    }

    /// [start, end) にかかる大きなページを、4 KiB ずつにもどす。項目を変えるものは、その前に呼ぶ (mutating か、門の中でひとりで)。
    /// 外す → みなの TLB を消す → 影の表を置く、の順 (Linux の __split_huge_pmd_locked。大きさのちがう 2 つの項目が TLB に
    /// いっしょに入ると、こわれる CPU がある)
    // [lockless]
    pub(super) fn split_huge(&self, start: usize, end: usize) {
        self.split_as(start, end, false);
    }

    /// split_huge の、old なら、使われたしるしのない小さいページに
    // [lockless]
    fn split_as(&self, start: usize, end: usize, old: bool) {
        // いちばん多いとき (大きなページがない) は、たどらない
        if !any() {
            return;
        }
        const BATCH: usize = 32;
        let (mut vas, mut held, mut n) = ([0usize; BATCH], [(core::ptr::null_mut::<u64>(), core::ptr::null_mut::<u64>()); BATCH], 0);
        let done = |vas: &[usize], held: &[(*mut u64, *mut u64)]| {
            if vas.is_empty() {
                return;
            }
            // 外してから、どの CPU が表を載せているかを見る (flush_va_unlocked と同じ)
            fence(Ordering::SeqCst);
            flush_pages_in(self.root_pa(), vas);
            for &(slot, t) in held {
                // SAFETY: 上で外した 2 段目の項目 (ほかはだれも変えない)
                unsafe { *slot = table_pte(v2p(self.own_shadow(t, old) as usize)) };
            }
            pte_new();
        };
        self.each_huge(start, end, |va, slot| {
            // SAFETY: この表の 2 段目の項目
            let e = unsafe { core::ptr::replace(slot, 0) };
            let t = shadow(e);
            (vas[n], held[n]) = (va, (slot, t));
            n += 1;
            gone(t);
            if !writable(e) {
                self.spare.settle();
            }
            SPLITS.fetch_add(1, Ordering::Relaxed);
            if n == BATCH {
                done(&vas, &held);
                n = 0;
            }
        });
        done(&vas[..n], &held[..n]);
        self.spare.trim();
    }

    /// va の L3 の表 (大きなページなら、小さくもどしてから)。項目を変えるものへ
    // [lockless]
    pub(super) fn small(&self, va: usize) -> *mut u64 {
        self.split_huge(va, va + 1);
        self.walk(va & !(HUGE - 1), false).unwrap_or(core::ptr::null_mut())
    }

    /// [start, end) を外すとき、まるごとの窓 (detach が外した) のほか: はしの窓だけを小さくもどす
    pub(super) fn split_edges(&self, start: usize, end: usize) {
        for at in [start, end] {
            if at % HUGE != 0 && at < MAXVA {
                self.split_huge(at, at + 1);
            }
        }
    }

    /// 回収が、va の大きなページを見る: 使われていれば、しるしを落として true (今回は見のがす)。使われていなければ、小さくもどして
    /// false (いつものように、1 ページずつ)
    pub(super) fn age_huge(&self, va: usize, only: u16) -> bool {
        let Some(slot) = self.huge_slot(va) else { return false };
        // SAFETY: この表の 2 段目の項目。x86 は、CPU が AF をつけるので、1 度に
        let slot = unsafe { A64::from_ptr(slot) };
        let e = slot.load(Ordering::Acquire);
        if only != 0 && !crate::memcg::descends(crate::memcg::owner(page_of(e)), only) {
            return true;
        }
        // 分けているものは、どうせ追い出せない
        if e & PTE_AF != 0 || kalloc::refs(page_of(e)) != 1 || kalloc::refs(shadow(e) as *mut u8) != 1 {
            slot.fetch_and(!PTE_AF, Ordering::AcqRel);
            return true;
        }
        self.split_as(va, va + 1, true);
        false
    }

    /// [start, end) の、大きなページで写しているバイト数
    pub(super) fn huge_in(&self, start: usize, end: usize) -> u64 {
        let mut n = 0;
        self.each_huge(start, end, |va, _| n += (end.min(va + HUGE) - start.max(va)) as u64);
        n
    }

    /// MADV_COLD: va が大きなページの窓のはじめなら、使われたしるしだけを落として true (小さくしない)
    pub(super) fn cold_huge(&self, va: usize) -> bool {
        let Some(slot) = self.huge_slot(va).filter(|_| va % HUGE == 0) else { return false };
        // SAFETY: この表の 2 段目の項目
        unsafe { A64::from_ptr(slot) }.fetch_and(!PTE_AF, Ordering::AcqRel);
        true
    }

    /// 大きなページを置ける領域か (smaps の THPeligible)
    pub(super) fn huge_can(&self, start: usize, v: &Vma) -> bool {
        let room = start.next_multiple_of(HUGE).checked_add(HUGE).is_some_and(|e| e <= v.end);
        room && MODE.load(Ordering::Relaxed) != 0 && self.huge_may(v)
    }
}
