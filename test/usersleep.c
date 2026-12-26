// 利用者のポインタの先が FUSE のファイルの写しだと、カーネルがそこを写すとき、サーバーの答えを待って眠る。そのあいだに、ほかの
// スレッドが同じもの (端末、パイプ、ソケット、epoll、同じプロセスのシグナルの表など) を使っても、カーネルが落ちないか、どちらも
// 終わるか (root で。FUSE をマウントするので)。サーバーは自分の中のスレッドで、READ の答えを、言われるまで遅らせる
//   ./usersleep [DIR [NAME]]   DIR (なければ .) にファイルを作る。NAME のはいったものだけ
// gcc -O2 -static -pthread -o usersleep test/usersleep.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <linux/fs.h>
#include <net/if.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/file.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/msg.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/sem.h>
#include <sys/shm.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/times.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

enum { LOOKUP = 1, FORGET = 2, GETATTR = 3, OPEN = 14, READ = 15, RELEASE = 18, FLUSH = 25, INIT = 26, INTERRUPT = 36, BATCH_FORGET = 42 };
struct in_h { uint32_t len, op; uint64_t unique, nodeid; uint32_t uid, gid, pid, pad; };
struct out_h { uint32_t len; int32_t error; uint64_t unique; };
struct attr { uint64_t ino, size, blocks, atime, mtime, ctime; uint32_t ansec, mnsec, cnsec, mode, nlink, uid, gid, rdev, blksize, flags; };

#define PG 4096L
#define FSIZE (64 * PG)

static int bad, dev, count;
// ファイルのどのページもこの中身 (呼ぶ前に入れておく)
static unsigned char page[PG];
static atomic_int hold, reads;

static void nap(int ms) {
    struct timespec t = {ms / 1000, ms % 1000 * 1000000L};
    nanosleep(&t, 0);
}

static void answer(uint64_t unique, int err, const void *d, size_t n) {
    static char b[FSIZE + 64];
    struct out_h h = {sizeof h + n, err, unique};
    memcpy(b, &h, sizeof h);
    if (n) memcpy(b + sizeof h, d, n);
    if (write(dev, b, h.len) < 0 && errno != ENOENT) perror("fuse answer");
}

static void attr_of(struct attr *a, uint64_t id) {
    memset(a, 0, sizeof *a);
    a->ino = id, a->mode = id == 1 ? S_IFDIR | 0755 : S_IFREG | 0666, a->nlink = 1, a->size = id == 1 ? 0 : FSIZE, a->mtime = 1000, a->blksize = PG;
}

static void *serve(void *x) {
    static char b[FSIZE + PG * 4], d[FSIZE];
    sigset_t all;
    sigfillset(&all);
    pthread_sigmask(SIG_BLOCK, &all, 0);
    for (;;) {
        ssize_t n = read(dev, b, sizeof b);
        if (n < 0) {
            if (errno == EINTR || errno == ENOENT || errno == EAGAIN) continue;
            return 0;
        }
        struct in_h *h = (void *)b;
        uint64_t *a = (void *)(h + 1);
        struct { uint64_t nodeid, gen, ev, av; uint32_t en, an; struct attr a; } e = {2, 1, 1000, 1000};
        struct { uint64_t av; uint32_t an, pad; struct attr a; } g = {1000};
        struct { uint64_t fh; uint32_t flags, pad; } o = {1, 0, 0};
        switch (h->op) {
        case INIT: {
            uint32_t r[16] = {7, 31, 0x20000, 0, 0, 0x20000, 0};
            answer(h->unique, 0, r, 64);
            break;
        }
        case LOOKUP: attr_of(&e.a, 2); answer(h->unique, 0, &e, sizeof e); break;
        case GETATTR: attr_of(&g.a, h->nodeid); answer(h->unique, 0, &g, sizeof g); break;
        case OPEN: answer(h->unique, 0, &o, sizeof o); break;
        case READ: {
            long off = a[1], len = *(uint32_t *)&a[2];
            if (off >= FSIZE) len = 0;
            else if (len > FSIZE - off) len = FSIZE - off;
            for (long i = 0; i < len; i += PG) memcpy(d + i, page, PG);
            uint64_t u = h->unique;
            atomic_fetch_add(&reads, 1);
            for (int i = 0; atomic_load(&hold) && i < 5000; i++) nap(1);
            answer(u, 0, d, len);
            break;
        }
        case FORGET: case BATCH_FORGET: case INTERRUPT: break;
        case RELEASE: case FLUSH: answer(h->unique, 0, 0, 0); break;
        default: answer(h->unique, -ENOSYS, 0, 0);
        }
    }
}

