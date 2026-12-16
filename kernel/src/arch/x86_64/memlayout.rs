// 物理/仮想アドレスの配置 (x86_64、4 段、48 ビットの上の半分)
//
//   KBASE    0xffff_8880_0000_0000  物理メモリの写し: 仮想 KBASE + PA (Linux の page_offset_base と同じところ)。RAM は 0 から
//                                   phystop まで (あいだの 4 GiB の下の穴には装置がある: そこは MTRR がキャッシュさせない)
//   VMAP_VA  0xffff_c900_0000_0000  装置 (map_device: 2 MiB ずつ) と、その後ろにカーネルのスタック (map_kstacks)
//   KTEXT    0xffff_ffff_8000_0000  カーネル (リンクした場所。-mcmodel=kernel)。置かれた物理の場所は boot.rs が決める
use core::sync::atomic::{AtomicUsize, Ordering};

pub const KBASE: usize = 0xffff_8880_0000_0000;
pub const KTEXT: usize = 0xffff_ffff_8000_0000;
pub const VMAP_VA: usize = 0xffff_c900_0000_0000;
const GIB: usize = 0x4000_0000;
const MIB2: usize = 2 << 20;

pub const PGSIZE: usize = 4096;
/// 使う RAM の上限。番地の上限なので、4 GiB の下の穴の分だけ RAM は少ない
pub const MAX_RAM: usize = 64 * GIB;
/// 装置の窓の PD の数 (1 つで 1 GiB)
pub const DEV_PDS: usize = 4;

/// P | RW | A | D | PS | G | NX
const ATTR_RAM: u64 = 1 << 63 | 0x1e3;
/// 装置: さらに PCD | PWT (PAT の 3 番: UC)
const ATTR_DEVICE: u64 = ATTR_RAM | 0x18;
/// 画面: 2 MiB の項目の PAT (ビット 12) で 4 番 (WC: 続けた書きこみをまとめる)
const ATTR_SCREEN: u64 = ATTR_RAM | 1 << 12;

unsafe extern "C" {
    static boot_image_pa: u64;
    static _start: u8;
    static __kernel_end: u8;
    static mut boot_pd_ram: [u64; 512 * (MAX_RAM / GIB)];
    static mut boot_pd_dev: [u64; 512 * DEV_PDS];
    static mut boot_pdpt_vmap: [u64; 512];
}

/// カーネルの置かれた物理の場所 (2 MiB にそろっている)
// [lockless]
fn image_pa() -> usize {
    unsafe { core::ptr::read_volatile(&raw const boot_image_pa) as usize }
}

/// RAM の先頭 (物理)
// [lockless]
pub fn ram_base() -> usize {
    0
}

/// 物理アドレスを仮想アドレスに
// [lockless]
pub fn p2v(pa: usize) -> usize {
    pa.wrapping_add(KBASE)
}

// [lockless]
pub fn v2p(va: usize) -> usize {
    if va >= KTEXT {
        return va - (&raw const _start as usize) + image_pa();
    }
    // カーネルのスタック (map_kstacks) は、写したもと (proc.rs の KSTACKS) の物理アドレスへ
    let k = va.wrapping_sub(KSTACK_VA);
    if k < KSTACK_SPAN {
        return KSTACK_PA.load(Ordering::Relaxed) + (k / KSTACK_STRIDE) * KSTACK_SIZE + k % KSTACK_STRIDE;
    }
    va.wrapping_sub(KBASE)
}

/// kalloc が使ってよいはじめの物理アドレス。下の 1 MiB はファームウェア (と、ほかの CPU を起こす踏み台) のもの。カーネルの
/// 置かれたところは set_ram がよける
pub fn first_free() -> usize {
    1 << 20
}

static PHYSTOP: crate::cell::Early<usize> = crate::cell::Early::new(0);

// [lockless]
pub fn phystop() -> usize {
    match PHYSTOP.val() {
        0 => 512 * 1024 * 1024,
        p => p,
    }
}

static RAM: crate::cell::Early<usize> = crate::cell::Early::new(0);
/// RAM のはじめ
static LOW: crate::cell::Early<usize> = crate::cell::Early::new(0);

