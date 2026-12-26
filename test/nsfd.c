// ほかの mount の namespace で開いたもの (渡された fd、/proc/PID/root と cwd、unshare の前に開いた fd) と、statfs のマウントの印。
// Linux は開いたものがマウントを持つので、だれが使っても、開いた namespace のマウントで見る:
//   読むだけ、noexec、nosuid、nodev、中のマウント、.. で上がる先。bind のもとにはできない (EINVAL)
//   namespace がなくなっても、印はそのまま。下のマウントへは行けない。名前はそのマウントの根から
//   unshare の前に開いた fd は、もとの namespace のもの。cwd は新しい namespace のものになる
//   landlock は、どのマウントからでも、同じディレクトリなら同じ (マウントの名前では分けない)
//   chroot の中で見張る inotify (親のディレクトリを、名前でなく inode から)
// root で nsfd (/tmp の下)。Linux と同じ答え。失敗した数を返す
// gcc -O2 -static -o nsfd test/nsfd.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define D "/tmp/nsfd"
#define REMOUNT_RO (MS_REMOUNT | MS_BIND | MS_RDONLY)
static int bad;
static void yes(const char *what, int ok) {
    printf("%s %s\n", ok ? "ok  " : "FAIL", what);
    bad += !ok;
}
static void is(const char *what, long got, long want) {
    long r = got < 0 ? -errno : got;
    printf("%s %s: %ld%s%s\n", r == want ? "ok  " : "FAIL", what, r, r < 0 ? " " : "", r < 0 ? strerror(-r) : "");
    bad += r != want;
}
#define T(what, want, call) (errno = 0, is(what, (call), want))
static void put(const char *p, const char *s) {
    int f = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0755);
    if (f < 0 || write(f, s, strlen(s)) != (long)strlen(s)) {
        printf("FAIL cannot write %s: %s\n", p, strerror(errno));
        bad++;
    }
    if (f >= 0) close(f);
}
static const char *name(int f) {
    static char b[512];
    char l[64];
    snprintf(l, sizeof l, "/proc/self/fd/%d", f);
    ssize_t n = readlink(l, b, sizeof b - 1);
    b[n < 0 ? 0 : n] = 0;
    return b;
}
// 中身が want (なければ、開いたときのまちがい)、開いたものの名前が link
static void has(const char *what, int d, const char *p, const char *want, const char *link) {
    char b[64] = "";
    int f = openat(d, p, O_RDONLY);
    if (f < 0) snprintf(b, sizeof b, "%s", strerror(errno));
    else if (read(f, b, sizeof b - 1) < 0) b[0] = 0;
    b[strcspn(b, "\n")] = 0;
    int ok = !strcmp(b, want) && (f < 0 || !strcmp(name(f), link));
    printf("%s %s: %s %s\n", ok ? "ok  " : "FAIL", what, b, f < 0 ? "" : name(f));
    bad += !ok;
    if (f >= 0) close(f);
}
static long make(int d, const char *p) {
    int f = openat(d, p, O_WRONLY | O_CREAT, 0644);
    if (f < 0) return -1;
    close(f);
    return 0;
}
static long flags(int f) {
    struct statfs s;
    return syscall(SYS_fstatfs, f, &s) ? -1 : (long)s.f_flags;
}
static void type(const char *what, int f, long want) {
    struct statfs s;
    int ok = !syscall(SYS_fstatfs, f, &s) && s.f_type == want && s.f_flags == 0x20 && !s.f_blocks && s.f_bsize == 4096 && s.f_namelen == 255;
    printf("%s statfs of %s: type %lx, flags %lx\n", ok ? "ok  " : "FAIL", what, (long)s.f_type, (long)s.f_flags);
    bad += !ok;
    close(f);
}
// 子で動かして、終わりの番号 (exec のまちがいは 100 + errno)
static long run(int d, const char *p, char *arg, int uid) {
    fflush(stdout);
    pid_t c = fork();
    if (!c) {
        char *a[] = {"nsfd", arg, 0}, *v[] = {0};
        if (uid && (setgid(uid) || setuid(uid))) _exit(99);
        syscall(SYS_execveat, d, p, a, v, 0);
        _exit(100 + errno);
    }
    int s = 0;
    waitpid(c, &s, 0);
    return WIFEXITED(s) ? WEXITSTATUS(s) : -1;
}
static void copy_self(const char *to) {
    char b[65536];
    int i = open("/proc/self/exe", O_RDONLY), o = open(to, O_WRONLY | O_CREAT | O_TRUNC, 0755);
    for (ssize_t n; (n = read(i, b, sizeof b)) > 0;)
        if (write(o, b, n) != n) break;
    fchmod(o, 04755);
    close(i);
    close(o);
}
static void give(int s, int fd) {
    char c[CMSG_SPACE(4)] = {0};
    struct iovec v = {"x", 1};
    struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = c, .msg_controllen = sizeof c};
    struct cmsghdr *h = CMSG_FIRSTHDR(&m);
    h->cmsg_level = SOL_SOCKET, h->cmsg_type = SCM_RIGHTS, h->cmsg_len = CMSG_LEN(4);
    memcpy(CMSG_DATA(h), &fd, 4);
    if (sendmsg(s, &m, 0) != 1) perror("sendmsg");
}
static int take(int s) {
    char c[CMSG_SPACE(4)], b;
    struct iovec v = {&b, 1};
    struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = c, .msg_controllen = sizeof c};
    int fd = -1;
    if (recvmsg(s, &m, 0) == 1 && CMSG_FIRSTHDR(&m)) memcpy(&fd, CMSG_DATA(CMSG_FIRSTHDR(&m)), 4);
    return fd;
}
static void private_ns(void) {
    if (unshare(CLONE_NEWNS) || mount("none", "/", 0, MS_REC | MS_PRIVATE, 0)) {
        printf("FAIL unshare: %s\n", strerror(errno));
        exit(1);
    }
}

