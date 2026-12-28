// 物理ページ (4KiB) アロケータ: buddy (Linux の mm/page_alloc.c と同じ考え)
//
// 空いているページは、2^k ページ (k = 0..=MAX_ORDER: 4 KiB から 4 MiB) のかたまりにして、k ごとのリストに積む。
// かたまりは大きさの境目から始まる (ページの番号が 2^k の倍数)。返されたかたまりは、となりの同じ大きさのかたまり
// (buddy: 番号の k ビット目だけちがうもの) も空いていれば 1 つにまとめなおす。だから RAM をひととおり使ったあとでも、
// 返ってきたページから続いたページが作れる (カーネルのヒープを足す: heap.rs の grow)。前はフリーリスト 1 本で、
// まだ一度も使っていない領域からしか続いたものを作れず、それを使いきるとヒープは足せなかった
//
// かたまりの印 (頭のしるし、リストの次と前、大きさ) と参照の数はページの中ではなく、RAM のおしまいに置く表 (ページあたり
// 12 バイトと 1 ビットと、持つ人の使う数。Linux の mem_map のようなもの) に書く。空いているページには触らないので、起動のときに触るのは表の少しだけ
// (VM のホストは、触ったところにだけメモリを用意する。頭のページに書くと 4 MiB ごとに 1 ページ触ることになり、2 GiB の
// VM の起動が 8 秒おそくなった: ホストが 2 MiB ずつ用意するので)。頭のしるしと参照の数だけ 0 で埋め、ほかはしるしのあるところだけ
// 読む。表の大きさは RAM に合わせる (bss に MAX_RAM の分を置くと、小さな機械でもむだになり、bss のならびも変わる)。
// 起動のときのヒープの区画 (heap::boot_extra) は、buddy を作る前にカーネルのすぐうしろから切り出す (Linux の memblock)
//
// 1 枚ずつ返ってきたものは、すぐにはまとめず HOT に少し置く (LIFO: すぐまた取るならキャッシュにのっていて、
// まとめて分けるのをくりかえさない。Linux の per-cpu のリストと同じ)。多くなったら古い半分をまとめにいく。
// 続いたものがほしいときは、まず HOT をみなまとめる
//
// ユーザーのページは複数のアドレス空間で共有されることがある (fork のコピーオンライト)
// ので、ページごとに参照の数を持つ。alloc で 1、get で +1、put で -1 し、0 になったら返す。
use crate::memlayout::{p2v, pg_round_up, phystop, v2p, ram_base, PGSIZE};
use crate::spinlock::SpinLock;
use core::ptr;
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering};

/// いちばん大きなかたまりは 2^MAX_ORDER ページ (4 MiB。Linux の MAX_PAGE_ORDER と同じ。/proc/buddyinfo の列も同じ数)
pub const MAX_ORDER: usize = 10;
/// HOT に置いておく 1 枚ずつのページの上限 (1 MiB)
const HOT_MAX: usize = 256;

/// 使う RAM のページの数の上限
const MAX_PAGES: usize = crate::memlayout::MAX_RAM / PGSIZE;
/// ページごとの、使っている人の数 (init が RAM のおしまいの表に置く)。大きなロックなしのページフォルト (vm.rs fast_fault)
/// からも触るので atomic
static REFS: crate::cell::Early<&'static [AtomicU32]> = crate::cell::Early::new(&[]);
/// ページごとに、持つ人が書いておく数 (set_tag)
static TAGS: crate::cell::Early<&'static [AtomicU64]> = crate::cell::Early::new(&[]);
/// ページごとの、列の前と次 (link)
static LINKS: [crate::cell::Early<&'static [AtomicU64]>; crate::pagelist::KINDS] = [const { crate::cell::Early::new(&[]) }; crate::pagelist::KINDS];
/// ページごとの、いまいる列の入れもの (row)
static ROWS: crate::cell::Early<&'static [AtomicU16]> = crate::cell::Early::new(&[]);

// [lockless]
fn ref_slot(page: *mut u8) -> &'static AtomicU32 {
    &REFS.get()[(v2p(page as usize) - ram_base()) / PGSIZE]
}

/// ページの番号 (RAM の先頭から)
// [lockless]
fn idx_of(page: *mut u8) -> usize {
    (v2p(page as usize) - ram_base()) / PGSIZE
}

// [lockless]
fn page_of(i: usize) -> *mut u8 {
    p2v(ram_base() + i * PGSIZE) as *mut u8
}

/// ページの番号 (RAM の先頭から: memcg.rs の持ち主の表を引く)
// [lockless]
pub fn page_index(page: *mut u8) -> usize {
    idx_of(page)
}

/// 番号からページ (page_index の逆)
// [lockless]
pub fn page_at(i: usize) -> *mut u8 {
    page_of(i)
}

/// ページが何のものか、持つ人が書いておく数 (Linux の struct page の index。ext4 のキャッシュはブロックの番号: 捨てるときに、表を
/// さがさないで)。返しても消えないので、読む人が、いまもそうかを自分の表で見る
// [lockless]
pub fn set_tag(page: *mut u8, tag: u64) {
    TAGS.get()[idx_of(page)].store(tag, Ordering::Relaxed);
}

/// 札に n を足して、足したあとの数を
// [lockless]
pub fn tag_add(page: *mut u8, n: i64) -> u64 {
    TAGS.get()[idx_of(page)].fetch_add(n as u64, Ordering::AcqRel).wrapping_add(n as u64)
}

// [lockless]
pub fn tag(page: *mut u8) -> u64 {
    TAGS.get()[idx_of(page)].load(Ordering::Relaxed)
}

