// USB の有線 LAN の ASIX AX88772、AX88772A、AX88772B (Linux の drivers/net/usb/asix_devices.c、asix_common.c と usbnet.c、
// PHY は drivers/net/phy/ax88796b.c): 100 Mbps の USB 2.0 のイーサネットのアダプタで、つなぐと eth0 になる (net.rs の attach)。
//   つかむ     usb.rs が数えた装置の、IDS の番号のもの。1 つだけで、もう eth0 があればつかまない。つかむのも、リンクを見るのも
//              カーネルの thread の asix で (Linux の usb_hub_wq と、phylib の仕事と、usbnet の kevent): 装置のレジスタは
//              制御転送でしか読み書きできないので、眠って待つ
//   フレーム   bulk の IN は、長さの頭 (4 バイト: 下の 11 ビットが長さ、上の半分はその裏返し) とフレームが、2 バイトにそろえて
//              続くひとつの流れ。2048 バイトずつの転送 (RX_URBS 個をいつも出しておく) で受け、転送の切れめは、フレームの
//              とちゅうでも、頭のとちゅうでもよい (Linux の asix_rx_fixup_internal)。OUT は 1 つの転送に 1 つのフレームで、
//              長さ 0 のパケットがいらないように、最大のパケットの倍数なら 4 バイト足す
//   リンク     PHY (中のもの) のレジスタを 1 秒ごとに読む (Linux の phy_state_machine)。割り込みの端点は、リンクが変わったときだけ
//              知らせるので、来たらすぐ読む。決まった速さを MAC の medium mode に書く。切れたら PHY をリセットして、はじめから
//              決めなおす (相手のできることのレジスタが古いまま残る: asix_ax88772a_link_change_notify)
//   待つとき   終わった転送は done が印をつけるだけ (コントローラの中から呼ばれるので、次を出せない)。usb.rs がそのあとで bottom を
//              呼び、net.rs の intr から受けとって、また出す。止まった端点は thread が CLEAR_FEATURE でもどす。ほかの
//              エラーは 125 ms 待つ (usbnet の THROTTLE_JIFFIES)
// モジュール asix (modprobe asix)。抜いたら remove (Linux の usbnet_disconnect)。まだ: 外の PHY (PHY の番地が 0x10 でないもの)、
// AX88172 と AX88178、止めて眠ること (suspend)、オートネゴシエーションをしない設定 (ethtool)、VLAN
use crate::cell::Bkl;
use crate::net::{self, Nic, Parent};
use crate::usb::{self, Urb};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const EIO: i64 = 5;
const ENOMEM: i64 = 12;
const ENODEV: i64 = 19;
const EPIPE: i64 = 32;
const ENOENT: i64 = 2;
const EOPNOTSUPP: i64 = 95;
const ESHUTDOWN: i64 = 108;
const ETIMEDOUT: i64 = 110;
const EBUSY: i64 = 16;

const PAGE: usize = crate::memlayout::PGSIZE;
const MS: u64 = 1_000_000;

/// 番号 (vendor、product) と、番地を EEPROM から読むか (Linux の FLAG_EEPROM_MAC: ax88772b_info)
const IDS: [(u16, u16, bool); 12] = [
    (0x0b95, 0x7720, false),
    (0x13b1, 0x0018, false),
    (0x1557, 0x7720, false),
    (0x07d1, 0x3c05, false),
    (0x2001, 0x3c05, false),
    (0x2001, 0x1a02, false),
    (0x05ac, 0x1402, false),
    (0x0b95, 0x772a, false),
    (0x0db0, 0xa877, false),
    (0x17ef, 0x7203, true),
    (0x0b95, 0x772b, true),
    (0x0b95, 0x7e2b, true),
];

// vendor の要求 (Linux の AX_CMD_*)
const SET_SW_MII: u8 = 0x06;
const READ_MII: u8 = 0x07;
const WRITE_MII: u8 = 0x08;
const STATMNGSTS: u8 = 0x09;
const SET_HW_MII: u8 = 0x0a;
const READ_EEPROM: u8 = 0x0b;
const READ_RX_CTL: u8 = 0x0f;
const WRITE_RX_CTL: u8 = 0x10;
const WRITE_IPG: u8 = 0x12;
const READ_NODE_ID: u8 = 0x13;
const WRITE_NODE_ID: u8 = 0x14;
const WRITE_MULTI_FILTER: u8 = 0x16;
const READ_PHY_ID: u8 = 0x19;
const READ_MEDIUM: u8 = 0x1a;
const WRITE_MEDIUM: u8 = 0x1b;
const WRITE_GPIOS: u8 = 0x1f;
const SW_RESET: u8 = 0x20;
const SW_PHY_SELECT: u8 = 0x22;
const QCTCTRL: u8 = 0x2a;

/// STATMNGSTS: チップの種類と、MII をこちらが使えるか
const CHIPCODE: u8 = 0x70;
const HOST_EN: u8 = 1;
const AX88772: u8 = 0x00;
const AX88772A: u8 = 0x10;
const AX88772B: u8 = 0x20;

const GPIO_RSE: u16 = 0x80;
const GPIO_GPO2: u16 = 0x20;
const GPIO_GPO2EN: u16 = 0x10;
/// SW_RESET: 中の PHY のリセットをとく、電源を切る、外の PHY のリセットをとく
const IPRL: u16 = 0x20;
const IPPD: u16 = 0x40;
const PRL: u16 = 0x08;
/// 中の PHY の番地
const EMBD_PHY: u8 = 0x10;
const PHYSEL_PSEL: u16 = 0x01;
const PHYSEL_SSEN: u16 = 0x10;

