// /sys の ACPI の装置 (Linux の drivers/acpi/scan.c、bus.c と device_sysfs.c): DSDT と SSDT の AML の名前空間の
// Device を読み、Linux と同じ名前 (HID:NN。NN は同じ HID のものを名前空間を前からたどった順に) の木にする。sysfs.rs は
// Node::AcpiNs で入口と親だけをつなぎ、中はここが決める (sysscsi.rs と同じ形)
//
//   /sys/devices/LNXSYSTM:00          名前空間の根 (\)。下に \_SB_ (LNXSYBUS:00) と \_TZ_ (LNXSYBUS:01)、その下に
//                                     Device が名前空間の入れ子のまま
//   LNXSYSTM:00/.../HID:NN            path、hid、cid、modalias、description (_STR)、adr、uid、sun、hrv、status
//                                     (あるものだけ: Linux の acpi_show_attr)、uevent、subsystem (bus/acpi)、
//                                     physical_node (aios にある装置: ACPI0007 は cpuN、PNP0A08 は pci0000:00、
//                                     ほかは同じ名前の platform の装置)
//   /sys/bus/acpi/{devices,drivers,uevent}
//                                     devices はみなへのリンク (drivers は空: 手本の Linux と同じ)
//   cpuN、pci0000:00、platform の装置の firmware_node は ACPI の装置へのリンク
// 名前空間で読むのは Scope、Device と、その中の Name と Method (Return (値) だけのもの: _STA などのメソッドは
// 動かさない。それ以外のメソッドの _STA は 0x0f とみる)。Field などは長さでとばし、わからない命令があればその Scope
// の残りを読まない。_STA が present も functioning もないものは下ものぞく (Linux の acpi_bus_check_add)。まだ:
// Processor、ThermalZone、PowerResource の装置 (LNXCPU、LNXTHERM、LNXPOWER)、power/ と power_state、eject
use crate::cell::Bkl;
use crate::vfs::*;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq)]
pub enum A {
    /// 装置のディレクトリ (devs の番号。0 は LNXSYSTM:00)、そのファイル (FILES の番号)、リンク (0 subsystem、
    /// 1 から physical_node)
    Dev(u16),
    File(u16, u8),
    Link(u16, u8),
    /// /sys/bus/acpi と devices、drivers、uevent、devices の中のリンク
    Bus,
    Devs,
    Drivers,
    BusUevent,
    BusLink(u16),
    /// ほかの装置の firmware_node: cpuN、pci0000:00、platform の装置 (sysfs.rs の virtio の番号)
    FwCpu(u16),
    FwPci,
    FwPlat(u8),
}

/// 親 (sysfs.rs の木のどこか)
pub enum Up {
    A(A),
    Devices,
    Bus,
    Cpu(u16),
    PciRoot,
    Plat(u8),
}

/// 装置のファイル (Linux の acpi_attrs の並び) と uevent
const FILES: [&str; 11] = ["path", "hid", "cid", "modalias", "description", "adr", "uid", "sun", "hrv", "status", "uevent"];
const F_UEVENT: u8 = 10;

/// AML の値 (Name の中身か、Return するだけのメソッドの値)
#[derive(Clone)]
enum Obj {
    Int(u64),
    Str(String),
    Buf(Vec<u8>),
    Pkg(Vec<Obj>),
    /// わからないもの (中を動かさないメソッドなど)
    Other,
}

/// 名前空間の Device (と Scope でできたほかの名前)
struct Node {
    /// \ からの NameSeg (根は空)
    segs: Vec<[u8; 4]>,
    /// Device か (\ と \_SB_、\_TZ_ も)
    dev: bool,
    children: Vec<usize>,
    /// その中の Name と Method (名前と値)
    objs: Vec<([u8; 4], Obj)>,
}

/// /sys の ACPI の装置
pub struct Dev {
    /// AML のパス (\_SB_.PCI0 など。根は \)
    pub path: String,
    /// 親の装置 (devs の番号。根は 0 で自分)
    pub parent: u16,
    /// HID:NN
    pub name: String,
    /// _HID と _CID (Linux の pnp.ids。hid は先頭) と、_CID だけ (cid のファイル)。hid は _HID があるか
    ids: Vec<String>,
    hid: bool,
    cids: Option<Vec<String>>,
    uid: Option<String>,
    desc: Option<String>,
    adr: Option<u64>,
    sun: Option<u64>,
    hrv: Option<u64>,
    sta: Option<u64>,
}