// ---- 呼ぶもの: 使うものを作り (make)、眠るポインタ p で呼び (call)、そのあいだに、もう 1 つのスレッドが使う (poke) ----
static int F[4];         // その試しの fd (F[0] が呼ぶもの)
static int ID;           // System V の id
static char work[300];

static void shut(void) {
    for (int i = 0; i < 4; i++) {
        if (F[i] >= 0) close(F[i]);
        F[i] = -1;
    }
}
static void mk_pty(void) {
    F[0] = open("/dev/ptmx", O_RDWR | O_NONBLOCK | O_NOCTTY);
    int z = 0, n = 0;
    char p[32];
    ioctl(F[0], TIOCSPTLCK, &z);
    ioctl(F[0], TIOCGPTN, &n);
    snprintf(p, sizeof p, "/dev/pts/%d", n);
    F[1] = open(p, O_RDWR | O_NONBLOCK | O_NOCTTY);
    if (F[1] < 0) { mkdir("/dev/pts", 0755); mount("devpts", "/dev/pts", "devpts", 0, "newinstance,ptmxmode=0666"); F[1] = ioctl(F[0], TIOCGPTPEER, O_RDWR | O_NONBLOCK | O_NOCTTY); }
    (void)!write(F[0], "abc\n", 4);
    (void)!write(F[1], "def\n", 4);
}
static void mk_slave(void) { mk_pty(); int t = F[0]; F[0] = F[1]; F[1] = t; }
static void mk_pipe(void) { (void)!pipe2(F, O_NONBLOCK); (void)!write(F[1], "0123456789", 10); }
static void mk_pipew(void) { mk_pipe(); int t = F[0]; F[0] = F[1]; F[1] = t; }
static void mk_unix(void) { socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, F); (void)!write(F[1], "0123456789", 10); }
static void mk_dgram(void) { socketpair(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0, F); (void)!write(F[1], "0123456789", 10); }
static void mk_udp(void) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t l = sizeof a;
    F[0] = socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0);
    bind(F[0], (void *)&a, l), getsockname(F[0], (void *)&a, &l), connect(F[0], (void *)&a, l);
    (void)!write(F[0], "0123456789", 10);
}
static void mk_tcp(void) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t l = sizeof a;
    F[2] = socket(AF_INET, SOCK_STREAM, 0);
    bind(F[2], (void *)&a, l), listen(F[2], 4), getsockname(F[2], (void *)&a, &l);
    F[0] = socket(AF_INET, SOCK_STREAM, 0);
    connect(F[0], (void *)&a, l);
    F[1] = accept(F[2], 0, 0);
    fcntl(F[0], F_SETFL, O_NONBLOCK), fcntl(F[1], F_SETFL, O_NONBLOCK), fcntl(F[2], F_SETFL, O_NONBLOCK);
    (void)!write(F[1], "0123456789", 10);
}
// まだ accept していないつながりが 1 つ
static void mk_wait(void) {
    struct sockaddr_in a;
    socklen_t l = sizeof a;
    mk_tcp(), close(F[1]);
    getsockname(F[2], (void *)&a, &l), F[1] = socket(AF_INET, SOCK_STREAM, 0), connect(F[1], (void *)&a, l), fcntl(F[1], F_SETFL, O_NONBLOCK);
}
static void mk_nl(void) { F[0] = socket(AF_NETLINK, SOCK_RAW | SOCK_NONBLOCK, 0); struct { uint32_t len; uint16_t type, flags; uint32_t seq, pid; char g[4]; } m = {20, 18, 0x301, 1, 0}; (void)!send(F[0], &m, 20, 0); }
static void mk_file(void) {
    char p[320];
    snprintf(p, sizeof p, "%s/file", work);
    F[0] = open(p, O_RDWR | O_CREAT, 0644), F[1] = open(p, O_RDWR);
    (void)!pwrite(F[0], "0123456789", 10, 0);
}
static void mk_xattr(void) { mk_file(); syscall(SYS_fsetxattr, F[0], "user.a", "b", 1, 0); }
static void mk_dir(void) { F[0] = open(work, O_RDONLY | O_DIRECTORY); }
static void mk_epoll(void) {
    mk_pipe();
    F[2] = epoll_create1(0);
    struct epoll_event e = {EPOLLIN, {.fd = 7}};
    epoll_ctl(F[2], EPOLL_CTL_ADD, F[0], &e);
    int t = F[0]; F[0] = F[2]; F[2] = t;
}
static void mk_event(void) { F[0] = eventfd(3, EFD_NONBLOCK); }
static void mk_timer(void) { F[0] = timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK); struct itimerspec t = {{0, 1000000}, {0, 1000000}}; timerfd_settime(F[0], 0, &t, 0); nap(3); }
static void mk_inotify(void) { mk_file(); F[2] = inotify_init1(IN_NONBLOCK); inotify_add_watch(F[2], work, IN_ALL_EVENTS); close(open(work, O_RDONLY)); int t = F[0]; F[0] = F[2]; F[2] = t; }
static void mk_signalfd(void) { sigset_t s; sigemptyset(&s), sigaddset(&s, SIGUSR2); F[0] = signalfd(-1, &s, SFD_NONBLOCK); kill(getpid(), SIGUSR2); }
static void mk_none(void) {}
static void mk_child(void) { if (!fork()) _exit(0); nap(20); }
static void mk_sem(void) { ID = semget(IPC_PRIVATE, 4, 0600 | IPC_CREAT); }
static void mk_msg(void) { ID = msgget(IPC_PRIVATE, 0600 | IPC_CREAT); struct { long t; char b[8]; } m = {1, "hi"}; msgsnd(ID, &m, 8, 0); }
static void mk_shm(void) { ID = shmget(IPC_PRIVATE, 8192, 0600 | IPC_CREAT); }