// medium mode
const M_PS: u16 = 0x200;
const M_RE: u16 = 0x100;
const M_TFC: u16 = 0x20;
const M_RFC: u16 = 0x10;
const M_AC: u16 = 0x04;
const M_FD: u16 = 0x02;
const MEDIUM_DEFAULT: u16 = M_FD | M_PS | M_AC | M_RE;

// RX_CTL: 動かす、ブロードキャスト、マルチキャスト (表で)、みなのマルチキャスト、なんでも
const RX_SO: u16 = 0x80;
const RX_AB: u16 = 0x08;
const RX_AM: u16 = 0x10;
const RX_AMALL: u16 = 0x02;
const RX_PRO: u16 = 0x01;
/// 表で選ぶ組の数の上限 (AX_MAX_MCAST)
const MAX_MCAST: usize = 64;

// PHY のレジスタ (MII_BMCR ほか)
const BMCR: u16 = 0;
const BMSR: u16 = 1;
const PHYSID1: u16 = 2;
const PHYSID2: u16 = 3;
const ANAR: u16 = 4;
const LPA: u16 = 5;
const BMCR_RESET: u16 = 0x8000;
const BMCR_SPEED100: u16 = 0x2000;
const BMCR_ANENABLE: u16 = 0x1000;
const BMCR_ISOLATE: u16 = 0x400;
const BMCR_ANRESTART: u16 = 0x200;
const BMCR_FULLDPLX: u16 = 0x100;
const BMSR_ANEGCOMPLETE: u16 = 0x20;
const BMSR_LSTATUS: u16 = 0x04;
/// できること: 10 と 100 の半二重と全二重、PAUSE (両向きと片向き)。AN の 802.3 の印 (1)
const ADV_10H: u16 = 0x20;
const ADV_10F: u16 = 0x40;
const ADV_100H: u16 = 0x80;
const ADV_100F: u16 = 0x100;
const ADV_PAUSE: u16 = 0x400;
const ADV_ASYM: u16 = 0x800;
const ADVERTISE: u16 = 1 | ADV_10H | ADV_10F | ADV_100H | ADV_100F | ADV_PAUSE | ADV_ASYM;
/// AX88772A の中の PHY (リンクが切れたらリセットするもの)
const PHY_AX88772A: u32 = 0x003b_1861;

/// 受ける転送の大きさと数 (usbnet の rx_urb_size と、HS の rx_qlen。HS より遅ければ 4)、送る転送の数
const RX_SIZE: usize = 2048;
const RX_URBS: usize = 44;
const TX_SIZE: usize = 2048;
const TX_URBS: usize = 32;
/// フレームの長さの上限 (MTU と Ethernet と VLAN の頭)
const FRAME_MAX: usize = 1500 + 14 + 4;
/// 制御転送の時間切れ (USB_CTRL_GET_TIMEOUT)、エラーのあとで待つ長さ、PHY を読む間
const CTRL_MS: u64 = 5_000;
const THROTTLE_MS: u64 = 125;
const PHY_MS: u64 = 1_000;

/// 端点の番地と、descriptor の bmAttributes、wMaxPacketSize、bInterval
type Ep = (u8, (u8, u16, u8));

/// 出す転送の入れ物 (ページの半分)
struct Buf {
    page: *mut u8,
    off: usize,
    /// 出ている転送の番号 (0 は出ていない)
    id: u64,
}

impl Buf {
    fn ptr(&self) -> *mut u8 {
        unsafe { self.page.add(self.off) }
    }

    fn seg(&self, len: usize) -> [usb::Seg; 1] {
        [(crate::memlayout::v2p(self.ptr() as usize) as u64, len)]
    }
}

/// 受けた流れを、どこまで読んだか (Linux の struct asix_rx_fixup_info)
#[derive(Default)]
struct Stream {
    /// いまのフレームの残り
    left: usize,
    /// 転送の切れめで分かれた頭の、はじめの 2 バイト
    head: Option<u16>,
    frame: Vec<u8>,
}

impl Stream {
    /// 転送 1 つぶんを読み、そろったフレームを out へ。流れがずれていれば false (続きは次の転送のはじめの頭から)
    fn feed(&mut self, b: &[u8], out: &mut VecDeque<Vec<u8>>) -> bool {
        let word = |o: usize| b[o] as u32 | (b[o + 1] as u32) << 8;
        let size = |h: u32| Some((h & 0x7ff) as usize).filter(|&n| n as u32 == !h >> 16 & 0x7ff);
        // フレームの続きから始まるなら、そのあとの頭がおかしくないか
        if self.left > 0 && self.left + 4 <= b.len() {
            let o = (self.left + 1) & !1;
            if o + 4 <= b.len() && size(word(o) | word(o + 2) << 16).is_none() {
                return self.lost();
            }
        }
        let mut o = 0;
        while o + 2 <= b.len() {
            if self.left == 0 {
                let h = match self.head.take() {
                    Some(lo) => {
                        o += 2;
                        lo as u32 | word(o - 2) << 16
                    }
                    None if b.len() - o < 4 => {
                        self.head = Some(word(o) as u16);
                        o += 2;
                        break;
                    }
                    None => {
                        o += 4;
                        word(o - 4) | word(o - 2) << 16
                    }
                };
                let Some(n) = size(h).filter(|&n| n <= FRAME_MAX) else { return self.lost() };
                self.left = n;
                self.frame = Vec::with_capacity(n);
            }
            let n = self.left.min(b.len() - o);
            self.frame.extend_from_slice(&b[o..o + n]);
            self.left -= n;
            if self.left == 0 && self.frame.len() >= 14 {
                out.push_back(core::mem::take(&mut self.frame));
            }
            o += (n + 1) & !1;
        }
        o >= b.len() || self.lost()
    }

