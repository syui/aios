// 電源を切る、起こしなおす: ACPI の PM1a と、リセットの口。固定の電源ボタン (PM1 のできごと)
use super::cpu::{inb, inw, outb, outw};

/// PM1a と PM1b に書く SLP_TYP (DSDT の _S5)
static S5: crate::cell::Early<Option<(u8, u8)>> = crate::cell::Early::new(None);
/// 電源を切る前に動かすもの (DSDT の _PTS)
static PTS: crate::cell::Early<Option<fn()>> = crate::cell::Early::new(None);

/// 起動のときに 1 度: _S5 と _PTS を覚えておく (AML は extra なので、main.rs が動かして渡す。Linux の acpi_sleep_init)
pub fn prepare(s5: impl FnOnce() -> Option<(u8, u8)>, pts: fn()) {
    S5.set(s5());
    PTS.set(Some(pts));
}

const PWRBTN: u16 = 1 << 8;
/// 固定の電源ボタンの、PM1 の状態のポート (a と b。ないと 0)
static BUTTON: crate::cell::Early<[u16; 2]> = crate::cell::Early::new([0; 2]);

/// 固定の電源ボタンがあるか
pub fn has_button() -> bool {
    super::tables::events().is_some_and(|e| e.button)
}

/// 起動のときに 1 度: 電源の口をファームウェアから預かり、ACPI のできごとをみな止めて、固定の電源ボタンがあればそれだけ
/// 有効にする。答えは、ボタンで来る割り込み (SCI) の番号 (Linux の acpi_enable_subsystem と acpi_ev_fixed_event_initialize)
pub fn button_init() -> Option<u32> {
    /// PM1 の、できごとを有効にするビット (タイマ、GBL、電源、スリープ、RTC)
    const FIXED: u16 = 1 | 1 << 5 | PWRBTN | 1 << 9 | 1 << 10;
    take_over();
    let e = super::tables::events()?;
    for (p, len) in e.gpe.into_iter().filter(|g| g.0 != 0) {
        for k in 0..len / 2 {
            outb(p + len / 2 + k, 0);
            outb(p + k, 0xff);
        }
    }
    for (sts, en) in e.pm1.into_iter().filter(|p| p.0 != 0) {
        // 起こしたときに押した分は、消してから
        outw(sts, FIXED);
        outw(en, inw(en) & !FIXED | if e.button { PWRBTN } else { 0 });
    }
    BUTTON.set(if e.button { e.pm1.map(|p| p.0) } else { [0; 2] });
    e.button.then(|| super::irq::from_gsi(e.sci))
}

/// SCI が来たとき: 電源ボタンが押されていれば消して true
pub fn button_pressed() -> bool {
    let mut hit = false;
    for p in BUTTON.val().into_iter().filter(|&p| p != 0) {
        if inw(p) & PWRBTN != 0 {
            outw(p, PWRBTN);
            hit = true;
        }
    }
    hit
}

/// ACPI のものにする (Linux の acpi_hw_set_mode): PM1a_CNT の SCI_EN が 0 なら、電源の口はまだファームウェア (SMI) のもの
fn take_over() {
    const SCI_EN: u16 = 1;
    let (Some((pm1a, _)), Some((port, v))) = (super::tables::pm1_cnt(), super::tables::acpi_enable()) else { return };
    if inw(pm1a) & SCI_EN != 0 {
        return;
    }
    outb(port, v);
    // Linux は 3 秒まで待つ
    let end = super::cpu::counter() + 3 * super::cpu::counter_freq();
    while inw(pm1a) & SCI_EN == 0 {
        if super::cpu::counter() > end {
            crate::println!("acpi: the firmware did not switch to ACPI mode");
            return;
        }
        core::hint::spin_loop();
    }
    crate::println!("acpi: switched to ACPI mode");
}

/// S5 (電源を切る)。FADT の PM1a_CNT に SLP_TYP と SLP_EN を書く。できなければ戻る
pub fn power_off() {
    let (Some((pm1a, pm1b)), Some((typ_a, typ_b))) = (super::tables::pm1_cnt(), S5.val()) else {
        crate::println!("aios: no ACPI S5; halted");
        return;
    };
    const SLP_EN: u16 = 1 << 13;
    if let Some(pts) = PTS.val() {
        pts();
    }
    // SLP_TYP だけを書いてから、SLP_EN も (Linux の acpi_hw_legacy_sleep)
    let keep = |p: u16| inw(p) & !(7 << 10 | SLP_EN);
    let (a, b) = (keep(pm1a) | (typ_a as u16) << 10, if pm1b != 0 { keep(pm1b) | (typ_b as u16) << 10 } else { 0 });
    for en in [0, SLP_EN] {
        outw(pm1a, a | en);
        if pm1b != 0 {
            outw(pm1b, b | en);
        }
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