// 子の namespace: m に自分の tmpfs、ro に src を読むだけで、w に src を書けるように。それぞれの fd を渡して、go を待つ
static void other(int sk) {
    private_ns();
    mount("t2", D "/m", "tmpfs", MS_NOEXEC | MS_NOSUID, "size=8m");
    put(D "/m/f", "inside\n");
    put(D "/m/only-in", "in\n");
    copy_self(D "/m/prog");
    mount(D "/src", D "/ro", 0, MS_BIND, 0);
    mount(0, D "/ro", 0, REMOUNT_RO, 0);
    mount(D "/src", D "/w", 0, MS_BIND, 0);
    if (chdir(D "/m")) perror("chdir");
    const char *dirs[] = {D "/ro", D "/w", D "/m"};
    for (int i = 0; i < 3; i++) give(sk, open(dirs[i], O_RDONLY | O_DIRECTORY));
    char ch;
    if (read(sk, &ch, 1) != 1) _exit(1);
    _exit(0);
}

static void by_proc(pid_t c) {
    char p[256];
#define P(what, tail) (snprintf(p, sizeof p, "/proc/%d/" tail, c), what)
    has(P("root/m/f", "root" D "/m/f"), AT_FDCWD, p, "inside", D "/m/f");
    has(P("root/m/only-in", "root" D "/m/only-in"), AT_FDCWD, p, "in", D "/m/only-in");
    has(P("root/m/only-out", "root" D "/m/only-out"), AT_FDCWD, p, "No such file or directory", "");
    has(P("root/m/../m/f", "root" D "/m/../m/f"), AT_FDCWD, p, "inside", D "/m/f");
    has(P("cwd/f", "cwd/f"), AT_FDCWD, p, "inside", D "/m/f");
    has(P("cwd/../m/only-in", "cwd/../m/only-in"), AT_FDCWD, p, "in", D "/m/only-in");
    // T の中では P を使わない (引数は、どちらから先に計算するか決まっていない)
    P("", "root" D "/ro/new");
    T("create in its read-only mount", -EROFS, make(AT_FDCWD, p));
    P("", "root" D "/m/prog");
    T("run from its noexec mount", 100 + EACCES, run(AT_FDCWD, p, "id", 0));
    P("", "root");
    int r = open(p, O_PATH | O_DIRECTORY);
    has("openat(its root, m/f)", r, "tmp/nsfd/m/f", "inside", D "/m/f");
    has("openat(its root, ../../m)", r, "../../tmp/nsfd/m/only-in", "in", D "/m/only-in");
    T("chdir to its root", 0, chdir(p));
    has("then m/f", AT_FDCWD, "tmp/nsfd/m/f", "inside", D "/m/f");
    has("and /m/f is mine", AT_FDCWD, D "/m/f", "outside", D "/m/f");
    char w[256];
    yes("getcwd has no name for it", !getcwd(w, sizeof w) || !strncmp(w, "(unreachable)", 13));
    if (chdir("/")) bad++;
    close(r);
}

