// aibox の部屋: 自分の根と家を持つ、残る砂場 (machinectl と systemd-nspawn のようなもの。root も docker もいらない)
//   置き場: $XDG_DATA_HOME/ai.syui.os/box/NAME (なければ ~/.local/share/ai.syui.os/box/NAME)
//     root/      部屋の根 (aios の base か、--image のもの。持ち主は自分)
//     room.json  もとの image、環境、シェル、-b のパスなど
//     run        動いているあいだ、見はり役が fcntl でロックする。その持ち主が見はり役 (カーネルに聞く。書いた番号は信じない)
//     lock       入る、複製する、消す、終わる、を 1 つずつに
//   動かしかた: はじめの shell が「aibox --room-init」を環境なしで起こし、それが namespace (user、mnt、pid、uts、ipc、--no-net なら
//   net) を作って、根を pivot_root で入れかえる。外の / は外れるので、中からは -b のもののほか、外のファイルへの道がない。
//   その子が部屋の 1 番で、孤児をひきとる。namespace を作ったほうは外に残って、見はり役になる (部屋からは見えない): run と
//   lock を持ち、部屋にほかにだれもいなくなれば終わらせる (うしろで動くものがあれば、端末を閉じても残る)。
//   shell は setns で入り、外の環境と開いている口をひきつがない。端末も新しく作って、外の端末とのあいだは aibox が運ぶ
//   (外の端末の口を渡すと、部屋に残ったものが、あとから外の打鍵を読める)。中では uid 0 に見える (本当は外の自分のまま。ap -S が使える)
//   端末を開くところ (aibox use): $XDG_RUNTIME_DIR/aibox.use に名前。なければ外。起動しなおすと外にもどる。aiterm は、これが
//   あれば「aibox term」を動かす。部屋に入れないときは、わけを言って終わる (だまって外で開かない)
use crate::{add_pts, cstr, end_as, find_image, lo_up, mount, ocistore, place, read_only, seccomp};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub type R<T> = Result<T, String>;

/// 部屋のもと (--image がなければ): いまのパッケージの base
const BASE: &str = r#"{"name":"aios","packages":["base"],"install":true,"config":{"Env":["PATH=/usr/local/sbin:/usr/local/bin:/usr/bin:/opt/c/bin"],"Cmd":["/usr/bin/aish"]}}"#;
/// 見はり役が、部屋にだれかいるかを見なおす間 (ms)
const LOOK_MS: i64 = 10_000;

fn at<E: std::fmt::Display>(what: impl std::fmt::Display) -> impl FnOnce(E) -> String {
    move |e| format!("{what}: {e}")
}

fn os(what: &str) -> String {
    format!("{what}: {}", io::Error::last_os_error())
}

// ---- 置き場 ----

pub fn base() -> PathBuf {
    place::data("box")
}

/// aiwm と同じ置き場 (ssh で入ったときは環境にないので、決まったところを)
pub fn runtime() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).map_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })), PathBuf::from)
}

fn dir(name: &str) -> PathBuf {
    base().join(name)
}

/// 名前は、そのままホスト名になる
fn valid(name: &str) -> R<()> {
    let ok = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    if name.is_empty() || name.len() > 32 || !name.bytes().all(ok) || name.starts_with('-') || name.ends_with('-') {
        return Err(format!("{name:?}: a room's name is a-z, 0-9 and -, up to 32"));
    }
    Ok(())
}

pub fn unused(name: &str) -> R<()> {
    valid(name)?;
    if fs::symlink_metadata(dir(name)).is_ok() { Err(format!("{name}: there is a room with this name already")) } else { Ok(()) }
}

fn known(name: &str) -> R<PathBuf> {
    valid(name)?;
    let d = dir(name);
    if d.join("room.json").is_file() { Ok(d) } else { Err(format!("{name}: no such room (aibox ls)")) }
}

pub fn names() -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(base()).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| known(n).is_ok()).collect();
    v.sort();
    v
}

/// 作っているとちゅうのもの (.NAME.new-PID で、その PID がまだいる)
pub fn making() -> Option<String> {
    fs::read_dir(base()).into_iter().flatten().flatten().find_map(|e| {
        let n = e.file_name().into_string().ok()?;
        let (name, pid) = n.strip_prefix('.')?.rsplit_once(".new-")?;
        (unsafe { libc::kill(pid.parse().ok()?, 0) } == 0).then(|| name.to_string())
    })
}

// ---- 動いているか、だれかがさわっているか ----

fn open_rw(p: &Path) -> R<File> {
    fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(p).map_err(at(p.display()))
}

fn flock(f: &File, op: i32) -> bool {
    loop {
        if unsafe { libc::flock(f.as_raw_fd(), op) } == 0 {
            return true;
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return false;
        }
    }
}

/// ほかの shell や clone や rm が終わるのを待って、部屋をひとりじめする (落とすとほどける)
fn lock(d: &Path) -> R<File> {
    let f = open_rw(&d.join("lock"))?;
    if flock(&f, libc::LOCK_EX) { Ok(f) } else { Err(os("lock")) }
}

fn record(f: &File, cmd: i32) -> Option<libc::flock> {
    let mut l: libc::flock = unsafe { std::mem::zeroed() };
    l.l_type = libc::F_WRLCK as _;
    (unsafe { libc::fcntl(f.as_raw_fd(), cmd, &mut l) } == 0).then_some(l)
}

/// 部屋の見はり役。動いていなければ None
fn pid_of(d: &Path) -> Option<i32> {
    let f = File::open(d.join("run")).ok()?;
    record(&f, libc::F_GETLK).filter(|l| l.l_type == libc::F_WRLCK as i16 && l.l_pid > 1).map(|l| l.l_pid)
}