// ふつうのポインタで、同じ fd をひととおり使う
static void poke_fd(void) {
    for (int i = 0; i < 3; i++) {
        int fd = F[i], n;
        char b[64];
        struct stat st;
        struct termios t;
        struct sockaddr_storage a;
        socklen_t l = sizeof a;
        if (fd < 0) continue;
        fstat(fd, &st), ioctl(fd, FIONREAD, &n), ioctl(fd, TIOCOUTQ, &n), ioctl(fd, TCGETS, &t), fcntl(fd, F_GETFL), fcntl(fd, F_SETFL, fcntl(fd, F_GETFL));
        struct pollfd p = {fd, POLLIN | POLLOUT};
        poll(&p, 1, 0), getsockname(fd, (void *)&a, &l), l = sizeof n, getsockopt(fd, SOL_SOCKET, SO_ERROR, &n, &l);
        (void)!write(fd, "x\n", 2), (void)!read(fd, b, sizeof b);
        lseek(fd, 0, SEEK_SET);
    }
}
static void poke_epoll(void) {
    struct epoll_event e = {EPOLLIN | EPOLLOUT, {.fd = 9}}, out[4];
    poke_fd();
    epoll_ctl(F[0], EPOLL_CTL_ADD, F[1], &e), epoll_ctl(F[0], EPOLL_CTL_MOD, F[2], &e), epoll_wait(F[0], out, 4, 0), epoll_ctl(F[0], EPOLL_CTL_DEL, F[1], 0);
}
static void poke_dir(void) { char b[512]; lseek(F[0], 0, SEEK_SET), syscall(SYS_getdents64, F[0], b, sizeof b); mk_file(); }
static void poke_sig(void) {
    struct sigaction sa = {.sa_handler = SIG_IGN}, old;
    sigaction(SIGUSR1, &sa, &old), kill(getpid(), SIGUSR1), sigaction(SIGUSR1, 0, &old);
    sigset_t s;
    sigprocmask(SIG_BLOCK, 0, &s), sigpending(&s);
}
static void poke_proc(void) {
    // ほかのものからこのプロセスを見る、fd の表をさわる、fork する
    char p[64], b[256];
    for (int i = 0; i < 6; i++) {
        snprintf(p, sizeof p, "/proc/%d/%s", getpid(), (const char *[]){"status", "maps", "stat", "comm", "limits", "smaps"}[i]);
        int fd = open(p, O_RDONLY);
        (void)!read(fd, b, sizeof b), close(fd);
    }
    struct rlimit r;
    getrlimit(RLIMIT_NOFILE, &r), setrlimit(RLIMIT_NOFILE, &r), prctl(PR_SET_NAME, "poke"), poke_sig();
    void *m = mmap(0, 65536, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_POPULATE, -1, 0);
    mprotect(m, 4096, PROT_READ), munmap(m, 65536);
}
static void poke_sem(void) { struct sembuf o = {1, 1, 0}; semop(ID, &o, 1), semctl(ID, 0, GETVAL); }
static void poke_msg(void) { struct { long t; char b[8]; } m = {2, "yo"}; msgsnd(ID, &m, 8, IPC_NOWAIT), msgrcv(ID, &m, 8, 2, IPC_NOWAIT); struct msqid_ds d; msgctl(ID, IPC_STAT, &d); }
static void poke_shm(void) { void *p = shmat(ID, 0, 0); struct shmid_ds d; shmctl(ID, IPC_STAT, &d); if (p != (void *)-1) shmdt(p); }

