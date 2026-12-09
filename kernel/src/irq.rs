// 割り込みコントローラ。DTB を見て、どれかを使う
//   GICv2 (qemu virt、ラズパイ4 の GIC-400)
//   GICv3 (qemu virt,gic-version=3。Mac の Hypervisor (HVF) で動かすときはこちら):
//         distributor と CPU ごとの redistributor はメモリ、CPU インターフェースはシステムレジスタ (ICC_*)
//   BCM2836 (ラズパイ2/3): コアごとの local intc (タイマなど) + ARM control の IC (周辺機器)
//   GICv2m (qemu virt の GICv2 の MSI の口): PCI の MSI-X の書きこみを SPI にする (msi_alloc。Linux の irq-gic-v2m.c)
//   GICv3 の ITS (qemu virt,gic-version=3 の MSI の口): PCI の MSI-X の書きこみを LPI (8192 から) にする
//         (msi_alloc。Linux の irq-gic-v3-its.c)
//
// 割り込みの番号はこのカーネルの中では GIC の INTID に合わせる:
//   タイマ (EL1 仮想タイマ) = 27、GIC の SPI n = 32 + n
//   BCM2835 の周辺機器 (DTB の <bank irq>) = 64 + bank * 32 + irq
// タイマは CPU ごと (GIC の PPI は CPU ごとにある。BCM2836 はコアごとのレジスタ)。
// 機器の割り込みはすべて cpu0 に届ける。
use crate::dtb;
use crate::memlayout::{PGSIZE, p2v};
use crate::mmio;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

pub const SPURIOUS: u32 = 1023;

/// 割りこみの番号 (GIC の INTID、0〜1019) ごとに来た数 (/proc/stat の intr。Linux の kstat_irqs)
pub static COUNTS: [core::sync::atomic::AtomicU64; SPURIOUS as usize] = [const { core::sync::atomic::AtomicU64::new(0) }; SPURIOUS as usize];
/// LPI (LPI_BASE から NR_LPI 個) ごとに来た数
pub static LPI_COUNTS: [core::sync::atomic::AtomicU64; NR_LPI] = [const { core::sync::atomic::AtomicU64::new(0) }; NR_LPI];

/// claim の答えを数える (SPURIOUS は数えない)
// [lockless]
pub fn count(raw: u32) {
    let id = id(raw);
    let c = if id >= LPI_BASE { LPI_COUNTS.get((id - LPI_BASE) as usize) } else { COUNTS.get(id as usize) };
    if let Some(c) = c {
        c.fetch_add(1, Ordering::Relaxed);
    }
}

/// claim の答えの割り込みの番号 (GICv2 の SGI は 10..12 ビットに送り元の CPU があるので落とす。GICv3 の LPI は
/// LPI_BASE からのまま)
// [lockless]
pub fn id(raw: u32) -> u32 {
    if raw >= LPI_BASE { raw } else { raw & 0x3ff }
}
pub const TIMER: u32 = 27;
/// CPU から CPU への割り込み (GIC の SGI 0、BCM2836 のメールボックス 0)
pub const IPI: u32 = 0;

// GICv2
const GICD_CTLR: usize = 0x000;
const GICD_ISENABLER: usize = 0x100;
const GICD_IPRIORITYR: usize = 0x400;
const GICD_ITARGETSR: usize = 0x800;
const GICD_ICFGR: usize = 0xc00;
const GICD_SGIR: usize = 0xf00;
const GICC_CTLR: usize = 0x000;
const GICC_PMR: usize = 0x004;
const GICC_IAR: usize = 0x00c;
const GICC_EOIR: usize = 0x010;

// BCM2836 local intc (コア n は + 4 * n)
const LOCAL_TIMER_CTL0: usize = 0x40;
const LOCAL_MBOX_CTL0: usize = 0x50;
const LOCAL_IRQ_SRC0: usize = 0x60;
const LOCAL_MBOX0_SET: usize = 0x80;
const LOCAL_MBOX0_CLR: usize = 0xc0;
const SRC_MBOX0: u32 = 1 << 4;

/// BCM2836 のコアの番号 (MPIDR の Aff0)
fn core_no() -> usize {
    let m: u64;
    unsafe { core::arch::asm!("mrs {}, mpidr_el1", out(reg) m) };
    (m & 0xff) as usize
}
/// コアのタイマの割り込みの元: 仮想タイマ (CNTVIRQ)
const SRC_CNTV: u32 = 1 << 3;
const SRC_GPU: u32 = 1 << 8;
// BCM2835 ARM control の IC
const PENDING_1: usize = 0x04;
const PENDING_2: usize = 0x08;
const ENABLE_1: usize = 0x10;
const ENABLE_2: usize = 0x14;
const ENABLE_BASIC: usize = 0x18;

