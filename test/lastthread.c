// 消したファイルを写したまま、はじめのスレッドが終わり、ほかのスレッドが最後に終わる: アドレス空間とそのファイルを手放すのは、
// スケジューラの中 (いまのプロセスがない) のことがある。そこで current() を見て、カーネルが panic した (extfs.rs の gone_later)。
// はじめのスレッドは、exit_group で (ほかのスレッドはまだユーザーで回っている) か、exit で (ほかのスレッドは、そのあとに自分で終わる)。
// ファイルのブロックが、あとで返ることも。drop_caches ができれば (root)、返すのに読むものがキャッシュにないときも。
//   lastthread DIR    Linux でも 0 failed
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define SZ (1 << 20)
static int go[2];
static volatile int spinning;

static void *last(void *a) {
    char c;
    if (a)
        for (spinning = 1;;) ;
    // はじめのスレッドが終わってから
    char p[64], s[256];
    snprintf(p, sizeof p, "/proc/self/task/%d/stat", getpid());
    for (int i = 0; i < 2000; i++) {
        int fd = open(p, O_RDONLY), n = fd < 0 ? 0 : read(fd, s, 255);
        if (fd >= 0) close(fd);
        s[n > 0 ? n : 0] = 0;
        char *q = strrchr(s, ')');
        if (!q || q[2] == 'Z') break;
        usleep(500);
    }
    // 親がキャッシュを捨てるのを待って
    if (read(go[0], &c, 1) < 0) return 0;
    syscall(SYS_exit, 0);
    return 0;
}

static void child(const char *d, int shared, int group) {
    char c;
    char p[4096];
    snprintf(p, sizeof p, "%s/lastthread.%d", d, getpid());
    int fd = open(p, O_RDWR | O_CREAT | O_EXCL, 0600);
    static char b[SZ];
    memset(b, 'x', SZ);
    // ばらばらに (木のノードもできる)
    for (int i = 0; i < 8; i++)
        if (fd < 0 || pwrite(fd, b, SZ / 8, (off_t)i * SZ) != SZ / 8) _exit(1);
    fsync(fd);
    char *m = mmap(0, SZ, PROT_READ | PROT_WRITE, shared ? MAP_SHARED : MAP_PRIVATE, fd, 0);
    if (m == MAP_FAILED || m[1] != 'x' || unlink(p)) _exit(2);
    m[0] = 'y';
    close(fd);
    pthread_t t;
    close(go[1]);
    if (pthread_create(&t, 0, last, group ? "" : 0)) _exit(3);
    if (group) {
        while (!spinning) usleep(100);
        if (read(go[0], &c, 1) < 0) _exit(4);
        _exit(0);
    }
    syscall(SYS_exit, 0);
}

static long room(const char *d) {
    struct statvfs v;
    return statvfs(d, &v) ? -1 : (long)(v.f_bfree * v.f_frsize >> 10);
}

int main(int argc, char **argv) {
    const char *d = argc > 1 ? argv[1] : "/tmp";
    int bad = 0, st, drops = 0;
    sync();
    long before = room(d);
    for (int i = 0; i < 24; i++) {
        if (pipe(go)) return 1;
        pid_t k = fork();
        if (!k) child(d, i & 1, i & 2);
        close(go[0]);
        usleep(20000);
        int fd = open("/proc/sys/vm/drop_caches", O_WRONLY);
        if (i % 3 && fd >= 0) drops += write(fd, "3\n", 2) == 2;
        if (fd >= 0) close(fd);
        close(go[1]);
        if (waitpid(k, &st, 0) != k || st) bad++, printf("  FAIL round %d: status %x\n", i, st);
    }
    // 24 MiB が返るまで (ほかの人の書いたものもあるので、おおよそ)
    long left = 0;
    for (int i = 0; i < 100; i++) {
        left = before - room(d);
        if (left < 6 << 10) break;
        usleep(100000);
    }
    if (left >= 6 << 10) bad++, printf("  FAIL %ld KiB did not come back\n", left);
    printf("24 rounds, %d without a cache\nlastthread: %d failed\n", drops, bad);
    return bad != 0;
}
