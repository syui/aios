// だれでもない番号 (-1) と、namespace の地図にない番号には、なれない・名のれない (Linux の make_kuid と uid_valid)。
// 前は、namespace の中の root が setuid(-1) で持ち主のいないプロセスになれて、持ち主の kill も EPERM だった
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static int bad;
#define EQ(e, want, err) do { errno = 0; long r_ = (e); if (r_ != (want) || (r_ < 0 && errno != (err))) printf("  %s = %ld errno %d\n", #e, r_, errno), bad++; } while (0)
static void w(const char *f, const char *s) {
    int d = open(f, O_WRONLY);
    if (d < 0 || write(d, s, strlen(s)) < 0) printf("  %s: errno %d\n", f, errno), bad++;
    close(d);
}
static void ids(int u, int g) {
    unsigned a, b, c, d, e, f;
    getresuid(&a, &b, &c), getresgid(&d, &e, &f);
    if (a != u || b != u || c != u || d != g || e != g || f != g) printf("  ids %d %d %d, %d %d %d\n", a, b, c, d, e, f), bad++;
}
static int tmp(const char *o) { return mount("t", "/tmp", "tmpfs", 0, o); }
static int cred(int s, int u, int g) {
    struct ucred c = { getpid(), u, g };
    char b[CMSG_SPACE(sizeof c)] = "";
    struct iovec v = { "x", 1 };
    struct msghdr h = { .msg_iov = &v, .msg_iovlen = 1, .msg_control = b, .msg_controllen = sizeof b };
    struct cmsghdr *k = CMSG_FIRSTHDR(&h);
    k->cmsg_level = SOL_SOCKET, k->cmsg_type = SCM_CREDENTIALS, k->cmsg_len = CMSG_LEN(sizeof c);
    memcpy(CMSG_DATA(k), &c, sizeof c);
    return sendmsg(s, &h, 0);
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    int u = getuid(), g = getgid(), s[2];
    char m[64];
    if (unshare(CLONE_NEWUSER | CLONE_NEWNS)) return printf("  unshare: errno %d\n", errno), 1;
    w("/proc/self/setgroups", "deny");
    sprintf(m, "0 %d 1", u), w("/proc/self/uid_map", m);
    sprintf(m, "0 %d 1", g), w("/proc/self/gid_map", m);
    ids(0, 0);
    // -1 は「変えない」のあるものだけ
    EQ(syscall(SYS_setuid, -1), -1, EINVAL);
    EQ(syscall(SYS_setgid, -1), -1, EINVAL);
    EQ(syscall(SYS_setreuid, -1, -1), 0, 0);
    EQ(syscall(SYS_setregid, -1, -1), 0, 0);
    EQ(syscall(SYS_setresuid, -1, -1, -1), 0, 0);
    EQ(syscall(SYS_setresgid, -1, -1, -1), 0, 0);
    EQ(syscall(SYS_setfsuid, -1), 0, 0);
    EQ(syscall(SYS_setfsgid, -1), 0, 0);
    // 地図にないもの
    EQ(syscall(SYS_setuid, 5), -1, EINVAL);
    EQ(syscall(SYS_setgid, 5), -1, EINVAL);
    EQ(syscall(SYS_setresuid, 5, -1, -1), -1, EINVAL);
    EQ(syscall(SYS_setfsuid, 5), 0, 0);
    ids(0, 0);
    // tmpfs の持ち主も、中の番号で
    EQ(tmp("uid=5"), -1, EINVAL);
    EQ(tmp("gid=5"), -1, EINVAL);
    EQ(tmp("uid=4294967295"), -1, EINVAL);
    EQ(tmp("uid=0,gid=0,mode=700"), 0, 0);
    struct stat t;
    stat("/tmp", &t);
    if (t.st_uid || t.st_gid || (t.st_mode & 07777) != 0700) printf("  tmpfs owner %d %d %o\n", t.st_uid, t.st_gid, t.st_mode), bad++;
    socketpair(AF_UNIX, SOCK_DGRAM, 0, s);
    EQ(cred(s[0], 0, 0), 1, 0);
    EQ(cred(s[0], -1, 0), -1, EINVAL);
    EQ(cred(s[0], 0, -1), -1, EINVAL);
    printf("idinvalid: %d bad\n", bad);
    return !!bad;
}
