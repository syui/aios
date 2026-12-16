// ACPI の表のうち、PC だけのもの: MADT の IOAPIC と ISA の割り込みのつなぎかえ、FADT の電源とリセットの口
use alloc::vec::Vec;

fn table(name: &str) -> Option<&'static [u8]> {
    crate::acpi::sysfs_tables().into_iter().find(|t| t.0 == name).map(|t| t.1)
}

fn le(b: &[u8], at: usize, n: usize) -> u64 {
    b.get(at..at + n).map_or(0, |b| b.iter().rev().fold(0, |a, &c| a << 8 | c as u64))
}

/// ISA の割り込み isa が、GSI gsi に flags (線の向きと受けかた) でつながっている
pub struct Override {
    pub isa: u8,
    pub gsi: u32,
    pub flags: u16,
}

/// MADT の IOAPIC (番地、はじめの GSI) と、ISA のつなぎかえ
pub fn madt() -> (Vec<(u64, u32)>, Vec<Override>) {
    let (mut io, mut over) = (Vec::new(), Vec::new());
    let t = table("APIC").unwrap_or(&[]);
    let mut o = 44;
    while o + 2 <= t.len() {
        let n = t[o + 1] as usize;
        let Some(e) = t.get(o..o + n).filter(|_| n >= 2) else { break };
        match e[0] {
            1 if n >= 12 => io.push((le(e, 4, 4), le(e, 8, 4) as u32)),
            2 if n >= 10 => over.push(Override { isa: e[3], gsi: le(e, 4, 4) as u32, flags: le(e, 8, 2) as u16 }),
            _ => {}
        }
        o += n;
    }
    (io, over)
}

/// FADT の口のポート: 64 ビットのもの (x) が I/O ポートならそれ、なければ古い欄 (old)。ないと 0
fn port(f: &[u8], x: usize, old: usize) -> u16 {
    (if f.len() >= x + 12 && f[x] == 1 && le(f, x + 4, 8) != 0 { le(f, x + 4, 8) } else { le(f, old, 4) }) as u16
}

/// 電源を切る口: PM1a_CNT と PM1b_CNT のポート (b はないと 0)
pub fn pm1_cnt() -> Option<(u16, u16)> {
    let f = table("FACP")?;
    let (a, b) = (port(f, 172, 64), port(f, 184, 68));
    (a != 0).then_some((a, b))
}

/// ACPI のできごと (SCI) の口
pub struct Events {
    /// SCI の GSI
    pub sci: u32,
    /// PM1a と PM1b の、状態のポートと有効のポート (ないと 0)
    pub pm1: [(u16, u16); 2],
    /// GPE0 と GPE1 の、状態のポートと長さ (バイト。後ろ半分が有効のビット)。ないと 0
    pub gpe: [(u16, u16); 2],
    /// 固定の電源ボタンがあるか (PM1 の 8 ビットめ。FADT の PWR_BUTTON が立っていれば、ボタンは名前空間のものだけ)
    pub button: bool,
}

/// FADT から (Hardware-reduced ACPI なら None)
pub fn events() -> Option<Events> {
    const PWR_BUTTON: u64 = 1 << 4;
    const HW_REDUCED: u64 = 1 << 20;
    let f = table("FACP")?;
    let flags = le(f, 112, 4);
    let (a, b, half) = (port(f, 148, 56), port(f, 160, 60), le(f, 88, 1) as u16 / 2);
    if flags & HW_REDUCED != 0 || a == 0 || half < 2 {
        return None;
    }
    let pm1 = [a, b].map(|p| if p != 0 { (p, p + half) } else { (0, 0) });
    let gpe = [(port(f, 220, 80), le(f, 92, 1) as u16), (port(f, 232, 84), le(f, 93, 1) as u16)];
    Some(Events { sci: le(f, 46, 2) as u32, pm1, gpe, button: flags & PWR_BUTTON == 0 })
}

/// ACPI のものにする口: SMI_CMD のポートと、書く ACPI_ENABLE (どちらも 0 でないときだけ)
pub fn acpi_enable() -> Option<(u16, u8)> {
    let f = table("FACP")?;
    let (port, v) = (le(f, 48, 4) as u16, le(f, 52, 1) as u8);
    (port != 0 && v != 0).then_some((port, v))
}

/// FADT のリセットの口 (I/O ポートのときだけ) と、書く値
pub fn reset_port() -> Option<(u16, u8)> {
    let f = table("FACP")?;
    (f.len() >= 129 && le(f, 112, 4) & 1 << 10 != 0 && f[116] == 1).then(|| (le(f, 120, 8) as u16, f[128]))
}
