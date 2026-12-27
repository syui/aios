// usbfs (Linux の drivers/usb/core/devio.c): usb.rs が数えた USB の装置ごとの /dev/bus/usb/BBB/DDD (文字デバイス
// 189:N。N は (バス - 1) * 128 + (装置 - 1)、devtmpfs と同じ 0600)。
// - 読むと装置の descriptor (18 バイト) と、設定の descriptor (wTotalLength まで) のならび (/sys の descriptors と同じ)。
//   位置は pread でも。lseek は SEEK_SET と SEEK_CUR だけ (Linux の usbdev_lseek)。書くと EINVAL
// - ioctl は書けるように開いたときだけ (読むだけなら EPERM): 装置を見るもの (CONNECTINFO、CONNINFO_EX、
//   GET_CAPABILITIES、GET_SPEED、GETDRIVER)、口をつかむ CLAIMINTERFACE と RELEASEINTERFACE (ドライバのない口だけ。
//   つかんだ口のドライバは /sys で usbfs になり、閉じたら放す) と DROP_PRIVILEGES (つかめる口をしぼる)。知らないものは
//   ENOTTY
// - 転送 (libusb が装置と話すもの): CONTROL と BULK (割り込みの端点にも) は終わるまで待ち (timeout の ms で終わら
//   なければ、とりやめて ETIMEDOUT)、SUBMITURB (制御、bulk、割り込み) は出すだけで、REAPURB と REAPURBNDELAY が終わった
//   順に返す (poll は POLLOUT)。DISCARDURB でとりやめる (status は ENOENT)。口と端点あての要求は、その口をつかむ
//   (Linux の check_ctrlrecip と checkintf: ドライバのある口は EBUSY)。中身はページに写して usb.rs の submit へ (ルート
//   ハブには usb.rs の root_control がその場で答える)。閉じると出したままの転送をとりやめ、装置を外すと ESHUTDOWN で
//   終わる (外したあとも REAPURB で受けとれる)
// - 端点と口と設定: CLEAR_HALT (装置に CLEAR_FEATURE を送る) と RESETEP はコントローラの端点の data toggle をもどし、
//   SETINTERFACE (alternate 0) は SET_INTERFACE を送って口の端点をもどす。SETCONFIGURATION はどの口にもドライバが
//   ないときだけ、同じ設定なら SET_CONFIGURATION を送って端点をもどす (Linux の usb_reset_configuration)
// まだ (EOPNOTSUPP): isochronous の転送、終わりのシグナル (signr と DISCSIGNAL)、alternate 0 のほかの SETINTERFACE、
// ほかの設定への SETCONFIGURATION、RESET、ドライバを外す IOCTL (DISCONNECT) と DISCONNECT_CLAIM、CLAIM_PORT、stream、
// suspend のもの、mmap (ENODEV)。装置を外すと (usb.rs の hotplug: remove) ノードを消し、開いている fd は ENODEV (読む、ioctl)、
// poll は POLLHUP と POLLERR (Linux の usbdev_remove)。3 つ目のバスからは minor が 256 をこえる (vfs::encode_dev)
use crate::cell::Bkl;
use crate::file::{FileOps, Kind};
use crate::usb::{Bus, Urb, UsbDev, buses};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub const MAJOR: u32 = 189;

const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const ESRCH: i64 = 3;
const EINTR: i64 = 4;
const EAGAIN: i64 = 11;
const ENOMEM: i64 = 12;
const EFAULT: i64 = 14;
const EBUSY: i64 = 16;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const ENODATA: i64 = 61;
const EOPNOTSUPP: i64 = 95;
const EPIPE: i64 = 32;
const ETIMEDOUT: i64 = 110;
const EREMOTEIO: i64 = 121;
const EACCES: i64 = 13;

const PAGE: usize = crate::memlayout::PGSIZE;
/// 転送の長さの上 (Linux の USBFS_XFER_MAX)
const XFER_MAX: u32 = u32::MAX / 2 - 1_000_000;
/// 出したままの転送の中身は合わせてここまで (Linux の usbfs_memory_mb の既定: 16 MiB)
const MEMORY_MAX: usize = 16 << 20;

/// 装置の minor (Linux の usb_alloc_dev: (busnum - 1) * 128 + (devnum - 1))
pub fn minor(bu: &Bus, u: &UsbDev) -> u32 {
    (bu.num as u32 - 1) * 128 + u.devnum as u32 - 1
}

/// minor の装置 (buses の何番目と、そのバスの devs の何番目)
fn find(mi: u32) -> Option<(u8, u8)> {
    buses().iter().enumerate().find_map(|(b, bu)| bu.devs.iter().position(|u| u.as_ref().is_some_and(|u| minor(bu, u) == mi)).map(|d| (b as u8, d as u8)))
}

fn dev(b: u8, d: u8) -> Option<(&'static Bus, &'static UsbDev)> {
    let bu = buses().get(b as usize)?;
    Some((bu, bu.devs.get(d as usize)?.as_ref()?))
}

