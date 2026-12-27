// 開いたものの数の上限 (Linux の fs.file-max: 特権のない人はこえると ENFILE、CAP_SYS_ADMIN は開ける) と、fd がないときの open の順
// (EMFILE が先: O_CREAT でも作らない)
//   ./filemax   (root で。fs.file-max を少しのあいだ小さくする)
// gcc -O2 -static -o filemax test/filemax.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/openat2.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define F "/tmp/filemax.f"
static int bad;
static void check(const char *what, int ok, long v) { printf("%s %s (%ld)\n", ok ? "ok  " : "FAIL", what, v); bad += !ok; }
static void put(const char *p, const char *s) { int f = open(p, O_WRONLY); if (f >= 0) { (void)!write(f, s, strlen(s)); close(f); } }
static void nr(long v[3]) {
    char b[128] = "";
    int f = open("/proc/sys/fs/file-nr", O_RDONLY);
    (void)!read(f, b, 127), close(f);
    v[0] = v[1] = v[2] = -1, sscanf(b, "%ld %ld %ld", v, v + 1, v + 2);
}

// 前のテストが閉じかけているものがなくなるまで (数が 0.1 秒変わらない) 待ってから
static void settled(long v[3]) {
    long w[3];
    nr(v);
    for (int same = 0, i = 0; same < 5 && i < 200; i++) usleep(20000), nr(w), same = w[0] == v[0] ? same + 1 : 0, v[0] = w[0];
    nr(v);
}

static int full_table(void) {
    struct rlimit r = {32, 32};
    int p[2];
    setrlimit(RLIMIT_NOFILE, &r);
    while (dup(1) >= 0);
    errno = 0;
    check("no fd: open O_CREAT is EMFILE", open(F, O_CREAT | O_RDWR, 0644) < 0 && errno == EMFILE, errno);
    check("no fd: and nothing was made", access(F, F_OK) < 0, 0);
    struct open_how h = {O_CREAT | O_RDWR, 0644, RESOLVE_BENEATH};
    chdir("/tmp");
    check("no fd: openat2 too", syscall(SYS_openat2, AT_FDCWD, "filemax.f", &h, sizeof h) < 0 && errno == EMFILE && access(F, F_OK) < 0, errno);
    close(31);
    check("one fd: pipe is EMFILE and gives it back", pipe(p) < 0 && errno == EMFILE && fcntl(31, F_GETFD) < 0, errno);
    check("one fd: socketpair too", socketpair(AF_UNIX, SOCK_STREAM, 0, p) < 0 && errno == EMFILE && fcntl(31, F_GETFD) < 0, errno);
    return bad != 0;
}

static int many(void) {
    int n = 0, e = 0;
    if (setgid(1000) || setuid(1000)) return 1;
    for (; n < 900 && !e; n++) if (eventfd(0, 0) < 0) e = errno;
    check("a normal user stops at ENFILE", e == ENFILE && n > 100, n);
    check("open says it too", open("/", O_RDONLY) < 0 && errno == ENFILE, errno);
    check("and makes nothing", open(F, O_CREAT | O_RDWR, 0644) < 0 && errno == ENFILE && access(F, F_OK) < 0, errno);
    check("socket too", socket(AF_UNIX, SOCK_STREAM, 0) < 0 && errno == ENFILE, errno);
    check("dup makes no new file", dup(1) >= 0, 0);
    close(3), close(4);
    return bad != 0;
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (geteuid()) { printf("needs root\n"); return 0; }
    mkdir("/tmp", 01777), unlink(F);
    int st;
    pid_t c = fork();
    if (!c) bad = 0, _exit(full_table());
    waitpid(c, &st, 0), check("a full table", st == 0, st);
    long a[3], b[3];
    int fd[300];
    // (数えているあいだに、ほかの人が閉じれば、その分へって見える: 何度か)
    for (int k = 0, up = 0; k < 5 && !up; k++) {
        settled(a);
        for (int i = 0; i < 300; i++) fd[i] = eventfd(0, 0);
        nr(b), up = b[0] >= a[0] + 300;
        for (int i = 0; i < 300; i++) close(fd[i]);
        if (up || k == 4) check("300 more open files", up, b[0] - a[0]);
    }
    check("file-nr has three numbers", a[0] > 0 && a[1] == 0 && a[2] >= 8192, a[0]);
    nr(b);
    check("closed again", b[0] < a[0] + 200, b[0] - a[0]);
    char s[32];
    snprintf(s, sizeof s, "%ld", a[0] + 400), put("/proc/sys/fs/file-max", s);
    c = fork();
    if (!c) bad = 0, _exit(many());
    waitpid(c, &st, 0), check("over fs.file-max", st == 0, st);
    // CAP_SYS_ADMIN は、こえても開ける
    int n = 0;
    c = fork();
    if (!c) { for (; n < 900; n++) if (eventfd(0, 0) < 0) _exit(1); _exit(0); }
    waitpid(c, &st, 0), check("root still opens 900", st == 0, st);
    snprintf(s, sizeof s, "%ld", a[2]), put("/proc/sys/fs/file-max", s);
    nr(b);
    check("fs.file-max is back", b[2] == a[2], b[2]);
    printf("filemax: %d failed\n", bad);
    return bad != 0;
}
