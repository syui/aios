// Realtek の Gigabit Ethernet RTL8168h / 8111h (Linux の drivers/net/ethernet/realtek/r8169)。ふつうの PC のマザーボードの LAN。
// net.rs の eth0 になる (virtio-net がないとき):
//
//   見つける   PCI の 10ec:8168 (と 8161)。TxConfig の版の番号 (XID) が 8168h のもの (0x541 と 0x6c0) だけ
//   起こす     ファームウェアや前の OS の残したものを止めて (受ける口を閉じ、空になるまで待ってリセット)、MAC の番地を読み、PHY を
//              起こして自動ネゴシエーション (10、100、1000)、決まった値を書いて (Linux の rtl_hw_start_8168h_1) 始める
//   送り受け   16 バイトの descriptor の輪が 1 つずつ。受けるものは 256 この 2 KiB の入れ物、送るものは 64 この 2 KiB の入れ物に
//              写して。1 フレームは 1 つの descriptor (チェックサムと分割は CPU で)
//   割り込み   MSI-X か MSI か INTx。来たら止めて、net::poll が受けとってからまた入れる (Linux の NAPI)。
//              リンクの上げ下げは LinkChg
//
// まだ: PHY のファームウェア (rtl8168h-2.fw: なくても動く)、EEE、ASPM (どちらも使わない)、ほかの版、チェックサムを装置に
use crate::memlayout::{PGSIZE, v2p};
use crate::mmio::{r8, r16, r32, w8, w16, w32};
use crate::net::{Nic, Parent};
use alloc::boxed::Box;
use alloc::vec::Vec;

// レジスタ
const MAC0: usize = 0x00;
const MAR0: usize = 0x08;
const TX_DESC: usize = 0x20;
const CHIP_CMD: usize = 0x37;
const TX_POLL: usize = 0x38;
const INTR_MASK: usize = 0x3c;
const INTR_STATUS: usize = 0x3e;
const TX_CONFIG: usize = 0x40;
const RX_CONFIG: usize = 0x44;
const CFG9346: usize = 0x50;
const CONFIG2: usize = 0x53;
const CONFIG3: usize = 0x54;
const CONFIG5: usize = 0x56;
const PHY_STATUS: usize = 0x6c;
const ERIDR: usize = 0x70;
const ERIAR: usize = 0x74;
const EPHYAR: usize = 0x80;
const OCPDR: usize = 0xb0;
const GPHY_OCP: usize = 0xb8;
const DLLPR: usize = 0xd0;
const MCU: usize = 0xd3;
const RX_MAX_SIZE: usize = 0xda;
const CPLUS_CMD: usize = 0xe0;
const INTR_MITIGATE: usize = 0xe2;
const RX_DESC: usize = 0xe4;
const MAX_TX_PACKET: usize = 0xec;
const MISC: usize = 0xf0;
const MISC_1: usize = 0xf2;
/// 番地と値を書いて頼むレジスタ (ERIAR、EPHYAR、OCPDR、GPHY_OCP) の、書く (頼むとき) と終わり (読むとき) の印
const FLAG: u32 = 1 << 31;

const CMD_RESET: u8 = 0x10;
const CMD_RX: u8 = 0x08;
const CMD_TX: u8 = 0x04;
/// TxPoll: ふつうの列に送るものがある
const NPQ: u8 = 0x40;
const UNLOCK: u8 = 0xc0;

// 割り込みの理由
const LINK_CHG: u16 = 0x20;
/// 受けた、受けしくじった、送った、送りしくじった、リンク
const EVENTS: u16 = 0x0f | LINK_CHG;

// descriptor の 1 つめの u32
const OWN: u32 = 1 << 31;
const RING_END: u32 = 1 << 30;
/// 1 つの descriptor に入ったフレーム (はじめで終わり)
const WHOLE: u32 = 3 << 28;
const RX_ERROR: u32 = 1 << 21;