/// usbfs がつかんでいる口: (バス, 装置, 口の番号, つかんだ開いたもの)
static CLAIMS: Bkl<Vec<(u8, u8, u8, usize)>> = Bkl::new(Vec::new());
/// 開いたものの番号 (CLAIMS の持ち主)
static NEXT: AtomicUsize = AtomicUsize::new(1);

/// 口 (bInterfaceNumber) を usbfs がつかんでいるか (sysusb.rs の口のドライバ)
pub fn claimed(b: u8, d: u8, ifnum: u8) -> bool {
    CLAIMS.get().iter().any(|c| (c.0, c.1, c.2) == (b, d, ifnum))
}

/// /dev/bus/usb のノードと、それを開くもの (usb.rs が装置を数えおえたら)
pub fn init() {
    for bu in buses() {
        for u in bu.devs.iter().flatten() {
            add(bu, u);
        }
    }
    crate::file::register_chrdev(MAJOR, open);
}

/// 装置のノード (つないだとき: Linux の usbdev_add は devtmpfs)
pub fn add(bu: &Bus, u: &UsbDev) {
    crate::fs::add_dev(&format!("bus/usb/{:03}/{:03}", bu.num, u.devnum), 0o600, false, MAJOR, minor(bu, u));
}

/// 外した装置 (バス b の d 番目) のノードを消し、つかんでいた口を放す (Linux の usbdev_remove)。REAPURB と poll で
/// 待っているものを起こす
pub fn remove(b: u8, d: u8, bu: &Bus, u: &UsbDev) {
    crate::fs::remove_dev(&format!("bus/usb/{:03}/{:03}", bu.num, u.devnum), false, MAJOR, minor(bu, u));
    CLAIMS.get().retain(|c| (c.0, c.1) != (b, d));
    crate::proc::wakeup(xfer_chan());
    crate::proc::poll_wake(key(minor(bu, u)));
}

/// 出した転送 (Linux の struct async): 開いたもの (UsbFile の id)、装置の minor、ユーザーの urb (SUBMITURB のもの。
/// CONTROL と BULK は sync)、IN の中身を写すところ、長さ、運ぶページ、終わり (状態、運んだ長さ、終わった順)
struct Async {
    id: u64,
    owner: usize,
    mi: u32,
    sync: bool,
    userurb: usize,
    userbuf: usize,
    len: usize,
    /// 短く終わったら EREMOTEIO (URB_SHORT_NOT_OK)
    short_not_ok: bool,
    pages: Vec<*mut u8>,
    done: Option<(i32, usize, u64)>,
}

static ASYNCS: Bkl<Vec<Async>> = Bkl::new(Vec::new());
static NEXT_URB: AtomicU64 = AtomicU64::new(1);
/// 終わった順
static SEQ: AtomicU64 = AtomicU64::new(0);
/// 転送の終わりを待つ印 (CONTROL、BULK と REAPURB)
static XFER_CHAN: u8 = 0;
/// poll の印 (minor ごと)
static KEYS: [u8; 1024] = [0; 1024];

fn xfer_chan() -> usize {
    &XFER_CHAN as *const u8 as usize
}

fn key(mi: u32) -> usize {
    KEYS.as_ptr() as usize + mi as usize % KEYS.len()
}

fn free_pages(pages: &[*mut u8]) {
    for &p in pages {
        crate::kalloc::free(p);
    }
}

/// 転送が終わった (usb.rs から。Linux の usb_hcd_giveback_urb と async_completed: SHORT_NOT_OK なら短いものは
/// EREMOTEIO。poll と待っているものを起こす)
pub fn done(id: u64, status: i32, actual: usize) {
    let Some(a) = ASYNCS.get().iter_mut().find(|a| a.id == id) else { return };
    let status = if status == 0 && a.short_not_ok && actual < a.len { -(EREMOTEIO as i32) } else { status };
    a.done = Some((status, actual, SEQ.fetch_add(1, Ordering::Relaxed)));
    crate::proc::wakeup(xfer_chan());
    crate::proc::poll_wake(key(a.mi));
}

/// 設定の descriptor の中の descriptor をひとつずつ、そのときの口 (番号、alternate、class) とともに
fn walk(cd: &[u8]) -> impl Iterator<Item = ((u8, u8, u8), &[u8])> + '_ {
    let (mut o, mut at) = (0, (0, 0, 0));
    core::iter::from_fn(move || {
        if o + 2 > cd.len() || cd[o] < 2 || o + cd[o] as usize > cd.len() {
            return None;
        }
        let b = &cd[o..o + cd[o] as usize];
        o += b.len();
        if b[1] == 4 && b.len() >= 9 {
            at = (b[2], b[3], b[5]);
        }
        Some((at, b))
    })
}

/// Linux の usbdev_open: minor の装置がなければ ENODEV
fn open(mi: u32, flags: u32) -> Option<Result<Kind, i64>> {
    let Some((b, d)) = find(mi) else { return Some(Err(-ENODEV)) };
    let f = UsbFile { b, d, mi, write: flags & 3 != 0, id: NEXT.fetch_add(1, Ordering::Relaxed), claimed: Cell::new(0), allowed: Cell::new(None) };
    Some(Ok(Kind::Ops(Rc::new(f))))
}

