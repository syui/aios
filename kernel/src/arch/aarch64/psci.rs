// PSCI: ファームウェア (か QEMU) に CPU を起こさせ、電源を切らせ、起こしなおさせる。呼び方 (hvc か smc) は DTB の /psci の
// method (ACPI なら FADT)

const SYSTEM_OFF: u64 = 0x8400_0008;
const SYSTEM_RESET: u64 = 0x8400_0009;

/// CPU_ON: 電源の入っていない CPU を entry (物理アドレス) から、x0 = ctx で走らせる
pub fn cpu_on(mpidr: u64, entry: u64, ctx: u64) -> i64 {
    const CPU_ON: u64 = 0xc400_0003;
    let r: i64;
    unsafe {
        match super::fw::psci_method() {
            Some("smc") => core::arch::asm!("smc #0", inout("x0") CPU_ON => r, in("x1") mpidr, in("x2") entry, in("x3") ctx, options(nostack)),
            _ => core::arch::asm!("hvc #0", inout("x0") CPU_ON => r, in("x1") mpidr, in("x2") entry, in("x3") ctx, options(nostack)),
        }
    }
    r
}

fn call(fid: u64) {
    match super::fw::psci_method() {
        Some("hvc") => unsafe { core::arch::asm!("hvc #0", in("x0") fid, options(nostack)) },
        Some("smc") => unsafe { core::arch::asm!("smc #0", in("x0") fid, options(nostack)) },
        _ => crate::println!("aios: no PSCI; halted"),
    }
}

/// ACPI の _S5 は使わない (PSCI で切る)
pub fn prepare(_s5: impl FnOnce() -> Option<(u8, u8)>) {}

/// 電源を切る。PSCI がなければ戻る
pub fn power_off() {
    call(SYSTEM_OFF);
}

/// 起こしなおす。PSCI がなければ戻る
pub fn restart() {
    call(SYSTEM_RESET);
}
