// プロセス (pidfd) と namespace (nsfs) のハンドル: name_to_handle_at でとった番号から、open_by_handle_at でまた開ける (番号は
// 使いまわさないので、プロセスが入れかわっても、まちがったものは開かない)。口を 1 つも持っていなくても、FD_PIDFS_ROOT と
// FD_NSFS_ROOT (Linux 6.17) から。見えないものと、もうないものは ESTALE
// want は Linux 7.4 の答え (root で: test/ldiff.sh --root fdroot)。ちがう行には "<- want" をつけて、1 で終わる
// aarch64-linux-gnu-gcc -O2 -static -o fdroot test/fdroot.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define PIDFS (-10002)
#define NSFS (-10003)

struct fh {
    unsigned int bytes;
    int type;
    union {
        unsigned char b[128];
        uint64_t id;
        struct {
            uint64_t ns_id;
            uint32_t ns_type, ns_inum;
        };
    };
};

static int bad;
__attribute__((format(printf, 3, 4))) static void T(const char *at, const char *want, const char *f, ...) {
    char g[300];
    va_list a;
    va_start(a, f);
    vsnprintf(g, sizeof g, f, a);
    va_end(a);
    if (strcmp(g, want)) {
        bad++;
        printf("%s: %s  <- want %s\n", at, g, want);
    } else
        printf("%s: %s\n", at, g);
}

static const char *E(long r) {
    static char b[8][24];
    static int k;
    char *s = b[k++ % 8];
    if (r >= 0)
        return "0";
    switch (errno) {
    case EPERM: return "EPERM";
    case EINVAL: return "EINVAL";
    case EBADF: return "EBADF";
    case ESTALE: return "ESTALE";
    case ESRCH: return "ESRCH";
    case EOVERFLOW: return "EOVERFLOW";
    case EOPNOTSUPP: return "EOPNOTSUPP";
    case EFAULT: return "EFAULT";
    }
    snprintf(s, 24, "errno %d", errno);
    return s;
}

static int name(int fd, const char *path, struct fh *h, int room, int flags) {
    int mid;
    memset(h, 0, sizeof *h);
    h->bytes = room;
    return name_to_handle_at(fd, path, (void *)h, &mid, flags);
}

static int from(int at, struct fh *h, int flags) {
    return open_by_handle_at(at, (void *)h, flags);
}

static ino_t ino(int fd) {
    struct stat st = {0};
    fstat(fd, &st);
    return st.st_ino;
}

// 開けて、want と同じ inode か
static const char *same(int fd, ino_t want) {
    if (fd < 0)
        return E(fd);
    const char *r = ino(fd) == want ? "same" : "another";
    close(fd);
    return r;
}