#define CALL(n, ...) static long c_##n(void *p) { __VA_ARGS__; }
#define IOCTL(n, r) CALL(n, return ioctl(F[0], r, p))
IOCTL(fionread, FIONREAD) IOCTL(tiocoutq, TIOCOUTQ) IOCTL(tcgets, TCGETS) IOCTL(tcsets, TCSETS) IOCTL(tcsetsw, TCSETSW) IOCTL(getws, TIOCGWINSZ) IOCTL(setws, TIOCSWINSZ)
IOCTL(gpgrp, TIOCGPGRP) IOCTL(spgrp, TIOCSPGRP) IOCTL(gptn, TIOCGPTN) IOCTL(sptlck, TIOCSPTLCK)
IOCTL(fionbio, FIONBIO) IOCTL(getflags, FS_IOC_GETFLAGS) IOCTL(setflags, FS_IOC_SETFLAGS) IOCTL(getxattr, FS_IOC_FSGETXATTR) IOCTL(ifconf, SIOCGIFCONF) IOCTL(ifflags, SIOCGIFFLAGS) IOCTL(ifmtu, SIOCGIFMTU)
CALL(read, return read(F[0], p, 8))
CALL(readbig, return read(F[0], p, 512))
CALL(write, return write(F[0], p, 8))
CALL(pread, return pread(F[0], p, 8, 0))
CALL(pwrite, return pwrite(F[0], p, 8, 0))
CALL(readv, struct iovec v[2] = {{page, 1}, {p, 8}}; return readv(F[0], v, 2))
CALL(writev, struct iovec v[2] = {{p, 4}, {p, 4}}; return writev(F[0], v, 2))
CALL(readv_iov, return readv(F[0], p, 1))
CALL(writev_iov, return writev(F[0], p, 1))
CALL(sendmsg, struct iovec v = {p, 8}; struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1}; return sendmsg(F[0], &m, MSG_DONTWAIT))
CALL(sendmsg_hdr, return sendmsg(F[0], p, MSG_DONTWAIT))
CALL(sendmsg_ctl, struct iovec v = {page, 1}; struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = p, .msg_controllen = 24}; return sendmsg(F[0], &m, MSG_DONTWAIT))
CALL(recvmsg, struct iovec v = {p, 8}; struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1}; return recvmsg(F[0], &m, MSG_DONTWAIT))
CALL(recvmsg_hdr, return recvmsg(F[0], p, MSG_DONTWAIT))
CALL(recvfrom, char b[8]; socklen_t l = 16; return recvfrom(F[0], b, 8, MSG_DONTWAIT, p, &l))
CALL(peek, return recv(F[0], p, 8, MSG_PEEK | MSG_DONTWAIT))
CALL(sockname, socklen_t l = 16; return getsockname(F[0], p, &l))
CALL(sockname_len, char b[128]; return getsockname(F[0], (void *)b, p))
CALL(peername, socklen_t l = 16; return getpeername(F[0], p, &l))
CALL(getsockopt, socklen_t l = 4; return getsockopt(F[0], SOL_SOCKET, SO_RCVBUF, p, &l))
CALL(peercred, socklen_t l = 12; return getsockopt(F[0], SOL_SOCKET, SO_PEERCRED, p, &l))
CALL(tcpinfo, socklen_t l = 104; return getsockopt(F[0], IPPROTO_TCP, 11, p, &l))
CALL(setsockopt, return setsockopt(F[0], SOL_SOCKET, SO_RCVBUF, p, 4))
CALL(setnodelay, return setsockopt(F[0], IPPROTO_TCP, 1, p, 4))
CALL(connect, return connect(F[0], p, 16))
CALL(accept, socklen_t l = 16; return accept4(F[2], p, &l, SOCK_NONBLOCK))
CALL(epoll_ctl, return epoll_ctl(F[0], EPOLL_CTL_MOD, F[2], p))
CALL(epoll_wait, return epoll_wait(F[0], p, 4, 0))
CALL(poll, return poll(p, 1, 0))
CALL(ppoll_ts, struct pollfd f = {F[0], POLLIN}; return syscall(SYS_ppoll, &f, 1, p, 0, 0))
CALL(pselect, return syscall(SYS_pselect6, F[0] + 1, p, 0, 0, &(struct timespec){0, 0}, 0))
CALL(settime, return timerfd_settime(F[0], 0, p, 0))
CALL(settime_old, struct itimerspec t = {{0}, {1}}; return timerfd_settime(F[0], 0, &t, p))
CALL(gettime, return timerfd_gettime(F[0], p))
CALL(getdents, return syscall(SYS_getdents64, F[0], p, 512))
CALL(getlk, return fcntl(F[0], F_GETLK, p))
CALL(setlk, return fcntl(F[0], F_SETLK, p))
CALL(getown, return fcntl(F[0], F_GETOWN_EX, p))
CALL(fstat, return fstat(F[0], p))
CALL(fstatfs, return fstatfs(F[0], p))
CALL(fgetxattr, return syscall(SYS_fgetxattr, F[0], "user.a", p, 64))
CALL(fsetxattr, return syscall(SYS_fsetxattr, F[0], "user.a", p, 8, 0))
CALL(flistxattr, return syscall(SYS_flistxattr, F[0], p, 64))
CALL(sigaction, return syscall(SYS_rt_sigaction, SIGUSR1, p, 0, 8))
CALL(sigaction_old, return syscall(SYS_rt_sigaction, SIGUSR1, 0, p, 8))
CALL(sigprocmask, return syscall(SYS_rt_sigprocmask, SIG_BLOCK, 0, p, 8))
CALL(sigpending, return syscall(SYS_rt_sigpending, p, 8))
CALL(sigaltstack, return syscall(SYS_sigaltstack, 0, p))
CALL(sigqueue, return syscall(SYS_rt_sigqueueinfo, getpid(), 0, p))
CALL(sigtimedwait, return syscall(SYS_rt_sigtimedwait, p, 0, &(struct timespec){0, 0}, 8))
CALL(getrlimit, return syscall(SYS_prlimit64, 0, RLIMIT_NOFILE, 0, p))
CALL(setrlimit, return syscall(SYS_prlimit64, 0, RLIMIT_NOFILE, p, 0))
CALL(getrusage, return syscall(SYS_getrusage, 0, p))
CALL(times, return syscall(SYS_times, p))
CALL(uname, return syscall(SYS_uname, p))
CALL(setname, return prctl(PR_SET_NAME, p))
CALL(getname, return prctl(PR_GET_NAME, p))
CALL(affinity, return syscall(SYS_sched_getaffinity, 0, 128, p))
CALL(setaffinity, return syscall(SYS_sched_setaffinity, 0, 8, p))
CALL(getgroups, return syscall(SYS_getgroups, 32, p) > -2)
CALL(getcwd, return syscall(SYS_getcwd, p, 256))
CALL(open, return syscall(SYS_openat, AT_FDCWD, p, O_RDONLY | O_CLOEXEC))
CALL(futex, return syscall(SYS_futex, p, 0, 12345, &(struct timespec){0, 0}, 0, 0) > -2)
CALL(robust, long l; return syscall(SYS_get_robust_list, 0, p, &l))
CALL(pipe2, return syscall(SYS_pipe2, p, O_CLOEXEC))
CALL(socketpair, return syscall(SYS_socketpair, AF_UNIX, SOCK_STREAM, 0, p))
CALL(semop, return semop(ID, p, 1))
CALL(semgetall, return semctl(ID, 0, GETALL, p))
CALL(semsetall, return semctl(ID, 0, SETALL, p))
CALL(semstat, return semctl(ID, 0, IPC_STAT, p))
CALL(msgsnd, return msgsnd(ID, p, 8, IPC_NOWAIT))
CALL(msgrcv, return msgrcv(ID, p, 8, 1, IPC_NOWAIT))
CALL(msgstat, return msgctl(ID, IPC_STAT, p))
CALL(shmstat, return shmctl(ID, IPC_STAT, p))
CALL(sendfile, return syscall(SYS_sendfile, F[1], F[0], p, 4) > -2)
CALL(copyrange, return syscall(SYS_copy_file_range, F[0], p, F[1], &(long){0}, 4, 0) > -2)
CALL(waitid, return syscall(SYS_waitid, P_ALL, 0, p, WEXITED | WNOHANG | WNOWAIT, 0) > -2)
CALL(vmreadv, struct iovec l = {p, 8}, r = {page, 8}; return syscall(SYS_process_vm_readv, getpid(), &l, 1, &r, 1, 0))
CALL(capget, return syscall(SYS_capget, p, (char *)p + 64))
CALL(itimer, return syscall(SYS_getitimer, 0, p))
CALL(clock, return syscall(SYS_clock_gettime, CLOCK_PROCESS_CPUTIME_ID, p))
CALL(statx, return syscall(SYS_statx, AT_FDCWD, "/", 0, 0x7ff, p))
CALL(getrandom, return syscall(SYS_getrandom, p, 64, 0))
CALL(sysinfo, return syscall(SYS_sysinfo, p))

