#![allow(dead_code)] // aios (作る) と aiosd (確かめる) で使うものが違う
// カーネルの Image (aiboot と UEFI が読む。aarch64 は Linux の arm64 Image 形式、x86_64 は PE) を見わける、ELF から作る。
// llvm-objcopy -O binary と同じ: 中身のある PT_LOAD を物理アドレスの順に並べ、すき間は 0 で埋める
// (aios には objcopy がないので、aios build kernel が自分でする)

/// 起動できるカーネルなら、その CPU (std::env::consts::ARCH と同じ名前)。aarch64 は Image のヘッダーの印 (先頭から 0x38 に
/// "ARM\x64")、x86_64 は UEFI のプログラムの PE の頭 (aikernel の Image。Linux の bzImage も同じ)
pub fn kernel_arch(b: &[u8]) -> Option<&'static str> {
    if b.get(0x38..0x3c) == Some(b"ARM\x64") {
        return Some("aarch64");
    }
    const MACHINE_X86_64: [u8; 2] = 0x8664u16.to_le_bytes();
    const EFI_APPLICATION: [u8; 2] = 10u16.to_le_bytes();
    let pe = u32::from_le_bytes(b.get(0x3c..0x40)?.try_into().ok()?) as usize;
    let h = b.get(pe..)?;
    let x86 = b.starts_with(b"MZ") && h.starts_with(b"PE\0\0") && h.get(4..6) == Some(&MACHINE_X86_64) && h.get(24 + 68..24 + 70) == Some(&EFI_APPLICATION);
    x86.then_some("x86_64")
}

/// この機械で起動できるカーネルか。ちがえば、わけ
pub fn check(b: &[u8]) -> Result<(), String> {
    match kernel_arch(b) {
        Some(a) if a == std::env::consts::ARCH => Ok(()),
        Some(a) => Err(format!("a kernel for {}, but this machine is {}", a, std::env::consts::ARCH)),
        None => Err("not a kernel Image (the aikernel package has one in boot/Image)".into()),
    }
}

pub fn elf_to_image(elf: &[u8]) -> Result<Vec<u8>, String> {
    let u16_at = |o: usize| elf.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let u64_at = |o: usize| elf.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    if elf.get(0..4) != Some(b"\x7fELF") || elf.get(4) != Some(&2) {
        return Err("not a 64-bit ELF".into());
    }
    let (phoff, phentsize, phnum) = (u64_at(0x20).ok_or("bad ELF")? as usize, u16_at(0x36).ok_or("bad ELF")?, u16_at(0x38).ok_or("bad ELF")?);
    // (物理アドレス, ファイルの中の場所, 大きさ)
    let mut segs = Vec::new();
    for i in 0..phnum {
        let p = phoff + i * phentsize;
        let typ = elf.get(p..p + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).ok_or("bad ELF")?;
        let (off, paddr, filesz) = (u64_at(p + 8).ok_or("bad ELF")?, u64_at(p + 24).ok_or("bad ELF")?, u64_at(p + 32).ok_or("bad ELF")?);
        if typ == 1 && filesz > 0 {
            segs.push((paddr, off as usize, filesz as usize));
        }
    }
    let base = segs.iter().map(|s| s.0).min().ok_or("no loadable segment")?;
    let end = segs.iter().map(|s| s.0 + s.2 as u64).max().unwrap_or(base);
    let mut out = vec![0u8; (end - base) as usize];
    for (paddr, off, len) in segs {
        let src = elf.get(off..off + len).ok_or("segment outside the file")?;
        let at = (paddr - base) as usize;
        out[at..at + len].copy_from_slice(src);
    }
    if kernel_arch(&out).is_none() {
        return Err("the result has no kernel Image header (is this the aios kernel?)".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arm64() -> Vec<u8> {
        let mut b = vec![0u8; 0x100];
        b[..2].copy_from_slice(b"MZ");
        b[0x38..0x3c].copy_from_slice(b"ARM\x64");
        b
    }

    fn pe(machine: u16, subsystem: u16) -> Vec<u8> {
        let mut b = vec![0u8; 0x100];
        b[..2].copy_from_slice(b"MZ");
        b[0x3c] = 0x40;
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        b[0x44..0x46].copy_from_slice(&machine.to_le_bytes());
        b[0x9c..0x9e].copy_from_slice(&subsystem.to_le_bytes());
        b
    }

    #[test]
    fn tells_the_cpu_of_a_kernel() {
        assert_eq!(kernel_arch(&arm64()), Some("aarch64"));
        assert_eq!(kernel_arch(&pe(0x8664, 10)), Some("x86_64"));
        // 32 ビットの PE、UEFI のドライバ、途中で切れたもの、PE の場所がファイルの外、ELF、空
        for b in [pe(0x14c, 10), pe(0x8664, 11), pe(0x8664, 10)[..0x9d].to_vec(), [&b"MZ"[..], &[0xff; 0x80]].concat(), b"\x7fELF".repeat(0x40), vec![]] {
            assert_eq!(kernel_arch(&b), None);
        }
    }

    #[test]
    fn takes_only_kernels_for_this_machine() {
        let (mine, other) = if std::env::consts::ARCH == "x86_64" { (pe(0x8664, 10), arm64()) } else { (arm64(), pe(0x8664, 10)) };
        assert_eq!(check(&mine), Ok(()));
        assert!(check(&other).unwrap_err().contains("but this machine is"));
        assert!(check(b"hello").unwrap_err().contains("not a kernel Image"));
    }
}