// RxConfig: まとめて読む、区切りなし、早い知らせなし
const RX_BASE: u32 = 1 << 15 | 1 << 14 | 1 << 11 | 7 << 8;
const ACCEPT_BROADCAST: u32 = 8;
const ACCEPT_MULTICAST: u32 = 4;
const ACCEPT_MINE: u32 = 2;
const ACCEPT_ALL: u32 = 1;

const NRX: usize = PGSIZE / 16;
const NTX: usize = 64;
const BUF: usize = 2048;

// PHY のふつうのレジスタ (802.3 の clause 22) のあるところ (OCP の番地)
const PHY_STD: u32 = 0xa400;
const BMCR: u32 = 0;
const BMCR_ANEG: u16 = 1 << 12 | 1 << 9;
const BMCR_RESET: u16 = 1 << 15;
const ADVERTISE: u32 = 4;
const CTRL1000: u32 = 9;

#[repr(C)]
struct Desc {
    opts1: u32,
    opts2: u32,
    addr: u64,
}

struct R8169 {
    regs: usize,
    pci: usize,
    irq: u32,
    mac: [u8; 6],
    rx: *mut Desc,
    tx: *mut Desc,
    rx_bufs: Vec<*mut u8>,
    tx_bufs: Vec<*mut u8>,
    /// つぎに受ける、つぎに送る、つぎに終わりを見る番号 (輪の大きさで割った余り)
    rx_at: usize,
    tx_at: usize,
    tx_done: usize,
    /// 送りはじめてから終わったものがない時刻 (止まったら起こしなおす)
    tx_since: u64,
    /// 受けるフレームの選びかた (起こしなおすときにも)
    accept: u32,
    filter: [u32; 2],
}

fn delay_us(us: u64) {
    let end = crate::timer::uptime_ns() + us * 1000;
    while crate::timer::uptime_ns() < end {
        core::hint::spin_loop();
    }
}

/// cond になるまで、us ごとに n 回まで
fn wait(us: u64, n: usize, cond: impl Fn() -> bool) -> bool {
    for _ in 0..n {
        if cond() {
            return true;
        }
        delay_us(us);
    }
    cond()
}

/// 見つけて起こす (net::init から。まだプロセスはない)
pub fn probe() -> Option<Box<dyn Nic>> {
    let i = crate::pci::devs().iter().position(|d| d.vendor == 0x10ec && matches!(d.device, 0x8168 | 0x8161))?;
    let d = &crate::pci::devs()[i];
    // BAR 2 がレジスタ
    let Some(regs) = crate::pci::bar_va(i, 2, 0, 256) else {
        println!("r8169: {}: BAR 2 not assigned", d.name());
        return None;
    };
    crate::pci::enable(i);
    let xid = r32(regs + TX_CONFIG) >> 20 & 0xfcf;
    if !matches!(xid & 0x7cf, 0x541 | 0x6c0) {
        println!("r8169: {}: unknown chip XID {:03x}", d.name(), xid);
        return None;
    }
    d.always_snoop();
    let bufs = |n: usize| -> Option<Vec<*mut u8>> {
        let mut v = Vec::with_capacity(n);
        while v.len() < n {
            let p = crate::kalloc::alloc()?;
            v.extend((0..PGSIZE / BUF).map(|k| unsafe { p.add(k * BUF) }));
        }
        Some(v)
    };
    let mut n = R8169 {
        regs,
        pci: i,
        irq: 0,
        mac: [0; 6],
        rx: crate::kalloc::alloc()? as *mut Desc,
        tx: crate::kalloc::alloc()? as *mut Desc,
        rx_bufs: bufs(NRX)?,
        tx_bufs: bufs(NTX)?,
        rx_at: 0,
        tx_at: 0,
        tx_done: 0,
        tx_since: 0,
        accept: ACCEPT_BROADCAST | ACCEPT_MINE,
        filter: [0; 2],
    };
    w16(regs + INTR_MASK, 0);
    n.take_over();
    n.stop();
    n.mac = n.read_mac();
    n.irq = crate::pci::msix(i, 1).map(|v| v[0]).or_else(|| crate::pci::msi(i)).or_else(|| crate::pci::intx(i))?;
    n.set_mac();
    n.phy_start();
    n.start();
    crate::pci::bind(i, "r8169");
    let m = n.mac;
    println!("r8169: {}: RTL8168h/8111h, {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, XID {:03x}, IRQ {}", d.name(), m[0], m[1], m[2], m[3], m[4], m[5], xid, n.irq);
    Some(Box::new(n))
}

