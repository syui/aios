// マウントと rename / rmdir / unlink (Linux はマウント先と bind のもとを dentry で持つ):
//   マウント先そのものの rename (元も先も、入れかえも)、rmdir、unlink は EBUSY
//   上のディレクトリの名前を変えると、マウントもついていく (/proc/self/mountinfo の場所、読むだけの印、中の cwd と fd の名前)
//   bind のもとのディレクトリの名前を変えると、mountinfo の 4 つめ (そのファイルシステムのどこか) が変わる。bind の中の
//   cwd と fd の名前は変わらない。もとの中のファイルの名前を変えると、bind の側の fd の名前も変わる
//   ほかの mount の namespace のプロセスの cwd と、そこでのマウント
//   マウントを動かす (MS_MOVE、pivot_root) と、中の cwd と fd と maps の名前もついていく
// root (か unshare -rm) で、mvmount [DIR...] (なければ /tmp) の下。Linux と同じ答え。失敗した数を返す
// gcc -O2 -static -o mvmount test/mvmount.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef RENAME_EXCHANGE
#define RENAME_EXCHANGE 2
#endif
static int bad;
static char top[256];
static void yes(const char *what, int ok) {
    printf("%s %s\n", ok ? "ok  " : "FAIL", what);
    bad += !ok;
}
static void is(const char *what, long got, long want) {
    long r = got < 0 ? -errno : got;
    int ok = r == want;
    printf("%s %s: %ld%s%s\n", ok ? "ok  " : "FAIL", what, r, r < 0 ? " " : "", r < 0 ? strerror(-r) : "");
    bad += !ok;
}
#define T(what, want, call) (errno = 0, is(what, (call), want))
static void name(const char *what, const char *got, const char *want) {
    char w[512];
    snprintf(w, sizeof w, "%s/%s", top, want);
    int ok = !strcmp(got, w);
    printf("%s %s: %s\n", ok ? "ok  " : "FAIL", what, strncmp(got, top, strlen(top)) ? got : got + strlen(top) + 1);
    bad += !ok;
}
static const char *link_of(const char *p) {
    static char l[4096];
    ssize_t n = readlink(p, l, sizeof l - 1);
    l[n < 0 ? 0 : n] = 0;
    return l;
}
static const char *fd_name(int fd) {
    char p[64];
    snprintf(p, sizeof p, "/proc/self/fd/%d", fd);
    return link_of(p);
}
// mountinfo で、マウント先が top/at のものの 4 つめ (終わりの部分が root か) と印
static int mounted(const char *at, const char *root, const char *opt) {
    FILE *f = fopen("/proc/self/mountinfo", "r");
    char line[4096], want[512], r[1024], t[1024], o[256];
    snprintf(want, sizeof want, "%s/%s", top, at);
    int ok = 0;
    while (fgets(line, sizeof line, f))
        if (sscanf(line, "%*s %*s %*s %1023s %1023s %255s", r, t, o) == 3 && !strcmp(t, want)) {
            size_t a = strlen(r), b = strlen(root);
            ok = a >= b && !strcmp(r + a - b, root) && !strncmp(o, opt, strlen(opt));
            if (!ok) printf("     %s", line);
        }
    fclose(f);
    return ok;
}
#define DO(e) do { if (e) { printf("FAIL line %d: %s: %s\n", __LINE__, #e, strerror(errno)); bad++; } } while (0)
static int touch(const char *p) {
    int fd = open(p, O_CREAT | O_RDWR, 0644);
    if (fd >= 0) close(fd);
    return fd < 0;
}