    fn lost(&mut self) -> bool {
        *self = Stream::default();
        false
    }
}

/// つかんだ装置
struct Asix {
    /// バスと装置 (usb.rs の buses の番号)、口の番号。抜き差しを見わける通し番号
    b: u8,
    d: u8,
    iface: u8,
    serial: u64,
    eps: Eps,
    mac: [u8; 6],
    chip: u8,
    /// PHY の番地と種類 (PHYSID1 と PHYSID2)
    phy: u8,
    phy_id: u32,
    /// リンク (速さと全二重か) と、net.rs に知らせていない変化
    link: Option<(u32, bool)>,
    changed: bool,
    rx: Vec<Buf>,
    tx: Vec<Buf>,
    intr: Buf,
    /// 終わった受けの転送 (rx の番号、状態、長さ)、出していない入れ物
    rx_done: VecDeque<(usize, i32, usize)>,
    rx_idle: Vec<usize>,
    stream: Stream,
    frames: VecDeque<Vec<u8>>,
    /// 止まった端点 (IN、OUT)。エラーのあとで、いつまで出さないか (uptime_ns)
    halt: [bool; 2],
    pause: u64,
    /// 割り込みの端点から、リンクが変わったと言ってきた
    kicked: bool,
    /// 受けかた (RX_CTL と、マルチキャストの表): してほしいものと、書いたもの
    want: (u16, [u8; 8]),
    mode: (u16, [u8; 8]),
    /// 動いているか (つかんでいるとちゅうは false)
    up: bool,
}

#[derive(Clone, Copy)]
struct Eps {
    input: Ep,
    output: Ep,
    intr: Ep,
}

static DEV: Bkl<Option<Asix>> = Bkl::new(None);
/// つかめなかった装置 (抜くまでは、もうためさない)
static REFUSED: Bkl<Vec<(u8, u8)>> = Bkl::new(Vec::new());
/// 待っている制御転送 (番号と、終わっていれば状態と長さ) と、その中身のページ
static CTL: Bkl<Option<(u64, Option<(i32, usize)>)>> = Bkl::new(None);
static CTL_PAGE: Bkl<Option<usize>> = Bkl::new(None);
/// 転送の番号 (usbfs は 1 から、usbstor は 1 << 62 から)
static NEXT: AtomicU64 = AtomicU64::new(1 << 61);
static GEN: AtomicU64 = AtomicU64::new(1);
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// 終わった転送があるので、bottom で net.rs に
static PENDING: AtomicBool = AtomicBool::new(false);

fn chan() -> usize {
    &NEXT as *const _ as usize
}

fn now_ns() -> u64 {
    crate::timer::uptime_ns()
}

/// モジュール asix を読みこんだ: USB のコントローラを起こして、装置を探す (あとからつないだものも)
pub fn init() -> bool {
    if !usb::init() {
        return false;
    }
    if !ACTIVE.swap(true, Ordering::AcqRel) && crate::proc::kthread(b"asix", thread).is_none() {
        ACTIVE.store(false, Ordering::Relaxed);
        return false;
    }
    true
}

/// 装置がつながった (usb.rs の usb-hub が数えたあと)
pub fn added() {
    if ACTIVE.load(Ordering::Relaxed) {
        crate::proc::wakeup(chan());
    }
}

/// その口をつかんでいるか (sysusb.rs の口のドライバと、usbfs)
pub fn claimed(b: u8, d: u8, ifnum: u8) -> bool {
    DEV.get().as_ref().is_some_and(|a| (a.b, a.d, a.iface) == (b, d, ifnum))
}

/// 外した装置 (usb.rs の disconnect から。Linux の usbnet_disconnect): eth0 を消し、出ている転送をとりやめてから、
/// ページを返す
pub fn remove(b: u8, d: u8) {
    REFUSED.get().retain(|x| *x != (b, d));
    if !DEV.get().as_ref().is_some_and(|a| (a.b, a.d) == (b, d)) {
        return;
    }
    net::detach();
    if let Some((id, None)) = *CTL.get() {
        usb::cancel(id);
    }
    release();
    // 待っている thread は、装置がなくなったのを見る
    crate::proc::wakeup(chan());
}

/// 出ている転送をみなとりやめて、ページを返す
fn release() {
    let Some(a) = DEV.get().as_mut() else { return };
    a.up = false;
    let ids: Vec<u64> = a.rx.iter().chain(&a.tx).chain([&a.intr]).map(|x| x.id).filter(|&i| i != 0).collect();
    for id in ids {
        usb::cancel(id);
    }
    if let Some(a) = DEV.get().take() {
        let mut pages: Vec<*mut u8> = a.rx.iter().chain(&a.tx).chain([&a.intr]).filter(|x| x.off == 0 && !x.page.is_null()).map(|x| x.page).collect();
        pages.dedup();
        for p in pages {
            crate::kalloc::free(p);
        }
    }
}