impl R8169 {
    fn r8(&self, o: usize) -> u8 {
        r8(self.regs + o)
    }
    fn w8(&self, o: usize, v: u8) {
        w8(self.regs + o, v);
    }
    fn r32(&self, o: usize) -> u32 {
        r32(self.regs + o)
    }
    fn w32(&self, o: usize, v: u32) {
        w32(self.regs + o, v);
    }
    /// o の clear を落として set を立てる
    fn mod8(&self, o: usize, clear: u8, set: u8) {
        self.w8(o, self.r8(o) & !clear | set);
    }

    // ---- レジスタの向こうのレジスタ ----

    /// ERI (MAC の中の、もう 1 つの並び): mask は書くバイト
    fn eri_write(&self, a: u32, mask: u32, v: u32) {
        self.w32(ERIDR, v);
        self.w32(ERIAR, FLAG | mask << 12 | a);
        wait(100, 100, || self.r32(ERIAR) & FLAG == 0);
    }
    fn eri_read(&self, a: u32) -> u32 {
        self.w32(ERIAR, 0xf << 12 | a);
        if wait(100, 100, || self.r32(ERIAR) & FLAG != 0) { self.r32(ERIDR) } else { !0 }
    }
    fn eri_mod(&self, a: u32, clear: u32, set: u32) {
        self.eri_write(a, 0xf, self.eri_read(a) & !clear | set);
    }

    /// MAC の OCP
    fn ocp_write(&self, a: u32, v: u16) {
        self.w32(OCPDR, FLAG | a << 15 | v as u32);
    }
    fn ocp_read(&self, a: u32) -> u16 {
        self.w32(OCPDR, a << 15);
        self.r32(OCPDR) as u16
    }
    fn ocp_mod(&self, a: u32, clear: u16, set: u16) {
        self.ocp_write(a, self.ocp_read(a) & !clear | set);
    }

    /// PHY の OCP: ふつうのレジスタ r は PHY_STD + 2r、ページ p のレジスタ r (16 から) は p * 16 + 2 (r - 16)
    fn phy_write(&self, a: u32, v: u16) {
        self.w32(GPHY_OCP, FLAG | a << 15 | v as u32);
        wait(25, 10, || self.r32(GPHY_OCP) & FLAG == 0);
    }
    fn phy_read(&self, a: u32) -> u16 {
        self.w32(GPHY_OCP, a << 15);
        if wait(25, 10, || self.r32(GPHY_OCP) & FLAG != 0) { self.r32(GPHY_OCP) as u16 } else { !0 }
    }
    fn phy_mod(&self, page: u32, r: u32, clear: u16, set: u16) {
        let a = page << 4 | (r - 16) * 2;
        self.phy_write(a, self.phy_read(a) & !clear | set);
    }
    /// 名前のない調整の値 (Linux の r8168g_phy_param)
    fn phy_param(&self, p: u16, clear: u16, set: u16) {
        self.phy_write(0xa436, p);
        self.phy_write(0xa438, self.phy_read(0xa438) & !clear | set);
    }

    /// PCIe の口の PHY
    fn ephy_mod(&self, a: u32, clear: u16, set: u16) {
        self.w32(EPHYAR, a << 16);
        let v = if wait(10, 100, || self.r32(EPHYAR) & FLAG != 0) { self.r32(EPHYAR) as u16 } else { !0 };
        self.w32(EPHYAR, FLAG | a << 16 | (v & !clear | set) as u32);
        wait(10, 100, || self.r32(EPHYAR) & FLAG == 0);
        delay_us(10);
    }

    // ---- 起こす・止める ----

