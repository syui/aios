// 大きなページ (huge.rs) を、fork で大きいまま分けあう (Linux の copy_huge_pmd と do_huge_pmd_wp_page)。
//
// 子の 2 段目にも、同じ大きな項目を置き、どちらも読むだけにする。影の表 (4 KiB の項目) も、同じものを 2 人で使う。ページの参照は、影が
// 1 つずつ持つ: 分けている人の数は、影の表の参照の数で、512 枚の参照には触らない (Linux が、大きな folio の 1 つの数で済ませるのと同じ)。
// 書いたとき:
//   - 影を使うのがもう自分だけなら (子が exec したか終わった)、窓をまるごと書けるようにもどす。フォルトは 2 MiB に 1 回
//   - まだいれば、自分のほうだけを小さくもどしてから、その 4 KiB を写す。相手は、大きいまま。自分の表のぶんの参照は、このとき足す
//
// だから、大きなページの中の 1 枚を何人で写しているかは、そのページの参照だけでは分からない (huge_others)
//
// 小さくもどすときに、しくじらないように: 影を分けている窓 (読むだけの大きな項目) 1 つごとに、表のページを 1 枚、はじめから持っておく
// (Spare。Linux の pgtable_trans_huge_deposit)。影をまだ人が使っていれば、それに中身を写して自分の表にする。
// Spare を出し入れするのは、表を変える人 (mutating か、門の中でひとり) だけ。書けるようにもどす道 (reuse_huge) は、門の中でいく人もいっしょに
// 走るので、数 (owed) をへらすだけで、あまった表は、つぎに変える人が返す (trim)
use super::huge::*;
use super::*;

/// 小さくもどすときのための表 (持っている数と、要る数)
pub(super) struct Spare {
    /// はじめの表。つぎは、その中のはじめの語
    head: AtomicUsize,
    have: AtomicUsize,
    /// 読むだけの大きな項目の数
    owed: AtomicUsize,
}

impl Spare {
    pub(super) const fn new() -> Spare {
        Spare { head: AtomicUsize::new(0), have: AtomicUsize::new(0), owed: AtomicUsize::new(0) }
    }

    /// 新しい表のページ (中身はごみ)
    // [lockless]
    fn table() -> Option<*mut u8> {
        let t = kalloc::alloc_dirty()?;
        crate::memcg::charge(t, crate::memcg::PGTABLE, crate::memcg::Limit::None);
        TABLES.fetch_add(1, Ordering::Relaxed);
        Some(t)
    }

    /// もう 1 つ、読むだけの項目がふえてもよいように。メモリがなければ false
    // [lockless]
    fn stock(&self) -> bool {
        if self.have.load(Ordering::Relaxed) > self.owed.load(Ordering::Relaxed) {
            return true;
        }
        let Some(t) = Self::table() else { return false };
        // SAFETY: いま取ったページ
        unsafe { *(t as *mut usize) = self.head.load(Ordering::Relaxed) };
        self.head.store(t as usize, Ordering::Relaxed);
        self.have.fetch_add(1, Ordering::Relaxed);
        true
    }

    // [lockless]
    pub(super) fn take(&self) -> Option<*mut u64> {
        let t = self.head.load(Ordering::Relaxed) as *mut usize;
        if t.is_null() {
            return None;
        }
        // SAFETY: stock がつないだページ
        self.head.store(unsafe { *t }, Ordering::Relaxed);
        self.have.fetch_sub(1, Ordering::Relaxed);
        Some(t as *mut u64)
    }

    /// 読むだけの項目が 1 つへった
    // [lockless]
    pub(super) fn settle(&self) {
        self.owed.fetch_sub(1, Ordering::Relaxed);
    }

    /// あまった表を返す
    // [lockless]
    pub(super) fn trim(&self) {
        while self.have.load(Ordering::Relaxed) > self.owed.load(Ordering::Relaxed) {
            let Some(t) = self.take() else { return };
            TABLES.fetch_sub(1, Ordering::Relaxed);
            kalloc::free(t as *mut u8);
        }
    }
}

impl Drop for Spare {
    fn drop(&mut self) {
        self.owed.store(0, Ordering::Relaxed);
        self.trim();
    }
}

/// head からの続いた 512 ページのどれかを、装置に見せているか
// [lockless]
fn pinned(_head: *mut u8) -> bool {
    #[cfg(aios_nvidia)]
    if NPINS.load(Ordering::Acquire) != 0 {
        let i = kalloc::page_index(_head);
        return PINS.lock().range(i..i + PAGES).next().is_some();
    }
    false
}

