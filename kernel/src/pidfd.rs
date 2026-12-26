// pidfd (Linux の pidfs): pidfd が指すスレッド・プロセスのことを答える口と、pidfd を使うシステムコール (Linux 7.4)
//
//   /proc/PID/fdinfo/N の Pid: と NSpid: (fdinfo)。片づけられたものは -1、読む人の PID の namespace から見えなければ 0
//   ioctl の PIDFD_GET_INFO (struct pidfd_info): 番号 (pid、tgid、ppid)、資格情報、いる cgroup の番号 (cgroupid:
//       cgroup2 のディレクトリの ino)、終わって片づけられたときの exit_code (と、そのときの cgroupid)、
//       coredump の印 (PR_SET_DUMPABLE)、知っている印 (supported_mask)。大きさは版ごと (64、72、80、88) で、入らない欄の
//       印は落とす。systemd の pidfd_get_pid などはこれを使い、なければ fdinfo を読む
//   ioctl の PIDFD_GET_*_NAMESPACE (相手の namespace の口: /proc/PID/ns/X を開いたものと同じ。/proc がなくても setns できる) と、
//       PIDFD_GET_EXE、CWD、ROOT (Linux 7.5: 相手のプログラム、いまのディレクトリ、根の O_PATH の fd)。ptrace で読める相手だけ
//   pidfd_getfd (438): 相手の fd を写して受けとる (close-on-exec。ptrace で ATTACH できる相手だけ)。
//       PIDFD_GETFD_NO_SHARED_FILES (7.5): 同じ fd の表を使う相手なら ELOOP
//   process_madvise (440): 相手のアドレス空間に知らせる (ptrace で読める相手だけ。syscall の sys_process_madvise)
//   process_mrelease (448): 終わりかけの相手のメモリを早く返させる (殺してよい相手だけ: 7.5)
//   どれも、呼んだ人の PID の namespace から見えない相手 (受けついだ、もらった pidfd) は EREMOTE (7.5)
//   pidfd_send_signal (424): flags (THREAD、THREAD_GROUP、PROCESS_GROUP のどれか 1 つ) と siginfo (ほかのプロセスへは
//       si_code が負のものだけ)、pidfd のかわりの PIDFD_SELF_THREAD (-10000) と PIDFD_SELF_THREAD_GROUP (-10001)
//
// aios の pid は使いまわさない (proc の NEXT_PID がふえるだけ) ので、pidfd は番号だけを持つ (file::Kind::PidFd)。Linux の
// struct pid の attr にあたる「片づけられたときの exit_code」は、pidfd を開いたことのある番号だけ ATTRS に置き (Linux も
// pidfd がなかった pid には残さない)、その番号の pidfd がみな閉じたら消す。拡張属性 (trusted.*: Linux の pidfs_attr の xattrs) も
// そこに: ついていれば、pidfd がみな閉じても、プロセスがいるあいだは残す
use crate::home::Spot;
use crate::spinlock::SpinLock;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

const EPERM: i64 = 1;
const ESRCH: i64 = 3;
const EBADF: i64 = 9;
const EFAULT: i64 = 14;
const EACCES: i64 = 13;
const ENOENT: i64 = 2;
const ENOTTY: i64 = 25;
const ELOOP: i64 = 40;
const EOPNOTSUPP: i64 = 95;
const EREMOTE: i64 = 66;

pub const SELF_THREAD: i32 = -10000;
pub const SELF_THREAD_GROUP: i32 = -10001;

const INFO_PID: u64 = 1 << 0;
const INFO_CREDS: u64 = 1 << 1;
const INFO_CGROUPID: u64 = 1 << 2;
const INFO_EXIT: u64 = 1 << 3;
const INFO_COREDUMP: u64 = 1 << 4;
const INFO_SUPPORTED_MASK: u64 = 1 << 5;
const INFO_COREDUMP_SIGNAL: u64 = 1 << 6;
const INFO_COREDUMP_CODE: u64 = 1 << 7;
/// このカーネルが知っている印
const INFO_SUPPORTED: u64 = 0xff;
const SIZE_VER0: usize = 64;
const SIZE_VER1: usize = 72;
const SIZE_VER2: usize = 80;
const SIZE_VER3: usize = 88;

