// CPU の短い命令: 順番を守らせるもの、待つ・起こす、割り込みを止める、時計、CPU の番号、スレッドの TLS、あるかを聞くもの
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

// ---- 順番 ----

/// 書いたものを、装置に知らせる前に見えるようにする (Linux の wmb)
#[inline(always)]
pub fn wmb() {
    unsafe { asm!("dsb st") };
}

/// 装置が書いた印を見てから、中身を読む (Linux の dma_rmb)
#[inline(always)]
pub fn dma_rmb() {
    unsafe { asm!("dmb ld") };
}

/// SeqCst の store (STLR) を、そのあとの読みより先に (cell::StoreMb)
#[inline(always)]
// [lockless]
pub fn after_store() {
    smp_mb();
}

/// ほかの CPU とのあいだで、前の読み書きを後ろのものより先に (Linux の smp_mb)
#[inline(always)]
// [lockless]
pub fn smp_mb() {
    unsafe { asm!("dmb ish") };
}

/// ほかの CPU とのあいだで、前に書いたものを後ろに書くものより先に (Linux の smp_wmb)
#[inline(always)]
// [lockless]
pub fn smp_wmb() {
    unsafe { asm!("dmb ishst") };
}

/// ここまでの命令の結果を、つぎの命令から効かせる
#[inline(always)]
pub fn isync() {
    unsafe { asm!("isb") };
}

// ---- 待つ、起こす ----

/// [va, va + len) を、キャッシュから RAM まで書き出す
pub fn flush_dcache(va: usize, len: usize) {
    for a in (va & !63..va + len).step_by(64) {
        unsafe { asm!("dc civac, {}", in(reg) a, options(nostack)) };
    }
    unsafe { asm!("dsb sy", options(nostack)) };
}

/// 時計を読む前に wait_event を呼ぶ回数 (だれも起こさなければ、1 回は 0.1 ms)
pub const WAIT_LOOKS: u32 = 2;

/// ほかの CPU が send_event するまで休む (ひとりでに起きることもある: 呼ぶ側が条件を見なおす)
#[inline(always)]
// [lockless]
pub fn wait_event() {
    unsafe { asm!("wfe", options(nomem, nostack)) };
}

/// wait_event で休んでいる CPU を起こす
#[inline(always)]
// [lockless]
pub fn send_event() {
    unsafe { asm!("dsb ish", "sev", options(nostack)) };
}

/// 先に読んだ命令を捨てる (membarrier の SYNC_CORE)
#[inline(always)]
// [lockless]
pub fn sync_core() {
    unsafe { asm!("isb", options(nostack, preserves_flags)) };
}

/// 割り込みが来るまで眠る (割り込みを止めていても、来ていれば起きる)
#[inline(always)]
pub fn wait_irq() {
    unsafe { asm!("dsb sy", "wfi") };
}

// ---- 割り込み ----

/// DAIF の I (IRQ を止めている印)
const DAIF_I: u64 = 1 << 7;

/// IRQ を止めているか (debug のビルドの cell.rs の見はりが使う)
#[cfg(debug_assertions)]
#[inline(always)]
// [lockless]
pub fn irqs_off() -> bool {
    let daif: u64;
    unsafe { asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack, preserves_flags)) };
    daif & DAIF_I != 0
}

/// IRQ を止める (もう止まっていれば何もしない)。前の DAIF を返す
// [lockless]
pub fn intr_save() -> u64 {
    let daif: u64;
    unsafe { asm!("mrs {}, daif", out(reg) daif) };
    if daif & DAIF_I == 0 {
        unsafe { asm!("msr daifset, #2") };
    }
    daif
}

/// intr_save の前に戻す: 開いていたときだけ開ける (ロックの中で DAIF は変えないこと)
// [lockless]
pub fn intr_restore(daif: u64) {
    if daif & DAIF_I == 0 {
        unsafe { asm!("msr daifclr, #2") };
    }
}

// ---- 時計 (generic timer の仮想カウンタと仮想タイマ) ----

/// カウンタ
#[inline(always)]
// [lockless]
pub fn counter() -> u64 {
    let c: u64;
    unsafe { asm!("mrs {}, cntvct_el0", out(reg) c) };
    c
}

/// カウンタ (前の命令が終わってから読む: 速さを測るもの)
#[inline(always)]
pub fn counter_sync() -> u64 {
    let c: u64;
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) c) };
    c
}

/// カウンタの周波数 (Hz)
#[inline(always)]
// [lockless]
pub fn counter_freq() -> u64 {
    let f: u64;
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) f) };
    // ファームウェアが設定していなければ、ラズパイの水晶 (19.2 MHz)
    if f == 0 { 19_200_000 } else { f }
}