static DEVS: Bkl<Option<Vec<Dev>>> = Bkl::new(None);

pub fn present() -> bool {
    crate::acpi::present()
}

/// みな (はじめて見るときに DSDT と SSDT から作る)
fn devs() -> &'static [Dev] {
    let d = DEVS.get();
    if d.is_none() {
        *d = Some(build());
    }
    let d: &'static Option<Vec<Dev>> = d;
    d.as_deref().unwrap_or(&[])
}

// ---- AML ----

fn pkglen(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let lead = *b.get(i)?;
    let n = (lead >> 6) as usize;
    if n == 0 {
        return Some(((lead & 0x3f) as usize, 1));
    }
    let mut v = (lead & 0x0f) as usize;
    for k in 0..n {
        v |= (*b.get(i + 1 + k)? as usize) << (4 + 8 * k);
    }
    Some((v, n + 1))
}

/// NameString: (NameSeg、\ から、^ の数、長さ)
fn namestr(b: &[u8], i: usize) -> Option<(Vec<[u8; 4]>, bool, usize, usize)> {
    let mut j = i;
    let abs = *b.get(j)? == b'\\';
    if abs {
        j += 1;
    }
    let mut up = 0;
    while *b.get(j)? == b'^' {
        up += 1;
        j += 1;
    }
    let seg = |k: usize| -> Option<[u8; 4]> { b.get(k..k + 4)?.try_into().ok() };
    let segs = match *b.get(j)? {
        0x00 => {
            j += 1;
            Vec::new()
        }
        0x2e => {
            let s = vec![seg(j + 1)?, seg(j + 5)?];
            j += 9;
            s
        }
        0x2f => {
            let c = *b.get(j + 1)? as usize;
            let s = (0..c).map(|k| seg(j + 2 + 4 * k)).collect::<Option<Vec<_>>>()?;
            j += 2 + 4 * c;
            s
        }
        c if c == b'_' || c.is_ascii_uppercase() => {
            let s = vec![seg(j)?];
            j += 4;
            s
        }
        _ => return None,
    };
    Some((segs, abs, up, j - i))
}

/// DataRefObject (数、文字、Buffer、Package): 値と長さ
fn data(b: &[u8], i: usize) -> Option<(Obj, usize)> {
    let int = |n: usize| -> Option<u64> { Some(b.get(i + 1..i + 1 + n)?.iter().rev().fold(0u64, |a, &x| a << 8 | x as u64)) };
    Some(match *b.get(i)? {
        0x00 => (Obj::Int(0), 1),
        0x01 => (Obj::Int(1), 1),
        0xff => (Obj::Int(u64::MAX), 1),
        0x0a => (Obj::Int(int(1)?), 2),
        0x0b => (Obj::Int(int(2)?), 3),
        0x0c => (Obj::Int(int(4)?), 5),
        0x0e => (Obj::Int(int(8)?), 9),
        0x0d => {
            let n = b.get(i + 1..)?.iter().position(|&c| c == 0)?;
            (Obj::Str(String::from_utf8_lossy(&b[i + 1..i + 1 + n]).into()), n + 2)
        }
        0x11 => {
            let (len, n) = pkglen(b, i + 1)?;
            let (sz, m) = data(b, i + 1 + n)?;
            let Obj::Int(sz) = sz else { return None };
            let body = b.get(i + 1 + n + m..i + 1 + len)?;
            (Obj::Buf(body[..(sz as usize).min(body.len())].to_vec()), 1 + len)
        }
        0x12 => {
            let (len, n) = pkglen(b, i + 1)?;
            let end = i + 1 + len;
            let count = *b.get(i + 1 + n)? as usize;
            let mut j = i + 2 + n;
            let mut v = Vec::new();
            while j < end && v.len() < count {
                match data(b, j) {
                    Some((o, l)) => {
                        v.push(o);
                        j += l;
                    }
                    None => {
                        // 名前への参照など
                        let (_, _, _, l) = namestr(b, j)?;
                        v.push(Obj::Other);
                        j += l;
                    }
                }
            }
            (Obj::Pkg(v), 1 + len)
        }
        0x13 => (Obj::Other, 1 + pkglen(b, i + 1)?.0),
        0x5b if b.get(i + 1) == Some(&0x30) => (Obj::Int(0), 2),
        _ => return None,
    })
}

