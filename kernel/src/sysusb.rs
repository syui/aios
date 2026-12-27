// /sys の USB (Linux の drivers/usb/core/sysfs.c、endpoint.c、port.c と driver.c の usb_bus_type): usb.rs が数えた
// 装置 (buses) を sysfs.rs の木に見せる。sysfs.rs は Node::Usb で入口と親だけをつなぎ、中はここが決める
//
//   /sys/bus/usb/{devices/NAME,drivers/{hub,usb,usbfs,usbhid},drivers_autoprobe,drivers_probe,uevent}
//   .../PCI の装置/usbN                 ルートハブ (コントローラごとに USB 2 と USB 3 のバス。descriptor は Linux の hcd.c と
//                                       同じもの、メーカーの名前は「sysname release コントローラのドライバの名前」)
//   .../usbN/N-0:1.0                    ルートハブの口 (hub のドライバ) と、ポートの usbN-portM (state、peer、device など)
//   .../usbN/N-P                        ルートハブのポート P の装置 (descriptor、文字列、speed など。ドライバは usb)
//   .../N-P/N-P.Q                       ハブ N-P のポート Q の装置 (その下は N-P.Q.R)。ハブの口 N-P:1.0 の下はポートの
//                                       N-P-portQ (state、device など。peer はルートハブだけ)
//   .../N-P/N-P:C.I                     装置の口 (usbhid がつかんだ HID の口なら usbhid、usbstor.rs なら usb-storage。
//                                       その下の SCSI のホスト hostN は sysscsi.rs)
//   ep_XX                               装置 (ep_00) と口の端点 (bInterval は Linux の usb_parse_endpoint と同じになおす)
//   .../N-P:C.I/BBBB:VVVV:PPPP.NNNN     HID の装置 (Linux の drivers/hid/hid-core.c。ドライバは hid-generic): country、
//                                       report_descriptor、id/ と、その入力の装置の input/inputN (sysfs.rs の Node::Inp)
//   /sys/bus/hid/{devices/NAME,drivers/hid-generic,drivers_autoprobe,drivers_probe,uevent}
//   /sys/dev/char/189:N                 装置へのリンク (usbfs.rs の /dev/bus/usb/BBB/DDD の番号。口を usbfs がつかめば、
//                                       その口のドライバは usbfs)
// CONFIG_PM のない Linux と同じく power/ はない。まだ: HID の group (いつも generic の 0001: Linux の hid_scan_report の
// multitouch など)、書いて変えるもの (authorized、remove、bConfigurationValue、ポートの disable など: EOPNOTSUPP)、
// ドライバの bind と unbind
use crate::vfs::*;
use crate::usb::{Bus, UsbDev, buses};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const EACCES: i64 = 13;
const EOPNOTSUPP: i64 = 95;

/// 装置か口: バス (buses の何番目か)、装置 (そのバスの devs の何番目か)、口 (使っている設定の中の何番目か。装置そのものは DEV)
#[derive(Clone, Copy, PartialEq)]
pub struct D {
    b: u8,
    d: u8,
    i: u8,
}

const DEV: u8 = 0xff;

#[derive(Clone, Copy, PartialEq)]
pub enum U {
    /// /sys/bus/usb と、その devices、drivers、ファイル、devices の中のリンク
    Bus,
    Devs,
    Drivers,
    BusFile(u8),
    BusLink(D),
    /// drivers/NAME (DRIVERS の番号) と、その中のファイルとリンク
    Drv(u8),
    DrvFile(u8, u8),
    DrvLink(u8, D),
    /// 装置か口のディレクトリと、その中のファイル (DEV_FILES か INTF_FILES の番号) とリンク (driver、subsystem、port)
    Dir(D),
    File(D, u8),
    Link(D, u8),
    /// 端点 (装置の ep_00 は 0、口のものは何番目か) と、その中のファイル
    Ep(D, u8),
    EpFile(D, u8, u8),
    /// ルートハブの口の下のポート (1 から) と、その中のファイルとリンク (device、peer)
    Port(D, u8),
    PortFile(D, u8, u8),
    PortLink(D, u8, u8),
    /// 口の下の HID の装置 (装置の hids の何番目か) と、その中のファイル、リンク (driver、subsystem)、id/ と input/
    Hid(D, u8),
    HidFile(D, u8, u8),
    HidLink(D, u8, u8),
    HidId(D, u8),
    HidIdFile(D, u8, u8),
    HidInput(D, u8),
    /// /sys/bus/hid と、その devices、drivers、ファイル、devices の中のリンク、drivers/hid-generic の中
    HBus,
    HDevs,
    HDrivers,
    HBusFile(u8),
    HBusLink(D, u8),
    HDrv,
    HDrvFile(u8),
    HDrvLink(D, u8),
    /// /sys/dev/char/189:N (装置へのリンク)
    DevLink(D),
}

/// 親 (sysfs.rs の木のどこか)
pub enum Up {
    U(U),
    /// /sys/bus
    Bus,
    /// PCI の装置 (pci.rs の番号)
    Pci(usize),
    /// /sys/dev/char
    DevChar,
}