#[derive(Clone, Copy)]
enum Ctrl {
    Gic { d: usize, c: usize },
    /// GICv3: distributor と redistributor の並び
    Gic3 { d: usize, r: usize },
    Bcm { local: usize, arm: usize },
}

static CTRL: crate::cell::Early<Ctrl> = crate::cell::Early::new(Ctrl::Gic { d: 0, c: 0 });

fn ctrl() -> Ctrl {
    CTRL.val()
}

fn rd(a: usize) -> u32 {
    mmio::r32(a)
}

fn wr(a: usize, v: u32) {
    mmio::w32(a, v)
}

// ---- GICv3 ----

const GICD_IGROUPR: usize = 0x080;
const GICD_IROUTER: usize = 0x6000;
const GICR_TYPER: usize = 0x08;
const GICR_WAKER: usize = 0x14;
/// redistributor の SGI と PPI の口 (RD_base + 64 KiB)
const GICR_SGI: usize = 0x10000;
const GICR_FRAME: usize = 0x20000;

/// この CPU の redistributor (GICR_TYPER の affinity が MPIDR と同じもの)
fn my_redist(r: usize) -> usize {
    let m: u64;
    unsafe { core::arch::asm!("mrs {}, mpidr_el1", out(reg) m) };
    let aff = (m & 0xff_ffff) | ((m >> 32) & 0xff) << 24;
    let mut f = r;
    for _ in 0..64 {
        let t = mmio::r64(f + GICR_TYPER);
        if (t >> 32) == aff {
            return f;
        }
        if t & (1 << 4) != 0 {
            break; // 最後
        }
        f += GICR_FRAME;
    }
    r
}

/// この CPU の GICv3: redistributor を起こし、CPU インターフェース (ICC_*) を使えるように
fn gic3_cpu(r: usize) {
    let rd_ = my_redist(r);
    // ProcessorSleep を落として、ChildrenAsleep が消えるのを待つ
    wr(rd_ + GICR_WAKER, rd(rd_ + GICR_WAKER) & !(1 << 1));
    while rd(rd_ + GICR_WAKER) & (1 << 2) != 0 {
        core::hint::spin_loop();
    }
    // SGI と PPI はみんな group 1
    wr(rd_ + GICR_SGI + GICD_IGROUPR, !0);
    unsafe {
        core::arch::asm!(
            "msr S3_0_C12_C12_5, {sre}", // ICC_SRE_EL1: システムレジスタで
            "isb",
            "msr S3_0_C4_C6_0, {pmr}",   // ICC_PMR_EL1: すべての優先度を通す
            "msr S3_0_C12_C12_7, {one}", // ICC_IGRPEN1_EL1: group 1 を受ける
            "isb",
            sre = in(reg) 0x7u64,
            pmr = in(reg) 0xffu64,
            one = in(reg) 1u64,
        );
    }
}

/// 2 つめからの CPU: GIC の CPU インターフェース (タイマは timer::init_cpu が有効にする)
pub fn init_cpu() {
    match ctrl() {
        Ctrl::Gic { c, .. } => {
            wr(c + GICC_PMR, 0xff);
            wr(c + GICC_CTLR, 1);
        }
        Ctrl::Gic3 { r, .. } => gic3_cpu(r),
        Ctrl::Bcm { .. } => {}
    }
    enable_ipi();
}

/// この CPU で CPU 間の割り込みを受ける
pub fn enable_ipi() {
    match ctrl() {
        Ctrl::Gic { .. } | Ctrl::Gic3 { .. } => enable(IPI),
        Ctrl::Bcm { local, .. } => {
            let r = local + LOCAL_MBOX_CTL0 + 4 * core_no();
            wr(r, rd(r) | 1);
        }
    }
}

