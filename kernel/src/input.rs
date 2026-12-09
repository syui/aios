// キーボードやマウス (virtio-input と、xhci.rs の USB の HID) を Linux の evdev と同じ形で見せる
//   /dev/input/eventN (char 13, 64 + N)。読むと struct input_event (24 バイト) が並ぶ
//   ioctl: EVIOCGVERSION, EVIOCGID, EVIOCGNAME, EVIOCGBIT, EVIOCGABS
// virtio の装置は 8 バイトのイベント (type, code, value) を eventq に書いてくる。割り込みで受けて、
// 時刻をつけて溜め、読む人と poll している人を起こす。USB の HID は xhci.rs が report を usbhid.rs で
// イベントにして report で渡す (Linux の input_event と input_sync)。USB の装置は外せる (remove: Linux の
// evdev_disconnect。開いている fd は ENODEV、poll は POLLHUP | POLLERR)。inputN の N は足した順の通し番号 (Linux の
// input_no)、eventN の N は空いているいちばん小さい番号 (Linux の input_get_new_minor)
use crate::cell::Bkl;
use crate::memlayout::{v2p, PGSIZE};
use crate::proc;
use crate::virtio::{self, Mmio, Queue, DESC_WRITE};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

const DEVICE_INPUT: u32 = 18;
/// eventq の大きさ (イベント 1 つが 8 バイト)
const QSIZE: usize = 64;
/// 読まれずに溜めておくイベントの数
const KEEP: usize = 4096;
// virtio-input の config の select
const CFG_ID_NAME: u8 = 0x01;
const CFG_ID_SERIAL: u8 = 0x02;
const CFG_ID_DEVIDS: u8 = 0x03;
const CFG_PROP_BITS: u8 = 0x10;
const CFG_EV_BITS: u8 = 0x11;
const CFG_ABS_INFO: u8 = 0x12;

/// /dev/input/eventN の数の上限 (Linux の EVDEV_MINORS)
const MAX: usize = 32;
/// 足せる装置の数 (外したものも数える。inputN の N: sysfs.rs は u8 で持つ)
const SLOTS: usize = 255;

/// どこから来るか
enum Src {
    Virtio { mmio: Mmio, q: Queue, bufs: *mut u8 },
    Usb(Caps),
}

/// virtio でない装置の能力 (Linux の input_dev の id と evbit、keybit などと absinfo)
pub struct Caps {
    /// bustype, vendor, product, version
    pub id: [u16; 4],
    /// 種類ごとのビット (EVIOCGBIT): 0 はどの種類があるか
    pub bits: [Vec<u8>; 0x20],
    /// 絶対の軸 (番号、min、max)
    pub abs: Vec<(u16, i32, i32)>,
}

pub struct Input {
    src: Src,
    pub name: String,
    events: VecDeque<[u8; 24]>,
    /// いま押されているキー (Linux の input_dev の key。USB の HID が変わったものだけを出すのに使う)
    pub keys: Vec<u8>,
    /// 絶対の軸のいまの値 (absinfo の value)
    pub absv: [i32; 64],
    /// /sys の inhibited: 1 ならイベントを捨てる (Linux の input_inhibit_device)
    inhibited: bool,
    /// /dev/input/eventN の N
    ev: usize,
    /// 外した (USB の装置を抜いた)
    gone: bool,
}

/// 読む人が眠る channel の印 (装置の表が大きくなって動いても変わらないところ)
static CHANS: [u8; SLOTS] = [0; SLOTS];

static DEVS: Bkl<Vec<Input>> = Bkl::new(Vec::new());

#[track_caller]
fn devs() -> &'static mut Vec<Input> {
    DEVS.get()
}

/// 足した装置の数 (外したものも。番号は 0 から count() - 1)
pub fn count() -> usize {
    devs().len()
}

/// 装置 n の /dev/input/eventN の N (外したものは None)
pub fn ev(n: usize) -> Option<usize> {
    devs().get(n).filter(|d| !d.gone).map(|d| d.ev)
}

/// 開いている装置 n (外したものは ENODEV)
fn live(n: usize) -> Result<&'static mut Input, i64> {
    devs().get_mut(n).filter(|d| !d.gone).ok_or(-19)
}

