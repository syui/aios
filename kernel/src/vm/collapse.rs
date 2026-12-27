// 小さいページでうまった窓を、あとから大きなページ (huge.rs) に: Linux の khugepaged。
//
// はじめて触ったときに大きく置けなかったもの (brk でのびたヒープ、うしろから触ったもの、そのとき続いた空きがなかったもの) と、fork や
// mprotect で小さくもどしたものを、うしろで見てまわって、まとめなおす。
//   - まとめるのは、512 ページがみなあって、どれもこのアドレス空間だけのものの窓だけ。だから、メモリはふえない (Linux の既定は、1 ページしか
//     ない窓も 2 MiB にする: max_ptes_none が 511)
//   - 中身がもう続いた 512 ページ (小さくもどしただけのもの) なら、写さずに、2 段目の項目をかえるだけ (fork した子が終わったあとなど)
//   - ばらばらなら、続いた 512 ページに写す。大きなロックを放して写すので、そのあいだはどのページも読むだけにして、参照を 1 つずつ持つ:
//     書いた人は自分の新しいページに写して (コピーオンライト) 進むので、待たない。写しおわってから、1 つでも変わっていれば、やめる
// MADV_COLLAPSE (collapse_now) は、同じことを、いますぐ、呼んだ人が。穴とスワップへ出したページ、fork で分けているページは、先に自分のものにする
// 1 秒に、見るのは LOOK 窓、写すのは COPIES 窓まで。ひとまわりして、まとめるものがなければ、10 秒休む (Linux の scan_sleep_millisecs)
use super::huge::*;
use super::*;
use core::sync::atomic::{AtomicU32, AtomicU64 as A64};

const LOOK: usize = 64;
const COPIES: usize = 8;

/// まとめた数、ひとまわりした数 (khugepaged/pages_collapsed と full_scans)
static DONE: A64 = A64::new(0);
static ROUNDS: A64 = A64::new(0);
static THREAD: AtomicU32 = AtomicU32::new(0);

/// (まとめた数、ひとまわりした数)
pub fn counts() -> (u64, u64) {
    (DONE.load(Ordering::Relaxed), ROUNDS.load(Ordering::Relaxed))
}

/// 大きなページを使うかを決めて (transparent_hugepage=always / madvise / never。言われなければ、RAM が 512 MiB より小さいと使わない: Linux の
/// hugepage_init)、見てまわるスレッドを作る (init のあと)
pub fn start() {
    match crate::dtb::arg("transparent_hugepage") {
        Some("always") => MODE.store(2, Ordering::Relaxed),
        Some("madvise") => MODE.store(1, Ordering::Relaxed),
        Some("never") => MODE.store(0, Ordering::Relaxed),
        // (カーネルが取っておくぶんで、すこし小さく見えるので)
        _ if crate::memlayout::ram_size() < 500 << 20 => MODE.store(0, Ordering::Relaxed),
        _ => {}
    }
    match crate::proc::kthread(b"khugepaged", main) {
        Some(pid) => THREAD.store(pid, Ordering::Relaxed),
        None => println!("vm: no khugepaged thread (small pages stay small)"),
    }
}

/// すぐ見てまわってもらう (MADV_HUGEPAGE: Linux の khugepaged_enter_vma)
pub fn kick() {
    crate::proc::wakeup(chan());
}

fn chan() -> usize {
    &raw const THREAD as usize
}

/// 写しているとちゅうの窓
struct Moving {
    /// アドレス空間 (Mm::id) と、窓のはじめ
    mm: u64,
    base: usize,
    /// 行き先の続いた 512 ページ
    to: *mut u8,
    /// 読むだけにした項目 (参照を 1 つずつ持っている)
    ptes: Vec<u64>,
    /// MADV_COLLAPSE から: 使われたしるしも、enabled も見ない
    asked: bool,
}

impl Drop for Moving {
    fn drop(&mut self) {
        self.ptes.iter().for_each(|&e| kalloc::put(page_of(e)));
        if !self.to.is_null() {
            free_run(self.to);
        }
    }
}

enum Seen {
    /// まとめるものではない
    No,
    /// 続いた空きがない
    NoMem,
    /// もう続いているので、すぐまとめた
    Joined,
    Copy(Moving),
}

