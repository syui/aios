// cgroup がたくさんあっても、1 つ作る・開く・消すのは遅くならないか。子の名前を端からくらべたり、消すたびに木をみな見たりすると、
// 数の 2 乗で遅くなり、そのあいだはみなが待つ (箱をたくさん動かす機械で)
// root で (cgroup v2 の木がいる: なければ skipped)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define TOP "/sys/fs/cgroup/crowd"
#define N 4000

static int bad;
static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}
static void name(char *p, int i) {
    sprintf(p, TOP "/%d", i);
}
// 1 つを作って、中のファイルを開いて、消す時間 (いちばん速かった組で)
static double turn(void) {
    double best = 1e9;
    for (int k = 0; k < 20; k++) {
        double t = now();
        for (int i = 0; i < 10; i++) {
            if (mkdir(TOP "/x", 0755))
                perror("mkdir"), bad++;
            int f = open(TOP "/x/cgroup.procs", O_RDONLY);
            if (f < 0)
                perror("open"), bad++;
            close(f);
            if (rmdir(TOP "/x"))
                perror("rmdir"), bad++;
        }
        t = (now() - t) / 10, best = t < best ? t : best;
    }
    return best;
}
static void check(const char *what, double few, double many, double most) {
    int ok = many < few * most + 2;
    printf("%s %s: %.1f -> %.1f us\n", ok ? "ok" : "FAIL", what, few, many), bad += !ok, fflush(stdout);
}

int main(void) {
    char p[80];
    if (mkdir(TOP, 0755) && errno != EEXIST) {
        mount("cgroup2", "/sys/fs/cgroup", "cgroup2", 0, NULL);
        if (mkdir(TOP, 0755))
            return printf("skipped: %s: %s\n", TOP, strerror(errno)), 0;
    }
    double few = turn(), t = now();
    int n = 0;
    for (; n < N; n++) {
        name(p, n);
        if (mkdir(p, 0755)) {
            perror(p), bad++;
            break;
        }
    }
    double made = (now() - t) / n;
    check("one more made, opened and removed, with 4000 beside it", few, turn(), 6);
    check("each of the 4000 made", few, made, 6);
    if (!mkdir(TOP "/7", 0755) || errno != EEXIST)
        printf("FAIL a name twice: %s\n", strerror(errno)), bad++;
    t = now();
    for (int i = 0; i < n; i++) {
        name(p, i);
        if (rmdir(p))
            perror(p), bad++;
    }
    check("each of them removed", few, (now() - t) / n, 6);
    struct stat st;
    if (!stat(TOP "/7", &st))
        printf("FAIL a removed one is still there\n"), bad++;
    if (rmdir(TOP))
        perror(TOP), bad++;
    printf("cgcrowd: %d bad\n", bad);
    return bad != 0;
}