/// ページ i の、列の種類 k の前と次 (pagelist.rs)。変えるのは、その列を持つ人のロックの中だけ
// [lockless]
pub fn link(k: usize, i: usize) -> u64 {
    LINKS[k].get()[i].load(Ordering::Relaxed)
}

// [lockless]
pub fn set_link(k: usize, i: usize, v: u64) {
    LINKS[k].get()[i].store(v, Ordering::Relaxed);
}

/// ページ i の、いまいる列の入れもの (pagelist.rs の GROUP)。変えるのは link と同じく
// [lockless]
pub fn row(i: usize) -> u16 {
    ROWS.get()[i].load(Ordering::Relaxed)
}

// [lockless]
pub fn set_row(i: usize, g: u16) {
    ROWS.get()[i].store(g, Ordering::Relaxed);
}

/// RAM のページの数 (番号はこれより小さい)
pub fn npages() -> usize {
    (phystop() - ram_base()) / PGSIZE
}

/// リストのおしまい (表の次と前で)
const NONE: u32 = u32::MAX;
/// 表の次と前は 29 ビットずつ (ページの番号は 2 TiB の分まで)。みな 1 ならおしまい。のこりの 6 ビットに大きさ
const LINK_BITS: usize = 29;
const LINK_MASK: u32 = (1 << LINK_BITS) - 1;
const _: () = assert!(MAX_PAGES < LINK_MASK as usize);

struct Kmem {
    /// 大きさごとのリストの頭 (ページの番号)
    lists: [u32; MAX_ORDER + 1],
    counts: [usize; MAX_ORDER + 1],
    /// リストにある空きのページの数
    nbuddy: usize,
    /// 1 枚ずつ返ってきた、まだまとめていないページの番号 (古いものから)
    hot: [u32; HOT_MAX],
    nhot: usize,
    /// 配るページの番号の範囲 [lo, hi) (カーネルのうしろから表の前まで)
    lo: usize,
    hi: usize,
    /// 表 (ページの番号で引く): 空いているかたまりの頭か (1 ビット) と、その頭の、リストの次 (0..29 ビット)、前 (29..58)、
    /// 大きさ (58..64)。1 つにまとめるのは、1 回に触るところを少なくするため (TCG では触るページごとに TLB を使う)
    heads: *mut u64,
    meta: *mut u64,
}

unsafe impl Send for Kmem {}

static KMEM: SpinLock<Kmem> = SpinLock::new(Kmem {
    lists: [NONE; MAX_ORDER + 1],
    counts: [0; MAX_ORDER + 1],
    nbuddy: 0,
    hot: [0; HOT_MAX],
    nhot: 0,
    lo: 0,
    hi: 0,
    heads: ptr::null_mut(),
    meta: ptr::null_mut(),
});

impl Kmem {
    fn is_head(&self, i: usize) -> bool {
        unsafe { *self.heads.add(i / 64) & (1 << (i % 64)) != 0 }
    }

    fn meta_of(&self, i: usize) -> u64 {
        unsafe { *self.meta.add(i) }
    }

    fn link_of(&self, i: usize, shift: usize) -> u32 {
        match (self.meta_of(i) >> shift) as u32 & LINK_MASK {
            LINK_MASK => NONE,
            p => p,
        }
    }

    fn set_link_of(&mut self, i: usize, shift: usize, to: u32) {
        let m = (LINK_MASK as u64) << shift;
        unsafe { *self.meta.add(i) = (*self.meta.add(i) & !m) | ((to & LINK_MASK) as u64) << shift };
    }

    fn next_of(&self, i: usize) -> u32 {
        self.link_of(i, 0)
    }

    fn prev_of(&self, i: usize) -> u32 {
        self.link_of(i, LINK_BITS)
    }

    fn order_of(&self, i: usize) -> usize {
        (self.meta_of(i) >> (2 * LINK_BITS)) as usize
    }

    fn set_next(&mut self, i: usize, next: u32) {
        self.set_link_of(i, 0, next);
    }

    fn set_prev(&mut self, i: usize, prev: u32) {
        self.set_link_of(i, LINK_BITS, prev);
    }

    /// i が 2^k の空いているかたまりの頭か
    fn free_block(&self, i: usize, k: usize) -> bool {
        i >= self.lo && i < self.hi && self.is_head(i) && self.order_of(i) == k
    }

    fn push(&mut self, i: usize, k: usize) {
        let next = self.lists[k];
        unsafe { *self.meta.add(i) = (k as u64) << (2 * LINK_BITS) | (LINK_MASK as u64) << LINK_BITS | (next & LINK_MASK) as u64 };
        if next != NONE {
            self.set_prev(next as usize, i as u32);
        }
        self.lists[k] = i as u32;
        self.counts[k] += 1;
        unsafe { *self.heads.add(i / 64) |= 1 << (i % 64) };
        self.nbuddy += 1 << k;
    }

    fn unlink(&mut self, i: usize, k: usize) {
        let (next, prev) = (self.next_of(i), self.prev_of(i));
        if prev == NONE {
            self.lists[k] = next;
        } else {
            self.set_next(prev as usize, next);
        }
        if next != NONE {
            self.set_prev(next as usize, prev);
        }
        self.counts[k] -= 1;
        unsafe { *self.heads.add(i / 64) &= !(1 << (i % 64)) };
        self.nbuddy -= 1 << k;
    }

    /// 2^k のかたまり i を返す: buddy が空いていればまとめて、1 つ大きくしてくりかえす
    fn give(&mut self, mut i: usize, mut k: usize) {
        while k < MAX_ORDER {
            let b = i ^ (1 << k);
            if !self.free_block(b, k) {
                break;
            }
            self.unlink(b, k);
            i &= !(1 << k);
            k += 1;
        }
        self.push(i, k);
    }

