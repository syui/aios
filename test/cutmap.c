// たくさん写しているファイルの、穴あけと切りつめ。カーネルは、写しているところからゆずりながら外すので、そのあいだに触る人、fork する人、
// mremap で動かす人がいても、終わったあとには、どの写しからも、もうない中身が見えないこと (穴は 0、切ったところは SIGBUS):
//   cutmap DIR [回]   DIR (ext4) のファイルと memfd で
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/falloc.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef MREMAP_DONTUNMAP
#define MREMAP_DONTUNMAP 4
#endif

enum { MAPS = 300, PAGES = 64, SIZE = PAGES * 4096, KEEP = 5 * 4096 };

static char *at[MAPS];
static atomic_int stop, wrong, *over; // over: 相手のプロセスが見る、切りおわった数
static int fd;

// 番地 p のバイト。触れなければ (切ったところ) -1
static int peek(const char *p) {
    unsigned char c;
    struct iovec to = {&c, 1}, from = {(void *)p, 1};
    return process_vm_readv(getpid(), &to, 1, &from, 1, 0) == 1 ? c : -1;
}

static void *touch(void *a) {
    unsigned r = (unsigned)(long)a;
    while (!stop) {
        r = r * 1103515245 + 12345;
        peek(at[(r >> 16) % MAPS] + (r >> 8) % PAGES * 4096);
    }
    return 0;
}

// 写しを 1 つ、動かしてはもどす (元の場所は空けない: ほかのスレッドの mmap が入らないように)
static void *move(void *a) {
    char *home = at[0], *away = mmap(0, SIZE, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    (void)a;
    while (!stop) {
        const int how = MREMAP_MAYMOVE | MREMAP_FIXED | MREMAP_DONTUNMAP;
        if (mremap(home, SIZE, SIZE, how, away) != away) wrong++;
        if (mremap(away, SIZE, SIZE, how, home) != home) wrong++;
    }
    return 0;
}

// いま見える 'x' の数 (from から)。0 でないのは、もうないはずの中身
static int left(int from) {
    int n = 0;
    for (int i = 1; i < MAPS; i++)
        for (int j = from; j < PAGES; j++) n += at[i][j * 4096] == 'x';
    return n;
}

static void *cutter(void *cut);

static int round_(int k, int cut) {
    static char x[SIZE];
    memset(x, 'x', SIZE);
    if (ftruncate(fd, SIZE) || pwrite(fd, x, SIZE, 0) != SIZE) return perror("fill"), 1;
    for (int i = 1; i < MAPS; i++)
        for (int j = 0; j < PAGES; j++)
            if (at[i][j * 4096] != 'x') return printf("  FAIL round %d: a map does not show what was written\n", k), 1;
    int n = atomic_load(over);
    // 切るのと同時に生まれる子
    pid_t c[3];
    pthread_t t;
    pthread_create(&t, 0, cutter, (void *)(long)cut);
    for (int i = 0; i < 3; i++)
        if (!(c[i] = fork())) {
            while (atomic_load(over) == n) usleep(200);
            int bad = 0;
            if (cut)
                for (int m = 1; m < MAPS; m++) bad += peek(at[m] + KEEP) >= 0 || at[m][0] != 'x';
            else
                bad = left(5);
            _exit(bad != 0);
        }
    pthread_join(t, 0);
    int bad = 0, st;
    if (cut)
        for (int m = 1; m < MAPS; m++) bad += peek(at[m] + KEEP) >= 0 || at[m][0] != 'x';
    else
        bad = left(5);
    atomic_fetch_add(over, 1);
    if (bad) printf("  FAIL round %d: %d places still show the old bytes after the %s\n", k, bad, cut ? "cut" : "punch");
    for (int i = 0; i < 3; i++)
        if (waitpid(c[i], &st, 0) != c[i] || st) printf("  FAIL round %d: a child born during the %s sees the old bytes (%x)\n", k, cut ? "cut" : "punch", st), bad++;
    return bad != 0;
}

static void *cutter(void *cut) {
    if (cut ? ftruncate(fd, KEEP) : fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, KEEP, SIZE - KEEP)) wrong++, perror("cut");
    return 0;
}

static int all(const char *name, int rounds) {
    int bad = 0;
    if (ftruncate(fd, SIZE)) return perror(name), 1;
    // 半分は private (書かないので、ファイルの中身が見える)
    for (int i = 0; i < MAPS; i++)
        if ((at[i] = mmap(0, SIZE, PROT_READ, i % 2 ? MAP_PRIVATE : MAP_SHARED, fd, 0)) == MAP_FAILED) return perror("mmap"), 1;
    pthread_t t[4];
    stop = wrong = 0;
    for (long i = 0; i < 3; i++) pthread_create(&t[i], 0, touch, (void *)(i + 1));
    pthread_create(&t[3], 0, move, 0);
    for (int k = 0; k < rounds && !bad; k++) bad += round_(k, k % 2);
    stop = 1;
    for (int i = 0; i < 4; i++) pthread_join(t[i], 0);
    for (int i = 0; i < MAPS; i++) munmap(at[i], SIZE);
    bad += wrong;
    printf("%s %s: %d rounds\n", bad ? "FAIL" : "ok", name, rounds);
    return bad != 0;
}

int main(int argc, char **argv) {
    if (argc < 2 || chdir(argv[1])) return perror("DIR"), 1;
    int rounds = argc > 2 ? atoi(argv[2]) : 40, bad = 0;
    over = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    fd = open("cutmap.tmp", O_RDWR | O_CREAT | O_TRUNC, 0600);
    unlink("cutmap.tmp");
    bad += all("a file", rounds);
    close(fd);
    fd = memfd_create("cutmap", 0);
    bad += all("a memfd", rounds);
    printf("cutmap: %d failed\n", bad);
    return bad != 0;
}