/// 開いた /dev/bus/usb/BBB/DDD (Linux の usb_dev_state)
struct UsbFile {
    b: u8,
    d: u8,
    mi: u32,
    /// 書けるように開いた (FMODE_WRITE: ioctl ができる)
    write: bool,
    id: usize,
    /// つかんだ口 (ビット)
    claimed: Cell<u64>,
    /// DROP_PRIVILEGES のあとのつかめる口 (interface_allowed_mask)
    allowed: Cell<Option<u32>>,
}

impl UsbFile {
    fn descriptors(&self) -> Vec<u8> {
        let Some((_, u)) = dev(self.b, self.d) else { return Vec::new() };
        let mut v = u.dd.to_vec();
        for c in &u.cds {
            v.extend_from_slice(c);
        }
        v
    }

    /// Linux の claimintf (usb_driver_claim_interface: ドライバのある口は EBUSY)
    fn claim(&self, ifnum: u32) -> Result<i64, i64> {
        if ifnum >= 64 {
            return Err(-EINVAL);
        }
        if self.claimed.get() & 1 << ifnum != 0 {
            return Ok(0);
        }
        if let Some(m) = self.allowed.get()
            && (ifnum >= 32 || m & 1 << ifnum == 0)
        {
            return Err(-EACCES);
        }
        match crate::sysusb::iface_driver(self.b, self.d, ifnum) {
            None => Err(-ENOENT),
            Some(Some(_)) => Err(-EBUSY),
            Some(None) => {
                CLAIMS.get().push((self.b, self.d, ifnum as u8, self.id));
                self.claimed.set(self.claimed.get() | 1 << ifnum);
                Ok(0)
            }
        }
    }

    /// 端点のある口 (Linux の findintfep: どの alternate のものでも)
    fn findintfep(&self, ep: u32) -> Result<u32, i64> {
        if ep & !0x8f != 0 {
            return Err(-EINVAL);
        }
        let (_, u) = dev(self.b, self.d).ok_or(-ENODEV)?;
        let cd = u.cds.first().ok_or(-ESRCH)?;
        walk(cd).find(|(_, b)| b[1] == 5 && b.len() >= 7 && b[2] as u32 == ep).map(|(at, _)| at.0 as u32).ok_or(-ENOENT)
    }

    /// 使っている alternate (0) の端点 (Linux の ep_to_host_endpoint): bmAttributes、wMaxPacketSize、bInterval
    fn ep_desc(&self, ep: u8) -> Option<(u8, u16, u8)> {
        let (_, u) = dev(self.b, self.d)?;
        walk(u.cds.first()?).find(|(at, b)| at.1 == 0 && b[1] == 5 && b.len() >= 7 && b[2] == ep).map(|(_, b)| (b[3], u16::from_le_bytes([b[4], b[5]]), b[6]))
    }

    /// 制御転送の宛先 (Linux の check_ctrlrecip: ベンダーの要求とプリンタの GET_DEVICE_ID はいつでも。口と端点あては、
    /// その口をつかむ: checkintf)
    fn ctrlrecip(&self, rt: u8, req: u8, index: u16) -> Result<(), i64> {
        if rt & 0x60 == 0x40 {
            return Ok(());
        }
        if rt == 0xa1
            && req == 0
            && let Some((_, u)) = dev(self.b, self.d)
            && let Some(cd) = u.cds.first()
            && walk(cd).any(|(at, b)| b[1] == 4 && at == ((index >> 8) as u8, index as u8, 7))
        {
            return Ok(());
        }
        let index = (index & 0xff) as u32;
        match rt & 0x1f {
            2 if index & !0x80 == 0 => Ok(()),
            2 => {
                let i = self.findintfep(index).or_else(|_| self.findintfep(index ^ 0x80))?;
                self.claim(i).map(|_| ())
            }
            1 => self.claim(index).map(|_| ()),
            _ => Ok(()),
        }
    }

