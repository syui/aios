// 外から受けついだマウントを、ユーザーの namespace の中の人が外せない (Linux の MNT_LOCKED と has_locked_children) ことと、
// 読むだけのマウントを、上にかぶせてもすりぬけられないこと (開いたものは、開いたときのマウントのもの)
//   受けついだものは umount、MS_MOVE、pivot_root が EINVAL。その下にかくれたものを見せる bind (MS_REC なし) と open_tree も
//   MS_REC の写しは作れるが、写しの中の子は外せない (写しをまるごと外すのはよい)。自分でかぶせたものは外せる
//   読むだけのマウントの fd と cwd は、同じところや上の階にかぶせたあとも EROFS。noexec と nosuid の印も、開いたときのマウントのもの
// root で mntlocked (/tmp の下)。Linux と同じ答え。失敗した数を返す
// gcc -O2 -static -o mntlocked test/mntlocked.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define D "/tmp/mntlocked"
static int bad;
static void is(const char *what, long got, long want) {
    long r = got < 0 ? -errno : got;
    printf("%s %s: %ld%s%s\n", r == want ? "ok  " : "FAIL", what, r, r < 0 ? " " : "", r < 0 ? strerror(-r) : "");
    bad += r != want;
}
#define T(what, want, call) (errno = 0, is(what, (call), want))
#define DO(call) do { if ((call) < 0) { printf("FAIL line %d: %s\n", __LINE__, strerror(errno)); bad++; } } while (0)
#define HIDDEN(p) T("still hidden: " p, -ENOENT, access(D p, F_OK))
static long make(int d, const char *p) {
    int f = openat(d, p, O_WRONLY | O_CREAT, 0644);
    if (f < 0) return -1;
    close(f);
    return 0;
}
static long tmpfs(const char *p) { return mount("t", p, "tmpfs", 0, "size=1m"); }
static void put(const char *p, const char *s) {
    int f = open(p, O_WRONLY);
    if (f < 0 || write(f, s, strlen(s)) < 0) printf("FAIL %s: %s\n", p, strerror(errno)), bad++;
    close(f);
}
static void user_ns(int uid) {
    char m[32];
    DO(unshare(CLONE_NEWUSER | CLONE_NEWNS));
    put("/proc/self/setgroups", "deny");
    snprintf(m, sizeof m, "0 %d 1", uid);
    put("/proc/self/uid_map", m);
    put("/proc/self/gid_map", m);
}
// f を子で動かして、失敗した数を足す
static void in_child(void (*f)(void)) {
    fflush(stdout);
    pid_t c = fork();
    if (!c) {
        bad = 0;
        f();
        fflush(stdout);
        _exit(bad);
    }
    int s;
    waitpid(c, &s, 0);
    if (!WIFEXITED(s) || WEXITSTATUS(s)) bad += WIFEXITED(s) ? WEXITSTATUS(s) : 1;
}

// かくれているもの: /a/sub/secret の上に tmpfs
static void locked(void) {
    user_ns(0);
    HIDDEN("/a/sub/secret");
    T("umount", -EINVAL, umount(D "/a/sub"));
    T("umount -l", -EINVAL, umount2(D "/a/sub", MNT_DETACH));
    HIDDEN("/a/sub/secret");
    T("bind its parent", -EINVAL, mount(D "/a", D "/b", 0, MS_BIND, 0));
    HIDDEN("/b/sub/secret");
#ifdef SYS_open_tree
    T("open_tree its parent", -EINVAL, syscall(SYS_open_tree, AT_FDCWD, D "/a", 1 /* OPEN_TREE_CLONE */));
#endif
    T("bind itself", 0, mount(D "/a/sub", D "/b", 0, MS_BIND, 0));
    T("umount that copy", 0, umount(D "/b"));
    T("rbind its parent", 0, mount(D "/a", D "/b", 0, MS_BIND | MS_REC, 0));
    HIDDEN("/b/sub/secret");
    T("umount in the copy", -EINVAL, umount(D "/b/sub"));
    T("move out of the copy", -EINVAL, mount(D "/b/sub", D "/c", 0, MS_MOVE, 0));
    HIDDEN("/b/sub/secret");
    T("umount -l the copy", 0, umount2(D "/b", MNT_DETACH));
    T("move", -EINVAL, mount(D "/a/sub", D "/c", 0, MS_MOVE, 0));
    HIDDEN("/a/sub/secret");
    T("umount -l its parent", -EINVAL, umount2(D, MNT_DETACH));
    // 自分でかぶせたもの
    T("mount mine", 0, tmpfs(D "/c"));
    T("umount mine", 0, umount(D "/c"));
    T("cover it", 0, tmpfs(D "/a/sub"));
    T("umount the cover", 0, umount(D "/a/sub"));
    T("umount what was under the cover", -EINVAL, umount(D "/a/sub"));
    // 同じユーザーの namespace でもう 1 段: 外せないものは増えない
    DO(tmpfs(D "/c"));
    T("unshare again", 0, unshare(CLONE_NEWNS));
    T("umount mine there", 0, umount(D "/c"));
    T("umount the old there", -EINVAL, umount(D "/a/sub"));
    T("pivot_root to it", -EINVAL, syscall(SYS_pivot_root, D, D));
    HIDDEN("/a/sub/secret");
}

