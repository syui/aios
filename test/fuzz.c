// でたらめなシステムコールでカーネルが倒れないか (Linux の trinity と syzkaller の考えの、いちばん小さな形)。使いすての VM の中だけで
// 動かす (test/fuzz.py が、これを 1 番のプロセスにして起こす)。
//   fuzz 秒 種 [同時の数]     1 番なら、カーネルのコマンドラインの fuzz=秒,種,同時の数
// 1 回ごとに、新しいユーザーの namespace (半分は PID、mount、NET なども) の中でプロセスを 1 つ起こし、種から決まる順でシステムコールを
// 呼びつづける。引数は、だいたい形の合うもの (いろいろな fd、パス、入れ物、大きさ、フラグ) と、でたらめなもの。落ちるのはプロセスだけで、
// カーネルは倒れず、あとでほかのプログラムがふつうに動き、メモリがもどること
//   fuzz=秒,種,0     どこを通ったかを数えるカーネル (kernel/src/cov.rs) で: 新しいところに届いた呼び出しの列をのこし、それを少しずつ変えて育てる
//                    (Linux の KCOV と syzkaller の考え)。/corpus があれば、そこから。/prog があれば、そのひとつだけを何度も (しくじった
//                    ときの列。どのカーネルでも)
//   /corpus があって、数が 0 でなければ、その列 (半分は少し変えて) を数人でいっしょに (競争をさがす: ゆずるカーネル AIOS_YIELD で)
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <ftw.h>
#include <grp.h>
#include <linux/netlink.h>
#include <net/if.h>
#include <netinet/in.h>
#include <poll.h>
#include <sched.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/resource.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/timerfd.h>
#include <sys/sendfile.h>
#include <sys/un.h>
#include <sys/uio.h>
#include <sys/xattr.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef SYS_statmount
#define SYS_statmount 457
#define SYS_listmount 458
#endif
#ifndef SYS_memfd_secret
#define SYS_memfd_secret 447
#endif

static uint64_t x;
static uint64_t rnd(void) {
    x ^= x << 13, x ^= x >> 7, x ^= x << 17;
    return x * 0x2545f4914f6cdd1dull >> 16;
}
#define R(n) (rnd() % (n))

#define BUF (256 * 1024)
static unsigned char *buf; // うしろの 1 ページは、さわれない
static int fds[64], nfd;
static int tcp[2];

// 引数の種類
enum { NO, FD, PTR, LEN, INT, FLAG, PATH, OFF, MEM, SIG, PIDT, ID, DIRFD, SMALL, QUOTA, CMD };

static const char *paths[] = {
    ".", "..", "/", "a", "b", "d", "d/e", "a/x", "l", "fifo", "sock", "/proc/self/maps", "/proc/self/mem", "/proc/self/fd", "/proc/self/ns/net",
    "/proc/self/status", "/proc/self/task", "/proc/self/uid_map", "/proc/self/gid_map", "/proc/self/setgroups", "/proc/self/oom_score_adj",
    "/proc/self/attr/current", "/proc/meminfo", "/proc/sys/kernel/hostname", "/proc/sys/net/ipv4/ip_forward", "/proc/net/tcp", "/proc/mounts",
    "/proc/1/root", "/proc/self/exe", "/proc/self/cwd/a", "/proc/self/environ", "/proc/self/pagemap", "/proc/self/smaps", "/dev/null", "/dev/zero",
    "/dev/full", "/dev/random", "/dev/tty", "/dev/ptmx", "/dev/shm", "/dev/fuse", "/dev/kmsg", "/sys", "/sys/fs/cgroup", "/sys/class/net/lo/mtu",
    "/tmp", "", "tmpfs", "proc", "sysfs", "devpts", "cgroup2", "mqueue", "ext4", "user.x", "security.capability", "system.posix_acl_access",
};
#define N(a) (sizeof(a) / sizeof *(a))

static uint64_t odd(void) {
    static const uint64_t v[] = { 0, 1, 2, 3, 7, 8, 15, 16, 24, 63, 64, 100, 127, 128, 255, 256, 511, 512, 1000, 1024, 4095, 4096, 4097, 8192, 65535, 65536,
        0x7fffffff, 0x80000000, 0xffffffff, 0x100000000, 0x7fffffffffffffff, 0x8000000000000000, -1, -2, -4096, -4095, 0x7ffffffff000, 0x800000000000, 0xffff800000000000 };
    uint64_t a = v[R(N(v))];
    return R(6) ? a : R(2) ? a + R(9) - 4 : rnd();
}

static void *ptr(void) {
    switch (R(24)) {
    case 0: return 0;
    case 1: return (void *)odd();
    case 2: return buf + BUF - R(64);        // さわれないページにかかる
    case 3: return (void *)0xffffffff80000000; // カーネルの番地
    default: return buf + R(BUF / 8 - 8) * 8;
    }
}

static int fd(void) {
    switch (R(20)) {
    case 0: return -1;
    case 1: return AT_FDCWD;
    case 2: return odd();
    case 3: return R(80);
    default: return fds[R(nfd)];
    }
}

// 入れ物に、いろいろな値とほかの入れ物の番地を (iovec、msghdr、sockaddr、epoll_event などに見えるもの)
static void fill(void) {
    int n = 1 + R(24);
    uint64_t *p = (uint64_t *)(buf + R(BUF / 8 - 64) * 8);
    for (int i = 0; i < n; i++) switch (R(8)) {
        case 0: case 1: p[i] = (uint64_t)ptr(); break;
        case 2: p[i] = R(4096); break;
        case 3: p[i] = fd(); break;
        case 4: p[i] = R(64) | R(64) << 32; break;
        case 5: p[i] = 1ull << R(64); break;
        case 6: strcpy((char *)&p[i], paths[R(6)]); break;
        default: p[i] = odd();
    }
    if (!R(4)) { // 番地
        struct sockaddr_in a = { AF_INET, htons(R(4) ? 1 + R(3) * 4000 : R(65536)), { htonl(R(4) ? INADDR_LOOPBACK : rnd()) } };
        struct sockaddr_in6 b = { AF_INET6, a.sin_port, 0, IN6ADDR_LOOPBACK_INIT };
        struct sockaddr_un c = { AF_UNIX, "sock" };
        if (R(2)) c.sun_path[0] = 0;
        R(3) ? memcpy(p, &a, sizeof a) : R(2) ? memcpy(p, &b, sizeof b) : memcpy(p, &c, 16);
    }
}

static uint64_t arg(int t) {
    if (!R(40)) return odd();
    switch (t) {
    case FD: return fd();
    case PTR: return (uint64_t)ptr();
    case LEN: return R(3) ? R(R(2) ? 256 : 70000) : odd();
    case INT: return R(3) ? R(64) : odd();
    case SMALL: return R(8);
    case QUOTA: return (0x800007u + R(3)) << 8 | R(4);
    case FLAG: { uint64_t f = 0; for (int i = R(4); i; i--) f |= 1ull << R(R(4) ? 24 : 64); return f; }
    case PATH: { char *p = (char *)ptr(); if (p < (char *)buf || p > (char *)buf + BUF - 64) return (uint64_t)p; strcpy(p, paths[R(N(paths))]); return (uint64_t)p; }
    case OFF: return R(2) ? R(200000) : odd();
    case MEM: return R(8) ? (uint64_t)buf + R(BUF / 4096) * 4096 : R(2) ? 0x10000000 + R(256) * 4096 : odd();
    case SIG: { int s = R(65); return (s == SIGKILL || s == SIGSTOP) && R(20) ? 0 : s; }
    case PIDT: return R(3) ? getpid() : R(3) ? 0 : R(2) ? 1 + R(4) : odd();
    case ID: return R(3) ? 0 : R(2) ? 1000 : odd();
    case DIRFD: return R(3) ? AT_FDCWD : fd();
    case CMD: return R(2) ? R(64) : R(2) ? 1024 + R(20) : 0x5400 + R(0x60);
    }
    return odd();
}