    /// 転送を出す (中身のページを用意し、OUT ならユーザーの out から写す。ルートハブにはその場で答える: Linux の
    /// rh_urb_enqueue)。async の番号
    fn start(&self, mut u: Urb, userurb: usize, userbuf: usize, out: Option<usize>, short_not_ok: bool) -> Result<u64, i64> {
        let (_, ud) = dev(self.b, self.d).ok_or(-ENODEV)?;
        let root = ud.port == 0;
        let used: usize = ASYNCS.get().iter().map(|a| a.len).sum();
        if used + u.len > MEMORY_MAX {
            return Err(-ENOMEM);
        }
        let mut pages = Vec::new();
        for k in 0..u.len.div_ceil(PAGE) {
            let Some(p) = crate::kalloc::alloc() else {
                free_pages(&pages);
                return Err(-ENOMEM);
            };
            pages.push(p);
            let n = (u.len - k * PAGE).min(PAGE);
            if let Some(src) = out
                && copy_in(src + k * PAGE, unsafe { core::slice::from_raw_parts_mut(p, n) }).is_err()
            {
                free_pages(&pages);
                return Err(-EFAULT);
            }
        }
        u.id = NEXT_URB.fetch_add(1, Ordering::Relaxed);
        let (id, owner, mi, len) = (u.id, self.id, self.mi, u.len);
        ASYNCS.get().push(Async { id, owner, mi, sync: userurb == 0, userurb, userbuf, len, short_not_ok, pages: pages.clone(), done: None });
        if root {
            let setup = u.setup.unwrap_or_default();
            let buf: &mut [u8] = match pages.first() {
                Some(&p) => unsafe { core::slice::from_raw_parts_mut(p, PAGE) },
                None => &mut [],
            };
            match crate::usb::root_control(self.b, setup, buf) {
                Ok(n) => done(u.id, 0, n),
                Err(e) => done(u.id, e as i32, 0),
            }
        } else if let Err(e) = crate::usb::submit(self.b, self.d, &u, &crate::usb::segs(&pages, len)) {
            ASYNCS.get().retain(|a| a.id != u.id);
            free_pages(&pages);
            return Err(e);
        }
        Ok(u.id)
    }

    /// 出した転送の終わりを待つ (Linux の usbfs_start_wait_urb: tmo ms で終わらなければ、とりやめて ETIMEDOUT。0 は
    /// いつまでも。SIGKILL でだけ起きる)。状態、運んだ長さとページ
    fn wait(&self, id: u64, tmo: u32) -> Result<(i32, usize, Vec<*mut u8>), i64> {
        let deadline = if tmo == 0 { 0 } else { crate::timer::ticks() + (tmo as u64 * crate::timer::HZ).div_ceil(1000).max(1) };
        loop {
            crate::usb::kick();
            if let Some(k) = ASYNCS.get().iter().position(|a| a.id == id && a.done.is_some()) {
                let a = ASYNCS.get().remove(k);
                let (st, n, _) = a.done.unwrap_or_default();
                return Ok((st, n, a.pages));
            }
            let late = deadline != 0 && crate::timer::ticks() >= deadline;
            if late || crate::proc::sleep_killable_until(xfer_chan(), deadline).is_err() {
                crate::usb::cancel(id);
                if let Some(k) = ASYNCS.get().iter().position(|a| a.id == id) {
                    free_pages(&ASYNCS.get().remove(k).pages);
                }
                return Err(if late { -ETIMEDOUT } else { -EINTR });
            }
        }
    }

    /// sync の転送 (CONTROL と BULK): 終わったら、IN の中身を data へ。運んだ長さ
    fn sync(&self, u: Urb, input: bool, data: usize, tmo: u32) -> Result<i64, i64> {
        let len = u.len;
        let id = self.start(u, 0, 0, (!input && len > 0).then_some(data), false)?;
        let (st, n, pages) = self.wait(id, tmo)?;
        let r = if st < 0 {
            Err(st as i64)
        } else if input && n > 0 {
            copy_pages_out(data, &pages, n).map(|_| n as i64)
        } else {
            Ok(n as i64)
        };
        free_pages(&pages);
        r
    }

    /// データのない制御転送 (Linux の usb_control_msg: 5 秒まで)
    fn request(&self, setup: [u8; 8]) -> Result<(), i64> {
        self.sync(Urb { id: 0, done, ep: 0, desc: (0, 64, 0), setup: Some(setup), len: 0, zero: false, stream: (0, 0) }, false, 0, 5000).map(|_| ())
    }

    /// 終わった転送をひとつ (終わった順に) 返す (Linux の proc_reapurb と processcompl: IN の中身を写し、urb の status、
    /// actual_length、error_count を書いて、urb の番地を arg へ)。なければ待つ (nodelay なら EAGAIN)。外した装置は ENODEV
    fn reap(&self, arg: usize, nodelay: bool) -> Result<i64, i64> {
        loop {
            crate::usb::kick();
            let mine = ASYNCS.get().iter().enumerate().filter(|(_, a)| a.owner == self.id && !a.sync);
            if let Some(k) = mine.filter_map(|(k, a)| Some((a.done?.2, k))).min().map(|(_, k)| k) {
                let a = ASYNCS.get().remove(k);
                let (st, n, _) = a.done.unwrap_or_default();
                let r = (|| {
                    if a.userbuf != 0 && n > 0 {
                        copy_pages_out(a.userbuf, &a.pages, n)?;
                    }
                    copy_out(a.userurb + 4, &st.to_le_bytes())?;
                    copy_out(a.userurb + 28, &(n as i32).to_le_bytes())?;
                    copy_out(a.userurb + 40, &0i32.to_le_bytes())?;
                    copy_out(arg, &(a.userurb as u64).to_le_bytes())
                })();
                free_pages(&a.pages);
                return r;
            }
            if dev(self.b, self.d).is_none() {
                return Err(-ENODEV);
            }
            if nodelay {
                return Err(-EAGAIN);
            }
            crate::proc::sleep(xfer_chan())?;
        }
    }

