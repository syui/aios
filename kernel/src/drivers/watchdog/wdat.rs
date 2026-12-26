// ACPI の WDAT の番犬 (Linux の drivers/watchdog/wdat_wdt.c と drivers/acpi/acpi_watchdog.c)。
//
// 番犬のさわりかたを、ファームウェアが表に書いておいてくれる: 「数えはじめる」「はじめから」などのすることごとに、どのレジスタの
// どのビットに何を書くか。どの会社のチップセットでも同じに使えるので、表があれば、チップセットのドライバ (itco.rs と sp5100.rs)
// より先に使う (Linux の acpi_has_watchdog)。RTC のメモリにさわる表は、時計とぶつかるので使わない
//
//   wdat_wdt.timeout=N  秒数 (30)。0 なら使わない
//   acpi_no_watchdog    表を見ないで、チップセットのドライバを使う
use crate::hwdog as dog;
use crate::cell::Early;
use crate::mmio;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

// すること (ACPI_WDAT_*)
const RESET: u8 = 1;
const GET_COUNTDOWN: u8 = 4;
const SET_COUNTDOWN: u8 = 6;
const SET_RUNNING: u8 = 9;
const SET_STOPPED: u8 = 11;
const SET_REBOOT: u8 = 17;
const GET_STATUS: u8 = 32;
const SET_STATUS: u8 = 33;

// 命令。0x80 がつくと、書くときにほかのビットを残す
const READ_VALUE: u8 = 0;
const READ_COUNTDOWN: u8 = 1;
const WRITE_VALUE: u8 = 2;
const WRITE_COUNTDOWN: u8 = 3;
const KEEP: u8 = 0x80;

struct Op {
    action: u8,
    what: u8,
    port: bool,
    /// 1、2、4 バイト
    size: u32,
    shift: u8,
    /// I/O の口の番号か、仮想アドレス
    at: usize,
    value: u32,
    mask: u32,
}

static OPS: Early<Vec<Op>> = Early::new(Vec::new());
/// いま入れてある数
static COUNT: AtomicU32 = AtomicU32::new(0);

impl Op {
    fn read(&self) -> u32 {
        match (self.port, self.size) {
            (true, n) => crate::arch::port_in(self.at as u16, n) as u32,
            (_, 1) => mmio::r8(self.at) as u32,
            (_, 2) => mmio::r16(self.at) as u32,
            _ => mmio::r32(self.at),
        }
    }

    fn write(&self, v: u32) {
        match (self.port, self.size) {
            (true, n) => crate::arch::port_out(self.at as u16, n, v as u64),
            (_, 1) => mmio::w8(self.at, v as u8),
            (_, 2) => mmio::w16(self.at, v as u16),
            _ => mmio::w32(self.at, v),
        }
    }
}

/// 表の action の行を順に。読むものがあればその値、行が 1 つもなければ None
fn run(action: u8, param: u32) -> Option<u32> {
    let mut got = None;
    for op in OPS.get().iter().filter(|o| o.action == action) {
        let old = got.unwrap_or(0);
        got = Some(match op.what & !KEEP {
            READ_VALUE => (op.read() >> op.shift & op.mask == op.value) as u32,
            READ_COUNTDOWN => op.read() >> op.shift & op.mask,
            kind => {
                let v = (if kind == WRITE_VALUE { op.value } else { param } & op.mask) << op.shift;
                let keep = if op.what & KEEP != 0 { op.read() & !(op.mask << op.shift) } else { 0 };
                op.write(v | keep);
                old
            }
        });
    }
    got
}

fn set(count: u32) {
    COUNT.store(count, Relaxed);
    run(SET_COUNTDOWN, count);
}