static void pids(void) {
    int go[2];
    if (pipe(go))
        return;
    pid_t pid = fork();
    if (!pid) {
        char c;
        close(go[1]);
        _exit(read(go[0], &c, 1) != 0);
    }
    close(go[0]);
    int fd = syscall(SYS_pidfd_open, pid, 0), me = syscall(SYS_pidfd_open, getpid(), 0);
    ino_t i = ino(fd);
    struct fh h, w;
    int r = name(fd, "", &h, 4, AT_EMPTY_PATH);
    T("pidfd, small", "EOVERFLOW, needs 8, type 255", "%s, needs %u, type %d", E(r), h.bytes, h.type);
    r = name(fd, "", &h, 128, AT_EMPTY_PATH);
    T("pidfd", "0, 8 bytes, type 0xfe, its inode 1", "%s, %u bytes, type %#x, its inode %d", E(r), h.bytes, h.type, h.id == i);
    r = name(fd, "", &w, 128, AT_EMPTY_PATH | 2);
    T("pidfd, connectable", "EINVAL", "%s", E(r));
    T("from the root", "same", "%s", same(from(PIDFS, &h, 0), i));
    T("from another pidfd", "same", "%s", same(from(me, &h, O_CLOEXEC), i));
    T("from nsfs", "ESTALE", "%s", same(from(NSFS, &h, 0), i));
    int tmp = open("/tmp", O_RDONLY | O_DIRECTORY);
    T("from a directory", "ESTALE", "%s", same(from(tmp, &h, 0), i));
    T("from no root", "EBADF", "%s", same(from(-10004, &h, 0), i));
    // flags
    int a = from(PIDFS, &h, 0), b = from(PIDFS, &h, O_CLOEXEC | O_NONBLOCK | O_EXCL);
    int fa = fcntl(a, F_GETFD), fb = fcntl(b, F_GETFD), la = fcntl(a, F_GETFL), lb = fcntl(b, F_GETFL);
    T("flags", "cloexec 0 1, rdwr 1 1, nonblock 0 1, thread 0 1", "cloexec %d %d, rdwr %d %d, nonblock %d %d, thread %d %d", fa, fb, (la & 3) == 2, (lb & 3) == 2, !!(la & O_NONBLOCK), !!(lb & O_NONBLOCK), !!(la & O_EXCL), !!(lb & O_EXCL));
    close(a), close(b);
    int no[] = {O_CREAT, O_TRUNC, O_APPEND, O_DIRECTORY, O_PATH, O_NOFOLLOW};
    char s[100] = "";
    for (unsigned k = 0; k < sizeof no / sizeof *no; k++)
        strcat(strcat(s, k ? " " : ""), same(from(PIDFS, &h, no[k]), i));
    T("other flags", "EINVAL EINVAL EINVAL EINVAL EINVAL EINVAL", "%s", s);
    w = h, w.type = 1;
    T("another type", "ESTALE", "%s", same(from(PIDFS, &w, 0), i));
    w = h, w.type |= 0x20000;
    T("as a directory", "ESTALE", "%s", same(from(PIDFS, &w, 0), i));
    w = h, w.type |= 0x40000;
    T("an unknown mark", "EINVAL", "%s", same(from(PIDFS, &w, 0), i));
    w = h, w.bytes = 4;
    T("cut short", "ESTALE", "%s", same(from(PIDFS, &w, 0), i));
    w = h, w.id = 1ull << 40;
    T("nobody", "ESTALE", "%s", same(from(PIDFS, &w, 0), i));
    // 力のない人も
    pid_t k = fork();
    if (!k) {
        if (setresgid(65534, 65534, 65534) || setresuid(65534, 65534, 65534))
            _exit(1);
        T("as nobody", "same", "%s", same(from(PIDFS, &h, 0), i));
        fflush(stdout);
        _exit(bad != 0);
    }
    int st;
    waitpid(k, &st, 0);
    bad += st != 0;
    // 内の PID の namespace からは、外のものは見えない
    k = fork();
    if (!k) {
        if (unshare(CLONE_NEWPID))
            _exit(2);
        pid_t in = fork();
        if (!in) {
            T("from a pid namespace inside", "ESTALE", "%s", same(from(PIDFS, &h, 0), i));
            int self = syscall(SYS_pidfd_open, getpid(), 0), q = name(self, "", &w, 128, AT_EMPTY_PATH);
            T("itself there", "0 same", "%s %s", E(q), same(from(PIDFS, &w, 0), ino(self)));
            fflush(stdout);
            _exit(bad != 0);
        }
        waitpid(in, &st, 0);
        _exit(st != 0);
    }
    waitpid(k, &st, 0);
    bad += st != 0;
    // 終わったもの: 片づけるまでは開ける
    close(go[1]);
    siginfo_t si;
    waitid(P_PIDFD, fd, &si, WEXITED | WNOWAIT);
    T("a zombie", "same", "%s", same(from(PIDFS, &h, 0), i));
    waitpid(pid, 0, 0);
    T("reaped", "ESTALE", "%s", same(from(PIDFS, &h, 0), i));
    close(fd), close(me), close(tmp);
}

