// Intel のチップセットの番犬 (TCO。Linux の drivers/watchdog/iTCO_wdt.c。レジスタの場所を見つけるのは drivers/mfd/lpc_ich.c と
// drivers/i2c/busses/i2c-i801.c)。数えるのは 0.6 秒ずつで、終わると 1 度目の印がつき、もう 1 度終わると起こしなおす
// (30 秒なら、止まってから 60 秒ほど)。
//
//   第 2 版  ICH6 から 9 シリーズまで: LPC の装置の ACPI の I/O の口の中。「起こしなおさない」の印は RCBA の GCS
//   第 4 版  100 と 200 シリーズ: SMBus の装置の中。印は、隠れている P2SB の装置の向こう (SBREG の SMBCTRL)
//   第 6 版  300 シリーズから: SMBus の装置の中。印は CNT1 の中
//
//   iTCO_wdt.heartbeat=N  秒数 (4〜613。Linux と同じ名前)。0 なら使わない
use crate::hwdog as dog;
use crate::drivers::bus::pci;
use crate::mmio::{r32, w32};
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicUsize, Ordering::Relaxed};

/// LPC の装置の番号 (lpc_ich.c の表の、第 2 版のもの)
const IDS: [(u16, u16); 16] = [
    (0x1c41, 0x1c5f),
    (0x1d40, 0x1d41),
    (0x1e40, 0x1e5f),
    (0x2640, 0x2642),
    (0x2670, 0x267f),
    (0x27b0, 0x27bd),
    (0x2810, 0x2815),
    (0x2912, 0x2919),
    (0x3a14, 0x3a1a),
    (0x3b00, 0x3b16),
    (0x5031, 0x5031),
    (0x8c40, 0x8c5f),
    (0x8cc1, 0x8cc6),
    (0x8d40, 0x8d5f),
    (0x9c40, 0x9c47),
    (0x9cc1, 0x9cc9),
];

/// SMBus の装置の番号 (i2c-i801.c の表の FEATURE_TCO_SPT と FEATURE_TCO_CNL)
const SPT: [u16; 7] = [0x19df, 0x9d23, 0xa123, 0xa1a3, 0xa223, 0xa2a3, 0xa3a3];
const CNL: [u16; 24] = [
    0x02a3, 0x06a3, 0x18df, 0x1bc9, 0x34a3, 0x38a3, 0x43a3, 0x4b23, 0x4d22, 0x4da3, 0x51a3, 0x54a3, 0x6e23, 0x7722, 0x7a23, 0x7aa3, 0x7e22, 0x7f23, 0x9da3, 0xa0a3, 0xa323, 0xae22, 0xe322, 0xe422,
];

// TCO の I/O の口からの場所
const RLD: u16 = 0x00;
const STS1: u16 = 0x04;
const STS2: u16 = 0x06;
const CNT1: u16 = 0x08;
const TMR: u16 = 0x12;
/// CNT1: 数えるのを止める、1 を書くとひっくりかえる印 (いつも 0 を書く)、(第 6 版) 起こしなおさない
const HALT: u16 = 1 << 11;
const NMI_NOW: u16 = 1 << 8;
const NO_REBOOT: u16 = 1 << 0;
/// TMR に入れられるいちばん大きな数 (10 ビット)
const MOST: u32 = 0x3ff;

/// 第 2 版の GCS の中の印
const GCS_BIT: u32 = 1 << 5;

/// I/O の口と、「起こしなおさない」の印のあるところ (0 なら CNT1 の中) とそのビット
static BASE: AtomicU16 = AtomicU16::new(0);
static FLAG: AtomicUsize = AtomicUsize::new(0);
static BIT: AtomicU32 = AtomicU32::new(0);

fn inw(reg: u16) -> u16 {
    crate::arch::port_in(BASE.load(Relaxed) + reg, 2) as u16
}

fn outw(reg: u16, v: u16) {
    crate::arch::port_out(BASE.load(Relaxed) + reg, 2, v as u64);
}

/// 100 シリーズから: (I/O の口, 印の物理アドレス (0 なら CNT1 の中), 印)
fn from_smbus() -> Option<(u16, usize, u32)> {
    let d = pci::devs().iter().find(|d| d.vendor == 0x8086 && d.class >> 8 == 0x0c05 && (SPT.contains(&d.device) || CNL.contains(&d.device)))?;
    // TCOCTL の TCO_BASE_EN と、TCOBASE
    let base = (d.config_in(0x54, 4) & 1 << 8 != 0).then(|| d.config_in(0x50, 4) & !1)?;
    let base = u16::try_from(base).ok().filter(|&b| b != 0)?;
    if CNL.contains(&d.device) {
        return Some((base, 0, 0));
    }
    let sbreg = p2sb_bar()?;
    Some((base, sbreg + if d.device == 0x19df { 0xcf_000c } else { 0xc6_000c }, 1 << 1))
}

