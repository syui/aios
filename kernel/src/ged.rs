// ACPI の装置のドライバ: GED (ACPI0013。Linux の drivers/acpi/evged.c の acpi-ged) と電源ボタン (PNP0C0C と、PC の固定の
// ボタン LNXPWRBN。drivers/acpi/button.c の acpi-button)
//   GED: _CRS の割り込み (Extended Interrupt の記述) を受けて、_EVT (なければ _Exx か _Lxx) をその番号で動かす
//   (aml.rs)。ボタン: Notify (0x80) で input の "Power Button" に KEY_POWER を押して放す (init が見て止める:
//   systemd-logind の HandlePowerKey)。QEMU の system_powerdown は GED の ESEL に 2 を立てて割り込み (SPI 41) を
//   出し、_EVT が Notify (PWRB, 0x80) する。固定のボタンは PM1 のできごとで、SCI の割り込みで来る (arch の power.rs)
use crate::aml::{self, Obj};
use crate::cell::Bkl;
use alloc::string::String;
use alloc::vec::Vec;

const KEY_POWER: u16 = 116;
const KEY_WAKEUP: u16 = 143;
/// input の bustype (Linux の BUS_HOST)
const BUS_HOST: u16 = 0x19;
/// Notify の値 (Linux の ACPI_BUTTON_NOTIFY_STATUS)
const NOTIFY_STATUS: u64 = 0x80;

/// GED の割り込み (番号、edge か、GED の名前空間の番号)
static GEDS: Bkl<Vec<(u32, u32, bool, usize)>> = Bkl::new(Vec::new());
/// 電源ボタン (名前空間の番号、input の番号)
static BUTTONS: Bkl<Vec<(usize, usize)>> = Bkl::new(Vec::new());
/// 固定のボタンの「名前空間の番号」(名前空間にはない)
pub const FIXED: usize = usize::MAX;

/// 名前 n の _HID
fn hid_of(n: usize) -> Option<String> {
    match aml::eval_child(n, b"_HID", &[])? {
        Obj::Int(v) => Some(String::from_utf8_lossy(&crate::acpi::eisa(v as u32)[..7]).into()),
        Obj::Str(s) => Some(s),
        _ => None,
    }
}

/// _STA が present (なければ present)
fn present(n: usize) -> bool {
    match aml::eval_child(n, b"_STA", &[]) {
        Some(Obj::Int(s)) => s & 1 != 0,
        _ => true,
    }
}

/// ACPI の機械なら、電源ボタンと GED を起こす (Linux の acpi_button_probe と ged_probe)
pub fn init() {
    if !crate::acpi::present() {
        return;
    }
    let devs: Vec<(usize, String)> = (0..aml::nodes().len()).filter(|&n| aml::nodes()[n].dev && present(n)).filter_map(|n| Some((n, hid_of(n)?))).collect();
    for (n, _) in devs.iter().filter(|d| d.1 == "PNP0C0C") {
        button_add(*n);
    }
    for (n, _) in devs.iter().filter(|d| d.1 == "ACPI0013") {
        ged_add(*n);
    }
    if let Some(irq) = crate::arch::power::button_init() {
        button_add(FIXED);
        crate::irqact::request(irq, sci_irq);
    }
}

/// 固定の電源ボタンがあるか
pub fn fixed() -> bool {
    crate::arch::power::has_button()
}

/// SCI の割り込み (ほかのできごとは有効にしていない)
fn sci_irq(_id: u32) {
    if crate::arch::power::button_pressed() {
        notify(FIXED, NOTIFY_STATUS);
    }
}

fn button_add(n: usize) {
    let mut bits = crate::input::Bits::default();
    // EV_SYN と EV_KEY、KEY_POWER と KEY_WAKEUP
    bits[0] = alloc::vec![0x03];
    bits[1] = alloc::vec![0; KEY_WAKEUP as usize / 8 + 1];
    for k in [KEY_POWER, KEY_WAKEUP] {
        bits[1][k as usize / 8] |= 1 << (k % 8);
    }
    let caps = crate::input::Caps { id: [BUS_HOST, 0, 1, 0], bits, ..Default::default() };
    let Some(inp) = crate::input::add("Power Button".into(), caps) else { return };
    BUTTONS.get().push((n, inp));
    if n == FIXED {
        println!("ACPI: button: Power Button [PWRF]");
        return;
    }
    aml::install_notify(n, notify);
    let p = aml::path(n);
    println!("ACPI: button: Power Button [{}]", p.rsplit('.').next().unwrap_or(&p));
}

