// /sys の tty (Linux の drivers/tty/tty_io.c、serial/serial_core.c、serial_base_bus.c、serial_ctrl.c、
// serial_port.c と drivers/amba/bus.c): コンソールの UART (PL011) の ttyAMA0 と、装置のない console、ptmx、tty を
// sysfs.rs の木に見せる。sysfs.rs は Node::Tty で入口と親だけをつなぎ、中はここが決める (sysscsi.rs と同じ形)
//
//   /sys/devices/virtual/tty/{console,ptmx,tty}
//                                       dev、uevent、subsystem (console は active も)
//   UART の装置/NAME:0                  serial-base の ctrl (uevent、driver、subsystem、ACPI なら firmware_node)
//   NAME:0/NAME:0.0                     serial-base の port (ctrl と同じものと tty/)
//   NAME:0.0/tty/ttyAMA0                204:64 (Linux の tty_dev_attrs: uartclk、type、irq、iomem_base など)
//   /sys/bus/serial-base/{devices,drivers/{ctrl,port},drivers_autoprobe,drivers_probe,uevent}
//   /sys/bus/amba/{devices,drivers/uart-pl011,drivers_autoprobe,drivers_probe,uevent}
//   /sys/class/tty、/sys/dev/char の 5:0、5:1、5:2、204:64 はそこへのリンク
// UART の装置は ACPI なら platform の装置 ARMH0011:NN (sbsa-uart)、DTB なら AMBA の装置 9000000.pl011 (uart-pl011)。
// DTB の AMBA の装置 (compatible に arm,primecell のある根の子: PL011、PL031、PL061) は /sys/devices/platform に
// 置き、ID は arm,primecell-periphid か装置の CID と PID のレジスタから (Linux の amba_read_periphid)。ちがい: irq は
// aios の INTID (Linux は virq)、of_node はない (aios に /sys/firmware/devicetree がない)。まだ: VT (tty0 ...) と
// 古い疑似端末 (aios にない)、AMBA の装置の devlink (consumer:platform:gpio-keys)
use crate::cell::Bkl;
use crate::sysfs::rel;
use crate::vfs::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const EACCES: i64 = 13;
const EOPNOTSUPP: i64 = 95;

#[derive(Clone, Copy, PartialEq)]
pub enum T {
    /// /sys/class/tty と中のリンク (TTYS の番号)
    Class,
    ClassLink(u8),
    /// /sys/devices/virtual/tty、その中の console、ptmx、tty (TTYS の番号)、ファイル (VFILES の番号) と subsystem
    Virt,
    V(u8),
    VFile(u8, u8),
    VLink(u8),
    /// UART の serial-base の ctrl (NAME:0) と port (NAME:0.0): uevent とリンク (0 driver、1 subsystem、
    /// 2 firmware_node)
    Ctrl,
    CtrlFile,
    CtrlLink(u8),
    Port,
    PortFile,
    PortLink(u8),
    /// port の tty/ と tty/ttyAMA0、そのファイル (UART_FILES) とリンク (0 device、1 subsystem)
    PortTty,
    Uart,
    UartFile(u8),
    UartLink(u8),
    /// /sys/bus の BUSES と devices、drivers、ファイル (BUS_FILES)、devices の中のリンク (serial-base は 0 ctrl、
    /// 1 port。amba は amba の番号)
    Bus(u8),
    BusDevs(u8),
    BusDrivers(u8),
    BusFile(u8, u8),
    BusLink(u8, u8),
    /// ドライバ (DRIVERS の番号)、その uevent と装置へのリンク
    Drv(u8),
    DrvFile(u8),
    DrvLink(u8),
    /// DTB の AMBA の装置 (amba の番号)、そのファイル (AMBA_FILES) とリンク (0 driver、1 subsystem)
    Amba(u8),
    AmbaFile(u8, u8),
    AmbaLink(u8, u8),
    /// /sys/dev/char の MA:MI (TTYS の番号)
    DevChar(u8),
}