/// 転送が終わった (コントローラの中から呼ばれるので、印をつけるだけ)
fn done(id: u64, status: i32, actual: usize) {
    if let Some(c) = CTL.get().as_mut().filter(|c| c.0 == id) {
        c.1 = Some((status, actual));
        crate::proc::wakeup(chan());
        return;
    }
    let Some(a) = DEV.get().as_mut() else { return };
    let gone = matches!(-(status as i64), ENOENT | ESHUTDOWN | ENODEV);
    if a.intr.id == id {
        a.intr.id = 0;
        // 知らせの 3 バイト目の下のビットがリンク (struct ax88172_int_data)
        if status == 0 && actual >= 8 && (unsafe { a.intr.ptr().add(2).read_volatile() } & 1 != 0) != a.link.is_some() {
            a.kicked = true;
        }
        if !gone {
            crate::proc::wakeup(chan());
        }
        return;
    }
    if let Some(k) = a.rx.iter().position(|x| x.id == id) {
        a.rx[k].id = 0;
        a.rx_done.push_back((k, status, actual));
    } else if let Some(t) = a.tx.iter_mut().find(|x| x.id == id) {
        t.id = 0;
        if status != 0 && !gone {
            a.failed(1, status);
        }
    } else {
        return;
    }
    if !gone {
        PENDING.store(true, Ordering::Release);
    }
}

/// コントローラのイベントを読んだあと (usb.rs の割り込みとタイマから): 終わった転送があれば net.rs に
pub fn bottom() {
    if PENDING.load(Ordering::Acquire) && PENDING.swap(false, Ordering::AcqRel) {
        net::intr();
    }
}

impl Asix {
    /// bulk の転送がしくじった (way: 0 は IN、1 は OUT): 止まった端点は thread がもどす。ほかはしばらく出さない
    fn failed(&mut self, way: usize, status: i32) {
        if status as i64 == -EPIPE {
            self.halt[way] = true;
        } else {
            self.pause = now_ns() + THROTTLE_MS * MS;
        }
        crate::proc::wakeup(chan());
    }

    /// いま bulk の転送を出してよいか
    fn open(&self, way: usize) -> bool {
        self.up && !self.halt[way] && (self.pause == 0 || now_ns() >= self.pause)
    }

    /// 空いている受けの入れ物を出す
    fn refill(&mut self) {
        while self.open(0) {
            let Some(k) = self.rx_idle.pop() else { return };
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            self.rx[k].id = id;
            let ep = self.eps.input;
            if usb::submit(self.b, self.d, &Urb { id, done, ep: ep.0, desc: ep.1, setup: None, len: RX_SIZE, zero: false }, &self.rx[k].seg(RX_SIZE)).is_err() {
                self.rx[k].id = 0;
                self.rx_idle.push(k);
                self.pause = now_ns() + THROTTLE_MS * MS;
                crate::proc::wakeup(chan());
            }
        }
    }

    /// 割り込みの端点の受けを出す
    fn listen(&mut self) {
        if self.intr.id != 0 || !self.up {
            return;
        }
        let (id, ep) = (NEXT.fetch_add(1, Ordering::Relaxed), self.eps.intr);
        self.intr.id = id;
        if usb::submit(self.b, self.d, &Urb { id, done, ep: ep.0, desc: ep.1, setup: None, len: 8, zero: false }, &self.intr.seg(8)).is_err() {
            self.intr.id = 0;
        }
    }
}

// ---- net.rs の口 ----

/// net.rs に渡すもの (中身は DEV)
struct Port;

fn dev() -> Option<&'static mut Asix> {
    DEV.get().as_mut()
}

impl Nic for Port {
    fn mac(&self) -> [u8; 6] {
        dev().map_or([0; 6], |a| a.mac)
    }

    fn parent(&self) -> Parent {
        dev().map_or(Parent::Virtio(None), |a| Parent::Usb(a.b, a.d, a.iface))
    }

    fn link(&self) -> bool {
        dev().is_some_and(|a| a.link.is_some())
    }

    fn speed(&self) -> Option<(u32, bool)> {
        dev().and_then(|a| a.link)
    }

    fn intr(&mut self) -> bool {
        dev().is_some_and(|a| core::mem::take(&mut a.changed))
    }

    fn recv(&mut self) -> Option<Vec<u8>> {
        let a = dev()?;
        loop {
            if let Some(f) = a.frames.pop_front() {
                return Some(f);
            }
            let (k, status, n) = a.rx_done.pop_front()?;
            if status == 0 {
                let b = unsafe { core::slice::from_raw_parts(a.rx[k].ptr(), n.min(RX_SIZE)) };
                a.stream.feed(b, &mut a.frames);
            } else if !matches!(-(status as i64), ENOENT | ESHUTDOWN | ENODEV) {
                a.failed(0, status);
                a.stream = Stream::default();
            }
            a.rx_idle.push(k);
            a.refill();
        }
    }

    fn can_send(&mut self) -> bool {
        dev().is_some_and(|a| a.open(1) && a.tx.iter().any(|t| t.id == 0))
    }

