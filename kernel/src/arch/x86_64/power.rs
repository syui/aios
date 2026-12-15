// 電源を切る、起こしなおす: ACPI の PM1a と、リセットの口
use super::cpu::{inb, inw, outb, outw};

/// PM1a と PM1b に書く SLP_TYP (DSDT の _S5)
static S5: crate::cell::Early<Option<(u8, u8)>> = crate::cell::Early::new(None);

/// 起動のときに 1 度: _S5 を覚えておく (AML は extra なので、main.rs が動かして渡す。Linux の acpi_sleep_init)
pub fn prepare(s5: impl FnOnce() -> Option<(u8, u8)>) {
    S5.set(s5());
}

/// S5 (電源を切る)。FADT の PM1a_CNT に SLP_TYP と SLP_EN を書く。できなければ戻る
pub fn power_off() {
    let (Some((pm1a, pm1b)), Some((typ_a, typ_b))) = (super::tables::pm1_cnt(), S5.val()) else {
        crate::println!("aios: no ACPI S5; halted");
        return;
    };
    const SLP_EN: u16 = 1 << 13;
    let keep = |p: u16| inw(p) & !(7 << 10 | SLP_EN);
    outw(pm1a, keep(pm1a) | (typ_a as u16) << 10 | SLP_EN);
    if pm1b != 0 {
        outw(pm1b, keep(pm1b) | (typ_b as u16) << 10 | SLP_EN);
    }
    for _ in 0..10_000_000 {
        core::hint::spin_loop();
    }
}

/// 起こしなおす: FADT のリセットの口、PCI のリセット (0xcf9)、キーボードのコントローラ (0x64)、だめなら三重フォルト
pub fn restart() {
    if let Some((port, v)) = super::tables::reset_port() {
        outb(port, v);
        pause();
    }
    outb(0xcf9, 0x02);
    outb(0xcf9, 0x06);
    pause();
    for _ in 0..100_000 {
        if inb(0x64) & 2 == 0 {
            break;
        }
    }
    outb(0x64, 0xfe);
    pause();
    let none = [0u8; 10];
    unsafe { core::arch::asm!("lidt [{}]", "int3", in(reg) none.as_ptr()) };
}

fn pause() {
    for _ in 0..1_000_000 {
        core::hint::spin_loop();
    }
}
