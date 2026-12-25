// PAGEMAP_SCAN (/proc/PID/pagemap の ioctl): 見たい様子のページを、続きごとにまとめて返す (criu、見張りのページを数えるもの)。
// PR_GET_AUXV も。Linux 7.4 と同じ答え
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

struct scan {
    uint64_t size, flags, start, end, walk_end, vec, vec_len, max_pages, inverted, mask, anyof, ret;
};
struct region {
    uint64_t start, end, cat;
};
#define SCAN _IOWR('f', 16, struct scan)
#define FILE_PAGE 4
#define PRESENT 8
#define SWAPPED 16
#define PFNZERO 32
#define GUARD 256
#define PG 4096

static int bad, pm;
static char *m;
static struct region v[600];
static struct scan a;

static void ok(int c, const char *what) {
    if (!c) {
        printf("FAILED: %s (errno %d %s)\n", what, errno, strerror(errno));
        bad++;
    }
}

// [from, to) (m からのページの番号) を見て、"[0 2)8 [3 4)8 end 16" の形に
static const char *scan(int from, int to, uint64_t vec_len, uint64_t max_pages, uint64_t inverted, uint64_t mask, uint64_t anyof, uint64_t ret) {
    static char b[4000];
    memset(v, 0, sizeof v);
    a = (struct scan){sizeof a, 0, (uintptr_t)m + (long)from * PG, (uintptr_t)m + (long)to * PG, 1, vec_len ? (uintptr_t)v : 0, vec_len, max_pages, inverted, mask, anyof, ret};
    int n = ioctl(pm, SCAN, &a), l = 0;
    if (n < 0)
        return strerrorname_np(errno);
    b[0] = 0;
    for (int i = 0; i < n && l < 3900; i++)
        l += sprintf(b + l, "[%ld %ld)%lx ", (long)(v[i].start - (uintptr_t)m) / PG, (long)(v[i].end - (uintptr_t)m) / PG, (long)v[i].cat);
    sprintf(b + l, "end %ld", (long)(a.walk_end - (uintptr_t)m) / PG);
    return b;
}

static void is(const char *got, const char *want, const char *what) {
    if (strcmp(got, want)) {
        printf("FAILED: %s: \"%s\", not \"%s\"\n", what, got, want);
        bad++;
    }
}

