// カーネルの仮想アドレスの、あとから写して外せる窓 (Linux の vmap と ioremap_wc。NVIDIA のドライバだけが使う)。4 KiB ずつ、
// ならんでいない RAM のページも、装置のメモリも、キャッシュのしかたを選んで写す。map_device (2 MiB ずつ、外さない、
// キャッシュしない) とはべつの場所
//
// 外したところの TLB は、ほかの CPU に残っているかもしれない。番地は先へ先へと渡し、外したところがたまったとき (full) か窓を
// 使いきったときに、全部の CPU をまわって消してから (flush)、外したところをまた使う
use super::memlayout::{PGSIZE, VMAP_VA, p2v, v2p};
use crate::spinlock::SpinLock;
use alloc::vec::Vec;

/// 窓の大きさ (GiB)。装置の窓 (DEV_PDS) の先、カーネルのスタックの手前に
const WINDOW: usize = 4;
const GIB: usize = 1 << 30;
const FIRST: usize = 16;
const BASE: usize = VMAP_VA + FIRST * GIB;
const PAGES: usize = WINDOW * GIB / PGSIZE;
/// 外したところが、これだけのページかこれだけの数になったら、まわって消す (窓の表と stale がふえつづけないように)
const STALE_PAGES: usize = (64 << 20) / PGSIZE;
const STALE_RANGES: usize = 1024;

/// キャッシュのしかた (PAT の番号は cpu.rs が置いた並び)
#[derive(Clone, Copy, PartialEq)]
pub enum Cache {
    Back,
    Combine,
    Off,
}

/// P | RW | A | D | G | NX に、Back は 0 番 (WB)、Combine は 4 番 (WC: 4 KiB の項目の PAT はビット 7)、Off は 3 番 (UC)
fn attr(c: Cache) -> u64 {
    1 << 63
        | 0x163
        | match c {
            Cache::Back => 0,
            Cache::Combine => super::paging::PTE_COMBINE,
            Cache::Off => super::paging::PTE_UNCACHED,
        }
}

struct Window {
    /// PD (1 GiB ずつ)。0 はまだ
    pds: [usize; WINDOW],
    /// ここから先はまだ渡していない (ページの番号)
    next: usize,
    /// 使ってよい、外したところ (はじめ, 数)
    free: Vec<(usize, usize)>,
    /// 外したが、ほかの CPU の TLB にあるかもしれないところ
    stale: Vec<(usize, usize)>,
    stale_pages: usize,
}

static WIN: SpinLock<Window> = SpinLock::new(Window { pds: [0; WINDOW], next: 0, free: Vec::new(), stale: Vec::new(), stale_pages: 0 });

impl Window {
    fn retire(&mut self, at: usize, n: usize) {
        self.stale.push((at, n));
        self.stale_pages += n;
    }

    fn take(&mut self, n: usize) -> Option<usize> {
        if let Some(i) = self.free.iter().position(|r| r.1 >= n) {
            let (at, len) = self.free[i];
            if len == n {
                self.free.swap_remove(i);
            } else {
                self.free[i] = (at + n, len - n);
            }
            return Some(at);
        }
        (self.next + n <= PAGES).then(|| {
            self.next += n;
            self.next - n
        })
    }

    /// i 番目のページの項目。表がなければ足す (足した表は返さない)
    fn entry(&mut self, i: usize) -> Option<*mut u64> {
        let new = || crate::kalloc::alloc().map(|p| p as usize);
        let (g, d, t) = (i >> 18, i >> 9 & 511, i & 511);
        if self.pds[g] == 0 {
            self.pds[g] = new()?;
            super::memlayout::set_vmap_slot(FIRST + g, self.pds[g]);
        }
        let pd = self.pds[g] as *mut u64;
        // SAFETY: 窓のロックの中で、表は kalloc のページ
        unsafe {
            if *pd.add(d) == 0 {
                *pd.add(d) = v2p(new()?) as u64 | 3;
            }
            Some((p2v((*pd.add(d) & super::paging::PTE_ADDR) as usize) as *mut u64).add(t))
        }
    }
}

/// n ページを、つづいた番地に写す (i 番目の物理の番地は pa(i))。窓がなくなっていれば、flush のあとにもう 1 度
pub fn map(n: usize, c: Cache, pa: impl Fn(usize) -> usize) -> Option<usize> {
    if n == 0 || n > PAGES {
        return None;
    }
    let mut w = WIN.lock();
    let at = w.take(n)?;
    for i in 0..n {
        let Some(e) = w.entry(at + i) else {
            clear(&mut w, at, i);
            w.retire(at, n);
            return None;
        };
        // SAFETY: 窓の中の、だれも使っていない項目。なかったものを書くので TLB は消さなくてよい
        unsafe { e.write_volatile(pa(i) as u64 & super::paging::PTE_ADDR | attr(c)) };
    }
    Some(BASE + at * PGSIZE)
}

fn clear(w: &mut Window, at: usize, n: usize) {
    for i in at..at + n {
        if let Some(e) = w.entry(i) {
            unsafe { e.write_volatile(0) };
            super::paging::flush_va_local(BASE + i * PGSIZE);
        }
    }
}

/// map の答えのところを外す (n は同じ数)
pub fn unmap(va: usize, n: usize) {
    let at = (va - BASE) / PGSIZE;
    let mut w = WIN.lock();
    clear(&mut w, at, n);
    w.retire(at, n);
}

/// 外したところが、まわって消すほどたまったか
pub fn full() -> bool {
    let w = WIN.lock();
    w.stale_pages >= STALE_PAGES || w.stale.len() >= STALE_RANGES
}

/// 外したところを、また使えるようにする。each は、渡したものを CPU ごとに 1 度、その CPU の上で呼ぶ (眠ってよいところで)
pub fn flush(each: impl FnOnce(fn())) {
    let mut w = WIN.lock();
    let mut old = core::mem::take(&mut w.stale);
    w.stale_pages = 0;
    drop(w);
    if old.is_empty() {
        return;
    }
    each(super::paging::flush_kernel);
    let mut w = WIN.lock();
    old.append(&mut w.free);
    // となりどうしはつなぐ
    crate::sort::heap(&mut old);
    for (at, n) in old {
        match w.free.last_mut() {
            Some(l) if l.0 + l.1 == at => l.1 += n,
            _ => w.free.push((at, n)),
        }
    }
}

/// 写しているところの物理の番地 (たしかめるため)
pub fn lookup(va: usize) -> Option<(usize, u64)> {
    let i = va.checked_sub(BASE).map(|o| o / PGSIZE).filter(|&i| i < PAGES)?;
    let mut w = WIN.lock();
    let e = unsafe { w.entry(i)?.read_volatile() };
    (e & 1 != 0).then(|| ((e & super::paging::PTE_ADDR) as usize + va % PGSIZE, e & !super::paging::PTE_ADDR))
}

/// 窓のページの数と、まだ渡していない数 (たしかめるため)
pub fn room() -> (usize, usize) {
    (PAGES, PAGES - WIN.lock().next)
}
