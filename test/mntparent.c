// マウントが、どのマウントの上にあるか (Linux の mnt_parent): マウント先は、名前でも inode だけでもなく、(親のマウント, その中のディレクトリ)
//   bind (MS_REC なし) の先には、もとの下のマウントは見えない。bind の先にマウントしても、もとは変わらない。MS_REC なら写したものが見える
//   自分自身への bind のあとは、前の下のマウントは見えない (umount すると、また見える)
//   上の階にかぶせると、下の深いマウントは、中身も印 (読むだけ) も見えない。かくれたマウントは、名前では外せない
//   かぶせる前に開いた fd と cwd は、前のマウントの中のまま。mountinfo の親の番号も
//   はなれたマウント (open_tree の OPEN_TREE_CLONE)、MS_MOVE、namespace の写し、pivot_root のあとも同じ
// root で mntparent (/tmp の下)。Linux と同じ答え。失敗した数を返す
// gcc -O2 -static -o mntparent test/mntparent.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define D "/tmp/mntparent"
static int bad;
static void is(const char *what, long got, long want) {
    long r = got < 0 ? -errno : got;
    printf("%s %s: %ld%s%s\n", r == want ? "ok  " : "FAIL", what, r, r < 0 ? " " : "", r < 0 ? strerror(-r) : "");
    bad += r != want;
}
#define T(what, want, call) (errno = 0, is(what, (call), want))
#define THERE(p) T("there: " p, 0, access(D p, F_OK))
#define GONE(p) T("not there: " p, -ENOENT, access(D p, F_OK))
#define DO(call) do { if ((call) < 0) { printf("FAIL line %d: %s\n", __LINE__, strerror(errno)); bad++; } } while (0)
static long put(const char *p) {
    int f = open(p, O_WRONLY | O_CREAT, 0644);
    if (f < 0) return -1;
    close(f);
    return 0;
}
static long tmpfs(const char *p) { return mount("t", p, "tmpfs", 0, "size=1m"); }
static long bind_at(const char *a, const char *b, unsigned long f) { return mount(a, b, 0, MS_BIND | f, 0); }
static long ro(const char *p) { return mount(0, p, 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0); }

// mountinfo で、マウント先が at のもの (n 番め、0 から) の番号か親
static int info(const char *at, int n, int parent) {
    char line[1024], point[512];
    int id, up, r = -1;
    FILE *f = fopen("/proc/self/mountinfo", "r");
    while (f && fgets(line, sizeof line, f))
        if (sscanf(line, "%d %d %*s %*s %511s", &id, &up, point) == 3 && !strcmp(point, at) && n-- == 0) r = parent ? up : id;
    if (f) fclose(f);
    return r;
}

// a: 中に sub (そこに s をマウント: 中に over)。もとの sub の中は under
static void fresh(void) {
    umount2(D, MNT_DETACH);
    DO(tmpfs(D));
    const char *dirs[] = {"/a", "/a/sub", "/a/sub/deep", "/b", "/c", "/old"};
    for (int i = 0; i < 6; i++) {
        char p[256];
        snprintf(p, sizeof p, D "%s", dirs[i]);
        DO(mkdir(p, 0755));
    }
    DO(put(D "/a/sub/under"));
    DO(tmpfs(D "/a/sub"));
    DO(put(D "/a/sub/over"));
}

static void binds(void) {
    puts("-- bind elsewhere");
    fresh();
    DO(bind_at(D "/a", D "/b", 0));
    THERE("/a/sub/over");
    GONE("/a/sub/under");
    THERE("/b/sub/under");
    GONE("/b/sub/over");
    int d = open(D "/b", O_PATH | O_DIRECTORY);
    T("from an fd", 0, faccessat(d, "sub/under", F_OK, 0));
    close(d);
    DO(put(D "/b/sub/new"));
    GONE("/a/sub/new");
    T("rmdir under another's mount", -EBUSY, rmdir(D "/b/sub"));
    puts("-- mount on the bind");
    DO(tmpfs(D "/b/sub"));
    DO(put(D "/b/sub/over2"));
    GONE("/a/sub/over2");
    THERE("/a/sub/over");
    DO(umount(D "/a/sub"));
    THERE("/a/sub/under");
    THERE("/a/sub/new");
    THERE("/b/sub/over2");
    DO(umount(D "/b/sub"));
    THERE("/b/sub/new");
    puts("-- recursive");
    fresh();
    DO(bind_at(D "/a", D "/b", MS_REC));
    THERE("/b/sub/over");
    GONE("/b/sub/under");
    DO(ro(D "/b/sub"));
    T("write in the copy, made read-only", -EROFS, put(D "/b/sub/x"));
    T("write in the first", 0, put(D "/a/sub/x"));
    DO(umount(D "/a/sub"));
    THERE("/b/sub/over");
    THERE("/a/sub/under");
}

