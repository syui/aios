// 時計 (RTC): PL031

/// EFI の GetTime にも聞く (ACPI の機械: RTC が表にない)
pub const EFI: bool = true;

/// 1970 からの秒。なければ None。UEFI から起動すると DTB の PL031 は disabled (ファームウェアの時計) だが、読むだけなので
/// それも使う。ACPI は PL031 を書かない (Linux は EFI の GetTime): QEMU の表 (OEM が BOCHS) なら virt の決まった場所
pub fn read() -> Option<u64> {
    let pa = if crate::dtb::present() {
        super::fw::reg_of_any("arm,pl031", 0)?.0 as usize
    } else if !crate::acpi::present() || super::fw::is_qemu() {
        0x0901_0000
    } else {
        return None;
    };
    Some(super::mmio::r32(super::memlayout::p2v(pa)) as u64)
}
