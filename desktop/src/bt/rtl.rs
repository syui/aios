// Realtek の Bluetooth の部品 (RTL8761BU: USB の小さなものの多く) は、つなぐたびにファームウェアを送らないと LE などが
// ちゃんと動かない。Linux の drivers/bluetooth/btrtl.c と同じ手順: 版を見て、合うファイルから、この ROM の版のための
// ところを切り出し、設定 (config) をつなげて、252 バイトずつ送る
use super::hci::Hci;
use std::path::Path;

/// 会社の番号 (Read Local Version の manufacturer)
pub const REALTEK: u16 = 0x005d;
const DIR: &str = "/usr/lib/firmware/rtl_bt";
const DOWNLOAD: u16 = 0xfc20;
const READ_REG: u16 = 0xfc61;
const DROP: u16 = 0xfc66;
const ROM_VERSION: u16 = 0xfc6d;
const PIECE: usize = 252;

fn load(name: &str) -> Option<Vec<u8>> {
    let dir = std::env::var("AIBT_FIRMWARE").unwrap_or(DIR.into());
    std::fs::read(Path::new(&dir).join(name)).ok()
}

/// ファイルの中から、ROM の版 (rom + 1) のための patch を (Linux の rtlbt_parse_firmware)
fn patch(fw: &[u8], rom: u8) -> Option<Vec<u8>> {
    let u16at = |o: usize| Some(u16::from_le_bytes(fw.get(o..o + 2)?.try_into().ok()?) as usize);
    let u32at = |o: usize| Some(u32::from_le_bytes(fw.get(o..o + 4)?.try_into().ok()?) as usize);
    if !fw.starts_with(b"Realtech") || !fw.ends_with(&[0x51, 0x04, 0xfd, 0x77]) {
        return None;
    }
    let n = u16at(12)?;
    let i = (0..n).find(|i| u16at(14 + i * 2) == Some(rom as usize + 1))?;
    let (len, at) = (u16at(14 + n * 2 + i * 2)?, u32at(14 + n * 4 + i * 4)?);
    let mut p = fw.get(at..at + len)?.to_vec();
    let end = len.checked_sub(4)?;
    p[end..].copy_from_slice(&fw[8..12]);
    Some(p)
}

/// 部品を起こす。送ったファームウェアの版 (知らない部品なら None)
pub fn setup(h: &Hci) -> Result<Option<String>, String> {
    let fail = |what: &'static str| move |e: u8| format!("Realtek: {}: 0x{:02x}", what, e);
    let version = || h.cmd(0x1001, &[]).map_err(fail("version"));
    // hci_ver、hci_rev、lmp_ver、manufacturer、lmp_subver
    let rom = |v: &[u8]| v.len() >= 8 && (v[0], v[1], v[2], v[6], v[7]) == (0x0a, 0x0b, 0, 0x61, 0x87);
    let mut v = version()?;
    if !rom(&v) {
        // もうファームウェアが入っている (電気が切れずに、ほかの OS から来た): 捨てさせて、もう一度見る
        let r = h.cmd(READ_REG, &[0x10, 0x38, 0x04, 0x28, 0x80]).map_err(fail("register"))?;
        if r.get(..2) != Some(&[0x61, 0x87]) {
            return Ok(None);
        }
        h.send_only(DROP);
        std::thread::sleep(std::time::Duration::from_millis(200));
        v = version()?;
        if !rom(&v) {
            return Err(format!("Realtek: the old firmware is still there ({:02x?})", v));
        }
    }
    let rom = *h.cmd(ROM_VERSION, &[]).map_err(fail("ROM version"))?.first().ok_or("Realtek: no ROM version")?;
    let fw = load("rtl8761bu_fw.bin").ok_or("Realtek: no rtl_bt/rtl8761bu_fw.bin (sudo ap -S firmware-rtl8761bu)")?;
    let mut p = patch(&fw, rom).ok_or_else(|| format!("Realtek: rtl8761bu_fw.bin has nothing for ROM {}", rom))?;
    p.extend(load("rtl8761bu_config.bin").unwrap_or_default());
    // 番号は 0 から 0x7f、そのあとは 1 から。おしまいのものに 0x80 (ちょうど割りきれたら、空のものを送る)
    let last = p.len() / PIECE;
    for i in 0..=last {
        let idx = if i == 0 { 0 } else { (i - 1) % 0x7f + 1 } as u8 | if i == last { 0x80 } else { 0 };
        let mut b = vec![idx];
        b.extend(&p[i * PIECE..p.len().min((i + 1) * PIECE)]);
        h.cmd(DOWNLOAD, &b).map_err(fail("download"))?;
    }
    let v = version()?;
    Ok(Some(format!("{:02x}{:02x}{:02x}{:02x}", v[2], v[1], v[7], v[6])))
}