static void self(void) {
    puts("-- bind on itself");
    fresh();
    int d = open(D "/a", O_PATH | O_DIRECTORY), s = info(D "/a/sub", 0, 0);
    DO(bind_at(D "/a", D "/a", 0));
    THERE("/a/sub/under");
    GONE("/a/sub/over");
    T("from an fd from before", 0, faccessat(d, "sub/over", F_OK, 0));
    T("umount what is not a mount there", -EINVAL, umount(D "/a/sub"));
    T("its parent is not the new one", 1, info(D "/a/sub", 0, 1) != info(D "/a", 0, 0));
    DO(tmpfs(D "/a/sub"));
    T("the parent of a new one is", 1, info(D "/a/sub", 1, 1) == info(D "/a", 0, 0));
    DO(put(D "/a/sub/third"));
    T("the fd from before", -ENOENT, faccessat(d, "sub/third", F_OK, 0));
    T("umount the bind (something is on it)", -EBUSY, umount(D "/a"));
    DO(umount(D "/a/sub"));
    THERE("/a/sub/under");
    DO(umount(D "/a"));
    THERE("/a/sub/over");
    T("the first is the same mount", 1, info(D "/a/sub", 0, 0) == s);
    close(d);
    puts("-- bind on itself, recursive");
    DO(bind_at(D "/a", D "/a", MS_REC));
    THERE("/a/sub/over");
    DO(ro(D "/a/sub"));
    T("write in the copy, made read-only", -EROFS, put(D "/a/sub/x"));
    DO(umount2(D "/a", MNT_DETACH));
    T("write in the first", 0, put(D "/a/sub/x"));
}

static void cover(void) {
    puts("-- cover the upper directory");
    fresh();
    DO(ro(D "/a/sub"));
    int d = open(D "/a/sub", O_RDONLY | O_DIRECTORY), up = open(D "/a", O_RDONLY | O_DIRECTORY);
    DO(chdir(D "/a"));
    DO(tmpfs(D "/a"));
    DO(mkdir(D "/a/sub", 0755));
    GONE("/a/sub/over");
    T("write under the same name (the old one is read-only)", 0, put(D "/a/sub/x"));
    T("write in the hidden one", -EROFS, openat(d, "x", O_WRONLY | O_CREAT, 0644));
    T("from the fd of the hidden directory", 0, faccessat(up, "sub/over", F_OK, 0));
    T("write by it", -EROFS, openat(up, "sub/x", O_WRONLY | O_CREAT, 0644));
    T("from the cwd", 0, access("sub/over", F_OK));
    T("the cwd is not the new one", -ENOENT, access("sub/x", F_OK));
    T("write in the directory below, writable", 0, mkdirat(up, "made", 0755));
    GONE("/a/made");
    DO(ro(D "/a"));
    T("the cover is read-only", -EROFS, put(D "/a/y"));
    T("the hidden directory is not", 0, unlinkat(up, "made", AT_REMOVEDIR));
    T("the hidden one can't be unmounted by its name", -EINVAL, umount(D "/a/sub"));
    DO(chdir("/"));
    close(d);
    close(up);
    DO(umount(D "/a"));
    THERE("/a/sub/over");
}

