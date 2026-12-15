// PL011 UART。場所と割り込みは DTB から (なければ qemu virt の PA 0x0900_0000, SPI 1)
use super::mmio;

const DR: usize = 0x00;
const FR: usize = 0x18;
const IMSC: usize = 0x38;
const MIS: usize = 0x40;
const ICR: usize = 0x44;
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;
const INT_RX: u32 = 1 << 4;
const INT_TX: u32 = 1 << 5;
const INT_RT: u32 = 1 << 6;

static BASE: crate::cell::Early<usize> = crate::cell::Early::new(0);
static IRQ: crate::cell::Early<u32> = crate::cell::Early::new(33);
/// 物理アドレス (/sys の ttyAMA0 の iomem_base)
static PHYS: crate::cell::Early<usize> = crate::cell::Early::new(0);

// [lockless]
fn reg(off: usize) -> usize {
    BASE.val() + off
}

pub fn early_init() {
    let pa = crate::dtb::reg_of("arm,pl011", 0).map_or(0x0900_0000, |(a, _)| a as usize);
    PHYS.set(pa);
    BASE.set(super::memlayout::p2v(pa));
}

pub fn init() {
    if let Some(i) = super::irq::from_dt("arm,pl011") {
        IRQ.set(i);
    }
    mmio::w32(reg(IMSC), 0);
}

pub fn phys() -> usize {
    PHYS.val()
}

pub fn irq() -> u32 {
    IRQ.val()
}

/// 場所が決まったか
pub fn present() -> bool {
    BASE.val() != 0
}

/// 送れるか (FIFO に空きがある) と、1 文字送る
// [lockless]
pub fn tx_ready() -> bool {
    mmio::r32(reg(FR)) & FR_TXFF == 0
}

// [lockless]
pub fn tx(c: u8) {
    mmio::w32(reg(DR), c as u32);
}

/// 受けた文字があるか、と 1 文字読む
pub fn rx_ready() -> bool {
    mmio::r32(reg(FR)) & FR_RXFE == 0
}

pub fn rx() -> u8 {
    mmio::r32(reg(DR)) as u8
}

// [lockless]
fn mask(bits: u32, on: bool) {
    let im = mmio::r32(reg(IMSC));
    let want = if on { im | bits } else { im & !bits };
    if want != im {
        mmio::w32(reg(IMSC), want);
    }
}

/// 送信と受信の割り込みを受けるか
// [lockless]
pub fn tx_irq(on: bool) {
    mask(INT_TX, on);
}

pub fn rx_irq(on: bool) {
    mask(INT_RX | INT_RT, on);
}

/// 受信の割り込みが来ているか
// [lockless]
pub fn rx_pending() -> bool {
    mmio::r32(reg(MIS)) & (INT_RX | INT_RT) != 0
}

/// 来た割り込みを下げる (送信だけ、みな)
// [lockless]
pub fn ack_tx() {
    mmio::w32(reg(ICR), INT_TX);
}

pub fn ack() {
    mmio::w32(reg(ICR), INT_RX | INT_RT | INT_TX);
}