/// 親 (sysfs.rs の木のどこか)
pub enum Up {
    T(T),
    Class,
    Virtual,
    Bus,
    DevChar,
    /// /sys/devices/platform と、ACPI の UART の platform の装置
    Platform,
    Plat,
}

/// tty の名前と番号 (ttyAMA0 は UART があるときだけ)
const TTYS: [(&str, u32, u32); 4] = [("console", 5, 1), ("ptmx", 5, 2), ("tty", 5, 0), ("ttyAMA0", 204, 64)];
const AMA: u8 = 3;
/// 装置のない tty のファイル (console だけ active: Linux の cons_dev_attrs)
const VFILES: [&str; 3] = ["active", "dev", "uevent"];
const BUSES: [&str; 2] = ["serial-base", "amba"];
const BUS_FILES: [(&str, u32); 3] = [("drivers_autoprobe", 0o644), ("drivers_probe", 0o200), ("uevent", 0o200)];
/// ドライバ (バスの番号、名前: どれも bind と unbind がない)
const DRIVERS: [(u8, &str); 3] = [(0, "ctrl"), (0, "port"), (1, "uart-pl011")];
/// ttyAMA0 のファイル (Linux の tty_dev_attrs と dev、uevent)
const UART_FILES: [(&str, u32); 16] = [
    ("close_delay", 0o444),
    ("closing_wait", 0o444),
    ("console", 0o644),
    ("custom_divisor", 0o444),
    ("dev", 0o444),
    ("flags", 0o444),
    ("io_type", 0o444),
    ("iomem_base", 0o444),
    ("iomem_reg_shift", 0o444),
    ("irq", 0o444),
    ("line", 0o444),
    ("port", 0o444),
    ("type", 0o444),
    ("uartclk", 0o444),
    ("uevent", 0o644),
    ("xmit_fifo_size", 0o444),
];
/// AMBA の装置のファイル (Linux の amba_dev_attrs と uevent。waiting_for_supplier はドライバのないものだけ)
const AMBA_FILES: [(&str, u32); 5] = [("driver_override", 0o644), ("id", 0o444), ("resource", 0o444), ("uevent", 0o644), ("waiting_for_supplier", 0o444)];
const A_WAIT: u8 = 4;

/// DTB の AMBA の装置
struct Amba {
    /// 9000000.pl011 (Linux の of_device_make_bus_id)、ノードの名前 (pl011) と道 (/pl011@9000000)、compatible
    name: String,
    of_name: &'static str,
    full: String,
    compat: Vec<&'static str>,
    base: u64,
    size: u64,
    /// periphid
    id: u32,
    /// コンソールの UART (uart-pl011 がつかむ)
    uart: bool,
    /// clocks のはじめの clock-frequency と reg-io-width (ttyAMA0 の uartclk と io_type)
    clk: u32,
    io32: bool,
}

static AMBA: Bkl<Option<Vec<Amba>>> = Bkl::new(None);

fn be32(v: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(v.get(..4)?.try_into().ok()?))
}

/// AMBA の装置 (はじめて見るときに DTB から作る。ACPI の機械にはない: Linux は ACPI なら DT の装置を作らない)
fn ambas() -> &'static [Amba] {
    let a = AMBA.get();
    if a.is_none() {
        *a = Some(if crate::sysacpi::present() { Vec::new() } else { scan() });
    }
    let a: &'static Option<Vec<Amba>> = a;
    a.as_deref().unwrap_or(&[])
}