/// /sys/bus/usb のファイル (Linux の bus_attrs と uevent)
const BUS_FILES: [(&str, u32); 3] = [("drivers_autoprobe", 0o644), ("drivers_probe", 0o200), ("uevent", 0o200)];
/// /sys/bus/usb/drivers のドライバ (usbhid、usb-storage と asix はモジュールを読みこんだときだけ。uas は、つかんだ口があるときだけ)
const DRIVERS: [&str; 7] = ["hub", "usb", "usbfs", "usbhid", "usb-storage", "asix", "uas"];
/// ドライバのファイル (口のドライバは new_id と remove_id も: Linux の usb_create_newid_files。usb は装置のドライバ)
const DRV_FILES: [(&str, u32); 5] = [("bind", 0o200), ("new_id", 0o644), ("remove_id", 0o644), ("uevent", 0o200), ("unbind", 0o200)];
/// 装置のファイル (Linux の dev_attrs、dev_string_attrs と dev_bin_attrs、ルートハブの usb_bus_attrs、dev と uevent)
const DEV_FILES: [(&str, u32); 38] = [
    ("authorized", 0o644),
    ("authorized_default", 0o644),
    ("avoid_reset_quirk", 0o644),
    ("bConfigurationValue", 0o644),
    ("bDeviceClass", 0o444),
    ("bDeviceProtocol", 0o444),
    ("bDeviceSubClass", 0o444),
    ("bMaxPacketSize0", 0o444),
    ("bMaxPower", 0o444),
    ("bNumConfigurations", 0o444),
    ("bNumInterfaces", 0o444),
    ("bcdDevice", 0o444),
    ("bmAttributes", 0o444),
    ("bos_descriptors", 0o444),
    ("busnum", 0o444),
    ("configuration", 0o444),
    ("descriptors", 0o444),
    ("dev", 0o444),
    ("devnum", 0o444),
    ("devpath", 0o444),
    ("devspec", 0o444),
    ("idProduct", 0o444),
    ("idVendor", 0o444),
    ("interface_authorized_default", 0o644),
    ("ltm_capable", 0o444),
    ("manufacturer", 0o444),
    ("maxchild", 0o444),
    ("product", 0o444),
    ("quirks", 0o444),
    ("removable", 0o444),
    ("remove", 0o200),
    ("rx_lanes", 0o444),
    ("serial", 0o444),
    ("speed", 0o444),
    ("tx_lanes", 0o444),
    ("uevent", 0o644),
    ("urbnum", 0o444),
    ("version", 0o444),
];
/// 口のファイル (Linux の intf_attrs、intf_assoc_attrs、interface と uevent)
const INTF_FILES: [(&str, u32); 16] = [
    ("authorized", 0o644),
    ("bAlternateSetting", 0o444),
    ("bInterfaceClass", 0o444),
    ("bInterfaceNumber", 0o444),
    ("bInterfaceProtocol", 0o444),
    ("bInterfaceSubClass", 0o444),
    ("bNumEndpoints", 0o444),
    ("iad_bFirstInterface", 0o444),
    ("iad_bFunctionClass", 0o444),
    ("iad_bFunctionProtocol", 0o444),
    ("iad_bFunctionSubClass", 0o444),
    ("iad_bInterfaceCount", 0o444),
    ("interface", 0o444),
    ("modalias", 0o444),
    ("supports_autosuspend", 0o444),
    ("uevent", 0o644),
];
/// 端点のファイル (Linux の ep_dev_attrs と uevent。バスもクラスもないので uevent は空)
const EP_FILES: [&str; 9] = ["bEndpointAddress", "bInterval", "bLength", "bmAttributes", "direction", "interval", "type", "uevent", "wMaxPacketSize"];
/// ポートのファイル (Linux の port_dev_attrs、USB 3 は usb3_lpm_permit も。uevent は空)
const PORT_FILES: [(&str, u32); 9] = [
    ("connect_type", 0o444),
    ("disable", 0o644),
    ("early_stop", 0o644),
    ("location", 0o444),
    ("over_current_count", 0o444),
    ("quirks", 0o644),
    ("state", 0o444),
    ("uevent", 0o644),
    ("usb3_lpm_permit", 0o644),
];

/// HID の装置のファイル (Linux の hid_dev_attrs、report_descriptor と country、uevent) と id/ の中 (hid_dev_id_attrs)
const HID_FILES: [(&str, u32); 4] = [("country", 0o444), ("modalias", 0o444), ("report_descriptor", 0o444), ("uevent", 0o644)];
const HID_ID_FILES: [&str; 4] = ["bustype", "product", "vendor", "version"];
/// /sys/bus/hid/drivers/hid-generic のファイル (new_id も書くだけ: Linux の hid_drv_attrs)
const HDRV_FILES: [&str; 4] = ["bind", "new_id", "uevent", "unbind"];

fn bus(b: u8) -> Option<&'static Bus> {
    buses().get(b as usize)
}

fn dev(x: D) -> Option<&'static UsbDev> {
    bus(x.b)?.devs.get(x.d as usize)?.as_ref()
}

fn u16at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

/// 口 (使っている設定の、いまの alternate setting): descriptor、端点、それをふくむ IAD (Linux の usb_parse_configuration と find_iad)
struct Intf {
    desc: [u8; 9],
    eps: Vec<[u8; 7]>,
    iad: Option<[u8; 8]>,
}

fn intfs(u: &UsbDev) -> Vec<Intf> {
    let cd = &u.cds[0];
    let (mut out, mut iads): (Vec<Intf>, Vec<[u8; 8]>) = (Vec::new(), Vec::new());
    let (mut cur, mut o) = (false, 0);
    while o + 2 <= cd.len() {
        let len = cd[o] as usize;
        if len < 2 || o + len > cd.len() {
            break;
        }
        let b = &cd[o..o + len];
        match b[1] {
            0x0b if len >= 8 => iads.push(core::array::from_fn(|k| b[k])),
            4 if len >= 9 => {
                cur = b[3] == u.alts.iter().find(|a| a.0 == b[2]).map_or(0, |a| a.1);
                if cur {
                    let iad = iads.iter().find(|a| b[2] >= a[2] && (b[2] as u16) < a[2] as u16 + a[3] as u16).copied();
                    out.push(Intf { desc: core::array::from_fn(|k| b[k]), eps: Vec::new(), iad });
                }
            }
            5 if len >= 7 && cur => {
                if let Some(i) = out.last_mut() {
                    i.eps.push(core::array::from_fn(|k| b[k]));
                }
            }
            _ => {}
        }
        o += len;
    }
    out
}

fn intf(x: D) -> Option<Intf> {
    intfs(dev(x)?).into_iter().nth(x.i as usize)
}

/// 名前 (usbN、N-P.Q、N-P.Q:C.I)
fn name(x: D) -> Option<String> {
    let (bu, u) = (bus(x.b)?, dev(x)?);
    Some(if x.i != DEV {
        format!("{}-{}:{}.{}", bu.num, u.devpath(), u.cds[0][5], intf(x)?.desc[2])
    } else if u.port == 0 {
        format!("usb{}", bu.num)
    } else {
        format!("{}-{}", bu.num, u.devpath())
    })
}

/// 上の装置 (ハブかルートハブ。ルートハブは None)
fn parent_dev(x: D) -> Option<D> {
    let p = dev(x)?.ports();
    let up = p.get(..p.len().checked_sub(1)?)?;
    let d = bus(x.b)?.devs.iter().position(|o| o.as_ref().is_some_and(|o| o.ports() == up))?;
    Some(D { b: x.b, d: d as u8, i: DEV })
}

