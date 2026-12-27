// CPU の短い命令: 順番を守らせるもの、待つ・起こす、割り込みを止める、時計、CPU の番号、スレッドの TLS、あるかを聞くもの、
// MSR と I/O ポート
use core::arch::asm;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, compiler_fence};

// ---- MSR、制御レジスタ、CPUID、I/O ポート ----

pub const MSR_APIC_BASE: u32 = 0x1b;
pub const MSR_TSC_ADJUST: u32 = 0x3b;
pub const MSR_TSC_DEADLINE: u32 = 0x6e0;
pub const MSR_PAT: u32 = 0x277;
pub const MSR_STAR: u32 = 0xc000_0081;
pub const MSR_LSTAR: u32 = 0xc000_0082;
pub const MSR_CSTAR: u32 = 0xc000_0083;
pub const MSR_FMASK: u32 = 0xc000_0084;
pub const MSR_FS_BASE: u32 = 0xc000_0100;
pub const MSR_GS_BASE: u32 = 0xc000_0101;
pub const MSR_KERNEL_GS_BASE: u32 = 0xc000_0102;
const MSR_TSC_AUX: u32 = 0xc000_0103;
const MSR_AMD_DE_CFG: u32 = 0xc001_1029;

// [lockless]
pub fn rdmsr(n: u32) -> u64 {
    let (lo, hi): (u32, u32);
    unsafe { asm!("rdmsr", in("ecx") n, out("eax") lo, out("edx") hi, options(nostack, preserves_flags)) };
    (hi as u64) << 32 | lo as u64
}

// [lockless]
pub fn wrmsr(n: u32, v: u64) {
    unsafe { asm!("wrmsr", in("ecx") n, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack, preserves_flags)) };
}

/// CPUID の葉 leaf、下の葉 sub: [eax, ebx, ecx, edx]
// [lockless]
pub fn cpuid(leaf: u32, sub: u32) -> [u32; 4] {
    let r = core::arch::x86_64::__cpuid_count(leaf, sub);
    [r.eax, r.ebx, r.ecx, r.edx]
}

/// CPUID の葉 leaf があるか (0 からと 0x8000_0000 からの、それぞれの上限)
pub fn has_leaf(leaf: u32) -> bool {
    cpuid(leaf & 0x8000_0000, 0)[0] >= leaf
}

// [lockless]
pub fn inb(port: u16) -> u8 {
    let v: u8;
    unsafe { asm!("in al, dx", in("dx") port, out("al") v, options(nomem, nostack, preserves_flags)) };
    v
}

// [lockless]
pub fn outb(port: u16, v: u8) {
    unsafe { asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack, preserves_flags)) };
}

pub fn outw(port: u16, v: u16) {
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") v, options(nomem, nostack, preserves_flags)) };
}

pub fn inw(port: u16) -> u16 {
    let v: u16;
    unsafe { asm!("in ax, dx", in("dx") port, out("ax") v, options(nomem, nostack, preserves_flags)) };
    v
}

/// I/O ポートがあるか (AML の SystemIO)
pub const HAS_PORTS: bool = true;

/// ポートを w バイトの幅で読む・書く (w は 1、2、4: Linux の acpi_os_read_port と acpi_os_write_port)
pub fn port_in(port: u16, w: u32) -> u64 {
    match w {
        1 => inb(port) as u64,
        2 => inw(port) as u64,
        _ => {
            let v: u32;
            unsafe { asm!("in eax, dx", in("dx") port, out("eax") v, options(nomem, nostack, preserves_flags)) };
            v as u64
        }
    }
}

pub fn port_out(port: u16, w: u32, v: u64) {
    match w {
        1 => outb(port, v as u8),
        2 => outw(port, v as u16),
        _ => unsafe { asm!("out dx, eax", in("dx") port, in("eax") v as u32, options(nomem, nostack, preserves_flags)) },
    }
}

// ---- 順番 ----
// x86 は TSO: 通常のメモリの読みどうし、書きどうしは順番のまま。コンパイラに入れかえさせないだけでよい。書いてから読むもの
// だけ mfence

/// 書いたものを、装置に知らせる前に見えるようにする (Linux の wmb)
#[inline(always)]
pub fn wmb() {
    unsafe { asm!("sfence", options(nostack, preserves_flags)) };
}

