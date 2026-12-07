// xHCI (USB のホストコントローラ。Linux の drivers/usb/host/xhci*.c と、装置を数える drivers/usb/core/hub.c、message.c、
// HID の口を起こす drivers/hid/usbhid/hid-core.c): PCI の class 0c:03:30 の装置。UEFI の機械と UTM などの仮想機械の
// キーボードとマウスはたいていここにつながる (QEMU は -device qemu-xhci と usb-kbd、usb-mouse、usb-tablet)
//
//   起こす     ファームウェアから預かり (USB Legacy Support の OS Owned)、止めて HCRST、スロットの表 (DCBAA) と
//              scratchpad、コマンドのリング、イベントのリング (interrupter 0) を置いて走らせる
//   数える     つながっているルートのポートをリセットし (USB 2 のもの)、Enable Slot、Address Device。装置と設定の
//              descriptor と文字列 (メーカーと製品の名前) を読み、SET_CONFIGURATION
//   ハブ       USB 2 のハブ (class 9) は hub descriptor を読んで slot をハブに (Configure Endpoint)、ポートに電源を入れる。
//              上の段から順に (Linux の devnum と同じ順)、つながったポートをリセットして数える (slot context の Route
//              String と、HS のハブの下の LS と FS の装置は TT)
//   つなぐ     つないだり外したりは kthread の usb-hub (Linux の hub_wq): ルートのポートは Port Status Change のイベント、
//              ハブのポートはハブの状態の変化の割り込みの端点で知り、外れた装置 (とその下) を evdev、/dev/bus/usb、/sys
//              から消して slot を返し (Disable Slot)、つながった装置を数える (devnum は Linux の choose_devnum)。数える
//              あいだ、そのコントローラのイベントはこの thread が読む
//   HID        HID の口 (class 3) の割り込みの IN の端点を Configure Endpoint で開き、SET_IDLE (0)、report descriptor を
//              usbhid.rs で読んで /dev/input/eventN に (名前は Linux と同じ「メーカー 製品」、id は BUS_USB と bcdHID)。
//              report の届くたびにリングに戻す
//   割り込み   INTx (線は分けあう) と、来なかったときのためのタイマ
//
// 数えた装置の descriptor と文字列は、ルートハブ (USB 2 と USB 3 のバス) とともに sysusb.rs の /sys/bus/usb に (buses)。
// モジュール usbhid (modprobe usbhid で起こす。Linux の xhci_pci と usbhid)。まだ: USB 3 のハブの下の装置、HID でない
// 装置 (ストレージなど)、MSI と MSI-X、HID の端点が止まったとき (STALL) のなおし (端点 0 は Reset Endpoint でもどす)
use crate::cell::Bkl;
use crate::memlayout::v2p;
use crate::mmio::{r32, w32};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const PAGE: usize = crate::memlayout::PGSIZE;

// capability のレジスタ
const CAPLENGTH: usize = 0x00;
const HCSPARAMS1: usize = 0x04;
const HCSPARAMS2: usize = 0x08;
const HCCPARAMS1: usize = 0x10;
/// HCCPARAMS1 の LTC (Latency Tolerance Messaging: Linux の HCC_LTC)
const HCC_LTC: u32 = 1 << 6;
const DBOFF: usize = 0x14;
const RTSOFF: usize = 0x18;
// operational
const USBCMD: usize = 0x00;
const USBSTS: usize = 0x04;
const CRCR: usize = 0x18;
const DCBAAP: usize = 0x30;
const CONFIG: usize = 0x38;
const PORTSC: usize = 0x400;
const CMD_RS: u32 = 1 << 0;
const CMD_HCRST: u32 = 1 << 1;
const CMD_INTE: u32 = 1 << 2;
const STS_HCH: u32 = 1 << 0;
const STS_EINT: u32 = 1 << 3;
const STS_CNR: u32 = 1 << 11;
// runtime: interrupter 0
const IMAN: usize = 0x20;
const IMOD: usize = 0x24;
const ERSTSZ: usize = 0x28;
const ERSTBA: usize = 0x30;
const ERDP: usize = 0x38;
const IMAN_IP: u32 = 1 << 0;
const IMAN_IE: u32 = 1 << 1;
const ERDP_EHB: u64 = 1 << 3;
// PORTSC
const PORT_CCS: u32 = 1 << 0;
const PORT_PED: u32 = 1 << 1;
const PORT_PR: u32 = 1 << 4;
const PORT_PP: u32 = 1 << 9;
const PORT_PRC: u32 = 1 << 21;
/// 変わった印 (RW1C: CSC、PEC、WRC、OCC、PRC、PLC、CEC)
const PORT_CHANGES: u32 = 0x7f << 17;
/// 書くときに残すもの (Linux の xhci_port_state_to_neutral: XHCI_PORT_RO と XHCI_PORT_RWS。RW1C の変化の印と PED は
/// 書かない)
const PORT_KEEP: u32 = (1 << 0) | (1 << 3) | (0xf << 10) | (1 << 30) | (0xf << 5) | (1 << 9) | (0x3 << 14) | (0x7 << 25);

// TRB の種類
const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_DISABLE_SLOT: u32 = 10;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_EP: u32 = 12;
const TRB_EVALUATE_CTX: u32 = 13;
const TRB_RESET_EP: u32 = 14;
const TRB_SET_DEQ: u32 = 16;
const EV_TRANSFER: u32 = 32;
const EV_COMMAND: u32 = 33;
const EV_PORT_STATUS: u32 = 34;
const TRB_TC: u32 = 1 << 1;
const TRB_ISP: u32 = 1 << 2;
const TRB_IOC: u32 = 1 << 5;
const TRB_IDT: u32 = 1 << 6;
const DIR_IN: u32 = 1 << 16;
/// 完了の番号: うまくいった、短い
const CC_SUCCESS: u32 = 1;
const CC_SHORT: u32 = 13;

// ハブのポート (USB 2.0 の 11.24.2.7: wPortStatus と wPortChange のビット、SET_FEATURE と CLEAR_FEATURE の番号)
const PS_CONNECTION: u16 = 1 << 0;
const PS_ENABLE: u16 = 1 << 1;
const PS_RESET: u16 = 1 << 4;
const PS_LOW_SPEED: u16 = 1 << 9;
const PS_HIGH_SPEED: u16 = 1 << 10;
const HF_PORT_RESET: u16 = 4;
const HF_PORT_POWER: u16 = 8;
const HF_C_PORT_CONNECTION: u16 = 16;
const HF_C_PORT_RESET: u16 = 20;

/// 1 ページのリングの TRB の数 (最後はリングの先頭へもどる Link)
const RING_TRBS: usize = PAGE / 16;

/// 64 ビットのレジスタは下、上の順に 32 ビットずつ (Linux の xhci_write_64: lo_hi_writeq)
fn w64(a: usize, v: u64) {
    w32(a, v as u32);
    w32(a + 4, (v >> 32) as u32);
}

fn barrier() {
    // TRB と context を書いてから装置に知らせる (Linux の wmb)
    unsafe { core::arch::asm!("dsb st") };
}

/// コマンドと転送のリング (1 ページ、最後は Link)
struct Ring {
    base: *mut u32,
    pa: u64,
    enq: usize,
    cycle: u32,
}

impl Ring {
    fn new() -> Option<Ring> {
        let base = crate::kalloc::alloc()? as *mut u32;
        let pa = v2p(base as usize) as u64;
        let r = Ring { base, pa, enq: 0, cycle: 1 };
        r.write(RING_TRBS - 1, [pa as u32, (pa >> 32) as u32, 0, TRB_LINK << 10 | TRB_TC]);
        Some(r)
    }

    fn write(&self, i: usize, t: [u32; 4]) {
        unsafe {
            let p = self.base.add(i * 4);
            for (k, &v) in t[..3].iter().enumerate() {
                write_volatile(p.add(k), v);
            }
            // cycle のある 4 つめは最後に
            barrier();
            write_volatile(p.add(3), t[3]);
        }
    }

