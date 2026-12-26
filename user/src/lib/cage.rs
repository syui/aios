// 上限のついた入れもの (cgroup v2)。aibox --image が aiosd に頼み (ask)、root の aiosd が作る (make)
//
//   /sys/fs/cgroup/box-UID-N に memory.max、memory.swap.max (0)、pids.max、cpu.max、io.max を書き、頼んだプロセスをそこへ移す。
//   持ち主は root のままなので、中からは (root に見せていても) 上限を変えられない。入れものは口がつながっているあいだだけ:
//   頼んだものが終わるか止められると、aiosd が残りをみな止めて (cgroup.kill) 消す。
//   だれでも頼める (自分をしぼるだけなので。systemd-run --user --scope と同じ)。入れものの中からは頼めない (外の上限の
//   ほうが広くならないように)。cgroup2 は、はじめて頼まれたときにマウントする
//
//   移すのは pid の番号なので、番号が使いまわされていると別のプロセスのことがある。上限を書く前に、移したものの uid が
//   みな頼んだ人のものかを見て、ちがえば根にもどす (上限のない入れものにいるあいだは、なにも変わらない)
#![allow(dead_code)]
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const SOCK: &str = "/run/aiosd.sock";
const ROOT: &str = "/sys/fs/cgroup";
/// 言わなければ: プロセスの数 (podman と同じ)
const PIDS: u64 = 2048;
/// いちばん小さい memory (Docker と同じ 6 MiB)
const MEMORY_MIN: u64 = 6 << 20;
/// 1 人がいちどに持てる入れもの、みなで
const MINE: usize = 64;
const ALL: usize = 512;
/// cpu.max の期間 (µs)
const PERIOD: u64 = 100_000;

/// 頼む上限 (None は aiosd の決まり: memory は RAM の 4 分の 3、pids は PIDS、cpus とディスクは限りなし)
#[derive(Default)]
pub struct Limits {
    pub memory: Option<u64>,
    pub pids: Option<u64>,
    pub cpus: Option<f64>,
    /// ディスク (major, minor) ごとの 1 秒の上限: IO のどれかと、数
    pub io: Vec<(u32, u32, usize, u64)>,
}

/// docker の名前と、io.max の名前
const IO: [(&str, &str); 4] = [("--device-read-bps", "rbps"), ("--device-write-bps", "wbps"), ("--device-read-iops", "riops"), ("--device-write-iops", "wiops")];

impl Limits {
    pub fn asked(&self) -> bool {
        self.memory.is_some() || self.pids.is_some() || self.cpus.is_some() || !self.io.is_empty()
    }

    /// --device-write-bps などの PATH:RATE。PATH はディスク (/dev/sda) か、そのディスクにあるファイルやディレクトリ。RATE はバイト
    /// (10m など) か回数。0 は限りなし (docker と同じ)
    pub fn device(&mut self, opt: &str, v: &str) -> Result<(), String> {
        let k = IO.iter().position(|o| o.0 == opt).ok_or("?")?;
        let (path, rate) = v.rsplit_once(':').ok_or("expected PATH:RATE")?;
        let rate = if k < 2 { bytes(rate) } else { rate.parse().ok() }.ok_or(format!("{rate}: bad rate"))?;
        let (major, minor) = disk_of(path)?;
        if rate != 0 {
            self.io.push((major, minor, k, rate));
        }
        Ok(())
    }
}

/// path のディスクの番号 (区画なら、そのディスクの: io.max はディスクごと)
fn disk_of(path: &str) -> Result<(u32, u32), String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let m = std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?;
    let dev = if m.file_type().is_block_device() { m.rdev() } else { m.dev() };
    let sys = PathBuf::from(format!("/sys/dev/block/{}:{}", libc::major(dev), libc::minor(dev)));
    let num = if sys.join("partition").exists() { sys.join("../dev") } else { sys.join("dev") };
    let t = std::fs::read_to_string(num).map_err(|_| format!("{path}: not on a disk"))?;
    t.trim().split_once(':').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))).ok_or(format!("{path}: not on a disk"))
}

/// 256m、1g、4096 をバイトに
pub fn bytes(v: &str) -> Option<u64> {
    let v = v.strip_suffix(['b', 'B']).unwrap_or(v);
    let (n, shift) = match v.as_bytes().last()?.to_ascii_lowercase() {
        b'k' => (&v[..v.len() - 1], 10),
        b'm' => (&v[..v.len() - 1], 20),
        b'g' => (&v[..v.len() - 1], 30),
        _ => (v, 0),
    };
    n.parse::<u64>().ok()?.checked_mul(1 << shift)
}

/// aiosd に、自分 (このプロセス) を入れものに入れてもらう。答えの口が閉じると、中のものはみな止まる
pub fn ask(l: &Limits) -> Result<std::os::unix::net::UnixStream, String> {
    use std::io::{BufRead, BufReader, Write};
    let mut c = std::os::unix::net::UnixStream::connect(SOCK).map_err(|e| format!("{}: {}", SOCK, e))?;
    let mut line = String::new();
    writeln!(c, "{}", json!({ "op": "box", "memory": l.memory, "pids": l.pids, "cpus": l.cpus, "io": l.io })).map_err(|e| format!("aiosd: {}", e))?;
    BufReader::new(&c).read_line(&mut line).map_err(|e| format!("aiosd: {}", e))?;
    let r: Value = serde_json::from_str(&line).unwrap_or_default();
    if r["ok"] == true { Ok(c) } else { Err(format!("aiosd: {}", r["err"].as_str().unwrap_or("no answer"))) }
}