/// 装置が書いた印を見てから、中身を読む (Linux の dma_rmb)
#[inline(always)]
pub fn dma_rmb() {
    compiler_fence(Ordering::SeqCst);
}

/// SeqCst の store (xchg) は、それだけで、そのあとの読みより先 (cell::StoreMb)
#[inline(always)]
// [lockless]
pub fn after_store() {}

/// ほかの CPU とのあいだで、前の読み書きを後ろのものより先に (Linux の smp_mb)
#[inline(always)]
// [lockless]
pub fn smp_mb() {
    unsafe { asm!("mfence", options(nostack, preserves_flags)) };
}

/// ほかの CPU とのあいだで、前に書いたものを後ろに書くものより先に (Linux の smp_wmb)
#[inline(always)]
// [lockless]
pub fn smp_wmb() {
    compiler_fence(Ordering::SeqCst);
}

/// ここまでの命令の結果を、つぎの命令から効かせる (sti のすぐあとの 1 命令は割り込みを受けないので、ここで受ける)
#[inline(always)]
pub fn isync() {
    unsafe { asm!("nop", options(nostack, preserves_flags)) };
}

// ---- 待つ、起こす ----

/// [va, va + len) を、キャッシュから RAM まで書き出す
pub fn flush_dcache(va: usize, len: usize) {
    for a in (va & !63..va + len).step_by(64) {
        unsafe { asm!("clflush [{}]", in(reg) a, options(nostack, preserves_flags)) };
    }
    unsafe { asm!("mfence", options(nostack, preserves_flags)) };
}

/// wait_event が 1 µs ほどになる回数 (pause は 0.1 µs より短い)
pub const WAIT_LOOKS: u32 = 16;

/// ほかの CPU を待って回るあいだの 1 回 (aarch64 の wfe のように眠るものはない)
#[inline(always)]
// [lockless]
pub fn wait_event() {
    unsafe { asm!("pause", options(nomem, nostack, preserves_flags)) };
}

/// wait_event で休んでいる CPU を起こす (眠らないので、なにもしない)
#[inline(always)]
// [lockless]
pub fn send_event() {
    compiler_fence(Ordering::SeqCst);
}

/// 先に読んだ命令を捨てる (membarrier の SYNC_CORE)。sysret で戻るとそのままなので、順番をそろえる命令 (CR3 の書きこみ) で
#[inline(always)]
// [lockless]
pub fn sync_core() {
    unsafe { asm!("mov {t}, cr3", "mov cr3, {t}", t = out(reg) _, options(nostack, preserves_flags)) };
}

/// 割り込みが来るまで眠る。x86 は止めたままでは起きないので、開けて眠り (sti のすぐあとの hlt までは来ない)、ここで受けて、
/// また止める
#[inline(always)]
pub fn wait_irq() {
    super::cpuvuln::before_idle();
    unsafe { asm!("sti", "hlt", "cli") };
}

// ---- 割り込み ----

/// たまっている割り込みを、ここで受ける (長く走るドライバが、大きなロックもスピンロックも持たないところで)。sti の次の
/// 命令までは受けないので、1 つはさむ
#[cfg(aios_nvidia)]
pub fn intr_window() {
    unsafe { asm!("sti", "nop", "cli") };
}

/// RFLAGS の IF (割り込みを受ける印)
const IF: u64 = 1 << 9;

#[inline(always)]
// [lockless]
fn flags() -> u64 {
    let f: u64;
    unsafe { asm!("pushfq", "pop {}", out(reg) f, options(nomem, preserves_flags)) };
    f
}

/// 割り込みを止めているか (debug のビルドの cell.rs の見はりが使う)
#[cfg(debug_assertions)]
#[inline(always)]
// [lockless]
pub fn irqs_off() -> bool {
    flags() & IF == 0
}

/// 割り込みを止める (もう止まっていれば何もしない)。前の RFLAGS を返す
// [lockless]
pub fn intr_save() -> u64 {
    let f = flags();
    if f & IF != 0 {
        unsafe { asm!("cli", options(nostack)) };
    }
    f
}

/// intr_save の前に戻す: 開いていたときだけ開ける (ロックの中で IF は変えないこと)
// [lockless]
pub fn intr_restore(f: u64) {
    if f & IF != 0 {
        unsafe { asm!("sti", options(nostack)) };
    }
}

