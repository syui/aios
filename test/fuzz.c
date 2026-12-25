// でたらめなシステムコールでカーネルが倒れないか (Linux の trinity と syzkaller の考えの、いちばん小さな形)。使いすての VM の中だけで
// 動かす (test/fuzz.py が、これを 1 番のプロセスにして起こす)。
//   fuzz 秒 種 [同時の数]     1 番なら、カーネルのコマンドラインの fuzz=秒,種,同時の数
// 1 回ごとに、新しいユーザーの namespace (半分は PID、mount、NET なども) の中でプロセスを 1 つ起こし、種から決まる順でシステムコールを
// 呼びつづける。引数は、だいたい形の合うもの (いろいろな fd、パス、入れ物、大きさ、フラグ) と、でたらめなもの。落ちるのはプロセスだけで、
// カーネルは倒れず、あとでほかのプログラムがふつうに動き、メモリがもどること
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <ftw.h>
#include <grp.h>
#include <netinet/in.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/inotify.h>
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
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef SYS_statmount
#define SYS_statmount 457
#define SYS_listmount 458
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

// 引数の種類
enum { NO, FD, PTR, LEN, INT, FLAG, PATH, OFF, MEM, SIG, PIDT, ID, DIRFD, SMALL, CMD };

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
    case FLAG: { uint64_t f = 0; for (int i = R(4); i; i--) f |= 1ull << R(R(4) ? 24 : 64); return f; }
    case PATH: { char *p = (char *)ptr(); if (p < (char *)buf || p > (char *)buf + BUF - 64) return (uint64_t)p; strcpy(p, paths[R(N(paths))]); return (uint64_t)p; }
    case OFF: return R(2) ? R(200000) : odd();
    case MEM: return R(8) ? (uint64_t)buf + R(BUF / 4096) * 4096 : R(2) ? 0x10000000 + R(256) * 4096 : odd();
    case SIG: return R(65);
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
    C(seccomp, SMALL, FLAG, PTR), C(landlock_create_ruleset, PTR, LEN, SMALL), C(landlock_add_rule, FD, SMALL, PTR, SMALL), C(landlock_restrict_self, FD, SMALL), C(name_to_handle_at, DIRFD, PATH, PTR, PTR, FLAG), C(open_by_handle_at, FD, PTR, FLAG), C(cachestat, FD, PTR, PTR, SMALL), C(quotactl, INT, PATH, ID, PTR), C(acct, PATH), C(swapon, PATH, FLAG), C(reboot, INT, INT, INT, PTR), C(kexec_load, PTR, SMALL, PTR, FLAG), C(init_module, PTR, LEN, PTR),
};

static void add(int f) { if (f >= 0 && nfd < 64) fds[nfd++] = f; }

static void openings(void) {
    int p[2];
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
    int l = socket(AF_INET, SOCK_STREAM, 0), c = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    if (!bind(l, (void *)&a, n) && !listen(l, 4) && !getsockname(l, (void *)&a, &n)) connect(c, (void *)&a, n), add(accept4(l, 0, 0, SOCK_NONBLOCK));
    add(l), add(c);
    add(epoll_create1(0)), add(eventfd(0, EFD_NONBLOCK)), add(timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK)), add(inotify_init1(IN_NONBLOCK));
    add(syscall(SYS_memfd_create, "m", 3)), add(syscall(SYS_pidfd_open, getpid(), 0));
    sigset_t s;
    sigfillset(&s), add(signalfd(-1, &s, SFD_NONBLOCK));
    static const char *f[] = { "/proc/self/maps", "/proc/self/mem", "/proc/self/ns/net", "/proc/self/ns/mnt", "/proc/self/ns/user", "/proc/self/status", "/proc/net/tcp", "/dev/null", "/dev/zero", "/dev/ptmx", "/dev/random", "/proc/self/task", "/dev/fuse", "/dev/rtc0", "/dev/dri/renderD128", "/dev/snd/timer" };
    for (unsigned i = 0; i < N(f); i++) if (R(3) && nfd < 60) { int q = open(f[i], O_RDWR | O_NONBLOCK); add(q >= 0 ? q : open(f[i], O_RDONLY | O_NONBLOCK)); }
}

