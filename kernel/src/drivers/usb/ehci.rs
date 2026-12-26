// EHCI (USB 2.0 のホストコントローラ。Linux の drivers/usb/host/ehci-*.c): PCI の class 0c:03:20 の装置。xHCI より前の機械の
// USB はみなここ (QEMU は -device usb-ehci か ich9-usb-ehci1)。装置を数える、ハブ、抜き差し、HID は usb.rs (ここは、その
// trait Hcd の EHCI のもの)
//
//   起こす     ファームウェアから預かり (PCI の設定空間の USBLEGSUP)、止めて HCRESET、フレームの表 (1024) と async の輪の頭を
//              置いて走らせ、CONFIGFLAG でポートをみな EHCI に向ける
//   ポート     リセットして使えるようになるのは HS の装置だけ。FS と LS の装置は companion (UHCI、OHCI) に渡す (そのドライバは
//              ないので使えない。HS のハブの下なら使える)
//   番地       装置の番地はソフトウェアが決める (SET_ADDRESS)。それが usb.rs に返す番号
//   端点       1 つに QH 1 つ。転送 (Td) は qTD の列で、列のおしまいにはいつも空の qTD がある (Linux の dummy): 次の転送は
//              それを頭にして足すので、動いている QH にそのまま続けられる。1 つの qTD は 5 ページまで。IN が短く終われば、
//              alternate next で (制御なら Status、ほかは次の転送の頭へ) とぶ
//   制御と bulk  async の輪 (頭は H のついた空の QH)。転送のないあいだは輪を止める (コントローラがメモリを読みつづけない)。QH を
//              さわるとき (とりやめ、しくじり、番地の変更) は、輪から外して doorbell (IAAD) の返事を待ってから
//   割り込みの端点  フレームの表から、間隔の長い順につなぐ (同じフレームの続きは、どの表からも同じになる)。間隔は 2 のべきの
//              フレームに。HS は 1 フレームに何度も (S-mask)、FS と LS は split (start を S-mask、complete を C-mask の
//              マイクロフレームに: TT)
//   split      HS のハブの下の FS と LS の装置は、QH にハブの番地とポートを書けば、コントローラがハブの TT と split で話す。
//              制御と bulk の split がしくじるか、とりやめたら、ハブに CLEAR_TT_BUFFER (Linux の ehci_clear_tt_buffer)
//   終わり     qTD の token の Active が消えたかを見る (service: 割り込み、タイマ、待っている人)。XactErr は 32 回まで続きから
//              やりなおす (Linux の QH_XACTERR_MAX)
//   メモリ     番地は 32 ビット。QH、qTD、フレームの表は 4 GiB より下のページから、中身がその上にあるページは、下のページに
//              写して (Linux も EHCI は 32 ビットの DMA だけで、swiotlb が写す)
//
// まだ: isochronous (iTD、siTD)、フレームをまたぐ split (FSTN)、multi-TT、/sys の companion と uframe_periodic_max、
// 帯域は 1 つのマイクロフレームの 100 µs までかだけを見る
use crate::memlayout::{p2v, v2p};
use crate::mmio::{r32, w32};
use crate::usb::{
    PortNow, RECOVERY_MS, Step,
    At, EBUSY, EINVAL, EIO, ENODEV, ENOMEM, EOPNOTSUPP, EOVERFLOW, EPIPE, EPROTO, ESHUTDOWN, ETIMEDOUT, Event, Hcd, RootHub, SPEED_HIGH, SPEED_LOW, Seg, Urb, delay_ms, ep0_guess, sleep_until, wait_until,
};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

const PAGE: usize = crate::memlayout::PGSIZE;
const ENOSPC: i64 = 28;

// capability のレジスタ
const HCSPARAMS: usize = 0x04;
const HCCPARAMS: usize = 0x08;
/// HCSPARAMS の PPC (ポートの電源を切れる)
const HCS_PPC: u32 = 1 << 4;
// operational
const USBCMD: usize = 0x00;
const USBSTS: usize = 0x04;
const USBINTR: usize = 0x08;
const FRINDEX: usize = 0x0c;
const CTRLDSSEGMENT: usize = 0x10;
const PERIODICLISTBASE: usize = 0x14;
const ASYNCLISTADDR: usize = 0x18;
const CONFIGFLAG: usize = 0x40;
const PORTSC: usize = 0x44;
const CMD_RS: u32 = 1 << 0;
const CMD_HCRESET: u32 = 1 << 1;
const CMD_PSE: u32 = 1 << 4;
const CMD_ASE: u32 = 1 << 5;
const CMD_IAAD: u32 = 1 << 6;
/// 割り込みは 1 マイクロフレームに 1 度まで (Linux の log2_irq_thresh の既定)
const CMD_ITC: u32 = 1 << 16;
const STS_INT: u32 = 1 << 0;
const STS_ERR: u32 = 1 << 1;
const STS_PCD: u32 = 1 << 2;
const STS_FATAL: u32 = 1 << 4;
const STS_IAA: u32 = 1 << 5;
const STS_HALT: u32 = 1 << 12;
const STS_PSS: u32 = 1 << 14;
const STS_ASS: u32 = 1 << 15;
const INTR: u32 = STS_INT | STS_ERR | STS_PCD | STS_FATAL;
// PORTSC
const PORT_CCS: u32 = 1 << 0;
const PORT_CSC: u32 = 1 << 1;
const PORT_PE: u32 = 1 << 2;
const PORT_PEC: u32 = 1 << 3;
const PORT_OCA: u32 = 1 << 4;
const PORT_OCC: u32 = 1 << 5;
const PORT_FPR: u32 = 1 << 6;
const PORT_SUSP: u32 = 1 << 7;
const PORT_PR: u32 = 1 << 8;
/// Line Status: K なら LS の装置
const PORT_LINE: u32 = 3 << 10;
const PORT_K: u32 = 1 << 10;
const PORT_PP: u32 = 1 << 12;
const PORT_OWNER: u32 = 1 << 13;
/// 書いて消す変化の印
const PORT_RWC: u32 = PORT_CSC | PORT_PEC | PORT_OCC;

/// つなぎの終わり (T) と、QH へのつなぎ (Typ)
const T: u32 = 1;
const TYP_QH: u32 = 1 << 1;

// qTD の語 (3 から 7 は中身のページ、8 から 12 はその上の 32 ビット)
const QTD_NEXT: usize = 0;
const QTD_ALT: usize = 1;
const QTD_TOKEN: usize = 2;
const QTD_BUF: usize = 3;
/// qTD の 64 バイトのうち、コントローラの使わないところ: 制御転送の setup を置く
const QTD_SETUP: usize = 13;
const QTD_SIZE: usize = 64;
// QH の語 (4 からは overlay: いまの qTD の写し)
const QH_LINK: usize = 0;
const QH_INFO1: usize = 1;
const QH_INFO2: usize = 2;
const QH_CURRENT: usize = 3;
const QH_NEXT: usize = 4;
const QH_ALT: usize = 5;
const QH_TOKEN: usize = 6;
const QH_SIZE: usize = 128;
/// QH の INFO1: data toggle は qTD から (制御)、輪の頭、FS と LS の制御の端点
const QH_DTC: u32 = 1 << 14;
const QH_HEAD: u32 = 1 << 15;
const QH_CTRL: u32 = 1 << 27;
/// INFO1 の RL: HS の制御と bulk は、NAK が 4 回つづいたら、輪がひとまわり空になるまで休む (Linux の EHCI_TUNE_RL_HS。FS と LS は
/// 0 で数えない)。数は QH_ALT の 1〜4 ビットめ
const QH_RL: u32 = 4 << 28;

