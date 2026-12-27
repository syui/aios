// xHCI (USB のホストコントローラ。Linux の drivers/usb/host/xhci*.c): PCI の class 0c:03:30 の装置。UEFI の機械と UTM などの
// 仮想機械のキーボードとマウスはたいていここにつながる (QEMU は -device qemu-xhci と usb-kbd、usb-mouse、usb-tablet)。
// 装置を数える、ハブ、抜き差し、HID は usb.rs (ここは、その trait Hcd の xHCI のもの)
//
//   起こす     ファームウェアから預かり (USB Legacy Support の OS Owned)、止めて HCRST、スロットの表 (DCBAA) と
//              scratchpad、コマンドのリング、イベントのリング (interrupter 0) を置いて走らせる
//   装置       Enable Slot と Address Device (slot context の Route String と、HS のハブの下の LS と FS の装置は TT)。ハブは
//              Configure Endpoint で slot をハブに。外れたら Disable Slot
//   イベント   リングを読むのは service。コマンドと制御転送を待つあいだに読んだほかのものは pending へ。ハブの thread が装置を
//              数えているあいだ (busy) は、転送の終わりだけを渡し、のこりは pending にためる
//   割り込みの端点  Configure Endpoint で開き (HID とハブの状態の変化)、report の届くたびにリングに戻す
//   usbfs と usbstor  端点ははじめて使うときに Configure Endpoint で開き (bulk のリングは 16 ページ)、中身のページごとに
//              TRB を置く。終わりのイベントで Urb の done、STALL は Reset Endpoint と Set TR Dequeue Pointer で次の TD へ。
//              とりやめは Stop Endpoint (Linux の xhci_urb_dequeue)
//   しくじり   送りそこね (USB Transaction Error) は、端点をやわらかく起こして 3 回まで続きから。ほかは Reset Endpoint と Set
//              TR Dequeue Pointer でその TD をとばし、HID の端点は usb.rs が間をおいて出しなおす。終わらないコマンドは
//              取りやめ (CRCR の CA)、それも効かなければコントローラを止めて、もう使わない (Linux の xhci_hc_died)
//   割り込み   MSI-X の口 0 (なければ MSI、INTx: 線は分けあう)
use crate::memlayout::v2p;
use crate::mmio::{r32, w32};
use crate::usb::{At, EBUSY, EINVAL, EIO, ENODEV, ENOMEM, EOPNOTSUPP, EOVERFLOW, EPIPE, EPROTO, ESHUTDOWN, ETIMEDOUT, Event, Hcd, PORT_RESET_TRIES, PortNow, RECONNECT_MS, RECOVERY_MS, RootHub, SPEED_HIGH, Seg, Step, Urb, delay_ms, ep0_guess, sleep_until, wait_until};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

const PAGE: usize = crate::memlayout::PGSIZE;

// capability のレジスタ
const CAPLENGTH: usize = 0x00;
const HCSPARAMS1: usize = 0x04;
const HCSPARAMS2: usize = 0x08;
const HCCPARAMS1: usize = 0x10;
/// HCCPARAMS1 の LTC (Latency Tolerance Messaging: Linux の HCC_LTC)
const HCC_LTC: u32 = 1 << 6;
/// HCCPARAMS1 の PPC (ポートごとに電源を切れる: Linux の HCC_PPC)
const HCC_PPC: u32 = 1 << 3;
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
/// 致命的なしくじり (Host System Error)。装置が抜けて、みな 1 と読めるときも
const STS_HSE: u32 = 1 << 2;
const STS_EINT: u32 = 1 << 3;
const STS_CNR: u32 = 1 << 11;
/// CRCR: コマンドの取りやめと、リングが動いている印
const CRCR_CA: u64 = 1 << 2;
const CRCR_CRR: u32 = 1 << 3;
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
const PORT_OCA: u32 = 1 << 3;
const PORT_PR: u32 = 1 << 4;
const PORT_PP: u32 = 1 << 9;
const PORT_CSC: u32 = 1 << 17;
const PORT_WRC: u32 = 1 << 19;
const PORT_OCC: u32 = 1 << 20;
const PORT_PRC: u32 = 1 << 21;
const PORT_PLC: u32 = 1 << 22;
/// リセットの終わりの印 (warm reset なら WRC も。つながりの状態も変わる)
const PORT_RESET_DONE: u32 = PORT_PRC | PORT_WRC | PORT_PLC;
/// Port Link State、Cold Attach Status、Device Removable
const PORT_PLS: u32 = 0xf << 5;
const PORT_CAS: u32 = 1 << 24;
const PORT_DR: u32 = 1 << 30;
/// warm reset (USB 3 のポートだけ)
const PORT_WPR: u32 = 1 << 31;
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
const TRB_NOOP: u32 = 8;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_DISABLE_SLOT: u32 = 10;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_EP: u32 = 12;
const TRB_EVALUATE_CTX: u32 = 13;
const TRB_RESET_EP: u32 = 14;
const TRB_STOP_EP: u32 = 15;
const TRB_SET_DEQ: u32 = 16;
const TRB_RESET_DEVICE: u32 = 17;
const EV_TRANSFER: u32 = 32;
const EV_COMMAND: u32 = 33;
const EV_PORT_STATUS: u32 = 34;
const TRB_TC: u32 = 1 << 1;
const TRB_CH: u32 = 1 << 4;
const TRB_ISP: u32 = 1 << 2;
const TRB_IOC: u32 = 1 << 5;
const TRB_IDT: u32 = 1 << 6;
/// Reset Endpoint の Transfer State Preserve (data toggle をそのままに: やわらかく)
const TRB_TSP: u32 = 1 << 9;
const DIR_IN: u32 = 1 << 16;
/// stream の context の SCT: その stream の転送のリング (primary の表の)
const SCT_PRIMARY: u32 = 1 << 1;
/// 完了の番号: うまくいった、短い
const CC_SUCCESS: u32 = 1;
const CC_BABBLE: u32 = 3;
const CC_TRANSACTION: u32 = 4;
const CC_STALL: u32 = 6;
const CC_SHORT: u32 = 13;
const CC_ABORTED: u32 = 25;
const CC_STOPPED: u32 = 26;
const CC_STOPPED_INVALID: u32 = 27;
const CC_STOPPED_SHORT: u32 = 28;
/// 送りそこねたものを続きから出しなおす回数 (Linux の MAX_SOFT_RETRY)
const SOFT_RETRIES: u8 = 3;
/// コマンドの答えがなかった (完了の番号ではない)
const NO_ANSWER: u32 = 0;
/// stream を使うとおかしくなるもの (vendor と device。Linux の XHCI_BROKEN_STREAMS: Fresco Logic、Etron、VIA、ASMedia 1042)
const BROKEN_STREAMS: [(u16, u16); 6] = [(0x1b73, 0x1000), (0x1b73, 0x1009), (0x1b6f, 0x7023), (0x1b6f, 0x7052), (0x1106, 0x3432), (0x1b21, 0x1042)];

/// 1 ページのリングの TRB の数 (最後はリングの先頭へもどる Link)
const RING_TRBS: usize = PAGE / 16;

/// 64 ビットのレジスタは下、上の順に 32 ビットずつ (Linux の xhci_write_64: lo_hi_writeq)
fn w64(a: usize, v: u64) {
    w32(a, v as u32);
    w32(a + 4, (v >> 32) as u32);
}

fn barrier() {
    // TRB と context を書いてから装置に知らせる (Linux の wmb)
    crate::arch::wmb();
}

/// コマンドと転送のリング (segment は 1 ページずつ。それぞれの最後は次の segment への Link、最後の segment の Link は
/// 先頭へ戻って cycle を変える)
struct Ring {
    segs: Vec<(*mut u32, u64)>,
    seg: usize,
    enq: usize,
    cycle: u32,
}

impl Ring {
    fn new() -> Option<Ring> {
        Ring::with(1)
    }

    /// n ページのリング (usbfs の bulk の端点は大きな転送のために長く)
    fn with(n: usize) -> Option<Ring> {
        let mut r = Ring { segs: Vec::new(), seg: 0, enq: 0, cycle: 1 };
        for _ in 0..n {
            let Some(b) = crate::kalloc::alloc() else {
                r.free();
                return None;
            };
            r.segs.push((b as *mut u32, v2p(b as usize) as u64));
        }
        r.link();
        Some(r)
    }

    fn link(&self) {
        let n = self.segs.len();
        for k in 0..n {
            let next = self.segs[(k + 1) % n].1;
            self.write(k, RING_TRBS - 1, [lo(next), hi(next), 0, TRB_LINK << 10 | if k == n - 1 { TRB_TC } else { 0 }]);
        }
    }

    /// 作ったときのように (閉じた端点を、また開くとき)
    fn rewind(&mut self) {
        for &(b, _) in &self.segs {
            unsafe { core::ptr::write_bytes(b as *mut u8, 0, PAGE) };
        }
        (self.seg, self.enq, self.cycle) = (0, 0, 1);
        self.link();
    }

    /// はじめの segment の物理番地 (端点の context と CRCR が指す)
    fn pa(&self) -> u64 {
        self.segs[0].1
    }

    fn free(&self) {
        for &(b, _) in &self.segs {
            crate::kalloc::free(b as *mut u8);
        }
    }