fn scan() -> Vec<Amba> {
    let mut v = Vec::new();
    let uart = crate::uart::phys() as u64;
    crate::dtb::scan(|n| {
        if n.depth() != 1 || !n.is_compatible("arm,primecell") || !n.enabled() {
            return None::<()>;
        }
        let (base, size) = n.reg(0)?;
        let id = periphid(n.prop("arm,primecell-periphid").and_then(be32), base, size)?;
        let compat = n.prop("compatible").unwrap_or(&[]).split(|&c| c == 0).filter(|s| !s.is_empty()).filter_map(|s| core::str::from_utf8(s).ok()).collect();
        let of_name = n.name().split('@').next().unwrap_or("");
        let clk = n.prop("clocks").and_then(be32).and_then(clock_frequency).unwrap_or(0);
        let io32 = n.prop("reg-io-width").and_then(be32) == Some(4);
        let uart = n.is_compatible("arm,pl011") && base == uart;
        v.push(Amba { name: format!("{:x}.{}", base, of_name), of_name, full: n.full_name(), compat, base, size, id, uart, clk, io32 });
        None
    });
    v
}

/// AMBA の装置の periphid (Linux の amba_read_periphid: DT になければ、終わりの 0x20 バイトの PID と CID を読む。CID が
/// PrimeCell のものでなければ装置にしない)。読むのは RAM より下 (装置の場所) だけ
fn periphid(dt: Option<u32>, base: u64, size: u64) -> Option<u32> {
    if dt.is_some() {
        return dt;
    }
    if size < 0x20 || base + size > crate::memlayout::ram_base() as u64 {
        return None;
    }
    let at = |o: u64| crate::memlayout::p2v((base + size - 0x20 + o) as usize);
    let word = |o: u64| (0..4).fold(0u32, |a, i| a | (crate::mmio::r32(at(o + 4 * i)) & 0xff) << (8 * i));
    (word(0x10) == 0xb105_f00d).then(|| word(0))
}

/// phandle の clock-frequency
fn clock_frequency(ph: u32) -> Option<u32> {
    crate::dtb::scan(|n| (n.prop("phandle").and_then(be32) == Some(ph)).then(|| n.prop("clock-frequency").and_then(be32)).flatten())
}

/// コンソールの UART の装置: 名前 (ARMH0011:00 か 9000000.pl011) と AMBA の番号 (ACPI なら None)
fn uart() -> Option<(String, Option<u8>)> {
    if let Some(n) = crate::sysacpi::uart_name() {
        return crate::sysfs::plat_exists(n).then(|| (String::from(n), None));
    }
    let j = ambas().iter().position(|a| a.uart)?;
    Some((ambas()[j].name.clone(), Some(j as u8)))
}

fn ttys() -> impl Iterator<Item = u8> {
    let n = if uart().is_some() { TTYS.len() } else { AMA as usize };
    0..n as u8
}

/// /sys からの道 (ディレクトリ)
fn path(t: T) -> Option<String> {
    Some(match t {
        T::Class => "class/tty".into(),
        T::Virt => "devices/virtual/tty".into(),
        T::V(i) => format!("devices/virtual/tty/{}", TTYS[i as usize].0),
        T::Amba(j) => format!("devices/platform/{}", ambas().get(j as usize)?.name),
        T::Ctrl => {
            let (n, _) = uart()?;
            format!("devices/platform/{}/{}:0", n, n)
        }
        T::Port => format!("{}/{}:0.0", path(T::Ctrl)?, uart()?.0),
        T::PortTty => format!("{}/tty", path(T::Port)?),
        T::Uart => format!("{}/ttyAMA0", path(T::PortTty)?),
        T::Bus(b) => format!("bus/{}", BUSES[b as usize]),
        T::BusDevs(b) => format!("bus/{}/devices", BUSES[b as usize]),
        T::BusDrivers(b) => format!("bus/{}/drivers", BUSES[b as usize]),
        T::Drv(d) => format!("bus/{}/drivers/{}", BUSES[DRIVERS[d as usize].0 as usize], DRIVERS[d as usize].1),
        _ => return None,
    })
}

/// tty の装置のディレクトリ (ttyAMA0 は port の下)
fn tty_dir(i: u8) -> Option<String> {
    path(if i == AMA { T::Uart } else { T::V(i) })
}

/// ドライバ d がつかんでいる装置
fn bound(d: u8) -> Option<String> {
    match d {
        0 => path(T::Ctrl),
        1 => path(T::Port),
        _ => path(T::Amba(uart()?.1?)),
    }
}

