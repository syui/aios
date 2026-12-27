// 2 つめからの CPU を起こす (INIT と SIPI) のと、ほかの CPU の TLB を消させるところ
//
// 起きた CPU は 16 ビットの、下の 1 MiB の中から走る。そこに踏み台 (ap_tramp) を写しておき、保護モード、64 ビットと上がって、
// boot.rs のページ表 (4 GiB より下にある) で上のアドレスの ap_entry へ跳ぶ。1 つずつ起こすので、踏み台も番号の渡しかたも 1 組
use super::cpu::{MSR_TSC_ADJUST, counter, counter_freq, counter_sync, cpu_id, cpuid, has_leaf, rdmsr, wrmsr};
use super::irq::{TLB, icr};
use super::memlayout::{p2v, v2p};
use super::trap::tlb;
use crate::spinlock::SpinLock;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

core::arch::global_asm!(
    r#"
.section .rodata
.balign 16
.code16
ap_tramp:
    cli
    cld
    movw    %cs, %ax
    movw    %ax, %ds
    xorl    %ebx, %ebx
    movw    %ax, %bx
    shll    $4, %ebx                // 踏み台の番地
    lgdtl   (ap_gdt_ptr - ap_tramp)
    movl    $0x11, %eax             // PE | ET (INIT のあとの CD と NW は落とす)
    movl    %eax, %cr0
    ljmpl   *(ap_far32 - ap_tramp)
.code32
ap_tramp32:
    movw    $0x18, %ax
    movw    %ax, %ds
    movw    %ax, %es
    movw    %ax, %ss
    movl    %cr4, %eax
    orl     $0x20, %eax             // PAE
    movl    %eax, %cr4
    movl    (ap_cr3 - ap_tramp)(%ebx), %eax
    movl    %eax, %cr3
    movl    $0xc0000080, %ecx       // EFER
    rdmsr
    orl     $0x901, %eax            // NXE | LME | SCE
    wrmsr
    movl    %cr0, %eax
    orl     $0x80000001, %eax       // PG | PE
    movl    %eax, %cr0
    ljmpl   *(ap_far64 - ap_tramp)(%ebx)
.code64
ap_tramp64:
    movabsq $ap_entry, %rax
    jmpq    *%rax
.balign 8
ap_gdt:
    .quad   0
    .quad   0x00cf9b000000ffff      // 0x08: 32 ビットのコード
    .quad   0x00af9b000000ffff      // 0x10: 64 ビットのコード
    .quad   0x00cf93000000ffff      // 0x18: データ
// ここから下の番地は、写すときに start が入れる
ap_gdt_ptr:
    .short  31
    .long   0
.balign 4
ap_far32:
    .long   0
    .short  0x08
.balign 4
ap_far64:
    .long   0
    .short  0x10
.balign 4
ap_cr3:
    .long   0
ap_tramp_end:

.section .text
ap_entry:
    movq    ap_stack(%rip), %rsp
    xorl    %ebp, %ebp
    call    ap_main
"#,
    options(att_syntax)
);

unsafe extern "C" {
    static ap_tramp: u8;
    static ap_tramp32: u8;
    static ap_tramp64: u8;
    static ap_gdt: u8;
    static ap_gdt_ptr: u8;
    static ap_far32: u8;
    static ap_far64: u8;
    static ap_cr3: u8;
    static ap_tramp_end: u8;
    static boot_pml4: [AtomicU64; 512];
    static boot_pdpt_id: [AtomicU64; 512];
    static boot_pd_id: [AtomicU64; 512];
    /// smp.rs: STACK_SIZE ずつ
    static secondary_stacks: u8;
}

/// これから起きる CPU のスタックの天辺 (ap_entry が読む) と、番号
#[unsafe(no_mangle)]
static ap_stack: AtomicUsize = AtomicUsize::new(0);
static AP_CPU: AtomicUsize = AtomicUsize::new(0);
/// 起きて ap_main まで来た CPU の番号
static AP_UP: AtomicUsize = AtomicUsize::new(0);
/// cpu0 の TSC_ADJUST (起きた CPU も同じに: ファームウェアが CPU ごとにちがう値を残すことがある)
static TSC_ADJUST: AtomicU64 = AtomicU64::new(0);
/// 踏み台のページ (物理。0 はまだ)
static TRAMP: AtomicUsize = AtomicUsize::new(0);

/// us マイクロ秒、回って待つ
fn udelay(us: u64) {
    let end = counter() + counter_freq() / 1_000_000 * us;
    while counter() < end {
        core::hint::spin_loop();
    }
}