/// CPU (GIC の CPU インターフェースの番号 / BCM2836 のコアの番号) に割り込みを送る
pub fn send_ipi(target: usize) {
    unsafe { core::arch::asm!("dsb ishst") };
    match ctrl() {
        Ctrl::Gic { d, .. } => wr(d + GICD_SGIR, (1 << (16 + target)) | IPI),
        // ICC_SGI1R_EL1: INTID と、宛先 (Aff1 と Aff0 の並び)
        Ctrl::Gic3 { .. } => {
            let v = ((IPI as u64) << 24) | (((target >> 4) as u64 & 0xff) << 16) | (1u64 << (target & 0xf));
            unsafe { core::arch::asm!("msr S3_0_C12_C11_5, {}", "isb", in(reg) v) };
        }
        Ctrl::Bcm { local, .. } => wr(local + LOCAL_MBOX0_SET + 0x10 * target, 1),
    }
}

pub fn init() {
    let gic = dtb::reg_of("arm,cortex-a15-gic", 0)
        .map(|d| (d, dtb::reg_of("arm,cortex-a15-gic", 1)))
        .or_else(|| dtb::reg_of("arm,gic-400", 0).map(|d| (d, dtb::reg_of("arm,gic-400", 1))));
    let gic3 = dtb::reg_of("arm,gic-v3", 0).zip(dtb::reg_of("arm,gic-v3", 1));
    let c = match (gic, dtb::reg_of("brcm,bcm2836-l1-intc", 0), dtb::reg_of("brcm,bcm2836-armctrl-ic", 0)) {
        _ if gic3.is_some() => {
            let ((d, _), (r, _)) = gic3.unwrap();
            Ctrl::Gic3 { d: p2v(d as usize), r: p2v(r as usize) }
        }
        (Some(((d, _), Some((c, _)))), _, _) => Ctrl::Gic { d: p2v(d as usize), c: p2v(c as usize) },
        (_, Some((l, _)), Some((a, _))) => Ctrl::Bcm { local: p2v(l as usize), arm: p2v(a as usize) },
        // DTB がなければ qemu virt
        _ => Ctrl::Gic { d: p2v(0x0800_0000), c: p2v(0x0801_0000) },
    };
    CTRL.set(c);
    match c {
        Ctrl::Gic { d, c } => {
            wr(d + GICD_CTLR, 1);
            wr(c + GICC_PMR, 0xff);
            wr(c + GICC_CTLR, 1);
        }
        Ctrl::Gic3 { d, r } => {
            // ARE (affinity で宛先を決める) と group 1 / 0 を有効に
            wr(d + GICD_CTLR, (1 << 4) | (1 << 1) | 1);
            while rd(d + GICD_CTLR) & (1 << 31) != 0 {
                core::hint::spin_loop();
            }
            gic3_cpu(r);
            println!("irq: gicv3");
            its_init(d, r);
        }
        Ctrl::Bcm { .. } => {
            println!("irq: bcm2836 local intc + bcm2835 armctrl");
        }
    }
    if let Ctrl::Gic { .. } = c {
        v2m_init();
    }
}

// ---- GICv2m ----

const V2M_MSI_TYPER: usize = 0x008;
const V2M_MSI_SETSPI_NS: usize = 0x040;

/// GICv2m の MSI のフレーム: 物理の番地と、MSI に使える SPI の INTID のはじめと数 (番地が 0 ならない)
static V2M: crate::cell::Early<(u64, u32, u32)> = crate::cell::Early::new((0, 0, 0));
/// V2M の SPI のうち、わりあてた数
static V2M_USED: AtomicU32 = AtomicU32::new(0);

/// GICv2m の MSI のフレーム (DTB の arm,gic-v2m-frame か MADT の GIC MSI Frame) を見る。SPI のはじめと数は MSI_TYPER
/// (MADT の flags の 0 ビットが立っていれば表のもの: Linux の gicv2m_acpi_init)
fn v2m_init() {
    let Some((pa, _)) = dtb::reg_of("arm,gic-v2m-frame", 0) else { return };
    let typer = rd(p2v(pa as usize) + V2M_MSI_TYPER);
    let (base, num) = crate::acpi::msi_spis().unwrap_or(((typer >> 16) & 0x3ff, typer & 0x3ff));
    if base < 32 || num == 0 || base + num > SPURIOUS - 3 {
        println!("irq: gicv2m at {:#x} has no usable SPIs ({}, {})", pa, base, num);
        return;
    }
    V2M.set((pa, base, num));
    println!("irq: gicv2m [mem {:#010x}-{:#010x}], SPI[{}:{}]", pa, pa + 0xfff, base, base + num - 1);
}