static const struct call { short nr; unsigned char a[6]; } calls[] = {
#ifndef SYS_memfd_secret // musl の aarch64 のヘッダーにはない
#define SYS_memfd_secret 447
#endif
#ifndef SYS_quotactl_fd
#define SYS_quotactl_fd 443
#endif
#define C(n, ...) { SYS_##n, { __VA_ARGS__ } }
    C(read, FD, PTR, LEN), C(write, FD, PTR, LEN), C(readv, FD, PTR, SMALL), C(writev, FD, PTR, SMALL), C(pread64, FD, PTR, LEN, OFF), C(pwrite64, FD, PTR, LEN, OFF),
    C(preadv2, FD, PTR, SMALL, OFF, NO, FLAG), C(pwritev2, FD, PTR, SMALL, OFF, NO, FLAG), C(lseek, FD, OFF, SMALL), C(close, INT), C(close_range, INT, INT, SMALL),
    C(openat, DIRFD, PATH, FLAG, INT), C(openat2, DIRFD, PATH, PTR, INT), C(dup, FD), C(dup3, FD, INT, FLAG), C(fcntl, FD, CMD, INT), C(fcntl, FD, CMD, PTR),
    C(ioctl, FD, CMD, PTR), C(ioctl, FD, CMD, INT), C(flock, FD, SMALL), C(fstat, FD, PTR), C(statx, DIRFD, PATH, FLAG, FLAG, PTR), C(fstatfs, FD, PTR), C(statfs, PATH, PTR),
    C(getdents64, FD, PTR, LEN), C(ftruncate, FD, OFF), C(fallocate, FD, FLAG, OFF, OFF), C(fsync, FD), C(fdatasync, FD), C(sync_file_range, FD, OFF, OFF, SMALL),
    C(mkdirat, DIRFD, PATH, INT), C(unlinkat, DIRFD, PATH, FLAG), C(symlinkat, PATH, DIRFD, PATH), C(linkat, DIRFD, PATH, DIRFD, PATH, FLAG), C(mknodat, DIRFD, PATH, FLAG, INT),
    C(renameat2, DIRFD, PATH, DIRFD, PATH, SMALL), C(readlinkat, DIRFD, PATH, PTR, LEN), C(faccessat2, DIRFD, PATH, SMALL, FLAG), C(fchmodat, DIRFD, PATH, INT), C(fchownat, DIRFD, PATH, ID, ID, FLAG),
    C(utimensat, DIRFD, PATH, PTR, FLAG), C(chdir, PATH), C(fchdir, FD), C(chroot, PATH), C(umask, INT), C(truncate, PATH, OFF),
    C(setxattr, PATH, PATH, PTR, LEN, SMALL), C(getxattr, PATH, PATH, PTR, LEN), C(listxattr, PATH, PTR, LEN), C(removexattr, PATH, PATH), C(fsetxattr, FD, PATH, PTR, LEN, SMALL),
    C(mmap, MEM, LEN, SMALL, FLAG, FD, MEM), C(mmap, MEM, LEN, SMALL, FLAG, FD, NO), C(munmap, MEM, LEN), C(mprotect, MEM, LEN, SMALL), C(mremap, MEM, LEN, LEN, SMALL, MEM), C(madvise, MEM, LEN, INT),
    C(mlock2, MEM, LEN, SMALL), C(munlock, MEM, LEN), C(mlockall, SMALL), C(munlockall), C(mincore, MEM, LEN, PTR), C(msync, MEM, LEN, SMALL), C(brk, MEM), C(membarrier, FLAG, SMALL), C(process_madvise, FD, PTR, SMALL, INT, NO),
    C(socket, SMALL, SMALL, SMALL), C(socket, INT, FLAG, INT), C(socketpair, SMALL, SMALL, NO, PTR), C(bind, FD, PTR, LEN), C(connect, FD, PTR, LEN), C(listen, FD, INT), C(accept4, FD, PTR, PTR, FLAG),
    C(getsockname, FD, PTR, PTR), C(getpeername, FD, PTR, PTR), C(sendto, FD, PTR, LEN, FLAG, PTR, LEN), C(recvfrom, FD, PTR, LEN, FLAG, PTR, PTR), C(sendmsg, FD, PTR, FLAG), C(recvmsg, FD, PTR, FLAG),
    C(sendmmsg, FD, PTR, SMALL, FLAG), C(recvmmsg, FD, PTR, SMALL, FLAG, PTR), C(shutdown, FD, SMALL), C(setsockopt, FD, SMALL, INT, PTR, LEN), C(setsockopt, FD, INT, INT, PTR, INT), C(getsockopt, FD, SMALL, INT, PTR, PTR),
    C(sendfile, FD, FD, PTR, LEN), C(splice, FD, PTR, FD, PTR, LEN, SMALL), C(tee, FD, FD, LEN, SMALL), C(vmsplice, FD, PTR, SMALL, SMALL), C(copy_file_range, FD, PTR, FD, PTR, LEN, NO), C(pipe2, PTR, FLAG),
    C(epoll_create1, FLAG), C(epoll_ctl, FD, SMALL, FD, PTR), C(epoll_pwait, FD, PTR, INT, SMALL, PTR, LEN), C(ppoll, PTR, SMALL, PTR, PTR, LEN), C(pselect6, INT, PTR, PTR, PTR, PTR, PTR),
    C(eventfd2, INT, FLAG), C(signalfd4, FD, PTR, LEN, FLAG), C(timerfd_create, SMALL, FLAG), C(timerfd_settime, FD, SMALL, PTR, PTR), C(timerfd_gettime, FD, PTR),
    C(inotify_init1, FLAG), C(inotify_add_watch, FD, PATH, FLAG), C(inotify_rm_watch, FD, INT), C(fanotify_init, FLAG, FLAG), C(fanotify_mark, FD, FLAG, FLAG, DIRFD, PATH), C(memfd_create, PATH, FLAG), C(memfd_secret, FLAG),
    C(rt_sigaction, SIG, PTR, PTR, LEN), C(rt_sigprocmask, SMALL, PTR, PTR, LEN), C(rt_sigpending, PTR, LEN), C(rt_sigtimedwait, PTR, PTR, PTR, LEN), C(rt_sigqueueinfo, PIDT, SIG, PTR), C(sigaltstack, PTR, PTR), C(kill, PIDT, SIG), C(tgkill, PIDT, PIDT, SIG),
    C(setitimer, SMALL, PTR, PTR), C(getitimer, SMALL, PTR), C(timer_create, SMALL, PTR, PTR), C(timer_settime, SMALL, SMALL, PTR, PTR), C(timer_delete, SMALL), C(clock_gettime, INT, PTR), C(clock_nanosleep, SMALL, SMALL, PTR, PTR), C(clock_adjtime, INT, PTR), C(clock_settime, SMALL, PTR),
    C(futex, PTR, INT, INT, PTR, PTR, INT), C(futex_waitv, PTR, SMALL, FLAG, PTR, SMALL), C(set_robust_list, PTR, LEN), C(get_robust_list, PIDT, PTR, PTR), C(rseq, PTR, LEN, SMALL, INT),
    C(getrlimit, INT, PTR), C(prlimit64, PIDT, INT, PTR, PTR), C(getrusage, SMALL, PTR), C(sched_setaffinity, PIDT, LEN, PTR), C(sched_getaffinity, PIDT, LEN, PTR), C(sched_setscheduler, PIDT, SMALL, PTR), C(sched_setattr, PIDT, PTR, SMALL), C(sched_getattr, PIDT, PTR, LEN, SMALL), C(setpriority, SMALL, PIDT, INT), C(ioprio_set, SMALL, PIDT, INT),
    C(prctl, INT, INT, INT, INT, INT), C(prctl, INT, PTR, PTR, INT, INT), C(capget, PTR, PTR), C(capset, PTR, PTR), C(setresuid, ID, ID, ID), C(setresgid, ID, ID, ID), C(setgroups, SMALL, PTR), C(getgroups, INT, PTR), C(setpgid, PIDT, PIDT), C(setsid), C(personality, FLAG),
    C(unshare, FLAG), C(setns, FD, FLAG), C(mount, PATH, PATH, PATH, FLAG, PTR), C(umount2, PATH, SMALL), C(pivot_root, PATH, PATH), C(fsopen, PATH, SMALL), C(fsconfig, FD, SMALL, PATH, PATH, FD), C(fsmount, FD, SMALL, FLAG), C(fspick, DIRFD, PATH, SMALL), C(open_tree, DIRFD, PATH, FLAG), C(move_mount, FD, PATH, DIRFD, PATH, FLAG), C(mount_setattr, DIRFD, PATH, FLAG, PTR, LEN), C(statmount, PTR, PTR, LEN, SMALL), C(listmount, PTR, PTR, SMALL, SMALL),
    C(sethostname, PTR, LEN), C(setdomainname, PTR, LEN), C(uname, PTR), C(sysinfo, PTR), C(syslog, SMALL, PTR, LEN), C(getrandom, PTR, LEN, SMALL), C(getcpu, PTR, PTR, PTR), C(getcwd, PTR, LEN),
    C(process_vm_readv, PIDT, PTR, SMALL, PTR, SMALL, NO), C(process_vm_writev, PIDT, PTR, SMALL, PTR, SMALL, NO), C(kcmp, PIDT, PIDT, SMALL, FD, FD), C(pidfd_open, PIDT, FLAG), C(pidfd_getfd, FD, FD, NO), C(pidfd_send_signal, FD, SIG, PTR, SMALL), C(ptrace, INT, PIDT, PTR, PTR), C(ptrace, 0x4200, PIDT, PTR, PTR),
    C(wait4, PIDT, PTR, SMALL, PTR), C(waitid, SMALL, PIDT, PTR, FLAG, PTR), C(clone3, PTR, LEN), C(execveat, FD, PATH, PTR, PTR, FLAG),
    C(shmget, SMALL, LEN, FLAG), C(shmat, SMALL, MEM, FLAG), C(shmctl, SMALL, SMALL, PTR), C(shmdt, MEM), C(semget, SMALL, SMALL, FLAG), C(semop, SMALL, PTR, SMALL), C(semctl, SMALL, SMALL, INT, PTR), C(msgget, SMALL, FLAG), C(msgsnd, SMALL, PTR, LEN, FLAG), C(msgrcv, SMALL, PTR, LEN, SMALL, FLAG), C(msgctl, SMALL, SMALL, PTR),
    C(mq_open, PATH, FLAG, INT, PTR), C(mq_timedsend, FD, PTR, LEN, INT, PTR), C(mq_timedreceive, FD, PTR, LEN, PTR, PTR), C(mq_notify, FD, PTR), C(mq_unlink, PATH),
    C(io_setup, INT, PTR), C(io_submit, PTR, SMALL, PTR), C(io_getevents, PTR, SMALL, SMALL, PTR, PTR), C(io_destroy, PTR), C(io_uring_setup, SMALL, PTR), C(io_uring_enter, FD, INT, INT, FLAG, PTR, LEN), C(io_uring_register, FD, INT, PTR, INT),
    C(perf_event_open, PTR, PIDT, SMALL, FD, FLAG), C(bpf, INT, PTR, LEN), C(userfaultfd, FLAG), C(add_key, PATH, PATH, PTR, LEN, INT), C(request_key, PATH, PATH, PATH, INT), C(keyctl, INT, INT, INT, INT, INT), C(keyctl, INT, INT, PTR, LEN, INT),
    C(quotactl_fd, FD, QUOTA, SMALL, PTR), C(seccomp, SMALL, FLAG, PTR), C(landlock_create_ruleset, PTR, LEN, SMALL), C(landlock_add_rule, FD, SMALL, PTR, SMALL), C(landlock_restrict_self, FD, SMALL), C(name_to_handle_at, DIRFD, PATH, PTR, PTR, FLAG), C(open_by_handle_at, FD, PTR, FLAG), C(cachestat, FD, PTR, PTR, SMALL), C(quotactl, INT, PATH, ID, PTR), C(acct, PATH), C(swapon, PATH, FLAG), C(reboot, INT, INT, INT, PTR), C(kexec_load, PTR, SMALL, PTR, FLAG), C(init_module, PTR, LEN, PTR),
};

static void add(int f) { if (f >= 0 && nfd < 64) fds[nfd++] = f; }

