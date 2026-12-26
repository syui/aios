// cachestat (Linux 6.5 から): ファイルの範囲のページのうち、メモリにあるもの、まだ書いていないもの、いま書いているものの数。
// 広い穴のあるファイルでもすぐに答える。書けるように開いたか、持ち主か、書いてよい人だけ (ほかの人が何を読んだかが
// わかるので、EPERM)。捨てたもの (nr_evicted) は test/workingset.c
//   aios の中で: ./cachestat [DIR]  (DIR は ext4。なければ、いまいるところ)
//   Linux とくらべる: test/ldiff.sh cachestat @home
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define PG 4096L
#define NR 451

struct range {
    uint64_t off, len;
};
struct stats {
    uint64_t cache, dirty, writeback, evicted, recent;
};

static int bad;

static void ok(int good, const char *what) {
    printf("%s %s\n", good ? "ok" : "FAIL", what);
    bad += !good;
}

static int cs(int fd, uint64_t off, uint64_t len, struct stats *s) {
    struct range r = {off, len};
    memset(s, 0xee, sizeof *s);
    return syscall(NR, fd, &r, s, 0) ? -errno : 0;
}

static uint64_t cached(int fd, uint64_t off, uint64_t len) {
    struct stats s;
    int r = cs(fd, off, len, &s);
    return r ? (uint64_t)r : s.cache;
}

static void on(const char *dir, int disk) {
    char path[600], b[PG], what[80];
    snprintf(path, sizeof path, "%s/cachestat.%d", dir, getpid());
    int fd = open(path, O_RDWR | O_CREAT | O_EXCL, 0600);
    if (fd < 0) {
        perror(path);
        exit(2);
    }
#define OK(x, name) (snprintf(what, sizeof what, "%s: %s", disk ? "disk" : "tmpfs", name), ok(x, what))
    struct stats s;
    OK(cs(fd, 0, 0, &s) == 0 && !s.cache && !s.dirty && !s.writeback && !s.evicted && !s.recent, "an empty file");
    memset(b, 'x', sizeof b);
    // 書いてすぐ: 書き出しがあいだに入ることもあるので、何度か
    int good = 0;
    for (int k = 0; k < 5 && !good; k++) {
        for (int i = 0; i < 8; i++)
            if (pwrite(fd, b, PG, i * PG) != PG)
                exit(2);
        good = cs(fd, 0, 0, &s) == 0 && s.cache == 8 && s.dirty == (disk ? 8 : 0) && s.writeback == 0;
    }
    OK(good, "8 pages, not written yet");
    if (!good)
        printf("  cache %lu dirty %lu writeback %lu\n", s.cache, s.dirty, s.writeback);
    fsync(fd);
    OK(cs(fd, 0, 0, &s) == 0 && s.cache == 8 && s.dirty == 0 && s.writeback == 0, "after fsync");
    uint64_t n[6] = {cached(fd, 2 * PG, 1), cached(fd, 100, PG), cached(fd, 6 * PG, 0), cached(fd, 6 * PG, 100 * PG), cached(fd, 8 * PG, 0), cached(fd, ~0UL, 2)};
    OK(n[0] == 1 && n[1] == 2 && n[2] == 2 && n[3] == 2 && n[4] == 0 && n[5] == 0, "parts of the file");
    if (disk) {
        posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
        OK(cached(fd, 0, 0) == 0, "after DONTNEED");
        posix_fadvise(fd, 0, 0, POSIX_FADV_RANDOM);
        uint64_t before = cached(fd, 0, 0);
        if (pread(fd, b, PG, 3 * PG) != PG)
            exit(2);
        OK(before == 0 && cached(fd, 3 * PG, PG) == 1, "a page that was read");
    }
    // 写しで書いたもの
    char *m = mmap(NULL, 8 * PG, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    good = 0;
    for (int k = 0; k < 5 && !good; k++) {
        m[5 * PG] = k;
        good = cs(fd, 5 * PG, PG, &s) == 0 && s.cache == 1 && s.dirty == disk;
    }
    OK(good, "a page written through a mapping");
    munmap(m, 8 * PG);
    // 広い穴: 1 TiB の終わりの 1 ページ
    uint64_t far = 1UL << 40;
    OK(pwrite(fd, b, PG, far - PG) == PG, "a page at the end of 1 TiB");
    struct timespec a, z;
    clock_gettime(CLOCK_MONOTONIC, &a);
    uint64_t all = cached(fd, 8 * PG, 0), last = cached(fd, far - PG, 0), none = cached(fd, 1UL << 30, 1UL << 30);
    clock_gettime(CLOCK_MONOTONIC, &z);
    OK(all == 1 && last == 1 && none == 0, "only that page");
    OK((z.tv_sec - a.tv_sec) * 1000 + (z.tv_nsec - a.tv_nsec) / 1000000 < 500, "quickly");
    OK(ftruncate(fd, PG) == 0 && cached(fd, PG, 0) == 0, "after truncate");
    // 許し
    int ro = open(path, O_RDONLY), op = open(path, O_PATH);
    OK(cs(ro, 0, 0, &s) == 0, "the owner, read only");
    OK(cs(op, 0, 0, &s) == -EBADF, "O_PATH");
    close(ro);
    close(op);
    close(fd);
    unlink(path);
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    on("/tmp", 0);
    on(argc > 1 ? argv[1] : ".", 1);
    struct stats s;
    struct range r = {0, 0};
    ok(cs(-1, 0, 0, &s) == -EBADF, "a bad fd");
    int nul = open("/dev/null", O_RDONLY), p[2];
    if (pipe(p))
        return 2;
    ok(cs(nul, 0, 0, &s) == 0 && s.cache == 0, "/dev/null");
    ok(cs(p[0], 0, 0, &s) == 0 && s.cache == 0 && cs(p[1], 0, 0, &s) == 0 && s.cache == 0, "a pipe");
    ok(syscall(NR, p[0], (void *)8, &s, 1) == -1 && errno == EFAULT, "a bad range pointer");
    ok(syscall(NR, p[0], &r, (void *)8, 1) == -1 && errno == EINVAL, "unknown flags");
    ok(syscall(NR, p[0], &r, (void *)8, 0) == -1 && errno == EFAULT, "a bad answer pointer");
    if (geteuid()) {
        int o = open("/proc/version", O_RDONLY);
        ok(cs(o, 0, 0, &s) == -EPERM, "someone else's file");
        ok(syscall(NR, o, &r, (void *)8, 1) == -1 && errno == EPERM, "EPERM before EINVAL");
    }
    printf("cachestat: %d failed\n", bad);
    return bad != 0;
}
