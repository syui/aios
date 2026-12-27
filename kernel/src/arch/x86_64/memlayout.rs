// 物理/仮想アドレスの配置 (x86_64、4 段、48 ビットの上の半分)
//
//   KBASE    0xffff_8880_0000_0000  物理メモリの写し: 仮想 KBASE + PA (Linux の page_offset_base と同じところ)。RAM は 0 から
//                                   phystop まで (あいだの 4 GiB の下の穴には装置がある: そこは MTRR がキャッシュさせない)
//   VMAP_VA  0xffff_c900_0000_0000  装置 (map_device: 2 MiB ずつ) と、その後ろにカーネルのスタック (kstack.rs)
//   KTEXT    0xffff_ffff_8000_0000  カーネル (リンクした場所。-mcmodel=kernel)。置かれた物理の場所は boot.rs が決める
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub const KBASE: usize = 0xffff_8880_0000_0000;
pub const KTEXT: usize = 0xffff_ffff_8000_0000;
pub const VMAP_VA: usize = 0xffff_c900_0000_0000;
const GIB: usize = 0x4000_0000;
const MIB2: usize = 2 << 20;

pub const PGSIZE: usize = 4096;
/// 使う RAM の上限 (PML4 の項目 1 つ分)。番地の上限なので、4 GiB の下の穴の分だけ RAM は少ない
pub const MAX_RAM: usize = 512 * GIB;
/// 2 MiB ずつ写すところ (boot.rs)。その先は 1 GiB ずつ: そのページのない CPU (pdpe1gb) では、ここまで
pub const BOOT_RAM: usize = 64 * GIB;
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
    static _srodata: u8;
    static _sdata: u8;
    static __kernel_end: u8;
    static boot_pml4: [AtomicU64; 512];
    static boot_pd_hi: [AtomicU64; 512];
    static boot_pdpt_ram: [AtomicU64; 512];
    static mut boot_pd_ram: [u64; 512 * (BOOT_RAM / GIB)];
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
    // カーネルのスタックは、写したページの物理アドレスへ
    let k = va.wrapping_sub(KSTACK_VA);
    if k < crate::kstack::SPAN {
        return crate::kstack::pa(k);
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

#[repr(C, align(4096))]
struct Dir([AtomicU64; 512]);
/// BOOT_RAM の先の RAM の、終わりの半端な 1 GiB の PD
static TOP_PD: Dir = Dir([const { AtomicU64::new(0) }; 512]);

/// RAM の範囲 [base, base + size) (メモリマップのいちばん上まで。使えないところは efi::reserve_firmware が kalloc に知らせる)。
/// 起動のとき、ほかの CPU の前に 1 度
pub fn set_ram(base: usize, size: usize) {
    let (pdpt, pd) = unsafe { (&boot_pdpt_ram, &mut *(&raw mut boot_pd_ram)) };
    let top = (base + size).min(if pdpt[BOOT_RAM / GIB].load(Ordering::Relaxed) == 0 { BOOT_RAM } else { MAX_RAM });
    if top < base + size {
        println!("mm: only the first {} GiB of the RAM can be used ({} GiB)", top / GIB, (base + size) / GIB);
    }
    // 終わりの半端な 1 GiB は、2 MiB ずつに (RAM のないところは写さない)
    let high = (top / GIB).max(BOOT_RAM / GIB);
    let part = if top > BOOT_RAM { (top % GIB).div_ceil(MIB2) } else { 0 };
    if part != 0 {
        for (i, e) in TOP_PD.0.iter().enumerate().take(part) {
            e.store((high * GIB + i * MIB2) as u64 | ATTR_RAM, Ordering::Relaxed);
        }
        pdpt[high].store(v2p(TOP_PD.0.as_ptr() as usize) as u64 | 3, Ordering::Release);
    }
    for e in &pdpt[high + (part != 0) as usize..] {
        e.store(0, Ordering::Relaxed);
    }
    for e in pd.iter_mut().skip(top.div_ceil(MIB2)) {
        *e = 0;
    }
    super::paging::flush_kernel();
    PHYSTOP.set(top);
    RAM.set(top - base);
    LOW.set(base);
    crate::kalloc::reserve(image_pa(), &raw const __kernel_end as usize - &raw const _start as usize);
}

const PS: u64 = 1 << 7;
/// カーネルのコード (P | A | G)、定数 (さらに NX)、データ (P | RW | A | D | G | NX) の 4 KiB の項目。2 MiB なら PS も
const TEXT: u64 = 0x121;
const RODATA: u64 = 1 << 63 | TEXT;
const DATA: u64 = 1 << 63 | 0x163;

/// カーネルのどこも、書けるか走らせられるかのどちらかだけにする (Linux の mark_rodata_ro、STRICT_KERNEL_RWX): コードは読むのと
/// 走らせるのだけ、定数は読むだけ、ほかは走らせない。物理メモリの写しのほうからも、コードと定数は書けない。起動のときの 1:1 の
/// 写しは外す (0 番地のあたりを触れば、フォルトになる)。手当てがコードを書きかえたあと (cpuvuln::init)、ほかの CPU の前に 1 度
pub fn protect() {
    let at = |s: *const u8| s as usize - &raw const _start as usize;
    let (ro, data, end) = (at(&raw const _srodata), at(&raw const _sdata), at(&raw const __kernel_end));
    let image = move |o: usize| match o {
        o if o < ro => TEXT,
        o if o < data => RODATA,
        o if o < end => DATA,
        _ => 0,
    };
    let alias = move |o: usize| if o < data { RODATA } else { DATA };
    let n = end.div_ceil(MIB2);
    unsafe {
        let hi = (&raw const boot_pd_hi as *mut u64).add(1);
        let ram = (&raw mut boot_pd_ram as *mut u64).add(image_pa() / MIB2);
        // 先に、同じ属性のまま 4 KiB ずつに割って、TLB を消す。大きさと許しをいちどに変えると、走っているコードの 2 MiB と 4 KiB の
        // 写しが TLB にならんで、止まる CPU がある (Linux の __split_large_page)
        split(hi, n, image);
        split(ram, n, alias);
        super::paging::flush_kernel();
        set(hi, n, image);
        set(ram, n, alias);
        boot_pml4[0].store(0, Ordering::SeqCst);
    }
    super::paging::flush_kernel();
}

/// PD の項目 pd から n こ (attr の 0 から) のうち、途中で属性の変わる 2 MiB を、4 KiB ずつの表に。表は、できてからつなぐ (volatile)
unsafe fn split(pd: *mut u64, n: usize, attr: impl Fn(usize) -> u64) {
    for k in 0..n {
        if attr(k * MIB2) != attr((k + 1) * MIB2 - PGSIZE) {
            let t = crate::kalloc::alloc().expect("protect: no memory") as *mut u64;
            unsafe {
                let e = pd.add(k).read_volatile() & !PS;
                for i in 0..512 {
                    t.add(i).write_volatile(e + (i * PGSIZE) as u64);
                }
                pd.add(k).write_volatile(v2p(t as usize) as u64 | 3);
            }
        }
    }
}

/// その項目 (割ったものは、中のページ) の属性を attr に。0 なら写さない
unsafe fn set(pd: *mut u64, n: usize, attr: impl Fn(usize) -> u64) {
    let with = |e: *mut u64, o: usize, size: u64| unsafe {
        let a = attr(o);
        e.write_volatile(if a == 0 { 0 } else { e.read_volatile() & super::paging::PTE_ADDR | a | size });
    };
    for k in 0..n {
        let e = unsafe { pd.add(k).read_volatile() };
        if e & PS != 0 {
            with(unsafe { pd.add(k) }, k * MIB2, PS);
            continue;
        }
        let t = p2v((e & super::paging::PTE_ADDR) as usize) as *mut u64;
        for i in 0..512 {
            with(unsafe { t.add(i) }, k * MIB2 + i * PGSIZE, 0);
        }
    }
}

/// 書けて走らせられるページがないかを、カーネルの表をぜんぶたどって見る (Linux の CONFIG_DEBUG_WX、ptdump_check_wx)。CPU がみな
/// 起きたあとに 1 度
pub fn check_wx() {
    let mut bad = (0, 0);
    walk(&raw const boot_pml4 as *const u64, 0, 0, true, true, &mut bad);
    walk(p2v(super::paging::empty_root()) as *const u64, 0, 0, true, true, &mut bad);
    match bad {
        (0, _) => println!("x86/mm: Checked W+X mappings: passed, no W+X pages found."),
        (n, va) => println!("x86/mm: Checked W+X mappings: FAILED, {} W+X pages found, the first at {:#x}", n, va),
    }
}

fn walk(t: *const u64, level: usize, va: usize, w: bool, x: bool, bad: &mut (usize, usize)) {
    let shift = 39 - 9 * level;
    for i in 0..512 {
        let e = unsafe { t.add(i).read_volatile() };
        if e & 1 == 0 {
            continue;
        }
        // 上の半分の番地は、48 ビットめから上もみな 1
        let va = if level == 0 && i >= 256 { usize::MAX << 48 } else { va } | i << shift;
        let (w, x) = (w && e & 2 != 0, x && e >> 63 == 0);
        if level < 3 && e & PS == 0 {
            walk(p2v((e & super::paging::PTE_ADDR) as usize) as *const u64, level + 1, va, w, x, bad);
        } else if w && x {
            if bad.0 == 0 {
                bad.1 = va;
            }
            bad.0 += 1 << (shift - 12);
        }
    }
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

/// カーネルのスタックの写し (Linux の VMAP_STACK。出し入れは kstack.rs): VMAP_VA の 256 GiB 先に、32 KiB ごとに 16 KiB のスタックを
/// 4 KiB のページで写し、あいだの 16 KiB は写さない (ガード)。あふれるとフォルトを積めずにダブルフォルトになり、別のスタック (IST)
/// で知らせる (trap.rs)。NVIDIA のドライバを入れたカーネルでは、どちらも 2 倍 (RM は深く、その途中で割り込みも受ける)
const KSTACK_SLOT: usize = 256;
pub const KSTACK_VA: usize = VMAP_VA + KSTACK_SLOT * GIB;
pub const KSTACK_SIZE: usize = if cfg!(aios_nvidia) { 32 } else { 16 } * 1024;
pub const KSTACK_STRIDE: usize = 2 * KSTACK_SIZE;

/// スタックの 4 KiB のページの属性: P | RW | A | D | NX。G はつけない: 外したとき、ほかの CPU が CR3 を書けば消えるように
/// (smpboot.rs の flush_kstacks)
pub fn kstack_attr() -> u64 {
    1 << 63 | 0x63
}

/// スタックの番地のはばの表 (kstack.rs) を PDPT につなぐ。最初のプロセスの前に 1 度
pub fn set_kstack_dirs(dirs: &[[u64; 512]; crate::kstack::DIRS]) {
    for (k, pd) in dirs.iter().enumerate() {
        set_vmap_slot(KSTACK_SLOT + k, pd.as_ptr() as usize);
    }
}

/// va がスタックの下のガードの中か (trap.rs のダブルフォルト)
pub fn is_guard(va: usize) -> bool {
    let k = va.wrapping_sub(KSTACK_VA - KSTACK_SIZE);
    k < crate::kstack::SPAN && k % KSTACK_STRIDE < KSTACK_SIZE
}

/// VMAP_VA の先の 1 GiB (slot 番目) に、PD のページ pd を置く。だれも使っていなかったところだけ
pub fn set_vmap_slot(slot: usize, pd: usize) {
    unsafe { (*(&raw mut boot_pdpt_vmap))[slot] = v2p(pd) as u64 | 3 };
}

/// [va, va + len) がカーネルのスタックかもしれないところ (カーネルの中の起動のスタック、物理メモリの写し、写したスタック) か:
/// バックトレースが読む前に (va はユーザーの入れた値のことがある: 足すとあふれる)
// [lockless]
pub fn is_stack(va: usize, len: usize) -> bool {
    let (a, b) = (&raw const _start as usize, &raw const __kernel_end as usize);
    va >= a && va - a + len <= b - a || va >= KBASE && va - KBASE + len <= phystop() || crate::kstack::contains(va, len)
}

/// [pa, pa + len) が通常のメモリとして写像してある範囲か
pub fn is_mapped_ram(pa: usize, len: usize) -> bool {
    // RAM の大きさがまだわからなければ、起動のときに写した分。わかったあとも、終わりの 2 MiB は残りまで写っている (BIOS は
    // ACPI の表を、RAM のすぐ後ろの「使えない」ところに置く)
    let limit = if PHYSTOP.val() == 0 { BOOT_RAM } else { phystop().next_multiple_of(MIB2) };
    pa.checked_add(len).is_some_and(|e| e <= limit)
}

pub const fn pg_round_up(a: usize) -> usize {
    (a + PGSIZE - 1) & !(PGSIZE - 1)
}