// token
const TOK_PING: u32 = 1 << 0;
const TOK_MMF: u32 = 1 << 2;
const TOK_XACT: u32 = 1 << 3;
const TOK_BABBLE: u32 = 1 << 4;
const TOK_HALT: u32 = 1 << 6;
const TOK_ACTIVE: u32 = 1 << 7;
const PID_OUT: u32 = 0;
const PID_IN: u32 = 1;
const PID_SETUP: u32 = 2;
const TOK_CERR: u32 = 3 << 10;
const TOK_IOC: u32 = 1 << 15;
const TOK_TOGGLE: u32 = 1 << 31;

/// 1 つの qTD に入るページの数
const QTD_PAGES: usize = 5;
/// フレームの表の数 (USBCMD の Frame List Size の既定)
const FRAMES: u32 = 1024;
/// XactErr をやりなおす回数 (Linux の QH_XACTERR_MAX)
const XACTS: u32 = 32;
/// 1 つのマイクロフレームに使ってよい µs (Linux の uframe_periodic_max)
const UFRAME_US: u32 = 100;
/// usb.rs の制御転送の時間切れと、転送のない async の輪を止めるまで (tick)
const CTRL_MS: u64 = 1000;
const ASYNC_IDLE: u64 = 2;
/// 写すためにとっておくページ (usbstor の 1 回の 120 KiB が、メモリの足りないときも 2 つ通るだけ)
const BOUNCE: usize = 64;

/// コントローラが読み書きする語の列 (QH か qTD)
#[derive(Clone, Copy)]
struct Blk {
    va: *mut u32,
    pa: u32,
}

impl Blk {
    fn r(self, k: usize) -> u32 {
        unsafe { read_volatile(self.va.add(k)) }
    }

    fn w(self, k: usize, v: u32) {
        unsafe { write_volatile(self.va.add(k), v) }
    }

    /// 空の qTD に (列のおしまい)
    fn empty(self) {
        self.w(QTD_NEXT, T);
        self.w(QTD_ALT, T);
        self.w(QTD_TOKEN, TOK_HALT);
    }
}

/// 転送が終わったら
enum Done {
    /// usbfs と usbstor の Urb
    Urb(u64, fn(u64, i32, usize)),
    /// open_intr の端点に届いた
    Intr,
    /// control が待っている
    Sync,
    /// readdress の SET_ADDRESS
    Address,
    /// 装置 (番地) の端点のための CLEAR_TT_BUFFER
    Tt(u32, u8),
}

/// 写したページ: もとの物理番地、下のページとその中の位置、長さ
struct Bounce {
    pa: u64,
    low: *mut u8,
    off: usize,
    len: usize,
}

/// 転送ひとつ (Linux の urb と、その qtd_list)
struct Td {
    done: Done,
    /// qTD と運ぶ長さ
    qtds: Vec<(Blk, u32)>,
    ctrl: bool,
    input: bool,
    bounce: Vec<Bounce>,
}

/// 割り込みの端点が来るところ: period フレームごとの phase 番目のフレームの、smask と cmask のマイクロフレーム
#[derive(Clone, Copy)]
struct Slot {
    period: u32,
    phase: u32,
    smask: u32,
    cmask: u32,
    /// 1 つのマイクロフレームに使う µs
    us: u32,
}

/// 端点 (Linux の struct ehci_qh)
struct Qh {
    hw: Blk,
    /// 端点の番地 (0 は制御)
    ep: u8,
    mps: u32,
    /// 割り込みの端点なら
    slot: Option<Slot>,
    /// 輪かフレームの表につないであるか
    linked: bool,
    /// 列のおしまいの空の qTD
    tail: Blk,
    tds: VecDeque<Td>,
    /// open_intr の受けるところ (1 ページ)
    buf: Option<*mut u8>,
    /// その長さ (usb::intr_len)
    blen: usize,
    xacts: u32,
    /// ハブの TT を片づけてもらっている (CLEAR_TT_BUFFER の数。終わるまで輪にもどさない: Linux の clearing_tt)
    clearing: u32,
}

impl Qh {
    /// 頭の転送が終わっていれば、その状態と運んだ長さ
    fn front(&mut self) -> Option<(i64, usize)> {
        let td = self.tds.front()?;
        let last = td.qtds.len() - 1;
        let (mut k, mut got) = (0, 0);
        loop {
            let (t, len) = td.qtds[k];
            let tok = t.r(QTD_TOKEN);
            if tok & TOK_ACTIVE != 0 {
                return None;
            }
            // Active を見てから中身を読む
            crate::arch::dma_rmb();
            let (pid, left) = (tok >> 8 & 3, (tok >> 16 & 0x7fff).min(len));
            if tok & TOK_HALT != 0 {
                // 続きからやりなおす: 止まった QH の overlay はこの qTD の写しなので、token だけもどせばよい (Linux の
                // qh_completions の retry_xacterr)
                if tok & TOK_XACT != 0 && tok & TOK_CERR == 0 && self.xacts < XACTS {
                    self.xacts += 1;
                    let tok = tok & !0xff | TOK_ACTIVE | TOK_CERR;
                    t.w(QTD_TOKEN, tok);
                    crate::arch::wmb();
                    self.hw.w(QH_TOKEN, tok);
                    return None;
                }
                return Some((errno(tok), got + if pid == PID_SETUP { 0 } else { (len - left) as usize }));
            }
            self.xacts = 0;
            if pid != PID_SETUP {
                got += (len - left) as usize;
            }
            // 短く終わった IN: 制御なら Status へ、ほかは終わり
            let short = left > 0 && pid == PID_IN;
            if k == last || short && !td.ctrl {
                return Some((0, got));
            }
            k = if short { last } else { k + 1 };
        }
    }

    /// 番地 pa の qTD (出した転送の中の)
    fn find(&self, pa: u32) -> Option<Blk> {
        self.tds.iter().flat_map(|t| &t.qtds).map(|x| x.0).find(|t| t.pa == pa)
    }

    /// 列を変えたあと、overlay を合わせる (コントローラが QH を見ていないときに。Linux の qh_refresh と qh_update): 途中の
    /// qTD と、のこっている次はそのまま。止まっていたり、次がもうないものなら、列の頭から。data toggle はのこす
    fn refresh(&self) {
        let (hw, tok) = (self.hw, self.hw.r(QH_TOKEN));
        let (next, alt) = (hw.r(QH_NEXT), hw.r(QH_ALT));
        if tok & TOK_ACTIVE != 0 {
            if let Some(t) = self.find(hw.r(QH_CURRENT) & !0x1f) {
                hw.w(QH_NEXT, t.r(QTD_NEXT));
                hw.w(QH_ALT, t.r(QTD_ALT));
                return;
            }
        } else if tok & TOK_HALT == 0 {
            let to = if tok >> 16 & 0x7fff != 0 && alt & T == 0 { alt } else { next } & !0x1f;
            if to == self.tail.pa || self.find(to).is_some() {
                return;
            }
        }
        hw.w(QH_NEXT, self.tds.front().map_or(self.tail, |t| t.qtds[0].0).pa);
        hw.w(QH_ALT, T);
        hw.w(QH_TOKEN, tok & (TOK_TOGGLE | TOK_PING));
    }
}

struct Dev {
    addr: u32,
    at: At,
    /// はじめは端点 0
    eps: Vec<Qh>,
}