    /// TRB を置ける数 (Link のほか)
    fn size(&self) -> usize {
        self.segs.len() * (RING_TRBS - 1)
    }

    /// この segment ののこりを使わずに、次の segment へ: いまのところに Link を置く。のこりは、次にまわってきたときに古いものを読まないよう、
    /// この周の cycle にしておく。(No-Op を並べてもよいはずだが、QEMU は長さ 0 の転送として装置に送ってしまう)
    fn skip(&mut self) {
        let (seg, at, last) = (self.seg, self.enq, self.seg + 1 == self.segs.len());
        for i in at + 1..RING_TRBS - 1 {
            self.write(seg, i, [0, 0, 0, TRB_NOOP << 10 | self.cycle]);
        }
        let next = self.segs[if last { 0 } else { seg + 1 }].1;
        for i in [RING_TRBS - 1, at] {
            self.write(seg, i, [lo(next), hi(next), 0, TRB_LINK << 10 | if last { TRB_TC } else { 0 } | self.cycle]);
        }
        (self.enq, self.seg) = (0, if last { 0 } else { seg + 1 });
        self.cycle ^= last as u32;
    }

    /// 次に置くところ (cycle つき: Set TR Dequeue Pointer に)
    fn next(&self) -> u64 {
        self.segs[self.seg].1 + (self.enq * 16) as u64 | self.cycle as u64
    }

    fn write(&self, seg: usize, i: usize, t: [u32; 4]) {
        self.write_at(unsafe { self.segs[seg].0.add(i * 4) }, t);
    }

    /// 物理番地 at の TRB
    fn trb(&self, at: u64) -> Option<*mut u32> {
        let &(b, pa) = self.segs.iter().find(|s| at >= s.1 && at < s.1 + PAGE as u64)?;
        Some(unsafe { b.add((at - pa) as usize / 4) })
    }

    /// 置いた TRB の cycle
    fn cycle_of(&self, at: u64) -> u32 {
        self.trb(at).map_or(0, |p| unsafe { read_volatile(p.add(3)) } & 1)
    }

    /// 置いた TRB を No-Op に (cycle だけのこす: Linux の trb_to_noop)
    fn noop(&self, at: u64) {
        let Some(p) = self.trb(at) else { return };
        self.write_at(p, [0, 0, 0, TRB_NOOP << 10 | self.cycle_of(at)]);
    }