static void spaces(void) {
    static const char *const kind[] = {"uts", "ipc", "net", "mnt", "pid", "user", "cgroup"};
    struct fh h, w, keep = {0};
    ino_t i = 0;
    for (int k = 0; k < 7; k++) {
        char p[40];
        snprintf(p, sizeof p, "/proc/self/ns/%s", kind[k]);
        int fd = open(p, O_RDONLY), r = name(fd, "", &h, 128, AT_EMPTY_PATH), type = ioctl(fd, 0xb703);
        uint64_t id = 0;
        ioctl(fd, _IOR(0xb7, 0xd, uint64_t), &id);
        i = ino(fd);
        T(kind[k], "0, 16 bytes, type 0xf1, id 1, kind 1, inode 1", "%s, %u bytes, type %#x, id %d, kind %d, inode %d", E(r), h.bytes, h.type, h.ns_id == id, h.ns_type == (uint32_t)type, h.ns_inum == i);
        w = h, w.ns_type = w.ns_inum = 0;
        T(" open", "same same same", "%s %s %s", same(from(NSFS, &h, 0), i), same(from(fd, &h, 0), i), same(from(NSFS, &w, 0), i));
        close(fd);
        if (!k)
            keep = h;
    }
    h = keep;
    int fd = open("/proc/self/ns/uts", O_RDONLY);
    i = ino(fd);
    int r = name(fd, "", &w, 12, AT_EMPTY_PATH);
    T("small", "EOVERFLOW, needs 16, type 255", "%s, needs %u, type %d", E(r), w.bytes, w.type);
    r = name(AT_FDCWD, "/proc/self/ns/uts", &w, 128, AT_SYMLINK_FOLLOW);
    T("by name", "0 1", "%s %d", E(r), w.type == h.type && !memcmp(w.b, h.b, 16));
    r = name(AT_FDCWD, "/proc/self/ns/uts", &w, 128, AT_SYMLINK_FOLLOW | 2);
    T("by name, connectable", "EOPNOTSUPP", "%s", E(r));
    T("from pidfs", "ESTALE", "%s", same(from(PIDFS, &h, 0), i));
    w = h, w.ns_type = CLONE_NEWIPC;
    T("another kind", "ESTALE", "%s", same(from(NSFS, &w, 0), i));
    w = h, w.ns_inum = 0;
    T("a kind without the inode", "ESTALE", "%s", same(from(NSFS, &w, 0), i));
    w = h, w.ns_id = 0;
    T("no id", "ESTALE", "%s", same(from(NSFS, &w, 0), i));
    w = h, w.ns_id = 1ull << 40, w.ns_type = w.ns_inum = 0;
    T("nobody's id", "ESTALE", "%s", same(from(NSFS, &w, 0), i));
    w = h, w.bytes = 24;
    const char *z = same(from(NSFS, &w, 0), i);
    w.b[20] = 1;
    T("longer", "same, not zero ESTALE", "%s, not zero %s", z, same(from(NSFS, &w, 0), i));
    int c = from(NSFS, &h, O_CLOEXEC);
    T("flags", "cloexec 1, rdonly 1", "cloexec %d, rdonly %d", fcntl(c, F_GETFD), (fcntl(c, F_GETFL) & 3) == 0);
    close(c);

    // 新しいもの: 使われているあいだだけ、はじめの人の力でだけ
    int p[2], go[2];
    if (pipe(p) || pipe(go))
        return;
    pid_t pid = fork();
    if (!pid) {
        close(go[1]);
        int e = unshare(CLONE_NEWUTS), f = open("/proc/self/ns/uts", O_RDONLY);
        if (e || name(f, "", &w, 128, AT_EMPTY_PATH) || write(p[1], &w, sizeof w) != sizeof w)
            _exit(1);
        close(f);
        char b;
        _exit(read(go[0], &b, 1) != 0);
    }
    close(go[0]);
    if (read(p[0], &w, sizeof w) != sizeof w)
        return;
    c = from(NSFS, &w, 0);
    T("a new one", "opened, another than mine", "%s, %s", c < 0 ? E(c) : "opened", ino(c) == i ? "mine" : "another than mine");
    close(c);
    pid_t k = fork();
    if (!k) {
        if (setresgid(65534, 65534, 65534) || setresuid(65534, 65534, 65534))
            _exit(1);
        const char *mine = same(from(NSFS, &h, 0), i);
        T("as nobody", "mine same, the new one ESTALE", "mine %s, the new one %s", mine, same(from(NSFS, &w, 0), i));
        fflush(stdout);
        _exit(bad != 0);
    }
    int st;
    waitpid(k, &st, 0);
    bad += st != 0;
    close(go[1]);
    waitpid(pid, 0, 0);
    usleep(100000);
    T("nobody in it any more", "ESTALE", "%s", same(from(NSFS, &w, 0), i));
    close(fd);
}

int main(void) {
    if (geteuid())
        return puts("skip: not root"), 0;
    setvbuf(stdout, 0, _IOLBF, 0);
    pids();
    spaces();
    printf("%d failed\n", bad);
    return bad != 0;
}
