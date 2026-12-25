// misc の装置の /sys (Linux の drivers/char/misc.c の misc_register: major 10 の装置を class misc に): aios にある
// misc の装置 (fuse、hw_random、loop-control、uhid、watchdog) を /sys/devices/virtual/misc/NAME に置き、/sys/class/misc と
// /sys/dev/char の 10:N からリンクする。sysfs.rs は Node::Misc で入口と親だけをつなぎ、中はここが決める (systty.rs と
// 同じ形)
//
//   /sys/devices/virtual/misc/NAME   dev、uevent、subsystem (hw_random は rng_available、rng_current、
//                                    rng_quality、rng_selected も: Linux の rng_dev_groups。中身は hwrng.rs)
//   /sys/class/misc/NAME、/sys/dev/char/10:N はそこへのリンク
// ちがい: Linux にはほかの misc の装置 (cpu_dma_latency、vga_arbiter ...) もある
use crate::sysfs::rel;
use crate::vfs::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const EACCES: i64 = 13;

/// misc の装置 (名前、minor、/dev の名前)
const MISC: [(&str, u32, &str); 5] = [
    ("fuse", 229, "fuse"),
    ("hw_random", crate::hwrng::MINOR, "hwrng"),
    ("loop-control", 237, "loop-control"),
    ("uhid", crate::uhid::MINOR, "uhid"),
    ("watchdog", crate::watchdog::MINOR, "watchdog"),
];
const HWRNG: u8 = 1;
/// 装置のファイル (名前、mode。rng_ は hw_random だけ)
const FILES: [(&str, u32); 6] = [
    ("dev", 0o444),
    ("rng_available", 0o444),
    ("rng_current", 0o644),
    ("rng_quality", 0o644),
    ("rng_selected", 0o444),
    ("uevent", 0o644),
];

#[derive(Clone, Copy, PartialEq)]
pub enum T {
    /// /sys/class/misc と中のリンク (MISC の番号)
    Class,
    ClassLink(u8),
    /// /sys/devices/virtual/misc、その中の装置 (MISC の番号)、ファイル (FILES の番号) と subsystem
    Virt,
    Dev(u8),
    File(u8, u8),
    Subsys(u8),
    /// /sys/dev/char の 10:N (MISC の番号)
    DevChar(u8),
}

/// 親 (sysfs.rs の木のどこか)
pub enum Up {
    T(T),
    Class,
    Virtual,
    DevChar,
}

fn dev_dir(i: u8) -> String {
    format!("devices/virtual/misc/{}", MISC[i as usize].0)
}

pub fn is_dir(t: T) -> bool {
    matches!(t, T::Class | T::Virt | T::Dev(_))
}

pub fn ino(t: T) -> u64 {
    let (k, a, b): (u64, u8, u8) = match t {
        T::Class => (0, 0, 0),
        T::ClassLink(i) => (1, i, 0),
        T::Virt => (2, 0, 0),
        T::Dev(i) => (3, i, 0),
        T::File(i, f) => (4, i, f),
        T::Subsys(i) => (5, i, 0),
        T::DevChar(i) => (6, i, 0),
    };
    1 << 57 | k << 40 | (a as u64) << 8 | b as u64
}

pub fn parent(t: T) -> Up {
    Up::T(match t {
        T::Class => return Up::Class,
        T::ClassLink(_) => T::Class,
        T::Virt => return Up::Virtual,
        T::Dev(_) => T::Virt,
        T::File(i, _) | T::Subsys(i) => T::Dev(i),
        T::DevChar(_) => return Up::DevChar,
    })
}

pub fn link(t: T) -> Option<String> {
    match t {
        T::ClassLink(i) => Some(rel("class/misc", &dev_dir(i))),
        T::Subsys(i) => Some(rel(&dev_dir(i), "class/misc")),
        T::DevChar(i) => Some(rel("dev/char", &dev_dir(i))),
        _ => None,
    }
}

/// ファイルの mode (ディレクトリとリンクは sysfs.rs が決める)
pub fn mode(t: T) -> u32 {
    match t {
        T::File(_, f) => FILES[f as usize].1,
        _ => 0o444,
    }
}

/// ディレクトリの中
pub fn children(t: T) -> Vec<(String, T)> {
    let mut v: Vec<(String, T)> = Vec::new();
    match t {
        T::Class => v.extend((0..MISC.len() as u8).map(|i| (String::from(MISC[i as usize].0), T::ClassLink(i)))),
        T::Virt => v.extend((0..MISC.len() as u8).map(|i| (String::from(MISC[i as usize].0), T::Dev(i)))),
        T::Dev(i) => {
            for (f, x) in FILES.iter().enumerate() {
                if i == HWRNG || !x.0.starts_with("rng_") {
                    v.push((x.0.into(), T::File(i, f as u8)));
                }
            }
            v.push(("subsystem".into(), T::Subsys(i)));
        }
        _ => {}
    }
    v
}

pub fn lookup(t: T, name: &str) -> Result<T, i64> {
    children(t).into_iter().find(|c| c.0 == name).map(|c| c.1).ok_or(-ENOENT)
}

/// /sys/dev/char の 10:N
pub fn dev_chars() -> Vec<(String, T)> {
    (0..MISC.len() as u8).map(|i| (format!("10:{}", MISC[i as usize].1), T::DevChar(i))).collect()
}

/// ファイルの中身
pub fn read(t: T) -> Result<Vec<u8>, i64> {
    let T::File(i, f) = t else { return Err(-EINVAL) };
    let (_, minor, devname) = MISC[i as usize];
    let s: String = match FILES[f as usize].0 {
        "dev" => format!("10:{}\n", minor),
        "uevent" => format!("MAJOR=10\nMINOR={}\nDEVNAME={}\n", minor, devname),
        "rng_available" => crate::hwrng::available(),
        "rng_current" => crate::hwrng::current(),
        "rng_quality" => crate::hwrng::quality()?,
        "rng_selected" => crate::hwrng::selected(),
        _ => return Err(-ENOENT),
    };
    Ok(s.into_bytes())
}

pub fn write(t: T, b: &[u8]) -> Result<usize, i64> {
    let T::File(_, f) = t else { return Err(-EACCES) };
    match FILES[f as usize].0 {
        // uevent: 受けとるだけ (aios に udev はない)
        "uevent" => Ok(b.len()),
        "rng_current" => crate::hwrng::set_current(b),
        "rng_quality" => crate::hwrng::set_quality(b),
        _ => Err(-EACCES),
    }
}