    fn write_at(&self, p: *mut u32, t: [u32; 4]) {
        unsafe {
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
        let (i, seg) = (self.enq, self.seg);
        self.write(seg, i, [t[0], t[1], t[2], t[3] & !1 | self.cycle]);
        let at = self.segs[seg].1 + (i * 16) as u64;
        self.enq += 1;
        if self.enq == RING_TRBS - 1 {
            // Link を渡れるように cycle をいまのものに (TD の中ほどなら CH も: Linux の inc_enq) して、次の segment へ
            // (最後のものからは先頭へ戻り、cycle が変わる)
            let p = unsafe { self.segs[seg].0.add((RING_TRBS - 1) * 4 + 3) };
            unsafe { write_volatile(p, read_volatile(p) & !(1 | TRB_CH) | self.cycle | t[3] & TRB_CH) };
            self.enq = 0;
            self.seg = (seg + 1) % self.segs.len();
            if self.seg == 0 {
                self.cycle ^= 1;
            }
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
        crate::arch::dma_rmb();
        let t = core::array::from_fn(|k| unsafe { read_volatile(p.add(k)) });
        self.deq += 1;
        if self.deq == RING_TRBS {
            self.deq = 0;
            self.cycle ^= 1;
        }
        Some(t)
    }
}
/// 割り込みの IN の端点 (HID の report と、ハブの状態の変化)
struct Intr {
    dci: u32,
    ring: Ring,
    /// 受けるところ (1 ページ)
    buf: *mut u8,
    /// その長さ (usb::intr_len)
    len: usize,
    /// つづけて送りそこねた数
    soft: u8,
}

/// usbfs と usbstor が使う端点 (はじめて転送するときに Configure Endpoint で開く。Linux は SET_CONFIGURATION のときに口の
/// 端点をみな開く)
struct Ep {
    dci: u32,
    /// リング。stream (1 つの端点の中の、番号つきの転送の列: uas.rs) を使う端点なら、1 番から番号ごとに
    rings: Vec<Ring>,
    /// stream の context の表 (1 ページ。使わなければ null)
    streams: *mut u8,
}

impl Ep {
    /// stream (なければ 0) の数だけ、pages ページのリングを
    fn new(dci: u32, streams: u16, pages: usize) -> Option<Ep> {
        let mut e = Ep { dci, rings: Vec::new(), streams: core::ptr::null_mut() };
        for _ in 0..streams.max(1) {
            match Ring::with(pages) {
                Some(r) => e.rings.push(r),
                None => {
                    e.free();
                    return None;
                }
            }
        }
        if streams != 0 {
            match crate::kalloc::alloc() {
                Some(t) => e.streams = t,
                None => {
                    e.free();
                    return None;
                }
            }
        }
        Some(e)
    }

    fn fits(&self, streams: u16, pages: usize) -> bool {
        self.streams.is_null() == (streams == 0) && self.rings.len() == streams.max(1) as usize && self.rings[0].segs.len() == pages
    }

    fn ring(&mut self, stream: u16) -> Option<&mut Ring> {
        self.rings.get_mut((stream as usize).saturating_sub(1))
    }

    fn free(self) {
        for r in &self.rings {
            r.free();
        }
        if !self.streams.is_null() {
            crate::kalloc::free(self.streams);
        }
    }
}

struct Dev {
    slot: u32,
    ep0: Ring,
    /// output の device context (DCBAA が指す)
    out: *mut u8,
    in_ctx: *mut u8,
    at: At,
    /// ハブならポートの数と TT Think Time
    hub: Option<(u8, u32)>,
    intrs: Vec<Intr>,
    eps: Vec<Ep>,
    /// 閉じた端点のページ: リセットか CLEAR_HALT のあと、また開くときに使う。ディスク (root かもしれない) をもどすのは、メモリの足りない
    /// とき (書き出さないとメモリが空かない) かもしれないので、放して、とりなおさない
    spare: Vec<Ep>,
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
    ppc: bool,
    /// 1 つの端点の stream の数の上限 (0 は、使えない)
    streams: u16,
    /// 端点を止めると、stream の続きの場所を忘れる (QEMU: resync)
    forgets: bool,
    /// コマンドや制御転送を待つあいだに読んだ、ほかのイベント (あとで service が)
    pending: VecDeque<[u32; 4]>,
    /// 出した転送 (usbfs と usbstor)
    xfers: Vec<Xfer>,
    /// 終わりを待たずに出したコマンド (readdress の Address Device: 装置の答えを待つ): その番地と、終わっていれば completion code
    slow: Option<(u64, Option<u32>)>,
    /// 終わりを待っている人のいるコマンド
    cmds: Vec<u64>,
    /// 答えなくなったので、止めた
    dead: bool,
}

/// 出した転送: TD の TRB と、その次 (とりやめたり STALL したりしたら Set TR Dequeue Pointer でそこへ)
struct Xfer {
    id: u64,
    done: fn(u64, i32, usize),
    slot: u32,
    dci: u32,
    /// stream の番号 (0 は、使わない)
    stream: u16,
    /// TRB の物理番地と運ぶ長さ (Setup と Status は 0)
    trbs: Vec<(u64, u32)>,
    after: u64,
    ctrl: bool,
    /// IN の制御転送の Data が短く終わったときの長さ (Status のイベントで終わる)
    short: Option<usize>,
    /// 送りそこねて、続きから出しなおした数
    soft: u8,
}

impl Xfer {
    /// 端点を止めたときのイベントが言う、止まるまでに運んだ長さ
    fn stopped(&self, e: &[u32; 4]) -> usize {
        let (n, j) = ((e[2] & 0xff_ffff) as usize, self.trbs.iter().position(|t| t.0 == ptr(e)));
        match (cc(e), j) {
            // 長さは、のこりでなく運んだ数 (EDTLA)
            (CC_STOPPED_SHORT, _) => n,
            (CC_STOPPED, Some(j)) => self.trbs[..j].iter().map(|t| t.1 as usize).sum::<usize>() + (self.trbs[j].1 as usize).saturating_sub(n),
            _ => 0,
        }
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

    /// 来ているイベントを、みな pending へ。あれば true
    fn gather(&mut self) -> bool {
        let mut any = false;
        while let Some(e) = self.ev.pop() {
            any = true;
            if self.pending.len() >= 256 {
                self.pending.pop_front();
            }
            self.pending.push_back(e);
        }
        if any {
            self.ack();
        }
        any
    }

    /// want に合うイベントが来るまで待つ (ほかのものは pending にのこす: HID の report やポートの変化は service があとで)。
    /// rest なら、ハブの thread では眠って (そのあいだに service が pending へ移す)
    fn wait_event(&mut self, ms: u64, rest: bool, want: impl Fn(&[u32; 4]) -> bool) -> Option<[u32; 4]> {
        let end = crate::timer::uptime_ns() + ms * 1_000_000;
        let mut fresh = true;
        loop {
            if (self.gather() || fresh)
                && let Some(k) = self.pending.iter().position(&want)
            {
                return self.pending.remove(k);
            }
            if crate::timer::uptime_ns() > end {
                return None;
            }
            fresh = rest;
            if rest {
                crate::usb::rest(self, end);
            } else {
                core::hint::spin_loop();
            }
        }
    }

    /// コマンドを出して終わりを待つ: うまくいけば完了のイベント
    fn command(&mut self, t: [u32; 4]) -> Result<[u32; 4], u32> {
        self.command_rest(t, false)
    }

    /// rest なら、ハブの thread では眠って待つ (Address Device は装置の答えを待つ)。答えがなければ取りやめて NO_ANSWER。待っていた
    /// あいだ、先に出したほかのコマンドがつかえていたのかもしれないので、rest でなければもう 1 度だけ出す
    fn command_rest(&mut self, t: [u32; 4], rest: bool) -> Result<[u32; 4], u32> {
        for last in [rest, true] {
            if self.dead {
                break;
            }
            let at = self.cmd.push(t);
            self.cmds.push(at);
            barrier();
            w32(self.db, 0);
            let e = self.wait_event(1000, rest, |e| typ(e) == EV_COMMAND && ptr(e) == at);
            if let Some(k) = self.cmds.iter().position(|&c| c == at) {
                self.cmds.swap_remove(k);
            }
            match e {
                Some(e) if cc(&e) == CC_SUCCESS => return Ok(e),
                Some(e) if cc(&e) != CC_ABORTED || last => return Err(cc(&e)),
                Some(_) => {}
                None => self.abort(rest),
            }
            if last {
                break;
            }
        }
        Err(NO_ANSWER)
    }

    /// 終わらないコマンドを取りやめ、新しいリングで始めなおす (Linux の xhci_abort_cmd_ring)。ほかの人の待っているコマンドも、
    /// 取りやめたことになる
    fn abort(&mut self, rest: bool) {
        println!("xhci: a command did not finish: aborting it");
        let op = self.op;
        w64(op + CRCR, self.cmd.pa() | CRCR_CA);
        let stopped = || r32(op + CRCR) & CRCR_CRR == 0;
        let ok = if rest { sleep_until(5000, stopped) } else { wait_until(1000, stopped) };
        let Some(ring) = Ring::new().filter(|_| ok) else { return self.died() };
        self.gather();
        self.pending.retain(|e| typ(e) != EV_COMMAND);
        for at in core::mem::take(&mut self.cmds) {
            self.pending.push_back([lo(at), hi(at), CC_ABORTED << 24, EV_COMMAND << 10]);
        }
        if let Some((_, end @ None)) = &mut self.slow {
            *end = Some(CC_ABORTED);
        }
        w64(op + CRCR, ring.pa() | 1);
        core::mem::replace(&mut self.cmd, ring).free();
    }

    /// 答えないコントローラを止めて (DMA も止まる)、もう使わない。出したままの転送は ESHUTDOWN で終わる
    fn died(&mut self) {
        if core::mem::replace(&mut self.dead, true) {
            return;
        }
        let op = self.op;
        println!("xhci: the controller does not answer (USBSTS {:#x}): it is not used any more", r32(op + USBSTS));
        w32(op + USBCMD, r32(op + USBCMD) & !(CMD_RS | CMD_INTE));
        wait_until(100, || r32(op + USBSTS) & STS_HCH != 0);
        while !self.xfers.is_empty() {
            self.finish(0, -ESHUTDOWN, 0);
        }
    }

    /// 答え r のあとで、その slot や端点のページを放してよいか。答えがなければ、コントローラがまだ使っているかもしれないので
    /// 放さない (止まっていればよい)
    fn settled<T>(&self, r: &Result<T, u32>) -> bool {
        !matches!(r, Err(NO_ANSWER | CC_ABORTED)) || self.dead && r32(self.op + USBSTS) & STS_HCH != 0
    }

    /// これから閉じる端点を 1 度だけ止めて、出ている転送を、みなとりやめる (1 つずつ cancel すると、そのたびに、のこりがまた動きだす)
    fn flush(&mut self, slot: u32, dci: u32, status: i64) {
        let left = |hc: &Hc| hc.xfers.iter().position(|x| (x.slot, x.dci) == (slot, dci));
        if left(self).is_none() {
            return;
        }
        let r = self.command([0, 0, 0, TRB_STOP_EP << 10 | dci << 16 | slot << 24]);
        if !self.settled(&r) {
            self.died();
        }
        // 止めるまでに終わったものは、そのとおりに
        let mine = |e: &[u32; 4]| typ(e) == EV_TRANSFER && e[3] >> 24 == slot && (e[3] >> 16) & 0x1f == dci;
        let mut stopped = None;
        while let Some(e) = self.pending.iter().position(mine).and_then(|k| self.pending.remove(k)) {
            let at = self.xfers.iter().position(|x| (x.slot, x.dci) == (slot, dci) && x.trbs.iter().any(|t| t.0 == ptr(&e)));
            match (cc(&e), at) {
                (CC_SUCCESS | CC_SHORT, _) => {
                    self.xfer_event(&e);
                }
                (CC_STOPPED | CC_STOPPED_INVALID | CC_STOPPED_SHORT, Some(i)) => stopped = Some((self.xfers[i].id, self.xfers[i].stopped(&e))),
                (c, Some(i)) => self.finish(i, errno(c), 0),
                _ => {}
            }
        }
        while let Some(i) = left(self) {
            let id = self.xfers[i].id;
            self.finish(i, status, stopped.filter(|s| s.0 == id).map_or(0, |s| s.1));
        }
    }

    /// 止まった端点をもどし、しくじった TD をとばして after から (Linux の xhci_handle_halted_endpoint)
    fn unhalt(&mut self, slot: u32, dci: u32, stream: u16, after: u64) {
        let _ = self.command([0, 0, 0, TRB_RESET_EP << 10 | dci << 16 | slot << 24]);
        self.set_deq(slot, dci, stream, after);
    }

    /// 止まっている端点 (の stream) を、after から (Set TR Dequeue Pointer。stream なら、context と同じく SCT も)
    fn set_deq(&mut self, slot: u32, dci: u32, stream: u16, after: u64) {
        let sct = if stream != 0 { SCT_PRIMARY } else { 0 };
        let _ = self.command([lo(after) | sct, hi(after), (stream as u32) << 16, TRB_SET_DEQ << 10 | dci << 16 | slot << 24]);
    }

    /// 端点のドアベルを鳴らす。stream を使う端点なら、転送の出ている stream のみなに (止まると、みな止まる: Linux の
    /// ring_doorbell_for_active_rings)
    fn bell(&self, slot: u32, dci: u32) {
        let db = self.db + 4 * slot as usize;
        let mut seen = 0u64;
        for s in self.xfers.iter().filter(|x| x.slot == slot && x.dci == dci && x.stream != 0).map(|x| x.stream) {
            if seen & 1 << (s & 63) == 0 {
                seen |= 1 << (s & 63);
                w32(db, dci | (s as u32) << 16);
            }
        }
        if !self.at(slot).is_some_and(|d| self.devs[d].eps.iter().any(|e| e.dci == dci && !e.streams.is_null())) {
            w32(db, dci);
        }
    }

    /// 送りそこねて止まった端点を、同じ TD の続きから (Linux の EP_SOFT_RESET)
    fn soft_retry(&mut self, slot: u32, dci: u32) {
        let _ = self.command([0, 0, 0, TRB_RESET_EP << 10 | TRB_TSP | dci << 16 | slot << 24]);
        self.bell(slot, dci);
    }

    /// 続きから出しなおしてよいしくじりか (TT の下のものは、data toggle が分からなくなるのでしない)
    fn is_soft(&self, slot: u32, c: u32, n: u8) -> bool {
        c == CC_TRANSACTION && n < SOFT_RETRIES && self.at(slot).is_some_and(|d| self.devs[d].at.tt.is_none())
    }

    /// 止めた端点 (Stop Endpoint のあと) から TD を外す: TRB を No-Op に、止まったところがその中なら Set TR Dequeue Pointer で次へ
    fn drop_td(&mut self, slot: u32, dci: u32, stream: u16, trbs: &[u64], after: u64) {
        let Some(d) = self.at(slot) else { return };
        // 止まったところ (output の context か、stream の context の TR Dequeue Pointer)
        let mut p = unsafe { self.devs[d].out.add(dci as usize * self.csz + 8) } as *const u32;
        let dev = &mut self.devs[d];
        let ring = match dci {
            1 => Some(&mut dev.ep0),
            _ => dev.eps.iter_mut().find(|e| e.dci == dci).and_then(|e| {
                if stream != 0 {
                    p = unsafe { e.streams.add(16 * stream as usize) } as *const u32;
                }
                e.ring(stream)
            }),
        };
        if let Some(ring) = ring {
            for &t in trbs {
                ring.noop(t);
            }
        }
        let deq = unsafe { read_volatile(p) as u64 | (read_volatile(p.add(1)) as u64) << 32 } & !0xf;
        if trbs.contains(&deq) {
            self.set_deq(slot, dci, stream, after);
        }
    }

    /// QEMU の hcd-xhci は、端点を止めると、stream ごとの続きの場所を忘れて、stream の context から読みなおす。そこには、もう終わった転送が
    /// のこっていることがあり、cycle も見ない (いつも 1) ので、リングをまわったあとは、前の周のものをもう一度運んでしまう。どの stream にも、
    /// まだ終わっていない転送 (なければ、次に置くところ) からだと言いなおす。(ほんもののコントローラには言わない: 途中まで運んだものがある)
    fn resync(&mut self, slot: u32, dci: u32) {
        let Some(d) = self.at(slot).filter(|_| self.forgets) else { return };
        let Some(e) = self.devs[d].eps.iter().find(|e| e.dci == dci && !e.streams.is_null()) else { return };
        // (終わったという知らせを、まだ読んでいないものは、終わっている)
        let over = |x: &Xfer| self.pending.iter().any(|e| typ(e) == EV_TRANSFER && !matches!(cc(e), CC_STOPPED | CC_STOPPED_INVALID | CC_STOPPED_SHORT) && x.trbs.iter().any(|t| t.0 == ptr(e)));
        let from = |(s, ring): (u16, &Ring)| {
            let x = self.xfers.iter().find(|x| (x.slot, x.dci, x.stream) == (slot, dci, s) && !over(x));
            (s, x.map_or(ring.next(), |x| x.trbs[0].0 | ring.cycle_of(x.trbs[0].0) as u64))
        };
        let all: Vec<(u16, u64)> = (1u16..).zip(&e.rings).map(from).collect();
        for (s, at) in all {
            self.set_deq(slot, dci, s, at);
        }
    }

    fn ctx(&self, d: usize, i: usize) -> *mut u32 {
        unsafe { self.devs[d].in_ctx.add(i * self.csz) as *mut u32 }
    }

    /// input の context の slot context (Context Entries は entries。ハブなら Hub、ポートの数、TT Think Time も)
    fn slot_ctx(&self, d: usize, entries: u32) {
        let (a, hub) = (&self.devs[d].at, self.devs[d].hub);
        let (n, think) = hub.map_or((0, 0), |(n, t)| (n as u32, t));
        // Route String: ハブの段ごとに 4 ビット。TT: ハブの slot とポート
        let route = a.hub.iter().enumerate().fold(0, |r, (k, &q)| r | (q as u32) << (4 * k));
        let tt = a.tt.map_or(0, |(slot, port)| slot | (port as u32) << 8);
        let p = self.ctx(d, 1);
        unsafe {
            write_volatile(p, route | a.speed << 20 | (hub.is_some() as u32) << 26 | entries << 27);
            write_volatile(p.add(1), a.root << 16 | n << 24);
            write_volatile(p.add(2), tt | think << 16);
        }
    }

    /// input の context を 0 に
    fn clear_in(&self, d: usize) {
        unsafe { core::ptr::write_bytes(self.devs[d].in_ctx, 0, PAGE) };
    }

    /// 装置 d の input の context を Address Device のものに (端点 0 は、ep0 のリングの次に置くところから)
    fn address_ctx(&mut self, d: usize) -> u64 {
        let w = |p: *mut u32, k: usize, v: u32| unsafe { write_volatile(p.add(k), v) };
        self.clear_in(d);
        w(self.ctx(d, 0), 1, 0b11);
        self.slot_ctx(d, 1);
        let (dev, ep0) = (&self.devs[d], self.ctx(d, 2));
        w(ep0, 1, 3 << 1 | 4 << 3 | ep0_guess(dev.at.speed) << 16);
        w(ep0, 2, lo(dev.ep0.next()));
        w(ep0, 3, hi(dev.ep0.next()));
        w(ep0, 4, 8);
        barrier();
        v2p(dev.in_ctx as usize) as u64
    }

    fn at(&self, id: u32) -> Option<usize> {
        self.devs.iter().position(|d| d.slot == id)
    }

    fn portsc(&self, port: u32) -> usize {
        self.op + PORTSC + 0x10 * (port as usize - 1)
    }

    /// USB 3 のポートか
    fn ss(&self, port: u32) -> bool {
        self.protos.iter().any(|&(m, first, n)| m == 3 && port >= first && port < first + n)
    }

    /// PORTSC が v のポートは、つながりが切れていて、warm reset でしかもどらないか (Linux の hub_port_warm_reset_required:
    /// SS.Inactive (6) と Compliance Mode (10)。CAS も、Linux は Compliance Mode と見せる)
    fn broken(&self, port: u32, v: u32) -> bool {
        (v & PORT_CAS != 0 || matches!((v & PORT_PLS) >> 5, 6 | 10)) && self.ss(port)
    }

    fn now(&self, port: u32, v: u32) -> PortNow {
        PortNow { connected: v & PORT_CCS != 0, enabled: v & PORT_PED != 0, any: v & PORT_CHANGES != 0, changed: v & PORT_CSC != 0, broken: self.broken(port, v), over: v & PORT_OCC != 0, hot: v & PORT_OCA != 0 }
    }

    /// 装置 d の input の context を渡して Configure Endpoint
    fn configure(&mut self, d: usize) -> Result<(), u32> {
        barrier();
        let (pa, slot) = (v2p(self.devs[d].in_ctx as usize) as u64, self.devs[d].slot);
        self.command([lo(pa), hi(pa), 0, TRB_CONFIGURE_EP << 10 | slot << 24]).map(|_| ())
    }

    /// 装置 d の開いている端点のうち、いちばん大きな DCI (slot context の Context Entries)
    fn last_dci(&self, d: usize) -> u32 {
        let dev = &self.devs[d];
        dev.intrs.iter().map(|x| x.dci).chain(dev.eps.iter().map(|x| x.dci)).fold(1, u32::max)
    }

    fn finish(&mut self, i: usize, status: i64, actual: usize) {
        let x = self.xfers.remove(i);
        (x.done)(x.id, status as i32, actual);
    }

    /// usbfs が使う端点を開く (Configure Endpoint。Linux は SET_CONFIGURATION のときに口の端点をみな: usb_hcd_alloc_bandwidth
    /// と xhci_endpoint_init)。bulk のリングは大きな転送のために 16 ページ。streams が 0 でなければ、その数の stream つきで
    /// (Linux の xhci_alloc_streams)
    fn open_ep(&mut self, d: usize, ep: u8, (attr, wmps, interval): (u8, u16, u8), streams: u16, cds: &[Vec<u8>]) -> Result<(), i64> {
        let dci = dci_of(ep);
        let dev = &self.devs[d];
        if let Some(e) = dev.eps.iter().find(|e| e.dci == dci) {
            return if e.streams.is_null() == (streams == 0) && e.rings.len() == streams.max(1) as usize { Ok(()) } else { Err(-EINVAL) };
        }
        if streams > self.streams {
            return Err(-EOPNOTSUPP);
        }
        if dev.intrs.iter().any(|x| x.dci == dci) {
            return Err(-EBUSY);
        }
        // isochronous はまだ
        let kind = (attr & 3) as u32;
        if kind == 1 {
            return Err(-EOPNOTSUPP);
        }
        let speed = dev.at.speed;
        // (stream は Linux と同じ 2 ページ)
        let pages = if kind != 2 { 1 } else if streams == 0 { 16 } else { 2 };
        let spare = &mut self.devs[d].spare;
        let e = match spare.iter().position(|e| e.dci == dci).map(|i| spare.swap_remove(i)) {
            Some(mut e) if e.fits(streams, pages) => {
                e.rings.iter_mut().for_each(Ring::rewind);
                e
            }
            old => {
                old.into_iter().for_each(Ep::free);
                Ep::new(dci, streams, pages).ok_or(-ENOMEM)?
            }
        };
        // stream の context の表: 番号ごとに、リングのはじめ (0 番は使わない)。端点の context が指すのは、リングでなくこの表
        let (mut deq, mut most) = (e.rings[0].pa() | 1, 0);
        if streams != 0 {
            let t = e.streams;
            unsafe { core::ptr::write_bytes(t, 0, PAGE) };
            for (k, r) in e.rings.iter().enumerate() {
                unsafe { write_volatile((t as *mut u64).add(2 * (k + 1)), r.pa() | SCT_PRIMARY as u64 | 1) };
            }
            deq = v2p(t as usize) as u64;
            // 表の大きさは 2 の (MaxPStreams + 1) 乗。LSA (表は 1 段)
            most = ((streams as u32 + 1).next_power_of_two().max(4).ilog2() - 1) << 10 | 1 << 15;
        }
        // HS の割り込みは 1 マイクロフレームに 1 + mult 個 (Max Burst)。1 つの間隔に運ぶ長さ (Max ESIT Payload)
        let (mps, mult) = ((wmps & 0x7ff) as u32, ((wmps >> 11) & 3) as u32);
        let burst = if speed == SPEED_HIGH && kind == 3 {
            mult
        } else if speed > SPEED_HIGH {
            // SS は companion の bMaxBurst (1 度に続けて送れるパケットの数 - 1)
            max_burst(cds, ep)
        } else {
            0
        };
        let esit = if kind == 3 { mps * (burst + 1) } else { 0 };
        self.clear_in(d);
        let w = |p: *mut u32, k: usize, v: u32| unsafe { write_volatile(p.add(k), v) };
        w(self.ctx(d, 0), 1, 1 | 1 << dci);
        self.slot_ctx(d, self.last_dci(d).max(dci));
        let x = self.ctx(d, 1 + dci as usize);
        w(x, 0, if kind == 3 { ep_interval(speed, interval) << 16 } else { 0 } | most);
        w(x, 1, 3 << 1 | (kind | (ep >> 7) as u32 * 4) << 3 | burst << 8 | mps << 16);
        w(x, 2, lo(deq));
        w(x, 3, hi(deq));
        w(x, 4, esit | esit << 16);
        let r = self.configure(d);
        if r.is_err() {
            if self.settled(&r) {
                e.free();
            }
            return Err(-EIO);
        }
        self.devs[d].eps.push(e);
        Ok(())
    }

    /// ハブの thread が装置を数えているあいだ: 待っているところ (command と control) のイベントはとっておき、usbfs と
    /// usbstor の転送の終わりだけを渡す (root のディスクを待たせない)
    fn transfers(&mut self) {
        if self.gather() {
            crate::usb::answered();
        }
        loop {
            let mine = |e: &[u32; 4]| typ(e) == EV_TRANSFER && self.xfers.iter().any(|x| x.slot == e[3] >> 24 && x.trbs.iter().any(|t| t.0 == ptr(e)));
            let Some(k) = self.pending.iter().position(mine) else { break };
            if let Some(e) = self.pending.remove(k) {
                self.xfer_event(&e);
            }
        }
    }

    /// usbfs と usbstor の転送のイベント (Linux の handle_tx_event と finish_td)。それなら true
    fn xfer_event(&mut self, e: &[u32; 4]) -> bool {
        let (slot, dci, at) = (e[3] >> 24, (e[3] >> 16) & 0x1f, ptr(e));
        let Some(i) = self.xfers.iter().position(|x| x.slot == slot && x.dci == dci && x.trbs.iter().any(|t| t.0 == at)) else { return false };
        let x = &mut self.xfers[i];
        let k = x.trbs.iter().position(|t| t.0 == at).unwrap_or(0);
        let total: usize = x.trbs.iter().map(|t| t.1 as usize).sum();
        let got = x.trbs[..k].iter().map(|t| t.1 as usize).sum::<usize>() + (x.trbs[k].1 as usize).saturating_sub((e[2] & 0xff_ffff) as usize);
        match cc(e) {
            // とりやめた (cancel が見る)
            CC_STOPPED | CC_STOPPED_INVALID | CC_STOPPED_SHORT => {}
            CC_SUCCESS | CC_SHORT if x.ctrl && k + 1 < x.trbs.len() => x.short = Some(got),
            CC_SUCCESS | CC_SHORT => {
                let n = if x.ctrl { x.short.unwrap_or(total) } else { got };
                self.finish(i, 0, n);
            }
            c => {
                let (id, actual, after, ctrl, soft, stream) = (x.id, x.short.map_or(got, |s| s.min(got)), x.after, x.ctrl, x.soft, x.stream);
                if !ctrl && self.is_soft(slot, c, soft) {
                    self.xfers[i].soft += 1;
                    self.soft_retry(slot, dci);
                    return true;
                }
                // 止まった端点をもどし、この TD をとばす。つづきの転送のためにドアベルも
                self.unhalt(slot, dci, stream, after);
                if let Some(i) = self.xfers.iter().position(|x| x.id == id) {
                    self.finish(i, errno(c), actual);
                }
                if stream != 0 {
                    self.resync(slot, dci);
                }
                self.bell(slot, dci);
            }
        }
        true
    }
}

impl Hcd for Hc {
    fn name(&self) -> &'static str {
        "xhci"
    }

    fn irq(&self) -> Option<u32> {
        self.irq
    }

    fn root_hub(&self) -> RootHub {
        RootHub { product: "xHCI Host Controller", driver: "xhci-hcd", tt: true, ltm: self.ltc }
    }

    /// USB 2 は 31、USB 3 は 15 まで: ハブの記述子に入るだけ (Linux の xhci_setup_port_arrays)
    fn ports(&self, ss: bool) -> Vec<u32> {
        let (major, most) = if ss { (3, 15) } else { (2, 31) };
        let mine = |p: u32| self.protos.iter().any(|&(m, first, n)| m == major && p >= first && p < first + n) || (self.protos.is_empty() && !ss);
        (1..=self.ports).filter(|&p| mine(p)).take(most).collect()
    }

    fn start(&mut self) {
        w32(self.rt + IMAN, IMAN_IP | IMAN_IE);
        w32(self.op + USBCMD, r32(self.op + USBCMD) | CMD_INTE);
    }

    fn port_clear(&mut self, port: u32) -> PortNow {
        let sc = self.portsc(port);
        let v = r32(sc);
        if v & PORT_CHANGES != 0 {
            w32(sc, v & PORT_KEEP | v & PORT_CHANGES);
        }
        self.now(port, v)
    }

    fn port_now(&self, port: u32) -> PortNow {
        self.now(port, r32(self.portsc(port)))
    }

    fn port_power(&mut self, port: u32) {
        let sc = self.portsc(port);
        w32(sc, r32(sc) & PORT_KEEP | PORT_PP);
    }

    fn port_reset(&mut self, port: u32, again: bool) -> Option<u32> {
        let sc = self.portsc(port);
        let mut v = r32(sc);
        if v & PORT_PP == 0 {
            w32(sc, v & PORT_KEEP | PORT_PP);
            delay_ms(20);
            v = r32(sc);
        }
        if v & PORT_CCS == 0 && !self.broken(port, v) {
            return None;
        }
        // USB 2 のポートはリセットで使えるように (USB 3 はつないだときに使えるようになっている)。つながりが切れていれば warm
        // reset で、ふつうのリセットのあとに切れても、もう一度 (Linux の hub_port_reset)
        if v & PORT_PED == 0 || again || self.broken(port, v) {
            for _ in 0..PORT_RESET_TRIES {
                let v = r32(sc);
                w32(sc, v & PORT_KEEP | if self.broken(port, v) { PORT_WPR } else { PORT_PR });
                if !sleep_until(500, || r32(sc) & PORT_PRC != 0) {
                    println!("xhci: port {} reset timed out", port);
                    return None;
                }
                // つながりなおすまで (hub_port_wait_reset)。もう抜いていれば、そのまま
                let ss = self.ss(port);
                sleep_until(if ss { RECONNECT_MS } else { 0 }, || r32(sc) & PORT_CCS != 0);
                w32(sc, r32(sc) & PORT_KEEP | PORT_RESET_DONE);
                delay_ms(10);
                if !self.broken(port, r32(sc)) {
                    break;
                }
            }
        }
        let v = r32(sc);
        (v & PORT_PED != 0).then_some((v >> 10) & 0xf)
    }

    /// Linux の hub_port_reset (udev のあるとき: つながりの変わった印も消す)。つながりが切れていれば warm reset で。リセットのあとに
    /// 切れていれば Fail で、次は warm reset になる
    fn port_reset_step(&mut self, port: u32, k: &mut u8) -> Step<u32> {
        let sc = self.portsc(port);
        let v = r32(sc);
        const DONE: u8 = 2 + (RECONNECT_MS / 10) as u8;
        match *k {
            0 => {
                let broken = self.broken(port, v);
                if v & PORT_CCS == 0 && !broken {
                    return Step::Fail;
                }
                w32(sc, v & PORT_KEEP | PORT_RESET_DONE);
                w32(sc, v & PORT_KEEP | if broken { PORT_WPR } else { PORT_PR });
                *k = 1;
                Step::Wait(1)
            }
            1 if v & PORT_PRC == 0 => Step::Wait(1),
            // つながりなおすまで (hub_port_wait_reset)
            1..DONE if v & PORT_CCS == 0 && self.ss(port) => {
                *k += 1;
                Step::Wait(10)
            }
            1..DONE => {
                w32(sc, v & PORT_KEEP | PORT_RESET_DONE | PORT_CSC);
                *k = DONE;
                Step::Wait(RECOVERY_MS)
            }
            _ if v & PORT_PED != 0 => Step::Done((v >> 10) & 0xf),
            _ => Step::Fail,
        }
    }

    /// Linux の xhci_discover_or_reset_device (Reset Device: slot は番地のないところにもどり、端点は 0 のほか閉じる) と
    /// xhci_address_device
    fn readdress(&mut self, id: u32, k: &mut u8) -> Step<()> {
        let Some(d) = self.at(id) else { return Step::Fail };
        if *k == 0 {
            while let Some(urb) = self.xfers.iter().find(|x| x.slot == id).map(|x| x.id) {
                self.cancel(urb, -ESHUTDOWN);
            }
            // はじめからやりなおすときは、もう番地がなくてことわられる (それでよい)
            let r = self.command([0, 0, 0, TRB_RESET_DEVICE << 10 | id << 24]);
            let free = self.settled(&r);
            self.pending.retain(|e| !(typ(e) == EV_TRANSFER && e[3] >> 24 == id));
            let dev = &mut self.devs[d];
            for x in dev.intrs.drain(..).filter(|_| free) {
                x.ring.free();
                crate::kalloc::free(x.buf);
            }
            dev.spare.extend(dev.eps.drain(..).filter(|_| free));
            let in_pa = self.address_ctx(d);
            let at = self.cmd.push([lo(in_pa), hi(in_pa), 0, TRB_ADDRESS_DEVICE << 10 | id << 24]);
            self.slow = Some((at, None));
            barrier();
            w32(self.db, 0);
            *k = 1;
            return Step::Wait(1);
        }
        self.gather();
        if let Some((at, end)) = &mut self.slow
            && let Some(i) = self.pending.iter().position(|e| typ(e) == EV_COMMAND && ptr(e) == *at)
        {
            *end = self.pending.remove(i).map(|e| cc(&e));
        }
        match self.slow {
            Some((_, None)) => Step::Wait(1),
            Some((_, Some(CC_SUCCESS))) => Step::Done(()),
            _ => Step::Fail,
        }
    }

    /// USB 2 のポートだけ (USB 3 はポートごとに線が分かれているので、じゃまをしない)
    fn port_disable(&mut self, port: u32) {
        if self.ports(false).contains(&port) {
            let sc = self.portsc(port);
            w32(sc, r32(sc) & PORT_KEEP | PORT_PED);
        }
    }

    /// Enable Slot と Address Device
    fn add(&mut self, at: &At) -> Result<u32, &'static str> {
        let e = self.command_rest([0, 0, 0, TRB_ENABLE_SLOT << 10], true).map_err(|_| "Enable Slot failed")?;
        let slot = e[3] >> 24;
        // 0 の番地の表には、コントローラの使うページが入っている
        if slot == 0 {
            return Err("Enable Slot gave no slot");
        }
        let pages = (crate::kalloc::alloc(), crate::kalloc::alloc(), Ring::new());
        let (Some(out), Some(in_ctx), Some(ep0)) = pages else {
            for p in [pages.0, pages.1].into_iter().flatten() {
                crate::kalloc::free(p);
            }
            if let Some(r) = pages.2 {
                r.free();
            }
            let _ = self.command([0, 0, 0, TRB_DISABLE_SLOT << 10 | slot << 24]);
            return Err("no memory");
        };
        unsafe { write_volatile(self.dcbaa.add(slot as usize), v2p(out as usize) as u64) };
        self.devs.push(Dev { slot, ep0, out, in_ctx, at: at.clone(), hub: None, intrs: Vec::new(), eps: Vec::new(), spare: Vec::new() });
        let in_pa = self.address_ctx(self.devs.len() - 1);
        if self.command_rest([lo(in_pa), hi(in_pa), 0, TRB_ADDRESS_DEVICE << 10 | slot << 24], true).is_err() {
            self.remove(slot);
            return Err("Address Device failed");
        }
        Ok(slot)
    }

    fn set_mps0(&mut self, id: u32, mps: u32) -> Result<(), &'static str> {
        let d = self.at(id).ok_or("no device")?;
        let w = |p: *mut u32, k: usize, v: u32| unsafe { write_volatile(p.add(k), v) };
        self.clear_in(d);
        w(self.ctx(d, 0), 1, 0b10);
        w(self.ctx(d, 2), 1, 3 << 1 | 4 << 3 | mps << 16);
        barrier();
        let in_pa = v2p(self.devs[d].in_ctx as usize) as u64;
        self.command([lo(in_pa), hi(in_pa), 0, TRB_EVALUATE_CTX << 10 | id << 24]).map_err(|_| "Evaluate Context failed")?;
        Ok(())
    }