/// MSI の割り込みを n 個つづけてとる (Linux の MSI の irq domain の alloc): 答えは装置が書く番地 (物理)、はじめの
/// 書く値、はじめの INTID (k 番目の口は値 + k、INTID + k)。GICv2m (v2m_alloc) か ITS (its_alloc)。dev は装置の
/// DeviceID (PCI の Requester ID: ITS だけが使う)。MSI の口がないか足りなければ None
pub fn msi_alloc(dev: u32, n: u32) -> Option<(u64, u32, u32)> {
    match ctrl() {
        Ctrl::Gic { d, .. } => v2m_alloc(d, n).map(|(a, first)| (a, first, first)),
        Ctrl::Gic3 { .. } => its_alloc(dev, n),
        Ctrl::Bcm { .. } => None,
    }
}

/// GICv2m の SPI を n 個 (Linux の gicv2m_irq_domain_alloc): MSI_SETSPI_NS の物理の番地と、はじめの INTID (書く値も
/// INTID)。SPI は edge にする (1 回の書きこみが 1 つの割り込み)
fn v2m_alloc(d: usize, n: u32) -> Option<(u64, u32)> {
    let (pa, base, num) = V2M.val();
    if pa == 0 || n == 0 {
        return None;
    }
    let g = REQUEST.lock();
    let used = V2M_USED.load(Ordering::Relaxed);
    if used + n > num {
        return None;
    }
    V2M_USED.store(used + n, Ordering::Relaxed);
    drop(g);
    let first = base + used;
    for id in first..first + n {
        let r = d + GICD_ICFGR + (id as usize / 16) * 4;
        wr(r, rd(r) | 2 << ((id % 16) * 2));
    }
    Some((pa + V2M_MSI_SETSPI_NS as u64, first))
}

// ---- GICv3 の ITS ----

const GICD_TYPER: usize = 0x004;
const GICR_CTLR: usize = 0x000;
const GICR_PROPBASER: usize = 0x070;
const GICR_PENDBASER: usize = 0x078;
const GITS_CTLR: usize = 0x000;
const GITS_TYPER: usize = 0x008;
const GITS_CBASER: usize = 0x080;
const GITS_CWRITER: usize = 0x088;
const GITS_CREADR: usize = 0x090;
const GITS_BASER: usize = 0x100;
/// 装置が MSI を書く口 (ITS の 2 つめの 64 KiB の 0x40。書く値は EventID)
const GITS_TRANSLATER: u64 = 0x1_0040;
/// LPI のはじめの INTID
pub const LPI_BASE: u32 = 8192;
/// LPI の INTID のビット数 (14: 16383 まで。QEMU が受ける一番小さいもの)
const LPI_BITS: u32 = 14;
/// わりあてる LPI の数 (LPI_BASE から)
pub const NR_LPI: usize = 128;
/// 表のキャッシュの形: Inner Shareable と、Read/Write-allocate の write-back (Linux の GIC_BASER_CACHE_RaWaWb)
const BASER_SHAREABLE: u64 = 1 << 10;
const BASER_RAWAWB: u64 = 7;
/// LPI の設定の表の 1 バイト: 優先度 0 (ほかの割り込みと同じ)、group 1 (RES1)、有効
const LPI_PROP_ENABLED: u8 = (1 << 1) | 1;
/// 装置の表に置く DeviceID の数 (PCI のバス 0 から 31 の Requester ID)
const ITS_DEVS: u64 = 8192;
/// 命令の列の大きさ (32 バイトの命令が 128)
const ITS_CMDQ: usize = 4096;

#[derive(Clone, Copy)]
struct Its {
    /// ITS のレジスタ (仮想) と物理の番地 (0 はなし)
    va: usize,
    pa: u64,
    /// 命令の列 (仮想)
    cmdq: usize,
    /// MAPC と SYNC の宛先の redistributor (GITS_TYPER.PTA なら物理の番地、でなければ processor number << 16)
    target: u64,
    /// ITT の 1 つの大きさ (バイト)
    ite: usize,
    /// LPI の設定の表 (仮想。LPI_BASE から 1 つ 1 バイト)
    prop: usize,
}
static ITS: crate::cell::Early<Its> = crate::cell::Early::new(Its { va: 0, pa: 0, cmdq: 0, target: 0, ite: 0, prop: 0 });
/// LPI のうち、わりあてた数
static LPI_USED: AtomicU32 = AtomicU32::new(0);
/// ITS の命令の列を書く人
static ITS_CMD: crate::spinlock::SpinLock<()> = crate::spinlock::SpinLock::new(());