/// パスの名前 (なければ作る。間の名前も Device でないものとして)
fn node_at(ns: &mut Vec<Node>, segs: &[[u8; 4]]) -> usize {
    let mut cur = 0;
    for (k, s) in segs.iter().enumerate() {
        cur = match ns[cur].children.iter().copied().find(|&c| ns[c].segs.last() == Some(s)) {
            Some(c) => c,
            None => {
                ns.push(Node { segs: segs[..=k].to_vec(), dev: false, children: Vec::new(), objs: Vec::new() });
                let n = ns.len() - 1;
                ns[cur].children.push(n);
                n
            }
        };
    }
    cur
}

fn resolve(ns: &[Node], cur: usize, segs: Vec<[u8; 4]>, abs: bool, up: usize) -> Vec<[u8; 4]> {
    if abs {
        return segs;
    }
    let base = &ns[cur].segs;
    let mut p = base[..base.len().saturating_sub(up)].to_vec();
    p.extend(segs);
    p
}

/// TermList [i, end) を名前空間 cur の中として読む
fn walk(ns: &mut Vec<Node>, b: &[u8], mut i: usize, end: usize, cur: usize) {
    while i < end {
        let ext = b.get(i + 1).copied();
        let step = match (b[i], ext) {
            // Scope と Device
            (0x10, _) | (0x5b, Some(0x82)) => {
                let o = if b[i] == 0x10 { 1 } else { 2 };
                let Some((len, n)) = pkglen(b, i + o) else { return };
                let Some((segs, abs, up, nl)) = namestr(b, i + o + n) else { return };
                let p = resolve(ns, cur, segs, abs, up);
                let at = node_at(ns, &p);
                if o == 2 {
                    ns[at].dev = true;
                }
                walk(ns, b, i + o + n + nl, (i + o + len).min(end), at);
                o + len
            }
            // Name
            (0x08, _) => {
                let Some((segs, _, _, nl)) = namestr(b, i + 1) else { return };
                let Some((v, dl)) = data(b, i + 1 + nl) else { return };
                if let (1, Some(s)) = (segs.len(), segs.last()) {
                    ns[cur].objs.push((*s, v));
                }
                1 + nl + dl
            }
            // Method: Return (値) だけなら、その値
            (0x14, _) => {
                let Some((len, n)) = pkglen(b, i + 1) else { return };
                let Some((segs, _, _, nl)) = namestr(b, i + 1 + n) else { return };
                let body = b.get(i + 2 + n + nl..(i + 1 + len).min(b.len())).unwrap_or(&[]);
                let v = match body.first() {
                    Some(0xa4) => data(body, 1).filter(|(_, l)| 1 + l == body.len()).map_or(Obj::Other, |(v, _)| v),
                    _ => Obj::Other,
                };
                if let (1, Some(s)) = (segs.len(), segs.last()) {
                    ns[cur].objs.push((*s, v));
                }
                1 + len
            }
            // Field、IndexField、BankField、Processor、PowerResource、ThermalZone (中は見ない)
            (0x5b, Some(0x81 | 0x86 | 0x87 | 0x83 | 0x84 | 0x85)) => {
                let Some((len, _)) = pkglen(b, i + 2) else { return };
                2 + len
            }
            // If、Else (名前空間の中の条件は見ない)
            (0xa0 | 0xa1, _) => {
                let Some((len, _)) = pkglen(b, i + 1) else { return };
                1 + len
            }
            // OperationRegion: 名前、空間、番地、長さ
            (0x5b, Some(0x80)) => {
                let Some((_, _, _, nl)) = namestr(b, i + 2) else { return };
                let mut j = i + 2 + nl + 1;
                for _ in 0..2 {
                    let Some((_, l)) = data(b, j) else { return };
                    j += l;
                }
                j - i
            }
            // Mutex (名前と SyncFlags)、Event
            (0x5b, Some(0x01)) => 2 + namestr(b, i + 2).map_or(0, |n| n.3) + 1,
            (0x5b, Some(0x02)) => 2 + namestr(b, i + 2).map_or(0, |n| n.3),
            // Alias、External
            (0x06, _) => {
                let Some((_, _, _, a)) = namestr(b, i + 1) else { return };
                let Some((_, _, _, c)) = namestr(b, i + 1 + a) else { return };
                1 + a + c
            }
            (0x15, _) => 1 + namestr(b, i + 1).map_or(0, |n| n.3) + 2,
            _ => return,
        };
        if step == 0 {
            return;
        }
        i += step;
    }
}