    /// [s, e) のページを返す (境目にそろった、いちばん大きなかたまりに分けて)。うしろから返すので、リストの頭は
    /// 低いほう (起動のあとは、カーネルのすぐうしろから順に配る。前のアロケータと同じ)
    fn give_range(&mut self, s: usize, mut e: usize) {
        while e > s {
            let mut k = MAX_ORDER;
            while k > 0 && ((e - s) < (1 << k) || (e - (1 << k)) & ((1 << k) - 1) != 0) {
                k -= 1;
            }
            e -= 1 << k;
            self.give(e, k);
        }
    }

    /// 2^k のかたまりを 1 つ (大きなものしかなければ半分ずつに分けて、うしろの半分はリストへ)
    fn take(&mut self, k: usize) -> Option<usize> {
        let mut j = (k..=MAX_ORDER).find(|&j| self.counts[j] > 0)?;
        let i = self.lists[j] as usize;
        self.unlink(i, j);
        while j > k {
            j -= 1;
            self.push(i + (1 << j), j);
        }
        Some(i)
    }

    /// 番号が top より下のページを 1 枚 (小さなかたまりから探す。のこりは返す)
    fn take_below(&mut self, top: usize) -> Option<usize> {
        for k in 0..=MAX_ORDER {
            let mut f = self.lists[k];
            while f != NONE {
                let i = f as usize;
                if i < top {
                    self.unlink(i, k);
                    self.give_range(i + 1, i + (1 << k));
                    return Some(i);
                }
                f = self.next_of(i);
            }
        }
        None
    }

    /// HOT の古いものから n 枚をまとめにいく
    fn drain(&mut self, n: usize) {
        let n = n.min(self.nhot);
        for h in 0..n {
            let i = self.hot[h] as usize;
            self.give(i, 0);
        }
        self.hot.copy_within(n..self.nhot, 0);
        self.nhot -= n;
    }

    /// 続いた n ページ (n が 2^MAX_ORDER をこえるときは、となりあった大きなかたまりを並べて)。頭の番号
    fn take_run(&mut self, n: usize) -> Option<usize> {
        let big = 1 << MAX_ORDER;
        if n <= big {
            let k = n.next_power_of_two().trailing_zeros() as usize;
            let i = self.take(k)?;
            self.give_range(i + n, i + (1 << k));
            return Some(i);
        }
        // 大きなかたまりのリストから、並びの頭 (前が空いた大きなかたまりでないもの) を探し、続く数を数える
        let blocks = n.div_ceil(big);
        let mut f = self.lists[MAX_ORDER];
        while f != NONE {
            let i = f as usize;
            f = self.next_of(i);
            if i >= big && self.free_block(i - big, MAX_ORDER) {
                continue;
            }
            let mut m = 1;
            while m < blocks && self.free_block(i + m * big, MAX_ORDER) {
                m += 1;
            }
            if m < blocks {
                continue;
            }
            for b in 0..blocks {
                self.unlink(i + b * big, MAX_ORDER);
            }
            self.give_range(i + n, i + blocks * big);
            return Some(i);
        }
        None
    }
}

/// buddy に積まない物理メモリの範囲の数の上限 (UEFI のランタイムの領域と使えないところ: efi.rs の RT_MAX と MEM_MAX、
/// ほかにカーネルなど)
const RESV_MAX: usize = 272;
/// buddy に積まない物理メモリ (物理アドレス, バイト数)。init の前に置く (Linux の memblock_reserve: efi.rs の reserve_runtime が
/// UEFI のランタイムサービスの RAM を。kalloc はファームウェアを知らない)
static RESV: crate::cell::Early<([(usize, usize); RESV_MAX], usize)> = crate::cell::Early::new(([(0, 0); RESV_MAX], 0));

/// init の前に: [pa, pa + len) を buddy に積まない
pub fn reserve(pa: usize, len: usize) {
    let (r, n) = RESV.get_mut();
    assert!(*n < RESV_MAX, "kalloc: too many reserved ranges");
    r[*n] = (pa, len);
    *n += 1;
}

/// init の前に: [pa, pa + len) がどのよける範囲にもかからなければ、よけて true
pub fn reserve_unused(pa: usize, len: usize) -> bool {
    let (r, n) = RESV.get();
    let free = pa + len <= phystop() && r[..*n].iter().all(|&(a, l)| a + l <= pa || a >= pa + len);
    if free {
        reserve(pa, len);
    }
    free
}