static void by_fd(int ro, int w, int m) {
    T("flags of the read-only dir", 0x1021, flags(ro));
    T("flags of the noexec, nosuid dir", 0x102a, flags(m));
    has("f in it", ro, "f", "source", D "/ro/f");
    has("../m/only-in", ro, "../m/only-in", "in", D "/m/only-in");
    T("create", -EROFS, make(ro, "new"));
    T("open to write", -EROFS, openat(ro, "f", O_WRONLY));
    T("mkdirat", -EROFS, mkdirat(ro, "dir", 0755));
    T("unlinkat", -EROFS, unlinkat(ro, "f", 0));
    T("renameat", -EROFS, renameat(ro, "f", ro, "g"));
    T("symlinkat", -EROFS, symlinkat("x", ro, "l"));
    T("fchmod", -EROFS, fchmod(ro, 0700));
    T("fchmodat", -EROFS, fchmodat(ro, "f", 0600, 0));
    T("fchownat", -EROFS, fchownat(ro, "f", 1, 1, 0));
    T("utimensat", -EROFS, utimensat(ro, "f", 0, 0));
    T("faccessat(W_OK)", -EROFS, faccessat(ro, "f", W_OK, 0));
    char p[64];
    snprintf(p, sizeof p, "/proc/self/fd/%d", ro);
    T("bind from it", -EINVAL, mount(p, D "/ne", 0, MS_BIND, 0));
    T("remount it", -EINVAL, mount(0, p, 0, MS_REMOUNT | MS_BIND, 0));
    snprintf(p, sizeof p, "/proc/self/fd/%d/new", ro);
    T("create by /proc/self/fd", -EROFS, make(AT_FDCWD, p));
    // 書けるほうは書ける。同じファイルシステムでも、マウントをまたぐ rename と link は EXDEV
    T("create in the writable one", 0, make(w, "new"));
    T("it is there", 0, access(D "/src/new", F_OK));
    T("rename to my own mount", -EXDEV, renameat(w, "new", AT_FDCWD, D "/src/new2"));
    T("link to my own mount", -EXDEV, linkat(w, "new", AT_FDCWD, D "/src/new2", 0));
    T("rename inside it", 0, renameat(w, "new", w, "new3"));
    // 開いたファイルの名前は、こちらで変えても、そのマウントでの名前で
    int f = openat(w, "new3", O_RDONLY);
    T("rename by my own name", 0, rename(D "/src/new3", D "/src/new4"));
    yes("the name of the fd follows", !strcmp(name(f), D "/w/new4"));
    close(f);
    T("unlink", 0, unlinkat(w, "new4", 0));
    // noexec と nosuid
    f = openat(m, "prog", O_RDONLY);
    T("map it to run", -EPERM, (long)mmap(0, 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE, f, 0) == -1 ? -1 : 0);
    close(f);
    T("run it", 100 + EACCES, run(m, "prog", "id", 0));
    T("a setuid program of mine", 10, run(AT_FDCWD, D "/src/prog", "id", 1000));
    T("the same through its mount, no setuid", 11, run(w, "prog", "id", 1000));
}

