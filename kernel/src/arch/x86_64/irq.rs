// 割り込み: CPU ごとの LAPIC (xAPIC か x2APIC) と、装置の線を受ける IOAPIC。古い 8259 は止める。
//
// 割り込みの番号はこのカーネルの中ではベクタに合わせる:
//   IOAPIC の GSI n = 0x30 + n (n は 96 まで)、MSI = 0x90 から、タイマ = 0xec、TLB を消す頼み = 0xfc、
//   CPU から CPU へ = 0xfd、空 = 0xff
// 機器の割り込みはすべて cpu0 に届ける。
use super::cpu::{MSR_APIC_BASE, MSR_TSC_DEADLINE, counter, cpuid, outb, per_pit, rdmsr, wrmsr};
use super::memlayout::{VMAP_VA, map_device};
use super::mmio;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

pub const SPURIOUS: u32 = 255;
pub const TIMER: u32 = 0xec;
/// CPU から CPU への割り込み
pub const IPI: u32 = 0xfd;
/// ほかの CPU に TLB を消させる (smpboot.rs の shootdown)
pub const TLB: u32 = 0xfc;
/// GSI 0 のベクタと、GSI の数
const GSI_BASE: u32 = 0x30;
const NR_GSI: u32 = 0x60;
/// MSI に使うベクタ
const MSI_BASE: u32 = GSI_BASE + NR_GSI;
const MSI_END: u32 = 0xe0;

/// ベクタごとに来た数 (/proc/stat の intr)
pub static COUNTS: [AtomicU64; SPURIOUS as usize] = [const { AtomicU64::new(0) }; SPURIOUS as usize];
/// GIC の LPI のようなものはない
pub static LPI_COUNTS: [AtomicU64; 0] = [];

/// claim の答えを数える (SPURIOUS は数えない)
// [lockless]
pub fn count(raw: u32) {
    if let Some(c) = COUNTS.get(raw as usize) {
        c.fetch_add(1, Ordering::Relaxed);
    }
}

// [lockless]
pub fn id(raw: u32) -> u32 {
    raw
}

/// ACPI の表の割り込みの番号 (GSI) を、このカーネルの番号に
pub fn from_gsi(gsi: u32) -> u32 {
    GSI_BASE + gsi
}

// ---- LAPIC ----
// レジスタは xAPIC の番地で呼ぶ。x2APIC は MSR の 0x800 + 番地 / 16

const LAPIC_ID: usize = 0x20;
const LAPIC_TPR: usize = 0x80;
const LAPIC_EOI: usize = 0xb0;
const LAPIC_SVR: usize = 0xf0;
const LAPIC_ICR: usize = 0x300;
const LAPIC_ICR_HI: usize = 0x310;
const LAPIC_LVT_TIMER: usize = 0x320;
const LAPIC_LVT_PC: usize = 0x340;
const LAPIC_LVT_LINT0: usize = 0x350;
const LAPIC_LVT_LINT1: usize = 0x360;
const LAPIC_LVT_ERROR: usize = 0x370;
const LAPIC_TIMER_INIT: usize = 0x380;
const LAPIC_TIMER_CUR: usize = 0x390;
const LAPIC_TIMER_DIV: usize = 0x3e0;
const MASKED: u32 = 1 << 16;
const LVT_DEADLINE: u32 = 2 << 17;

/// xAPIC のレジスタを写したところ (x2APIC なら 0)
static LAPIC: AtomicUsize = AtomicUsize::new(0);
static X2APIC: AtomicBool = AtomicBool::new(false);
/// タイマが TSC の値で待てるか。でなければ、LAPIC のタイマの速さ (Hz)
static DEADLINE: AtomicBool = AtomicBool::new(false);
static LAPIC_HZ: AtomicU64 = AtomicU64::new(0);

// [lockless]
fn rd(off: usize) -> u32 {
    if X2APIC.load(Ordering::Relaxed) { rdmsr(0x800 + (off >> 4) as u32) as u32 } else { mmio::r32(LAPIC.load(Ordering::Relaxed) + off) }
}