    /// TRB を置き (cycle をつけて)、その物理番地を返す
    fn push(&mut self, t: [u32; 4]) -> u64 {
        let i = self.enq;
        self.write(i, [t[0], t[1], t[2], t[3] & !1 | self.cycle]);
        let at = self.pa + (i * 16) as u64;
        self.enq += 1;
        if self.enq == RING_TRBS - 1 {
            // Link を渡れるように cycle をいまのものにして、先頭へ (cycle が変わる)
            let p = unsafe { self.base.add((RING_TRBS - 1) * 4 + 3) };
            unsafe { write_volatile(p, read_volatile(p) & !1 | self.cycle) };
            self.enq = 0;
            self.cycle ^= 1;
        }
        at
    }
}

/// イベントのリング (1 つの segment) と、その表 (ERST)
struct Events {
    base: *mut u32,
    pa: u64,
    deq: usize,
    cycle: u32,
}

impl Events {
    fn pop(&mut self) -> Option<[u32; 4]> {
        let p = unsafe { self.base.add(self.deq * 4) };
        if unsafe { read_volatile(p.add(3)) } & 1 != self.cycle {
            return None;
        }
        // cycle を見てから中身を読む
        unsafe { core::arch::asm!("dmb ld") };
        let t = core::array::from_fn(|k| unsafe { read_volatile(p.add(k)) });
        self.deq += 1;
        if self.deq == RING_TRBS {
            self.deq = 0;
            self.cycle ^= 1;
        }
        Some(t)
    }
}

/// HID の口の割り込みの端点
struct Hid {
    dci: u32,
    ring: Ring,
    /// report を受けるところ (1 ページ)
    buf: *mut u8,
    mps: u32,
    /// input.rs の番号
    input: usize,
    report: crate::usbhid::Report,
}

/// ハブの状態の変わったポートを知らせる割り込みの IN の端点 (Linux の hub->urb: ポートの bitmap)
struct Status {
    dci: u32,
    ring: Ring,
    buf: *mut u8,
    mps: u32,
}

/// 装置のある場所 (slot context の Route String、Root Hub Port Number、速さ、TT と、ハブのポートの道)
#[derive(Clone)]
struct At {
    /// ルートのポート (1 から)
    root: u32,
    /// Route String (ハブの段ごとに 4 ビット)
    route: u32,
    speed: u32,
    /// LS と FS の装置が HS のハブの下にあるときの TT (TT Hub Slot ID | TT Port Number << 8)
    tt: u32,
    /// ルートのポートの下のハブのポート (上から)
    hub: Vec<u8>,
}

/// USB の装置 (ルートのポートか、ハブのポートに)
struct Dev {
    slot: u32,
    ep0: Ring,
    /// output の device context (DCBAA が指す)
    out: *mut u8,
    in_ctx: *mut u8,
    hids: Vec<Hid>,
    /// 出した要求の数 (/sys の urbnum: UsbDev と分けあう)
    urbs: &'static AtomicU32,
    at: At,
    /// ハブならポートの数と TT Think Time
    hub: Option<(u8, u32)>,
    /// ハブの状態の変化の端点
    status: Option<Status>,
    /// /sys に見せているもの (BUSES の何番目と、そのバスの devs の何番目)
    sys: Option<(u8, u8)>,
}

struct Hc {
    op: usize,
    rt: usize,
    db: usize,
    /// context の大きさ (32 か 64 バイト)
    csz: usize,
    cmd: Ring,
    ev: Events,
    dcbaa: *mut u64,
    /// 制御転送の中身 (1 ページ)
    buf: *mut u8,
    irq: Option<u32>,
    devs: Vec<Dev>,
    /// ポートの数と、ポートの範囲ごとの USB の版 (Supported Protocol の capability: 版の上、はじめのポート、数)
    ports: u32,
    protos: Vec<(u8, u32, u32)>,
    ltc: bool,
    /// 数えた装置 (xHCI のルートのポートの番号、devs の番号と /sys に見せるもの。Linux と同じく、上の段から順に)
    found: Vec<(u32, usize, UsbDev)>,
    /// 下のポートをまだ見ていないハブ (devs の番号)
    hubq: Vec<usize>,
    /// コマンドや制御転送を待つあいだに読んだ、ほかのイベント (あとで service が)
    pending: VecDeque<[u32; 4]>,
    /// ハブの thread が装置を数えたり外したりしている (service はイベントを読まない)
    busy: bool,
    /// 状態の変わったルートのポート (Port Status Change: ハブの thread が見る)
    changed: Vec<u32>,
    /// ポートの状態が変わったハブ (slot の番号: 状態の変化の端点が知らせた)
    hubchg: Vec<u32>,
}

static HCS: Bkl<Vec<Hc>> = Bkl::new(Vec::new());
/// 起こしたか (modprobe を何度しても、コントローラのリセットとタイマを重ねない)
static STARTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn hcs() -> &'static mut Vec<Hc> {
    HCS.get()
}