static void tick(int s) { (void)s; }

static void one(uint64_t seed, int verbose) {
    x = seed * 0x9e3779b97f4a7c15ull | 1;
    for (int i = 0; i < 8; i++) rnd();
    struct rlimit as = { 1 << 30, 1 << 30 }, np = { 60, 60 }, no = { 256, 256 }, fs = { 8 << 20, 8 << 20 }, co = { 0, 0 };
    setrlimit(RLIMIT_AS, &as), setrlimit(RLIMIT_NPROC, &np), setrlimit(RLIMIT_NOFILE, &no), setrlimit(RLIMIT_FSIZE, &fs), setrlimit(RLIMIT_CORE, &co);
    buf = mmap(0, BUF + 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    mprotect(buf + BUF, 4096, PROT_NONE);
    char dir[64];
    snprintf(dir, sizeof dir, "/tmp/fz%llx", (unsigned long long)seed);
    mkdir(dir, 0755), (void)!chdir(dir);
    openings();
    struct sigaction sa = { .sa_handler = tick };
    sigaction(SIGALRM, &sa, 0);
    int only = R(3) ? -1 : (int)R(N(calls)); // ときどき、近くの呼び出しだけを何度も
    for (long i = 0;; i++) {
        if (i % 64 == 0) {
            struct itimerval t = { { 0, 5000 }, { 0, 5000 } };
            setitimer(ITIMER_REAL, &t, 0);
        }
        if (i % 3 == 0 && !madvise(buf, 4096, MADV_NORMAL)) fill();
        struct call c = calls[only >= 0 && R(3) ? (only + R(6)) % N(calls) : R(N(calls))];
        uint64_t a[6];
        for (int k = 0; k < 6; k++) a[k] = c.a[k] || R(8) ? arg(c.a[k]) : 0;
        if (!R(30)) c.nr = R(472);
        if (c.nr == SYS_exit || c.nr == SYS_exit_group || c.nr == SYS_rt_sigreturn) continue;
#ifdef SYS_vfork
        if (c.nr == SYS_vfork || c.nr == SYS_fork) continue;
#endif
        if (c.nr == SYS_clone) a[0] &= ~(uint64_t)0x4100, a[1] = 0; // CLONE_VM と CLONE_VFORK は、同じスタックを取りあうだけ
        if (verbose) fprintf(stderr, "%ld: %d(%#llx, %#llx, %#llx, %#llx, %#llx, %#llx)\n", i, c.nr, (long long)a[0], (long long)a[1], (long long)a[2], (long long)a[3], (long long)a[4], (long long)a[5]);
        long r = syscall(c.nr, a[0], a[1], a[2], a[3], a[4], a[5]);
        if (verbose) fprintf(stderr, "   = %ld %d\n", r, r < 0 ? errno : 0);
        if (r > 2 && r < 256 && !R(3)) fds[R(nfd)] = r;
        if ((c.nr == SYS_clone || c.nr == SYS_clone3) && r == 0) x ^= getpid() * 0x9e3779b97f4a7c15ull;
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

static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }

static pid_t start(uint64_t seed, int verbose) {
    pid_t p = fork();
    if (p) return p;
    setsid();
    int nul = open("/dev/null", O_RDWR);
    for (int i = 0; i < (verbose ? 1 : 3); i++) dup2(nul, i);
    if (geteuid() == 0) (void)!setgroups(0, 0), (void)!setresgid(1000, 1000, 1000), (void)!setresuid(1000, 1000, 1000);
    int f = CLONE_NEWUSER | CLONE_NEWPID | (seed % 2 ? CLONE_NEWNS | CLONE_NEWNET | CLONE_NEWIPC | CLONE_NEWUTS | CLONE_NEWCGROUP : 0);
    if (unshare(f)) _exit(9);
    if (seed % 4 < 3) { // 中の root に
        int d = open("/proc/self/setgroups", O_WRONLY); (void)!write(d, "deny", 4), close(d);
        d = open("/proc/self/uid_map", O_WRONLY); (void)!write(d, "0 1000 1", 8), close(d);
        d = open("/proc/self/gid_map", O_WRONLY); (void)!write(d, "0 1000 1", 8), close(d);
    }
    pid_t k = fork();
    if (k == 0) { one(seed, verbose); _exit(0); }
    int st;
    while (waitpid(k, &st, 0) < 0 && errno == EINTR) {}
    _exit(WIFEXITED(st) ? WEXITSTATUS(st) : 64 + (WTERMSIG(st) & 63));
}

static int gone(const char *p, const struct stat *s, int how, struct FTW *f) {
    if (how == FTW_DP || how == FTW_D || how == FTW_DNR) chmod(p, 0700);
    return remove(p), 0;
}

static void clean(uint64_t seed) {
    char d[64];
    snprintf(d, sizeof d, "/tmp/fz%llx", (unsigned long long)seed);
    chmod(d, 0700);
    nftw(d, gone, 16, FTW_DEPTH | FTW_PHYS | FTW_MOUNT);
}

// 1 番のプロセスとして起きたとき
static void boot(double *secs, uint64_t *seed, int *n) {
    mount("proc", "/proc", "proc", 0, 0), mount("sys", "/sys", "sysfs", 0, 0), mount("tmp", "/tmp", "tmpfs", 0, "mode=1777,size=512m");
    mkdir("/dev/pts", 0755), mkdir("/dev/shm", 01777), mount("pts", "/dev/pts", "devpts", 0, 0);
    int d = open("/dev/console", O_RDWR);
    for (int i = 0; i < 3 && d >= 0; i++) dup2(d, i);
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
    if (getpid() == 1) boot(&secs, &seed, &n);
    if (n < 1 || n > 64) n = 8;
    struct { pid_t p; double at; uint64_t seed; } k[64] = { 0 };
    // はじめの 1 回ぶん (キャッシュなど) のあとからくらべる
    long before = 0;
    double t0 = now(), slow = 0;
    long rounds = 0, died = 0, stuck = 0;
    for (;;) {
        double t = now();
        int live = 0;
        // まわりは、ふつうに動きつづけるか
        pid_t q, e = fork();
        if (e == 0) { execl("/proc/self/exe", "fuzz", "true", (char *)0); _exit(1); }
        while (e || now() - t < 0.02) {
            while ((q = waitpid(-1, 0, WNOHANG)) > 0) {
                if (q == e) e = 0, slow = now() - t > slow ? now() - t : slow;
                for (int i = 0; i < n; i++) if (k[i].p == q) died += k[i].at > 0, k[i].p = 0;
            }
            usleep(500);
        }
        for (int i = 0; i < n; i++) {
            if (k[i].p && k[i].at > 0 && t - k[i].at > 1.5) kill(-k[i].p, SIGKILL), kill(k[i].p, SIGKILL), k[i].at = -t; // PID の namespace の 1 番ごと
            if (k[i].p && k[i].at < 0 && t + k[i].at > 20) printf("  seed %llu: does not end after SIGKILL\n", (unsigned long long)k[i].seed), stuck++, k[i].p = 0;
            if (!k[i].p && k[i].at) clean(k[i].seed), k[i].at = 0;
            if (!k[i].p && t - t0 < secs && !(verbose && rounds)) k[i].seed = seed++, k[i].at = now(), k[i].p = start(k[i].seed, verbose), rounds++;
            live += k[i].p != 0;
        }
        if (!before && t - t0 > 4) before = avail("MemAvailable:");
        if (!live) break;
    }
    sleep(3);
    long after = avail("MemAvailable:");
    printf("  %ld rounds, %ld ended by themselves, the slowest `true` took %.0f ms, MemAvailable %ld -> %ld kB\n", rounds, died, slow * 1000, before, after);
    printf("%s\n", stuck ? "fuzz: stuck" : "fuzz: alive");
    if (getpid() == 1) sync(), reboot(RB_POWER_OFF);
    return stuck != 0;
}