/// 使える RAM の大きさ (番地の上限から、穴と、ファームウェアが使うところをのぞいたもの)
// [lockless]
pub fn ram_size() -> usize {
    match RAM.val() {
        0 => phystop(),
        n => n,
    }
}

/// RAM の範囲 [base, base + size) (メモリマップのいちばん上まで。使えないところは efi::reserve_firmware が kalloc に知らせる)。
/// 起動のとき、ほかの CPU の前に 1 度
pub fn set_ram(base: usize, size: usize) {
    let top = (base + size).min(MAX_RAM);
    let pd = unsafe { &mut *(&raw mut boot_pd_ram) };
    for e in pd.iter_mut().skip(top.div_ceil(MIB2)) {
        *e = 0;
    }
    super::paging::flush_kernel();
    PHYSTOP.set(top);
    RAM.set(top - base);
    LOW.set(base);
    crate::kalloc::reserve(image_pa(), &raw const __kernel_end as usize - &raw const _start as usize);
}

/// RAM の範囲の中の、使えないところ [はじめ, 終わり) (set_ram のあとに 1 度)
static HOLES: crate::cell::Early<&'static [[u64; 2]]> = crate::cell::Early::new(&[]);

pub fn set_holes(holes: &'static [[u64; 2]]) {
    let top = phystop() as u64;
    let lost: u64 = holes.iter().map(|h| h[1].min(top).saturating_sub(h[0].min(top))).sum();
    RAM.set(RAM.val().saturating_sub(lost as usize));
    HOLES.set(holes);
}

/// 下の 1 MiB (kalloc は使わない) の中で、はじめの使えるページ (0x8000 から)
pub fn low_page() -> Option<usize> {
    (0x8000..0x9_f000).step_by(PGSIZE).find(|&p| p >= LOW.val() && HOLES.get().iter().all(|h| h[1] as usize <= p || h[0] as usize >= p + PGSIZE))
}

/// 装置の窓のうち、使った 2 MiB の数
static DEV_USED: AtomicUsize = AtomicUsize::new(0);

/// 装置の [pa, pa + len) を写して、その仮想アドレスを返す (Linux の ioremap)。2 MiB ずつ、キャッシュしない。写してあれば
/// 使いまわす。起動のとき (ほかの CPU の前) に呼ぶ
pub fn map_device(pa: usize, len: usize) -> Option<usize> {
    map_as(pa, len, ATTR_DEVICE)
}

/// 画面 (fbcon.rs) を、書きこみをまとめる形で
pub fn map_screen(pa: usize, len: usize) -> Option<usize> {
    map_as(pa, len, ATTR_SCREEN)
}

fn map_as(pa: usize, len: usize, attr: u64) -> Option<usize> {
    let end = pa.checked_add(len)?;
    if len == 0 || end > 1 << 46 {
        return None;
    }
    let first = pa & !(MIB2 - 1);
    let n = (end - first).div_ceil(MIB2);
    let pd = unsafe { &mut *(&raw mut boot_pd_dev) };
    let want = |k: usize| (first + k * MIB2) as u64 | attr;
    let used = DEV_USED.load(Ordering::Relaxed);
    let slot = match (0..(used + 1).saturating_sub(n)).find(|&s| (0..n).all(|k| pd[s + k] == want(k))) {
        Some(s) => s,
        None if used + n <= pd.len() => {
            for k in 0..n {
                pd[used + k] = want(k);
            }
            DEV_USED.store(used + n, Ordering::Relaxed);
            used
        }
        None => return None,
    };
    Some(VMAP_VA + slot * MIB2 + (pa - first))
}

/// カーネルのスタックの写し (Linux の VMAP_STACK): VMAP_VA の 256 GiB 先の 1 GiB に、32 KiB ごとに 16 KiB のスタックを 4 KiB の
/// ページで写し、あいだの 16 KiB は写さない (ガード)。あふれるとフォルトを積めずにダブルフォルトになり、別のスタック (IST) で
/// 知らせる (trap.rs)。NVIDIA のドライバを入れたカーネルでは、どちらも 2 倍 (RM は深く、その途中で割り込みも受ける)
const KSTACK_SLOT: usize = 256;
pub const KSTACK_VA: usize = VMAP_VA + KSTACK_SLOT * GIB;
pub const KSTACK_SIZE: usize = if cfg!(aios_nvidia) { 32 } else { 16 } * 1024;
pub const KSTACK_STRIDE: usize = 2 * KSTACK_SIZE;
const KSTACK_SPAN: usize = crate::proc::NPROC * KSTACK_STRIDE;
static KSTACK_PA: AtomicUsize = AtomicUsize::new(0);

