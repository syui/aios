// カーネルのメモリにだけたまるもの (inotify、epoll、パイプ、タイマー、レコードロック、ソケットのメッセージ) の限り。1 人がためても、機械も
// ほかの人も無事か (Linux の fs.inotify.max_user_*、fs.epoll.max_user_watches、fs.pipe-user-pages-*、RLIMIT_SIGPENDING)
//   ./kmem   (root で。限りを少しのあいだ小さくする)
// gcc -O2 -static -o kmem test/kmem.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define D "/tmp/kmem.d"
#define F "/tmp/kmem.f"
static int bad;
static void check(const char *what, int ok, long v) { printf("%s %s (%ld)\n", ok ? "ok  " : "FAIL", what, v); bad += !ok; }
static int put(const char *p, const char *s) { int f = open(p, O_WRONLY), r = write(f, s, strlen(s)); close(f); return r; }
static void get(const char *p, char *b) { int f = open(p, O_RDONLY), n = read(f, b, 63); close(f); b[n > 0 ? n - (b[n - 1] == '\n') : 0] = 0; }
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }

/// knob を v にして、uid 1000 の子で f を。おわったらもどす
static void with(const char *knob, const char *v, const char *what, void (*f)(void)) {
    char old[64], path[100];
    snprintf(path, sizeof path, "/proc/sys/fs/%s", knob);
    get(path, old);
    if (put(path, v) < 0) { check(knob, 0, errno); return; }
    int st = 1;
    pid_t c = fork();
    if (!c) {
        if (setgid(1000) || setuid(1000)) _exit(1);
        bad = 0, f(), _exit(bad != 0);
    }
    waitpid(c, &st, 0), check(what, st == 0, st);
    put(path, old);
}

static void instances(void) {
    int f[8], n = 0;
    while (n < 8 && (f[n] = inotify_init1(0)) >= 0) n++;
    check("inotify: the 6th is EMFILE", n == 5 && errno == EMFILE, n);
    close(f[0]);
    check("inotify: closing one gives it back", inotify_init1(0) >= 0 && inotify_init1(0) < 0, errno);
}

static void watches(void) {
    char p[64];
    int a = inotify_init1(0), b = inotify_init1(0), n = 0, w = 0, first = 0;
    for (; n < 12; n++) {
        snprintf(p, sizeof p, D "/%d", n);
        if ((w = inotify_add_watch(n & 1 ? a : b, p, IN_MODIFY)) < 0) break;
        if (!n) first = w;
    }
    check("watches: both count for the user, then ENOSPC", n == 9 && errno == ENOSPC, n);
    check("watches: changing one is fine", inotify_add_watch(b, D "/0", IN_CREATE) == first, errno);
    check("watches: removing one gives it back", !inotify_rm_watch(b, first) && inotify_add_watch(a, D "/10", IN_MODIFY) > 0 && inotify_add_watch(a, D "/11", IN_MODIFY) < 0, errno);
    close(b);
    check("watches: so does closing", inotify_add_watch(a, D "/11", IN_MODIFY) > 0, errno);
}

static void epolls(void) {
    int e = epoll_create1(0), n = 0, f = -1;
    struct epoll_event ev = {EPOLLIN};
    for (; n < 12; n++) if (epoll_ctl(e, EPOLL_CTL_ADD, f = eventfd(0, 0), &ev) < 0) break;
    check("epoll: the 10th is ENOSPC", n == 9 && errno == ENOSPC, n);
    check("epoll: twice the same is still EEXIST", epoll_ctl(e, EPOLL_CTL_ADD, f - 1, &ev) < 0 && errno == EEXIST, errno);
    check("epoll: DEL gives it back", !epoll_ctl(e, EPOLL_CTL_DEL, f - 1, 0) && !epoll_ctl(e, EPOLL_CTL_ADD, f, &ev), errno);
    close(f - 2);
    check("epoll: so does closing the file", !epoll_ctl(e, EPOLL_CTL_ADD, f - 1, &ev) && epoll_ctl(e, EPOLL_CTL_ADD, eventfd(0, 0), &ev) < 0, errno);
}

static void soft(void) {
    int p[9][2], n = 0;
    char b[8192] = "";
    for (; n < 5; n++) if (pipe2(p[n], O_NONBLOCK)) break;
    check("pipes: 4 of 64 KiB, then 8 KiB", n == 5 && fcntl(p[3][0], F_GETPIPE_SZ) == 65536 && fcntl(p[4][0], F_GETPIPE_SZ) == 8192, fcntl(p[4][0], F_GETPIPE_SZ));
    check("pipes: the small one holds 8 KiB", write(p[4][1], b, 8192) == 8192 && write(p[4][1], b, 1) < 0 && errno == EAGAIN, errno);
    check("pipes: it cannot grow", fcntl(p[4][0], F_SETPIPE_SZ, 65536) < 0 && errno == EPERM, errno);
    check("pipes: nor below what it holds", fcntl(p[4][0], F_SETPIPE_SZ, 4096) < 0 && errno == EBUSY, errno);
    check("pipes: others can shrink", fcntl(p[0][0], F_SETPIPE_SZ, 4096) == 4096, errno);
    check("pipes: then it can grow to 16 KiB", fcntl(p[4][0], F_SETPIPE_SZ, 16384) == 16384, errno);
    for (int i = 0; i < 5; i++) close(p[i][0]), close(p[i][1]);
    check("pipes: closing gives all back", !pipe(p[0]) && fcntl(p[0][0], F_GETPIPE_SZ) == 65536, errno);
}

