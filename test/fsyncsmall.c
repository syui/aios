// 大きいファイルを書いたすぐあとに、同じディスクの小さいファイルを fsync して、待つ時間を見る
// fsyncsmall [-m MB (既定 256)] [-n 回 (既定 5)] [ディレクトリ (既定 .)]
//   alone: ほかに書き残しがないとき   behind: 大きいファイルの書き残しがあるとき (fsync の直前に書いたもの)
//   over:  大きいファイルが、もうディスクにある場所への上書きのとき
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static void die(const char *w) {
    fprintf(stderr, "fsyncsmall: %s: %s\n", w, strerror(errno));
    exit(1);
}

static char big[1 << 20];

static double fill(int fd, int mb) {
    double t = now();
    for (int i = 0; i < mb; i++) {
        memset(big, i + 1, 64);
        if (pwrite(fd, big, sizeof big, (off_t)i << 20) != sizeof big) die("write");
    }
    return now() - t;
}

static double small(int i, int data) {
    char name[64], buf[4096];
    memset(buf, 'a' + i, sizeof buf);
    snprintf(name, sizeof name, "fsyncsmall.%d", i);
    int fd = open(name, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    if (fd < 0 || write(fd, buf, sizeof buf) != sizeof buf) die(name);
    double t = now();
    if (data ? fdatasync(fd) : fsync(fd)) die("fsync");
    t = now() - t;
    close(fd);
    unlink(name);
    return t;
}

static void show(const char *name, double *v, int n) {
    double max = 0, sum = 0;
    for (int i = 0; i < n; i++) sum += v[i], max = v[i] > max ? v[i] : max;
    printf("%-8s mean %9.2f ms  max %9.2f ms\n", name, sum / n, max);
}

int main(int c, char **a) {
    int o, mb = 256, n = 5;
    while ((o = getopt(c, a, "m:n:")) != -1) o == 'm' ? (mb = atoi(optarg)) : (n = atoi(optarg));
    if (n < 1 || n > 100) n = 5;
    if (a[optind] && chdir(a[optind])) die(a[optind]);
    double v[100], w = 0;
    sync();
    for (int i = 0; i < n; i++) v[i] = small(i, 0);
    show("alone", v, n);
    for (int i = 0; i < n; i++) {
        unlink("fsyncsmall.big");
        sync();
        int fd = open("fsyncsmall.big", O_CREAT | O_RDWR, 0644);
        if (fd < 0) die("big");
        w += fill(fd, mb);
        v[i] = small(i, 0);
        close(fd);
    }
    show("behind", v, n);
    for (int i = 0; i < n; i++) {
        int fd = open("fsyncsmall.big", O_RDWR);
        if (fd < 0) die("big");
        sync();
        fill(fd, mb);
        v[i] = small(i, 0);
        close(fd);
    }
    show("over", v, n);
    double t = now();
    sync();
    printf("write %d MB: %.0f ms (cache), sync after: %.0f ms\n", mb, w / n, now() - t);
    unlink("fsyncsmall.big");
    return 0;
}