    fn send(&mut self, f: &[u8]) {
        let Some(a) = dev() else { return };
        if f.len() > FRAME_MAX {
            return;
        }
        let Some(t) = a.tx.iter_mut().find(|t| t.id == 0) else { return };
        let mut len = f.len() + 4;
        let b = unsafe { core::slice::from_raw_parts_mut(t.ptr(), TX_SIZE) };
        b[..4].copy_from_slice(&(((f.len() as u32 ^ 0xffff) << 16) + f.len() as u32).to_le_bytes());
        b[4..len].copy_from_slice(f);
        let ep = a.eps.output;
        if len.is_multiple_of((ep.1.1 & 0x7ff) as usize) {
            b[len..len + 4].copy_from_slice(&0xffff_0000u32.to_le_bytes());
            len += 4;
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        t.id = id;
        // 出せなければ落とす (usbnet_start_xmit の drop)
        if usb::submit(a.b, a.d, &Urb { id, done, ep: ep.0, desc: ep.1, setup: None, len, zero: false }, &t.seg(len)).is_err() {
            t.id = 0;
        }
    }

    /// Linux の asix_set_multicast: 書くのは thread が
    fn set_rx_mode(&mut self, promisc: bool, allmulti: bool, mc: &[[u8; 6]]) {
        let Some(a) = dev() else { return };
        a.want = rx_mode(promisc, allmulti, mc);
        if a.want != a.mode {
            crate::proc::wakeup(chan());
        }
    }
}

/// RX_CTL と、マルチキャストの表 (番地の CRC の上の 6 ビット: ether_crc >> 26)
fn rx_mode(promisc: bool, allmulti: bool, mc: &[[u8; 6]]) -> (u16, [u8; 8]) {
    let mut t = [0u8; 8];
    let base = RX_SO | RX_AB;
    if promisc {
        return (base | RX_PRO, t);
    }
    if allmulti || mc.len() > MAX_MCAST {
        return (base | RX_AMALL, t);
    }
    for m in mc {
        let mut crc = !0u32;
        for b in m.iter().flat_map(|b| (0..8).map(move |k| *b >> k & 1)) {
            crc = crc << 1 ^ if crc >> 31 != b as u32 { 0x04c1_1db7 } else { 0 };
        }
        t[(crc >> 29) as usize] |= 1 << (crc >> 26 & 7);
    }
    (base | if mc.is_empty() { 0 } else { RX_AM }, t)
}

// ---- thread: つかむ、リンクを見る、端点をもどす ----

/// つかんでいる装置 (眠っているあいだに抜かれていれば、あるいは別の装置になっていれば ENODEV)
fn the(serial: u64) -> Result<&'static mut Asix, i64> {
    dev().filter(|a| a.serial == serial).ok_or(-ENODEV)
}

fn nap(g: u64, ms: u64) -> Result<(), i64> {
    let end = now_ns() + ms * MS;
    while now_ns() < end {
        let _ = crate::proc::sleep_until_ns(chan(), end);
        the(g)?;
    }
    Ok(())
}

/// 制御転送を出して、眠って待つ。運んだ長さ
fn control(g: u64, setup: [u8; 8], data: &mut [u8]) -> Result<usize, i64> {
    let (b, d) = {
        let a = the(g)?;
        (a.b, a.d)
    };
    let page = match *CTL_PAGE.get() {
        Some(p) => p as *mut u8,
        None => {
            let p = crate::kalloc::alloc_low().ok_or(-ENOMEM)?;
            *CTL_PAGE.get() = Some(p as usize);
            p
        }
    };
    let input = setup[0] & 0x80 != 0;
    if !input {
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), page, data.len()) };
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    *CTL.get() = Some((id, None));
    let u = Urb { id, done, ep: 0, desc: (0, 64, 0), setup: Some(setup), len: data.len(), zero: false };
    let sent = usb::submit(b, d, &u, &usb::segs(&[page], data.len()));
    let end = now_ns() + CTRL_MS * MS;
    let r = match sent {
        Err(e) => Err(e),
        Ok(()) => loop {
            if let Some((_, Some((st, n)))) = *CTL.get() {
                break if st == 0 { Ok(n) } else { Err(st as i64) };
            }
            if now_ns() >= end {
                usb::cancel(id);
                break Err(-ETIMEDOUT);
            }
            let _ = crate::proc::sleep_until_ns(chan(), end);
        },
    };
    *CTL.get() = None;
    the(g)?;
    let n = r?.min(data.len());
    if input {
        unsafe { core::ptr::copy_nonoverlapping(page, data.as_mut_ptr(), n) };
    }
    Ok(n)
}

/// vendor の要求で読む (足りなければ EIO) と書く (asix_read_cmd と asix_write_cmd)
fn read(g: u64, cmd: u8, value: u16, index: u16, out: &mut [u8]) -> Result<(), i64> {
    let (v, i, len) = (value.to_le_bytes(), index.to_le_bytes(), out.len() as u8);
    if control(g, [0xc0, cmd, v[0], v[1], i[0], i[1], len, 0], out)? < out.len() { Err(-EIO) } else { Ok(()) }
}

fn write(g: u64, cmd: u8, value: u16, index: u16, data: &[u8]) -> Result<(), i64> {
    let (v, i) = (value.to_le_bytes(), index.to_le_bytes());
    let mut d = data.to_vec();
    control(g, [0x40, cmd, v[0], v[1], i[0], i[1], d.len() as u8, 0], &mut d).map(|_| ())
}

/// PHY のレジスタを使う: MII を MAC から借りて (asix_check_host_enable)、f のあとで返す
fn mii<T>(g: u64, f: impl FnOnce(u16) -> Result<T, i64>) -> Result<T, i64> {
    let phy = the(g)?.phy as u16;
    let mut tries = 0;
    loop {
        write(g, SET_SW_MII, 0, 0, &[])?;
        nap(g, 1)?;
        let mut s = [0u8; 1];
        match read(g, STATMNGSTS, 0, 0, &mut s) {
            Ok(()) if s[0] & HOST_EN != 0 => break,
            Err(e) if e == -ENODEV => return Err(e),
            _ => {}
        }
        tries += 1;
        if tries >= 30 {
            return Err(-ETIMEDOUT);
        }
    }
    let r = f(phy)?;
    write(g, SET_HW_MII, 0, 0, &[])?;
    Ok(r)
}

fn phy_read(g: u64, reg: u16) -> Result<u16, i64> {
    mii(g, |phy| {
        let mut v = [0u8; 2];
        read(g, READ_MII, phy, reg, &mut v)?;
        Ok(u16::from_le_bytes(v))
    })
}