struct Hc {
    op: usize,
    irq: Option<u32>,
    nports: u32,
    ppc: bool,
    /// companion があるか (FS と LS の装置のポートを渡せる)
    companion: bool,
    /// USBCMD に書いたもの
    cmd: u32,
    devs: Vec<Dev>,
    /// 次に使う番地
    next: u32,
    /// 制御転送の中身 (1 ページ)
    buf: *mut u8,
    /// フレームの表
    frames: *mut u32,
    /// async の輪 (はじめは頭)
    ring: Vec<Blk>,
    qtds: Vec<Blk>,
    qhs: Vec<Blk>,
    bounce: Vec<*mut u8>,
    /// usb.rs に渡す知らせ
    events: Vec<Event>,
    /// control が待っているものの終わり
    sync: Option<(i64, usize)>,
    /// readdress の SET_ADDRESS の終わり (状態)
    addressed: Option<i64>,
    /// さいごに制御か bulk の転送があったとき (tick)
    used: u64,
    /// コントローラが止まった (HC died)
    dead: bool,
}

/// PCI の装置 i (BAR 0 は base) の EHCI を起こす
pub fn probe(i: usize, base: usize) -> Option<Box<dyn Hcd>> {
    // EHCI の割り込みは INTx (Linux の usb_hcd_pci_probe: USB 3 より前の HCD は MSI を使わない)
    Some(Box::new(Hc::start(i, base)?))
}

/// ファームウェアから預かる (Linux の pci-quirks.c の ehci_bios_handoff)
fn handoff(i: usize, hcc: u32) {
    let d = &crate::pci::devs()[i];
    let mut x = (hcc >> 8 & 0xff) as usize;
    for _ in 0..48 {
        if x < 0x40 {
            break;
        }
        let v = d.config_in(x, 4);
        if v & 0xff == 1 {
            d.config_out(x + 3, 1, 1);
            if !sleep_until(1000, || d.config_in(x, 4) & 1 << 16 == 0) {
                // 返してくれない: Linux と同じく取りあげる
                println!("ehci: the firmware did not let go");
                d.config_out(x + 2, 1, 0);
            }
            // SMI を止める
            d.config_out(x + 4, 4, 0);
        }
        x = (v >> 8 & 0xff) as usize;
    }
}

impl Hc {
    /// 起こす (Linux の ehci_pci_setup、ehci_init と ehci_run)
    fn start(i: usize, base: usize) -> Option<Hc> {
        let cap = r32(base);
        let op = base + (cap & 0xff) as usize;
        let (hcs, hcc) = (r32(base + HCSPARAMS), r32(base + HCCPARAMS));
        handoff(i, hcc);
        w32(op + USBINTR, 0);
        w32(op + USBCMD, r32(op + USBCMD) & !(CMD_RS | CMD_PSE | CMD_ASE | CMD_IAAD));
        if !sleep_until(100, || r32(op + USBSTS) & STS_HALT != 0) {
            println!("ehci: did not halt");
            return None;
        }
        w32(op + USBCMD, CMD_HCRESET);
        if !sleep_until(250, || r32(op + USBCMD) & CMD_HCRESET == 0) {
            println!("ehci: reset did not finish");
            return None;
        }
        let low = crate::kalloc::alloc_low;
        let (buf, frames) = (low()?, low()? as *mut u32);
        for k in 0..FRAMES as usize {
            unsafe { write_volatile(frames.add(k), T) };
        }
        let mut hc = Hc {
            op,
            irq: crate::pci::intx(i),
            nports: (hcs & 0xf).max(1),
            ppc: hcs & HCS_PPC != 0,
            companion: hcs >> 12 & 0xf != 0,
            cmd: CMD_RS | CMD_ITC,
            devs: Vec::new(),
            next: 1,
            buf,
            frames,
            ring: Vec::new(),
            qtds: Vec::new(),
            qhs: Vec::new(),
            bounce: (0..BOUNCE).map_while(|_| low()).collect(),
            events: Vec::new(),
            sync: None,
            addressed: None,
            used: 0,
            dead: false,
        };
        // async の輪の頭: 止まったままの空の QH
        let head = hc.take_qh()?;
        head.w(QH_LINK, head.pa | TYP_QH);
        head.w(QH_INFO1, QH_HEAD | 2 << 12);
        head.w(QH_INFO2, 1 << 30);
        head.w(QH_NEXT, T);
        head.w(QH_ALT, T);
        head.w(QH_TOKEN, TOK_HALT);
        hc.ring.push(head);
        crate::arch::wmb();
        if hcc & 1 != 0 {
            w32(op + CTRLDSSEGMENT, 0);
        }
        w32(op + PERIODICLISTBASE, v2p(frames as usize) as u32);
        w32(op + ASYNCLISTADDR, head.pa);
        w32(op + USBCMD, hc.cmd);
        if !sleep_until(100, || r32(op + USBSTS) & STS_HALT == 0) {
            println!("ehci: did not start");
            return None;
        }
        // ポートをみな companion からこちらへ
        w32(op + CONFIGFLAG, 1);
        r32(op + CONFIGFLAG);
        delay_ms(5);
        if hc.ppc {
            for p in 1..=hc.nports {
                let v = r32(hc.portsc(p));
                w32(hc.portsc(p), v & !PORT_RWC | PORT_PP);
            }
        }
        // 電源と、つながりが落ちつくまで (Linux の hub_power_on と hub_port_debounce: どちらも 100 ms)
        delay_ms(if (1..=hc.nports).any(|p| r32(hc.portsc(p)) & PORT_CCS != 0) { 100 } else { 200 });
        println!("ehci: version {:x}.{:02x}, {} ports", cap >> 24, cap >> 16 & 0xff, hc.nports);
        Some(hc)
    }

    fn portsc(&self, port: u32) -> usize {
        self.op + PORTSC + 4 * (port as usize - 1)
    }

    fn at(&self, id: u32) -> Option<usize> {
        self.devs.iter().position(|d| d.addr == id)
    }

    fn status(&self) -> u32 {
        r32(self.op + USBSTS)
    }

    // ---- QH、qTD と、写すためのページ ----

    /// 4 GiB より下のページを size ずつに切って list へ
    fn carve(list: &mut Vec<Blk>, size: usize) -> Option<()> {
        let p = crate::kalloc::alloc_low()?;
        let pa = v2p(p as usize) as u32;
        list.extend((0..PAGE / size).rev().map(|k| Blk { va: unsafe { p.add(k * size) } as *mut u32, pa: pa + (k * size) as u32 }));
        Some(())
    }

    fn take_qh(&mut self) -> Option<Blk> {
        if self.qhs.is_empty() {
            Self::carve(&mut self.qhs, QH_SIZE)?;
        }
        let q = self.qhs.pop()?;
        unsafe { core::ptr::write_bytes(q.va as *mut u8, 0, QH_SIZE) };
        Some(q)
    }

    /// 空の qTD を n 個
    fn take_qtds(&mut self, n: usize) -> Option<Vec<Blk>> {
        while self.qtds.len() < n {
            Self::carve(&mut self.qtds, QTD_SIZE)?;
        }
        let v = self.qtds.split_off(self.qtds.len() - n);
        for t in &v {
            t.empty();
        }
        Some(v)
    }

    /// 中身のかたまりを、コントローラから見える番地に (4 GiB より上のページは、下のページに写す)
    fn reach(&mut self, segs: &[Seg], input: bool) -> Option<(Vec<(u32, usize)>, Vec<Bounce>)> {
        let (mut out, mut bounce) = (Vec::new(), Vec::new());
        for &(pa, len) in segs {
            if (pa + len as u64) >> 32 == 0 {
                out.push((pa as u32, len));
                continue;
            }
            let Some(low) = self.bounce.pop().or_else(crate::kalloc::alloc_low) else {
                self.unbounce(bounce, false);
                return None;
            };
            let off = pa as usize % PAGE;
            if !input {
                unsafe { core::ptr::copy_nonoverlapping(p2v(pa as usize) as *const u8, low.add(off), len) };
            }
            out.push((v2p(low as usize) as u32 + off as u32, len));
            bounce.push(Bounce { pa, low, off, len });
        }
        Some((out, bounce))
    }

