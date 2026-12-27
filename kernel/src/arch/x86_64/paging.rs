// ユーザーのページ表 (4 KiB のページ、48 ビット、4 段。ユーザーは下の 47 ビット) の項目の形と、TLB の掃除。上の半分
// (PML4 の 256 番から) はカーネルで、どのプロセスの表も boot.rs のものと同じ (KPTI のときは、入口と出口だけ: pti.rs)
use super::memlayout::{p2v, v2p};
use super::pti;
use crate::vm::{PROT_EXEC, PROT_READ, PROT_WRITE};
use core::arch::asm;
use core::sync::atomic::Ordering;

pub const PTE_VALID: u64 = 1 << 0;
const PTE_WRITE: u64 = 1 << 1;
pub const PTE_USER: u64 = 1 << 2;
const PTE_PWT: u64 = 1 << 3;
const PTE_PCD: u64 = 1 << 4;
/// 触れた印 (CPU がつける。落としてもフォルトにはならず、また触れれば CPU がつける)
pub const PTE_AF: u64 = 1 << 5;
const PTE_DIRTY: u64 = 1 << 6;
// CPU が見ないビット
const PTE_COW: u64 = 1 << 52;
pub const PTE_PROTNONE: u64 = 1 << 53;
pub const PTE_SWAP: u64 = 1 << 54;
/// ページの種類の印 (vm.rs の PTE_KIND)
pub const PTE_FILE: u64 = 1 << 56;
pub const PTE_SHMEM: u64 = 1 << 57;
/// 装置のメモリ (BAR) を写したもの: RAM のページではないので、参照の数も RSS もない (Linux の pte_special)。NVIDIA のドライバを
/// 入れたときだけ
pub const PTE_DEVICE: u64 = if cfg!(aios_nvidia) { 1 << 55 } else { 0 };
/// キャッシュのしかた (4 KiB の項目の PAT はビット 7。番号は cpu.rs が置いた並び): WC は 4 番、UC は 3 番、0 なら WB
#[cfg(aios_nvidia)]
pub const PTE_COMBINE: u64 = 1 << 7;
#[cfg(aios_nvidia)]
pub const PTE_UNCACHED: u64 = PTE_PWT | PTE_PCD;
/// 作りなおすときに残すもの
pub const PTE_DEVICE_BITS: u64 = if cfg!(aios_nvidia) { PTE_DEVICE | 1 << 7 | PTE_PWT | PTE_PCD } else { 0 };
const PTE_NX: u64 = 1 << 63;
pub const PTE_ADDR: u64 = 0x000f_ffff_ffff_f000;

/// ユーザーの番地の上限。いちばん上のページは使わない (Linux の TASK_SIZE_MAX と同じ: そこに syscall の命令を置くと、戻り先が
/// 48 ビットの決まりから外れ、sysret がカーネルの中で落ちる)
pub const MAXVA: usize = (1 << 47) - 4096;
/// いちばん上の段 (4 段: PML4 から) と、そこのユーザーの項目の数
pub const ROOT_LEVEL: usize = 0;
pub const ROOT_ENTRIES: usize = 256;

unsafe extern "C" {
    static boot_pml4: [u64; 512];
}

/// 書ける項目か
// [lockless]
pub fn writable(e: u64) -> bool {
    e & PTE_WRITE != 0
}

/// 書けなくした項目
pub fn read_only(e: u64) -> u64 {
    e & !PTE_WRITE
}

/// 新しいプロセスの表の根 (0 にしたページ) に、カーネルの半分を写す。KPTI のときは、入口と出口だけのものを
pub fn init_root(root: *mut u64) {
    if !pti::on() {
        return kernel_half(root);
    }
    let from = p2v(pti::empty()) as *const u64;
    for i in ROOT_ENTRIES..512 {
        unsafe { *root.add(i) = *from.add(i) };
    }
}

