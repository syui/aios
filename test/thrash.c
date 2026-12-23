// メモリがほとんどないとき (test/thrash.py が /init にして起こす)。worker は、ディスクのファイル W を写して、みなのページをくり返し
// さわる (動いているプログラムの、使っているところ)。hog は、無名のメモリを取って、使いつづける:
//   grow    取りつづける。殺されるのは hog で、worker は止まらない
//   tight   worker がおそくなったら (使っているページがみなは入らなくなった) そこで取るのをやめて、使いつづける。ページは取れるので
//           OOM は来ない: worker は W を読みなおしつづける (Linux も同じ)。hog は、VM のメモリの 4 割より多く取れること (使って
//           いないキャッシュが先に捨てられ、worker のページはそのあと)
//   fit     tight の 10 MB まえまで取って使いつづける。だれも殺されず、worker もおそくならない
//   stream  hog はいない。worker は RAM より大きいファイル S を、頭から終わりまでくり返し読む。だれも殺されない
//   held    MAP_SHARED で書いたページを、片方が sync で書き出しているあいだに (書くのに要るブロックは、キャッシュにないので眠って
//           読む)、もう片方が写すのをやめる。だれも写していないページが残らないこと (aios の /proc/ai/mem で)
//   cmdline: case=…、secs=N (hog が取るのをやめてから見る長さ)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile struct {
    long rounds, began, last, worst;  // worker: まわした数、いまの回のはじめ (ms)、まえの回の長さ、いちばん長い回
    long mb, held;                    // hog: 取った MB、取るのをやめた時刻
} *s;

static long ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void nap(long n) {
    nanosleep(&(struct timespec){n / 1000, n % 1000 * 1000000}, 0);
}

static void worker(const char *path) {
    struct stat st;
    int f = open(path, O_RDONLY);
    if (f < 0 || fstat(f, &st)) printf("thrash: wrong file: %d\n", errno), _exit(1);
    volatile char *m = mmap(0, st.st_size, PROT_READ | PROT_EXEC, MAP_PRIVATE, f, 0);
    if (m == MAP_FAILED) printf("thrash: wrong mmap: %d\n", errno), _exit(1);
    for (;;) {
        s->began = ms();
        for (long i = 0; i < st.st_size; i += 4096) m[i];
        s->last = ms() - s->began;
        if (s->rounds++ && s->last > s->worst) s->worst = s->last;
        nap(5);
    }
}

static void hog(int tight, long most) {
    static char *at[4096];
    for (long i = 0;; i++) {
        if (i < most && !s->held && !(tight && s->rounds > 5 && (s->last > 30 || ms() - s->began > 30))) {
            at[i] = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            if (at[i] == MAP_FAILED) printf("thrash: wrong hog mmap\n"), _exit(1);
            memset(at[i], 1, 1 << 20);
            s->mb = i + 1;
        } else if (!s->held)
            s->held = ms();
        for (long k = 0; k < s->mb; k += 8)
            for (long p = 0; p < 1 << 20; p += 4096) at[k + i % 8 < s->mb ? k + i % 8 : k][p]++;
        nap(10);
    }
}

static long number(const char *path, const char *k) {
    static char j[1 << 16];
    int f = open(path, O_RDONLY);
    long n = f < 0 ? -1 : read(f, j, sizeof j - 1);
    close(f);
    if (n < 0) return -1;
    j[n] = 0;
    char *p = strstr(j, k);
    return p ? strtol(p + strlen(k), 0, 0) : -1;
}