/// coredump_mask: 落ちたら coredump を作らない / 作る人の権利で / root の権利で (Linux の pidfs_coredump_mask)
const COREDUMP_SKIP: u32 = 1 << 1;
const COREDUMP_USER: u32 = 1 << 2;
const COREDUMP_ROOT: u32 = 1 << 3;

struct Attr {
    /// この番号を指す pidfd (開いたファイル) の数
    refs: u32,
    /// 片づけられたときの wait の status と、いた cgroup (Linux の pidfs_exit)
    exit: Option<(i32, u64)>,
    /// 拡張属性 (名前の順)
    xattrs: BTreeMap<String, Vec<u8>>,
}

static ATTRS: SpinLock<BTreeMap<u32, Attr>> = SpinLock::new(BTreeMap::new());

/// pid を指す pidfd を作った (syscall::pidfd_install)
pub fn opened(pid: u32) {
    ATTRS.lock().entry(pid).or_insert(Attr { refs: 0, exit: None, xattrs: BTreeMap::new() }).refs += 1;
}

/// pid を指す pidfd を閉じた (OpenFile を捨てるとき)
pub fn closed(pid: u32) {
    let mut a = ATTRS.lock();
    if let Some(e) = a.get_mut(&pid) {
        e.refs -= 1;
        if e.refs == 0 && (e.xattrs.is_empty() || e.exit.is_some()) {
            a.remove(&pid);
        }
    }
}

/// pid のスレッドが片づけられた (proc の free_slot。status は wait の形、cgroup はいた cgroup): pidfd があれば覚える
pub fn reaped(pid: u32, status: i32, cgroup: u64) {
    let mut a = ATTRS.lock();
    if let Some(e) = a.get_mut(&pid) {
        e.exit = Some((status, cgroup));
        if e.refs == 0 {
            a.remove(&pid);
        }
    }
}

/// pidfd のハンドルの種類 (name_to_handle_at。中身は番号の 8 バイト)
pub const FILEID_KERNFS: i32 = 0xfe;
const O_CLOEXEC: u32 = 0o2000000;

/// open_by_handle_at で pidfd を開く flags (Linux の pidfs_export_permission): 読み書き、O_NONBLOCK、O_CLOEXEC、
/// PIDFD_THREAD (O_EXCL) だけ
pub fn handle_flags(flags: u32) -> Result<(), i64> {
    use crate::file::{O_ACCMODE, O_NONBLOCK, PIDFD_THREAD};
    match flags & !(O_ACCMODE | O_NONBLOCK | O_CLOEXEC | PIDFD_THREAD | crate::arch::abi::O_LARGEFILE) {
        0 => Ok(()),
        _ => Err(crate::why::inval()),
    }
}

/// ハンドルのプロセス (スレッド) を指す pidfd を開く (Linux の pidfs_fh_to_dentry)。もう片づけられたものと、いまの PID の
/// namespace から見えないものは ESTALE。close-on-exec は O_CLOEXEC のときだけ
pub fn from_handle(ty: i32, fh: &[u8], flags: u32) -> Result<i64, i64> {
    use crate::file::{Kind, O_NONBLOCK, O_RDWR, PIDFD_THREAD};
    const ESTALE: i64 = 116;
    let pid = match fh.first_chunk() {
        Some(b) if ty == FILEID_KERNFS => u32::try_from(u64::from_le_bytes(*b)).map_err(|_| -ESTALE)?,
        _ => return Err(-ESTALE),
    };
    let me = crate::proc::current();
    crate::proc::find_any(pid).filter(|t| pid != 0 && crate::ns::nr_in(t, &me.pid_ns).is_some()).ok_or(-ESTALE)?;
    let f = crate::file::new(Kind::PidFd(pid), O_RDWR | flags & (O_NONBLOCK | PIDFD_THREAD));
    opened(pid);
    Ok(me.files().add(f, flags & O_CLOEXEC != 0, 0)? as i64)
}