/// map_kstacks の表: PD が 1 つと、PT が 2 MiB ごとに 1 つ
#[repr(C, align(4096))]
struct KstackTables([[u64; 512]; 1 + KSTACK_SPAN.div_ceil(2 << 20)]);
static KSTACK_TABLES: crate::cell::Raw<KstackTables> = crate::cell::Raw::new(KstackTables([[0; 512]; 1 + KSTACK_SPAN.div_ceil(2 << 20)]));

/// [va, va + len) が写したカーネルのスタックの中 (ガードでない) か
pub fn is_kstack(va: usize, len: usize) -> bool {
    let k = va.wrapping_sub(KSTACK_VA);
    k < KSTACK_SPAN && k % KSTACK_STRIDE + len <= KSTACK_SIZE
}

/// va がスタックの下のガードの中か (trap.rs のダブルフォルト)
pub fn is_guard(va: usize) -> bool {
    let k = va.wrapping_sub(KSTACK_VA - KSTACK_SIZE);
    k < KSTACK_SPAN && k % KSTACK_STRIDE < KSTACK_SIZE
}

/// VMAP_VA の先の 1 GiB (slot 番目) に、PD のページ pd を置く。だれも使っていなかったところだけ
pub fn set_vmap_slot(slot: usize, pd: usize) {
    unsafe { (*(&raw mut boot_pdpt_vmap))[slot] = v2p(pd) as u64 | 3 };
}

/// stacks (KSTACK_SIZE のスタックが NPROC こ並んだもの) を KSTACK_VA から写す。i 番めのスタックは KSTACK_VA + i * KSTACK_STRIDE
/// から。最初のプロセスの前に 1 度呼ぶ
pub fn map_kstacks(stacks: usize) {
    /// P | RW | A | D | G | NX
    const ATTR_STACK: u64 = 1 << 63 | 0x163;
    let pa = v2p(stacks);
    KSTACK_PA.store(pa, Ordering::Relaxed);
    let [pd, pts @ ..] = unsafe { &mut (*KSTACK_TABLES.ptr()).0 };
    for (j, pt) in pts.iter_mut().enumerate() {
        pd[j] = v2p(pt.as_ptr() as usize) as u64 | 3;
        for (k, e) in pt.iter_mut().enumerate() {
            let off = j * MIB2 + k * PGSIZE;
            if off < KSTACK_SPAN && off % KSTACK_STRIDE < KSTACK_SIZE {
                *e = (pa + (off / KSTACK_STRIDE) * KSTACK_SIZE + off % KSTACK_STRIDE) as u64 | ATTR_STACK;
            }
        }
    }
    set_vmap_slot(KSTACK_SLOT, pd.as_ptr() as usize);
}

/// [va, va + len) がカーネルのスタックかもしれないところ (カーネルの中の起動のスタック、物理メモリの写し、写したスタック) か:
/// バックトレースが読む前に
pub fn is_stack(va: usize, len: usize) -> bool {
    let (a, b) = (&raw const _start as usize, &raw const __kernel_end as usize);
    va >= a && va + len <= b || va >= KBASE && va + len <= KBASE + phystop() || is_kstack(va, len)
}

/// [pa, pa + len) が通常のメモリとして写像してある範囲か
pub fn is_mapped_ram(pa: usize, len: usize) -> bool {
    // RAM の大きさがまだわからなければ、起動のときに写した分。わかったあとも、終わりの 2 MiB は残りまで写っている (BIOS は
    // ACPI の表を、RAM のすぐ後ろの「使えない」ところに置く)
    let limit = if PHYSTOP.val() == 0 { MAX_RAM } else { phystop().next_multiple_of(MIB2) };
    pa.checked_add(len).is_some_and(|e| e <= limit)
}

pub const fn pg_round_up(a: usize) -> usize {
    (a + PGSIZE - 1) & !(PGSIZE - 1)
}
