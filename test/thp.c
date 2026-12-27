// 大きなページ (2 MiB。kernel/src/vm/huge.rs、Linux の THP): 置くところ、分けるところ、まちがった中身が見えないこと。
//   thp            Linux (enabled が always か madvise) でも 0 failed (置くところのちがいは、aios のときだけ見る)
//   thp bench MB   MB の無名のメモリをうめる、飛び飛びに読む、fork する速さ (小さいページと、大きなページ)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef MADV_COLLAPSE
#define MADV_COLLAPSE 25
#endif
#ifndef PR_SET_THP_DISABLE
#define PR_SET_THP_DISABLE 41
#endif
#define PG 4096ul
#define H (2ul << 20)
#define N (H / PG)
typedef uint64_t u64;
static int bad, aios;
#define CHECK(c, ...) do { if (!(c)) bad++, printf("  FAIL " __VA_ARGS__), putchar('\n'); } while (0)

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

// p から始まる領域 (をふくむもの) の smaps の行 (kB)
static long smaps(const void *p, const char *key) {
    FILE *f = fopen("/proc/self/smaps", "r");
    char s[512];
    long v = -1;
    int in = 0;
    while (f && fgets(s, sizeof s, f)) {
        unsigned long a, b;
        if (sscanf(s, "%lx-%lx ", &a, &b) == 2) in = a <= (unsigned long)p && (unsigned long)p < b;
        else if (in && !strncmp(s, key, strlen(key)) && s[strlen(key)] == ':') v = atol(s + strlen(key) + 1);
    }
    if (f) fclose(f);
    return v;
}
#define HUGE_KB(p) smaps(p, "AnonHugePages")

static size_t here(char *p, size_t n) {
    unsigned char *v = malloc(n);
    size_t k = 0;
    if (mincore(p, n * PG, v)) perror("mincore"), exit(1);
    for (size_t i = 0; i < n; i++) k += v[i] & 1;
    free(v);
    return k;
}