pub fn is_dir(t: T) -> bool {
    matches!(t, T::Class | T::Virt | T::V(_) | T::Ctrl | T::Port | T::PortTty | T::Uart | T::Bus(_) | T::BusDevs(_) | T::BusDrivers(_) | T::Drv(_) | T::Amba(_))
}

pub fn ino(t: T) -> u64 {
    let (k, a, b): (u64, u8, u8) = match t {
        T::Class => (0, 0, 0),
        T::ClassLink(i) => (1, i, 0),
        T::Virt => (2, 0, 0),
        T::V(i) => (3, i, 0),
        T::VFile(i, f) => (4, i, f),
        T::VLink(i) => (5, i, 0),
        T::Ctrl => (6, 0, 0),
        T::CtrlFile => (7, 0, 0),
        T::CtrlLink(l) => (8, l, 0),
        T::Port => (9, 0, 0),
        T::PortFile => (10, 0, 0),
        T::PortLink(l) => (11, l, 0),
        T::PortTty => (12, 0, 0),
        T::Uart => (13, 0, 0),
        T::UartFile(f) => (14, f, 0),
        T::UartLink(l) => (15, l, 0),
        T::Bus(b) => (16, b, 0),
        T::BusDevs(b) => (17, b, 0),
        T::BusDrivers(b) => (18, b, 0),
        T::BusFile(b, f) => (19, b, f),
        T::BusLink(b, k) => (20, b, k),
        T::Drv(d) => (21, d, 0),
        T::DrvFile(d) => (22, d, 0),
        T::DrvLink(d) => (23, d, 0),
        T::Amba(j) => (24, j, 0),
        T::AmbaFile(j, f) => (25, j, f),
        T::AmbaLink(j, l) => (26, j, l),
        T::DevChar(i) => (27, i, 0),
    };
    1 << 56 | k << 40 | (a as u64) << 8 | b as u64
}

pub fn parent(t: T) -> Up {
    Up::T(match t {
        T::Class => return Up::Class,
        T::ClassLink(_) => T::Class,
        T::Virt => return Up::Virtual,
        T::V(_) => T::Virt,
        T::VFile(i, _) | T::VLink(i) => T::V(i),
        T::Ctrl => match uart().and_then(|u| u.1) {
            Some(j) => T::Amba(j),
            None => return Up::Plat,
        },
        T::CtrlFile | T::CtrlLink(_) | T::Port => T::Ctrl,
        T::PortFile | T::PortLink(_) | T::PortTty => T::Port,
        T::Uart => T::PortTty,
        T::UartFile(_) | T::UartLink(_) => T::Uart,
        T::Bus(_) => return Up::Bus,
        T::BusDevs(b) | T::BusDrivers(b) | T::BusFile(b, _) => T::Bus(b),
        T::BusLink(b, _) => T::BusDevs(b),
        T::Drv(d) => T::BusDrivers(DRIVERS[d as usize].0),
        T::DrvFile(d) | T::DrvLink(d) => T::Drv(d),
        T::Amba(_) => return Up::Platform,
        T::AmbaFile(j, _) | T::AmbaLink(j, _) => T::Amba(j),
        T::DevChar(_) => return Up::DevChar,
    })
}