/// 読む人が眠る channel (と poll の印)
pub fn chan(n: usize) -> usize {
    CHANS.as_ptr() as usize + n
}

/// virtio-input の config の select / subsel の答え (大きさと中身)
fn config(mmio: &Mmio, select: u8, subsel: u8) -> Vec<u8> {
    mmio.config_w8(0, select);
    mmio.config_w8(1, subsel);
    let n = mmio.config8(2) as usize;
    (0..n.min(128)).map(|i| mmio.config8(8 + i)).collect()
}

fn post(q: &mut Queue, bufs: *mut u8, i: usize) {
    *q.desc(i) = virtio::Desc { addr: v2p(bufs as usize + i * 8) as u64, len: 8, flags: DESC_WRITE, next: 0 };
    q.push(i as u16);
}

/// 時刻をつけて溜める (読まれないものは古いものから捨てる)
fn queue(d: &mut Input, ns: u64, e: &[u8]) {
    if d.inhibited {
        return;
    }
    let mut ev = [0u8; 24];
    ev[0..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
    ev[8..16].copy_from_slice(&((ns % 1_000_000_000) / 1000).to_le_bytes());
    ev[16..24].copy_from_slice(e);
    if d.events.len() >= KEEP {
        d.events.pop_front();
    }
    d.events.push_back(ev);
}

/// /dev/input/eventN を置く (Linux の evdev_connect: devtmpfs のノードと、それを開くもの)
fn register(mut d: Input) -> Option<usize> {
    let n = devs().len();
    let ev = (0..MAX).find(|&m| !devs().iter().any(|o| !o.gone && o.ev == m))?;
    if n >= SLOTS {
        return None;
    }
    d.ev = ev;
    println!("input: /dev/input/event{} {}", ev, d.name);
    crate::fs::add_dev(&alloc::format!("input/event{}", ev), 0o666, false, 13, 64 + ev as u32);
    // Linux の register_chrdev: evdev の major 13、minor 64 から
    crate::file::register_chrdev(13, |mi, _| {
        let m = mi.checked_sub(64)? as usize;
        let n = devs().iter().position(|d| !d.gone && d.ev == m)?;
        Some(Ok(crate::file::Kind::Ops(alloc::rc::Rc::new(InputFile(n)))))
    });
    devs().push(d);
    Some(n)
}

/// 装置 n を外す (Linux の evdev_disconnect と input_unregister_device: ノードを消し、読んで待っている人を起こす。
/// 開いている fd はこのあと ENODEV)
pub fn remove(n: usize) {
    let Ok(d) = live(n) else { return };
    d.gone = true;
    d.events.clear();
    let ev = d.ev;
    crate::fs::remove_dev(&alloc::format!("input/event{}", ev), false, 13, 64 + ev as u32);
    proc::wakeup(chan(n));
    proc::poll_wake(chan(n));
}

/// virtio でない装置を足す (xhci.rs の HID の口と、ged.rs の ACPI の電源ボタン)。番号 (/dev/input/eventN の N)
pub fn add(name: String, caps: Caps) -> Option<usize> {
    register(Input { src: Src::Usb(caps), name, events: VecDeque::new(), keys: Vec::new(), absv: [0; 64], inhibited: false, ev: 0, gone: false })
}

/// 装置 n のいまのキーと軸 (usbhid.rs が変わったものを見るのに)
pub fn state(n: usize) -> Option<(&'static mut Vec<u8>, &'static mut [i32; 64])> {
    live(n).ok().map(|d| (&mut d.keys, &mut d.absv))
}

/// 1 つの report のイベント (種類、番号、値) を溜めて SYN_REPORT で閉じ、読む人を起こす (Linux の input_event と
/// input_sync: なにもなければ SYN_REPORT も出さない)
pub fn report(n: usize, evs: &[(u16, u16, i32)]) {
    let Ok(d) = live(n) else { return };
    if evs.is_empty() {
        return;
    }
    let ns = crate::timer::epoch_ns();
    for &(t, c, v) in evs.iter().chain([(0, 0, 0)].iter()) {
        let mut e = [0u8; 8];
        e[0..2].copy_from_slice(&t.to_le_bytes());
        e[2..4].copy_from_slice(&c.to_le_bytes());
        e[4..8].copy_from_slice(&v.to_le_bytes());
        queue(d, ns, &e);
    }
    proc::wakeup(chan(n));
    proc::poll_wake(chan(n));
}

/// 種類ごとのビットの番号の上限 (Linux の EV_MAX、KEY_MAX ...: EVIOCGBIT が写すのも /sys に出すのも、これを long に
/// そろえたもの)
pub fn max(ev: u8) -> Option<usize> {
    Some(match ev {
        0 => 0x1f,
        1 => 0x2ff,
        2 => 0x0f,
        3 => 0x3f,
        4 => 0x07,
        0x11 => 0x0f,
        0x12 => 0x07,
        0x15 => 0x7f,
        5 => 0x10,
        _ => return None,
    })
}

/// bustype, vendor, product, version
fn id(d: &Input) -> [u16; 4] {
    match &d.src {
        Src::Virtio { mmio, .. } => {
            let b = config(mmio, CFG_ID_DEVIDS, 0);
            core::array::from_fn(|i| b.get(i * 2..i * 2 + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]])))
        }
        Src::Usb(c) => c.id,
    }
}

