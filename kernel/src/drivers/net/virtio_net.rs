// virtio-net。受信用に 16 個のバッファを置いておき、送信は空いた記述子を使う。Linux の virtio_net と同じ機能を話しあう:
// STATUS (リンクの上がり下がりを設定の status に。変われば設定の変化の割り込み)、制御の列 (CTRL_VQ: 受けるフレームの
// 選びかた (CTRL_RX の promisc / allmulti と MAC の表)、MAC の番地 (CTRL_MAC_ADDR)、VLAN の表 (CTRL_VLAN)、
// GUEST_OFFLOADS)、GUEST_ANNOUNCE (status の ANNOUNCE で、まわりへ知らせるよう頼まれる: 知らせたら ACK)、MRG_RXBUF
// (フレームがいくつかの入れ物にまたがれば、頭の num_buffers がその数)
use crate::kalloc;
use crate::memlayout::{PGSIZE, v2p};
use crate::net::{Nic, Parent};
use crate::virtio::{self, DESC_NEXT, DESC_WRITE, Mmio, Queue};
use alloc::boxed::Box;
use alloc::vec::Vec;

const DEVICE_NET: u32 = 1;
const F_CTRL_GUEST_OFFLOADS: u64 = 1 << 2;
const F_MAC: u64 = 1 << 5;
const F_MRG_RXBUF: u64 = 1 << 15;
const F_STATUS: u64 = 1 << 16;
const F_CTRL_VQ: u64 = 1 << 17;
const F_CTRL_RX: u64 = 1 << 18;
const F_CTRL_VLAN: u64 = 1 << 19;
const F_GUEST_ANNOUNCE: u64 = 1 << 21;
const F_CTRL_MAC_ADDR: u64 = 1 << 23;
/// 制御の列がなければ話しあわないもの (Linux の virtnet_validate_features)
const NEEDS_CTRL: u64 = F_CTRL_RX | F_CTRL_VLAN | F_GUEST_ANNOUNCE | F_CTRL_MAC_ADDR | F_CTRL_GUEST_OFFLOADS;
const WANT: u64 = F_MAC | F_MRG_RXBUF | F_STATUS | F_CTRL_VQ | NEEDS_CTRL;

const RX: u32 = 0;
const TX: u32 = 1;
/// 制御の列 (MQ がないので 2 番)
const CTRL: u32 = 2;
const QSIZE: usize = 16;
const CTRL_QSIZE: usize = 4;
const BUF: usize = 2048;
/// struct virtio_net_hdr (VERSION_1 では num_buffers までの 12 バイト)
const HDR: usize = 12;
/// 設定の status (mac の 6 バイトのうしろ)
const CFG_STATUS: usize = 6;
const S_LINK_UP: u16 = 1;
const S_ANNOUNCE: u16 = 2;

// 制御の命令 (class と command。答えは VIRTIO_NET_OK (0) か ERR (1))
const CLASS_RX: u8 = 0;
const RX_PROMISC: u8 = 0;
const RX_ALLMULTI: u8 = 1;
const CLASS_MAC: u8 = 1;
const MAC_TABLE_SET: u8 = 0;
const CLASS_ANNOUNCE: u8 = 3;
const ANNOUNCE_ACK: u8 = 0;

struct VirtioNet {
    mmio: Mmio,
    mac: [u8; 6],
    feats: u64,
    rx: Queue,
    tx: Queue,
    /// 制御の列 (CTRL_VQ がないか、答えが来なくなったら None)
    ctrl: Option<Queue>,
    /// 制御の命令を書くページ (頭と中身。終わりの 1 バイトに答え)
    ctrl_buf: *mut u8,
    rx_bufs: Vec<*mut u8>,
    tx_bufs: Vec<*mut u8>,
    tx_free: Vec<u16>,
}

fn bufs(n: usize) -> Option<Vec<*mut u8>> {
    let mut v = Vec::with_capacity(n);
    for _ in 0..n.div_ceil(PGSIZE / BUF) {
        let p = kalloc::alloc()?;
        for k in 0..PGSIZE / BUF {
            if v.len() < n {
                v.push(unsafe { p.add(k * BUF) });
            }
        }
    }
    Some(v)
}