static void copies(void) {
    puts("-- a detached copy");
    fresh();
    DO(bind_at(D "/a", D "/a", 0));
    int t = syscall(428, AT_FDCWD, D "/a", 1 | O_CLOEXEC | AT_RECURSIVE); // OPEN_TREE_CLONE
    DO(t);
    T("the hidden mount is not in it", 0, faccessat(t, "sub/under", F_OK, 0));
    T("move_mount", 0, syscall(429, t, "", AT_FDCWD, D "/c", 4)); // MOVE_MOUNT_F_EMPTY_PATH
    THERE("/c/sub/under");
    close(t);
    puts("-- move");
    DO(mount("none", D "/a", 0, MS_PRIVATE, 0));
    DO(mount(D "/a", D "/b", 0, MS_MOVE, 0));
    THERE("/b/sub/under");
    THERE("/a/sub/over");
    DO(tmpfs(D "/b/sub"));
    DO(mount(D "/b", D "/old", 0, MS_MOVE, 0));
    THERE("/b");
    GONE("/b/sub");
    THERE("/old/sub");
    GONE("/old/sub/under");
    THERE("/a/sub/over");
    puts("-- a copy of the namespace");
    fresh();
    DO(ro(D "/a/sub"));
    DO(tmpfs(D "/a"));
    DO(mkdir(D "/a/sub", 0755));
    fflush(stdout);
    pid_t c = fork();
    if (!c) {
        bad = 0;
        DO(unshare(CLONE_NEWNS));
        GONE("/a/sub/over");
        T("write in the new one", 0, put(D "/a/sub/x"));
        DO(umount(D "/a"));
        THERE("/a/sub/over");
        T("write in the one below", -EROFS, put(D "/a/sub/x"));
        fflush(stdout);
        _exit(bad);
    }
    int s = 0;
    waitpid(c, &s, 0);
    bad += WIFEXITED(s) ? WEXITSTATUS(s) : 1;
    THERE("/a/sub/x");
}

// コンテナの道具の順: 根を自分に bind して、中にマウントし、pivot_root(".", ".") して、もとの根を外す
static void pivot(void) {
    puts("-- pivot_root");
    fresh();
    fflush(stdout);
    pid_t c = fork();
    if (!c) {
        bad = 0;
        DO(unshare(CLONE_NEWNS));
        DO(bind_at(D "/a", D "/a", 0));
        DO(tmpfs(D "/a/sub/deep"));
        DO(put(D "/a/sub/deep/in"));
        DO(bind_at(D "/a/sub/deep", D "/a/sub/deep", 0));
        DO(ro(D "/a/sub/deep"));
        DO(chdir(D "/a"));
        int old = open("/", O_PATH | O_DIRECTORY);
        T("pivot_root(., .)", 0, syscall(SYS_pivot_root, ".", "."));
        T("the new root by the cwd", 0, access("sub/under", F_OK));
        T("the old root by an fd", 0, faccessat(old, "tmp/mntparent/b", F_OK, 0));
        DO(fchdir(old));
        T("umount the old root", 0, umount2(".", MNT_DETACH));
        DO(chdir("/"));
        T("the new root", 0, access("/sub/under", F_OK));
        T("its mount", 0, access("/sub/deep/in", F_OK));
        T("write in it", -EROFS, put("/sub/deep/x"));
        T("write beside it", 0, put("/sub/x"));
        T("umount it, and the one below", 0, umount("/sub/deep") ? -1 : umount("/sub/deep"));
        T("then the plain directory", 0, put("/sub/deep/x"));
        fflush(stdout);
        _exit(bad);
    }
    int s = 0;
    waitpid(c, &s, 0);
    bad += WIFEXITED(s) ? WEXITSTATUS(s) : 1;
}

int main(void) {
    setvbuf(stdout, 0, _IOLBF, 0);
    mkdir(D, 0755);
    if (unshare(CLONE_NEWNS) || mount("none", "/", 0, MS_REC | MS_PRIVATE, 0)) {
        printf("FAIL unshare: %s\n", strerror(errno));
        return 1;
    }
    binds();
    self();
    cover();
    copies();
    pivot();
    umount2(D, MNT_DETACH);
    printf("mntparent: %d failed\n", bad);
    return bad;
}