/// us マイクロ秒までに cond が真になるか
fn within(us: u64, cond: impl Fn() -> bool) -> bool {
    let end = counter() + counter_freq() / 1_000_000 * us;
    while !cond() {
        if counter() > end {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// 踏み台を、下の 640 KiB の使えるページ (0x8000 から) に写す。そのページだけを 1:1 で、読むのと走らせるのだけに写す表も作る (つなぐのは、
/// 起こすあいだだけ: start)
fn trampoline() -> Option<usize> {
    let pa = match TRAMP.load(Ordering::Relaxed) {
        0 => super::memlayout::low_page()?,
        p => return Some(p),
    };
    let base = &raw const ap_tramp as usize;
    let at = |s: *const u8| p2v(pa) + (s as usize - base);
    let put = |s: *const u8, v: usize| unsafe { core::ptr::write_unaligned(at(s) as *mut u32, v as u32) };
    unsafe {
        core::ptr::copy_nonoverlapping(base as *const u8, p2v(pa) as *mut u8, &raw const ap_tramp_end as usize - base);
        put((&raw const ap_gdt_ptr).add(2), pa + (&raw const ap_gdt as usize - base));
        put(&raw const ap_far32, pa + (&raw const ap_tramp32 as usize - base));
        put(&raw const ap_far64, pa + (&raw const ap_tramp64 as usize - base));
        put(&raw const ap_cr3, v2p(&raw const boot_pml4 as usize));
        // 起動のときに走っていたところの 1:1 (boot.rs。memlayout::protect が外した) の表を使いまわす
        let pt = crate::kalloc::alloc()? as *mut u64;
        *pt.add(pa >> 12) = pa as u64 | 0x21;
        for e in boot_pd_id.iter().chain(&boot_pdpt_id) {
            e.store(0, Ordering::Relaxed);
        }
        boot_pd_id[0].store(v2p(pt as usize) as u64 | 3, Ordering::Relaxed);
        boot_pdpt_id[0].store(v2p(&raw const boot_pd_id as usize) as u64 | 3, Ordering::Relaxed);
    }
    if has_leaf(7) && cpuid(7, 0)[1] & 1 << 1 != 0 {
        TSC_ADJUST.store(rdmsr(MSR_TSC_ADJUST), Ordering::Relaxed);
    }
    TRAMP.store(pa, Ordering::Relaxed);
    Some(pa)
}

/// cpu 番めの CPU (APIC ID) を起こし、カーネルに入るまで待つ。来なければ、INIT で止めておく
pub fn start(cpu: usize, apic: u64, _method: Option<&str>, _release: Option<u64>) -> Result<(), i64> {
    const INIT: u32 = 0x4500;
    const STARTUP: u32 = 0x4600;
    let pa = trampoline().ok_or(-12)?;
    // 踏み台の 1:1 の写しは、ここにいるあいだだけ
    let low = |e: u64| {
        unsafe { boot_pml4[0].store(e, Ordering::SeqCst) };
        super::paging::flush_all_local();
    };
    low(v2p(&raw const boot_pdpt_id as usize) as u64 | 3);
    ap_stack.store(&raw const secondary_stacks as usize + (cpu + 1) * crate::smp::STACK_SIZE, Ordering::Relaxed);
    AP_CPU.store(cpu, Ordering::SeqCst);
    let up = || AP_UP.load(Ordering::Acquire) == cpu;
    // INIT は 1 度だけ。いまの CPU は、そのあと待たなくてよい (Linux の smp_quirk_init_udelay)。来なければ送りなおすのは SIPI で
    // (もう走っている CPU は見ない)、あとは 10 秒待つ (Linux の cpuhp_wait_for_sync_state)。INIT を送りなおすと、遅れていただけの
    // CPU (混んだ機械の上の VM) をやりなおさせてしまう: 前の回の印を見て踏み台の写しを外すと、三重フォルトで機械がリセットされる
    icr(apic as u32, INIT);
    udelay(10);
    for wait in [50_000, 10_000_000] {
        icr(apic as u32, STARTUP | (pa >> 12) as u32);
        if within(wait, up) {
            low(0);
            warp(cpu);
            return Ok(());
        }
    }
    icr(apic as u32, INIT);
    low(0);
    Err(-110)
}

#[unsafe(no_mangle)]
extern "C" fn ap_main() -> ! {
    let cpu = AP_CPU.load(Ordering::SeqCst);
    super::trap::init_cpu(cpu);
    super::cpu::init();
    super::microcode::load(false);
    super::cpuvuln::init_cpu();
    if has_leaf(7) && cpuid(7, 0)[1] & 1 << 1 != 0 {
        let want = TSC_ADJUST.load(Ordering::Relaxed);
        if rdmsr(MSR_TSC_ADJUST) != want {
            wrmsr(MSR_TSC_ADJUST, want);
        }
    }
    AP_UP.store(cpu, Ordering::Release);
    warp(cpu);
    crate::smp::secondary_main(cpu)
}

/// 2 つの CPU の TSC がそろっているか (Linux の check_tsc_warp): かわるがわる読んで、前に読まれたものより戻っていないか。
/// 起こすほうと起きたほうの両方が呼ぶ
fn warp(cpu: usize) {
    const ROUNDS: usize = 2000;
    static MEET: AtomicUsize = AtomicUsize::new(0);
    // (前に読まれた値、戻った大きさ)。読んで比べるのを、ひとつづきに
    static LAST: SpinLock<(u64, u64)> = SpinLock::new((0, 0));
    let meet = |n: usize| {
        MEET.fetch_add(1, Ordering::SeqCst);
        while MEET.load(Ordering::SeqCst) < n {
            core::hint::spin_loop();
        }
    };
    // 1 つの CPU につき 4 回 (両方が、はじめとおわりに) 会う
    let at = (cpu - 1) * 4;
    meet(at + 2);
    for _ in 0..ROUNDS {
        let mut l = LAST.lock();
        let t = counter_sync();
        l.1 = l.1.max(l.0.saturating_sub(t));
        l.0 = t;
    }
    meet(at + 4);
    if cpu_id() == 0 {
        let b = core::mem::replace(&mut LAST.lock().1, 0);
        if b != 0 {
            println!("smp: the TSC of cpu{} and cpu0 differ by {} cycles", cpu, b);
        }
    }
}

// ---- ほかの CPU の TLB ----
// x86 には、ほかの CPU の TLB を消させる命令がない。割り込みで頼んで待つと、このカーネルでは固まりあう: カーネルは割り込みを
// 止めて走るので、大きなロックを待つ CPU は、ロックを持って待っている CPU の頼みを受けられない。そこで、カーネルの中の CPU は
// 待たない。カーネルはユーザーのページを、いつも物理メモリの写しのほうで触るので、ユーザーの TLB が古くてもかまわず、ユーザーへ
// 戻る前に自分で消せばよい (trap.rs の trap_ret)。待つのは、ユーザーで走っている (割り込みを受けられる) CPU だけ:
//   頼むほう  消すページ (pages) を書く → need を増やす → user を読む: 1 なら割り込みを送り、カーネルに入る (user が 0 になる) か消す (done) まで待つ
//   戻るほう  user を 1 にする → need を読む: done とちがえば、消すページ (pages) を取って消す。空なら、みな消す
// どちらも、書いてから読むあいだをロックつきの命令で守るので、かならずどちらかが相手を見る。user を 0 にする書きこみは、その前の
// ユーザーの読み書きより後に見える (TSO) ので、0 と見えたら、古い写しへの書きこみは終わっている

/// 頼みの通し番号
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// 消すページ: はじめのページの番号 << 8 | 数 (32 まで) か、ALL。1 ページずつなら、相手の TLB のほかのものは残る (Linux の
/// flush_tlb_mm_range と tlb_single_page_flush_ceiling の 33)。みな消させると、スレッドの 1 つが munmap や
/// madvise するたびに、ほかの CPU で走っているスレッドは、使っている番地をみな引きなおす
pub const ALL: u64 = 1 << 63;
const FEW: usize = 32;

/// vas (どんな順でも) を含む幅。広ければ ALL。KPTI のときは、ユーザーの PCID のものを消す命令がちがうので、みな
// [lockless]
pub fn pages(vas: &[usize]) -> u64 {
    let (Some(lo), Some(hi)) = (vas.iter().min(), vas.iter().max()) else { return ALL };
    let (lo, n) = (lo >> 12, (hi >> 12) - (lo >> 12) + 1);
    if n > FEW || lo >> 36 != 0 || super::pti::on() { ALL } else { (lo as u64) << 8 | n as u64 }
}

/// CPU c の消すページに what を足す。まだ取っていない頼みがあれば、みなに。番号 (EPOCH) は、頼む CPU のみなに書いたあとで取る:
/// 相手は need を読んでからページを取るので、番号が e より後の頼みを済ませた相手は、これも済ませている。先に番号を取ると、
/// 同時に頼んだ後の番号の CPU のページだけが消えて、done がこちらの番号も追いこし、こちらのページが残る
// [lockless]
fn add(c: usize, what: u64) {
    let t = tlb(c);
    if what == ALL || t.pages.compare_exchange(0, what, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        t.pages.store(ALL, Ordering::SeqCst);
    }
}

/// root を載せているほかの CPU に、ユーザーの TLB から what (pages か ALL) を消させる。もどったら、どの CPU のユーザーのプログラムも古い写しを
/// 使わない。PTE を書いたあとで呼ぶ
// [lockless]
pub fn shootdown(root: usize, what: u64) {
    let n = crate::smp::online();
    if n == 1 {
        return;
    }
    let me = cpu_id();
    let mut on = 0u64;
    for c in (0..n).filter(|&c| c != me && crate::vm::may_be_loaded(c, root)) {
        add(c, what);
        on |= 1 << c;
    }
    if on == 0 {
        return;
    }
    let e = EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    let mut wait = 0u64;
    for c in (0..n).filter(|&c| on >> c & 1 != 0) {
        tlb(c).need.fetch_max(e, Ordering::SeqCst);
        if tlb(c).user.load(Ordering::SeqCst) != 0 {
            icr(crate::smp::target(c) as u32, TLB);
            wait |= 1 << c;
        }
    }
    let mut w = crate::lastwords::Wait::new();
    while wait != 0 {
        for c in 0..n {
            if wait >> c & 1 != 0 && (tlb(c).user.load(Ordering::SeqCst) == 0 || tlb(c).done.load(Ordering::SeqCst) >= e) {
                wait &= !(1 << c);
            }
        }
        w.spin();
    }
}

// ---- 外したページ表のページ ----
// ページとちがって、ページ表のページは、カーネルの中の CPU もたどりうる (投機で。たどると、触れた印を書くことがある)。なので
// shootdown のあとも、その表を載せている CPU がみな消し終わるまでは返さない。外した表の中身は 0 なので、つなぐのに中を使う
// (下のビットが 0 の値は、たどっても「ない」になる)

/// 返すのを待っているページのつながりの頭と、その数
static LIMBO: SpinLock<usize> = SpinLock::new(0);
static LIMBO_N: AtomicUsize = AtomicUsize::new(0);

/// cpu が e までの頼みを済ませたか: 済んだか、頼みがたまっていないか、どの表も載せていない
// [lockless]
fn passed(cpu: usize, e: u64) -> bool {
    let done = tlb(cpu).done.load(Ordering::SeqCst);
    done >= e || tlb(cpu).need.load(Ordering::SeqCst) == done || crate::vm::may_be_loaded(cpu, 0)
}

/// カーネルのスタックを外した (項目を 0 にした) あと: どの CPU にも、ユーザーへ戻る前か、ほかの表を載せるときに消すように頼む
/// (スタックの写しには G がないので、ユーザーの TLB といっしょに消える)。大きなロックを待つ CPU があるかもしれないので、
/// 待たない。済んだかは kstacks_flushed に、この番号で
pub fn flush_kstacks() -> u64 {
    for c in 0..crate::smp::online() {
        add(c, ALL);
    }
    let e = EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    for c in 0..crate::smp::online() {
        tlb(c).need.fetch_max(e, Ordering::SeqCst);
    }
    super::paging::flush_all_local();
    e
}

/// flush_kstacks のときに外したスタックの写しが、どの CPU にももうないか。大きなロックを持って (どの表も載せていない CPU は、
/// 次にスレッドを走らせる前に CR3 を書くので、それまでスタックには触らない)
pub fn kstacks_flushed(e: u64) -> bool {
    (0..crate::smp::online()).all(|c| passed(c, e))
}

/// 外して shootdown したページ表のページを返す
// [lockless]
pub fn retire_table(page: *mut u8) {
    let me = cpu_id();
    let e = (0..crate::smp::online()).filter(|&c| c != me && !passed(c, u64::MAX)).map(|c| tlb(c).need.load(Ordering::SeqCst)).max();
    let Some(e) = e else { return crate::kalloc::free(page) };
    let w = page as *mut u64;
    let mut head = LIMBO.lock();
    unsafe {
        core::ptr::write_volatile(w, *head as u64);
        core::ptr::write_volatile(w.add(1), e << 1);
    }
    *head = page as usize;
    LIMBO_N.fetch_add(1, Ordering::Relaxed);
}

/// 待っていたページのうち、みなが消し終わったものを返す (vm::free_deferred から)
// [lockless]
pub fn free_retired() {
    if LIMBO_N.load(Ordering::Relaxed) == 0 {
        return;
    }
    // この CPU にたまっている頼みは、ここで
    super::paging::flush_all_local();
    let Some(mut head) = LIMBO.try_lock() else { return };
    let n = crate::smp::online();
    let mut at = core::mem::replace(&mut *head, 0);
    while at != 0 {
        let w = at as *mut u64;
        let (next, e) = unsafe { (*w as usize, *w.add(1) >> 1) };
        if (0..n).all(|c| passed(c, e)) {
            LIMBO_N.fetch_sub(1, Ordering::Relaxed);
            crate::kalloc::free(at as *mut u8);
        } else {
            unsafe { core::ptr::write_volatile(w, *head as u64) };
            *head = at;
        }
        at = next;
    }
}