static void hard(void) {
    int p[2], n = 0;
    while (n < 9 && !pipe(p)) n++;
    check("pipes: over the hard limit is ENFILE", n == 4 && errno == ENFILE, n);
}

static void grow(void) {
    int p[2];
    if (pipe(p)) return;
    check("pipes: up to pipe-max-size", fcntl(p[0], F_SETPIPE_SZ, 100000) == 131072, errno);
    check("pipes: not over it", fcntl(p[0], F_SETPIPE_SZ, 131073) < 0 && errno == EPERM, errno);
    check("pipes: 2 GiB + 1 is EINVAL", fcntl(p[0], F_SETPIPE_SZ, 0x80000001u) < 0 && errno == EINVAL, errno);
}

static void timers(void) {
    struct rlimit r = {10, 10};
    timer_t t[12];
    int n = 0;
    setrlimit(RLIMIT_SIGPENDING, &r);
    while (n < 12 && !timer_create(CLOCK_MONOTONIC, 0, &t[n])) n++;
    check("timers: as many as RLIMIT_SIGPENDING, then EAGAIN", n == 10 && errno == EAGAIN, n);
    check("timers: deleting one gives it back", !timer_delete(t[0]) && !timer_create(CLOCK_MONOTONIC, 0, &t[0]), errno);
}

// ---- レコードロック ----
static int set(int f, int type, long at, long len) { struct flock l = {.l_type = type, .l_whence = SEEK_SET, .l_start = at, .l_len = len}; return fcntl(f, F_SETLK, &l); }

/// でたらめに置いて外して、ほかのプロセス (見る人) から 1 バイトずつ見る
static void model(int f) {
    enum { N = 48 };
    char m[N + 1];
    int q[2], a[2], st, off = 0;
    (void)!pipe(q), (void)!pipe(a);
    pid_t c = fork();
    if (!c) {
        close(q[1]);
        for (char x[N], y; read(q[0], &y, 1) == 1; (void)!write(a[1], x, N))
            for (int i = 0; i < N; i++) {
                struct flock l = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = i, .l_len = 1};
                x[i] = fcntl(f, F_GETLK, &l) ? '?' : l.l_type == F_UNLCK ? '.' : l.l_type == F_RDLCK ? 'r' : 'w';
            }
        _exit(0);
    }
    memset(m, '.', N), m[N] = 0;
    srand(7);
    for (int k = 0; k < 1500 && !off; k++) {
        int t = rand() % 3, s = rand() % N, n = rand() % 12;
        char seen[N];
        if (set(f, t, s, n)) off = 1, printf("  setlk %d %d %d: %s\n", t, s, n, strerror(errno));
        memset(m + s, t == F_UNLCK ? '.' : t == F_RDLCK ? 'r' : 'w', n && s + n < N ? n : N - s);
        (void)!write(q[1], "", 1);
        if (read(a[0], seen, N) != N || memcmp(seen, m, N)) off = 1, printf("  %d: type %d at %d+%d\n  want %s\n  got  %.48s\n", k, t, s, n, m, seen);
    }
    check("locks: what others see is what was set", !off, off);
    close(q[1]), waitpid(c, &st, 0);
    set(f, F_UNLCK, 0, 0);
}

/// たくさん置いて外す (Linux は数の 2 乗かかるので、少しだけ)
static void many(int f, int all) {
    double t = now();
    int n = 0;
    while (n < all && !set(f, F_WRLCK, n * 2L, 1)) n++;
    check("locks: many pieces", n == all, n);
    n = 0;
    while (n < all && !set(f, F_UNLCK, n * 2L, 1)) n++;
    t = now() - t;
    check("locks: and back, in a few seconds", n == all && t < 20, t * 1000);
}

static void across_exec(int f, char *self) {
    int g[2], q[2], st;
    char x;
    (void)!pipe(g), (void)!pipe(q);
    pid_t c = fork();
    if (!c) {
        set(f, F_WRLCK, 5, 1);
        dup2(q[0], 100), dup2(g[1], 101), fcntl(q[1], F_SETFD, FD_CLOEXEC);
        execl(self, self, "hold", (char *)0);
        _exit(1);
    }
    close(g[1]);
    struct flock l = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 5, .l_len = 1};
    int r = read(g[0], &x, 1) == 1 && !fcntl(f, F_GETLK, &l);
    check("locks: exec keeps them", r && l.l_type == F_WRLCK && l.l_pid == c, l.l_type == F_WRLCK ? l.l_pid : -1);
    (void)!write(q[1], "", 1), waitpid(c, &st, 0);
    l.l_type = F_WRLCK;
    check("locks: the end drops them", !fcntl(f, F_GETLK, &l) && l.l_type == F_UNLCK, st);
}

