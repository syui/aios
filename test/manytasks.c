// スレッドとプロセスをたくさん作る (前はぜんぶで 512 までだった: proc.rs の NPROC)。カーネルのスタックと表は使う分だけ取るので、
//   threads N   N このスレッドをいちどに (みな動きだして、番号 (tid) がみなちがい、自分のスタックの値がこわれていない)
//   again       終わったあとに、もう 1 度 (返したスタックの番地をまた使う: 古い TLB が残っていれば、ここでこわれる)
//   procs N     N このプロセスをいちどに fork して、みな wait で回収できる (終わりの番号もあう)
//   cut         そのあいだも、だれも写していないファイルを短くするのは、同じくらい速い (前は、みなのメモリの表を見て回った: 8000 で 7 ms)
//   churn       たまりと空きを行き来しながら (半分ずつ終わらせて、また作る)
//   limit       RLIMIT_NPROC を、いま自分の uid で動いているタスクの数より 150 多くすると、150 にとどくころに EAGAIN (root で
//               なければ。前からいるものが多ければ、それが何かも書く)
// 引数: [スレッドの数 [プロセスの数]] (既定 3000 と 1000)
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

// スレッドのユーザーのスタック。aarch64 の glibc は、これより小さいと EINVAL で、既定の 8 MiB のままになる
#define STACK (128 << 10)

static int bad;
static atomic_int up, wrong;
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cv = PTHREAD_COND_INITIALIZER;
static int go;
static int *tids;

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void say(int ok, const char *what, const char *more) {
    printf("%s %s%s%s\n", ok ? "ok" : "FAIL", what, *more ? ": " : "", more);
    bad += !ok;
}

static void *body(void *a) {
    long i = (long)a;
    volatile long mark = i * 7 + 1;
    tids[i] = syscall(SYS_gettid);
    atomic_fetch_add(&up, 1);
    pthread_mutex_lock(&mu);
    while (!go)
        pthread_cond_wait(&cv, &mu);
    pthread_mutex_unlock(&mu);
    // カーネルのスタックを使う (眠って、起きる)
    for (int k = 0; k < 3; k++) {
        struct timespec t = {0, 1000000 + i % 7 * 300000};
        nanosleep(&t, 0);
        if (syscall(SYS_gettid) != tids[i] || mark != i * 7 + 1)
            atomic_fetch_add(&wrong, 1);
    }
    return (void *)(i + 1);
}

static int cmp(const void *a, const void *b) { return *(const int *)a - *(const int *)b; }

static void threads(int n, const char *name) {
    pthread_t *t = calloc(n, sizeof *t);
    tids = calloc(n, sizeof *tids);
    pthread_attr_t at;
    pthread_attr_init(&at);
    pthread_attr_setstacksize(&at, STACK);
    go = 0, up = 0, wrong = 0;
    double t0 = now();
    int made = 0, err = 0;
    while (made < n && !(err = pthread_create(&t[made], &at, body, (void *)(long)made)))
        made++;
    while (up < made)
        usleep(1000);
    double t1 = now();
    pthread_mutex_lock(&mu);
    go = 1;
    pthread_cond_broadcast(&cv);
    pthread_mutex_unlock(&mu);
    int lost = 0;
    for (int i = 0; i < made; i++) {
        void *r;
        if (pthread_join(t[i], &r) || (long)r != i + 1)
            lost++;
    }
    double t2 = now();
    qsort(tids, made, sizeof *tids, cmp);
    int dup = 0;
    for (int i = 1; i < made; i++)
        dup += tids[i] == tids[i - 1];
    char b[200];
    snprintf(b, sizeof b, "%d of %d (%s), %d wrong, %d lost, %d same tid", made, n, err ? strerror(err) : "no error", wrong, lost, dup);
    say(made == n && !wrong && !lost && !dup, name, b);
    fprintf(stderr, "# %s: create %.3f s (%.1f us each), finish %.3f s\n", name, t1 - t0, (t1 - t0) / made * 1e6, t2 - t1);
    free(t), free(tids);
}

// いま走っているもの (cut が遅かったとき、だれに番をゆずったのか)
static void running(void) {
    DIR *d = opendir("/proc");
    for (struct dirent *e; d && (e = readdir(d));) {
        char p[300], b[200] = "", *q;
        snprintf(p, sizeof p, "/proc/%s/stat", e->d_name);
        int f = e->d_name[0] >= '1' && e->d_name[0] <= '9' ? open(p, O_RDONLY) : -1;
        if (f >= 0 && read(f, b, sizeof b - 1) > 0 && (q = strrchr(b, ')')) && q[2] == 'R')
            fprintf(stderr, "# running: %.100s\n", b);
        if (f >= 0)
            close(f);
    }
    if (d)
        closedir(d);
}