pub fn running(name: &str) -> bool {
    pid_of(&dir(name)).is_some()
}

// ---- 作る、複製する、消す ----

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// とちゅうのディレクトリ。できあがったら名前をつけ、とちゅうでやめたら消す
struct Draft(PathBuf);

impl Draft {
    fn new(name: &str) -> R<Draft> {
        unused(name)?;
        let b = base();
        fs::create_dir_all(&b).map_err(at(b.display()))?;
        fs::set_permissions(&b, fs::Permissions::from_mode(0o700)).map_err(at(b.display()))?;
        // 前に、とちゅうで落ちたもの
        for e in fs::read_dir(&b).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let pid = n.strip_prefix('.').and_then(|n| n.rsplit_once(".new-").or_else(|| n.rsplit_once(".gone-"))).and_then(|(_, p)| p.parse::<i32>().ok());
            if pid.is_some_and(|p| unsafe { libc::kill(p, 0) } != 0) {
                let _ = ocistore::remove_all(&e.path());
            }
        }
        let d = b.join(format!(".{name}.new-{}", std::process::id()));
        fs::create_dir(&d).map_err(at(d.display()))?;
        Ok(Draft(d))
    }

    fn done(self, name: &str, conf: &Value) -> R<()> {
        // 名前は、部屋の中のホスト名にも
        let root = self.0.join("root");
        for (f, text) in [("etc/hostname", format!("{name}\n")), ("etc/hosts", format!("127.0.0.1 localhost {name}\n::1 localhost {name}\n"))] {
            if let Some(p) = ocistore::path_in(&root, f) {
                fs::write(&p, text).map_err(at(f))?;
            }
        }
        fs::write(self.0.join("room.json"), serde_json::to_vec_pretty(conf).unwrap()).map_err(at("room.json"))?;
        fs::rename(&self.0, dir(name)).map_err(at(name))
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        let _ = ocistore::remove_all(&self.0);
    }
}

#[derive(Default)]
struct New {
    image: Option<String>,
    binds: Vec<(String, String, bool)>,
    no_net: bool,
    /// 中の uname の形 (aios か linux。既定は、--image なら linux、なければ aios)
    uname: Option<String>,
}

fn new(name: &str, o: &New) -> R<()> {
    unused(name)?;
    // 取れなければここで終わる (作りかけを残さない)
    let image = o.image.as_deref().map(find_image);
    let d = Draft::new(name)?;
    let root = d.0.join("root");
    let mut say = |s: &str| println!("{name}: {s}");
    let (conf, what) = match image {
        None => {
            say("making the system from the packages (aipkg image)");
            let (def, out) = (d.0.join("def.json"), d.0.join("oci"));
            fs::write(&def, BASE).map_err(at("def.json"))?;
            let r = Command::new("aipkg").args(["image", "-o"]).arg(&out).arg(&def).stdin(Stdio::null()).stdout(Stdio::null()).status().map_err(at("aipkg"))?;
            if !r.success() {
                return Err("aipkg image failed".into());
            }
            let l = ocistore::Layout { dir: out.clone() };
            let desc = ocistore::pick(&l.index()).ok_or("no image in index.json")?;
            let c = fill(&l, &desc, &root, &mut say)?;
            for p in [&def, &out] {
                ocistore::remove_all(p).map_err(at(p.display()))?;
            }
            (c, "aios".to_string())
        }
        Some((l, desc, full)) => (fill(&l, &desc, &root, &mut say)?, full),
    };
    let c = &conf["config"];
    let strs = |v: &Value| -> Vec<String> { v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default() };
    // シェル: /etc/passwd の root のもの、なければ image にあるもの
    let has = |p: &str| ocistore::path_in(&root, p).is_some_and(|p| p.is_file());
    let of_root = ocistore::path_in(&root, "etc/passwd").and_then(|p| fs::read_to_string(p).ok()).and_then(|t| t.lines().find(|l| l.starts_with("root:")).and_then(|l| l.rsplit(':').next().map(String::from)));
    let shell = of_root.into_iter().chain(["/bin/aish", "/bin/zsh", "/bin/bash", "/bin/sh"].map(String::from)).find(|s| has(s) && !s.ends_with("nologin") && !s.ends_with("false")).ok_or("no shell in this image")?;
    let conf = json!({
        "image": what,
        "version": c["Labels"]["org.opencontainers.image.version"].as_str().unwrap_or(""),
        "made": unix_now(),
        "env": strs(&c["Env"]),
        "shell": shell,
        "uname": o.uname.as_deref().unwrap_or(if o.image.is_none() { "aios" } else { "linux" }),
        "net": !o.no_net,
        "binds": o.binds,
    });
    d.done(name, &conf)
}

/// image の層を root にひろげて、その config を返す
fn fill(l: &ocistore::Layout, desc: &Value, root: &Path, say: &mut dyn FnMut(&str)) -> R<Value> {
    let (m, _) = ocistore::manifest(l, desc).map_err(|e| e.to_string())?;
    let cfg = l.read_json(m["config"]["digest"].as_str().ok_or("no config")?).map_err(|e| e.to_string())?;
    let mut last = String::new();
    ocistore::unpack(l, &m, &cfg, root, &mut |s| last = s.to_string()).map_err(at("unpack"))?;
    say(&format!("unpacked ({last})"));
    Ok(cfg)
}