pub fn link(t: T) -> Option<String> {
    let at = |d: T, to: &str| Some(rel(&path(d)?, to));
    let fw = || crate::sysacpi::dir_of(&uart()?.0);
    match t {
        T::ClassLink(i) => at(T::Class, &tty_dir(i)?),
        T::VLink(i) => at(T::V(i), "class/tty"),
        T::CtrlLink(0) => at(T::Ctrl, &path(T::Drv(0))?),
        T::CtrlLink(1) => at(T::Ctrl, "bus/serial-base"),
        T::CtrlLink(_) => at(T::Ctrl, &fw()?),
        T::PortLink(0) => at(T::Port, &path(T::Drv(1))?),
        T::PortLink(1) => at(T::Port, "bus/serial-base"),
        T::PortLink(_) => at(T::Port, &fw()?),
        T::UartLink(0) => at(T::Uart, &path(T::Port)?),
        T::UartLink(_) => at(T::Uart, "class/tty"),
        T::BusLink(0, k) => at(T::BusDevs(0), &path(if k == 0 { T::Ctrl } else { T::Port })?),
        T::BusLink(b, j) => at(T::BusDevs(b), &path(T::Amba(j))?),
        T::DrvLink(d) => at(T::Drv(d), &bound(d)?),
        T::AmbaLink(j, 0) => at(T::Amba(j), &path(T::Drv(2))?),
        T::AmbaLink(j, _) => at(T::Amba(j), "bus/amba"),
        T::DevChar(i) => Some(rel("dev/char", &tty_dir(i)?)),
        _ => None,
    }
}

/// ファイルの mode (ディレクトリとリンクは sysfs.rs が決める)
pub fn mode(t: T) -> u32 {
    match t {
        T::BusFile(_, f) => BUS_FILES[f as usize].1,
        T::DrvFile(_) => 0o200,
        T::VFile(_, 2) | T::CtrlFile | T::PortFile => 0o644,
        T::UartFile(f) => UART_FILES[f as usize].1,
        T::AmbaFile(_, f) => AMBA_FILES[f as usize].1,
        _ => 0o444,
    }
}

/// ディレクトリの中
pub fn children(t: T) -> Vec<(String, T)> {
    let mut v: Vec<(String, T)> = Vec::new();
    let u = uart();
    let acpi = u.as_ref().is_some_and(|u| u.1.is_none());
    match t {
        T::Class => v.extend(ttys().map(|i| (String::from(TTYS[i as usize].0), T::ClassLink(i)))),
        T::Virt => v.extend((0..AMA).map(|i| (String::from(TTYS[i as usize].0), T::V(i)))),
        T::V(i) => {
            for (f, x) in VFILES.iter().enumerate() {
                if f != 0 || i == 0 {
                    v.push(((*x).into(), T::VFile(i, f as u8)));
                }
            }
            v.push(("subsystem".into(), T::VLink(i)));
        }
        T::Ctrl | T::Port => {
            let Some((n, _)) = u else { return v };
            let ctrl = t == T::Ctrl;
            let l = |k| if ctrl { T::CtrlLink(k) } else { T::PortLink(k) };
            if ctrl {
                v.push((format!("{}:0.0", n), T::Port));
            } else {
                v.push(("tty".into(), T::PortTty));
            }
            v.push(("driver".into(), l(0)));
            if acpi {
                v.push(("firmware_node".into(), l(2)));
            }
            v.push(("subsystem".into(), l(1)));
            v.push(("uevent".into(), if ctrl { T::CtrlFile } else { T::PortFile }));
        }
        T::PortTty => v.push(("ttyAMA0".into(), T::Uart)),
        T::Uart => {
            v.extend(UART_FILES.iter().enumerate().map(|(f, x)| (String::from(x.0), T::UartFile(f as u8))));
            v.push(("device".into(), T::UartLink(0)));
            v.push(("subsystem".into(), T::UartLink(1)));
        }
        T::Bus(b) => {
            v.push(("devices".into(), T::BusDevs(b)));
            v.push(("drivers".into(), T::BusDrivers(b)));
            v.extend(BUS_FILES.iter().enumerate().map(|(f, x)| (String::from(x.0), T::BusFile(b, f as u8))));
        }
        T::BusDevs(0) => {
            if let Some((n, _)) = u {
                v.push((format!("{}:0", n), T::BusLink(0, 0)));
                v.push((format!("{}:0.0", n), T::BusLink(0, 1)));
            }
        }
        T::BusDevs(b) => v.extend(ambas().iter().enumerate().map(|(j, a)| (a.name.clone(), T::BusLink(b, j as u8)))),
        T::BusDrivers(b) => {
            for (d, x) in DRIVERS.iter().enumerate().filter(|(_, x)| x.0 == b) {
                v.push((x.1.into(), T::Drv(d as u8)));
            }
        }
        T::Drv(d) => {
            let dev = match d {
                0 => u.map(|u| format!("{}:0", u.0)),
                1 => u.map(|u| format!("{}:0.0", u.0)),
                _ => u.filter(|u| u.1.is_some()).map(|u| u.0),
            };
            v.extend(dev.map(|n| (n, T::DrvLink(d))));
            v.push(("uevent".into(), T::DrvFile(d)));
        }
        T::Amba(j) => {
            let Some(a) = ambas().get(j as usize) else { return v };
            if a.uart {
                v.push(("driver".into(), T::AmbaLink(j, 0)));
                v.push((format!("{}:0", a.name), T::Ctrl));
            }
            for (f, x) in AMBA_FILES.iter().enumerate() {
                if f as u8 != A_WAIT || !a.uart {
                    v.push((x.0.into(), T::AmbaFile(j, f as u8)));
                }
            }
            v.push(("subsystem".into(), T::AmbaLink(j, 1)));
        }
        _ => {}
    }
    v
}

