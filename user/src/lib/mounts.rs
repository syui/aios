// ファイルシステムをつける、外す: mount、umount、blkid (bin/mount.rs) が使う
#![allow(dead_code)]
//   装置は /dev/X か、UUID= LABEL= PARTUUID= PARTLABEL= (と、同じものを言う /dev/disk/by-uuid/X など)。ディスクの名前 (sda、sdb) は
//   つながった順で変わるので、/etc/fstab には UUID= で書く
//   種類を言わなければ、装置の頭を読んで決める (aios がマウントできる ext4、ext3、ext2、vfat、ntfs3)
use std::ffi::CString;
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, FileTypeExt};
use std::path::Path;

pub const FSTAB: &str = "/etc/fstab";
pub const MOUNTS: &str = "/proc/self/mounts";

/// /etc/fstab と /proc/self/mounts の 1 行
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub dev: String,
    pub dir: String,
    pub kind: String,
    pub opts: String,
}

impl Entry {
    pub fn has(&self, opt: &str) -> bool {
        self.opts.split(',').any(|o| o == opt)
    }
}

/// どちらのファイルも同じ形 (空白は \040 のように書いてある)
pub fn parse(text: &str) -> Vec<Entry> {
    let line = |l: &str| {
        let f: Vec<String> = l.split_whitespace().map(unescape).collect();
        let [dev, dir, kind, rest @ ..] = &f[..] else { return None };
        let opts = rest.first().cloned().unwrap_or_else(|| "defaults".into());
        (!dev.starts_with('#')).then(|| Entry { dev: dev.clone(), dir: dir.clone(), kind: kind.clone(), opts })
    };
    text.lines().filter_map(line).collect()
}

pub fn read(file: &str) -> Vec<Entry> {
    parse(&fs::read_to_string(file).unwrap_or_default())
}

fn unescape(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        let oct = b.get(i + 1..i + 4).filter(|o| b[i] == b'\\' && o.iter().all(|c| (b'0'..b'8').contains(c)));
        out.push(oct.map_or(b[i], |o| o.iter().fold(0u8, |n, c| n.wrapping_mul(8) + (c - b'0'))));
        i += if oct.is_some() { 4 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 装置の中身: 種類、UUID、名前
#[derive(Debug, Default, PartialEq)]
pub struct Id {
    pub kind: &'static str,
    pub uuid: String,
    pub label: String,
}

pub fn probe(dev: &str) -> io::Result<Option<Id>> {
    let mut b = [0u8; 4096];
    let n = File::open(dev)?.read_at(&mut b, 0)?;
    Ok(if n == b.len() { identify(&b) } else { None })
}

/// 頭の 4 KiB から
fn identify(b: &[u8; 4096]) -> Option<Id> {
    let hex = |b: &[u8]| b.iter().map(|x| format!("{:02x}", x)).collect::<String>();
    let text = |b: &[u8]| String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap_or(&[])).trim_end().to_string();
    let dashes = |h: String| format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]);
    let sb = &b[1024..];
    if sb[56..58] == [0x53, 0xef] {
        let word = |at: usize| u32::from_le_bytes([sb[at], sb[at + 1], sb[at + 2], sb[at + 3]]);
        // ext3 にない機能があれば ext4、ジャーナルがあれば ext3 (Linux の blkid と同じ)
        let new = word(96) & !(2 | 4 | 0x10) != 0 || word(100) & !7 != 0;
        let kind = if new { "ext4" } else if word(92) & 4 != 0 { "ext3" } else { "ext2" };
        return Some(Id { kind, uuid: dashes(hex(&sb[104..120])), label: text(&sb[120..136]) });
    }
    if b[4086..] == *b"SWAPSPACE2" {
        return Some(Id { kind: "swap", uuid: dashes(hex(&b[1036..1052])), label: text(&b[1052..1068]) });
    }
    if b[3..11] == *b"NTFS    " {
        return Some(Id { kind: "ntfs3", uuid: format!("{:016X}", u64::from_le_bytes(b[72..80].try_into().ok()?)), label: String::new() });
    }
    let fat = [(82, 67), (54, 39)].into_iter().find(|&(at, _)| b[at..at + 3] == *b"FAT").filter(|_| b[510..512] == [0x55, 0xaa])?.1;
    let label = text(&b[fat + 4..fat + 15]);
    Some(Id { kind: "vfat", uuid: format!("{:02X}{:02X}-{:02X}{:02X}", b[fat + 3], b[fat + 2], b[fat + 1], b[fat]), label: if label == "NO NAME" { String::new() } else { label } })
}