/// 種類 ev のビット (Linux の input_dev の evbit、keybit ...)。virtio の装置は Linux の virtio_input_probe と同じく、
/// config に KEY、REL、ABS、MSC、SW、LED、SND のビットがあればその種類があり、EV_REP は config があるか。EV_SYN は
/// いつもあり、KEY_RESERVED は落とす (input_register_device)。上限より先は落とす
fn bits(d: &Input, ev: u8) -> Vec<u8> {
    let Some(max) = max(ev) else { return Vec::new() };
    let mut b = match &d.src {
        Src::Virtio { mmio, .. } if ev == 0 => {
            let mut b = alloc::vec![1u8, 0, 0, 0];
            for t in [1u8, 2, 3, 4, 5, 0x11, 0x12, 0x14] {
                if !config(mmio, CFG_EV_BITS, t).is_empty() {
                    b[t as usize / 8] |= 1 << (t % 8);
                }
            }
            b
        }
        Src::Virtio { .. } if ev == 0x15 => Vec::new(),
        Src::Virtio { mmio, .. } => config(mmio, CFG_EV_BITS, ev),
        Src::Usb(c) => c.bits[ev as usize].clone(),
    };
    b.truncate((max + 1).div_ceil(8));
    if let Some(l) = b.get_mut(max / 8) {
        *l &= ((2u16 << (max % 8)) - 1) as u8;
    }
    if ev == 1 && !b.is_empty() {
        b[0] &= !1;
    }
    b
}

/// /sys に見せる装置 (Linux の input_dev。USB の HID の uniq は sysfs.rs が HID の装置から)
pub struct Sys {
    pub name: String,
    /// CFG_ID_SERIAL (Linux の uniq。ないもの (ACPI の電源ボタン) は None: uevent に UNIQ を書かない)
    pub uniq: Option<String>,
    pub id: [u16; 4],
    /// INPUT_PROP_* (CFG_PROP_BITS)
    pub prop: Vec<u8>,
    /// 種類ごとのビット (0x20 こ: bits)
    pub bits: Vec<Vec<u8>>,
    pub inhibited: bool,
}

pub fn sys(n: usize) -> Option<Sys> {
    let d = live(n).ok()?;
    let (uniq, prop) = match &d.src {
        Src::Virtio { mmio, .. } => {
            let mut prop = config(mmio, CFG_PROP_BITS, 0);
            prop.truncate(4);
            (Some(String::from_utf8_lossy(&config(mmio, CFG_ID_SERIAL, 0)).trim_end_matches('\0').into()), prop)
        }
        // USB の HID (Linux の hid-input は、ふつうのキーボードやマウスには INPUT_PROP_* を立てない)
        Src::Usb(_) => (None, Vec::new()),
    };
    Some(Sys { name: d.name.clone(), uniq, id: id(d), prop, bits: (0..0x20).map(|t| bits(d, t)).collect(), inhibited: d.inhibited })
}

