// スレッドとプロセスをたくさん作る (前はぜんぶで 512 までだった: proc.rs の NPROC)。カーネルのスタックと表は使う分だけ取るので、
//   threads N   N このスレッドをいちどに (みな動きだして、番号 (tid) がみなちがい、自分のスタックの値がこわれていない)
//   again       終わったあとに、もう 1 度 (返したスタックの番地をまた使う: 古い TLB が残っていれば、ここでこわれる)
//   procs N     N このプロセスをいちどに fork して、みな wait で回収できる (終わりの番号もあう)
//   churn       たまりと空きを行き来しながら (半分ずつ終わらせて、また作る)
//   limit       RLIMIT_NPROC を 200 にすると、200 にとどく前に EAGAIN (root でなければ)
// 引数: [スレッドの数 [プロセスの数]] (既定 3000 と 1000)
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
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

static void procs(int n) {
    pid_t *p = calloc(n, sizeof *p);
    int fd[2], made = 0, e = 0, wrongst = 0;
    if (pipe(fd))
        exit(2);
    double t0 = now();
    for (; made < n; made++) {
        p[made] = fork();
        if (p[made] < 0) {
            e = errno;
            break;
        }
        if (!p[made]) {
            char c;
            close(fd[1]);
            while (read(fd[0], &c, 1) > 0)
                ;
            _exit(made % 251);
        }
    }
    double t1 = now();
    close(fd[0]), close(fd[1]);
    for (int i = 0; i < made; i++) {
        int st;
        if (waitpid(p[i], &st, 0) != p[i] || !WIFEXITED(st) || WEXITSTATUS(st) != i % 251)
            wrongst++;
    }
    char b[200];
    snprintf(b, sizeof b, "%d of %d (%s), %d wrong status", made, n, e ? strerror(e) : "no error", wrongst);
    say(made == n && !wrongst, "procs", b);
    fprintf(stderr, "# procs: fork %.3f s (%.1f us each), finish %.3f s\n", t1 - t0, (t1 - t0) / made * 1e6, now() - t1);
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

static void limit(void) {
    if (!getuid()) {
        printf("ok limit: skipped (root)\n");
        return;
    }
    pid_t c = fork();
    if (!c) {
        setpgid(0, 0);
        struct rlimit r = {200, 200};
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
        int e = errno;
        signal(SIGTERM, SIG_IGN);
        kill(0, SIGTERM);
        while (wait(0) > 0)
            ;
        printf("# limit: %d forks, then %s\n", n, strerror(e));
        fflush(stdout);
        _exit(n > 0 && n < 200 && e == EAGAIN ? 0 : 1);
    }
    int st;
    waitpid(c, &st, 0);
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
