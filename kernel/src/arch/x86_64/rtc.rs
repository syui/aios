// 時計 (RTC): PC の CMOS (MC146818)。ポート 0x70 と 0x71
use super::cpu::{inb, outb};

/// EFI の GetTime には聞かない: CMOS があるし、呼ぶと落ちるファームウェアがある (Linux の RTC_DRV_EFI も !X86)
pub const EFI: bool = false;

fn cmos(i: u8) -> u8 {
    // 最上位のビットは NMI を止める印: 立てない
    outb(0x70, i);
    inb(0x71)
}

/// 秒、分、時、日、月、年、世紀 (FADT に書いてあるところ。QEMU と PC は 0x32)
fn fields() -> [u8; 7] {
    // 書きかえている途中 (レジスタ A の 7 ビットめ) を待つ
    for _ in 0..1_000_000 {
        if cmos(0x0a) & 0x80 == 0 {
            break;
        }
    }
    [0, 2, 4, 7, 8, 9, 0x32].map(cmos)
}

/// 1970 からの秒 (UTC とみる)。読めなければ None
pub fn read() -> Option<u64> {
    let mut a = fields();
    for _ in 0..8 {
        let b = fields();
        if a == b {
            break;
        }
        a = b;
    }
    let b = cmos(0x0b);
    let pm = a[2] & 0x80 != 0 && b & 2 == 0;
    a[2] &= 0x7f;
    // レジスタ B の 2 ビットめが 0 なら BCD
    let v = a.map(|x| if b & 4 == 0 { (x >> 4) as u64 * 10 + (x & 15) as u64 } else { x as u64 });
    let hour = if b & 2 == 0 { v[2] % 12 + if pm { 12 } else { 0 } } else { v[2] };
    let century = if (19..=99).contains(&v[6]) { v[6] } else { 20 };
    crate::timer::epoch_of((century * 100 + v[5]) as i64, v[4] as i64, v[3] as i64, hour, v[1], v[0])
}