    /// Linux の proc_do_submiturb (制御、bulk、割り込み。isochronous はまだ)
    fn submiturb(&self, arg: usize) -> Result<i64, i64> {
        let mut b = [0u8; 56];
        copy_in(arg, &mut b)?;
        let (kind, mut ep) = (b[0], b[1]);
        let flags = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
        let buffer = u64::from_le_bytes(b[16..24].try_into().unwrap_or_default()) as usize;
        let buflen = u32::from_le_bytes([b[24], b[25], b[26], b[27]]);
        // ISO_ASAP、SHORT_NOT_OK、BULK_CONTINUATION、NO_FSBR、ZERO_PACKET、NO_INTERRUPT
        if flags & !0xe7 != 0 || buflen >= XFER_MAX || buflen > 0 && buffer == 0 {
            return Err(-EINVAL);
        }
        let mut len = buflen as usize;
        if !(kind == URB_CONTROL && ep & 0x7f == 0) {
            let i = self.findintfep(ep as u32)?;
            self.claim(i)?;
        }
        let desc = if ep & 0x7f == 0 { (0, 64, 0) } else { self.ep_desc(ep).ok_or(-ENOENT)? };
        let xtype = desc.0 & 3;
        let mut input = ep & 0x80 != 0;
        let (mut setup, mut data) = (None, buffer);
        match kind {
            URB_CONTROL => {
                if xtype != 0 || len < 8 {
                    return Err(-EINVAL);
                }
                let mut s = [0u8; 8];
                copy_in(buffer, &mut s)?;
                let wl = u16::from_le_bytes([s[6], s[7]]) as usize;
                if len < wl + 8 {
                    return Err(-EINVAL);
                }
                self.ctrlrecip(s[0], s[1], u16::from_le_bytes([s[4], s[5]]))?;
                (len, data) = (wl, buffer + 8);
                input = s[0] & 0x80 != 0 && wl > 0;
                ep = if input { ep | 0x80 } else { ep & !0x80 };
                setup = Some(s);
            }
            // 割り込みの端点への bulk は 1 回の割り込みの転送
            URB_BULK if xtype >= 2 => {}
            URB_INTERRUPT if xtype == 3 => {}
            URB_ISO if xtype == 1 => return Err(-EOPNOTSUPP),
            _ => return Err(-EINVAL),
        }
        let u = Urb { id: 0, done, ep, desc, setup, len, zero: !input && setup.is_none() && flags & 0x40 != 0, stream: (0, 0) };
        self.start(u, arg, if input && len > 0 { data } else { 0 }, (!input && len > 0).then_some(data), input && flags & 1 != 0)?;
        Ok(0)
    }

    /// Linux の releaseintf (つかんでいなければ EINVAL)
    fn release_intf(&self, ifnum: u32) -> Result<i64, i64> {
        if ifnum >= 64 {
            return Err(-EINVAL);
        }
        crate::sysusb::iface_driver(self.b, self.d, ifnum).ok_or(-ENOENT)?;
        if self.claimed.get() & 1 << ifnum == 0 {
            return Err(-EINVAL);
        }
        self.claimed.set(self.claimed.get() & !(1 << ifnum));
        CLAIMS.get().retain(|c| !(c.3 == self.id && c.2 == ifnum as u8));
        Ok(0)
    }
}

fn copy_in(arg: usize, b: &mut [u8]) -> Result<(), i64> {
    crate::proc::current().pt().copy_in(b, arg).ok_or(-EFAULT)
}

fn copy_out(arg: usize, b: &[u8]) -> Result<i64, i64> {
    crate::proc::current().pt().copy_out(arg, b).ok_or(-EFAULT).map(|_| 0)
}

/// ページにある n バイトをユーザーの dst へ
fn copy_pages_out(dst: usize, pages: &[*mut u8], n: usize) -> Result<i64, i64> {
    for (k, &p) in pages.iter().enumerate().take(n.div_ceil(PAGE)) {
        let m = (n - k * PAGE).min(PAGE);
        copy_out(dst + k * PAGE, unsafe { core::slice::from_raw_parts(p, m) })?;
    }
    Ok(0)
}

fn get_u32(arg: usize) -> Result<u32, i64> {
    let mut b = [0u8; 4];
    copy_in(arg, &mut b)?;
    Ok(u32::from_le_bytes(b))
}

