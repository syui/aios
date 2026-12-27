// 大きなロックを取りあうとき (kernel/src/smp.rs): CPU の数だけのプロセスが、速い道のないシステムコールをくりかえす。VM の CPU がホストの
// CPU より多いと、番の来た CPU をホストが止めているので、待っているものが札をとりかえて先に進む (/proc/bkl の「札をとりかえて」)。
// それでも、だれも置いていかれないか: いちばん少ないものも、平均の 4 分の 1 は進む。Linux でも通る
//   lockturn [プロセスの数 [秒]]。しくじった数を終了コードで
// gcc -O2 -static -o lockturn test/lockturn.c
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MAX 256
struct row {
    long n, slow;
    double max;
    char pad[104];
};

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static long trades(void) {
    FILE *f = fopen("/proc/bkl", "r");
    if (!f) return -1;
    char line[4096], *p;
    long n = -1;
    while (fgets(line, sizeof line, f))
        if (strstr(line, "札をとりかえて") && (p = strrchr(line, ':'))) n = atol(p + 1);
    fclose(f);
    return n;
}

int main(int c, char **v) {
    int procs = c > 1 ? atoi(v[1]) : (int)sysconf(_SC_NPROCESSORS_ONLN);
    double secs = c > 2 ? atof(v[2]) : 3;
    if (procs < 1 || procs > MAX) return 2;
    struct row *r = mmap(NULL, sizeof *r * MAX, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (r == MAP_FAILED) return 2;
    long t0 = trades();
    double begin = now() + 0.1;
    for (int i = 0; i < procs; i++) {
        pid_t p = fork();
        if (p < 0) {
            perror("fork");
            return 2;
        }
        if (p) continue;
        while (now() < begin)
            ;
        for (double a = now(); a < begin + secs;) {
            errno = 0;
            getpriority(PRIO_PROCESS, 0);
            double b = now();
            r[i].n++;
            r[i].slow += b - a > 0.002;
            if (b - a > r[i].max) r[i].max = b - a;
            a = b;
            for (volatile int k = 0; k < 200; k++)
                ;
        }
        _exit(0);
    }
    while (wait(NULL) > 0)
        ;
    long all = 0, slow = 0, least = r[0].n;
    double max = 0;
    for (int i = 0; i < procs; i++) {
        all += r[i].n;
        slow += r[i].slow;
        if (r[i].n < least) least = r[i].n;
        if (r[i].max > max) max = r[i].max;
    }
    int bad = least * 4 < all / procs;
    printf("%s nobody is left behind: the slowest of %d made %ld calls, %ld on average\n", bad ? "FAIL" : "ok", procs, least, all / procs);
    printf("#! %.0f calls/s in all, the longest took %.1f ms, %ld over 2 ms", all / secs, max * 1e3, slow);
    if (t0 >= 0) printf(", %ld turns traded", trades() - t0);
    printf("\nlockturn: %d failed\n", bad);
    return bad;
}