static long flags(int d, unsigned long mask) {
    struct statvfs s;
    return fstatvfs(d, &s) ? -1 : (long)(s.f_flag & mask);
}
// ro は読むだけで、nosuid、noexec の bind。もとの src はだれでも書ける
static void readonly(void) {
    const unsigned long all = ST_RDONLY | ST_NOSUID | ST_NOEXEC;
    DO(setgid(1000));
    DO(setuid(1000));
    DO(prctl(PR_SET_DUMPABLE, 1)); // /proc/self を自分のものに
    user_ns(1000);
    T("remount rw", -EPERM, mount(0, D "/ro", 0, MS_REMOUNT | MS_BIND, 0));
    int d = open(D "/ro", O_RDONLY | O_DIRECTORY), x = open(D "/ro/prog", O_PATH);
    DO(d);
    DO(chdir(D "/ro"));
    T("create", -EROFS, make(d, "x0"));
    T("cover it", 0, tmpfs(D "/ro"));
    T("create in the cover", 0, make(AT_FDCWD, D "/ro/mine"));
    T("create by the fd", -EROFS, make(d, "x1"));
    T("create in the cwd", -EROFS, make(AT_FDCWD, "x2"));
    T("chmod by the fd", -EROFS, fchmodat(d, "prog", 0700, 0));
    T("the flags by the fd", all, flags(d, all));
    T("cover above", 0, tmpfs(D));
    T("create by the fd", -EROFS, make(d, "x3"));
    T("create in the cwd", -EROFS, make(AT_FDCWD, "x4"));
    T("the name through ..", -ENOENT, make(d, "../ro/x5")); // .. は上の階にかぶせたものの中
    T("mkdir by the fd", -EROFS, mkdirat(d, "x6", 0755));
    T("unlink by the fd", -EROFS, unlinkat(d, "prog", 0));
    T("rename by the fd", -EROFS, renameat(d, "prog", d, "x7"));
    T("the flags by the fd", all, flags(d, all));
    char *a[] = {"prog", 0}, *e[] = {0};
    errno = 0;
    T("exec by the fd (noexec)", -EACCES, syscall(SYS_execveat, d, "prog", a, e, 0));
    T("exec the file (noexec)", -EACCES, syscall(SYS_execveat, x, "", a, e, AT_EMPTY_PATH));
    char p[64];
    snprintf(p, sizeof p, "/proc/self/fd/%d/x8", d);
    T("create through /proc/self/fd", -EROFS, make(AT_FDCWD, p));
    // 開いたもののマウントが、もう名前で見えないところへの bind
    DO(chdir("/"));
    snprintf(p, sizeof p, "/proc/self/fd/%d", d);
    DO(mkdir(D "/m", 0755));
    T("bind from the fd", 0, mount(p, D "/m", 0, MS_BIND, 0));
    T("create in that bind", -EROFS, make(AT_FDCWD, D "/m/x9"));
    T("remount that bind rw", -EPERM, mount(0, D "/m", 0, MS_REMOUNT | MS_BIND, 0));
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    if (argc == 1 && !strcmp(argv[0], "prog")) return 7;
    mkdir(D, 0755);
    DO(unshare(CLONE_NEWNS));
    DO(mount("none", "/", 0, MS_REC | MS_PRIVATE, 0));
    DO(tmpfs(D));
    DO(chmod(D, 0777));
    const char *dirs[] = {D "/a", D "/a/sub", D "/b", D "/c", D "/src", D "/ro"};
    for (unsigned i = 0; i < sizeof dirs / sizeof *dirs; i++) DO(mkdir(dirs[i], 0755));
    DO(make(AT_FDCWD, D "/a/sub/secret"));
    DO(tmpfs(D "/a/sub"));
    DO(chmod(D "/src", 0777));
    DO(make(AT_FDCWD, D "/src/prog"));
    DO(chown(D "/src/prog", 1000, 1000));
    DO(chmod(D "/src/prog", 0755));
    DO(mount(D "/src", D "/ro", 0, MS_BIND, 0));
    DO(mount(0, D "/ro", 0, MS_REMOUNT | MS_BIND | MS_RDONLY | MS_NOSUID | MS_NOEXEC, 0));
    puts("a locked mount:");
    in_child(locked);
    puts("a read-only one:");
    in_child(readonly);
    for (int i = 0; i < 10; i++) {
        char p[64];
        snprintf(p, sizeof p, D "/src/x%d", i);
        if (!access(p, F_OK)) printf("FAIL written: %s\n", p), bad++;
    }
    umount2(D, MNT_DETACH);
    rmdir(D);
    printf("mntlocked: %d failed\n", bad);
    return bad;
}
