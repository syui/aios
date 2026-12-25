// pidfd の trusted.* の拡張属性 (Linux の pidfs: プロセスごとに持ち、同じプロセスのほかの pidfd からも見える)。root で。
// 答えを出すだけ: test/ldiff.sh --root pidfsxattr
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

static long e(long r) { return r < 0 ? -errno : r; }
static int popen_(pid_t p) { return syscall(SYS_pidfd_open, p, 0); }
static void list(const char *what, int fd) {
    char b[256];
    long n = e(flistxattr(fd, b, sizeof b));
    printf("%s: list %ld", what, n);
    for (long i = 0; i < n; i += strlen(b + i) + 1) printf(" %s", b + i);
    printf("\n");
}
static void get(const char *what, int fd, const char *name) {
    char b[64] = {0};
    long n = e(fgetxattr(fd, name, b, sizeof b));
    printf("%s: %s %ld %s\n", what, name, n, n > 0 ? b : "");
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    pid_t c = fork();
    if (!c) {
        pause();
        _exit(0);
    }
    int a = popen_(c), b = popen_(c), me = popen_(getpid());
    list("empty", a);
    get("none", a, "trusted.x");
    printf("replace %ld\n", e(fsetxattr(a, "trusted.x", "1", 1, XATTR_REPLACE)));
    printf("set %ld\n", e(fsetxattr(a, "trusted.x", "one", 3, 0)));
    printf("create %ld\n", e(fsetxattr(a, "trusted.x", "1", 1, XATTR_CREATE)));
    printf("set another %ld\n", e(fsetxattr(b, "trusted.yy", "two", 3, XATTR_CREATE)));
    get("another pidfd", b, "trusted.x");
    get("another pidfd", a, "trusted.yy");
    list("both", b);
    long r1 = e(fgetxattr(a, "trusted.x", 0, 0)), r2 = e(fgetxattr(a, "trusted.x", (char[2]){0}, 2));
    printf("size %ld, small %ld", r1, r2);
    r1 = e(flistxattr(a, 0, 0)), r2 = e(flistxattr(a, (char[2]){0}, 2));
    printf(", list size %ld, small %ld\n", r1, r2);
    list("me", me);
    get("me", me, "trusted.x");
    const char *names[] = {"user.x", "security.x", "system.x", "other.x", "trusted.", "system.posix_acl_access"};
    for (int i = 0; i < 6; i++) {
        long s = e(fsetxattr(a, names[i], "v", 1, 0));
        long g = e(fgetxattr(a, names[i], (char[8]){0}, 8));
        printf("%s: set %ld, get %ld, remove %ld\n", names[i], s, g, e(fremovexattr(a, names[i])));
    }
    char path[64];
    snprintf(path, sizeof path, "/proc/self/fd/%d", b);
    printf("by path: get %ld", e(getxattr(path, "trusted.x", (char[8]){0}, 8)));
    printf(", set %ld\n", e(setxattr(path, "trusted.p", "p", 1, 0)));
    printf("remove %ld", e(fremovexattr(b, "trusted.yy")));
    printf(", again %ld\n", e(fremovexattr(b, "trusted.yy")));
    printf("empty value %ld", e(fsetxattr(b, "trusted.e", "", 0, 0)));
    printf(", get %ld\n", e(fgetxattr(b, "trusted.e", (char[8]){0}, 8)));
    fremovexattr(b, "trusted.e"), fremovexattr(b, "trusted.p");
    // pidfd をみな閉じても、プロセスがいるあいだは残る
    close(a), close(b);
    a = popen_(c);
    list("opened again", a);
    if (!fork()) {
        if (setuid(65534)) _exit(9);
        list("nobody", a);
        get("nobody", a, "trusted.x");
        printf("nobody: set %ld", e(fsetxattr(a, "trusted.x", "1", 1, 0)));
        printf(", remove %ld\n", e(fremovexattr(a, "trusted.x")));
        _exit(0);
    }
    int s;
    wait(&s);
    int th = syscall(SYS_pidfd_open, c, O_EXCL);
    get("a thread's pidfd", th, "trusted.x");
    close(th);
    kill(c, SIGKILL);
    waitid(P_PID, c, 0, WEXITED | WNOWAIT);
    get("a zombie", a, "trusted.x");
    waitpid(c, &s, 0);
    get("reaped", a, "trusted.x");
    printf("reaped: set %ld\n", e(fsetxattr(a, "trusted.z", "z", 1, 0)));
    list("reaped", a);
    return 0;
}