    /// slot をハブに (Linux の xhci_update_hub_device)
    fn set_hub(&mut self, id: u32, ports: u8, think: u32) {
        let Some(d) = self.at(id) else { return };
        self.devs[d].hub = Some((ports, think));
        self.clear_in(d);
        unsafe { write_volatile(self.ctx(d, 0).add(1), 1) };
        self.slot_ctx(d, self.last_dci(d));
        if self.configure(d).is_err() {
            println!("xhci: hub: Configure Endpoint failed");
        }
    }

    /// slot を返し (Disable Slot)、リングと context のページを放す
    fn remove(&mut self, id: u32) {
        if self.at(id).is_none() {
            return;
        }
        let r = self.command_rest([0, 0, 0, TRB_DISABLE_SLOT << 10 | id << 24], true);
        let free = self.settled(&r);
        if free {
            unsafe { write_volatile(self.dcbaa.add(id as usize), 0) };
        }
        // その slot の古いイベント (あとで同じ番号の slot が来ても取りちがえない)
        self.pending.retain(|e| !(typ(e) == EV_TRANSFER && e[3] >> 24 == id));
        // 出したままの転送は ESHUTDOWN で終わる (Linux の usb_hcd_flush_endpoint)
        while let Some(i) = self.xfers.iter().position(|x| x.slot == id) {
            self.finish(i, -ESHUTDOWN, 0);
        }
        let Some(d) = self.at(id) else { return };
        let dev = self.devs.remove(d);
        if !free {
            return;
        }
        for x in dev.intrs {
            x.ring.free();
            crate::kalloc::free(x.buf);
        }
        for x in dev.eps.into_iter().chain(dev.spare) {
            x.free();
        }
        dev.ep0.free();
        crate::kalloc::free(dev.in_ctx);
        crate::kalloc::free(dev.out);
    }