/// カーネルの中で載せる表の根 (0 にしたページ) に、カーネルの半分を写す
pub fn kernel_half(root: *mut u64) {
    for i in ROOT_ENTRIES..512 {
        unsafe { *root.add(i) = boot_pml4[i] };
    }
}

/// ユーザーに何も写していない表の根 (物理)。KPTI でなければ、起動のときのもの: PML4[0] の 1:1 はユーザーからは見えない
/// (スケジューラの中だけ)
pub fn empty_root() -> usize {
    if pti::on() { pti::empty() } else { v2p(&raw const boot_pml4 as usize) }
}

/// 下の段の表を指す項目 (pa は 0 で初期化したページ)
// [lockless]
pub fn table_pte(pa: usize) -> u64 {
    pa as u64 | PTE_VALID | PTE_WRITE | PTE_USER | PTE_AF
}

/// 2 MiB ぶんの続いたページの、はじめの項目 e (境目にそろった WB のもの) から、2 段目に置く大きな 1 つの項目 (PS)
// [lockless]
pub fn huge_pte(e: u64) -> u64 {
    e | 1 << 7
}

/// 2 段目の項目が、下の表でなく、大きなページか
// [lockless]
pub fn is_huge(e: u64) -> bool {
    e & (PTE_VALID | 1 << 7) == PTE_VALID | 1 << 7
}

/// 写していない (P のない) 項目に入れておく番地 a (ページのところか、スワップの場所) の形: ビットをみな裏がえす。L1TF に当たる CPU は、
/// P のない項目の番地でも、L1 キャッシュにあるものを投機で読む。裏がえせば、あるはずのない高い番地になる (Linux の
/// pgtable-invert.h。当たらない CPU でも、いつも)
// [lockless]
pub fn absent(a: u64) -> u64 {
    !a & PTE_ADDR
}

/// 項目の番地 (写していないものは、absent をもどして)
// [lockless]
pub fn pte_pa(e: u64) -> u64 {
    (if e & PTE_VALID == 0 { !e } else { e }) & PTE_ADDR
}

/// pa のページを prot で。cow なら書けるはずでも読み取り専用にして印をつける。x86 は読めないページを作れない (実行だけ、
/// 書くだけでも読める)
// [lockless]
pub fn make_pte(pa: u64, prot: u8, cow: bool) -> u64 {
    if prot & (PROT_READ | PROT_WRITE | PROT_EXEC) == 0 {
        return absent(pa) | PTE_PROTNONE | PTE_WRITE;
    }
    let mut b = pa | PTE_VALID | PTE_USER | PTE_AF | PTE_DIRTY;
    if prot & PROT_WRITE != 0 {
        b |= if cow { PTE_COW } else { PTE_WRITE };
    }
    if prot & PROT_EXEC == 0 {
        b |= PTE_NX;
    }
    b
}

// TLB: ほかの CPU に消させる命令はないので、root (ページ表の物理アドレス) を載せている CPU に頼む (smpboot.rs の shootdown)

// [lockless]
fn invlpg(va: usize) {
    unsafe { asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags)) };
}

// [lockless]
pub fn flush_va(root: usize, va: usize) {
    flush_va_local(va);
    super::smpboot::shootdown(root, super::smpboot::pages(&[va]));
}

// [lockless]
pub fn flush_all(root: usize) {
    flush_all_local();
    super::smpboot::shootdown(root, super::smpboot::ALL);
}

/// すべての CPU に 1 ページ (0 番地) を消させる: かかる時間を測るため
pub fn tlb_probe() {
    flush_va(empty_root(), 0);
}

/// すべての CPU から 1 ページずつ
// [lockless]
pub fn flush_list(root: usize, vas: &[usize]) {
    flush_list_local(vas);
    super::smpboot::shootdown(root, super::smpboot::pages(vas));
}

/// この CPU からだけ: 1 ページ (カーネルのものも)、ユーザーのものを 1 ページずつ、全部
// [lockless]
pub fn flush_va_local(va: usize) {
    if pti::on() && va <= MAXVA { pti::flush_user_va(va) } else { invlpg(va) }
}