/// ITS の表: 0 にした続いたページ (返さない)。物理の番地が align にそろわなければ None。答えは (仮想, 物理)
fn its_table(bytes: usize, align: usize) -> Option<(usize, u64)> {
    let n = bytes.max(align).next_power_of_two();
    let p = crate::kalloc::take_contiguous(n)?;
    let pa = crate::memlayout::v2p(p as usize);
    if pa % align != 0 {
        return None;
    }
    unsafe { core::ptr::write_bytes(p, 0, n) };
    Some((p as usize, pa as u64))
}

/// GICv3 の ITS (DTB の arm,gic-v3-its か MADT の GIC ITS) を起こす (Linux の its_probe_one と its_cpu_init_lpis):
/// LPI の設定の表と来ている印の表を cpu0 の redistributor に置いて LPI を受け、ITS に装置の表、collection の表、
/// 命令の列を置いて、collection 0 を cpu0 へ (MAPC)。機器の割り込みはみな cpu0 なので、ほかの CPU の
/// redistributor の LPI は使わない
fn its_init(d: usize, r: usize) {
    let Some((pa, _)) = dtb::reg_of("arm,gic-v3-its", 0) else { return };
    let rd_ = my_redist(r);
    let rtyper = mmio::r64(rd_ + GICR_TYPER);
    let dtyper = rd(d + GICD_TYPER);
    // LPI があり (GICD_TYPER.LPIS)、この redistributor が受けられ (GICR_TYPER.PLPIS)、まだ LPI を入れていない
    if dtyper & (1 << 17) == 0 || rtyper & 1 == 0 || (dtyper >> 19 & 0x1f) + 1 < LPI_BITS || rd(rd_ + GICR_CTLR) & 1 != 0 {
        println!("irq: its at {:#x}: no LPIs", pa);
        return;
    }
    let va = p2v(pa as usize);
    let typer = mmio::r64(va + GITS_TYPER);
    let devbits = (typer >> 13 & 0x1f) + 1;
    // 設定の表は LPI ごとに 1 バイト、来ている印の表は INTID ごとに 1 ビット (64 KiB にそろえる)
    let (Some(prop), Some(pend), Some(cmdq)) =
        (its_table((1 << LPI_BITS) - LPI_BASE as usize, PGSIZE), its_table((1 << LPI_BITS) / 8, 0x1_0000), its_table(ITS_CMDQ, PGSIZE))
    else {
        println!("irq: its: no memory for the tables");
        return;
    };
    // 装置の表 (種類 1) と collection の表 (種類 4: collection 0 だけ)。4 KiB のページで平らに
    for n in 0..8 {
        let b = va + GITS_BASER + n * 8;
        let v = mmio::r64(b);
        let esz = (v >> 48 & 0x1f) + 1;
        let entries = match v >> 56 & 7 {
            1 => ITS_DEVS.min(1 << devbits),
            4 => 1,
            _ => continue,
        };
        let bytes = ((entries * esz) as usize).next_multiple_of(PGSIZE);
        let Some((_, t)) = its_table(bytes, PGSIZE) else {
            println!("irq: its: no memory for the tables");
            return;
        };
        mmio::w64(b, 1 << 63 | BASER_RAWAWB << 59 | (v & (0xff << 48)) | t | BASER_SHAREABLE | (bytes / PGSIZE - 1) as u64);
        // 4 KiB のページを受けなければ (Page_Size が残らない) あきらめる
        if mmio::r64(b) & (1 << 63 | 3 << 8) != 1 << 63 {
            println!("irq: its: BASER{} does not take 4K pages", n);
            mmio::w64(b, 0);
            return;
        }
    }
    unsafe { core::arch::asm!("dsb ishst") };
    mmio::w64(va + GITS_CBASER, 1 << 63 | BASER_RAWAWB << 59 | cmdq.1 | BASER_SHAREABLE);
    mmio::w64(va + GITS_CWRITER, 0);
    wr(va + GITS_CTLR, 1);
    // cpu0 の redistributor で LPI を受ける
    mmio::w64(rd_ + GICR_PROPBASER, prop.1 | BASER_SHAREABLE | BASER_RAWAWB << 7 | (LPI_BITS - 1) as u64);
    mmio::w64(rd_ + GICR_PENDBASER, pend.1 | 1 << 62 | BASER_SHAREABLE | BASER_RAWAWB << 7);
    wr(rd_ + GICR_CTLR, rd(rd_ + GICR_CTLR) | 1);
    let target = if typer & (1 << 19) != 0 { crate::memlayout::v2p(rd_) as u64 } else { (rtyper >> 8 & 0xffff) << 16 };
    let ite = (typer >> 4 & 0xf) as usize + 1;
    ITS.set(Its { va, pa, cmdq: cmdq.0, target, ite, prop: prop.0 });
    // MAPC: collection 0 を cpu0 へ。SYNC
    its_cmd(&[[0x09, 0, 1 << 63 | target, 0], [0x05, 0, target, 0]]);
    println!("irq: its [mem {:#010x}-{:#010x}], LPI[{}:{}]", pa, pa + 0x1_ffff, LPI_BASE, LPI_BASE as usize + NR_LPI - 1);
}

