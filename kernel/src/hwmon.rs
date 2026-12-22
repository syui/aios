// hwmon (Linux の drivers/hwmon/hwmon.c): 温度やファンの回転数を /sys/class/hwmon に見せる。値を読むのは、ドライバ (applesmc.rs)
// が register で置いたチップ。sysfs.rs は Node::Hwmon で入口と親だけをつなぎ、中はここが決める (syscpufreq.rs と同じ形)
//
//   /sys/class/hwmon/hwmonN                     /sys/devices/platform/DEV/hwmon/hwmonN へのリンク
//   .../hwmonN/{name,uevent,device,subsystem}   チップの名前 (sensors や btop が読む)
//   .../hwmonN/tempK_{input,label}              1000 分の 1 度
//   .../hwmonN/fanK_{input,min,max,label}       1 分の回転数
//   .../hwmonN/fanK_{output,safe,manual}        SMC のめざす回転数、安全な回転数、だれかが決めているか (Linux の applesmc と同じ)
// 番号は 1 から。どれも読むだけ (Linux の applesmc は、min、output、manual に書いてファンの速さを変えられる。それはしない)
use crate::cell::Bkl;
use crate::sysfs::rel;
use crate::vfs::*;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Temp,
    FanInput,
    FanMin,
    FanMax,
    FanTarget,
    FanSafe,
    FanManual,
}

pub struct Sensor {
    pub kind: Kind,
    /// 何番目の温度かファンか (0 から)
    pub n: u8,
    pub label: String,
    /// ドライバの番号
    pub id: u32,
}

pub struct Chip {
    pub name: &'static str,
    /// 下に hwmon/ を置く platform の装置
    pub plat: &'static str,
    pub sensors: Vec<Sensor>,
    /// いまの値 (眠ることがある)
    pub value: fn(&Sensor) -> Result<i64, i64>,
}

/// 置いたものはずっとある (値を読む人は、眠るあいだも持っている)
static CHIPS: Bkl<Vec<&'static Chip>> = Bkl::new(Vec::new());

pub fn register(c: Chip) {
    CHIPS.get().push(Box::leak(Box::new(c)));
}

#[derive(Clone, Copy, PartialEq)]
pub enum T {
    /// /sys/class/hwmon と、その中の hwmonN
    Class,
    ClassLink(u8),
    /// platform の装置の下の hwmon/、その中の hwmonN
    Dir(u8),
    Chip(u8),
    /// hwmonN のファイル: name、uevent、センサーの値と名前 (sensors の番号)
    Name(u8),
    Uevent(u8),
    Value(u8, u16),
    Label(u8, u16),
    /// device と subsystem
    Device(u8),
    Subsys(u8),
}

/// 親 (sysfs.rs の木のどこか)
pub enum Up {
    T(T),
    Class,
    /// platform の装置 (名前)
    Plat(&'static str),
}

fn chip(c: u8) -> Option<&'static Chip> {
    CHIPS.get().get(c as usize).copied()
}

/// /sys/class に足すもの
pub fn class() -> Option<(String, T)> {
    (!CHIPS.get().is_empty()).then(|| ("hwmon".into(), T::Class))
}

/// platform の装置 name の下に足すもの
pub fn under_plat(name: &str) -> Option<(String, T)> {
    CHIPS.get().iter().position(|c| c.plat == name).map(|i| ("hwmon".into(), T::Dir(i as u8)))
}

/// platform の装置 name につながっているドライバ (sysfs.rs の PLAT_DRIVERS)
pub fn driver(name: &str) -> Option<&'static str> {
    CHIPS.get().iter().find(|c| c.plat == name).map(|c| c.name)
}

pub fn is_dir(t: T) -> bool {
    matches!(t, T::Class | T::Dir(_) | T::Chip(_))
}