// [lockless]
fn wr(off: usize, v: u32) {
    if X2APIC.load(Ordering::Relaxed) {
        wrmsr(0x800 + (off >> 4) as u32, v as u64);
    } else {
        mmio::w32(LAPIC.load(Ordering::Relaxed) + off, v);
    }
}

/// この CPU の LAPIC を使えるように
fn lapic_init() {
    let base = rdmsr(MSR_APIC_BASE);
    wrmsr(MSR_APIC_BASE, base | 1 << 11 | if X2APIC.load(Ordering::Relaxed) { 1 << 10 } else { 0 });
    wr(LAPIC_TPR, 0);
    wr(LAPIC_LVT_TIMER, MASKED);
    wr(LAPIC_LVT_LINT0, MASKED);
    // NMI の線
    wr(LAPIC_LVT_LINT1, 4 << 8);
    wr(LAPIC_LVT_ERROR, MASKED);
    wr(LAPIC_SVR, 1 << 8 | SPURIOUS);
    wr(LAPIC_TIMER_DIV, 0xb);
    wr(LAPIC_EOI, 0);
}

/// この CPU の計数器があふれたら、NMI に (hardlockup.rs)
pub fn counter_nmi() {
    wr(LAPIC_LVT_PC, 4 << 8);
}

/// 2 つめからの CPU
pub fn init_cpu() {
    lapic_init();
}

/// この CPU で CPU 間の割り込みを受ける (LAPIC を使えるようにすれば、いつも受ける)
pub fn enable_ipi() {}

/// CPU (APIC ID) に割り込みを送る
pub fn send_ipi(target: usize) {
    icr(target as u32, IPI);
}

/// CPU (smp の番号) に NMI を送る: 割り込みを止めていても届く。受けた CPU はもどらない (trap_fatal)
pub fn send_nmi(cpu: usize) {
    const NMI: u32 = 4 << 8 | 1 << 14;
    icr(crate::smp::target(cpu) as u32, NMI);
}

/// ほかの CPU をみな止める (カーネルが落ちたとき。Linux の smp_send_stop)。止めたら true
pub fn stop_others() -> bool {
    for c in (0..crate::smp::online()).filter(|&c| c != crate::smp::id()) {
        send_nmi(c);
    }
    crate::lastwords::spin_ns(10_000_000);
    true
}

/// ICR に書く: target へ、下の 32 ビットが v
// [lockless]
pub fn icr(target: u32, v: u32) {
    super::cpu::smp_mb();
    if X2APIC.load(Ordering::Relaxed) {
        // x2APIC の MSR への書きこみは、前の書きこみが見えるのを待たない。mfence だけでもたりない (Linux の weak_wrmsr_fence)
        unsafe { core::arch::asm!("lfence", options(nostack, preserves_flags)) };
        wrmsr(0x830, (target as u64) << 32 | v as u64);
    } else {
        let f = super::cpu::intr_save();
        while rd(LAPIC_ICR) & 1 << 12 != 0 {
            core::hint::spin_loop();
        }
        wr(LAPIC_ICR_HI, target << 24);
        wr(LAPIC_ICR, v);
        super::cpu::intr_restore(f);
    }
}

/// カウンタが at になったら鳴らす (過ぎていれば、すぐ)
pub fn timer_arm(at: u64) {
    if DEADLINE.load(Ordering::Relaxed) {
        // xAPIC の LVT の書きこみ (MMIO) より後に
        super::cpu::smp_mb();
        wrmsr(MSR_TSC_DEADLINE, at.max(1));
    } else {
        let d = at.saturating_sub(counter()) as u128 * LAPIC_HZ.load(Ordering::Relaxed) as u128 / super::cpu::counter_freq().max(1) as u128;
        wr(LAPIC_TIMER_INIT, d.clamp(1, u32::MAX as u128) as u32);
    }
}

pub fn timer_off() {
    if DEADLINE.load(Ordering::Relaxed) {
        wrmsr(MSR_TSC_DEADLINE, 0);
    } else {
        wr(LAPIC_TIMER_INIT, 0);
    }
}

// ---- IOAPIC ----