/// ITS に命令を書いて、みな終わるまで待つ (Linux の its_send_single_command。命令は 32 バイト: 64 ビットが 4 つ)
fn its_cmd(cmds: &[[u64; 4]]) {
    let its = ITS.val();
    let _g = ITS_CMD.lock();
    let mut w = mmio::r64(its.va + GITS_CWRITER) as usize & (ITS_CMDQ - 32);
    for c in cmds {
        for (k, x) in c.iter().enumerate() {
            unsafe { ((its.cmdq + w + k * 8) as *mut u64).write_volatile(*x) };
        }
        w = (w + 32) % ITS_CMDQ;
    }
    unsafe { core::arch::asm!("dsb ishst") };
    mmio::w64(its.va + GITS_CWRITER, w as u64);
    for _ in 0..1_000_000 {
        if mmio::r64(its.va + GITS_CREADR) as usize & (ITS_CMDQ - 32) == w {
            return;
        }
        core::hint::spin_loop();
    }
    println!("irq: its: commands stalled (CREADR {:#x}, CWRITER {:#x})", mmio::r64(its.va + GITS_CREADR), w);
}

/// ITS の LPI を n 個 (Linux の its_irq_domain_alloc): 装置 dev に ITT を置き (MAPD)、EventID 0..n を LPI に (MAPTI)。
/// 答えは GITS_TRANSLATER の物理の番地、はじめの書く値 (EventID 0)、はじめの INTID。LPI は enable で有効に
fn its_alloc(dev: u32, n: u32) -> Option<(u64, u32, u32)> {
    let its = ITS.val();
    // 命令は MAPD、MAPTI が n、SYNC (命令の列の 128 より少なく)
    const MAX: usize = 32;
    if its.va == 0 || n == 0 || n as usize > MAX || dev as u64 >= ITS_DEVS {
        return None;
    }
    // ITT: EventID の数 (2 から、2 のべき) の分。256 バイトにそろえる (ページで)
    let events = n.next_power_of_two().max(2);
    if events as usize * its.ite > PGSIZE {
        return None;
    }
    let g = REQUEST.lock();
    let used = LPI_USED.load(Ordering::Relaxed);
    if used + n > NR_LPI as u32 {
        return None;
    }
    LPI_USED.store(used + n, Ordering::Relaxed);
    drop(g);
    let itt = crate::kalloc::alloc()?;
    let first = LPI_BASE + used;
    let mut cmds = [[0u64; 4]; MAX + 2];
    cmds[0] = [0x08 | (dev as u64) << 32, (events.trailing_zeros() - 1) as u64, 1 << 63 | crate::memlayout::v2p(itt as usize) as u64, 0];
    for k in 0..n as usize {
        cmds[1 + k] = [0x0a | (dev as u64) << 32, k as u64 | ((first as u64 + k as u64) << 32), 0, 0];
    }
    cmds[1 + n as usize] = [0x05, 0, its.target, 0];
    its_cmd(&cmds[..n as usize + 2]);
    Some((its.pa + GITS_TRANSLATER, 0, first))
}

/// LPI id を有効に: 設定の表に書き、ITS に読みなおさせる (INVALL と SYNC)
fn its_enable(id: u32) {
    let its = ITS.val();
    let Some(i) = id.checked_sub(LPI_BASE).filter(|&i| its.prop != 0 && (i as usize) < NR_LPI) else { return };
    unsafe { ((its.prop + i as usize) as *mut u8).write_volatile(LPI_PROP_ENABLED) };
    unsafe { core::arch::asm!("dsb ishst") };
    its_cmd(&[[0x0d, 0, 0, 0], [0x05, 0, its.target, 0]]);
}

