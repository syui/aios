// 機械じゅうのアドレス空間と、それがどのファイルを写しているか (Linux の address_space の i_mmap のかわり)。
//
// ファイルを切る、書き出す、写しを数えるときは、そのファイルを写しているアドレス空間だけを見たい。前は、すべてのプロセスの、すべての領域を見て
// いた: 眠っているだけの 3000 プロセスが 100 こずつ領域を持っていると、だれかが写しているファイルの fsync も穴あけも切りつめも、1 回 5 ms、
// 大きなロックの中にいた。
//
// Linux は、写した領域をファイルごとの木に入れる (mmap、munmap、fork のたびに)。ここでは、アドレス空間ごとに 256 ビットの印 (写したファイルの
// 番号の hash で 2 ビット: Bloom filter) を、1 列に並べて持つ。ビットがなければ、写していない。あれば、写しているかもしれないので、その領域を見る。
// 印は、領域を置く前につける (大きなロックなしの mmap も)。munmap では消さず、見に行ってなかったときに、つけなおす (PageTable::files_again)。

use crate::cell::StoreMb;
use crate::cell::Bkl;
use crate::proc::{Mm, Shared};
use crate::vm::PageTable;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, UnsafeCell};
use core::sync::atomic::{AtomicU64, Ordering};

type Id = (usize, u64);

const EACH: usize = 64;

pub struct Marks([AtomicU64; 4]);

impl Marks {
    // [lockless]
    const fn new() -> Marks {
        Marks([const { AtomicU64::new(0) }; 4])
    }

    /// id の 2 つのビット (語の番号と、その中の印)。hash の、vm::mapped が見ないところから: 両方がいっしょに重ならないように
    // [lockless]
    fn bits(id: Id) -> [(usize, u64); 2] {
        let h = crate::vfs::ino_hash(crate::vfs::ino_key(id));
        [h >> 44 & 0xff, h >> 36 & 0xff].map(|b| ((b >> 6) as usize, 1 << (b & 63)))
    }

    // [lockless]
    fn has(&self, bits: &[(usize, u64); 2]) -> bool {
        bits.iter().all(|&(w, b)| self.0[w].load(Ordering::SeqCst) & b != 0)
    }

    // [lockless]
    fn set(&self, bits: &[(usize, u64); 2]) {
        bits.iter().for_each(|&(w, b)| {
            self.0[w].fetch_or(b, Ordering::SeqCst);
        });
    }

    fn copy(&self, from: &Marks) {
        self.0.iter().zip(&from.0).for_each(|(a, b)| a.store_mb(b.load(Ordering::SeqCst)));
    }
}

/// 64 こぶんの席 (いちど作れば、返さない。2.5 KiB)
struct Row {
    marks: [Marks; EACH],
    mm: [Cell<*const UnsafeCell<Mm>>; EACH],
    used: Cell<u64>,
}

struct Rows {
    all: Vec<&'static Row>,
    /// これより前の列に、空きはない
    low: usize,
}

static ROWS: Bkl<Rows> = Bkl::new(Rows { all: Vec::new(), low: 0 });

/// ページ表が持つ、自分の印。アドレス空間になれば (enlist)、席の印も同じに
pub struct Seat {
    own: Marks,
    at: Option<(usize, &'static Marks)>,
}

impl Seat {
    // [lockless]
    pub const fn new() -> Seat {
        Seat { own: Marks::new(), at: None }
    }

    /// ファイル id を写す (領域を置く前に)
    // [lockless]
    pub fn add(&self, id: Id) {
        let b = Marks::bits(id);
        if !self.own.has(&b) {
            if let Some((_, m)) = self.at {
                m.set(&b);
            }
            self.own.set(&b);
        }
    }

    /// ids だけにする (大きなロックなしで領域を変える人を止めて)
    pub fn only(&self, ids: impl Iterator<Item = Id>) {
        let new = Marks::new();
        ids.for_each(|id| new.set(&Marks::bits(id)));
        self.take(&new);
    }

    /// fork: 親の印をそのまま
    pub fn inherit(&self, parent: &Seat) {
        self.take(&parent.own);
    }

    fn take(&self, new: &Marks) {
        self.own.copy(new);
        if let Some((_, m)) = self.at {
            m.copy(new);
        }
    }

    pub fn may_map(&self, id: Id) -> bool {
        self.own.has(&Marks::bits(id))
    }

    /// 席を立つ (捨てる前に。このあとは、だれも見に来ない)
    pub fn leave(&mut self) {
        let Some((n, m)) = self.at.take() else { return };
        let rows = ROWS.get();
        rows.low = rows.low.min(n / EACH);
        let row = rows.all[n / EACH];
        m.copy(&Marks::new());
        row.mm[n % EACH].set(core::ptr::null());
        row.used.set(row.used.get() & !(1 << (n % EACH)));
    }
}

/// できたアドレス空間に席をわたす
pub fn enlist(mm: &Shared<Mm>) {
    let rows = ROWS.get();
    while rows.all.get(rows.low).is_some_and(|r| r.used.get() == u64::MAX) {
        rows.low += 1;
    }
    let r = rows.low;
    if r == rows.all.len() {
        rows.all.push(Box::leak(Box::new(Row { marks: [const { Marks::new() }; EACH], mm: [const { Cell::new(core::ptr::null()) }; EACH], used: Cell::new(0) })));
    }
    let row = rows.all[r];
    let i = row.used.get().trailing_ones() as usize;
    row.used.set(row.used.get() | 1 << i);
    row.mm[i].set(mm.as_ptr());
    let seat = &mut mm.get().pt.files;
    row.marks[i].copy(&seat.own);
    seat.at = Some((r * EACH + i, &row.marks[i]));
}

/// 席 from からあとの、はじめのアドレス空間 (id があれば、そのファイルを写しているかもしれないもの) と、その席の番号
pub fn next(from: usize, id: Option<Id>) -> Option<(usize, Shared<Mm>)> {
    let bits = id.map(Marks::bits);
    for (r, row) in ROWS.get().all.iter().enumerate().skip(from / EACH) {
        let mut used = row.used.get() & if r == from / EACH { u64::MAX << (from % EACH) } else { u64::MAX };
        while used != 0 {
            let i = used.trailing_zeros() as usize;
            if bits.as_ref().is_none_or(|b| row.marks[i].has(b)) {
                // SAFETY: 席にいるあいだは、生きている (Mm の Drop のはじめに立つ)
                return Some((r * EACH + i, unsafe { Shared::again(row.mm[i].get()) }));
            }
            used &= used - 1;
        }
    }
    None
}

/// ファイル id を写しているかもしれないアドレス空間ごとに f。f は表と、見はじめる番地 (はじめは 0) を受け、つづきがあればその番地を答える。
/// yields なら、あいだでゆずる: 見ているあいだにできたものは、見ないことがある (fork は cuts.rs で待つ)
pub fn each(id: Id, yields: bool, mut f: impl FnMut(&mut PageTable, usize) -> Option<usize>) {
    let mut from = 0;
    while let Some((n, mm)) = next(from, Some(id)) {
        from = n + 1;
        let mut va = Some(0);
        while let Some(at) = va {
            va = f(&mut mm.get().pt, at);
            if yields {
                crate::proc::give_way();
            }
        }
        // 見ているあいだに終わったプロセスのもの: ここで捨てる
        if yields && mm.private() {
            mm.get().pt.release_slowly();
        }
    }
}