// landlock: src の下だけ読める。ro と w は src と同じもの、m はちがうもの
static void landlock(int ro, int m) {
    fflush(stdout);
    pid_t c = fork();
    if (!c) {
        unsigned long long a[2] = {1 << 2, 0}; // LANDLOCK_ACCESS_FS_READ_FILE
        int rs = syscall(444, a, 16, 0);
        struct __attribute__((packed)) { unsigned long long allowed; int fd; } r = {1 << 2, open(D "/src", O_PATH)};
        if (rs < 0) {
            puts("skip landlock");
            fflush(stdout);
            _exit(0);
        }
        bad = 0;
        T("landlock rule", 0, syscall(445, rs, 1, &r, 0));
        prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
        T("landlock on", 0, syscall(446, rs, 0));
        has("landlock: my own name", AT_FDCWD, D "/src/f", "source", D "/src/f");
        has("landlock: the same dir in the other namespace", ro, "f", "source", D "/ro/f");
        has("landlock: its other mount", m, "f", "Permission denied", "");
        fflush(stdout);
        _exit(bad);
    }
    int s = 0;
    waitpid(c, &s, 0);
    bad += WIFEXITED(s) ? WEXITSTATUS(s) : 1;
}

static void after(int ro, int m) {
    T("gone: flags of the read-only dir", 0x1021, flags(ro));
    T("gone: flags of the other", 0x102a, flags(m));
    T("gone: create", -EROFS, make(ro, "new"));
    has("gone: f", ro, "f", "source", "/f");
    has("gone: f of the other", m, "f", "inside", "/f");
    has("gone: .. stays", ro, "../f", "source", "/f");
    has("gone: .. to nowhere", ro, "../m/f", "No such file or directory", "");
    // cwd にして、fd を閉じる: 印は cwd が持つ
    T("gone: fchdir", 0, fchdir(ro));
    close(ro);
    T("gone: create in the cwd", -EROFS, make(AT_FDCWD, "new"));
    has("gone: f in the cwd", AT_FDCWD, "f", "source", "/f");
    if (chdir("/")) bad++;
    close(m);
}

// unshare の前に開いた fd と cwd
static void before(void) {
    fflush(stdout);
    pid_t c = fork();
    if (!c) {
        bad = 0;
        int d = open(D "/src", O_RDONLY | O_DIRECTORY), e = open(D "/ne", O_RDONLY | O_DIRECTORY);
        if (chdir(D "/src")) bad++;
        private_ns();
        mount("t", D "/ne", "tmpfs", 0, "size=1m");
        put(D "/ne/x", "new\n");
        mount(0, D, 0, REMOUNT_RO, 0);
        T("unshared: my name is read-only", -EROFS, make(AT_FDCWD, D "/src/new"));
        T("unshared: the fd from before is not", 0, make(d, "new"));
        T("unshared: unlink by it", 0, unlinkat(d, "new", 0));
        T("unshared: the cwd is in the new namespace", -EROFS, make(AT_FDCWD, "new"));
        has("unshared: the dir from before", e, "x", "No such file or directory", "");
        has("unshared: .. from before", d, "../ne/x", "No such file or directory", "");
        has("unshared: .. of the cwd", AT_FDCWD, "../ne/x", "new", D "/ne/x");
        char p[64];
        snprintf(p, sizeof p, "/proc/self/fd/%d", d);
        T("unshared: bind from it", -EINVAL, mount(p, D "/ne", 0, MS_BIND, 0));
        T("unshared: chroot to it", 0, chroot(p));
        T("unshared: / is it", 0, access("/f", F_OK));
        T("unshared: /.. too", 0, access("/../../f", F_OK));
        T("unshared: create in it", 0, make(AT_FDCWD, "/new"));
        T("unshared: unlink in it", 0, unlink("/new"));
        T("unshared: a missing name", -ENOENT, access("/ne/x", F_OK));
        fflush(stdout);
        _exit(bad);
    }
    int s = 0;
    waitpid(c, &s, 0);
    bad += WIFEXITED(s) ? WEXITSTATUS(s) : 1;
}

