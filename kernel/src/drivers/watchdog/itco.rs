// Intel の ICH6 から 9 シリーズまでのチップセットの番犬 (TCO の第 2 版。Linux の drivers/watchdog/iTCO_wdt.c と、レジスタの場所を見つける
// drivers/mfd/lpc_ich.c)。数えるのは CPU の外の部品なので、CPU がみな割り込みを止めたまま止まっても、機械を起こしなおす。
//
// なでるのはカーネル (lastwords.rs の watch_dog: cpu0 の 1 秒ごとの tick と、落ちたあとの始末)。HEARTBEAT 秒なでなければ 1 度目の印がつき、
// もう HEARTBEAT 秒で起こしなおす。kernel.panic が 0 (落ちても止まったまま) のあいだは止めておく。
//   iTCO_wdt.heartbeat=N  秒数 (4〜613。Linux と同じ名前)。0 なら使わない
// ちがい: /dev/watchdog はソフトの番犬 (watchdog.rs) のまま。新しいチップセット (100 シリーズから: SMBus の装置の中にある) はまだ
use crate::drivers::bus::pci;
use crate::mmio::{r32, w32};
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};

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

// ACPI の I/O の口 (設定空間の 0x40) からの場所
const RLD: u16 = 0x60;
const STS1: u16 = 0x64;
const STS2: u16 = 0x66;
const CNT1: u16 = 0x68;
const TMR: u16 = 0x72;
/// CNT1: 数えるのを止める
const HALT: u16 = 0x0800;
/// RCBA (設定空間の 0xf0) の中の GCS と、その「起こしなおさない」の印
const GCS: usize = 0x3410;
const NO_REBOOT: u32 = 0x20;

const HEARTBEAT: u32 = 30;

/// ACPI の I/O の口 (0 なら番犬はない) と、GCS の仮想アドレス
static BASE: AtomicU16 = AtomicU16::new(0);
static GCS_VA: AtomicUsize = AtomicUsize::new(0);
static ON: AtomicBool = AtomicBool::new(false);

fn inw(port: u16) -> u16 {
    crate::arch::port_in(port, 2) as u16
}

fn outw(port: u16, v: u16) {
    crate::arch::port_out(port, 2, v as u64);
}

/// 起動のとき (pci::init のあと)
pub fn init() {
    if !crate::arch::HAS_PORTS {
        return;
    }
    let secs = crate::dtb::arg("iTCO_wdt.heartbeat").and_then(|v| v.parse().ok()).filter(|n| *n == 0 || (4..=613).contains(n)).unwrap_or(HEARTBEAT);
    let lpc = |d: &&pci::Dev| d.vendor == 0x8086 && d.class >> 8 == 0x0601 && IDS.iter().any(|r| (r.0..=r.1).contains(&d.device));
    let Some(d) = pci::devs().iter().find(lpc).filter(|_| secs != 0) else { return };
    let (base, rcba) = (d.config_in(0x40, 4) as u16 & 0xff80, d.config_in(0xf0, 4));
    if base == 0 || rcba & 1 == 0 {
        println!("iTCO_wdt: the firmware left it unmapped");
        return;
    }
    let Some(va) = crate::memlayout::map_device((rcba as usize & !0x3fff) + GCS, 4) else { return };
    GCS_VA.store(va, Ordering::Relaxed);
    if !allow_reboot(true) {
        println!("iTCO_wdt: unable to reset NO_REBOOT flag, device disabled by hardware/BIOS");
        return;
    }
    allow_reboot(false);
    // 前の起動の印: 2 度目まで鳴った (0x0002) なら、起こしなおしたのは番犬
    if inw(base + STS2) & 0x0002 != 0 {
        println!("iTCO_wdt: the last restart was by the watchdog: the machine had stopped");
    }
    outw(base + STS1, 0x0008);
    outw(base + STS2, 0x0002);
    outw(base + STS2, 0x0004);
    // 0.6 秒ずつ
    let n = (secs * 10 / 6) as u16;
    outw(base + TMR, inw(base + TMR) & 0xfc00 | n);
    if inw(base + TMR) & 0x3ff != n {
        println!("iTCO_wdt: it does not take the timeout");
        return;
    }
    BASE.store(base, Ordering::Relaxed);
    crate::lastwords::register_dog(pet);
    println!("iTCO_wdt: initialized. heartbeat={} sec, TCOBASE={:#06x}", secs, base + RLD);
}

/// GCS の「起こしなおさない」の印を外す・つける。書いたとおりになったか (外せない機械がある)
fn allow_reboot(yes: bool) -> bool {
    let va = GCS_VA.load(Ordering::Relaxed);
    let v = r32(va) & !NO_REBOOT | if yes { 0 } else { NO_REBOOT };
    w32(va, v);
    r32(va) == v
}

/// なでる (on でなければ止める)
fn pet(on: bool) {
    let base = BASE.load(Ordering::Relaxed);
    if on {
        outw(base + RLD, 1);
    }
    if ON.swap(on, Ordering::Relaxed) == on {
        return;
    }
    let cnt = inw(base + CNT1) & !HALT;
    if on {
        allow_reboot(true);
        outw(base + CNT1, cnt);
    } else {
        outw(base + CNT1, cnt | HALT);
        allow_reboot(false);
    }
}