pub fn lookup(t: T, name: &str) -> Result<T, i64> {
    children(t).into_iter().find(|c| c.0 == name).map(|c| c.1).ok_or(-ENOENT)
}

// ---- sysfs.rs の入口から ----

/// /sys/bus の serial-base と amba (Linux はどちらもいつも)
pub fn buses() -> Vec<(String, T)> {
    BUSES.iter().enumerate().map(|(b, x)| (String::from(*x), T::Bus(b as u8))).collect()
}

/// /sys/devices/platform の AMBA の装置
pub fn platform() -> Vec<(String, T)> {
    ambas().iter().enumerate().map(|(j, a)| (a.name.clone(), T::Amba(j as u8))).collect()
}

/// ACPI の platform の装置 name の下の ctrl (UART のとき)
pub fn under_plat(name: &str) -> Option<(String, T)> {
    let (n, j) = uart()?;
    (j.is_none() && n == name).then(|| (format!("{}:0", n), T::Ctrl))
}

/// /sys/dev/char の 5:N と 204:64
pub fn dev_chars() -> Vec<(String, T)> {
    ttys().map(|i| (format!("{}:{}", TTYS[i as usize].1, TTYS[i as usize].2), T::DevChar(i))).collect()
}

/// ACPI の UART の装置 name の physical_node1 と 2 (ctrl と port)
pub fn physical(name: &str) -> Vec<String> {
    if under_plat(name).is_none() {
        return Vec::new();
    }
    path(T::Ctrl).into_iter().chain(path(T::Port)).collect()
}

/// OF_ の行 (DTB の装置の uevent: Linux の of_device_uevent。device_type のないもの)
fn of_lines(a: &Amba) -> String {
    let mut s = format!("OF_NAME={}\nOF_FULLNAME={}\n", a.of_name, a.full);
    for (i, c) in a.compat.iter().enumerate() {
        s.push_str(&format!("OF_COMPATIBLE_{}={}\n", i, c));
    }
    s + &format!("OF_COMPATIBLE_N={}\n", a.compat.len())
}

fn uart_amba() -> Option<&'static Amba> {
    ambas().get(uart()?.1? as usize)
}