static void held(const char *top) {
    enum { N = 64 << 20, STEP = 256 << 10 };  // 1 KiB のブロックで extent がなければ、STEP ごとに、場所の表のブロックが 1 つ
    char path[60];
    snprintf(path, 60, "%s/held", top);
    int f = open(path, O_RDWR | O_CREAT, 0600), d = open("/proc/sys/vm/drop_caches", O_WRONLY);
    for (long p = 0; p < N; p += STEP)
        if (pwrite(f, path, sizeof path, p) < 0) printf("thrash: wrong held file: %d\n", errno), p = N;
    if (ftruncate(f, N)) printf("thrash: wrong held size: %d\n", errno);
    sync();
    volatile int *go = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    long left = 0;
    for (int i = 0; i < 100 && left <= 0; i++) {
        *go = 0;
        pid_t p = fork();
        if (!p) {
            while (!*go) usleep(50);
            sync(), _exit(0);
        }
        volatile char *m = mmap(0, N, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
        for (long q = 0; q < N; q += STEP) m[q] = i;
        if (write(d, "3", 1) != 1) printf("thrash: wrong drop_caches: %d\n", errno);
        *go = 1;
        usleep(i % 25 * 200);
        munmap((void *)m, N);
        waitpid(p, 0, 0);
        left = number("/proc/ai/mem", "\"shared\":{\"pages\":");
        if (left > 0) printf("thrash: wrong leftover: %ld pages nobody maps are still held (round %d)\n", left, i);
    }
}

static long arg(const char *c, const char *k, long no) {
    c = strstr(c, k);
    return c ? strtol(c + strlen(k), 0, 0) : no;
}

int main(void) {
    mount("devtmpfs", "/dev", "devtmpfs", 0, 0);
    if (fcntl(1, F_GETFD) < 0)
        for (int i = open("/dev/console", O_RDWR); i >= 0 && i < 2;) i = dup(i);
    setvbuf(stdout, 0, _IOLBF, 0);
    mount("proc", "/proc", "proc", 0, 0);
    char c[1000] = "", l[200], *top = "";
    int f0 = open("/proc/cmdline", O_RDONLY);
    if (read(f0, c, 999) < 0) printf("thrash: wrong cmdline\n");
    close(f0);
    if (strstr(c, "rdinit=")) {  // 手本の Linux
        FILE *f = fopen("/mods/list", "r");
        while (f && fgets(l, 200, f)) {
            l[strcspn(l, "\n")] = 0;
            int fd = open(l, O_RDONLY);
            syscall(SYS_finit_module, fd, "", 0), close(fd);
        }
        mkdir("/m", 0755), top = "/m";
        int r = -1;
        for (int i = 0; i < 100 && (r = mount("/dev/sda", "/m", "ext4", 0, 0)); i++) usleep(100000);
        if (r) printf("thrash: wrong mount: %d\n", errno);
    }
    if (strstr(c, " case=held")) {
        held(top);
        printf("thrash: done\n");
        reboot(RB_POWER_OFF);
    }
    mlockall(MCL_CURRENT);  // 見はる役は、自分のページを待たない
    s = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    long secs = arg(c, " secs=", 15) * 1000, most = arg(c, " most=", 4096);
    int stream = !!strstr(c, " case=stream"), tight = !!strstr(c, " case=tight");
    char path[40];
    snprintf(path, 40, "%s/%s", top, stream ? "S" : "W");
    pid_t w = fork(), h = -1;
    if (!w) munlockall(), worker(path), _exit(0);
    while (!stream && s->rounds < 5) nap(10);  // W がみなキャッシュに入ってから
    s->worst = 0;
    if (!stream && !(h = fork())) munlockall(), hog(tight, most), _exit(0);
    long from = ms(), end = 0, died = 0, r0 = s->rounds;
    for (;;) {
        int st;
        pid_t p = waitpid(-1, &st, WNOHANG);
        long now = ms();
        if (s->rounds && now - s->began > s->worst) s->worst = now - s->began;  // まだ終わらない回も
        if (p == w) printf("thrash: wrong worker exit: %d after %ld ms\n", st, now - from), w = -1;
        if (p == h) died = now, h = -1, printf("thrash: hog died: %d at %ld MB, %ld ms after it stopped growing\n", st, s->mb, s->held ? now - s->held : 0);
        if (!end && (stream || s->held || died)) end = now + (died ? 2000 : secs), r0 = s->rounds, from = now;
        if (died && end > died + 2000) end = died + 2000;
        if (w < 0 || (end && now >= end)) break;
        nap(20);
    }
    printf("thrash: rounds %ld in %ld ms, last %ld ms, worst %ld ms, hog %ld MB %s\n", s->rounds - r0, ms() - from, s->last, s->worst, s->mb, h > 0 ? "alive" : "gone");
    printf("thrash: done\n");
    reboot(RB_POWER_OFF);
    for (;;) pause();
}
