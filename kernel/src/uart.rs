// コンソールのシリアル。レジスタは arch の serial.rs (aarch64 は PL011、x86_64 は 16550)
// シリアルの口がなくてもよい (ふつうの PC)。画面にも出す (fbcon.rs)
//
// コンソールへの write はここの輪 (TX) にためて、送信の割り込みで少しずつ出す。
// 1 文字ごとの MMIO は仮想化だと 10 µs ほどかかるので、送り終わるまで待つと write 1 回で
// 何 ms も大きなロックを持つことになる (/proc/bkl の write)。カーネルの println はそのまま出す
// (止まったときにも見えるように)。輪に残っているものを先に出すので順番は変わらない
use crate::spinlock::SpinLock;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};
use crate::arch::serial as hw;
pub use crate::arch::serial::{irq, phys};

/// コンソールへの出力の輪 (送信の割り込みで出す)
struct Ring {
    buf: [u8; TXQ],
    head: usize,
    tail: usize,
}
const TXQ: usize = 32 * 1024;
static TX: SpinLock<Ring> = SpinLock::new(Ring { buf: [0; TXQ], head: 0, tail: 0 });
/// 輪が空くのを待って眠っている write がある (起こすには大きなロックがいる)
static TX_WAITING: AtomicBool = AtomicBool::new(false);

impl Ring {
    fn len(&self) -> usize {
        self.head - self.tail
    }
    /// FIFO にはいるだけ出す (QEMU の FIFO はいっぱいにならないので、1 回 32 文字まで。残りは割り込みで) [quirk qemu-uart-burst]。
    /// 空になったら送信の割り込みを止める
    // [lockless]
    fn drain(&mut self) {
        // lockless-ok: parts::off は起動のときに決まった印を読むだけ
        let upto = if crate::parts::off(crate::parts::Part::QemuUartBurst) { usize::MAX } else { self.tail + 32 };
        while self.tail != self.head && self.tail != upto && hw::tx_ready() {
            hw::tx(self.buf[self.tail % TXQ]);
            self.tail += 1;
        }
        hw::tx_irq(self.tail != self.head);
    }
    /// 全部出す (println の前と、止まるとき)
    fn flush(&mut self) {
        while self.tail != self.head {
            putc(self.buf[self.tail % TXQ]);
            self.tail += 1;
        }
    }
}

/// 輪の空き (コンソールの write はこれだけ書ける)
pub fn tx_room() -> usize {
    TXQ - TX.lock().len()
}

/// 空くのを待つ場所 (proc::sleep / wakeup)。眠る前に呼ぶ
pub fn tx_chan() -> usize {
    TX_WAITING.store(true, Ordering::Release);
    &TX as *const _ as usize
}

/// 割り込みのうち、大きなロックなしで片づくもの: 送信だけなら輪から次を出して true。
/// 受信があるか、空くのを待っている write を起こすなら false (intr へ)
// [lockless]
pub fn intr_fast() -> bool {
    if hw::rx_pending() {
        return false;
    }
    hw::ack_tx();
    TX.lock().drain();
    !TX_WAITING.load(Ordering::Acquire)
}

/// 輪に足して、はいるぶんだけ出しはじめる。空きより多ければ余りは捨てる (tx_room で確かめてから)
pub fn tx_push(b: &[u8]) {
    crate::fbcon::write(b, false);
    if !hw::present() {
        return;
    }
    let mut r = TX.lock();
    for &c in b.iter().take(TXQ - r.len()) {
        let h = r.head;
        r.buf[h % TXQ] = c;
        r.head += 1;
    }
    r.drain();
}

/// 何よりも先に (dtb::init のすぐ後): 出力の場所を決める
pub fn early_init() {
    hw::early_init();
}

/// 受信の割り込みを有効にする (irq::init の後)。口がなければ開けない: PC のつながっていない ISA の線は、上がったままに見える
/// ので、レベルで受けると鳴りつづけて、起動が進まない
pub fn init() {
    hw::init();
    if !hw::present() {
        return;
    }
    hw::rx_irq(true);
    crate::irq::enable(irq());
}

/// 受信した文字をすべてコンソールへ渡す
pub fn intr() {
    // 先に下げてから読む (読んだ後に下げると、その間に来た文字の割り込みを消してしまう)
    hw::ack();
    {
        let mut r = TX.lock();
        r.drain();
        // 待っていた write を起こす
        if TX_WAITING.swap(false, Ordering::AcqRel) {
            crate::proc::wakeup(&TX as *const _ as usize);
        }
    }
    rx();
}

/// 受信を止めている (端末の入力がいっぱい)
static RX_STOPPED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// 端末が読まれて場所が空いたら (tty::read から): 止めていた受信を再開して、たまっていたものを読む
pub fn rx_resume() {
    if !hw::present() || !RX_STOPPED.swap(false, Ordering::AcqRel) {
        return;
    }
    hw::rx_irq(true);
    rx();
}

/// FIFO から読んで端末へ。端末がいっぱいなら、読まずに受信の割り込みを止める (流れの制御: 文字は QEMU に残り、
/// 送り手 (端末に打つ人や test/vm.py) が待たされる。捨てない)
fn rx() {
    while hw::rx_ready() {
        if !crate::tty::console_room() {
            hw::rx_irq(false);
            RX_STOPPED.store(true, Ordering::Release);
            return;
        }
        let c = hw::rx();
        // Ctrl-] : 固まって見えるときのために、すべてのスレッドの状態をじかに出す (SysRq の t)
        if c == 0x1d {
            crate::debug::sysrq(b't');
            continue;
        }
        crate::console::intr(c);
    }
}

pub fn putc(c: u8) {
    if !hw::present() {
        return;
    }
    while !hw::tx_ready() {}
    hw::tx(c);
}

/// 落ちたときに (動いている CPU はもう 1 つだけ): 止めた CPU が持っていたかもしれない、字を出すためのロックを外す
pub fn force_unlock() {
    LOCK.force_unlock();
    TX.force_unlock();
    crate::kmsg::force_unlock();
    crate::fbcon::force_unlock();
}

pub struct Uart;

pub static LOCK: SpinLock<()> = SpinLock::new(());

impl fmt::Write for Uart {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        crate::kmsg::push(s);
        crate::fbcon::write(s.as_bytes(), true);
        // 先に輪のぶんを出してから (順番を守る)。ほかの CPU の割り込みが出しているところなら、終わるのを待つ (32 文字: 300 µs ほど。
        // 待たずに進むと、行のとちゅうに割りこみ、電源を切るときなら、のこりは出ないままになった)。いつまでもは待たない: 持って
        // いるのが、止められた CPU や、割りこまれた自分 (NMI) かもしれない
        for _ in 0..200_000 {
            if let Some(mut r) = TX.try_lock() {
                r.flush();
                break;
            }
            core::hint::spin_loop();
        }
        for b in s.bytes() {
            if b == b'\n' {
                putc(b'\r');
            }
            putc(b);
        }
        Ok(())
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _g = $crate::uart::LOCK.lock();
        let _ = write!($crate::uart::Uart, $($arg)*);
    }};
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => { $crate::print!("{}\n", format_args!($($arg)*)) };
}