/// 起動のとき (heap::init の前に)。early バイトをはじめの空きから (aarch64 ではカーネルのすぐうしろ) 先に切り出して返し (起動のときのヒープの区画:
/// Linux の memblock のように buddy を作る前に。前のアロケータと同じ場所になる)、残りを buddy に積む
// 大きな表をスタックで組みたてる: kmain に埋めこませない (net::init と同じ)
#[inline(never)]
pub fn init(early: usize) -> Option<*mut u8> {
    let mut k = KMEM.lock();
    let mut lo = (crate::memlayout::first_free() - ram_base()) / PGSIZE;
    let hi = ((phystop() - ram_base()) / PGSIZE).min(MAX_PAGES);
    // よけるところ (reserve: UEFI のランタイムサービスの RAM など。ファームウェアがあとも使う) はよける: ページの番号 [a, b) を順に
    let mut resv = [(0usize, 0usize); RESV_MAX + 1];
    let mut nr = 0;
    let (given, ng) = RESV.val();
    for &(pa, len) in &given[..ng] {
        if pa + len <= ram_base() || pa >= ram_base() + hi * PGSIZE {
            continue;
        }
        let a = (pa.max(ram_base()) - ram_base()) / PGSIZE;
        let b = ((pa + len - ram_base()).div_ceil(PGSIZE)).min(hi);
        let mut j = nr;
        while j > 0 && resv[j - 1].0 > a {
            resv[j] = resv[j - 1];
            j -= 1;
        }
        resv[j] = (a, b);
        nr += 1;
    }
    // 表は RAM のおしまいに (ページの番号 0..hi で引く: 頭のしるしに 1 ビット、次と前と大きさに 8 バイト、参照の数に 4 バイト、持つ人の書く数と、列の種類ごとの前と次に 8 バイトずつ、
    // 列の入れものに 2 バイト: 38 バイト、RAM の 0.9%。Linux の struct page は 64 バイト)。
    // よける領域にかかれば、その下へ (上に残るすきまは使わない)
    let words = hi.div_ceil(64);
    let more_len = hi * 8 * (1 + crate::pagelist::KINDS) + hi * (4 + 2);
    let tpages = (words * 8 + hi * 8 + more_len).div_ceil(PGSIZE);
    let mut top = hi - tpages;
    while let Some(r) = resv[..nr].iter().rev().find(|r| r.0 < top + tpages && r.1 > top) {
        if r.0 < tpages {
            break;
        }
        top = r.0 - tpages;
    }
    let base = page_of(top);
    k.heads = base as *mut u64;
    unsafe { ptr::write_bytes(k.heads, 0, words) };
    k.meta = unsafe { base.add(words * 8) } as *mut u64;
    unsafe {
        let more = base.add(words * 8 + hi * 8);
        ptr::write_bytes(more, 0, more_len);
        TAGS.set(core::slice::from_raw_parts(more as *const AtomicU64, hi));
        for (i, l) in LINKS.iter().enumerate() {
            l.set(core::slice::from_raw_parts(more.add(hi * 8 * (1 + i)) as *const AtomicU64, hi));
        }
        let refs = more.add(hi * 8 * (1 + crate::pagelist::KINDS));
        REFS.set(core::slice::from_raw_parts(refs as *const AtomicU32, hi));
        ROWS.set(core::slice::from_raw_parts(refs.add(hi * 4) as *const AtomicU16, hi));
    }
    let n = pg_round_up(early) / PGSIZE;
    // early は、よける領域にかからないはじめのところに
    let mut at = lo;
    for &(a, b) in &resv[..nr] {
        if a >= at + n {
            break;
        }
        at = at.max(b);
    }
    let got = if early > 0 && at + n < top {
        if at == lo {
            lo += n;
        } else {
            let j = resv[..nr].iter().position(|r| r.0 > at).unwrap_or(nr);
            resv.copy_within(j..nr, j + 1);
            resv[j] = (at, at + n);
            nr += 1;
        }
        Some(page_of(at))
    } else {
        None
    };
    k.lo = lo;
    k.hi = top;
    let mut at = lo;
    for &(a, b) in &resv[..nr] {
        if a > at {
            k.give_range(at, a.min(top));
        }
        at = at.max(b);
        if at >= top {
            break;
        }
    }
    if at < top {
        k.give_range(at, top);
    }
    NFREE.store(k.nbuddy + k.nhot, Ordering::Relaxed);
    // Linux の calculate_min_free_kbytes: √(KB × 16) KB を、128 から 262144 まで
    MANAGED.store(k.nbuddy + k.nhot, Ordering::Relaxed);
    let kb = (k.nbuddy + k.nhot) * PGSIZE / 1024;
    set_wmark_min((kb * 16).isqrt().clamp(128, 262144) * 1024 / PGSIZE);
    got
}

/// 続いた bytes (カーネルのヒープを足りなくなったときに足すため: heap.rs の grow。ページの参照の数は持たず、返さない)。返ってきたページもまとめてあるので、RAM をひととおり使ったあとでも、空きがそろっていれば取れる。
/// なければ None
pub fn take_contiguous(bytes: usize) -> Option<*mut u8> {
    let n = pg_round_up(bytes) / PGSIZE;
    drain_pcp();
    let mut k = KMEM.lock();
    let nhot = k.nhot;
    k.drain(nhot);
    let got = k.take_run(n).map(page_of);
    NFREE.store(k.nbuddy + k.nhot, Ordering::Relaxed);
    drop(k);
    if let Some(p) = got.filter(|_| POISON.load(Ordering::Relaxed)) {
        for i in 0..n {
            poison_check(unsafe { p.add(i * PGSIZE) }, "contiguous");
        }
    }
    got
}

/// 物理番地が 4 GiB より下のページを 1 枚 (32 ビットの番地しか出せない装置のため: ehci.rs。Linux の GFP_DMA32)。0 にして、
/// 使っている人 1 人で。返すのは free
pub fn alloc_low() -> Option<*mut u8> {
    const TOP: usize = 1 << 32;
    if phystop() <= TOP {
        return alloc();
    }
    let top = TOP.checked_sub(ram_base())? / PGSIZE;
    drain_pcp();
    let mut k = KMEM.lock();
    let nhot = k.nhot;
    k.drain(nhot);
    let got = k.take_below(top).map(page_of);
    NFREE.store(k.nbuddy + k.nhot, Ordering::Relaxed);
    drop(k);
    let page = got?;
    if POISON.load(Ordering::Relaxed) {
        poison_check(page, "alloc_low");
    }
    zero_page(page);
    ref_slot(page).store(1, Ordering::Relaxed);
    Some(page)
}

