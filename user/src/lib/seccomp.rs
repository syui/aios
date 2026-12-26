// seccomp のフィルタを作ってかける (aibox など)。システムコールの番号は libc の SYS_* (aarch64 と x86_64 でちがう)
//   restrict(deny, kill): deny のものは EPERM で返し、kill のものは呼んだらプロセスを止める。ほかは許す。
//   ほかの arch から呼ばれたら止める (番号がちがうので)
//   restrict_image は image (aibox --image) のもの: DEFAULT_DENY と IMAGE_DENY をあわせると、Docker の既定の seccomp が
//   止めるもの (aios のカーネルにあるもののうち) をみな止める。test/image-seccomp.py がたしかめる
//   先に prctl(PR_SET_NO_NEW_PRIVS) が要る (aibox は landlock のためにもうしている)
#![allow(dead_code)]

/// 砂場の中ではいらない、カーネルの深いところにさわるもの (ふつうのコマンドは使わない)。
/// sethostname は止めない (aibox はホスト名を分けるので、中で変えても外には見えない)
pub const DEFAULT_DENY: &[&str] = &[
    "ptrace", "process_vm_readv", "process_vm_writev", "perf_event_open", "bpf", "userfaultfd", "kexec_load", "kexec_file_load", "init_module", "finit_module",
    "delete_module", "reboot", "mount", "umount2", "pivot_root", "swapon", "swapoff", "acct", "keyctl", "add_key", "request_key", "settimeofday", "clock_settime",
    "adjtimex", "clock_adjtime", "open_by_handle_at", "name_to_handle_at", "quotactl", "quotactl_fd", "iopl", "ioperm", "open_tree", "move_mount", "fsopen", "fsconfig", "fsmount",
    "fspick", "mount_setattr", "open_tree_attr",
];

/// image ではさらに (Docker の既定が止めるもの): namespace、io_uring、ほかのプロセスの fd やメモリ、カーネルの記録、
/// NUMA、まだ広く使われていない新しいもの。clone3 は ENOSYS (libc は clone でやりなおす。clone は namespace の印を見る)
pub const IMAGE_DENY: &[&str] = &[
    "chroot", "fchroot", "unshare", "setns", "listns", "sethostname", "setdomainname", "io_uring_setup", "io_uring_enter", "io_uring_register", "fanotify_init",
    "kcmp", "pidfd_getfd", "process_madvise", "syslog", "vhangup", "get_mempolicy", "mbind", "set_mempolicy", "lsm_get_self_attr", "lsm_set_self_attr",
    "lsm_list_modules", "futex_wake2", "futex_wait2", "futex_requeue2", "file_getattr", "file_setattr",
];