/// 中身ごと写す (mode、時刻、シンボリックリンク、同じものを指すハードリンクもそのまま)
fn copy(from: &Path, to: &Path, seen: &mut HashMap<(u64, u64), PathBuf>) -> io::Result<()> {
    let m = fs::symlink_metadata(from)?;
    let kind = m.file_type();
    let times = || {
        let t = |s: i64, n: i64| libc::timespec { tv_sec: s as _, tv_nsec: n as _ };
        let v = [t(m.atime(), m.atime_nsec()), t(m.mtime(), m.mtime_nsec())];
        if let Ok(p) = std::ffi::CString::new(to.as_os_str().as_encoded_bytes()) {
            unsafe { libc::utimensat(libc::AT_FDCWD, p.as_ptr(), v.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
        }
    };
    if kind.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, to)?;
        times();
        return Ok(());
    }
    if m.nlink() > 1
        && !kind.is_dir()
        && let Some(p) = seen.get(&(m.dev(), m.ino()))
    {
        return fs::hard_link(p, to);
    }
    // 自分でも読めない mode のものは、写すあいだだけ読めるように
    let mode = m.permissions();
    let need = if kind.is_dir() { 0o500 } else { 0o400 };
    let shut = mode.mode() & need != need;
    if shut {
        fs::set_permissions(from, fs::Permissions::from_mode(mode.mode() | need))?;
    }
    let r: io::Result<()> = (|| {
        if kind.is_dir() {
            fs::create_dir(to)?;
            for e in fs::read_dir(from)? {
                let e = e?;
                copy(&e.path(), &to.join(e.file_name()), seen)?;
            }
        } else if kind.is_file() {
            fs::copy(from, to)?;
            if m.nlink() > 1 {
                seen.insert((m.dev(), m.ino()), to.to_path_buf());
            }
        }
        // ソケットと FIFO は写さない
        Ok(())
    })();
    if shut {
        let _ = fs::set_permissions(from, mode.clone());
    }
    r?;
    if kind.is_dir() || kind.is_file() {
        fs::set_permissions(to, mode)?;
        times();
    }
    Ok(())
}

fn clone(from: &str, name: &str) -> R<()> {
    let src = known(from)?;
    let _hold = lock(&src)?;
    if pid_of(&src).is_some() {
        return Err(format!("{from} is running: aibox stop {from}"));
    }
    let d = Draft::new(name)?;
    copy(&src.join("root"), &d.0.join("root"), &mut HashMap::new()).map_err(at("copy"))?;
    let mut conf = conf(&src)?;
    conf["made"] = json!(unix_now());
    d.done(name, &conf)
}

fn remove(name: &str) -> R<()> {
    let d = known(name)?;
    if chosen().as_deref() == Some(name) {
        return Err(format!("new terminals open in {name}: aibox use --none, first"));
    }
    let _hold = lock(&d)?;
    if pid_of(&d).is_some() {
        return Err(format!("{name} is running: aibox stop {name}"));
    }
    let gone = base().join(format!(".{name}.gone-{}", std::process::id()));
    fs::rename(&d, &gone).map_err(at(name))?;
    ocistore::remove_all(&gone).map_err(at(gone.display()))
}

fn conf(d: &Path) -> R<Value> {
    let p = d.join("room.json");
    serde_json::from_slice(&fs::read(&p).map_err(at(p.display()))?).map_err(at(p.display()))
}

// ---- 部屋を起こす ----

/// 部屋を起こして、見はり役の番号を返す。lock を持って呼ぶ
fn start(d: &Path) -> R<i32> {
    let me = crate::place::me().map_err(|e| e.to_string())?;
    // 環境なしで、場所はいまのディレクトリで: 1 番も同じ /proc/1/environ と cmdline になり、部屋の中から読める
    let mut c = Command::new(me);
    c.arg("--room-init").arg(d.file_name().unwrap_or_default()).env_clear().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).current_dir(d);
    let mut said = String::new();
    let _ = c.spawn().map_err(at("aibox"))?.stdout.take().unwrap().read_to_string(&mut said);
    match (said.trim(), pid_of(d)) {
        ("ok", Some(pid)) => Ok(pid),
        ("ok" | "", _) => Err("cannot start: it ended abruptly".into()),
        (e, _) => Err(format!("cannot start: {e}")),
    }
}

/// aibox --room-init NAME (部屋のディレクトリで): 標準出力に「ok」か、しくじったわけを書く
pub fn init(name: &str) {
    if let Err(e) = std::env::current_dir().map_err(|e| e.to_string()).and_then(|d| boot(&d, name)) {
        println!("{e}");
        std::process::exit(1);
    }
}