// 渡すもの (page に入れる)
static struct iovec one_iov;
static struct msghdr one_hdr;
static void in_zero(void) {}
static void in_termios(void) { ioctl(F[0], TCGETS, page); }
static void in_ws(void) { struct winsize w = {24, 80}; memcpy(page, &w, sizeof w); }
static void in_iov(void) { static char b[64]; one_iov = (struct iovec){b, 8}; memcpy(page, &one_iov, sizeof one_iov); }
static void in_hdr(void) { in_iov(); one_hdr = (struct msghdr){.msg_iov = &one_iov, .msg_iovlen = 1}; memcpy(page, &one_hdr, sizeof one_hdr); }
static void in_ctl(void) { struct cmsghdr c = {.cmsg_len = CMSG_LEN(4), .cmsg_level = SOL_SOCKET, .cmsg_type = SCM_RIGHTS}; memcpy(page, &c, sizeof c); memcpy(page + CMSG_LEN(0), &F[0], 4); }
static void in_int(void) { int v = 65536; memcpy(page, &v, 4); }
static void in_16(void) { socklen_t v = 128; memcpy(page, &v, 4); }
static void in_addr(void) { socklen_t l = 16; getsockname(F[0], (void *)page, &l); }
static void in_epoll(void) { struct epoll_event e = {EPOLLIN, {.fd = 5}}; memcpy(page, &e, sizeof e); }
static void in_poll(void) { struct pollfd p = {F[0], POLLIN}; memcpy(page, &p, sizeof p); }
static void in_fdset(void) { page[F[0] / 8] = 1 << F[0] % 8; }
static void in_flock(void) { struct flock l = {.l_type = F_WRLCK}; memcpy(page, &l, sizeof l); }
static void in_ign(void) { void *h = SIG_IGN; memcpy(page, &h, sizeof h); }
static void in_rlimit(void) { getrlimit(RLIMIT_NOFILE, (void *)page); }
static void in_name(void) { strcpy((char *)page, "sleepy"); }
static void in_path(void) { strcpy((char *)page, "/"); }
static void in_cpu(void) { page[0] = 1; }
static void in_msg(void) { page[0] = 1; }
static void in_cap(void) { uint32_t v[2] = {0x20080522, 0}; memcpy(page, v, 8); }
static void in_ifconf(void) { static struct ifreq r[8]; struct ifconf c = {.ifc_len = sizeof r, .ifc_req = r}; memcpy(page, &c, sizeof c); }
static void in_lo(void) { strcpy((char *)page, "lo"); }
static void in_ts(void) { struct timespec t = {0, 1000}; memcpy(page, &t, sizeof t); }
static void in_text(void) { strcpy((char *)page, "abcdefgh"); }