macro_rules! calls {
    ($($n:ident,)*) => { &[$((stringify!($n), libc::$n as u32),)*] };
}
/// SYS_名前 と番号
const CALLS: &[(&str, u32)] = calls![
    SYS_ioctl, SYS_mknodat, SYS_mkdirat, SYS_unlinkat, SYS_symlinkat, SYS_linkat, SYS_renameat, SYS_umount2, SYS_mount, SYS_pivot_root, SYS_chroot,
    SYS_fchmod, SYS_fchmodat, SYS_fchownat, SYS_fchown, SYS_openat, SYS_close, SYS_pipe2, SYS_quotactl, SYS_read, SYS_write, SYS_sendfile, SYS_acct,
    SYS_capset, SYS_personality, SYS_exit, SYS_exit_group, SYS_unshare, SYS_futex, SYS_nanosleep, SYS_kexec_load, SYS_init_module, SYS_delete_module,
    SYS_clock_settime, SYS_syslog, SYS_ptrace, SYS_sched_setscheduler, SYS_kill, SYS_tkill, SYS_tgkill, SYS_rt_sigreturn, SYS_setpriority, SYS_reboot,
    SYS_setregid, SYS_setgid, SYS_setreuid, SYS_setuid, SYS_setresuid, SYS_setresgid, SYS_setfsuid, SYS_setfsgid, SYS_setpgid, SYS_setsid,
    SYS_setgroups, SYS_uname, SYS_sethostname, SYS_setdomainname, SYS_setrlimit, SYS_umask, SYS_prctl, SYS_settimeofday, SYS_adjtimex, SYS_getpid,
    SYS_getppid, SYS_getuid, SYS_geteuid, SYS_socket, SYS_socketpair, SYS_bind, SYS_listen, SYS_accept, SYS_connect, SYS_sendto, SYS_recvfrom,
    SYS_add_key, SYS_request_key, SYS_keyctl, SYS_clone, SYS_execve, SYS_mmap, SYS_swapon, SYS_swapoff, SYS_mprotect, SYS_perf_event_open,
    SYS_accept4, SYS_wait4, SYS_prlimit64, SYS_name_to_handle_at, SYS_open_by_handle_at, SYS_clock_adjtime, SYS_setns, SYS_process_vm_readv,
    SYS_process_vm_writev, SYS_finit_module, SYS_seccomp, SYS_getrandom, SYS_memfd_create, SYS_bpf, SYS_execveat, SYS_userfaultfd, SYS_io_uring_setup,
    SYS_io_uring_enter, SYS_io_uring_register, SYS_clone3, SYS_landlock_create_ruleset, SYS_fanotify_init, SYS_kcmp, SYS_vhangup, SYS_get_mempolicy, SYS_mbind,
    SYS_set_mempolicy,
];
/// libc の aarch64 の musl にないもの
#[cfg(target_arch = "aarch64")]
const MORE: &[(&str, u32)] = &[("SYS_kexec_file_load", 294)];
/// x86_64 だけのもの
#[cfg(target_arch = "x86_64")]
const MORE: &[(&str, u32)] = calls![SYS_kexec_file_load, SYS_iopl, SYS_ioperm, SYS_modify_ldt, SYS_open, SYS_creat, SYS_unlink, SYS_rename, SYS_mkdir, SYS_chmod, SYS_chown, SYS_fork, SYS_vfork,];

/// 新しいもの (424 からは、どの arch でも同じ番号)。libc にあるとはかぎらない
const NEW: &[(&str, u32)] = &[
    ("SYS_open_tree", 428), ("SYS_move_mount", 429), ("SYS_fsopen", 430), ("SYS_fsconfig", 431), ("SYS_fsmount", 432), ("SYS_fspick", 433), ("SYS_mount_setattr", 442),
    ("SYS_open_tree_attr", 467), ("SYS_pidfd_getfd", 438), ("SYS_process_madvise", 440), ("SYS_futex_wake2", 454), ("SYS_futex_wait2", 455), ("SYS_futex_requeue2", 456),
    ("SYS_lsm_get_self_attr", 459), ("SYS_lsm_set_self_attr", 460), ("SYS_lsm_list_modules", 461), ("SYS_file_getattr", 468), ("SYS_file_setattr", 469),
    ("SYS_quotactl_fd", 443), ("SYS_listns", 470), ("SYS_fchroot", 472),
];

/// 名前 (か数) からシステムコールの番号
pub fn number(name: &str) -> Option<u32> {
    name.parse().ok().or_else(|| CALLS.iter().chain(MORE).chain(NEW).find(|(n, _)| n.strip_prefix("SYS_") == Some(name)).map(|(_, v)| *v))
}