/// 装置 n が virtio の装置なら、その virtioN の N
pub fn virtio_index(n: usize) -> Option<usize> {
    match &devs().get(n)?.src {
        Src::Virtio { mmio, .. } => virtio::index_of(mmio.base),
        Src::Usb(_) => None,
    }
}

/// /sys の inhibited に書く (Linux の inhibited_store。イベントを捨てるだけで、押されているキーは放さない)
pub fn inhibit(n: usize, on: bool) {
    if let Some(d) = devs().get_mut(n) {
        d.inhibited = on;
    }
}

pub fn init() {
    let mut n = 0;
    while let Some((mmio, _)) = virtio::probe_nth(DEVICE_INPUT, 0, n) {
        n += 1;
        let Some(q) = Queue::new(&mmio, 0, QSIZE) else { continue };
        let Some(bufs) = crate::kalloc::alloc() else { break };
        debug_assert!(QSIZE * 8 <= PGSIZE);
        virtio::ready(&mmio);
        let name = String::from_utf8_lossy(&config(&mmio, CFG_ID_NAME, 0)).trim_end_matches(['\0', ' ']).into();
        let mut q = q;
        for i in 0..QSIZE {
            post(&mut q, bufs, i);
        }
        q.notify(&mmio);
        let irq = mmio.irq;
        if register(Input { src: Src::Virtio { mmio, q, bufs }, name, events: VecDeque::new(), keys: Vec::new(), absv: [0; 64], inhibited: false, ev: 0, gone: false })
            .is_none()
        {
            break;
        }
        crate::irq::request(irq, |id| {
            intr(id);
        });
    }
}

/// 割り込みの番号が input のものなら受けて true
pub fn intr(irq: u32) -> bool {
    let Some(n) = devs().iter().position(|d| matches!(&d.src, Src::Virtio { mmio, .. } if mmio.irq == irq)) else { return false };
    let d = &mut devs()[n];
    let ns = crate::timer::epoch_ns();
    let mut got = false;
    let mut evs = Vec::new();
    let Src::Virtio { mmio, q, bufs } = &mut d.src else { return false };
    mmio.ack();
    while let Some((id, _)) = q.pop_used() {
        let mut e = [0u8; 8];
        e.copy_from_slice(unsafe { core::slice::from_raw_parts(bufs.add(id as usize * 8), 8) });
        evs.push(e);
        post(q, *bufs, id as usize);
        got = true;
    }
    q.notify(mmio);
    for e in evs {
        queue(d, ns, &e);
    }
    if got {
        proc::wakeup(chan(n));
        proc::poll_wake(chan(n));
    }
    true
}

pub fn readable(n: usize) -> bool {
    devs().get(n).is_some_and(|d| !d.events.is_empty() || d.gone)
}

/// 溜まっているイベントを dst へ (24 バイトずつ)。なければ待つ (nonblock なら EAGAIN)
pub fn read(n: usize, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
    const EAGAIN: i64 = 11;
    if dst.len() < 24 {
        return Err(crate::why::inval());
    }
    loop {
        let d = live(n)?;
        if !d.events.is_empty() {
            let mut k = 0;
            while k + 24 <= dst.len() {
                let Some(ev) = d.events.pop_front() else { break };
                dst[k..k + 24].copy_from_slice(&ev);
                k += 24;
            }
            return Ok(k);
        }
        if nonblock {
            return Err(-EAGAIN);
        }
        proc::sleep(chan(n))?;
    }
}