static const struct op { const char *name; void (*make)(void), (*in)(void); long (*call)(void *); void (*poke)(void); } ops[] = {
#define T(n, mk, in, poke) {#n " (" #mk ")", mk_##mk, in_##in, c_##n, poke_##poke}
    T(fionread, pty, zero, fd), T(fionread, slave, zero, fd), T(tiocoutq, pty, zero, fd), T(tiocoutq, slave, zero, fd), T(tcgets, pty, zero, fd), T(tcgets, slave, zero, fd),
    T(tcsets, slave, termios, fd), T(tcsetsw, slave, termios, fd), T(getws, pty, zero, fd), T(setws, pty, ws, fd), T(setws, slave, ws, fd), T(gpgrp, pty, zero, fd), T(spgrp, slave, int, fd),
    T(gptn, pty, zero, fd), T(sptlck, pty, zero, fd), T(read, pty, zero, fd), T(read, slave, zero, fd),
    T(write, pty, text, fd), T(write, slave, text, fd), T(readv, slave, zero, fd), T(writev, pty, text, fd),
    T(fionread, pipe, zero, fd), T(read, pipe, zero, fd), T(readv, pipe, zero, fd), T(readv_iov, pipe, iov, fd), T(write, pipew, text, fd), T(writev, pipew, text, fd), T(writev_iov, pipew, iov, fd), T(fionbio, pipe, int, fd),
    T(fionread, unix, zero, fd), T(tiocoutq, unix, zero, fd), T(read, unix, zero, fd), T(write, unix, text, fd), T(sendmsg, unix, text, fd), T(sendmsg_hdr, unix, hdr, fd), T(sendmsg_ctl, unix, ctl, fd), T(recvmsg, unix, zero, fd),
    T(recvmsg_hdr, unix, hdr, fd), T(peek, unix, zero, fd), T(sockname, unix, zero, fd), T(sockname_len, unix, 16, fd), T(peername, unix, zero, fd), T(getsockopt, unix, zero, fd), T(peercred, unix, zero, fd), T(setsockopt, unix, int, fd),
    T(fionread, dgram, zero, fd), T(sendmsg, dgram, text, fd), T(recvmsg, dgram, zero, fd), T(recvmsg_hdr, dgram, hdr, fd), T(peek, dgram, zero, fd),
    T(fionread, udp, zero, fd), T(write, udp, text, fd), T(sendmsg, udp, text, fd), T(sendmsg_hdr, udp, hdr, fd), T(recvmsg, udp, zero, fd), T(recvfrom, udp, zero, fd), T(connect, udp, addr, fd), T(sockname, udp, zero, fd), T(setsockopt, udp, int, fd),
    T(ifconf, udp, ifconf, fd), T(ifflags, udp, lo, fd), T(ifmtu, udp, lo, fd),
    T(fionread, tcp, zero, fd), T(read, tcp, zero, fd), T(write, tcp, text, fd), T(sendmsg, tcp, text, fd), T(recvmsg, tcp, zero, fd), T(peek, tcp, zero, fd), T(tcpinfo, tcp, zero, fd), T(accept, wait, zero, fd), T(setnodelay, tcp, int, fd), T(peername, tcp, zero, fd),
    T(sendmsg, nl, zero, fd), T(sendmsg_hdr, nl, hdr, fd), T(recvmsg, nl, zero, fd), T(recvmsg_hdr, nl, hdr, fd), T(sockname, nl, zero, fd),
    T(fionread, file, zero, fd), T(read, file, zero, fd), T(write, file, text, fd), T(pread, file, zero, fd), T(pwrite, file, text, fd), T(readv, file, zero, fd), T(writev, file, text, fd), T(getflags, file, zero, fd), T(setflags, file, zero, fd),
    T(getxattr, file, zero, fd), T(getlk, file, flock, fd), T(setlk, file, flock, fd), T(getown, file, zero, fd), T(fstat, file, zero, fd), T(fstatfs, file, zero, fd), T(fsetxattr, file, text, fd), T(fgetxattr, file, zero, fd), T(flistxattr, xattr, zero, fd),
    T(sendfile, file, zero, fd), T(copyrange, file, zero, fd), T(getdents, dir, zero, dir),
    T(epoll_ctl, epoll, epoll, epoll), T(epoll_wait, epoll, zero, epoll), T(poll, pipe, poll, fd), T(ppoll_ts, pipe, ts, fd), T(pselect, pipe, fdset, fd),
    T(read, event, zero, fd), T(write, event, text, fd), T(read, timer, zero, fd), T(settime, timer, ts, fd), T(settime_old, timer, zero, fd), T(gettime, timer, zero, fd), T(readbig, inotify, zero, fd), T(readbig, signalfd, zero, fd),
    T(sigaction, none, ign, sig), T(sigaction_old, none, zero, sig), T(sigprocmask, none, zero, sig), T(sigpending, none, zero, sig), T(sigaltstack, none, zero, proc), T(sigqueue, none, zero, sig), T(sigtimedwait, none, zero, sig),
    T(getrlimit, none, zero, proc), T(setrlimit, none, rlimit, proc), T(getrusage, none, zero, proc), T(times, none, zero, proc), T(uname, none, zero, proc), T(setname, none, name, proc), T(getname, none, zero, proc),
    T(affinity, none, zero, proc), T(setaffinity, none, cpu, proc), T(getgroups, none, zero, proc), T(getcwd, none, zero, proc), T(open, none, path, proc), T(futex, none, zero, proc), T(robust, none, zero, proc),
    T(pipe2, none, zero, proc), T(socketpair, none, zero, proc), T(waitid, child, zero, proc), T(vmreadv, none, zero, proc), T(capget, none, cap, proc), T(itimer, none, zero, proc), T(clock, none, zero, proc), T(statx, none, zero, proc),
    T(getrandom, none, zero, proc), T(sysinfo, none, zero, proc),
    T(semop, sem, zero, sem), T(semgetall, sem, zero, sem), T(semsetall, sem, zero, sem), T(semstat, sem, zero, sem), T(msgsnd, msg, msg, msg), T(msgrcv, msg, zero, msg), T(msgstat, msg, zero, msg), T(shmstat, shm, zero, shm),
};