    /// 受けるフレームを門で止めて、中が空になるまで待つ (rtl_enable_rxdvgate)
    fn gate(&self) {
        self.w32(MISC, self.r32(MISC) | 1 << 19);
        delay_us(2000);
        wait(100, 42, || self.r32(TX_CONFIG) & 1 << 11 != 0);
        wait(100, 42, || self.r8(MCU) & 0x30 == 0x30);
    }

    /// 電源が切れているあいだの動き (Wake on LAN) をやめさせて、ドライバのものにする (rtl_hw_init_8168g)
    fn take_over(&self) {
        self.gate();
        self.mod8(CHIP_CMD, CMD_TX | CMD_RX, 0);
        delay_us(1000);
        self.mod8(MCU, 1 << 7, 0);
        self.ocp_mod(0xe8de, 1 << 14, 0);
        wait(100, 42, || self.r8(MCU) & 2 != 0);
        self.ocp_mod(0xe8de, 0, 1 << 15);
        wait(100, 42, || self.r8(MCU) & 2 != 0);
    }

    /// 止めてリセット (rtl8169_cleanup)
    fn stop(&self) {
        w16(self.regs + INTR_MASK, 0);
        w16(self.regs + INTR_STATUS, !0);
        self.w32(RX_CONFIG, self.r32(RX_CONFIG) & !0x3f);
        self.gate();
        delay_us(2000);
        self.w8(CHIP_CMD, CMD_RESET);
        if !wait(100, 100, || self.r8(CHIP_CMD) & CMD_RESET == 0) {
            println!("r8169: the chip did not come out of reset");
        }
    }

    /// ボードの書いた番地 (ERI の 0xe0)。なければいまのレジスタのもの、それもおかしければでたらめなもの
    fn read_mac(&self) -> [u8; 6] {
        let ok = |m: &[u8; 6]| m[0] & 1 == 0 && *m != [0; 6];
        let join = |lo: u32, hi: u32| {
            let (a, b) = (lo.to_le_bytes(), hi.to_le_bytes());
            [a[0], a[1], a[2], a[3], b[0], b[1]]
        };
        let m = join(self.eri_read(0xe0), self.eri_read(0xe4));
        if ok(&m) {
            return m;
        }
        let m = join(self.r32(MAC0), self.r32(MAC0 + 4));
        if ok(&m) {
            return m;
        }
        println!("r8169: can't read MAC address, setting random one");
        let mut m: [u8; 6] = core::array::from_fn(|_| crate::rand::u64() as u8);
        m[0] = m[0] & !1 | 2;
        m
    }

    fn set_mac(&self) {
        let m = &self.mac;
        self.w8(CFG9346, UNLOCK);
        self.w32(MAC0 + 4, u16::from_le_bytes([m[4], m[5]]) as u32);
        self.r8(CHIP_CMD);
        self.w32(MAC0, u32::from_le_bytes([m[0], m[1], m[2], m[3]]));
        self.r8(CHIP_CMD);
        self.w8(CFG9346, 0);
    }