extern "C" fn main() -> ! {
    // 次に見るところ (mappers の席、番地) と、このひとまわりでまとめた数
    let (mut at, mut found) = ((0, 0), 0);
    loop {
        let (mut look, mut copies, mut round) = (LOOK, COPIES, false);
        while look > 0 && copies > 0 && !round && MODE.load(Ordering::Relaxed) != 0 {
            let Some((seat, mm)) = crate::mappers::next(at.0, None) else {
                (at, round) = ((0, 0), true);
                break;
            };
            if seat != at.0 {
                at = (seat, 0);
            }
            let (id, pt) = (mm.get().id, &mut mm.get().pt);
            let seen = pt.gather(id, &mut at.1, &mut look);
            // 終わったプロセスのものを、ここで持ちつづけない
            drop(mm);
            match seen {
                None if look > 0 => at = (seat + 1, 0),
                None | Some(Seen::No | Seen::NoMem) => {}
                Some(Seen::Joined) => found += 1,
                Some(Seen::Copy(m)) => {
                    copies -= 1;
                    found += copy(m, seat) as usize;
                }
            }
            crate::proc::give_way();
        }
        let rest = match round {
            true => {
                ROUNDS.fetch_add(1, Ordering::Relaxed);
                if core::mem::take(&mut found) > 0 { 1 } else { 10 }
            }
            false => 1,
        };
        let now = crate::timer::uptime_ns();
        crate::proc::sleep_nointr_until_ns(chan(), now + rest * 1_000_000_000);
        if rest > 1 && crate::timer::uptime_ns() < now + rest * 1_000_000_000 {
            // 起こされた: はじめから
            at = (0, 0);
        }
    }
}

/// 書けるページのある項目か
fn has_own(e: u64) -> bool {
    e & PTE_VALID != 0 && writable(e)
}

/// 写して、そのあいだに何も変わっていなければ、置きかえる
fn copy(m: Moving, seat: usize) -> bool {
    m.fill();
    let Some((_, mm)) = crate::mappers::next(seat, None).filter(|(s, mm)| *s == seat && mm.get().id == m.mm) else { return false };
    mm.get().pt.replace(m)
}

impl Moving {
    /// 大きなロックを放して写す
    fn fill(&self) {
        const PART: usize = 64;
        for i in (0..PAGES).step_by(PART) {
            let (from, to) = (&self.ptes[i..i + PART], unsafe { self.to.add(i * PGSIZE) });
            crate::smp::unlocked(|| {
                for (k, &e) in from.iter().enumerate() {
                    // SAFETY: from のページは参照を持っていて、だれも書かない (読むだけにして、2 人が持っているので、書く人は写す)。
                    // to はまだ自分だけのもの
                    unsafe { core::ptr::copy_nonoverlapping(page_of(e), to.add(k * PGSIZE), PGSIZE) };
                }
            });
            crate::proc::give_way();
        }
    }
}

impl PageTable {
    /// *at からあとの、つぎの窓を 1 つ見て、まとめられるならまとめる。もうないか、look がつきたら None
    fn gather(&mut self, mm: u64, at: &mut usize, look: &mut usize) -> Option<Seen> {
        if self.alone_by().is_some() || self.pages() < PAGES {
            return None;
        }
        // 大きなロックの外で、領域や表を変えている人 (fast_map、fast_unmap) を止めて
        let _h = self.hold();
        self.next_window(at, look).map(|base| self.collapse(mm, base, false))
    }

    /// MADV_COLLAPSE: [start, end) の中の窓を、いますぐ大きなページに (Linux の madvise_collapse)。領域のないところがあれば true。大きく
    /// できない領域と、まだ何も触っていない窓は EINVAL、続いた空きがなければ ENOMEM、ほかにも使っている人のいるページがあれば EAGAIN
    pub fn collapse_now(&mut self, start: usize, end: usize) -> Result<bool, i64> {
        const EINTR: i64 = 4;
        const EINVAL: i64 = 22;
        let gap = self.check_areas(start, end, |v| if self.huge_could(v) { Ok(()) } else { Err(-EINVAL) })?;
        let areas: Vec<(usize, usize)> = {
            let _h = self.hold();
            self.vmas_in(start, end).map(|(&s, v)| (s.max(start).next_multiple_of(HUGE), v.end.min(end) & !(HUGE - 1))).collect()
        };
        let mut all = Ok(gap);
        for base in areas.into_iter().flat_map(|(s, e)| (s..e).step_by(HUGE)) {
            if crate::proc::current().killed {
                return Err(-EINTR);
            }
            if let Err(e) = self.collapse_one(base) {
                all = Err(e);
            }
            crate::proc::give_way();
        }
        all
    }