/// 圧縮した EISA ID か文字の ID
fn id_of(o: &Obj) -> Option<String> {
    match o {
        Obj::Int(v) => {
            let e = crate::acpi::eisa(*v as u32);
            Some(String::from_utf8_lossy(&e[..7]).into())
        }
        Obj::Str(s) => Some(s.clone()),
        _ => None,
    }
}

fn int_of(o: Option<&Obj>) -> Option<u64> {
    match o? {
        Obj::Int(v) => Some(*v),
        _ => None,
    }
}

/// DSDT と SSDT を読んで、名前空間を前からたどった順の装置に (Linux の acpi_bus_scan)
fn build() -> Vec<Dev> {
    // 根と、ACPICA があらかじめ置く名前 (Linux と同じ並び: _SB_ と _TZ_ は Device)
    let mut ns = vec![Node { segs: Vec::new(), dev: true, children: Vec::new(), objs: Vec::new() }];
    for (s, dev) in [(b"_GPE", false), (b"_PR_", false), (b"_SB_", true), (b"_SI_", false), (b"_TZ_", true)] {
        let n = node_at(&mut ns, &[*s]);
        ns[n].dev = dev;
    }
    for (name, t) in crate::acpi::sysfs_tables() {
        if (name == "DSDT" || name.starts_with("SSDT")) && t.len() > 36 {
            walk(&mut ns, t, 36, t.len(), 0);
        }
    }
    let mut out: Vec<Dev> = Vec::new();
    let mut count: Vec<(String, usize)> = Vec::new();
    // 名前空間を前から (子は作った順)。装置でない名前の下は、近い装置の下に
    let mut stack: Vec<(usize, u16)> = vec![(0, 0)];
    while let Some((n, up)) = stack.pop() {
        let node = &ns[n];
        let obj = |name: &[u8; 4]| node.objs.iter().rev().find(|o| &o.0 == name).map(|o| &o.1);
        let mut here = up;
        if node.dev {
            let sta = obj(b"_STA").map(|o| int_of(Some(o)).unwrap_or(0x0f));
            // present (1) も functioning (8) もなければ、下も
            if sta.is_some_and(|s| s & 0x9 == 0) {
                continue;
            }
            let cids: Option<Vec<String>> = obj(b"_CID").map(|o| match o {
                Obj::Pkg(v) => v.iter().filter_map(id_of).collect(),
                o => id_of(o).into_iter().collect(),
            });
            let mut ids: Vec<String> = Vec::new();
            if n == 0 {
                ids.push("LNXSYSTM".into());
            } else {
                ids.extend(obj(b"_HID").and_then(id_of));
                ids.extend(cids.iter().flatten().cloned());
                // ID のない \_SB_ と \_TZ_ (Linux の acpi_object_is_system_bus と ACPI_BUS_HID)
                if ids.is_empty() && matches!(node.segs[..], [[b'_', b'S', b'B', b'_'] | [b'_', b'T', b'Z', b'_']]) {
                    ids.push("LNXSYBUS".into());
                }
            }
            let hid = ids.first().cloned().unwrap_or_else(|| "device".into());
            let k = match count.iter_mut().find(|c| c.0 == hid) {
                Some(c) => {
                    c.1 += 1;
                    c.1 - 1
                }
                None => {
                    count.push((hid.clone(), 1));
                    0
                }
            };
            let path = if n == 0 {
                "\\".into()
            } else {
                let mut p = String::from("\\");
                for (j, s) in node.segs.iter().enumerate() {
                    if j > 0 {
                        p.push('.');
                    }
                    p.push_str(core::str::from_utf8(s).unwrap_or("????"));
                }
                p
            };
            let uid = match obj(b"_UID") {
                Some(Obj::Int(v)) => Some(format!("{}", v)),
                Some(Obj::Str(s)) => Some(s.clone()),
                _ => None,
            };
            // _STR は UTF-16LE (0 まで: Linux の utf16s_to_utf8s)
            let desc = match obj(b"_STR") {
                Some(Obj::Buf(b)) => {
                    let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
                    Some(String::from_utf16_lossy(&u))
                }
                _ => None,
            };
            out.push(Dev {
                path,
                parent: up,
                name: format!("{}:{:02x}", hid, k),
                hid: n != 0 && obj(b"_HID").and_then(id_of).is_some(),
                ids,
                cids,
                uid,
                desc,
                adr: obj(b"_ADR").map(|o| int_of(Some(o)).unwrap_or(0)),
                sun: obj(b"_SUN").map(|o| int_of(Some(o)).unwrap_or(0)),
                hrv: obj(b"_HRV").map(|o| int_of(Some(o)).unwrap_or(0)),
                sta,
            });
            here = (out.len() - 1) as u16;
        }
        for &c in ns[n].children.iter().rev() {
            stack.push((c, here));
        }
    }
    out
}