/// /sys/devices からの道 (ルートハブ、ハブを上から、装置、口)
fn path(x: D) -> Option<String> {
    let bu = bus(x.b)?;
    let mut up = Vec::new();
    let mut y = D { i: DEV, ..x };
    while let Some(p) = parent_dev(y) {
        up.push(y);
        y = p;
    }
    let mut p = format!("{}/usb{}", crate::pci::path(bu.pci), bu.num);
    for y in up.into_iter().rev() {
        p = format!("{}/{}", p, name(y)?);
    }
    if x.i != DEV {
        p = format!("{}/{}", p, name(x)?);
    }
    Some(p)
}

/// そのディレクトリから /sys まで
fn up(x: D) -> Option<String> {
    Some("../".repeat(1 + path(x)?.split('/').count()))
}

/// みなの装置と口
fn all() -> impl Iterator<Item = D> {
    buses().iter().enumerate().flat_map(|(b, bu)| {
        bu.devs.iter().enumerate().filter_map(|(d, u)| Some((d, u.as_ref()?))).flat_map(move |(d, u)| {
            let x = D { b: b as u8, d: d as u8, i: DEV };
            core::iter::once(x).chain((0..intfs(u).len()).map(move |i| D { i: i as u8, ..x }))
        })
    })
}

/// 口をつかんでいるドライバ (DRIVERS の番号: ルートハブとハブの口 (class 9) は hub、usbhid がつかんだ HID の口は
/// usbhid、usbfs.rs がつかんだ口は usbfs)
fn intf_driver(x: D) -> Option<u8> {
    let u = dev(x)?;
    if u.port == 0 {
        return Some(0);
    }
    let i = intf(x)?;
    let n = i.desc[2];
    if crate::usbfs::claimed(x.b, x.d, n) {
        return Some(2);
    }
    if crate::usbstor::claimed(x.b, x.d, n) {
        return Some(if crate::usbstor::stors().any(|s| (s.b, s.d, s.iface) == (x.b, x.d, n) && !s.gone && s.uas.is_some()) { 6 } else { 4 });
    }
    if crate::ax88772::claimed(x.b, x.d, n) {
        return Some(5);
    }
    if i.desc[5] == 9 {
        return Some(0);
    }
    u.hids.iter().any(|h| h.iface == n).then_some(3)
}

fn drivers() -> impl Iterator<Item = u8> {
    (0..DRIVERS.len() as u8).filter(|&k| match k {
        3 => crate::module::loaded("usbhid"),
        4 => crate::module::loaded("usb_storage"),
        5 => crate::module::loaded("asix"),
        6 => crate::usbstor::stors().any(|s| !s.gone && s.uas.is_some()),
        _ => true,
    })
}

fn drv_files(k: u8) -> impl Iterator<Item = u8> {
    (0..DRV_FILES.len() as u8).filter(move |&f| k != 1 || !matches!(f, 1 | 2))
}

/// ドライバがつかんでいるもの
fn drv_devs(k: u8) -> impl Iterator<Item = D> {
    all().filter(move |&x| if x.i == DEV { k == 1 } else { intf_driver(x) == Some(k) })
}

fn dev_file_visible(x: D, f: usize) -> bool {
    let Some(u) = dev(x) else { return false };
    match DEV_FILES[f].0 {
        "authorized_default" | "interface_authorized_default" => u.port == 0,
        "bos_descriptors" => !u.bos.is_empty(),
        "manufacturer" => u.manufacturer.is_some(),
        "product" => u.product.is_some(),
        "serial" => u.serial.is_some(),
        _ => true,
    }
}

fn intf_file_visible(x: D, f: usize) -> bool {
    let Some(i) = intf(x) else { return false };
    match INTF_FILES[f].0 {
        n if n.starts_with("iad_") => i.iad.is_some(),
        "interface" => dev(x).is_some_and(|u| u.ifnames.iter().any(|n| n.0 == i.desc[2])),
        _ => true,
    }
}

fn port_file_visible(x: D, f: usize) -> bool {
    PORT_FILES[f].0 != "usb3_lpm_permit" || bus(x.b).is_some_and(|b| b.ss)
}

/// ハブ (かルートハブ) x のポート m につながった装置
fn port_dev(x: D, m: u8) -> Option<D> {
    let mut want = dev(x)?.ports();
    want.push(m);
    let d = bus(x.b)?.devs.iter().position(|o| o.as_ref().is_some_and(|o| o.ports() == want))?;
    Some(D { b: x.b, d: d as u8, i: DEV })
}

/// ハブ (かルートハブ) のポートの数 (Linux の maxchild)
fn maxchild(x: D) -> u8 {
    match (bus(x.b), dev(x)) {
        (Some(bu), Some(u)) if u.port == 0 => bu.ports,
        (_, Some(u)) => u.nports,
        _ => 0,
    }
}

/// ポートのディレクトリの名前 (ルートハブは usbN-portM、ハブは N-P.Q-portM)
fn port_name(x: D, m: u8) -> Option<String> {
    let (bu, u) = (bus(x.b)?, dev(x)?);
    Some(if u.port == 0 { format!("usb{}-port{}", bu.num, m) } else { format!("{}-port{}", name(D { i: DEV, ..x })?, m) })
}

/// ポートの相手 (ルートハブだけ: 同じコントローラのもう一つの版のルートハブの、同じ番号のポート。Linux の
/// find_default_peer)
fn port_peer(x: D, m: u8) -> Option<&'static Bus> {
    let bu = bus(x.b)?;
    if dev(x)?.port != 0 {
        return None;
    }
    buses().iter().find(|o| o.pci == bu.pci && o.ss != bu.ss && o.ports >= m)
}

