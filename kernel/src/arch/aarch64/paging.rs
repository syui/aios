// ユーザーのページ表 (TTBR0、4 KiB のページ、48 ビット、4 段。Linux の既定と同じ広さ) の項目の形と、TLB と命令キャッシュの
// 掃除。カーネルの側 (TTBR1) は 39 ビット、3 段 (memlayout.rs)
use crate::vm::{PROT_EXEC, PROT_READ, PROT_WRITE};

pub const PTE_VALID: u64 = 1 << 0;
pub const PTE_TABLE: u64 = 1 << 1; // L0 から L2 ではテーブル、L3 ではページ
pub const PTE_ATTR_NORMAL: u64 = 1 << 2; // MAIR attr1
pub const PTE_USER: u64 = 1 << 6; // AP[1]: EL0 から触れる
const PTE_RDONLY: u64 = 1 << 7; // AP[2]
pub const PTE_SH_INNER: u64 = 3 << 8;
pub const PTE_AF: u64 = 1 << 10;
pub const PTE_NG: u64 = 1 << 11;
pub const PTE_PXN: u64 = 1 << 53;
pub const PTE_UXN: u64 = 1 << 54;
pub const PTE_COW: u64 = 1 << 55;
pub const PTE_PROTNONE: u64 = 1 << 56;
pub const PTE_SWAP: u64 = 1 << 57;
/// ページの種類の印 (vm.rs の PTE_KIND)
pub const PTE_FILE: u64 = 1 << 58;
pub const PTE_SHMEM: u64 = 1 << 59;
/// 装置のメモリを写したもの (x86_64 の NVIDIA のドライバだけ)
pub const PTE_DEVICE: u64 = 0;
pub const PTE_DEVICE_BITS: u64 = 0;
pub const PTE_ADDR: u64 = 0x0000_ffff_ffff_f000;

pub const MAXVA: usize = 1 << 48;
/// いちばん上の段 (4 段: L0 から) と、そこのユーザーの項目の数
pub const ROOT_LEVEL: usize = 0;
pub const ROOT_ENTRIES: usize = 512;

/// 書ける項目か
// [lockless]
pub fn writable(e: u64) -> bool {
    e & PTE_RDONLY == 0
}

/// 書けなくした項目
pub fn read_only(e: u64) -> u64 {
    e | PTE_RDONLY
}

/// 新しいプロセスの表の根 (0 にしたページ) に要るもの (カーネルは TTBR1 なので、なにもない)
pub fn init_root(_root: *mut u64) {}

/// カーネルの中で TTBR0 に載せる表の根 (efirt.rs) にも、なにもない
pub fn kernel_half(_root: *mut u64) {}

/// 何も写していない L0 (スケジューラの中で TTBR0 に載せる)
#[repr(C, align(4096))]
struct Empty([u64; 512]);
static EMPTY_L0: Empty = Empty([0; 512]);

/// 何も写していない表の根 (物理)
pub fn empty_root() -> usize {
    super::memlayout::v2p(&raw const EMPTY_L0 as usize)
}

/// 下の段の表を指す項目 (pa は 0 で初期化したページ)
// [lockless]
pub fn table_pte(pa: usize) -> u64 {
    pa as u64 | PTE_VALID | PTE_TABLE
}

/// 2 MiB ぶんの続いたページの、はじめの項目 e (境目にそろったもの) から、2 段目に置く大きな 1 つの項目 (block)
// [lockless]
pub fn huge_pte(e: u64) -> u64 {
    e & !PTE_TABLE
}

/// 2 段目の項目が、下の表でなく、大きなページか
// [lockless]
pub fn is_huge(e: u64) -> bool {
    e & (PTE_VALID | PTE_TABLE) == PTE_VALID
}

/// 写していない項目に入れておく番地 a の形 (x86_64 は裏がえす)
pub fn absent(a: u64) -> u64 {
    a & PTE_ADDR
}

/// 項目の番地 (写していないものは、absent をもどして)
// [lockless]
pub fn pte_pa(e: u64) -> u64 {
    e & PTE_ADDR
}

/// pa のページを prot で。cow なら書けるはずでも読み取り専用にして印をつける
// [lockless]
pub fn make_pte(pa: u64, prot: u8, cow: bool) -> u64 {
    if prot & (PROT_READ | PROT_WRITE | PROT_EXEC) == 0 {
        return pa | PTE_PROTNONE;
    }
    let mut b = pa | PTE_VALID | PTE_TABLE | PTE_ATTR_NORMAL | PTE_SH_INNER | PTE_AF | PTE_NG | PTE_USER | PTE_PXN;
    if prot & PROT_WRITE == 0 || cow {
        b |= PTE_RDONLY;
    }
    if cow && prot & PROT_WRITE != 0 {
        b |= PTE_COW;
    }
    if prot & PROT_EXEC == 0 {
        b |= PTE_UXN;
    }
    b
}

// TLB はすべての CPU に (inner shareable) 消す: 同じアドレス空間のスレッドがほかの CPU で動いているかも。
// _root (消したいページ表) は、載せている CPU にだけ頼む種類 (x86_64) のため
// [lockless]
pub fn flush_va(_root: usize, va: usize) {
    unsafe {
        core::arch::asm!("dsb ishst", "tlbi vaae1is, {}", "dsb ish", "isb", in(reg) (va >> 12) as u64);
    }
}