    /// PHY を起こして調整し (rtl8168h_2_hw_phy_config)、自動ネゴシエーションを始める。前の OS が Wake on LAN のために遅い
    /// 速さだけにしたままのこともあるので、いつもはじめから
    fn phy_start(&self) {
        let bmcr = PHY_STD + BMCR * 2;
        self.phy_write(bmcr, self.phy_read(bmcr) & !(1 << 11));
        delay_us(20_000);
        self.phy_param(0x808a, 0x003f, 0x000a);
        self.phy_param(0x0811, 0, 0x0800);
        self.phy_mod(0xa42, 0x16, 0, 0x0002);
        self.phy_mod(0xa44, 0x11, 0, 1 << 11);
        // チップごとに焼かれた、ADC のかたより
        self.ocp_write(0xdd02, 0x807d);
        let (a, b) = (self.ocp_read(0xdd02), self.ocp_read(0xdd00));
        let offset = b >> 1 & 0x7ff8 | b & 7 | if a & 1 << 7 != 0 { 1 << 15 } else { 0 };
        if offset != 0xffff {
            self.phy_write(0xbcf << 4 | 12, offset);
        }
        let r = (self.phy_read(0xbcd << 4 | 12) & 0xf).saturating_sub(3);
        self.phy_write(0xbcd << 4 | 14, r * 0x1111);
        // 省電力 (PFM、10M の PLL を止める、ALDPS) を使わない
        self.phy_mod(0xa44, 0x11, 1 << 7, 0);
        self.phy_mod(0xa43, 0x10, 1 << 0 | 1 << 2, 0);
        // EEE (LPI) は広告しない (MMD 7 の 60)
        self.phy_write(0xa5d0, 0);
        // 10 と 100 の半二重と全二重。1000 は全二重だけ。PAUSE (0xc00) はできないと言う (ax88772.rs の ADVERTISE)
        self.phy_write(PHY_STD + ADVERTISE * 2, 0x01e1);
        self.phy_write(PHY_STD + CTRL1000 * 2, self.phy_read(PHY_STD + CTRL1000 * 2) & !0x0300 | 0x0200);
        self.phy_write(bmcr, BMCR_RESET | BMCR_ANEG);
        wait(1000, 600, || self.phy_read(bmcr) & BMCR_RESET == 0);
    }

    /// 輪をはじめからにして、決まった値を書いて始める (rtl_hw_start と rtl_hw_start_8168h_1)
    fn start(&mut self) {
        (self.rx_at, self.tx_at, self.tx_done) = (0, 0, 0);
        for k in 0..NRX {
            self.give_rx(k);
        }
        for k in 0..NTX {
            unsafe { self.tx.add(k).write_volatile(Desc { opts1: 0, opts2: 0, addr: 0 }) };
        }
        self.w8(CFG9346, UNLOCK);
        // ASPM と CLKREQ は使わない
        self.ocp_mod(0xe092, 0x00ff, 0);
        self.mod8(CONFIG2, 1 << 7, 0);
        self.mod8(CONFIG5, 1 << 0, 0);
        // チェックサムも VLAN の札も CPU で
        w16(self.regs + CPLUS_CMD, r16(self.regs + CPLUS_CMD) & 0x2000);
        self.w8(MAX_TX_PACKET, 0x27);
        for (a, clear, set) in [(0x1e, 0x0800, 0x0001), (0x1d, 0, 0x0800), (0x05, 0xffff, 0x2089), (0x06, 0xffff, 0x5881), (0x04, 0xffff, 0x854a), (0x01, 0xffff, 0x068b)] {
            self.ephy_mod(a, clear, set);
        }
        // FIFO の分けかたと、PAUSE を出すところ (使わない)
        self.eri_write(0xc8, 0xf, 0x08 << 16 | 0x02);
        self.eri_write(0xe8, 0xf, 0x10 << 16 | 0x06);
        self.eri_write(0xcc, 1, 0x38);
        self.eri_write(0xd0, 1, 0x48);
        // PCIe の L0s と L1 に入るまで (7 us と 16 us)
        crate::pci::devs()[self.pci].write_config(0x70f, &[0x27]);
        // 受けるものをえらぶところをリセット
        self.eri_mod(0xdc, 1, 0);
        self.eri_mod(0xdc, 0, 1);
        self.eri_mod(0xdc, 0, 0x001c);
        self.eri_write(0x5f0, 3, 0x4f87);
        self.w32(MISC, self.r32(MISC) & !(1 << 19));
        self.eri_write(0xc0, 3, 0);
        self.eri_write(0xb8, 3, 0);
        self.mod8(DLLPR, 1 << 6 | 1 << 7, 0);
        self.mod8(MISC_1, 1 << 6, 0);
        self.eri_mod(0x1b0, 1 << 12 | 3, 0);
        self.mod8(CONFIG3, 1 << 1, 0);
        // 1 ms の数えかたを、焼かれた速さから
        let saw = self.phy_read(0xc42 << 4 | 6) as u32 & 0x3fff;
        if saw > 0 {
            self.ocp_mod(0xd412, 0x0fff, (16_000_000 / saw) as u16 & 0x0fff);
        }
        self.ocp_mod(0xe056, 0x00f0, 0x0070);
        self.ocp_mod(0xe052, 0x6000, 0x8008);
        self.ocp_mod(0xe0d6, 0x01ff, 0x017f);
        self.ocp_mod(0xd420, 0x0fff, 0x047f);
        for (a, v) in [(0xe63e, 1), (0xe63e, 0), (0xc094, 0), (0xc09e, 0)] {
            self.ocp_write(a, v);
        }
        // 割り込みをまとめない
        w16(self.regs + INTR_MITIGATE, 0);
        // L1 から起きるきっかけ
        self.ocp_mod(0xc0ac, 0, 0x1f80);
        // 長さでは落とさない (2 KiB より大きいものは descriptor をまたぐので、recv が捨てる)
        w16(self.regs + RX_MAX_SIZE, 0x4000);
        for (o, p) in [(TX_DESC, self.tx), (RX_DESC, self.rx)] {
            let pa = v2p(p as usize) as u64;
            self.w32(o + 4, (pa >> 32) as u32);
            self.w32(o, pa as u32);
        }
        self.w8(CFG9346, 0);
        // 受けはじめる前にも (Linux は rtl_init_one で): descriptor をまとめて読むかどうかが走っているあいだに変わると、まとめの 2 つめからの
        // 番地と輪の終わりを読みちがえる。届いたフレームの中身は 0 で、輪のとなりのページにも受けた印を書いてしまう。Windows は切ったまま残す
        self.w32(RX_CONFIG, RX_BASE);
        self.r8(CHIP_CMD);
        self.w8(CHIP_CMD, CMD_TX | CMD_RX);
        self.w32(RX_CONFIG, RX_BASE);
        // 区切りなしの DMA、フレームのあいだは決まりどおり、FIFO は自動
        self.w32(TX_CONFIG, 7 << 8 | 3 << 24 | 1 << 7);
        self.rx_mode();
        w16(self.regs + INTR_MASK, EVENTS);
    }

