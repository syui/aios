// 順に触る無名のメモリは、先のページもまとめて置く (vm.rs の anon_ahead)。fork した子がいなくなったあとに順に書くと、先のページも
// まとめて書けるようにもどす (reuse_ahead)。中身、ほかの人のページ、持っている数がおかしくならないか:
//   touchahead      Linux でも同じく 0 failed (フォルトの数だけは、aios のときに見る)
#define _GNU_SOURCE
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

#define PG 4096ul
static int bad, aios;
#define CHECK(c, ...) do { if (!(c)) bad++, printf("  FAIL " __VA_ARGS__), putchar('\n'); } while (0)

static long faults(void) {
    struct rusage r;
    getrusage(RUSAGE_SELF, &r);
    return r.ru_minflt;
}

static char *area(size_t n) {
    char *p = mmap(0, n * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) perror("mmap"), exit(1);
    madvise(p, n * PG, MADV_NOHUGEPAGE);
    return p;
}

// ある (置いてある) ページの数
static size_t here(char *p, size_t n) {
    unsigned char *v = malloc(n);
    size_t k = 0;
    if (mincore(p, n * PG, v)) perror("mincore"), exit(1);
    for (size_t i = 0; i < n; i++) k += v[i] & 1;
    free(v);
    return k;
}

static int zero(const char *p, size_t from, size_t to) {
    for (size_t i = from; i < to; i += 8)
        if (*(const long *)(p + i)) return 0;
    return 1;
}

static char *shared;
static size_t NT = 4096;
static pthread_barrier_t bar;
static void *toucher(void *a) {
    long k = (long)a;
    pthread_barrier_wait(&bar);
    for (size_t i = 0; i < NT; i++) ((long *)(shared + i * PG))[k] += i * 7 + k + 1;
    return 0;
}