    /// base の窓のページを、みな自分だけのものに (穴と、スワップへ出したものと、fork で分けているものも)
    fn own_window(&mut self, base: usize) -> Result<(), i64> {
        const EAGAIN: i64 = 11;
        const ENOMEM: i64 = 12;
        let mut va = base;
        for _ in 0..2 * PAGES {
            {
                let _h = self.hold();
                while va < base + HUGE && has_own(self.entry(va)) {
                    va += PGSIZE;
                }
            }
            if va == base + HUGE {
                return Ok(());
            }
            self.fault(va, true, false).map_err(|_| -ENOMEM)?;
            crate::proc::copied_page();
        }
        Err(-EAGAIN)
    }

    /// base の窓を、いますぐ大きなページに
    fn collapse_one(&mut self, base: usize) -> Result<(), i64> {
        const EAGAIN: i64 = 11;
        const ENOMEM: i64 = 12;
        const EINVAL: i64 = 22;
        // そのあいだに書いた人がいれば、もう 1 度。スワップへ書いているとちゅうのページは、書き終わるのを待って
        let (mut tries, mut waits) = (0, 0);
        while tries < 3 && waits < 50 && !crate::proc::current().killed {
            self.settled()?;
            {
                let _h = self.hold();
                if self.huge_slot(base).is_some() {
                    return Ok(());
                }
                if self.walk(base, false).is_none() {
                    return Err(-EINVAL);
                }
            }
            self.own_window(base)?;
            self.settled()?;
            let seen = {
                let _h = self.hold();
                self.collapse(0, base, true)
            };
            match seen {
                Seen::No if swap::wait_out() => {
                    waits += 1;
                    continue;
                }
                Seen::No => {}
                Seen::NoMem => return Err(-ENOMEM),
                Seen::Joined => return Ok(()),
                Seen::Copy(m) => {
                    m.fill();
                    self.settled()?;
                    if self.replace(m) {
                        return Ok(());
                    }
                }
            }
            tries += 1;
        }
        Err(-EAGAIN)
    }

    /// *at からあとの、小さいページの表のある、大きくしてよい領域の窓。見た表ごとに look をへらし、0 になったら None
    fn next_window(&self, at: &mut usize, look: &mut usize) -> Option<usize> {
        for (i, (&s, v)) in self.vmas_in(*at, MAXVA).enumerate() {
            // 領域がたくさんあるものは、すこしずつ
            if i % 256 == 255 {
                *look -= 1;
                if *look == 0 {
                    *at = s;
                    return None;
                }
            }
            if !self.huge_may(v) {
                continue;
            }
            let mut va = s.next_multiple_of(HUGE).max(*at);
            let end = v.end & !(HUGE - 1);
            while *look > 0 && self.next_table(&mut va, end).is_some() {
                *look -= 1;
                *at = va + HUGE;
                if self.huge_slot(va).is_none() {
                    return Some(va);
                }
                va += HUGE;
            }
            if *look == 0 {
                return None;
            }
        }
        None
    }

    /// base の窓の表が、まとめてよいもの (512 ページがみなあり、この表だけのもので、半分は使われている) なら、その表と、もう続いて
    /// いるか。asked (MADV_COLLAPSE) なら、使われていなくても
    fn full(&self, base: usize, refs: u32, asked: bool) -> Option<(*mut u64, bool)> {
        let (s, v) = self.find(base)?;
        if s > base || v.end - base < HUGE || !(if asked { self.huge_could(v) } else { self.huge_may(v) }) || self.huge_slot(base).is_some() {
            return None;
        }
        let t = self.walk(base, false)?;
        let first = unsafe { *t };
        let (mut young, mut joined) = (0, pte_pa(first) as usize % HUGE == 0);
        for i in 0..PAGES {
            // SAFETY: t は、この窓の L3 の表
            let e = unsafe { *t.add(i) };
            if e & PTE_VALID == 0 || e & (PTE_KIND | PTE_DEVICE) != 0 || kalloc::refs(page_of(e)) != refs || pins(page_of(e)) != 0 {
                return None;
            }
            young += (e & PTE_AF != 0) as usize;
            joined &= pte_pa(e) == pte_pa(first) + (i * PGSIZE) as u64;
        }
        (asked || young >= PAGES / 2).then_some((t, joined))
    }

