// ファームウェアの表 (DTB、ACPI) の、ARM だけのところ: GIC の割り込みの番号、PSCI の呼び方、GICv2m、PMU、QEMU の PL031
use crate::{acpi, dtb};

/// dtb::reg_of と同じだが、status が disabled のノードも (UEFI はファームウェアが使う RTC を
/// disabled にして渡す。読むだけなら使える)
pub fn reg_of_any(c: &str, i: usize) -> Option<(u64, u64)> {
    if !dtb::present() {
        return acpi::reg_of(c, i);
    }
    dtb::scan(|n| n.is_compatible(c).then(|| n.reg(i)).flatten())
}

/// compatible が c のノードの interrupts の i 番目のセル
pub fn irq_cell(c: &str, i: usize) -> Option<u32> {
    if !dtb::present() {
        return acpi_irq_cell(c, i);
    }
    dtb::scan(|n| (n.is_compatible(c) && n.enabled()).then(|| n.interrupt_cell(i)).flatten())
}

/// 同じものを ACPI から (DT の GIC の形: <種類 (0 = SPI、1 = PPI) 番号 flags>)
fn acpi_irq_cell(compatible: &str, idx: usize) -> Option<u32> {
    let i = acpi::INFO.get();
    let gsiv = match compatible {
        "arm,pl011" if i.uart != 0 => i.uart_gsiv,
        c => {
            let hid = acpi::hid_of(c)?;
            i.devs[..i.ndevs].iter().find(|d| acpi::hid_is(d, hid))?.gsiv
        }
    };
    match idx {
        0 => Some(if gsiv < 32 { 1 } else { 0 }),
        1 => Some(if gsiv < 32 { gsiv.saturating_sub(16) } else { gsiv - 32 }),
        2 => Some(4),
        _ => None,
    }
}

/// PSCI の呼び方 ("hvc" / "smc")。DTB がなければ ACPI の FADT、それもなければ qemu virt の hvc
pub fn psci_method() -> Option<&'static str> {
    if !dtb::present() {
        return if acpi::present() { acpi::psci_method() } else { Some("hvc") };
    }
    dtb::scan(|n| (n.is_compatible("arm,psci") || n.is_compatible("arm,psci-0.2") || n.is_compatible("arm,psci-1.0")).then(|| n.str("method")).flatten())
}

/// ハイパーバイザーの上か: PSCI を hvc で呼ぶ (ほんものの機械は smc)
pub fn guest() -> bool {
    psci_method() == Some("hvc")
}

/// MADT の GIC MSI Frame に書いた SPI のはじめと数 (flags の 0 ビット。なければ GICv2m の MSI_TYPER を読む)
pub fn msi_spis() -> Option<(u32, u32)> {
    acpi::INFO.get().msi_spis.filter(|_| acpi::present())
}

/// PMU の割り込み (MADT の GICC の Performance Interrupt。GIC の番号そのまま、0 はなし)
pub fn pmu_gsiv() -> u32 {
    acpi::INFO.get().perf_gsiv
}

/// QEMU の表か (OEM ID が BOCHS: ACPI に書いていない QEMU virt の PL031 を使ってよい)
pub fn is_qemu() -> bool {
    &acpi::INFO.get().oem == b"BOCHS "
}