    fn rx_mode(&self) {
        self.w32(MAR0 + 4, self.filter[1]);
        self.w32(MAR0, self.filter[0]);
        self.w32(RX_CONFIG, self.r32(RX_CONFIG) & !0xf | self.accept);
    }

    /// 受ける入れ物 k を装置に
    fn give_rx(&self, k: usize) {
        let d = unsafe { self.rx.add(k) };
        unsafe {
            (&raw mut (*d).addr).write_volatile(v2p(self.rx_bufs[k] as usize) as u64);
            (&raw mut (*d).opts2).write_volatile(0);
        }
        crate::arch::wmb();
        let end = if k == NRX - 1 { RING_END } else { 0 };
        unsafe { (&raw mut (*d).opts1).write_volatile(OWN | end | BUF as u32) };
    }

    fn reclaim(&mut self) {
        let mut any = false;
        while self.tx_done != self.tx_at {
            if unsafe { (&raw const (*self.tx.add(self.tx_done % NTX)).opts1).read_volatile() } & OWN != 0 {
                break;
            }
            self.tx_done += 1;
            any = true;
        }
        if any {
            self.tx_since = crate::timer::uptime_ns();
            // 続けて出した知らせは取りこぼすことがある: 残っていればもう一度 (Linux の rtl_tx)
            if self.tx_done != self.tx_at {
                self.w8(TX_POLL, NPQ);
            }
        }
    }
}

impl Nic for R8169 {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn irq(&self) -> Option<u32> {
        Some(self.irq)
    }

    fn parent(&self) -> Parent {
        Parent::Pci(self.pci)
    }

    fn link(&self) -> bool {
        self.r8(PHY_STATUS) & 2 != 0
    }

    fn speed(&self) -> Option<(u32, bool)> {
        let s = self.r8(PHY_STATUS);
        (s & 2 != 0).then_some((if s & 0x10 != 0 { 1000 } else if s & 8 != 0 { 100 } else { 10 }, s & 0x11 != 0))
    }