    /// 写したページを返す (back なら、届いたものをもとのページへ)
    fn unbounce(&mut self, bounce: Vec<Bounce>, back: bool) {
        for b in bounce {
            if back {
                unsafe { core::ptr::copy_nonoverlapping(b.low.add(b.off), p2v(b.pa as usize) as *mut u8, b.len) };
            }
            if self.bounce.len() < BOUNCE {
                self.bounce.push(b.low);
            } else {
                crate::kalloc::free(b.low);
            }
        }
    }

    // ---- 輪とフレームの表 ----

    /// async の輪を動かす (Linux の ehci_set_command_bit と ehci_poll_ASS: ASE は、前の変更が ASS に出てから)
    fn async_on(&mut self) {
        self.used = crate::timer::ticks();
        if self.cmd & CMD_ASE == 0 {
            wait_until(20, || self.status() & STS_ASS == 0);
            self.cmd |= CMD_ASE;
            w32(self.op + USBCMD, self.cmd);
        }
    }

    /// 転送のない async の輪を止める
    fn async_rest(&mut self) {
        if self.cmd & CMD_ASE == 0 {
            return;
        }
        let now = crate::timer::ticks();
        if self.devs.iter().flat_map(|d| &d.eps).any(|q| q.slot.is_none() && !q.tds.is_empty()) {
            self.used = now;
        } else if now > self.used + ASYNC_IDLE && self.status() & STS_ASS != 0 {
            self.cmd &= !CMD_ASE;
            w32(self.op + USBCMD, self.cmd);
        }
    }

    /// 輪から外した QH をコントローラが忘れるまで待つ (Interrupt on Async Advance Doorbell: EHCI の 4.8.2)
    fn doorbell(&mut self) {
        if self.cmd & CMD_ASE == 0 {
            wait_until(20, || self.status() & STS_ASS == 0);
            return;
        }
        // 輪が動いているときだけ返事が来る
        wait_until(20, || self.status() & (STS_ASS | STS_HALT) != 0);
        w32(self.op + USBSTS, STS_IAA);
        w32(self.op + USBCMD, self.cmd | CMD_IAAD);
        if !wait_until(100, || self.status() & (STS_IAA | STS_HALT) != 0) {
            println!("ehci: no answer to the doorbell");
        }
        w32(self.op + USBSTS, STS_IAA);
    }

    /// 端点をコントローラから見えなくして、忘れるまで待つ
    fn unlink(&mut self, d: usize, e: usize) {
        let q = &mut self.devs[d].eps[e];
        if !core::mem::take(&mut q.linked) {
            return;
        }
        let hw = q.hw;
        let active = hw.r(QH_TOKEN) & TOK_ACTIVE != 0;
        if q.slot.is_some() {
            self.periodic();
            // いまのフレームと、先に読んでいるかもしれない次のフレームがすぎるまで
            let now = |op: usize| r32(op + FRINDEX) >> 3;
            let (op, at) = (self.op, now(self.op));
            if self.cmd & CMD_PSE != 0 {
                wait_until(10, || (now(op).wrapping_sub(at) & (FRAMES - 1)) >= 2);
            } else {
                // さいごの端点だった: フレームの表が止まるまで
                wait_until(20, || self.status() & (STS_PSS | STS_HALT) != STS_PSS);
            }
        } else if let Some(k) = self.ring.iter().position(|b| b.va == hw.va) {
            self.ring.remove(k);
            self.ring[k - 1].w(QH_LINK, hw.r(QH_LINK));
            crate::arch::wmb();
            self.doorbell();
            // 途中の QH には、返事のあとで書くコントローラがある (Linux の end_unlink_async も、もう 1 度まわるのを待つ)
            if active {
                self.doorbell();
            }
        }
    }

    /// 端点を輪 (頭のすぐうしろ) かフレームの表に
    fn link(&mut self, d: usize, e: usize) {
        let q = &mut self.devs[d].eps[e];
        if self.dead || q.clearing > 0 || core::mem::replace(&mut q.linked, true) {
            return;
        }
        let (hw, busy) = (q.hw, !q.tds.is_empty());
        if q.slot.is_some() {
            self.periodic();
            return;
        }
        hw.w(QH_LINK, self.ring[0].r(QH_LINK));
        crate::arch::wmb();
        self.ring[0].w(QH_LINK, hw.pa | TYP_QH);
        self.ring.insert(1, hw);
        if busy {
            self.async_on();
        }
    }

    /// フレームの表を、いまの割り込みの端点から作りなおす。どのフレームでも間隔の長いものから順につなぐので、ある QH の
    /// 続きは、それがあるどのフレームでも同じ (2 のべきの間隔だから)
    fn periodic(&mut self) {
        let mut v: Vec<(Slot, Blk)> = self.devs.iter().flat_map(|d| &d.eps).filter(|q| q.linked).filter_map(|q| Some((q.slot?, q.hw))).collect();
        v.sort_by_key(|(s, hw)| (core::cmp::Reverse(s.period), hw.pa));
        let here = |s: &Slot, f: u32| f % s.period == s.phase;
        let to = |x: Option<&(Slot, Blk)>| x.map_or(T, |(_, hw)| hw.pa | TYP_QH);
        // うしろから: 足した QH は、続きを書いてから、前のものにつなぐ
        for k in (0..v.len()).rev() {
            v[k].1.w(QH_LINK, to(v[k + 1..].iter().find(|(s, _)| here(s, v[k].0.phase))));
            crate::arch::wmb();
        }
        for f in 0..FRAMES {
            unsafe { write_volatile(self.frames.add(f as usize), to(v.iter().find(|(s, _)| here(s, f)))) };
        }
        crate::arch::wmb();
        let want = if v.is_empty() { 0 } else { CMD_PSE };
        if self.cmd & CMD_PSE != want {
            // 前の変更が PSS に出てから
            let was = if want == 0 { STS_PSS } else { 0 };
            wait_until(20, || self.status() & STS_PSS == was);
            self.cmd = self.cmd & !CMD_PSE | want;
            w32(self.op + USBCMD, self.cmd);
        }
    }

    /// 割り込みの端点を置くところを決める (Linux の qh_schedule): 間隔は 2 のべきに切りさげ、混んでいないフレームとマイクロ
    /// フレームに
    fn schedule(&self, speed: u32, interval: u8, bytes: u32) -> Result<Slot, i64> {
        // HS は 60 バイト/µs (bit stuffing で 7/6)。それに token などと、コントローラの遅れ
        let us = 5 + bytes / 50;
        // HS の間隔は 2^(bInterval-1) マイクロフレーム、FS と LS はフレーム
        let (period, step) = if speed == SPEED_HIGH {
            let u = 1u32 << (interval.clamp(1, 16) - 1);
            ((u / 8).clamp(1, FRAMES), u.min(8))
        } else {
            (1 << (interval.max(1) as u32).ilog2(), 8)
        };
        let used: Vec<Slot> = self.devs.iter().flat_map(|d| &d.eps).filter_map(|q| q.slot).collect();
        let mut best: Option<(u32, u32, Slot)> = None;
        for phase in 0..period.min(32) {
            // split は complete がフレームの中におさまるように、はじめの 4 つから (2、3、4 マイクロフレームあとに complete)
            for uf in 0..if speed == SPEED_HIGH { step } else { 4 } {
                let smask = (uf..8).step_by(step as usize).fold(0, |m, k| m | 1 << k);
                let cmask = if speed == SPEED_HIGH { 0 } else { 0x1c << uf };
                // 重なるものの、マイクロフレームごとの µs のいちばん大きいところと、足したもの
                let load = |k: u32| -> u32 {
                    let near = |s: &&Slot| s.phase % period.min(s.period) == phase % period.min(s.period) && (s.smask | s.cmask) & 1 << k != 0;
                    used.iter().filter(near).map(|s| s.us).sum()
                };
                let mine = (0..8).filter(|k| (smask | cmask) & 1 << k != 0);
                let (max, sum) = mine.map(load).fold((0, 0), |(m, t), x| (m.max(x), t + x));
                if best.as_ref().is_none_or(|b| (max, sum) < (b.0, b.1)) {
                    best = Some((max, sum, Slot { period, phase, smask, cmask, us }));
                }
            }
        }
        best.filter(|b| b.0 + us <= UFRAME_US).map(|b| b.2).ok_or(-ENOSPC)
    }

