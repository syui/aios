// ディスクの割りあて (kernel/src/quota.rs、Linux の project quota): ディレクトリの木ごとの上限を、こえて書けず、作れず、消した分はもどるか。
// 番号は受けつがれ、ほかの project から rename や link で持ちこめず、df は上限を見せ、ユーザーの namespace の中からは変えられないか。
// 引数: ext4 のディレクトリ (既定はいまのところ)。root で。Linux では mkfs.ext4 -O project,quota -E quotatype=prjquota を
// mount -o prjquota したところで、同じ答え。しくじった数を終了コードで
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

#define KB 1024L
#define UID 1000

struct fsx { uint32_t xflags, extsize, nextents, projid, cowextsize; char pad[8]; };
struct dq { uint64_t bhard, bsoft, space, ihard, isoft, inodes, btime, itime; uint32_t valid, id; };
#define GETX _IOR('X', 31, struct fsx)
#define SETX _IOW('X', 32, struct fsx)
#define INHERIT 0x200
#define CMD(c, t) ((c) << 8 | (t))
#define Q_GET 0x800007
#define Q_SET 0x800008
#define Q_NEXT 0x800009
#define PRJ 2

static int bad;
static const char *prefix = "";

static void eq(const char *what, long got, long want) {
    if (got != want)
        bad++;
    printf("%s %s%s", got == want ? "ok" : "FAIL", prefix, what);
    got == want ? printf("\n") : printf(": got %ld, want %ld\n", got, want);
}

static void in(const char *what, long got, long lo, long hi) {
    int ok = got >= lo && got <= hi;
    bad += !ok;
    printf("%s %s%s: %ld", ok ? "ok" : "FAIL", prefix, what, got);
    ok ? printf("\n") : printf(" (want %ld to %ld)\n", lo, hi);
}

#define ERR(x) ((x) < 0 ? -errno : 0)

static int quotactl_fd_(int fd, unsigned cmd, unsigned id, void *p) {
    return syscall(443, fd, cmd, id, p);
}

static struct dq now(int fd, unsigned id) {
    struct dq q;
    memset(&q, 0, sizeof q);
    if (quotactl_fd_(fd, CMD(Q_GET, PRJ), id, &q))
        printf("FAIL %sQ_GETQUOTA: %s\n", prefix, strerror(errno)), bad++;
    return q;
}

static int limit(int fd, unsigned id, long kb, long inodes) {
    struct dq q = {.bhard = kb, .ihard = inodes, .valid = 1 | 4};
    return ERR(quotactl_fd_(fd, CMD(Q_SET, PRJ), id, &q));
}

static int project(const char *path, unsigned id, int inherit) {
    struct fsx x;
    int fd = open(path, O_RDONLY);
    if (fd < 0 || ioctl(fd, GETX, &x))
        return close(fd), -errno;
    x.projid = id;
    x.xflags = inherit ? x.xflags | INHERIT : x.xflags & ~INHERIT;
    int r = ERR(ioctl(fd, SETX, &x));
    close(fd);
    return r;
}

static long id_of(const char *path) {
    struct fsx x;
    int fd = open(path, O_RDONLY);
    int r = fd < 0 ? -1 : ioctl(fd, GETX, &x);
    close(fd);
    return r ? -errno : (long)x.projid | (x.xflags & INHERIT ? 1L << 32 : 0);
}

// f を uid 1000 で (CAP_SYS_RESOURCE のある人は、上限をこえてよい)。答えは子の bad
static void as_user(void (*f)(void)) {
    fflush(stdout);
    pid_t p = fork();
    if (p == 0) {
        bad = 0;
        if (setgid(UID) || setuid(UID))
            _exit(99);
        f();
        fflush(stdout);
        _exit(bad);
    }
    int st;
    waitpid(p, &st, 0);
    if (!WIFEXITED(st))
        printf("FAIL %skilled (%x)\n", prefix, st), bad++;
    else
        bad += WEXITSTATUS(st);
}

static char buf[64 * KB];
static long block;

