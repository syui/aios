// 大きなロックなしの close (kernel/src/file.rs の fast_drop) と、ほかのプロセスがリースと IN_CLOSE の見張りを置く・外すのを、いっしょに。
// 閉じる途中で置かれたものを見てしまうと、大きなロックなしでその表をさわり、ファイルの記録を書いてカーネルが落ちた。
//   closewatch DIR [秒]   DIR は ext4 に。root で (カーネルのログに bkl: の行が出ていないか見る)
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/klog.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile int stop;
static long n[3];

static void *churn(void *a) {
    long k = (long)a;
    static char b[4096];
    char f[32];
    snprintf(f, sizeof f, "cw%ld", k);
    close(open(f, O_RDWR | O_CREAT, 0644));
    // 0 は、中身のあるファイルを作っては消す (ext4 のロックを、大きなロックなしで、ひとりで持つ)。ほかは読むだけの口を開いて閉じる
    while (!stop) {
        int d = open(f, k ? O_RDONLY : O_RDWR | O_CREAT, 0644);
        if (d >= 0) {
            if (!k && write(d, b, sizeof b) < 0) perror("write");
            close(d);
        }
        if (!k) unlink(f);
        n[k]++;
    }
    unlink(f);
    return 0;
}

int main(int argc, char **argv) {
    int secs = argc > 2 ? atoi(argv[2]) : 5;
    if (argc < 2 || chdir(argv[1])) return perror("DIR"), 1;
    signal(SIGIO, SIG_IGN);
    int k = open("/dev/kmsg", O_WRONLY);
    dprintf(k, "closewatch: start\n");
    // 開いて閉じるのは、べつのプロセスのスレッドたち (同じ表の人が大きなロックを持つと、閉じるのはふつうの道へ)
    pid_t p = fork();
    if (!p) {
        pthread_t t[3];
        for (long i = 0; i < 3; i++) pthread_create(&t[i], 0, churn, (void *)i);
        sleep(secs);
        stop = 1;
        for (int i = 0; i < 3; i++) pthread_join(t[i], 0);
        printf("  %ld files made and removed, %ld and %ld opens and closes\n", n[0], n[1], n[2]);
        return 0;
    }
    int d = open("cwlease", O_RDONLY | O_CREAT, 0644), w = inotify_init1(0);
    mkdir("cwdir", 0755);
    long l = 0;
    struct timespec a, b, z = {0, 20000};
    clock_gettime(CLOCK_MONOTONIC, &a);
    do {
        if (fcntl(d, F_SETLEASE, F_RDLCK)) return perror("F_SETLEASE"), 1;
        fcntl(d, F_SETLEASE, F_UNLCK);
        inotify_rm_watch(w, inotify_add_watch(w, "cwdir", IN_CLOSE));
        l++;
        nanosleep(&z, 0);
        clock_gettime(CLOCK_MONOTONIC, &b);
    } while (b.tv_sec - a.tv_sec < secs);
    int st = 0;
    waitpid(p, &st, 0);
    unlink("cwlease"), rmdir("cwdir");
    static char m[1 << 18];
    int c = klogctl(3, m, sizeof m - 1), bad = st != 0;
    if (c < 0) return perror("klogctl"), 1;
    char *s = m, *e;
    while ((e = strstr(s, "closewatch: start"))) s = e + 1;
    for (e = s; (e = strstr(e, "bkl: ")); e++) printf("  FAIL %.80s\n", e), bad++;
    printf("  %ld leases and watches\nclosewatch: %d failed\n", l, bad);
    return bad != 0;
}