/// 待つ (ms まで)。cond が true になれば true
fn wait_until(ms: u64, mut cond: impl FnMut() -> bool) -> bool {
    let end = crate::timer::uptime_ns() + ms * 1_000_000;
    while !cond() {
        if crate::timer::uptime_ns() > end {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// 待つ。ハブの thread では眠る (大きなロックを放す)、起こすとき (modprobe) は回って
fn delay_ms(ms: u64) {
    if !IN_HUB.load(Ordering::Relaxed) {
        wait_until(ms, || false);
        return;
    }
    let end = crate::timer::uptime_ns() + ms * 1_000_000;
    while crate::timer::uptime_ns() < end {
        let _ = crate::proc::sleep_until_ns(&DELAY_CHAN as *const u8 as usize, end);
    }
}

fn typ(e: &[u32; 4]) -> u32 {
    (e[3] >> 10) & 0x3f
}

fn ptr(e: &[u32; 4]) -> u64 {
    e[0] as u64 | (e[1] as u64) << 32
}

fn cc(e: &[u32; 4]) -> u32 {
    e[2] >> 24
}

fn lo(pa: u64) -> u32 {
    pa as u32
}

fn hi(pa: u64) -> u32 {
    (pa >> 32) as u32
}

impl Hc {
    /// イベントのリングを読んだところまで知らせる (EHB を消す)
    fn ack(&mut self) {
        w64(self.rt + ERDP, self.ev.pa + (self.ev.deq * 16) as u64 | ERDP_EHB);
    }

    /// want に合うイベントが来るまで回って待つ (ほかのものは pending へ: HID の report やポートの変化は service が
    /// あとで)
    fn wait_event(&mut self, ms: u64, want: impl Fn(&[u32; 4]) -> bool) -> Option<[u32; 4]> {
        if let Some(k) = self.pending.iter().position(&want) {
            return self.pending.remove(k);
        }
        let mut got = None;
        let (ev, pending) = (&mut self.ev, &mut self.pending);
        wait_until(ms, || {
            while let Some(e) = ev.pop() {
                if want(&e) {
                    got = Some(e);
                    return true;
                }
                if pending.len() >= 256 {
                    pending.pop_front();
                }
                pending.push_back(e);
            }
            false
        });
        self.ack();
        got
    }

    /// コマンドを出して終わりを待つ: うまくいけば完了のイベント
    fn command(&mut self, t: [u32; 4]) -> Result<[u32; 4], u32> {
        let at = self.cmd.push(t);
        barrier();
        w32(self.db, 0);
        let e = self.wait_event(1000, |e| typ(e) == EV_COMMAND && ptr(e) == at).ok_or(0u32)?;
        if cc(&e) == CC_SUCCESS { Ok(e) } else { Err(cc(&e)) }
    }

    /// 制御転送 (Linux の usb_control_msg)。中身は self.buf (len バイトまで)
    fn control(&mut self, d: usize, rt: u8, req: u8, value: u16, index: u16, len: u16) -> Result<(), u32> {
        let buf = v2p(self.buf as usize) as u64;
        let input = rt & 0x80 != 0;
        let trt = if len == 0 {
            0
        } else if input {
            3
        } else {
            2
        };
        let dev = &mut self.devs[d];
        let slot = dev.slot;
        dev.urbs.fetch_add(1, Ordering::Relaxed);
        dev.ep0.push([rt as u32 | (req as u32) << 8 | (value as u32) << 16, index as u32 | (len as u32) << 16, 8, TRB_SETUP << 10 | TRB_IDT | trt << 16]);
        if len > 0 {
            dev.ep0.push([lo(buf), hi(buf), len as u32, TRB_DATA << 10 | if input { DIR_IN } else { 0 }]);
        }
        let st = dev.ep0.push([0, 0, 0, TRB_STATUS << 10 | TRB_IOC | if len == 0 || !input { DIR_IN } else { 0 }]);
        barrier();
        w32(self.db + 4 * slot as usize, 1);
        loop {
            let e = self.wait_event(1000, |e| typ(e) == EV_TRANSFER && e[3] >> 24 == slot && (e[3] >> 16) & 0x1f == 1).ok_or(0u32)?;
            match cc(&e) {
                CC_SUCCESS | CC_SHORT if ptr(&e) == st => return Ok(()),
                CC_SUCCESS | CC_SHORT => continue,
                c => {
                    // 止まった端点 0 をもどす (Linux の xhci_handle_halted_endpoint: Reset Endpoint と、のこりの TRB を
                    // とばす Set TR Dequeue Pointer。SET_IDLE を STALL するマウスなど)
                    let r = &self.devs[d].ep0;
                    let deq = r.pa + (r.enq * 16) as u64 | r.cycle as u64;
                    let _ = self.command([0, 0, 0, TRB_RESET_EP << 10 | 1 << 16 | slot << 24]);
                    let _ = self.command([lo(deq), hi(deq), 0, TRB_SET_DEQ << 10 | 1 << 16 | slot << 24]);
                    return Err(c);
                }
            }
        }
    }

    /// GET_DESCRIPTOR (標準。interface のものは rt 0x81)
    fn descriptor(&mut self, d: usize, rt: u8, kind: u8, idx: u8, index: u16, len: u16) -> Result<Vec<u8>, u32> {
        unsafe { core::ptr::write_bytes(self.buf, 0, PAGE) };
        self.control(d, rt, 6, (kind as u16) << 8 | idx as u16, index, len)?;
        Ok(unsafe { core::slice::from_raw_parts(self.buf, len as usize) }.to_vec())
    }

    /// 文字列の descriptor (UTF-16LE) を String に。なければ None
    fn string(&mut self, d: usize, idx: u8, lang: u16) -> Option<String> {
        if idx == 0 {
            return None;
        }
        let b = self.descriptor(d, 0x80, 3, idx, lang, 255).ok()?;
        let n = (b[0] as usize).min(b.len());
        let u: Vec<u16> = b[2..n].chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        Some(String::from_utf16_lossy(&u).trim_end_matches('\0').trim().into())
    }

    fn ctx(&self, d: usize, i: usize) -> *mut u32 {
        unsafe { self.devs[d].in_ctx.add(i * self.csz) as *mut u32 }
    }

    /// input の context の slot context (Context Entries は entries。ハブなら Hub、ポートの数、TT Think Time も)
    fn slot_ctx(&self, d: usize, entries: u32) {
        let (a, hub) = (&self.devs[d].at, self.devs[d].hub);
        let (n, think) = hub.map_or((0, 0), |(n, t)| (n as u32, t));
        let p = self.ctx(d, 1);
        unsafe {
            write_volatile(p, a.route | a.speed << 20 | (hub.is_some() as u32) << 26 | entries << 27);
            write_volatile(p.add(1), a.root << 16 | n << 24);
            write_volatile(p.add(2), a.tt | think << 16);
        }
    }

    /// ハブのポートの状態 (GET_STATUS: wPortStatus と wPortChange)
    fn port_status(&mut self, d: usize, q: u8) -> Option<(u16, u16)> {
        self.control(d, 0xa3, 0, 0, q as u16, 4).ok()?;
        let b = unsafe { core::slice::from_raw_parts(self.buf, 4) };
        Some((u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]])))
    }

    /// input の context を 0 に
    fn clear_in(&self, d: usize) {
        unsafe { core::ptr::write_bytes(self.devs[d].in_ctx, 0, PAGE) };
    }
}

/// PCI の xHCI をみな起こし、HID の装置を /dev/input に。コントローラがひとつでもあれば true (module.rs の usbhid)
pub fn init() -> bool {
    if STARTED.swap(true, core::sync::atomic::Ordering::AcqRel) {
        return !hcs().is_empty();
    }
    let found: Vec<usize> = crate::pci::devs().iter().enumerate().filter(|(_, d)| d.class == 0x0c0330).map(|(i, _)| i).collect();
    let mut buses = Vec::new();
    for i in found {
        let size = crate::pci::devs()[i].res[0].size() as usize;
        let Some(base) = crate::pci::bar_va(i, 0, 0, size.max(0x1000)) else {
            println!("xhci {}: BAR 0 not assigned", crate::pci::devs()[i].name());
            continue;
        };
        crate::pci::enable(i);
        let Some(mut hc) = start(base, crate::pci::intx(i)) else { continue };
        for p in 1..=hc.ports {
            attach(&mut hc, p);
        }
        hubs(&mut hc);
        add_buses(&mut buses, &mut hc, i, hcs().len());
        while let Some(d) = hc.devs.iter().position(|x| x.sys.is_none()) {
            teardown(&mut hc, d);
        }
        // 割り込みを入れて、HID の受けを出す (つながっていなくても動かしておく: あとでつないだものを数える)
        w32(hc.rt + IMAN, IMAN_IP | IMAN_IE);
        w32(hc.op + USBCMD, r32(hc.op + USBCMD) | CMD_INTE);
        for d in 0..hc.devs.len() {
            arm(&mut hc, d);
        }
        let irq = hc.irq;
        hcs().push(hc);
        crate::pci::bind(i, "xhci_hcd");
        if let Some(irq) = irq {
            crate::irq::request(irq, intr);
        }
    }
    *BUSES.get() = buses;
    // /dev/bus/usb (usbfs.rs)
    crate::usbfs::init();
    if !hcs().is_empty() {
        crate::timer::every(1, poll);
        // つないだり外したり (Linux の hub_wq)
        if crate::proc::kthread(b"usb-hub", hub_thread).is_none() {
            println!("xhci: no hub thread");
        }
    }
    !hcs().is_empty()
}

/// ハブの下 (Linux の hub_wq: 上の段から順に。下のハブは hubq の後ろに足される)
fn hubs(hc: &mut Hc) {
    let mut k = 0;
    while k < hc.hubq.len() {
        let d = hc.hubq[k];
        hub_ports(hc, d);
        k += 1;
    }
    hc.hubq.clear();
}

