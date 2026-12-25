// メモリの約束 (Linux の mm/util.c の __vm_enough_memory と vm_committed_as): ページは触れたときに作るので、mmap のときには、あとで
// 要るかもしれないページの数だけを数えておく。私有で書ける写し (Vma::acct: Linux の VM_ACCOUNT)、共有の無名の写し (tmpfs::Pages::paid。最後の
// 写しが消えるまで、はじめの大きさ)、tmpfs のページの合計が /proc/meminfo の Committed_AS
//
//   /proc/sys/vm/overcommit_memory   0 (既定) 1 度に RAM とスワップの合計をこえるものだけ断る
//                                    1 断らない   2 CommitLimit をこえるものを断る (MAP_NORESERVE も数える)
//   /proc/sys/vm/overcommit_ratio、overcommit_kbytes   CommitLimit = RAM の ratio % (か kbytes) + スワップ。書いたほうが効き、
//                                    もう片方は 0 になる
//
// 数を変えるのは vm.rs の領域を作る・外す・伸ばす・prot を変えるところと、fork。はじめのスタックの 8 MiB は数えない (Linux は伸びた
// 分だけ数え、aios は先に 8 MiB の領域を置く)。まだ: admin_reserve_kbytes と user_reserve_kbytes のつまみ (既定の値で動く)、
// SysV の共有メモリを作ったときの大きさで数えること (触れたページだけ数える)
// test/overcommit.c
use crate::arch::MAXCPU;
use crate::memlayout::{PGSIZE, ram_size};
use core::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

pub static MODE: AtomicUsize = AtomicUsize::new(0);
pub static RATIO: AtomicUsize = AtomicUsize::new(50);
pub static KBYTES: AtomicUsize = AtomicUsize::new(0);

/// 数えたページを CPU ごとに (大きなロックなしの mmap と munmap も変えるので、同じ行をとりあわないように。1 つの CPU の分は負にもなる)
#[repr(align(64))]
struct Count(AtomicIsize);
static PAGES: [Count; MAXCPU] = [const { Count(AtomicIsize::new(0)) }; MAXCPU];

/// n ページふえた (負なら、へった)
// [lockless]
pub fn add(n: isize) {
    if n != 0 {
        PAGES[crate::smp::id()].0.fetch_add(n, Ordering::Relaxed);
    }
}

/// 共有の無名の写しの約束 (Linux の shmem_acct_size)。中身のファイル (tmpfs::shared_anon) が持ち、最後の写しが外れたら返す
pub struct Shared(usize);

impl Shared {
    pub fn new(pages: usize) -> Self {
        add(pages as isize);
        Shared(pages)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        add(-(self.0 as isize));
    }
}

/// 約束したページの数 (Committed_AS)
pub fn committed() -> usize {
    PAGES.iter().map(|c| c.0.load(Ordering::Relaxed)).sum::<isize>().max(0) as usize + crate::tmpfs::shmem_pages()
}

/// CommitLimit (ページの数。Linux の vm_commit_limit)
pub fn limit() -> usize {
    let base = match KBYTES.load(Ordering::Relaxed) {
        0 => ram_size() / PGSIZE * RATIO.load(Ordering::Relaxed) / 100,
        k => k / (PGSIZE / 1024),
    };
    base + crate::vm::swap_totals().0
}

/// MAP_NORESERVE を聞くか (2 では聞かずに数える)
// [lockless]
pub fn noreserve() -> bool {
    MODE.load(Ordering::Relaxed) != 2
}

/// 大きなロックなしの mmap で、見なくてもよいとわかるもの (だめなら、ふつうの道でくわしく)
// [lockless]
pub fn surely(pages: usize) -> bool {
    match MODE.load(Ordering::Relaxed) {
        0 => pages <= ram_size() / PGSIZE,
        m => m == 1,
    }
}

/// あと pages ページ約束してよいか。mine は、そのプロセスの領域の合計 (ページ。2 のときだけ聞く)
pub fn enough(pages: usize, mine: impl FnOnce() -> usize) -> bool {
    match MODE.load(Ordering::Relaxed) {
        0 => pages <= ram_size() / PGSIZE + crate::vm::swap_totals().0,
        1 => true,
        _ => {
            // Linux の既定: 起きたときの空きの 1/32 まで (root のための 8 MiB と、ほかを片づけるための 128 MiB)
            let reserve = |max: usize| (ram_size() / 32).min(max) / PGSIZE;
            let root = if crate::proc::current().cred.capable(crate::cred::CAP_SYS_ADMIN) { 0 } else { reserve(8 << 20) };
            committed() + pages + root + reserve(128 << 20).min(mine() / 32) < limit()
        }
    }
}