const ENODATA: i64 = 61;
const EEXIST: i64 = 17;
const EINVAL: i64 = 22;

/// 拡張属性の名前: pidfs の持つのは trusted.* だけ (ほかは EOPNOTSUPP、trusted. だけは EINVAL)
fn xattr_name(name: &str) -> Result<(), i64> {
    match name.strip_prefix("trusted.") {
        Some("") => Err(-EINVAL),
        Some(_) => Ok(()),
        None => Err(-EOPNOTSUPP),
    }
}

/// pid の拡張属性を読む (Linux の pidfs_xattr_get)
pub fn getxattr(pid: u32, name: &str) -> Result<Vec<u8>, i64> {
    xattr_name(name)?;
    ATTRS.lock().get(&pid).and_then(|e| e.xattrs.get(name).cloned()).ok_or(-ENODATA)
}

/// 書く、消す (value が None。flags は XATTR_CREATE と XATTR_REPLACE: Linux の simple_xattr_set)
pub fn setxattr(pid: u32, name: &str, value: Option<&[u8]>, flags: u32) -> Result<(), i64> {
    xattr_name(name)?;
    let v = value.map(|v| v.to_vec());
    let mut a = ATTRS.lock();
    let Some(e) = a.get_mut(&pid) else { return Err(-ENODATA) };
    match e.xattrs.contains_key(name) {
        true if flags & 1 != 0 => return Err(-EEXIST),
        false if flags & 2 != 0 => return Err(-ENODATA),
        _ => {}
    }
    match v {
        Some(v) => drop(e.xattrs.insert(name.into(), v)),
        None => drop(e.xattrs.remove(name)),
    }
    Ok(())
}

/// 名前の一覧 (見せてよいかは sysfile::listxattr が)
pub fn listxattr(pid: u32) -> Vec<String> {
    ATTRS.lock().get(&pid).map(|e| e.xattrs.keys().cloned().collect()).unwrap_or_default()
}

fn exit_of(pid: u32) -> Option<(i32, u64)> {
    ATTRS.lock().get(&pid).and_then(|e| e.exit)
}

/// pid の Proc (回収されるまでのゾンビも。Linux の get_pid_task(pid, PIDTYPE_PID))
fn task(pid: u32) -> Option<&'static mut crate::proc::Proc> {
    crate::proc::find_any(pid)
}

/// fd が pidfd なら (番号、PIDFD_THREAD か)。fd がなければ、pidfd でなければ EBADF (Linux の pidfd_pid)
pub fn of_fd(fd: i64) -> Result<(u32, bool), i64> {
    let f = crate::proc::current().files().get(fd as u64).cloned().ok_or(-EBADF)?;
    let b = f.borrow();
    match b.kind {
        crate::file::Kind::PidFd(pid) => Ok((pid, b.flags & crate::file::PIDFD_THREAD != 0)),
        _ => Err(-EBADF),
    }
}

/// /proc/PID/fdinfo/N の pidfd の行 (Linux の pidfd_show_fdinfo)
pub fn fdinfo(pid: u32, thread: bool) -> String {
    let (_, reaped) = crate::proc::pidfd_state(pid, thread);
    if reaped {
        return "Pid:\t-1\nNSpid:\t-1\n".into();
    }
    let nr = crate::ns::to_local(pid).unwrap_or(0);
    // 読む人より内の PID の namespace にいれば、そこでの番号も
    let all = task(pid).filter(|_| nr > 0).map_or("0".into(), |t| crate::ns::numbers(pid, t));
    alloc::format!("Pid:\t{}\nNSpid:\t{}\n", nr, all)
}