// aios の大きなロックの数えなおし (/proc/bkl。Linux と、root でないときは、なにもしない) と、その表のはじめ (だれが持っていたか)
static void lock_all(const char *how) {
    int f = open("/proc/bkl", O_WRONLY);
    if (f >= 0 && write(f, how, strlen(how)) < 0)
        fprintf(stderr, "# bkl: errno %d\n", errno);
    if (f >= 0)
        close(f);
}

static void lock_say(void) {
    char b[400];
    FILE *f = fopen("/proc/bkl", "r");
    for (int i = 0; f && i < 24 && fgets(b, sizeof b, f); i++)
        fprintf(stderr, "# bkl: %s", b);
    if (f)
        fclose(f);
}

static struct rusage before;
static struct stat file;

// fd を短くするのにかかる時間 (us)
static double cut1(int fd) {
    static char b[8192] = {1};
    if (pwrite(fd, b, sizeof b, 0) != sizeof b)
        exit(2);
    double a = now();
    if (ftruncate(fd, 4096))
        exit(2);
    return (now() - a) * 1e6;
}

// ファイルを短くするのにかかる時間 (us、まん中)
static double cut(void) {
    double d[101];
    getrusage(RUSAGE_SELF, &before);
    int fd = memfd_create("cut", 0);
    fstat(fd, &file);
    for (int i = 0; i < 101; i++)
        d[i] = cut1(fd);
    close(fd);
    for (int i = 0; i <= 50; i++)
        for (int k = i + 1; k < 101; k++)
            if (d[k] < d[i]) {
                double x = d[i];
                d[i] = d[k], d[k] = x;
            }
    return d[50];
}

// 256 このファイルのうち、いつも most us より遅いものの数 (前は、みなの写しているファイルと、番号の混ぜ方が重なるものがあった)
static int slow(double most) {
    int bad = 0;
    for (int i = 0; i < 256; i++) {
        int fd = memfd_create("cut", 0);
        double best = 1e9;
        for (int k = 0; k < 5; k++) {
            double d = cut1(fd);
            best = d < best ? d : best;
        }
        bad += best > most;
        close(fd);
    }
    return bad;
}

static void procs(int n) {
    pid_t *p = calloc(n, sizeof *p);
    int fd[2], up[2], made = 0, e = 0, wrongst = 0;
    if (pipe(fd) || pipe(up))
        exit(2);
    double few = cut(), t0 = now();
    for (; made < n; made++) {
        p[made] = fork();
        if (p[made] < 0) {
            e = errno;
            break;
        }
        if (!p[made]) {
            char c = 0;
            close(fd[1]);
            if (write(up[1], &c, 1) != 1)
                _exit(255);
            while (read(fd[0], &c, 1) > 0)
                ;
            _exit(made % 251);
        }
    }
    double t1 = now();
    // みなが走りだして、眠ってから測る (走りだすさいちゅうの混みぐあいは見ない)
    char c;
    for (int i = 0; i < made; i++)
        if (read(up[0], &c, 1) != 1)
            exit(2);
    usleep(20000);
    lock_all("all");
    double many = cut(), t2 = now();
    if (many >= few * 20 + 20) {
        lock_say();
        struct rusage r;
        getrusage(RUSAGE_SELF, &r);
        fprintf(stderr, "# cut: file %#lx:%lu, switched %ld times (%ld of them slept)\n", (long)file.st_dev, (long)file.st_ino, r.ru_nvcsw + r.ru_nivcsw - before.ru_nvcsw - before.ru_nivcsw, r.ru_nvcsw - before.ru_nvcsw);
        running();
        t2 = now();
    }
    int others = slow(few * 20 + 20);
    lock_all("reset");
    close(fd[0]), close(fd[1]), close(up[0]), close(up[1]);
    for (int i = 0; i < made; i++) {
        int st;
        if (waitpid(p[i], &st, 0) != p[i] || !WIFEXITED(st) || WEXITSTATUS(st) != i % 251)
            wrongst++;
    }
    char b[200];
    snprintf(b, sizeof b, "%d of %d (%s), %d wrong status", made, n, e ? strerror(e) : "no error", wrongst);
    say(made == n && !wrongst, "procs", b);
    fprintf(stderr, "# procs: fork %.3f s (%.1f us each), finish %.3f s\n", t1 - t0, (t1 - t0) / made * 1e6, now() - t2);
    snprintf(b, sizeof b, "%.1f us, before them %.1f us, %d of 256 more files are slow", many, few, others);
    say(many < few * 20 + 20 && !others, "cut", b);
    free(p);
}