fn boot(d: &Path, name: &str) -> R<()> {
    let conf = conf(d)?;
    unsafe { libc::setsid() };
    let run = open_rw(&d.join("run"))?;
    let gate = open_rw(&d.join("lock"))?;

    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    if unsafe { libc::unshare(libc::CLONE_NEWUSER) } != 0 {
        return Err(os("user namespace"));
    }
    for (f, text) in [("uid_map", format!("0 {uid} 1\n")), ("setgroups", "deny".into()), ("gid_map", format!("0 {gid} 1\n"))] {
        fs::write(format!("/proc/self/{f}"), text).map_err(at(f))?;
    }
    if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
        return Err(os("mount namespace"));
    }
    let _ = mount(None, Path::new("/"), None, libc::MS_REC | libc::MS_PRIVATE);
    let root = d.join("root");
    let put = |r: io::Result<()>, what: &str| r.map_err(at(format!("mount {what}")));
    let text = root.display().to_string();
    put(mount(Some(&text), &root, None, libc::MS_BIND), "root")?;
    let inside = |p: &str| ocistore::path_in(&root, p).ok_or_else(|| format!("{p}: bad path"));
    // ここにマウントする。中にいたものがリンクにすりかえていたら、外のところをさしてしまうので、起こさない
    for p in ["dev", "proc", "run", "tmp"] {
        let t = root.join(p);
        match fs::symlink_metadata(&t) {
            Ok(m) if m.is_dir() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&t).map_err(at(p))?,
            _ => return Err(format!("/{p} in the room is not a directory")),
        }
    }

    // /dev は空の tmpfs に、いるものだけ (--image と同じ)。/tmp と /run は、部屋が終わると消える
    let dev = root.join("dev");
    put(mount(Some("tmpfs"), &dev, Some("tmpfs"), libc::MS_NOSUID | libc::MS_NOEXEC), "/dev")?;
    let _ = fs::set_permissions(&dev, fs::Permissions::from_mode(0o755));
    for n in ["null", "zero", "full", "random", "urandom", "tty"] {
        let h = format!("/dev/{n}");
        if Path::new(&h).exists() && fs::write(dev.join(n), b"").is_ok() {
            put(mount(Some(&h), &dev.join(n), None, libc::MS_BIND), &h)?;
        }
    }
    for (l, t) in [("fd", "/proc/self/fd"), ("stdin", "/proc/self/fd/0"), ("stdout", "/proc/self/fd/1"), ("stderr", "/proc/self/fd/2")] {
        let _ = std::os::unix::fs::symlink(t, dev.join(l));
    }
    if fs::create_dir(dev.join("shm")).is_ok() {
        let _ = fs::set_permissions(dev.join("shm"), fs::Permissions::from_mode(0o1777));
    }
    add_pts(&dev);
    for (p, mode) in [("tmp", 0o1777), ("run", 0o755)] {
        let t = root.join(p);
        put(mount(Some("tmpfs"), &t, Some("tmpfs"), libc::MS_NOSUID | libc::MS_NODEV), p)?;
        let _ = fs::set_permissions(&t, fs::Permissions::from_mode(mode));
    }
    // 名前を引くところだけ、外のものを読むだけで
    let resolv = inside("etc/resolv.conf")?;
    if conf["net"] != json!(false) && Path::new("/etc/resolv.conf").is_file() && resolv.is_file() {
        put(mount(Some("/etc/resolv.conf"), &resolv, None, libc::MS_BIND), "/etc/resolv.conf")?;
        put(read_only(&resolv), "/etc/resolv.conf")?;
    }
    for b in conf["binds"].as_array().into_iter().flatten() {
        let (h, p) = (b[0].as_str().unwrap_or(""), b[1].as_str().unwrap_or(""));
        let t = inside(p)?;
        let from = Path::new(h);
        if !from.exists() {
            return Err(format!("-b {h}: not found"));
        }
        if !t.exists() {
            let made = if from.is_dir() { fs::create_dir_all(&t) } else { t.parent().map_or(Ok(()), fs::create_dir_all).and_then(|_| fs::write(&t, b"")) };
            made.map_err(at(p))?;
        }
        put(mount(Some(h), &t, None, libc::MS_BIND | libc::MS_REC), p)?;
        if b[2] == json!(true) {
            put(read_only(&t), p)?;
        }
    }

    let mut ns = libc::CLONE_NEWPID | libc::CLONE_NEWUTS | libc::CLONE_NEWIPC;
    if conf["net"] == json!(false) {
        ns |= libc::CLONE_NEWNET;
    }
    if unsafe { libc::unshare(ns) } != 0 {
        return Err(os("unshare"));
    }
    if ns & libc::CLONE_NEWNET != 0 {
        lo_up();
    }
    unsafe { libc::sethostname(name.as_ptr().cast(), name.len()) };
    let _ = fs::write("/proc/sys/kernel/uname", conf["uname"].as_str().unwrap_or("aios"));

    // 1 番が根を入れかえおわるのを待つ
    let (mut heard, mut tell) = io::pipe().map_err(at("pipe"))?;
    let one = unsafe { libc::fork() };
    if one < 0 {
        return Err(os("fork"));
    }
    if one == 0 {
        // 見はり役が死んだら、部屋も終わる
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) };
        let r = turn(&root, &cstr(&text)).and_then(|_| restrict());
        let _ = writeln!(tell, "{}", r.as_ref().err().map_or("ok", |e| e));
        if r.is_err() {
            std::process::exit(1);
        }
        // 見はり役に答える口 (3) のほかは、外の口を何も持たない。それも、中から /proc/1/fd では開けない
        unsafe {
            libc::dup2(0, 1);
            libc::dup2(tell.as_raw_fd(), 3);
            libc::syscall(libc::SYS_close_range, 4u32, u32::MAX, 0u32);
            libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
            std::mem::forget(tell);
            first(File::from_raw_fd(3))
        }
    }
    drop(tell);
    let mut b = [0u8; 4096];
    let n = heard.read(&mut b).unwrap_or(0);
    match String::from_utf8_lossy(&b[..n]).trim_end() {
        "ok" => {}
        "" => return Err("the first process ended abruptly".into()),
        e => return Err(e.into()),
    }
    record(&run, libc::F_SETLK).ok_or_else(|| os("run"))?;
    println!("ok");
    unsafe { libc::dup2(0, 1) };
    watch(one, &gate, &mut heard)
}

/// 部屋の中でできなくすること (aibox CMD の砂場のものと、カーネルの記録、ほかの namespace に入ること)
fn restrict() -> R<()> {
    let deny: Vec<u32> = seccomp::DEFAULT_DENY.iter().chain(&["syslog", "setns"]).filter_map(|n| seccomp::number(n)).collect();
    unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
    seccomp::restrict(&deny, &[]).map_err(|e| e.to_string())
}