/// 持ちもの (mm) の dumpable (PR_GET_DUMPABLE: 0 作らない、1 作る、2 root の権利で)
pub fn dumpable(t: &crate::proc::Proc) -> u8 {
    t.mm.as_ref().map_or(1, |m| m.get().dumpable)
}

use crate::proc::get_user as copy_in;

/// 相手の番号が、呼んだ人の PID の namespace から見えない (Linux の pid_in_current_pidns でない)
fn hidden(pid: u32) -> bool {
    crate::ns::to_local(pid).is_none() && task(pid).is_some()
}

/// pidfd の ioctl (Linux の pidfd_ioctl)。知らないものは ENOTTY
pub fn ioctl(pid: u32, thread: bool, req: u64, arg: usize) -> Result<i64, i64> {
    /// PIDFD_GET_*_NAMESPACE (_IO(0xFF, 1) から 10) の /proc/PID/ns の名前。時計の namespace (7、8) は aios にはない
    const SPACES: [&str; 10] = ["cgroup", "ipc", "mnt", "net", "pid", "pid_for_children", "", "", "user", "uts"];
    /// FS_IOC_GETVERSION (_IOR('v', 1, long)): inode の世代 (64 ビットの Linux の pidfs では、いつも 0)
    const GETVERSION: u32 = 0x8008_7601;
    let req = req as u32;
    if req == GETVERSION {
        if arg == 0 {
            return Err(crate::why::inval());
        }
        return crate::proc::current().pt().copy_out(arg, &0u32.to_le_bytes()).map(|_| 0).ok_or(-EFAULT);
    }
    let (dir, size, ty, nr) = (req >> 30, (req >> 16) & 0x3fff, (req >> 8) & 0xff, req & 0xff);
    if ty == 0xff && nr == 11 && dir == 3 && size as usize >= SIZE_VER0 {
        return info(pid, thread, size as usize, arg);
    }
    if req != 0xff00 | nr || !matches!(nr, 1..=10 | 12..=14) {
        return Err(-ENOTTY);
    }
    // 片づけられた、arg は 0 だけ、見えない PID の namespace のもの、ptrace で読めない (PTRACE_MODE_READ_FSCREDS)
    let t = task(pid).ok_or(-ESRCH)?;
    if arg != 0 {
        return Err(crate::why::inval());
    }
    if hidden(pid) {
        return Err(-EREMOTE);
    }
    if !crate::cred::ptrace_may_access(t, false, true) {
        return Err(-EACCES);
    }
    let dead = t.state == crate::proc::State::Zombie;
    let (at, ino, flags) = if nr <= 10 {
        let kind = SPACES[nr as usize - 1];
        // 終わったものは、もう namespace を持たない (Linux の exit_task_namespaces)
        if dead {
            return Err(-ESRCH);
        }
        if kind.is_empty() {
            return Err(-EOPNOTSUPP);
        }
        let (name, ino) = crate::ns::ns_file(kind, t);
        (Spot::nowhere(name), ino, crate::file::O_RDONLY)
    } else {
        let what = match nr {
            _ if dead => None,
            12 => crate::proc::exe_file(t),
            13 => crate::proc::cwd_dir(t),
            _ => crate::proc::root_dir(t),
        };
        let (path, ino) = what.ok_or(-ENOENT)?;
        (Spot::new(path), ino, crate::file::O_PATH)
    };
    let f = crate::file::new(crate::file::Kind::Inode(ino, at), flags);
    crate::proc::current().files().add(f, true, 0).map(|fd| fd as i64)
}