/// 続いた n ページ (カーネルのスタック: kstack.rs、装置が読み書きする: nvidia.rs)。0 にして、1 枚ずつ、使っている人 1 人で。
/// 返すのは put か free で 1 枚ずつ
pub fn alloc_run(n: usize) -> Option<*mut u8> {
    if n == 1 {
        return alloc();
    }
    // まずは buddy にあるものから (1 枚ずつの置き場 (PCP と HOT) をまとめにいくのは、なかったときだけ)
    let got = {
        let mut k = KMEM.lock();
        let got = k.take_run(n).map(page_of);
        NFREE.store(k.nbuddy + k.nhot, Ordering::Relaxed);
        got
    };
    let p = match got {
        Some(p) => {
            if POISON.load(Ordering::Relaxed) {
                (0..n).for_each(|i| poison_check(unsafe { p.add(i * PGSIZE) }, "run"));
            }
            p
        }
        None => take_contiguous(n.checked_mul(PGSIZE)?)?,
    };
    for i in 0..n {
        let page = unsafe { p.add(i * PGSIZE) };
        zero_page(page);
        ref_slot(page).store(1, Ordering::Relaxed);
    }
    Some(p)
}

/// 続いた 512 ページ (2 MiB の境目にそろったもの: vm/huge.rs の大きなページ)。1 枚ずつ、使っている人 1 人で。中身は 0 にしない
/// (alloc_dirty と同じ)。buddy にあるものからだけで、なければすぐ None (1 枚ずつの置き場は、まとめにいかない)
// [lockless]
pub fn alloc_huge() -> Option<*mut u8> {
    const ORDER: usize = BLOCK_ORDER;
    // (かたまりは RAM の先頭から数えて並ぶ: 先頭が 2 MiB の境目でない機械では、使えない)
    if ram_base() % (PGSIZE << ORDER) != 0 || crate::debug::should_fail_alloc_page() {
        return None;
    }
    let p = {
        let mut k = KMEM.lock();
        // いくつもの CPU が、いっしょに取りに来ても、のこりがなくならないように
        if !plenty(1 << ORDER) {
            return None;
        }
        let i = k.take(ORDER)?;
        NFREE.store(k.nbuddy + k.nhot, Ordering::Relaxed);
        page_of(i)
    };
    for i in 0..1 << ORDER {
        let page = unsafe { p.add(i * PGSIZE) };
        if POISON.load(Ordering::Relaxed) {
            poison_check(page, "huge");
        }
        ref_slot(page).store(1, Ordering::Relaxed);
    }
    Some(p)
}

/// page poison (調べもの用。/proc/ai/ctl に page poison on): 返したページを 0xa5 で埋め、頭に返した人の呼び出しとしるしを
/// 書く。出すときにしるしのあるページが変わっていれば (返したあとに書いた人) 知らせ、put で数が 0 のページをさらに放そうと
/// すれば、返さずに知らせる (最近返した 4096 のページの、返した人も)
pub static POISON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const POISON_PAGE: u8 = 0xa5;
const POISON_MAGIC: u64 = 0x504f_4953_4f4e_4544;
static POISON_REPORTS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// 調べもの用: 最近返したページと、返した人 (put で数が 0 のページを見つけたときに、先に返した人を出す)
const RING: usize = 4096;
struct FreeRing {
    at: usize,
    ents: [(usize, [usize; 6]); RING],
}
static FREE_RING: crate::spinlock::SpinLock<FreeRing> = crate::spinlock::SpinLock::new(FreeRing { at: 0, ents: [(0, [0; 6]); RING] });

// [lockless]
fn ring_note(page: *mut u8) {
    let bt = crate::heap::backtrace();
    let mut r = FREE_RING.lock();
    let i = r.at % RING;
    r.ents[i] = (page as usize, bt);
    r.at += 1;
}

// [lockless]
fn ring_find(page: *mut u8) -> Option<[usize; 6]> {
    let r = FREE_RING.lock();
    let n = r.at.min(RING);
    (1..=n).map(|k| r.ents[(r.at - k) % RING]).find(|e| e.0 == page as usize).map(|e| e.1)
}

/// 返したページを埋めて、頭の 48 バイトに返した人の呼び出し、つぎの 8 バイトにしるしを書く
// [lockless]
fn poison_page(page: *mut u8) {
    unsafe { core::ptr::write_bytes(page, POISON_PAGE, PGSIZE) };
    let bt = crate::heap::backtrace();
    for (k, a) in bt.iter().enumerate() {
        unsafe { *(page.add(8 * k) as *mut usize) = *a };
    }
    unsafe { *(page.add(48) as *mut u64) = POISON_MAGIC };
}

/// 出すページが、返したときのしるしのままか (返したあとに書いた人がいないか)
// [lockless]
fn poison_check(page: *mut u8, how: &str) {
    let d = unsafe { core::slice::from_raw_parts(page, PGSIZE) };
    if u64::from_le_bytes(d[48..56].try_into().unwrap()) != POISON_MAGIC {
        // しるしのないもの (poison の前に返したもの、take_contiguous の続きの頭など) は見ない
        return;
    }
    if let Some(i) = (56..PGSIZE).find(|&i| d[i] != POISON_PAGE) {
        if POISON_REPORTS.fetch_add(1, Ordering::Relaxed) < 8 {
            let w = i & !7;
            let word = u64::from_le_bytes(d[w..w + 8].try_into().unwrap());
            let mut freed = [0usize; 6];
            for (k, f) in freed.iter_mut().enumerate() {
                *f = usize::from_le_bytes(d[8 * k..8 * k + 8].try_into().unwrap());
            }
            let n = (56..PGSIZE).filter(|&j| d[j] != POISON_PAGE).count();
            crate::println!("kalloc: write after free ({}): page {:#x} at +{} word {:#x} ({} bytes changed); freed by {:x?}; now by {:x?}", how, page as usize, i, word, n, freed, crate::heap::backtrace());
        }
    }
}

