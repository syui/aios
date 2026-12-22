// 特権のない人が (自分のユーザーの namespace か、aios では no_new_privs だけで) 作ったマウントから、装置やほかの人の権利に
// 手が届かないか (root で始めて uid 1000 になる):
//   FUSE のサーバーが言う装置のノードは開けない (EACCES。bind、付けなおし、open_tree の写しでも)、もとの /dev/null の bind と
//   devpts は開ける、受けついだ nodev / nosuid / 読むだけは外せず bind にもつく、ブロック装置の上のファイルシステムは EPERM
// root の作ったものは前のまま (自分のマウントの namespace の tmpfs の装置は開ける)。Linux でも同じ答え (no_new_privs だけの
// 分は、Linux では unshare が EPERM なので飛ばす)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>

enum { LOOKUP = 1, FORGET = 2, GETATTR = 3, OPEN = 14, READ = 15, RELEASE = 18, FLUSH = 25, INIT = 26, INTERRUPT = 36, BATCH_FORGET = 42 };
struct in_h { uint32_t len, op; uint64_t unique, nodeid; uint32_t uid, gid, pid, pad; };
struct out_h { uint32_t len; int32_t error; uint64_t unique; };
struct fattr { uint64_t ino, size, blocks, atime, mtime, ctime; uint32_t ansec, mnsec, cnsec, mode, nlink, uid, gid, rdev, blksize, flags; };
struct mattr { uint64_t set, clr, prop, userns; };

static int *bad, dev;
static const char *who;

static void ok(int c, const char *what) {
    printf("%s %s: %s (errno %d)\n", c ? "ok  " : "FAIL", who, what, errno);
    *bad += !c;
}

static void answer(uint64_t unique, int err, const void *d, size_t n) {
    char b[1024];
    struct out_h h = {sizeof h + n, err, unique};
    memcpy(b, &h, sizeof h);
    if (n) memcpy(b + sizeof h, d, n);
    (void)!write(dev, b, h.len);
}

// 1 根、2 zero (文字の装置 1:5)、3 disk (ブロックの装置)、4 ふつうのファイル
static unsigned disk;
static void attr_of(struct fattr *a, uint64_t id) {
    memset(a, 0, sizeof *a);
    a->ino = id;
    a->mode = id == 1 ? S_IFDIR | 0755 : id == 2 ? S_IFCHR | 0666 : id == 3 ? S_IFBLK | 0666 : S_IFREG | 0666;
    a->nlink = 1;
    a->rdev = id == 2 ? makedev(1, 5) : id == 3 ? disk : 0;
    a->blksize = 4096;
}

static void *serve(void *x) {
    static char b[(1 << 17) + 4096];
    for (;;) {
        ssize_t n = read(dev, b, sizeof b);
        if (n < 0) {
            if (errno == EINTR || errno == ENOENT || errno == EAGAIN) continue;
            return 0;
        }
        struct in_h *h = (void *)b;
        char *name = (char *)(h + 1);
        struct { uint64_t nodeid, gen, ev, av; uint32_t en, an; struct fattr a; } e;
        struct { uint64_t av; uint32_t an, pad; struct fattr a; } g;
        struct { uint64_t fh; uint32_t flags, pad; } o = {1, 0, 0};
        switch (h->op) {
        case INIT: {
            uint32_t r[16] = {7, 31, 0x20000, 0, 0, 0x20000, 0};
            answer(h->unique, 0, r, 64);
            break;
        }
        case LOOKUP: {
            int id = !strcmp(name, "zero") ? 2 : !strcmp(name, "disk") ? 3 : !strcmp(name, "file") ? 4 : 0;
            memset(&e, 0, sizeof e);
            e.nodeid = id; e.gen = 1; e.ev = e.av = 1000;
            attr_of(&e.a, id);
            answer(h->unique, id ? 0 : -ENOENT, &e, id ? sizeof e : 0);
            break;
        }
        case GETATTR:
            memset(&g, 0, sizeof g);
            g.av = 1000;
            attr_of(&g.a, h->nodeid);
            answer(h->unique, 0, &g, sizeof g);
            break;
        case OPEN: answer(h->unique, 0, &o, sizeof o); break;
        case READ: case RELEASE: case FLUSH: answer(h->unique, 0, 0, 0); break;
        case FORGET: case BATCH_FORGET: case INTERRUPT: break;
        default: answer(h->unique, -ENOSYS, 0, 0);
        }
    }
}