// 2 MiB にそろった n こぶん。how は madvise (0 はなし)
static char *area(size_t n, int how) {
    char *m = mmap(0, (n + 1) * H, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (m == MAP_FAILED) perror("mmap"), exit(1);
    char *p = (char *)(((uintptr_t)m + H - 1) & ~(H - 1));
    if (p > m) munmap(m, p - m);
    munmap(p + n * H, m + H - p);
    if (how && madvise(p, n * H, how)) perror("madvise"), bad++;
    return p;
}

static u64 val(u64 i, u64 k) { return (i * 0x9e3779b97f4a7c15ull ^ k) | 1; }
static void fill(char *p, size_t pages, u64 k) {
    for (size_t i = 0; i < pages; i++) *(u64 *)(p + i * PG) = *(u64 *)(p + i * PG + PG - 8) = val(i, k);
}
// 書いた中身のままでないページの数
static size_t wrong(char *p, size_t from, size_t to, u64 k) {
    size_t w = 0;
    for (size_t i = from; i < to; i++) w += *(u64 *)(p + i * PG) != val(i, k) || *(u64 *)(p + i * PG + PG - 8) != val(i, k) || *(u64 *)(p + i * PG + 2048);
    return w;
}

static sigjmp_buf jb;
static void segv(int s) { siglongjmp(jb, s); }
static int faults(volatile char *p, int write) {
    if (sigsetjmp(jb, 1)) return 1;
    if (write) *p = 1; else (void)*p;
    return 0;
}

static void placing(void) {
    puts("where:");
    // 順に触れば、2 つめの窓から
    char *p = area(16, 0);
    fill(p, 16 * N, 1);
    long kb = HUGE_KB(p);
    printf("  in order: %ld of %lu kB\n", kb, 16 * H >> 10);
    if (aios) CHECK(kb >= 12 * 2048, "in order: only %ld kB are huge", kb);
    CHECK(wrong(p, 0, 16 * N, 1) == 0, "in order: %zu pages are wrong", wrong(p, 0, 16 * N, 1));
    munmap(p, 16 * H);
    // 飛び飛びなら、触ったページだけ
    p = area(16, 0);
    for (int i = 0; i < 16; i++) p[i * H] = p[i * H + 100 * PG] = 1;
    if (aios) CHECK(here(p, 16 * N) == 32 && HUGE_KB(p) == 0, "here and there: %zu pages, %ld kB huge", here(p, 16 * N), HUGE_KB(p));
    munmap(p, 16 * H);
    // 知らせがあれば、はじめて触ったとき
    p = area(8, MADV_HUGEPAGE);
    p[3 * H + 77 * PG + 5] = 9;
    if (aios) CHECK(here(p, 8 * N) == N && HUGE_KB(p) == 2048 && here(p + 3 * H, N) == N, "advised: %zu pages, %ld kB huge", here(p, 8 * N), HUGE_KB(p));
    CHECK(p[3 * H + 77 * PG + 5] == 9 && p[3 * H] == 0 && p[4 * H - 1] == 0, "advised: the bytes");
    // 読むだけでも (0)
    CHECK(p[5 * H + 12345] == 0, "advised: read a new one");
    CHECK(smaps(p, "THPeligible") == 1, "THPeligible");
    munmap(p, 8 * H);
    // いらないと言えば、置かない
    p = area(8, MADV_NOHUGEPAGE);
    fill(p, 8 * N, 2);
    CHECK(HUGE_KB(p) == 0 && here(p, 8 * N) == 8 * N, "refused: %ld kB huge", HUGE_KB(p));
    munmap(p, 8 * H);
    if (fork() == 0) {
        prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0);
        char *q = area(8, MADV_HUGEPAGE);
        fill(q, 8 * N, 3);
        _exit(HUGE_KB(q) != 0);
    }
    int st;
    wait(&st);
    CHECK(st == 0, "PR_SET_THP_DISABLE");
    // そろえて置く
    p = mmap(0, 4 * H, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK((uintptr_t)p % H == 0, "mmap of 8 MiB is at %p", p);
    munmap(p, 4 * H);
}

static void splitting(void) {
    puts("splitting:");
    signal(SIGSEGV, segv);
    char *p = area(6, MADV_HUGEPAGE);
    fill(p, 6 * N, 4);
    if (aios) CHECK(HUGE_KB(p) == 6 * 2048, "%ld kB huge at first", HUGE_KB(p));
    // まん中の 1 ページを捨てる: 0 にもどり、となりはそのまま
    madvise(p + 10 * PG, PG, MADV_DONTNEED);
    CHECK(*(u64 *)(p + 10 * PG) == 0 && wrong(p, 0, 10, 4) == 0 && wrong(p, 11, 6 * N, 4) == 0, "after MADV_DONTNEED");
    *(u64 *)(p + 10 * PG) = *(u64 *)(p + 11 * PG - 8) = val(10, 4);
    // 1 ページだけ読むだけに、触れなく
    char *q = p + H;
    mprotect(q + 20 * PG, PG, PROT_READ);
    mprotect(q + 30 * PG, PG, PROT_NONE);
    CHECK(faults(q + 20 * PG, 1) && !faults(q + 20 * PG, 0) && faults(q + 30 * PG, 0) && !faults(q + 21 * PG, 0) && !faults(q + 31 * PG, 0), "after mprotect");
    mprotect(q, H, PROT_READ | PROT_WRITE);
    CHECK(wrong(p, 0, 6 * N, 4) == 0, "after mprotect back");
    // 窓をまたいで外す
    q = p + 2 * H;
    munmap(q + H - 5 * PG, 10 * PG);
    CHECK(faults(q + H - 5 * PG, 0) && faults(q + H + 4 * PG, 0) && wrong(p, 0, 3 * N - 5, 4) == 0 && wrong(p, 3 * N + 5, 6 * N, 4) == 0, "after munmap across two");
    if (aios) CHECK(HUGE_KB(p + 4 * H) == 2 * 2048, "the last two: %ld kB huge", HUGE_KB(p + 4 * H));
    munmap(p, 6 * H);
    // 動かす: 2 MiB の中の位置が同じなら、大きいまま。ずらせば、小さくなっても中身は同じ
    for (int off = 0; off < 2; off++) {
        p = area(4, MADV_HUGEPAGE);
        fill(p, 4 * N, 5);
        char *to = area(6, 0);
        q = mremap(p, 4 * H, 4 * H, MREMAP_MAYMOVE | MREMAP_FIXED, to + off * 3 * PG);
        CHECK(q == to + off * 3 * PG && wrong(q, 0, 4 * N, 5) == 0, "after mremap (%d pages off)", off * 3);
        if (aios && !off) CHECK(HUGE_KB(q) == 4 * 2048, "after mremap: %ld kB huge", HUGE_KB(q));
        CHECK(faults(p, 0), "the old place after mremap");
        munmap(to, 6 * H);
    }
    // 小さくしてから、のばす
    p = area(2, MADV_HUGEPAGE);
    fill(p, 2 * N, 6);
    q = mremap(p, 2 * H, H + 3 * PG, 0);
    CHECK(q == p && wrong(p, 0, N + 3, 6) == 0 && faults(p + H + 3 * PG, 0), "after shrinking");
    munmap(p, 2 * H);
    // カーネルが読み書きするとき (write、read)、窓をまたいで
    p = area(2, MADV_HUGEPAGE);
    fill(p, 2 * N, 7);
    char name[] = "/tmp/thp.XXXXXX";
    int fd = mkstemp(name);
    unlink(name);
    CHECK(pwrite(fd, p + H - 7 * PG, 14 * PG, 0) == 14 * (long)PG, "write");
    char *b = area(1, MADV_HUGEPAGE);
    CHECK(pread(fd, b + 100, 14 * PG, 0) == 14 * (long)PG && !memcmp(b + 100, p + H - 7 * PG, 14 * PG) && !b[99] && !b[100 + 14 * PG], "read into a new one");
    close(fd);
    munmap(p, 2 * H);
    munmap(b, H);
    signal(SIGSEGV, SIG_DFL);
}

static void forking(void) {
    puts("fork:");
    char *p = area(8, MADV_HUGEPAGE);
    fill(p, 8 * N, 8);
    int up[2], down[2], st;
    if (pipe(up) || pipe(down)) exit(1);
    char c = 0;
    if (fork() == 0) {
        // 親が書いたあとも、もとのまま。書いても、親には見えない
        if (read(down[0], &c, 1) != 1) _exit(9);
        int w = wrong(p, 0, 8 * N, 8) != 0;
        for (size_t i = 0; i < 8 * N; i += 3) *(u64 *)(p + i * PG) = 77;
        w |= (wrong(p, 1, 2, 8) != 0) << 1;
        if (write(up[1], &c, 1) != 1) _exit(9);
        _exit(w);
    }
    for (size_t i = 1; i < 8 * N; i += 2) *(u64 *)(p + i * PG) = *(u64 *)(p + i * PG + PG - 8) = val(i, 9);
    if (write(down[1], &c, 1) != 1 || read(up[0], &c, 1) != 1) bad++;
    size_t w = 0;
    for (size_t i = 0; i < 8 * N; i++) w += *(u64 *)(p + i * PG) != val(i, i % 2 ? 9 : 8);
    wait(&st);
    CHECK(st == 0 && w == 0, "the child says %#x, %zu pages of the parent are wrong", st, w);
    fill(p, 8 * N, 10);
    CHECK(wrong(p, 0, 8 * N, 10) == 0, "after the child is gone");
    munmap(p, 8 * H);
}

// fork しても大きいまま。書いた窓だけが小さくなり、子がいなくなれば、書いた窓はまるごと自分のもの
static void sharing(void) {
    puts("sharing:");
    char *p = area(4, MADV_HUGEPAGE);
    fill(p, 4 * N, 11);
    int up[2], down[2], st;
    if (pipe(up) || pipe(down)) exit(1);
    char c = 0;
    long whole = HUGE_KB(p);
    if (fork() == 0) {
        int w = HUGE_KB(p) != whole;
        w |= (wrong(p, 0, 4 * N, 11) != 0) << 1;
        // みな、親と分けている
        w |= (smaps(p, "Private_Dirty") != 0 || smaps(p, "Pss") != 4 * 1024) << 2;
        *(u64 *)(p + H + 9 * PG) = 5;
        w |= (whole && HUGE_KB(p) != whole - 2048) << 2;
        w |= (wrong(p, 0, N + 9, 11) != 0 || wrong(p, N + 10, 4 * N, 11) != 0) << 3;
        if (write(up[1], &c, 1) != 1 || read(down[0], &c, 1) != 1) w |= 64;
        // 親が、窓 1 と 2 に書いたあと
        w |= (wrong(p, 0, N + 9, 11) != 0 || wrong(p, N + 10, 4 * N, 11) != 0 || *(u64 *)(p + H + 9 * PG) != 5) << 4;
        // カーネルが写す先も (窓 0 と 3 はまだ大きいまま)。/proc/self/mem は、許しがなくても書く道
        int z = open("/dev/zero", O_RDONLY), mem = open("/proc/self/mem", O_RDWR);
        u64 six = 6;
        if (z < 0 || read(z, p + 7 * PG, PG) != PG) w |= 128;
        if (mem < 0 || pwrite(mem, &six, 8, (off_t)(p + 3 * H + 6 * PG)) != 8) w |= 128;
        w |= (*(u64 *)(p + 7 * PG) != 0 || wrong(p, 0, 7, 11) != 0 || wrong(p, 8, N, 11) != 0) << 5;
        w |= (*(u64 *)(p + 3 * H + 6 * PG) != 6 || wrong(p, 3 * N, 3 * N + 6, 11) != 0 || wrong(p, 3 * N + 7, 4 * N, 11) != 0) << 5;
        // 半分だけ外して、まん中を捨てる
        munmap(p + 3 * H, H / 2);
        madvise(p + 5 * PG, PG, MADV_DONTNEED);
        w |= (*(u64 *)(p + 5 * PG) != 0 || wrong(p, 3 * N + N / 2, 4 * N, 11) != 0) << 5;
        _exit(w);
    }
    if (read(up[0], &c, 1) != 1) bad++;
    CHECK(HUGE_KB(p) == whole, "the parent has %ld of %ld kB huge after the child wrote", HUGE_KB(p), whole);
    *(u64 *)(p + 2 * H + 3 * PG) = val(2 * N + 3, 11);
    *(u64 *)(p + H + 9 * PG) = val(N + 9, 11);
    if (whole) CHECK(HUGE_KB(p) == whole - 2 * 2048, "the parent has %ld of %ld kB huge after it wrote", HUGE_KB(p), whole);
    CHECK(wrong(p, 0, 4 * N, 11) == 0, "the parent's pages with the child");
    if (write(down[1], &c, 1) != 1) bad++;
    wait(&st);
    CHECK(st == 0, "the child says %#x", st);
    CHECK(wrong(p, 0, 4 * N, 11) == 0, "the parent's pages without the child");
    // のこりの 2 つは、大きいまま書ける
    fill(p, N, 12);
    fill(p + 3 * H, N, 13);
    if (whole) CHECK(HUGE_KB(p) >= whole - 2 * 2048 && HUGE_KB(p + 3 * H) >= 2 * 2048, "the parent has %ld of %ld kB huge without the child", HUGE_KB(p), whole);
    CHECK(wrong(p, 0, N, 12) == 0 && wrong(p, N, 3 * N, 11) == 0 && wrong(p + 3 * H, 0, N, 13) == 0, "after writing without the child");
    munmap(p, 4 * H);
    close(up[0]), close(up[1]), close(down[0]), close(down[1]);
    // 孫まで。みなが、ばらばらの順に、書いて終わる
    p = area(6, MADV_HUGEPAGE);
    fill(p, 6 * N, 14);
    for (int i = 0; i < 6; i++)
        if (fork() == 0) {
            int w = 0;
            if (i % 2 == 0 && fork() == 0) {
                for (int k = 0; k < 6; k += 2) fill(p + k * H, N, 30 + i);
                usleep(i * 3000);
                for (int k = 0; k < 6; k++) w += wrong(p + k * H, 0, N, k % 2 ? 14 : 30 + i) != 0 && k % 2 == 0;
                _exit(w != 0);
            }
            usleep(((i * 5) % 6) * 2000);
            fill(p + i * H, N, 40 + i);
            w += wrong(p + i * H, 0, N, 40 + i) != 0;
            int s2 = 0;
            if (i % 2 == 0) wait(&s2);
            _exit(w != 0 || s2 != 0);
        }
    int w = 0;
    for (int i = 0; i < 6; i++) wait(&st), w += st != 0;
    CHECK(w == 0 && wrong(p, 0, 6 * N, 14) == 0, "%d of the children are wrong, %zu pages", w, wrong(p, 0, 6 * N, 14));
    fill(p, 6 * N, 15);
    CHECK(wrong(p, 0, 6 * N, 15) == 0, "after the children");
    munmap(p, 6 * H);
}

// いくつものスレッドが、同じ窓をはじめて触り、書きつづけるあいだに、ひとりが分けたり、fork したり、許しを変えたりする
#define T 4
static char *race;
static volatile int stop;
static size_t RN = 4;
static long lost[T];
static void *writer(void *a) {
    long k = (long)a;
    u64 *n = calloc(RN * N, 8);
    for (u64 r = 1; !stop; r++)
        for (size_t i = k; i < RN * N; i += 3) {
            // それぞれのスレッドの 8 バイト。前に書いた数がのこっているか
            u64 *w = (u64 *)(race + i * PG) + 8 + k;
            if (*w != n[i]) lost[k]++, n[i] = *w;
            *w = ++n[i];
        }
    free(n);
    return 0;
}

static void racing(double secs) {
    puts("threads:");
    race = area(RN, MADV_HUGEPAGE);
    pthread_t t[T];
    for (long k = 0; k < T; k++) pthread_create(&t[k], 0, writer, (void *)k);
    double end = now() + secs;
    int forks = 0, st, w = 0, joined = 0;
    unsigned s = 1;
    for (int i = 0; now() < end; i++) {
        size_t at = rand_r(&s) % (RN * N - 40);
        switch (i % 5) {
        case 0:
            if (fork() == 0) {
                // 写したときのまま (親が書いても変わらない)
                u64 a = 0, b = 0;
                for (size_t j = 0; j < RN * N; j += 5) a += *(u64 *)(race + j * PG + 64);
                usleep(1000);
                for (size_t j = 0; j < RN * N; j += 5) b += *(u64 *)(race + j * PG + 64);
                _exit(a != b);
            }
            forks++;
            break;
        case 1:
            // 許しを変えて、もどす (触っている人は、止まらない)
            mprotect(race + at * PG, 40 * PG, PROT_READ | PROT_WRITE | PROT_EXEC);
            mprotect(race + at * PG, 40 * PG, PROT_READ | PROT_WRITE);
            madvise(race + at * PG, 40 * PG, i & 4 ? MADV_NOHUGEPAGE : MADV_HUGEPAGE);
            break;
        case 2: {
            // となりで、大きなページを置いて、半分ずつ外す
            char *x = area(1, MADV_HUGEPAGE);
            memset(x, i, H);
            munmap(x + H / 2, H / 2);
            w += x[0] != (char)i || x[H / 2 - 1] != (char)i;
            munmap(x, H / 2);
            break;
        }
        case 3:
            while (forks > 2) wait(&st), w += st != 0, forks--;
            break;
        case 4:
            madvise(race, RN * H, MADV_HUGEPAGE);
            if (!madvise(race, RN * H, MADV_COLLAPSE)) joined++;
        }
    }
    stop = 1;
    for (int k = 0; k < T; k++) pthread_join(t[k], 0);
    while (forks-- > 0) wait(&st), w += st != 0;
    long l = 0;
    for (int k = 0; k < T; k++) l += lost[k];
    CHECK(!w && !l, "%d wrong, %ld writes lost", w, l);
    printf("  collapsed %d times\n", joined);
    munmap(race, RN * H);
}

// MADV_COLLAPSE: いますぐまとめる
static void asking(void) {
    puts("MADV_COLLAPSE:");
    int p[2], st;
    char c;
    char *a = area(3, MADV_NOHUGEPAGE);
    CHECK(madvise(a, H, MADV_COLLAPSE) && errno == EINVAL, "MADV_NOHUGEPAGE: errno %d", errno);
    // 1 ページおきに (穴は 0 のまま)。3 つめの窓には触らない
    for (size_t i = 0; i < 2 * N; i += 2) *(u64 *)(a + i * PG) = val(i, 1);
    madvise(a, 3 * H, MADV_HUGEPAGE);
    if (madvise(a, H, MADV_COLLAPSE)) {
        printf("  not here: %s\n", strerror(errno));
        CHECK(!aios, "no MADV_COLLAPSE");
        return munmap(a, 3 * H), (void)0;
    }
    CHECK(HUGE_KB(a) >= 2048, "%ld kB huge", HUGE_KB(a));
    CHECK(!madvise(a + PG, 2 * H - PG, MADV_COLLAPSE), "from the middle of a window: %s", strerror(errno));
    CHECK(HUGE_KB(a) >= 4096, "%ld kB huge", HUGE_KB(a));
    CHECK(!madvise(a, 2 * H, MADV_COLLAPSE), "again: %s", strerror(errno));
    CHECK(!madvise(a + PG, H, MADV_COLLAPSE), "no whole window: %s", strerror(errno));
    CHECK(madvise(a, 3 * H, MADV_COLLAPSE) && errno == EINVAL, "an untouched window: errno %d", errno);
    size_t w = 0;
    for (size_t i = 0; i < 2 * N; i++) w += *(u64 *)(a + i * PG) != (i % 2 ? 0 : val(i, 1));
    CHECK(!w, "%zu pages wrong", w);

    // fork した子と分けている小さいページ: 自分のほうだけ
    char *b = area(1, MADV_NOHUGEPAGE);
    fill(b, N, 2);
    if (pipe(p)) exit(1);
    int k = fork();
    if (!k) {
        close(p[1]);
        if (read(p[0], &c, 1) < 0) _exit(9);
        _exit(wrong(b, 0, N, 2) != 0);
    }
    madvise(b, H, MADV_HUGEPAGE);
    CHECK(!madvise(b, H, MADV_COLLAPSE), "shared with a child: %s", strerror(errno));
    CHECK(HUGE_KB(b) == 2048, "shared with a child: %ld kB huge", HUGE_KB(b));
    w = wrong(b, 0, N, 2);
    fill(b, N, 3);
    CHECK(!w && !wrong(b, 0, N, 3), "wrong after the fork");
    close(p[1]), close(p[0]);
    waitpid(k, &st, 0);
    CHECK(!st, "the child saw something else (%x)", st);

    // スワップへ出したもの (スワップがなければ、そのまま)
    madvise(b, H, MADV_NOHUGEPAGE), madvise(b, H, MADV_PAGEOUT), madvise(b, H, MADV_HUGEPAGE);
    CHECK(!madvise(b, H, MADV_COLLAPSE) && HUGE_KB(b) == 2048, "after MADV_PAGEOUT: %s, %ld kB huge", strerror(errno), HUGE_KB(b));
    CHECK(!wrong(b, 0, N, 3), "wrong after MADV_PAGEOUT");

    // ほかの人も持っているページ (パイプの中。aios の vmsplice は写すので、まとめられる)
    madvise(b, H, MADV_NOHUGEPAGE), munmap(b, H);
    b = area(1, MADV_NOHUGEPAGE);
    fill(b, N, 4);
    struct iovec v = {b + 7 * PG, PG};
    char got[PG];
    if (pipe(p) || vmsplice(p[1], &v, 1, 0) != PG) perror("vmsplice"), bad++;
    madvise(b, H, MADV_HUGEPAGE);
    CHECK(madvise(b, H, MADV_COLLAPSE) ? errno == EAGAIN : aios, "a page in a pipe: errno %d", errno);
    CHECK(read(p[0], got, PG) == PG && !memcmp(got, b + 7 * PG, PG), "the page in the pipe changed");
    close(p[0]), close(p[1]);
    CHECK(!madvise(b, H, MADV_COLLAPSE), "after the pipe: %s", strerror(errno));
    CHECK(!wrong(b, 0, N, 4), "wrong after the pipe");
    munmap(a + 3 * H - PG, PG);
    CHECK(madvise(a + 2 * H, H, MADV_COLLAPSE) && errno == ENOMEM, "a hole in the areas: errno %d", errno);
    munmap(a, 3 * H), munmap(b, H);
}

// あとからまとめる (khugepaged: kernel/src/vm/collapse.rs)。そのあいだも、スレッドが書きつづける
static int whole(char *p, size_t n, double secs) {
    double end = now() + secs;
    while (HUGE_KB(p) != (long)(n * 2048) && now() < end) usleep(50000);
    return HUGE_KB(p) == (long)(n * 2048);
}

static void later(void) {
    puts("later:");
    double limit = aios ? 30 : 0;
    // 小さいページでうめてから (うしろから)、大きくしてよいと言う
    char *p = area(4, MADV_NOHUGEPAGE);
    for (size_t i = 4 * N; i-- > 0;) *(u64 *)(p + i * PG) = *(u64 *)(p + i * PG + PG - 8) = val(i, 20);
    CHECK(HUGE_KB(p) == 0, "small at first: %ld kB huge", HUGE_KB(p));
    race = p, RN = 4, stop = 0;
    memset(lost, 0, sizeof lost);
    pthread_t t[2];
    for (long k = 0; k < 2; k++) pthread_create(&t[k], 0, writer, (void *)k);
    double t0 = now();
    madvise(p, 4 * H, MADV_HUGEPAGE);
    // (書きつづけるところは、写すたびに変わるので、まとまらないかもしれない)
    usleep(2500000);
    stop = 1;
    for (int k = 0; k < 2; k++) pthread_join(t[k], 0);
    CHECK(lost[0] + lost[1] == 0, "%ld writes lost while collapsing", lost[0] + lost[1]);
    int ok = whole(p, 4, limit);
    if (aios) printf("  collapsed in %s\n", now() - t0 < limit ? "time" : "too long");
    CHECK(ok || !aios, "not collapsed: %ld of %ld kB", HUGE_KB(p), 4 * 2048l);
    size_t w = 0;
    for (size_t i = 0; i < 4 * N; i++) w += *(u64 *)(p + i * PG) != val(i, 20) || *(u64 *)(p + i * PG + PG - 8) != val(i, 20);
    CHECK(w == 0, "after collapsing: %zu pages are wrong", w);
    munmap(p, 4 * H);
    // fork で小さくなったものは、子がいなくなれば、もとの場所のまま大きくもどる
    p = area(4, MADV_HUGEPAGE);
    fill(p, 4 * N, 21);
    int st;
    if (fork() == 0) _exit(wrong(p, 0, 4 * N, 21) != 0);
    wait(&st);
    CHECK(st == 0, "the child of a huge area");
    *(u64 *)(p + 5 * PG) = 1;
    // (言わなくても、10 秒のうちに見に来る。テストは待たない)
    madvise(p, 4 * H, MADV_HUGEPAGE);
    ok = whole(p, 4, limit);
    CHECK(ok || !aios, "not collapsed after fork: %ld kB", HUGE_KB(p));
    CHECK(*(u64 *)(p + 5 * PG) == 1 && wrong(p, 6, 4 * N, 21) == 0, "after fork and collapsing");
    munmap(p, 4 * H);
    // 穴のあるものは、まとめない (メモリをふやさない)
    p = area(2, MADV_NOHUGEPAGE);
    fill(p, 2 * N, 22);
    madvise(p + 9 * PG, PG, MADV_DONTNEED);
    madvise(p, 2 * H, MADV_HUGEPAGE);
    whole(p, 1, aios ? 5 : 0);
    if (aios) CHECK(HUGE_KB(p) == 2048 && here(p, 2 * N) == 2 * N - 1, "with a hole: %ld kB huge, %zu pages", HUGE_KB(p), here(p, 2 * N));
    munmap(p, 2 * H);
}

static void bench(size_t mb) {
    size_t n = mb / 2;
    volatile u64 sum = 0;
    for (int huge = 0; huge < 2; huge++) {
        char *p = area(n, huge ? MADV_HUGEPAGE : MADV_NOHUGEPAGE);
        double t0 = now();
        memset(p, 1, n * H);
        double t1 = now();
        u64 x = 88172645463325252ull;
        size_t k = 4000000;
        for (size_t i = 0; i < k; i++) {
            x ^= x << 13, x ^= x >> 7, x ^= x << 17;
            // 前に読んだものを待ってから (読みを重ねない)
            sum += *(u64 *)(p + (x + (sum & 1)) % (n * H) / 8 * 8);
        }
        double t2 = now();
        double f = 1e9, w = 1e9, u;
        for (int i = 0; i < 5; i++) {
            double a = now();
            if (fork() == 0) _exit(0);
            wait(0);
            double b = now();
            for (size_t j = 0; j < n * N; j++) p[j * PG] = 2;
            double c = now();
            f = b - a < f ? b - a : f, w = c - b < w ? c - b : w;
        }
        printf("  %-5s fill %.0f MB/s, random reads %.1f ns, fork + wait %.2f ms, then writing every page %.2f ms (%ld MB huge)\n", huge ? "huge" : "small", mb / (t1 - t0), (t2 - t1) / k * 1e9,
               f * 1e3, w * 1e3, HUGE_KB(p) >> 10);
        u = now();
        munmap(p, n * H);
        printf("        munmap %.2f ms\n", (now() - u) * 1e3);
    }
}

int main(int argc, char **argv) {
    setlinebuf(stdout);
    aios = access("/proc/bkl", F_OK) == 0;
    if (argc > 1 && !strcmp(argv[1], "bench")) return bench(argc > 2 ? atoi(argv[2]) : 256), 0;
    char s[64] = "";
    int fd = open("/sys/kernel/mm/transparent_hugepage/enabled", O_RDONLY);
    if (fd < 0 || read(fd, s, 63) <= 0) return puts("no transparent huge pages here"), 0;
    printf("enabled: %s", s);
    placing();
    splitting();
    forking();
    sharing();
    asking();
    racing(argc > 1 ? atof(argv[1]) : 3);
    later();
    printf("%d failed\n", bad);
    return bad != 0;
}