/// 起こす (Linux の xhci_pci_setup と xhci_init、xhci_run)
fn start(base: usize, irq: Option<u32>) -> Option<Hc> {
    let op = base + (r32(base + CAPLENGTH) & 0xff) as usize;
    let rt = base + (r32(base + RTSOFF) & !0x1f) as usize;
    let db = base + (r32(base + DBOFF) & !0x3) as usize;
    let hcs1 = r32(base + HCSPARAMS1);
    let hcs2 = r32(base + HCSPARAMS2);
    let hcc = r32(base + HCCPARAMS1);
    let slots = (hcs1 & 0xff).min(64);
    let mut protos = Vec::new();
    // ファームウェアから預かる (USB Legacy Support: Linux の xhci_find_next_ext_cap と usb_handoff の xhci のもの)
    let mut x = ((hcc >> 16) as usize) * 4;
    for _ in 0..64 {
        if x == 0 {
            break;
        }
        let v = r32(base + x);
        if v & 0xff == 1 {
            w32(base + x, v | 1 << 24);
            if !wait_until(1000, || r32(base + x) & (1 << 16) == 0) {
                // 返してくれない: Linux と同じく取りあげる
                w32(base + x, r32(base + x) & !(1 << 16));
            }
            // SMI を止める
            w32(base + x + 4, r32(base + x + 4) & !0xe01f & 0xffff_0000 | 0xe000_0000);
        }
        // Supported Protocol: ポートの範囲ごとの USB の版 (Linux の xhci_add_in_port。USB 2 と USB 3 のルートハブに分ける)
        if v & 0xff == 2 {
            let p = r32(base + x + 8);
            protos.push(((v >> 24) as u8, p & 0xff, (p >> 8) & 0xff));
        }
        let next = ((v >> 8) & 0xff) as usize * 4;
        x = if next == 0 { 0 } else { x + next };
    }
    // 止めてリセット
    w32(op + USBCMD, r32(op + USBCMD) & !CMD_RS);
    if !wait_until(100, || r32(op + USBSTS) & STS_HCH != 0) {
        println!("xhci: did not halt");
        return None;
    }
    w32(op + USBCMD, CMD_HCRST);
    if !wait_until(1000, || r32(op + USBCMD) & CMD_HCRST == 0 && r32(op + USBSTS) & STS_CNR == 0) {
        println!("xhci: reset did not finish");
        return None;
    }
    w32(op + CONFIG, slots);
    let dcbaa = crate::kalloc::alloc()? as *mut u64;
    // scratchpad (コントローラが使うページ)
    let nscratch = ((hcs2 >> 21) & 0x1f) << 5 | (hcs2 >> 27) & 0x1f;
    if nscratch > 0 {
        let arr = crate::kalloc::alloc()? as *mut u64;
        for k in 0..(nscratch as usize).min(PAGE / 8) {
            let p = crate::kalloc::alloc()?;
            unsafe { write_volatile(arr.add(k), v2p(p as usize) as u64) };
        }
        unsafe { write_volatile(dcbaa, v2p(arr as usize) as u64) };
    }
    w64(op + DCBAAP, v2p(dcbaa as usize) as u64);
    let cmd = Ring::new()?;
    w64(op + CRCR, cmd.pa | 1);
    // イベントのリング (segment 1 つ)
    let ev_base = crate::kalloc::alloc()? as *mut u32;
    let erst = crate::kalloc::alloc()? as *mut u32;
    let ev = Events { base: ev_base, pa: v2p(ev_base as usize) as u64, deq: 0, cycle: 1 };
    unsafe {
        write_volatile(erst, lo(ev.pa));
        write_volatile(erst.add(1), hi(ev.pa));
        write_volatile(erst.add(2), RING_TRBS as u32);
    }
    w32(rt + ERSTSZ, 1);
    w64(rt + ERDP, ev.pa);
    w64(rt + ERSTBA, v2p(erst as usize) as u64);
    // 割り込みはまだ (数えるあいだは回って待つ)。間引きは Linux と同じ 40 µs
    w32(rt + IMOD, 160);
    w32(rt + IMAN, IMAN_IP);
    w32(op + USBCMD, CMD_RS);
    if !wait_until(100, || r32(op + USBSTS) & STS_HCH == 0) {
        println!("xhci: did not start");
        return None;
    }
    let buf = crate::kalloc::alloc()?;
    println!("xhci: version {:x}, {} ports, {} slots", r32(base) >> 16, (hcs1 >> 24) & 0xff, slots);
    let (ports, ltc) = ((hcs1 >> 24) & 0xff, hcc & HCC_LTC != 0);
    let csz = if hcc & (1 << 2) != 0 { 64 } else { 32 };
    let (devs, found, hubq, pending, changed, hubchg) = (Vec::new(), Vec::new(), Vec::new(), VecDeque::new(), Vec::new(), Vec::new());
    Some(Hc { op, rt, db, csz, cmd, ev, dcbaa, buf, irq, devs, ports, protos, ltc, found, hubq, pending, busy: false, changed, hubchg })
}

/// ルートのポート port (1 から) に装置があれば数える (Linux の hub_port_init と usb_new_device)
fn attach(hc: &mut Hc, port: u32) {
    let sc = hc.op + PORTSC + 0x10 * (port as usize - 1);
    let mut v = r32(sc);
    if v & PORT_PP == 0 {
        w32(sc, v & PORT_KEEP | PORT_PP);
        delay_ms(20);
        v = r32(sc);
    }
    if v & PORT_CCS == 0 {
        return;
    }
    // USB 2 のポートはリセットで使えるように (USB 3 はつないだときに使えるようになっている)
    if v & PORT_PED == 0 {
        w32(sc, v & PORT_KEEP | PORT_PR);
        if !wait_until(500, || r32(sc) & PORT_PRC != 0) {
            println!("xhci: port {} reset timed out", port);
            return;
        }
        w32(sc, r32(sc) & PORT_KEEP | PORT_PRC);
        delay_ms(10);
    }
    let v = r32(sc);
    if v & PORT_PED == 0 {
        return;
    }
    let speed = (v >> 10) & 0xf;
    if let Err(e) = enumerate(hc, At { root: port, route: 0, speed, tt: 0, hub: Vec::new() }) {
        println!("xhci: port {}: {}", port, e);
    }
}

/// ハブ d の下のポートの装置 (Linux の hub_event と hub_port_connect: つながっていればリセットして数える)
fn hub_ports(hc: &mut Hc, d: usize) {
    let Some((n, _)) = hc.devs[d].hub else { return };
    for q in 1..=n {
        let Some((st, _)) = hc.port_status(d, q) else { continue };
        if st & PS_CONNECTION != 0 {
            hub_port(hc, d, q);
        }
    }
}

/// ハブ d のポート q の装置をリセットして数える
fn hub_port(hc: &mut Hc, d: usize, q: u8) {
    let (up, slot) = (hc.devs[d].at.clone(), hc.devs[d].slot);
    // リセット (SET_FEATURE PORT_RESET) して、終わる (C_PORT_RESET) のを待つ
    let _ = hc.control(d, 0x23, 3, HF_PORT_RESET, q as u16, 0);
    let mut done = false;
    for _ in 0..50 {
        delay_ms(10);
        if hc.port_status(d, q).is_some_and(|(s, c)| s & PS_RESET == 0 && c & PS_RESET != 0) {
            done = true;
            break;
        }
    }
    let _ = hc.control(d, 0x23, 1, HF_C_PORT_RESET, q as u16, 0);
    let _ = hc.control(d, 0x23, 1, HF_C_PORT_CONNECTION, q as u16, 0);
    let Some((st, _)) = hc.port_status(d, q).filter(|&(s, _)| done && s & PS_ENABLE != 0) else {
        println!("xhci: hub port {}.{}: reset failed", up.root, q);
        return;
    };
    delay_ms(10);
    // 速さ (USB 2 のハブ: LOW_SPEED と HIGH_SPEED のビット) を xHCI の番号に
    let speed = if st & PS_LOW_SPEED != 0 {
        2
    } else if st & PS_HIGH_SPEED != 0 {
        3
    } else {
        1
    };
    // LS と FS の装置は、いちばん近い HS のハブの TT を通る
    let tt = if up.speed == 3 && speed != 3 { slot | (q as u32) << 8 } else { up.tt };
    let mut hub = up.hub.clone();
    hub.push(q);
    let at = At { root: up.root, route: up.route | (q as u32) << (4 * up.hub.len()), speed, tt, hub };
    if let Err(e) = enumerate(hc, at) {
        println!("xhci: hub port {}.{}: {}", up.root, q, e);
    }
}

/// ハブ (Linux の hub_configure: USB 2 のハブ): descriptor を読み、slot をハブに (Configure Endpoint)、ポートに電源を
/// 入れる。Route String は 5 段まで
fn hub_init(hc: &mut Hc, d: usize, cd: &[u8]) {
    if hc.devs[d].at.hub.len() >= 5 {
        return;
    }
    let Ok(hd) = hc.descriptor(d, 0xa0, 0x29, 0, 0, 71) else { return };
    if hd[0] < 7 || hd[1] != 0x29 {
        return;
    }
    let (n, chars) = (hd[2].min(15), u16::from_le_bytes([hd[3], hd[4]]));
    let think = if hc.devs[d].at.speed == 3 { ((chars >> 5) & 3) as u32 } else { 0 };
    hc.devs[d].hub = Some((n, think));
    // 状態の変わったポートを知らせる割り込みの IN の端点 (Linux の hub_configure の hub->urb)
    let ep = endpoints(cd).find(|&(class, addr, attr, ..)| class == 9 && addr & 0x80 != 0 && attr & 3 == 3);
    let mut status = None;
    if let Some((_, addr, _, mps, _)) = ep
        && let Some(ring) = Ring::new()
        && let Some(buf) = crate::kalloc::alloc()
    {
        status = Some(Status { dci: (addr & 0xf) as u32 * 2 + 1, ring, buf, mps });
    }
    hc.clear_in(d);
    let w = |p: *mut u32, k: usize, v: u32| unsafe { write_volatile(p.add(k), v) };
    w(hc.ctx(d, 0), 1, 1 | status.as_ref().map_or(0, |x| 1 << x.dci));
    hc.slot_ctx(d, status.as_ref().map_or(1, |x| x.dci));
    if let (Some(x), Some((.., interval))) = (&status, ep) {
        let e = hc.ctx(d, 1 + x.dci as usize);
        w(e, 0, ep_interval(hc.devs[d].at.speed, interval) << 16);
        w(e, 1, 3 << 1 | 7 << 3 | x.mps << 16);
        w(e, 2, lo(x.ring.pa) | 1);
        w(e, 3, hi(x.ring.pa));
        w(e, 4, x.mps | x.mps << 16);
    }
    hc.devs[d].status = status;
    barrier();
    let (in_pa, slot) = (v2p(hc.devs[d].in_ctx as usize) as u64, hc.devs[d].slot);
    if hc.command([lo(in_pa), hi(in_pa), 0, TRB_CONFIGURE_EP << 10 | slot << 24]).is_err() {
        println!("xhci: hub: Configure Endpoint failed");
    }
    for q in 1..=n {
        let _ = hc.control(d, 0x23, 3, HF_PORT_POWER, q as u16, 0);
    }
    // 電源が落ち着くまで (bPwrOn2PwrGood、100 ms から: Linux の hub_power_on)
    delay_ms((hd[5] as u64 * 2).max(100));
    hc.hubq.push(d);
}