// [lockless]
pub fn flush_list_local(vas: &[usize]) {
    for &va in vas {
        flush_va_local(va);
    }
}

/// ユーザーのものをみな (カーネルの写しは G なので残る。ここまでに頼まれた分も)。カーネルのスタックの写し (G なし) も
// [lockless]
pub fn flush_all_local() {
    let t = super::trap::tlb(super::cpu::cpu_id());
    let need = t.need.load(Ordering::SeqCst);
    take(t);
    if pti::on() {
        pti::flush_kernel();
        pti::flush_user();
    } else {
        unsafe { asm!("mov {t}, cr3", "mov cr3, {t}", t = out(reg) _, options(nostack, preserves_flags)) };
    }
    t.done.store(need, Ordering::SeqCst);
}

/// みな消すところ: たまっている頼みのページは、もういらない (need を読んだあと、消す前に)
// [lockless]
fn take(t: &super::trap::Tlb) {
    if t.pages.load(Ordering::SeqCst) != 0 {
        t.pages.swap(0, Ordering::SeqCst);
    }
}

/// カーネルの写し (G) も、みな
pub fn flush_kernel() {
    if pti::on() {
        return pti::flush_kernel();
    }
    unsafe { asm!("mov {t}, cr4", "btr {t}, 7", "mov cr4, {t}", "bts {t}, 7", "mov cr4, {t}", "mov {t}, cr3", "mov cr3, {t}", t = out(reg) _, options(nostack)) };
}

/// 親から外し、TLB も消したページ表のページを返す
pub use super::smpboot::{free_retired, retire_table};
/// カーネルのスタックを外したあとの TLB
pub use super::smpboot::{flush_kstacks, kstacks_flushed};

/// TLB に入っていなかった項目を書いたあと: x86 の CPU はないという答えを覚えないので、なにもしない
// [lockless]
pub fn pte_new() {}

/// この CPU のユーザーのページ表を pa に (KPTI のときは、つぎにユーザーへ戻るとき)。ユーザーの TLB はみな消える (ここまでに
/// 頼まれた分も)
pub fn set_user_root(pa: usize) {
    let t = super::trap::tlb(super::cpu::cpu_id());
    let need = t.need.load(Ordering::SeqCst);
    take(t);
    if pti::on() {
        pti::set_user(pa);
        if need != t.done.load(Ordering::Relaxed) {
            pti::flush_kernel();
        }
    } else {
        unsafe { asm!("mov cr3, {}", in(reg) pa, options(nostack, preserves_flags)) };
    }
    t.done.store(need, Ordering::SeqCst);
}

/// 下の半分に root (kernel_half を写したもの) を載せて f を (efirt.rs。割り込みは止めてある)
pub fn with_low<R>(root: usize, f: impl FnOnce() -> R) -> R {
    let old: usize;
    unsafe { asm!("mov {}, cr3", "mov cr3, {}", out(reg) old, in(reg) root, options(nostack, preserves_flags)) };
    let r = f();
    unsafe { asm!("mov cr3, {}", in(reg) old, options(nostack, preserves_flags)) };
    r
}

/// UEFI のランタイムサービスのための 1:1 の表の 1 ページ (カーネルだけが使う)。ram は通常のメモリで実行してよい (exec でなければ
/// 実行しない、write でなければ書けない)。ほか (MMIO) はキャッシュせず、実行しない
pub fn firmware_pte(pa: usize, ram: bool, write: bool, exec: bool) -> u64 {
    let bits = if ram { (if exec { 0 } else { PTE_NX }) | (if write { PTE_WRITE } else { 0 }) } else { PTE_NX | PTE_WRITE | PTE_PCD | PTE_PWT };
    pa as u64 | PTE_VALID | PTE_AF | PTE_DIRTY | bits
}

/// カーネルが書いたところを命令として実行できるように: x86 は命令キャッシュもそろっているので、なにもしない
// [lockless]
pub fn sync_icache(_kva: usize, _len: usize) {}