/// 端点の descriptor (ep_00 は Linux の usb_device の ep0: ルートハブは 64、SuperSpeed は 512)
fn ep_desc(x: D, e: u8) -> Option<[u8; 7]> {
    let u = dev(x)?;
    if x.i == DEV {
        let mps: u16 = if u.port == 0 {
            64
        } else if u.speed >= 4 {
            512
        } else {
            u.dd[7] as u16
        };
        return (e == 0).then_some([7, 5, 0, 0, mps as u8, (mps >> 8) as u8, 0]);
    }
    let mut d = *intf(x)?.eps.get(e as usize)?;
    // bInterval が範囲の外ならなおす (Linux の usb_parse_endpoint。usb.rs の速さ 3 から上が high speed より速い)
    let hs = u.speed >= 3;
    let fls = |v: u32| 32 - v.leading_zeros();
    let (lo, hi, n) = match d[3] & 3 {
        3 if hs => (1, 16, if fls(d[6] as u32 * 8) == 0 { 7 } else { fls(d[6] as u32 * 8) }),
        3 => (1, 255, 10),
        1 => (1, 16, if u.speed == 3 { 7 } else { 4 }),
        _ => (0, 255, 0),
    };
    if (d[6] as u32) < lo || d[6] as u32 > hi {
        d[6] = n as u8;
    }
    Some(d)
}

/// 端点の間隔 (Linux の usb_decode_interval)
fn ep_interval(d: &[u8; 7], speed: u8) -> String {
    let (hs, high) = (speed >= 3, speed == 3);
    let pow = |b: u8| 1u32.checked_shl(b.max(1) as u32 - 1).unwrap_or(0);
    let v = match d[3] & 3 {
        0 if high => d[6] as u32,
        1 => pow(d[6]),
        2 if high && d[2] & 0x80 == 0 => d[6] as u32,
        3 if hs => pow(d[6]),
        3 => d[6] as u32,
        _ => 0,
    } * if hs { 125 } else { 1000 };
    if v % 1000 != 0 { format!("{}us\n", v) } else { format!("{}ms\n", v / 1000) }
}

/// LTM ができるか (Linux の usb_device_supports_ltm: BOS の SuperSpeed の capability)
fn ltm(u: &UsbDev) -> bool {
    let mut o = 5;
    while u.speed >= 4 && o + 4 <= u.bos.len() && u.bos[o] >= 3 {
        if u.bos[o + 1] == 0x10 && u.bos[o + 2] == 3 {
            return u.bos[o + 3] & 2 != 0;
        }
        o += u.bos[o] as usize;
    }
    false
}

/// HID の装置 (口 x の装置の hids の番号 h)
fn hid(x: D, h: u8) -> Option<&'static crate::usb::UsbHid> {
    dev(x)?.hids.get(h as usize)
}

/// HID の装置の名前 (Linux の hid_add_device: bus、vendor、product と通し番号)
fn hid_name(x: D, h: u8) -> Option<String> {
    let u = dev(x)?;
    Some(format!("{:04X}:{:04X}:{:04X}.{:04X}", 3, u16at(&u.dd, 8), u16at(&u.dd, 10), hid(x, h)?.num))
}

fn hid_path(x: D, h: u8) -> Option<String> {
    Some(format!("{}/{}", path(x)?, hid_name(x, h)?))
}

/// 口 x の HID の装置 (hids の番号)
fn intf_hids(x: D) -> Vec<u8> {
    let (Some(u), Some(i)) = (dev(x), intf(x)) else { return Vec::new() };
    (0..u.hids.len() as u8).filter(|&h| u.hids[h as usize].iface == i.desc[2]).collect()
}

/// みなの HID の装置 (口と hids の番号)
fn all_hids() -> impl Iterator<Item = (D, u8)> {
    all().filter(|x| x.i != DEV).flat_map(|x| intf_hids(x).into_iter().map(move |h| (x, h)))
}

/// HID の装置の phys (Linux の usbhid_probe: usb_make_path と /inputN)
fn hid_phys(x: D, h: u8) -> Option<String> {
    let u = dev(x)?;
    Some(format!("usb-{}-{}/input{}", crate::pci::devs()[bus(x.b)?.pci].name(), u.devpath(), hid(x, h)?.iface))
}

/// HID の装置の名前 (Linux の usbhid_probe: メーカーと製品をつなぐ。入力の装置の name も同じ)
fn hid_title(u: &UsbDev) -> String {
    match (&u.manufacturer, &u.product) {
        (Some(m), Some(p)) => format!("{} {}", m, p),
        (Some(m), None) => m.clone(),
        (None, Some(p)) => p.clone(),
        (None, None) => format!("HID {:04x}:{:04x}", u16at(&u.dd, 8), u16at(&u.dd, 10)),
    }
}

fn speed(u: &UsbDev) -> &'static str {
    match u.speed {
        2 => "1.5",
        3 => "480",
        4 => "5000",
        5 => "10000",
        _ => "12",
    }
}

// ---- sysfs.rs から ----

/// 入力の装置 (input.rs の番号) が USB の HID なら、その /sys のもの
pub struct InputHid {
    /// HID の装置の /sys/devices からの道と名前
    pub path: String,
    pub name: String,
    /// Linux の input_dev の phys と uniq (HID の装置のもの: hidinput_allocate)
    pub phys: String,
    pub uniq: String,
}

fn hid_of_input(n: usize) -> Option<(D, u8)> {
    all_hids().find(|&(x, h)| hid(x, h).is_some_and(|d| d.input == n))
}

pub fn input_hid(n: usize) -> Option<InputHid> {
    let (x, h) = hid_of_input(n)?;
    Some(InputHid { path: hid_path(x, h)?, name: hid_name(x, h)?, phys: hid_phys(x, h)?, uniq: dev(x)?.serial.clone().unwrap_or_default() })
}

/// 入力の装置 n の親 (HID の装置の input/)
pub fn input_dir(n: usize) -> Option<U> {
    hid_of_input(n).map(|(x, h)| U::HidInput(x, h))
}

/// HID の装置の input/ の中の入力の装置 (input.rs の番号)
pub fn hid_input(u: U) -> Option<usize> {
    match u {
        U::HidInput(x, h) => Some(hid(x, h)?.input),
        _ => None,
    }
}

/// /sys/dev/char の USB の装置 (189:N と U)
pub fn dev_chars() -> Vec<(String, U)> {
    all().filter(|x| x.i == DEV).filter_map(|x| Some((format!("{}:{}", crate::usbfs::MAJOR, crate::usbfs::minor(bus(x.b)?, dev(x)?)), U::DevLink(x)))).collect()
}

// ---- usbfs.rs から ----