/// 外のプロセスやカーネルのようすが見えるもの。部屋と image の箱では空に見せる (音のほかは、カーネルが箱の /proc に出さない。古い
/// カーネルのために見る)
const HIDE: [&str; 6] = ["asound", "threads", "strace", "sysstat", "bkl", "ai"];

/// proc (マウントしたばかりの /proc) の HIDE の上に、空のものをかぶせる
pub fn hide(proc: &Path) -> R<()> {
    for h in HIDE {
        let p = proc.join(h);
        if p.is_dir() {
            mount(Some("tmpfs"), &p, Some("tmpfs"), libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC).map_err(at(h))?;
        } else if p.exists() {
            mount(Some("/dev/null"), &p, None, libc::MS_BIND).map_err(at(h))?;
        }
    }
    Ok(())
}

/// 部屋の 1 番: /proc をつけて、根を入れかえ、外の / を外す
fn turn(root: &Path, text: &std::ffi::CStr) -> R<()> {
    mount(Some("proc"), &root.join("proc"), Some("proc"), libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC).map_err(at("mount /proc"))?;
    hide(&root.join("proc"))?;
    // 外の / は、いったん /run (空の tmpfs) の下へ。(".", ".") にすると、aios では部屋の /proc と /dev もいっしょに外れる (todo の pivot-dot)
    let old = root.join("run/old");
    fs::create_dir(&old).map_err(at("/run/old"))?;
    if unsafe { libc::chdir(text.as_ptr()) } != 0 || unsafe { libc::syscall(libc::SYS_pivot_root, c".".as_ptr(), c"run/old".as_ptr()) } != 0 {
        return Err(os("pivot_root"));
    }
    if unsafe { libc::chdir(c"/".as_ptr()) } != 0 || unsafe { libc::umount2(c"/run/old".as_ptr(), libc::MNT_DETACH) } != 0 {
        return Err(os("umount the old /"));
    }
    fs::remove_dir("/run/old").map_err(at("/run/old"))
}

/// 部屋に、1 番のほかにだれもいない
fn alone() -> bool {
    fs::read_dir("/proc").is_ok_and(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit())).count() == 1)
}

/// どれかのシグナルか、ms まで待って、終わった子をひきとる
fn wait_for(sigs: &[i32], ms: i64) -> i32 {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for &s in sigs {
            libc::sigaddset(&mut set, s);
        }
        libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        let s = libc::sigtimedwait(&set, std::ptr::null_mut(), &libc::timespec { tv_sec: (ms / 1000) as _, tv_nsec: (ms % 1000 * 1_000_000) as _ });
        while libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) > 0 {}
        s
    }
}

/// 部屋の 1 番の仕事: 孤児をひきとり、USR1 で「だれもいないか」に答え、TERM (aibox stop) で中のものを終わらせて終わる
fn first(mut tell: File) -> ! {
    let sigs = [libc::SIGCHLD, libc::SIGTERM, libc::SIGUSR1];
    loop {
        match wait_for(&sigs, 60_000) {
            libc::SIGUSR1 => _ = tell.write_all(if alone() { b"y" } else { b"n" }),
            libc::SIGTERM => break,
            _ => {}
        }
    }
    // 開いている zsh や bash は TERM を無視し、ctrl-z で止めたものには届かないので、HUP と CONT も (systemd と同じ)
    for s in [libc::SIGTERM, libc::SIGHUP, libc::SIGCONT] {
        unsafe { libc::kill(-1, s) };
    }
    for _ in 0..30 {
        if alone() {
            break;
        }
        wait_for(&sigs, 100);
    }
    // 1 番が終わると、のこりはカーネルが終わらせる
    std::process::exit(0)
}

/// 見はり役の仕事: 部屋にだれもいなくなれば (shell が終わると USR1 が来る) 1 番を終わらせ、TERM は 1 番に渡す。
/// だれかいるかは、1 番に聞く (ここの /proc は、外のものも見える)
fn watch(one: i32, gate: &File, heard: &mut io::PipeReader) -> ! {
    let sigs = [libc::SIGCHLD, libc::SIGTERM, libc::SIGUSR1];
    let gone = || unsafe { libc::kill(one, 0) } != 0;
    let end = || -> ! {
        unsafe {
            libc::kill(one, libc::SIGKILL);
            libc::waitpid(one, std::ptr::null_mut(), 0);
        }
        std::process::exit(0)
    };
    let fd = heard.as_raw_fd();
    let readable = |ms: i32| unsafe { libc::poll(&mut libc::pollfd { fd, events: libc::POLLIN, revents: 0 }, 1, ms) } > 0;
    let mut answer = || {
        let mut b = [0u8; 64];
        // 前の答えは捨てる
        while readable(0) && heard.read(&mut b).is_ok_and(|n| n > 0) {}
        unsafe { libc::kill(one, libc::SIGUSR1) };
        readable(2000) && heard.read(&mut b[..1]).is_ok_and(|n| n == 1) && b[0] == b'y'
    };
    let mut ms = 1000;
    loop {
        let s = wait_for(&sigs, ms);
        if s == libc::SIGTERM {
            unsafe { libc::kill(one, libc::SIGTERM) };
            for _ in 0..40 {
                wait_for(&sigs, 100);
                if gone() {
                    break;
                }
            }
            end();
        }
        if gone() {
            end();
        }
        // 入ろうとしている人 (lock を持っている) がいれば、あとで
        ms = 1000;
        if flock(gate, libc::LOCK_EX | libc::LOCK_NB) {
            if answer() {
                end();
            }
            flock(gate, libc::LOCK_UN);
            ms = LOOK_MS;
        }
    }
}

// ---- 入る ----

