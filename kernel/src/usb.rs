// USB の core (Linux の drivers/usb/core の hub.c、hcd.c、message.c、urb.c と、HID の口を起こす
// drivers/hid/usbhid/hid-core.c)。コントローラ (xhci.rs と ehci.rs: Linux の hc_driver) によらないところ。コントローラが
// することは trait Hcd に
//
//   数える     つながっているルートのポートをリセットし、番地をもらい (Hcd の add)、装置と設定の descriptor と文字列
//              (メーカーと製品の名前) を読み、SET_CONFIGURATION。しくじればリセットからくり返す (Linux の PORT_INIT_TRIES)
//   ハブ       ハブ (class 9。USB 3 のハブは、USB 2 と USB 3 の 2 つの装置に見える) は hub descriptor を読んで、ポートに電源を入れる。
//              上の段から順に (Linux の devnum と同じ順)、つながったポートをリセットして数える (HS のハブの下の LS と FS の装置は、その
//              ハブの TT を通る。USB 3 のハブには SET_HUB_DEPTH で何段目かを言い、つながりの切れたポートは warm reset でもどす)
//   つなぐ     つないだり外したりは kthread の usb-hub (Linux の hub_wq): ルートのポートはコントローラの知らせ
//              (Event::Port)、ハブのポートはハブの状態の変化の割り込みの端点で知り、外れた装置 (とその下) を evdev、
//              /dev/bus/usb、/sys から消し、つながった装置を数える (devnum は Linux の choose_devnum)。usbstor.rs と
//              ax88772.rs にも知らせる (外したら remove、数えおわったら added)
//   HID        HID の口 (class 3) の割り込みの IN の端点を開き、SET_IDLE (0)、report descriptor を usbhid.rs で読んで
//              /dev/input/eventN に (名前は Linux と同じ「メーカー 製品」、id は BUS_USB と bcdHID)。report の届くたびに
//              受けるところを出しなおす。しくじった転送は、間をあけて出しなおし (Linux の hid_io_error)、止まった端点
//              (STALL) は CLEAR_FEATURE で起こす (できるコントローラだけ: Hcd の retry)
//   usbfs      ドライバのない口の転送 (usbfs.rs の CONTROL、BULK、SUBMITURB)、usbstor.rs の Bulk-Only と ax88772.rs の
//              LAN: submit で出し、終わると Urb の done (それぞれの done。その中からは submit できない)。とりやめは cancel。ルートハブへの制御転送は
//              root_control が答える (Linux の hcd.c の rh_call_control。ポートの状態とハブの descriptor は Hcd が)
//   もどす     答えなくなった装置は、ポートをリセットして、番地と設定をつけなおす (reset_start と reset_poll: Linux の
//              usb_reset_device)。待つ人のだれもが 1 歩ずつ進められる (眠れない人も、いる)。もどらなければ、抜いて差したことに
//              して数えなおす (Linux の hub_port_logical_disconnect)。つながりの切れた USB 3 のポート (SS.Inactive) は、
//              ハブの thread が、ほんとうに抜いたのでなければ warm reset で、装置をつないだままもどす (port_change の
//              reset_here。Linux の port_event)
//   割り込み   コントローラの線 (xHCI は MSI-X、EHCI は INTx) と、来なかったときのためのタイマ
//
// 数えた装置の descriptor と文字列は、ルートハブとともに sysusb.rs の /sys/bus/usb に (buses)。モジュール usbhid
// (modprobe usbhid で起こす。Linux の ehci_pci、xhci_pci と usbhid。root が USB にあれば、block.rs が起動のときに)。
// まだ: multi-TT のハブの alternate 1 (TT は 1 つのハブとして使う)、isochronous の転送、ルート
// ハブのポートを変える要求 (SetPortFeature、ClearPortFeature など: STALL)
use crate::cell::Bkl;
use crate::memlayout::v2p;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const PAGE: usize = crate::memlayout::PGSIZE;

// 転送のしくじり (Linux の errno)
pub const ENOENT: i64 = 2;
pub const EIO: i64 = 5;
pub const ENOMEM: i64 = 12;
pub const EBUSY: i64 = 16;
pub const ENODEV: i64 = 19;
pub const EINVAL: i64 = 22;
pub const EPIPE: i64 = 32;
pub const EPROTO: i64 = 71;
pub const EOVERFLOW: i64 = 75;
pub const EOPNOTSUPP: i64 = 95;
pub const ESHUTDOWN: i64 = 108;
pub const ETIMEDOUT: i64 = 110;

// ハブのポート (USB 2.0 の 11.24.2.7: wPortStatus と wPortChange のビット、SET_FEATURE と CLEAR_FEATURE の番号)
const PS_CONNECTION: u16 = 1 << 0;
const PS_ENABLE: u16 = 1 << 1;
const PS_OVER_CURRENT: u16 = 1 << 3;
const PS_RESET: u16 = 1 << 4;
const PS_LOW_SPEED: u16 = 1 << 9;
const PS_HIGH_SPEED: u16 = 1 << 10;
const HF_PORT_ENABLE: u16 = 1;
const HF_PORT_RESET: u16 = 4;
const HF_PORT_POWER: u16 = 8;
const HF_C_PORT_CONNECTION: u16 = 16;
const HF_C_PORT_RESET: u16 = 20;
/// ハブそのものの変わった印 (C_HUB_LOCAL_POWER と C_HUB_OVER_CURRENT) と、その状態の過電流
const HF_C_HUB: [u16; 2] = [0, 1];
const HS_OVER_CURRENT: u16 = 1 << 1;
// USB 3 のハブのポート (USB 3.2 の 10.16.2: 下の 5 ビットは USB 2 と同じ。C_PORT_ENABLE はなく、つながりのようす (link state) がある)
const PS_LINK: u16 = 0xf << 5;
const HF_C_PORT_LINK_STATE: u16 = 25;
const HF_C_PORT_CONFIG_ERROR: u16 = 26;
const HF_BH_PORT_RESET: u16 = 28;
const HF_C_BH_PORT_RESET: u16 = 29;
/// USB 3 のハブのポートのリセットのあとに消す印 (Linux の hub_port_reset。warm reset は、つなぎなおしたようにも見える)
const HF_SS_RESET_DONE: [u16; 4] = [HF_C_PORT_RESET, HF_C_BH_PORT_RESET, HF_C_PORT_LINK_STATE, HF_C_PORT_CONNECTION];
/// USB 3 のハブが、route string のどの 4 ビットを自分のものと見るか (SET_HUB_DEPTH)
const HUB_SET_DEPTH: u8 = 12;
/// GET_STATUS の、SuperSpeedPlus のハブのポートの、速さの番号とレーンの数もつく形 (EXT_PORT_STATUS)
const EXT_PORT_STATUS: u16 = 2;

// 速さの番号 (xHCI の PORTSC の Port Speed と同じ: 1 full、2 low、3 high、4 super、5 super plus)
pub const SPEED_FULL: u32 = 1;
pub const SPEED_LOW: u32 = 2;
pub const SPEED_HIGH: u32 = 3;
const SPEED_SUPER: u32 = 4;
const SPEED_SUPER_PLUS: u32 = 5;

/// ポートの装置を数えるのをくり返す回数 (Linux の PORT_INIT_TRIES は 4 (古い数えかたとあわせて))
const TRIES: usize = 3;
/// ポートをリセットしてから、装置が起きるまで (Linux の hub_port_reset: TRSTRCY の 10 ms に 40 ms)
pub const RECOVERY_MS: u64 = 50;
/// 装置をもどす 1 段 (ポートのリセット、番地、たしかめ、設定) の時間切れ
const STAGE_MS: u64 = 2000;
/// ポートのリセットをくり返す数と、リセットのあとにつながりなおすのを待つ長さ (Linux の PORT_RESET_TRIES と HUB_RESET_TIMEOUT)
pub const PORT_RESET_TRIES: usize = 5;
pub const RECONNECT_MS: u64 = 800;
/// つながりの切れたポートを、抜いたのかもしれないと見る数と間 (Linux の DETECT_DISCONNECT_TRIES)
const DETECT_TRIES: u8 = 5;
const DETECT_MS: u64 = 20;
/// しくじった割り込みの転送を出しなおすまで (tick。Linux の hid_io_error: 13 ms から倍々に 104 ms まで)
const RETRY: (u64, u64) = (2, 10);
/// しくじりつづけたら、装置をリセットする (tick。Linux の stop_retry: 1 秒)
const GIVE_UP: u64 = crate::timer::HZ;
/// 電気の流しすぎで切れたポートに、電気を入れなおすまで (Linux の port_event と hub_event の Cool down) と、入れてから落ちつくまで
const COOL_MS: u64 = 100;
const COOL_HUB_MS: u64 = 500;
const POWER_GOOD_MS: u64 = 100;

/// 装置のある場所 (ルートのポート、速さ、TT と、ハブのポートの道)
#[derive(Clone)]
pub struct At {
    /// ルートのポート (コントローラの番号で、1 から)
    pub root: u32,
    pub speed: u32,
    /// LS と FS の装置が HS のハブの下にあるときの TT: そのハブ (Hcd の add が返した番号) とポート
    pub tt: Option<(u32, u8)>,
    /// ルートのポートの下のハブのポート (上から)
    pub hub: Vec<u8>,
}

/// コントローラの知らせ (Hcd の service)
pub enum Event {
    /// ルートのポートの状態が変わった
    Port(u32),
    /// open_intr で開いた端点に届いた: 装置、端点の番地、中身のあるところと長さ (しくじれば errno)
    Intr { id: u32, ep: u8, data: *const u8, len: Result<usize, i64> },
}

/// 1 歩ずつ進めるものの、いまの歩
pub enum Step<T> {
    /// まだ: この ms のあとに、また
    Wait(u64),
    Done(T),
    Fail,
}

/// ルートハブの名前と形 (Linux の struct hc_driver の product_desc と description、usb_hcd の has_tt など)
pub struct RootHub {
    pub product: &'static str,
    pub driver: &'static str,
    /// LS と FS の装置もじかにつながる (bDeviceProtocol は 1)
    pub tt: bool,
    /// BOS の LTM (Latency Tolerance Messaging)
    pub ltm: bool,
}

/// ルートのポートのいま
#[derive(Clone, Copy)]
pub struct PortNow {
    pub connected: bool,
    pub enabled: bool,
    /// 変わった印が、どれかあった。そのうち、つながりの変わった印 (C_PORT_CONNECTION)
    pub any: bool,
    pub changed: bool,
    /// USB 3 の、つながりの切れたポート: warm reset でしかもどらない (Linux の hub_port_warm_reset_required)
    pub broken: bool,
    /// 電気の流しすぎの印が変わった (C_PORT_OVER_CURRENT)。いまも流しすぎているか
    pub over: bool,
    pub hot: bool,
}

/// コントローラ (Linux の struct hc_driver と usb_hcd)。装置は add が返す番号で
pub trait Hcd {
    /// メッセージの頭
    fn name(&self) -> &'static str;
    fn irq(&self) -> Option<u32>;
    fn root_hub(&self) -> RootHub;
    /// ルートのポートの番号 (1 から) のうち、USB 2 の (ss なら USB 3 の) もの
    fn ports(&self, ss: bool) -> Vec<u32>;
    /// 割り込みを入れる (数えおわって、service を呼べるようになったら)
    fn start(&mut self);

    /// ポートの変わった印を消す。消す前のポートのようす
    fn port_clear(&mut self, port: u32) -> PortNow;
    /// ポートのようすを見るだけ
    fn port_now(&self, port: u32) -> PortNow;
    /// ポートにつながっている装置を使えるようにする (again なら、使えていてもリセットする)。速さ。空いているか、使えなければ
    /// None
    fn port_reset(&mut self, port: u32, again: bool) -> Option<u32>;
    /// 数えそこねた装置のポートを閉じる (番地 0 にいすわって、次に数えるもののじゃまをしないように: Linux の hub_port_disable)
    fn port_disable(&mut self, port: u32);
    /// ルートのポートに電気を入れる (流しすぎると、コントローラが切る)
    fn port_power(&mut self, port: u32);

    /// つないだままの装置のポートのリセットを、待たずに 1 歩 (k は 0 から。進めるのはここで)。おわれば速さ
    fn port_reset_step(&mut self, port: u32, k: &mut u8) -> Step<u32>;
    /// リセットしたポートの装置 id に、番地をつけなおす (同じく 1 歩)。端点は 0 だけになり、出したままの転送は ESHUTDOWN で終わる
    fn readdress(&mut self, id: u32, k: &mut u8) -> Step<()>;

    /// リセットしたばかりの装置に番地をわりあてる (端点 0 の最大のパケットは ep0_guess)
    fn add(&mut self, at: &At) -> Result<u32, &'static str>;
    /// 端点 0 の最大のパケットを、読んだものに
    fn set_mps0(&mut self, id: u32, mps: u32) -> Result<(), &'static str>;
    /// ハブだと分かった: ポートの数と TT Think Time
    fn set_hub(&mut self, id: u32, ports: u8, think: u32);
    /// 装置を忘れる (出したままの転送は ESHUTDOWN で終わる)
    fn remove(&mut self, id: u32);