/// 装置 (buses の b 番目のバスの d 番目) の口 (bInterfaceNumber) のドライバ: 口がなければ None、ドライバがなければ
/// Some(None) (Linux の usb_ifnum_to_if と intf->dev.driver)
pub fn iface_driver(b: u8, d: u8, ifnum: u32) -> Option<Option<&'static str>> {
    let x = D { b, d, i: DEV };
    let i = intfs(dev(x)?).iter().position(|f| f.desc[2] as u32 == ifnum)?;
    Some(intf_driver(D { i: i as u8, ..x }).map(|k| DRIVERS[k as usize]))
}

// ---- sysscsi.rs から ----

/// 口のディレクトリならその装置と口 (バス、装置、bInterfaceNumber)
pub fn intf_of(u: U) -> Option<(u8, u8, u8)> {
    match u {
        U::Dir(x) if x.i != DEV => Some((x.b, x.d, intf(x)?.desc[2])),
        _ => None,
    }
}

/// 装置の口 (bInterfaceNumber) のディレクトリと、/sys/devices からの道
pub fn intf_dir(b: u8, d: u8, ifnum: u8) -> Option<(U, String)> {
    let x = D { b, d, i: DEV };
    let i = intfs(dev(x)?).iter().position(|f| f.desc[2] == ifnum)?;
    let y = D { i: i as u8, ..x };
    Some((U::Dir(y), path(y)?))
}

/// PCI の装置 i の下のルートハブ (名前と U)
pub fn pci_children(i: usize) -> Vec<(String, U)> {
    let mut v = Vec::new();
    for (b, bu) in buses().iter().enumerate() {
        if bu.pci == i {
            v.push((format!("usb{}", bu.num), U::Dir(D { b: b as u8, d: 0, i: DEV })));
        }
    }
    v
}

pub fn is_dir(u: U) -> bool {
    matches!(u, U::Bus | U::Devs | U::Drivers | U::Drv(_) | U::Dir(_) | U::Ep(..) | U::Port(..) | U::Hid(..) | U::HidId(..) | U::HidInput(..))
        || matches!(u, U::HBus | U::HDevs | U::HDrivers | U::HDrv)
}

pub fn ino(u: U) -> u64 {
    let d = |x: D| (x.b as u64) << 32 | (x.d as u64) << 24 | (x.i as u64) << 16;
    let (k, v): (u64, u64) = match u {
        U::Bus => (0, 0),
        U::Devs => (1, 0),
        U::Drivers => (2, 0),
        U::BusFile(f) => (3, f as u64),
        U::BusLink(x) => (4, d(x)),
        U::Drv(k) => (5, k as u64),
        U::DrvFile(k, f) => (6, (k as u64) << 8 | f as u64),
        U::DrvLink(k, x) => (7, d(x) | k as u64),
        U::Dir(x) => (8, d(x)),
        U::File(x, f) => (9, d(x) | f as u64),
        U::Link(x, l) => (10, d(x) | l as u64),
        U::Ep(x, e) => (11, d(x) | (e as u64) << 8),
        U::EpFile(x, e, f) => (12, d(x) | (e as u64) << 8 | f as u64),
        U::Port(x, m) => (13, d(x) | (m as u64) << 8),
        U::PortFile(x, m, f) => (14, d(x) | (m as u64) << 8 | f as u64),
        U::PortLink(x, m, l) => (15, d(x) | (m as u64) << 8 | l as u64),
        U::Hid(x, h) => (16, d(x) | (h as u64) << 8),
        U::HidFile(x, h, f) => (17, d(x) | (h as u64) << 8 | f as u64),
        U::HidLink(x, h, l) => (18, d(x) | (h as u64) << 8 | l as u64),
        U::HidId(x, h) => (19, d(x) | (h as u64) << 8),
        U::HidIdFile(x, h, f) => (20, d(x) | (h as u64) << 8 | f as u64),
        U::HidInput(x, h) => (21, d(x) | (h as u64) << 8),
        U::HBus => (22, 0),
        U::HDevs => (23, 0),
        U::HDrivers => (24, 0),
        U::HBusFile(f) => (25, f as u64),
        U::HBusLink(x, h) => (26, d(x) | (h as u64) << 8),
        U::HDrv => (27, 0),
        U::HDrvFile(f) => (28, f as u64),
        U::HDrvLink(x, h) => (29, d(x) | (h as u64) << 8),
        U::DevLink(x) => (30, d(x)),
    };
    1 << 52 | k << 44 | v
}

pub fn parent(u: U) -> Up {
    match u {
        U::Bus => Up::Bus,
        U::Devs | U::Drivers | U::BusFile(_) => Up::U(U::Bus),
        U::BusLink(_) => Up::U(U::Devs),
        U::Drv(_) => Up::U(U::Drivers),
        U::DrvFile(k, _) | U::DrvLink(k, _) => Up::U(U::Drv(k)),
        U::Dir(x) if x.i != DEV => Up::U(U::Dir(D { i: DEV, ..x })),
        U::Dir(x) if dev(x).is_some_and(|u| u.port != 0) => Up::U(U::Dir(parent_dev(x).unwrap_or(D { d: 0, ..x }))),
        U::Dir(x) => Up::Pci(bus(x.b).map_or(0, |b| b.pci)),
        U::File(x, _) | U::Link(x, _) | U::Ep(x, _) | U::Port(x, _) => Up::U(U::Dir(x)),
        U::EpFile(x, e, _) => Up::U(U::Ep(x, e)),
        U::PortFile(x, m, _) | U::PortLink(x, m, _) => Up::U(U::Port(x, m)),
        U::Hid(x, _) => Up::U(U::Dir(x)),
        U::HidFile(x, h, _) | U::HidLink(x, h, _) | U::HidId(x, h) | U::HidInput(x, h) => Up::U(U::Hid(x, h)),
        U::HidIdFile(x, h, _) => Up::U(U::HidId(x, h)),
        U::HBus => Up::Bus,
        U::HDevs | U::HDrivers | U::HBusFile(_) => Up::U(U::HBus),
        U::HBusLink(..) => Up::U(U::HDevs),
        U::HDrv => Up::U(U::HDrivers),
        U::HDrvFile(_) | U::HDrvLink(..) => Up::U(U::HDrv),
        U::DevLink(_) => Up::DevChar,
    }
}