/// 作った入れもの (aiosd が持つ)
pub struct Cage(PathBuf);

/// 作るのと片づけるのは 1 つずつ
static LOCK: Mutex<u64> = Mutex::new(0);

fn put(dir: &Path, file: &str, v: impl std::fmt::Display) -> Result<(), String> {
    std::fs::write(dir.join(file), v.to_string()).map_err(|e| format!("{} {}: {}", file, v, e))
}

/// cgroup2 をマウントして、子に controller をわたす
fn ready() -> Result<(), String> {
    let root = Path::new(ROOT);
    if !root.join("cgroup.controllers").exists() {
        let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        let r = unsafe { libc::mount(c"cgroup2".as_ptr(), c"/sys/fs/cgroup".as_ptr(), c"cgroup2".as_ptr(), flags, c"nsdelegate".as_ptr().cast()) };
        if r != 0 {
            return Err(format!("mount {}: {}", ROOT, std::io::Error::last_os_error()));
        }
    }
    put(root, "cgroup.subtree_control", "+cpu +memory +pids +io")
}

/// /proc/PID/status の uid (real、effective、saved、fs) がみな uid か
fn owned(pid: i32, uid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{}/status", pid))
        .is_ok_and(|s| s.lines().find_map(|l| l.strip_prefix("Uid:")).is_some_and(|l| l.split_whitespace().count() == 4 && l.split_whitespace().all(|u| u.parse() == Ok(uid))))
}

fn mem_total() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    s.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.split_whitespace().next()?.parse::<u64>().ok().map(|k| k * 1024)
}

/// pid を、上限のついた新しい入れものに (aiosd が呼ぶ)
pub fn make(req: &Value, uid: u32, pid: i32) -> Result<Cage, String> {
    let memory = req["memory"].as_u64().or_else(|| mem_total().map(|t| t / 4 * 3)).ok_or("memory: ?")?;
    let pids = req["pids"].as_u64().unwrap_or(PIDS);
    let cpus = req["cpus"].as_f64();
    if memory < MEMORY_MIN {
        return Err("memory: 6 MiB or more".into());
    }
    if pids < 1 {
        return Err("pids: 1 or more".into());
    }
    if cpus.is_some_and(|c| !(0.01..=1024.0).contains(&c)) {
        return Err("cpus: 0.01 or more".into());
    }
    // io.max の行
    let mut io = Vec::new();
    for l in req["io"].as_array().into_iter().flatten() {
        let num = |i: usize| l[i].as_u64();
        let (Some(major), Some(minor), Some(name), Some(rate)) = (num(0), num(1), num(2).and_then(|k| IO.get(k as usize)), num(3)) else { return Err("io: ?".into()) };
        io.push(format!("{major}:{minor} {}={rate}", name.1));
    }
    let mut n = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ready()?;
    // もう入れものの中か (/proc/PID/cgroup は、こちらの根から見た場所)
    let at = std::fs::read_to_string(format!("/proc/{}/cgroup", pid)).map_err(|e| format!("pid {}: {}", pid, e))?;
    if !at.lines().any(|l| l == "0::/") {
        return Err("already in a box".into());
    }
    let mine = format!("box-{}-", uid);
    let (mut all, mut own) = (0, 0);
    for e in std::fs::read_dir(ROOT).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        // 前の aiosd の残したもの (空なら消える。だれかいれば EBUSY)
        if name.starts_with("box-") && std::fs::remove_dir(e.path()).is_err() {
            all += 1;
            own += name.starts_with(&mine) as usize;
        }
    }
    if own >= MINE || all >= ALL {
        return Err("too many boxes".into());
    }
    let dir = loop {
        *n += 1;
        let d = Path::new(ROOT).join(format!("{}{}", mine, n));
        match std::fs::create_dir(&d) {
            Ok(()) => break d,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {}", d.display(), e)),
        }
    };
    let fill = || {
        put(&dir, "cgroup.procs", pid)?;
        if !owned(pid, uid) {
            return Err(format!("pid {}: not a process of uid {}", pid, uid));
        }
        put(&dir, "memory.max", memory)?;
        put(&dir, "memory.swap.max", 0)?;
        put(&dir, "pids.max", pids)?;
        io.iter().try_for_each(|l| put(&dir, "io.max", l))?;
        match cpus {
            Some(c) => put(&dir, "cpu.max", format!("{} {}", (c * PERIOD as f64) as u64, PERIOD)),
            None => Ok(()),
        }
    };
    if let Err(e) = fill() {
        for p in std::fs::read_to_string(dir.join("cgroup.procs")).unwrap_or_default().lines() {
            let _ = put(Path::new(ROOT), "cgroup.procs", p);
        }
        let _ = std::fs::remove_dir(&dir);
        return Err(e);
    }
    Ok(Cage(dir))
}

impl Drop for Cage {
    /// 残っているものをみな止めて、消す
    fn drop(&mut self) {
        let _ = put(&self.0, "cgroup.kill", 1);
        for _ in 0..250 {
            match std::fs::remove_dir(&self.0) {
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) => std::thread::sleep(std::time::Duration::from_millis(20)),
                _ => return,
            }
        }
        eprintln!("aiosd: {}: still busy", self.0.display());
    }
}