    fn control(&mut self, id: u32, s: [u8; 8]) -> Result<(), i64> {
        let d = self.at(id).filter(|_| !self.dead).ok_or(-ENODEV)?;
        let buf = v2p(self.buf as usize) as u64;
        let len = u16::from_le_bytes([s[6], s[7]]) as u32;
        let input = s[0] & 0x80 != 0;
        let trt = if len == 0 {
            0
        } else if input {
            3
        } else {
            2
        };
        let ring = &mut self.devs[d].ep0;
        let w = |k: usize| u32::from_le_bytes([s[k], s[k + 1], s[k + 2], s[k + 3]]);
        let s = ring.push([w(0), w(4), 8, TRB_SETUP << 10 | TRB_IDT | trt << 16]);
        let dt = if len > 0 { ring.push([lo(buf), hi(buf), len, TRB_DATA << 10 | if input { DIR_IN } else { 0 }]) } else { s };
        let st = ring.push([0, 0, 0, TRB_STATUS << 10 | TRB_IOC | if len == 0 || !input { DIR_IN } else { 0 }]);
        let (after, trbs) = (ring.next(), [s, dt, st]);
        barrier();
        w32(self.db + 4 * id as usize, 1);
        loop {
            // この TD のイベントだけ (usbfs の転送が同じ端点 0 にあっても)
            let mine = |e: &[u32; 4]| typ(e) == EV_TRANSFER && e[3] >> 24 == id && trbs.contains(&ptr(e));
            let Some(e) = self.wait_event(1000, true, mine) else {
                // 答えない装置: 止めて、この TD を外す (Linux の usb_kill_urb。あとから buf に書かれて、次の転送の中身とまざらないように)
                let _ = self.command([0, 0, 0, TRB_STOP_EP << 10 | 1 << 16 | id << 24]);
                self.pending.retain(|e| !mine(e));
                self.drop_td(id, 1, 0, &trbs, after);
                w32(self.db + 4 * id as usize, 1);
                return Err(-ETIMEDOUT);
            };
            match cc(&e) {
                CC_SUCCESS | CC_SHORT if ptr(&e) == st => return Ok(()),
                CC_SUCCESS | CC_SHORT | CC_STOPPED | CC_STOPPED_INVALID | CC_STOPPED_SHORT => continue,
                c => {
                    // 止まった端点 0 をもどす (SET_IDLE を STALL するマウスなど)
                    self.unhalt(id, 1, 0, after);
                    w32(self.db + 4 * id as usize, 1);
                    return Err(errno(c));
                }
            }
        }
    }