fn enumerate(hc: &mut Hc, at: At) -> Result<(), &'static str> {
    let (port, speed) = (at.root, at.speed);
    let e = hc.command([0, 0, 0, TRB_ENABLE_SLOT << 10]).map_err(|_| "Enable Slot failed")?;
    let slot = e[3] >> 24;
    let out = crate::kalloc::alloc().ok_or("no memory")?;
    let in_ctx = crate::kalloc::alloc().ok_or("no memory")?;
    let ep0 = Ring::new().ok_or("no memory")?;
    unsafe { write_volatile(hc.dcbaa.add(slot as usize), v2p(out as usize) as u64) };
    let urbs: &'static AtomicU32 = alloc::boxed::Box::leak(alloc::boxed::Box::new(AtomicU32::new(0)));
    hc.devs.push(Dev { slot, ep0, out, in_ctx, hids: Vec::new(), urbs, at, hub: None, status: None, sys: None });
    let d = hc.devs.len() - 1;
    // 端点 0 の最大のパケット (はじめの見当。Linux の usb_ep0_reinit と hub_port_init)
    let mut mps0: u32 = match speed {
        4.. => 512,
        3 => 64,
        _ => 8,
    };
    let w = |p: *mut u32, k: usize, v: u32| unsafe { write_volatile(p.add(k), v) };
    hc.clear_in(d);
    w(hc.ctx(d, 0), 1, 0b11);
    hc.slot_ctx(d, 1);
    let ep0_pa = hc.devs[d].ep0.pa;
    let ep0 = hc.ctx(d, 2);
    w(ep0, 1, 3 << 1 | 4 << 3 | mps0 << 16);
    w(ep0, 2, lo(ep0_pa) | 1);
    w(ep0, 3, hi(ep0_pa));
    w(ep0, 4, 8);
    barrier();
    let in_pa = v2p(in_ctx as usize) as u64;
    hc.command([lo(in_pa), hi(in_pa), 0, TRB_ADDRESS_DEVICE << 10 | slot << 24]).map_err(|_| "Address Device failed")?;
    let dd = hc.descriptor(d, 0x80, 1, 0, 0, 8).map_err(|_| "no device descriptor")?;
    let real = if speed >= 4 { 1u32 << dd[7].min(15) } else { dd[7] as u32 };
    if real != 0 && real != mps0 {
        mps0 = real;
        hc.clear_in(d);
        w(hc.ctx(d, 0), 1, 0b10);
        w(hc.ctx(d, 2), 1, 3 << 1 | 4 << 3 | mps0 << 16);
        barrier();
        hc.command([lo(in_pa), hi(in_pa), 0, TRB_EVALUATE_CTX << 10 | slot << 24]).map_err(|_| "Evaluate Context failed")?;
    }
    let dd = hc.descriptor(d, 0x80, 1, 0, 0, 18).map_err(|_| "no device descriptor")?;
    let u16at = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let (vendor, product) = (u16at(&dd, 8), u16at(&dd, 10));
    let (imanu, iprod) = (dd[14], dd[15]);
    // 設定の descriptor をみな (Linux の usb_get_configuration。使うのははじめのもの)
    let mut cds = Vec::new();
    for k in 0..dd[17].max(1) {
        let cd = hc.descriptor(d, 0x80, 2, k, 0, 9).map_err(|_| "no configuration descriptor")?;
        let total = u16at(&cd, 2).clamp(9, PAGE as u16);
        cds.push(hc.descriptor(d, 0x80, 2, k, 0, total).map_err(|_| "no configuration descriptor")?);
    }
    let cd = cds[0].clone();
    // BOS (Linux の usb_get_bos_descriptor: bcdUSB が 2.01 から)
    let mut bos = Vec::new();
    if u16at(&dd, 2) >= 0x0201
        && let Ok(h) = hc.descriptor(d, 0x80, 15, 0, 0, 5)
        && h[1] == 15
    {
        bos = hc.descriptor(d, 0x80, 15, 0, 0, u16at(&h, 2).clamp(5, PAGE as u16)).unwrap_or_default();
    }
    let lang = hc.descriptor(d, 0x80, 3, 0, 0, 4).ok().filter(|b| b[0] >= 4).map_or(0x0409, |b| u16at(&b, 2));
    let manu = hc.string(d, imanu, lang);
    let prod = hc.string(d, iprod, lang);
    let serial = hc.string(d, dd[16], lang);
    // HID の名前 (Linux の usbhid_probe: メーカーと製品をつなぐ)
    let name = match (&manu, &prod) {
        (Some(m), Some(p)) => alloc::format!("{} {}", m, p),
        (Some(m), None) => m.clone(),
        (None, Some(p)) => p.clone(),
        (None, None) => alloc::format!("HID {:04x}:{:04x}", vendor, product),
    };
    hc.control(d, 0x00, 9, cd[5] as u16, 0, 0).map_err(|_| "SET_CONFIGURATION failed")?;
    // 設定と口の名前 (Linux の usb_set_configuration が覚えるもの)
    let configuration = hc.string(d, cd[6], lang);
    let mut ifnames = Vec::new();
    let mut o = 0;
    while o + 9 <= cd.len() && cd[o] >= 2 {
        if cd[o + 1] == 4 && cd[o] >= 9 && cd[o + 3] == 0 && cd[o + 8] != 0 {
            if let Some(n) = hc.string(d, cd[o + 8], lang) {
                ifnames.push((cd[o + 2], n));
            }
        }
        o += cd[o] as usize;
    }
    // 設定の中の HID の口 (alternate 0) と、その割り込みの IN の端点: (口, report descriptor の長さ, HID の版, 国, 端点の
    // 番地, 最大のパケット, 間隔)
    let mut hids: Vec<(u8, u16, u16, u8, u8, u32, u8)> = Vec::new();
    let (mut iface, mut is_hid, mut rlen, mut bcd, mut country) = (None, false, 0u16, 0u16, 0u8);
    let mut o = 0;
    while o + 2 <= cd.len() {
        let (len, kind) = (cd[o] as usize, cd[o + 1]);
        if len < 2 || o + len > cd.len() {
            break;
        }
        let b = &cd[o..o + len];
        match kind {
            4 if len >= 9 => {
                iface = (b[3] == 0).then_some(b[2]);
                is_hid = b[5] == 3;
                rlen = 0;
            }
            // HID の descriptor: 版 (bcdHID。evdev の id の version: Linux の usbhid_parse)、国と report descriptor の長さ
            0x21 if len >= 9 && is_hid => (bcd, country, rlen) = (u16at(b, 2), b[4], u16at(b, 7)),
            5 if len >= 7 && is_hid && b[2] & 0x80 != 0 && b[3] & 3 == 3 => {
                if let Some(i) = iface.filter(|_| rlen > 0) {
                    hids.push((i, rlen, bcd, country, b[2], (u16at(b, 4) & 0x7ff) as u32, b[6]));
                    iface = None;
                }
            }
            _ => {}
        }
        o += len;
    }
    let mut sys_hids = Vec::new();
    for (iface, rlen, bcd, country, addr, mps, interval) in hids {
        // SET_IDLE (0): 変わったときだけ送らせる (しくじっても使う: Linux の usbhid_set_idle)
        let _ = hc.control(d, 0x21, 0x0a, 0, iface as u16, 0);
        let Ok(rd) = hc.descriptor(d, 0x81, 0x22, 0, iface as u16, rlen.min(PAGE as u16)) else { continue };
        let Some(report) = crate::usbhid::parse(&rd) else { continue };
        let dci = ((addr & 0xf) as u32) * 2 + 1;
        let ring = Ring::new().ok_or("no memory")?;
        // 間隔 (Linux の xhci_get_endpoint_interval: HS と SS は 2^(bInterval-1) マイクロフレーム、FS と LS はフレーム)
        let iv = ep_interval(speed, interval);
        let last = hc.devs[d].hids.iter().map(|h| h.dci).fold(dci, u32::max);
        hc.clear_in(d);
        w(hc.ctx(d, 0), 1, 1 | 1 << dci);
        hc.slot_ctx(d, last);
        let ep = hc.ctx(d, 1 + dci as usize);
        w(ep, 0, iv << 16);
        w(ep, 1, 3 << 1 | 7 << 3 | mps << 16);
        w(ep, 2, lo(ring.pa) | 1);
        w(ep, 3, hi(ring.pa));
        w(ep, 4, mps | mps << 16);
        barrier();
        if hc.command([lo(in_pa), hi(in_pa), 0, TRB_CONFIGURE_EP << 10 | slot << 24]).is_err() {
            println!("xhci: port {}: Configure Endpoint failed", port);
            continue;
        }
        let buf = crate::kalloc::alloc().ok_or("no memory")?;
        let caps = crate::input::Caps { id: [3, vendor, product, bcd], bits: report.bits.clone(), abs: report.abs.clone() };
        let Some(input) = crate::input::add(name.clone(), caps) else { break };
        hc.devs[d].hids.push(Hid { dci, ring, buf, mps, input, report });
        let num = HID_NUM.fetch_add(1, Ordering::Relaxed) + 1;
        sys_hids.push(UsbHid { iface, country, version: bcd, rd, input, num });
    }
    // USB 2 のハブ (USB 3 のハブの下はまだ)
    if dd[4] == 9 && speed <= 3 {
        hub_init(hc, d, &cd);
    }
    let (speed, dd, manufacturer, product, hids) = (speed as u8, core::array::from_fn(|k| dd[k]), manu, prod, sys_hids);
    let (hub, nports) = (hc.devs[d].at.hub.clone(), hc.devs[d].hub.map_or(0, |h| h.0));
    let sys = UsbDev { port: 0, hub, nports, devnum: 0, speed, dd, cds, bos, manufacturer, product, serial, configuration, ifnames, hids, urbs };
    hc.found.push((port, d, sys));
    Ok(())
}

