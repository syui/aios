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

/// 電源を切る口: PM1a_CNT と PM1b_CNT のポート (b はないと 0)
pub fn pm1_cnt() -> Option<(u16, u16)> {
    let f = table("FACP")?;
    let port = |x: usize, old: usize| if f.len() >= x + 12 && f[x] == 1 && le(f, x + 4, 8) != 0 { le(f, x + 4, 8) } else { le(f, old, 4) } as u16;
    let (a, b) = (port(172, 64), port(184, 68));
    (a != 0).then_some((a, b))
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