    fn buf(&self) -> *mut u8 {
        self.buf
    }

    fn open_intr(&mut self, id: u32, ep: u8, mps: u32, interval: u8, len: usize) -> Result<(), &'static str> {
        let d = self.at(id).ok_or("no device")?;
        let dci = dci_of(ep);
        let ring = Ring::new().ok_or("no memory")?;
        let Some(buf) = crate::kalloc::alloc() else {
            ring.free();
            return Err("no memory");
        };
        let w = |p: *mut u32, k: usize, v: u32| unsafe { write_volatile(p.add(k), v) };
        self.clear_in(d);
        w(self.ctx(d, 0), 1, 1 | 1 << dci);
        self.slot_ctx(d, self.last_dci(d).max(dci));
        let e = self.ctx(d, 1 + dci as usize);
        w(e, 0, ep_interval(self.devs[d].at.speed, interval) << 16);
        w(e, 1, 3 << 1 | 7 << 3 | mps << 16);
        w(e, 2, lo(ring.pa()) | 1);
        w(e, 3, hi(ring.pa()));
        w(e, 4, mps | mps << 16);
        let r = self.configure(d);
        if r.is_err() {
            if self.settled(&r) {
                ring.free();
                crate::kalloc::free(buf);
            }
            return Err("Configure Endpoint failed");
        }
        self.devs[d].intrs.push(Intr { dci, ring, buf, len: crate::usb::intr_len(mps, len), soft: 0 });
        Ok(())
    }

    fn give(&mut self, id: u32, ep: u8) {
        if self.dead {
            return;
        }
        let (dci, db) = (dci_of(ep), self.db + 4 * id as usize);
        let Some(d) = self.at(id) else { return };
        let Some(x) = self.devs[d].intrs.iter_mut().find(|x| x.dci == dci) else { return };
        let pa = v2p(x.buf as usize) as u64;
        x.ring.push([lo(pa), hi(pa), x.len as u32, TRB_NORMAL << 10 | TRB_IOC | TRB_ISP]);
        barrier();
        w32(db, dci);
    }

    fn retry(&self) -> bool {
        !self.dead
    }

    fn submit(&mut self, id: u32, u: &Urb, segs: &[Seg], cds: &[Vec<u8>]) -> Result<(), i64> {
        if self.dead {
            return Err(-ENODEV);
        }
        let d = self.at(id).ok_or(-ENODEV)?;
        let dci = if u.ep & 0xf == 0 { 1 } else { dci_of(u.ep) };
        if dci != 1 {
            self.open_ep(d, u.ep, u.desc, u.stream.1, cds)?;
        }
        let ((stream, _), db, csz) = (u.stream, self.db, self.csz);
        let busy: usize = self.xfers.iter().filter(|x| x.slot == id && x.dci == dci && x.stream == stream).map(|x| x.trbs.len()).sum();
        let dev = &mut self.devs[d];
        // 端点の最大のパケット (output の context から: TD Size を数える)
        let mps = (unsafe { read_volatile((dev.out.add(dci as usize * csz) as *const u32).add(1)) } >> 16).max(1) as usize;
        let (ctrl, input) = (u.setup.is_some(), u.input());
        let chunks = segs.len();
        let zero = u.zero && !ctrl && !input && u.len > 0 && u.len % mps == 0;
        let need = if ctrl { chunks + 2 } else { chunks.max(1) + zero as usize };
        let ring = if dci == 1 { &mut dev.ep0 } else { dev.eps.iter_mut().find(|e| e.dci == dci).and_then(|e| e.ring(stream)).ok_or(-EINVAL)? };
        // パケットの倍数でないところで切れるかたまりが、Link をまたぐと、うまく運べないコントローラがある (Linux の xhci_align_td は、そこを
        // 写す): またぐなら、次の segment から
        let mut at = 0;
        let odd = !ctrl && segs.iter().take(chunks.saturating_sub(1)).any(|s| {
            at += s.1;
            at % mps != 0
        });
        let pad = if odd && ring.enq + need > RING_TRBS - 1 { RING_TRBS - 1 - ring.enq } else { 0 };
        if busy + pad + need + 1 > ring.size() {
            return Err(-ENOMEM);
        }
        if pad > 0 {
            ring.skip();
        }
        let mut trbs = Vec::new();
        if let Some(s) = u.setup {
            let trt = if u.len == 0 {
                0
            } else if input {
                3
            } else {
                2
            };
            let w = |k: usize| u32::from_le_bytes([s[k], s[k + 1], s[k + 2], s[k + 3]]);
            trbs.push((ring.push([w(0), w(4), 8, TRB_SETUP << 10 | TRB_IDT | trt << 16]), 0));
        }
        // 中身の TRB はかたまりごと (最後のほかは CH。IN は短く終われるように ISP。TD Size はのこりのパケット: Linux の
        // xhci_td_remainder)
        let (total, mut done) = (u.len.div_ceil(mps), 0);
        for (k, &(pa, n)) in segs.iter().enumerate() {
            done += n;
            let last = k + 1 == chunks && !zero;
            let td = if last { 0 } else { (total - done / mps).min(31) as u32 };
            let kind = if ctrl && k == 0 { TRB_DATA << 10 | if input { DIR_IN } else { 0 } } else { TRB_NORMAL << 10 };
            let end = if !last {
                TRB_CH
            } else if ctrl {
                0
            } else {
                TRB_IOC
            };
            trbs.push((ring.push([lo(pa), hi(pa), n as u32 | td << 17, kind | end | if input { TRB_ISP } else { 0 }]), n as u32));
        }
        if ctrl {
            trbs.push((ring.push([0, 0, 0, TRB_STATUS << 10 | TRB_IOC | if input { 0 } else { DIR_IN }]), 0));
        } else if chunks == 0 || zero {
            // 長さ 0 の転送か、終わりの長さ 0 のパケット
            trbs.push((ring.push([0, 0, 0, TRB_NORMAL << 10 | TRB_IOC | if input { TRB_ISP } else { 0 }]), 0));
        }
        let after = ring.next();
        self.xfers.push(Xfer { id: u.id, done: u.done, slot: id, dci, stream, trbs, after, ctrl, short: None, soft: 0 });
        barrier();
        w32(db + 4 * id as usize, dci | (stream as u32) << 16);
        Ok(())
    }

    /// Linux の xhci_urb_dequeue: Stop Endpoint、TD の TRB を No-Op に、止まったところがその TD の中なら Set TR Dequeue
    /// Pointer で次の TD へ。ドアベルでつづきを
    fn cancel(&mut self, urb: u64, status: i64) -> bool {
        let Some(x) = self.xfers.iter().find(|x| x.id == urb) else { return false };
        let (slot, dci, stream, trbs, after) = (x.slot, x.dci, x.stream, x.trbs.clone(), x.after);
        let r = self.command([0, 0, 0, TRB_STOP_EP << 10 | dci << 16 | slot << 24]);
        // 止められないなら、中身のページにまだ書くかもしれない: コントローラごと止める (Linux と同じ)
        if !self.settled(&r) {
            self.died();
        }
        // 止めるまでに来た、この TD のイベント (終わっていれば、そのとおりに)
        let (mut stopped, mut k) = (0, 0);
        while k < self.pending.len() {
            let e = self.pending[k];
            if typ(&e) != EV_TRANSFER || !trbs.iter().any(|t| t.0 == ptr(&e)) {
                k += 1;
                continue;
            }
            self.pending.remove(k);
            match cc(&e) {
                CC_STOPPED | CC_STOPPED_INVALID | CC_STOPPED_SHORT => stopped = self.xfers.iter().find(|x| x.id == urb).map_or(0, |x| x.stopped(&e)),
                _ => {
                    self.xfer_event(&e);
                }
            }
        }
        if self.xfers.iter().any(|x| x.id == urb) {
            let at: Vec<u64> = trbs.iter().map(|t| t.0).collect();
            self.drop_td(slot, dci, stream, &at, after);
        }
        if let Some(i) = self.xfers.iter().position(|x| x.id == urb) {
            self.finish(i, status, stopped);
        }
        if stream != 0 {
            self.resync(slot, dci);
        }
        self.bell(slot, dci);
        true
    }

    fn streams(&self) -> u16 {
        self.streams
    }

    fn queued(&self, id: u32, ep: u8) -> bool {
        self.xfers.iter().any(|x| x.slot == id && x.dci == dci_of(ep))
    }

    /// Configure Endpoint の drop
    fn close_eps(&mut self, id: u32, eps: &[u8]) {
        let Some(d) = self.at(id) else { return };
        let drop: Vec<u32> = eps.iter().map(|&ep| dci_of(ep)).filter(|&c| self.devs[d].eps.iter().any(|e| e.dci == c)).collect();
        if drop.is_empty() {
            return;
        }
        for &dci in &drop {
            self.flush(id, dci, -ESHUTDOWN);
        }
        let dev = &mut self.devs[d];
        let gone: Vec<Ep> = dev.eps.extract_if(.., |e| drop.contains(&e.dci)).collect();
        self.clear_in(d);
        let w = |p: *mut u32, k: usize, v: u32| unsafe { write_volatile(p.add(k), v) };
        w(self.ctx(d, 0), 0, drop.iter().fold(0, |m, c| m | 1 << c));
        w(self.ctx(d, 0), 1, 1);
        self.slot_ctx(d, self.last_dci(d));
        let r = self.configure(d);
        if self.settled(&r) {
            self.devs[d].spare.extend(gone);
        }
    }

    /// Linux の xhci_irq と handle_tx_event、handle_port_status
    fn service(&mut self, busy: bool, out: &mut Vec<Event>) {
        if self.dead {
            return;
        }
        if r32(self.op + USBSTS) & STS_HSE != 0 {
            return self.died();
        }
        w32(self.op + USBSTS, STS_EINT);
        w32(self.rt + IMAN, IMAN_IP | IMAN_IE);
        if busy {
            self.transfers();
            return;
        }
        let mut any = false;
        loop {
            let e = match self.pending.pop_front() {
                Some(e) => e,
                None => match self.ev.pop() {
                    Some(e) => {
                        any = true;
                        e
                    }
                    None => break,
                },
            };
            if typ(&e) == EV_PORT_STATUS {
                // ないポートの知らせはすてる (Linux の handle_port_status)
                match e[0] >> 24 {
                    port if (1..=self.ports).contains(&port) => out.push(Event::Port(port)),
                    port => println!("xhci: port change event with invalid port {}", port),
                }
                continue;
            }
            if let Some((at, end)) = &mut self.slow
                && typ(&e) == EV_COMMAND
                && ptr(&e) == *at
            {
                *end = Some(cc(&e));
            }
            if typ(&e) != EV_TRANSFER || self.xfer_event(&e) {
                continue;
            }
            let (slot, dci) = (e[3] >> 24, (e[3] >> 16) & 0x1f);
            let find = |hc: &Hc| hc.at(slot).and_then(|d| Some((d, hc.devs[d].intrs.iter().position(|x| x.dci == dci)?)));
            let Some((d, k)) = find(self) else { continue };
            let x = &mut self.devs[d].intrs[k];
            let (data, soft, after) = (x.buf, x.soft, x.ring.next());
            let len = match cc(&e) {
                CC_SUCCESS | CC_SHORT => {
                    x.soft = 0;
                    Ok(x.len.saturating_sub((e[2] & 0xff_ffff) as usize))
                }
                CC_STOPPED | CC_STOPPED_INVALID | CC_STOPPED_SHORT => continue,
                c if self.is_soft(slot, c, soft) => {
                    self.devs[d].intrs[k].soft += 1;
                    self.soft_retry(slot, dci);
                    continue;
                }
                c => {
                    self.devs[d].intrs[k].soft = 0;
                    self.unhalt(slot, dci, 0, after);
                    Err(errno(c))
                }
            };
            out.push(Event::Intr { id: slot, ep: (dci / 2) as u8 | 0x80, data, len });
        }
        if any {
            self.ack();
        }
    }

    /// Linux の xhci_usb2_hub_descriptor と xhci_usb3_hub_descriptor (rh_call_control は struct usb_hub_descriptor の 15
    /// バイトを返す)
    fn hub_desc(&self, ports: &[u32], ss: bool) -> Vec<u8> {
        let n = ports.len();
        // 電源はポートごとか、いつも入っているか。過電流はポートごと
        let ch: u16 = if self.ppc { 1 } else { 2 } | 8;
        let removable = |i: usize| r32(self.portsc(ports[i])) & PORT_DR != 0;
        let mut v = alloc::vec![0u8; 15];
        v[1..5].copy_from_slice(&[if ss { 0x2a } else { 0x29 }, n as u8, ch as u8, (ch >> 8) as u8]);
        if ss {
            // bHubHdrDecLat と wHubDelay は 0、DeviceRemovable は 16 ビット (ビット 0 はつかわない)
            let r = (0..n).filter(|&i| removable(i)).fold(0u16, |r, i| r | 1 << (i + 1));
            v[0] = 12;
            v[5] = 50;
            v[10..12].copy_from_slice(&r.to_le_bytes());
        } else {
            // DeviceRemovable と PortPwrCtrlMask は 4 バイトずつ 0xff で、ポートのあるバイトだけ DeviceRemovable を入れる
            v[0] = 7 + 2 * (1 + n / 8) as u8;
            v[5] = 10;
            v[7..].fill(0xff);
            for b in 0..(n + 1 + 7) / 8 {
                v[7 + b] = (0..n).filter(|&i| (i + 1) / 8 == b && removable(i)).fold(0, |r, i| r | 1 << ((i + 1) % 8));
            }
        }
        v
    }

    /// Linux の xhci_get_port_status
    fn port_status(&self, port: u32, ss: bool) -> u32 {
        let sc = r32(self.portsc(port));
        let pls = sc & PORT_PLS;
        // 変わった印: CSC、PEC、OCC、PRC
        let mut s = [(17, 0), (18, 1), (20, 3), (21, 4)].iter().filter(|&&(b, _)| sc & 1 << b != 0).fold(0, |s, &(_, c)| s | 1 << (16 + c));
        if sc & PORT_CCS != 0 {
            // つながっている。速さ (low 2、high 3。full とスーパーは 0)
            s |= 1 | match (sc >> 10) & 0xf {
                2 => 0x200,
                3 => 0x400,
                _ => 0,
            };
        }
        // 使える、過電流、リセットしている
        s |= [(1, 2), (3, 8), (4, 0x10)].iter().filter(|&&(b, _)| sc & 1 << b != 0).fold(0, |s, &(_, v)| s | v);
        if !ss {
            // USB 2: 電源 (つながりの状態は電源があるときだけ: U3 は suspend、U2 は L1)
            if sc & PORT_PP != 0 {
                s |= 0x100;
                s |= match pls >> 5 {
                    3 => 4,
                    2 => 0x20,
                    _ => 0,
                };
            }
            return s;
        }
        // USB 3: PLC (resume のあいだは知らせない)、WRC、CEC と電源
        s |= [(22, 0x40), (19, 0x20), (23, 0x80)].iter().filter(|&&(b, c)| sc & 1 << b != 0 && (c != 0x40 || pls != 15 << 5)).fold(0, |s, &(_, c)| s | c << 16);
        if sc & PORT_PP != 0 {
            s |= 0x200;
        }
        // つながりの状態 (CAS なら Compliance Mode としてつながっていると見せ、resume は U3 と見せる)
        s | if sc & PORT_CAS != 0 {
            1 | if pls != 10 << 5 && pls != 6 << 5 { 10 << 5 } else { pls }
        } else if pls == 15 << 5 {
            3 << 5
        } else {
            pls
        }
    }
}

