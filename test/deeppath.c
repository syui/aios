// 深いディレクトリ: 特権のない人が 255 文字の名前や 1 文字の名前で深く掘り、その底でたくさん開き、底にマウントし、底へ名前を変えても、
// カーネルのメモリを使いきらない。aios はパスを文字で持つので、根から 64 KiB より深いところには入れず (ENAMETOOLONG)、長い文字を持ち
// すぎると ENOMEM (doc/linux.md の deep-path)。Linux は dentry なので、どれもできる。どちらでも、落ちず、そのあとも動くこと
//   ./deeppath   (root で。中で uid 1000 になる)
// gcc -O2 -static -o deeppath test/deeppath.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define TOP "/tmp/deeppath"
static int bad;
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static void check(const char *what, int ok, double v) { printf("%s %s (%.1f)\n", ok ? "ok  " : "FAIL", what, v); bad += !ok; }
static void put(const char *p, const char *s) { int f = open(p, O_WRONLY); if (f >= 0) { (void)!write(f, s, strlen(s)); close(f); } }
static int full(int e) { return e == ENAMETOOLONG || e == ENOMEM; }

// dir の下へ、名前 n で最大 most 段。掘れた段の数
static int dig(const char *dir, const char *n, int most) {
    int d = 0;
    if (chdir(dir)) return -1;
    while (d < most && !mkdir(n, 0755)) {
        if (chdir(n)) { int e = errno; rmdir(n), errno = e; break; }
        d++;
    }
    return d;
}

static int normal(void) {
    char wide[256];
    struct rlimit r = {4096, 4096};
    memset(wide, 'a', 255), wide[255] = 0;
    setrlimit(RLIMIT_NOFILE, &r);
    if (setgid(1000) || setuid(1000)) return 1;
    prctl(PR_SET_DUMPABLE, 1);
    mkdir(TOP "/wide", 0755), mkdir(TOP "/thin", 0755), mkdir(TOP "/move", 0755);

    int d = dig(TOP "/wide", wide, 4000);
    check("4000 long names deep, or ENAMETOOLONG", d == 4000 || (d > 100 && full(errno)), d);
    int k, e = 0, fd[3000];
    for (k = 0; k < 3000; k++) {
        char n[16];
        snprintf(n, sizeof n, "%d", k);
        if ((fd[k] = open(n, O_CREAT | O_RDWR, 0644)) < 0) { e = errno; break; }
    }
    check("3000 files open at the bottom, or ENOMEM", k == 3000 || (k > 100 && full(e)), k);
    struct stat a, b;
    check("the first one is the file by its name", !fstat(fd[0], &a) && !stat("0", &b) && a.st_ino == b.st_ino, 0);
    for (int i = 0; i < k; i++) close(fd[i]);
    check("after closing them, one more opens", (fd[0] = open("again", O_CREAT | O_RDWR, 0644)) >= 0, 0);
    close(fd[0]);
    int bottom = open(".", O_RDONLY | O_DIRECTORY);

    // 1 文字の名前: 段の数がいちばん多い
    d = dig(TOP "/thin", "b", 30000);
    check("30000 short names deep, or ENAMETOOLONG", d == 30000 || (d > 10000 && full(errno)), d);
    // その底から、段の多いパスを (Linux の 1 つのパスは 4095 文字まで)
    static char up[4096];
    double t = now(), most = 0;
    int n = 0, good = 1;
    for (int i = 0; i < 4080 / 3; i++) memcpy(up + i * 3, "../", 3);
    for (; n < 20; n++) {
        double u = now();
        good &= !stat(up, &a);
        if (now() - u > most) most = now() - u;
    }
    check("a path of 1360 steps up from there", good && most < 500, most);
    check("20 of them", now() - t < 3000, now() - t);
    static char down[4096];
    for (int i = 0; i < 2000; i++) memcpy(down + i * 2, "b/", 2);
    int top = open(TOP "/thin", O_PATH);
    t = now(), good = !fstatat(top, down, &a, 0);
    check("a path of 2000 steps down", good && now() - t < 500, now() - t);

    // 中をたくさん開いているディレクトリを、深いところへ移す
    chdir(TOP "/move");
    mkdir("dir", 0755);
    int held = 0;
    for (; held < 2000; held++) if (openat(AT_FDCWD, held ? "dir/f" : "dir", held ? O_CREAT | O_RDWR : O_RDONLY, 0644) < 0) break;
    int m = renameat(AT_FDCWD, "dir", bottom, "dir");
    check("moving a directory with open files down there, or ENOMEM", !m || full(errno), m ? errno : 0);
    check("it is where it should be", m ? !stat("dir/f", &a) : !fstatat(bottom, "dir/f", &a, 0) && stat("dir/f", &a), 0);
    return bad != 0;
}

// ユーザーの namespace で、深いところへマウントを重ねる
static int mounts(void) {
    char wide[256];
    memset(wide, 'c', 255), wide[255] = 0;
    if (setgid(1000) || setuid(1000)) return 1;
    prctl(PR_SET_DUMPABLE, 1);
    if (unshare(CLONE_NEWUSER | CLONE_NEWNS)) { printf("skip: unshare: %s\n", strerror(errno)); return 0; }
    put("/proc/self/setgroups", "deny"), put("/proc/self/uid_map", "0 1000 1"), put("/proc/self/gid_map", "0 1000 1");
    if (mount("t", TOP, "tmpfs", 0, 0) || chdir(TOP)) return 1;
    int k, e = 0;
    for (k = 0; k < 2000 && !e; k++) {
        for (int i = 0; i < 4 && !e; i++) if (mkdir(wide, 0755) || chdir(wide)) e = errno;
        int up = open("..", O_PATH);
        if (!e && (mount("t", ".", "tmpfs", 0, 0) || fchdir(up) || chdir(wide))) e = errno;
        close(up);
    }
    check("2000 mounts, each deeper, or an error", k == 2000 || full(e) || e == ENOSPC, k);
    char b[4096];
    int f = open("/proc/self/mountinfo", O_RDONLY);
    long n = 0;
    ssize_t r;
    while ((r = read(f, b, sizeof b)) > 0) for (ssize_t i = 0; i < r; i++) n += b[i] == '\n';
    check("mountinfo shows them", n >= (k > 100 ? 100 : k), n);
    return bad != 0;
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (geteuid()) { printf("needs root\n"); return 0; }
    mkdir("/tmp", 01777), mkdir(TOP, 0755);
    if (unshare(CLONE_NEWNS)) { perror("unshare"); return 1; }
    mount(0, "/", 0, MS_REC | MS_PRIVATE, 0);
    for (int i = 0; i < 2; i++) {
        // 2 度: 1 度めのものを手放していなければ、2 度めは早くいっぱいになる
        if (mount("t", TOP, "tmpfs", 0, "mode=1777")) { perror("tmpfs"); return 1; }
        pid_t c = fork();
        if (!c) _exit(normal());
        int st;
        waitpid(c, &st, 0);
        check("normal files", st == 0, st);
        umount2(TOP, MNT_DETACH);
        if (!(c = fork())) _exit(mounts());
        waitpid(c, &st, 0);
        check("mounts", st == 0, st);
    }
    rmdir(TOP);
    printf("deeppath: %d failed\n", bad);
    return bad != 0;
}