static void openings(void) {
    int p[2], up = socket(AF_INET, SOCK_DGRAM, 0);
    struct ifreq lo = { .ifr_name = "lo", .ifr_flags = IFF_UP };
    ioctl(up, SIOCSIFFLAGS, &lo), close(up);
    add(open("a", O_RDWR | O_CREAT, 0644)), add(open("b", O_RDWR | O_CREAT | O_APPEND, 0644)), add(open(".", O_RDONLY | O_DIRECTORY)), add(open("/", O_PATH));
    mkdir("d", 0755), mkdir("d/e", 0755), symlink("a", "l"), mkfifo("fifo", 0644), add(open("fifo", O_RDWR | O_NONBLOCK));
    (void)!write(fds[0], buf, 9000);
    if (!pipe2(p, R(2) ? O_NONBLOCK : 0)) add(p[0]), add(p[1]);
    if (!socketpair(AF_UNIX, R(2) ? SOCK_STREAM : SOCK_SEQPACKET, 0, p)) add(p[0]), add(p[1]);
    if (!socketpair(AF_UNIX, SOCK_DGRAM, 0, p)) add(p[0]), add(p[1]);
    static const int so[][3] = { { AF_INET, SOCK_STREAM, 0 }, { AF_INET, SOCK_DGRAM, 0 }, { AF_INET6, SOCK_STREAM, 0 }, { AF_INET6, SOCK_DGRAM, 0 }, { AF_UNIX, SOCK_STREAM, 0 },
        { AF_NETLINK, SOCK_RAW, 0 }, { AF_NETLINK, SOCK_RAW, 12 }, { AF_NETLINK, SOCK_RAW, 4 }, { AF_INET, SOCK_RAW, 1 }, { AF_INET6, SOCK_RAW, 58 }, { AF_PACKET, SOCK_RAW, 0x300 }, { AF_INET, SOCK_DGRAM, 1 } };
    for (unsigned i = 0; i < N(so); i++) if (R(2)) add(socket(so[i][0], so[i][1] | SOCK_NONBLOCK, so[i][2]));
    // つながった TCP
    struct sockaddr_in a = { AF_INET, 0, { htonl(INADDR_LOOPBACK) } };
    socklen_t n = sizeof a;
    int l = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0), c = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    if (!bind(l, (void *)&a, n) && !listen(l, 4) && !getsockname(l, (void *)&a, &n)) connect(c, (void *)&a, n), add(tcp[0] = accept4(l, 0, 0, SOCK_NONBLOCK));
    add(l), add(c), tcp[1] = c;
    add(epoll_create1(0)), add(eventfd(0, EFD_NONBLOCK)), add(timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK)), add(inotify_init1(IN_NONBLOCK));
    add(syscall(SYS_memfd_create, "m", 3)), add(syscall(SYS_pidfd_open, getpid(), 0));
    sigset_t s;
    sigfillset(&s), add(signalfd(-1, &s, SFD_NONBLOCK));
    static const char *f[] = { "/proc/self/maps", "/proc/self/mem", "/proc/self/ns/net", "/proc/self/ns/mnt", "/proc/self/ns/user", "/proc/self/status", "/proc/net/tcp", "/dev/null", "/dev/zero", "/dev/ptmx", "/dev/random", "/proc/self/task", "/dev/fuse", "/dev/rtc0", "/dev/dri/renderD128", "/dev/dri/card0", "/dev/input/event0", "/dev/snd/timer" };
    for (unsigned i = 0; i < N(f); i++) if (R(3) && nfd < 60) { int q = open(f[i], O_RDWR | O_NONBLOCK); add(q >= 0 ? q : open(f[i], O_RDONLY | O_NONBLOCK)); }
}

// ---- 形の合ったもの: でたらめな引数では奥まで届かないところ (netlink、nftables、ソケットのオプション、BPF のフィルタ、ioctl、FUSE) ----

static unsigned char msg[16384];
static int at;
static void put(const void *p, int n) { if (at + n + 8 < (int)sizeof msg) memcpy(msg + at, p, n), at += n; while (at & 3) msg[at++] = 0; }
static uint32_t few(void) { return R(3) ? R(20) : R(2) ? 1u << R(32) : odd(); }
static const char *names[] = { "t", "c", "s", "m", "o", "lo", "v0", "v1", "b0", "veth", "bridge", "dummy", "vlan", "filter", "nat", "route", "accept", "" };
static const char *exprs[] = { "payload", "cmp", "bitwise", "immediate", "lookup", "meta", "ct", "nat", "masq", "redir", "limit", "counter", "log", "reject", "dynset", "byteorder", "range", "exthdr",
    "fib", "socket", "tproxy", "notrack", "quota", "objref", "numgen", "hash", "queue", "dup", "fwd", "rt", "osf", "connlimit", "last", "inner", "flow_offload", "synproxy", "xfrm", "tunnel" };

static int open_attr(int t) { int o = at; uint16_t h[2] = { 0, t }; put(h, 4); return o; }
static void close_attr(int o) { uint16_t n = R(200) ? at - o : R(65536); memcpy(msg + o, &n, 2); }
static void attr(int t, const void *p, int n) { int o = open_attr(t); uint16_t l = 4 + n; put(p, n), memcpy(msg + o, &l, 2); }
static void num(int t, uint32_t v) { v = htonl(v); attr(t, &v, 4); }
static void name(int t) { const char *s = names[R(N(names))]; attr(t, s, strlen(s) + 1); }

// 属性をいくつか。be はネットワークの並びの数 (nftables)
static void attrs(int depth, int be, int most) {
    for (int i = R(6); i >= 0; i--) {
        int t = 1 + R(most);
        uint64_t v = few();
        switch (R(7)) {
        case 0: name(t); break;
        case 1: if (depth) { int o = open_attr(t | (R(4) ? 0x8000 : 0)); attrs(depth - 1, be, most), close_attr(o); } break;
        case 2: v = be ? (uint64_t)htonl(v) << 32 | htonl(v >> 32) : v, attr(t, &v, 8); break;
        case 3: attr(t, &v, R(9)); break;
        case 4: attr(t, buf + R(BUF - 256), R(200)); break;
        default: be ? num(t, v) : attr(t, &v, 4);
        }
    }
}

// 種類ごとの、うまくいった数と、送った数 (奥まで届いているか)
static volatile long *count; // [0] はみなで呼んだ数
enum { NFT = 1, ROUTE, DIAG, BPF, OPTION, IOCTL, FUSE, KINDS };
static void tally(int kind, int ok) { if (count) __atomic_add_fetch(&count[kind * 2 + !ok], 1, __ATOMIC_RELAXED); }

static int nlmsg(int type, int flags) {
    static uint32_t seq;
    int o = at;
    uint32_t h[4] = { 0, type | flags << 16, ++seq, 0 };
    put(h, 16);
    return o;
}
static void nlend(int o) { uint32_t n = at - o; memcpy(msg + o, &n, 4); }

// NFTA_DATA: 値か、判定
static void data(int t) {
    int o = open_attr(t | 0x8000);
    if (R(3)) { uint32_t v[4] = { few(), few(), few(), few() }; attr(1, v, R(4) ? 4 << R(3) : R(17)); }
    else { int q = open_attr(2 | 0x8000); num(1, R(3) ? R(2) : -R(6)); if (R(2)) name(2); close_attr(q); }
    close_attr(o);
}

static void nft(void) {
    static const unsigned char fam[] = { 1, 2, 10, 2, 7, 5 };
    uint32_t g = htonl(10) & 0xffff0000, f = fam[R(N(fam))];
    at = 0;
    int o = nlmsg(16, 1);
    put(&g, 4), nlend(o);
    for (int k = 1 + R(6); k; k--) {
        static const unsigned char kind[] = { 0, 3, 6, 9, 12, 18, 22, 2, 5, 8, 11, 14, 20, 25, 1, 4, 7, 10, 13, 16, 19, 21, 24 };
        int ty = kind[R(R(3) ? 7 : N(kind))];
        o = nlmsg(10 << 8 | ty, 1 | 4 | (R(3) ? 0x400 : R(16) << 8));
        put(&f, 4);
        if (!R(5)) { attrs(3, 1, 14), nlend(o); continue; }
        attr(1, "t", 2);
        if (ty == 3) { // 鎖
            attr(3, "c", 2);
            if (R(3)) {
                static const char *ct[] = { "filter", "nat", "route" };
                int q = open_attr(4 | 0x8000);
                num(1, R(R(5) ? 5 : 9)), num(2, R(2) ? 0 : R(400) - 200);
                if (R(4) == 0) name(3);
                close_attr(q), num(5, R(4) ? 1 : 0), attr(7, ct[R(3)], strlen("filter") + 1);
            }
        } else if (ty == 9 || ty == 12) { // 組と、その中身
            attr(2, R(3) ? "s" : "m", 2);
            if (ty == 9) {
                num(3, R(2) ? 0 : R(2) ? 8 : R(1 << 9)), num(4, few()), num(5, R(4) ? 4 << R(3) : few()), num(10, R(100));
                if (R(2)) num(6, R(2) ? few() : 0xffffff00), num(7, 4 << R(3));
                if (!R(3)) attrs(2, 1, 18);
            } else {
                int q = open_attr(3 | 0x8000);
                for (int e = 1 + R(4); e; e--) {
                    int w = open_attr(1 | 0x8000);
                    data(1);
                    if (R(2)) data(2);
                    if (!R(3)) num(3, R(3));
                    if (!R(4)) attrs(1, 1, 10);
                    close_attr(w);
                }
                close_attr(q);
            }
        } else if (ty == 6) { // 決まり
            attr(2, "c", 2);
            int q = open_attr(4 | 0x8000);
            for (int e = 1 + R(5); e; e--) {
                int w = open_attr(1 | 0x8000), v = R(R(2) ? 12 : N(exprs));
                attr(1, exprs[v], strlen(exprs[v]) + 1);
                int y = open_attr(2 | 0x8000);
                for (int a = 1; a < 10; a++) {
                    if (!R(4)) continue;
                    // payload、cmp、bitwise、immediate、lookup、meta …: 番号の小さい属性はレジスタか、位置と長さ
                    if ((v == 1 && a == 3) || (v == 2 && (a == 4 || a == 5 || a == 7)) || (v == 3 && a == 2) || (v == 16 && (a == 3 || a == 4))) data(a);
                    else if (v == 4 && a == 1) attr(a, R(3) ? "s" : "m", 2);
                    else if (!R(12)) attrs(1, 1, 8);
                    else num(a, R(3) ? R(R(2) ? 5 : 24) : few());
                }
                close_attr(y), close_attr(w);
            }
            close_attr(q);
        } else attrs(2, 1, 8);
        nlend(o);
    }
    o = nlmsg(17, 1);
    put(&g, 4), nlend(o);
}