    // ---- 端点 ----

    /// 装置 d の端点を開く (Linux の qh_make)。kind は bmAttributes の種類 (0 制御、2 bulk、3 割り込み)。eps の番号
    fn open(&mut self, d: usize, ep: u8, kind: u8, wmps: u32, interval: u8) -> Result<usize, i64> {
        let (addr, speed, tt) = (self.devs[d].addr, self.devs[d].at.speed, self.devs[d].at.tt);
        let high = speed == SPEED_HIGH;
        // HS の bulk はいつも 512 (Linux の qh_make: まちがった値を言うディスクがある)。HS の割り込みは 1 マイクロフレームに mult 個
        let mps = if kind == 2 && high { 512 } else { wmps & 0x7ff };
        let mult = if kind == 3 && high { 1 + (wmps >> 11 & 3).min(2) } else { 1 };
        if mps == 0 {
            return Err(-EINVAL);
        }
        let slot = if kind == 3 { Some(self.schedule(speed, interval, mps * mult)?) } else { None };
        let eps = match speed {
            SPEED_HIGH => 2,
            SPEED_LOW => 1,
            _ => 0,
        };
        let tail = self.take_qtds(1).ok_or(-ENOMEM)?[0];
        let Some(hw) = self.take_qh() else {
            self.qtds.push(tail);
            return Err(-ENOMEM);
        };
        let (hub, port) = tt.map_or((0, 0), |(h, p)| (h, p as u32));
        let ctrl = match (kind, high) {
            (0, true) => QH_DTC | QH_RL,
            (0, false) => QH_DTC | QH_CTRL,
            (2, true) => QH_RL,
            _ => 0,
        };
        hw.w(QH_INFO1, addr | (ep as u32 & 0xf) << 8 | eps << 12 | ctrl | mps << 16);
        hw.w(QH_INFO2, slot.map_or(0, |s| s.smask | s.cmask << 8) | hub << 16 | port << 23 | mult << 30);
        hw.w(QH_NEXT, tail.pa);
        hw.w(QH_ALT, T);
        let q = Qh { hw, ep, mps, slot, linked: false, tail, tds: VecDeque::new(), buf: None, blen: 0, xacts: 0, clearing: 0 };
        self.devs[d].eps.push(q);
        let e = self.devs[d].eps.len() - 1;
        self.link(d, e);
        Ok(e)
    }

    /// 端点を閉じる (出したままの転送は status で終わる)
    fn close(&mut self, d: usize, e: usize, status: i64) {
        self.unlink(d, e);
        self.reap_ep(d, e);
        let mut q = self.devs[d].eps.remove(e);
        for td in core::mem::take(&mut q.tds) {
            self.complete(td, None, status, 0);
        }
        self.qtds.push(q.tail);
        self.qhs.push(q.hw);
        if let Some(b) = q.buf {
            crate::kalloc::free(b);
        }
    }

    /// 転送を端点の列に足す (Linux の qh_urb_transaction と qh_append_tds): 空だった qTD を頭にして、あたらしい空の qTD で
    /// 終える。頭の Active はさいごに
    fn push(&mut self, d: usize, e: usize, done: Done, setup: Option<[u8; 8]>, input: bool, segs: &[Seg], zero: bool) -> Result<(), i64> {
        if self.dead {
            return Err(-ESHUTDOWN);
        }
        let (segs, bounce) = self.reach(segs, input).ok_or(-ENOMEM)?;
        // 1 つの qTD に入るかたまり: 2 つめからはページの頭から、最後のほかはページのおしまいまで
        let mut parts: Vec<Vec<(u32, usize)>> = Vec::new();
        for s in segs {
            let on = |b: u32| b as usize % PAGE == 0;
            match parts.last_mut().filter(|g| g.len() < QTD_PAGES && on(s.0) && g.last().is_some_and(|l| on(l.0 + l.1 as u32))) {
                Some(g) => g.push(s),
                None => parts.push(alloc::vec![s]),
            }
        }
        let ctrl = setup.is_some();
        if !ctrl && (parts.is_empty() || zero) {
            parts.push(Vec::new());
        }
        let n = parts.len() + if ctrl { 2 } else { 0 };
        let Some(mut fresh) = self.take_qtds(n) else {
            self.unbounce(bounce, false);
            return Err(-ENOMEM);
        };
        let q = &mut self.devs[d].eps[e];
        let end = fresh.remove(n - 1);
        fresh.insert(0, core::mem::replace(&mut q.tail, end));
        // それぞれの qTD の token と中身
        let mut toks: Vec<(u32, Vec<(u32, usize)>)> = Vec::new();
        if let Some(s) = setup {
            for k in 0..2 {
                fresh[0].w(QTD_SETUP + k, u32::from_le_bytes([s[4 * k], s[4 * k + 1], s[4 * k + 2], s[4 * k + 3]]));
            }
            toks.push((PID_SETUP << 8, alloc::vec![(fresh[0].pa + 4 * QTD_SETUP as u32, 8)]));
        }
        // 制御の Data は DATA1 から (ほかの端点の toggle は QH の overlay に)
        let (pid, mut toggle) = (if input { PID_IN } else { PID_OUT }, ctrl);
        for g in parts {
            let len: usize = g.iter().map(|s| s.1).sum();
            toks.push((pid << 8 | if toggle { TOK_TOGGLE } else { 0 }, g));
            toggle ^= ctrl && len.div_ceil(q.mps as usize) % 2 == 1;
        }
        if ctrl {
            toks.push((if input { PID_OUT } else { PID_IN } << 8 | TOK_TOGGLE, Vec::new()));
        }
        let mut first = 0;
        let mut qtds = Vec::new();
        for (k, (tok, bufs)) in toks.into_iter().enumerate() {
            let t = fresh[k];
            let len: usize = bufs.iter().map(|s| s.1).sum();
            t.w(QTD_NEXT, fresh.get(k + 1).unwrap_or(&end).pa);
            // 短く終わった IN の行き先
            let data_in = input && !(ctrl && (k == 0 || k == n - 1));
            t.w(QTD_ALT, if !data_in { T } else if ctrl { fresh[n - 1].pa } else { end.pa });
            for b in 0..QTD_PAGES {
                t.w(QTD_BUF + b, bufs.get(b).map_or(0, |s| s.0));
                t.w(QTD_BUF + QTD_PAGES + b, 0);
            }
            let tok = tok | TOK_ACTIVE | TOK_CERR | (len as u32) << 16 | if k == n - 1 { TOK_IOC } else { 0 };
            if k == 0 {
                first = tok;
            } else {
                t.w(QTD_TOKEN, tok);
            }
            qtds.push((t, len as u32));
        }
        crate::arch::wmb();
        fresh[0].w(QTD_TOKEN, first);
        crate::arch::wmb();
        let is_async = q.slot.is_none();
        q.tds.push_back(Td { done, qtds, ctrl, input, bounce });
        if is_async {
            self.async_on();
        }
        Ok(())
    }

