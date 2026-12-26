// いっぱいの ext4 の、さいごの空き (Linux の ext4_has_free_clusters と同じ答え。[aios] のところだけちがう: doc/linux.md の box-disk-reserve)。
// 引数は ext4 のディレクトリ (root で。空きを fallocate で埋めるので、ほかの人がいないところで):
//   - ふつうの人は、root のためにとってあるぶん (mkfs の -m。df の「使える」が 0 になったところ) を使えない: write、書きたし、
//     fallocate、穴への書きこみ、mkdir
//   - でも、fallocate してあったところには、とびとびに書いても、みな書ける (木のノードは、カーネルがとっておいたぶんから)
//   - root は書ける。ほかの人が消せば、また使える
//   - 箱の人 (はじめのでないユーザーの namespace) は、中の root でも、root のぶんを使えない。[aios] さらに同じだけ残す。inode も
//     全部の 1/20 を残す (inode の多いディスクでは見ない)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <unistd.h>

#define BS 4096L
#define UID 1000

static int bad, aios;
static char page[256 * BS];

static void check(int ok, const char *what, long got) {
    bad += !ok;
    printf("%s %s: %ld\n", ok ? "ok" : "FAIL", what, got);
}

static struct statfs df(void) {
    struct statfs f;
    sync();
    statfs(".", &f);
    return f;
}

// 入るだけ fallocate する (大きいのがだめなら、小さく)。答えは、さいごの errno
static int fill(const char *name, long *got) {
    int fd = open(name, O_CREAT | O_RDWR, 0644), e = 0;
    long at = 0;
    for (long step = 1L << 30; step >= BS;) {
        if (fallocate(fd, 0, at, step) == 0) {
            at += step;
            continue;
        }
        e = errno;
        if (e != ENOSPC)
            break;
        // とちゅうまで取れていることがある
        struct stat st;
        fstat(fd, &st);
        if (step == BS)
            break;
        step /= 4;
    }
    *got = at / BS;
    close(fd);
    return e;
}

static int one(const char *name, int flags) {
    int fd = open(name, O_CREAT | O_RDWR | flags, 0644);
    int e = fd < 0 ? errno : 0;
    for (int i = 0; !e && i < 64; i++)
        e = pwrite(fd, page, BS, flags & O_APPEND ? 0 : i * 2 * BS) == BS ? 0 : errno;
    close(fd);
    unlink(name);
    return e;
}

static void full(void) {
    long got;
    int e = fill("fill", &got);
    check(e == ENOSPC, "fallocate until ENOSPC", e);
    struct statfs f = df();
    check(f.f_bavail < 600, "what df calls available", f.f_bavail);
    e = one("a", 0);
    check(e == ENOSPC, "writes into the holes of a new file", e);
    e = one("b", O_APPEND);
    check(e == ENOSPC, "appends to a new file", e);
    int fd = open("fill", O_RDWR), n = 0;
    for (; n < 3000 && n * 2 + 1 < got; n++)
        if (pwrite(fd, page, BS, n * 2 * BS) != BS)
            break;
    check(n == 3000 || n * 2 + 1 >= got, "every second block of what fallocate gave", n);
    check(fsync(fd) == 0, "fsync", errno);
    close(fd);
}

static void outsider(int boxed) {
    long got;
    if (boxed && unshare(CLONE_NEWUSER)) {
        printf("# no user namespace: %s\n", strerror(errno));
        return;
    }
    int e = fill("box", &got);
    check(e == ENOSPC, "fallocate until ENOSPC", e);
    // 1 度に取れなくなってからの、小さなすき間も
    e = one("c", 0);
    check(e == ENOSPC, "writes after that", e);
    if (boxed)
        check(df().f_bavail < 600, "what df calls available here", df().f_bavail);
}

// 空のファイルを、作れなくなるまで (1 つのディレクトリに 1000 ずつ)
static void names(int boxed) {
    char p[64];
    if (boxed && unshare(CLONE_NEWUSER))
        return;
    int n = 0, e = 0;
    for (; !e; n++) {
        if (n % 1000 == 0) {
            snprintf(p, sizeof p, "n%d", n / 1000);
            if (mkdir(p, 0755)) {
                e = errno;
                break;
            }
        }
        snprintf(p, sizeof p, "n%d/%d", n / 1000, n % 1000);
        int fd = open(p, O_CREAT | O_EXCL | O_WRONLY, 0644);
        e = fd < 0 ? errno : 0;
        close(fd);
    }
    check(e == ENOSPC, "empty files until ENOSPC", n);
}