// ---- 時計 (TSC と LAPIC のタイマ) ----

/// カウンタ
#[inline(always)]
// [lockless]
pub fn counter() -> u64 {
    let (lo, hi): (u32, u32);
    unsafe { asm!("rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags)) };
    (hi as u64) << 32 | lo as u64
}

/// カウンタ (前の命令が終わってから読む: 速さを測るもの)
#[inline(always)]
pub fn counter_sync() -> u64 {
    unsafe { asm!("lfence", options(nostack, preserves_flags)) };
    counter()
}

static TSC_HZ: AtomicU64 = AtomicU64::new(0);
/// カウンタの 1 刻みの ns の 2^60 倍 (切り上げ)
static NS_MULT: AtomicU64 = AtomicU64::new(0);

/// カウンタの周波数 (Hz)
#[inline(always)]
pub fn counter_freq() -> u64 {
    TSC_HZ.load(Ordering::Relaxed)
}

/// カウンタの値を ns に: 割り算のかわりの掛け算 1 つ (古い CPU の 64 ビットの割り算は、2 つで 90 サイクルかかる)。倍率は
/// 切り上げなので、割り算より早い時刻にはならない (timer::hr_arm)。vDSO も同じ計算 (vdso.rs の VDSO_NOW)
#[inline(always)]
// [lockless]
pub fn counter_ns(cnt: u64) -> u64 {
    (cnt as u128 * NS_MULT.load(Ordering::Relaxed) as u128 >> 60) as u64
}

/// counter_ns の倍率 (vDSO の vvar に)
pub fn ns_mult() -> u64 {
    NS_MULT.load(Ordering::Relaxed)
}

/// ms ミリ秒を PIT の 2 番 (1.193182 MHz。スピーカーの口 0x61 で動かす) で測り、そのあいだの f の差
pub fn per_pit(ms: u64, f: impl Fn() -> u64) -> u64 {
    const PIT_HZ: u64 = 1_193_182;
    let n = PIT_HZ * ms / 1000;
    // 門を閉じ、スピーカーは鳴らさない
    outb(0x61, inb(0x61) & !3);
    // 2 番、下位と上位、モード 0 (数えおわると出力が 1)
    outb(0x43, 0xb0);
    outb(0x42, n as u8);
    outb(0x42, (n >> 8) as u8);
    outb(0x61, inb(0x61) & !2 | 1);
    let t0 = f();
    let mut spins = 0u64;
    while inb(0x61) & 0x20 == 0 {
        spins += 1;
        if spins > 100_000_000 {
            return 0;
        }
    }
    f().wrapping_sub(t0)
}

/// TSC の周波数を決める: CPUID の 0x15 (水晶と比)、ハイパーバイザーの 0x4000_0010 (kHz)、なければ PIT で測る
fn tsc_hz() -> u64 {
    if has_leaf(0x15) {
        let [den, num, hz, _] = cpuid(0x15, 0);
        if den != 0 && num != 0 && hz != 0 {
            return hz as u64 * num as u64 / den as u64;
        }
    }
    if cpuid(1, 0)[2] >> 31 != 0 && cpuid(0x4000_0000, 0)[0] >= 0x4000_0010 {
        let khz = cpuid(0x4000_0010, 0)[0] as u64;
        if khz != 0 {
            return khz * 1000;
        }
    }
    let mut best = u64::MAX;
    for _ in 0..3 {
        let d = per_pit(10, counter_sync);
        if d != 0 {
            best = best.min(d);
        }
    }
    if best == u64::MAX { 1_000_000_000 } else { best * 100 }
}

/// カウンタが at になったら、この CPU のタイマを鳴らす
#[inline(always)]
pub fn timer_arm(at: u64) {
    super::irq::timer_arm(at);
}

/// この CPU のタイマを止める
#[inline(always)]
pub fn timer_off() {
    super::irq::timer_off();
}

// ---- この CPU、このスレッド ----

/// いまの CPU の番号 (GS の指す CPU ごとのもの: trap.rs の PerCpu の頭)
#[inline(always)]
// [lockless]
pub fn cpu_id() -> usize {
    let v: usize;
    unsafe { asm!("mov {}, gs:[0]", out(reg) v, options(nostack, preserves_flags, readonly)) };
    v
}

/// この CPU を cpu 番として使えるように: GDT、TSS、IDT、SYSCALL、制御レジスタ
pub fn set_boot_cpu_id() {
    super::trap::init_cpu(0);
    init();
    let hz = tsc_hz();
    TSC_HZ.store(hz, Ordering::Relaxed);
    NS_MULT.store((1_000_000_000u128 << 60).div_ceil(hz as u128).min(u64::MAX as u128) as u64, Ordering::Relaxed);
}

/// RDTSCP (TSC といっしょに TSC_AUX を読む) があるか
pub fn has_rdtscp() -> bool {
    has_leaf(0x8000_0001) && cpuid(0x8000_0001, 0)[3] & 1 << 27 != 0
}

/// XSAVE の大きさと、残すもの (x87、SSE、AVX)。0 なら FXSAVE
pub static XCR0: AtomicU32 = AtomicU32::new(0);
static FSGSBASE: AtomicU32 = AtomicU32::new(0);

/// この CPU の制御レジスタ (2 つめからの CPU も)
pub fn init() {
    let [sig, _, c1, _] = cpuid(1, 0);
    let b7 = if has_leaf(7) { cpuid(7, 0) } else { [0; 4] };
    let (mut cr0, mut cr4): (u64, u64);
    unsafe { asm!("mov {}, cr0", "mov {}, cr4", out(reg) cr0, out(reg) cr4, options(nomem, nostack)) };
    // MP、NE、WP をつけ、EM、TS、CD、NW を落とす (カーネルは FP を使わないが、切りかえで残す)
    cr0 = cr0 & !(1 << 2 | 1 << 3 | 1 << 30 | 1 << 29) | 1 << 1 | 1 << 5 | 1 << 16;
    // PGE、OSFXSR、OSXMMEXCPT。PCE は落とす (rdpmc をユーザーに許さない)
    cr4 = cr4 & !(1 << 8) | 1 << 7 | 1 << 9 | 1 << 10;
    // UMIP (SGDT などをユーザーに見せない)
    if b7[2] & 1 << 2 != 0 {
        cr4 |= 1 << 11;
    }
    // FSGSBASE (Linux もユーザーに許す: AT_HWCAP2 の 2 番)
    if b7[1] & 1 != 0 {
        cr4 |= 1 << 16;
        FSGSBASE.store(1, Ordering::Relaxed);
    }
    // SMEP、SMAP (カーネルはユーザーのページを、いつも物理メモリの写しのほうで触る)
    if b7[1] & 1 << 7 != 0 {
        cr4 |= 1 << 20;
    }
    if b7[1] & 1 << 20 != 0 {
        cr4 |= 1 << 21;
    }
    let xsave = c1 & 1 << 26 != 0;
    if xsave {
        cr4 |= 1 << 18;
    }
    unsafe { asm!("mov cr0, {}", "mov cr4, {}", in(reg) cr0, in(reg) cr4, options(nostack)) };
    if xsave {
        // x87 と SSE、あれば AVX
        let want = 3 | if c1 & 1 << 28 != 0 { 4 } else { 0 };
        unsafe { asm!("xsetbv", in("ecx") 0, in("eax") want, in("edx") 0, options(nostack)) };
        XCR0.store(want, Ordering::Relaxed);
    }
    // PAT: いつもの並び (0 WB、1 WT、2 UC-、3 UC) で、4 番を WC に (フレームバッファと GPU)
    wrmsr(MSR_PAT, 0x0007_0401_0007_0406);
    // TSC_AUX: ユーザーが RDTSCP と RDPID で読む CPU の番号 (Linux と同じく、12 ビットから上は node: いつも 0)
    if has_rdtscp() {
        wrmsr(MSR_TSC_AUX, cpu_id() as u64);
    }
    // LFENCE が前の命令を待つように (Linux の init_amd の DE_CFG の LFENCE_SERIALIZE)。はじめからそうなら要らない
    // Zen (family 0x17) からだけ、仮想マシンの中では触らない
    let amd = matches!(&cpuid(0, 0)[1].to_le_bytes(), b"Auth" | b"Hygo");
    let zen = amd && sig >> 8 & 0xf == 0xf && (sig >> 20 & 0xff) >= 8;
    let always = has_leaf(0x8000_0021) && cpuid(0x8000_0021, 0)[0] & 1 << 2 != 0;
    if zen && !always && c1 >> 31 == 0 {
        wrmsr(MSR_AMD_DE_CFG, rdmsr(MSR_AMD_DE_CFG) | 1 << 1);
    }
}

/// ユーザーの FS と GS の土台 (スレッドごと: 切りかえで持ち、fork でわたし、exec で 0 に)。tls は FS (CLONE_SETTLS)。GS は、
/// カーネルのあいだは MSR_KERNEL_GS_BASE にある (入口の swapgs)
#[derive(Clone, Copy, Default)]
pub struct Tls {
    pub tls: u64,
    pub gs: u64,
}

impl Tls {
    pub const ZERO: Self = Self { tls: 0, gs: 0 };

    /// この CPU から。カーネルは割り込みを止めて動き、NMI の入口は自分で GS を決めるので、swapgs でちょっとだけ戻して読んでよい
    /// (Linux の __rdgsbase_inactive)
    #[inline(always)]
    pub fn read() -> Self {
        if FSGSBASE.load(Ordering::Relaxed) == 0 {
            return Self { tls: rdmsr(MSR_FS_BASE), gs: rdmsr(MSR_KERNEL_GS_BASE) };
        }
        let (tls, gs): (u64, u64);
        unsafe { asm!("rdfsbase {}", "swapgs", "rdgsbase {}", "swapgs", out(reg) tls, out(reg) gs, options(nostack, preserves_flags)) };
        Self { tls, gs }
    }

    /// この CPU に
    #[inline(always)]
    pub fn load(&self) {
        if FSGSBASE.load(Ordering::Relaxed) == 0 {
            wrmsr(MSR_FS_BASE, self.tls);
            wrmsr(MSR_KERNEL_GS_BASE, self.gs);
            return;
        }
        unsafe { asm!("wrfsbase {}", "swapgs", "wrgsbase {}", "swapgs", in(reg) self.tls, in(reg) self.gs, options(nostack, preserves_flags)) };
    }
}

/// 呼んだ関数のフレームポインタ (rbp)。バックトレースのはじまり
#[inline(always)]
// [lockless]
pub fn frame_pointer() -> usize {
    let fp: usize;
    unsafe { asm!("mov {}, rbp", out(reg) fp, options(nomem, nostack, preserves_flags)) };
    fp
}

/// いまの特権
pub fn level() -> &'static str {
    "ring 0"
}

// ---- あるかを聞く ----

/// CRC32C の命令 (SSE4.2 の crc32。レジスタは汎用のもの)
// [lockless]
pub fn has_crc32() -> bool {
    cpuid(1, 0)[2] & 1 << 20 != 0
}

/// CPU の乱数の命令 (RDRAND)
// [lockless]
pub fn has_random() -> bool {
    cpuid(1, 0)[2] & 1 << 30 != 0
}

/// CPU の乱数。しくじったら None (has_random のときだけ呼ぶ)
#[inline(always)]
// [lockless]
pub fn random() -> Option<u64> {
    let (v, ok): (u64, u8);
    unsafe { asm!("rdrand {}", "setc {}", out(reg) v, out(reg_byte) ok, options(nomem, nostack)) };
    (ok != 0).then_some(v)
}

/// 32 ビットのプログラムを動かせるか (aios は動かさない)
pub fn has_32bit_user() -> bool {
    false
}

// ---- メモリ ----

/// [page, page + len) を 0 にする (len は 4 KiB のページ)
// [lockless]
pub fn clear_page(page: *mut u8, len: usize) {
    unsafe { asm!("rep stosq", inout("rcx") len / 8 => _, inout("rdi") page => _, in("rax") 0u64, options(nostack, preserves_flags)) };
}

/// 使う CPU の数の上限
pub const MAXCPU: usize = 64;

/// CPU 間の割り込みの宛先 (APIC ID)
pub fn ipi_target(hw: u64) -> usize {
    hw as usize
}

/// この CPU のハードウェアの番号 (APIC ID)
pub fn hw_cpu_id() -> u64 {
    if has_leaf(0xb) && cpuid(0xb, 0)[1] != 0 { cpuid(0xb, 0)[3] as u64 } else { (cpuid(1, 0)[1] >> 24) as u64 }
}

/// クラスタ (L2 などを分けあう組) がわからないときの cluster_id (Linux の答えと同じ値: BAD_APICID を u16 で)
pub const NO_CLUSTER: i32 = 65535;
/// cpuN/topology に die_id と die_cpus があるか (Linux の TOPOLOGY_DIE_SYSFS)
pub const HAS_DIE: bool = true;

/// この CPU のいるところ (smp.rs の Topo。Linux の arch/x86/kernel/cpu/topology_common.c): APIC ID を、CPUID の葉 0x1f か 0xb の
/// 段ごとの幅で切る。葉がなければ、葉 1 の数 (パッケージのスレッドの数) と葉 4 のコアの数から。cluster は L2 を分けあう組で、
/// Intel だけ (Linux も AMD では決めない)。まだ: AMD の 0x80000026 (1 つのパッケージにダイがいくつもあるとき、die_id が 0)
pub fn topology(_cpu: usize) -> crate::smp::Topo {
    let id = hw_cpu_id() as u32;
    let order = |n: u32| n.max(1).next_power_of_two().trailing_zeros();
    let intel = cpuid(0, 0)[1] == u32::from_le_bytes(*b"Genu");
    // (スレッド、ダイより下、パッケージより下) の幅
    let (mut smt, mut die, mut pkg) = (0, 0, 0);
    if let Some(leaf) = [0x1f, 0xb].into_iter().find(|&l| has_leaf(l) && cpuid(l, 0)[1] & 0xffff != 0) {
        for sub in 0..8 {
            let r = cpuid(leaf, sub);
            let shift = r[0] & 0x1f;
            match r[2] >> 8 & 0xff {
                0 => break,
                1 => smt = shift,
                5 => {
                    pkg = shift;
                    break;
                }
                _ => {}
            }
            (die, pkg) = (shift, shift);
        }
    } else if cpuid(1, 0)[3] & 1 << 28 != 0 {
        pkg = order(cpuid(1, 0)[1] >> 16 & 0xff);
        if intel && has_leaf(4) {
            smt = pkg.saturating_sub(order((cpuid(4, 0)[0] >> 26) + 1));
        }
        die = pkg;
    }
    let mut cluster = NO_CLUSTER;
    if intel && has_leaf(4) {
        for i in 0..8 {
            let a = cpuid(4, i)[0];
            if a & 0x1f == 0 {
                break;
            }
            if a >> 5 & 7 == 2 {
                cluster = (id >> order((a >> 14 & 0xfff) + 1)) as i32;
            }
        }
    }
    crate::smp::Topo { package: (id >> pkg) as i32, die: (id >> die) as i32, cluster, core: ((id & ((1 << pkg) - 1)) >> smt) as i32 }
}

/// CRC32C を CPU の命令で (has_crc32 のときだけ呼ぶ)
// [lockless]
pub unsafe fn crc32c(crc: u32, data: &[u8]) -> u32 {
    let mut c = crc as u64;
    let mut it = data.chunks_exact(8);
    for w in &mut it {
        let v = u64::from_le_bytes(w.try_into().unwrap());
        unsafe { asm!("crc32 {}, {}", inout(reg) c, in(reg) v, options(nomem, nostack, preserves_flags)) };
    }
    for &b in it.remainder() {
        unsafe { asm!("crc32 {:e}, {}", inout(reg) c, in(reg_byte) b, options(nomem, nostack, preserves_flags)) };
    }
    c as u32
}

/// ACPI の _PIC に渡す、割り込みの受けかた (Linux の acpi_irq_model_id の IOAPIC)
pub const ACPI_IRQ_MODEL: u64 = 1;

/// PCI: ファームウェアのつけた番地をいつも残すか (残す: Linux の pcibios_resource_survey。画面に使っている GPU の BAR も動かない)
pub const PCI_KEEP: bool = true;

/// PCI の資源を置きはじめてよいところ (Linux の pcibios_align_resource): IO は ISA の装置が 10 ビットだけ見てぶつかる番地
/// (下の 10 ビットが 0x100..) をよけ、MEM は 1 MiB より上
pub fn pci_start(v: u64, io: bool) -> u64 {
    match io {
        true if v & 0x300 != 0 => (v + 0x3ff) & !0x3ff,
        true => v,
        false => v.max(0x10_0000),
    }
}