    /// 終わった転送 (列から外したもの) を片づけて、待っている人に知らせる。from は open_intr の端点 (装置、番地と受けるところ)
    fn complete(&mut self, td: Td, from: Option<(u32, u8, *mut u8)>, status: i64, actual: usize) {
        self.qtds.extend(td.qtds.iter().map(|x| x.0));
        self.unbounce(td.bounce, td.input);
        match (td.done, from) {
            (Done::Urb(id, done), _) => done(id, status as i32, actual),
            (Done::Sync, _) => {
                self.sync = Some((status, actual));
                crate::usb::answered();
            }
            (Done::Address, _) => self.addressed = Some(status),
            (Done::Tt(addr, ep), _) => {
                let Some(d) = self.at(addr) else { return };
                let Some(e) = self.devs[d].eps.iter().position(|q| q.ep == ep) else { return };
                let n = &mut self.devs[d].eps[e].clearing;
                *n = n.saturating_sub(1);
                self.link(d, e);
            }
            (Done::Intr, Some((id, ep, data))) => self.events.push(Event::Intr { id, ep, data, len: if status == 0 { Ok(actual) } else { Err(status) } }),
            _ => {}
        }
    }

    /// 端点の列の頭から、終わった転送を片づける
    fn reap_ep(&mut self, d: usize, e: usize) {
        while let Some((status, actual)) = self.devs[d].eps[e].front() {
            let linked = self.devs[d].eps[e].linked;
            if status != 0 {
                // 止まった QH を、次の転送から動かす
                self.unlink(d, e);
            }
            let (id, q) = (self.devs[d].addr, &mut self.devs[d].eps[e]);
            let Some(td) = q.tds.pop_front() else { return };
            let (ep, from) = (q.ep, q.buf.map(|b| (id, q.ep, b)));
            if status != 0 {
                q.refresh();
                if status != -EPIPE {
                    self.clear_tt(d, e, ep, td.ctrl);
                }
                if linked {
                    self.link(d, e);
                }
            }
            self.complete(td, from, status, actual);
        }
    }

    fn reap(&mut self) {
        for d in 0..self.devs.len() {
            for e in 0..self.devs[d].eps.len() {
                self.reap_ep(d, e);
            }
        }
    }

    /// 端点の列から want に合う転送をとりやめる (Linux の ehci_urb_dequeue)。もう終わっていれば、そのとおりに終える
    fn abort(&mut self, d: usize, e: usize, want: impl Fn(&Done) -> bool, status: i64) {
        self.unlink(d, e);
        self.reap_ep(d, e);
        let q = &mut self.devs[d].eps[e];
        if let Some(k) = q.tds.iter().position(|t| want(&t.done))
            && let Some(td) = q.tds.remove(k)
        {
            // 運んだところまで: 終わった qTD と、途中のもの (overlay に)
            let (cur, tok) = (q.hw.r(QH_CURRENT) & !0x1f, q.hw.r(QH_TOKEN));
            let (mut got, mut on) = (0, false);
            for &(t, len) in &td.qtds {
                let own = t.r(QTD_TOKEN);
                on = own & TOK_ACTIVE != 0;
                let now = if !on {
                    own
                } else if t.pa == cur && tok & TOK_ACTIVE != 0 {
                    tok
                } else {
                    break;
                };
                if now >> 8 & 3 != PID_SETUP {
                    got += (len - (now >> 16 & 0x7fff).min(len)) as usize;
                }
                if on {
                    break;
                }
            }
            // 前の転送のおしまいを、次の転送 (なければ空の qTD) に
            let (gone, to) = (td.qtds[0].0.pa, q.tds.get(k).map_or(q.tail, |t| t.qtds[0].0).pa);
            if k > 0 {
                for &(t, _) in &q.tds[k - 1].qtds {
                    for w in [QTD_NEXT, QTD_ALT] {
                        if t.r(w) == gone {
                            t.w(w, to);
                        }
                    }
                }
            }
            q.refresh();
            let (id, ep) = (self.devs[d].addr, self.devs[d].eps[e].ep);
            let from = self.devs[d].eps[e].buf.map(|b| (id, ep, b));
            if on {
                self.clear_tt(d, e, ep, td.ctrl);
            }
            self.complete(td, from, status, got);
        }
        self.link(d, e);
    }

    /// split の途中でやめた制御と bulk の転送: ハブの TT にのこったものを捨てさせる (USB 2.0 の 11.17.5。Linux の
    /// ehci_clear_tt_buffer と usb_hub_clear_tt_buffer)。終わったら complete が端点をもどす
    fn clear_tt(&mut self, d: usize, e: usize, ep: u8, ctrl: bool) {
        let dev = &self.devs[d];
        let Some((hub, _)) = dev.at.tt.filter(|_| dev.eps[e].slot.is_none()) else { return };
        let Some(h) = self.at(hub) else { return };
        let info = (ep & 0xf) as u16 | (dev.addr as u16) << 4 | if ctrl { 0 } else { 2 << 11 } | ((ep >> 7) as u16) << 15;
        // 制御の端点は両方の向き
        for v in [info, info ^ 1 << 15].into_iter().take(1 + ctrl as usize) {
            let v = v.to_le_bytes();
            let setup = [0x23, 8, v[0], v[1], 1, 0, 0, 0];
            if self.push(h, 0, Done::Tt(self.devs[d].addr, ep), Some(setup), false, &[], false).is_ok() {
                self.devs[d].eps[e].clearing += 1;
            }
        }
    }

    /// コントローラが止まった (Linux の usb_hc_died): 出したままの転送はみな終わる
    fn die(&mut self, why: &str) {
        if core::mem::replace(&mut self.dead, true) {
            return;
        }
        println!("ehci: {}; the controller is dead", why);
        w32(self.op + USBINTR, 0);
        self.cmd = 0;
        w32(self.op + USBCMD, 0);
        for d in 0..self.devs.len() {
            for e in 0..self.devs[d].eps.len() {
                for td in core::mem::take(&mut self.devs[d].eps[e].tds) {
                    self.complete(td, None, -ESHUTDOWN, 0);
                }
            }
        }
    }

    /// FS か LS の装置のポートを companion に渡す
    fn give_away(&self, port: u32) {
        println!("ehci: port {}: a full or low speed device, which needs a UHCI or OHCI driver (not yet)", port);
        if self.companion {
            let sc = self.portsc(port);
            w32(sc, r32(sc) & !PORT_RWC | PORT_OWNER);
        }
    }

    /// 番地 0 の装置に番地 addr を (Linux の hub_set_address: 2 回まで)
    fn set_address(&mut self, d: usize, addr: u32) -> Result<(), &'static str> {
        self.open(d, 0, 0, ep0_guess(self.devs[d].at.speed), 0).map_err(|_| "no memory")?;
        if self.control(0, [0, 5, addr as u8, 0, 0, 0, 0, 0]).is_err() {
            delay_ms(200);
            self.control(0, [0, 5, addr as u8, 0, 0, 0, 0, 0]).map_err(|_| "SET_ADDRESS failed")?;
        }
        // 装置が番地を変えるまで (USB 2.0 の 9.2.6.3 は 2 ms。Linux は 10 ms)
        delay_ms(10);
        self.unlink(d, 0);
        let hw = self.devs[d].eps[0].hw;
        hw.w(QH_INFO1, hw.r(QH_INFO1) | addr);
        self.devs[d].addr = addr;
        self.link(d, 0);
        Ok(())
    }
}