    /// 制御転送を出して終わりを待つ。中身は buf に (1 ページまで)
    fn control(&mut self, id: u32, setup: [u8; 8]) -> Result<(), i64>;
    fn buf(&self) -> *mut u8;

    /// 割り込みの IN の端点を開く。give で受けるところを出し、届けば Event::Intr。len は 1 度に届くもののいちばん長いもの (HID の
    /// report は、最大のパケット mps より長ければ、いくつかのパケットに分かれて来る: intr_len)
    fn open_intr(&mut self, id: u32, ep: u8, mps: u32, interval: u8, len: usize) -> Result<(), &'static str>;
    fn give(&mut self, id: u32, ep: u8);
    /// しくじった割り込みの端点に、もう一度 give してよいか
    fn retry(&self) -> bool;

    /// ドライバと usbfs の転送 (終わると Urb の done)。cds は装置の設定の descriptor
    fn submit(&mut self, id: u32, u: &Urb, segs: &[Seg], cds: &[Vec<u8>]) -> Result<(), i64>;
    /// 転送 urb をとりやめて status で終える。知らない番号なら false
    fn cancel(&mut self, urb: u64, status: i64) -> bool;
    /// 端点に転送を出したままか
    fn queued(&self, id: u32, ep: u8) -> bool;
    /// 1 つの端点に、いくつの stream を開けるか (Urb の stream。xHCI だけ)
    fn streams(&self) -> u16 {
        0
    }
    /// submit が開いた端点を閉じる (次に使うときに開きなおすので、data toggle ももどる)
    fn close_eps(&mut self, id: u32, eps: &[u8]);
    /// open_intr で開いた端点の data toggle をもどす
    fn reset_intr(&mut self, _id: u32, _ep: u8) {}

    /// 割り込みの理由を読んで消し、終わった転送を片づけて、知らせを out に。busy なら、ハブの thread が装置を数えている
    fn service(&mut self, busy: bool, out: &mut Vec<Event>);

    /// ルートハブのハブの descriptor (15 バイト) と GetPortStatus の wPortStatus と wPortChange
    fn hub_desc(&self, ports: &[u32], ss: bool) -> Vec<u8>;
    fn port_status(&self, port: u32, ss: bool) -> u32;
}

/// HID の口
struct Hid {
    /// 通し番号 (UsbHid の num) と、口の番号
    num: u32,
    iface: u8,
    /// boot protocol のキーボードか (Linux の usbhid_start: LED を 1 度つけるか消すかするまで、動かないものがある)
    boot: bool,
    /// 割り込みの IN の端点の番地
    ep: u8,
    /// input.rs の番号
    input: usize,
    report: crate::usbhid::Report,
    retry: Retry,
}

/// しくじった割り込みの転送を、次に出しなおすとき (tick。0 はしくじっていない) と、待った長さ
#[derive(Clone, Copy, Default)]
struct Retry {
    at: u64,
    wait: u64,
    /// つづけてしくじりはじめたとき (tick) と、そのために装置をリセットした数
    since: u64,
    resets: u8,
}

impl Retry {
    /// しくじった。GIVE_UP のあいだしくじりつづけていて、装置をリセットするときなら true (もどらない装置は、だんだん間をあけて)
    fn failed(&mut self) -> bool {
        let now = crate::timer::ticks();
        if self.wait == 0 {
            self.since = now;
        }
        self.wait = (self.wait * 2).clamp(RETRY.0, RETRY.1);
        self.at = now + self.wait;
        now - self.since >= GIVE_UP << self.resets.min(6)
    }

    /// 届いた
    fn good(&mut self) {
        (self.wait, self.resets) = (0, 0);
    }

    /// 装置をリセットする: 出しなおさない (もどしたときに出す)
    fn reset(&mut self) {
        *self = Retry { resets: self.resets.saturating_add(1), ..Retry::default() };
    }

    /// 出しなおすときが来たか
    fn due(&mut self) -> bool {
        self.at != 0 && crate::timer::ticks() >= self.at && core::mem::take(&mut self.at) != 0
    }
}

/// USB の装置 (ルートのポートか、ハブのポートに)
struct Dev {
    /// Hcd の番号 (xHCI の slot、EHCI の番地)
    id: u32,
    at: At,
    hids: Vec<Hid>,
    /// 出した要求の数 (/sys の urbnum: UsbDev と分けあう)
    urbs: &'static AtomicU32,
    /// ハブならポートの数
    hub: Option<u8>,
    /// ハブの状態の変わったポートを知らせる割り込みの IN の端点 (Linux の hub->urb: ポートの bitmap)
    status: Option<(u8, Retry)>,
    /// /sys に見せているもの (BUSES の何番目と、そのバスの devs の何番目)
    sys: Option<(u8, u8)>,
}

impl Dev {
    /// USB 3 の装置か (ハブなら、USB 3 の半分: 下にも USB 3 の装置だけがつながる)
    fn ss(&self) -> bool {
        self.at.speed > SPEED_HIGH
    }

    /// (ハブなら) ようすが st のポートは、つながりが切れていて、warm reset でしかもどらないか (Linux の
    /// hub_port_warm_reset_required)
    fn broken(&self, st: u16) -> bool {
        self.ss() && link_broken(st)
    }
}

/// USB 3 のハブのポートのようす st は、つながりが切れているか: SS.Inactive (6) と Compliance Mode (10)
fn link_broken(st: u16) -> bool {
    matches!((st & PS_LINK) >> 5, 6 | 10)
}

/// コントローラひとつと、その下の装置 (Linux の struct usb_hcd と usb_bus)
struct Host {
    hc: Box<dyn Hcd>,
    devs: Vec<Dev>,
    /// 数えた装置 (ルートのポートの番号、devs の番号と /sys に見せるもの。Linux と同じく、上の段から順に)
    found: Vec<(u32, usize, UsbDev)>,
    /// 下のポートをまだ見ていないハブ (Dev の id)
    hubq: Vec<u32>,
    /// ハブの thread が装置を数えたり外したりしている。そのあいだに、リセットしたい人がいた (let_resets)
    busy: bool,
    wanted: bool,
    /// 状態の変わったルートのポート (ハブの thread が見る)
    changed: Vec<u32>,
    /// まだ 1 度も見ていないルートのポート (Linux の hub_activate の change_bits: 変わった印がなくても見る)
    first: Vec<u32>,
    /// ポートの状態が変わったハブ (Dev の id: 状態の変化の端点が知らせた)
    hubchg: Vec<u32>,
    /// 止まった (STALL) 割り込みの端点 (ハブの thread が起こす)
    halted: Vec<(u32, u8)>,
    /// リセットしてももどらなかった装置 (/sys の番号): ハブの thread が、外してから数えなおす
    lost: Vec<(u8, u8)>,
    /// しくじりつづけている HID の装置 (/sys の番号): ハブの thread がリセットする
    sick: Vec<(u8, u8)>,
    /// 電気の流しすぎの数 (言うのは、はじめの 10 回と、2 の累乗の数だけ)
    overs: u32,
}

static HOSTS: Bkl<Vec<Host>> = Bkl::new(Vec::new());
/// 起こしたか (modprobe を何度しても、コントローラのリセットとタイマを重ねない)
static STARTED: AtomicBool = AtomicBool::new(false);
/// コントローラを起こしおわった (bring_up) か、はじめからつながっていたものを数えおわったか
static UP: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
/// ハブの thread の pid (まだなら 0)
static HUB: AtomicU32 = AtomicU32::new(0);
/// 起こしたとき、はじめからつながっていたものを数えおわるのを、これだけは待つ (答えない装置があれば、のこりはあとから)
const SETTLE_MS: u64 = 3000;

fn hosts() -> &'static mut Vec<Host> {
    HOSTS.get()
}

/// 待つ (ms まで)。cond が true になれば true
pub fn wait_until(ms: u64, mut cond: impl FnMut() -> bool) -> bool {
    let end = crate::timer::uptime_ns() + ms * 1_000_000;
    while !cond() {
        if crate::timer::uptime_ns() > end {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// いま動いているのはハブの thread か (眠って待てる。大きなロックを放すので、答えない装置がほかのものを止めない)
fn in_hub() -> bool {
    crate::proc::try_current().is_some_and(|p| p.pid == HUB.load(Ordering::Relaxed))
}

/// wait_until と同じ。ハブの thread では、1 ms ずつ眠って見る (ポートのリセットと、コントローラを起こすとき)
pub fn sleep_until(ms: u64, mut cond: impl FnMut() -> bool) -> bool {
    let end = crate::timer::uptime_ns() + ms * 1_000_000;
    while in_hub() && crate::timer::uptime_ns() < end {
        if cond() {
            return true;
        }
        delay_ms(1);
    }
    wait_until(if in_hub() { 0 } else { ms }, cond)
}

/// 待つ。ハブの thread では眠る、ほか (root を探す起動のとき) は回って
pub fn delay_ms(ms: u64) {
    if !in_hub() {
        wait_until(ms, || false);
        return;
    }
    let end = crate::timer::uptime_ns() + ms * 1_000_000;
    while crate::timer::uptime_ns() < end {
        let _ = crate::proc::sleep_until_ns(&DELAY_CHAN as *const u8 as usize, end);
    }
}

/// 装置の答えを待つ輪の中でひと休みする: ハブの thread では、答えが来る (answered) か end (起動からの ns) まで眠る。長くても
/// 10 ms (割り込みが来ないときのため)。眠っているあいだに、割り込みやほかのプロセスが on (コントローラ) を進める
pub fn rest<T>(on: &mut T, end: u64) {
    if in_hub() {
        let at = crate::timer::uptime_ns() + 10_000_000;
        let _ = crate::proc::sleep_until_ns(&ANSWER_CHAN as *const u8 as usize, end.min(at));
    } else {
        core::hint::spin_loop();
    }
    // on の中身は変わっているかもしれない (レジスタにとっておいたものを使わせない)
    core::hint::black_box(on);
}

/// 待っていた答えが来たかもしれない: rest を起こす
pub fn answered() {
    crate::proc::wakeup(&ANSWER_CHAN as *const u8 as usize);
}

/// 割り込みの端点の、受けるところの長さ: 最大のパケットの倍数で 1 ページまで (はんぱだと、長いパケットが来たときに babble になる)
pub fn intr_len(mps: u32, len: usize) -> usize {
    let mps = mps.clamp(1, PAGE as u32) as usize;
    (len.max(1).div_ceil(mps) * mps).min(PAGE / mps * mps)
}

/// 端点 0 の最大のパケットの、はじめの見当 (Linux の usb_ep0_reinit と hub_port_init)
pub fn ep0_guess(speed: u32) -> u32 {
    match speed {
        4.. => 512,
        SPEED_HIGH => 64,
        _ => 8,
    }
}

/// 文字列の descriptor (UTF-16LE) の字
fn text(b: &[u8]) -> String {
    let n = (b[0] as usize).clamp(2, b.len());
    let u: Vec<u16> = b[2..n].chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&u).trim_end_matches('\0').trim().into()
}

/// ハブの BOS の SuperSpeedPlus の表 (bDevCapabilityType 10) で、dwExtPortStatus が ext のポートは 10 Gbps からか、5 Gbps が 2 本か
fn ssp_rate(bos: &[u8], ext: u32) -> bool {
    let (id, lanes) = (ext & 0xf, (ext >> 8 & 0xf) + 1);
    let mut o = 5;
    while o + 3 <= bos.len() && bos[o] >= 3 && o + bos[o] as usize <= bos.len() {
        let b = &bos[o..o + bos[o] as usize];
        o += b.len();
        if b[1] != 0x10 || b[2] != 10 || b.len() < 12 {
            continue;
        }
        let mut attrs = b[12..].chunks_exact(4).take((b[4] & 0x1f) as usize + 1).map(|a| u32::from_le_bytes([a[0], a[1], a[2], a[3]]));
        // 番号 (0..3)、単位 (4..5: b/s から Gb/s)、片方だけの速さか (6)、約束 (14..15: 1 が SuperSpeedPlus)、数 (16..)
        let Some(a) = attrs.find(|a| a & 0xf == id) else { return false };
        let gbps = (a >> 16) / [1_000_000_000, 1_000_000, 1000, 1][(a >> 4 & 3) as usize];
        return a >> 6 & 1 == 0 && a >> 14 & 3 == 1 && (gbps >= 10 || gbps >= 5 && lanes == 2);
    }
    false
}

impl Host {
    /// 装置 d への制御転送 (Linux の usb_control_msg)。中身は hc.buf() (len バイトまで)
    fn control(&mut self, d: usize, rt: u8, req: u8, value: u16, index: u16, len: u16) -> Result<(), i64> {
        let (v, i, l) = (value.to_le_bytes(), index.to_le_bytes(), len.to_le_bytes());
        self.devs[d].urbs.fetch_add(1, Ordering::Relaxed);
        self.hc.control(self.devs[d].id, [rt, req, v[0], v[1], i[0], i[1], l[0], l[1]])
    }

    /// GET_DESCRIPTOR (標準。interface のものは rt 0x81)
    fn descriptor(&mut self, d: usize, rt: u8, kind: u8, idx: u8, index: u16, len: u16) -> Result<Vec<u8>, i64> {
        unsafe { core::ptr::write_bytes(self.hc.buf(), 0, PAGE) };
        self.control(d, rt, 6, (kind as u16) << 8 | idx as u16, index, len)?;
        Ok(unsafe { core::slice::from_raw_parts(self.hc.buf(), len as usize) }.to_vec())
    }

    /// 文字列の descriptor (UTF-16LE) を String に。なければ None
    fn string(&mut self, d: usize, idx: u8, lang: u16) -> Option<String> {
        if idx == 0 {
            return None;
        }
        Some(text(&self.descriptor(d, 0x80, 3, idx, lang, 255).ok()?))
    }

    /// ハブのポートの状態 (GET_STATUS: wPortStatus と wPortChange)
    fn port_status(&mut self, d: usize, q: u8) -> Option<(u16, u16)> {
        self.control(d, 0xa3, 0, 0, q as u16, 4).ok()?;
        let b = unsafe { core::slice::from_raw_parts(self.hc.buf(), 4) };
        Some((u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]])))
    }

    /// 電気の流しすぎのことを言う (ショートしたポートは、入れなおすたびに切れる)
    fn over(&mut self, what: core::fmt::Arguments) {
        self.overs = self.overs.saturating_add(1);
        if self.overs <= 10 || self.overs.is_power_of_two() {
            println!("{}: {}", self.hc.name(), what);
        }
    }

    /// ハブのポートの状態を読んで、変わった印 (C_PORT_CONNECTION、C_PORT_ENABLE、C_PORT_SUSPEND、C_PORT_OVER_CURRENT、C_PORT_RESET。
    /// USB 3 のハブは C_BH_PORT_RESET、C_PORT_LINK_STATE、C_PORT_CONFIG_ERROR も) を消す
    fn port_clear(&mut self, d: usize, q: u8) -> Option<(u16, u16)> {
        let (st, ch) = self.port_status(d, q)?;
        let more: &[u16] = if self.devs[d].ss() { &[HF_C_BH_PORT_RESET, HF_C_PORT_LINK_STATE, HF_C_PORT_CONFIG_ERROR] } else { &[] };
        for (f, feature) in (HF_C_PORT_CONNECTION..HF_C_PORT_CONNECTION + 5).chain(more.iter().copied()).enumerate() {
            if ch & 1 << f != 0 {
                let _ = self.control(d, 0x23, 1, feature, q as u16, 0);
            }
        }
        Some((st, ch))
    }

    /// SuperSpeedPlus のハブのポートの装置が、ほんとうに 5 Gbps より速くつながっているか: ポートの言う速さの番号を、ハブの BOS の表で引く
    /// (Linux の get_port_ssp_rate)
    fn port_ssp(&mut self, d: usize, q: u8) -> bool {
        let Some(u) = self.devs[d].sys.and_then(|(b, i)| BUSES.get()[b as usize].devs[i as usize].as_ref()) else { return false };
        if u.dd[6] != 3 || u16::from_le_bytes([u.dd[2], u.dd[3]]) < 0x0310 || self.control(d, 0xa3, 0, EXT_PORT_STATUS, q as u16, 8).is_err() {
            return false;
        }
        let b = unsafe { core::slice::from_raw_parts(self.hc.buf(), 8) };
        ssp_rate(&u.bos, u32::from_le_bytes([b[4], b[5], b[6], b[7]]))
    }

    /// HID の口 num の LED を on のように: 出力の report を SET_REPORT で (Linux の hidinput_led_worker と hid_submit_ctrl。
    /// しくじってもよい)
    fn light(&mut self, num: u32, on: u16) {
        let Some((d, k)) = self.devs.iter().enumerate().find_map(|(d, x)| Some((d, x.hids.iter().position(|h| h.num == num)?))) else { return };
        let x = &self.devs[d].hids[k];
        let Some((id, b)) = x.report.led_report(on).filter(|(_, b)| b.len() <= PAGE) else { return };
        let iface = x.iface as u16;
        unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), self.hc.buf(), b.len()) };
        let _ = self.control(d, 0x21, 9, 0x0200 | id as u16, iface, b.len() as u16);
    }

    fn give(&mut self, d: usize, ep: u8) {
        self.devs[d].urbs.fetch_add(1, Ordering::Relaxed);
        self.hc.give(self.devs[d].id, ep);
    }

    /// 装置 d の割り込みの端点 (HID の report と、ハブの状態の変化) に受けるところを出す
    fn arm(&mut self, d: usize) {
        let eps: Vec<u8> = self.devs[d].hids.iter().map(|h| h.ep).chain(self.devs[d].status.map(|s| s.0)).collect();
        for ep in eps {
            self.give(d, ep);
        }
    }

    /// 装置 d を忘れる
    fn teardown(&mut self, d: usize) {
        let dev = self.devs.remove(d);
        self.halted.retain(|x| x.0 != dev.id);
        self.hubchg.retain(|&x| x != dev.id);
        self.hubq.retain(|&x| x != dev.id);
        LEDS.get().retain(|l| dev.hids.iter().all(|x| x.num != l.0));
        self.hc.remove(dev.id);
    }
}