/// カウンタの値を ns に。割りきれる周波数 (QEMU の virt は 62.5 MHz で 16 ns) なら掛け算 1 つ (答えは割り算と同じ): 大きな
/// ロックの数えで、システムコールのたびに 2 度読む (TCG では cntfrq の読みと 3 つの割り算が重い)
// [lockless]
pub fn counter_ns(cnt: u64) -> u64 {
    // 1 刻みの ns。0 はまだ、MAX は割りきれない
    static NS_PER_TICK: AtomicU64 = AtomicU64::new(0);
    let k = NS_PER_TICK.load(Ordering::Relaxed);
    if k != 0 && k != u64::MAX {
        return cnt * k;
    }
    let f = counter_freq();
    if k == 0 {
        NS_PER_TICK.store(if 1_000_000_000 % f == 0 { 1_000_000_000 / f } else { u64::MAX }, Ordering::Relaxed);
    }
    (cnt / f) * 1_000_000_000 + (cnt % f) * 1_000_000_000 / f
}

/// カウンタが at になったら、この CPU のタイマを鳴らす
#[inline(always)]
pub fn timer_arm(at: u64) {
    unsafe {
        asm!("msr cntv_cval_el0, {}", in(reg) at);
        asm!("msr cntv_ctl_el0, {}", in(reg) 1u64);
    }
}

/// この CPU のタイマを止める
#[inline(always)]
pub fn timer_off() {
    unsafe { asm!("msr cntv_ctl_el0, {}", in(reg) 0u64) };
}

// ---- この CPU、このスレッド ----

/// いまの CPU の番号 (TPIDR_EL1 に置いてある)
#[inline(always)]
// [lockless]
pub fn cpu_id() -> usize {
    let v: usize;
    unsafe { asm!("mrs {}, tpidr_el1", out(reg) v) };
    v
}

/// 起動した CPU の番号を 0 に
#[inline(always)]
pub fn set_boot_cpu_id() {
    unsafe { asm!("msr tpidr_el1, xzr") };
}

/// ユーザーの TLS のレジスタ (スレッドごと: 切りかえで持ち、fork でわたし、exec で 0 に): TPIDR_EL0
#[derive(Clone, Copy, Default)]
pub struct Tls {
    pub tls: u64,
}

impl Tls {
    pub const ZERO: Self = Self { tls: 0 };

    /// この CPU から
    #[inline(always)]
    pub fn read() -> Self {
        let tls: u64;
        unsafe { asm!("mrs {}, tpidr_el0", out(reg) tls) };
        Self { tls }
    }

    /// この CPU に
    #[inline(always)]
    pub fn load(&self) {
        unsafe { asm!("msr tpidr_el0, {}", in(reg) self.tls) };
    }
}

/// 呼んだ関数のフレームポインタ (x29)。バックトレースのはじまり
#[inline(always)]
// [lockless]
pub fn frame_pointer() -> usize {
    let fp: usize;
    unsafe { asm!("mov {}, x29", out(reg) fp) };
    fp
}

/// いまの例外レベル
pub fn level() -> &'static str {
    let el: u64;
    unsafe { asm!("mrs {}, CurrentEL", out(reg) el) };
    if (el >> 2) & 0b11 == 1 { "EL1" } else { "EL2" }
}

// ---- あるかを聞く ----

#[inline(always)]
// [lockless]
fn isar0() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, id_aa64isar0_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

/// CRC32 の命令
#[inline(always)]
// [lockless]
pub fn has_crc32() -> bool {
    (isar0() >> 16) & 0xf != 0
}

/// CPU の乱数の命令 (FEAT_RNG)
#[inline(always)]
// [lockless]
pub fn has_random() -> bool {
    (isar0() >> 60) & 0xf != 0
}

/// CPU の乱数 (RNDRRS: 読むたびに種をまきなおしたもの)。しくじったら None (has_random のときだけ呼ぶ)
#[inline(always)]
// [lockless]
pub fn random() -> Option<u64> {
    let (v, ok): (u64, u64);
    // しくじると Z が立つ (値は 0)
    unsafe { asm!("mrs {v}, s3_3_c2_c4_1", "cset {ok}, ne", v = out(reg) v, ok = out(reg) ok, options(nomem, nostack)) };
    (ok != 0).then_some(v)
}

/// 32 ビットのプログラムを動かせる CPU か (ID_AA64PFR0_EL1 の EL0 が 2: Linux の system_supports_32bit_el0)
pub fn has_32bit_user() -> bool {
    let pfr0: u64;
    unsafe { asm!("mrs {}, id_aa64pfr0_el1", out(reg) pfr0) };
    pfr0 & 0xf == 2
}

// ---- メモリ ----