/// PIDFD_GET_INFO (Linux の pidfd_info)。usize は呼んだ人の struct の大きさ
fn info(pid: u32, _thread: bool, usize: usize, arg: usize) -> Result<i64, i64> {
    if arg == 0 {
        return Err(crate::why::inval());
    }
    let mut m = [0u8; 8];
    copy_in(arg, &mut m)?;
    let mask = u64::from_le_bytes(m);
    // 呼んだ人の PID の namespace から見えるものだけ
    if hidden(pid) {
        return Err(-EREMOTE);
    }
    let mut k = [0u8; SIZE_VER3];
    let put = |k: &mut [u8; SIZE_VER3], o: usize, v: u32| k[o..o + 4].copy_from_slice(&v.to_le_bytes());
    let mut got = 0u64;
    // 終わったときのことを聞かれれば、そのときの cgroup も (Linux の pidfs_exit が覚えた cgroupid)
    if mask & INFO_EXIT != 0
        && let Some((code, cg)) = exit_of(pid)
    {
        got |= INFO_EXIT | INFO_CGROUPID;
        put(&mut k, 60, code as u32);
        k[8..16].copy_from_slice(&cg.to_le_bytes());
    }
    match task(pid) {
        None => {
            // 片づけられたあとは、終わったときのことだけ
            if mask & INFO_EXIT == 0 {
                return Err(-ESRCH);
            }
        }
        Some(t) => {
            if mask & INFO_COREDUMP != 0 {
                let cm = match dumpable(t) {
                    0 => COREDUMP_SKIP,
                    2 => COREDUMP_ROOT,
                    _ => COREDUMP_USER,
                };
                put(&mut k, 64, cm);
                got |= INFO_COREDUMP;
            }
            // 番号と資格情報はいつも
            let c = &t.cred;
            let uid = |u: u32| crate::ns::show_uid(u);
            let gid = |g: u32| crate::ns::show_gid(g);
            for (o, v) in [(28, uid(c.uid)), (32, gid(c.gid)), (36, uid(c.euid)), (40, gid(c.egid)), (44, uid(c.suid)), (48, gid(c.sgid)), (52, uid(c.fsuid)), (56, gid(c.fsgid))] {
                put(&mut k, o, v);
            }
            got |= INFO_CREDS;
            put(&mut k, 16, crate::ns::local_or_0(pid));
            put(&mut k, 20, crate::ns::local_or_0(t.tgid));
            put(&mut k, 24, crate::ns::local_or_0(t.ppid));
            got |= INFO_PID;
            // いる cgroup もいつも (まだ覚えていなければ)
            if got & INFO_CGROUPID == 0 {
                k[8..16].copy_from_slice(&t.cgroup.to_le_bytes());
                got |= INFO_CGROUPID;
            }
        }
    }
    if mask & INFO_SUPPORTED_MASK != 0 {
        got |= INFO_SUPPORTED_MASK;
        k[80..88].copy_from_slice(&INFO_SUPPORTED.to_le_bytes());
    }
    // 呼んだ人の struct に入らない欄の印は落とす
    if usize < SIZE_VER1 {
        got &= !(INFO_COREDUMP | INFO_COREDUMP_SIGNAL);
    }
    if usize < SIZE_VER2 {
        got &= !INFO_COREDUMP_CODE;
    }
    if usize < SIZE_VER3 {
        got &= !INFO_SUPPORTED_MASK;
    }
    k[0..8].copy_from_slice(&got.to_le_bytes());
    // 小さければ入るところまで、大きければ知らない続きを 0 に (Linux の copy_struct_to_user)
    let pt = crate::proc::current().pt();
    let n = usize.min(SIZE_VER3);
    pt.copy_out(arg, &k[..n]).ok_or(-EFAULT)?;
    if usize > SIZE_VER3 {
        pt.copy_out(arg + SIZE_VER3, &alloc::vec![0u8; usize - SIZE_VER3]).ok_or(-EFAULT)?;
    }
    Ok(0)
}