/// _CRS の割り込みの (番号, flags (1 ビットめが edge、2 ビットめが下で来る)): Extended Interrupt の記述 (大きい項目 0x89:
/// 長さ、flags、数、番号) と、IRQ の記述 (小さい項目 0x22 と 0x23: 番号のビット、flags。flags がなければ上、エッジ)
pub fn irqs(crs: &[u8]) -> Vec<(u32, u8)> {
    let mut v = Vec::new();
    let mut i = 0;
    while let Some(&t) = crs.get(i) {
        // 小さい項目 (End Tag で終わり)
        if t & 0x80 == 0 {
            if t >> 3 == 0x0f {
                break;
            }
            let len = (t & 7) as usize;
            if t >> 3 == 4
                && let Some(e) = crs.get(i + 1..i + 1 + len)
                && len >= 2
            {
                // flags は 0 ビットめがエッジ、3 ビットめが下
                let f = e.get(2).map_or(2, |f| (f & 1) << 1 | (f >> 3 & 1) << 2);
                let m = u16::from_le_bytes([e[0], e[1]]);
                v.extend((0..16).filter(|k| m & 1 << k != 0).map(|k| (k, f)));
            }
            i += 1 + len;
            continue;
        }
        let Some(len) = crs.get(i + 1..i + 3).map(|l| u16::from_le_bytes([l[0], l[1]]) as usize) else { break };
        if t == 0x89
            && len >= 2
            && let Some(e) = crs.get(i + 3..i + 3 + len)
        {
            v.extend(e[2..].chunks_exact(4).take(e[1] as usize).map(|g| (u32::from_le_bytes([g[0], g[1], g[2], g[3]]), e[0] & 6)));
        }
        i += 3 + len;
    }
    v
}

/// _CRS の割り込みを受ける
fn ged_add(n: usize) {
    let Some(Obj::Buf(crs)) = aml::eval_child(n, b"_CRS", &[]) else { return };
    for (g, flags) in irqs(&crs) {
        let (irq, edge) = (crate::irq::from_gsi(g), flags & 2 != 0);
        if edge {
            crate::irq::set_edge(irq);
        } else if flags & 4 == 0 {
            crate::irq::set_high(irq);
        }
        GEDS.get().push((irq, g, edge, n));
        crate::irqact::request(irq, ged_irq);
    }
}

/// GED の割り込み: _EVT (番号)、なければ _Exx か _Lxx (Linux の acpi_ged_irq_handler)
fn ged_irq(irq: u32) {
    let gs: Vec<(u32, bool, usize)> = GEDS.get().iter().filter(|g| g.0 == irq).map(|g| (g.1, g.2, g.3)).collect();
    // id は ACPI の番号 (GSI)
    for (id, edge, n) in gs {
        let ok = match aml::child(n, b"_EVT") {
            Some(m) => aml::eval(m, &[Obj::Int(id as u64)]).is_some(),
            None if id <= 255 => {
                let s = alloc::format!("_{}{:02X}", if edge { 'E' } else { 'L' }, id);
                s.as_bytes().try_into().ok().and_then(|seg: [u8; 4]| aml::eval_child(n, &seg, &[])).is_some()
            }
            None => false,
        };
        if !ok {
            println!("acpi-ged: {}: event method failed", aml::path(n));
        }
    }
}

/// ボタンへの Notify: 0x80 なら KEY_POWER を押して放す (Linux の acpi_button_notify)
fn notify(n: usize, v: u64) {
    if v != NOTIFY_STATUS {
        return;
    }
    let Some(&(_, inp)) = BUTTONS.get().iter().find(|b| b.0 == n) else { return };
    crate::input::report(inp, &[(1, KEY_POWER, 1)]);
    crate::input::report(inp, &[(1, KEY_POWER, 0)]);
}

/// 名前 n の装置につないだドライバ (sysfs.rs の platform の装置の driver)
pub fn driver(n: usize) -> Option<&'static str> {
    if BUTTONS.get().iter().any(|b| b.0 == n) {
        Some("acpi-button")
    } else if GEDS.get().iter().any(|g| g.3 == n) {
        Some("acpi-ged")
    } else {
        None
    }
}

/// 入力の装置 inp が電源ボタンなら、その名前空間の番号 (sysfs.rs の inputN の親)
pub fn button_of(inp: usize) -> Option<usize> {
    BUTTONS.get().iter().find(|b| b.1 == inp).map(|b| b.0)
}