static int put(const char *path, const char *s) {
    int f = open(path, O_WRONLY), r = f < 0 ? -1 : write(f, s, strlen(s)) == (ssize_t)strlen(s) ? 0 : -1;
    if (f >= 0) close(f);
    return r;
}

static int opens(const char *dir, const char *name, int flags) {
    char p[200];
    snprintf(p, sizeof p, "%s/%s", dir, name);
    int f = open(p, flags);
    if (f >= 0) close(f);
    return f >= 0;
}

// dir の中の装置が開けないか
static void closed(const char *dir, const char *what) {
    char t[200];
    int z = opens(dir, "zero", O_RDONLY), e = errno;
    snprintf(t, sizeof t, "a character device from a FUSE server does not open (%s)", what);
    errno = e;
    ok(!z && e == EACCES, t);
    int d = opens(dir, "disk", O_RDONLY);
    e = errno;
    snprintf(t, sizeof t, "nor does a disk (%s)", what);
    ok(!d && e == EACCES, t);
}

static int setattr(int fd, const char *path, uint64_t set, uint64_t clr, int flags) {
    struct mattr a = {set, clr, 0, 0};
    return syscall(442, fd, path, flags, &a, sizeof a);
}

static void inside(const char *d) {
    char a[200], b[200], c[200], p[200], opt[200];
    // はじめにマウントの表を分けるときの、伝わり方を切る
    mount(0, "/", 0, MS_REC | MS_PRIVATE, 0);
    ok(!mount("t", d, "tmpfs", 0, ""), "mount a tmpfs");
    snprintf(a, sizeof a, "%s/a", d);
    snprintf(b, sizeof b, "%s/b", d);
    snprintf(c, sizeof c, "%s/c", d);
    mkdir(a, 0755);
    mkdir(b, 0755);
    mkdir(c, 0755);
    dev = open("/dev/fuse", O_RDWR | O_CLOEXEC);
    snprintf(opt, sizeof opt, "fd=%d,rootmode=40000,user_id=%d,group_id=%d", dev, getuid(), getgid());
    int m = mount("usermount", a, "fuse", 0, opt);
    ok(dev >= 0 && !m, "mount a FUSE server");
    if (m) return;
    pthread_t t;
    pthread_create(&t, 0, serve, 0);
    struct stat st;
    snprintf(p, sizeof p, "%s/zero", a);
    ok(!stat(p, &st) && st.st_rdev == makedev(1, 5), "its device is seen");
    ok(opens(a, "file", O_RDONLY), "its file opens");
    closed(a, "as mounted");
    ok(!mount(0, a, 0, MS_REMOUNT | MS_BIND, 0), "remount it with no flags");
    closed(a, "after a remount");
    ok(!mount(a, b, 0, MS_BIND, 0), "bind it");
    closed(b, "after a bind");
    int tree = syscall(428, AT_FDCWD, a, 1 | O_CLOEXEC);
    if (tree >= 0) {
        setattr(tree, "", 0, 2 | 4, 0x1000);
        ok(!syscall(429, tree, "", AT_FDCWD, c, 4), "clone it with open_tree");
        closed(c, "after open_tree and move_mount");
    }
    // 外の装置の bind と、devpts は使える
    snprintf(p, sizeof p, "%s/null", d);
    close(open(p, O_CREAT | O_WRONLY, 0644));
    ok(!mount("/dev/null", p, 0, MS_BIND, 0) && opens(d, "null", O_RDWR), "a bind of the outer /dev/null opens");
    snprintf(p, sizeof p, "%s/pts", d);
    mkdir(p, 0755);
    ok(!mount("devpts", p, "devpts", 0, "newinstance,ptmxmode=0666") && opens(p, "ptmx", O_RDWR | O_NOCTTY), "a new devpts gives terminals");
    // 装置の上のものと、特権のいるもの
    snprintf(p, sizeof p, "%s/m", d);
    mkdir(p, 0755);
    const char *fs[] = {"vfat", "fuseblk", "securityfs", "efivarfs", "fusectl"};
    for (int i = 0; i < 5; i++) {
        char w[100];
        snprintf(opt, sizeof opt, "fd=%d,rootmode=40000,user_id=0,group_id=0", dev);
        errno = 0;
        int r = mount(i < 2 ? "/tmp/usermount.disk" : "x", p, fs[i], 0, i == 1 ? opt : "");
        snprintf(w, sizeof w, "%s does not mount", fs[i]);
        ok(r && (errno == EPERM || errno == ENODEV), w);
    }
    // 受けついだ印
    const char *in = "/tmp/usermount.in";
    ok(mount(0, in, 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0) && errno == EPERM, "inherited nosuid,nodev,noexec cannot be dropped");
    ok(mount(0, in, 0, MS_REMOUNT | MS_BIND | MS_NOSUID | MS_NODEV | MS_NOEXEC, 0) && errno == EPERM, "nor can read-only");
    ok(setattr(AT_FDCWD, in, 0, 4, 0) && errno == EPERM, "nor with mount_setattr");
    ok(setattr(AT_FDCWD, in, 0x10, 0x70, 0) && errno == EPERM, "nor atime");
    ok(!mount(0, in, 0, MS_REMOUNT | MS_BIND | MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC, 0), "a remount that keeps them works");
    snprintf(p, sizeof p, "%s/e", d);
    mkdir(p, 0755);
    ok(!mount(in, p, 0, MS_BIND, 0), "bind it");
    ok(mount(0, p, 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0) && errno == EPERM, "the bind keeps the locks");
    ok(!opens(p, "zero", O_RDONLY) && errno == EACCES, "a device in it does not open");
    snprintf(p, sizeof p, "%s/e/new", d);
    ok(open(p, O_CREAT | O_WRONLY, 0644) < 0 && errno == EROFS, "the bind is read-only too");
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    bad = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (geteuid()) {
        printf("ok   needs root\n");
        return 0;
    }
    struct stat st;
    const char *disks[] = {"/dev/vda", "/dev/nvme0n1", "/dev/sda", "/dev/loop0"};
    for (int i = 0; i < 4 && !disk; i++)
        if (!stat(disks[i], &st)) disk = st.st_rdev;
    if (!disk) disk = makedev(7, 0);
    // だれでも開ける名前のディスク: 開けないのは装置だから
    mknod("/tmp/usermount.disk", S_IFBLK | 0666, disk);
    chmod("/tmp/usermount.disk", 0666);
    mkdir("/tmp/usermount.in", 0755);
    mount("t", "/tmp/usermount.in", "tmpfs", 0, "mode=0777");
    mknod("/tmp/usermount.in/zero", S_IFCHR | 0666, makedev(1, 5));
    chmod("/tmp/usermount.in/zero", 0666);
    mount(0, "/tmp/usermount.in", 0, MS_REMOUNT | MS_BIND | MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC, 0);

    for (int user = 0; user < 2; user++) {
        who = user ? "user namespace" : "no_new_privs";
        char d[100];
        snprintf(d, sizeof d, "/tmp/usermount.%d", user);
        mkdir(d, 0755);
        chown(d, 1000, 1000);
        pid_t k = fork();
        if (!k) {
            setgroups(0, 0);
            (void)!setgid(1000);
            (void)!setuid(1000);
            prctl(PR_SET_DUMPABLE, 1);
            if (user) {
                if (unshare(CLONE_NEWUSER | CLONE_NEWNS)) {
                    printf("ok   %s: not allowed here\n", who);
                    _exit(0);
                }
                put("/proc/self/setgroups", "deny");
                put("/proc/self/uid_map", "0 1000 1");
                put("/proc/self/gid_map", "0 1000 1");
            } else {
                prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
                if (unshare(CLONE_NEWNS)) {
                    printf("ok   %s: not allowed here\n", who);
                    _exit(0);
                }
            }
            inside(d);
            fflush(stdout);
            _exit(0);
        }
        int s;
        waitpid(k, &s, 0);
        who = "end";
        errno = 0;
        ok(WIFEXITED(s) && !WEXITSTATUS(s), "the child ends");
        rmdir(d);
    }
    // root が自分のマウントの namespace で作ったもの
    who = "root";
    pid_t k = fork();
    if (!k) {
        ok(!unshare(CLONE_NEWNS), "unshare");
        mount(0, "/", 0, MS_REC | MS_PRIVATE, 0);
        ok(!mount(0, "/tmp/usermount.in", 0, MS_REMOUNT | MS_BIND, 0), "root may drop the flags");
        ok(opens("/tmp/usermount.in", "zero", O_RDONLY), "and open the device");
        mount("t", "/tmp/usermount.in", "tmpfs", 0, "");
        mknod("/tmp/usermount.in/z", S_IFCHR | 0666, makedev(1, 5));
        ok(opens("/tmp/usermount.in", "z", O_RDONLY), "a device on a tmpfs of root opens");
        _exit(0);
    }
    waitpid(k, 0, 0);
    umount("/tmp/usermount.in");
    rmdir("/tmp/usermount.in");
    unlink("/tmp/usermount.disk");
    printf("usermount: %d failed\n", *bad);
    return *bad != 0;
}