/// AUDIT_ARCH_AARCH64 と AUDIT_ARCH_X86_64
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc000_00b7;
#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000_003e;
/// x86_64 の x32 の番号の印 (同じ arch で、ほかの番号から同じものを呼べるので、みな止める。aarch64 にはない番号)
const X32: u32 = 0x4000_0000;
const RET_KILL_PROCESS: u32 = 0x8000_0000;
const RET_ERRNO: u32 = 0x0005_0000;
const RET_ALLOW: u32 = 0x7fff_0000;
const EPERM: u32 = 1;
const ENOSYS: u32 = 38;
/// clone の namespace の印 (CLONE_NEWNS、NEWCGROUP、NEWUTS、NEWIPC、NEWUSER、NEWPID、NEWNET)
const CLONE_NEW: u32 = 0x7e02_0000;

#[repr(C)]
#[derive(Clone, Copy)]
struct Insn {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

const fn ld_abs(k: u32) -> Insn {
    Insn { code: 0x20, jt: 0, jf: 0, k }
}
const fn jeq(k: u32, jt: u8, jf: u8) -> Insn {
    Insn { code: 0x15, jt, jf, k }
}
const fn jge(k: u32, jt: u8, jf: u8) -> Insn {
    Insn { code: 0x35, jt, jf, k }
}
const fn jset(k: u32, jt: u8, jf: u8) -> Insn {
    Insn { code: 0x45, jt, jf, k }
}
const fn ret(k: u32) -> Insn {
    Insn { code: 0x06, jt: 0, jf: 0, k }
}

/// フィルタ (BPF の命令の並び) を作る。image なら、clone3、personality (アドレスをずらすのをやめられる)、clone の namespace の印も
fn program(deny: &[u32], kill: &[u32], image: bool) -> Vec<Insn> {
    let mut p = vec![ld_abs(4), jeq(ARCH, 1, 0), ret(RET_KILL_PROCESS), ld_abs(0), jge(X32, 0, 1), ret(RET_KILL_PROCESS)];
    for &n in kill {
        p.push(jeq(n, 0, 1));
        p.push(ret(RET_KILL_PROCESS));
    }
    for &n in deny {
        p.push(jeq(n, 0, 1));
        p.push(ret(RET_ERRNO | EPERM));
    }
    if image {
        p.extend([jeq(libc::SYS_clone3 as u32, 0, 1), ret(RET_ERRNO | ENOSYS)]);
        // args[0] の下の 32 ビット。personality は、ふつうのもの (PER_LINUX、PER_LINUX32、UNAME26 の印) と、読むだけ (-1)
        p.extend([jeq(libc::SYS_personality as u32, 0, 8), ld_abs(16), jeq(0, 5, 0), jeq(8, 4, 0), jeq(0x20000, 3, 0), jeq(0x20008, 2, 0), jeq(u32::MAX, 1, 0)]);
        p.extend([ret(RET_ERRNO | EPERM), ret(RET_ALLOW)]);
        p.extend([jeq(libc::SYS_clone as u32, 0, 3), ld_abs(16), jset(CLONE_NEW, 0, 1), ret(RET_ERRNO | EPERM)]);
    }
    p.push(ret(RET_ALLOW));
    p
}

#[repr(C)]
struct Fprog {
    len: u16,
    filter: *const Insn,
}

/// フィルタをかける (外せない。子と exec したものにも引き継がれる)
pub fn restrict(deny: &[u32], kill: &[u32]) -> Result<(), String> {
    install(program(deny, kill, false))
}

/// image のもの (deny のほかに IMAGE_DENY、clone3、personality、clone の namespace)
pub fn restrict_image(deny: &[u32], kill: &[u32]) -> Result<(), String> {
    let deny: Vec<u32> = deny.iter().copied().chain(IMAGE_DENY.iter().filter_map(|n| number(n))).collect();
    install(program(&deny, kill, true))
}

fn install(p: Vec<Insn>) -> Result<(), String> {
    let f = Fprog { len: p.len() as u16, filter: p.as_ptr() };
    // SECCOMP_SET_MODE_FILTER (1)
    let r = unsafe { libc::syscall(libc::SYS_seccomp, 1, 0, &f as *const Fprog) };
    if r != 0 {
        return Err(format!("seccomp: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}
