// キャッシュを捨てながらのファイルの操作 (test/dropcache.py が /init にして起こす)。4 人が、それぞれ自分の名前で、書く、足す、切る、消す、
// 名前を変える、リンク、拡張属性、fallocate、穴、mmap をでたらめに。3 回に 1 回 drop_caches: つぎの操作は、ディレクトリも inode も
// ビットマップもキャッシュにないところから始まる。どの操作も、あるはずの姿 (下の struct file) にも同じようにして、とちゅうと終わりに
// くらべる。ディスクの上の姿は、外で e2fsck が見る
//   cmdline: seed=N、ops=0x… (する操作のビット。しぼって原因をさがすとき)、n=N (ひとりの回数)、keep (捨てない)、say (1 つずつ言う)
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

enum { NAMES = 40, DIRS = 9, MAX = 520000, LINK = 200 };

struct file {
    char *d;
    long size;
    int links, mode, uid, xa;  // xa は user.a の長さ (-1 ならない)
    char xc;
};

static struct file *at[2][NAMES], sym;  // [0] は f、[1] は g。sym は symlink のしるし
static int dirs[DIRS], bad, me;
static char base[80], buf[MAX], target[LINK + 1];

static char *name(char *to, int kind, int i) {
    sprintf(to, "%s%c%d", base, "fgd"[kind], i);
    return to;
}

static void wrong(const char *what, const char *n, long got, long exp) {
    if (bad++ < 5) printf("dropcache: wrong %s of %s: %ld, not %ld\n", what, n, got, exp);
}

static void drop(void) {
    int f = open("/proc/sys/vm/drop_caches", O_WRONLY);
    if (write(f, "3\n", 2) != 2) printf("dropcache: wrong drop_caches\n");
    close(f);
}

static struct file *made(struct file **slot) {
    if (!*slot) {
        *slot = calloc(1, sizeof sym);
        **slot = (struct file){calloc(1, MAX), 0, 1, 0644, 0, -1};
    }
    return *slot;
}

static void gone(struct file **slot) {
    if (*slot && *slot != &sym && --(*slot)->links == 0) free((*slot)->d), free(*slot);
    *slot = 0;
}

static void check(int kind, int i) {
    char n[100];
    struct file *x = at[kind][i];
    struct stat s;
    int r = lstat(name(n, kind, i), &s);
    if (!x) {
        if (!r) wrong("name (it was removed)", n, s.st_ino, 0);
        return;
    }
    if (r) return wrong("name (gone)", n, errno, 0);
    if (x == &sym) {
        long l = readlink(n, buf, MAX);
        if (l != LINK || memcmp(buf, target, LINK)) wrong("link", n, l, LINK);
        return;
    }
    if (s.st_size != x->size) wrong("size", n, s.st_size, x->size);
    if (s.st_nlink != x->links) wrong("links", n, s.st_nlink, x->links);
    if ((s.st_mode & 07777) != x->mode || s.st_uid != x->uid) wrong("mode", n, s.st_mode & 07777, x->mode);
    int f = open(n, O_RDONLY);
    long k = read(f, buf, MAX), b = 0;
    close(f);
    while (b < k && b < x->size && buf[b] == x->d[b]) b++;
    if (k != x->size || b < k) wrong("byte", n, b, x->size);
    long l = getxattr(n, "user.a", buf, 1000), e = errno;
    if (l != x->xa && !(l < 0 && e == ENODATA && x->xa < 0)) wrong("xattr", n, l < 0 ? -e : l, x->xa);
    else if (l > 0 && (buf[0] != x->xc || buf[l - 1] != x->xc)) wrong("xattr byte", n, buf[0], x->xc);
}

static void list(void) {
    char n[100];
    const char *own = strrchr(base, '/') + 1;
    snprintf(n, 100, "%.*s", (int)(own - base), base);
    int exp = 0, got = 0;
    for (int i = 0; i < NAMES; i++) exp += !!at[0][i] + !!at[1][i];
    for (int i = 0; i < DIRS; i++) exp += dirs[i];
    DIR *o = opendir(n);
    for (struct dirent *e; o && (e = readdir(o));) got += e->d_name[0] != '.' && !strncmp(e->d_name, own, strlen(own));
    if (o) closedir(o);
    if (got != exp) wrong("number of names", n, got, exp);
}