// [lockless]
pub fn flush_all(_root: usize) {
    unsafe { core::arch::asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb") };
}

/// すべての CPU に 1 ページ (0 番地) を消させる: かかる時間を測るため
pub fn tlb_probe() {
    unsafe { core::arch::asm!("dsb ishst", "tlbi vaae1is, xzr", "dsb ish") };
}

/// すべての CPU から 1 ページずつ
// [lockless]
pub fn flush_list(_root: usize, vas: &[usize]) {
    unsafe { core::arch::asm!("dsb ishst") };
    for &va in vas {
        unsafe { core::arch::asm!("tlbi vaae1is, {}", in(reg) (va >> 12) as u64) };
    }
    unsafe { core::arch::asm!("dsb ish", "isb") };
}

/// この CPU からだけ: 1 ページ、1 ページずつ、全部
// [lockless]
pub fn flush_va_local(va: usize) {
    unsafe { core::arch::asm!("dsb nshst", "tlbi vaae1, {}", "dsb nsh", "isb", in(reg) (va >> 12) as u64) };
}

// [lockless]
pub fn flush_list_local(vas: &[usize]) {
    unsafe { core::arch::asm!("dsb nshst") };
    for &va in vas {
        unsafe { core::arch::asm!("tlbi vaae1, {}", in(reg) (va >> 12) as u64) };
    }
    unsafe { core::arch::asm!("dsb nsh", "isb") };
}

// [lockless]
pub fn flush_all_local() {
    unsafe { core::arch::asm!("dsb nshst", "tlbi vmalle1", "dsb nsh", "isb") };
}

/// カーネルのスタックを外した (項目を 0 にした) あと: どの CPU の TLB からも消す。kstacks_flushed に渡す番号 (tlbi は終わるまで
/// 待つので、要らない)
pub fn flush_kstacks() -> u64 {
    unsafe { core::arch::asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb") };
    0
}

/// flush_kstacks のときに外したスタックの写しが、どの CPU にももうないか
pub fn kstacks_flushed(_e: u64) -> bool {
    true
}

/// 親から外し、TLB も消したページ表のページを返す (tlbi は、たどっている途中のものも終わるまで待つので、すぐに)
// [lockless]
pub fn retire_table(page: *mut u8) {
    crate::kalloc::free(page);
}

/// 返すのを待っているページ表はない
// [lockless]
pub fn free_retired() {}

/// TLB に入っていなかった項目を書いたあと: 表をたどる CPU に見せるだけ (TLB は消さない)
// [lockless]
pub fn pte_new() {
    unsafe { core::arch::asm!("dsb ishst", "isb") };
}

/// この CPU のユーザーのページ表 (TTBR0) を pa に。ASID は使わないので TLB もみな消す
pub fn set_user_root(pa: usize) {
    unsafe {
        core::arch::asm!(
            "msr ttbr0_el1, {}",
            "isb",
            "tlbi vmalle1",
            "dsb ish",
            "isb",
            in(reg) pa,
        );
    }
}

/// 下の半分に root を載せて f を (efirt.rs)
pub fn with_low<R>(root: usize, f: impl FnOnce() -> R) -> R {
    let old;
    unsafe { core::arch::asm!("mrs {}, ttbr0_el1", out(reg) old) };
    set_user_root(root);
    let r = f();
    set_user_root(old);
    r
}

/// UEFI のランタイムサービスのための 1:1 の表の 1 ページ。ram は通常のメモリで実行してよい (exec でなければ実行しない、
/// write でなければ書けない)。ほか (フラッシュ、RTC などの MMIO) はデバイス (MAIR の 0) で実行しない
pub fn firmware_pte(pa: usize, ram: bool, write: bool, exec: bool) -> u64 {
    let bits = if ram {
        PTE_ATTR_NORMAL | PTE_SH_INNER | if exec { 0 } else { PTE_PXN } | if write { 0 } else { PTE_RDONLY }
    } else {
        PTE_PXN
    };
    pa as u64 | PTE_VALID | PTE_TABLE | PTE_AF | PTE_NG | PTE_UXN | bits
}

/// カーネルが書いたところを命令として実行できるように: データキャッシュを PoU まで書き出し、
/// 命令キャッシュを (すべての CPU で) 消す。QEMU の TCG では要らないが、本物の CPU (HVF) では要る
// [lockless]
pub fn sync_icache(kva: usize, len: usize) {
    let ctr: u64;
    unsafe { core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr) };
    // CTR_EL0: IDC (bit 28) ならデータキャッシュを PoU まで書き出さなくてよい、DIC (bit 29) なら命令キャッシュを
    // 消さなくてよい (Apple の CPU など)。L1Ip (bit 15:14) が PIPT (0b11) なら、そのアドレスの分だけ消せば
    // (ic ivau) ほかの写しにも効く。それ以外 (VIPT など) は、いままでどおり全部 (ic ialluis)。
    // ic ialluis は QEMU の TCG ではすべての CPU の訳した命令を捨てるので、ページごとにすると重い
    // (キャッシュにないファイルを読むと 1 ページに 1 回)
    if ctr & (1 << 28) == 0 {
        let line = 4usize << ((ctr >> 16) & 0xf);
        let mut a = kva & !(line - 1);
        while a < kva + len {
            unsafe { core::arch::asm!("dc cvau, {}", in(reg) a) };
            a += line;
        }
    }
    unsafe { core::arch::asm!("dsb ish") };
    if ctr & (1 << 29) == 0 {
        if (ctr >> 14) & 3 == 3 {
            let line = 4usize << (ctr & 0xf);
            let mut a = kva & !(line - 1);
            while a < kva + len {
                unsafe { core::arch::asm!("ic ivau, {}", in(reg) a) };
                a += line;
            }
            unsafe { core::arch::asm!("dsb ish") };
        } else {
            unsafe { core::arch::asm!("ic ialluis", "dsb ish") };
        }
    }
    unsafe { core::arch::asm!("isb") };
}