// ---- CPU ごとの 1 枚ずつのページ (Linux の per-cpu のリスト pcp) ----
// 1 枚ずつ取る・返すのは、まず自分の CPU の列で (列のロックはほかの CPU とまず重ならない)。列が空なら KMEM から
// PCP_BATCH 枚まとめて取り、いっぱいならまとめて返す。前は 1 枚ごとに KMEM を取り、4 つの CPU がファイルに書きたす
// (ブロックのキャッシュのページを取って、切りつめで返す) と、半分以上の回で KMEM に並んでいた
const PCP_MAX: usize = 64;
const PCP_BATCH: usize = 32;

struct Pcp {
    n: usize,
    pages: [u32; PCP_MAX],
}

#[repr(align(64))]
struct CpuPages(SpinLock<Pcp>, core::sync::atomic::AtomicUsize);

static PCP: [CpuPages; crate::smp::MAXCPU] = [const { CpuPages(SpinLock::new(Pcp { n: 0, pages: [0; PCP_MAX] }), core::sync::atomic::AtomicUsize::new(0)) }; crate::smp::MAXCPU];

/// CPU ごとの列のページをみな KMEM の HOT へ (足りないとき、続いたものを取るとき、page check の前)
// [lockless]
fn drain_pcp() {
    for c in &PCP {
        let mut p = c.0.lock();
        if p.n == 0 {
            continue;
        }
        let mut k = KMEM.lock();
        for j in 0..p.n {
            if k.nhot == HOT_MAX {
                k.drain(HOT_MAX / 2);
            }
            let n = k.nhot;
            k.hot[n] = p.pages[j];
            k.nhot += 1;
        }
        NFREE.store(k.nbuddy + k.nhot, Ordering::Relaxed);
        p.n = 0;
        c.1.store(0, Ordering::Relaxed);
    }
}

/// 仮想アドレス (KBASE 側) のページを返す
// [lockless]
pub fn free(page: *mut u8) {
    if POISON.load(Ordering::Relaxed) {
        poison_page(page);
        ring_note(page);
    }
    ref_slot(page).store(0, Ordering::Relaxed);
    let i = idx_of(page);
    // cgroup の memory controller に charge したページなら外す
    crate::memcg::freed(i);
    let c = &PCP[crate::smp::id()];
    let mut p = c.0.lock();
    if p.n == PCP_MAX {
        // いっぱい: 古いほう (列の頭) から PCP_BATCH 枚を KMEM の HOT へ
        let mut k = KMEM.lock();
        for j in 0..PCP_BATCH {
            if k.nhot == HOT_MAX {
                k.drain(HOT_MAX / 2);
            }
            let n = k.nhot;
            k.hot[n] = p.pages[j];
            k.nhot += 1;
        }
        NFREE.store(k.nbuddy + k.nhot, Ordering::Relaxed);
        drop(k);
        p.pages.copy_within(PCP_BATCH..PCP_MAX, 0);
        p.n -= PCP_BATCH;
    }
    let n = p.n;
    p.pages[n] = i as u32;
    p.n += 1;
    c.1.store(p.n, Ordering::Relaxed);
}

/// 0 埋めしたページを 1 枚。なければ None
// [lockless]
pub fn alloc() -> Option<*mut u8> {
    let page = alloc_dirty()?;
    zero_page(page);
    Some(page)
}

/// ページを 0 にする
// [lockless]
pub fn zero_page(page: *mut u8) {
    crate::arch::clear_page(page, PGSIZE)
}

/// 中身を 0 にしないページ (すぐに全部書きこむところ用: ディスクのブロックのキャッシュ、パイプの中身。
/// 前に使った人のデータが残っているので、書いていないところをユーザーに見せないこと)
// [lockless]
pub fn alloc_dirty() -> Option<*mut u8> {
    // わざと取れないことに (/proc/ai/ctl の fail ... page。fail.rs)
    if crate::debug::should_fail_alloc_page() {
        return None;
    }
    let i = match alloc_pcp() {
        Some(i) => i,
        // どこにもない: ほかの CPU の列にあるものも KMEM へもどしてから
        None => {
            drain_pcp();
            alloc_pcp()?
        }
    };
    let page = page_of(i);
    if POISON.load(Ordering::Relaxed) {
        poison_check(page, "alloc");
    }
    ref_slot(page).store(1, Ordering::Relaxed);
    Some(page)
}

/// 自分の CPU の列から 1 枚 (空なら KMEM から PCP_BATCH 枚まで足してから)。ページの番号
// [lockless]
fn alloc_pcp() -> Option<usize> {
    let c = &PCP[crate::smp::id()];
    let mut p = c.0.lock();
    if p.n == 0 {
        let mut k = KMEM.lock();
        while p.n < PCP_BATCH {
            let i = if k.nhot > 0 {
                k.nhot -= 1;
                k.hot[k.nhot] as usize
            } else {
                match k.take(0) {
                    Some(i) => i,
                    None => break,
                }
            };
            let n = p.n;
            p.pages[n] = i as u32;
            p.n += 1;
        }
        NFREE.store(k.nbuddy + k.nhot, Ordering::Relaxed);
        if p.n == 0 {
            return None;
        }
    }
    p.n -= 1;
    c.1.store(p.n, Ordering::Relaxed);
    Some(p.pages[p.n] as usize)
}

/// 参照の数がここまで来たページは、数えるのをやめて、二度と返さない (Linux の refcount_t の飽和: 1 周して 0 に見えれば、まだ
/// 写しているページを返してしまう。1 ページ漏れるだけのほうがよい)。上に残りの半分があるので、いっしょに足す人がいても 1 周しない
const REF_SAT: u32 = 1 << 31;

