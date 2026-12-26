// メモリがほとんどないところへ、大きなプロセス (VM のような) と、ビルドのような仕事をのせて、おそいディスク (root) に書かせつづける。
// そのあいだも、ほかの人は動くか (test/memstorm.py)。
//   memstorm DIR SECS PEOPLE BIG%      BIG% は大きなプロセスの大きさ (RAM の)
//   memstorm job DIR N               ビルドの仕事 1 つ
//   memstorm swap FILE SECS          スワップへ出て、もどったページの中身 (fork した子と、スレッドと、swapoff も、いっしょに)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/swap.h>
#include <sys/sysinfo.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static size_t ram(void) {
    struct sysinfo s;
    sysinfo(&s);
    return s.totalram * s.mem_unit;
}

static char page[4096];

/// コンパイラのように: メモリを RAM の 3〜9% 使い、小さなファイルをたくさんと、大きなファイルを MAP_SHARED で (リンカ) 書く
static int job(const char *dir, int n) {
    srand(n * 7919 + getpid());
    size_t want = ram() / 100 * (3 + rand() % 7);
    char *m = mmap(0, want, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0), p[200];
    if (m == MAP_FAILED) return 3;
    for (size_t i = 0; i < want; i += 4096) {
        m[i] = i >> 12;
        if (i % (want / 32 / 4096 * 4096) == 0) {
            snprintf(p, sizeof p, "%s/o%d-%zu", dir, n, i / 4096);
            int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
            for (int k = rand() % 40; fd >= 0 && k >= 0; k--) if (write(fd, page, 4096) != 4096) return 4;
            close(fd);
        }
    }
    snprintf(p, sizeof p, "%s/exe%d", dir, n);
    int fd = open(p, O_RDWR | O_CREAT | O_TRUNC, 0755);
    size_t size = (4 + rand() % 12) << 20;
    if (fd < 0 || ftruncate(fd, size)) return 5;
    char *o = mmap(0, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    for (size_t i = 0; i < size; i += 4096) memcpy(o + i, m + i % want, 4096);
    munmap(o, size), close(fd);
    for (size_t i = 0; i < want; i += 4096) if (m[i] != (char)(i >> 12)) return 6;
    // 前の仕事の出したものを読む
    snprintf(p, sizeof p, "%s/exe%d", dir, n ? n - 1 : 0);
    fd = open(p, O_RDONLY);
    static char b[65536];
    while (fd >= 0 && read(fd, b, sizeof b) > 0);
    snprintf(p, sizeof p, "rm -f %s/o%d-*", dir, n);
    return system(p) ? 7 : 0;
}

struct beat {
    const char *name;
    int (*f)(void);
    int every, limit;
    _Atomic double begun, most;
    _Atomic long n, bad;
};
static atomic_int stop;
static char log_path[200];

static int nap(void) { return usleep(10000); }
static int append(void) {
    int fd = open(log_path, O_WRONLY | O_CREAT | O_APPEND, 0644), r = fd < 0 || write(fd, "a line of a log\n", 16) != 16;
    return close(fd), r;
}
static int run(void) {
    pid_t p = vfork();
    if (!p) execl("/bin/busybox", "true", (char *)0), _exit(errno);
    int st = -1, e = p < 0 ? errno : 0;
    if (p > 0 && waitpid(p, &st, 0) == p && !st) return 0;
    return printf("  exec: fork %s, status %#x\n", strerror(e), st), 1;
}
static int touch(void) {
    char *m = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (m == MAP_FAILED) return 1;
    for (int i = 0; i < 1 << 20; i += 4096) m[i] = 1;
    return munmap(m, 1 << 20);
}
static struct beat beats[] = {{"nap", nap, 0, 300}, {"append", append, 50, 3000}, {"exec", run, 100, 5000}, {"touch 1 MiB", touch, 20, 3000}};

static void *beating(void *x) {
    struct beat *b = x;
    while (!stop) {
        b->begun = now();
        if (b->f()) b->bad++;
        double t = now() - b->begun;
        b->begun = 0;
        b->n++;
        if (t > b->most) b->most = t;
        usleep(b->every * 1000);
    }
    return 0;
}

// ---- スワップから、正しい中身がもどるか ----

struct cell {
    unsigned long who, i, ver, more[61];
};
static struct cell *cells;
static size_t ncells;
static double until;
static atomic_long looked, wrong;

static void fill(struct cell *x, unsigned long who, unsigned long i, unsigned long ver) {
    x->who = who, x->i = i, x->ver = ver;
    for (int k = 0; k < 61; k++) x->more[k] = who * 31 + i * 7 + ver + k;
}

static void look(struct cell *x, unsigned long who, unsigned long i, const char *what) {
    looked++;
    int bad = x->who != who || x->i != i;
    for (int k = 0; k < 61; k++) bad |= x->more[k] != x->who * 31 + x->i * 7 + x->ver + k;
    if (bad && wrong++ < 5) printf("  %s: page %lu of %lu holds %lu of %lu, version %lu\n", what, i, who, x->i, x->who, x->ver);
}

/// 自分の受け持ち (n 人の k 番目) のページだけを、書きかえては見なおす
static void *worker(void *a) {
    unsigned long k = (unsigned long)a, r = k * 7919 + getpid();
    while (now() < until) {
        unsigned long i = (r = r * 6364136223846793005ul + 1) >> 20;
        i = i % (ncells / 3) * 3 + k;
        // つづいたところも (いっしょに読むスロット)
        for (int j = 0; j < 16 && i < ncells && now() < until; j++, i += 3) {
            struct cell *x = cells + i * 8;
            look(x, getppid(), i, "a thread");
            if (r >> 60 & 1) fill(x, getppid(), i, x->ver + 1);
        }
    }
    return 0;
}

static int swapped(const char *file, int secs) {
    int people = 3, failed = 0;
    until = now() + secs * 1e3;
    for (int p = 0; p < people; p++) if (!fork()) {
        // 3 人あわせて RAM の 108%。1 人は半分で終わる: そのあとは、swapoff ができる
        if (p == 2) until -= secs * 500;
        ncells = ram() / 100 * 36 / 4096;
        cells = mmap(0, ncells * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        unsigned long me = getppid();
        for (unsigned long i = 0; i < ncells; i++) fill(cells + i * 8, me, i, 0);
        while (now() < until && !wrong) {
            pthread_t t[3];
            double all = until;
            until = now() + 2000 < all ? now() + 2000 : all;
            for (unsigned long k = 0; k < 3; k++) pthread_create(t + k, 0, worker, (void *)k);
            // 子は、fork したときの中身を見る。親が書きかえても、変わらない
            unsigned long r = rand();
            pid_t kid = fork();
            if (!kid) {
                for (int n = 0; n < 3000 && now() < until; n++) {
                    unsigned long i = (r = r * 6364136223846793005ul + 1) >> 20;
                    struct cell *x = cells + i % ncells * 8;
                    look(x, me, i % ncells, "the child");
                    unsigned long was = x->ver;
                    fill(x, me, i % ncells, was + 1000000);
                    look(x, me, i % ncells, "the child, again");
                }
                _exit(wrong != 0);
            }
            for (int k = 0; k < 3; k++) pthread_join(t[k], 0);
            int st = 0;
            waitpid(kid, &st, 0);
            if (st) wrong++;
            until = all;
        }
        // さいごに、みな (先に終わる 1 人は、しない)
        for (unsigned long i = 0; p != 2 && i < ncells; i++) look(cells + i * 8, me, i, "at the end"), wrong += cells[i * 8].ver >= 1000000;
        printf("  %ld pages looked at, %ld wrong\n", looked, wrong);
        _exit(wrong ? 1 : 0);
    }
    // そのあいだに、スワップをやめたり (入りきらなければ ENOMEM)、また使ったり
    int off = 0, full = 0;
    while (now() < until - 4000 || (!off && now() < until + 10000)) {
        usleep(3000000);
        struct sysinfo s;
        sysinfo(&s);
        double t = now();
        int r = swapoff(file);
        if (r && errno != ENOMEM) failed++, printf("FAIL swapoff: %s\n", strerror(errno));
        r ? full++ : off++;
        printf("  swapoff: %s in %.0f ms (free %lu MiB, swapped %lu MiB)", r ? "no room" : "ok", now() - t, s.freeram >> 20, (s.totalswap - s.freeswap) >> 20);
        sysinfo(&s);
        printf(" -> free %lu MiB, swapped %lu MiB\n", s.freeram >> 20, (s.totalswap - s.freeswap) >> 20);
        if (!r && swapon(file, 0)) failed++, printf("FAIL swapon: %s\n", strerror(errno));
    }
    for (int p = 0; p < people; p++) {
        int st;
        if (wait(&st) < 0 || st) failed++, printf("FAIL a process ended with %#x\n", st);
    }
    double t = now();
    if (swapoff(file)) failed++, printf("FAIL the last swapoff: %s\n", strerror(errno));
    printf("%s swap: %d swapoffs, %d without room, the last in %.0f ms\n", failed ? "FAIL" : "ok", off, full, now() - t);
    printf("memstorm: %d failed\n", failed);
    return failed;
}

int main(int c, char **v) {
    setvbuf(stdout, 0, _IOLBF, 0);
    if (c == 4 && !strcmp(v[1], "swap")) return swapped(v[2], atoi(v[3]));
    if (c == 4 && !strcmp(v[1], "job")) return job(v[2], atoi(v[3]));
    const char *dir = v[1];
    int secs = atoi(v[2]), people = atoi(v[3]), big = atoi(v[4]), failed = 0, killed = 0, jobs = 0, odd = 0;
    snprintf(log_path, sizeof log_path, "%s/log", dir);
    memset(page, 'x', sizeof page);
    mlockall(MCL_CURRENT);
    pid_t vm = fork();
    if (!vm) {
        size_t n = ram() / 100 * big;
        char *m = mmap(0, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        for (size_t i = 0; i < n; i += 4096) m[i] = 1;
        for (unsigned long r = 1;; r = r * 6364136223846793005ul + 1) if (m[(r >> 20) % n]++, !(r >> 44 & 1023)) usleep(1000);
    }
    pthread_t t[8];
    int nb = sizeof beats / sizeof *beats;
    for (int i = 0; i < nb; i++) pthread_create(t + i, 0, beating, beats + i);
    pid_t who[64] = {0};
    double t0 = now(), said = t0;
    for (int n = 0; now() < t0 + secs * 1e3;) {
        for (int i = 0; i < people; i++) if (!who[i]) {
            char k[20];
            snprintf(k, sizeof k, "%d", i + people * (n++ % 4));
            if (!(who[i] = fork())) execl("/proc/self/exe", "memstorm", "job", dir, k, (char *)0), _exit(8);
        }
        int st;
        usleep(5000);
        for (int i = 0; i < people; i++) if (who[i] && waitpid(who[i], &st, WNOHANG) == who[i]) {
            who[i] = 0, jobs++;
            if (WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL) killed++;
            else if (st) odd++, printf("  a job ended with %#x\n", st);
        }
        if (vm > 0 && waitpid(vm, &st, WNOHANG) == vm) vm = 0, printf("  the big process died (%#x)\n", st);
        if (now() > said + 5000) {
            said = now();
            struct sysinfo s;
            sysinfo(&s);
            printf("  %2.0f s: %d jobs, %d killed, free %lu MiB;", (said - t0) / 1e3, jobs, killed, s.freeram * s.mem_unit >> 20);
            for (int i = 0; i < nb; i++) printf(" %s %.0f ms (%ld%s)", beats[i].name, beats[i].begun && now() - beats[i].begun > beats[i].most ? now() - beats[i].begun : beats[i].most, beats[i].n, beats[i].bad ? ", failed" : "");
            printf("\n");
        }
    }
    stop = 1;
    for (int i = 0; i < people; i++) if (who[i]) kill(who[i], SIGKILL);
    if (vm > 0) kill(vm, SIGKILL);
    double t1 = now();
    while (wait(0) > 0 || errno == EINTR);
    if (now() - t1 > 10000) failed++, printf("FAIL the jobs took %.0f ms to die\n", now() - t1);
    for (int i = 0; i < nb; i++) {
        pthread_join(t[i], 0);
        int bad = beats[i].most > beats[i].limit || beats[i].bad;
        failed += bad;
        printf("%s %s: %ld times, %.0f ms at most (limit %d), %ld failed\n", bad ? "FAIL" : "ok", beats[i].name, beats[i].n, beats[i].most, beats[i].limit, beats[i].bad);
    }
    if (odd) failed++, printf("FAIL %d jobs failed\n", odd);
    printf("memstorm: %d failed (%d jobs, %d killed)\n", failed, jobs, killed);
    return failed;
}