/// PCI の USB のコントローラ (class と Linux のドライバの名前)。EHCI を先に (Linux の drivers/usb/host/Makefile の順: バスの
/// 番号がこの順になる)
const HCDS: [(u32, &str); 2] = [(0x0c0320, "ehci-pci"), (0x0c0330, "xhci_hcd")];

/// PCI の USB のコントローラをみな起こし、HID の装置を /dev/input に。コントローラがひとつでもあれば true (module.rs の
/// usbhid)。起こすのも数えるのもハブの thread で、ここは数えおわるまで (SETTLE_MS まで) 眠って待つ。root を探す起動のとき
/// (block.rs) はまだプロセスがないので、ここで
pub fn init() -> bool {
    if !crate::pci::devs().iter().any(|d| HCDS.iter().any(|h| h.0 == d.class)) {
        return false;
    }
    if !STARTED.swap(true, Ordering::AcqRel) && (crate::proc::try_current().is_none() || !spawn()) {
        bring_up();
        while hub_work() {}
        READY.store(true, Ordering::Release);
    }
    let end = crate::timer::uptime_ns() + SETTLE_MS * 1_000_000;
    while !UP.load(Ordering::Acquire) || !READY.load(Ordering::Acquire) && crate::timer::uptime_ns() < end {
        // シグナルが来ていれば眠れない: コントローラを起こすのだけ待つ
        if crate::proc::sleep_until_ns(&READY_CHAN as *const u8 as usize, crate::timer::uptime_ns() + 10_000_000).is_err() {
            if UP.load(Ordering::Acquire) {
                break;
            }
            crate::proc::yield_now();
        }
    }
    !hosts().is_empty()
}

/// コントローラをみな起こす。つながっているものは、ポートが変わったことにして hub_work が数える
fn bring_up() {
    let mut buses = Vec::new();
    for (class, driver) in HCDS {
        let found: Vec<usize> = crate::pci::devs().iter().enumerate().filter(|(_, d)| d.class == class).map(|(i, _)| i).collect();
        for i in found {
            // EHCI の BAR は 1 KiB のことも (Intel の PCH)。QEMU のは 4 KiB
            let size = crate::pci::devs()[i].res[0].size() as usize;
            let Some(base) = crate::pci::bar_va(i, 0, 0, size) else {
                println!("{} {}: BAR 0 not assigned", driver, crate::pci::devs()[i].name());
                continue;
            };
            crate::pci::power_on(i);
            crate::pci::enable(i);
            let Some(hc) = (if class == 0x0c0320 { crate::ehci::probe(i, base) } else { crate::xhci::probe(i, base) }) else { continue };
            let mut changed: Vec<u32> = [hc.ports(false), hc.ports(true)].concat();
            changed.sort();
            let mut host = Host { hc, devs: Vec::new(), found: Vec::new(), hubq: Vec::new(), busy: false, wanted: false, first: changed.clone(), changed, hubchg: Vec::new(), halted: Vec::new(), lost: Vec::new(), sick: Vec::new(), overs: 0 };
            add_buses(&mut buses, &host, i, hosts().len());
            // 割り込みを入れる (つながっていなくても動かしておく: あとでつないだものを数える)
            host.hc.start();
            let irq = host.hc.irq();
            hosts().push(host);
            crate::pci::bind(i, driver);
            if let Some(irq) = irq {
                crate::irqact::request(irq, intr);
            }
        }
    }
    *BUSES.get() = buses;
    // /dev/bus/usb (usbfs.rs)
    crate::usbfs::init();
    if !hosts().is_empty() {
        crate::timer::every(1, poll);
    }
    UP.store(true, Ordering::Release);
}

/// 起動のときに起こしていれば (block.rs が USB の root を探した)、つないだり外したりを見る thread を。そのときはまだプロセスが
/// ないので、main.rs が init のあとで呼ぶ (それまでは block.rs が hub_work を呼ぶ)
pub fn start_hub() {
    if !hosts().is_empty() && HUB.load(Ordering::Relaxed) == 0 {
        spawn();
    }
}

/// ハブの thread (Linux の hub_wq) を起こす。できたか
fn spawn() -> bool {
    let Some(pid) = crate::proc::kthread(b"usb-hub", hub_thread) else {
        println!("usb: no hub thread");
        return false;
    };
    HUB.store(pid, Ordering::Release);
    true
}

/// ルートのポート port (1 から) に装置があれば数える (Linux の hub_port_init と usb_new_device)
fn attach(host: &mut Host, port: u32) {
    // 変わった印は消しておく (Linux の hub_activate。空いたポートにも残さない)
    host.hc.port_clear(port);
    for k in 0..TRIES {
        let Some(speed) = host.hc.port_reset(port, k > 0) else { return };
        match enumerate(host, At { root: port, speed, tt: None, hub: Vec::new() }) {
            Ok(()) => return,
            Err(e) => println!("{}: port {}: {}", host.hc.name(), port, e),
        }
        host.hc.port_disable(port);
        let_resets(host);
    }
}

/// ハブの下 (Linux の hub_wq: 上の段から順に。下のハブは hubq の後ろに足される)
fn hubs(h: usize) {
    while !hosts()[h].hubq.is_empty() {
        let id = hosts()[h].hubq.remove(0);
        if let Some(d) = hosts()[h].devs.iter().position(|x| x.id == id) {
            hub_ports(h, d);
        }
    }
}

/// ハブ d の下のポートの装置 (Linux の hub_event と hub_port_connect: つながっていればリセットして数える)。数えたものから
/// 使えるように (答えない装置があっても、先のものは待たない)
fn hub_ports(h: usize, d: usize) {
    let Some(n) = hosts()[h].devs[d].hub else { return };
    for q in 1..=n {
        let host = &mut hosts()[h];
        let Some((st, _)) = host.port_status(d, q) else { continue };
        if st & PS_CONNECTION != 0 || host.devs[d].broken(st) {
            hub_port(host, d, q);
            settle(h);
        }
    }
}

/// ハブ d のポート q の装置をリセットして数える (しくじれば、くり返す)
fn hub_port(host: &mut Host, d: usize, q: u8) {
    for _ in 0..TRIES {
        let Some(speed) = hub_port_reset(host, d, q) else { return };
        let up = &host.devs[d];
        // LS と FS の装置は、いちばん近い HS のハブの TT を通る
        let tt = if up.at.speed == SPEED_HIGH && speed != SPEED_HIGH { Some((up.id, q)) } else { up.at.tt };
        let (root, mut hub) = (up.at.root, up.at.hub.clone());
        hub.push(q);
        match enumerate(host, At { root, speed, tt, hub }) {
            Ok(()) => return,
            Err(e) => println!("{}: hub port {}.{}: {}", host.hc.name(), root, q, e),
        }
        // (USB 3 は、番地 0 の装置にも route string で届けるので、いすわられてもじゃまにならない)
        if !host.devs[d].ss() {
            let _ = host.control(d, 0x23, 1, HF_PORT_ENABLE, q as u16, 0);
        }
        let_resets(host);
    }
}

/// ハブ d のポート q のリセット (SET_FEATURE PORT_RESET をして、終わる (C_PORT_RESET) のを待つ)。装置の速さ
fn hub_port_reset(host: &mut Host, d: usize, q: u8) -> Option<u32> {
    if host.devs[d].ss() {
        return hub_port_reset_ss(host, d, q);
    }
    let _ = host.control(d, 0x23, 3, HF_PORT_RESET, q as u16, 0);
    let mut done = false;
    for _ in 0..50 {
        delay_ms(10);
        if host.port_status(d, q).is_some_and(|(s, c)| s & PS_RESET == 0 && c & PS_RESET != 0) {
            done = true;
            break;
        }
    }
    let _ = host.control(d, 0x23, 1, HF_C_PORT_RESET, q as u16, 0);
    let _ = host.control(d, 0x23, 1, HF_C_PORT_CONNECTION, q as u16, 0);
    let Some((st, _)) = host.port_status(d, q).filter(|&(s, _)| done && s & PS_ENABLE != 0) else {
        println!("{}: hub port {}.{}: reset failed", host.hc.name(), host.devs[d].at.root, q);
        return None;
    };
    // 起きるまで (USB 2.0 の TRSTRCY は 10 ms。Linux の hub_port_reset は 40 ms を足す)
    delay_ms(50);
    // 速さ (USB 2 のハブ: LOW_SPEED と HIGH_SPEED のビット)
    Some(if st & PS_LOW_SPEED != 0 {
        SPEED_LOW
    } else if st & PS_HIGH_SPEED != 0 {
        SPEED_HIGH
    } else {
        SPEED_FULL
    })
}