fn phy_write(g: u64, reg: u16, v: u16) -> Result<(), i64> {
    mii(g, |phy| write(g, WRITE_MII, phy, reg, &v.to_le_bytes()))
}

fn sw_reset(g: u64, flags: u16) -> Result<(), i64> {
    write(g, SW_RESET, flags, 0, &[])
}

/// MAC と、中の PHY をはじめから (AX88772 は ax88772_hw_reset、AX88772A と B は ax88772a_hw_reset)
fn hw_reset(g: u64, chip: u8, mac: [u8; 6]) -> Result<(), i64> {
    if chip == AX88772 {
        write(g, WRITE_GPIOS, GPIO_RSE | GPIO_GPO2 | GPIO_GPO2EN, 0, &[])?;
        nap(g, 5)?;
        write(g, SW_PHY_SELECT, PHYSEL_PSEL, 0, &[])?;
        sw_reset(g, IPPD)?;
        nap(g, 10)?;
        sw_reset(g, 0)?;
        nap(g, 60)?;
        sw_reset(g, IPRL | PRL)?;
        nap(g, 150)?;
    } else {
        write(g, WRITE_GPIOS, GPIO_RSE, 0, &[])?;
        nap(g, 5)?;
        write(g, SW_PHY_SELECT, PHYSEL_PSEL | PHYSEL_SSEN, 0, &[])?;
        nap(g, 10)?;
        sw_reset(g, IPPD | IPRL)?;
        nap(g, 10)?;
        sw_reset(g, IPRL)?;
        nap(g, 160)?;
        sw_reset(g, 0)?;
        sw_reset(g, IPRL)?;
        nap(g, 200)?;
        if chip == AX88772B {
            write(g, QCTCTRL, 0x8000, 0x8001, &[])?;
        } else {
            // PHY の決まった設定 (EEPROM がこわしていることがある)
            let regs = [(0x14, 0x442c), (0x15, 0x03c8), (0x16, 0x4044)];
            let mut now = [0u16; 3];
            for (v, (r, _)) in now.iter_mut().zip(regs) {
                *v = phy_read(g, r)?;
            }
            for (v, (r, want)) in now.into_iter().zip(regs) {
                if v != want {
                    phy_write(g, r, want)?;
                }
            }
        }
    }
    // フレームのあいだ (IPG0 と IPG1、IPG2)
    write(g, WRITE_IPG, 0x15 | 0x0c, 0x12, &[])?;
    write(g, WRITE_NODE_ID, 0, 0, &mac)?;
    write(g, WRITE_RX_CTL, RX_SO | RX_AB, 0, &[])?;
    write(g, WRITE_MEDIUM, MEDIUM_DEFAULT, 0, &[])?;
    write(g, WRITE_RX_CTL, RX_SO | RX_AB, 0, &[])?;
    let mut v = [0u8; 2];
    read(g, READ_RX_CTL, 0, 0, &mut v)?;
    read(g, READ_MEDIUM, 0, 0, &mut v)
}

/// PHY をリセットして、オートネゴシエーションを始める (asix_soft_reset と genphy_config_aneg)
fn phy_start(g: u64) -> Result<(), i64> {
    // リセットのビットは、0 から 1 にしないと効かない
    phy_write(g, BMCR, 0)?;
    let v = phy_read(g, BMCR)?;
    phy_write(g, BMCR, (v & !BMCR_ISOLATE) | BMCR_RESET | BMCR_ANRESTART)?;
    let end = now_ns() + 600 * MS;
    while phy_read(g, BMCR)? & BMCR_RESET != 0 {
        if now_ns() >= end {
            return Err(-ETIMEDOUT);
        }
        nap(g, 50)?;
    }
    nap(g, 1)?;
    let adv = phy_read(g, ANAR)?;
    if adv != ADVERTISE {
        phy_write(g, ANAR, ADVERTISE)?;
    }
    let v = phy_read(g, BMCR)?;
    phy_write(g, BMCR, (v & !BMCR_ISOLATE) | BMCR_ANENABLE | BMCR_ANRESTART)
}

/// リンク (速さ、全二重か) と、送るほうと受けるほうの PAUSE (genphy_update_link と asix_ax88772a_read_status)
fn phy_link(g: u64, was: bool) -> Result<Option<(u32, bool, bool, bool)>, i64> {
    if phy_read(g, BMCR)? & BMCR_ANRESTART != 0 {
        return Ok(None);
    }
    // リンクのビットは、切れると読むまで 0 のまま: つながっていたときの短い切れめは見のがさず、そうでなければ読みなおす
    let mut s = phy_read(g, BMSR)?;
    if !was && s & BMSR_LSTATUS == 0 {
        s = phy_read(g, BMSR)?;
    }
    if s & BMSR_LSTATUS == 0 || s & BMSR_ANEGCOMPLETE == 0 {
        return Ok(None);
    }
    // 相手のできることが 0 のスイッチがあるので、まず BMCR のとおりに
    let c = phy_read(g, BMCR)?;
    let lpa = phy_read(g, LPA)?;
    let both = ADVERTISE & lpa;
    let (speed, full) = [(ADV_100F, 100, true), (ADV_100H, 100, false), (ADV_10F, 10, true), (ADV_10H, 10, false)]
        .iter()
        .find(|x| both & x.0 != 0)
        .map_or((if c & BMCR_SPEED100 != 0 { 100 } else { 10 }, c & BMCR_FULLDPLX != 0), |x| (x.1, x.2));
    // こちらは両方できると言っている (linkmode_resolve_pause)
    let sym = full && lpa & ADV_PAUSE != 0;
    Ok(Some((speed, full, sym, sym || full && lpa & ADV_ASYM != 0)))
}

