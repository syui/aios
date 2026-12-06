// 止めてつづけたとき (SIGSTOP と SIGCONT。ハンドラなし: シェルの Ctrl-Z と fg / bg) に、待っているシステムコールが
// どうなるか。子が待ちに入ったら、親が SIGSTOP で止め、少しして SIGCONT でつづけさせ、それから待っていたものを起こす
// (データを書く、ロックを外す、シグナルを送る)。時間で終わるものは、はじめに決めた時刻に終わるか (on time)、止めて
// いたあいだを数えずにおそく終わるか (late: Linux の select や ppoll は、止まるときにのこりの時間を書きもどしてやりなおす
// ので、止めていた分だけおそい) を見る。Linux は read や poll や nanosleep はつづけるが、epoll_wait、semop、sigtimedwait、
// SO_RCVTIMEO / SO_SNDTIMEO のあるソケットなどは EINTR で戻す (signal(7) の「Interruption of system calls and library
// functions by stop signals」。POSIX はみとめていない。aios がえらんだちがいの stop-eintr)
//   cc -O2 -o stopeintr test/stopeintr.c && ./stopeintr [DIR]   (DIR にロックと inotify のファイルを作る。既定 /tmp)
// 1 行に NAME: ok | EINTR | timeout on time | timeout late | errno N
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/futex.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/file.h>
#include <sys/inotify.h>
#include <sys/ipc.h>
#include <sys/mman.h>
#include <sys/msg.h>
#include <sys/select.h>
#include <sys/sem.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

// 時間で終わるものの長さ。止めるのは 200 ms めから 300 ms
#define TIMEOUT_MS 1200
#define STOP_AT_MS 200
#define STOP_FOR_MS 300

static char dir[256] = "/tmp";
static int pfd[2], sp[2], efd, evfd, ifd, semid, msqid, lfd, gpipe[2];
static uint32_t *fword;
static struct timespec t0;

static void msleep(long ms) {
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    while (nanosleep(&t, &t) < 0 && errno == EINTR)
        ;
}

static long since_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (t.tv_sec - t0.tv_sec) * 1000 + (t.tv_nsec - t0.tv_nsec) / 1000000;
}

static long ret(long r) {
    return r < 0 ? -errno : r;
}

// ---- 待つもの (子が呼ぶ。0 以上か -errno) と、起こすもの (親が呼ぶ) ----

static long c_read(void) { char b; return ret(read(pfd[0], &b, 1)); }
static void f_write(void) { if (write(pfd[1], "x", 1) < 0) perror("write"); }