/// 部屋の中で cmd (なければ部屋のシェル) を動かし、同じ終わりかたで終わる。止まっていれば起こす
fn enter(name: &str, cmd: &[String]) -> R<()> {
    let d = known(name)?;
    let conf = conf(&d)?;
    // 呼んだ人の開いている口 (Wayland のソケットなど) を持ちこまない。exec するまでのあいだ、中からのぞけないようにも
    unsafe {
        libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }
    let hold = lock(&d)?;
    let pid = match pid_of(&d) {
        Some(p) => p,
        None => start(&d)?,
    };
    let kinds = [("user", libc::CLONE_NEWUSER), ("mnt", libc::CLONE_NEWNS), ("uts", libc::CLONE_NEWUTS), ("ipc", libc::CLONE_NEWIPC), ("net", libc::CLONE_NEWNET), ("pid_for_children", libc::CLONE_NEWPID)];
    let no_net = conf["net"] == json!(false);
    let doors = kinds.iter().filter(|(k, _)| *k != "net" || no_net).map(|(k, f)| File::open(format!("/proc/{pid}/ns/{k}")).map(|o| (*k, *f, o)).map_err(at(*k))).collect::<R<Vec<_>>>()?;
    // 番号を聞いてから開くまでに、部屋が終わって、ほかのものの番号になっていないか
    if pid_of(&d) != Some(pid) {
        return Err(format!("{name} has just stopped: try again"));
    }
    let outside = pty()?;
    // 子が終わった知らせなどは、signalfd で受ける (fork の前から)
    let sigs = Signals::new()?;
    for (k, f, o) in &doors {
        if unsafe { libc::setns(o.as_raw_fd(), *f) } != 0 {
            return Err(os(&format!("setns {k}")));
        }
    }
    drop(doors);
    // 部屋に端末の組があれば、そこに作る (中の tty や ps が、ある名前を言うように)。口は中のものの手にあるので、しくじれば外ので
    let (tty, inner) = if outside.is_some() && Path::new("/dev/pts/ptmx").exists() { pty().ok().flatten().or(outside) } else { outside }.unzip();

    let shell = conf["shell"].as_str().unwrap_or("/bin/sh").to_string();
    let argv: Vec<String> = if cmd.is_empty() { vec![shell.clone()] } else { cmd.to_vec() };
    let mut env: HashMap<String, String> = [("PATH", "/usr/local/bin:/usr/bin:/bin"), ("HOME", "/root"), ("USER", "root"), ("LOGNAME", "root"), ("container", "aibox")].map(|(k, v)| (k.into(), v.into())).into();
    env.insert("SHELL".into(), shell);
    env.insert("HOSTNAME".into(), name.into());
    env.extend(["TERM", "COLORTERM", "LANG"].iter().filter_map(|k| Some((k.to_string(), std::env::var(k).ok()?))));
    env.extend(conf["env"].as_array().into_iter().flatten().filter_map(|e| e.as_str()?.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())));

    let child = unsafe { libc::fork() };
    if child < 0 {
        return Err(os("fork"));
    }
    if child == 0 {
        let home = cstr(&env["HOME"]);
        unsafe {
            // 外の端末から離れて (/dev/tty でも開けない)、部屋の端末のもとで
            libc::setsid();
            if let Some(t) = &inner {
                for fd in (0..3).filter(|&fd| libc::isatty(fd) == 1) {
                    libc::dup2(t.as_raw_fd(), fd);
                }
                libc::ioctl(t.as_raw_fd(), libc::TIOCSCTTY, 0);
            }
            if libc::chdir(home.as_ptr()) != 0 {
                libc::chdir(c"/".as_ptr());
            }
            libc::umask(0o022);
            // exec したものは、止めたシグナルもひきつぐので、もどす
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
        }
        if let Err(e) = restrict() {
            eprintln!("aibox: {e}");
            std::process::exit(126);
        }
        let e = Command::new(&argv[0]).args(&argv[1..]).env_clear().envs(&env).exec();
        eprintln!("aibox: {}: {e}", argv[0]);
        std::process::exit(127);
    }
    // 閉じるだけでは、子の持つ写しが残る (端末のうしろで動かすと、子は exec の前に止められることがある) ので、ほどく
    flock(&hold, libc::LOCK_UN);
    drop((hold, inner));
    let st = carry(child, &sigs, tty);
    // 見はり役に、まだだれかいるかを見てもらう
    unsafe { libc::kill(pid, libc::SIGUSR1) };
    end_as(st)
}

// ---- 端末 ----

fn winsize(from: i32, to: i32) {
    let mut w: libc::winsize = unsafe { std::mem::zeroed() };
    unsafe {
        if libc::ioctl(from, libc::TIOCGWINSZ, &mut w) == 0 {
            libc::ioctl(to, libc::TIOCSWINSZ, &w);
        }
    }
}

/// 標準入出力のどれかが端末なら、部屋のための新しい端末 (外の口, 中の口)。大きさと決まりは同じにする
pub fn pty() -> R<Option<(File, File)>> {
    let Some(t) = (0..3).find(|&fd| unsafe { libc::isatty(fd) } == 1) else { return Ok(None) };
    let open = |p: &str| fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(p).map_err(at(p));
    let m = open("/dev/ptmx")?;
    let mut n: libc::c_int = 0;
    unsafe {
        libc::ioctl(m.as_raw_fd(), libc::TIOCSPTLCK, &n);
        if libc::ioctl(m.as_raw_fd(), libc::TIOCGPTN, &mut n) != 0 {
            return Err(os("/dev/ptmx"));
        }
    }
    let s = fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(format!("/dev/pts/{n}")).map_err(at("/dev/pts"))?;
    unsafe {
        let mut a: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(t, &mut a) == 0 {
            libc::tcsetattr(s.as_raw_fd(), libc::TCSANOW, &a);
        }
    }
    winsize(t, s.as_raw_fd());
    Ok(Some((m, s)))
}