/// 割り込みの IN の端点に受けるところを出す
fn give(ring: &mut Ring, buf: *mut u8, mps: u32, dci: u32, slot: u32, db: usize, urbs: &AtomicU32) {
    urbs.fetch_add(1, Ordering::Relaxed);
    let pa = v2p(buf as usize) as u64;
    ring.push([lo(pa), hi(pa), mps, TRB_NORMAL << 10 | TRB_IOC | TRB_ISP]);
    barrier();
    w32(db + 4 * slot as usize, dci);
}

/// 装置 d の割り込みの端点 (HID の report と、ハブの状態の変化) に受けるところを出す
fn arm(hc: &mut Hc, d: usize) {
    let (db, dev) = (hc.db, &mut hc.devs[d]);
    for x in &mut dev.hids {
        give(&mut x.ring, x.buf, x.mps, x.dci, dev.slot, db, dev.urbs);
    }
    if let Some(x) = &mut dev.status {
        give(&mut x.ring, x.buf, x.mps, x.dci, dev.slot, db, dev.urbs);
    }
}

/// 割り込みの端点の間隔 (Linux の xhci_get_endpoint_interval: HS と SS は 2^(bInterval-1) マイクロフレーム、FS と LS
/// はフレーム)
fn ep_interval(speed: u32, interval: u8) -> u32 {
    if speed >= 3 { (interval as u32).clamp(1, 16) - 1 } else { (32 - (8 * interval as u32).leading_zeros()).saturating_sub(1).clamp(3, 10) }
}

/// 設定の descriptor の中の端点: (口の class、番地、bmAttributes、最大のパケット、間隔)
fn endpoints(cd: &[u8]) -> impl Iterator<Item = (u8, u8, u8, u32, u8)> + '_ {
    let mut o = 0;
    let mut class = 0;
    core::iter::from_fn(move || {
        while o + 2 <= cd.len() {
            let (len, kind) = (cd[o] as usize, cd[o + 1]);
            if len < 2 || o + len > cd.len() {
                return None;
            }
            let b = &cd[o..o + len];
            o += len;
            match kind {
                4 if len >= 9 => class = b[5],
                5 if len >= 7 => return Some((class, b[2], b[3], (u16::from_le_bytes([b[4], b[5]]) & 0x7ff) as u32, b[6])),
                _ => {}
            }
        }
        None
    })
}

/// イベントを読んで、届いた report を evdev へ (Linux の xhci_irq と handle_tx_event、hid_irq_in)。ポートの変化は
/// ハブの thread へ (Linux の handle_port_status と usb_hcd_poll_rh_status)
fn service(hc: &mut Hc) {
    w32(hc.op + USBSTS, STS_EINT);
    w32(hc.rt + IMAN, IMAN_IP | IMAN_IE);
    if hc.busy {
        return;
    }
    let (mut any, mut wake) = (false, false);
    loop {
        let e = match hc.pending.pop_front() {
            Some(e) => e,
            None => match hc.ev.pop() {
                Some(e) => {
                    any = true;
                    e
                }
                None => break,
            },
        };
        if typ(&e) == EV_PORT_STATUS {
            let p = e[0] >> 24;
            if !hc.changed.contains(&p) {
                hc.changed.push(p);
            }
            wake = true;
            continue;
        }
        if typ(&e) != EV_TRANSFER {
            continue;
        }
        let (slot, dci) = (e[3] >> 24, (e[3] >> 16) & 0x1f);
        let db = hc.db;
        let Some(d) = hc.devs.iter_mut().find(|d| d.slot == slot) else { continue };
        // ハブのポートが変わった: ハブの thread へ (受けるところは、ポートを見おわってから出しなおす)
        if d.status.as_ref().is_some_and(|x| x.dci == dci) {
            if cc(&e) == CC_SUCCESS || cc(&e) == CC_SHORT {
                if !hc.hubchg.contains(&slot) {
                    hc.hubchg.push(slot);
                }
                wake = true;
            }
            continue;
        }
        let urbs = d.urbs;
        let Some(h) = d.hids.iter_mut().find(|h| h.dci == dci) else { continue };
        match cc(&e) {
            CC_SUCCESS | CC_SHORT => {
                let n = (h.mps.saturating_sub(e[2] & 0xff_ffff)) as usize;
                let data = unsafe { core::slice::from_raw_parts(h.buf, n.min(PAGE)) };
                if let Some((keys, absv)) = crate::input::state(h.input) {
                    let mut out = Vec::new();
                    crate::usbhid::process(&mut h.report, data, keys, absv, &mut out);
                    crate::input::report(h.input, &out);
                }
                give(&mut h.ring, h.buf, h.mps, h.dci, slot, db, urbs);
            }
            // 止まった端点はそのまま (まだ: Reset Endpoint)
            c => println!("xhci: slot {} endpoint {}: completion {}", slot, dci, c),
        }
    }
    if any {
        hc.ack();
    }
    if wake {
        crate::proc::wakeup(&HUB_CHAN as *const u8 as usize);
    }
}

/// ハブの thread が眠る印と、待つときの印 (だれも起こさない)
static HUB_CHAN: u8 = 0;
static DELAY_CHAN: u8 = 0;
/// ハブの thread が装置を数えている (delay_ms は眠る)
static IN_HUB: AtomicBool = AtomicBool::new(false);