static long c_nanosleep(void) {
    struct timespec t = {TIMEOUT_MS / 1000, (TIMEOUT_MS % 1000) * 1000000L};
    return ret(nanosleep(&t, &t));
}
static long c_clock_nanosleep(void) {
    struct timespec t = {TIMEOUT_MS / 1000, (TIMEOUT_MS % 1000) * 1000000L};
    int e = clock_nanosleep(CLOCK_MONOTONIC, 0, &t, &t);
    return e ? -e : 0;
}
static long c_poll(void) { struct pollfd p = {pfd[0], POLLIN, 0}; return ret(poll(&p, 1, TIMEOUT_MS)); }
static long c_ppoll(void) {
    struct pollfd p = {pfd[0], POLLIN, 0};
    struct timespec t = {TIMEOUT_MS / 1000, (TIMEOUT_MS % 1000) * 1000000L};
    return ret(ppoll(&p, 1, &t, NULL));
}
static long c_select(void) {
    fd_set r;
    FD_ZERO(&r);
    FD_SET(pfd[0], &r);
    struct timeval t = {TIMEOUT_MS / 1000, (TIMEOUT_MS % 1000) * 1000};
    return ret(select(pfd[0] + 1, &r, NULL, NULL, &t));
}
static long c_pselect(void) {
    fd_set r;
    FD_ZERO(&r);
    FD_SET(pfd[0], &r);
    struct timespec t = {TIMEOUT_MS / 1000, (TIMEOUT_MS % 1000) * 1000000L};
    return ret(pselect(pfd[0] + 1, &r, NULL, NULL, &t, NULL));
}
static long c_epoll_timeout(void) { struct epoll_event e; return ret(epoll_wait(efd, &e, 1, TIMEOUT_MS)); }
static long c_epoll_wait(void) { struct epoll_event e; return ret(epoll_wait(efd, &e, 1, -1)); }
static long c_epoll_pwait(void) {
    struct epoll_event e;
    sigset_t m;
    sigemptyset(&m);
    return ret(epoll_pwait(efd, &e, 1, -1, &m));
}
static long c_futex_timeout(void) {
    struct timespec t = {TIMEOUT_MS / 1000, (TIMEOUT_MS % 1000) * 1000000L};
    return ret(syscall(SYS_futex, fword, FUTEX_WAIT, 0, &t, NULL, 0));
}
static long c_futex(void) { return ret(syscall(SYS_futex, fword, FUTEX_WAIT, 0, NULL, NULL, 0)); }
static void f_futex(void) {
    __atomic_store_n(fword, 1, __ATOMIC_SEQ_CST);
    syscall(SYS_futex, fword, FUTEX_WAKE, 1, NULL, NULL, 0);
}
static long c_sigtimedwait(void) {
    sigset_t m;
    sigemptyset(&m);
    sigaddset(&m, SIGUSR1);
    struct timespec t = {10, 0};
    return ret(sigtimedwait(&m, NULL, &t));
}
static long c_sigwaitinfo(void) {
    sigset_t m;
    sigemptyset(&m);
    sigaddset(&m, SIGUSR1);
    return ret(sigwaitinfo(&m, NULL));
}
static pid_t child;
static void f_sigusr1(void) { kill(child, SIGUSR1); }
static long c_semop(void) { struct sembuf b = {0, -1, 0}; return ret(semop(semid, &b, 1)); }
static long c_semtimedop(void) {
    struct sembuf b = {0, -1, 0};
    struct timespec t = {10, 0};
    return ret(semtimedop(semid, &b, 1, &t));
}
static void f_semop(void) { struct sembuf b = {0, 1, 0}; semop(semid, &b, 1); }
static long c_msgrcv(void) { struct { long t; char c[8]; } m; return ret(msgrcv(msqid, &m, sizeof m.c, 0, 0)); }
static void f_msgsnd(void) { struct { long t; char c[8]; } m = {1, "x"}; msgsnd(msqid, &m, 1, 0); }
static long c_recv(void) { char b; return ret(recv(sp[0], &b, 1, 0)); }
static void f_sp_write(void) { if (write(sp[1], "x", 1) < 0) perror("write"); }
static void timeo(int fd, int opt) {
    struct timeval t = {10, 0};
    setsockopt(fd, SOL_SOCKET, opt, &t, sizeof t);
}
static long c_recv_timeo(void) { timeo(sp[0], SO_RCVTIMEO); return c_recv(); }
static long c_send_timeo(void) {
    // 送りの行列をいっぱいにしてから (待たずに書けなくなるまで)、待つ send
    int fl = fcntl(sp[0], F_GETFL);
    fcntl(sp[0], F_SETFL, fl | O_NONBLOCK);
    static char big[65536];
    while (send(sp[0], big, sizeof big, 0) > 0)
        ;
    fcntl(sp[0], F_SETFL, fl);
    timeo(sp[0], SO_SNDTIMEO);
    return ret(send(sp[0], big, 1, 0)) > 0 ? 0 : -errno;
}
static void f_drain(void) {
    static char big[65536];
    fcntl(sp[1], F_SETFL, fcntl(sp[1], F_GETFL) | O_NONBLOCK);
    while (read(sp[1], big, sizeof big) > 0)
        ;
}
static struct sockaddr_un ua;
static socklen_t ualen;
static long c_accept_timeo(void) { timeo(lfd, SO_RCVTIMEO); int c = accept(lfd, NULL, NULL); return c < 0 ? -errno : 0; }
static void f_connect(void) {
    int c = socket(AF_UNIX, SOCK_STREAM, 0);
    if (connect(c, (struct sockaddr *)&ua, ualen) < 0)
        perror("connect");
}
static long c_wait4(void) {
    pid_t g = fork();
    if (g == 0) {
        char b;
        close(gpipe[1]);
        if (read(gpipe[0], &b, 1) < 0)
            _exit(1);
        _exit(0);
    }
    int st;
    return ret(wait4(g, &st, 0, NULL)) > 0 ? 0 : -errno;
}
static void f_gpipe(void) { if (write(gpipe[1], "x", 1) < 0) perror("write"); }
static char lockpath[300], watchdir[300];
static long c_flock(void) {
    int f = open(lockpath, O_RDWR);
    return ret(flock(f, LOCK_EX));
}
static long c_setlkw(void) {
    int f = open(lockpath, O_RDWR);
    struct flock l = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    return ret(fcntl(f, F_SETLKW, &l));
}
static int holder;
static void f_unlock(void) {
    struct flock l = {.l_type = F_UNLCK, .l_whence = SEEK_SET};
    fcntl(holder, F_SETLK, &l);
    flock(holder, LOCK_UN);
}
static long c_inotify(void) { char b[4096]; return ret(read(ifd, b, sizeof b)); }
static void f_touch(void) {
    char p[400];
    snprintf(p, sizeof p, "%s/f", watchdir);
    close(open(p, O_CREAT | O_WRONLY, 0600));
}
static long c_eventfd(void) { uint64_t v; return ret(read(evfd, &v, 8)); }
static void f_eventfd(void) { uint64_t v = 1; if (write(evfd, &v, 8) < 0) perror("write"); }