const MAX_IOAPIC: usize = 8;
/// (レジスタを写したところ、はじめの GSI、線の数)
static IOAPICS: crate::cell::Early<[(usize, u32, u32); MAX_IOAPIC]> = crate::cell::Early::new([(0, 0, 0); MAX_IOAPIC]);
/// GSI ごとの、線の形 (IOAPIC の RTE の 13 ビットめ: 下で来る、15 ビットめ: レベル)。はじめは PCI のもの (下、レベル)、
/// ISA の 16 本は上、エッジ
static SHAPE: [AtomicU32; NR_GSI as usize] = [const { AtomicU32::new(LOW | LEVEL) }; NR_GSI as usize];
/// ISA の割り込みの番号から GSI
static ISA: [AtomicU32; 16] = [const { AtomicU32::new(0) }; 16];
const LOW: u32 = 1 << 13;
const LEVEL: u32 = 1 << 15;

fn io_rd(base: usize, r: u32) -> u32 {
    mmio::w32(base, r);
    mmio::r32(base + 0x10)
}

fn io_wr(base: usize, r: u32, v: u32) {
    mmio::w32(base, r);
    mmio::w32(base + 0x10, v);
}

fn ioapic_of(gsi: u32) -> Option<(usize, u32)> {
    IOAPICS.get().iter().find(|a| a.0 != 0 && (a.1..a.1 + a.2).contains(&gsi)).map(|a| (a.0, gsi - a.1))
}

fn ioapic_init() {
    let (io, over) = super::tables::madt();
    for (k, a) in io.iter().take(MAX_IOAPIC).enumerate() {
        let Some(va) = map_device(a.0 as usize, 0x20) else { continue };
        let n = (io_rd(va, 1) >> 16 & 0xff) + 1;
        for i in 0..n {
            io_wr(va, 0x10 + i * 2, MASKED);
        }
        IOAPICS.get_mut()[k] = (va, a.1, n);
        println!("irq: ioapic [mem {:#010x}], GSI {}-{}", a.0, a.1, a.1 + n - 1);
    }
    for i in 0..16 {
        SHAPE[i].store(0, Ordering::Relaxed);
    }
    for (n, s) in ISA.iter().enumerate() {
        s.store(n as u32, Ordering::Relaxed);
    }
    for o in over.iter().filter(|o| o.gsi < NR_GSI && o.isa < 16) {
        SHAPE[o.gsi as usize].store(shape(o.flags, true), Ordering::Relaxed);
        ISA[o.isa as usize].store(o.gsi, Ordering::Relaxed);
    }
}

/// MADT の flags (0〜1: 線の向き、2〜3: 受けかた。0 はバスの決まり) から
fn shape(flags: u16, isa: bool) -> u32 {
    let low = match flags & 3 {
        1 => false,
        3 => true,
        _ => !isa,
    };
    let level = match flags >> 2 & 3 {
        1 => false,
        3 => true,
        _ => !isa,
    };
    (if low { LOW } else { 0 }) | (if level { LEVEL } else { 0 })
}

/// ISA の割り込み n の番号。線の向きは表のとおりで、レベルで受ける (uart)
pub fn isa_level(n: u32) -> u32 {
    let gsi = ISA[n as usize].load(Ordering::Relaxed);
    if let Some(s) = SHAPE.get(gsi as usize) {
        s.fetch_or(LEVEL, Ordering::Relaxed);
    }
    from_gsi(gsi)
}

/// 番号 id をエッジで受ける。有効にする (request) 前に
pub fn set_edge(id: u32) {
    if let Some(s) = id.checked_sub(GSI_BASE).and_then(|g| SHAPE.get(g as usize)) {
        s.store(0, Ordering::Relaxed);
    }
}

/// 番号 id の線は上で来る。有効にする (request) 前に
pub fn set_high(id: u32) {
    if let Some(s) = id.checked_sub(GSI_BASE).and_then(|g| SHAPE.get(g as usize)) {
        s.fetch_and(!LOW, Ordering::Relaxed);
    }
}