/// 表の行 (24 バイト) を読む。使えない行なら None
fn op(e: &[u8]) -> Option<Op> {
    let word = |o: usize| u32::from_le_bytes([e[o], e[o + 1], e[o + 2], e[o + 3]]);
    let (space, shift, width) = (e[4], e[6], e[7]);
    let addr = word(8) as u64 | (word(12) as u64) << 32;
    let size = match width {
        1..=3 => 1u32 << (width - 1),
        _ => return None,
    };
    if shift >= 32 || e[1] & !KEEP > WRITE_COUNTDOWN {
        return None;
    }
    let at = match space {
        0 if addr & (size as u64 - 1) != 0 => return None,
        // ファームウェアのメモリ (ACPI NVS) にあることもある。RAM が 4 GiB の上にもあれば、その下の装置の穴もここ (穴は MTRR がキャッシュさせない)
        0 if crate::memlayout::is_mapped_ram(addr as usize, size as usize) => crate::memlayout::p2v(addr as usize),
        0 => crate::memlayout::map_device(addr as usize, size as usize)?,
        1 if crate::arch::HAS_PORTS && addr <= 0x1_0000 - size as u64 => addr as usize,
        _ => return None,
    };
    Some(Op { action: e[0], what: e[1], port: space == 1, size, shift, at, value: word(16), mask: word(20) })
}

/// 起動のとき。表があれば true (使えなくても、チップセットのドライバには渡さない: ファームウェアがそう決めた)
pub fn init() -> bool {
    if crate::dtb::flag("acpi_no_watchdog") {
        return false;
    }
    let Some(t) = crate::acpi::by_name(b"WDAT").filter(|t| t.len() >= 68) else { return false };
    let word = |o: usize| u32::from_le_bytes([t[o], t[o + 1], t[o + 2], t[o + 3]]);
    let rows: Vec<&[u8]> = t[68..].chunks_exact(24).take(word(64) as usize).collect();
    if rows.iter().any(|e| e[4] == 1 && e[9..16].iter().all(|&b| b == 0) && (0x70..0x74).contains(&e[8])) {
        println!("ACPI: watchdog: Skipping WDAT on this system because it uses RTC SRAM");
        return false;
    }
    // 頭の長さ (36)、PCI の場所 (40〜44: PCI の装置なら 0xff でない)、1 つ減る ms (48)、多いほうと少ないほうの数 (52、56)、印 (60)
    let (period, most, least) = (word(48), word(52), word(56));
    if t[60] & 1 == 0 {
        println!("wdat_wdt: turned off by the firmware (acpi_no_watchdog: use the chipset's own)");
        return true;
    }
    if t[40] != 0xff || t[42] != 0xff || t[43] != 0xff || t[44] != 0xff || period == 0 || least > most || most == 0 {
        println!("wdat_wdt: not a table this kernel can use");
        return true;
    }
    let in_secs = |n: u32| (n as u64 * period as u64).div_ceil(1000).min(1 << 20) as u32;
    let Some(secs) = dog::secs("wdat_wdt.timeout", 30, in_secs(least).max(1), (in_secs(most.saturating_add(1)) - 1).max(1)) else { return true };
    // Linux と同じく、知らないすることの行は飛ばすが、することのわかっている行が使えなければ、番犬ごと使わない
    let known = |a: u8| matches!(a, RESET | GET_COUNTDOWN | SET_COUNTDOWN | SET_RUNNING | SET_STOPPED | SET_REBOOT | GET_STATUS | SET_STATUS);
    let Some(ops) = rows.iter().filter(|e| known(e[0])).map(|e| op(e)).collect::<Option<Vec<Op>>>() else {
        println!("wdat_wdt: the table has a register this kernel cannot use");
        return true;
    };
    let has = |a: u8| ops.iter().any(|o| o.action == a);
    // 止められないものは使わない: 手順どおりに止めるときや、落ちても止まったままにするときに困る
    if ![RESET, SET_COUNTDOWN, SET_RUNNING, SET_STOPPED].into_iter().all(has) {
        println!("wdat_wdt: the table does not say how to start, stop and set it");
        return true;
    }
    OPS.set(ops);
    if run(GET_STATUS, 0).unwrap_or(0) != 0 {
        dog::was_restarted("wdat_wdt");
    }
    run(SET_STATUS, 0);
    run(SET_STOPPED, 0);
    run(SET_REBOOT, 0);
    let count = (secs as u64 * 1000 / period as u64).clamp(least.max(1) as u64, most as u64) as u32;
    dog::register(dog::Chip {
        name: "wdat_wdt",
        run: |on| {
            run(if on { SET_RUNNING } else { SET_STOPPED }, 0);
        },
        ping: || {
            run(RESET, COUNT.load(Relaxed));
        },
        set,
        left: || run(GET_COUNTDOWN, 0),
        unit_ms: period,
        count,
        most,
    });
    println!("wdat_wdt: initialized. timeout={} sec ({} of {} ms)", secs, count, period);
    true
}
