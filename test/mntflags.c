// mount(2) の印と引数を見る順 (Linux の fs/namespace.c の path_mount): 古い印 (MS_MGC_VAL) は落とす、remount、bind、伝わり方、移す、
// 新しいマウントの順にどれか 1 つ。伝わり方はマウントの根だけで、1 つだけ。種類や、もとがなければ EINVAL、さわれない引数は EFAULT
// (使わないものでも)。root で、マウントの namespace を分けて
// gcc -O2 -static -o mntflags test/mntflags.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static int bad;
static void ok(const char *what, int good, int e) {
    printf(good ? "ok   %s\n" : "FAIL %s (errno %d: %s)\n", what, e, strerror(e));
    bad += !good;
}
#define BAD ((char *)1)
#define T(what, want, call) do { errno = 0; long r = call; int e = r < 0 ? errno : 0; ok(what, e == (want), e); } while (0)

static int same(const char *a, const char *b) {
    struct stat x, y;
    return !stat(a, &x) && !stat(b, &y) && x.st_dev == y.st_dev && x.st_ino == y.st_ino;
}
// /proc/self/mounts の、at の行のもと
static int source(const char *at, char *out) {
    char l[4096], s[1024], t[1024];
    FILE *f = fopen("/proc/self/mounts", "r");
    *out = 0;
    while (f && fgets(l, sizeof l, f))
        if (sscanf(l, "%1023s %1023s", s, t) == 2 && !strcmp(t, at)) strcpy(out, s);
    if (f) fclose(f);
    return *out != 0;
}
static long mnt(const char *s, const char *t, const char *ty, unsigned long fl, const char *d) { return syscall(SYS_mount, s, t, ty, fl, d); }

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (geteuid()) { printf("needs root\n"); return 0; }
    char b[64], s[1024], p[128], q[128];
    snprintf(b, sizeof b, "/tmp/mntflags.%d", getpid());
    if (unshare(CLONE_NEWNS)) { perror("unshare"); return 1; }
    mnt(0, "/", 0, MS_REC | MS_PRIVATE, 0);
    mkdir("/proc", 0755), mkdir("/tmp", 01777);
    if (access("/proc/self", F_OK)) mnt("proc", "/proc", "proc", 0, 0);
    mkdir(b, 0755);
    if (mnt("base", b, "tmpfs", 0, 0)) { perror("tmpfs"); return 1; }
    chdir(b);
    mkdir("src", 0755), mkdir("a", 0755), mkdir("b", 0755), mkdir("c", 0755), mkdir("d", 0755), mkdir("plain", 0755);

    snprintf(p, sizeof p, "%s/a", b);
    T("the old magic number: a new mount", 0, mnt("one", "a", "tmpfs", 0xc0ed0000, 0));
    ok("  it is mounted", source(p, s) && !strcmp(s, "one"), 0);
    umount("a");
    T("the old magic number: a bind", 0, mnt("src", "b", 0, 0xc0ed0000 | MS_BIND, 0));
    ok("  it is mounted", same("src", "b"), 0);
    umount("b");
    T("MS_BIND | MS_PRIVATE is a bind", 0, mnt("src", "b", 0, MS_BIND | MS_PRIVATE, 0));
    ok("  it is mounted", same("src", "b"), 0);
    umount("b");
    T("MS_BIND | MS_MOVE is a bind", 0, mnt("src", "b", 0, MS_BIND | MS_MOVE, 0));
    ok("  it is mounted", same("src", "b"), 0);
    T("MS_REMOUNT | MS_BIND | MS_PRIVATE is a remount", 0, mnt(0, "b", 0, MS_REMOUNT | MS_BIND | MS_PRIVATE | MS_RDONLY, 0));
    T("  it is read-only", EROFS, mkdir("b/x", 0755));
    umount("b");
    T("MS_NOUSER", EINVAL, mnt("x", "a", "tmpfs", 1ul << 31, 0));

    T("private: not a mount", EINVAL, mnt(0, "plain", 0, MS_PRIVATE, 0));
    T("private: a mount", 0, mnt(0, b, 0, MS_PRIVATE, 0));
    T("private and slave", EINVAL, mnt(0, b, 0, MS_PRIVATE | MS_SLAVE, 0));
    T("private with nosuid", EINVAL, mnt(0, b, 0, MS_PRIVATE | MS_NOSUID, 0));
    T("private, recursive and silent", 0, mnt(0, b, 0, MS_PRIVATE | MS_REC | MS_SILENT, 0));
    T("private: no such path", ENOENT, mnt(0, "none", 0, MS_PRIVATE, 0));

    T("no type", EINVAL, mnt("x", "a", 0, 0, 0));
    T("no such type", ENODEV, mnt("x", "a", "nosuchfs", 0, 0));
    T("bind: no source", EINVAL, mnt(0, "a", 0, MS_BIND, 0));
    T("bind: an empty source", EINVAL, mnt("", "a", 0, MS_BIND, 0));
    T("move: no source", EINVAL, mnt(0, "a", 0, MS_MOVE, 0));
    T("move: an empty source", EINVAL, mnt("", "a", 0, MS_MOVE, 0));
    T("a bad type pointer, even for a bind", EFAULT, mnt("src", "a", BAD, MS_BIND, 0));
    T("a bad source pointer, even for private", EFAULT, mnt(BAD, b, 0, MS_PRIVATE, 0));
    T("a bad data pointer, even for a bind", EFAULT, mnt("src", "a", 0, MS_BIND, BAD));
    T("a bad type pointer comes before the path", EFAULT, mnt("src", "none", BAD, 0, 0));
    T("a bad path pointer", EFAULT, mnt("src", BAD, "tmpfs", 0, 0));

    T("no source: a new mount", 0, mnt(0, "a", "tmpfs", 0, 0));
    ok("  its source is none", source(p, s) && !strcmp(s, "none"), 0);
    snprintf(q, sizeof q, "%s/c", b);
    T("move", 0, mnt("a", "c", 0, MS_MOVE, 0));
    ok("  it moved", !source(p, s) && source(q, s), 0);
    // data は、読めるところまで (1 ページまで): うしろがさわれなくてもよい
    long pg = sysconf(_SC_PAGESIZE);
    char *m = (char *)syscall(SYS_mmap, 0, 2 * pg, 3, 0x22, -1, 0);
    syscall(SYS_munmap, m + pg, pg);
    strcpy(m + pg - 10, "mode=0711");
    T("data that ends at the last byte", 0, mnt("x", "d", "tmpfs", 0, m + pg - 10));
    struct stat st;
    ok("  it was read", !stat("d", &st) && (st.st_mode & 07777) == 0711, st.st_mode);
    chdir("/");
    umount2(b, MNT_DETACH), rmdir(b);
    printf("mntflags: %d failed\n", bad);
    return bad != 0;
}