/// 共有する人が増える
pub fn get(page: *mut u8) {
    if ref_slot(page).fetch_add(1, Ordering::AcqRel) >= REF_SAT {
        ref_slot(page).store(REF_SAT + REF_SAT / 2, Ordering::Release);
    }
}

/// 共有をやめる。誰も使わなくなったら返す
// [lockless]
pub fn put(page: *mut u8) {
    if unref(page) {
        free(page);
    }
}

/// first (block のページ) からの続いた 512 ページの共有をやめる。みな誰も使わなくなったら、かたまりのまま返す (1 枚ずつの置き場を
/// 通ると、ロックも何度も取り、かたまりにもどるのもあとになる)
// [lockless]
pub fn put_block(first: *mut u8) {
    let page = |i: usize| unsafe { first.add(i * PGSIZE) };
    let mut gone = [false; BLOCK];
    let mut n = 0;
    for (i, g) in gone.iter_mut().enumerate() {
        *g = unref(page(i));
        n += *g as usize;
    }
    if n < BLOCK || POISON.load(Ordering::Relaxed) {
        // だれかがまだ使っているページだけ、のこす
        (0..BLOCK).filter(|&i| gone[i]).for_each(|i| free(page(i)));
        return;
    }
    let i = idx_of(first);
    REFS.get()[i..i + BLOCK].iter().for_each(|r| r.store(0, Ordering::Relaxed));
    crate::memcg::freed_run(i, BLOCK);
    let mut k = KMEM.lock();
    // lockless-ok: KMEM のロックの中で、空きのリストにつなぐだけ
    k.give(i, BLOCK_ORDER);
    NFREE.store(k.nbuddy + k.nhot, Ordering::Relaxed);
}

/// 大きなページ 1 枚のかたまり (2 MiB)
const BLOCK_ORDER: usize = 9;
const BLOCK: usize = 1 << BLOCK_ORDER;

/// page が、かたまりの頭になれるか
// [lockless]
pub fn block(page: *mut u8) -> bool {
    idx_of(page) % BLOCK == 0
}

/// 使っている人が 1 人へる。だれもいなくなったなら true (呼んだ人が返す)
// [lockless]
fn unref(page: *mut u8) -> bool {
    // 最後の 1 人なら返す (fetch_sub の前の値が 1 以下)
    let prev = ref_slot(page).fetch_sub(1, Ordering::AcqRel);
    if prev >= REF_SAT {
        // あふれかけたページ: 数はもう正しくないので、返さない
        ref_slot(page).store(REF_SAT + REF_SAT / 2, Ordering::Release);
        return false;
    }
    if prev == 0 && POISON.load(Ordering::Relaxed) {
        // 調べもの用: 数が 0 のページ (返したもの、ヒープのもの) をさらに放そうとした。返さずに知らせる
        ref_slot(page).fetch_add(1, Ordering::AcqRel);
        if POISON_REPORTS.fetch_add(1, Ordering::Relaxed) < 8 {
            crate::println!("kalloc: put of a page with no references: {:#x} by {:x?}; freed before by {:x?}", page as usize, crate::heap::backtrace(), ring_find(page));
        }
        return false;
    }
    prev <= 1
}

/// first からの続いた n ページを使う人が、1 人ずつ増える (大きなページの fork)
// [lockless]
pub fn get_run(first: *mut u8, n: usize) {
    let i = idx_of(first);
    for r in &REFS.get()[i..i + n] {
        if r.fetch_add(1, Ordering::AcqRel) >= REF_SAT {
            r.store(REF_SAT + REF_SAT / 2, Ordering::Release);
        }
    }
}

/// page を使うのをやめる。最後の 1 人だったら true で、page は呼んだ人だけのもの (返すのは、呼んだ人が: 返しかたのちがうページ表のため)
// [lockless]
pub fn last(page: *mut u8) -> bool {
    let r = ref_slot(page);
    let last = r.fetch_sub(1, Ordering::AcqRel) == 1;
    if last {
        r.store(1, Ordering::Relaxed);
    }
    last
}

/// 何人で使っているか
// [lockless]
pub fn refs(page: *mut u8) -> u32 {
    ref_slot(page).load(Ordering::Acquire)
}

/// 空きの水位 (ページ。Linux の mm/page_alloc.c の __setup_per_zone_wmarks): min を割ったら、ユーザーのページは、回収してからで
/// ないと取れない (vm::PageTable::alloc_page。のこりはカーネルのもの)。low を割ったら、high になるまで回収する (vm::balance)。
/// 前は RAM によらず 4 MiB と 16 MiB で、小さい機械では、とどかない 16 MiB のために、動いているプログラムのページまで、
/// システムコールのたびにみな捨てては読みなおしていた
static WMARK: [core::sync::atomic::AtomicUsize; 3] = [const { core::sync::atomic::AtomicUsize::new(0) }; 3];
/// 配るページの数 (はじめの空き。Linux の managed_pages)
static MANAGED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

// [lockless]
pub fn wmark_min() -> usize {
    WMARK[0].load(Ordering::Relaxed)
}

pub fn managed() -> usize {
    MANAGED.load(Ordering::Relaxed)
}

pub fn wmark_low() -> usize {
    WMARK[1].load(Ordering::Relaxed)
}

// [lockless]
pub fn wmark_high() -> usize {
    WMARK[2].load(Ordering::Relaxed)
}

/// min を決めて、low と high をそこから (vm.min_free_kbytes。/proc/sys は sysctl.rs)。間は min の 1/4 か、配るページの
/// 0.1 % (Linux の watermark_scale_factor の既定の 10) の大きいほう
pub fn set_wmark_min(min: usize) {
    let gap = (min / 4).max(MANAGED.load(Ordering::Relaxed) / 1000);
    for (i, w) in WMARK.iter().enumerate() {
        w.store(min + i * gap, Ordering::Relaxed);
    }
}