/// USB 3 のハブ d のポート q のリセット (Linux の hub_port_reset と hub_port_wait_reset)。つながりが切れていれば warm reset で、ふつうの
/// リセットのあとに切れても、もう一度。装置の速さ
fn hub_port_reset_ss(host: &mut Host, d: usize, q: u8) -> Option<u32> {
    let mut st = host.port_status(d, q)?.0;
    for _ in 0..PORT_RESET_TRIES {
        let feature = if host.devs[d].broken(st) { HF_BH_PORT_RESET } else { HF_PORT_RESET };
        let _ = host.control(d, 0x23, 3, feature, q as u16, 0);
        // 終わって、つながりなおすまで
        for _ in 0..RECONNECT_MS / 10 {
            delay_ms(10);
            st = host.port_status(d, q)?.0;
            if st & PS_RESET == 0 && (st & PS_CONNECTION != 0 || host.devs[d].broken(st)) {
                break;
            }
        }
        for f in HF_SS_RESET_DONE {
            let _ = host.control(d, 0x23, 1, f, q as u16, 0);
        }
        st = host.port_status(d, q)?.0;
        if !host.devs[d].broken(st) {
            break;
        }
    }
    if st & (PS_CONNECTION | PS_ENABLE) != PS_CONNECTION | PS_ENABLE {
        // (空いたポートだったなら、何も言わない)
        if st & PS_CONNECTION != 0 || host.devs[d].broken(st) {
            println!("{}: hub port {}.{}: reset failed (is the cable bad?)", host.hc.name(), host.devs[d].at.root, q);
        }
        return None;
    }
    delay_ms(RECOVERY_MS);
    Some(if host.port_ssp(d, q) { SPEED_SUPER_PLUS } else { SPEED_SUPER })
}

/// ハブ (Linux の hub_configure): descriptor を読み、コントローラに知らせ、状態の変化の端点を開いて、ポートに電源を入れる。5 段まで
fn hub_init(host: &mut Host, d: usize, cd: &[u8]) {
    if host.devs[d].at.hub.len() >= 5 {
        return;
    }
    // descriptor は USB 2 (0x29) と USB 3 (0x2a) で形がちがう (ここで見るところは同じ)
    let (kind, len) = if host.devs[d].ss() { (0x2a, 12) } else { (0x29, 71) };
    let Ok(hd) = host.descriptor(d, 0xa0, kind, 0, 0, len) else { return };
    if hd[0] < 7 || hd[1] != kind {
        return;
    }
    let (n, chars) = (hd[2].min(15), u16::from_le_bytes([hd[3], hd[4]]));
    let think = if host.devs[d].at.speed == SPEED_HIGH { ((chars >> 5) & 3) as u32 } else { 0 };
    let id = host.devs[d].id;
    host.devs[d].hub = Some(n);
    host.hc.set_hub(id, n, think);
    // 状態の変わったポートを知らせる割り込みの IN の端点 (Linux の hub_configure の hub->urb)
    if let Some((_, ep, _, mps, interval)) = endpoints(cd).find(|&(class, ep, attr, ..)| class == 9 && ep & 0x80 != 0 && attr & 3 == 3) {
        match host.hc.open_intr(id, ep, mps, interval, 1) {
            Ok(()) => host.devs[d].status = Some((ep, Retry::default())),
            Err(e) => println!("{}: hub: {}", host.hc.name(), e),
        }
    }
    // USB 3 のハブに、何段目かを (Linux の hub_activate。言わないと、下の装置へのパケットを、どのポートに出すのか分からない)
    let depth = host.devs[d].at.hub.len() as u16;
    if host.devs[d].ss() && host.control(d, 0x20, HUB_SET_DEPTH, depth, 0, 0).is_err() {
        println!("{}: hub: set hub depth failed", host.hc.name());
    }
    for q in 1..=n {
        let _ = host.control(d, 0x23, 3, HF_PORT_POWER, q as u16, 0);
    }
    // 電源が落ち着くまで (bPwrOn2PwrGood、100 ms から: Linux の hub_power_on)
    delay_ms((hd[5] as u64 * 2).max(100));
    host.hubq.push(id);
}

/// リセットしたばかりの装置を数える。しくじれば、足しかけた装置は忘れる
fn enumerate(host: &mut Host, at: At) -> Result<(), &'static str> {
    let n = host.devs.len();
    let r = enumerate_dev(host, at);
    if r.is_err() && host.devs.len() > n {
        host.teardown(n);
    }
    r
}

fn enumerate_dev(host: &mut Host, at: At) -> Result<(), &'static str> {
    let (port, speed) = (at.root, at.speed);
    let id = host.hc.add(&at)?;
    let urbs: &'static AtomicU32 = Box::leak(Box::new(AtomicU32::new(0)));
    host.devs.push(Dev { id, at, hids: Vec::new(), urbs, hub: None, status: None, sys: None });
    let d = host.devs.len() - 1;
    let dd = host.descriptor(d, 0x80, 1, 0, 0, 8).map_err(|_| "no device descriptor")?;
    let real = if speed >= 4 { 1u32 << dd[7].min(15) } else { dd[7] as u32 };
    if real != 0 && real != ep0_guess(speed) {
        host.hc.set_mps0(id, real)?;
    }
    let dd = host.descriptor(d, 0x80, 1, 0, 0, 18).map_err(|_| "no device descriptor")?;
    let u16at = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let (vendor, product) = (u16at(&dd, 8), u16at(&dd, 10));
    let (imanu, iprod) = (dd[14], dd[15]);
    // 設定の descriptor をみな (Linux の usb_get_configuration。使うのははじめのもの)
    let mut cds = Vec::new();
    for k in 0..dd[17].max(1) {
        let cd = host.descriptor(d, 0x80, 2, k, 0, 9).map_err(|_| "no configuration descriptor")?;
        let total = u16at(&cd, 2).clamp(9, PAGE as u16);
        cds.push(host.descriptor(d, 0x80, 2, k, 0, total).map_err(|_| "no configuration descriptor")?);
    }
    let cd = cds[0].clone();
    // BOS (Linux の usb_get_bos_descriptor: bcdUSB が 2.01 から)
    let mut bos = Vec::new();
    if u16at(&dd, 2) >= 0x0201
        && let Ok(h) = host.descriptor(d, 0x80, 15, 0, 0, 5)
        && h[1] == 15
    {
        bos = host.descriptor(d, 0x80, 15, 0, 0, u16at(&h, 2).clamp(5, PAGE as u16)).unwrap_or_default();
    }
    let lang = host.descriptor(d, 0x80, 3, 0, 0, 4).ok().filter(|b| b[0] >= 4).map_or(0x0409, |b| u16at(&b, 2));
    let manu = host.string(d, imanu, lang);
    let prod = host.string(d, iprod, lang);
    let serial = host.string(d, dd[16], lang);
    // HID の名前 (Linux の usbhid_probe: メーカーと製品をつなぐ)
    let name = match (&manu, &prod) {
        (Some(m), Some(p)) => alloc::format!("{} {}", m, p),
        (Some(m), None) => m.clone(),
        (None, Some(p)) => p.clone(),
        (None, None) => alloc::format!("HID {:04x}:{:04x}", vendor, product),
    };
    host.control(d, 0x00, 9, cd[5] as u16, 0, 0).map_err(|_| "SET_CONFIGURATION failed")?;
    // 設定と口の名前 (Linux の usb_set_configuration が覚えるもの)
    let configuration = host.string(d, cd[6], lang);
    let mut ifnames = Vec::new();
    let mut o = 0;
    while o + 9 <= cd.len() && cd[o] >= 2 {
        if cd[o + 1] == 4 && cd[o] >= 9 && cd[o + 3] == 0 && cd[o + 8] != 0 {
            if let Some(n) = host.string(d, cd[o + 8], lang) {
                ifnames.push((cd[o + 2], n));
            }
        }
        o += cd[o] as usize;
    }
    // 設定の中の HID の口 (alternate 0) と、その割り込みの IN の端点: (口, report descriptor の長さ, HID の版, 国, 端点の
    // 番地, 最大のパケット, 間隔, boot protocol のキーボードか)
    let mut hids: Vec<(u8, u16, u16, u8, u8, u32, u8, bool)> = Vec::new();
    let (mut iface, mut is_hid, mut boot, mut rlen, mut bcd, mut country) = (None, false, false, 0u16, 0u16, 0u8);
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
                boot = b[5..8] == [3, 1, 1];
                rlen = 0;
            }
            // HID の descriptor: 版 (bcdHID。evdev の id の version: Linux の usbhid_parse)、国と report descriptor の長さ
            0x21 if len >= 9 && is_hid => (bcd, country, rlen) = (u16at(b, 2), b[4], u16at(b, 7)),
            5 if len >= 7 && is_hid && b[2] & 0x80 != 0 && b[3] & 3 == 3 => {
                if let Some(i) = iface.filter(|_| rlen > 0) {
                    hids.push((i, rlen, bcd, country, b[2], (u16at(b, 4) & 0x7ff) as u32, b[6], boot));
                    iface = None;
                }
            }
            _ => {}
        }
        o += len;
    }
    let mut sys_hids = Vec::new();
    for (iface, rlen, bcd, country, ep, mps, interval, boot) in hids {
        // SET_IDLE (0): 変わったときだけ送らせる (しくじっても使う: Linux の usbhid_set_idle)
        let _ = host.control(d, 0x21, 0x0a, 0, iface as u16, 0);
        let Ok(rd) = host.descriptor(d, 0x81, 0x22, 0, iface as u16, rlen.min(PAGE as u16)) else { continue };
        let Some(report) = crate::usbhid::parse(&rd) else { continue };
        if let Err(e) = host.hc.open_intr(id, ep, mps, interval, report.len) {
            println!("{}: port {}: {}", host.hc.name(), port, e);
            continue;
        }
        let num = HID_NUM.fetch_add(1, Ordering::Relaxed) + 1;
        let hook = Some((asked as fn(usize, crate::input::Ask), num as usize));
        let caps = crate::input::Caps { id: [3, vendor, product, bcd], bits: report.bits.clone(), abs: report.abs.clone(), hook, ..Default::default() };
        let Some(input) = crate::input::add(name.clone(), caps) else { break };
        host.devs[d].hids.push(Hid { num, iface, boot, ep, input, report, retry: Retry::default() });
        let on = crate::input::leds(input);
        if boot || on != 0 {
            host.light(num, on);
        }
        sys_hids.push(UsbHid { iface, country, version: bcd, rd, input, num });
    }
    if dd[4] == 9 {
        hub_init(host, d, &cd);
    }
    let (speed, dd, manufacturer, product, hids) = (speed as u8, core::array::from_fn(|k| dd[k]), manu, prod, sys_hids);
    let (hub, nports) = (host.devs[d].at.hub.clone(), host.devs[d].hub.unwrap_or(0));
    let sys = UsbDev { port: 0, hub, nports, devnum: 0, speed, dd, cds, bos, manufacturer, product, serial, configuration, ifnames, alts: Vec::new(), hids, urbs };
    host.found.push((port, d, sys));
    Ok(())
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

/// コントローラ h の知らせを読んで、届いた report を evdev へ (Linux の hid_irq_in)。ポートの変化はハブの thread へ (Linux の
/// usb_hcd_poll_rh_status と hub_irq)
fn service(h: usize) {
    let host = &mut hosts()[h];
    let mut evs = Vec::new();
    host.hc.service(host.busy, &mut evs);
    let mut wake = false;
    for e in evs {
        let (id, ep, data, len) = match e {
            Event::Port(p) => {
                if !host.changed.contains(&p) {
                    host.changed.push(p);
                }
                wake = true;
                continue;
            }
            Event::Intr { id, ep, data, len } => (id, ep, data, len),
        };
        let retry = host.hc.retry();
        let Some(d) = host.devs.iter().position(|d| d.id == id) else { continue };
        let dev = &mut host.devs[d];
        // ハブのポートが変わった: ハブの thread へ (受けるところは、ポートを見おわってから出しなおす)
        if let Some((_, again)) = dev.status.as_mut().filter(|s| s.0 == ep) {
            match len {
                Ok(_) => {
                    again.good();
                    if !host.hubchg.contains(&id) {
                        host.hubchg.push(id);
                    }
                    wake = true;
                }
                // 答えないハブは、下の装置ごと数えなおす (Linux の hub_irq の nerrors と、hub_event の「resetting for error」)
                Err(_) if retry && again.failed() => {
                    again.reset();
                    host.lost.extend(dev.sys);
                    wake = true;
                }
                Err(_) => {}
            }
            continue;
        }
        let Some(x) = dev.hids.iter_mut().find(|x| x.ep == ep) else { continue };
        match len {
            Ok(n) => {
                x.retry.good();
                let data = unsafe { core::slice::from_raw_parts(data, n.min(PAGE)) };
                if let Some((keys, absv)) = crate::input::state(x.input) {
                    let mut out = Vec::new();
                    crate::usbhid::process(&mut x.report, data, keys, absv, &mut out);
                    crate::input::report(x.input, &out);
                }
                host.give(d, ep);
            }
            Err(e) if retry && e == -EPIPE => {
                host.halted.push((id, ep));
                wake = true;
            }
            Err(_) if retry => wake |= ill(dev, ep, &mut host.sick),
            Err(e) => println!("{}: device {} endpoint {:#x}: error {}", host.hc.name(), id, ep, -e),
        }
    }
    if wake {
        crate::proc::wakeup(&HUB_CHAN as *const u8 as usize);
    }
}