/// ioctl の番号 (Linux の _IOC: 向き << 30 | 大きさ << 16 | 'U' << 8 | 番号)
const fn ioc(dir: u64, nr: u64, size: u64) -> u64 {
    dir << 30 | size << 16 | 0x55 << 8 | nr
}
const GETDRIVER: u64 = ioc(1, 8, 260);
const CONNECTINFO: u64 = ioc(1, 17, 8);
const CLAIMINTERFACE: u64 = ioc(2, 15, 4);
const RELEASEINTERFACE: u64 = ioc(2, 16, 4);
const GET_CAPABILITIES: u64 = ioc(2, 26, 4);
const DROP_PRIVILEGES: u64 = ioc(1, 30, 4);
const GET_SPEED: u64 = ioc(0, 31, 0);
/// CONNINFO_EX(大きさ)
const CONNINFO_EX: u64 = ioc(2, 32, 0);
/// struct usbdevfs_ctrltransfer と usbdevfs_bulktransfer (24 バイト)
const CONTROL: u64 = ioc(3, 0, 24);
const BULK: u64 = ioc(3, 2, 24);
/// struct usbdevfs_urb (56 バイト)
const SUBMITURB: u64 = ioc(2, 10, 56);
const DISCARDURB: u64 = ioc(0, 11, 0);
const REAPURB: u64 = ioc(1, 12, 8);
const REAPURBNDELAY: u64 = ioc(1, 13, 8);
const RESETEP: u64 = ioc(2, 3, 4);
/// struct usbdevfs_setinterface { u32 interface, altsetting; }
const SETINTERFACE: u64 = ioc(2, 4, 8);
const SETCONFIGURATION: u64 = ioc(2, 5, 4);
const CLEAR_HALT: u64 = ioc(2, 21, 4);
/// usbdevfs_urb の type
const URB_ISO: u8 = 0;
const URB_INTERRUPT: u8 = 1;
const URB_CONTROL: u8 = 2;
const URB_BULK: u8 = 3;
/// まだできないもの: DISCSIGNAL、IOCTL、RESET、CLAIM_PORT、RELEASE_PORT、DISCONNECT_CLAIM、ALLOC_STREAMS、FREE_STREAMS、
/// FORBID_SUSPEND、ALLOW_SUSPEND、WAIT_FOR_RESUME
const NOT_YET: [u64; 11] = [
    ioc(2, 14, 16),
    ioc(3, 18, 16),
    ioc(0, 20, 0),
    ioc(2, 24, 4),
    ioc(2, 25, 4),
    ioc(2, 27, 264),
    ioc(2, 28, 8),
    ioc(2, 29, 8),
    ioc(0, 33, 0),
    ioc(0, 34, 0),
    ioc(0, 35, 0),
];

/// Linux の enum usb_device_speed (usb.rs の速さの番号から: 1 full、2 low、3 high、4 super、5 super+)
fn speed(u: &UsbDev) -> u32 {
    match u.speed {
        1 => 2,
        2 => 1,
        3 => 3,
        4 => 5,
        5 => 6,
        _ => 0,
    }
}

impl FileOps for UsbFile {
    fn describe(&self) -> String {
        dev(self.b, self.d).map_or(String::new(), |(bu, u)| format!("/dev/bus/usb/{:03}/{:03}", bu.num, u.devnum))
    }
    fn class(&self) -> usize {
        7
    }
    fn opened(&self) -> bool {
        true
    }
    fn stat(&self) -> crate::file::Stat {
        crate::file::Stat::dev(crate::vfs::S_IFCHR | 0o600, crate::vfs::encode_dev((MAJOR, self.mi)))
    }
    fn mount(&self) -> (u64, bool) {
        crate::file::dev_mount(&self.describe())
    }
    fn seekable(&self) -> bool {
        true
    }
    /// Linux の usbdev_read: descriptor のならびの pos から
    fn read_at(&self, pos: usize, dst: &mut [u8]) -> Result<usize, i64> {
        dev(self.b, self.d).ok_or(-ENODEV)?;
        let v = self.descriptors();
        let n = v.len().saturating_sub(pos).min(dst.len());
        dst[..n].copy_from_slice(&v[pos.min(v.len())..pos.min(v.len()) + n]);
        Ok(n)
    }
    fn write_at(&self, _pos: usize, _src: &[u8]) -> Result<usize, i64> {
        Err(-EINVAL)
    }
    /// Linux の usbdev_poll: 終わった転送 (SUBMITURB) があれば OUT。外した装置は HUP と ERR
    fn readiness(&self) -> (bool, bool, bool) {
        (false, false, false)
    }
    fn mask_readiness(&self) -> bool {
        true
    }
    fn poll_mask(&self) -> Option<u32> {
        use crate::file::{POLLERR, POLLHUP, POLLOUT, POLLWRNORM};
        let done = ASYNCS.get().iter().any(|a| a.owner == self.id && !a.sync && a.done.is_some());
        Some(if done { POLLOUT | POLLWRNORM } else { 0 } | if dev(self.b, self.d).is_some() { 0 } else { POLLHUP | POLLERR })
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(alloc::vec![key(self.mi)])
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        Some(self.do_ioctl(req, arg))
    }
    /// 閉じたら、つかんだ口を放し、出したままの転送をとりやめる (Linux の usbdev_release と destroy_all_async)
    fn release(&self) {
        CLAIMS.get().retain(|c| c.3 != self.id);
        let ids: Vec<u64> = ASYNCS.get().iter().filter(|a| a.owner == self.id && a.done.is_none()).map(|a| a.id).collect();
        for id in ids {
            crate::usb::cancel(id);
        }
        while let Some(k) = ASYNCS.get().iter().position(|a| a.owner == self.id) {
            free_pages(&ASYNCS.get().remove(k).pages);
        }
    }
}

