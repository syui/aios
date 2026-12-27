// 眠っているだけのプロセスがたくさんいても、ほかの人のシステムコールは重くならないか
//   crowd [N]     N 人 (既定 2000) が poll で眠っているときと、いないときの、まん中の時間をくらべる
// 前の aios は、パイプに書く、シグナルを送る、子が終わる、/proc を引くたびに、眠っている人か、生きている人を、みな見ていた (4000 人で、
// パイプを 1 往復する 1 µs が 112 µs、TCP の接続 4.5 µs が 345 µs)。大きなロックの中なので、ほかの CPU の人も待った
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <fcntl.h>
#include <linux/falloc.h>
#include <net/if.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { TRIES = 101 };

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}

static void pipes(void) {
    int p[2];
    char c = 1;
    if (pipe(p) || write(p[1], &c, 1) != 1 || read(p[0], &c, 1) != 1)
        exit(2);
    close(p[0]), close(p[1]);
}

static void tcp(void) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t n = sizeof a;
    int l = socket(AF_INET, SOCK_STREAM, 0), c = socket(AF_INET, SOCK_STREAM, 0);
    if (bind(l, (void *)&a, n) || listen(l, 1) || getsockname(l, (void *)&a, &n) || connect(c, (void *)&a, n))
        exit(2);
    close(accept(l, NULL, NULL)), close(c), close(l);
}

static void forks(void) {
    pid_t p = fork();
    if (!p)
        _exit(0);
    if (p < 0 || waitpid(p, NULL, 0) != p)
        exit(2);
}

static void group(void) { kill(0, 0), getpriority(PRIO_PGRP, 0); }
static void waits(void) { waitpid(-1, NULL, WNOHANG); }

static void usage(void) {
    struct rusage r;
    getrusage(RUSAGE_SELF, &r);
}

static void proc(void) {
    static char b[4096];
    int f = open("/proc/self/stat", O_RDONLY);
    if (f < 0 || read(f, b, sizeof b) <= 0)
        exit(2);
    close(f);
}

static void quiet(int s) { (void)s; }
static void signals(void) { kill(getpid(), SIGUSR1); }

// だれかが写しているファイルの穴あけと切りつめ (前は、すべてのプロセスの領域を見た)
static void cuts(void) {
    static int f = -1;
    static char *m;
    if (f < 0) {
        f = memfd_create("crowd", 0);
        if (ftruncate(f, 65536) || (m = mmap(NULL, 65536, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0)) == MAP_FAILED)
            exit(2);
        // (あとで fork する眠る人たちは、写さない)
        madvise(m, 65536, MADV_DONTFORK);
    }
    m[8192] = m[32768] = 1;
    if (fallocate(f, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 8192, 4096) || ftruncate(f, 32768) || ftruncate(f, 65536) || m[8192] || m[32768])
        exit(2);
}

// 自分のマウントの namespace で、マウントして外す (前は、外すたびに、みなの開いているものと写しているものを見て、使っている人をさがした)
static int own;
static void mounts(void) {
    if (own && (mount("crowd", "crowd.d", "tmpfs", 0, NULL) || umount("crowd.d")))
        exit(2);
}

static void put(const char *path, const char *text) {
    int f = open(path, O_WRONLY);
    own &= f >= 0 && write(f, text, strlen(text)) == (ssize_t)strlen(text);
    close(f);
}

// ディレクトリを作って、名前を変えて、消す (前は、名前を変えるたびに、みなの覚えている名前を見て直し、消すたびに、そこにいる人をさがした)
static void dirs(void) {
    if (mkdir("crowd.a", 0755) || rename("crowd.a", "crowd.b") || rmdir("crowd.b"))
        exit(2);
}

static const struct {
    const char *what;
    void (*f)(void);
} ops[] = {
    {"write to a pipe", pipes}, {"connect over TCP", tcp}, {"fork, exit and wait", forks}, {"signal a process group", group},
    {"waitpid without a child", waits}, {"getrusage", usage}, {"read /proc/self/stat", proc}, {"send a signal", signals},
    {"cut a mapped file", cuts}, {"mount and unmount", mounts},
    {"rename a directory", dirs},
};
enum { OPS = sizeof ops / sizeof *ops };

static int cmp(const void *a, const void *b) {
    double x = *(double *)a, y = *(double *)b;
    return (x > y) - (x < y);
}

static void measure(double *out) {
    for (int k = 0; k < OPS; k++) {
        double d[TRIES];
        for (int i = 0; i < TRIES; i++) {
            double t = now();
            ops[k].f();
            d[i] = now() - t;
        }
        qsort(d, TRIES, sizeof *d, cmp);
        out[k] = d[TRIES / 2];
    }
}

int main(int argc, char **argv) {
    int n = argc > 1 ? atoi(argv[1]) : 2000, made = 0, bad = 0;
    double few[OPS], many[OPS];
    signal(SIGUSR1, quiet);
    // (何もない Linux の VM では、lo がまだ上がっていない)
    struct ifreq lo = {.ifr_name = "lo", .ifr_flags = IFF_UP};
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    ioctl(s, SIOCSIFFLAGS, &lo);
    close(s);
    // (ユーザーの namespace を作らせてもらえないところでは、マウントは測らない)
    char map[32];
    snprintf(map, sizeof map, "0 %d 1", getuid());
    mkdir("crowd.d", 0755);
    own = !unshare(CLONE_NEWUSER | CLONE_NEWNS);
    if (own)
        put("/proc/self/uid_map", map);
    measure(few);

    // 眠る人たちは、べつの親の子で、べつのセッション
    int up[2], down[2];
    if (pipe(up) || pipe(down))
        return 2;
    pid_t h = fork();
    if (!h) {
        setsid();
        close(up[0]), close(down[1]);
        for (; made < n; made++) {
            pid_t p = fork();
            if (p < 0)
                break;
            if (!p) {
                struct pollfd v = {down[0], POLLIN, 0};
                close(up[1]);
                poll(&v, 1, -1);
                _exit(0);
            }
        }
        if (write(up[1], &made, sizeof made) != sizeof made)
            _exit(2);
        while (wait(NULL) > 0)
            ;
        _exit(0);
    }
    close(down[0]);
    if (read(up[0], &made, sizeof made) != sizeof made)
        return 2;
    usleep(300000);
    // (はじめの 1 回は、キャッシュが冷えている)
    measure(many);
    measure(many);
    close(down[1]);
    waitpid(h, NULL, 0);

    fprintf(stderr, "# %d sleepers\n", made);
    for (int k = 0; k < OPS; k++) {
        int ok = many[k] < few[k] * 4 + 15;
        printf("%s %s", ok ? "ok" : "FAIL", ops[k].what);
        if (!ok)
            printf(" (%.1f us, without them %.1f us)", many[k], few[k]), bad++;
        printf("\n");
        fprintf(stderr, "# %-26s %8.1f %8.1f us\n", ops[k].what, few[k], many[k]);
    }
    rmdir("crowd.d");
    if (!own)
        fprintf(stderr, "# no user namespace: mounts were not tried\n");
    printf("crowd: %d failed\n", bad);
    return bad != 0;
}