/// HID の装置 dev の端点 ep がしくじった。1 秒しくじりつづけていれば、装置ごとリセットする (Linux の hid_io_error と hid_reset): ハブの
/// thread を起こすなら true
fn ill(dev: &mut Dev, ep: u8, sick: &mut Vec<(u8, u8)>) -> bool {
    if !dev.hids.iter_mut().find(|x| x.ep == ep).is_some_and(|x| x.retry.failed()) {
        return false;
    }
    let Some(sys) = dev.sys.filter(|s| !sick.contains(s)) else { return false };
    dev.hids.iter_mut().for_each(|x| x.retry.reset());
    sick.push(sys);
    true
}

/// しくじった割り込みの転送のうち、出しなおすときが来たもの
fn retries(h: usize) {
    let host = &mut hosts()[h];
    if !host.hc.retry() {
        return;
    }
    for d in 0..host.devs.len() {
        let dev = &mut host.devs[d];
        let mut due: Vec<u8> = dev.hids.iter_mut().filter_map(|x| x.retry.due().then_some(x.ep)).collect();
        due.extend(dev.status.as_mut().and_then(|s| s.1.due().then_some(s.0)));
        for ep in due {
            host.give(d, ep);
        }
    }
}

/// 明かりを変えるのを待つ LED (Hid の num と、LED のようす): ハブの thread がつける
static LEDS: Bkl<Vec<(u32, u16)>> = Bkl::new(Vec::new());

/// input.rs から: HID の口 num の LED を変える。割り込みからも来るので、ハブの thread に頼む (Linux の led_work)
fn asked(num: usize, what: crate::input::Ask) {
    let crate::input::Ask::Leds(on) = what else { return };
    let q = LEDS.get();
    q.retain(|l| l.0 != num as u32);
    q.push((num as u32, on));
    crate::proc::wakeup(&HUB_CHAN as *const u8 as usize);
}

/// コントローラ h の下の、明かりを変えるのを待つ LED (LEDS の何番目)
fn unlit(h: usize) -> Option<usize> {
    LEDS.get().iter().position(|l| hosts()[h].devs.iter().any(|d| d.hids.iter().any(|x| x.num == l.0)))
}

/// 数えおわって、まだドライバ (usbstor) に見せていない装置 (バスと番号)
static ADDED: Bkl<Vec<(u8, u8)>> = Bkl::new(Vec::new());
/// ハブの thread が眠る印と、待つときの印 (だれも起こさない)
static HUB_CHAN: u8 = 0;
static DELAY_CHAN: u8 = 0;
/// 制御転送の答えを待つ印 (rest) と、数えおわるのを待つ印 (init)
static ANSWER_CHAN: u8 = 0;
static READY_CHAN: u8 = 0;

/// つないだり外したり (Linux の hub_wq の hub_event: ルートのポートの変化を見て、外れたものを消し、つながったものを
/// 数える)
extern "C" fn hub_thread() -> ! {
    if !UP.load(Ordering::Acquire) {
        bring_up();
    }
    loop {
        if !hub_work() {
            if !READY.swap(true, Ordering::AcqRel) {
                crate::proc::wakeup(&READY_CHAN as *const u8 as usize);
            }
            let _ = crate::proc::sleep(&HUB_CHAN as *const u8 as usize);
        }
    }
}

/// いま来ているポートの変化をみな見る。変わったポートがあれば true
pub fn hub_work() -> bool {
    poll();
    let mut work = false;
    for h in 0..hosts().len() {
        let host = &hosts()[h];
        if host.changed.is_empty() && host.hubchg.is_empty() && host.halted.is_empty() && host.lost.is_empty() && host.sick.is_empty() && unlit(h).is_none() {
            continue;
        }
        work = true;
        // 装置をもどしているあいだは、番地 0 も、ポートの変化も、そちらのもの (Linux の address0_mutex と、ハブの lock)
        while resetting(h) {
            delay_ms(1);
            reset_advance(h);
        }
        hosts()[h].busy = true;
        while !hosts()[h].lost.is_empty() {
            let (b, k) = hosts()[h].lost.remove(0);
            reconnect(h, b, k);
        }
        while !hosts()[h].halted.is_empty() {
            let (id, ep) = hosts()[h].halted.remove(0);
            unhalt(&mut hosts()[h], id, ep);
        }
        while !hosts()[h].changed.is_empty() {
            let p = hosts()[h].changed.remove(0);
            port_change(h, p);
        }
        hubs(h);
        while !hosts()[h].hubchg.is_empty() {
            let id = hosts()[h].hubchg.remove(0);
            hub_change(h, id);
        }
        // ポートの変化を見てもまだ答えない HID は、リセットする (もどらなければ lost に)
        while !hosts()[h].sick.is_empty() {
            let (b, k) = hosts()[h].sick.remove(0);
            if !reset_here(h, b, k)
                && let Some(d) = hosts()[h].devs.iter_mut().find(|x| x.sys == Some((b, k)))
            {
                d.hids.iter_mut().for_each(|x| _ = x.retry.failed());
            }
        }
        // (書きつづける人がいても、1 度に、いまあるだけ)
        for _ in 0..LEDS.get().len() {
            let Some(k) = unlit(h) else { break };
            let (num, on) = LEDS.get().remove(k);
            hosts()[h].light(num, on);
        }
        hosts()[h].busy = false;
        // 待つあいだにためた知らせ (report と、ポートの変化)
        service(h);
    }
    // つないだ装置をドライバに (Linux の usb_probe_interface。転送の終わりは、ほかと同じくイベントで読む)
    while !ADDED.get().is_empty() {
        let (b, k) = ADDED.get().remove(0);
        crate::usbstor::added(b, k);
        crate::ax88772::added();
    }
    work
}

/// 止まった割り込みの端点を起こす (Linux の usbhid の hid_reset の usb_clear_halt): CLEAR_FEATURE (ENDPOINT_HALT) をして、
/// 受けるところを出しなおす
fn unhalt(host: &mut Host, id: u32, ep: u8) {
    let Some(d) = host.devs.iter().position(|d| d.id == id) else { return };
    let ok = host.control(d, 0x02, 1, 0, ep as u16, 0).is_ok();
    host.hc.reset_intr(id, ep);
    if ok {
        host.give(d, ep);
    } else {
        ill(&mut host.devs[d], ep, &mut host.sick);
    }
}

/// コントローラ h のルートのポート port の状態が変わった (Linux の port_event と hub_port_connect_change)。つながったものが
/// ハブなら、その下は hubs が見る
fn port_change(h: usize, port: u32) {
    let mut p = hosts()[h].hc.port_clear(port);
    let first = hosts()[h].first.iter().position(|&p| p == port);
    if let Some(k) = first {
        hosts()[h].first.remove(k);
        (p.any, p.changed) = (true, true);
    }
    if p.over {
        // 電気の流しすぎで切れた: 冷ましてから入れなおす。前は、そのポートは、電源を切るまで死んだままだった
        hosts()[h].over(format_args!("port {}: over-current", port));
        delay_ms(COOL_MS);
        hosts()[h].hc.port_power(port);
        delay_ms(POWER_GOOD_MS);
        let q = hosts()[h].hc.port_clear(port);
        if q.hot {
            hosts()[h].over(format_args!("port {}: still over-current", port));
        }
        p = PortNow { any: true, changed: p.changed || q.changed, ..q };
    }
    let at = |bu: &Bus| bu.hports.iter().position(|&q| q == port).filter(|_| bu.hc == h);
    let Some((b, k)) = BUSES.get().iter().enumerate().find_map(|(b, bu)| Some((b, at(bu)? as u8 + 1))) else { return };
    if let Some(i) = BUSES.get()[b].devs.iter().position(|u| u.as_ref().is_some_and(|u| u.port == k && u.hub.is_empty())) {
        // つながったままで使える: そのまま。つながりが変わっていれば、まだ答えるか (USB 3 のポートは、つなぎなおすとひとりでに
        // 使えるようになる。装置は番地をなくしている)
        if p.connected && p.enabled && (!p.changed || answers(h, b, i)) {
            return;
        }
        // 抜けていないのに使えなくなった (つながりの切れた USB 3 のポートか、雑音で止まった USB 2 のポート): つないだまま
        // もどす。ディスクなら、開いているファイルも root も、そのまま使える
        if (p.connected || p.broken) && stay(h, b, i, p.changed) {
            return;
        }
        disconnect(h, b, i);
        p = PortNow { any: true, changed: true, ..hosts()[h].hc.port_clear(port) };
    }
    // 装置のいない、つながりの切れたポート: ポートだけ warm reset で (Linux の「do warm reset, port only」)
    if p.broken && p.any {
        let up = hosts()[h].hc.port_reset(port, true).is_some();
        let q = hosts()[h].hc.port_clear(port);
        p = PortNow { connected: up && q.connected, changed: p.changed || q.changed, ..q };
    }
    // つながったままで、ほかの印だけ (リセットの終わりなど): 数えそこねた装置を、その知らせでまた数えない
    if !p.connected || !p.changed {
        return;
    }
    // つながりが落ちつくまで (Linux の hub_port_debounce: 100 ms)。はじめからつながっているものは、コントローラを起こしたときに
    // 待っている
    if first.is_none() {
        delay_ms(100);
    }
    attach(&mut hosts()[h], port);
    settle(h);
}

/// バス b の i 番目の装置が、番地をなくさずに、まだ同じ descriptor を答えるか (Linux の hub_port_connect_change の「Try to
/// resuscitate an existing device」)
fn answers(h: usize, b: usize, i: usize) -> bool {
    let host = &mut hosts()[h];
    let Some(d) = host.devs.iter().position(|x| x.sys == Some((b as u8, i as u8))) else { return false };
    let Ok(v) = host.descriptor(d, 0x80, 1, 0, 0, 18) else { return false };
    BUSES.get()[b].devs[i].as_ref().is_some_and(|u| u.dd[..] == v[..])
}

/// 使えなくなった装置を、外さずにもどすか。ハブ (下の装置も数えなおす) と USB の LAN (部品の用意からやりなおす) は、外して
/// 数えなおす。つながりが 1 度切れていれば、入れかわったかもしれないので、通し番号でたしかめられるディスクだけ
fn stays(b: usize, i: usize, changed: bool) -> bool {
    let Some(u) = &BUSES.get()[b].devs[i] else { return false };
    let any = |f: fn(u8, u8, u8) -> bool| (0..32).any(|k| f(b as u8, i as u8, k));
    u.nports == 0 && !any(crate::ax88772::claimed) && (!changed || u.serial.is_some() && any(crate::usbstor::claimed))
}

/// 使えなくなった装置を、外さずにもどす。もどした (か、もどらないので lost に入れた) なら true。つながりが 1 度切れていれば、電気も
/// 切れていたかもしれない: ディスクの中のキャッシュは消えている (usbstor.rs の power_lost)
fn stay(h: usize, b: usize, i: usize, changed: bool) -> bool {
    if !stays(b, i, changed) {
        return false;
    }
    if changed {
        crate::usbstor::power_lost(b as u8, i as u8);
    }
    reset_here(h, b as u8, i as u8)
}

/// ハブの thread で、装置をつないだままもどす (Linux の port_event の「do warm reset, full device」)。もどったか、もどらないので
/// lost に入れた (次に hub_work が外して数えなおす) なら true。もう抜いていたら false
fn reset_here(h: usize, b: u8, d: u8) -> bool {
    // メモリが足りなければ、できるまで (外してしまうと、root のディスクはもどらない)
    let mut n = 0;
    while !reset_begin(b, d, Stage::Settle, &ANSWER_CHAN as *const u8 as usize) {
        n += 1;
        if n > 200 {
            return false;
        }
        delay_ms(10);
    }
    loop {
        match reset_poll(b, d) {
            Ok(r) => return r.is_ok() || hosts()[h].lost.contains(&(b, d)),
            Err(_) => delay_ms(1),
        }
    }
}

/// 数えなおすあいだに、待っているディスクのリセット (reset_start) を先に (Linux は 1 回ごとに address0_mutex を放す)
fn let_resets(host: &mut Host) {
    if !core::mem::take(&mut host.wanted) || !in_hub() {
        return;
    }
    let Some(h) = hosts().iter().position(|x| core::ptr::eq(x, host)) else { return };
    host.busy = false;
    delay_ms(20);
    while resetting(h) {
        delay_ms(1);
        reset_advance(h);
    }
    host.busy = true;
}

/// 数えた装置を /sys と /dev/bus/usb に出し、割り込みの端点に受けるところを出す。数えそこねたもの (/sys に出さな
/// かったもの) は忘れる
fn settle(h: usize) {
    let host = &mut hosts()[h];
    for (b, k, d) in place(BUSES.get(), host, h) {
        let bu = &BUSES.get()[b as usize];
        if let Some(u) = &bu.devs[k as usize] {
            crate::usbfs::add(bu, u);
            ADDED.get().push((b, k));
        }
        host.arm(d);
    }
    while let Some(d) = host.devs.iter().position(|x| x.sys.is_none()) {
        host.teardown(d);
    }
}