impl UsbFile {
    /// Linux の usbdev_do_ioctl
    fn do_ioctl(&self, req: u64, arg: usize) -> Result<i64, i64> {
        if !self.write {
            return Err(-EPERM);
        }
        // 終わった転送は外したあとも受けとれる (USBDEVFS_CAP_REAP_AFTER_DISCONNECT)
        if req == REAPURB || req == REAPURBNDELAY {
            return self.reap(arg, req == REAPURBNDELAY);
        }
        let (bu, u) = dev(self.b, self.d).ok_or(-ENODEV)?;
        match req {
            // Linux の proc_control: struct usbdevfs_ctrltransfer { u8 bRequestType, bRequest; u16 wValue, wIndex,
            // wLength; u32 timeout; void *data; }。読んだ (書いた) 長さ
            CONTROL => {
                let mut c = [0u8; 24];
                copy_in(arg, &mut c)?;
                let setup: [u8; 8] = c[..8].try_into().unwrap_or_default();
                let (index, len) = (u16::from_le_bytes([c[4], c[5]]), u16::from_le_bytes([c[6], c[7]]) as usize);
                let tmo = u32::from_le_bytes([c[8], c[9], c[10], c[11]]);
                let data = u64::from_le_bytes(c[16..24].try_into().unwrap_or_default()) as usize;
                self.ctrlrecip(c[0], c[1], index)?;
                if len > PAGE {
                    return Err(-EINVAL);
                }
                let input = c[0] & 0x80 != 0 && len > 0;
                self.sync(Urb { id: 0, done, ep: 0, desc: (0, 64, 0), setup: Some(setup), len, zero: false, stream: (0, 0) }, input, data, tmo)
            }
            // Linux の proc_bulk: struct usbdevfs_bulktransfer { u32 ep, len, timeout; void *data; } (割り込みの端点にも)
            BULK => {
                let mut c = [0u8; 24];
                copy_in(arg, &mut c)?;
                let w = |k: usize| u32::from_le_bytes([c[k], c[k + 1], c[k + 2], c[k + 3]]);
                let (ep, len, tmo) = (w(0), w(4), w(8));
                let data = u64::from_le_bytes(c[16..24].try_into().unwrap_or_default()) as usize;
                let i = self.findintfep(ep)?;
                self.claim(i)?;
                if len >= i32::MAX as u32 - 256 {
                    return Err(-EINVAL);
                }
                let desc = self.ep_desc(ep as u8).filter(|d| d.1 & 0x7ff != 0).ok_or(-EINVAL)?;
                let input = ep & 0x80 != 0;
                self.sync(Urb { id: 0, done, ep: ep as u8, desc, setup: None, len: len as usize, zero: false, stream: (0, 0) }, input, data, tmo)
            }
            SUBMITURB => self.submiturb(arg),
            // Linux の proc_clearhalt: 装置に CLEAR_FEATURE (ENDPOINT_HALT) を送り (usb_clear_halt)、コントローラの端点ももどす
            CLEAR_HALT => {
                let ep = get_u32(arg)?;
                self.claim(self.findintfep(ep)?)?;
                self.request([0x02, 1, 0, 0, ep as u8, 0, 0, 0])?;
                crate::usb::reset_ep(self.b, self.d, ep as u8);
                Ok(0)
            }
            // Linux の proc_resetep (usb_reset_endpoint: data toggle をもどす)
            RESETEP => {
                let ep = get_u32(arg)?;
                self.claim(self.findintfep(ep)?)?;
                crate::usb::reset_ep(self.b, self.d, ep as u8);
                Ok(0)
            }
            // Linux の proc_setintf と usb_set_interface: SET_INTERFACE を送り (alternate が 1 つの口は STALL してもよい)、
            // 口の端点をもどす。alternate 0 のほかはまだ
            SETINTERFACE => {
                let mut c = [0u8; 8];
                copy_in(arg, &mut c)?;
                let (ifnum, alt) = (u32::from_le_bytes([c[0], c[1], c[2], c[3]]), u32::from_le_bytes([c[4], c[5], c[6], c[7]]));
                self.claim(ifnum)?;
                let cd = u.cds.first().ok_or(-EINVAL)?;
                let alts: Vec<u32> = walk(cd).filter(|(at, b)| b[1] == 4 && at.0 as u32 == ifnum).map(|(at, _)| at.1 as u32).collect();
                if !alts.contains(&alt) {
                    return Err(-EINVAL);
                }
                if alt != 0 {
                    return Err(-EOPNOTSUPP);
                }
                // 答えを待つあいだに抜かれると cd はなくなるので、先に
                let eps: Vec<u8> = walk(cd).filter(|(at, b)| at.0 as u32 == ifnum && b[1] == 5 && b.len() >= 7).map(|(_, b)| b[2]).collect();
                match self.request([0x01, 11, 0, 0, ifnum as u8, 0, 0, 0]) {
                    Err(e) if e != -EPIPE || alts.len() > 1 => return Err(e),
                    _ => {}
                }
                crate::usb::close_eps(self.b, self.d, &eps);
                Ok(0)
            }
            // Linux の proc_setconfig: どの口にもドライバがない (usbfs もつかんでいない) ときだけ。同じ設定なら
            // usb_reset_configuration (SET_CONFIGURATION を送り、端点をもどす)。ほかの設定と、設定を外す 0 と -1 はまだ
            SETCONFIGURATION => {
                let c = get_u32(arg)? as i32;
                let cd = u.cds.first().ok_or(-EINVAL)?;
                if walk(cd).any(|(at, b)| b[1] == 4 && matches!(crate::sysusb::iface_driver(self.b, self.d, at.0 as u32), Some(Some(_)))) {
                    return Err(-EBUSY);
                }
                if cd.len() > 5 && c == cd[5] as i32 {
                    let eps: Vec<u8> = walk(cd).filter(|(_, b)| b[1] == 5 && b.len() >= 7).map(|(_, b)| b[2]).collect();
                    self.request([0x00, 9, c as u8, 0, 0, 0, 0, 0])?;
                    crate::usb::close_eps(self.b, self.d, &eps);
                    return Ok(0);
                }
                if c != 0 && c != -1 && !u.cds.iter().any(|x| x.len() > 5 && x[5] as i32 == c) {
                    return Err(-EINVAL);
                }
                Err(-EOPNOTSUPP)
            }
            // Linux の proc_unlinkurb: arg は SUBMITURB の urb。まだ終わっていなければとりやめる (status は ENOENT)
            DISCARDURB => {
                let id = ASYNCS.get().iter().find(|a| a.owner == self.id && !a.sync && a.userurb == arg && a.done.is_none()).map(|a| a.id);
                crate::usb::cancel(id.ok_or(-EINVAL)?);
                Ok(0)
            }
            // Linux の proc_getdriver: struct usbdevfs_getdriver { unsigned int interface; char driver[256]; }
            GETDRIVER => {
                let mut gd = [0u8; 260];
                copy_in(arg, &mut gd)?;
                let ifnum = u32::from_le_bytes([gd[0], gd[1], gd[2], gd[3]]);
                let name = crate::sysusb::iface_driver(self.b, self.d, ifnum).flatten().ok_or(-ENODATA)?;
                gd[4..4 + name.len()].copy_from_slice(name.as_bytes());
                gd[4 + name.len()] = 0;
                copy_out(arg, &gd)
            }
            // struct usbdevfs_connectinfo { unsigned int devnum; unsigned char slow; }
            CONNECTINFO => {
                let mut ci = [0u8; 8];
                ci[..4].copy_from_slice(&(u.devnum as u32).to_le_bytes());
                ci[4] = (speed(u) == 1) as u8;
                copy_out(arg, &ci)
            }
            CLAIMINTERFACE => self.claim(get_u32(arg)?),
            RELEASEINTERFACE => self.release_intf(get_u32(arg)?),
            // Linux の proc_get_capabilities: ZERO_PACKET、NO_PACKET_SIZE_LIM、REAP_AFTER_DISCONNECT、MMAP、
            // DROP_PRIVILEGES、CONNINFO_EX と、xHCI は短い転送で止まらず (no_stop_on_short) scatter-gather があるので
            // BULK_SCATTER_GATHER (CONFIG_PM がないので SUSPEND はない)
            GET_CAPABILITIES => copy_out(arg, &0xfdu32.to_le_bytes()),
            DROP_PRIVILEGES => {
                let m = get_u32(arg)?;
                self.allowed.set(Some(self.allowed.get().unwrap_or(u32::MAX) & m));
                Ok(0)
            }
            GET_SPEED => Ok(speed(u) as i64),
            // struct usbdevfs_conninfo_ex { u32 size, busnum, devnum, speed; u8 num_ports; u8 ports[7]; }
            r if r & !(0x3fff << 16) == CONNINFO_EX => {
                let size = ((r >> 16) & 0x3fff) as usize;
                if size < 4 {
                    return Err(-EINVAL);
                }
                let mut ci = [0u8; 24];
                for (k, v) in [24, bu.num as u32, u.devnum as u32, speed(u)].into_iter().enumerate() {
                    ci[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
                }
                // ルートハブからのポートの道 (7 段まで)
                let ports = u.ports();
                ci[16] = ports.len() as u8;
                for (k, q) in ports.iter().take(7).enumerate() {
                    ci[17 + k] = *q;
                }
                copy_out(arg, &ci[..size.min(24)])
            }
            r if NOT_YET.contains(&r) => Err(-EOPNOTSUPP),
            _ => Err(-ENOTTY),
        }
    }
}