// ---- /sys ----

fn dev(i: u16) -> Option<&'static Dev> {
    devs().get(i as usize)
}

/// /sys からのディレクトリ (devices/LNXSYSTM:00/LNXSYBUS:00/...)
fn dir(i: u16) -> Option<String> {
    let mut v = Vec::new();
    let mut k = i;
    loop {
        let d = dev(k)?;
        v.push(d.name.as_str());
        if k == 0 {
            break;
        }
        k = d.parent;
    }
    v.reverse();
    Some(format!("devices/{}", v.join("/")))
}

/// 装置 i のファイル f があるか (Linux の acpi_show_attr)
fn visible(d: &Dev, f: u8) -> bool {
    match FILES[f as usize] {
        "hid" | "modalias" => !d.ids.is_empty(),
        "cid" => d.cids.is_some(),
        "description" => d.desc.is_some(),
        "adr" => d.adr.is_some(),
        "uid" => d.uid.is_some(),
        "sun" => d.sun.is_some(),
        "hrv" => d.hrv.is_some(),
        "status" => d.sta.is_some(),
        _ => true,
    }
}

/// aios にある、装置 i にあたるもの (/sys からのパス。Linux の acpi_bind_one): ACPI0007 は cpuN (_UID が CPU の
/// 番号)、はじめの PNP0A08 か PNP0A03 は PCI の根、ほかは同じ名前の platform の装置
fn physical(i: u16) -> Vec<String> {
    let Some(d) = dev(i) else { return Vec::new() };
    let p = match d.ids.first().map_or("", |s| s.as_str()) {
        "ACPI0007" => d.uid.as_deref().and_then(|u| u.parse::<u16>().ok()).filter(|&c| cpu_node(c) == Some(i)).map(|c| format!("devices/system/cpu/cpu{}", c)),
        "PNP0A08" | "PNP0A03" => pci_dir().filter(|_| pci_node() == Some(i)),
        _ => crate::sysfs::plat_exists(&d.name).then(|| format!("devices/platform/{}", d.name)),
    };
    p.into_iter().collect()
}

/// ACPI の機械の PCI の根 (/sys/devices のすぐ下)
fn pci_dir() -> Option<String> {
    crate::pci::host().is_none().then(crate::pci::root_bus).flatten().map(|b| format!("devices/pci0000:{:02x}", b))
}

/// PCI の根の装置 (はじめの PNP0A08 か PNP0A03)
fn pci_node() -> Option<u16> {
    devs().iter().position(|d| d.ids.first().is_some_and(|h| h == "PNP0A08" || h == "PNP0A03")).map(|i| i as u16)
}