/// ハブ (Dev の id) のポートが変わった (Linux の hub_event: ポートごとに変化の印を消し、外れたものを消して、
/// つながったものを数える)。見おわったら、次の変化を受けるところを出す
fn hub_change(h: usize, id: u32) {
    let at = |id: u32| hosts()[h].devs.iter().position(|x| x.id == id);
    let Some(d) = at(id) else { return };
    let (Some(n), Some((b, i))) = (hosts()[h].devs[d].hub, hosts()[h].devs[d].sys) else { return };
    let Some(path) = BUSES.get()[b as usize].devs[i as usize].as_ref().map(|u| u.ports()) else { return };
    hub_self(&mut hosts()[h], d, n);
    for q in 1..=n {
        let host = &mut hosts()[h];
        let Some(d) = at(id) else { return };
        let Some((mut st, mut ch)) = host.port_clear(d, q) else { continue };
        let root = host.devs[d].at.root;
        if ch & PS_OVER_CURRENT != 0 {
            // 電気の流しすぎで切れた: 冷ましてから入れなおす
            host.over(format_args!("hub port {}.{}: over-current", root, q));
            delay_ms(COOL_MS);
            let _ = hosts()[h].control(d, 0x23, 3, HF_PORT_POWER, q as u16, 0);
            delay_ms(POWER_GOOD_MS);
            let host = &mut hosts()[h];
            let Some(d) = at(id) else { return };
            let Some((now, more)) = host.port_clear(d, q) else { continue };
            (st, ch) = (now, ch | more);
            if st & PS_OVER_CURRENT != 0 {
                host.over(format_args!("hub port {}.{}: still over-current", root, q));
            }
        }
        let mut want = path.clone();
        want.push(q);
        let mut changed = ch & PS_CONNECTION != 0;
        // USB 3 のつながりが切れた (SS.Inactive): warm reset でしかもどらない
        let mut broken = ch != 0 && host.devs[d].broken(st);
        if let Some(k) = BUSES.get()[b as usize].devs.iter().position(|u| u.as_ref().is_some_and(|u| u.ports() == want)) {
            // つながったままで使える: そのまま。雑音で止まったポートと、つながりが 1 度切れたディスクは、つないだままもどす
            // (Linux の port_event の「disabled by hub (EMI?), re-enabling...」は、外して数えなおす)
            if !changed && !broken && (st & PS_ENABLE != 0 || ch & PS_ENABLE == 0) {
                continue;
            }
            // 抜いたときも、つながりは先に切れる: 空いたポートになるか、すこし見る (Linux の port_event)
            for _ in 0..DETECT_TRIES {
                if !broken {
                    break;
                }
                delay_ms(DETECT_MS);
                let host = &mut hosts()[h];
                let Some(d) = at(id) else { return };
                let Some((now, more)) = host.port_clear(d, q) else { break };
                (st, changed, broken) = (now, changed || more & PS_CONNECTION != 0, host.devs[d].broken(now));
            }
            if st & PS_CONNECTION != 0 && st & PS_ENABLE != 0 && answers(h, b as usize, k) {
                continue;
            }
            if !changed && !broken {
                println!("{}: hub port {}.{}: disabled by hub (EMI?), re-enabling...", hosts()[h].hc.name(), root, q);
            }
            if (st & PS_CONNECTION != 0 || broken) && stay(h, b as usize, k, changed) {
                continue;
            }
            disconnect(h, b as usize, k);
            changed = true;
        }
        // (だれもいない、つながりの切れたポートも、hub_port の warm reset で)
        if !broken && (!changed || st & PS_CONNECTION == 0) {
            continue;
        }
        delay_ms(100);
        let host = &mut hosts()[h];
        let Some(d) = at(id) else { return };
        if host.port_status(d, q).is_none_or(|(s, _)| s & PS_CONNECTION == 0 && !host.devs[d].broken(s)) {
            continue;
        }
        hub_port(host, d, q);
        settle(h);
        hubs(h);
    }
    if let Some(d) = at(id) {
        let host = &mut hosts()[h];
        if let Some((ep, _)) = host.devs[d].status {
            host.give(d, ep);
        }
    }
}

/// ハブ d そのものの状態 (Linux の hub_event のおしまい): 変わった印を消し、ハブぜんたいで電気を流しすぎて切れていたら、入れなおす
fn hub_self(host: &mut Host, d: usize, n: u8) {
    let id = host.devs[d].id;
    let status = |host: &mut Host, d: usize| {
        host.control(d, 0xa0, 0, 0, 0, 4).ok()?;
        let b = unsafe { core::slice::from_raw_parts(host.hc.buf(), 4) };
        Some((u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]])))
    };
    let Some((_, ch)) = status(host, d) else { return };
    for f in HF_C_HUB {
        if ch >> f & 1 != 0 {
            let _ = host.control(d, 0x20, 1, f, 0, 0);
        }
    }
    if ch & HS_OVER_CURRENT == 0 {
        return;
    }
    let root = host.devs[d].at.root;
    host.over(format_args!("hub at port {}: over-current", root));
    delay_ms(COOL_HUB_MS);
    for q in 1..=n {
        let Some(d) = host.devs.iter().position(|x| x.id == id) else { return };
        let _ = host.control(d, 0x23, 3, HF_PORT_POWER, q as u16, 0);
    }
    delay_ms(POWER_GOOD_MS);
    if let Some(d) = host.devs.iter().position(|x| x.id == id)
        && status(host, d).is_some_and(|(st, _)| st & HS_OVER_CURRENT != 0)
    {
        host.over(format_args!("hub at port {}: still over-current", root));
    }
}

/// もどらない装置を、抜いて差したことにする (Linux の hub_port_logical_disconnect)
fn reconnect(h: usize, b: u8, k: u8) {
    let Some(d) = hosts()[h].devs.iter().position(|x| x.sys == Some((b, k))) else { return };
    let mut at = hosts()[h].devs[d].at.clone();
    disconnect(h, b as usize, k as usize);
    let host = &mut hosts()[h];
    match at.hub.pop() {
        None => {
            host.hc.port_disable(at.root);
            attach(host, at.root);
        }
        Some(q) => {
            let Some(up) = host.devs.iter().position(|x| x.at.root == at.root && x.at.hub == at.hub) else { return };
            hub_port(host, up, q);
        }
    }
    settle(h);
}

/// バス b の i 番目の装置と、その下 (ハブの下の装置) を外す (Linux の usb_disconnect: 下のものから。evdev、usbfs の
/// ノード、/sys から消し、コントローラにも忘れさせる)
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
        let Some(u) = bu.devs[k].as_ref() else { continue };
        println!("usb {}-{}: USB disconnect, device number {}", bu.num, u.devpath(), u.devnum);
        // eth0 が消える知らせに、のっていた口の名前がいる
        crate::ax88772::remove(b as u8, k as u8);
        let Some(u) = bu.devs[k].take() else { continue };
        for x in &u.hids {
            crate::input::remove(x.input);
        }
        crate::usbfs::remove(b as u8, k as u8, bu, &u);
        crate::usbstor::remove(b as u8, k as u8);
        let host = &mut hosts()[h];
        host.sick.retain(|&x| x != (b as u8, k as u8));
        host.lost.retain(|&x| x != (b as u8, k as u8));
        if let Some(d) = host.devs.iter().position(|x| x.sys == Some((b as u8, k as u8))) {
            host.teardown(d);
        }
        RESETS.get().retain(|r| (r.b, r.d) != (b as u8, k as u8));
    }
}

// ---- 答えなくなった装置をもどす (Linux の usb_reset_device と usb_reset_and_verify_device) ----

/// リセット 1 つ
struct Reset {
    b: u8,
    d: u8,
    stage: Stage,
    /// その中の何歩めか、いまの段の時間切れと、次に見るとき (uptime_ns)、これまでにしくじった数
    k: u8,
    end: u64,
    next: u64,
    tries: usize,
    /// 待っている人の数 (ハブの thread がもどしているところへ、usbstor も来る)
    refs: u8,
    /// 出した制御転送の番号 (0 は、待っていない) と終わり、その中身のページ。終わったら chan を起こす
    urb: u64,
    chan: usize,
    st: Option<(i32, usize)>,
    buf: *mut u8,
    res: Option<Result<(), i64>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    /// つながりの切れたポートが、ほんとうに抜いたのではないか、すこし待って見る (Linux の port_event: USB 3 の装置を抜くと、
    /// まず SS.Inactive になり、12 ms あとに空く)
    Settle,
    Port,
    Address,
    /// 装置の descriptor (はじめの 8 バイトで端点 0 の最大のパケット、それから 18 バイト) と通し番号: 同じ装置か (Linux の
    /// descriptors_changed)
    Verify,
    Config,
}

impl Drop for Reset {
    fn drop(&mut self) {
        crate::kalloc::free(self.buf);
    }
}

static RESETS: Bkl<Vec<Reset>> = Bkl::new(Vec::new());
/// 制御転送の番号 (usbfs は 1 から、ax88772 は 1 << 61 から、usbstor は 1 << 62 から)
static RESET_URB: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1 << 60);

fn reset_done(id: u64, status: i32, actual: usize) {
    if let Some(r) = RESETS.get().iter_mut().find(|r| r.urb == id) {
        r.st = Some((status, actual));
        crate::proc::wakeup(r.chan);
    }
}

/// コントローラ h で、装置をもどしているか
fn resetting(h: usize) -> bool {
    RESETS.get().iter().any(|r| r.res.is_none() && BUSES.get()[r.b as usize].hc == h)
}

/// バス b の d 番目の装置のポートのリセットを始める。装置がもうないか、ハブの thread がそのコントローラで装置を数えていれば
/// (番地 0 を使っている) false。ハブの thread がこの装置をもどしているところなら、いっしょに待つ。始めたら、答えが出るまで
/// reset_poll を (次に見るときまでか、chan が起こされるまで眠ってよい)
pub fn reset_start(b: u8, d: u8, chan: usize) -> bool {
    let Some((host, x)) = locate(b, d) else { return false };
    let root = host.devs[x].at.root;
    if let Some(r) = RESETS.get().iter_mut().find(|r| (r.b, r.d) == (b, d)) {
        if r.res.is_none() {
            (r.refs, r.chan) = (r.refs + 1, chan);
        }
        return r.res.is_none();
    }
    host.wanted |= host.busy;
    if host.busy || !reset_begin(b, d, Stage::Port, chan) {
        return false;
    }
    // ハブの thread がまだ見ていないだけで、つながりが 1 度切れていた
    if host.hc.port_now(root).changed {
        crate::usbstor::power_lost(b, d);
    }
    true
}

fn reset_begin(b: u8, d: u8, stage: Stage, chan: usize) -> bool {
    let Some(buf) = crate::kalloc::alloc_low() else { return false };
    RESETS.get().push(Reset { b, d, stage, k: 0, end: 0, next: 0, tries: 0, refs: 1, urb: 0, chan, st: None, buf, res: None });
    true
}

/// 始めたリセットを進める (眠らない)。おわれば答え、まだなら、次に見るとき (uptime_ns) を Err で。もどらなければ ENODEV
pub fn reset_poll(b: u8, d: u8) -> Result<Result<(), i64>, u64> {
    if let Some(bu) = BUSES.get().get(b as usize) {
        reset_advance(bu.hc);
    }
    let Some(k) = RESETS.get().iter().position(|r| (r.b, r.d) == (b, d)) else { return Ok(Err(-ENODEV)) };
    let r = &mut RESETS.get()[k];
    match r.res {
        Some(x) => {
            r.refs -= 1;
            if r.refs == 0 {
                RESETS.get().remove(k);
            }
            Ok(x)
        }
        None => Err(r.next),
    }
}

/// コントローラ h のリセットを (同じときに 1 つだけ: 番地 0 は 1 つ)、できるところまで
fn reset_advance(h: usize) {
    service(h);
    let Some(r) = RESETS.get().iter_mut().find(|r| r.res.is_none() && BUSES.get()[r.b as usize].hc == h) else { return };
    let ms = |ms: u64| crate::timer::uptime_ns() + ms * 1_000_000;
    let finish = |r: &mut Reset, x: Result<(), i64>| {
        r.res = Some(x);
        crate::proc::wakeup(r.chan);
    };
    loop {
        let now = ms(0);
        if now < r.next && r.st.is_none() {
            return;
        }
        let Some((host, x)) = locate(r.b, r.d) else {
            return finish(r, Err(-ENODEV));
        };
        if r.end == 0 {
            r.end = ms(STAGE_MS);
        }
        let late = now >= r.end && r.st.is_none();
        if r.st.is_some() {
            r.urb = 0;
        }
        let step = if late { Step::Fail } else { reset_step(host, x, r) };
        match step {
            Step::Wait(n) => {
                r.next = ms(n).min(r.end);
                return;
            }
            Step::Done(()) => {
                let next = match r.stage {
                    Stage::Settle => Stage::Port,
                    Stage::Port => Stage::Address,
                    Stage::Address => Stage::Verify,
                    Stage::Verify => Stage::Config,
                    Stage::Config => return finish(r, Ok(())),
                };
                (r.stage, r.k, r.end, r.next) = (next, 0, 0, 0);
            }
            Step::Fail if r.stage == Stage::Settle => return finish(r, Err(-ENODEV)),
            Step::Fail => {
                if r.urb != 0 {
                    host.hc.cancel(r.urb, -ENOENT);
                }
                (r.stage, r.k, r.end, r.next, r.urb, r.st) = (Stage::Port, 0, 0, 0, 0, None);
                r.tries += 1;
                if r.tries >= TRIES {
                    println!("{}: port {}: the device did not come back from a reset", host.hc.name(), host.devs[x].at.root);
                    host.lost.push((r.b, r.d));
                    crate::proc::wakeup(&HUB_CHAN as *const u8 as usize);
                    return finish(r, Err(-ENODEV));
                }
            }
        }
    }
}