static void route(void) {
    at = 0;
    for (int k = 1 + R(3); k; k--) {
        int o = nlmsg(16 + R(R(3) ? 40 : 110), 1 | (R(2) ? 0x600 : R(16) << 8) | R(8));
        uint32_t h[4] = { R(2) ? 2 : R(2) ? 10 : few(), R(4), few(), R(2) ? few() : 0 };
        if (R(2)) h[0] |= R(33) << 8;
        put(h, R(8) ? 4 << R(3) : R(17)); // rtgenmsg、ifaddrmsg、rtmsg、ifinfomsg
        attrs(3, 0, R(3) ? 20 : 64), nlend(o);
    }
}

static void to_kernel(int kind, int proto, void (*make)(void)) {
    int s = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, proto);
    struct sockaddr_nl k = { AF_NETLINK };
    make();
    if (!R(10)) for (int i = 1 + R(4); i; i--) msg[R(at)] = rnd();
    sendto(s, msg, at, MSG_DONTWAIT, (void *)&k, sizeof k);
    for (int n; (n = recv(s, buf, 65536, MSG_DONTWAIT)) > 0;)
        for (struct nlmsghdr *h = (void *)buf; NLMSG_OK(h, n); h = NLMSG_NEXT(h, n)) tally(kind, h->nlmsg_type != NLMSG_ERROR || !*(int *)NLMSG_DATA(h));
    close(s);
}

static void diag(void) {
    at = 0;
    int o = nlmsg(R(4) ? 20 : R(24), 1 | (R(3) ? 0x300 : R(16) << 8));
    uint32_t b[14] = { (R(3) ? 2 : R(40)) | (R(2) ? 6 : 17) << 8 | R(256) << 16, R(2) ? -1 : few() };
    for (int i = 2; i < 14; i++) b[i] = R(2) ? 0 : few();
    put(b, R(6) ? 56 : R(57)), attrs(1, 0, 4), nlend(o);
}

static void filter(void) {
    struct { uint16_t code; uint8_t jt, jf; uint32_t k; } f[32];
    static const uint16_t op[] = { 0x20, 0x28, 0x30, 0x40, 0x48, 0x50, 0xb1, 0, 1, 0x60, 0x61, 2, 3, 4, 0xc, 0x14, 0x24, 0x34, 0x3c, 0x94, 0x9c, 0x44, 0x54, 0x64, 0x6c, 0x74, 0x7c, 0x84, 0xa4, 5, 0x15, 0x1d, 0x25, 0x35, 0x45, 0x80, 0x81, 7, 0x87 };
    int n = 1 + R(31);
    for (int i = 0; i < n; i++) f[i].code = R(50) ? op[R(N(op))] : rnd(), f[i].jt = R(R(20) ? n - i : 256), f[i].jf = R(R(20) ? n - i : 256), f[i].k = R(3) ? R(64) : R(2) ? 0xfffff000 + R(80) : few();
    f[n - 1].code = R(2) ? 6 : 0x16, f[n - 1].k = R(2) ? 0xffff : R(100);
    struct { uint16_t n; void *f; } p = { n, f };
    tally(BPF, !setsockopt(fd(), SOL_SOCKET, R(3) ? 26 : 51, &p, sizeof p));
}

static void option(void) {
    static const short lv[] = { 1, 0, 6, 17, 41, 255, 270, 263, 58, 1, 0, 6, 41, 136, 132 };
    int f = fd(), l = lv[R(N(lv))], o = R(R(4) ? 80 : 130);
    socklen_t n = R(3) ? 4 : R(2) ? 1 << R(9) : R(300);
    uint32_t v[80];
    for (int i = 0; i < 80; i++) v[i] = few();
    tally(OPTION, !(R(4) ? setsockopt(f, l, o, v, n) : getsockopt(f, l, o, buf, &n)));
}

static void coded_ioctl(void) {
    // 番号の種類と、それを受けるもの
    static const struct { unsigned char type; const char *path; } on[] = { { 'd', "/dev/dri/card0" }, { 'd', "/dev/dri/renderD128" }, { 'd', "/dev/dri/card0" }, { 'T', "/dev/ptmx" }, { 'T', "/dev/tty" }, { 'f', "a" }, { 'X', "a" },
        { 'E', "/dev/input/event0" }, { 0xe5, "/dev/fuse" }, { 0xb7, "/proc/self/ns/mnt" }, { 0xb7, "/proc/self/ns/pid" }, { 'p', "/dev/rtc0" }, { 'U', "/dev/snd/controlC0" }, { 'A', "/dev/snd/pcmC0D0p" }, { 'T', "/dev/snd/timer" },
        { 0x12, "/dev/vda" }, { 'S', "/dev/loop-control" }, { 'L', "/dev/loop0" }, { 'U', "/dev/uhid" } };
    static int f[N(on)];
    int i = R(N(on)), sz = R(3) ? 4 << R(5) : R(300), no = R(2) ? R(32) : R(256);
    if (f[i] <= 0 && (f[i] = open(on[i].path, O_RDWR | O_NONBLOCK)) < 0) f[i] = open(on[i].path, O_RDONLY | O_NONBLOCK);
    int q = f[i] >= 0 && R(8) ? f[i] : fd();
    if (on[i].type == 'd') no = R(3) ? 0xa0 + R(0x30) : no;
    if (on[i].type == 'd' && R(4)) for (uint32_t *u = (uint32_t *)buf, k = 0; k < 64; k++) u[k] = R(3) ? R(48) : few();
    int r = ioctl(q, (on[i].type == 'T' && R(4) ? 0 : R(5) ? 3u : R(4)) << 30 | (on[i].type == 'T' && R(4) ? 0 : sz << 16) | on[i].type << 8 | no, R(2) ? (void *)buf : ptr());
    tally(IOCTL, r >= 0);
}

static void fuse(void) {
    char o[100];
    int f = open("/dev/fuse", O_RDWR | O_NONBLOCK);
    snprintf(o, sizeof o, "fd=%d,rootmode=%o,user_id=%d,group_id=%d", f, R(6) ? 040000 : 0100000, 0, 0);
    mkdir("d", 0755), mount("f", "d", "fuse", MS_NOSUID | MS_NODEV, o);
    uint32_t *q = (uint32_t *)msg;
    int first = 1;
    for (int k = 0; k < 40; k++) {
        if (!k) { pid_t c = syscall(SYS_clone, SIGCHLD, 0, 0, 0, 0); if (!c) { struct stat s; close(f), stat("d/a", &s), close(open("d/a", O_RDWR | O_CREAT, 0644)), truncate("d/a", few()), _exit(0); } }
        int n = read(f, msg, sizeof msg);
        if (n < 40) { usleep(300); continue; }
        uint32_t r[64] = { 0, R(4) || first ? 0 : -R(120), q[2], q[3] };
        for (int i = 4; i < 64; i++) r[i] = R(2) ? 0 : few();
        if (q[1] == 26 && R(8)) r[4] = 7, r[5] = 31 + R(12), r[6] = 65536, first = 0;
        r[0] = R(6) ? 16 + R(30) * 8 : R(257);
        if (q[1] == 26 && R(8)) r[0] = 16 + 64;
        if (r[1] && R(8)) r[0] = 16;
        tally(FUSE, write(f, r, r[0]) > 0);
    }
    close(f), umount2("d", MNT_DETACH);
}

static void shaped(void) {
    switch (R(12)) {
    case 0: case 1: case 2: to_kernel(NFT, 12, nft); break;
    case 3: case 4: to_kernel(ROUTE, 0, route); break;
    case 5: to_kernel(DIAG, 4, diag); break;
    case 6: filter(); break;
    case 7: case 8: option(); break;
    case 9: case 10: coded_ioctl(); break;
    case 11:
        if (!R(20)) fuse();
        else { // 規則を通るもの
            struct sockaddr_in a = { AF_INET, htons(1 + R(3) * 4000), { htonl(INADDR_LOOPBACK) } };
            int s = socket(AF_INET, SOCK_DGRAM, 0);
            sendto(s, buf, R(1200), MSG_DONTWAIT, (void *)&a, sizeof a), close(s);
        }
    }
}

static sigjmp_buf again;
static int most = 1 << 30; // 1 人が受けてよいフォールトの数