int main(void) {
    setlinebuf(stdout);
    aios = access("/proc/bkl", F_OK) == 0;
    size_t n = 2048;
    // 前に使ったページの中身が見えないように、まずよごして返す
    for (int k = 0; k < 2; k++) {
        char *p = area(n);
        long f = faults();
        for (size_t i = 0; i < n; i++) {
            CHECK(!k || zero(p, i * PG, i * PG + PG), "page %zu is not zero", i);
            memset(p + i * PG, 0xa5, PG);
        }
        f = faults() - f;
        printf("touching %zu pages in order: %ld faults\n", n, f);
        if (aios) CHECK(f < (long)n / 4, "too many faults");
        CHECK(here(p, n) == n, "%zu of %zu pages are there", here(p, n), n);
        munmap(p, n * PG);
    }
    // 順でないもの、短いもの: 触っただけ
    char *p = area(n);
    for (size_t i = 0; i < n; i += 2) p[i * PG] = 1;
    CHECK(here(p, n) == n / 2, "every other page: %zu of %zu", here(p, n), n / 2);
    madvise(p, n * PG, MADV_DONTNEED);
    for (size_t i = 400; i-- > 100;) p[i * PG] = 1;
    CHECK(here(p, n) == 300, "from the end to the start: %zu of 300", here(p, n));
    madvise(p, n * PG, MADV_DONTNEED);
    for (size_t i = 0; i < 16; i++) p[i * PG] = 1;
    CHECK(here(p, n) == 16, "16 pages: %zu", here(p, n));
    // 長くつづいたものも、多くて 15 ページ先まで
    madvise(p, n * PG, MADV_DONTNEED);
    for (size_t i = 3; i < 1004; i++) p[i * PG] = 1;
    CHECK(here(p, n) >= 1001 && here(p, n) <= 1016, "1001 pages: %zu", here(p, n));
    CHECK(here(p, 3) == 0, "a page before the first one");
    CHECK(zero(p, 1004 * PG, n * PG), "the pages after it are not zero");
    // 領域の終わりと、読めないところは、こえない
    madvise(p, n * PG, MADV_DONTNEED);
    mprotect(p + 40 * PG, PG, PROT_NONE), mprotect(p + 41 * PG, 9 * PG, PROT_READ);
    for (size_t i = 0; i < 40; i++) p[i * PG] = 1;
    CHECK(here(p + 40 * PG, n - 40) == 0, "%zu pages past the end of the area", here(p + 40 * PG, n - 40));
    pid_t c = fork();
    if (!c) {
        p[42 * PG] = 1;
        _exit(0);
    }
    int st;
    waitpid(c, &st, 0);
    CHECK(WIFSIGNALED(st), "wrote where only reading is allowed");
    munmap(p, n * PG);
    // 同じところを、4 つのスレッドでいっしょに
    for (int round = 0; round < 6; round++) {
        shared = area(NT);
        pthread_t t[4];
        pthread_barrier_init(&bar, 0, 4);
        for (long k = 0; k < 4; k++) pthread_create(&t[k], 0, toucher, (void *)k);
        for (int k = 0; k < 4; k++) pthread_join(t[k], 0);
        size_t lost = 0;
        for (size_t i = 0; i < NT; i++)
            for (long k = 0; k < 4; k++) lost += ((long *)(shared + i * PG))[k] != (long)(i * 7 + k + 1);
        CHECK(!lost, "%zu words written by threads are lost", lost);
        CHECK(zero(shared, 32, PG), "something else was written");
        munmap(shared, NT * PG);
    }
    // fork: 子がいるあいだは、子の見るものは変わらない。子が半分だけ手放しても
    p = area(n);
    for (int half = 0; half < 2; half++) {
        for (size_t i = 0; i < n; i++) memset(p + i * PG, i % 251 + 1, PG);
        int go[2], ok[2];
        char x;
        if (pipe(go) || pipe(ok)) return perror("pipe"), 1;
        if (!(c = fork())) {
            close(go[1]);
            if (half)
                for (size_t i = 0; i < n; i++) if (i / 5 % 2) p[i * PG] = 0;  // ここは子が写して、親ひとりのものに
            if (write(ok[1], "x", 1) != 1 || read(go[0], &x, 1) < 0) _exit(2);
            int b = 0;
            for (size_t i = 0; i < n; i++)
                for (size_t j = 1; j < PG; j += 511) b |= p[i * PG + j] != (char)(i % 251 + 1);
            _exit(b);
        }
        close(go[0]), close(ok[1]);
        if (read(ok[0], &x, 1) != 1) return perror("read"), 1;
        for (size_t i = 0; i < n; i++) memset(p + i * PG, 0xee, PG);
        close(go[1]), waitpid(c, &st, 0), close(ok[0]);
        CHECK(st == 0, "the child saw what its parent wrote (%d, status %#x)", half, st);
    }
    for (size_t i = 0; i < n; i++) memset(p + i * PG, i % 251 + 1, PG);
    if (!(c = fork())) _exit(0);
    waitpid(c, &st, 0);
    long f = faults();
    size_t wrong = 0;
    for (size_t i = 0; i < n; i++) p[i * PG]++, wrong += p[i * PG] != (char)(i % 251 + 2) || p[i * PG + 1] != (char)(i % 251 + 1);
    f = faults() - f;
    printf("writing %zu pages after a fork: %ld faults\n", n, f);
    if (aios) CHECK(f < (long)n / 4, "too many faults after the child is gone");
    CHECK(!wrong, "%zu pages are wrong after the fork", wrong);
    // 孫までいるとき: いちばん外が終わっても、のこりの人のものは変わらない
    if (!(c = fork())) {
        pid_t g = fork();
        if (!g) {
            usleep(100000);
            for (size_t i = 0; i < n; i++) if (p[i * PG] != (char)(i % 251 + 2)) _exit(3);
            _exit(0);
        }
        for (size_t i = 0; i < n; i++) p[i * PG] = 9;
        waitpid(g, &st, 0);
        _exit(st != 0);
    }
    for (size_t i = 0; i < n; i++) p[i * PG + 5] = 7;
    waitpid(c, &st, 0);
    CHECK(st == 0, "the grandchild saw something else (%#x)", st);
    printf("touchahead: %d failed\n", bad);
    return bad != 0;
}