static void in(const char *where) {
    snprintf(top, sizeof top, "%s/mvmountXXXXXX", where);
    if (!mkdtemp(top) || chdir(top)) {
        perror(top);
        exit(2);
    }
    printf("-- %s\n", where);
    char b[4096];
    // マウント先そのもの
    DO(mkdir("a", 0755) || mkdir("a/m", 0755) || mkdir("a/n", 0755) || touch("a/f") || touch("a/g"));
    DO(mount("t", "a/m", "tmpfs", 0, 0));
    DO(mount("a/g", "a/f", 0, MS_BIND, 0));
    T("rename a mount point", -EBUSY, rename("a/m", "a/x"));
    T("rename over a mount point", -EBUSY, rename("a/n", "a/m"));
    T("exchange with a mount point", -EBUSY, syscall(SYS_renameat2, AT_FDCWD, "a/n", AT_FDCWD, "a/m", RENAME_EXCHANGE));
    T("rmdir a mount point", -EBUSY, rmdir("a/m"));
    T("rename a file mount point", -EBUSY, rename("a/f", "a/x"));
    T("rename over a file mount point", -EBUSY, rename("a/g", "a/f"));
    T("unlink a file mount point", -EBUSY, unlink("a/f"));
    // 同じ inode のほかの名前はマウント先ではない
    DO(umount("a/f") || link("a/f", "a/f2") || mount("a/g", "a/f", 0, MS_BIND, 0));
    T("unlink another name of it", 0, unlink("a/f2"));
    DO(umount("a/f"));

    // 上のディレクトリの名前: 読むだけの印のあるマウント
    DO(mkdir("a/m/in", 0755) || touch("a/m/in/file"));
    int d = open("a/m/in", O_RDONLY | O_DIRECTORY), f = open("a/m/in/file", O_RDONLY);
    DO(chdir("a/m/in"));
    snprintf(b, sizeof b, "%s/a/m", top);
    DO(mount(0, b, 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0));
    snprintf(b, sizeof b, "%s/a", top);
    char to[512];
    snprintf(to, sizeof to, "%s/b", top);
    T("rename the directory above", 0, rename(b, to));
    yes("the mount follows", mounted("b/m", "/", "ro"));
    name("getcwd in it", getcwd(b, sizeof b) ?: strerror(errno), "b/m/in");
    name("a directory's fd in it", fd_name(d), "b/m/in");
    name("a file's fd in it", fd_name(f), "b/m/in/file");
    T("still read only", -EROFS, openat(AT_FDCWD, "new", O_CREAT | O_RDWR, 0644));
    T("still read only from the fd", -EROFS, openat(d, "new", O_CREAT | O_RDWR, 0644));
    T("still read only from the top", -EROFS, mkdir("../../../b/m/d", 0755));
    // 前の名前に作りなおしたディレクトリは、マウントとはかかわりがない
    DO(chdir(top));
    T("make the old name again", 0, mkdir("a", 0755) || mkdir("a/m", 0755));
    T("write there", 0, touch("a/m/x"));
    T("and remove it", 0, unlink("a/m/x") || rmdir("a/m") || rmdir("a"));
    DO(close(d) || close(f));
    T("umount by the new name", 0, umount("b/m"));

    // bind のもと
    DO(mkdir("src", 0755) || mkdir("src/sub", 0755) || touch("src/sub/one") || mkdir("at", 0755) || mount("src/sub", "at", 0, MS_BIND, 0));
    d = open("at", O_RDONLY | O_DIRECTORY), f = open("at/one", O_RDONLY);
    int g = open("src/sub/one", O_RDONLY);
    DO(chdir("at"));
    snprintf(b, sizeof b, "%s/src", top);
    snprintf(to, sizeof to, "%s/src2", top);
    T("rename the directory above a bind's source", 0, rename(b, to));
    yes("its place in the file system", mounted("at", "/src2/sub", "rw"));
    snprintf(b, sizeof b, "%s/src2/sub", top);
    snprintf(to, sizeof to, "%s/src2/sub2", top);
    T("rename a bind's source", 0, rename(b, to));
    yes("its place", mounted("at", "/src2/sub2", "rw"));
    name("getcwd in the bind", getcwd(b, sizeof b) ?: strerror(errno), "at");
    name("a fd in the bind", fd_name(f), "at/one");
    name("a fd in the source", fd_name(g), "src2/sub2/one");
    DO(chdir(top));
    T("rename a file in the source", 0, rename("src2/sub2/one", "src2/sub2/two"));
    name("the fd in the bind", fd_name(f), "at/two");
    name("the fd in the source", fd_name(g), "src2/sub2/two");
    T("rename it in the bind", 0, rename("at/two", "at/three"));
    name("the fd in the bind", fd_name(f), "at/three");
    name("the fd in the source", fd_name(g), "src2/sub2/three");
    close(d), close(f), close(g);
    DO(umount("at"));

    // ほかの namespace のプロセス
    DO(mkdir("p", 0755) || mkdir("p/q", 0755) || mkdir("p/mnt", 0755));
    int up[2], down[2];
    DO(pipe(up) || pipe(down));
    pid_t c = fork();
    if (!c) {
        char x;
        bad = 0;
        DO(unshare(CLONE_NEWNS) || mount("t", "p/mnt", "tmpfs", 0, 0) || chdir("p/q"));
        (void)!write(up[1], "x", 1);
        (void)!read(down[0], &x, 1);
        name("another namespace: getcwd", getcwd(b, sizeof b) ?: strerror(errno), "r/q");
        yes("another namespace: its mount", mounted("r/mnt", "/", "rw"));
        T("another namespace: make", 0, mkdir("made", 0755));
        _exit(bad);
    }
    char x;
    (void)!read(up[0], &x, 1);
    T("rename it here", 0, rename("p", "r"));
    DO(mkdir("p", 0755) || mkdir("p/q", 0755));
    (void)!write(down[1], "x", 1);
    int s;
    waitpid(c, &s, 0);
    bad += WIFEXITED(s) ? WEXITSTATUS(s) : 1;
    yes("made in the renamed one", !access("r/q/made", F_OK) && access("p/q/made", F_OK));

    DO(chdir("/"));
    snprintf(b, sizeof b, "rm -rf %s", top);
    (void)!system(b);
}