/// ブロック装置の名前 (/dev にあるもの。つないでいない loop は、読めないので、だれも選ばない)
pub fn devices() -> Vec<String> {
    let all = fs::read_dir("/dev").into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_block_device()));
    let mut v: Vec<String> = all.map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// 区画の表にある名前 (PARTUUID、PARTNAME)
pub fn part(name: &str, key: &str) -> Option<String> {
    let u = fs::read_to_string(format!("/sys/class/block/{}/uevent", name)).ok()?;
    u.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(String::from)
}

/// UUID=X などの (名前, 値)
fn tag(spec: &str) -> Option<(&str, &str)> {
    const TAGS: [(&str, &str); 4] = [("UUID", "/dev/disk/by-uuid/"), ("LABEL", "/dev/disk/by-label/"), ("PARTUUID", "/dev/disk/by-partuuid/"), ("PARTLABEL", "/dev/disk/by-partlabel/")];
    TAGS.iter().find_map(|&(t, dir)| Some((t, spec.strip_prefix(t).and_then(|s| s.strip_prefix('=')).or(spec.strip_prefix(dir))?.trim_matches('"'))))
}

/// 装置の名前。2 つが同じ UUID (写したディスク) なら、どちらとも決めない
pub fn resolve(spec: &str) -> Result<String, String> {
    let Some((tag, want)) = tag(spec) else { return Ok(spec.into()) };
    let is = |n: &String| match tag {
        "PARTUUID" => part(n, "PARTUUID").is_some_and(|v| v.eq_ignore_ascii_case(want)),
        "PARTLABEL" => part(n, "PARTNAME").is_some_and(|v| v == want),
        _ => probe(&format!("/dev/{}", n)).ok().flatten().is_some_and(|i| if tag == "UUID" { i.uuid.eq_ignore_ascii_case(want) } else { i.label == want }),
    };
    let mut hit: Vec<String> = devices().into_iter().filter(is).collect();
    match hit.len() {
        0 => Err(format!("{}: no such device", spec)),
        1 => Ok(format!("/dev/{}", hit.remove(0))),
        _ => Err(format!("{}: more than one device has it: {}", spec, hit.join(" "))),
    }
}

/// オプションの字ごとの、立てる印と、下ろす印
const FLAGS: [(&str, u64, u64); 27] = [
    ("ro", libc::MS_RDONLY, 0),
    ("rw", 0, libc::MS_RDONLY),
    ("nosuid", libc::MS_NOSUID, 0),
    ("suid", 0, libc::MS_NOSUID),
    ("nodev", libc::MS_NODEV, 0),
    ("dev", 0, libc::MS_NODEV),
    ("noexec", libc::MS_NOEXEC, 0),
    ("exec", 0, libc::MS_NOEXEC),
    ("sync", libc::MS_SYNCHRONOUS, 0),
    ("async", 0, libc::MS_SYNCHRONOUS),
    ("dirsync", libc::MS_DIRSYNC, 0),
    ("remount", libc::MS_REMOUNT, 0),
    ("bind", libc::MS_BIND, 0),
    ("rbind", libc::MS_BIND | libc::MS_REC, 0),
    ("noatime", libc::MS_NOATIME, libc::MS_RELATIME | libc::MS_STRICTATIME),
    ("atime", 0, libc::MS_NOATIME),
    ("nodiratime", libc::MS_NODIRATIME, 0),
    ("diratime", 0, libc::MS_NODIRATIME),
    ("relatime", libc::MS_RELATIME, libc::MS_NOATIME | libc::MS_STRICTATIME),
    ("norelatime", 0, libc::MS_RELATIME),
    ("strictatime", libc::MS_STRICTATIME, libc::MS_NOATIME | libc::MS_RELATIME),
    ("nostrictatime", 0, libc::MS_STRICTATIME),
    ("lazytime", LAZYTIME, 0),
    ("nolazytime", 0, LAZYTIME),
    ("nosymfollow", NOSYMFOLLOW, 0),
    ("symfollow", 0, NOSYMFOLLOW),
    ("silent", libc::MS_SILENT, 0),
];
const LAZYTIME: u64 = 1 << 25;
const NOSYMFOLLOW: u64 = 1 << 8;

