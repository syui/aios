// 切りつめと穴あけの前に、なくなるページを、写しているところ (すべてのアドレス空間) から、ゆずりながら外しておく (Linux の
// unmap_mapping_range と、invalidate_lock)。
//
// 前は、ファイルシステムが切るときに、大きなロックを持ったまま一息に外していた (vm::drop_file_pages)。写しの数 × ページの数だけかかる
// ので、同じファイルを何千回も写しておいて穴をあけるだけで、機械じゅうを何百 ms でも止められた。
//
// 外しているあいだに、もう見おわったところへページがもどらないように、同じファイルのその範囲に触った人 (vm::fault_page_awake) と、
// PTE を写す・動かす人 (fork、mremap: PageTable::settled) は、終わるまで眠って待つ。眠れない人 (ほかの人の表を見るもの) と、WAIT_NS
// 待っても終わらないときは、待たずに進んで again をつける: ファイルシステムが切るときに、もう 1 度みなを見る。だから、ここでの取り
// こぼしは遅くなるだけで、まちがいにはならない。

use crate::cell::Bkl;
use crate::vfs::InodeRef;
use crate::memlayout::PGSIZE;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

type Id = (usize, u64);

const WAIT_NS: u64 = 1_000_000_000;

struct Cut {
    serial: u64,
    id: Id,
    first: usize,
    last: usize,
    /// 切っている人 (自分のページに触っても、自分は待たない)
    owner: u32,
    since: u64,
    /// みな外した
    done: bool,
    /// そのあとに、もどったかもしれない
    again: bool,
    /// private に書いたページがあった (切りつめなら外すものだが、切りつめがしくじればのこすので、ここでは外さない)
    cows: bool,
}

static CUTS: Bkl<Vec<Cut>> = Bkl::new(Vec::new());
/// CUTS の数
static N: AtomicUsize = AtomicUsize::new(0);

/// いま外しているファイルがあるか。あれば、大きなロックなしのフォルトは、ファイルのページを写さない (アドレス空間を見る人は、その表を
/// 使っている人がいなくなるのを待つので、N を見たあとに写したものは、かならず見つかる)
// [lockless]
pub fn any() -> bool {
    N.load(Ordering::SeqCst) != 0
}

/// 切りおわるまで持つ
pub struct Cutting(u64);

impl Cutting {
    /// ino を len バイトに切りつめる前に。何も借りていないところで (眠る)
    pub fn truncate(ino: &InodeRef, len: usize) -> Option<Cutting> {
        if len as u64 >= ino.meta().size { None } else { Cutting::new(ino.id(), len.div_ceil(PGSIZE), usize::MAX) }
    }

    /// ino の [off, off + len) に穴をあける (fallocate の mode) 前に
    pub fn punch(ino: &InodeRef, mode: u32, off: usize, len: usize) -> Option<Cutting> {
        const PUNCH_HOLE: u32 = 0x02;
        const ZERO_RANGE: u32 = 0x10;
        if mode & (PUNCH_HOLE | ZERO_RANGE) == 0 { None } else { Cutting::new(ino.id(), off / PGSIZE, (off.saturating_add(len) / PGSIZE).checked_sub(1)?) }
    }

    fn new(id: Id, first: usize, last: usize) -> Option<Cutting> {
        if first > last || !crate::vm::mapped(id) || !crate::smp::holding() || crate::proc::noio_on() {
            return None;
        }
        let owner = crate::proc::try_current()?.pid;
        static SERIAL: Bkl<u64> = Bkl::new(0);
        *SERIAL.get() += 1;
        let c = Cutting(*SERIAL.get());
        N.fetch_add(1, Ordering::SeqCst);
        CUTS.get().push(Cut { serial: c.0, id, first, last, owner, since: crate::timer::uptime_ns(), done: false, again: false, cows: false });
        let mut cows = false;
        crate::proc::each_pagetable_way(|pt, from| pt.drop_file_some(id, first, last, from, &mut cows));
        crate::vm::forget_clean(id, first, last);
        if let Some(e) = CUTS.get().iter_mut().find(|e| e.serial == c.0) {
            (e.done, e.cows) = (true, cows);
        }
        Some(c)
    }
}

impl Drop for Cutting {
    fn drop(&mut self) {
        CUTS.get().retain(|e| e.serial != self.0);
        N.fetch_sub(1, Ordering::SeqCst);
        crate::proc::wakeup(chan());
    }
}

fn chan() -> usize {
    &raw const CUTS as usize
}

/// ファイルシステムが切るとき: id のページ [first, last] を、もうみな外してあるか。cows は、private に書いたものも外すか
pub fn done(id: Id, first: usize, last: usize, cows: bool) -> bool {
    any() && CUTS.get().iter().any(|e| e.id == id && e.done && !e.again && e.first <= first && last <= e.last && !(cows && e.cows))
}

/// PTE を置く・写す・動かす前に: hit (ファイルと範囲) に合うものを外しているなら、wait して (true)。眠れないなら (can が false)、印を
/// つけて進む
pub fn meet(can: bool, mut hit: impl FnMut(Id, usize, usize) -> bool) -> bool {
    let (me, now) = (crate::proc::try_current().map_or(0, |p| p.pid), crate::timer::uptime_ns());
    let mut stay = false;
    for e in CUTS.get().iter_mut().filter(|e| !e.again && hit(e.id, e.first, e.last)) {
        if can && e.owner != me && now < e.since + WAIT_NS {
            stay = true;
        } else {
            e.again = true;
        }
    }
    stay
}

/// だれかが切りおわるまで眠る (meet が true のとき。大きなロックを放さずに続けて呼ぶ)
pub fn wait() -> Result<(), i64> {
    crate::proc::sleep_killable_until(chan(), crate::timer::ticks() + crate::timer::HZ / 10 + 1).map(|_| ())
}