/// nfree の、CPU ごとの列を数えないもの (たっぷりあるかを安く見る)
// [lockless]
pub fn nfree_near() -> usize {
    NFREE.load(Ordering::Relaxed)
}

/// n ページを取っても、空きが high より十分に (その 3 倍) 上か: 急がないもの (大きなページ) のために
// [lockless]
pub fn plenty(n: usize) -> bool {
    nfree_near() >= wmark_high() + 4 * n
}

/// 空きが min を割っているか。CPU ごとの列は数えない (大きなロックなしのフォルトが 1 枚ごとに見る: 数を合わせに行かない)
// [lockless]
pub fn below_min() -> bool {
    NFREE.load(Ordering::Relaxed) < wmark_min()
}

/// 空いているページの数 (KMEM を変えたあとに書く: システムコールのたびに vm::balance が読むので、ロックを取らずに)
static NFREE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

// [lockless]
pub fn nfree() -> usize {
    NFREE.load(Ordering::Relaxed) + PCP.iter().map(|c| c.1.load(Ordering::Relaxed)).sum::<usize>()
}

/// 大きさ (2^k ページ) ごとの空いているかたまりの数 (HOT のものは入れない: Linux の per-cpu のものと同じ) と HOT の枚数
pub fn orders() -> ([usize; MAX_ORDER + 1], usize) {
    let k = KMEM.lock();
    (k.counts, k.nhot)
}

/// つづいて空いているページの、いちばん長い数 (take_run が取れる大きさ)。ロックを待たない: 落ちたときに (lastwords.rs)
pub fn longest_try() -> Option<usize> {
    let k = KMEM.try_lock()?;
    let big = 1 << MAX_ORDER;
    let (mut best, mut f) = (0, k.lists[MAX_ORDER]);
    while f != NONE {
        let i = f as usize;
        f = k.next_of(i);
        if i >= big && k.free_block(i - big, MAX_ORDER) {
            continue;
        }
        best = best.max((1..).find(|&m| !k.free_block(i + m * big, MAX_ORDER))?);
    }
    Some(if best > 0 { best << MAX_ORDER } else { k.counts.iter().rposition(|&n| n > 0).map_or(0, |o| 1 << o) })
}

/// page check (/proc/ai/ctl): 空きの決まりを確かめて kmsg に (page: check ok / FAILED)。リストのかたまりが境目に
/// そろい、範囲の中で、重ならず、まとめ残しがなく (buddy が同じ大きさで空いていない)、数があい、中のページの参照の
/// 数が 0。HOT のページも。ロックを持ったまま、空きのページをみな見る
pub fn check() {
    // CPU ごとの列のページも見るように、KMEM の HOT へもどしてから
    drain_pcp();
    let r = {
        let k = KMEM.lock();
        check_locked(&k)
    };
    match r {
        Ok(n) => crate::println!("page: check ok ({} free pages)", n),
        Err(e) => crate::println!("page: check FAILED: {}", e),
    }
}

fn check_locked(k: &Kmem) -> Result<usize, &'static str> {
    let mut pages = 0;
    let mut nheads = 0;
    for o in 0..=MAX_ORDER {
        let mut n = 0;
        let mut prev = NONE;
        let mut f = k.lists[o];
        while f != NONE {
            let i = f as usize;
            if i < k.lo || i + (1 << o) > k.hi {
                return Err("a free block is out of range");
            }
            if i & ((1 << o) - 1) != 0 {
                return Err("a free block is not aligned to its size");
            }
            if !k.is_head(i) || k.order_of(i) != o {
                return Err("a listed block has no head mark or a wrong order");
            }
            if k.prev_of(i) != prev {
                return Err("a list link back is wrong");
            }
            if (1..1 << o).any(|j| k.is_head(i + j)) {
                return Err("free blocks overlap");
            }
            if o < MAX_ORDER && k.free_block(i ^ (1 << o), o) {
                return Err("two free buddies are not merged");
            }
            if (0..1 << o).any(|j| REFS.get()[i + j].load(Ordering::Relaxed) != 0) {
                return Err("a free page is still referenced");
            }
            n += 1;
            if n > k.counts[o] {
                return Err("a list is longer than its count (a loop?)");
            }
            prev = f;
            f = k.next_of(i);
        }
        if n != k.counts[o] {
            return Err("a list count is wrong");
        }
        pages += n << o;
        nheads += n;
    }
    if pages != k.nbuddy {
        return Err("the free page count is wrong");
    }
    let words = unsafe { core::slice::from_raw_parts(k.heads, k.hi.div_ceil(64)) };
    if words.iter().map(|w| w.count_ones() as usize).sum::<usize>() != nheads {
        return Err("a head mark is not on any list");
    }
    for (h, &i) in k.hot[..k.nhot].iter().enumerate() {
        let i = i as usize;
        if i < k.lo || i >= k.hi || k.is_head(i) || REFS.get()[i].load(Ordering::Relaxed) != 0 {
            return Err("a hot page is out of range, listed, or referenced");
        }
        if k.hot[..h].contains(&(i as u32)) {
            return Err("a hot page is there twice");
        }
    }
    // HOT のページが、リストのかたまりの中にないか (頭だけでなく)
    for &i in &k.hot[..k.nhot] {
        let i = i as usize;
        for o in 1..=MAX_ORDER {
            let s = i & !((1 << o) - 1);
            if k.free_block(s, o) {
                return Err("a hot page is inside a free block");
            }
        }
    }
    Ok(pages + k.nhot)
}