// 自分のメモリをこわしても、作りなおしてつづける
static void tick(int s) {
    if (s != SIGSEGV && s != SIGBUS && s != SIGILL && s != SIGSYS) return;
    static int many;
    if (++many > most) _exit(0);
    if (syscall(SYS_gettid) != getpid()) syscall(SYS_exit, 0); // ほかのスレッドは、ここへはもどれない
    mmap(buf, BUF, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    siglongjmp(again, 1);
}

static void hold(void) {
    static char alt[65536];
    stack_t ss = { .ss_sp = alt, .ss_size = sizeof alt };
    struct sigaction sa = { .sa_handler = tick, .sa_flags = SA_ONSTACK | SA_NODEFER };
    sigaltstack(&ss, 0);
    for (int i = 1; i < 32; i++) if (i != SIGCHLD) sigaction(i, &sa, 0);
}

// ---- 筋の通った仕事: 1 つの呼び出しではなく、いくつかがそろってはじめて奥まで届くもの ----

static int real_root;      // はじめの namespace の root のまま (機械を止めるものには書かない)
static char box[64];       // 自分の cgroup (uid 1000 のもの)

static const char *leaf(void) {
    static char n[4][24];
    static int k;
    char *p = n[k++ & 3];
    snprintf(p, 24, R(4) ? "f%d" : R(2) ? "d/f%d" : R(2) ? "d/e/a-name-that-is-long%d" : "d%d", (int)R(4));
    return p;
}

static void keep(int f) { if (f >= 0) { int i = R(nfd); if (f > 2 && fds[i] > 2 && R(2)) close(fds[i]); fds[i] = f; } }

// 写したものに触る
static char *maps_[4];
static size_t maplen[4];
static void poke(void) {
    int i = R(4);
    size_t n = maplen[i];
    if (!maps_[i]) return;
    char *p = maps_[i] + R(n / 4096) * 4096;
    switch (R(9)) {
    case 0: case 1: case 2: p[R(4096)] = rnd(); break;
    case 3: case 4: (void)*(volatile char *)(p + R(4096)); break;
    case 5: msync(p, R(n), 1 << R(3)); break;
    case 6: { static const char adv[] = { 0, 1, 2, 3, 4, 8, 9, 10, 11, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25 }; madvise(p, 4096 * (1 + R(16)), adv[R(N(adv))]); break; }
    case 7: { char *q = mremap(maps_[i], n, 4096 * (1 + R(64)), R(4) ? 1 : 5); if (q != MAP_FAILED) maps_[i] = q, maplen[i] = n; break; }
    case 8: if (R(2)) munmap(maps_[i], n), maps_[i] = 0; else mprotect(p, 4096 * (1 + R(8)), R(8)); break;
    }
}
static void map(int f, off_t off) {
    int i = R(4);
    if (maps_[i]) munmap(maps_[i], maplen[i]);
    maplen[i] = 4096 * (1 + R(R(3) ? 16 : 600));
    maps_[i] = mmap(0, maplen[i], R(4) ? 3 : R(8), (R(2) ? MAP_SHARED : MAP_PRIVATE) | (f < 0 || R(12) == 0 ? MAP_ANONYMOUS : 0) | (R(6) ? 0 : MAP_POPULATE) | (R(8) ? 0 : MAP_NORESERVE) | (R(10) ? 0 : MAP_LOCKED), f, off & ~4095);
    if (maps_[i] == MAP_FAILED) maps_[i] = 0;
    for (int k = R(8); k; k--) poke();
}

static void files(void) {
    static const int how[] = { O_RDWR | O_CREAT, O_RDWR | O_CREAT, O_RDWR | O_CREAT | O_TRUNC, O_RDWR | O_CREAT | O_APPEND, O_RDWR | O_CREAT | O_DIRECT, O_WRONLY | O_CREAT | O_EXCL, O_RDONLY, O_RDWR | O_SYNC | O_CREAT, O_PATH };
    static const int modes[] = { 0, 1, 3, 3, 8, 0x10, 0x11, 0x20, 0x40, 2 };
    static const char *xn[] = { "user.a", "user.b", "user.a-longer-name-for-the-same", "trusted.t", "security.capability", "security.s", "system.posix_acl_access", "system.posix_acl_default" };
    int f = R(6) ? open(leaf(), how[R(N(how))], 0600 | R(512)) : open(R(2) ? "." : "d", O_TMPFILE | O_RDWR, 0600), g;
    if (f < 0) f = fds[R(4)];
    for (int k = 1 + R(7); k; k--) {
        off_t at = R(4) ? R(80) * 1024 : R(2) ? R(1 << 22) : R(1 << 20) * 4096, len = R(3) ? R(20000) : R(2) ? 4096 << R(5) : 1 << R(17);
        switch (R(36)) {
        case 0: case 1: case 2: case 3: pwrite(f, buf + R(8) * 512, len, at); break;
        case 4: case 5: pread(f, buf, len, at); break;
        case 6: ftruncate(f, R(4) ? at : 0); break;
        case 7: case 8: fallocate(f, modes[R(N(modes))], at & (R(3) ? ~4095 : ~0), len & (R(3) ? ~4095 : ~0)); break;
        case 9: R(2) ? fsync(f) : R(2) ? fdatasync(f) : sync_file_range(f, at, len, R(8)); break;
        case 10: case 11: case 12: map(f, at); break;
        case 13: { off_t o = at; copy_file_range(fds[0], &o, f, 0, len, 0); break; }
        case 14: { off_t o = 0; sendfile(f, fds[0], &o, len); break; }
        case 15: lseek(f, at, R(5)); break;
        case 16: { struct { uint64_t s, l; uint32_t f, m, n, r; char e[56 * 8]; } m = { at, R(2) ? -1 : len, R(8), 0, R(9), 0 }; ioctl(f, 0xc020660b, &m); break; }
        case 17: { long v = R(4) ? 1l << R(20) : 0; ioctl(f, R(2) ? 0x40086602 : 0x80086601, &v); break; }
        case 18: { uint64_t r[4] = { fds[0], at, len, 0 }; ioctl(f, R(3) ? 0x4020940d : 0x40049409, r); break; }
        case 19: fsetxattr(f, xn[R(N(xn))], buf, R(3) ? R(120) : R(5000), R(3)); break;
        case 20: fgetxattr(f, xn[R(N(xn))], buf, R(300)), flistxattr(f, (char *)buf, R(300)), fremovexattr(f, xn[R(N(xn))]); break;
        case 21: { struct flock l = { R(3), R(3), at, R(2) ? 0 : len }; fcntl(f, R(2) ? F_SETLK : 37, &l); break; }
        case 22: fcntl(f, 1024, R(3)), fcntl(f, 1033, R(32)), fcntl(f, 1036, buf); break;
        case 23: link(leaf(), leaf()); break;
        case 24: case 25: syscall(SYS_renameat2, AT_FDCWD, leaf(), AT_FDCWD, leaf(), R(3) ? 0 : 1 + R(2)); break;
        case 26: case 27: R(4) ? unlink(leaf()) : rmdir(leaf()); break;
        case 28: symlink(R(2) ? leaf() : "a/very/long/target/that/does/not/fit/in/the/inode/itself/because/it/is/longer/than/sixty/bytes", leaf()); break;
        case 29: mkdir(leaf(), 0755); break;
        case 30: { int d = open(R(2) ? "." : "d", O_RDONLY); syscall(SYS_getdents64, d, buf, 100 + R(3000)), lseek(d, R(2) ? 0 : at, 0), syscall(SYS_getdents64, d, buf, 3000), close(d); break; }
        case 31: fchmod(f, R(010000)), fchown(f, R(2), R(2)); break;
        case 32: { char p[40]; snprintf(p, 40, "/proc/self/fd/%d", f); if (R(2)) linkat(AT_FDCWD, p, AT_FDCWD, leaf(), AT_SYMLINK_FOLLOW); else if ((g = open(p, O_RDWR)) >= 0) keep(g); break; }
        case 33: { struct timespec t[2] = { { rnd() >> 30, R(1000000000) }, { R(2) ? 0 : rnd() >> 28, R(2) ? 0x3fffffff : 0x3ffffffe } }; futimens(f, t); break; }
        case 34: { int p[2]; if (!pipe(p)) { fcntl(p[1], 1031, 4096 << R(6)), fcntl(p[1], F_SETFL, O_NONBLOCK), fcntl(p[0], F_SETFL, O_NONBLOCK); loff_t o = at; splice(f, &o, p[1], 0, len, 0), tee(p[0], fds[1], R(5000), 2), splice(p[0], 0, f, &o, len, 0), close(p[0]), close(p[1]); } break; }
        case 35: { struct { uint32_t a, n; uint64_t o, l; uint32_t b[4]; } d = { 0 }; posix_fadvise(f, at, len, R(6)), readahead(f, at, len); break; }
        }
    }
    if (R(3)) close(f); else keep(f);
}

static const char *values[] = { "0", "1", "2", "max", "100", "4096", "1M", "64M", "-1", "50000 100000", "max 100000", "1000 100000", "threaded", "domain", "+memory +cpu +io +pids", "+cpuset +hugetlb", "-memory", "254:0 rbps=1048576 wiops=100", "254:0 riops=max",
    "default 50", "254:0 200", "0-1", "0-3", "0", "root", "member", "isolated", "idle", "some 150000 1000000", "full 5000 500000", "254:0 target=1000", "0 4294967295", "0 0 4294967295", "0 1000 1", "deny", "allow", "lo", "", "\n", "999999999999999999999", "0x10", "a b c d e f g h i j", "32768 60999" };

// /proc、/sys、cgroup をでたらめに降りて、着いたファイルを読み書きする
static void walk(void) {
    static const char *from[] = { "/proc", "/proc/self", "/proc/self", "/proc/self/task/1", "/proc/sys", "/proc/sys/net", "/proc/sys/kernel", "/proc/net", "/sys", "/sys/class/net/lo", "/sys/fs/cgroup", "/sys/kernel", "/dev", "/proc/self/net", "/proc/self/fdinfo", "/proc/self/map_files", "/proc/fs", "/sys/block" };
    char p[512];
    strcpy(p, R(3) && *box ? box : from[R(N(from))]);
    if (p == strstr(p, "/sys/fs/cgroup/") && !R(3)) { strcat(p, "/x"), p[strlen(p) - 1] = "xyz"[R(3)]; R(4) ? mkdir(p, 0755) : rmdir(p); }
    for (int deep = 0; deep < 7; deep++) {
        DIR *d = opendir(p);
        if (!d) break;
        struct dirent *e;
        char got[256] = "";
        int n = 0;
        while (n < 400 && (e = readdir(d))) if (e->d_name[0] != '.' && !R(++n)) snprintf(got, 256, "%s", e->d_name);
        closedir(d);
        if (!*got || strlen(p) + strlen(got) > 500) return;
        strcat(p, "/"), strcat(p, got);
    }
    // 読むと数が消えるもの、機械を止めるもの
    if (strstr(p, "/ai/ctl") || strstr(p, "sysrq") || strstr(p, "watchdog") || strstr(p, "/kmsg") || strstr(p, "/console") || strstr(p, "/ttyA") || strstr(p, "/ttyS")) return;
    int w = !real_root || (strstr(p, "/cgroup/") && !strstr(p, "/cgroup/cgroup.")), f = open(p, (w ? O_RDWR : O_RDONLY) | O_NONBLOCK);
    if (f < 0) f = open(p, R(2) ? O_RDONLY | O_NONBLOCK : O_WRONLY | O_NONBLOCK);
    if (f < 0) return;
    for (int k = 1 + R(5); k; k--) switch (R(8)) {
        case 0: case 1: read(f, buf, 1 + R(R(2) ? 9000 : 100)); break;
        case 2: pread(f, buf, R(5000), R(3) ? R(3000) : odd()); break;
        case 3: case 4: case 5: if (w) { const char *v = values[R(N(values))]; (void)!write(f, v, strlen(v)); } break;
        case 6: { struct pollfd q = { f, POLLIN | POLLPRI }; struct stat s; poll(&q, 1, 0), fstat(f, &s), lseek(f, R(3) ? 0 : odd(), R(3)); break; }
        case 7: if (w) { int n = pread(f, buf, 3000, 0); if (n > 0) (void)!write(f, buf, n); } break;
    }
    if (R(5)) close(f); else keep(f);
}

// もう 1 人: 同じアドレス空間のスレッドか、ふつうの子。いくつか呼んで終わる (exec も)
static char stacks[2][65536] __attribute__((aligned(16)));
static int body(void *a) {
    static const char *argv[] = { "fuzz", "true", 0 };
    int k = (int)(long)a;
    for (int i = 0; i < 4; i++) { if (R(3)) poke(); else sched_yield(); }
    if (k & 1) syscall(SYS_execve, "/proc/self/exe", argv, argv + 2);
    if (k & 2) syscall(SYS_exit_group, 0);
    syscall(SYS_exit, 0);
    return 0;
}
static void folks(void) {
    static const int threads = CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD | CLONE_SYSVSEM;
    int f = R(2) ? threads : R(2) ? SIGCHLD : R(2) ? CLONE_VM | CLONE_VFORK | SIGCHLD : (int)(SIGCHLD | (rnd() & 0x7e020f00) & ~CLONE_VM), k = R(6) ? R(2) & (f != threads) : R(4), st;
    int c = clone(body, stacks[R(2)] + 65536, f, (void *)(long)k);
    if (c > 0 && R(3)) syscall(SYS_tgkill, R(2) ? getpid() : c, c, R(4) ? 0 : 1 + R(64));
    if (c > 0 && f != threads) R(4) ? waitpid(c, &st, R(4) ? 0 : WNOHANG) : syscall(SYS_wait4, -1, &st, WNOHANG | WUNTRACED, buf);
}

// つながった TCP で送り、受ける
static void talk(void) {
    static const unsigned char opt[] = { 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 13, 14, 16, 17, 18, 19, 23, 24, 25, 26, 30, 31, 35, 36, 37 };
    static const unsigned char sopt[] = { 2, 6, 7, 8, 9, 10, 12, 13, 15, 18, 19, 20, 21, 29, 35, 37, 42, 44, 46, 47, 60, 61, 62, 63, 64, 67 };
    int s = tcp[R(2)], t = tcp[R(2)], v = few();
    if (s < 0) return;
    for (int k = 1 + R(6); k; k--) switch (R(12)) {
        case 0: case 1: case 2: send(s, buf, R(R(2) ? 60000 : 200), MSG_DONTWAIT | MSG_NOSIGNAL | (R(5) ? 0 : 1 << R(28))); break;
        case 3: case 4: case 5: recv(t, buf, R(R(2) ? 60000 : 200), MSG_DONTWAIT | (R(5) ? 0 : 1 << R(28))); break;
        case 6: setsockopt(s, 6, opt[R(N(opt))], &v, 4); break;
        case 7: setsockopt(s, 1, sopt[R(N(sopt))], &v, 4); break;
        case 8: { off_t o = 0; sendfile(s, fds[0], &o, R(20000)); break; }
        case 9: if (!R(4)) shutdown(s, R(3)); break;
        case 10: { char i[300]; socklen_t n = R(300); getsockopt(s, 6, R(2) ? 11 : R(40), i, &n); break; }
        case 11: { struct linger l = { 1, 0 }; if (!R(6)) setsockopt(s, 1, 13, &l, 8), close(s), tcp[0] = tcp[1] = -1; break; }
    }
}

static void deed(void) {
    switch (R(12)) {
    case 0: case 1: case 2: case 3: case 4: files(); break;
    case 5: case 6: case 7: walk(); break;
    case 8: folks(); break;
    case 9: talk(); break;
    case 10: map(R(4) ? fd() : -1, R(64) * 4096); break;
    case 11: for (int k = R(10); k; k--) poke(); break;
    }
}

// 種から決まる 1 つの呼び出し。only は calls の番号 (-1 なら、どれでも)、tweak は引数を 1 つだけ変える種 (0 なら変えない)
static void call(int only, int verbose, long i, uint32_t tweak) {
    struct call c = calls[only >= 0 && R(3) ? (only + R(6)) % N(calls) : R(N(calls))];
    uint64_t a[6];
    for (int k = 0; k < 6; k++) a[k] = c.a[k] || R(8) ? arg(c.a[k]) : 0;
    if (!R(30)) c.nr = R(472);
    if (tweak) x = tweak * 0x9e3779b97f4a7c15ull | 1, rnd(), a[tweak % 6] = arg(c.a[tweak % 6]);
    if (c.nr == SYS_exit || c.nr == SYS_exit_group || c.nr == SYS_rt_sigreturn) return;
#ifdef SYS_vfork
    if (c.nr == SYS_vfork || c.nr == SYS_fork) return;
#endif
    if (count) __atomic_add_fetch(count, 1, __ATOMIC_RELAXED);
    if (c.nr == SYS_clone) a[0] &= ~(uint64_t)0x4100, a[1] = 0; // CLONE_VM と CLONE_VFORK は、同じスタックを取りあうだけ
    if (verbose) fprintf(stderr, "%ld: %d(%#llx, %#llx, %#llx, %#llx, %#llx, %#llx)\n", i, c.nr, (long long)a[0], (long long)a[1], (long long)a[2], (long long)a[3], (long long)a[4], (long long)a[5]);
    long r = syscall(c.nr, a[0], a[1], a[2], a[3], a[4], a[5]);
    if (verbose) fprintf(stderr, "   = %ld %d\n", r, r < 0 ? errno : 0);
    if (r > 2 && r < 256 && !R(3)) fds[R(nfd)] = r;
    if ((c.nr == SYS_clone || c.nr == SYS_clone3) && r == 0) x ^= getpid() * 0x9e3779b97f4a7c15ull;
}

// 呼び出しの列: はじめに開くものの種と、1 つごとの種。how: 1 は同じ fd の表の 2 人で (逆の順にも)、2 は ext4 の上で
#define STEPS 30
struct prog { uint64_t open; uint32_t n, how; uint64_t s[STEPS]; uint32_t tweak[STEPS]; };

static void steps(const struct prog *p, int verbose) {
    static volatile int i;
    most = 100;
    int back = p->how & 1 && syscall(SYS_clone, CLONE_FILES | CLONE_FS | SIGCHLD, 0, 0, 0, 0) == 0;
    struct itimerval t = { { 0, 500 }, { 0, 500 } };
    if (sigsetjmp(again, 0)) i++;
    for (; i < p->n; i++) {
        hold();
        sigset_t none;
        sigemptyset(&none), sigprocmask(SIG_SETMASK, &none, 0), setitimer(ITIMER_REAL, &t, 0);
        int k = back ? p->n - 1 - i : i;
        x = p->s[k] | 1, rnd();
        if (R(2) && !madvise(buf, 4096, MADV_NORMAL)) fill();
        int what = R(20);
        if (what < 2) shaped();
        else if (what < 10) deed();
        else call(-1, verbose, k, p->tweak[k]);
    }
}

static void one(uint64_t seed, const struct prog *p, int verbose, int calm) {
    x = seed * 0x9e3779b97f4a7c15ull | 1;
    for (int i = 0; i < 8; i++) rnd();
    struct rlimit as = { 1 << 30, 1 << 30 }, np = { 60, 60 }, no = { 256, 256 }, fs = { 8 << 20, 8 << 20 }, co = { 0, 0 };
    setrlimit(RLIMIT_AS, &as), setrlimit(RLIMIT_NPROC, &np), setrlimit(RLIMIT_NOFILE, &no), setrlimit(RLIMIT_FSIZE, &fs), setrlimit(RLIMIT_CORE, &co);
    buf = mmap(0, BUF + 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    mprotect(buf + BUF, 4096, PROT_NONE);
    char dir[64];
    snprintf(dir, sizeof dir, "%s/fz%llx", p && p->how & 2 ? "/fz" : "/tmp", (unsigned long long)seed);
    mkdir(dir, 0755), (void)!chdir(dir);
    openings();
    if (p) { steps(p, verbose); return; }
    if (calm) for (;;) {
        if (R(4) == 0) fill();
        if (!sigsetjmp(again, 0)) hold(), shaped();
    }
    int only = R(3) ? -1 : (int)R(N(calls)); // ときどき、近くの呼び出しだけを何度も
    static long i;
    if (sigsetjmp(again, 0)) i++;
    for (;; i++) {
        if (i % 64 == 0) {
            hold();
            sigset_t none;
            sigemptyset(&none), sigprocmask(SIG_SETMASK, &none, 0);
            struct itimerval t = { { 0, 5000 }, { 0, 5000 } };
            setitimer(ITIMER_REAL, &t, 0);
        }
        if (i % 3 == 0 && !madvise(buf, 4096, MADV_NORMAL)) fill();
        if (!R(12)) shaped();
        if (!R(12)) deed();
        call(only, verbose, i, 0);
    }
}

static long avail(const char *what) {
    char l[128];
    long k = 0;
    FILE *f = fopen("/proc/meminfo", "r");
    size_t n = strlen(what);
    while (f && fgets(l, sizeof l, f)) if (!strncmp(l, what, n)) { k = atol(l + n); break; }
    if (f) fclose(f);
    return k;
}

// /proc/meminfo の、はじめとおわりで 4 MB より変わったところ
static char mem0[4096], mem1[4096];
static void meminfo(char *b) {
    int f = open("/proc/meminfo", O_RDONLY), n = read(f, b, 4095);
    b[n > 0 ? n : 0] = 0, close(f);
}
static void changed(void) {
    for (char *l = strtok(mem1, "\n"); l; l = strtok(0, "\n")) {
        char k[64];
        long a = 0, b = 0;
        if (sscanf(l, "%63[^:]: %ld", k, &b) != 2) continue;
        char *o = strstr(mem0, k);
        if (o) sscanf(o + strlen(k) + 1, "%ld", &a);
        if (labs(b - a) > 4096) printf("  mem %s %+ld kB\n", k, b - a);
    }
}

// 残っているプロセス (1 番の子でなく、カーネルのスレッドでもないもの) の数
static int left(void) {
    DIR *d = opendir("/proc");
    struct dirent *e;
    int n = 0, many = 0;
    while (d && (e = readdir(d))) {
        char f[64], b[512] = "";
        int p = atoi(e->d_name), q;
        if (p <= 1) continue;
        snprintf(f, sizeof f, "/proc/%d/stat", p);
        if ((q = open(f, O_RDONLY)) < 0) continue;
        (void)!read(q, b, 511), close(q);
        char *s = strrchr(b, ')'), st;
        int pp;
        if (!s || sscanf(s + 1, " %c %d", &st, &pp) != 2 || pp == 2 || pp == 0) continue;
        char w[2][160] = { "", "" };
        for (int i = 0; i < 2; i++) {
            snprintf(f, sizeof f, "/proc/%d/%s", p, i ? "syscall" : "wchan");
            if ((q = open(f, O_RDONLY)) >= 0) (void)!read(q, w[i], 159), close(q);
        }
        strtok(w[1], "\n");
        n++;
        // 子を待っている親は、1 行だけ
        if (strstr(w[0], "nanosleep") || atoi(w[1]) == SYS_nanosleep || atoi(w[1]) == SYS_clock_nanosleep) {
            if (n < 40) printf("  left: %.60s sleeps\n", b);
            continue;
        }
        if (many++ < 40) printf("  left: %.60s wchan %s syscall %.60s\n", b, w[0], w[1]);
        if (many > 8) continue;
        char l[256];
        snprintf(f, sizeof f, "/proc/%d/status", p);
        FILE *g = fopen(f, "r");
        printf("  left:  ");
        while (g && fgets(l, sizeof l, g))
            if (strstr("Uid Gid Cap NSp Tra Thr Sig Shd", ((char[]){ l[0], l[1], l[2], 0 }))) {
                for (char *c = l; *c; c++) if (*c == '\t' || *c == '\n') *c = ' ';
                printf(" %s", l);
            }
        printf("\n");
        if (g) fclose(g);
        snprintf(f, sizeof f, "/proc/%d/stack", p);
        for (g = fopen(f, "r"); g && fgets(l, sizeof l, g);) printf("  left:    %s", l);
        if (g) fclose(g);
    }
    if (d) closedir(d);
    return n;
}

static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }

static pid_t kid;
static void late(int s) { kill(kid, SIGKILL); }

static pid_t start(uint64_t seed, const struct prog *g, int verbose) {
    pid_t p = fork();
    if (p) return p;
    setsid(), alarm(0);
    int nul = open("/dev/null", O_RDWR), con = dup(1), told = 0;
    for (int i = 0; i < (verbose ? 1 : 3); i++) dup2(nul, i);
    // 8 回に 1 回は、本物の root のまま (nftables は、はじめの namespace の root だけ)。形の合ったものだけを
    int root = seed % 8 == 4 && geteuid() == 0;
    // 自分のものになる cgroup (コンテナと同じ)。中に入るのは k だけ (この人まで凍ったり、殺されたりしないように)。入れるのは、root で開いた口から
    int in = -1;
    if (geteuid() == 0) {
        snprintf(box, sizeof box, "/sys/fs/cgroup/fz/%llx", (unsigned long long)seed);
        if (mkdir(box, 0755)) *box = 0;
        static const char *own[] = { "", "/cgroup.procs", "/cgroup.threads", "/cgroup.subtree_control" };
        char p[128];
        for (int i = 0; i < 4 && *box; i++) {
            snprintf(p, sizeof p, "%s%s", box, own[i]), (void)!chown(p, 1000, 1000);
            if (i == 1) in = open(p, O_WRONLY | O_CLOEXEC);
        }
    }
    if (root) { if (unshare(CLONE_NEWPID | CLONE_NEWNS | CLONE_NEWIPC)) _exit(9); mount(0, "/", 0, MS_REC | MS_PRIVATE, 0); }
    else if (geteuid() == 0) (void)!setgroups(0, 0), (void)!setresgid(1000, 1000, 1000), (void)!setresuid(1000, 1000, 1000);
    real_root = root;
    int f = CLONE_NEWUSER | CLONE_NEWPID | CLONE_NEWIPC | (seed % 2 ? CLONE_NEWNS | CLONE_NEWNET | CLONE_NEWUTS | CLONE_NEWCGROUP : 0);
    if (!root && unshare(f)) _exit(9);
    if (!root && seed % 4 < 3) { // 中の root に
        int d = open("/proc/self/setgroups", O_WRONLY); (void)!write(d, "deny", 4), close(d);
        d = open("/proc/self/uid_map", O_WRONLY); (void)!write(d, "0 1000 1", 8), close(d);
        d = open("/proc/self/gid_map", O_WRONLY); (void)!write(d, "0 1000 1", 8), close(d);
    }
    int go[2] = { -1, -1 };
    if (in >= 0 && pipe(go)) _exit(9);
    pid_t k = fork();
    if (k == 0 && in >= 0) { char c; close(in), close(go[1]), (void)!read(go[0], &c, 1), close(go[0]); }
    if (k == 0) { close(con); setsid(); one(seed, g, verbose, root || seed % 8 == 1); _exit(0); }
    if (in >= 0) dprintf(in, "%d", k), close(in), close(go[0]), close(go[1]);
    if (g) {
        // 列が終われば、すぐ。長くて 0.3 秒 (くりかえし: 殺しても、すぐには終わらないことがある)
        struct itimerval w = { { 0, 100000 }, { 0, 300000 } };
        kid = k, signal(SIGALRM, late), setitimer(ITIMER_REAL, &w, 0);
        for (int st = 0, q; (q = waitpid(k, &st, 0)) != k ? errno == EINTR : WIFSTOPPED(st);) ; // (PTRACE_TRACEME した子の止まりは、終わりではない)
        _exit(0);
    }
    // 1.5 秒で、PID の namespace の 1 番ごと
    int st = 0, q;
    double t = now();
    // (PTRACE_TRACEME した子の、止まった知らせは、終わりではない)
    while ((q = waitpid(k, &st, WNOHANG)) != k || WIFSTOPPED(st)) {
        if (q < 0 && errno == ECHILD) break;
        if (now() - t > 1.5) {
            int r = kill(k, SIGKILL);
            if (now() - t > 15 && !told++) dprintf(con, "  seed %llu: SIGKILL to %d: %d errno %d, wait %d %#x\n", (unsigned long long)seed, k, r, r ? errno : 0, q, st);
        }
        usleep(3000);
    }
    _exit(WIFEXITED(st) ? WEXITSTATUS(st) : 64 + (WTERMSIG(st) & 63));
}

static int gone(const char *p, const struct stat *s, int how, struct FTW *f) {
    if (how == FTW_DP || how == FTW_D || how == FTW_DNR) chmod(p, 0700);
    return remove(p), 0;
}

static int empty(const char *p, const struct stat *s, int how, struct FTW *f) { return how == FTW_DP && rmdir(p), 0; }

static void clean(const char *in, uint64_t seed) {
    char d[64];
    snprintf(d, sizeof d, "%s/fz%llx", in, (unsigned long long)seed);
    chmod(d, 0700);
    nftw(d, gone, 16, FTW_DEPTH | FTW_PHYS | FTW_MOUNT);
    snprintf(d, sizeof d, "/sys/fs/cgroup/fz/%llx", (unsigned long long)seed);
    nftw(d, empty, 16, FTW_DEPTH | FTW_PHYS);
}

// ---- 通ったところを見て育てる ----

// 1 ページずつに印をつける: カーネルが倒れても、fuzz.py が VM のメモリのファイルから拾う。kind 1 はのこした列、2 はいま動かしている列
struct page { char magic[8]; uint32_t kind, n; struct prog p[10]; char pad[4096 - 16 - 10 * sizeof(struct prog)]; };
#define PAGES 4096

// 前に読んでから、はじめて通ったところの数。/proc/ai/ctl がそれを答えないカーネルなら -1
static long fresh(long *seen, long *all) {
    char b[100] = "";
    int f = open("/proc/ai/ctl", O_RDONLY);
    long n = -1;
    (void)!read(f, b, 99), close(f);
    return sscanf(b, "%ld %ld %ld", &n, seen, all) == 3 ? n : -1;
}

static void change(struct prog *p, const struct prog *o) {
    for (int k = 1 + R(4); k; k--) {
        int i = R(p->n), j = R(p->n);
        switch (R(8)) {
        case 0: p->s[i] = rnd() << 16 ^ rnd(), p->tweak[i] = 0; break;
        case 1: case 2: p->tweak[i] = R(4) ? 1 + R(1 << 30) : 0; break;
        case 3: if (p->n > 2) memmove(p->s + i, p->s + i + 1, (p->n - 1 - i) * 8), memmove(p->tweak + i, p->tweak + i + 1, (p->n - 1 - i) * 4), p->n--; break;
        case 4: { uint64_t s = p->s[i]; uint32_t t = p->tweak[i]; p->s[i] = p->s[j], p->tweak[i] = p->tweak[j], p->s[j] = s, p->tweak[j] = t; break; }
        case 5: p->how ^= 1 + R(2); break;
        case 6: // ほかの列の終わりを、うしろに
            j = R(o->n);
            for (i = R(p->n) + 1; i < STEPS && j < o->n; i++, j++) p->s[i] = o->s[j], p->tweak[i] = o->tweak[j];
            p->n = i;
            break;
        default: // 1 つ足す (ほかの列のものか、新しいもの)
            if (p->n >= STEPS) break;
            memmove(p->s + i + 1, p->s + i, (p->n - i) * 8), memmove(p->tweak + i + 1, p->tweak + i, (p->n - i) * 4), p->n++;
            p->s[i] = R(2) ? o->s[R(o->n)] : rnd() << 16 ^ rnd(), p->tweak[i] = 0;
        }
    }
}

// はじめの namespace の nftables の表をみな消し、lo を上げなおす (本物の root の列ののこしたものが、あとの列を止めないように)
static void fresh_net(void) {
    int s = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, 12), up = socket(AF_INET, SOCK_DGRAM, 0);
    struct ifreq lo = { .ifr_name = "lo", .ifr_flags = IFF_UP };
    uint32_t m[15] = { 20, 16 | 1 << 16, 1, 0, 10 << 24, 20, (10 << 8 | 2) | 1 << 16, 2, 0, 0, 20, 17 | 1 << 16, 3, 0, 10 << 24 };
    (void)!send(s, m, sizeof m, MSG_DONTWAIT), ioctl(up, SIOCSIFFLAGS, &lo), close(up), close(s);
}