pub struct Signals(File);

impl Signals {
    const ALL: [i32; 6] = [libc::SIGCHLD, libc::SIGWINCH, libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGQUIT];

    pub fn new() -> R<Signals> {
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for s in Self::ALL {
                libc::sigaddset(&mut set, s);
            }
            libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
            let fd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            if fd < 0 { Err(os("signalfd")) } else { Ok(Signals(File::from_raw_fd(fd))) }
        }
    }

    fn next(&self) -> Option<i32> {
        let mut b = [0u8; std::mem::size_of::<libc::signalfd_siginfo>()];
        (&self.0).read(&mut b).ok().filter(|n| *n == b.len()).map(|_| i32::from_ne_bytes(b[..4].try_into().unwrap()))
    }
}

/// 子が終わるまで、外の端末と部屋の端末のあいだを運ぶ。TERM などは子に渡す。終わりかた (waitpid のもの) を返す
pub fn carry(child: i32, sigs: &Signals, mut tty: Option<File>) -> i32 {
    let is = |fd: i32| unsafe { libc::isatty(fd) } == 1;
    let out = [1, 2, 0].into_iter().find(|&fd| is(fd)).unwrap_or(1);
    let keys = is(0);
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    let raw = tty.is_some() && keys && unsafe { libc::tcgetattr(0, &mut old) } == 0;
    if raw {
        let mut a = old;
        unsafe {
            libc::cfmakeraw(&mut a);
            libc::tcsetattr(0, libc::TCSADRAIN, &a);
        }
    }
    let put = |b: &[u8]| {
        let mut b = b;
        while !b.is_empty() {
            let n = unsafe { libc::write(out, b.as_ptr().cast(), b.len()) };
            if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return;
            }
            b = &b[n.max(0) as usize..];
        }
    };
    let mut typing = raw;
    let mut waiting: Vec<u8> = vec![];
    let mut buf = [0u8; 16384];
    let st = 'run: loop {
        let m = tty.as_ref().map_or(-1, |t| t.as_raw_fd());
        let more = if waiting.is_empty() { 0 } else { libc::POLLOUT };
        // 部屋が読まないうちは、次の打鍵を読まない (部屋の出すものは、そのあいだも運ぶ)
        let mut p = [(sigs.0.as_raw_fd(), libc::POLLIN), (m, libc::POLLIN | more), (if typing && waiting.is_empty() { 0 } else { -1 }, libc::POLLIN)].map(|(fd, events)| libc::pollfd { fd, events, revents: 0 });
        unsafe { libc::poll(p.as_mut_ptr(), 3, -1) };
        if p[0].revents != 0 {
            while let Some(s) = sigs.next() {
                match s {
                    libc::SIGCHLD => {
                        let mut st = 0;
                        if unsafe { libc::waitpid(child, &mut st, libc::WNOHANG) } == child {
                            break 'run st;
                        }
                    }
                    libc::SIGWINCH if m >= 0 => winsize(out, m),
                    libc::SIGWINCH => {}
                    s => {
                        unsafe { libc::kill(child, s) };
                        // 外の端末がなくなった: 部屋の端末も
                        if s == libc::SIGHUP {
                            tty = None;
                            typing = false;
                        }
                    }
                }
            }
            continue;
        }
        if p[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            match tty.as_ref().map(|mut t| t.read(&mut buf)) {
                Some(Ok(n)) if n > 0 => put(&buf[..n]),
                Some(Err(e)) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                // 中の口を持つものが、もういない
                _ => (tty, typing) = (None, false),
            }
        }
        if p[1].revents & libc::POLLOUT != 0
            && let Some(Ok(n)) = tty.as_ref().map(|mut t| t.write(&waiting))
        {
            waiting.drain(..n);
        }
        if p[2].revents != 0 {
            match io::stdin().lock().read(&mut buf) {
                Ok(n) if n > 0 => waiting.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                _ => typing = false,
            }
        }
    };
    // 子が終わるまでに出していたもの (うしろに残ったものが出しつづけても、ここまで)
    for _ in 0..256 {
        match tty.as_ref().map(|mut t| t.read(&mut buf)) {
            Some(Ok(n)) if n > 0 => put(&buf[..n]),
            _ => break,
        }
    }
    if raw {
        unsafe { libc::tcsetattr(0, libc::TCSADRAIN, &old) };
    }
    st
}

