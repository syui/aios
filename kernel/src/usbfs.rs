// usbfs (Linux の drivers/usb/core/devio.c): xhci.rs が数えた USB の装置ごとの /dev/bus/usb/BBB/DDD (文字デバイス
// 189:N。N は (バス - 1) * 128 + (装置 - 1)、devtmpfs と同じ 0600)。
// - 読むと装置の descriptor (18 バイト) と、設定の descriptor (wTotalLength まで) のならび (/sys の descriptors と同じ)。
//   位置は pread でも。lseek は SEEK_SET と SEEK_CUR だけ (Linux の usbdev_lseek)。書くと EINVAL
// - ioctl は書けるように開いたときだけ (読むだけなら EPERM): 装置を見るもの (CONNECTINFO、CONNINFO_EX、
//   GET_CAPABILITIES、GET_SPEED、GETDRIVER)、口をつかむ CLAIMINTERFACE と RELEASEINTERFACE (ドライバのない口だけ。
//   つかんだ口のドライバは /sys で usbfs になり、閉じたら放す) と DROP_PRIVILEGES (つかめる口をしぼる)。知らないものは
//   ENOTTY
// まだ (EOPNOTSUPP): 転送 (CONTROL、BULK、SUBMITURB、REAPURB、DISCARDURB)、SETINTERFACE、SETCONFIGURATION、RESET、
// RESETEP、CLEAR_HALT、ドライバを外す IOCTL (DISCONNECT) と DISCONNECT_CLAIM、CLAIM_PORT、stream、suspend のもの、
// DISCSIGNAL、mmap (ENODEV)。装置を外すと (xhci.rs の hotplug: remove) ノードを消し、開いている fd は ENODEV (読む、
// ioctl)、poll は POLLHUP と POLLERR (Linux の usbdev_remove)。256 からの minor (3 つ目のバスから) は /dev のノード (tmpfs の major << 8 | minor) に入らない
use crate::cell::Bkl;
use crate::file::{FileOps, Kind};
use crate::xhci::{Bus, UsbDev, buses};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::sync::atomic::{AtomicUsize, Ordering};

pub const MAJOR: u32 = 189;

const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const EFAULT: i64 = 14;
const EBUSY: i64 = 16;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const ENODATA: i64 = 61;
const EOPNOTSUPP: i64 = 95;
const EACCES: i64 = 13;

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

/// /dev/bus/usb のノードと、それを開くもの (xhci.rs が装置を数えおえたら)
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

/// 外した装置 (バス b の d 番目) のノードを消し、つかんでいた口を放す (Linux の usbdev_remove)
pub fn remove(b: u8, d: u8, bu: &Bus, u: &UsbDev) {
    crate::fs::remove_dev(&format!("bus/usb/{:03}/{:03}", bu.num, u.devnum), false, MAJOR, minor(bu, u));
    CLAIMS.get().retain(|c| (c.0, c.1) != (b, d));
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
/// まだできないもの: CONTROL、BULK、RESETEP、SETINTERFACE、SETCONFIGURATION、SUBMITURB、DISCARDURB、REAPURB、
/// REAPURBNDELAY、DISCSIGNAL、IOCTL、RESET、CLEAR_HALT、CLAIM_PORT、RELEASE_PORT、DISCONNECT_CLAIM、ALLOC_STREAMS、
/// FREE_STREAMS、FORBID_SUSPEND、ALLOW_SUSPEND、WAIT_FOR_RESUME
const NOT_YET: [u64; 21] = [
    ioc(3, 0, 24),
    ioc(3, 2, 24),
    ioc(2, 3, 4),
    ioc(2, 4, 8),
    ioc(2, 5, 4),
    ioc(2, 10, 56),
    ioc(0, 11, 0),
    ioc(1, 12, 8),
    ioc(1, 13, 8),
    ioc(2, 14, 16),
    ioc(3, 18, 16),
    ioc(0, 20, 0),
    ioc(2, 21, 4),
    ioc(2, 24, 4),
    ioc(2, 25, 4),
    ioc(2, 27, 264),
    ioc(2, 28, 8),
    ioc(2, 29, 8),
    ioc(0, 33, 0),
    ioc(0, 34, 0),
    ioc(0, 35, 0),
];

/// Linux の enum usb_device_speed (xHCI の速さの番号から: 1 full、2 low、3 high、4 super、5 super+)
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
    /// Linux の usbdev_poll: 終わった転送がなければ何もない。外した装置は HUP と ERR
    fn readiness(&self) -> (bool, bool, bool) {
        (false, false, false)
    }
    fn mask_readiness(&self) -> bool {
        true
    }
    fn poll_mask(&self) -> Option<u32> {
        Some(if dev(self.b, self.d).is_some() { 0 } else { crate::file::POLLHUP | crate::file::POLLERR })
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        Some(self.do_ioctl(req, arg))
    }
    /// 閉じたら、つかんだ口を放す (Linux の usbdev_release)
    fn release(&self) {
        CLAIMS.get().retain(|c| c.3 != self.id);
    }
}

impl UsbFile {
    /// Linux の usbdev_do_ioctl
    fn do_ioctl(&self, req: u64, arg: usize) -> Result<i64, i64> {
        if !self.write {
            return Err(-EPERM);
        }
        let (bu, u) = dev(self.b, self.d).ok_or(-ENODEV)?;
        match req {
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
