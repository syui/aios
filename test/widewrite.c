// 飛び飛びに書きかえた大きいファイルの fsync が、書きをいくつも並べて出すか (test/widewrite.py から。kernel/src/blkq.rs の many)。
// DIR に 32 MiB のファイルを作り、32 KiB ごとに 4 KiB を書きかえて fsync するのを ROUNDS 回。それから、キャッシュを捨てて読みなおす
//   widewrite DIR [ROUNDS]。しくじった数を終了コードで。Linux でも通る
// gcc -O2 -static -o widewrite test/widewrite.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define STEP 32768
#define SPOTS 1024
#define PAGE 4096

static double ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static void fill(unsigned *p, unsigned at, unsigned round) {
    for (unsigned i = 0; i < PAGE / 4; i++) p[i] = at * 2654435761u + round * 40503u + i;
}

int main(int c, char **v) {
    int rounds = c > 2 ? atoi(v[2]) : 3, bad = 0;
    static unsigned page[PAGE / 4], got[PAGE / 4];
    char name[256];
    setvbuf(stdout, 0, _IONBF, 0);
    snprintf(name, sizeof name, "%s/wide", c > 1 ? v[1] : ".");
    int fd = open(name, O_CREAT | O_TRUNC | O_RDWR, 0644);
    if (fd < 0) return perror(name), 1;
    for (unsigned at = 0; at < SPOTS * STEP / PAGE; at++) {
        fill(page, at, 0);
        if (write(fd, page, PAGE) != PAGE) return perror("write"), 1;
    }
    if (fsync(fd)) return perror("fsync"), 1;
    for (int r = 1; r <= rounds; r++) {
        for (unsigned i = 0; i < SPOTS; i++) {
            fill(page, i * (STEP / PAGE), r);
            if (pwrite(fd, page, PAGE, (off_t)i * STEP) != PAGE) return perror("pwrite"), 1;
        }
        double t = ms();
        printf("WIDE begin %d\n", r);
        int e = fsync(fd);
        printf("WIDE end %d\n", r);
        printf("widewrite: round %d: fsync of %d pages apart: %.0f ms\n", r, SPOTS, ms() - t);
        if (e) printf("FAIL fsync: %s\n", strerror(errno)), bad++;
    }
    posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
    int d = open("/proc/sys/vm/drop_caches", O_WRONLY);
    if (d >= 0 && write(d, "3", 1) != 1) perror("drop_caches");
    if (d >= 0) close(d);
    int wrong = 0;
    for (unsigned at = 0; at < SPOTS * STEP / PAGE; at++) {
        fill(page, at, at % (STEP / PAGE) ? 0 : rounds);
        wrong += pread(fd, got, PAGE, (off_t)at * PAGE) != PAGE || memcmp(page, got, PAGE);
    }
    if (wrong) printf("FAIL %d pages are wrong\n", wrong), bad++;
    close(fd);
    unlink(name);
    printf("widewrite: %d failed\n", bad);
    return bad;
}