/// この CPU の APIC ID
fn apic_id() -> u32 {
    let v = rd(LAPIC_ID);
    if X2APIC.load(Ordering::Relaxed) { v } else { v >> 24 }
}

/// 割り込みを有効にする。IOAPIC のものは cpu0 (起動のときに呼ぶ CPU) へ
pub fn enable(id: u32) {
    if id == TIMER {
        wr(LAPIC_LVT_TIMER, TIMER | if DEADLINE.load(Ordering::Relaxed) { LVT_DEADLINE } else { 0 });
        return;
    }
    let Some(gsi) = id.checked_sub(GSI_BASE).filter(|&g| g < NR_GSI) else { return };
    let Some((base, i)) = ioapic_of(gsi) else {
        println!("irq: no ioapic for GSI {}", gsi);
        return;
    };
    io_wr(base, 0x11 + i * 2, apic_id() << 24);
    io_wr(base, 0x10 + i * 2, id | SHAPE[gsi as usize].load(Ordering::Relaxed));
}

/// いま来ている割り込み (trap.rs が、入ったベクタを CPU ごとに置いている)
pub fn claim() -> u32 {
    super::trap::vector()
}

pub fn complete(id: u32) {
    if id != SPURIOUS {
        wr(LAPIC_EOI, 0);
    }
}

// ---- MSI ----

static MSI_NEXT: AtomicU32 = AtomicU32::new(MSI_BASE);

/// MSI の割り込みを n 個つづけてとる: 答えは装置が書く番地 (物理)、はじめの書く値、はじめの番号 (k 番目の口は値 + k、
/// 番号 + k)。cpu0 に届ける。足りなければ None
pub fn msi_alloc(_dev: u32, n: u32) -> Option<(u64, u32, u32)> {
    // 1 つの MSI で n 個を使う装置は、値の下のビットに番号を書くので、n を 2 のべきにそろえる
    let align = n.next_power_of_two();
    let at = |v: u32| v.next_multiple_of(align);
    let v = MSI_NEXT.try_update(Ordering::AcqRel, Ordering::Acquire, |v| (n != 0 && at(v) + n <= MSI_END).then(|| at(v) + n)).ok()?;
    let first = at(v);
    Some((0xfee0_0000 | (apic_id() as u64) << 12, first, first))
}

// ---- 起動 ----

pub fn init() {
    // 8259 の番号をずらして (割り込みの番号が例外に重ならないように) みな止める
    for (port, v) in [(0x20, 0x11), (0xa0, 0x11), (0x21, 0x20), (0xa1, 0x28), (0x21, 4), (0xa1, 2), (0x21, 1), (0xa1, 1), (0x21, 0xff), (0xa1, 0xff)] {
        outb(port, v);
    }
    let base = rdmsr(MSR_APIC_BASE);
    let c = cpuid(1, 0)[2];
    // ファームウェアが x2APIC にしていればそのまま。ハイパーバイザーの中でも x2APIC (MMIO の命令を真似しなくてよい)
    let x2 = base & 1 << 10 != 0 || c & 1 << 21 != 0 && c >> 31 != 0;
    X2APIC.store(x2, Ordering::Relaxed);
    if !x2 {
        LAPIC.store(map_device((base & 0x000f_ffff_ffff_f000) as usize, 4096).unwrap_or(VMAP_VA), Ordering::Relaxed);
    }
    lapic_init();
    if c & 1 << 24 != 0 {
        DEADLINE.store(true, Ordering::Relaxed);
    } else {
        // LAPIC のタイマを PIT で測る (下へ数える。1 で割る)
        wr(LAPIC_TIMER_INIT, u32::MAX);
        let d = per_pit(10, || (u32::MAX - rd(LAPIC_TIMER_CUR)) as u64);
        wr(LAPIC_TIMER_INIT, 0);
        LAPIC_HZ.store((d * 100).max(1), Ordering::Relaxed);
    }
    println!(
        "irq: {} (id {}), timer {}",
        if x2 { "x2apic" } else { "xapic" },
        apic_id(),
        if DEADLINE.load(Ordering::Relaxed) { "tsc-deadline" } else { "one-shot" }
    );
    ioapic_init();
}