    /// base の窓を、まとめられるならまとめる (gather が、触る人を止めている)。写さないといけないなら、読むだけにして、写すものを答える
    fn collapse(&mut self, mm: u64, base: usize, asked: bool) -> Seen {
        let Some((t, joined)) = self.full(base, 1, asked) else { return Seen::No };
        let mut m = Moving { mm, base, to: core::ptr::null_mut(), ptes: Vec::new(), asked };
        if !joined {
            // SAFETY: full が見た表
            let owner = crate::memcg::owner(page_of(unsafe { *t }));
            if m.ptes.try_reserve_exact(PAGES).is_err() {
                return Seen::NoMem;
            }
            let Some(to) = alloc_run(Some(owner)) else { return Seen::NoMem };
            m.to = to;
        }
        if joined {
            // SAFETY: t は、この窓の L3 の表 (mutating のあいだ、ほかはだれも変えない)
            let head = page_of(unsafe { *t });
            self.join(base, t, head);
            return Seen::Joined;
        }
        for i in 0..PAGES {
            // SAFETY: 上と同じ
            unsafe {
                // 参照を足してから: 2 人で持っているものだけが、書けなくなる (remake_pte)
                kalloc::get(page_of(*t.add(i)));
                let e = remake_pte(*t.add(i), PROT_RW, false);
                *t.add(i) = e;
                m.ptes.push(e);
            }
        }
        fence(Ordering::SeqCst);
        flush_all_in(self.root_pa());
        // このページを、古い項目で書いている人 (大きなロックなしの copy_out) がいなくなってから
        self.quiesce();
        Seen::Copy(m)
    }

    /// 写しおわった m が、写しはじめたときのままなら、大きなページに置きかえる
    fn replace(&mut self, mut m: Moving) -> bool {
        if self.alone_by().is_some() || !m.asked && MODE.load(Ordering::Relaxed) == 0 {
            return false;
        }
        let _m = self.mutating();
        // SAFETY: full が見た、この窓の L3 の表。CPU が立てるアクセスフラグだけは、ちがってもよい
        let same = |t: *mut u64| m.ptes.iter().enumerate().all(|(i, &e)| (unsafe { *t.add(i) } ^ e) & !PTE_AF == 0);
        let Some((t, _)) = self.full(m.base, 2, m.asked).filter(|&(t, _)| same(t)) else { return false };
        self.join(m.base, t, m.to);
        // 行き先は、もう表のもの。もとのページは、表が持っていたぶんも手放す
        m.to = core::ptr::null_mut();
        m.ptes.iter().for_each(|&e| kalloc::put(page_of(e)));
        true
    }

    /// base の窓の表 t を影にして、head からの続いた 512 ページを、大きなページで写す (mutating のあいだに)。外す → みなの TLB を消す →
    /// 置く、の順 (split_huge と同じわけ)
    fn join(&self, base: usize, t: *mut u64, head: *mut u8) {
        let Some(slot) = self.walk_to(base, 2, false) else { return };
        // SAFETY: slot と t は、この表の項目 (mutating のあいだ、ほかはだれも変えない)
        unsafe { *slot = 0 };
        fence(Ordering::SeqCst);
        flush_all_in(self.root_pa());
        shadow_fill(t, head, false);
        crate::arch::smp_wmb();
        unsafe { *slot = huge_pte(*t) };
        pte_new();
        joined(t);
        DONE.fetch_add(1, Ordering::Relaxed);
        crate::memcg::vm_event(crate::memcg::owner(head), crate::memcg::V_THP_COLLAPSE, 1);
    }
}