/// リンクを見て、変わっていれば MAC に書いて net.rs に (ax88772_mac_link_up と ax88772_mac_link_down)
fn check_link(g: u64) -> Result<(), i64> {
    let old = the(g)?.link;
    let new = phy_link(g, old.is_some())?;
    if new.map(|x| (x.0, x.1)) == old {
        return Ok(());
    }
    let m = new.map_or(0, |(speed, full, tx, rx)| {
        let on = |c: bool, m: u16| if c { m } else { 0 };
        M_AC | M_RE | on(full, M_FD) | on(speed == 100, M_PS) | on(tx, M_TFC) | on(rx, M_RFC)
    });
    write(g, WRITE_MEDIUM, m, 0, &[])?;
    let a = the(g)?;
    (a.link, a.changed) = (new.map(|x| (x.0, x.1)), true);
    let again = new.is_none() && a.phy_id == PHY_AX88772A;
    net::intr();
    if again { phy_start(g) } else { Ok(()) }
}

/// 止まった端点をもどす (usbnet の usbnet_deferred_kevent の EVENT_RX_HALT と EVENT_TX_HALT): 出ているものをとりやめてから
fn unhalt(g: u64, way: usize) -> Result<(), i64> {
    let a = the(g)?;
    let ids: Vec<u64> = if way == 0 { &a.rx } else { &a.tx }.iter().map(|x| x.id).filter(|&i| i != 0).collect();
    for id in ids {
        usb::cancel(id);
    }
    let ep = if way == 0 { a.eps.input.0 } else { a.eps.output.0 };
    match control(g, [0x02, 1, 0, 0, ep, 0, 0, 0], &mut []) {
        Err(e) if e != -EPIPE => return Err(e),
        _ => {}
    }
    let a = the(g)?;
    usb::reset_ep(a.b, a.d, ep);
    a.halt[way] = false;
    // とりやめたものは rx_done から、待っているあいだに受けとったものは空いている入れ物から出しなおす
    a.refill();
    PENDING.store(true, Ordering::Release);
    bottom();
    Ok(())
}

/// descriptor から、口 0 の bulk の IN と OUT、割り込みの IN (usbnet_get_endpoints)
fn endpoints(cd: &[u8]) -> Option<(u8, Eps)> {
    let (mut o, mut iface) = (0, None);
    let (mut ein, mut eout, mut eint) = (None, None, None);
    while o + 2 <= cd.len() && cd[o] >= 2 && o + cd[o] as usize <= cd.len() {
        let b = &cd[o..o + cd[o] as usize];
        o += b.len();
        if b[1] == 4 && b.len() >= 9 {
            if iface.is_some() {
                break;
            }
            iface = Some(b[2]);
        } else if b[1] == 5 && b.len() >= 7 && iface.is_some() {
            let e = (b[2], (b[3], u16::from_le_bytes([b[4], b[5]]), b[6]));
            match (b[3] & 3, b[2] & 0x80 != 0) {
                (2, true) => ein.get_or_insert(e),
                (2, false) => eout.get_or_insert(e),
                (3, true) => eint.get_or_insert(e),
                _ => continue,
            };
        }
    }
    Some((iface?, Eps { input: ein?, output: eout?, intr: eint? }))
}

/// つかめる装置 (バス、装置、口、端点、HS か、番地を EEPROM から読むか)
fn find() -> Option<(u8, u8, u8, Eps, bool, bool)> {
    for (b, bu) in usb::buses().iter().enumerate() {
        for (d, u) in bu.devs.iter().enumerate() {
            let Some(u) = u.as_ref().filter(|u| u.port != 0) else { continue };
            let id = (u16::from_le_bytes([u.dd[8], u.dd[9]]), u16::from_le_bytes([u.dd[10], u.dd[11]]));
            let Some(&(_, _, eeprom)) = IDS.iter().find(|x| (x.0, x.1) == id) else { continue };
            let at = (b as u8, d as u8);
            let Some((iface, eps)) = u.cds.first().and_then(|cd| endpoints(cd)) else { continue };
            if !REFUSED.get().contains(&at) && !crate::usbfs::claimed(at.0, at.1, iface) {
                return Some((at.0, at.1, iface, eps, u.speed >= 3, eeprom));
            }
        }
    }
    None
}

/// 転送の入れ物を n 個 (ページを半分ずつ)
fn bufs(n: usize) -> Option<Vec<Buf>> {
    let mut v: Vec<Buf> = Vec::with_capacity(n);
    for k in 0..n {
        let page = match k % 2 {
            0 => match crate::kalloc::alloc_low() {
                Some(p) => p,
                None => {
                    v.iter().filter(|b| b.off == 0).for_each(|b| crate::kalloc::free(b.page));
                    return None;
                }
            },
            _ => v[k - 1].page,
        };
        v.push(Buf { page, off: k % 2 * (PAGE / 2), id: 0 });
    }
    Some(v)
}