fn stop(name: &str) -> R<()> {
    let d = known(name)?;
    let Some(pid) = pid_of(&d) else { return Ok(()) };
    unsafe { libc::kill(pid, libc::SIGTERM) };
    for i in 0..80 {
        if pid_of(&d) != Some(pid) {
            return Ok(());
        }
        if i == 50 {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(format!("{name}: does not stop"))
}

// ---- 端末を開くところ ----

const USE: &str = "aibox.use";

/// 新しい端末を開く部屋 (なければ外)。読めないものは、名前のないものとして返す (外だと思わないように)
pub fn chosen() -> Option<String> {
    match fs::read_to_string(runtime().join(USE)) {
        Ok(s) => Some(s.trim().to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(_) => Some(String::new()),
    }
}

/// 前に選んだ部屋 (toggle が行くところ)。なければ、1 つだけの部屋
fn last() -> Option<String> {
    let l = fs::read_to_string(base().join(".last")).ok().map(|s| s.trim().to_string()).filter(|n| known(n).is_ok());
    l.or_else(|| Some(names()).filter(|v| v.len() == 1).and_then(|mut v| v.pop()))
}

pub fn choose(name: Option<&str>) -> R<()> {
    let p = runtime().join(USE);
    let Some(n) = name else {
        return match fs::remove_file(&p) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(at(p.display())(e)),
            _ => Ok(()),
        };
    };
    known(n)?;
    // 見ている人 (aibox bar) に、書きかけを見せない
    let put = |p: &Path| {
        let t = p.with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&t, format!("{n}\n")).and_then(|_| fs::rename(&t, p)).map_err(at(p.display()))
    };
    put(&base().join(".last"))?;
    put(&p)
}

fn toggle() -> R<()> {
    if chosen().is_some() {
        return choose(None);
    }
    choose(Some(&last().ok_or("which room? aibox use NAME, or make one: aibox new NAME")?))
}

/// aiterm が動かす: 選んだ部屋に入る。入れなければ、わけを見せて、Enter で終わる (外のシェルは開かない)
fn term() -> R<()> {
    let name = chosen().ok_or("no room is chosen (aibox use NAME)")?;
    // 窓の題に、部屋の名前を
    print!("\x1b]0;{name}\x07");
    let _ = io::stdout().flush();
    let r = if name.is_empty() { Err("cannot read which room is chosen".into()) } else { enter(&name, &[]) };
    if let Err(e) = &r {
        // 端末 (aiterm) は、エラーで終わったものの窓を、キーが押されるまで残す
        eprintln!("aibox: {e}\n\nThis terminal was to open in a room, so it does not open outside.");
        std::process::exit(1);
    }
    r
}

// ---- 一覧 ----

/// 使っている大きさ (ハードリンクは 1 度だけ)
fn size(p: &Path, seen: &mut std::collections::HashSet<(u64, u64)>) -> u64 {
    let Ok(m) = fs::symlink_metadata(p) else { return 0 };
    if m.nlink() > 1 && !m.is_dir() && !seen.insert((m.dev(), m.ino())) {
        return 0;
    }
    let below = if m.is_dir() { fs::read_dir(p).into_iter().flatten().flatten().map(|e| size(&e.path(), seen)).sum() } else { 0 };
    m.blocks() * 512 + below
}

fn list() {
    let now = chosen();
    for n in names() {
        let d = dir(&n);
        let c = conf(&d).unwrap_or(Value::Null);
        let from = [c["image"].as_str().unwrap_or("?"), c["version"].as_str().unwrap_or("")].join(" ");
        let mib = size(&d, &mut Default::default()) >> 20;
        println!("{} {:<16} {:<8} {:>6} MiB  {}", if now.as_ref() == Some(&n) { '*' } else { ' ' }, n, if running(&n) { "running" } else { "stopped" }, mib, from.trim());
    }
    if let Some(n) = making() {
        println!("  {n:<16} making");
    }
}

// ---- コマンド ----

pub const COMMANDS: [&str; 11] = ["new", "shell", "clone", "ls", "stop", "rm", "use", "toggle", "term", "bar", "panel"];

const USAGE: &str = "usage: aibox new [-b HOST:PATH[:ro]]... [--no-net] [--uname aios|linux] [--image IMAGE] NAME
       aibox shell NAME [--] [CMD [ARG]...]
       aibox clone NAME NEW
       aibox ls
       aibox stop NAME...
       aibox rm NAME...
       aibox use [NAME | --none]    where new terminals open
       aibox toggle                 outside, or the last room";

pub fn main(cmd: &str, args: &[String]) -> R<()> {
    let one = || match args {
        [n] if !n.starts_with('-') => Ok(n.as_str()),
        _ => Err(USAGE.to_string()),
    };
    let each = |f: fn(&str) -> R<()>| if args.is_empty() { Err(USAGE.to_string()) } else { args.iter().try_for_each(|n| f(n)) };
    match cmd {
        "new" => {
            let mut o = New::default();
            let mut name = None;
            let mut it = args.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "-b" => {
                        let b = crate::bind_of(it.next().ok_or(USAGE)?)?;
                        if b.size.is_some() {
                            return Err("-b size: only for --image".into());
                        }
                        o.binds.push((b.host, b.path, b.ro));
                    }
                    "--image" => o.image = Some(it.next().ok_or(USAGE)?.clone()),
                    "--no-net" => o.no_net = true,
                    "--uname" => match it.next().map(String::as_str) {
                        Some(u @ ("aios" | "linux")) => o.uname = Some(u.into()),
                        _ => return Err("--uname: aios or linux".into()),
                    },
                    n if !n.starts_with('-') && name.is_none() => name = Some(n),
                    _ => return Err(USAGE.into()),
                }
            }
            new(name.ok_or(USAGE)?, &o)
        }
        "shell" => {
            let name = args.first().filter(|n| !n.starts_with('-')).ok_or(USAGE)?;
            let rest = &args[1..];
            enter(name, if rest.first().is_some_and(|a| a == "--") { &rest[1..] } else { rest })
        }
        "clone" => match args {
            [a, b] => clone(a, b),
            _ => Err(USAGE.into()),
        },
        "ls" if args.is_empty() => {
            list();
            Ok(())
        }
        "stop" => each(stop),
        "rm" => each(remove),
        "use" if args.is_empty() => {
            println!("{}", chosen().as_deref().unwrap_or("outside"));
            Ok(())
        }
        "use" if args == ["--none"] => choose(None),
        "use" => choose(Some(one()?)),
        "toggle" if args.is_empty() => toggle(),
        "term" if args.is_empty() => term(),
        // aiwm のバーのアイコンと、押すと出る窓
        "bar" if args.is_empty() => crate::roomui::bar(),
        "panel" if args.is_empty() => crate::roomui::panel(),
        _ => Err(USAGE.into()),
    }
}