/// 端点の番地から Device Context Index
fn dci_of(ep: u8) -> u32 {
    (ep & 0xf) as u32 * 2 + (ep >> 7) as u32
}

/// 完了の番号から errno (Linux の finish_td と process_bulk_intr_td)
fn errno(c: u32) -> i64 {
    match c {
        CC_STALL => -EPIPE,
        CC_BABBLE => -EOVERFLOW,
        _ => -EPROTO,
    }
}

/// PCI の装置 i (BAR 0 は base) の xHCI を起こす
pub fn probe(i: usize, base: usize) -> Option<Box<dyn Hcd>> {
    // MSI-X があれば 0 番の口を割り込みの口 (interrupter) 0 に (Linux の xhci_try_enable_msi)。なければ MSI、INTx
    let irq = crate::pci::msix(i, 1).map(|v| v[0]).or_else(|| crate::pci::msi(i)).or_else(|| crate::pci::intx(i));
    let mut hc = start(base, irq)?;
    let p = &crate::pci::devs()[i];
    if BROKEN_STREAMS.contains(&(p.vendor, p.device)) {
        hc.streams = 0;
    }
    hc.forgets = p.subvendor == 0x1af4;
    Some(Box::new(hc))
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
            // BIOS が持っているときだけ、OS のものにする印を立てて待つ (Linux 7.4: いつも立てると、電源を切ったのに
            // 起きなおす機械があった)
            if v & (1 << 16) != 0 {
                w32(base + x, v | 1 << 24);
                if !sleep_until(1000, || r32(base + x) & (1 << 16) == 0) {
                    // 返してくれない: Linux と同じく取りあげる
                    w32(base + x, r32(base + x) & !(1 << 16));
                }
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
    if !sleep_until(100, || r32(op + USBSTS) & STS_HCH != 0) {
        println!("xhci: did not halt");
        return None;
    }
    w32(op + USBCMD, CMD_HCRST);
    if !sleep_until(1000, || r32(op + USBCMD) & CMD_HCRST == 0 && r32(op + USBSTS) & STS_CNR == 0) {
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
    w64(op + CRCR, cmd.pa() | 1);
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
    if !sleep_until(100, || r32(op + USBSTS) & STS_HCH == 0) {
        println!("xhci: did not start");
        return None;
    }
    let buf = crate::kalloc::alloc()?;
    println!("xhci: version {:x}, {} ports, {} slots", r32(base) >> 16, (hcs1 >> 24) & 0xff, slots);
    let (ports, ltc, ppc) = ((hcs1 >> 24) & 0xff, hcc & HCC_LTC != 0, hcc & HCC_PPC != 0);
    let csz = if hcc & (1 << 2) != 0 { 64 } else { 32 };
    // MaxPSASize: stream の表の大きさは 2 の (これ + 1) 乗まで。0 番は使わない。1 ページに入るだけ (表の 1 つは 16 バイト)
    let streams = if (hcc >> 12) & 0xf == 0 { 0 } else { ((1u32 << (((hcc >> 12) & 0xf) + 1)) - 1).min(63) as u16 };
    Some(Hc { op, rt, db, csz, cmd, ev, dcbaa, buf, irq, devs: Vec::new(), ports, protos, ltc, ppc, streams, forgets: false, pending: VecDeque::new(), xfers: Vec::new(), slow: None, cmds: Vec::new(), dead: false })
}

/// 割り込みの端点の間隔 (Linux の xhci_get_endpoint_interval: HS と SS は 2^(bInterval-1) マイクロフレーム、FS と LS
/// はフレーム)
fn ep_interval(speed: u32, interval: u8) -> u32 {
    if speed >= 3 { (interval as u32).clamp(1, 16) - 1 } else { (32 - (8 * interval as u32).leading_zeros()).saturating_sub(1).clamp(3, 10) }
}

/// SuperSpeed の端点 ep の bMaxBurst (端点の descriptor のすぐあとの companion (0x30): Linux の usb_parse_ss_endpoint_companion)
fn max_burst(cds: &[Vec<u8>], ep: u8) -> u32 {
    let Some(cd) = cds.first() else { return 0 };
    let (mut o, mut mine) = (0, false);
    while o + 2 <= cd.len() && cd[o] >= 2 && o + cd[o] as usize <= cd.len() {
        let b = &cd[o..o + cd[o] as usize];
        match b[1] {
            5 if b.len() >= 7 => mine = b[2] == ep,
            0x30 if b.len() >= 6 && mine => return (b[2] as u32).min(15),
            _ => {}
        }
        o += b.len();
    }
    0
}
