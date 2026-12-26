// マウントの数の上限 (Linux の fs.mount-max: こえると ENOSPC)。特権のない人がユーザーの namespace の中で、自分の下へ自分をまるごと bind
// すると、数は 1 回ごとに倍になる。上限で止まり、そのあいだほかの人が長く待たず、たくさんのマウントを見る・外すのも、数の 2 乗かからない
//   ./mountmax   (root で。中で uid 1000 になる)
// gcc -O2 -static -o mountmax test/mountmax.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int bad;
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static void check(const char *what, int ok, double v) { printf("%s %s (%.1f)\n", ok ? "ok  " : "FAIL", what, v); bad += !ok; }
static void put(const char *p, const char *s) { int f = open(p, O_WRONLY); if (f >= 0) { (void)!write(f, s, strlen(s)); close(f); } }
static long get(const char *p) { char b[32] = ""; int f = open(p, O_RDONLY); if (f < 0) return -1; (void)!read(f, b, 31); close(f); return atol(b); }
static long lines(const char *p) {
    static char b[1 << 16];
    long n = 0;
    ssize_t r;
    int f = open(p, O_RDONLY);
    while ((r = read(f, b, sizeof b)) > 0) for (ssize_t i = 0; i < r; i++) n += b[i] == '\n';
    close(f);
    return n;
}

// 特権のない人の側。slow には、いちばん長かった 1 回 (ms)
static int crowd(long max) {
    char d[64];
    if (setgid(1000) || setuid(1000)) return 1;
    prctl(PR_SET_DUMPABLE, 1);
    if (unshare(CLONE_NEWUSER | CLONE_NEWNS)) { printf("skip: unshare: %s\n", strerror(errno)); return 0; }
    put("/proc/self/setgroups", "deny"), put("/proc/self/uid_map", "0 1000 1"), put("/proc/self/gid_map", "0 1000 1");
    if (mount("t", "/tmp/mountmax", "tmpfs", 0, 0)) { perror("tmpfs"); return 1; }
    int i, e = 0;
    double most = 0;
    for (i = 0; i < 40 && !e; i++) {
        snprintf(d, sizeof d, "/tmp/mountmax/%d", i);
        double t = now();
        mkdir(d, 0755);
        if (mount("/tmp/mountmax", d, 0, MS_BIND | MS_REC, 0)) e = errno;
        if (now() - t > most) most = now() - t;
    }
    check("the doubling bind ends with ENOSPC", e == ENOSPC, i);
    long n = lines("/proc/self/mounts");
    check("no more mounts than fs.mount-max", n > 1000 && n <= max, n);
    double t = now();
    check("mountinfo has the same number", lines("/proc/self/mountinfo") == n, now() - t);
    check("a single small bind still answers", mkdir("/tmp/mountmax/one", 0755) == 0, 0);
    int r = mount("/tmp/mountmax/one", "/tmp/mountmax/one", 0, MS_BIND, 0);
    check("one more, or ENOSPC", !r || errno == ENOSPC, r ? errno : 0);
    pid_t c = fork();
    if (!c) _exit(unshare(CLONE_NEWNS) && errno != ENOSPC);
    int st;
    waitpid(c, &st, 0);
    check("a copy of the namespace, or ENOSPC", st == 0, st);
    snprintf(d, sizeof d, "/tmp/mountmax/%d", i - 2);
    check("the biggest tree goes away", !umount2(d, MNT_DETACH), 0);
    long left = lines("/proc/self/mounts");
    check("and the rest is still there", left > n / 3 && left < n, left);
    return bad != 0;
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (geteuid()) { printf("needs root\n"); return 0; }
    mkdir("/tmp", 01777), mkdir("/tmp/mountmax", 0755);
    if (chown("/tmp/mountmax", 1000, 1000)) return 1;
    long max = get("/proc/sys/fs/mount-max");
    check("fs.mount-max", max >= 1000, max);
    double *worst = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pid_t other = fork();
    if (!other) {
        // ほかの人: 1 ms ごとにファイルを作って消す
        for (;;) {
            double t = now();
            struct timespec ms = {0, 1000000};
            nanosleep(&ms, 0);
            rmdir("/tmp/mountmax.other"), mkdir("/tmp/mountmax.other", 0755), rmdir("/tmp/mountmax.other");
            if (now() - t > *worst) *worst = now() - t;
        }
    }
    pid_t c = fork();
    if (!c) _exit(crowd(max));
    int st;
    waitpid(c, &st, 0);
    usleep(20000);
    kill(other, 9), waitpid(other, 0, 0);
    check("the crowd", st == 0, st);
    check("nobody waited for a second", *worst < 1000, *worst);
    // 上限を小さくすれば、root も
    if (!unshare(CLONE_NEWNS)) {
        mount(0, "/", 0, MS_REC | MS_PRIVATE, 0);
        put("/proc/sys/fs/mount-max", "1");
        int r = mount("t", "/tmp/mountmax", "tmpfs", 0, 0), e = errno;
        char b[32];
        snprintf(b, sizeof b, "%ld", max), put("/proc/sys/fs/mount-max", b);
        check("a small fs.mount-max stops root too", r && e == ENOSPC, r ? e : 0);
        check("fs.mount-max is back", get("/proc/sys/fs/mount-max") == max && !mount("t", "/tmp/mountmax", "tmpfs", 0, 0), 0);
        umount("/tmp/mountmax");
    }
    rmdir("/tmp/mountmax");
    printf("mountmax: %d failed\n", bad);
    return bad != 0;
}