/// [page, page + len) を 0 にする (len は 4 KiB のページ)。DC ZVA (1 命令で 64 バイトなど) が使えればそれで: QEMU の TCG では
/// ホストの memset 1 回になり、8 バイトずつ書くより何十倍も速い (本物の CPU でも速い。Linux の clear_page と同じ)
// [lockless]
pub fn clear_page(page: *mut u8, len: usize) {
    let dczid: u64;
    unsafe { asm!("mrs {}, dczid_el0", out(reg) dczid) };
    // DZP (bit 4) が立っていれば使えない。ブロックの大きさは 4 << BS (bit 3:0) バイト
    if dczid & (1 << 4) == 0 {
        let bs = 4usize << (dczid & 0xf);
        let mut a = page as usize;
        let end = a + len;
        while a < end {
            unsafe { asm!("dc zva, {}", in(reg) a) };
            a += bs;
        }
    } else {
        unsafe { core::ptr::write_bytes(page, 0, len) };
    }
}

/// 使う CPU の数の上限 (GICv2 の宛先も spin-table の踏み台も 8 つまで)
pub const MAXCPU: usize = 8;

/// CPU 間の割り込みの宛先 (MPIDR の Aff0)
pub fn ipi_target(hw: u64) -> usize {
    (hw & 0xff) as usize
}

/// 起動した CPU のハードウェアの番号 (MPIDR_EL1 の Aff3〜Aff0: DTB の cpu ノードの reg と同じ形)
pub fn hw_cpu_id() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("mrs {}, mpidr_el1", out(reg) v) };
    v & 0xff_00ff_ffff
}

/// クラスタ (L2 などを分けあう組) がわからないときの cluster_id (Linux の答えと同じ値: -1)
pub const NO_CLUSTER: i32 = -1;
/// cpuN/topology に die_id と die_cpus があるか (Linux の TOPOLOGY_DIE_SYSFS)
pub const HAS_DIE: bool = false;

/// この CPU のいるところ (smp.rs の Topo。Linux の drivers/base/arch_topology.c): DTB の cpu-map の socketN/clusterN/coreN。なければ
/// (古い DTB と ACPI)、みな 1 つのパッケージの、CPU ごとに 1 つのコア。まだ: ACPI の PPTT
pub fn topology(cpu: usize) -> crate::smp::Topo {
    let id = hw_cpu_id();
    let plain = crate::smp::Topo { package: 0, die: 0, cluster: NO_CLUSTER, core: cpu as i32 };
    let me = crate::dtb::scan(|n| if n.str("device_type") == Some("cpu") && n.reg(0).is_some_and(|(a, _)| a == id) { n.prop("phandle") } else { None });
    let Some(me) = me else { return plain };
    let Some(path) = crate::dtb::scan(|n| if n.prop("cpu") == Some(me) { Some(n.full_name()) } else { None }) else { return plain };
    // いちばん内の clusterN (Linux の parse_cluster)
    let num = |what: &str| path.rsplit('/').find_map(|p| p.strip_prefix(what)?.parse::<i32>().ok());
    match num("core") {
        Some(core) if path.contains("/cpu-map/") => crate::smp::Topo { package: num("socket").unwrap_or(0), die: 0, cluster: num("cluster").unwrap_or(NO_CLUSTER), core },
        _ => plain,
    }
}

/// CRC32C を CPU の命令で (has_crc32 のときだけ呼ぶ)
#[target_feature(enable = "crc")]
// [lockless]
pub unsafe fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    use core::arch::aarch64::{__crc32cb, __crc32cd};
    // 8 バイトにそろったところは u64 で (リトルエンディアンなので、バイトの順に読むのと同じ)
    let (head, body, tail) = unsafe { data.align_to::<u64>() };
    for &b in head {
        crc = __crc32cb(crc, b);
    }
    for &w in body {
        crc = __crc32cd(crc, w);
    }
    for &b in tail {
        crc = __crc32cb(crc, b);
    }
    crc
}

/// ACPI の _PIC に渡す、割り込みの受けかた (Linux の acpi_irq_model_id の GIC)
pub const ACPI_IRQ_MODEL: u64 = 4;

/// PCI: ファームウェアのつけた番地をいつも残すか (残さない: _DSM が「残す」と言ったときだけ。Linux の arm64 と同じ)
pub const PCI_KEEP: bool = false;

/// PCI の資源を置きはじめてよいところ (どこでもよい)
pub fn pci_start(v: u64, _io: bool) -> u64 {
    v
}

/// I/O ポートはない (AML の SystemIO: x86_64 の cpu.rs)
pub const HAS_PORTS: bool = false;

pub fn port_in(_port: u16, _w: u32) -> u64 {
    u64::MAX
}

pub fn port_out(_port: u16, _w: u32, _v: u64) {}

/// 割り込みを止めたまま止まった CPU に届くものは、ここにはまだない (x86_64 の hardlockup.rs)
pub fn hard_beat(_on: bool) {}