/// evdev の ioctl
pub fn ioctl(n: usize, req: u64, arg: usize) -> Result<i64, i64> {
    const ENOTTY: i64 = 25;
    const EFAULT: i64 = 14;
    const EINVAL: i64 = 22;
    let d = live(n)?;
    let out = |b: &[u8]| proc::current().pt().copy_out(arg, b).ok_or(-EFAULT);
    let (dir, typ, nr, size) = ((req >> 30) & 3, (req >> 8) & 0xff, req & 0xff, ((req >> 16) & 0x3fff) as usize);
    if typ != b'E' as u64 || dir != 2 {
        return Err(-ENOTTY);
    }
    match nr {
        // EVIOCGVERSION
        0x01 => out(&0x010001u32.to_le_bytes()).map(|_| 0),
        // EVIOCGID: bustype, vendor, product, version (u16 4 つ)
        0x02 => out(&id(d).iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()).map(|_| 0),
        // EVIOCGNAME(len)
        0x06 => {
            let mut b = d.name.as_bytes().to_vec();
            b.push(0);
            b.truncate(size);
            out(&b).map(|_| b.len() as i64)
        }
        // EVIOCGBIT(ev, len): ev 0 はどの種類のイベントがあるか。種類ごとのビットの数 (Linux の EV_MAX、KEY_MAX ...) の
        // long の数のバイトと len の小さいほうを写す (Linux の handle_eviocgbit と bits_to_user)
        0x20..=0x3f => {
            let ev = (nr - 0x20) as u8;
            let max = max(ev).ok_or(-EINVAL)?;
            let mut bits = bits(d, ev);
            let len = max.div_ceil(64) * 8;
            bits.resize(len.min(size), 0);
            out(&bits).map(|_| bits.len() as i64)
        }
        // EVIOCGABS(axis): value, min, max, fuzz, flat, resolution
        0x40..=0x7f if size == 24 => {
            let axis = (nr - 0x40) as u16;
            let v: [u32; 6] = match &d.src {
                Src::Virtio { mmio, .. } => {
                    let a = config(mmio, CFG_ABS_INFO, axis as u8);
                    let u = |o: usize| a.get(o..o + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
                    [0, u(0), u(4), u(8), u(12), u(16)]
                }
                // 軸のない装置は EINVAL (Linux: absinfo がない)
                Src::Usb(c) if c.abs.is_empty() => return Err(-EINVAL),
                Src::Usb(c) => {
                    let (min, max) = c.abs.iter().find(|a| a.0 == axis).map_or((0, 0), |a| (a.1, a.2));
                    [d.absv[axis as usize] as u32, min as u32, max as u32, 0, 0, 0]
                }
            };
            let mut b = [0u8; 24];
            for (k, v) in v.iter().enumerate() {
                b[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            out(&b).map(|_| 0)
        }
        _ => Err(-ENOTTY),
    }
}

/// 開いたキーボードやマウス (/dev/input/eventN: file::Kind::Ops。Linux の evdev_fops)
pub struct InputFile(pub usize);

impl crate::file::FileOps for InputFile {
    fn describe(&self) -> String {
        alloc::format!("/dev/input/event{}", devs().get(self.0).map_or(0, |d| d.ev))
    }
    fn class(&self) -> usize {
        7
    }
    fn opened(&self) -> bool {
        true
    }
    fn stream(&self) -> bool {
        true
    }
    fn lockable(&self) -> bool {
        true
    }
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        read(self.0, dst, nonblock)
    }
    fn stat(&self) -> crate::file::Stat {
        crate::file::Stat::dev(crate::vfs::S_IFCHR | 0o666, 13 << 8 | (64 + devs().get(self.0).map_or(0, |d| d.ev) as u64))
    }
    fn mount(&self) -> (u64, bool) {
        crate::file::dev_mount(&self.describe())
    }
    fn readiness(&self) -> (bool, bool, bool) {
        (readable(self.0), false, false)
    }
    fn mask_readiness(&self) -> bool {
        true
    }
    /// Linux の evdev_poll: あれば OUT (書いてイベントを入れられる)、外したら HUP と ERR。溜まっていれば IN
    fn poll_mask(&self) -> Option<u32> {
        use crate::file::{POLLERR, POLLHUP, POLLIN, POLLOUT, POLLRDNORM, POLLWRNORM};
        let d = devs().get(self.0)?;
        let m = if d.gone { POLLHUP | POLLERR } else { POLLOUT | POLLWRNORM };
        Some(if d.events.is_empty() { m } else { m | POLLIN | POLLRDNORM })
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(alloc::vec![chan(self.0)])
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        Some(ioctl(self.0, req, arg))
    }
}