// ---- 1 つずつ ----

// 待つものの前に親がしておくこと (ロックを持つなど)
static void p_none(void) {}
static void p_flock(void) {
    holder = open(lockpath, O_RDWR | O_CREAT, 0600);
    flock(holder, LOCK_EX);
}
static void p_setlk(void) {
    holder = open(lockpath, O_RDWR | O_CREAT, 0600);
    struct flock l = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    fcntl(holder, F_SETLK, &l);
}

// 前の回のもの (EINTR で戻った子のあとに親が書いたデータ、セマフォの値、メッセージ) を空にする
static void drain(int fd) {
    static char junk[65536];
    int fl = fcntl(fd, F_GETFL);
    fcntl(fd, F_SETFL, fl | O_NONBLOCK);
    while (read(fd, junk, sizeof junk) > 0)
        ;
    fcntl(fd, F_SETFL, fl);
}

static void one(const char *name, void (*prep)(void), long (*call)(void), void (*fire)(void)) {
    drain(pfd[0]);
    drain(sp[0]);
    drain(sp[1]);
    drain(evfd);
    drain(ifd);
    semctl(semid, 0, SETVAL, 0);
    struct { long t; char c[8]; } msg;
    while (msgrcv(msqid, &msg, sizeof msg.c, 0, IPC_NOWAIT) >= 0)
        ;
    prep();
    int rp[2];
    if (pipe(rp) < 0) {
        perror("pipe");
        exit(1);
    }
    __atomic_store_n(fword, 0, __ATOMIC_SEQ_CST);
    clock_gettime(CLOCK_MONOTONIC, &t0);
    child = fork();
    if (child == 0) {
        close(rp[0]);
        if (prep == p_flock || prep == p_setlk)
            close(holder);
        long r = call();
        long res[2] = {r, since_ms()};
        if (write(rp[1], res, sizeof res) < 0)
            _exit(1);
        _exit(0);
    }
    close(rp[1]);
    int st;
    msleep(STOP_AT_MS);
    kill(child, SIGSTOP);
    waitpid(child, &st, WUNTRACED);
    msleep(STOP_FOR_MS);
    kill(child, SIGCONT);
    waitpid(child, &st, WCONTINUED);
    msleep(200);
    if (fire)
        fire();
    long res[2] = {1, 0};
    if (read(rp[0], res, sizeof res) != sizeof res)
        res[0] = -9999;
    close(rp[0]);
    waitpid(child, &st, 0);
    if (prep == p_flock || prep == p_setlk)
        close(holder);
    if (res[0] == -EINTR)
        printf("%s: EINTR\n", name);
    else if (res[0] == -ETIMEDOUT || res[0] == -EAGAIN) {
        // futex の時間切れ (sigtimedwait、semtimedop の時間切れは EAGAIN。ここでは起こすので来ないはず)
        if (fire)
            printf("%s: errno %ld\n", name, -res[0]);
        else
            printf("%s: timeout %s\n", name, res[1] < TIMEOUT_MS - 100 ? "early" : res[1] < TIMEOUT_MS + STOP_FOR_MS - 50 ? "on time" : "late");
    } else if (res[0] < 0)
        printf("%s: errno %ld\n", name, -res[0]);
    else if (fire)
        printf("%s: ok\n", name);
    else
        // のこりの時間で終われば TIMEOUT_MS ほど。はじめから待ちなおせば止めていた分だけおそい
        printf("%s: timeout %s\n", name, res[1] < TIMEOUT_MS - 100 ? "early" : res[1] < TIMEOUT_MS + STOP_FOR_MS - 50 ? "on time" : "late");
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc > 1)
        snprintf(dir, sizeof dir, "%s", argv[1]);
    snprintf(lockpath, sizeof lockpath, "%s/stopeintr.lock.%d", dir, getpid());
    snprintf(watchdir, sizeof watchdir, "%s/stopeintr.dir.%d", dir, getpid());
    mkdir(watchdir, 0700);
    signal(SIGCHLD, SIG_DFL);
    // SIGUSR1 は子の sigtimedwait / sigwaitinfo で待つので、はじめから止めておく (子が受けつぐ)
    sigset_t m;
    sigemptyset(&m);
    sigaddset(&m, SIGUSR1);
    sigprocmask(SIG_BLOCK, &m, NULL);
    if (pipe(pfd) < 0 || pipe(gpipe) < 0 || socketpair(AF_UNIX, SOCK_STREAM, 0, sp) < 0) {
        perror("setup");
        return 1;
    }
    fword = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    efd = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN, .data.fd = pfd[0]};
    epoll_ctl(efd, EPOLL_CTL_ADD, pfd[0], &ev);
    evfd = eventfd(0, 0);
    ifd = inotify_init1(0);
    inotify_add_watch(ifd, watchdir, IN_CREATE);
    semid = semget(IPC_PRIVATE, 1, 0600);
    msqid = msgget(IPC_PRIVATE, 0600);
    lfd = socket(AF_UNIX, SOCK_STREAM, 0);
    ua.sun_family = AF_UNIX;
    int n = snprintf(ua.sun_path + 1, sizeof ua.sun_path - 1, "stopeintr.%d", getpid());
    ualen = offsetof(struct sockaddr_un, sun_path) + 1 + n;
    if (bind(lfd, (struct sockaddr *)&ua, ualen) < 0 || listen(lfd, 4) < 0)
        perror("listen");

    // ふつうはつづけるもの
    one("read pipe", p_none, c_read, f_write);
    one("recv", p_none, c_recv, f_sp_write);
    one("eventfd read", p_none, c_eventfd, f_eventfd);
    one("inotify read", p_none, c_inotify, f_touch);
    one("futex wait", p_none, c_futex, f_futex);
    one("wait4", p_none, c_wait4, f_gpipe);
    one("msgrcv", p_none, c_msgrcv, f_msgsnd);
    one("flock", p_flock, c_flock, f_unlock);
    one("fcntl F_SETLKW", p_setlk, c_setlkw, f_unlock);
    // 時間で終わるもの (のこりの時間でつづけるか)
    one("nanosleep", p_none, c_nanosleep, NULL);
    one("clock_nanosleep", p_none, c_clock_nanosleep, NULL);
    one("poll", p_none, c_poll, NULL);
    one("ppoll", p_none, c_ppoll, NULL);
    one("select", p_none, c_select, NULL);
    one("pselect6", p_none, c_pselect, NULL);
    one("futex wait timeout", p_none, c_futex_timeout, NULL);
    one("epoll_wait timeout", p_none, c_epoll_timeout, NULL);
    // Linux が EINTR で戻すもの (signal(7))
    one("epoll_wait", p_none, c_epoll_wait, f_write);
    one("epoll_pwait", p_none, c_epoll_pwait, f_write);
    one("sigtimedwait", p_none, c_sigtimedwait, f_sigusr1);
    one("sigwaitinfo", p_none, c_sigwaitinfo, f_sigusr1);
    one("semop", p_none, c_semop, f_semop);
    one("semtimedop", p_none, c_semtimedop, f_semop);
    one("recv SO_RCVTIMEO", p_none, c_recv_timeo, f_sp_write);
    one("send SO_SNDTIMEO", p_none, c_send_timeo, f_drain);
    one("accept SO_RCVTIMEO", p_none, c_accept_timeo, f_connect);

    semctl(semid, 0, IPC_RMID);
    msgctl(msqid, IPC_RMID, NULL);
    unlink(lockpath);
    char p[400];
    snprintf(p, sizeof p, "%s/f", watchdir);
    unlink(p);
    rmdir(watchdir);
    return 0;
}