/// 見つけて起こす
pub fn probe() -> Option<Box<dyn Nic>> {
    VirtioNet::probe().map(|n| Box::new(n) as Box<dyn Nic>)
}

impl VirtioNet {
    fn probe() -> Option<VirtioNet> {
        let (mut mmio, mut feats) = virtio::probe(DEVICE_NET, WANT)?;
        if feats & F_CTRL_VQ == 0 && feats & NEEDS_CTRL != 0 {
            (mmio, feats) = virtio::probe(DEVICE_NET, WANT & !NEEDS_CTRL)?;
        }
        let mut mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        if feats & F_MAC != 0 {
            for (i, m) in mac.iter_mut().enumerate() {
                *m = mmio.config8(i);
            }
        }
        let rx = Queue::new(&mmio, RX, QSIZE)?;
        let tx = Queue::new(&mmio, TX, QSIZE)?;
        let ctrl = if feats & F_CTRL_VQ != 0 { Some(Queue::new(&mmio, CTRL, CTRL_QSIZE)?) } else { None };
        let ctrl_buf = kalloc::alloc()?;
        let (rx_bufs, tx_bufs) = (bufs(QSIZE)?, bufs(QSIZE)?);
        let mut n = VirtioNet { mmio, mac, feats, rx, tx, ctrl, ctrl_buf, rx_bufs, tx_bufs, tx_free: (0..QSIZE as u16).collect() };
        virtio::ready(&n.mmio);
        for i in 0..QSIZE {
            n.post_rx(i as u16);
        }
        n.rx.notify(&n.mmio);
        Some(n)
    }

    /// 設定の status (STATUS がなければ、いつもリンクが上がっている: Linux の virtnet_probe)
    fn status(&self) -> u16 {
        if self.feats & F_STATUS != 0 { self.mmio.config16(CFG_STATUS) } else { S_LINK_UP }
    }

    fn post_rx(&mut self, i: u16) {
        let addr = v2p(self.rx_bufs[i as usize] as usize) as u64;
        *self.rx.desc(i as usize) = virtio::Desc { addr, len: BUF as u32, flags: DESC_WRITE, next: 0 };
        self.rx.push(i);
    }

    /// 受けた入れ物 id の中身 (from から len まで) を写して、入れ物はまた置く
    fn take_rx(&mut self, id: u16, len: u32, from: usize) -> (Vec<u8>, u16) {
        let len = (len as usize).min(BUF);
        let buf = unsafe { core::slice::from_raw_parts(self.rx_bufs[id as usize], len) };
        let n = if from == HDR && self.feats & F_MRG_RXBUF != 0 && len >= HDR { u16::from_le_bytes([buf[10], buf[11]]) } else { 1 };
        let data = buf.get(from..).unwrap_or(&[]).to_vec();
        self.post_rx(id);
        (data, n)
    }

    fn reclaim(&mut self) {
        while let Some((id, _)) = self.tx.pop_used() {
            self.tx_free.push(id);
        }
    }

    /// 制御の列で命令を 1 つ送り、答えを回って待つ (Linux の virtnet_send_command。命令は装置がすぐ答える)。
    /// 答えが VIRTIO_NET_OK なら true。1 秒たっても答えがなければ、それからは制御の列を使わない
    fn command(&mut self, class: u8, cmd: u8, data: &[u8]) -> bool {
        let Some(q) = self.ctrl.as_mut() else { return false };
        let (n, ack) = (2 + data.len(), PGSIZE - 1);
        if n > ack {
            return false;
        }
        let buf = unsafe { core::slice::from_raw_parts_mut(self.ctrl_buf, PGSIZE) };
        buf[0] = class;
        buf[1] = cmd;
        buf[2..n].copy_from_slice(data);
        buf[ack] = 0xff;
        let pa = v2p(self.ctrl_buf as usize) as u64;
        *q.desc(0) = virtio::Desc { addr: pa, len: n as u32, flags: DESC_NEXT, next: 1 };
        *q.desc(1) = virtio::Desc { addr: pa + ack as u64, len: 1, flags: DESC_WRITE, next: 0 };
        q.push(0);
        q.notify(&self.mmio);
        let end = crate::timer::uptime_ns() + 1_000_000_000;
        while q.pop_used().is_none() {
            if crate::timer::uptime_ns() > end {
                println!("virtio-net: no answer to control command {}.{}", class, cmd);
                self.ctrl = None;
                return false;
            }
            core::hint::spin_loop();
        }
        unsafe { core::ptr::read_volatile(self.ctrl_buf.add(ack)) == 0 }
    }
}