pub fn link(u: U) -> Option<String> {
    Some(match u {
        U::BusLink(x) => format!("../../../devices/{}", path(x)?),
        U::DrvLink(_, x) => format!("../../../../devices/{}", path(x)?),
        U::Link(x, 0) if x.i == DEV => format!("{}bus/usb/drivers/usb", up(x)?),
        U::Link(x, 0) => format!("{}bus/usb/drivers/{}", up(x)?, DRIVERS[intf_driver(x)? as usize]),
        U::Link(x, 1) => format!("{}bus/usb", up(x)?),
        U::Link(x, _) => {
            let p = D { i: 0, ..parent_dev(x)? };
            format!("../{}/{}", name(p)?, port_name(p, *dev(x)?.ports().last()?)?)
        }
        U::PortLink(x, m, 0) => format!("../../{}", name(port_dev(x, m)?)?),
        U::PortLink(x, m, _) => {
            let o = port_peer(x, m)?.num;
            format!("../../../usb{}/{}-0:1.0/usb{}-port{}", o, o, o, m)
        }
        U::HidLink(x, _, 0) => format!("../{}bus/hid/drivers/hid-generic", up(x)?),
        U::HidLink(x, _, _) => format!("../{}bus/hid", up(x)?),
        U::HBusLink(x, h) => format!("../../../devices/{}", hid_path(x, h)?),
        U::HDrvLink(x, h) => format!("../../../../devices/{}", hid_path(x, h)?),
        U::DevLink(x) => format!("../../devices/{}", path(x)?),
        _ => return None,
    })
}

/// ファイルの mode (ディレクトリとリンクは sysfs.rs が決める)
pub fn mode(u: U) -> u32 {
    match u {
        U::BusFile(f) => BUS_FILES[f as usize].1,
        U::DrvFile(_, f) => DRV_FILES[f as usize].1,
        U::File(x, f) if x.i == DEV => DEV_FILES[f as usize].1,
        U::File(_, f) => INTF_FILES[f as usize].1,
        U::EpFile(_, _, 7) => 0o644,
        U::PortFile(_, _, f) => PORT_FILES[f as usize].1,
        U::HidFile(_, _, f) => HID_FILES[f as usize].1,
        U::HBusFile(f) => BUS_FILES[f as usize].1,
        U::HDrvFile(_) => 0o200,
        _ => 0o444,
    }
}

/// ファイルの大きさ (Linux の descriptors と bos_descriptors の bin_attribute の大きさ。ほかは 4096)
pub fn size(u: U) -> u64 {
    match u {
        U::File(x, f) if x.i == DEV && DEV_FILES[f as usize].0 == "descriptors" => 18 + 65535,
        U::File(x, f) if x.i == DEV && DEV_FILES[f as usize].0 == "bos_descriptors" => 65535,
        _ => 4096,
    }
}

/// ディレクトリの中
pub fn children(u: U) -> Vec<(String, U)> {
    let mut v: Vec<(String, U)> = Vec::new();
    match u {
        U::Bus => {
            v.push(("devices".into(), U::Devs));
            v.push(("drivers".into(), U::Drivers));
            for (f, x) in BUS_FILES.iter().enumerate() {
                v.push((x.0.into(), U::BusFile(f as u8)));
            }
        }
        U::Devs => v.extend(all().filter_map(|x| Some((name(x)?, U::BusLink(x))))),
        U::Drivers => v.extend(drivers().map(|k| (DRIVERS[k as usize].into(), U::Drv(k)))),
        U::Drv(k) => {
            v.extend(drv_files(k).map(|f| (DRV_FILES[f as usize].0.into(), U::DrvFile(k, f))));
            v.extend(drv_devs(k).filter_map(|x| Some((name(x)?, U::DrvLink(k, x)))));
        }
        U::Dir(x) if x.i == DEV => {
            let Some(u) = dev(x) else { return v };
            v.extend((0..DEV_FILES.len()).filter(|&f| dev_file_visible(x, f)).map(|f| (DEV_FILES[f].0.into(), U::File(x, f as u8))));
            v.push(("driver".into(), U::Link(x, 0)));
            v.push(("subsystem".into(), U::Link(x, 1)));
            if u.port != 0 {
                v.push(("port".into(), U::Link(x, 2)));
            }
            v.push(("ep_00".into(), U::Ep(x, 0)));
            for i in 0..intfs(u).len() {
                let y = D { i: i as u8, ..x };
                if let Some(n) = name(y) {
                    v.push((n, U::Dir(y)));
                }
            }
            // ハブ (とルートハブ) の下は、そのポートの装置
            if let Some(bu) = bus(x.b) {
                for d in (0..bu.devs.len()).map(|d| D { d: d as u8, ..x }) {
                    if parent_dev(d) == Some(x)
                        && let Some(n) = name(d)
                    {
                        v.push((n, U::Dir(d)));
                    }
                }
            }
        }
        U::Dir(x) => {
            let Some(i) = intf(x) else { return v };
            v.extend((0..INTF_FILES.len()).filter(|&f| intf_file_visible(x, f)).map(|f| (INTF_FILES[f].0.into(), U::File(x, f as u8))));
            if intf_driver(x).is_some() {
                v.push(("driver".into(), U::Link(x, 0)));
            }
            v.push(("subsystem".into(), U::Link(x, 1)));
            for (e, d) in i.eps.iter().enumerate() {
                v.push((format!("ep_{:02x}", d[2]), U::Ep(x, e as u8)));
            }
            // ハブの口の下はポート
            if intf_driver(x) == Some(0) {
                v.extend((1..=maxchild(x)).filter_map(|m| Some((port_name(x, m)?, U::Port(x, m)))));
            }
            v.extend(intf_hids(x).into_iter().filter_map(|h| Some((hid_name(x, h)?, U::Hid(x, h)))));
        }
        U::Hid(x, h) => {
            v.extend(HID_FILES.iter().enumerate().map(|(f, n)| (n.0.into(), U::HidFile(x, h, f as u8))));
            v.push(("driver".into(), U::HidLink(x, h, 0)));
            v.push(("subsystem".into(), U::HidLink(x, h, 1)));
            v.push(("id".into(), U::HidId(x, h)));
            v.push(("input".into(), U::HidInput(x, h)));
        }
        U::HidId(x, h) => v.extend(HID_ID_FILES.iter().enumerate().map(|(f, n)| ((*n).into(), U::HidIdFile(x, h, f as u8)))),
        U::HBus => {
            v.push(("devices".into(), U::HDevs));
            v.push(("drivers".into(), U::HDrivers));
            for (f, x) in BUS_FILES.iter().enumerate() {
                v.push((x.0.into(), U::HBusFile(f as u8)));
            }
        }
        U::HDevs => v.extend(all_hids().filter_map(|(x, h)| Some((hid_name(x, h)?, U::HBusLink(x, h))))),
        U::HDrivers => v.push(("hid-generic".into(), U::HDrv)),
        U::HDrv => {
            v.extend(HDRV_FILES.iter().enumerate().map(|(f, n)| ((*n).into(), U::HDrvFile(f as u8))));
            v.extend(all_hids().filter_map(|(x, h)| Some((hid_name(x, h)?, U::HDrvLink(x, h)))));
        }
        U::Ep(x, e) if ep_desc(x, e).is_some() => v.extend(EP_FILES.iter().enumerate().map(|(f, n)| ((*n).into(), U::EpFile(x, e, f as u8)))),
        U::Port(x, m) => {
            v.extend((0..PORT_FILES.len()).filter(|&f| port_file_visible(x, f)).map(|f| (PORT_FILES[f].0.into(), U::PortFile(x, m, f as u8))));
            if port_dev(x, m).is_some() {
                v.push(("device".into(), U::PortLink(x, m, 0)));
            }
            if port_peer(x, m).is_some() {
                v.push(("peer".into(), U::PortLink(x, m, 1)));
            }
        }
        _ => {}
    }
    v
}

