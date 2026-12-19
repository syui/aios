// KPTI (Linux の arch/x86/mm/pti.c。Meltdown): ユーザーで走っているあいだ、カーネルを写さない。Meltdown に当たる CPU は、ページ表に
// あるカーネルのページを、許しのないユーザーからも投機で読める
//
// Linux はプロセスごとに表の根を 2 つ持つが、aios のカーネルはユーザーのページをいつも物理メモリの写しのほうで触るので、
// カーネルの表は 1 つでよい:
//   カーネルの表  みなに 1 つ。上の半分 (boot.rs のもの) だけで、ユーザーは何も写さない (SMEP と SMAP のない CPU でも、カーネルが
//                 ユーザーのページを走らせたり触ったりしない)
//   ユーザーの表  プロセスごと (vm.rs の PageTable)。上の半分は、例外とシステムコールの入口と出口が使うところ (trap.rs の shared)
//                 だけで、ほかは何もない
// 入口と出口が CR3 を書きかえる (trap.rs)。入口のスタックから、プロセスのスタックへ写すのも、そこ
//
// TLB: PCID があれば、カーネルは 0 番、ユーザーは 1 番で、入るたびには消さない。ユーザーのページはユーザーの番号にしか入らないので、
// 消す頼みは印だけにして、つぎにユーザーへ戻るときにみな消す (INVPCID があれば、1 ページずつその場で)。アドレス空間をかえたときも。
// PCID がなければ、CR3 を書くたびにみな消える。G (どの番号からも見える印) は、CR4.PGE を落として、なかったことにする
use super::memlayout::{PGSIZE, p2v, v2p};
use super::paging::{PTE_ADDR, PTE_VALID, ROOT_ENTRIES};
use super::trap::cr3s;
use super::{cpu_id, cpuid, has_leaf};
use crate::cell::Early;
use core::arch::asm;
use core::sync::atomic::Ordering::Relaxed;

const CR4_PGE: u64 = 1 << 7;
const CR4_PCIDE: u64 = 1 << 17;
/// CR3 のこのビットを立てて書くと、その番号の TLB を消さない
const NOFLUSH: u64 = 1 << 63;
/// ユーザーの番号
const USER: u64 = 1;

/// KPTI で走っているか
static ON: Early<bool> = Early::new(false);
static PCID: Early<bool> = Early::new(false);
static INVPCID: Early<bool> = Early::new(false);
/// カーネルの表の根と、ユーザーの表の根のもと (下の半分は空。どちらも物理)
static KERNEL: Early<usize> = Early::new(0);
static EMPTY: Early<usize> = Early::new(0);

// [lockless]
pub fn on() -> bool {
    ON.val()
}

/// 新しいプロセスの表の根のもと (物理)
pub fn empty() -> usize {
    EMPTY.val()
}

/// 表をつくって、使うことにする。起動のときに 1 度 (kalloc のあと、ほかの CPU とプロセスの前)
pub fn init() {
    let page = || crate::kalloc::alloc().expect("pti: no memory") as *mut u64;
    let (kernel, user) = (page(), page());
    super::paging::kernel_half(kernel);
    for (n, (va, len, write)) in super::trap::shared().into_iter().enumerate() {
        for va in (va..va + len).step_by(PGSIZE) {
            // P | A、書けるなら RW と D、コード (1 つめ) のほかは NX。ユーザーからは見えない (U は落とす)
            let bits = if write { 0x63 } else { 0x21 } | if n != 0 { 1 << 63 } else { 0 };
            let mut t = user;
            for level in 0..3 {
                let e = unsafe { &mut *t.add(va >> (39 - 9 * level) & 511) };
                if *e & PTE_VALID == 0 {
                    *e = v2p(page() as usize) as u64 | 3;
                }
                t = p2v((*e & PTE_ADDR) as usize) as *mut u64;
            }
            unsafe { *t.add(va >> 12 & 511) = v2p(va) as u64 | bits };
        }
    }
    KERNEL.set(v2p(kernel as usize));
    EMPTY.set(v2p(user as usize));
    let pcid = cpuid(1, 0)[2] & 1 << 17 != 0 && !super::cpuvuln::word("nopcid");
    PCID.set(pcid);
    INVPCID.set(pcid && has_leaf(7) && cpuid(7, 0)[1] & 1 << 10 != 0);
    ON.set(true);
}

/// 呼んだ CPU を、カーネルの表に (CPU ごとに。まだユーザーを走らせていない)
pub fn init_cpu() {
    if !on() {
        return;
    }
    let flags = if PCID.val() { NOFLUSH } else { 0 };
    let cpu = cpu_id();
    cr3s(cpu).0.store(KERNEL.val() as u64 | flags, Relaxed);
    super::trap::use_entry_stack(cpu);
    unsafe {
        asm!("mov cr3, {}", in(reg) KERNEL.val(), options(nostack, preserves_flags));
        // PCIDE を立てるのは、CR3 の下の 12 ビットが 0 のとき。PGE を落とすと、G のものもみな消える
        let mut cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        cr4 = cr4 & !CR4_PGE | if PCID.val() { CR4_PCIDE } else { 0 };
        asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
    }
    set_user(empty());
}

/// つぎにユーザーへ戻るときの表を pa に (ユーザーの TLB はみな消す)
pub fn set_user(pa: usize) {
    let (_, ucr3, _) = cr3s(cpu_id());
    ucr3.store(pa as u64 | if PCID.val() { USER | NOFLUSH } else { 0 }, Relaxed);
    flush_user();
}

/// つぎにユーザーへ戻るときに、ユーザーの TLB をみな消す
// [lockless]
pub fn flush_user() {
    let (_, ucr3, next) = cr3s(cpu_id());
    next.store(ucr3.load(Relaxed) & !NOFLUSH, Relaxed);
}

/// ユーザーの va のページを消す
// [lockless]
pub fn flush_user_va(va: usize) {
    if !INVPCID.val() {
        return flush_user();
    }
    let d = [USER, va as u64];
    unsafe { asm!("invpcid {}, [{}]", in(reg) 0u64, in(reg) &d, options(nostack, preserves_flags, readonly)) };
}

/// カーネルの TLB をみな消す
// [lockless]
pub fn flush_kernel() {
    unsafe { asm!("mov cr3, {}", in(reg) cr3s(cpu_id()).0.load(Relaxed) & !NOFLUSH, options(nostack, preserves_flags)) };
}

/// ユーザーの半分の項目の数 (写していないことの、たしかめに)
const _: () = assert!(ROOT_ENTRIES == 256);