/// ファイルの中身
pub fn read(t: T) -> Result<Vec<u8>, i64> {
    let s: String = match t {
        T::BusFile(_, 0) => "1\n".into(),
        // 書くだけのもの (Linux は読むために開くと EACCES)
        T::BusFile(..) | T::DrvFile(_) => return Err(-EACCES),
        T::VFile(_, 0) => "ttyAMA0\n".into(),
        T::VFile(i, 1) => format!("{}:{}\n", TTYS[i as usize].1, TTYS[i as usize].2),
        T::VFile(i, _) => {
            let (n, ma, mi) = TTYS[i as usize];
            format!("MAJOR={}\nMINOR={}\nDEVNAME={}\n{}", ma, mi, n, if i == 0 { "" } else { "DEVMODE=0666\n" })
        }
        T::CtrlFile | T::PortFile => {
            let k = if t == T::CtrlFile { "ctrl" } else { "port" };
            format!("DEVTYPE={}\nDRIVER={}\n{}", k, k, uart_amba().map_or(String::new(), of_lines))
        }
        T::UartFile(f) => uart_file(UART_FILES[f as usize].0)?,
        T::AmbaFile(j, f) => {
            let a = ambas().get(j as usize).ok_or(-ENOENT)?;
            match f {
                0 => "(null)\n".into(),
                1 => format!("{:08x}\n", a.id),
                // Linux の resource_show: 始まり、終わり、IORESOURCE_MEM
                2 => format!("\t{:016x}\t{:016x}\t{:016x}\n", a.base, a.base + a.size - 1, 0x200),
                3 => {
                    let drv = if a.uart { "DRIVER=uart-pl011\n" } else { "" };
                    format!("{}{}AMBA_ID={:08x}\nMODALIAS=amba:d{:08x}\n", drv, of_lines(a), a.id, a.id)
                }
                _ => "0\n".into(),
            }
        }
        _ => return Err(-EINVAL),
    };
    Ok(s.into_bytes())
}

/// ttyAMA0 (Linux の serial_core.c の uart_get_attr_*: ACPI は sbsa-uart、DTB は uart-pl011 の値)
fn uart_file(f: &str) -> Result<String, i64> {
    let a = uart_amba();
    Ok(match f {
        "close_delay" => "50\n".into(),
        "closing_wait" => "3000\n".into(),
        "console" => "Y\n".into(),
        "dev" => "204:64\n".into(),
        // UPF_BOOT_AUTOCONF
        "flags" => "0x10000000\n".into(),
        // UPIO_MEM32 (sbsa-uart と reg-io-width が 4) か UPIO_MEM
        "io_type" => format!("{}\n", if a.is_none_or(|a| a.io32) { 3 } else { 2 }),
        "iomem_base" => format!("{:#X}\n", crate::uart::phys()),
        "irq" => format!("{}\n", crate::uart::irq()),
        "port" => "0x0\n".into(),
        // PORT_AMBA
        "type" => "32\n".into(),
        "uartclk" => format!("{}\n", a.map_or(0, |a| a.clk)),
        "uevent" => "MAJOR=204\nMINOR=64\nDEVNAME=ttyAMA0\n".into(),
        // sbsa-uart は 32。PL011 は版 (periphid の 20 ビット目から) が 3 から 32、ほかは 16
        "xmit_fifo_size" => format!("{}\n", if a.is_none_or(|a| (a.id >> 20) & 0xf >= 3) { 32 } else { 16 }),
        _ => "0\n".into(),
    })
}

pub fn write(t: T, b: &[u8]) -> Result<usize, i64> {
    let writable = mode(t) & 0o200 != 0;
    match t {
        // drivers_autoprobe、drivers_probe、uevent と装置ごとの uevent: 受けとるだけ (aios に udev はない)
        T::BusFile(..) | T::DrvFile(_) | T::VFile(_, 2) | T::CtrlFile | T::PortFile | T::AmbaFile(_, 3) => Ok(b.len()),
        T::UartFile(f) if UART_FILES[f as usize].0 == "uevent" => Ok(b.len()),
        // console (Linux の console_store: kstrtobool。コンソールから外すのは、まだできない)
        T::UartFile(f) if UART_FILES[f as usize].0 == "console" => crate::sysfs::kstrtobool(b)?.then_some(b.len()).ok_or(-EOPNOTSUPP),
        // driver_override を変えるのは、まだできない
        _ if writable => Err(-EOPNOTSUPP),
        _ => Err(-EACCES),
    }
}