pub fn lookup(u: U, name: &str) -> Result<U, i64> {
    children(u).into_iter().find(|c| c.0 == name).map(|c| c.1).ok_or(-ENOENT)
}

/// ファイルの中身 (descriptors はバイトのまま)
pub fn read(u: U) -> Result<Vec<u8>, i64> {
    let s: String = match u {
        U::BusFile(0) | U::HBusFile(0) => "1\n".into(),
        U::DrvFile(_, 1 | 2) => String::new(),
        // 書くだけのもの (Linux は読むために開くと EACCES)
        U::BusFile(_) | U::DrvFile(..) | U::HBusFile(_) | U::HDrvFile(_) => return Err(-EACCES),
        U::HidFile(x, h, f) => {
            let (u, d) = (dev(x).ok_or(-ENOENT)?, hid(x, h).ok_or(-ENOENT)?);
            let modalias = format!("hid:b0003g0001v{:08X}p{:08X}", u16at(&u.dd, 8), u16at(&u.dd, 10));
            match HID_FILES[f as usize].0 {
                "country" => format!("{:02x}\n", d.country),
                "modalias" => format!("{}\n", modalias),
                "report_descriptor" => return Ok(d.rd.clone()),
                _ => format!(
                    "DRIVER=hid-generic\nHID_ID=0003:{:08X}:{:08X}\nHID_NAME={}\nHID_PHYS={}\nHID_UNIQ={}\nMODALIAS={}\n",
                    u16at(&u.dd, 8),
                    u16at(&u.dd, 10),
                    hid_title(u),
                    hid_phys(x, h).ok_or(-ENOENT)?,
                    u.serial.as_deref().unwrap_or(""),
                    modalias
                ),
            }
        }
        U::HidIdFile(x, h, f) => {
            let (u, d) = (dev(x).ok_or(-ENOENT)?, hid(x, h).ok_or(-ENOENT)?);
            let v = [3, u16at(&u.dd, 10), u16at(&u.dd, 8), d.version][f as usize];
            format!("{:04x}\n", v)
        }
        U::File(x, f) if x.i == DEV => return dev_file(x, DEV_FILES[f as usize].0),
        U::File(x, f) => intf_file(x, INTF_FILES[f as usize].0).ok_or(-ENOENT)?,
        U::EpFile(x, e, f) => {
            let d = ep_desc(x, e).ok_or(-ENOENT)?;
            match EP_FILES[f as usize] {
                "bEndpointAddress" => format!("{:02x}\n", d[2]),
                "bInterval" => format!("{:02x}\n", d[6]),
                "bLength" => format!("{:02x}\n", d[0]),
                "bmAttributes" => format!("{:02x}\n", d[3]),
                "direction" if d[3] & 3 == 0 => "both\n".into(),
                "direction" if d[2] & 0x80 != 0 => "in\n".into(),
                "direction" => "out\n".into(),
                "interval" => ep_interval(&d, dev(x).ok_or(-ENOENT)?.speed),
                "type" => ["Control\n", "Isoc\n", "Bulk\n", "Interrupt\n"][(d[3] & 3) as usize].into(),
                "wMaxPacketSize" => format!("{:04x}\n", u16at(&d, 4) & 0x7ff),
                _ => String::new(),
            }
        }
        U::PortFile(x, m, f) => match PORT_FILES[f as usize].0 {
            "connect_type" => "unknown\n".into(),
            "disable" | "over_current_count" => "0\n".into(),
            "early_stop" => "no\n".into(),
            "location" => "0x00000000\n".into(),
            "quirks" => "00000000\n".into(),
            "state" if port_dev(x, m).is_some() => "configured\n".into(),
            "state" => "not attached\n".into(),
            "usb3_lpm_permit" => "u1_u2\n".into(),
            _ => String::new(),
        },
        _ => return Err(-EINVAL),
    };
    Ok(s.into_bytes())
}