/// つないだり外したり (Linux の hub_wq の hub_event: ルートのポートの変化を見て、外れたものを消し、つながったものを
/// 数える)。数えるあいだ、そのコントローラのイベントはここが読む (busy)
extern "C" fn hub_thread() -> ! {
    loop {
        let mut work = false;
        for h in 0..hcs().len() {
            if hcs()[h].changed.is_empty() && hcs()[h].hubchg.is_empty() {
                continue;
            }
            work = true;
            hcs()[h].busy = true;
            IN_HUB.store(true, Ordering::Relaxed);
            while !hcs()[h].changed.is_empty() {
                let p = hcs()[h].changed.remove(0);
                port_change(h, p);
            }
            while !hcs()[h].hubchg.is_empty() {
                let slot = hcs()[h].hubchg.remove(0);
                hub_change(h, slot);
            }
            IN_HUB.store(false, Ordering::Relaxed);
            hcs()[h].busy = false;
            // 待つあいだにためたイベント (report と、ポートの変化)
            service(&mut hcs()[h]);
        }
        if !work {
            let _ = crate::proc::sleep(&HUB_CHAN as *const u8 as usize);
        }
    }
}

/// コントローラ h のルートのポート port の状態が変わった (Linux の port_event と hub_port_connect_change)
fn port_change(h: usize, port: u32) {
    let hc = &mut hcs()[h];
    let sc = hc.op + PORTSC + 0x10 * (port as usize - 1);
    let v = r32(sc);
    w32(sc, v & PORT_KEEP | v & PORT_CHANGES);
    let at = |bu: &Bus| bu.xports.iter().position(|&q| q == port).filter(|_| bu.hc == h);
    let Some((b, k)) = BUSES.get().iter().enumerate().find_map(|(b, bu)| Some((b, at(bu)? as u8 + 1))) else { return };
    if let Some(i) = BUSES.get()[b].devs.iter().position(|u| u.as_ref().is_some_and(|u| u.port == k && u.hub.is_empty())) {
        // つながったままで使える (起こしたときに数えたもの): そのまま
        if v & PORT_CCS != 0 && v & PORT_PED != 0 {
            return;
        }
        disconnect(h, b, i);
    }
    if v & PORT_CCS == 0 {
        return;
    }
    // つながりが落ちつくまで (Linux の hub_port_debounce: 100 ms)
    delay_ms(100);
    if r32(sc) & PORT_CCS == 0 {
        return;
    }
    let hc = &mut hcs()[h];
    attach(hc, port);
    hubs(hc);
    settle(h);
}

/// 数えた装置を /sys と /dev/bus/usb に出し、割り込みの端点に受けるところを出す。数えそこねたもの (/sys に出さな
/// かった slot) は返す
fn settle(h: usize) {
    let hc = &mut hcs()[h];
    for (b, k, d) in place(BUSES.get(), hc, h) {
        let bu = &BUSES.get()[b as usize];
        if let Some(u) = &bu.devs[k as usize] {
            crate::usbfs::add(bu, u);
        }
        arm(hc, d);
    }
    while let Some(d) = hc.devs.iter().position(|x| x.sys.is_none()) {
        teardown(hc, d);
    }
}

/// ハブ (slot の番号) のポートが変わった (Linux の hub_event: ポートごとに変化の印を消し、外れたものを消して、
/// つながったものを数える)。見おわったら、次の変化を受けるところを出す
fn hub_change(h: usize, slot: u32) {
    let at = |slot: u32| hcs()[h].devs.iter().position(|x| x.slot == slot);
    let Some(d) = at(slot) else { return };
    let (Some((n, _)), Some((b, i))) = (hcs()[h].devs[d].hub, hcs()[h].devs[d].sys) else { return };
    let Some(path) = BUSES.get()[b as usize].devs[i as usize].as_ref().map(|u| u.ports()) else { return };
    for q in 1..=n {
        let hc = &mut hcs()[h];
        let Some(d) = at(slot) else { return };
        let Some((st, ch)) = hc.port_status(d, q) else { continue };
        // C_PORT_CONNECTION、C_PORT_ENABLE、C_PORT_SUSPEND、C_PORT_OVER_CURRENT、C_PORT_RESET
        for f in 0..5 {
            if ch & 1 << f != 0 {
                let _ = hc.control(d, 0x23, 1, HF_C_PORT_CONNECTION + f, q as u16, 0);
            }
        }
        if ch & PS_CONNECTION == 0 {
            continue;
        }
        let mut want = path.clone();
        want.push(q);
        if let Some(k) = BUSES.get()[b as usize].devs.iter().position(|u| u.as_ref().is_some_and(|u| u.ports() == want)) {
            disconnect(h, b as usize, k);
        }
        if st & PS_CONNECTION == 0 {
            continue;
        }
        delay_ms(100);
        let hc = &mut hcs()[h];
        let Some(d) = at(slot) else { return };
        if hc.port_status(d, q).is_none_or(|(s, _)| s & PS_CONNECTION == 0) {
            continue;
        }
        hub_port(hc, d, q);
        hubs(hc);
        settle(h);
    }
    let hc = &mut hcs()[h];
    if let Some(d) = at(slot) {
        let (db, dev) = (hc.db, &mut hc.devs[d]);
        if let Some(x) = &mut dev.status {
            give(&mut x.ring, x.buf, x.mps, x.dci, dev.slot, db, dev.urbs);
        }
    }
}

/// バス b の i 番目の装置と、その下 (ハブの下の装置) を外す (Linux の usb_disconnect: 下のものから。evdev、usbfs の
/// ノード、/sys から消し、xHCI の slot を返す)
fn disconnect(h: usize, b: usize, i: usize) {
    let bu = &mut BUSES.get()[b];
    let Some(top) = bu.devs[i].as_ref().map(|u| u.ports()) else { return };
    let mut under: Vec<(usize, usize)> = (0..bu.devs.len())
        .filter_map(|k| {
            let p = bu.devs[k].as_ref()?.ports();
            p.starts_with(&top).then_some((p.len(), k))
        })
        .collect();
    under.sort_by(|a, b| b.cmp(a));
    for (_, k) in under {
        let Some(u) = bu.devs[k].take() else { continue };
        let path: Vec<String> = u.ports().iter().map(|p| alloc::format!("{}", p)).collect();
        println!("usb {}-{}: USB disconnect, device number {}", bu.num, path.join("."), u.devnum);
        for x in &u.hids {
            crate::input::remove(x.input);
        }
        crate::usbfs::remove(b as u8, k as u8, bu, &u);
        let hc = &mut hcs()[h];
        if let Some(d) = hc.devs.iter().position(|x| x.sys == Some((b as u8, k as u8))) {
            teardown(hc, d);
        }
    }
}

/// slot を返し (Disable Slot)、リングと context のページを放す
fn teardown(hc: &mut Hc, d: usize) {
    let slot = hc.devs[d].slot;
    let _ = hc.command([0, 0, 0, TRB_DISABLE_SLOT << 10 | slot << 24]);
    unsafe { write_volatile(hc.dcbaa.add(slot as usize), 0) };
    // その slot の古いイベント (あとで同じ番号の slot が来ても取りちがえない)
    hc.pending.retain(|e| !(typ(e) == EV_TRANSFER && e[3] >> 24 == slot));
    let dev = hc.devs.remove(d);
    for x in dev.hids {
        crate::kalloc::free(x.ring.base as *mut u8);
        crate::kalloc::free(x.buf);
    }
    if let Some(x) = dev.status {
        crate::kalloc::free(x.ring.base as *mut u8);
        crate::kalloc::free(x.buf);
    }
    crate::kalloc::free(dev.ep0.base as *mut u8);
    crate::kalloc::free(dev.in_ctx);
    crate::kalloc::free(dev.out);
}

/// 割り込み (INTx: 線はほかの装置と分けあう)
fn intr(irq: u32) {
    for hc in hcs().iter_mut().filter(|h| h.irq == Some(irq)) {
        service(hc);
    }
}

/// タイマから: 割り込みが来なかったときのため
fn poll() {
    for hc in hcs().iter_mut() {
        service(hc);
    }
}

// ---- /sys に見せるもの (sysusb.rs が木の形と中身を。Linux の drivers/usb/core/sysfs.c が読む struct usb_device) ----