/// 装置 id (Hcd の番号) に制御転送を出す。終わりは Reset の st に
fn reset_ctrl(host: &mut Host, id: u32, r: &mut Reset, setup: [u8; 8]) -> Step<()> {
    let len = u16::from_le_bytes([setup[6], setup[7]]) as usize;
    r.urb = RESET_URB.fetch_add(1, Ordering::Relaxed);
    (r.st, r.k) = (None, r.k + 1);
    if crate::fail::usb() {
        return Step::Wait(STAGE_MS);
    }
    let u = Urb { id: r.urb, done: reset_done, ep: 0, desc: (0, 64, 0), setup: Some(setup), len, zero: false, stream: (0, 0) };
    match host.hc.submit(id, &u, &segs(&[r.buf], len), &[]) {
        Ok(()) => Step::Wait(STAGE_MS),
        Err(_) => Step::Fail,
    }
}

/// いまの段の 1 歩。制御転送の終わり (r.st) は、次の歩が見る (しくじっていればここで Fail)
fn reset_step(host: &mut Host, x: usize, r: &mut Reset) -> Step<()> {
    let (id, at) = (host.devs[x].id, host.devs[x].at.clone());
    let bad = r.st.take().is_some_and(|(st, _)| st < 0);
    // (言語の一覧を答えない装置もある: 数えるときと同じく、英語で)
    // (ハブのポートの、リセットのあとの印を消すのは、しくじってもよい)
    let known = BUSES.get()[r.b as usize].devs[r.d as usize].as_ref();
    let idle = |k: u8| k >= 2 && known.is_some_and(|u| k as usize <= u.hids.len() + 1);
    let fine = match r.stage {
        Stage::Port => r.k >= 4,
        Stage::Config => idle(r.k),
        stage => (stage, r.k) == (Stage::Verify, 3),
    };
    if bad && !fine {
        return Step::Fail;
    }
    let data = unsafe { core::slice::from_raw_parts(r.buf, 255) };
    // 別の装置になった (ファームウェアを読みこんだあとや、差しかえたあと): くり返さない
    let other = |r: &mut Reset| {
        r.tries = TRIES;
        Step::Fail
    };
    match (r.stage, r.k) {
        (Stage::Settle, k) => {
            let p = host.hc.port_now(at.root);
            if p.broken && k < DETECT_TRIES {
                r.k += 1;
                return Step::Wait(DETECT_MS);
            }
            if p.connected { Step::Done(()) } else { Step::Fail }
        }
        (Stage::Port, _) if at.hub.is_empty() => match host.hc.port_reset_step(at.root, &mut r.k) {
            // USB 3 は、つなぎなおすと速さが変わることも (Linux の hub_port_wait_reset は udev->speed を入れなおす)
            Step::Done(speed) if speed == at.speed || speed > SPEED_HIGH && at.speed > SPEED_HIGH => {
                reset_say(r, &at);
                Step::Done(())
            }
            Step::Wait(n) => Step::Wait(n),
            _ => Step::Fail,
        },
        // ハブのポート: SET_FEATURE (PORT_RESET)、GET_STATUS を 10 ms おきに、CLEAR_FEATURE (C_PORT_RESET)
        (Stage::Port, k) => {
            let q = at.hub[at.hub.len() - 1];
            let Some(hub) = host.devs.iter().find(|u| u.at.root == at.root && u.at.hub[..] == at.hub[..at.hub.len() - 1]) else { return Step::Fail };
            let up = hub.id;
            if hub.ss() {
                let step = ss_port_step(host, up, r, q);
                if matches!(step, Step::Done(())) {
                    reset_say(r, &at);
                }
                return step;
            }
            match k {
                0 => reset_ctrl(host, up, r, [0x23, 3, HF_PORT_RESET as u8, 0, q, 0, 0, 0]),
                2 => reset_ctrl(host, up, r, [0xa3, 0, 0, 0, q, 0, 4, 0]),
                3 if data[0] as u16 & PS_CONNECTION == 0 => Step::Fail,
                // (つながりが 1 度切れていたのを、ハブの thread がまだ見ていない)
                3 if data[0] as u16 & (PS_RESET | PS_ENABLE) == PS_ENABLE => {
                    if data[2] as u16 & PS_CONNECTION != 0 {
                        crate::usbstor::power_lost(r.b, r.d);
                    }
                    reset_ctrl(host, up, r, [0x23, 1, HF_C_PORT_RESET as u8, 0, q, 0, 0, 0])
                }
                1 | 3 => {
                    r.k = 2;
                    Step::Wait(10)
                }
                4 => {
                    r.k = 5;
                    Step::Wait(RECOVERY_MS)
                }
                _ => {
                    reset_say(r, &at);
                    Step::Done(())
                }
            }
        }
        (Stage::Address, _) => host.hc.readdress(id, &mut r.k),
        (Stage::Verify, 0) => reset_ctrl(host, id, r, [0x80, 6, 0, 1, 0, 0, 8, 0]),
        (Stage::Verify, 1) => {
            let real = if at.speed >= 4 { 1u32 << data[7].min(15) } else { data[7] as u32 };
            if real != 0 && real != ep0_guess(at.speed) && host.hc.set_mps0(id, real).is_err() {
                return Step::Fail;
            }
            reset_ctrl(host, id, r, [0x80, 6, 0, 1, 0, 0, 18, 0])
        }
        (Stage::Verify, 2) => match known {
            Some(u) if u.dd[..] == data[..18] && u.serial.is_none() => Step::Done(()),
            Some(u) if u.dd[..] == data[..18] => reset_ctrl(host, id, r, [0x80, 6, 0, 3, 0, 0, 4, 0]),
            _ => other(r),
        },
        (Stage::Verify, 3) => {
            let (idx, lang) = (known.map_or(0, |u| u.dd[16]), if !bad && data[0] >= 4 { [data[2], data[3]] } else { 0x0409u16.to_le_bytes() });
            reset_ctrl(host, id, r, [0x80, 6, idx, 3, lang[0], lang[1], 255, 0])
        }
        (Stage::Verify, _) if known.and_then(|u| u.serial.as_ref()).is_some_and(|s| *s == text(data)) => Step::Done(()),
        (Stage::Verify, _) => other(r),
        (Stage::Config, 0) => {
            let n = BUSES.get()[r.b as usize].devs[r.d as usize].as_ref().and_then(|u| u.cds.first()).map_or(1, |cd| cd[5]);
            reset_ctrl(host, id, r, [0, 9, n, 0, 0, 0, 0, 0])
        }
        // HID の口に SET_IDLE (0) (数えたときと同じ。Linux の hid_post_reset。しくじってもよい)
        (Stage::Config, k) if known.is_some_and(|u| (k as usize) <= u.hids.len()) => {
            let iface = known.map_or(0, |u| u.hids[k as usize - 1].iface);
            reset_ctrl(host, id, r, [0x21, 0x0a, 0, 0, iface, 0, 0, 0])
        }
        // 0 でない alternate setting だった口も、そこへ (Linux の usb_reset_and_verify_device)
        (Stage::Config, k) if known.is_some_and(|u| (k as usize) <= u.hids.len() + u.alts.len()) => {
            let (iface, alt) = known.map_or((0, 0), |u| u.alts[k as usize - 1 - u.hids.len()]);
            reset_ctrl(host, id, r, set_interface(iface, alt))
        }
        (Stage::Config, _) => {
            // 閉じた割り込みの端点 (いっしょの口の HID) を開きなおす。bulk の端点は、次の転送が開く。装置は、押していたキーを忘れて
            // いるので、離したことにする (まだ押していれば、装置がまた言う)
            for x in &mut host.devs[x].hids {
                x.retry.at = 0;
                crate::input::release_keys(x.input);
                // LED も忘れている
                let on = crate::input::leds(x.input);
                if x.boot || on != 0 {
                    asked(x.num as usize, crate::input::Ask::Leds(on));
                }
            }
            let cd = BUSES.get()[r.b as usize].devs[r.d as usize].as_ref().and_then(|u| u.cds.first());
            for (ep, len) in host.devs[x].hids.iter().map(|h| (h.ep, h.report.len)).collect::<Vec<_>>() {
                if let Some((.., mps, interval)) = cd.and_then(|cd| endpoints(cd).find(|e| e.1 == ep))
                    && host.hc.open_intr(id, ep, mps, interval, len).is_ok()
                {
                    host.give(x, ep);
                }
            }
            Step::Done(())
        }
    }
}

/// USB 3 のハブ up のポート q のリセットの 1 歩 (hub_port_reset_ss と同じことを): GET_STATUS を見て、つながりが切れていれば warm reset で、
/// GET_STATUS を 10 ms おきに、つながりなおすまで。それから、変わった印を消す
fn ss_port_step(host: &mut Host, up: u32, r: &mut Reset, q: u8) -> Step<()> {
    // 3 からの歩が、ひとつずつ消す
    const RECOVER: u8 = 3 + HF_SS_RESET_DONE.len() as u8;
    let b = unsafe { core::slice::from_raw_parts(r.buf, 4) };
    let (st, ch) = (u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]]));
    match r.k {
        0 | 2 => reset_ctrl(host, up, r, [0xa3, 0, 0, 0, q, 0, 4, 0]),
        1 if st & PS_CONNECTION == 0 && !link_broken(st) => Step::Fail,
        1 => {
            // (つながりが 1 度切れていたのを、ハブの thread がまだ見ていない)
            if ch & PS_CONNECTION != 0 {
                crate::usbstor::power_lost(r.b, r.d);
            }
            let feature = if link_broken(st) { HF_BH_PORT_RESET } else { HF_PORT_RESET };
            reset_ctrl(host, up, r, [0x23, 3, feature as u8, 0, q, 0, 0, 0])
        }
        // 終わったのに切れている: 次は warm reset になる
        3 if st & PS_RESET == 0 && link_broken(st) => Step::Fail,
        3 if st & (PS_RESET | PS_CONNECTION | PS_ENABLE) != PS_CONNECTION | PS_ENABLE => {
            if crate::timer::uptime_ns() + (STAGE_MS - RECONNECT_MS) * 1_000_000 > r.end {
                return Step::Fail;
            }
            r.k = 2;
            Step::Wait(10)
        }
        k @ 3..RECOVER => reset_ctrl(host, up, r, [0x23, 1, HF_SS_RESET_DONE[k as usize - 3] as u8, 0, q, 0, 0, 0]),
        RECOVER => {
            r.k += 1;
            Step::Wait(RECOVERY_MS)
        }
        _ => Step::Done(()),
    }
}

/// Linux の hub_port_init の「reset SPEED USB device number N using DRIVER」
fn reset_say(r: &Reset, at: &At) {
    let bu = &BUSES.get()[r.b as usize];
    let Some(u) = &bu.devs[r.d as usize] else { return };
    let speed = ["", "full-speed", "low-speed", "high-speed", "SuperSpeed", "SuperSpeed Plus"][at.speed.min(5) as usize];
    let driver = HCDS.iter().find(|h| h.0 == crate::pci::devs()[bu.pci].class).map_or("", |h| h.1);
    println!("usb {}-{}: reset {} USB device number {} using {}", bu.num, u.devpath(), speed, u.devnum, driver);
}

// ---- usbfs と usbstor の転送 (Linux の usb_submit_urb と usb_kill_urb) ----

/// usbfs と usbstor が出す転送 (Linux の struct urb のうち、コントローラに渡すもの)
pub struct Urb {
    /// 番号 (終わると done に: usbfs.rs、usbstor.rs と ax88772.rs で分けてある)
    pub id: u64,
    pub done: fn(u64, i32, usize),
    /// 端点の番地 (0 は制御)
    pub ep: u8,
    /// 端点の descriptor の bmAttributes、wMaxPacketSize と bInterval (0 でない端点)
    pub desc: (u8, u16, u8),
    /// 制御転送の setup
    pub setup: Option<[u8; 8]>,
    pub len: usize,
    /// OUT の長さが最大のパケットの倍数なら、長さ 0 のパケットを足す (URB_ZERO_PACKET)
    pub zero: bool,
    /// SuperSpeed の bulk の stream の番号 (1 から) と、その端点に開く stream の数。使わなければ (0, 0)
    pub stream: (u16, u16),
}

