// 遅いディスクに書きつづける人がいても、ほかのディスクに書く人が遅くならず、書いたものもふだんどおりディスクに届くか
//   twodisks FAST SLOW     FAST と SLOW はべつべつのディスクの ext4 (test/twodisks.py)
// FAST だけのときと、SLOW に 4 人が書きつづけているときに: 大きなファイルを書く速さ、小さなファイルを作って名前を変える長さ、fsync を
// しないで書いた 1 MiB がディスクに届くまで (/sys/dev/block/*/stat の書いた数)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static char buf[1 << 20];

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void put(const char *path, int mib) {
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    for (int i = 0; i < mib; i++)
        if (write(fd, buf, sizeof buf) != sizeof buf) {
            printf("FAIL write %s: %s\n", path, strerror(errno));
            exit(1);
        }
    close(fd);
}

// いままでにディスクへ書いた数 (512 バイトの)
static long written(const char *dir) {
    struct stat st;
    char p[80];
    stat(dir, &st);
    snprintf(p, sizeof p, "/sys/dev/block/%u:%u/stat", major(st.st_dev), minor(st.st_dev));
    long v[7] = {0};
    FILE *f = fopen(p, "r");
    if (!f || fscanf(f, "%ld %ld %ld %ld %ld %ld %ld", v, v + 1, v + 2, v + 3, v + 4, v + 5, v + 6) != 7)
        printf("FAIL %s\n", p);
    if (f)
        fclose(f);
    return v[6];
}

struct got {
    double rate, worst, late;
};

static struct got measure(const char *dir) {
    struct got g = {0};
    char a[200], b[200];
    snprintf(a, sizeof a, "%s/big", dir);
    double t = now();
    put(a, 256);
    g.rate = 256 / (now() - t);
    unlink(a);
    for (int i = 0; i < 200; i++) {
        snprintf(a, sizeof a, "%s/new", dir), snprintf(b, sizeof b, "%s/small%d", dir, i % 20);
        t = now();
        int fd = open(a, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        if (write(fd, buf, 4096) != 4096)
            printf("FAIL write %s\n", a);
        close(fd);
        rename(a, b);
        t = now() - t;
        g.worst = t > g.worst ? t : g.worst;
        usleep(10000);
    }
    int fd = open(dir, O_RDONLY);
    syncfs(fd);
    close(fd);
    long was = written(dir);
    // (前のものを消してから: Linux は、あるファイルを空にして書きなおすと、閉じたときにすぐ書き出す)
    snprintf(a, sizeof a, "%s/late", dir);
    unlink(a);
    t = now();
    put(a, 1);
    while (written(dir) - was < 2048 && now() - t < 60)
        usleep(20000);
    g.late = now() - t;
    return g;
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (argc < 3)
        return 2;
    memset(buf, 7, sizeof buf);
    measure(argv[1]);
    struct got one = measure(argv[1]);
    printf("alone:          %7.1f MB/s, a small file %6.1f ms, on the disk after %5.1f s\n", one.rate, one.worst * 1e3, one.late);
    pid_t p[4];
    for (int i = 0; i < 4; i++)
        if (!(p[i] = fork())) {
            char a[200];
            for (;;)
                snprintf(a, sizeof a, "%s/slow%d", argv[2], i), put(a, 100);
        }
    sleep(10);
    int bad = 0;
    for (int k = 0; k < 2; k++) {
        struct got two = measure(argv[1]);
        printf("the other slow: %7.1f MB/s, a small file %6.1f ms, on the disk after %5.1f s\n", two.rate, two.worst * 1e3, two.late);
        // 速さは見せるだけに近い (QEMU の TCG では、カーネルの置き場所だけで 10 倍ちがう): 止まってしまわないか
        int r = two.rate >= one.rate / 100, w = two.worst < 3, l = two.late < one.late + 10;
        printf("%s the speed\n%s small files\n%s the time to the disk\n", r ? "ok  " : "FAIL", w ? "ok  " : "FAIL", l ? "ok  " : "FAIL");
        bad += !r + !w + !l;
    }
    for (int i = 0; i < 4; i++)
        kill(p[i], SIGKILL);
    while (wait(NULL) > 0) {}
    printf("twodisks: %d failed\n", bad);
    return bad;
}