static void one(int op) {
    char n[100], m[100];
    int i = rand() % NAMES, j = rand() % NAMES, k = rand() % DIRS, f, r;
    struct file *x = at[0][i];
    char c = 'a' + rand() % 26;
    name(n, 0, i), name(m, op == 7 || op == 8 ? 2 : 1, op == 7 || op == 8 ? k : j);
    long off = rand() % 300000, len = 1 + rand() % 200000;
    switch (op) {
    case 0:
    case 1:
    case 10:
        if (op == 10) len = 1 + rand() % 9000;
        f = open(n, O_RDWR | O_CREAT | (op == 10 ? O_APPEND : 0), 0644);
        if (f < 0) return wrong("open", n, errno, 0);
        x = made(&at[0][i]);
        if (op == 10) off = x->size;
        if (off + len > MAX) len = MAX - off;
        memset(buf, c, len);
        long w = len > 0 ? op == 10 ? write(f, buf, len) : pwrite(f, buf, len, off) : 0;
        if (w != len && !(w < 0 && errno == ENOSPC) && !(w > 0)) wrong("write", n, w < 0 ? -errno : w, len);
        if (w > 0) memset(x->d + off, c, w);
        if (w > 0 && off + w > x->size) x->size = off + w;
        if (op == 10 && fsync(f)) wrong("fsync", n, errno, 0);
        close(f);
        break;
    case 2:
        r = rename(n, m);
        if (r != (x ? 0 : -1)) wrong("rename", n, errno, 0);
        // 同じファイルの 2 つの名前なら、何もしない
        if (x && at[1][j] != x) gone(&at[1][j]), at[1][j] = x, at[0][i] = 0;
        break;
    case 3:
        if (unlink(m) != (at[1][j] ? 0 : -1)) wrong("unlink", m, errno, 0);
        gone(&at[1][j]);
        break;
    case 4:
        len = rand() % 100000;
        if (truncate(n, len) != (x ? 0 : -1)) wrong("truncate", n, errno, 0);
        if (x && len < x->size) memset(x->d + len, 0, x->size - len);
        if (x) x->size = len;
        break;
    case 5:
        if (link(n, m) != (x && !at[1][j] ? 0 : -1)) wrong("link", m, errno, 0);
        if (x && !at[1][j]) at[1][j] = x, x->links++;
        break;
    case 6:
        if (symlink(target, m) != (at[1][j] ? -1 : 0)) wrong("symlink", m, errno, 0);
        if (!at[1][j]) at[1][j] = &sym;
        break;
    case 7:
        if (mkdir(m, 0755) != -dirs[k]) wrong("mkdir", m, errno, 0);
        dirs[k] = 1;
        break;
    case 8:
        if (rmdir(m) != dirs[k] - 1) wrong("rmdir", m, errno, 0);
        dirs[k] = 0;
        break;
    case 9:
        len = 1 + rand() % 900, memset(buf, c, len);
        if (setxattr(n, "user.a", buf, len, 0) != (x ? 0 : -1)) wrong("setxattr", n, errno, 0);
        if (x) x->xa = len, x->xc = c;
        break;
    case 11:
        r = 0600 + rand() % 64, k = rand() % 9;
        if (x && (chmod(n, r) || chown(n, k, 3))) wrong("chmod", n, errno, 0);
        if (x) x->mode = r, x->uid = k;
        break;
    case 12:
    case 15:
        if (!x) break;
        off = rand() % 200000, r = op == 15 ? 3 : rand() % 2;
        if (op == 15 && (removexattr(n, "user.a") != (x->xa >= 0 ? 0 : -1))) wrong("removexattr", n, errno, 0);
        if (op == 15) x->xa = -1;
        f = open(n, O_RDWR);
        if (!fallocate(f, r, off, len)) {
            if (op == 15 && off < x->size) memset(x->d + off, 0, off + len < x->size ? len : x->size - off);
            if (r == 0 && off + len > x->size) x->size = off + len;
        } else if (errno != EOPNOTSUPP && errno != ENOSPC) wrong("fallocate", n, errno, 0);
        close(f);
        break;
    case 13:
        if (!x || !x->size) break;
        f = open(n, O_RDWR);
        char *q = mmap(0, x->size, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
        close(f), off = rand() % x->size;
        if (q == MAP_FAILED) return wrong("mmap", n, errno, 0);
        q[off] = x->d[off] = c, munmap(q, x->size);
        break;
    case 14:
        list(), check(rand() % 2, j);
    }
}

static unsigned long arg(const char *c, const char *k, unsigned long none) {
    const char *p = strstr(c, k);
    return p ? strtoul(p + strlen(k), 0, 0) : none;
}

int main(void) {
    mount("devtmpfs", "/dev", "devtmpfs", 0, 0);
    if (fcntl(1, F_GETFD) < 0)
        for (int i = open("/dev/console", O_RDWR); i >= 0 && i < 2;) i = dup(i);
    setvbuf(stdout, 0, _IOLBF, 0);
    mount("proc", "/proc", "proc", 0, 0);
    char c[1000] = "", *top = "";
    int f0 = open("/proc/cmdline", O_RDONLY);
    if (read(f0, c, 999) < 0) printf("dropcache: wrong cmdline\n");
    close(f0);
    if (strstr(c, "rdinit=")) {  // 手本の Linux
        FILE *f = fopen("/mods/list", "r");
        while (f && fgets(buf, 200, f)) {
            buf[strcspn(buf, "\n")] = 0;
            int fd = open(buf, O_RDONLY);
            syscall(SYS_finit_module, fd, "", 0), close(fd);
        }
        mkdir("/m", 0755), top = "/m";
        int r = -1;
        for (int i = 0; i < 100 && (r = mount("/dev/sda", "/m", "ext4", 0, 0)); i++) usleep(100000);  // ディスクが見つかるまで
        if (r) printf("dropcache: wrong mount: %d\n", errno);
    }
    unsigned seed = arg(c, " seed=", 1), ops = arg(c, " ops=", 0xffff), n = arg(c, " n=", 700);
    memset(target, 'x', LINK);
    umask(0);
    for (me = 0; me < 4; me++) {
        if (fork()) continue;
        srand(seed * 1000 + me * 77 + 1);
        // 種が偶数なら、4 人とも同じディレクトリに
        sprintf(base, "%s/%s%d", top, seed % 2 ? "own" : "all", seed % 2 ? me : 0);
        mkdir(base, 0755), sprintf(base + strlen(base), "/%d-", me);
        for (unsigned i = 0; i < n; i++) {
            int op = rand() % 16;
            if (i % 3 == 0 && !strstr(c, " keep")) drop();
            if (!(ops >> op & 1)) continue;
            if (strstr(c, " say")) printf("%d.%d op %d\n", me, i, op);
            one(op);
        }
        drop(), list();
        for (int i = 0; i < NAMES; i++) check(0, i), check(1, i);
        _exit(0);
    }
    for (int st; wait(&st) > 0;)
        if (st) printf("dropcache: wrong exit: %d\n", st);
    if (*top && umount(top)) printf("dropcache: wrong umount: %d\n", errno);
    sync();
    // aios: 使う人のいなくなった、消したファイルは、みな空きに戻っていること (/proc/ai/fs の orphans)
    int fs = open("/proc/ai/fs", O_RDONLY);
    if (fs >= 0) {
        static char j[1 << 16];
        read(fs, j, sizeof j - 1);
        long left = arg(j, "\"orphans\":", 0);
        if (left) printf("dropcache: wrong deleted files still held: %ld\n", left);
    }
    printf("dropcache: done\n");
    reboot(RB_POWER_OFF);
    for (;;) pause();
}