impl Urb {
    /// 中身は装置から来るか
    pub fn input(&self) -> bool {
        self.setup.map_or(self.ep & 0x80 != 0, |s| s[0] & 0x80 != 0 && self.len > 0)
    }
}

/// 転送の中身のかたまり: 物理番地と長さ (ページをこえない。終わりのもののほかは、足した長さが最大のパケットにそろう:
/// 途中でリングの segment が変わるとき、Link の前はパケットの切れめでなければならない。xHCI の 4.11.7.1)
pub type Seg = (u64, usize);

/// 1 ページずつの len バイト
pub fn segs(pages: &[*mut u8], len: usize) -> Vec<Seg> {
    pages.iter().enumerate().take(len.div_ceil(PAGE)).map(|(k, &p)| (v2p(p as usize) as u64, (len - k * PAGE).min(PAGE))).collect()
}

/// バス b の d 番目の装置 (ルートハブでないもの) のあるコントローラと、その devs の番号
fn locate(b: u8, d: u8) -> Option<(&'static mut Host, usize)> {
    let host = &mut hosts()[BUSES.get().get(b as usize)?.hc];
    let x = host.devs.iter().position(|x| x.sys == Some((b, d)))?;
    Some((host, x))
}

/// 転送を出す (usbfs と usbstor): バス b の d 番目の装置 (ルートハブでないもの)。中身は segs (あわせて u.len バイト)。
/// 終わると u.done (状態と運んだ長さ)
pub fn submit(b: u8, d: u8, u: &Urb, segs: &[Seg]) -> Result<(), i64> {
    let (host, x) = locate(b, d).ok_or(-ENODEV)?;
    let dev = &host.devs[x];
    // HID とハブの端点 (口をつかめないので来ないはず)
    if u.setup.is_none() && (dev.hids.iter().any(|h| h.ep == u.ep) || dev.status.is_some_and(|s| s.0 == u.ep)) {
        return Err(-EBUSY);
    }
    let cds = BUSES.get()[b as usize].devs[d as usize].as_ref().map_or(&[][..], |u| &u.cds);
    host.hc.submit(dev.id, u, segs, cds)?;
    dev.urbs.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// 転送をとりやめる (Linux の usb_kill_urb)。終わっていなければ ENOENT で done
pub fn cancel(id: u64) {
    for host in hosts().iter_mut() {
        if host.hc.cancel(id, -ENOENT) {
            return;
        }
    }
}

/// usbfs が開いた端点を閉じる (Linux の usb_disable_endpoint: 出したままの転送は ESHUTDOWN で終わる。SETINTERFACE と
/// SETCONFIGURATION)
pub fn close_eps(b: u8, d: u8, eps: &[u8]) {
    if let Some((host, x)) = locate(b, d) {
        host.hc.close_eps(host.devs[x].id, eps);
    }
}

/// SET_INTERFACE の setup
pub fn set_interface(iface: u8, alt: u8) -> [u8; 8] {
    [1, 11, alt, 0, iface, 0, 0, 0]
}

/// 口を alternate setting alt にした (SET_INTERFACE は、呼ぶ人が送った): リセットのあとも、そこへもどす
pub fn set_alt(b: u8, d: u8, iface: u8, alt: u8) {
    if let Some(u) = BUSES.get().get_mut(b as usize).and_then(|bu| bu.devs.get_mut(d as usize)?.as_mut()) {
        u.alts.retain(|a| a.0 != iface);
        if alt != 0 {
            u.alts.push((iface, alt));
        }
    }
}

/// 装置のあるコントローラで、1 つの端点に開ける stream の数
pub fn streams(b: u8, d: u8) -> u16 {
    locate(b, d).map_or(0, |(host, _)| host.hc.streams())
}

/// 端点の data toggle をもどす (Linux の usb_reset_endpoint: CLEAR_HALT と RESETEP)。開いていれば閉じて、次に使うときに
/// 開きなおす。転送を出したままならしない (Linux も EP not empty でことわる)
pub fn reset_ep(b: u8, d: u8, ep: u8) {
    if let Some((host, x)) = locate(b, d)
        && !host.hc.queued(host.devs[x].id, ep)
    {
        host.hc.close_eps(host.devs[x].id, &[ep]);
    }
}

/// イベントを読む (usbfs が転送の終わりを待つとき)
pub fn kick() {
    for h in 0..hosts().len() {
        service(h);
    }
}

/// ルートハブへの制御転送 (Linux の hcd.c の rh_call_control: 装置の標準の要求。BOS とハブの class の要求は xhci-hub.c
/// の xhci_hub_control と ehci-hub.c の ehci_hub_control。ポートや hub の feature を変える要求はまだ: STALL)。答えの長さ
pub fn root_control(b: u8, setup: [u8; 8], out: &mut [u8]) -> Result<usize, i64> {
    let bu = BUSES.get().get(b as usize).ok_or(-ENODEV)?;
    let hc = &hosts()[bu.hc].hc;
    let u = bu.devs.first().and_then(|u| u.as_ref()).ok_or(-ENODEV)?;
    u.urbs.fetch_add(1, Ordering::Relaxed);
    let value = u16::from_le_bytes([setup[2], setup[3]]);
    let wlen = u16::from_le_bytes([setup[6], setup[7]]) as usize;
    let v = match (setup[0], setup[1]) {
        // GET_STATUS (self-powered)、GET_CONFIGURATION、GET_INTERFACE
        (0x80, 0) => alloc::vec![1, 0],
        (0x80, 8) => alloc::vec![1],
        (0x80, 10) => alloc::vec![0],
        (0x80, 6) => match (value >> 8, value as u8) {
            (1, _) => u.dd.to_vec(),
            (2, _) => u.cds[0].clone(),
            (3, 0) => alloc::vec![4, 3, 9, 4],
            (3, 1) => rh_string(u.serial.as_deref()),
            (3, 2) => rh_string(u.product.as_deref()),
            (3, 3) => rh_string(u.manufacturer.as_deref()),
            (15, _) if bu.ss => u.bos.clone(),
            _ => return Err(-EPIPE),
        },
        // 端点の GET_STATUS (止まっていない)
        (0x82, 0) => alloc::vec![0, 0],
        // ハブの class の要求 (Linux の xhci_hub_control): GetHubStatus (電源も過電流もポートごと)、GetHubDescriptor、
        // GetPortStatus。答えの長さは rh_call_control が決める (GetPortStatus は wValue が 0 なら 4、ほかは 8)
        (0xa0, 0) => alloc::vec![0; 4],
        (0xa0, 6) => {
            if bu.ss && (wlen < 12 || value >> 8 != 0x2a) {
                return Err(-EPIPE);
            }
            hc.hub_desc(&bu.hports, bu.ss)
        }
        (0xa3, 0) => {
            let p = u16::from_le_bytes([setup[4], setup[5]]) as u8 as usize;
            let &x = bu.hports.get(p.wrapping_sub(1)).ok_or(-EPIPE)?;
            let mut v = hc.port_status(x, bu.ss).to_le_bytes().to_vec();
            if value == 2 && hc.root_hub().tt {
                // USB 3.1 の Extended Port Status (QEMU の xHCI は USB 3.0 なので Linux も EINVAL)。EHCI は wValue を見ない
                return Err(-EINVAL);
            }
            if value != 0 {
                v.resize(8, 0);
            }
            v
        }
        // CLEAR_FEATURE、SET_FEATURE、SET_ADDRESS、SET_CONFIGURATION、SET_INTERFACE と端点の CLEAR_FEATURE、SET_FEATURE
        (0x00, 1 | 3 | 5 | 9 | 11) | (0x02, 1 | 3) => Vec::new(),
        _ => return Err(-EPIPE),
    };
    let n = v.len().min(wlen).min(out.len());
    out[..n].copy_from_slice(&v[..n]);
    Ok(n)
}

/// ルートハブの文字列の descriptor (Linux の ascii2desc: 254 バイトまで)
fn rh_string(s: Option<&str>) -> Vec<u8> {
    let s = s.unwrap_or("");
    let t = (2 + 2 * s.len()).min(254);
    let mut v = alloc::vec![t as u8, 3];
    for c in s.bytes() {
        v.extend_from_slice(&[c, 0]);
    }
    v.truncate(t);
    v
}

/// 割り込み (MSI-X か INTx: INTx の線はほかの装置と分けあう)
fn intr(irq: u32) {
    for h in 0..hosts().len() {
        if hosts()[h].hc.irq() == Some(irq) {
            service(h);
        }
    }
    crate::ax88772::bottom();
}

/// タイマから: 割り込みが来なかったときのためと、しくじった割り込みの転送を出しなおすため
fn poll() {
    for h in 0..hosts().len() {
        service(h);
        retries(h);
    }
    crate::ax88772::bottom();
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
    /// 速さ (1 full、2 low、3 high、4 super、5 super plus)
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
    /// 0 でない alternate setting にした口 (口の番号と alternate: set_alt)
    pub alts: Vec<(u8, u8)>,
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

    /// Linux の devpath (ルートハブは 0、ハブの下は P.Q.R)
    pub fn devpath(&self) -> String {
        let p = self.ports();
        if p.is_empty() { "0".into() } else { p.iter().map(|q| alloc::format!("{}", q)).collect::<Vec<_>>().join(".") }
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
    /// コントローラ (hosts の何番目) と、ルートハブのポートごとのコントローラのポートの番号
    hc: usize,
    hports: Vec<u32>,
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
pub static HID_NUM: AtomicU32 = AtomicU32::new(0);

/// USB のバス (modprobe usbhid で起こしたあと。コントローラがなければ空)
pub fn buses() -> &'static [Bus] {
    BUSES.get()
}

/// コントローラのバス (USB 2 と USB 3 のポートで分ける。ルートハブのポートの番号は、その版のポートの中の順: Linux の
/// xhci_create_rhub_port_array)
fn add_buses(buses: &mut Vec<Bus>, host: &Host, pci: usize, h: usize) {
    for ss in [false, true] {
        let hports = host.hc.ports(ss);
        if hports.is_empty() {
            continue;
        }
        let num = buses.len() as u8 + 1;
        let devs = alloc::vec![Some(root_hub(ss, pci, host.hc.root_hub()))];
        buses.push(Bus { num, pci, ss, ports: hports.len() as u8, devs, hc: h, hports, devnum_next: 2 });
    }
}

/// 数えた装置 (host.found) をバスに置く: ルートハブのポートの番号と devnum を決める。置いたもの (バス、devs の番号、
/// host.devs の番号)
fn place(buses: &mut [Bus], host: &mut Host, h: usize) -> Vec<(u8, u8, usize)> {
    let mut placed = Vec::new();
    for (port, d, mut dev) in core::mem::take(&mut host.found) {
        let Some((b, bu)) = buses.iter_mut().enumerate().find(|(_, bu)| bu.hc == h && bu.hports.contains(&port)) else { continue };
        let Some(devnum) = bu.alloc_devnum() else { continue };
        dev.port = bu.hports.iter().position(|&q| q == port).map_or(0, |k| k as u8 + 1);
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
        host.devs[d].sys = Some((b as u8, k as u8));
        placed.push((b as u8, k as u8, d));
    }
    placed
}

/// ルートハブ (Linux の hcd.c の usb2_rh_dev_descriptor、usb3_rh_dev_descriptor と hs_rh_config_descriptor、
/// ss_rh_config_descriptor。BOS は xhci-hub.c の xhci_create_usb3x_bos_desc の USB 3.0 のもの)
fn root_hub(ss: bool, pci: usize, rh: RootHub) -> UsbDev {
    let (major, minor, _) = crate::ns::LINUX_VERSION;
    let (usb, proto, mps0, pid) = if ss { (3, 3, 9, 3) } else { (2, rh.tt as u8, 64, 2) };
    let dd = [18, 1, 0, usb, 9, 0, proto, mps0, 0x6b, 0x1d, pid, 0, minor as u8, major as u8, 3, 2, 1, 1];
    // 設定、口 (ハブ)、状態の変わったポートを知らせる割り込みの端点 (ポートの数の bitmap の大きさ。USB 3 は companion も)
    let mut cd = alloc::vec![9, 2, 0, 0, 1, 1, 0, 0xe0, 0, 9, 4, 0, 0, 1, 9, 0, 0, 0, 7, 5, 0x81, 3, if ss { 2 } else { 4 }, 0, 0x0c];
    if ss {
        cd.extend_from_slice(&[6, 0x30, 0, 0, 2, 0]);
    }
    cd[2] = cd.len() as u8;
    let bos = if ss { alloc::vec![5, 15, 15, 0, 1, 10, 16, 3, if rh.ltm { 2 } else { 0 }, 8, 0, 1, 0, 0, 0] } else { Vec::new() };
    UsbDev {
        port: 0,
        hub: Vec::new(),
        nports: 0,
        devnum: 1,
        speed: if ss { 4 } else { 3 },
        dd,
        cds: alloc::vec![cd],
        bos,
        manufacturer: Some(alloc::format!("{} {} {}", crate::ns::sysname(), crate::ns::release(), rh.driver)),
        product: Some(rh.product.into()),
        serial: Some(crate::pci::devs()[pci].name()),
        configuration: None,
        ifnames: Vec::new(),
        alts: Vec::new(),
        hids: Vec::new(),
        urbs: Box::leak(Box::new(AtomicU32::new(0))),
    }
}