/// pidfd か、そのかわりの番号 (PIDFD_SELF_THREAD と PIDFD_SELF_THREAD_GROUP) の指すプロセス (Linux の pidfd_get_task):
/// pidfd でなければ EBADF、呼んだ人の PID の namespace から見えなければ EREMOTE (7.5)、片づけられたか、代表でないスレッドの
/// pidfd なら ESRCH
fn get_task(pidfd: i64) -> Result<&'static mut crate::proc::Proc, i64> {
    let me = crate::proc::current();
    let (pid, lead) = match pidfd as i32 {
        SELF_THREAD => (me.pid, false),
        SELF_THREAD_GROUP => (me.tgid, true),
        _ => {
            let (pid, _) = of_fd(pidfd)?;
            if hidden(pid) {
                return Err(-EREMOTE);
            }
            (pid, true)
        }
    };
    task(pid).filter(|t| !lead || t.tgid == t.pid).ok_or(-ESRCH)
}

/// pidfd の指すもののアドレス空間をさわれるか (Linux の pidfd_get_task と mm_access(PTRACE_MODE_READ_FSCREDS)):
/// アドレス空間がなければ (ゾンビ) ESRCH、ptrace で読めない相手なら EACCES。答えは相手
pub fn mm_task(pidfd: i64) -> Result<&'static mut crate::proc::Proc, i64> {
    let t = get_task(pidfd)?;
    if t.state == crate::proc::State::Zombie || t.mm.is_none() {
        return Err(-ESRCH);
    }
    if !crate::cred::ptrace_may_access(t, false, true) {
        return Err(-EACCES);
    }
    Ok(t)
}

/// process_mrelease(pidfd, flags) (Linux の mm/oom_kill.c): 終わりかけ (殺された、exit_group した) ものなら、そのメモリを
/// 早く返させる (aios はスレッドが終わるときにすぐ返すので、もう返したか返すところ: 0)。アドレス空間を持つスレッドが
/// もういなければ (ゾンビ) ESRCH、終わりかけでなければ EINVAL、SIGKILL を送ってよい相手 (同じアドレス空間を使うほかの
/// プロセスも) でなければ EPERM (7.5: まだ読むメモリをなくせるので)
pub fn mrelease(pidfd: i64, flags: u64) -> Result<i64, i64> {
    if flags != 0 {
        return Err(crate::why::inval());
    }
    let t = get_task(pidfd)?;
    // アドレス空間をまだ持っているスレッド (Linux の find_lock_task_mm)
    let p = if t.state != crate::proc::State::Zombie && t.mm.is_some() {
        t
    } else {
        crate::proc::threads_of(t.tgid).into_iter().find(|p| p.mm.is_some()).ok_or(-ESRCH)?
    };
    // 同じアドレス空間を使うほかのプロセス (vfork の親子、CLONE_VM)
    let mm = p.mm.as_ref().map(|m| m.id());
    let (tgid, lead) = (p.tgid, |o: &&mut crate::proc::Proc| o.is_leader() && !o.kthread && o.state != crate::proc::State::Zombie);
    let sharers = || crate::proc::live().filter(lead).filter(|o| o.tgid != tgid && o.mm.as_ref().map(|m| m.id()) == mm);
    // task_will_free_mem: みな終わりかけのときだけ
    if !p.group_exiting() || sharers().any(|o| !o.group_exiting()) {
        return Err(crate::why::inval());
    }
    // may_kill_mm_users
    may_kill(p)?;
    for o in sharers() {
        may_kill(o)?;
    }
    Ok(0)
}

/// t に SIGKILL を送ってよいか (Linux 7.5 の may_kill_task: 見えない PID の namespace のものは EINVAL)
fn may_kill(t: &crate::proc::Proc) -> Result<(), i64> {
    if hidden(t.tgid) {
        return Err(crate::why::inval());
    }
    crate::signal::can_signal(t, crate::signal::SIGKILL)
}