/// オプションを、mount(2) の印と、ファイルシステムに渡すものに。mount だけが見るもの (nofail など) は落とす
pub fn flags(opts: &str) -> (u64, String) {
    const OURS: [&str; 10] = ["defaults", "auto", "noauto", "nofail", "user", "nouser", "users", "owner", "_netdev", "loop"];
    let (mut set, mut data) = (0, Vec::new());
    for o in opts.split(',').filter(|o| !o.is_empty()) {
        match FLAGS.iter().find(|f| f.0 == o) {
            Some(f) => set = set & !f.2 | f.1,
            None if OURS.contains(&o) || ["x-", "X-", "comment="].iter().any(|p| o.starts_with(p)) => {}
            None => data.push(o),
        }
    }
    (set, data.join(","))
}

/// mount(2)
fn call(dev: &str, dir: &str, kind: &str, flags: u64, data: &str) -> io::Result<()> {
    let c = |s: &str| CString::new(s).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL));
    let (dev, dir, kind, data) = (c(dev)?, c(dir)?, c(kind)?, c(data)?);
    match unsafe { libc::mount(dev.as_ptr(), dir.as_ptr(), kind.as_ptr(), flags as _, data.as_ptr().cast()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// マウントする (bind と remount も)。知らせること (書けないので読むだけにした) があれば、それを
pub fn mount(e: &Entry) -> Result<Option<String>, String> {
    let (set, data) = flags(&e.opts);
    let bad = |x: io::Error, kind: &str| {
        let what = match x.raw_os_error() {
            Some(libc::ENODEV) => format!("this kernel has no file system called {}", kind),
            Some(libc::EINVAL) => "wrong type, a bad option or a broken file system (see dmesg)".into(),
            Some(libc::EBUSY) => format!("{} is already mounted or in use", e.dev),
            Some(libc::ENOTBLK) => format!("{} is not a block device", e.dev),
            Some(libc::ENOENT | libc::ENOTDIR) if !Path::new(&e.dir).is_dir() => "no such directory to mount on".into(),
            Some(libc::ENOENT | libc::ENXIO) => format!("no such device: {}", e.dev),
            Some(libc::EUCLEAN) => format!("the file system on {} is broken: e2fsck it (see dmesg)", e.dev),
            Some(libc::EPERM) => "only root can do that".into(),
            _ => x.to_string(),
        };
        format!("{}: {}", e.dir, what)
    };
    if set & (libc::MS_REMOUNT | libc::MS_BIND) != 0 {
        let again = set & !(libc::MS_BIND | libc::MS_REC | libc::MS_REMOUNT);
        call(&e.dev, &e.dir, "none", if set & libc::MS_REMOUNT != 0 { set } else { set & (libc::MS_BIND | libc::MS_REC) }, &data).map_err(|x| bad(x, "none"))?;
        // bind した口の印 (ro など) は、つけたあとで
        if set & libc::MS_REMOUNT == 0 && again != 0 {
            call("none", &e.dir, "none", libc::MS_REMOUNT | libc::MS_BIND | again, "").map_err(|x| bad(x, "none"))?;
        }
        return Ok(None);
    }
    let nodev = fs::read_to_string("/proc/filesystems").unwrap_or_default().lines().any(|l| l.strip_prefix("nodev\t") == Some(&e.kind));
    if nodev || e.kind.starts_with("fuse.") {
        return call(&e.dev, &e.dir, &e.kind, set, &data).map(|_| None).map_err(|x| bad(x, &e.kind));
    }
    let mut dev = resolve(&e.dev).map_err(|x| format!("{}: {}", e.dir, x))?;
    let meta = fs::metadata(&dev).map_err(|x| format!("{}: {}: {}", e.dir, dev, x))?;
    let mut set = set;
    // ファイルなら loop に (マウントが外れると、loop も外れる)。口は、マウントするまで閉じない
    let mut held = None;
    if !meta.file_type().is_block_device() {
        if !meta.is_file() {
            return Err(format!("{}: {} is not a block device", e.dir, dev));
        }
        let (name, f, ro) = attach(&dev, set & libc::MS_RDONLY != 0).map_err(|x| format!("{}: loop for {}: {}", e.dir, dev, x))?;
        (dev, held) = (name, Some(f));
        set |= if ro { libc::MS_RDONLY } else { 0 };
    }
    let kind = match e.kind.as_str() {
        "auto" | "" => probe(&dev).map_err(|x| format!("{}: {}: {}", e.dir, dev, x))?.ok_or_else(|| format!("{}: {}: no file system that aios can mount", e.dir, e.dev))?.kind.to_string(),
        "swap" => return Err(format!("{}: {} is swap: use swapon", e.dir, e.dev)),
        k => k.to_string(),
    };
    let r = match call(&dev, &e.dir, &kind, set, &data) {
        // 書けない装置: ro と言っていなくても、読むだけで (Linux の mount と同じ)
        Err(x) if matches!(x.raw_os_error(), Some(libc::EROFS | libc::EACCES)) && set & libc::MS_RDONLY == 0 && !e.has("rw") => {
            call(&dev, &e.dir, &kind, set | libc::MS_RDONLY, &data).map(|_| Some(format!("{}: {} is write-protected: mounted read-only", e.dir, e.dev)))
        }
        r => r.map(|_| None),
    };
    drop(held);
    r.map_err(|x| bad(x, &kind))
}

/// マウントを、べつのところへ動かす
pub fn move_to(from: &str, to: &str) -> Result<(), String> {
    call(from, to, "none", libc::MS_MOVE, "").map_err(|x| format!("{}: {}", from, x))
}

/// つけられなかったところに置くもの (/proc/mounts の装置の欄)
pub const MISSING: &str = "missing";

/// dir にいま見えているのが、つけられなかった印 (guard) か
pub fn missing(now: &[Entry], dir: &str) -> bool {
    now.iter().rev().find(|m| m.dir == dir).is_some_and(|m| m.dev == MISSING)
}

/// ディスクをつけられなかった dir を、空の読むだけにする: サービスが、ディスクがないと知らずに、下のルートのディスクに新しく作りはじめない
pub fn guard(dir: &str) -> Result<(), String> {
    call(MISSING, dir, "tmpfs", libc::MS_RDONLY, "size=4k,mode=555").map_err(|x| format!("{}: {}", dir, x))
}

/// つけられるか (装置か、ディスクの像のファイルが、もうあるか)
pub fn ready(e: &Entry) -> bool {
    match tag(&e.dev) {
        Some(_) => !resolve(&e.dev).is_err_and(|x| x.ends_with("no such device")),
        None => !e.dev.starts_with('/') || File::open(&e.dev).is_ok(),
    }
}

/// 待てば出てくるかもしれないもの (装置) か
pub fn device(e: &Entry) -> bool {
    tag(&e.dev).is_some() || e.dev.starts_with("/dev/")
}

/// ファイルを空いている loop に: (名前, 口, 読むだけか)
fn attach(file: &str, ro: bool) -> io::Result<(String, File, bool)> {
    const LOOP_CTL_GET_FREE: u64 = 0x4c82;
    const LOOP_CONFIGURE: u64 = 0x4c0a;
    const READ_ONLY: u32 = 1;
    const AUTOCLEAR: u32 = 4;
    let open = |p: &str, w: bool| fs::OpenOptions::new().read(true).write(w).open(p);
    let (back, ro) = match open(file, !ro) {
        Ok(f) => (f, ro),
        Err(x) if ro || !matches!(x.raw_os_error(), Some(libc::EROFS | libc::EACCES | libc::EPERM)) => return Err(x),
        Err(_) => (open(file, false)?, true),
    };
    let ctl = open("/dev/loop-control", true)?;
    loop {
        let n = unsafe { libc::ioctl(ctl.as_raw_fd(), LOOP_CTL_GET_FREE as _) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let name = format!("/dev/loop{}", n);
        let dev = open(&name, !ro)?;
        // struct loop_config: fd、ブロックの大きさ、struct loop_info64 (lo_flags は 52、lo_file_name は 56)、あき
        let mut c = [0u8; 304];
        c[..4].copy_from_slice(&back.as_raw_fd().to_ne_bytes());
        c[8 + 52..8 + 56].copy_from_slice(&(AUTOCLEAR | if ro { READ_ONLY } else { 0 }).to_ne_bytes());
        let k = file.len().min(63);
        c[8 + 56..8 + 56 + k].copy_from_slice(&file.as_bytes()[..k]);
        if unsafe { libc::ioctl(dev.as_raw_fd(), LOOP_CONFIGURE as _, c.as_ptr()) } == 0 {
            return Ok((name, dev, ro));
        }
        let x = io::Error::last_os_error();
        // ほかの人が先に取った
        if x.raw_os_error() != Some(libc::EBUSY) {
            return Err(x);
        }
    }
}

/// 外す
pub fn umount(dir: &str, flags: i32) -> Result<(), String> {
    let c = CString::new(dir).map_err(|x| x.to_string())?;
    if unsafe { libc::umount2(c.as_ptr(), flags | libc::UMOUNT_NOFOLLOW) } == 0 {
        return Ok(());
    }
    let x = io::Error::last_os_error();
    Err(match x.raw_os_error() {
        Some(libc::EBUSY) => format!("{}: in use{}", dir, users(dir)),
        Some(libc::EINVAL) => format!("{}: not mounted", dir),
        Some(libc::EPERM) => format!("{}: only root can do that", dir),
        _ => format!("{}: {}", dir, x),
    })
}

/// 使っているもの: 中につけたマウントか、プロセス (見えるものだけ)
fn users(dir: &str) -> String {
    let inside = |p: &Path| p.starts_with(dir);
    let below: Vec<String> = read(MOUNTS).into_iter().filter(|m| m.dir != dir && inside(Path::new(&m.dir))).map(|m| m.dir).collect();
    if !below.is_empty() {
        return format!(" by the mounts below it: {} (umount -R)", below.join(" "));
    }
    let mut who = Vec::new();
    for p in fs::read_dir("/proc").into_iter().flatten().flatten().map(|e| e.path()) {
        let Some(pid) = p.file_name().and_then(|n| n.to_str()).filter(|n| n.bytes().all(|c| c.is_ascii_digit())) else { continue };
        let fds = fs::read_dir(p.join("fd")).into_iter().flatten().flatten().map(|e| e.path());
        let hit = ["cwd", "root", "exe"].iter().map(|n| p.join(n)).chain(fds).find_map(|l| fs::read_link(l).ok().filter(|t| inside(t)));
        if let Some(t) = hit {
            who.push(format!("{} {} ({})", pid, fs::read_to_string(p.join("comm")).unwrap_or_default().trim(), t.display()));
        }
    }
    let swaps = fs::read_to_string("/proc/swaps").unwrap_or_default();
    who.extend(swaps.lines().filter_map(|l| l.split_whitespace().next()).filter(|s| inside(Path::new(s))).map(|s| format!("swap {}", s)));
    if who.is_empty() { String::new() } else { format!(" by {}", who.join(", ")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fstab() {
        let v = parse("# a comment\n\nUUID=ab  /my\\040data ext4 ro,nofail 0 2\n/dev/vda3 none swap\nbroken line\n");
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].dir.as_str(), v[0].has("nofail"), v[0].has("fail")), ("/my data", true, false));
        assert_eq!(v[1].opts, "defaults");
        assert_eq!(unescape("a\\134b\\"), "a\\b\\");
    }

    #[test]
    fn options() {
        assert_eq!(flags("defaults,ro,nofail,x-a.b=1,errors=remount-ro,noload"), (libc::MS_RDONLY, "errors=remount-ro,noload".into()));
        assert_eq!(flags("ro,noexec,rw,relatime,noatime"), (libc::MS_NOEXEC | libc::MS_NOATIME, String::new()));
    }

    #[test]
    fn tags() {
        assert_eq!(tag("UUID=\"1-2\""), Some(("UUID", "1-2")));
        assert_eq!(tag("/dev/disk/by-partuuid/x"), Some(("PARTUUID", "x")));
        assert_eq!(tag("/dev/sda1"), None);
    }

    #[test]
    fn kinds() {
        let mut b = [0u8; 4096];
        assert_eq!(identify(&b), None);
        b[1080..1082].copy_from_slice(&[0x53, 0xef]);
        for i in 0..16 {
            b[1128 + i] = i as u8;
        }
        b[1144..1148].copy_from_slice(b"data");
        let i = identify(&b).unwrap();
        assert_eq!((i.kind, i.uuid.as_str(), i.label.as_str()), ("ext2", "00010203-0405-0607-0809-0a0b0c0d0e0f", "data"));
        b[1116] = 4;
        assert_eq!(identify(&b).unwrap().kind, "ext3");
        b[1120] = 0x40;
        assert_eq!(identify(&b).unwrap().kind, "ext4");
        let mut b = [0u8; 4096];
        b[510..512].copy_from_slice(&[0x55, 0xaa]);
        b[82..87].copy_from_slice(b"FAT32");
        b[67..71].copy_from_slice(&[0x78, 0x56, 0x34, 0x12]);
        b[71..82].copy_from_slice(b"EFI        ");
        let i = identify(&b).unwrap();
        assert_eq!((i.kind, i.uuid.as_str(), i.label.as_str()), ("vfat", "1234-5678", "EFI"));
    }
}