/// CPU n の装置 (ACPI0007 の _UID。CPU があるときだけ)
fn cpu_node(n: u16) -> Option<u16> {
    if n as usize >= crate::smp::online().max(1) {
        return None;
    }
    let uid = format!("{}", n);
    devs().iter().position(|d| d.ids.first().is_some_and(|h| h == "ACPI0007") && d.uid.as_ref() == Some(&uid)).map(|i| i as u16)
}

/// 名前が name の装置
fn named(name: &str) -> Option<u16> {
    devs().iter().position(|d| d.name == name).map(|i| i as u16)
}

/// scan handler (Linux の acpi_scan_attach_handler) がつかむ ID: PCI の根、PCI の割り込みの線、CPU、container、
/// メモリ、PNP のシステムの装置 (acpi_pnp)
const HANDLED: [&str; 11] = ["PNP0A03", "PNP0A08", "PNP0C0F", "ACPI0007", "LNXCPU", "ACPI0004", "PNP0A05", "PNP0A06", "PNP0C80", "PNP0C01", "PNP0C02"];

/// platform の装置になる装置 (Linux の acpi_default_enumeration: _HID があり、scan handler のないもの。名前空間の順)
fn plats() -> impl Iterator<Item = &'static Dev> {
    devs().iter().filter(|d| d.hid && !d.ids.iter().any(|i| HANDLED.contains(&i.as_str())))
}

/// platform の装置になる装置の数と、j 番目の名前と _HID (sysfs.rs の platform の装置の番号 PLAT_ACPI から)
pub fn plat_count() -> usize {
    if present() { plats().count() } else { 0 }
}

pub fn plat_dev(j: u8) -> Option<(&'static str, &'static str)> {
    if !present() {
        return None;
    }
    plats().nth(j as usize).map(|d| (d.name.as_str(), d.ids[0].as_str()))
}

/// 名前が name の装置の modalias (platform の装置の modalias と uevent: Linux の acpi_device_modalias)
pub fn modalias_of(name: &str) -> Option<String> {
    let d = dev(named(name)?)?;
    let mut s = String::from("acpi:");
    for id in &d.ids {
        s.push_str(id);
        s.push(':');
    }
    Some(s)
}

/// cpuN、PCI の根、platform の装置 name に firmware_node があるか
pub fn cpu_fw(n: u16) -> bool {
    present() && cpu_node(n).is_some()
}

pub fn pci_fw() -> bool {
    present() && pci_node().is_some_and(|i| !physical(i).is_empty())
}

pub fn plat_fw(name: &str) -> bool {
    present() && named(name).is_some()
}

pub fn is_dir(a: A) -> bool {
    matches!(a, A::Dev(_) | A::Bus | A::Devs | A::Drivers)
}

pub fn ino(a: A) -> u64 {
    let (t, x, y): (u64, u64, u64) = match a {
        A::Dev(i) => (0, i as u64, 0),
        A::File(i, f) => (1, i as u64, f as u64),
        A::Link(i, l) => (2, i as u64, l as u64),
        A::Bus => (3, 0, 0),
        A::Devs => (4, 0, 0),
        A::Drivers => (5, 0, 0),
        A::BusUevent => (6, 0, 0),
        A::BusLink(i) => (7, i as u64, 0),
        A::FwCpu(n) => (8, n as u64, 0),
        A::FwPci => (9, 0, 0),
        A::FwPlat(k) => (10, k as u64, 0),
    };
    1 << 55 | t << 40 | x << 8 | y
}

pub fn parent(a: A) -> Up {
    Up::A(match a {
        A::Dev(0) => return Up::Devices,
        A::Dev(i) => A::Dev(dev(i).map_or(0, |d| d.parent)),
        A::File(i, _) | A::Link(i, _) => A::Dev(i),
        A::Bus => return Up::Bus,
        A::Devs | A::Drivers | A::BusUevent => A::Bus,
        A::BusLink(_) => A::Devs,
        A::FwCpu(n) => return Up::Cpu(n),
        A::FwPci => return Up::PciRoot,
        A::FwPlat(k) => return Up::Plat(k),
    })
}