/// DTB の interrupts (その機器のもの) をこのカーネルの番号に
pub fn from_dt(compatible: &str) -> Option<u32> {
    match ctrl() {
        Ctrl::Gic { .. } | Ctrl::Gic3 { .. } => {
            // <種類 番号 flags>: 種類 0 = SPI, 1 = PPI
            let kind = dtb::irq_cell(compatible, 0)?;
            let n = dtb::irq_cell(compatible, 1)?;
            Some(if kind == 1 { 16 + n } else { 32 + n })
        }
        Ctrl::Bcm { .. } => {
            let bank = dtb::irq_cell(compatible, 0)?;
            let n = dtb::irq_cell(compatible, 1)?;
            Some(64 + bank * 32 + n)
        }
    }
}

/// 装置の割り込みの表 (Linux の request_irq: 番号と、来たときに呼ぶもの)。装置を起こすとき (起動のときか、modprobe の
/// とき) に request で置く。タイマ、IPI、uart は trap.rs が自分で見る (いつもある core のもの)。番号 0 (IPI) は空き
const NR_ACTIONS: usize = 16;
static ACTIONS: [(AtomicU32, AtomicUsize); NR_ACTIONS] = [const { (AtomicU32::new(0), AtomicUsize::new(0)) }; NR_ACTIONS];
/// 置くほうだけ (同時に modprobe されても同じところに置かないように)。割り込みのほうはロックなしで読む
static REQUEST: crate::spinlock::SpinLock<()> = crate::spinlock::SpinLock::new(());

/// ほかの番号へまわす割り込み (from, to)。MSI-X の 2 つ目からの口 (NVMe の admin のキュー、virtio の設定の変化) を、
/// ドライバの 1 つの割り込みの handler に渡す
const NR_ALIAS: usize = 16;
static ALIAS: [(AtomicU32, AtomicU32); NR_ALIAS] = [const { (AtomicU32::new(0), AtomicU32::new(0)) }; NR_ALIAS];

/// 割り込み from が来たら to の handler を (番号 to で) 呼ぶ。from は to を request したときに有効にする
pub fn alias(from: u32, to: u32) {
    let g = REQUEST.lock();
    let has = ACTIONS.iter().any(|a| a.0.load(Ordering::Relaxed) == to);
    let Some((f, t)) = ALIAS.iter().find(|a| a.0.load(Ordering::Relaxed) == 0) else { panic!("irq: more than {} aliases", NR_ALIAS) };
    t.store(to, Ordering::Relaxed);
    f.store(from, Ordering::Release);
    drop(g);
    if has {
        enable(from);
    }
}

/// SPI id を edge で受ける (Linux の irq_set_irq_type の IRQ_TYPE_EDGE_RISING: ACPI の _CRS の Interrupt の Edge)。
/// 有効にする (request) 前に。GIC でなければ何もしない
pub fn set_edge(id: u32) {
    if let (Ctrl::Gic { d, .. } | Ctrl::Gic3 { d, .. }, 32..LPI_BASE) = (ctrl(), id) {
        let r = d + GICD_ICFGR + (id as usize / 16) * 4;
        wr(r, rd(r) | 2 << ((id % 16) * 2));
    }
}

/// 割り込み id が来たら handler(id) を呼ぶようにして、割り込みを有効にする (id にまわす alias の番号も)。同じ番号と
/// 同じ handler はいちどだけ、同じ番号でちがう handler は並べて置く (Linux の IRQF_SHARED: PCI の INTx の線は
/// 装置どうしで分けあう。どれも自分の装置の理由を読んで、自分のでなければ何もしない)
pub fn request(id: u32, handler: fn(u32)) {
    assert!(id != 0, "irq: request of 0");
    let g = REQUEST.lock();
    let same = |a: &&(AtomicU32, AtomicUsize)| a.0.load(Ordering::Relaxed) == id && a.1.load(Ordering::Relaxed) == handler as usize;
    let slot = ACTIONS.iter().find(same).or_else(|| ACTIONS.iter().find(|a| a.0.load(Ordering::Relaxed) == 0));
    let Some((n, h)) = slot else { panic!("irq: more than {} handlers", NR_ACTIONS) };
    h.store(handler as usize, Ordering::Relaxed);
    n.store(id, Ordering::Release);
    drop(g);
    enable(id);
    for (f, _) in ALIAS.iter().filter(|a| a.1.load(Ordering::Relaxed) == id) {
        let from = f.load(Ordering::Acquire);
        if from != 0 {
            enable(from);
        }
    }
}