/// P2SB (00:1f.1) の BAR。ファームウェアが隠していれば、読むあいだだけ出す (Linux の drivers/platform/x86/p2sb.c)
fn p2sb_bar() -> Option<usize> {
    const P2SBC: usize = 0xe0;
    const HIDE: u32 = 1 << 8;
    let r = pci::hidden(31, 1)?;
    // 同じところにほかの装置があれば、さわらない
    if r.read(0) != u32::MAX && r.read(8) >> 16 != 0x0580 {
        return None;
    }
    let hid = r.read(0) == u32::MAX;
    if hid {
        r.write(P2SBC, 0);
    }
    let bar = (r.read(0) != u32::MAX).then(|| (r.read(0x10) & !0xf) as u64 | (r.read(0x14) as u64) << 32);
    if hid {
        r.write(P2SBC, HIDE);
    }
    bar.filter(|&b| b != 0 && b < 1 << 46).map(|b| b as usize)
}

/// 9 シリーズまで
fn from_lpc() -> Option<(u16, usize, u32)> {
    let d = pci::devs().iter().find(|d| d.vendor == 0x8086 && d.class >> 8 == 0x0601 && IDS.iter().any(|r| (r.0..=r.1).contains(&d.device)))?;
    let (base, rcba) = (d.config_in(0x40, 4) as u16 & 0xff80, d.config_in(0xf0, 4));
    if base == 0 || rcba & 1 == 0 {
        println!("iTCO_wdt: the firmware left it unmapped");
        return None;
    }
    Some((base + 0x60, (rcba as usize & !0x3fff) + 0x3410, GCS_BIT))
}

/// 起動のとき (pci::init のあと)
pub fn init() {
    if !crate::arch::HAS_PORTS {
        return;
    }
    let Some(secs) = dog::secs("iTCO_wdt.heartbeat", 30, 4, 613) else { return };
    let Some((base, flag, bit)) = from_smbus().or_else(from_lpc) else { return };
    BASE.store(base, Relaxed);
    if flag != 0 {
        let Some(va) = crate::memlayout::map_device(flag, 4) else { return };
        FLAG.store(va, Relaxed);
        BIT.store(bit, Relaxed);
    }
    if !allow_reboot(true) {
        println!("iTCO_wdt: unable to reset NO_REBOOT flag, device disabled by hardware/BIOS");
        return;
    }
    // 前の起動の印: 2 度目まで鳴った (0x0002) なら、起こしなおしたのは番犬
    if inw(STS2) & 0x0002 != 0 {
        dog::was_restarted("iTCO_wdt");
    }
    run(false);
    outw(STS1, 0x0008);
    outw(STS2, 0x0002);
    if bit == GCS_BIT {
        outw(STS2, 0x0004);
    }
    let count = secs * 10 / 6;
    set(count);
    if inw(TMR) as u32 & MOST != count {
        println!("iTCO_wdt: it does not take the timeout");
        return;
    }
    dog::register(dog::Chip { name: "iTCO_wdt", run, ping: || outw(RLD, 1), set, left: || Some(inw(RLD) as u32 & MOST), unit_ms: 600, count, most: MOST });
    println!("iTCO_wdt: initialized. heartbeat={} sec, TCOBASE={:#06x}", secs, base);
}

/// 「起こしなおさない」の印を外す・つける。書いたとおりになったか (外せない機械がある)
fn allow_reboot(yes: bool) -> bool {
    match FLAG.load(Relaxed) {
        0 => {
            let v = inw(CNT1) & !(NMI_NOW | NO_REBOOT) | if yes { 0 } else { NO_REBOOT };
            outw(CNT1, v);
            inw(CNT1) & !NMI_NOW == v
        }
        va => {
            let bit = BIT.load(Relaxed);
            let v = r32(va) & !bit | if yes { 0 } else { bit };
            w32(va, v);
            r32(va) == v
        }
    }
}

fn set(count: u32) {
    outw(TMR, inw(TMR) & !(MOST as u16) | count as u16);
}

fn run(on: bool) {
    let cnt = |halt: u16| outw(CNT1, inw(CNT1) & !(NMI_NOW | HALT) | halt);
    if on {
        allow_reboot(true);
        cnt(0);
    } else {
        cnt(HALT);
        allow_reboot(false);
    }
}