/// USB の装置 (ルートハブもひとつの装置: Linux の hcd.c の register_root_hub)
pub struct UsbDev {
    /// ルートハブのポート (1 から。ルートハブそのものは 0)
    pub port: u8,
    /// その下のハブのポート (上から。ルートハブのポートに直にあれば空)
    pub hub: Vec<u8>,
    /// ハブならポートの数 (Linux の maxchild。ほかは 0)
    pub nports: u8,
    /// バスの中の番号 (Linux の devnum: ルートハブが 1、数えた順に 2 から)
    pub devnum: u8,
    /// 速さ (PORTSC の Port Speed: 1 full、2 low、3 high、4 super、5 super plus)
    pub speed: u8,
    pub dd: [u8; 18],
    /// 設定の descriptor (設定ごとにまるごと。使っているのは、はじめのもの)
    pub cds: Vec<Vec<u8>>,
    /// BOS (なければ空)
    pub bos: Vec<u8>,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub serial: Option<String>,
    /// 使っている設定の名前 (iConfiguration)
    pub configuration: Option<String>,
    /// 口の名前 (iInterface のあるもの: 口の番号と名前)
    pub ifnames: Vec<(u8, String)>,
    /// usbhid がつかんだ口
    pub hids: Vec<UsbHid>,
    /// 出した要求の数 (Linux の urbnum)
    pub urbs: &'static AtomicU32,
}

impl UsbDev {
    /// ルートハブからの道 (ポートの番号。devpath の P.Q.R: ルートハブは空)
    pub fn ports(&self) -> Vec<u8> {
        if self.port == 0 { Vec::new() } else { core::iter::once(self.port).chain(self.hub.iter().copied()).collect() }
    }
}

/// HID の口 (Linux の struct hid_device の、/sys に見せるもの)
pub struct UsbHid {
    /// 口の番号 (bInterfaceNumber)
    pub iface: u8,
    /// HID の descriptor の bCountryCode と bcdHID (Linux の usbhid_parse: hid_device の country と version)
    pub country: u8,
    pub version: u16,
    pub rd: Vec<u8>,
    /// input.rs の番号
    pub input: usize,
    /// HID の装置の通し番号 (1 から: Linux の hid_add_device)
    pub num: u32,
}

/// USB のバス (ルートハブひとつ。Linux の usb_bus と、xHCI の USB 2 と USB 3 の usb_hcd)
pub struct Bus {
    /// バスの番号 (usbN。コントローラごとに USB 2、USB 3 の順に 1 から)
    pub num: u8,
    /// コントローラの PCI の装置
    pub pci: usize,
    /// USB 3 のルートハブか
    pub ss: bool,
    /// ルートハブのポートの数
    pub ports: u8,
    /// 装置 (はじめはルートハブ。外したものは None: 番号は変えない)
    pub devs: Vec<Option<UsbDev>>,
    /// コントローラ (hcs の何番目) と、ルートハブのポートごとの xHCI のポートの番号
    hc: usize,
    xports: Vec<u32>,
    /// 次の devnum を探しはじめるところ (Linux の usb_bus の devnum_next)
    devnum_next: u8,
}

impl Bus {
    /// 空いている devnum (Linux の choose_devnum: devnum_next から探し、なければ 1 から。127 の次は 1)
    fn alloc_devnum(&mut self) -> Option<u8> {
        let used = |n: u8| self.devs.iter().flatten().any(|u| u.devnum == n);
        let n = (self.devnum_next..128).find(|&n| !used(n)).or_else(|| (1..128).find(|&n| !used(n)))?;
        self.devnum_next = if n >= 127 { 1 } else { n + 1 };
        Some(n)
    }
}

static BUSES: Bkl<Vec<Bus>> = Bkl::new(Vec::new());
static HID_NUM: AtomicU32 = AtomicU32::new(0);

/// USB のバス (modprobe usbhid で起こしたあと。xHCI がなければ空)
pub fn buses() -> &'static [Bus] {
    BUSES.get()
}

/// コントローラの数えた装置をバスに分ける (USB 2 と USB 3 のポートの範囲で。ルートハブのポートの番号は、その版のポートの
/// 中の順: Linux の xhci_create_rhub_port_array)
fn add_buses(buses: &mut Vec<Bus>, hc: &mut Hc, pci: usize, h: usize) {
    for ss in [false, true] {
        let major = if ss { 3 } else { 2 };
        let mine = |p: u32| hc.protos.iter().any(|&(m, first, n)| m == major && p >= first && p < first + n) || (hc.protos.is_empty() && !ss);
        let xports: Vec<u32> = (1..=hc.ports).filter(|&p| mine(p)).collect();
        if xports.is_empty() {
            continue;
        }
        let num = buses.len() as u8 + 1;
        let devs = alloc::vec![Some(root_hub(ss, pci, hc.ltc))];
        buses.push(Bus { num, pci, ss, ports: xports.len() as u8, devs, hc: h, xports, devnum_next: 2 });
    }
    place(buses, hc, h);
}

/// 数えた装置 (hc.found) をバスに置く: ルートハブのポートの番号と devnum を決める。置いたもの (バス、devs の番号、
/// hc.devs の番号)
fn place(buses: &mut [Bus], hc: &mut Hc, h: usize) -> Vec<(u8, u8, usize)> {
    let mut placed = Vec::new();
    for (port, d, mut dev) in core::mem::take(&mut hc.found) {
        let Some((b, bu)) = buses.iter_mut().enumerate().find(|(_, bu)| bu.hc == h && bu.xports.contains(&port)) else { continue };
        let Some(devnum) = bu.alloc_devnum() else { continue };
        dev.port = bu.xports.iter().position(|&q| q == port).map_or(0, |k| k as u8 + 1);
        dev.devnum = devnum;
        // 外したものの場所は、番号 (u8) がなくなるまで使わない (開いている fd が別の装置を指さないように)
        let k = if bu.devs.len() < 255 {
            bu.devs.push(Some(dev));
            bu.devs.len() - 1
        } else if let Some(k) = bu.devs.iter().position(|u| u.is_none()) {
            bu.devs[k] = Some(dev);
            k
        } else {
            continue;
        };
        hc.devs[d].sys = Some((b as u8, k as u8));
        placed.push((b as u8, k as u8, d));
    }
    placed
}

/// ルートハブ (Linux の hcd.c の usb2_rh_dev_descriptor、usb3_rh_dev_descriptor と hs_rh_config_descriptor、
/// ss_rh_config_descriptor。BOS は xhci-hub.c の xhci_create_usb3x_bos_desc の USB 3.0 のもの)
fn root_hub(ss: bool, pci: usize, ltc: bool) -> UsbDev {
    let (major, minor, _) = crate::ns::LINUX_VERSION;
    let (usb, proto, mps0, pid) = if ss { (3, 3, 9, 3) } else { (2, 1, 64, 2) };
    let dd = [18, 1, 0, usb, 9, 0, proto, mps0, 0x6b, 0x1d, pid, 0, minor as u8, major as u8, 3, 2, 1, 1];
    // 設定、口 (ハブ)、状態の変わったポートを知らせる割り込みの端点 (ポートの数の bitmap の大きさ。USB 3 は companion も)
    let mut cd = alloc::vec![9, 2, 0, 0, 1, 1, 0, 0xe0, 0, 9, 4, 0, 0, 1, 9, 0, 0, 0, 7, 5, 0x81, 3, if ss { 2 } else { 4 }, 0, 0x0c];
    if ss {
        cd.extend_from_slice(&[6, 0x30, 0, 0, 2, 0]);
    }
    cd[2] = cd.len() as u8;
    let bos = if ss { alloc::vec![5, 15, 15, 0, 1, 10, 16, 3, if ltc { 2 } else { 0 }, 8, 0, 1, 0, 0, 0] } else { Vec::new() };
    UsbDev {
        port: 0,
        hub: Vec::new(),
        nports: 0,
        devnum: 1,
        speed: if ss { 4 } else { 3 },
        dd,
        cds: alloc::vec![cd],
        bos,
        manufacturer: Some(alloc::format!("{} {} xhci-hcd", crate::ns::sysname(), crate::ns::release())),
        product: Some("xHCI Host Controller".into()),
        serial: Some(crate::pci::devs()[pci].name()),
        configuration: None,
        ifnames: Vec::new(),
        hids: Vec::new(),
        urbs: alloc::boxed::Box::leak(alloc::boxed::Box::new(AtomicU32::new(0))),
    }
}