// 1 つの列 (とその片づけ) が 10 秒で終わらない: のこっている人が何を待っているかを書いて、止める
static void over(int s) {
    printf("  cov: the program does not end\n"), left(), printf("fuzz: stuck\n");
    sync(), reboot(RB_POWER_OFF);
}

static void run(const struct prog *p) {
    if (getpid() == 1) signal(SIGALRM, over), alarm(10);
    pid_t k = start(p->open, p, 0), q;
    while ((q = waitpid(-1, 0, 0)) > 0 && q != k) ;
    clean(p->how & 2 ? "/fz" : "/tmp", p->open);
    if (p->open % 8 == 4) fresh_net();
    if (getpid() == 1) alarm(0);
}

// 1.5 秒のあいだ、のこした列をつぎつぎに。ほかの人と同じディレクトリでも動く (開く種が同じなら)
static pid_t crowd(uint64_t seed, const struct prog *c, int n) {
    pid_t p = fork();
    if (p) return p;
    x = seed * 0x9e3779b97f4a7c15ull | 1, rnd();
    for (double t = now(); now() - t < 1.5;) {
        struct prog g = c[R(n)];
        if (R(2)) change(&g, &c[R(n)]);
        if (R(2)) g.open = R(16);
        run(&g);
    }
    _exit(0);
}