/// pidfd_getfd(pidfd, fd, flags): pidfd の指すものの fd を写して、いまのプロセスの fd (close-on-exec) に。相手は ptrace で
/// ATTACH できるもの (PTRACE_MODE_ATTACH_REALCREDS) だけ
pub fn getfd(pidfd: i64, fd: i64, flags: u64) -> Result<i64, i64> {
    /// 相手がこのプロセスと同じ fd の表を使っていれば ELOOP (Linux 7.5。自分の表を写しているのに気づかず回りつづけない)
    const NO_SHARED_FILES: u64 = 1;
    if flags & !NO_SHARED_FILES != 0 {
        return Err(crate::why::inval());
    }
    let (pid, _) = of_fd(pidfd)?;
    if hidden(pid) {
        return Err(-EREMOTE);
    }
    let t = task(pid).ok_or(-ESRCH)?;
    if !crate::cred::ptrace_may_access(t, true, false) {
        return Err(-EPERM);
    }
    // 終わりかけ (ゾンビ) は fd の表がもうない
    let theirs = t.files.as_ref().filter(|_| t.state != crate::proc::State::Zombie).ok_or(-ESRCH)?;
    if flags & NO_SHARED_FILES != 0 && crate::proc::current().files.as_ref().is_some_and(|f| f.id() == theirs.id()) {
        return Err(-ELOOP);
    }
    let f = if fd < 0 { None } else { theirs.get().get_other(fd as u64).map(|(f, _)| f) };
    let f = f.ok_or(-EBADF)?;
    let n = crate::proc::current().files().add(f, true, 0)?;
    Ok(n as i64)
}

/// pidfd_send_signal(pidfd, sig, info, flags)
pub fn send_signal(pidfd: i64, sig: i32, info: usize, flags: u64) -> Result<i64, i64> {
    use crate::signal::{SI_TKILL, SI_USER, SigInfo};
    const THREAD: u64 = 1;
    const THREAD_GROUP: u64 = 2;
    const PROCESS_GROUP: u64 = 4;
    const ALL: u64 = THREAD | THREAD_GROUP | PROCESS_GROUP;
    #[derive(PartialEq, PartialOrd)]
    enum Ty {
        Pid,
        Tgid,
        Pgid,
    }
    if flags & !ALL != 0 || (flags & ALL).count_ones() > 1 {
        return Err(crate::why::inval());
    }
    let me = crate::proc::current();
    let (pid, thread) = match pidfd as i32 {
        SELF_THREAD => (me.pid, true),
        SELF_THREAD_GROUP => (me.tgid, false),
        _ => {
            let (pid, thread) = of_fd(pidfd)?;
            // 見えない PID の namespace のもの
            if hidden(pid) {
                return Err(crate::why::inval());
            }
            (pid, thread)
        }
    };
    let ty = match flags {
        THREAD => Ty::Pid,
        THREAD_GROUP => Ty::Tgid,
        PROCESS_GROUP => Ty::Pgid,
        _ if thread => Ty::Pid,
        _ => Ty::Tgid,
    };
    let si = if info != 0 {
        // siginfo_t (128 バイト): si_signo、si_errno、si_code、そして si_pid、si_uid、si_value
        let mut b = [0u8; 128];
        copy_in(info, &mut b)?;
        let w = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        if w(0) != sig {
            return Err(crate::why::inval());
        }
        // カーネルの印 (0 以上と SI_TKILL) を名のれるのは、自分 (のスレッドグループ) へだけ
        let code = w(8);
        if (me.pid != pid || ty > Ty::Tgid) && (code >= 0 || code == SI_TKILL) {
            return Err(-EPERM);
        }
        let spid = w(16) as u32;
        SigInfo { code, pid: crate::ns::to_global(spid).unwrap_or(spid), uid: w(20) as u32, value: u64::from_le_bytes(b[24..32].try_into().unwrap()), ..SigInfo::ZERO }
    } else {
        SigInfo::from(if ty == Ty::Pid { SI_TKILL } else { SI_USER })
    };
    match ty {
        // pidfd の指すプロセスの番号のプロセスグループ (Linux の kill_pgrp_info)
        Ty::Pgid => crate::signal::send_pgrp_info(pid, sig, si),
        Ty::Pid => crate::signal::send_pid_info(pid, true, sig, si),
        Ty::Tgid => crate::signal::send_pid_info(pid, false, sig, si),
    }
}