// ---- ためこむ人 (aios だけ: Linux では、機械のメモリの大きさしだいで、ほかのものまで殺される) ----
static void hoard(void) {
    static char b[65536];
    struct rlimit r;
    getrlimit(RLIMIT_NOFILE, &r), r.rlim_cur = r.rlim_max, setrlimit(RLIMIT_NOFILE, &r);
    for (int p[2]; !socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, p);) while (write(p[0], b, sizeof b) > 0);
}

static void others(void) {
    int st = 0, go[2];
    long mb = 48;
    (void)!pipe(go);
    pid_t big = fork();  // ふつうにメモリを使っている、ほかの人
    if (!big) {
        if (setgid(1001) || setuid(1001)) _exit(1);
        char *m = mmap(0, mb << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        memset(m, 7, mb << 20);
        (void)!write(go[1], "", 1);
        for (;;) usleep(10000), m[(rand() % (mb << 8)) << 12]++;
    }
    char x;
    (void)!read(go[0], &x, 1);
    pid_t hog[4];
    for (int i = 0; i < 4; i++) if (!(hog[i] = fork())) {
        if (setgid(1000) || setuid(1000)) _exit(1);
        hoard();
        for (;;) pause();
    }
    double end = now() + 90;
    int dead = 0;
    while (!dead && now() < end) {
        for (int i = 0; i < 4; i++) if (hog[i] && waitpid(hog[i], &st, WNOHANG) == hog[i]) dead = 1, hog[i] = 0;
        usleep(20000);
    }
    check("hoard: one that hoards is killed", dead && WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL, st);
    check("hoard: not the one that only uses memory", waitpid(big, &st, WNOHANG) == 0, st);
    for (int i = 0; i < 4; i++) if (hog[i]) kill(hog[i], SIGKILL), waitpid(hog[i], &st, 0);
    kill(big, SIGKILL), waitpid(big, &st, 0);
    int p[2];
    check("hoard: and all goes on", !pipe(p) && write(p[1], "x", 1) == 1, errno);
}

int main(int c, char **v) {
    char x[64];
    if (c > 1) return write(101, "", 1) != 1 || read(100, x, 1) != 1;
    setvbuf(stdout, 0, _IONBF, 0);
    if (geteuid()) { printf("needs root\n"); return 0; }
    mkdir("/tmp", 01777), mkdir(D, 0755);
    for (int i = 0; i < 12; i++) snprintf(x, sizeof x, D "/%d", i), close(open(x, O_CREAT | O_RDWR, 0644));
    with("inotify/max_user_instances", "5", "inotify instances per user", instances);
    with("inotify/max_user_watches", "9", "inotify watches per user", watches);
    with("epoll/max_user_watches", "9", "epoll watches per user", epolls);
    with("pipe-user-pages-soft", "64", "the soft limit of pipe pages", soft);
    with("pipe-user-pages-hard", "64", "the hard limit of pipe pages", hard);
    with("pipe-max-size", "131072", "the largest pipe", grow);
    with("pipe-max-size", "131072", "timers per user", timers);
    int p[2];
    check("root: over pipe-max-size", !pipe(p) && fcntl(p[0], F_SETPIPE_SZ, 4 << 20) == 4 << 20, errno);
    get("/proc/sys/fs/pipe-max-size", x);
    put("/proc/sys/fs/pipe-max-size", "5000");
    char y[64];
    get("/proc/sys/fs/pipe-max-size", y);
    check("pipe-max-size: rounded up", !strcmp(y, "8192"), atoi(y));
    check("pipe-max-size: over 2 GiB is EINVAL", put("/proc/sys/fs/pipe-max-size", "2147483649") < 0 && errno == EINVAL, errno);
    put("/proc/sys/fs/pipe-max-size", "0"), get("/proc/sys/fs/pipe-max-size", y);
    check("pipe-max-size: 0 is a page", !strcmp(y, "4096"), atoi(y));
    put("/proc/sys/fs/pipe-max-size", x);
    int f = open(F, O_CREAT | O_RDWR, 0644);
    int ai = access("/proc/ai", F_OK) == 0;
    model(f), many(f, ai ? 40000 : 4000), across_exec(f, v[0]);
    if (ai) others();
    for (int i = 0; i < 12; i++) snprintf(x, sizeof x, D "/%d", i), unlink(x);
    rmdir(D), unlink(F);
    printf("kmem: %d failed\n", bad);
    return bad != 0;
}