static struct prog *at_(struct page *m, int i) { return &m[i / 10].p[i % 10]; }

static void grow(double secs, uint64_t seed) {
    struct page *m = mmap(0, (PAGES + 1) * 4096L, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0), *cur = m + PAGES;
    struct prog *now_ = cur->p, old;
    int f = open("/prog", O_RDONLY), n = 0;
    long seen = 0, all = 0, runs = 0;
    double t0 = now(), said = t0;
    mkdir("/fz", 0755), chmod("/fz", 01777);
    memcpy(cur->magic, "aios-cov", 8), cur->kind = 2, cur->n = 1;
    x = seed * 0x9e3779b97f4a7c15ull | 1;
    if (f >= 0) {
        for (; read(f, now_, sizeof old) == sizeof old && now() - t0 < secs; lseek(f, 0, SEEK_SET)) run(now_), runs++;
        printf("  %ld runs of the program\n", runs);
        return;
    }
    f = open("/corpus", O_RDONLY), fresh(&seen, &all);
    while (now() - t0 < secs && n < PAGES * 10) {
        int given = f >= 0 && read(f, now_, sizeof old) == sizeof old && now_->n - 1u < STEPS;
        if (!given) {
            if (f >= 0) printf("  cov: %ld given, %ld of %ld seen\n", runs, seen, all), close(f), f = -1;
            if (n && R(8)) *now_ = *at_(m, R(3) ? R(n) : n - 1 - R(n < 50 ? n : 50)), change(now_, at_(m, R(n)));
            else { now_->how = R(4), now_->n = 1 + R(STEPS); for (int i = 0; i < now_->n; i++) now_->s[i] = rnd() << 16 ^ rnd(), now_->tweak[i] = 0; }
            if (!n || !R(4)) now_->open = rnd();
        }
        run(now_), runs++;
        long k = fresh(&seen, &all);
        if (k < 0) { printf("fuzz: this kernel does not count where it goes (AIOS_COV)\n"); return; }
        if (k) memcpy(m[n / 10].magic, "aios-cov", 8), m[n / 10].kind = 1, *at_(m, n) = *now_, m[n / 10].n = n % 10 + 1, n++;
        if (now() - said > 10) said = now(), printf("  cov: %ld runs, %d kept, %ld of %ld seen\n", runs, n, seen, all);
    }
    printf("  cov: %ld runs, %d kept, %ld of %ld seen\n", runs, n, seen, all);
}