impl Nic for VirtioNet {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn irq(&self) -> Option<u32> {
        Some(self.mmio.irq)
    }

    fn parent(&self) -> Parent {
        Parent::Virtio(virtio::index_of(self.mmio.base))
    }

    fn link(&self) -> bool {
        self.status() & S_LINK_UP != 0
    }

    /// ISR の 2 は設定の変化 (virtio-pci の MSI-X でも QEMU は立てる)
    fn intr(&mut self) -> bool {
        self.mmio.ack() & 2 != 0
    }

    /// 届いたフレームを 1 つ (MRG_RXBUF なら、はじめの入れ物の頭の num_buffers こをつなぐ: 2 つめからは頭がない)
    fn recv(&mut self) -> Option<Vec<u8>> {
        let (id, len) = self.rx.pop_used()?;
        let (mut frame, n) = self.take_rx(id, len, HDR);
        for _ in 1..n {
            let Some((id, len)) = self.rx.pop_used() else { break };
            frame.extend_from_slice(&self.take_rx(id, len, 0).0);
        }
        self.rx.notify(&self.mmio);
        Some(frame)
    }

    fn can_send(&mut self) -> bool {
        self.reclaim();
        !self.tx_free.is_empty()
    }

    fn send(&mut self, f: &[u8]) {
        self.reclaim();
        let id = self.tx_free.pop().expect("virtio-net: no tx buffer");
        let len = f.len().min(BUF - HDR);
        let buf = unsafe { core::slice::from_raw_parts_mut(self.tx_bufs[id as usize], HDR + len) };
        buf[..HDR].fill(0);
        buf[HDR..].copy_from_slice(&f[..len]);
        let addr = v2p(buf.as_ptr() as usize) as u64;
        *self.tx.desc(id as usize) = virtio::Desc { addr, len: (HDR + len) as u32, flags: 0, next: 0 };
        self.tx.push(id);
        self.tx.notify(&self.mmio);
    }

    /// 受けるフレームの選びかた (Linux の virtnet_rx_mode_work): promisc と allmulti、MAC の表 (ユニキャストの
    /// ほかの番地はなし、マルチキャストの番地)。CTRL_RX がなければ何もしない (装置は promisc のまま)
    fn set_rx_mode(&mut self, promisc: bool, allmulti: bool, mc: &[[u8; 6]]) {
        if self.feats & F_CTRL_RX == 0 {
            return;
        }
        if !self.command(CLASS_RX, RX_PROMISC, &[promisc as u8]) {
            println!("virtio-net: failed to {} promisc mode", if promisc { "enable" } else { "disable" });
        }
        if !self.command(CLASS_RX, RX_ALLMULTI, &[allmulti as u8]) {
            println!("virtio-net: failed to {} allmulti mode", if allmulti { "enable" } else { "disable" });
        }
        // struct virtio_net_ctrl_mac が 2 つ (entries と macs): ユニキャスト、マルチキャストの順
        let mut d = Vec::with_capacity(8 + 6 * mc.len());
        for t in [&[], mc] {
            d.extend_from_slice(&(t.len() as u32).to_le_bytes());
            t.iter().for_each(|m| d.extend_from_slice(m));
        }
        if !self.command(CLASS_MAC, MAC_TABLE_SET, &d) {
            println!("virtio-net: failed to set MAC filter table");
        }
    }

    fn announce(&self) -> bool {
        self.status() & S_ANNOUNCE != 0
    }

    /// まわりへ知らせ終わった (Linux の virtnet_ack_link_announce)
    fn ack_announce(&mut self) {
        if self.feats & F_GUEST_ANNOUNCE != 0 && !self.command(CLASS_ANNOUNCE, ANNOUNCE_ACK, &[]) {
            println!("virtio-net: failed to ack link announce");
        }
    }
}