// fd を size に: fallocate、なければ (ext2) 書いて
static int grow(int fd, long size) {
    if (fallocate(fd, 0, 0, size) == 0)
        return 0;
    for (long at = 0; errno == EOPNOTSUPP && at < size; at += sizeof buf)
        if (pwrite(fd, buf, sizeof buf, at) != (long)sizeof buf)
            return errno == EOPNOTSUPP ? EIO : errno;
    return errno == EOPNOTSUPP ? 0 : errno;
}

// size ずつ、しくじるまで。答えは書けたバイト数
static long fill(const char *path, long size, int *err) {
    int fd = open(path, O_CREAT | O_WRONLY | O_APPEND, 0644);
    long sum = 0;
    *err = 0;
    while (sum < 64 * KB * KB) {
        ssize_t n = write(fd, buf, size);
        if (n < 0) {
            *err = errno;
            break;
        }
        sum += n;
        if (n < size && write(fd, buf, size) < 0) {
            *err = errno;
            break;
        }
    }
    close(fd);
    return sum;
}

static void writes(void) {
    int e;
    memset(buf, 'q', sizeof buf);
    long n = fill("v/big", 64 * KB, &e);
    eq("64 KiB writes end with EDQUOT", e, EDQUOT);
    in("written in KiB (limit 1024)", n / KB, 900, 1024);
    int fd = open("v/more", O_CREAT | O_WRONLY, 0644);
    eq("a new empty file is still fine", fd >= 0, 1);
    eq("but not a byte in it", write(fd, "x", 1) < 0 ? errno : 0, EDQUOT);
    eq("nor fallocate", grow(fd, 4096), EDQUOT);
    close(fd);
    eq("truncate gives it back", truncate("v/big", 0), 0);
    n = fill("v/small", 100, &e);
    eq("100 byte appends end with EDQUOT", e, EDQUOT);
    in("written in KiB", n / KB, 900, 1024);
    eq("unlink", unlink("v/small"), 0);
    n = fill("v/pages", 4096, &e);
    eq("4 KiB appends end with EDQUOT", e, EDQUOT);
    in("written in KiB", n / KB, 900, 1024);
    unlink("v/pages");
    // ほかのファイルシステムのところは、関係ない
    fd = open("free", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    eq("outside the tree there is room", grow(fd, 2 * KB * KB), 0);
    close(fd);
    unlink("free");
}

static sigjmp_buf env;
static void on_bus(int s) { siglongjmp(env, s); }

static void maps(void) {
    // ページより小さいブロックでは、書き出すときに取る (doc/todo.json の ext4-small-blocks)
    if (block < 4096)
        return;
    int fd = open("v/map", O_CREAT | O_RDWR | O_TRUNC, 0644);
    long i = -1, n = 4 * KB * KB;
    if (ftruncate(fd, n))
        bad++;
    char *m = mmap(0, n, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    signal(SIGBUS, on_bus);
    static volatile long at;
    if (!sigsetjmp(env, 1))
        for (at = 0; at < n; at += 4096)
            m[at] = 1;
    i = at;
    in("a hole written through mmap, KiB until SIGBUS", i / KB, 900, 1024);
    munmap(m, n);
    close(fd);
    unlink("v/map");
}

static void files(void) {
    char p[64];
    int made = 0, e = 0;
    for (; made < 100; made++) {
        snprintf(p, sizeof p, "v/d/f%d", made);
        int fd = open(p, O_CREAT | O_EXCL | O_WRONLY, 0644);
        if (fd < 0) {
            e = errno;
            break;
        }
        close(fd);
    }
    eq("creating files ends with EDQUOT", e, EDQUOT);
    eq("mkdir too", mkdir("v/d/dir", 0755) ? errno : 0, EDQUOT);
    eq("symlink too", symlink("x", "v/d/link") ? errno : 0, EDQUOT);
    eq("mknod too", mkfifo("v/d/fifo", 0644) ? errno : 0, EDQUOT);
    int t = open("v/d", O_TMPFILE | O_RDWR, 0600);
    eq("O_TMPFILE too", t < 0 ? errno : 0, EDQUOT);
    close(t);
    unlink("v/d/f0");
    int fd = open("v/d/again", O_CREAT | O_EXCL | O_WRONLY, 0644);
    eq("after one unlink, one more", fd >= 0, 1);
    close(fd);
    unlink("v/d/again");
    for (int i = 1; i < made; i++) {
        snprintf(p, sizeof p, "v/d/f%d", i);
        unlink(p);
    }
    in("made", made, 5, 30);
}

static void moves(void) {
    int fd = open("out", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    eq("write outside", write(fd, buf, 8 * KB), 8 * KB);
    close(fd);
    eq("rename into the tree", rename("out", "v/in") ? errno : 0, EXDEV);
    eq("link into the tree", link("out", "v/in") ? errno : 0, EXDEV);
    eq("RENAME_EXCHANGE into the tree", syscall(SYS_renameat2, AT_FDCWD, "out", AT_FDCWD, "v/x", 2) ? errno : 0, EXDEV);
    eq("rename inside the tree", rename("v/x", "v/d/x"), 0);
    eq("and back", rename("v/d/x", "v/x"), 0);
    unlink("out");
}

// ユーザーの namespace の中から (箱の中と同じ)
static void inside(void) {
    if (unshare(CLONE_NEWUSER)) {
        printf("# no user namespace: %s\n", strerror(errno));
        return;
    }
    int fd = open("v", O_RDONLY);
    struct dq q = {.bhard = 0, .valid = 1};
    eq("Q_SETQUOTA", quotactl_fd_(fd, CMD(Q_SET, PRJ), 77, &q) ? errno : 0, EPERM);
    eq("Q_GETQUOTA", quotactl_fd_(fd, CMD(Q_GET, PRJ), 77, &q) ? errno : 0, EPERM);
    close(fd);
    eq("another project id", project("v/x", 0, 0), -EINVAL);
    eq("PROJINHERIT off", project("v", 77, 0), -EINVAL);
}

static void plain(void) {
    int fd = open("v", O_RDONLY);
    struct dq q = {.bhard = 0, .valid = 1};
    eq("Q_SETQUOTA", quotactl_fd_(fd, CMD(Q_SET, PRJ), 77, &q) ? errno : 0, EPERM);
    close(fd);
}

static void rmrf(void) {
    unlink("v/x");
    if (rmdir("v/d") || rmdir("v"))
        printf("FAIL rmdir: %s\n", strerror(errno)), bad++;
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    if (chdir(argc > 1 ? argv[1] : ".") || geteuid()) {
        printf("skip: give a directory on ext4, as root\n");
        return 0;
    }
    char work[] = "quota.XXXXXX";
    if (!mkdtemp(work) || chdir(work) || chown(".", UID, UID)) {
        perror(work);
        return 2;
    }
    mkdir("v", 0755);
    int r = project("v", 77, 1);
    if (r == -ENOTTY || r == -EOPNOTSUPP) {
        printf("skip: no project ids here (%s)\n", strerror(-r));
        chdir("..");
        rmdir(work);
        return 0;
    }
    eq("set the project of a directory", r, 0);
    int v = open("v", O_RDONLY);
    struct dq q;
    struct statfs fs;
    fstatfs(v, &fs);
    block = fs.f_bsize;
    eq("Q_GETQUOTA of the user's quota", quotactl_fd_(v, CMD(Q_GET, 0), 77, &q) ? errno : 0, ESRCH);
    eq("a type that does not exist", quotactl_fd_(v, CMD(Q_GET, 3), 77, &q) ? errno : 0, EINVAL);
    eq("a bad address", quotactl_fd_(v, CMD(Q_SET, PRJ), 77, (void *)8) ? errno : 0, EFAULT);
    // はじめに、いま使っている分 (ディレクトリ 1 つ) をわたす (Linux は自分で数えている)
    struct stat st;
    fstat(v, &st);
    struct dq init = {.space = st.st_blocks * 512, .inodes = 1, .bhard = 1024, .ihard = 20, .valid = 1 | 2 | 4 | 8};
    eq("Q_SETQUOTA", ERR(quotactl_fd_(v, CMD(Q_SET, PRJ), 77, &init)), 0);
    mkdir("v/d", 0755);
    int fd = open("v/x", O_CREAT | O_WRONLY, 0644);
    close(fd);
    chown("v", UID, UID), chown("v/d", UID, UID), chown("v/x", UID, UID);
    eq("a file inherits the id", id_of("v/x"), 77);
    eq("a directory inherits the id and the flag", id_of("v/d"), 77 | 1L << 32);
    eq("the parent has none", id_of("."), 0);
    q = now(v, 77);
    fstat(v, &st);
    eq("inodes", q.inodes, 3);
    eq("space", q.space, st.st_blocks * 512 * 2);
    eq("the limit in KiB", q.bhard, 1024);
    long base = q.space;

    prefix = "user: ";
    as_user(writes);
    as_user(maps);
    as_user(files);
    as_user(moves);
    as_user(plain);
    prefix = "in a user namespace: ";
    as_user(inside);
    prefix = "";
    if (unlink("v/big") | unlink("v/more"))
        bad++;
    sync();
    q = now(v, 77);
    eq("everything is given back: space", q.space, base);
    eq("everything is given back: inodes", q.inodes, 3);

    // df
    struct statfs f, g;
    fstatfs(v, &f), statfs(".", &g);
    eq("df in the tree: size in KiB", f.f_blocks * f.f_bsize / KB, 1024);
    eq("df in the tree: free", (long)(f.f_bfree * f.f_bsize), 1024 * KB - base);
    eq("df in the tree: files", f.f_files, 20);
    eq("df outside: not the limit", g.f_blocks * g.f_bsize / KB > 1024, 1);

    // CAP_SYS_RESOURCE のある人は、こえてよい
    fd = open("v/root", O_CREAT | O_WRONLY, 0644);
    eq("root may pass the limit", grow(fd, 2 * KB * KB), 0);
    fstat(fd, &st);
    q = now(v, 77);
    eq("and it is counted", q.space - base, st.st_blocks * 512);
    // 番号を変えると、使っている分も移る
    eq("move a file out of the project", project("v/root", 0, 0), 0);
    eq("space goes with it", now(v, 77).space, base);
    eq("inodes too", now(v, 77).inodes, 3);
    eq("and back", project("v/root", 77, 0), 0);
    eq("space comes back", now(v, 77).space - base, st.st_blocks * 512);
    close(fd);
    eq("rename out of the tree", rename("v/root", "root"), 0);
    eq("still counted", now(v, 77).space - base, st.st_blocks * 512);
    unlink("root");
    eq("until it is gone", now(v, 77).space, base);
    // (1 つのブロックに入る大きさ)
    char big[3000];
    memset(big, 'x', sizeof big);
    eq("a large xattr", ERR(setxattr("v/x", "user.big", big, block < 4096 ? 600 : sizeof big, 0)), 0);
    in("takes a block or none", now(v, 77).space - base, 0, 4096);
    eq("without it", ERR(removexattr("v/x", "user.big")), 0);
    eq("nothing is left", now(v, 77).space, base);

    limit(v, 78, 5, 5);
    memset(&q, 0, sizeof q);
    eq("Q_GETNEXTQUOTA", ERR(quotactl_fd_(v, CMD(Q_NEXT, PRJ), 78, &q)), 0);
    eq("its id", q.id, 78);
    limit(v, 78, 0, 0);
    rmrf();
    q = now(v, 77);
    eq("after rm -rf, only the open directory", q.inodes, 1);
    close(v);
    v = open(".", O_RDONLY);
    eq("and then nothing", now(v, 77).inodes, 0);
    eq("no space", now(v, 77).space, 0);
    limit(v, 77, 0, 0);
    close(v);
    if (chdir("..") || rmdir(work))
        perror("rmdir"), bad++;
    printf("quota: %d failed\n", bad);
    return bad > 125 ? 125 : bad;
}