/// 装置のファイル (Linux の drivers/usb/core/sysfs.c の *_show と usb_uevent、usb_dev_uevent)
fn dev_file(x: D, f: &str) -> Result<Vec<u8>, i64> {
    let (bu, u) = (bus(x.b).ok_or(-ENOENT)?, dev(x).ok_or(-ENOENT)?);
    let (dd, cd) = (&u.dd, &u.cds[0]);
    let s = match f {
        "authorized" | "authorized_default" | "interface_authorized_default" | "rx_lanes" | "tx_lanes" => "1\n".into(),
        "avoid_reset_quirk" => "0\n".into(),
        "bConfigurationValue" => format!("{}\n", cd[5]),
        "bDeviceClass" => format!("{:02x}\n", dd[4]),
        "bDeviceSubClass" => format!("{:02x}\n", dd[5]),
        "bDeviceProtocol" => format!("{:02x}\n", dd[6]),
        "bMaxPacketSize0" => format!("{}\n", dd[7]),
        // Linux の usb_get_max_power: SuperSpeed は 8 mA、ほかは 2 mA ごと
        "bMaxPower" => format!("{}mA\n", cd[8] as u32 * if u.speed >= 4 { 8 } else { 2 }),
        "bNumConfigurations" => format!("{}\n", dd[17]),
        "bNumInterfaces" => format!("{:2}\n", cd[4]),
        "bcdDevice" => format!("{:04x}\n", u16at(dd, 12)),
        "bmAttributes" => format!("{:2x}\n", cd[7]),
        "bos_descriptors" => return Ok(u.bos.clone()),
        "busnum" => format!("{}\n", bu.num),
        "configuration" => u.configuration.as_ref().map_or(String::new(), |c| format!("{}\n", c)),
        "descriptors" => {
            let mut v = dd.to_vec();
            for c in &u.cds {
                v.extend_from_slice(c);
            }
            return Ok(v);
        }
        "dev" => format!("{}:{}\n", crate::usbfs::MAJOR, crate::usbfs::minor(bu, u)),
        "devnum" => format!("{}\n", u.devnum),
        "devpath" => format!("{}\n", u.devpath()),
        "devspec" => "(null)\n".into(),
        "idProduct" => format!("{:04x}\n", u16at(dd, 10)),
        "idVendor" => format!("{:04x}\n", u16at(dd, 8)),
        "ltm_capable" => if ltm(u) { "yes\n" } else { "no\n" }.into(),
        "manufacturer" => format!("{}\n", u.manufacturer.as_deref().unwrap_or("")),
        "product" => format!("{}\n", u.product.as_deref().unwrap_or("")),
        "serial" => format!("{}\n", u.serial.as_deref().unwrap_or("")),
        "maxchild" => format!("{}\n", maxchild(x)),
        "quirks" => "0x0\n".into(),
        "removable" => "unknown\n".into(),
        "remove" => return Err(-EACCES),
        "speed" => format!("{}\n", speed(u)),
        "uevent" => format!(
            "MAJOR={}\nMINOR={}\nDEVNAME=bus/usb/{:03}/{:03}\nDEVTYPE=usb_device\nDRIVER=usb\nPRODUCT={:x}/{:x}/{:x}\nTYPE={}/{}/{}\nBUSNUM={:03}\nDEVNUM={:03}\n",
            crate::usbfs::MAJOR,
            crate::usbfs::minor(bu, u),
            bu.num,
            u.devnum,
            u16at(dd, 8),
            u16at(dd, 10),
            u16at(dd, 12),
            dd[4],
            dd[5],
            dd[6],
            bu.num,
            u.devnum
        ),
        "urbnum" => format!("{}\n", u.urbs.load(core::sync::atomic::Ordering::Relaxed)),
        "version" => format!("{:2x}.{:02x}\n", dd[3], dd[2]),
        _ => return Err(-ENOENT),
    };
    Ok(s.into_bytes())
}

/// 口のファイル (Linux の intf_attrs と usb_if_uevent)
fn intf_file(x: D, f: &str) -> Option<String> {
    let (u, i) = (dev(x)?, intf(x)?);
    let (dd, d) = (&u.dd, &i.desc);
    let iad = |k: usize| i.iad.map(|a| format!("{:02x}\n", a[k]));
    let modalias = format!(
        "usb:v{:04X}p{:04X}d{:04X}dc{:02X}dsc{:02X}dp{:02X}ic{:02X}isc{:02X}ip{:02X}in{:02X}",
        u16at(dd, 8),
        u16at(dd, 10),
        u16at(dd, 12),
        dd[4],
        dd[5],
        dd[6],
        d[5],
        d[6],
        d[7],
        d[2]
    );
    Some(match f {
        "authorized" | "supports_autosuspend" => "1\n".into(),
        "bAlternateSetting" => format!("{:2}\n", d[3]),
        "bInterfaceClass" => format!("{:02x}\n", d[5]),
        "bInterfaceNumber" => format!("{:02x}\n", d[2]),
        "bInterfaceProtocol" => format!("{:02x}\n", d[7]),
        "bInterfaceSubClass" => format!("{:02x}\n", d[6]),
        "bNumEndpoints" => format!("{:02x}\n", d[4]),
        "iad_bFirstInterface" => iad(2)?,
        "iad_bInterfaceCount" => iad(3)?,
        "iad_bFunctionClass" => iad(4)?,
        "iad_bFunctionSubClass" => iad(5)?,
        "iad_bFunctionProtocol" => iad(6)?,
        "interface" => format!("{}\n", u.ifnames.iter().find(|n| n.0 == d[2])?.1),
        "modalias" => format!("{}\n", modalias),
        "uevent" => {
            let drv = intf_driver(x).map_or(String::new(), |k| format!("DRIVER={}\n", DRIVERS[k as usize]));
            format!(
                "DEVTYPE=usb_interface\n{}PRODUCT={:x}/{:x}/{:x}\nTYPE={}/{}/{}\nINTERFACE={}/{}/{}\nMODALIAS={}\n",
                drv,
                u16at(dd, 8),
                u16at(dd, 10),
                u16at(dd, 12),
                dd[4],
                dd[5],
                dd[6],
                d[5],
                d[6],
                d[7],
                modalias
            )
        }
        _ => return None,
    })
}

pub fn write(u: U, b: &[u8]) -> Result<usize, i64> {
    let writable = mode(u) & 0o200 != 0;
    match u {
        // /sys/bus/usb の drivers_autoprobe、drivers_probe、uevent とドライバの uevent、装置と口と端点とポートの uevent:
        // 受けとるだけ (aios に udev はない)
        U::BusFile(_) | U::DrvFile(_, 3) => Ok(b.len()),
        U::File(x, f) if (if x.i == DEV { DEV_FILES[f as usize].0 } else { INTF_FILES[f as usize].0 }) == "uevent" => Ok(b.len()),
        U::EpFile(_, _, 7) | U::HidFile(_, _, 3) | U::HBusFile(_) | U::HDrvFile(2) => Ok(b.len()),
        U::PortFile(_, _, f) if PORT_FILES[f as usize].0 == "uevent" => Ok(b.len()),
        // ドライバをつけかえる、装置を外す、設定を変えるなどは、まだできない
        _ if writable => Err(-EOPNOTSUPP),
        _ => Err(-EACCES),
    }
}
