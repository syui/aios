// 16550 のシリアル (COM1: I/O ポート 0x3f8、ISA の割り込み 4)。115200 8N1
use super::cpu::{inb, outb};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

const COM1: u16 = 0x3f8;
const IER: u16 = COM1 + 1;
const IIR: u16 = COM1 + 2;
const LCR: u16 = COM1 + 3;
const MCR: u16 = COM1 + 4;
const LSR: u16 = COM1 + 5;
const LSR_DR: u8 = 1 << 0;
const LSR_THRE: u8 = 1 << 5;
const IER_RX: u8 = 1 << 0;
const IER_TX: u8 = 1 << 1;
/// 送る FIFO の深さ (16550A)
const FIFO: u32 = 16;

static PRESENT: AtomicBool = AtomicBool::new(false);
static IRQ: AtomicU32 = AtomicU32::new(0);
/// IER に書いたもの
static MASK: AtomicU8 = AtomicU8::new(0);
/// FIFO が空になってから、あと何文字入るか
static ROOM: AtomicU32 = AtomicU32::new(0);

pub fn early_init() {
    outb(IER, 0);
    outb(LCR, 0x80);
    outb(COM1, 1);
    outb(IER, 0);
    outb(LCR, 0x03);
    // FIFO を使う (消して、受けるほうは 1 文字から知らせる)。DTR、RTS、OUT2 (割り込みを線に出す)
    outb(IIR, 0x07);
    outb(MCR, 0x0b);
    // 口がなければ、読むと 0xff
    PRESENT.store(inb(LSR) != 0xff, Ordering::Relaxed);
}

/// 割り込みはレベルで受ける: 送るものと受けるものが重なっても取りこぼさない
pub fn init() {
    IRQ.store(super::irq::isa_level(4), Ordering::Relaxed);
}

/// I/O ポートの番号
pub fn phys() -> usize {
    COM1 as usize
}

pub fn irq() -> u32 {
    IRQ.load(Ordering::Relaxed)
}

pub fn present() -> bool {
    PRESENT.load(Ordering::Relaxed)
}

/// 送れるか: 空になったら FIFO の深さだけ続けて入れる
// [lockless]
pub fn tx_ready() -> bool {
    if ROOM.load(Ordering::Relaxed) > 0 {
        return true;
    }
    if inb(LSR) & LSR_THRE == 0 {
        return false;
    }
    ROOM.store(FIFO, Ordering::Relaxed);
    true
}

// [lockless]
pub fn tx(c: u8) {
    ROOM.store(ROOM.load(Ordering::Relaxed).saturating_sub(1), Ordering::Relaxed);
    outb(COM1, c);
}

pub fn rx_ready() -> bool {
    inb(LSR) & LSR_DR != 0
}

pub fn rx() -> u8 {
    inb(COM1)
}

// [lockless]
fn mask(bit: u8, on: bool) {
    let old = MASK.load(Ordering::Relaxed);
    let want = if on { old | bit } else { old & !bit };
    if want != old {
        MASK.store(want, Ordering::Relaxed);
        outb(IER, want);
    }
}

// [lockless]
pub fn tx_irq(on: bool) {
    mask(IER_TX, on);
}

pub fn rx_irq(on: bool) {
    mask(IER_RX, on);
}

// [lockless]
pub fn rx_pending() -> bool {
    MASK.load(Ordering::Relaxed) & IER_RX != 0 && inb(LSR) & LSR_DR != 0
}

/// 送信の割り込みは IIR を読むと下がる
// [lockless]
pub fn ack_tx() {
    inb(IIR);
}

pub fn ack() {
    inb(IIR);
}