/// PORTSC が v のポートのいま
fn now(v: u32) -> PortNow {
    PortNow { connected: v & PORT_CCS != 0, enabled: v & PORT_PE != 0, any: v & PORT_RWC != 0, changed: v & PORT_CSC != 0, broken: false, over: v & PORT_OCC != 0, hot: v & PORT_OCA != 0 }
}

impl Hcd for Hc {
    fn name(&self) -> &'static str {
        "ehci"
    }

    fn irq(&self) -> Option<u32> {
        self.irq
    }

    fn root_hub(&self) -> RootHub {
        RootHub { product: "EHCI Host Controller", driver: "ehci_hcd", tt: false, ltm: false }
    }

    fn ports(&self, ss: bool) -> Vec<u32> {
        if ss { Vec::new() } else { (1..=self.nports).collect() }
    }

    fn start(&mut self) {
        w32(self.op + USBINTR, INTR);
    }

    fn port_clear(&mut self, port: u32) -> PortNow {
        let sc = self.portsc(port);
        let v = r32(sc);
        if v & PORT_RWC != 0 {
            w32(sc, v);
        }
        now(v)
    }

    fn port_now(&self, port: u32) -> PortNow {
        now(r32(self.portsc(port)))
    }

    fn port_power(&mut self, port: u32) {
        if self.ppc {
            let sc = self.portsc(port);
            w32(sc, r32(sc) & !PORT_RWC | PORT_PP);
        }
    }

    /// Linux の ehci_hub_control の SetPortFeature PORT_RESET と check_reset_complete
    fn port_reset(&mut self, port: u32, _again: bool) -> Option<u32> {
        let sc = self.portsc(port);
        let v = r32(sc);
        if self.dead || v & PORT_CCS == 0 || v & PORT_OWNER != 0 {
            return None;
        }
        if v & PORT_LINE == PORT_K && v & PORT_PE == 0 {
            self.give_away(port);
            return None;
        }
        // ルートハブのリセットは 50 ms (USB 2.0 の TDRSTR)。終わりはソフトウェアが決める
        w32(sc, v & !(PORT_RWC | PORT_PE) | PORT_PR);
        delay_ms(50);
        w32(sc, r32(sc) & !(PORT_RWC | PORT_PR));
        if !sleep_until(10, || r32(sc) & PORT_PR == 0) {
            println!("ehci: port {} reset timed out", port);
            return None;
        }
        let v = r32(sc);
        if v & PORT_CCS == 0 {
            return None;
        }
        if v & PORT_PE == 0 {
            self.give_away(port);
            return None;
        }
        // 起きるまで (Linux の hub_port_reset: TRSTRCY の 10 ms に 40 ms)
        delay_ms(50);
        Some(SPEED_HIGH)
    }

    fn port_reset_step(&mut self, port: u32, k: &mut u8) -> Step<u32> {
        let sc = self.portsc(port);
        let v = r32(sc);
        if self.dead || v & PORT_CCS == 0 || v & PORT_OWNER != 0 {
            return Step::Fail;
        }
        *k += 1;
        match *k {
            1 => {
                w32(sc, v & !(PORT_RWC | PORT_PE) | PORT_PR);
                Step::Wait(50)
            }
            2 => {
                w32(sc, v & !(PORT_RWC | PORT_PR));
                Step::Wait(1)
            }
            _ if v & PORT_PR != 0 => {
                *k = 2;
                Step::Wait(1)
            }
            _ if v & PORT_PE == 0 => Step::Fail,
            3 => Step::Wait(RECOVERY_MS),
            _ => Step::Done(SPEED_HIGH),
        }
    }

    /// 端点は 0 のほかを閉じ、端点 0 を番地 0 に向けて SET_ADDRESS。装置が番地を変えるまで 10 ms (set_address と同じ)
    fn readdress(&mut self, id: u32, k: &mut u8) -> Step<()> {
        let Some(d) = self.at(id).filter(|_| !self.dead) else { return Step::Fail };
        let to = |hc: &mut Hc, addr: u32, mps: Option<u32>| {
            hc.unlink(d, 0);
            let q = &mut hc.devs[d].eps[0];
            q.mps = mps.unwrap_or(q.mps);
            q.hw.w(QH_INFO1, q.hw.r(QH_INFO1) & !(0x7ff << 16 | 0x7f) | q.mps << 16 | addr);
            hc.link(d, 0);
        };
        match *k {
            0 => {
                while self.devs[d].eps.len() > 1 {
                    self.close(d, 1, -ESHUTDOWN);
                }
                while !self.devs[d].eps[0].tds.is_empty() {
                    self.abort(d, 0, |_| true, -ESHUTDOWN);
                }
                let mps = ep0_guess(self.devs[d].at.speed);
                to(self, 0, Some(mps));
                self.addressed = None;
                *k = 1;
                match self.push(d, 0, Done::Address, Some([0, 5, id as u8, 0, 0, 0, 0, 0]), false, &[], false) {
                    Ok(()) => Step::Wait(1),
                    Err(_) => Step::Fail,
                }
            }
            1 => {
                self.reap();
                match self.addressed.take() {
                    None => Step::Wait(1),
                    Some(0) => {
                        to(self, id, None);
                        *k = 2;
                        Step::Wait(10)
                    }
                    Some(_) => Step::Fail,
                }
            }
            _ => Step::Done(()),
        }
    }

    fn port_disable(&mut self, port: u32) {
        let sc = self.portsc(port);
        w32(sc, r32(sc) & !(PORT_RWC | PORT_PE));
    }

    fn add(&mut self, at: &At) -> Result<u32, &'static str> {
        // 空いている番地 (使ったばかりの番地はすぐに使わない: Linux の choose_devnum)
        let used = |a: u32| self.devs.iter().any(|d| d.addr == a);
        let addr = (self.next..128).chain(1..self.next).find(|&a| !used(a)).ok_or("no free address")?;
        self.next = addr % 127 + 1;
        self.devs.push(Dev { addr: 0, at: at.clone(), eps: Vec::new() });
        let d = self.devs.len() - 1;
        if let Err(e) = self.set_address(d, addr) {
            self.remove(0);
            return Err(e);
        }
        Ok(addr)
    }

    fn set_mps0(&mut self, id: u32, mps: u32) -> Result<(), &'static str> {
        let d = self.at(id).ok_or("no device")?;
        if !matches!(mps, 8 | 16 | 32 | 64) {
            return Err("bad maximum packet size of endpoint 0");
        }
        self.unlink(d, 0);
        let q = &mut self.devs[d].eps[0];
        q.mps = mps;
        q.hw.w(QH_INFO1, q.hw.r(QH_INFO1) & !(0x7ff << 16) | mps << 16);
        self.link(d, 0);
        Ok(())
    }

    fn set_hub(&mut self, _id: u32, _ports: u8, _think: u32) {}

    fn remove(&mut self, id: u32) {
        let Some(d) = self.at(id) else { return };
        while !self.devs[d].eps.is_empty() {
            let e = self.devs[d].eps.len() - 1;
            self.close(d, e, -ESHUTDOWN);
        }
        self.devs.remove(d);
        self.events.retain(|e| !matches!(e, Event::Intr { id: x, .. } if *x == id));
    }

    fn control(&mut self, id: u32, setup: [u8; 8]) -> Result<(), i64> {
        let d = self.at(id).ok_or(-ENODEV)?;
        let len = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        if len > PAGE {
            return Err(-EINVAL);
        }
        let seg = [(v2p(self.buf as usize) as u64, len)];
        self.sync = None;
        self.push(d, 0, Done::Sync, Some(setup), setup[0] & 0x80 != 0 && len > 0, if len > 0 { &seg } else { &[] }, false)?;
        let end = crate::timer::uptime_ns() + CTRL_MS * 1_000_000;
        loop {
            self.reap();
            if self.sync.is_some() || self.status() & STS_HALT != 0 || crate::timer::uptime_ns() > end {
                break;
            }
            crate::usb::rest(self, end);
        }
        if self.sync.is_none() {
            self.abort(d, 0, |x| matches!(x, Done::Sync), -ETIMEDOUT);
        }
        match self.sync.take() {
            Some((0, _)) => Ok(()),
            Some((e, _)) => Err(e),
            None => Err(-EIO),
        }
    }

    fn buf(&self) -> *mut u8 {
        self.buf
    }

    fn open_intr(&mut self, id: u32, ep: u8, mps: u32, interval: u8, len: usize) -> Result<(), &'static str> {
        let d = self.at(id).ok_or("no device")?;
        let buf = crate::kalloc::alloc_low().ok_or("no memory")?;
        match self.open(d, ep, 3, mps, interval) {
            Ok(e) => {
                let q = &mut self.devs[d].eps[e];
                (q.buf, q.blen) = (Some(buf), crate::usb::intr_len(q.mps, len));
                Ok(())
            }
            Err(e) => {
                crate::kalloc::free(buf);
                Err(if e == -ENOSPC { "no room in the periodic schedule" } else { "cannot open the interrupt endpoint" })
            }
        }
    }

    fn give(&mut self, id: u32, ep: u8) {
        let Some(d) = self.at(id) else { return };
        let Some(e) = self.devs[d].eps.iter().position(|q| q.ep == ep && q.buf.is_some()) else { return };
        let q = &self.devs[d].eps[e];
        if let Some(buf) = q.buf.filter(|_| q.tds.is_empty()) {
            let seg = [(v2p(buf as usize) as u64, q.blen)];
            let _ = self.push(d, e, Done::Intr, None, true, &seg, false);
        }
    }

    fn retry(&self) -> bool {
        !self.dead
    }

    fn submit(&mut self, id: u32, u: &Urb, segs: &[Seg], _cds: &[Vec<u8>]) -> Result<(), i64> {
        let d = self.at(id).ok_or(-ENODEV)?;
        let e = if u.ep & 0xf == 0 {
            0
        } else {
            match self.devs[d].eps.iter().position(|q| q.ep == u.ep) {
                Some(e) if self.devs[d].eps[e].buf.is_some() => return Err(-EBUSY),
                Some(e) => e,
                None => {
                    let (attr, wmps, interval) = u.desc;
                    // isochronous はまだ
                    if attr & 3 == 1 {
                        return Err(-EOPNOTSUPP);
                    }
                    self.open(d, u.ep, if attr & 3 == 3 { 3 } else { 2 }, wmps as u32, interval)?
                }
            }
        };
        let (ctrl, input) = (u.setup.is_some(), u.input());
        let zero = u.zero && !ctrl && !input && u.len > 0 && u.len % self.devs[d].eps[e].mps as usize == 0;
        self.push(d, e, Done::Urb(u.id, u.done), u.setup, input, segs, zero)
    }

    fn cancel(&mut self, urb: u64, status: i64) -> bool {
        let want = |x: &Done| matches!(x, Done::Urb(id, _) if *id == urb);
        let at = self.devs.iter().enumerate().find_map(|(d, dev)| Some((d, dev.eps.iter().position(|q| q.tds.iter().any(|t| want(&t.done)))?)));
        let Some((d, e)) = at else { return false };
        self.abort(d, e, want, status);
        true
    }

    fn queued(&self, id: u32, ep: u8) -> bool {
        self.at(id).is_some_and(|d| self.devs[d].eps.iter().any(|q| q.ep == ep && !q.tds.is_empty()))
    }

    fn close_eps(&mut self, id: u32, eps: &[u8]) {
        let Some(d) = self.at(id) else { return };
        while let Some(e) = self.devs[d].eps.iter().position(|q| q.ep != 0 && q.buf.is_none() && eps.contains(&q.ep)) {
            self.close(d, e, -ESHUTDOWN);
        }
    }

    fn reset_intr(&mut self, id: u32, ep: u8) {
        let Some(d) = self.at(id) else { return };
        let Some(e) = self.devs[d].eps.iter().position(|q| q.ep == ep && q.buf.is_some()) else { return };
        self.unlink(d, e);
        let hw = self.devs[d].eps[e].hw;
        hw.w(QH_TOKEN, hw.r(QH_TOKEN) & !TOK_TOGGLE);
        self.link(d, e);
    }

    /// Linux の ehci_irq と ehci_work
    fn service(&mut self, _busy: bool, out: &mut Vec<Event>) {
        if !self.dead {
            let sts = self.status();
            if sts & INTR != 0 && sts != u32::MAX {
                w32(self.op + USBSTS, sts & INTR);
                // INTx の線が下がるまで (書いたものが届くように読む)
                self.status();
            }
            if sts == u32::MAX {
                self.die("the registers are gone");
            } else if sts & (STS_FATAL | STS_HALT) != 0 {
                self.die("host system error");
            } else {
                if sts & STS_PCD != 0 {
                    for p in 1..=self.nports {
                        if r32(self.portsc(p)) & PORT_RWC != 0 {
                            self.events.push(Event::Port(p));
                        }
                    }
                }
                self.reap();
                self.async_rest();
            }
        }
        out.append(&mut self.events);
    }

    /// Linux の ehci_hub_descriptor (rh_call_control は struct usb_hub_descriptor の 15 バイトを返す)
    fn hub_desc(&self, ports: &[u32], _ss: bool) -> Vec<u8> {
        let n = ports.len();
        let map = 1 + n / 8;
        // 電源はポートごとか、いつも入っているか。過電流はポートごと
        let ch = if self.ppc { 1 } else { 2 } | 8;
        let mut v = alloc::vec![0u8; 15];
        v[..7].copy_from_slice(&[7 + 2 * map as u8, 0x29, n as u8, ch, 0, 10, 0]);
        v[7 + map..7 + 2 * map].fill(0xff);
        v
    }

    /// Linux の ehci_hub_control の GetPortStatus
    fn port_status(&self, port: u32, _ss: bool) -> u32 {
        let v = r32(self.portsc(port));
        let bit = |b: u32, s: u32| if v & b != 0 { s } else { 0 };
        // つながっていれば、いつも high speed (ほかは companion に渡すので)
        bit(PORT_CSC, 1 << 16)
            | bit(PORT_PEC, 2 << 16)
            | bit(PORT_OCC, 8 << 16)
            | bit(PORT_CCS, 0x401)
            | bit(PORT_PE, 2)
            | bit(PORT_SUSP | PORT_FPR, 4)
            | bit(PORT_OCA, 8)
            | bit(PORT_PR, 0x10)
            | bit(PORT_PP, 0x100)
    }
}

/// 止まった qTD の token から errno (Linux の qtd_copy_status)
fn errno(tok: u32) -> i64 {
    if tok & TOK_BABBLE != 0 {
        -EOVERFLOW
    } else if tok & TOK_MMF != 0 && tok >> 8 & 3 == PID_IN {
        -EPROTO
    } else if tok & TOK_CERR != 0 {
        // 数えおわる前に止まった: STALL
        -EPIPE
    } else {
        -EPROTO
    }
}