// chroot の中: 見張ったディレクトリのファイルへの、fd からの書きこみ
static void watched(void) {
    fflush(stdout);
    pid_t c = fork();
    if (!c) {
        bad = 0;
        T("chroot", 0, chroot(D "/src") ? -1 : chdir("/"));
        int f = open("/f", O_RDWR | O_APPEND), i = inotify_init1(IN_NONBLOCK);
        inotify_add_watch(i, "/", IN_MODIFY | IN_ATTRIB | IN_CLOSE_WRITE);
        if (write(f, "+\n", 2) != 2) bad++;
        fchmod(f, 0600);
        close(f);
        char b[1024];
        long got = 0, n = read(i, b, sizeof b);
        for (char *p = b; p < b + n;) {
            struct inotify_event *e = (void *)p;
            if (e->len && !strcmp(e->name, "f")) got |= e->mask;
            p += sizeof *e + e->len;
        }
        T("chroot: events of a file in the watched dir", IN_MODIFY | IN_ATTRIB | IN_CLOSE_WRITE, got);
        fflush(stdout);
        _exit(bad);
    }
    int s = 0;
    waitpid(c, &s, 0);
    bad += WIFEXITED(s) ? WEXITSTATUS(s) : 1;
}

static void statfs_flags(void) {
    static const struct { const char *n; unsigned long f; long st; } t[] = {
        {"plain", 0, 0x1020}, {"ro", MS_RDONLY, 0x1021}, {"nosuid", MS_NOSUID, 0x1022}, {"nodev", MS_NODEV, 0x1024}, {"noexec", MS_NOEXEC, 0x1028},
        {"noatime", MS_NOATIME, 0x420}, {"nodiratime", MS_NODIRATIME, 0x1820}, {"strictatime", MS_STRICTATIME, 0x20}, {"nosymfollow", 256, 0x3020},
        {"all", MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC | MS_NOATIME | MS_NODIRATIME | 256, 0x2c2f},
    };
    for (unsigned i = 0; i < sizeof t / sizeof *t; i++) {
        char w[64];
        struct statfs s = {0};
        snprintf(w, sizeof w, "statfs flags: %s", t[i].n);
        if (mount("t", D "/ne", "tmpfs", t[i].f, "")) perror("mount");
        T(w, t[i].st, syscall(SYS_statfs, D "/ne", &s) ? -1 : (long)s.f_flags);
        umount(D "/ne");
    }
    int p[2];
    if (pipe(p)) bad++;
    char l[64];
    struct statfs s = {0};
    snprintf(l, sizeof l, "/proc/self/fd/%d", p[0]);
    T("statfs of a pipe by /proc", 0, syscall(SYS_statfs, l, &s));
    type("a pipe", p[0], 0x50495045);
    type("a socket", socket(AF_UNIX, SOCK_STREAM, 0), 0x534f434b);
    type("an epoll", epoll_create1(0), 0x09041934);
    type("a pidfd", syscall(SYS_pidfd_open, getpid(), 0), 0x50494446);
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "id")) return geteuid() ? 11 : 10;
    setvbuf(stdout, 0, _IOLBF, 0);
    mkdir(D, 0755);
    private_ns();
    if (mount("t", D, "tmpfs", 0, "size=32m")) {
        printf("FAIL tmpfs: %s\n", strerror(errno));
        return 1;
    }
    const char *dirs[] = {D "/m", D "/ro", D "/w", D "/src", D "/ne"};
    for (int i = 0; i < 5; i++) mkdir(dirs[i], 0755);
    put(D "/src/f", "source\n");
    put(D "/m/f", "outside\n");
    put(D "/m/only-out", "out\n");
    copy_self(D "/src/prog");
    statfs_flags();
    int sk[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sk)) return 1;
    fflush(stdout);
    pid_t c = fork();
    if (!c) other(sk[1]);
    int ro = take(sk[0]), w = take(sk[0]), m = take(sk[0]);
    by_proc(c);
    by_fd(ro, w, m);
    landlock(ro, m);
    before();
    if (write(sk[0], "x", 1) != 1) bad++;
    waitpid(c, 0, 0);
    close(w);
    after(ro, m);
    watched();
    umount2(D, MNT_DETACH);
    printf("nsfd: %d failed\n", bad);
    return bad;
}