/// 割り込み id に置いたものをみな呼ぶ (alias なら、まわす先のもの。なければ false: trap.rs が知らない割り込みとして
/// 出す)
pub fn handle(id: u32) -> bool {
    let id = ALIAS.iter().find(|a| a.0.load(Ordering::Acquire) == id).map_or(id, |a| a.1.load(Ordering::Relaxed));
    let mut any = false;
    for (n, h) in &ACTIONS {
        if n.load(Ordering::Acquire) == id {
            // SAFETY: request が fn(u32) だけを置く
            let f: fn(u32) = unsafe { core::mem::transmute::<usize, fn(u32)>(h.load(Ordering::Relaxed)) };
            f(id);
            any = true;
        }
    }
    any
}

pub fn enable(id: u32) {
    match ctrl() {
        Ctrl::Gic { d, .. } => {
            let i = id as usize;
            mmio::w8(d + GICD_IPRIORITYR + i, 0);
            if i >= 32 {
                // SPI は cpu0 に届ける
                mmio::w8(d + GICD_ITARGETSR + i, 1);
            }
            wr(d + GICD_ISENABLER + (i / 32) * 4, 1 << (i % 32));
        }
        Ctrl::Gic3 { .. } if id >= LPI_BASE => its_enable(id),
        Ctrl::Gic3 { d, r } => {
            let i = id as usize;
            if i < 32 {
                // SGI と PPI はこの CPU の redistributor で
                let s = my_redist(r) + GICR_SGI;
                mmio::w8(s + GICD_IPRIORITYR + i, 0);
                wr(s + GICD_ISENABLER, 1 << i);
            } else {
                // SPI は group 1、cpu0 (affinity 0) へ
                wr(d + GICD_IGROUPR + (i / 32) * 4, rd(d + GICD_IGROUPR + (i / 32) * 4) | 1 << (i % 32));
                mmio::w8(d + GICD_IPRIORITYR + i, 0);
                mmio::w64(d + GICD_IROUTER + i * 8, 0);
                wr(d + GICD_ISENABLER + (i / 32) * 4, 1 << (i % 32));
            }
        }
        Ctrl::Bcm { local, arm } => {
            if id == TIMER {
                let r = local + LOCAL_TIMER_CTL0 + 4 * core_no();
                wr(r, rd(r) | SRC_CNTV);
            } else if id >= 64 {
                let (bank, n) = ((id - 64) / 32, (id - 64) % 32);
                let reg = match bank {
                    0 => ENABLE_BASIC,
                    1 => ENABLE_1,
                    _ => ENABLE_2,
                };
                wr(arm + reg, 1 << n);
            }
        }
    }
}

/// いま来ている割り込み。番号は id で (なければ SPURIOUS)。complete にはこの値のまま渡す
/// (GIC の SGI は送り元の CPU の番号も入っていて、EOIR にもそれが要る)
pub fn claim() -> u32 {
    match ctrl() {
        Ctrl::Gic { c, .. } => rd(c + GICC_IAR),
        Ctrl::Gic3 { .. } => {
            let v: u64;
            unsafe { core::arch::asm!("mrs {}, S3_0_C12_C12_0", out(reg) v) }; // ICC_IAR1_EL1
            v as u32
        }
        Ctrl::Bcm { local, arm } => {
            let core = core_no();
            let src = rd(local + LOCAL_IRQ_SRC0 + 4 * core);
            if src & SRC_MBOX0 != 0 {
                wr(local + LOCAL_MBOX0_CLR + 0x10 * core, !0);
                return IPI;
            }
            if src & SRC_CNTV != 0 {
                return TIMER;
            }
            if src & SRC_GPU != 0 {
                let p1 = rd(arm + PENDING_1) & rd(arm + ENABLE_1);
                if p1 != 0 {
                    return 64 + 32 + p1.trailing_zeros();
                }
                let p2 = rd(arm + PENDING_2) & rd(arm + ENABLE_2);
                if p2 != 0 {
                    return 64 + 64 + p2.trailing_zeros();
                }
            }
            SPURIOUS
        }
    }
}

pub fn complete(id: u32) {
    match ctrl() {
        Ctrl::Gic { c, .. } => wr(c + GICC_EOIR, id),
        Ctrl::Gic3 { .. } => unsafe { core::arch::asm!("msr S3_0_C12_C12_1, {}", "isb", in(reg) id as u64) }, // ICC_EOIR1_EL1
        Ctrl::Bcm { .. } => {}
    }
}