    /// 来たら止める (net::poll のあとで intr_done がまた入れる)。リンクが変わったら true
    fn intr(&mut self) -> bool {
        let s = r16(self.regs + INTR_STATUS);
        if s == 0xffff || s & EVENTS == 0 {
            return false;
        }
        w16(self.regs + INTR_MASK, 0);
        w16(self.regs + INTR_STATUS, s);
        self.reclaim();
        s & LINK_CHG != 0
    }

    fn intr_done(&mut self) {
        // 止めているあいだに来ていれば、入れたときに割り込みが出る
        w16(self.regs + INTR_MASK, EVENTS);
    }

    fn recv(&mut self) -> Option<Vec<u8>> {
        loop {
            let k = self.rx_at % NRX;
            let s = unsafe { (&raw const (*self.rx.add(k)).opts1).read_volatile() };
            if s & OWN != 0 {
                return None;
            }
            crate::arch::dma_rmb();
            // 終わりの 4 バイトは FCS
            let len = (s as usize & 0x3fff).saturating_sub(4);
            let ok = s & RX_ERROR == 0 && s & WHOLE == WHOLE && (14..=BUF).contains(&len);
            let f = ok.then(|| unsafe { core::slice::from_raw_parts(self.rx_bufs[k], len) }.to_vec());
            self.give_rx(k);
            self.rx_at += 1;
            if f.is_some() {
                return f;
            }
        }
    }

    fn can_send(&mut self) -> bool {
        self.reclaim();
        if self.tx_at - self.tx_done < NTX {
            return true;
        }
        // 5 秒ひとつも出ていかなければ起こしなおす (Linux の ndo_tx_timeout)
        if self.link() && crate::timer::uptime_ns() - self.tx_since > 5_000_000_000 {
            println!("r8169: transmit timed out, resetting the chip");
            self.stop();
            self.start();
            return true;
        }
        false
    }

    fn send(&mut self, f: &[u8]) {
        let k = self.tx_at % NTX;
        if self.tx_at == self.tx_done {
            self.tx_since = crate::timer::uptime_ns();
        }
        let n = f.len().min(BUF);
        // いちばん短いフレームは 60 バイト (FCS のほか)
        let len = n.max(60);
        unsafe {
            let b = self.tx_bufs[k];
            core::ptr::copy_nonoverlapping(f.as_ptr(), b, n);
            core::ptr::write_bytes(b.add(n), 0, len - n);
            let d = self.tx.add(k);
            (&raw mut (*d).addr).write_volatile(v2p(b as usize) as u64);
            (&raw mut (*d).opts2).write_volatile(0);
            crate::arch::wmb();
            let end = if k == NTX - 1 { RING_END } else { 0 };
            (&raw mut (*d).opts1).write_volatile(OWN | end | WHOLE | len as u32);
        }
        self.tx_at += 1;
        crate::arch::wmb();
        self.w8(TX_POLL, NPQ);
    }

    /// Linux の rtl_set_rx_mode: マルチキャストは番地の CRC の上の 6 ビットの表で
    fn set_rx_mode(&mut self, promisc: bool, allmulti: bool, mc: &[[u8; 6]]) {
        self.accept = ACCEPT_BROADCAST | ACCEPT_MINE | if promisc { ACCEPT_ALL } else { 0 } | if allmulti || !mc.is_empty() { ACCEPT_MULTICAST } else { 0 };
        let mut t = [0u32; 2];
        for m in mc {
            let mut crc = !0u32;
            for b in m.iter().flat_map(|b| (0..8).map(move |k| *b >> k & 1)) {
                crc = crc << 1 ^ if crc >> 31 != b as u32 { 0x04c1_1db7 } else { 0 };
            }
            t[(crc >> 31) as usize] |= 1 << (crc >> 26 & 31);
        }
        self.filter = if allmulti { [!0; 2] } else { [t[1].swap_bytes(), t[0].swap_bytes()] };
        self.rx_mode();
    }
}