static void *quick(void *a) {
    volatile char b[2000];
    memset((void *)b, (long)a & 255, sizeof b);
    sched_yield();
    for (unsigned i = 0; i < sizeof b; i++)
        if (b[i] != (char)((long)a & 255))
            atomic_fetch_add(&wrong, 1);
    return a;
}

static void churn(void) {
    enum { N = 1000, R = 12 };
    static pthread_t t[N];
    pthread_attr_t at;
    pthread_attr_init(&at);
    pthread_attr_setstacksize(&at, STACK);
    wrong = 0;
    int fail = 0;
    for (int r = 0; r < R; r++) {
        // 多い回と少ない回を行き来する (余ったスタックを返して、また取る)
        int n = r % 2 ? N / 10 : N;
        int made = 0;
        for (; made < n; made++)
            if (pthread_create(&t[made], &at, quick, (void *)(long)(r * N + made))) {
                fail++;
                break;
            }
        for (int i = 0; i < made; i++) {
            void *v;
            if (pthread_join(t[i], &v) || (long)v != r * N + i)
                fail++;
        }
    }
    char b[100];
    snprintf(b, sizeof b, "%d failed, %d wrong", fail, wrong);
    say(!fail && !wrong, "churn", b);
}

// 自分の uid のタスク (スレッドも) の数。loud なら、多いものから名前も
static int mine(int loud) {
    static struct { char name[20]; int n; } at[64];
    int kinds = 0, sum = 0;
    DIR *d = opendir("/proc");
    for (struct dirent *e; d && (e = readdir(d));) {
        char path[300], b[4096];
        if (e->d_name[0] < '0' || e->d_name[0] > '9')
            continue;
        snprintf(path, sizeof path, "/proc/%s/status", e->d_name);
        int f = open(path, O_RDONLY);
        ssize_t n = f < 0 ? 0 : read(f, b, sizeof b - 1);
        if (f >= 0)
            close(f);
        b[n > 0 ? n : 0] = 0;
        char *uid = strstr(b, "\nUid:"), *th = strstr(b, "\nThreads:"), name[20] = "";
        if (!uid || strtoul(uid + 5, 0, 10) != getuid())
            continue;
        // (ゾンビには Threads の行の数が 0 か 1)
        int k = th ? atoi(th + 9) : 0, i = 0;
        k = k > 0 ? k : 1;
        sum += k;
        sscanf(b, "Name: %15[^\n]", name);
        while (i < kinds && strcmp(at[i].name, name))
            i++;
        if (i == kinds && kinds < 64)
            strcpy(at[kinds].name, name), at[kinds++].n = 0;
        if (i < kinds)
            at[i].n += k;
    }
    if (d)
        closedir(d);
    if (loud)
        for (int i = 0; i < kinds; i++)
            if (at[i].n >= 10)
                printf("#! already there: %d of %s\n", at[i].n, at[i].name);
    return sum;
}

static void limit(void) {
    if (!getuid()) {
        printf("ok limit: skipped (root)\n");
        return;
    }
    int base = mine(0), more = 150;
    pid_t c = fork();
    if (!c) {
        setpgid(0, 0);
        struct rlimit r = {base + more, base + more};
        setrlimit(RLIMIT_NPROC, &r);
        int n = 0;
        while (n < 1000) {
            pid_t p = fork();
            if (p < 0)
                break;
            if (!p) {
                pause();
                _exit(0);
            }
            n++;
        }
        int e = errno, now = mine(0);
        signal(SIGTERM, SIG_IGN);
        kill(0, SIGTERM);
        while (wait(0) > 0)
            ;
        printf("# limit: %d of mine, %d forks (%d of mine), then %s\n", base, n, now, strerror(e));
        fflush(stdout);
        // (ほかの自分のプロセスが、そのあいだにふえたりへったりする)
        _exit(n > more / 2 && n < more * 3 / 2 && e == EAGAIN ? 0 : 1);
    }
    int st;
    waitpid(c, &st, 0);
    if (st || base > 100)
        mine(1);
    say(st == 0, "limit", "");
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    int nt = argc > 1 ? atoi(argv[1]) : 3000, np = argc > 2 ? atoi(argv[2]) : 1000;
    threads(nt, "threads");
    threads(nt, "again");
    procs(np);
    churn();
    limit();
    return bad;
}