// 1 番のプロセスとして起きたとき
static void boot(double *secs, uint64_t *seed, int *n) {
    mount("proc", "/proc", "proc", 0, 0), mount("sys", "/sys", "sysfs", 0, 0), mount("tmp", "/tmp", "tmpfs", 0, "mode=1777,size=512m");
    mkdir("/dev/pts", 0755), mkdir("/dev/shm", 01777), mount("pts", "/dev/pts", "devpts", 0, 0);
    mount("cg", "/sys/fs/cgroup", "cgroup2", 0, 0), mkdir("/sys/fs/cgroup/fz", 0755);
    for (int i = 0; i < 2; i++) { int c = open(i ? "/sys/fs/cgroup/fz/cgroup.subtree_control" : "/sys/fs/cgroup/cgroup.subtree_control", O_WRONLY); (void)!write(c, "+cpu +memory +io +pids +cpuset", 30), close(c); }
    int d = open("/dev/console", O_RDWR);
    for (int i = 0; i < 3 && d >= 0; i++) dup2(d, i);
    // aios: 放したヒープとページを埋める (ぶら下がった参照がわかるように)
    // でたらめなキー (/dev/input) が、Alt + SysRq + b にならないように
    int q = open("/proc/sys/kernel/sysrq", O_WRONLY); (void)!write(q, "0", 1), close(q);
    for (int i = 0; i < 2; i++) { int c = open("/proc/ai/ctl", O_WRONLY); (void)!(i ? write(c, "page poison on", 14) : write(c, "heap poison on", 14)), close(c); }
    char l[4096] = "", *p;
    FILE *f = fopen("/proc/cmdline", "r");
    if (f) (void)!fgets(l, sizeof l, f), fclose(f);
    unsigned long long s = 1;
    if ((p = strstr(l, "fuzz="))) sscanf(p, "fuzz=%lf,%llu,%d", secs, &s, n);
    *seed = s;
}

int main(int c, char **v) {
    if (c == 2 && !strcmp(v[1], "true")) return 0;
    double secs = c > 1 ? atof(v[1]) : 20;
    uint64_t seed = c > 2 ? strtoull(v[2], 0, 0) : 1;
    int n = c > 3 ? atoi(v[3]) : 8, verbose = c > 4;
    setvbuf(stdout, 0, _IONBF, 0);
    // (呼び出しの列が /proc/self/exe を exec したもの: PID の namespace の 1 番でも、中でもう 1 つは起こさない)
    char ns[64] = "";
    if (getpid() == 1 && readlink("/proc/self/ns/pid", ns, 63) > 0 && !strstr(ns, "4026531836")) return 0;
    if (getpid() == 1) boot(&secs, &seed, &n);
    if (n < 0 || n > 64) n = 8;
    count = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    struct { pid_t p; double at; uint64_t seed; } k[64] = { 0 };
    // はじめの 1 回ぶん (キャッシュなど) のあとからくらべる
    long before = 0;
    double t0 = now(), slow = 0;
    long rounds = 0, stuck = 0;
    if (!n) grow(secs, seed), secs = 0;
    struct prog *given = 0;
    struct stat gs;
    int gf = open("/corpus", O_RDONLY), many = 0;
    if (n && gf >= 0 && !fstat(gf, &gs) && (given = malloc(gs.st_size))) many = read(gf, given, gs.st_size) / sizeof *given, mkdir("/fz", 0755), chmod("/fz", 01777);
    for (;;) {
        double t = now();
        int live = 0;
        // まわりは、ふつうに動きつづけるか
        pid_t q, e = fork();
        if (e == 0) { execl("/proc/self/exe", "fuzz", "true", (char *)0); _exit(1); }
        while (e || now() - t < 0.02) {
            while ((q = waitpid(-1, 0, WNOHANG)) > 0) {
                if (q == e) e = 0, slow = now() - t > slow ? now() - t : slow;
                for (int i = 0; i < n; i++) if (k[i].p == q && kill(q, 0)) k[i].p = 0;
            }
            usleep(500);
        }
        for (int i = 0; i < n; i++) {
            if (k[i].p && t - k[i].at > 20) printf("  seed %llu: does not end after SIGKILL\n", (unsigned long long)k[i].seed), stuck++, k[i].p = 0;
            if (!k[i].p && k[i].at) clean("/tmp", k[i].seed), k[i].at = 0;
            if (!k[i].p && t - t0 < secs && !(verbose && rounds)) k[i].seed = seed++, k[i].at = now(), k[i].p = many > 0 ? crowd(k[i].seed, given, many) : start(k[i].seed, 0, verbose), rounds++;
            live += k[i].p != 0;
        }
        if (!before && t - t0 > 4) before = avail("MemAvailable:"), meminfo(mem0);
        if (!live) break;
    }
    sleep(3);
    long after = avail("MemAvailable:");
    printf("  %ld rounds, %ld calls, the slowest `true` took %.0f ms, MemAvailable %ld -> %ld kB\n", rounds, *count, slow * 1000, before, after);
    static const char *kinds[] = { "", "nftables", "rtnetlink", "sock_diag", "filters", "options", "ioctls", "fuse" };
    printf("  accepted:");
    for (int i = 1; i < KINDS; i++) printf(" %s %ld of %ld", kinds[i], count[i * 2], count[i * 2] + count[i * 2 + 1]);
    puts("");
    meminfo(mem1), changed();
    stuck += left();
    printf("%s\n", stuck ? "fuzz: stuck" : "fuzz: alive");
    if (getpid() == 1) sync(), reboot(RB_POWER_OFF);
    return stuck != 0;
}