static void pages(void) {
    // 0 1 .. 3 4 5 .. 8 (ほかはさわっていない)、12 と 13 は見張り
    m = mmap(0, 32 * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    madvise(m, 32 * PG, MADV_NOHUGEPAGE);
    int t[] = {0, 1, 3, 4, 5, 8};
    for (int i = 0; i < 6; i++)
        m[t[i] * PG] = 1;
    madvise(m + 12 * PG, 2 * PG, 102 /* MADV_GUARD_INSTALL */);
    is(scan(0, 16, 100, 0, 0, PRESENT, 0, PRESENT), "[0 2)8 [3 6)8 [8 9)8 end 16", "the present pages");
    is(scan(1, 5, 100, 0, 0, PRESENT, 0, PRESENT), "[1 2)8 [3 5)8 end 5", "a part of them");
    is(scan(0, 16, 100, 0, 0, PRESENT, 0, 0), "[0 2)0 [3 6)0 [8 9)0 end 16", "return_mask 0");
    is(scan(0, 16, 100, 0, 0, GUARD, 0, GUARD | PRESENT), "[12 14)100 end 16", "the guards");
    is(scan(0, 16, 100, 0, 0, 0, PRESENT | GUARD, GUARD | PRESENT), "[0 2)8 [3 6)8 [8 9)8 [12 14)100 end 16", "either of the two");
    is(scan(0, 16, 100, 0, PRESENT, PRESENT, 0, GUARD | PRESENT | SWAPPED), "[2 3)0 [6 8)0 [9 12)0 [12 14)110 [14 16)0 end 16", "not present");
    is(scan(0, 16, 100, 0, PRESENT | GUARD, PRESENT | GUARD, 0, GUARD | PRESENT), "[2 3)0 [6 8)0 [9 12)0 [14 16)0 end 16", "neither of the two");
    is(scan(0, 6, 100, 0, 0, 0, 0, PRESENT), "[0 2)8 [2 3)0 [3 6)8 end 6", "all pages");
    is(scan(0, 16, 100, 0, 0, PRESENT | GUARD, 0, PRESENT), "end 16", "both at once");
    is(scan(0, 16, 100, 0, 0, FILE_PAGE, 0, FILE_PAGE), "end 16", "no page of a file");
    is(scan(0, 16, 100, 0, 0, 1 /* WPALLOWED */, 0, 1), "end 16", "no write-protection here");
    is(scan(0, 16, 100, 0, 1, 1, PRESENT, PRESENT), "[0 2)8 [3 6)8 [8 9)8 end 16", "and its inverse");
    // 入れ物がいっぱい、ページの数の限り: walk_end は、つづきを見はじめるところ
    is(scan(0, 16, 2, 0, 0, PRESENT, 0, PRESENT), "[0 2)8 [3 6)8 end 8", "room for two");
    is(scan(0, 16, 3, 0, 0, PRESENT, 0, PRESENT), "[0 2)8 [3 6)8 [8 9)8 end 16", "room for just enough");
    is(scan(0, 16, 100, 4, 0, PRESENT, 0, PRESENT), "[0 2)8 [3 5)8 end 5", "four pages");
    is(scan(0, 16, 100, 5, 0, PRESENT, 0, PRESENT), "[0 2)8 [3 6)8 end 8", "five pages");
    is(scan(0, 16, 100, 6, 0, PRESENT, 0, PRESENT), "[0 2)8 [3 6)8 [8 9)8 end 16", "six pages");
    is(scan(0, 16, 1, 1, 0, PRESENT, 0, PRESENT), "[0 1)8 end 1", "one page");
    is(scan(0, 16, 0, 0, 0, PRESENT, 0, PRESENT), "end 16", "no room at all");
    is(scan(3, 3, 100, 0, 0, PRESENT, 0, PRESENT), "end 3", "nothing to look at");

    // 領域のすき間は出さない (見たい様子が「なし」でも)
    munmap(m + 20 * PG, 4 * PG);
    is(scan(16, 28, 100, 0, PRESENT, PRESENT, 0, PRESENT), "[16 20)0 [24 28)0 end 28", "around a hole");
    // 権限だけちがう領域は、つなぐ
    mprotect(m + 4 * PG, PG, PROT_READ);
    is(scan(0, 16, 100, 0, 0, PRESENT, 0, PRESENT), "[0 2)8 [3 6)8 [8 9)8 end 16", "across areas");
}

static void files(void) {
    int fd = memfd_create("x", 0);
    if (ftruncate(fd, 8 * PG) < 0)
        return;
    m = mmap(0, 8 * PG, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    m[2 * PG] = 1;
    m[3 * PG] = 1;
    is(scan(0, 8, 100, 0, 0, PRESENT, 0, PRESENT | FILE_PAGE), "[2 4)c end 8", "shared memory is a file");
    // 私有の写しは、書けばファイルのものでなくなる
    m = mmap(0, 8 * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    m[2 * PG] = 2;
    is(scan(2, 3, 100, 0, 0, PRESENT, 0, PRESENT | FILE_PAGE), "[2 3)8 end 3", "a private copy is not");
    close(fd);
}

static int raw(struct scan s) {
    a = s;
    return ioctl(pm, SCAN, &a) < 0 ? errno : 0;
}

static void wrong(void) {
    m = mmap(0, 4 * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    m[0] = 1;
    uint64_t s = (uintptr_t)m, e = s + 4 * PG, vec = (uintptr_t)v;
    ok(raw((struct scan){sizeof a, 0, s, e, 0, vec, 9, 0, 0, PRESENT, 0, PRESENT}) == 0, "good arguments");
    ok(raw((struct scan){sizeof a, 0, s, e - 5, 0, vec, 9, 0, 0, PRESENT, 0, PRESENT}) == 0 && a.walk_end == e, "the end is rounded up");
    ok(raw((struct scan){sizeof a - 8, 0, s, e, 0, vec, 9, 0, 0, PRESENT, 0, PRESENT}) == EINVAL, "a wrong size");
    ok(raw((struct scan){sizeof a, 4, s, e, 0, vec, 9, 0, 0, PRESENT, 0, PRESENT}) == EINVAL, "an unknown flag");
    ok(raw((struct scan){sizeof a, 0, s, e, 0, vec, 9, 0, 0, 1 << 10, 0, PRESENT}) == EINVAL, "an unknown category");
    ok(raw((struct scan){sizeof a, 0, s, e, 0, vec, 9, 0, 0, PRESENT, 0, 1ull << 40}) == EINVAL, "to return, too");
    ok(raw((struct scan){sizeof a, 0, s + 8, e, 0, vec, 9, 0, 0, PRESENT, 0, PRESENT}) == EINVAL, "a start inside of a page");
    ok(raw((struct scan){sizeof a, 0, e, s, 0, vec, 9, 0, 0, PRESENT, 0, PRESENT}) == EFAULT, "an end before the start");
    ok(raw((struct scan){sizeof a, 0, s, e, 0, 0, 9, 0, 0, PRESENT, 0, PRESENT}) == EINVAL, "a length without a vector");
    ok(raw((struct scan){sizeof a, 0, s, e, 0, 16, 9, 0, 0, PRESENT, 0, PRESENT}) == EFAULT, "a bad vector");
    ok(raw((struct scan){sizeof a, 0, s, e, 0, vec, 1ull << 62, 0, 0, PRESENT, 0, PRESENT}) == EFAULT, "a vector without an end");
    // 書きこみの見張り (userfaultfd の WP_ASYNC) のない領域: CHECK_WPASYNC は EPERM、WP_MATCHING だけなら飛ばす
    ok(raw((struct scan){sizeof a, 3, s, e, 0, vec, 9, 0, 0, PRESENT, 0, PRESENT}) == EPERM, "PM_SCAN_CHECK_WPASYNC");
    ok(raw((struct scan){sizeof a, 1, s, e, 0, vec, 9, 0, 0, PRESENT, 0, PRESENT}) == 0 && a.walk_end == e && a.vec_len == 9, "PM_SCAN_WP_MATCHING");
    ok(ioctl(pm, SCAN, 16) < 0 && errno == EFAULT, "bad arguments");
    ok(ioctl(pm, _IO('f', 17), &a) < 0 && errno == ENOTTY, "another ioctl");
}

// たくさん (1 度に見る数より多い) と、ほかのプロセス
static void many(void) {
    int n = 4000;
    m = mmap(0, (long)n * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    madvise(m, (long)n * PG, MADV_NOHUGEPAGE);
    for (int i = 0; i < n; i += 2)
        m[(long)i * PG] = 1;
    static struct region big[2100];
    a = (struct scan){sizeof a, 0, (uintptr_t)m, (uintptr_t)m + (long)n * PG, 0, (uintptr_t)big, 2100, 0, 0, PRESENT, 0, PRESENT};
    int r = ioctl(pm, SCAN, &a), good = r == n / 2;
    for (int i = 0; i < r; i++)
        good &= big[i].start == (uintptr_t)m + 2l * i * PG && big[i].end == big[i].start + PG && big[i].cat == PRESENT;
    ok(good, "2000 regions");
    // 7.4 の Linux は、512 個をこえると、さいごに見た 512 個のはじめ (2 度見ることになる)
    long end = (a.walk_end - (uintptr_t)m) / PG;
    ok(end == n || end == 3072, "to the end");

    // 広くて空のところ (1 TiB)
    char *w = mmap(0, 1ul << 40, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (w != MAP_FAILED) {
        madvise(w, 1ul << 40, MADV_NOHUGEPAGE);
        w[1ul << 39] = 1;
        a = (struct scan){sizeof a, 0, (uintptr_t)w, (uintptr_t)w + (1ul << 40), 0, (uintptr_t)v, 9, 0, 0, PRESENT, 0, PRESENT};
        ok(ioctl(pm, SCAN, &a) == 1 && v[0].start == (uintptr_t)w + (1ul << 39) && v[0].end == v[0].start + PG, "one page in 1 TiB");
        munmap(w, 1ul << 40);
    }

    int mine = pm, f[2];
    char p[64], c;
    if (pipe(f) < 0)
        return;
    pid_t k = fork();
    if (k == 0) {
        munmap(m, PG);
        m[PG] = 1;
        ok(write(f[1], "x", 1) == 1, "write");
        pause();
    }
    ok(read(f[0], &c, 1) == 1, "read");
    snprintf(p, sizeof p, "/proc/%d/pagemap", k);
    pm = open(p, O_RDONLY);
    is(scan(0, 5, 100, 0, 0, PRESENT, 0, PRESENT), "[1 3)8 [4 5)8 end 5", "a child");
    kill(k, SIGKILL);
    waitpid(k, 0, 0);
    ok(raw((struct scan){sizeof a, 0, (uintptr_t)m, (uintptr_t)m + PG, 0, (uintptr_t)v, 9, 0, 0, PRESENT, 0, PRESENT}) == ESRCH, "a dead one");
    close(pm);
    pm = mine;
}

static void auxv(void) {
    static uint64_t x[256], y[256];
    int n = prctl(0x41555856 /* PR_GET_AUXV */, x, sizeof x, 0, 0);
    ok(n > 0 && n % 16 == 0 && n <= (int)sizeof x, "PR_GET_AUXV");
    int fd = open("/proc/self/auxv", O_RDONLY);
    long l = read(fd, y, sizeof y);
    close(fd);
    ok(l > 0 && l <= n && memcmp(x, y, l) == 0, "the same as /proc/self/auxv");
    int page = 0;
    for (int i = 0; i < 256 && x[i]; i += 2)
        page |= x[i] == AT_PAGESZ && x[i + 1] == PG;
    ok(page, "AT_PAGESZ");
    // 短い入れ物には、はじめだけ。答えはいつも全部の長さ
    memset(x, 0xff, sizeof x);
    ok(prctl(0x41555856, x, 16, 0, 0) == n && x[0] == y[0] && x[1] == y[1] && x[2] == ~0ull, "a short buffer");
    ok(prctl(0x41555856, 0, 0, 0, 0) == n, "only the length");
    ok(prctl(0x41555856, 16, 64, 0, 0) < 0 && errno == EFAULT, "a bad buffer");
    ok(prctl(0x41555856, x, 16, 1, 0) < 0 && errno == EINVAL, "arg4");
    ok(prctl(0x41555856, x, 16, 0, 1) < 0 && errno == EINVAL, "arg5");
}

int main(void) {
    setvbuf(stdout, 0, _IOLBF, 0);
    pm = open("/proc/self/pagemap", O_RDONLY);
    pages();
    files();
    wrong();
    many();
    auxv();
    printf(bad ? "FAILED %d\n" : "ok pagemapscan\n", bad);
    return bad != 0;
}