pub fn link(a: A) -> Option<String> {
    let rel = crate::sysfs::rel;
    match a {
        A::Link(i, 0) => Some(rel(&dir(i)?, "bus/acpi")),
        A::Link(i, l) => Some(rel(&dir(i)?, physical(i).get(l as usize - 1)?)),
        A::BusLink(i) => Some(rel("bus/acpi/devices", &dir(i)?)),
        A::FwCpu(n) => Some(rel(&format!("devices/system/cpu/cpu{}", n), &dir(cpu_node(n)?)?)),
        A::FwPci => Some(rel(&pci_dir()?, &dir(pci_node()?)?)),
        A::FwPlat(k) => {
            let name = crate::sysfs::plat_name(k)?;
            Some(rel(&format!("devices/platform/{}", name), &dir(named(&name)?)?))
        }
        _ => None,
    }
}

pub fn mode(a: A) -> u32 {
    match a {
        A::File(_, F_UEVENT) => 0o644,
        A::BusUevent => 0o200,
        _ => 0o444,
    }
}

pub fn children(a: A) -> Vec<(String, A)> {
    let mut v: Vec<(String, A)> = Vec::new();
    match a {
        A::Dev(i) => {
            let Some(d) = dev(i) else { return v };
            for (f, name) in FILES.iter().enumerate() {
                if visible(d, f as u8) {
                    v.push((String::from(*name), A::File(i, f as u8)));
                }
            }
            v.push(("subsystem".into(), A::Link(i, 0)));
            for (k, _) in physical(i).iter().enumerate() {
                let name = if k == 0 { String::from("physical_node") } else { format!("physical_node{}", k) };
                v.push((name, A::Link(i, k as u8 + 1)));
            }
            for (c, cd) in devs().iter().enumerate() {
                if c != 0 && cd.parent == i {
                    v.push((cd.name.clone(), A::Dev(c as u16)));
                }
            }
        }
        A::Bus => {
            v.push(("devices".into(), A::Devs));
            v.push(("drivers".into(), A::Drivers));
            v.push(("uevent".into(), A::BusUevent));
        }
        A::Devs => {
            for (c, cd) in devs().iter().enumerate() {
                v.push((cd.name.clone(), A::BusLink(c as u16)));
            }
        }
        _ => {}
    }
    v
}

pub fn lookup(a: A, name: &str) -> Result<A, i64> {
    children(a).into_iter().find(|c| c.0 == name).map(|c| c.1).ok_or(-ENOENT)
}

pub fn read(a: A) -> Result<Vec<u8>, i64> {
    let A::File(i, f) = a else { return Err(-EINVAL) };
    let d = dev(i).ok_or(-ENOENT)?;
    let modalias = || modalias_of(&d.name).unwrap_or_default();
    let s = match FILES[f as usize] {
        "path" => format!("{}\n", d.path),
        "hid" => format!("{}\n", d.ids.first().ok_or(-ENOENT)?),
        "cid" => format!("{}\n", d.cids.as_deref().unwrap_or(&[]).join(",")),
        "modalias" => format!("{}\n", modalias()),
        "description" => format!("{}\n", d.desc.as_deref().unwrap_or("")),
        "adr" => match d.adr.unwrap_or(0) {
            v if v > u32::MAX as u64 => format!("0x{:016x}\n", v),
            v => format!("0x{:08x}\n", v),
        },
        "uid" => format!("{}\n", d.uid.as_deref().unwrap_or("")),
        "sun" => format!("{}\n", d.sun.unwrap_or(0)),
        "hrv" => format!("{}\n", d.hrv.unwrap_or(0)),
        "status" => format!("{}\n", d.sta.unwrap_or(0)),
        _ if d.ids.is_empty() => String::new(),
        _ => format!("MODALIAS={}\n", modalias()),
    };
    Ok(s.into_bytes())
}

const EACCES: i64 = 13;

/// uevent に書くのは受けるだけ (知らせは出さない)
pub fn write(a: A, b: &[u8]) -> Result<usize, i64> {
    match a {
        A::File(_, F_UEVENT) | A::BusUevent => Ok(b.len()),
        _ => Err(-EACCES),
    }
}