pub fn ino(t: T) -> u64 {
    let (k, c, s): (u64, u8, u16) = match t {
        T::Class => (0, 0, 0),
        T::ClassLink(c) => (1, c, 0),
        T::Dir(c) => (2, c, 0),
        T::Chip(c) => (3, c, 0),
        T::Name(c) => (4, c, 0),
        T::Uevent(c) => (5, c, 0),
        T::Value(c, s) => (6, c, s),
        T::Label(c, s) => (7, c, s),
        T::Device(c) => (8, c, 0),
        T::Subsys(c) => (9, c, 0),
    };
    1 << 59 | k << 40 | (c as u64) << 16 | s as u64
}

pub fn parent(t: T) -> Up {
    match t {
        T::Class => Up::Class,
        T::ClassLink(_) => Up::T(T::Class),
        T::Dir(c) => Up::Plat(chip(c).map_or("", |c| c.plat)),
        T::Chip(c) => Up::T(T::Dir(c)),
        T::Name(c) | T::Uevent(c) | T::Value(c, _) | T::Label(c, _) | T::Device(c) | T::Subsys(c) => Up::T(T::Chip(c)),
    }
}

pub fn link(t: T) -> Option<String> {
    let dir = |c: u8| Some(format!("devices/platform/{}/hwmon/hwmon{}", chip(c)?.plat, c));
    match t {
        T::ClassLink(c) => Some(rel("class/hwmon", &dir(c)?)),
        T::Device(c) => Some(format!("../../../{}", chip(c)?.plat)),
        T::Subsys(c) => Some(rel(&dir(c)?, "class/hwmon")),
        _ => None,
    }
}

/// ディレクトリの中
pub fn children(t: T) -> Vec<(String, T)> {
    match t {
        T::Class => (0..CHIPS.get().len() as u8).map(|c| (format!("hwmon{}", c), T::ClassLink(c))).collect(),
        T::Dir(c) => [(format!("hwmon{}", c), T::Chip(c))].into(),
        T::Chip(c) => {
            let mut v: Vec<(String, T)> = [("name".into(), T::Name(c)), ("uevent".into(), T::Uevent(c)), ("device".into(), T::Device(c)), ("subsystem".into(), T::Subsys(c))].into();
            for (i, s) in chip(c).into_iter().flat_map(|c| c.sensors.iter().enumerate()) {
                let (what, item) = match s.kind {
                    Kind::Temp => ("temp", "input"),
                    Kind::FanInput => ("fan", "input"),
                    Kind::FanMin => ("fan", "min"),
                    Kind::FanMax => ("fan", "max"),
                    Kind::FanTarget => ("fan", "output"),
                    Kind::FanSafe => ("fan", "safe"),
                    Kind::FanManual => ("fan", "manual"),
                };
                v.push((format!("{}{}_{}", what, s.n + 1, item), T::Value(c, i as u16)));
                if item == "input" {
                    v.push((format!("{}{}_label", what, s.n + 1), T::Label(c, i as u16)));
                }
            }
            v
        }
        _ => Vec::new(),
    }
}

pub fn lookup(t: T, name: &str) -> Result<T, i64> {
    children(t).into_iter().find(|c| c.0 == name).map(|c| c.1).ok_or(-ENOENT)
}

/// ファイルの中身
pub fn read(t: T) -> Result<Vec<u8>, i64> {
    let sensor = |c: u8, s: u16| chip(c).and_then(|c| Some((c, c.sensors.get(s as usize)?))).ok_or(-ENOENT);
    let s = match t {
        T::Name(c) => format!("{}\n", chip(c).ok_or(-ENOENT)?.name),
        T::Uevent(_) => String::new(),
        T::Value(c, s) => {
            let (c, s) = sensor(c, s)?;
            format!("{}\n", (c.value)(s)?)
        }
        T::Label(c, s) => format!("{}\n", sensor(c, s)?.1.label),
        _ => return Err(-EINVAL),
    };
    Ok(s.into_bytes())
}