/// 装置をつかんで eth0 に (ax88772_bind、ax88772_init_phy と usbnet_open)
fn bind(g: u64, eeprom: bool) -> Result<(), i64> {
    let mut mac = [0u8; 6];
    if eeprom {
        for i in 0..3 {
            read(g, READ_EEPROM, 4 + i as u16, 0, &mut mac[2 * i..2 * i + 2])?;
        }
    } else {
        read(g, READ_NODE_ID, 0, 0, &mut mac)?;
    }
    if mac[0] & 1 != 0 || mac == [0; 6] {
        // でたらめな番地 (asix_set_netdev_dev_addr)
        mac = crate::rand::u64().to_le_bytes()[..6].try_into().unwrap();
        mac[0] = mac[0] & !1 | 2;
    }
    let mut ids = [0u8; 2];
    read(g, READ_PHY_ID, 0, 0, &mut ids)?;
    if ids[1] & 0x1f != EMBD_PHY {
        println!("asix: PHY {:#x} is not the internal one", ids[1]);
        return Err(-EOPNOTSUPP);
    }
    let mut chip = [0u8; 1];
    read(g, STATMNGSTS, 0, 0, &mut chip)?;
    let chip = chip[0] & CHIPCODE;
    let a = the(g)?;
    (a.mac, a.phy, a.chip) = (mac, ids[1] & 0x1f, chip);
    hw_reset(g, chip, mac)?;
    let id = (phy_read(g, PHYSID1)? as u32) << 16 | phy_read(g, PHYSID2)? as u32;
    the(g)?.phy_id = id;
    // usbnet_open の ax88772_reset
    write(g, WRITE_NODE_ID, 0, 0, &mac)?;
    write(g, WRITE_RX_CTL, RX_SO | RX_AB, 0, &[])?;
    write(g, WRITE_MEDIUM, MEDIUM_DEFAULT, 0, &[])?;
    phy_start(g)?;
    let a = the(g)?;
    let name = match chip {
        AX88772 => "AX88772",
        AX88772A => "AX88772A",
        AX88772B => "AX88772B",
        _ => "AX88772 (unknown)",
    };
    println!("asix {}: {} USB 2.0 Ethernet, PHY {:#010x}", intf_name(a), name, id);
    a.mode = (RX_SO | RX_AB, [0; 8]);
    a.want = a.mode;
    a.up = true;
    a.refill();
    a.listen();
    if net::attach(Box::new(Port)) { Ok(()) } else { Err(-EBUSY) }
}

fn intf_name(a: &Asix) -> alloc::string::String {
    crate::sysusb::intf_dir(a.b, a.d, a.iface).map_or("?".into(), |x| x.1.rsplit('/').next().unwrap_or("?").into())
}

/// 装置があればつかむ (Linux の usbnet_probe)。眠るまえにもう一度見るべきなら true
fn probe() -> bool {
    if net::present() {
        return false;
    }
    let Some((b, d, iface, eps, hs, eeprom)) = find() else { return false };
    let refuse = |e: i64| {
        println!("asix: bus {} device {}: not bound ({})", b, d, e);
        REFUSED.get().push((b, d));
    };
    let nrx = if hs { RX_URBS } else { 4 };
    let (Some(rx), Some(tx), Some(mut one)) = (bufs(nrx), bufs(TX_URBS), bufs(1)) else {
        refuse(-ENOMEM);
        return true;
    };
    let g = GEN.fetch_add(1, Ordering::Relaxed);
    *DEV.get() = Some(Asix {
        b,
        d,
        iface,
        serial: g,
        eps,
        mac: [0; 6],
        chip: 0,
        phy: 0,
        phy_id: 0,
        link: None,
        changed: false,
        rx,
        tx,
        intr: one.remove(0),
        rx_done: VecDeque::new(),
        rx_idle: (0..nrx).collect(),
        stream: Stream::default(),
        frames: VecDeque::new(),
        halt: [false; 2],
        pause: 0,
        kicked: false,
        want: (0, [0; 8]),
        mode: (0, [0; 8]),
        up: false,
    });
    if let Err(e) = bind(g, eeprom)
        && the(g).is_ok()
    {
        release();
        refuse(e);
    }
    true
}

/// つかんでいる装置の仕事。次はいつ (uptime_ns) 見るか
fn work(g: u64, poll_at: &mut u64) -> Result<u64, i64> {
    for way in 0..2 {
        if the(g)?.halt[way] {
            unhalt(g, way)?;
        }
    }
    let a = the(g)?;
    if a.want != a.mode {
        let (ctl, table) = a.want;
        if ctl & RX_AM != 0 {
            write(g, WRITE_MULTI_FILTER, 0, 0, &table)?;
        }
        write(g, WRITE_RX_CTL, ctl, 0, &[])?;
        the(g)?.mode = (ctl, table);
    }
    let a = the(g)?;
    if a.pause != 0 && now_ns() >= a.pause {
        a.pause = 0;
        a.refill();
        // 待っていた送りも
        PENDING.store(true, Ordering::Release);
        bottom();
    }
    let a = the(g)?;
    if core::mem::take(&mut a.kicked) || now_ns() >= *poll_at {
        a.listen();
        check_link(g)?;
        *poll_at = now_ns() + PHY_MS * MS;
    }
    let a = the(g)?;
    Ok(if a.pause != 0 { a.pause.min(*poll_at) } else { *poll_at })
}

extern "C" fn thread() -> ! {
    let mut poll_at = (0, 0);
    loop {
        let Some(g) = dev().map(|a| a.serial) else {
            if !probe() {
                let _ = crate::proc::sleep(chan());
            }
            continue;
        };
        if poll_at.0 != g {
            poll_at = (g, 0);
        }
        match work(g, &mut poll_at.1) {
            // 眠るまえに来たものがあれば、すぐまた
            Ok(next) => {
                if the(g).is_ok_and(|a| !a.halt[0] && !a.halt[1] && !a.kicked && a.want == a.mode) {
                    let _ = crate::proc::sleep_until_ns(chan(), next);
                }
            }
            // しくじっても、装置があれば 1 秒あとにまた
            Err(e) => {
                if the(g).is_ok() {
                    println!("asix: {}", e);
                }
                let _ = nap(g, PHY_MS);
            }
        }
    }
}