static int in_maps(const char *path) {
    FILE *f = fopen("/proc/self/maps", "r");
    char line[4096];
    int n = 0;
    while (f && fgets(line, sizeof line, f)) {
        char *q = strchr(line, '/');
        if (q) q[strcspn(q, "\n")] = 0;
        n += q && !strcmp(q, path);
    }
    if (f) fclose(f);
    return n;
}

static void moves(void) {
    snprintf(top, sizeof top, "/tmp/mvmountXXXXXX");
    if (!mkdtemp(top) || chdir(top)) {
        perror(top);
        exit(2);
    }
    char b[4096], c[512];
    puts("-- MS_MOVE");
    DO(mkdir("a", 0755) || mkdir("b", 0755));
    int under = open("a", O_RDONLY | O_DIRECTORY);
    DO(mount("t", "a", "tmpfs", 0, 0) || mkdir("a/d", 0755) || touch("a/d/f") || truncate("a/d/f", 1));
    int root = open("a", O_RDONLY | O_DIRECTORY), f = open("a/d/f", O_RDONLY);
    void *m = mmap(0, 4096, PROT_READ, MAP_PRIVATE, f, 0);
    DO(m == MAP_FAILED);
    DO(chdir("a/d"));
    snprintf(b, sizeof b, "%s/a", top);
    snprintf(c, sizeof c, "%s/b", top);
    T("move the mount", 0, mount(b, c, 0, MS_MOVE, 0));
    name("the directory under it", fd_name(under), "a");
    name("its root", fd_name(root), "b");
    name("a file in it", fd_name(f), "b/d/f");
    name("getcwd", getcwd(b, sizeof b) ? b : "", "b/d");
    snprintf(b, sizeof b, "%s/b/d/f", top);
    yes("maps", in_maps(b) == 1);
    munmap(m, 4096);
    close(under), close(root), close(f);
    DO(chdir(top) || umount("b"));

    puts("-- pivot_root");
    DO(mount("t", "a", "tmpfs", 0, 0) || mkdir("a/proc", 0755) || mkdir("a/new", 0755) || mkdir("a/d", 0755));
    DO(mount("/proc", "a/proc", 0, MS_BIND | MS_REC, 0) || mount("t", "a/new", "tmpfs", 0, 0));
    DO(mkdir("a/new/old", 0755) || mkdir("a/new/proc", 0755) || touch("a/new/f"));
    DO(mount("/proc", "a/new/proc", 0, MS_BIND | MS_REC, 0));
    pid_t p = fork();
    if (!p) {
        DO(unshare(CLONE_NEWNS) || chroot("a") || chdir("/new"));
        int r = open("/", O_RDONLY | O_DIRECTORY), d = open("/d", O_RDONLY | O_DIRECTORY), n = open("/new", O_RDONLY | O_DIRECTORY);
        int g = open("/new/f", O_RDONLY);
        top[0] = 0;
        T("pivot_root", 0, syscall(SYS_pivot_root, ".", "old"));
        name("the old root", fd_name(r), "old");
        name("a directory in it", fd_name(d), "old/d");
        yes("the new root", !strcmp(fd_name(n), "/"));
        name("a file in it", fd_name(g), "f");
        yes("getcwd", getcwd(b, sizeof b) && !strcmp(b, "/"));
        T("fchdir to the old one", 0, fchdir(d));
        name("getcwd", getcwd(b, sizeof b) ? b : "", "old/d");
        T("fchdir to its root", 0, fchdir(r));
        name("getcwd", getcwd(b, sizeof b) ? b : "", "old");
        _exit(bad);
    }
    int s;
    waitpid(p, &s, 0);
    bad = WIFEXITED(s) ? WEXITSTATUS(s) : bad + 1;
    DO(umount2("a", MNT_DETACH) || chdir("/"));
    snprintf(b, sizeof b, "rm -rf %s", top);
    (void)!system(b);
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (unshare(CLONE_NEWNS) || mount(0, "/", 0, MS_REC | MS_PRIVATE, 0)) {
        perror("unshare");
        return 2;
    }
    for (int i = 1; i < argc; i++) in(argv[i]);
    if (argc < 2) in("/tmp");
    moves();
    printf("mvmount: %d failed\n", bad);
    return bad != 0;
}