impl PageTable {
    /// fork: va の窓の大きな項目 (2 段目の slot) を、子の表 new にも。できなければ (装置に見せているページは、子のほうを今写さないと
    /// いけない。メモリが足りない) false: 小さくもどして、1 ページずつ
    // [lockless]
    pub(super) fn share_huge(&self, new: &PageTable, va: usize, slot: *mut u64) -> bool {
        // SAFETY: slot はこの表の 2 段目の項目で、変えるのは呼んだ人だけ (alone か、門の中でひとり)
        let e = unsafe { core::ptr::read_volatile(slot) };
        let (head, t, first) = (page_of(e), shadow(e), writable(e));
        if pinned(head) || first && !self.spare.stock() || !new.spare.stock() {
            return false;
        }
        let Some(to) = new.walk_to(va, 2, true) else { return false };
        if first {
            // はじめて分ける: 影も、書けないものに (使っているのは、まだ自分だけ)
            shadow_fill(t, head, true);
        }
        kalloc::get(t as *mut u8);
        shared(t);
        // SAFETY: t は影 (はじめの項目が、はじめのページ)。to は子の表の空いた項目
        unsafe {
            let e = huge_pte(*t);
            if first {
                core::ptr::write_volatile(slot, e);
                self.spare.owed.fetch_add(1, Ordering::Relaxed);
            }
            *to = e;
        }
        new.spare.owed.fetch_add(1, Ordering::Relaxed);
        new.rss[RSS_ANON].fetch_add(PAGES as isize, Ordering::Relaxed);
        true
    }

    /// va の窓の大きな項目 (2 段目の slot) に書くフォルト。もう書けるか、分けている人がもういなければ、窓をまるごと書けるようにもどして
    /// true。まだいれば false (小さくもどして、写す)。門の中で、同じ窓に何人いっしょに来てもよい
    // [lockless]
    pub(super) fn reuse_huge(&self, slot: *mut u64) -> bool {
        use core::sync::atomic::AtomicU64;
        // SAFETY: この表の 2 段目の項目 (外す人とは、門と mutating ですれちがう)
        let slot = unsafe { AtomicU64::from_ptr(slot) };
        loop {
            let e = slot.load(Ordering::Acquire);
            if !is_huge(e) || writable(e) {
                return is_huge(e);
            }
            let (head, t) = (page_of(e), shadow(e));
            // 影を使うのが自分だけなら、もうふえない (ふやすのは、自分の fork だけ)。小さくもどした人は、ページの参照を持っている
            if kalloc::refs(t as *mut u8) != 1 || !(0..PAGES).all(|i| sharers(unsafe { head.add(i * PGSIZE) }) == 1) {
                return false;
            }
            // もう 1 人もここにいれば、同じ中身を書くだけ
            shadow_fill(t, head, false);
            crate::arch::smp_wmb();
            // SAFETY: t は影
            if slot.compare_exchange(e, huge_pte(unsafe { *t }), Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                self.spare.settle();
                return true;
            }
        }
    }

    /// 小さくもどす窓の影 t を、この表の L3 の表にする: ほかの人がまだ使っていれば、持っておいた表に写して、ページの参照も自分のぶんを。
    /// old なら、使われたしるしを落として
    // [lockless]
    pub(super) fn own_shadow(&self, t: *mut u64, old: bool) -> *mut u64 {
        let mut own = t;
        if kalloc::refs(t as *mut u8) != 1 {
            // (かならず持っている。もし数がちがっていても、ほかの人の表に書いてメモリをこわすよりは、ここで止まる)
            let mine = self.spare.take().or_else(|| Spare::table().map(|t| t as *mut u64)).expect("vm: no table to split a shared huge page");
            // SAFETY: mine は、まだだれにも見えない。t は、使っている人がいるあいだ変わらない (はじめの項目が、はじめのページ)
            unsafe {
                kalloc::get_run(page_of(*t), PAGES);
                core::ptr::copy_nonoverlapping(t, mine, 512);
            }
            if kalloc::last(t as *mut u8) {
                // 見ているあいだに、ほかの人がいなくなった
                free_leaf(t, true, |_| {});
                TABLES.fetch_sub(1, Ordering::Relaxed);
                retire_table(t as *mut u8);
            }
            own = mine;
        }
        if old {
            // SAFETY: own は、この人だけのもの
            (0..PAGES).for_each(|i| unsafe { *own.add(i) &= !PTE_AF });
        }
        own
    }

    /// va のページを、大きなページでいっしょに写している、ほかの人の数を答えるもの (下から順に聞くと、窓ごとに 1 度だけ見る)
    pub(super) fn huge_others(&self) -> impl FnMut(usize) -> u64 + '_ {
        let mut seen = (usize::MAX, 0);
        move |va| {
            if seen.0 != va / HUGE {
                // SAFETY: 大きな項目のあいだ、影はある
                let n = self.huge_slot(va).filter(|_| any()).map_or(1, |s| kalloc::refs(shadow(unsafe { *s }) as *mut u8));
                seen = (va / HUGE, n as u64 - 1);
            }
            seen.1
        }
    }
}