struct job { const struct op *o; void *p; atomic_int done; long r; int e; };
static void *caller(void *x) {
    struct job *j = x;
    j->r = j->o->call(j->p), j->e = errno;
    atomic_store(&j->done, 1);
    return 0;
}
static void *poker(void *x) {
    struct job *j = x;
    j->o->poke();
    atomic_store(&j->done, 1);
    return 0;
}
static int wait_for(atomic_int *v, int ms) {
    for (int i = 0; i < ms && !atomic_load(v); i++) nap(1);
    return atomic_load(v) != 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (geteuid()) {
        printf("ok   needs root\n");
        return 0;
    }
    char opt[100], mnt[64], path[80];
    snprintf(mnt, sizeof mnt, "/tmp/usersleep.%d", getpid());
    snprintf(work, sizeof work, "%s/usersleep-work.%d", argc > 1 ? argv[1] : ".", getpid());
    mkdir(mnt, 0755), mkdir(work, 0755);
    dev = open("/dev/fuse", O_RDWR | O_CLOEXEC);
    snprintf(opt, sizeof opt, "fd=%d,rootmode=40000,user_id=0,group_id=0", dev);
    if (dev < 0 || mount("usersleep", mnt, "fuse", MS_NOSUID | MS_NODEV, opt)) {
        perror("mount fuse");
        return 1;
    }
    signal(SIGPIPE, SIG_IGN), signal(SIGUSR1, SIG_IGN), signal(SIGCONT, SIG_IGN);
    sigset_t s;
    sigemptyset(&s), sigaddset(&s, SIGUSR2), pthread_sigmask(SIG_BLOCK, &s, 0);
    gid_t g[2] = {10, 20};
    setgroups(2, g);
    struct ifreq lo = {.ifr_name = "lo", .ifr_flags = IFF_UP | IFF_RUNNING};
    ioctl(socket(AF_INET, SOCK_DGRAM, 0), SIOCSIFFLAGS, &lo);
    pthread_t srv;
    pthread_create(&srv, 0, serve, 0);
    snprintf(path, sizeof path, "%s/f", mnt);
    int fd = open(path, O_RDWR), drop = open("/proc/sys/vm/drop_caches", O_WRONLY), waits = 0, skipped = 0;
    F[0] = F[1] = F[2] = F[3] = -1;
    for (unsigned i = 0; i < sizeof ops / sizeof *ops; i++) {
        const struct op *o = &ops[i];
        if (argc > 2 && !strstr(o->name, argv[2])) continue;
        memset(page, 0, sizeof page);
        o->make();
        o->in();
        char *p = mmap(0, FSIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
        (void)!pwrite(drop, "1", 1, 0);
        atomic_store(&reads, 0), atomic_store(&hold, 1);
        struct job a = {.o = o, .p = p + 5 * PG}, b = {.o = o};
        pthread_t ta, tb;
        printf("at   %s\n", o->name);
        pthread_create(&ta, 0, caller, &a);
        int slept = wait_for(&reads, 2000);
        nap(2);
        int early = atomic_load(&a.done);
        pthread_create(&tb, 0, poker, &b);
        // 眠っているほうを待つ (同じ位置を使う read など) のはよい。答えたあとに終われば
        waits += !wait_for(&b.done, 100);
        atomic_store(&hold, 0);
        int fin = wait_for(&a.done, 5000) && wait_for(&b.done, 5000);
        count++;
        // このカーネルか、このファイルシステムにないもの (ENOTTY、EOPNOTSUPP、ENOSYS)
        int none = !slept && ((fin && a.r == -1 && (a.e == ENOTTY || a.e == EOPNOTSUPP || a.e == ENOSYS)) || (o->call == c_flistxattr && !a.r));
        skipped += none;
        if (none) printf("skip %s: %s\n", o->name, strerror(a.e));
        else if (!slept || early || !fin) {
            printf("FAIL %s: %s, answer %ld (%s)\n", o->name, !slept ? "did not read the page" : early ? "came back before the page" : "stuck", a.r, a.r == -1 ? strerror(a.e) : "");
            bad++;
        }
        if (!fin) break;
        pthread_join(ta, 0), pthread_join(tb, 0);
        munmap(p, FSIZE);
        shut();
        if (o->make == mk_sem) semctl(ID, 0, IPC_RMID);
        if (o->make == mk_msg) msgctl(ID, IPC_RMID, 0);
        if (o->make == mk_shm) shmctl(ID, IPC_RMID, 0);
        if (o->make == mk_child) waitpid(-1, 0, WNOHANG);
    }
    char f[320];
    snprintf(f, sizeof f, "%s/file", work);
    // 開いたままだと、外してもファイルシステムは残り、終わるときの close の FLUSH が、もういないサーバーを待つ (Linux も)
    close(fd);
    unlink(f), rmdir(work), umount2(mnt, MNT_DETACH), rmdir(mnt);
    printf("usersleep: %d calls (%d not here, %d made the other thread wait), %d failed\n", count, skipped, waits, bad);
    fflush(stdout);
    _exit(bad != 0);
}