static void as(int uid, void (*f)(int), int arg, const char *who) {
    printf("%s:\n", who);
    fflush(stdout);
    pid_t p = fork();
    if (p == 0) {
        bad = 0;
        if (uid && (setgid(uid) || setuid(uid)))
            _exit(99);
        f ? f(arg) : full();
        fflush(stdout);
        _exit(bad);
    }
    int st;
    waitpid(p, &st, 0);
    bad += WIFEXITED(st) ? WEXITSTATUS(st) : 1;
}

int main(int argc, char **argv) {
    char work[] = "reserve.XXXXXX";
    struct utsname u;
    uname(&u);
    aios = strstr(u.release, "aios") != 0 || access("/proc/ai", F_OK) == 0;
    if (chdir(argc > 1 ? argv[1] : ".") || geteuid()) {
        printf("skip: give a directory on ext4, as root\n");
        return 0;
    }
    struct statfs s = df();
    if (s.f_type != 0xef53 || s.f_bavail == 0) {
        printf("skip: not ext4, or full\n");
        return 0;
    }
    if (!mkdtemp(work) || chdir(work) || chmod(".", 0777)) {
        perror(work);
        return 2;
    }
    memset(page, 'r', sizeof page);
    int t = open("t", O_CREAT | O_WRONLY, 0644), no = fallocate(t, 0, 0, BS) && errno == EOPNOTSUPP;
    close(t), unlink("t");
    if (no) {
        printf("skip: no fallocate here (ext2)\n");
        return chdir("..") || rmdir(work);
    }
    long own = (long)s.f_blocks / 50 < 4096 ? (long)s.f_blocks / 50 : 4096, keep = s.f_bfree - s.f_bavail;
    printf("# free %ld, available %ld, kept %ld\n", (long)s.f_bfree, (long)s.f_bavail, keep);

    as(UID, 0, 0, "a user");
    struct statfs f = df();
    check((long)f.f_bfree >= keep - own - 600 && f.f_bavail < 600, "free for root", f.f_bfree);
    if (keep > own + 1000) {
        int fd = open("root", O_CREAT | O_WRONLY, 0644);
        long n = 0;
        while (n < 256 && write(fd, page, BS) == BS)
            n++;
        check(n == 256, "root still writes", n);
        close(fd);
        unlink("root");
    }
    unlink("fill");
    f = df();
    check(labs((long)f.f_bfree - (long)s.f_bfree) < 600, "everything is back", (long)f.f_bfree - (long)s.f_bfree);

    as(UID, outsider, 1, "a user in a namespace of its own");
    f = df();
    // [aios] root のぶん (keep - own) を、もう 1 つ残す
    check((long)f.f_bfree >= (aios ? 2 * keep - own : keep) - 600, "free for the others", f.f_bfree);
    if (aios && keep > own + 1000) {
        printf("the user outside, after that:\n");
        fflush(stdout);
        pid_t p = fork();
        if (p == 0)
            _exit(setgid(UID) || setuid(UID) ? 99 : one("d", 0));
        int st;
        waitpid(p, &st, 0);
        check(st == 0, "still writes", WEXITSTATUS(st));
    }
    unlink("box");
    f = df();
    check(labs((long)f.f_bfree - (long)s.f_bfree) < 600, "everything is back", (long)f.f_bfree - (long)s.f_bfree);
    if (aios && s.f_ffree < 140000) {
        as(UID, names, 1, "a user in a namespace of its own, without a byte");
        f = df();
        check((long)f.f_ffree >= (long)f.f_files / 20 - 100, "inodes for the others", f.f_ffree);
        int fd = open("e", O_CREAT | O_WRONLY, 0644);
        check(fd >= 0, "one more outside", fd < 0 ? errno : 0);
        close(fd), unlink("e");
        char p[64];
        for (int i = 0; snprintf(p, sizeof p, "n%d", i), access(p, F_OK) == 0; i++) {
            for (int j = 0; j < 1000; j++)
                snprintf(p, sizeof p, "n%d/%d", i, j), unlink(p);
            snprintf(p, sizeof p, "n%d", i);
            rmdir(p);
        }
    }
    if (chdir("..") || rmdir(work))
        perror("rmdir"), bad++;
    printf("diskreserve: %d failed\n", bad);
    return bad > 125 ? 125 : bad;
}
