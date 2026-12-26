// AMD のチップセットの番犬 (Linux の drivers/watchdog/sp5100_tco.c)。Ryzen の PC もみなこれ。
//
// 8 バイトの MMIO (CONTROL と COUNT) で、1 秒ずつ数えて、終わるとすぐ起こしなおす。MMIO の場所と、動かしてよい印は、電源の
// レジスタ (PM) にある。そこへの行きかたが、SMBus の装置の番号と版でちがう:
//
//   Sp5100   SB600 と SB700: I/O の口 0xCD6/0xCD7 と設定空間
//   Sb800    SB800 から Bolton まで: I/O の口
//   Efch     Carrizo から: I/O の口 (版 0x51 = 17h 19h 世代からの Ryzen では、口がないので MMIO の 0xFED80300)
//
//   sp5100_tco.heartbeat=N  秒数 (60。Linux と同じ)。0 なら使わない
use crate::hwdog as dog;
use crate::drivers::bus::pci;
use crate::mmio::{r8, r32, w8, w32};
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

// 番犬のレジスタ
const CONTROL: usize = 0;
const COUNT: usize = 4;
const START: u32 = 1 << 0;
/// 鳴った印 (書くと消える)
const FIRED: u32 = 1 << 1;
/// 鳴ったら、電源を切る (0 なら起こしなおす)
const POWEROFF: u32 = 1 << 2;
const DISABLED: u32 = 1 << 3;
const TRIGGER: u32 = 1 << 7;

/// Efch の番犬の MMIO と、そのもう 1 つの窓 (ISACONTROL の印があるとき)、電源のレジスタ
const EFCH: u32 = 0xfeb0_0000;
const EFCH_ALT: u32 = 0xfed8_0b00;
const EFCH_PM: usize = 0xfed8_0300;

static BASE: AtomicUsize = AtomicUsize::new(0);

fn reg(o: usize) -> usize {
    BASE.load(Relaxed) + o
}

/// 電源のレジスタ: 仮想アドレスか、I/O の口の対
#[derive(Clone, Copy)]
struct Pm(Option<usize>);

impl Pm {
    fn read(self, i: u8) -> u8 {
        match self.0 {
            Some(va) => r8(va + i as usize),
            None => {
                crate::arch::port_out(0xcd6, 1, i as u64);
                crate::arch::port_in(0xcd7, 1) as u8
            }
        }
    }

    /// clear を消して set を立てる
    fn update(self, i: u8, clear: u8, set: u8) {
        let v = self.read(i) & !clear | set;
        match self.0 {
            Some(va) => w8(va + i as usize, v),
            None => {
                crate::arch::port_out(0xcd6, 1, i as u64);
                crate::arch::port_out(0xcd7, 1, v as u64);
            }
        }
    }

    fn read32(self, i: u8) -> u32 {
        (0..4).rev().fold(0, |v, k| v << 8 | self.read(i + k) as u32)
    }
}

/// 使ってよい MMIO か: ほかの装置の BAR や RAM と重ならないこと (Linux の request_mem_region)
fn free(pa: u32) -> bool {
    pa != 0 && !crate::efi::in_ram(pa as u64) && !(0xfec0_0000..0xfec0_1000).contains(&pa) && !pci::in_bar(pa as u64, 8)
}

/// 起動のとき (pci::init のあと)
pub fn init() {
    if !crate::arch::HAS_PORTS {
        return;
    }
    let ours = |d: &&pci::Dev| matches!((d.vendor, d.device), (0x1002, 0x4385) | (0x1022, 0x780b | 0x790b) | (0x1d94, 0x790b));
    let Some(d) = pci::devs().iter().find(ours) else { return };
    let Some(secs) = dog::secs("sp5100_tco.heartbeat", 60, 5, 0xffff) else { return };
    let mut pm = Pm(None);
    // 窓が開いていて、BAR0 のもの (ビット 0 だけ) なら、もう 1 つの窓もある
    let other = |v: u32| if v & 3 == 1 { (v & !0xfff) + 0xb00 } else { 0 };
    // 番犬の MMIO の場所と、MMIO を開けて、1 秒ずつにして、動かしてよいことにするもの
    let (at, alt, open): (u32, u32, &dyn Fn(Pm)) = match (d.device, d.revision) {
        (0x4385, 0..0x40) => (pm.read32(0x6c) & !7, other(d.config_in(0x9c, 4)), &|pm| {
            d.config_out(0x40, 4, d.config_in(0x40, 4) | 1 << 11);
            pm.update(0x69, 1 << 0, 3 << 1);
        }),
        (0x790b, 0x49..) | (0x780b, 0x41..) => {
            if d.revision >= 0x51 {
                let Some(va) = crate::memlayout::map_device(EFCH_PM, 8) else { return };
                pm = Pm(Some(va));
                // MMIO を開ける印は、数えはじめる印でもある
                pm.update(0x00, 0, 1 << 7);
            }
            let on = pm.read(0x00) & 1 << 7 != 0;
            if !on && d.revision >= 0x51 {
                println!("sp5100-tco: Failed to enable the timer");
                return;
            }
            let alt = if pm.read(0x04) & 1 << 1 != 0 { EFCH_ALT } else { 0 };
            (if on { EFCH } else { 0 }, alt, &|pm| pm.update(0x03, 3 << 2, 3 << 0))
        }
        _ => (pm.read32(0x48) & !7, other(pm.read32(0x24)), &|pm| {
            pm.update(0x4c, 0, 3 << 0);
            pm.update(0x48, 1 << 1, 1 << 0);
        }),
    };
    let Some(pa) = [at, alt].into_iter().find(|&a| free(a)) else {
        println!("sp5100-tco: no free MMIO for the watchdog ({:#x}, {:#x})", at, alt);
        return;
    };
    open(pm);
    let Some(va) = crate::memlayout::map_device(pa as usize, 8) else { return };
    BASE.store(va, Relaxed);
    let v = r32(reg(CONTROL));
    if v & DISABLED != 0 {
        println!("sp5100-tco: Watchdog hardware is disabled");
        return;
    }
    if v & FIRED != 0 {
        dog::was_restarted("sp5100-tco");
    }
    // 鳴った印を消し、起こしなおすほうにして、長い時間を入れてから止める
    w32(reg(CONTROL), v & !POWEROFF);
    set(0xffff);
    run(false);
    dog::register(dog::Chip { name: "sp5100-tco", run, ping, set, left: || Some(r32(reg(COUNT)) & 0xffff), unit_ms: 1000, count: secs, most: 0xffff });
    println!("sp5100-tco: initialized. heartbeat={} sec, MMIO {:#010x}", secs, pa);
}

fn set(count: u32) {
    w32(reg(COUNT), count);
}

fn ping() {
    w32(reg(CONTROL), r32(reg(CONTROL)) & !FIRED | TRIGGER);
}

fn run(on: bool) {
    let v = r32(reg(CONTROL)) & !FIRED;
    w32(reg(CONTROL), if on { v | START } else { v & !START });
}
