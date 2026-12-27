// ルートのほかの ext4 / ext3 / ext2 をマウントする (root で: extmount [DIR]。DIR は像を置くところ)
//   小さな像を自分で作って loop につなぎ、mount(2) の答え (EINVAL、EACCES、EBUSY、EROFS、EPERM)、読み書き、remount、同じ装置をもう 1 度、
//   外したあとに中身が同じか、きれいに止めた印、すぐ O_EXCL で開けるか、開いたままの MNT_DETACH、とちゅうで写した像のジャーナルの再生、
//   noload、いっぱい、像を置いたところがいっぱい、入れ子、何人もで書く、
//   同じ番号の inode のある 2 つを重ねる、使っている人のいるあいだに外す。Linux (6.x) でも同じく ok になる
#define _GNU_SOURCE
#include <dirent.h>
#include <endian.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/loop.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

enum { BS = 4096, INODES = 512, ITABLE = INODES * 256 / BS, JLEN = 1024 };
static int bad;
static char dir[256], mnt[300], mnt2[300];

static void ck(int ok, const char *fmt, const char *arg, long got) {
    char b[200];
    int e = errno;
    snprintf(b, sizeof b, fmt, arg);
    if (ok)
        printf("ok %s\n", b);
    else
        printf("FAIL %s: %ld (%s)\n", b, got, strerror(e)), bad++;
    fflush(stdout);
}
#define CK(ok, name) ck(ok, "%s", name, -1)
/* r は -1 と errno が e */
static void no(long r, int e, const char *name) { ck(r == -1 && errno == e, "%s", name, r); }
static void yes(long r, const char *name) { ck(r == 0, "%s", name, r); }

static void p16(uint8_t *p, unsigned v) { v = htole16(v), memcpy(p, &v, 2); }
static void p32(uint8_t *p, uint32_t v) { v = htole32(v), memcpy(p, &v, 4); }
static void b32(uint8_t *p, uint32_t v) { v = htobe32(v), memcpy(p, &v, 4); }
static void set(uint8_t *map, int i) { map[i / 8] |= 1 << i % 8; }

/* 4 KiB のブロックが n こ、組は 1 つの ext2 (kind 2)、ext3、ext4 (extent)。組の表は 1、使っている印は 2 と 3、inode は 4 から */
static int mkfs(const char *path, int kind, int n) {
    static uint8_t b[(4 + ITABLE + 4) * BS];
    memset(b, 0, sizeof b);
    int root = 4 + ITABLE, lost = root + 1, ind = root + 2, jnl = ind + (kind == 3), used = kind > 2 ? jnl + JLEN : ind;
    uint8_t *s = b + 1024, *g = b + BS, *bm = b + 2 * BS, *im = b + 3 * BS, *it = b + 4 * BS;
    for (int i = 0; i < used; i++)
        set(bm, i);
    for (int i = n; i < BS * 8; i++)
        set(bm, i);
    for (int i = 0; i < 11; i++)
        set(im, i);
    for (int i = INODES; i < BS * 8; i++)
        set(im, i);
    p32(s, INODES), p32(s + 4, n), p32(s + 12, n - used), p32(s + 16, INODES - 11);
    p32(s + 24, 2), p32(s + 28, 2);
    p32(s + 32, BS * 8), p32(s + 36, BS * 8), p32(s + 40, INODES);
    p16(s + 54, 0xffff), p16(s + 56, 0xef53), p16(s + 58, 1), p16(s + 60, 1);
    p32(s + 76, 1), p32(s + 84, 11), p16(s + 88, 256);
    p32(s + 92, 8 | (kind > 2 ? 4 : 0));     /* ext_attr、has_journal */
    p32(s + 96, 2 | (kind > 3 ? 0x40 : 0));  /* filetype、extents */
    p32(s + 100, 3 | (kind > 3 ? 0x40 : 0)); /* sparse_super、large_file、extra_isize */
    for (int i = 0; i < 16; i++)
        s[104 + i] = rand();
    if (kind > 2)
        p32(s + 224, 8);
    if (kind > 3)
        p16(s + 348, 32), p16(s + 350, 32);
    p32(g, 2), p32(g + 4, 3), p32(g + 8, 4), p16(g + 12, n - used), p16(g + 14, INODES - 11), p16(g + 16, 2);
    /* 根 (2) と lost+found (11) */
    for (int k = 0; k < 2; k++) {
        uint8_t *i = it + (k ? 10 : 1) * 256, *d = b + (k ? lost : root) * BS;
        p16(i, k ? 040700 : 040755), p32(i + 4, BS), p16(i + 26, k ? 2 : 3), p32(i + 28, 8);
        if (kind > 3) {
            p32(i + 32, 0x80000), p16(i + 40, 0xf30a), p16(i + 42, 1), p16(i + 44, 4);
            p16(i + 56, 1), p32(i + 60, k ? lost : root), p16(i + 128, 32);
        } else
            p32(i + 40, k ? lost : root);
        p32(d, k ? 11 : 2), p16(d + 4, 12), d[6] = 1, d[7] = 2, d[8] = '.';
        p32(d + 12, 2), p16(d + 16, k ? BS - 12 : 12), d[18] = 2, d[19] = 2, d[20] = d[21] = '.';
        if (!k)
            p32(d + 24, 11), p16(d + 28, BS - 24), d[30] = 10, d[31] = 2, memcpy(d + 32, "lost+found", 10);
    }
    if (kind > 2) {
        uint8_t *i = it + 7 * 256, *j = b + jnl * BS;
        p16(i, 0100600), p32(i + 4, JLEN * BS), p16(i + 26, 1), p32(i + 28, (JLEN + (kind == 3)) * 8);
        if (kind > 3) {
            p32(i + 32, 0x80000), p16(i + 40, 0xf30a), p16(i + 42, 1), p16(i + 44, 4);
            p16(i + 56, JLEN), p32(i + 60, jnl), p16(i + 128, 32);
        } else {
            for (int k = 0; k < 12; k++)
                p32(i + 40 + k * 4, jnl + k);
            p32(i + 88, ind);
            for (int k = 12; k < JLEN; k++)
                p32(b + ind * BS + (k - 12) * 4, jnl + k);
        }
        b32(j, 0xc03b3998), b32(j + 4, 4), b32(j + 12, BS), b32(j + 16, JLEN), b32(j + 20, 1), b32(j + 24, 1), b32(j + 64, 1);
    }
    int f = open(path, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
    int ok = f >= 0 && ftruncate(f, (off_t)n * BS) == 0 && write(f, b, sizeof b) == sizeof b && fsync(f) == 0;
    close(f);
    return ok ? 0 : -1;
}

struct loop {
    char dev[32];
    int fd;
};
/* path を空いた loop に (AUTOCLEAR: 口を閉じて、マウントも外せば外れる) */
static struct loop attach(const char *path, int ro) {
    struct loop l = {.fd = -1};
    int c = open("/dev/loop-control", O_RDWR | O_CLOEXEC), f = open(path, (ro ? O_RDONLY : O_RDWR) | O_CLOEXEC);
    for (int i = 0; i < 20 && l.fd < 0; i++) {
        snprintf(l.dev, sizeof l.dev, "/dev/loop%d", ioctl(c, LOOP_CTL_GET_FREE));
        l.fd = open(l.dev, (ro ? O_RDONLY : O_RDWR) | O_CLOEXEC);
        struct loop_config k = {.fd = f, .info.lo_flags = LO_FLAGS_AUTOCLEAR | (ro ? LO_FLAGS_READ_ONLY : 0)};
        if (l.fd >= 0 && ioctl(l.fd, LOOP_CONFIGURE, &k) < 0)
            close(l.fd), l.fd = -1;
    }
    close(c), close(f);
    if (l.fd < 0)
        ck(0, "attach %s", path, -1), exit(1);
    return l;
}

static char *in(const char *d, const char *name) {
    static char b[8][600];
    static int i;
    char *s = b[i++ % 8];
    snprintf(s, 600, "%s/%s", d, name);
    return s;
}
static int put(const char *path, const char *what, size_t n) {
    int f = open(path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
    ssize_t r = f < 0 ? -1 : write(f, what, n);
    int e = errno;
    if (f >= 0 && close(f) < 0 && r >= 0)
        return -1;
    errno = e;
    return r == (ssize_t)n ? 0 : -1;
}
static int same(const char *path, const char *what, size_t n) {
    char *b = malloc(n + 1);
    int f = open(path, O_RDONLY | O_CLOEXEC);
    size_t at = 0;
    for (ssize_t r; f >= 0 && at <= n && (r = read(f, b + at, n + 1 - at)) > 0;)
        at += r;
    int ok = f >= 0 && at == n && memcmp(b, what, n) == 0;
    close(f), free(b);
    return ok;
}
/* 像のスーパーブロックの 16 ビットの印 */
static unsigned sb16(const char *img, int off) {
    uint8_t b[2] = {0};
    int f = open(img, O_RDONLY | O_CLOEXEC);
    pread(f, b, 2, 1024 + off), close(f);
    return b[0] | b[1] << 8;
}
/* mountinfo の、この場所の行に s があるか */
static int shown(const char *where, const char *s) {
    char l[1024];
    int hit = 0;
    FILE *f = fopen("/proc/self/mountinfo", "re");
    while (f && fgets(l, sizeof l, f)) {
        char at[600];
        if (sscanf(l, "%*s %*s %*s %*s %599s", at) == 1 && !strcmp(at, where))
            hit = strstr(l, s) != NULL;
    }
    if (f)
        fclose(f);
    return hit;
}
static int copy(const char *from, const char *to) {
    static char b[1 << 20];
    int f = open(from, O_RDONLY | O_CLOEXEC), t = open(to, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
    ssize_t n;
    while ((n = read(f, b, sizeof b)) > 0)
        if (write(t, b, n) != n)
            break;
    close(f);
    return close(t) | (n != 0);
}

static char big[3 << 20];

/* 種類ごと: 書いて、外して、もう 1 度つないで、同じか */
static void kinds(int kind) {
    char t[8], n[64], img[300];
    snprintf(t, sizeof t, "ext%d", kind), snprintf(img, sizeof img, "%s/%s.img", dir, t);
    ck(mkfs(img, kind, 4096) == 0, "%s: mkfs", t, -1);
    struct loop l = attach(img, 0);
    int r = mount(l.dev, mnt, t, 0, "");
    ck(r == 0, "%s: mount", t, r);
    if (r < 0)
        exit(1);
    struct stat a, b;
    struct statfs s;
    stat(dir, &a), stat(mnt, &b), statfs(mnt, &s);
    ck(b.st_dev != a.st_dev && major(b.st_dev) == 7 && b.st_ino == 2, "%s: st_dev is the loop", t, b.st_dev);
    ck(s.f_type == 0xef53 && s.f_blocks > 2000 && s.f_blocks < 4096 && s.f_files == INODES, "%s: statfs", t, s.f_blocks);
    ck(shown(mnt, t) && shown(mnt, l.dev), "%s: mountinfo", t, -1);
    ck(put(in(mnt, "small"), "hello\n", 6) == 0, "%s: write", t, -1);
    ck(put(in(mnt, "big"), big, sizeof big) == 0, "%s: write 3 MiB", t, -1);
    int many = mkdir(in(mnt, "d"), 0750);
    for (int i = 0; i < 300; i++)
        snprintf(n, sizeof n, "d/a-file-with-a-long-name-%d", i), many |= put(in(mnt, n), n, strlen(n));
    ck(many == 0, "%s: 300 files", t, many);
    many = 0;
    for (int i = 0; i < 300; i += 3)
        snprintf(n, sizeof n, "d/a-file-with-a-long-name-%d", i), many |= unlink(in(mnt, n));
    many |= symlink("small", in(mnt, "sym")) | link(in(mnt, "small"), in(mnt, "hard")) | rename(in(mnt, "big"), in(mnt, "d/big"));
    many |= setxattr(in(mnt, "small"), "user.a", "xyz", 3, 0) | mkfifo(in(mnt, "fifo"), 0600);
    ck(many == 0, "%s: unlink, link, rename, xattr", t, many);
    no(rename(in(mnt, "small"), in(dir, "small")), EXDEV, "rename to another file system");
    /* 共有の写し */
    int f = open(in(mnt, "map"), O_RDWR | O_CREAT | O_CLOEXEC, 0644);
    ftruncate(f, 8 * BS);
    char *p = mmap(NULL, 8 * BS, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
    if (p != MAP_FAILED)
        memcpy(p + 5 * BS, "mapped", 6), munmap(p, 8 * BS);
    close(f);
    no(open(l.dev, O_RDONLY | O_EXCL | O_CLOEXEC), EBUSY, "O_EXCL on a mounted device");
    ck(umount(mnt) == 0, "%s: umount", t, -1);
    /* mkfs や e2fsck が、すぐに使える */
    f = open(l.dev, O_RDWR | O_EXCL | O_CLOEXEC);
    ck(f >= 0, "%s: O_EXCL right after the umount", t, f), close(f), fsync(l.fd), close(l.fd);
    ck(sb16(img, 58) == 1 && !(sb16(img, 96) & 4), "%s: clean after the umount", t, sb16(img, 58));
    l = attach(img, 0);
    ck(mount(l.dev, mnt, t, 0, NULL) == 0, "%s: mount again", t, -1);
    char v[8] = "";
    ck(same(in(mnt, "small"), "hello\n", 6) && same(in(mnt, "hard"), "hello\n", 6) && same(in(mnt, "sym"), "hello\n", 6) && same(in(mnt, "d/big"), big, sizeof big), "%s: the same files", t, -1);
    ck(getxattr(in(mnt, "small"), "user.a", v, 8) == 3 && !memcmp(v, "xyz", 3), "%s: the xattr", t, -1);
    many = 0;
    for (int i = 0; i < 300; i++) {
        snprintf(n, sizeof n, "d/a-file-with-a-long-name-%d", i);
        many += i % 3 ? !same(in(mnt, n), n, strlen(n)) : access(in(mnt, n), F_OK) == 0;
    }
    ck(many == 0, "%s: the directory", t, many);
    f = open(in(mnt, "map"), O_RDONLY | O_CLOEXEC);
    ck(pread(f, v, 6, 5 * BS) == 6 && !memcmp(v, "mapped", 6), "%s: the mapped page", t, -1), close(f);
    yes(umount(mnt), "umount"), close(l.fd);
}

/* mount の答え */
static void answers(void) {
    char img[300], e2[300];
    snprintf(img, sizeof img, "%s/a.img", dir), snprintf(e2, sizeof e2, "%s/ext2.img", dir);
    mkfs(img, 4, 4096);
    struct loop l = attach(img, 0);
    no(mount(l.dev, mnt, "ext4", 0, "nosuch"), EINVAL, "an unknown option");
    no(mount(l.dev, mnt, "ext4", 0, "errors=maybe"), EINVAL, "errors=maybe");
    yes(mount(l.dev, mnt, "ext4", 0, "noload"), "noload with a clean journal"), yes(umount(mnt), "umount it");
    no(mount(l.dev, mnt, "ext2", 0, NULL), EINVAL, "ext4 as ext2");
    no(mount(l.dev, mnt, "ext3", 0, NULL), EINVAL, "ext4 as ext3");
    no(mount(in(dir, "nothing"), mnt, "ext4", 0, NULL), ENOENT, "no such device");
    no(mount(img, mnt, "ext4", 0, NULL), ENOTBLK, "a file, not a device");
    int ex = open(l.dev, O_RDONLY | O_EXCL | O_CLOEXEC);
    no(mount(l.dev, mnt, "ext4", 0, NULL), EBUSY, "a device held with O_EXCL"), close(ex);
    yes(mount(l.dev, mnt, "ext4", 0, "errors=remount-ro,commit=30"), "options");
    CK(shown(mnt, "errors=remount-ro"), "errors=remount-ro in mountinfo");
    /* 同じ装置をもう 1 度: 同じもの */
    no(mount(l.dev, mnt2, "ext4", MS_RDONLY, NULL), EBUSY, "again, read-only");
    yes(mount(l.dev, mnt2, "ext4", 0, NULL), "again");
    put(in(mnt, "x"), "x", 1);
    CK(same(in(mnt2, "x"), "x", 1), "the same files in both");
    yes(umount(mnt), "umount the first"), yes(put(in(mnt2, "y"), "y", 1), "write to the second");
    /* 読むだけに、書けるように */
    int f = open(in(mnt2, "x"), O_WRONLY | O_CLOEXEC);
    no(mount(NULL, mnt2, NULL, MS_REMOUNT | MS_RDONLY, NULL), EBUSY, "remount ro with a writer"), close(f);
    yes(mount(NULL, mnt2, NULL, MS_REMOUNT | MS_RDONLY, NULL), "remount ro");
    no(put(in(mnt2, "z"), "z", 1), EROFS, "write after remount ro");
    CK(!(sb16(img, 96) & 4), "clean after remount ro");
    yes(mount(NULL, mnt2, NULL, MS_REMOUNT, NULL), "remount rw");
    yes(put(in(mnt2, "z"), "z", 1), "write after remount rw");
    yes(umount(mnt2), "umount the second"), close(l.fd);
    /* 読むだけの装置 */
    l = attach(img, 1);
    no(mount(l.dev, mnt, "ext4", 0, NULL), EACCES, "a read-only device");
    yes(mount(l.dev, mnt, "ext4", MS_RDONLY, NULL), "a read-only device, read-only");
    CK(same(in(mnt, "z"), "z", 1) && same(in(mnt, "y"), "y", 1), "read it");
    no(put(in(mnt, "w"), "w", 1), EROFS, "write to it");
    no(mount(NULL, mnt, NULL, MS_REMOUNT, NULL), EACCES, "remount it rw");
    yes(umount(mnt), "umount it"), close(l.fd);
    /* ext4 でないもの */
    f = open(in(dir, "z.img"), O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0600), ftruncate(f, 1 << 20), close(f);
    l = attach(in(dir, "z.img"), 0);
    no(mount(l.dev, mnt, "ext4", 0, NULL), EINVAL, "zeros"), close(l.fd);
    /* ext2 は ext4 としても */
    l = attach(e2, 0);
    yes(mount(l.dev, mnt, "ext4", 0, NULL), "ext2 as ext4");
    CK(same(in(mnt, "small"), "hello\n", 6), "read it as ext4"), yes(umount(mnt), "umount it"), close(l.fd);
    unlink(in(dir, "z.img")), unlink(img);
}

/* こわれたディレクトリを読んだあと: errors=continue は書けて、remount-ro は EROFS。どちらも外せて、印がのこる */
static void broken(void) {
    char img[300];
    snprintf(img, sizeof img, "%s/b.img", dir);
    for (int ro = 0; ro < 3; ro++) {
        mkfs(img, 4, 4096);
        int f = open(img, O_WRONLY | O_CLOEXEC);
        pwrite(f, "\3\0\0\0\3\0\377\2", 8, (4 + ITABLE + 1) * BS); /* lost+found のはじめの項目の長さが 3 */
        if (ro == 2)
            pwrite(f, "\2", 1, 1024 + 60); /* s_errors */
        close(f);
        struct loop l = attach(img, 0);
        yes(mount(l.dev, mnt, "ext4", 0, ro == 1 ? "errors=remount-ro" : ""), "mount a broken one");
        yes(put(in(mnt, "before"), "x", 1), "write before");
        DIR *d = opendir(in(mnt, "lost+found"));
        while (d && readdir(d))
            ;
        closedir(d);
        if (ro)
            no(put(in(mnt, "after"), "x", 1), EROFS, ro == 1 ? "errors=remount-ro: no more writes" : "s_errors is remount-ro: no more writes");
        else
            yes(put(in(mnt, "after"), "x", 1), "errors=continue: still writes");
        yes(umount(mnt), "umount it"), close(l.fd);
        CK(sb16(img, 58) & 2, "marked for e2fsck");
    }
    unlink(img);
}

/* fsopen と fsconfig の道 (いまの util-linux の mount): オプションは 1 つずつ */
static void newway(void) {
    char img[300];
    snprintf(img, sizeof img, "%s/n.img", dir);
    mkfs(img, 4, 4096);
    struct loop l = attach(img, 0);
    for (int wrong = 0; wrong < 2; wrong++) {
        int f = syscall(SYS_fsopen, "ext4", 1);
        yes(syscall(SYS_fsconfig, f, 1, "source", l.dev, 0), "fsconfig source");
        yes(syscall(SYS_fsconfig, f, 1, "errors", "remount-ro", 0), "fsconfig errors=remount-ro");
        yes(syscall(SYS_fsconfig, f, 0, "ro", NULL, 0), "fsconfig ro");
        long r = wrong ? syscall(SYS_fsconfig, f, 0, "nosuchoption", NULL, 0) : 0;
        if (r == 0)
            r = syscall(SYS_fsconfig, f, 6, NULL, NULL, 0);
        if (wrong)
            no(r, EINVAL, "fsconfig: an option nobody knows");
        else {
            yes(r, "fsconfig create");
            int m = syscall(SYS_fsmount, f, 1, 0);
            yes(syscall(SYS_move_mount, m, "", AT_FDCWD, mnt, 4), "move_mount"), close(m);
            struct statfs s;
            yes(statfs(mnt, &s), "statfs"), CK(s.f_flags & 1, "it is read-only");
            CK(shown(mnt, "errors=remount-ro"), "its options are in mountinfo");
            f = close(f), f = syscall(SYS_fspick, AT_FDCWD, mnt, 1);
            yes(syscall(SYS_fsconfig, f, 1, "errors", "continue", 0), "fspick: errors=continue");
            yes(syscall(SYS_fsconfig, f, 7, NULL, NULL, 0), "reconfigure");
            CK(!shown(mnt, "errors=remount-ro"), "it changed");
            yes(umount(mnt), "umount it");
        }
        close(f);
    }
    close(l.fd), unlink(img);
}

/* とちゅうでやめたマウントは、装置をすぐ放す */
static void given_up(void) {
    char img[300], file[300];
    snprintf(img, sizeof img, "%s/g.img", dir), snprintf(file, sizeof file, "%s/afile", dir);
    mkfs(img, 4, 4096), put(file, "x", 1);
    struct loop l = attach(img, 0);
    for (int i = 0; i < 4; i++) {
        if (i == 0)
            no(mount(l.dev, file, "ext4", 0, ""), ENOTDIR, "mount on a file");
        else if (i == 1) {
            int f = syscall(SYS_fsopen, "ext4", 1);
            syscall(SYS_fsconfig, f, 1, "source", l.dev, 0);
            yes(syscall(SYS_fsconfig, f, 6, NULL, NULL, 0), "fsconfig create"), close(f);
        } else if (i == 2) {
            int f = syscall(SYS_fsopen, "ext4", 1);
            syscall(SYS_fsconfig, f, 1, "source", l.dev, 0), syscall(SYS_fsconfig, f, 6, NULL, NULL, 0);
            close(syscall(SYS_fsmount, f, 1, 0)), close(f);
        } else {
            int f = open(img, O_WRONLY | O_CLOEXEC);
            pwrite(f, "\xa4\x81", 2, 4 * BS + 256), fsync(f), close(f); /* 根の inode がファイル */
            no(mount(l.dev, mnt, "ext4", 0, ""), EUCLEAN, "the root is not a directory");
        }
        int x = open(l.dev, O_RDONLY | O_EXCL | O_CLOEXEC);
        CK(x >= 0, "and the device is free at once"), close(x);
    }
    close(l.fd), unlink(img), unlink(file);
}

/* user namespace の root には、マウントさせない */
static void unprivileged(void) {
    char img[300];
    snprintf(img, sizeof img, "%s/u.img", dir), mkfs(img, 4, 2048);
    struct loop l = attach(img, 0);
    chmod(l.dev, 0666);
    pid_t p = fork();
    if (!p) {
        if (setresuid(1000, 1000, 1000) || unshare(CLONE_NEWUSER | CLONE_NEWNS))
            _exit(9);
        _exit(mount(l.dev, "/", "ext4", 0, NULL) == -1 && errno == EPERM ? 0 : 1);
    }
    int st = -1;
    waitpid(p, &st, 0);
    ck(st == 0 || st == 9 << 8, "mount in a user namespace is EPERM", "", st);
    chmod(l.dev, 0660), close(l.fd), unlink(img);
}

/* 開いたまま外す (MNT_DETACH): 閉じるまで使え、閉じたら装置が空く */
static void detach(void) {
    char img[300], b[4] = "";
    snprintf(img, sizeof img, "%s/l.img", dir), mkfs(img, 4, 4096);
    struct loop l = attach(img, 0);
    yes(mount(l.dev, mnt, "ext4", 0, NULL), "mount for MNT_DETACH");
    int f = open(in(mnt, "f"), O_RDWR | O_CREAT | O_CLOEXEC, 0644);
    no(umount(mnt), EBUSY, "umount with an open file");
    yes(umount2(mnt, MNT_DETACH), "MNT_DETACH");
    CK(write(f, "abc", 3) == 3 && fsync(f) == 0 && pread(f, b, 3, 0) == 3 && !memcmp(b, "abc", 3), "write after MNT_DETACH");
    int ex = open(l.dev, O_RDONLY | O_EXCL | O_CLOEXEC);
    ck(ex == -1 && errno == EBUSY, "%s", "the device is still held", ex), close(ex);
    write(f, "def", 3), close(f);
    for (int i = 0; i < 100 && (ex = open(l.dev, O_RDONLY | O_EXCL | O_CLOEXEC)) < 0; i++)
        usleep(20000);
    ck(ex >= 0, "%s", "the device is free after the last close", ex), close(ex);
    yes(mount(l.dev, mnt, "ext4", 0, NULL), "mount it again"), CK(same(in(mnt, "f"), "abcdef", 6), "all written");
    /* 消したファイルを開いたまま外すと、閉じたときに場所がもどる */
    struct statfs a, z;
    statfs(mnt, &a);
    f = open(in(mnt, "gone"), O_RDWR | O_CREAT | O_CLOEXEC, 0644), write(f, big, sizeof big), unlink(in(mnt, "gone"));
    umount2(mnt, MNT_DETACH), close(f);
    for (int i = 0; i < 100 && mount(l.dev, mnt, "ext4", 0, NULL) < 0; i++)
        usleep(20000);
    statfs(mnt, &z);
    ck(z.f_bfree == a.f_bfree && z.f_ffree == a.f_ffree, "%s", "an unlinked file gives its blocks back", z.f_bfree - a.f_bfree);
    yes(umount(mnt), "umount"), close(l.fd), unlink(img);
}

/* とちゅうの像 (fsync したあとに写したもの): ジャーナルの再生 */
static void replay(void) {
    char img[300], cut[300];
    snprintf(img, sizeof img, "%s/r.img", dir), snprintf(cut, sizeof cut, "%s/cut.img", dir), mkfs(img, 4, 4096);
    struct loop l = attach(img, 0);
    yes(mount(l.dev, mnt, "ext4", 0, NULL), "mount for the replay");
    mkdir(in(mnt, "d"), 0755);
    for (int i = 0; i < 40; i++) {
        char n[32];
        snprintf(n, sizeof n, "d/%d", i), put(in(mnt, n), n, strlen(n));
    }
    int f = open(in(mnt, "d/0"), O_WRONLY | O_CLOEXEC);
    yes(syncfs(f), "syncfs"), close(f);
    put(in(mnt, "last"), "last", 4), f = open(in(mnt, "last"), O_WRONLY | O_CLOEXEC);
    yes(fsync(f), "fsync"), close(f), fsync(l.fd);
    copy(img, cut);
    CK(sb16(cut, 96) & 4, "the copy needs a recovery");
    yes(umount(mnt), "umount"), close(l.fd);
    l = attach(cut, 1);
    no(mount(l.dev, mnt, "ext4", MS_RDONLY, NULL), EROFS, "a recovery on a read-only device");
    yes(mount(l.dev, mnt, "ext4", MS_RDONLY, "noload"), "noload"), yes(umount(mnt), "umount it"), close(l.fd);
    CK(sb16(cut, 96) & 4, "still needs a recovery");
    /* 読むだけのマウントでも、書ける装置なら再生する */
    l = attach(cut, 0);
    no(mount(l.dev, mnt, "ext4", 0, "noload"), EINVAL, "noload when it needs a recovery, not read-only");
    yes(mount(l.dev, mnt, "ext4", MS_RDONLY, NULL), "a recovery, read-only");
    int miss = !same(in(mnt, "last"), "last", 4);
    for (int i = 0; i < 40; i++) {
        char n[32];
        snprintf(n, sizeof n, "d/%d", i), miss += !same(in(mnt, n), n, strlen(n));
    }
    ck(miss == 0, "%s", "every synced file is there", miss);
    yes(umount(mnt), "umount it"), close(l.fd);
    CK(!(sb16(cut, 96) & 4), "clean after the recovery");
    unlink(img), unlink(cut);
}

/* いっぱい: ここだけが ENOSPC で、消せばもどる。像を置いた tmpfs がいっぱいなら、fsync がしくじる */
static void full(void) {
    char img[300];
    struct statfs a, z;
    snprintf(img, sizeof img, "%s/f.img", dir), mkfs(img, 4, 2048);
    struct loop l = attach(img, 0);
    yes(mount(l.dev, mnt, "ext4", 0, NULL), "mount a small one"), statfs(mnt, &a);
    int f = open(in(mnt, "f"), O_WRONLY | O_CREAT | O_CLOEXEC, 0644), e = 0;
    long n = 0;
    for (ssize_t r; n < 64 << 20 && ((r = write(f, big, 1 << 20)) > 0 || (e = errno, 0));)
        n += r;
    ck(e == ENOSPC && n > 2 << 20, "%s", "ENOSPC", n), yes(put(in(dir, "other"), "x", 1), "the other file system still writes");
    yes(fsync(f), "fsync when full"), close(f), yes(unlink(in(mnt, "f")), "unlink"), sync(), statfs(mnt, &z);
    ck(z.f_bfree == a.f_bfree, "%s", "all blocks are back", z.f_bfree - a.f_bfree);
    yes(umount(mnt), "umount it"), close(l.fd), unlink(img), unlink(in(dir, "other"));
    yes(mount("tmpfs", mnt2, "tmpfs", 0, "size=6m"), "a small tmpfs");
    if (mkfs(in(mnt2, "i"), 4, 8192) < 0)
        CK(0, "mkfs there");
    l = attach(in(mnt2, "i"), 0);
    yes(mount(l.dev, mnt, "ext4", 0, NULL), "mount it");
    f = open(in(mnt, "f"), O_WRONLY | O_CREAT | O_CLOEXEC, 0644), n = 0;
    for (int i = 0; i < 8; i++)
        n += write(f, big, 1 << 20) == 1 << 20;
    int r = fsync(f);
    ck(r == -1 && (errno == EIO || errno == ENOSPC), "%s", "the backing file system is full: fsync fails", r), close(f);
    umount2(mnt, MNT_DETACH), close(l.fd);
    for (int i = 0; i < 100 && umount(mnt2) < 0; i++)
        usleep(50000);
    CK(!shown(mnt2, "tmpfs"), "the tmpfs is free again");
}

/* 入れ子: ext4 の中の像の ext4 */
static void nested(void) {
    char img[300];
    snprintf(img, sizeof img, "%s/n.img", dir), mkfs(img, 4, 8192);
    struct loop l = attach(img, 0);
    yes(mount(l.dev, mnt, "ext4", 0, NULL), "the outer one");
    CK(mkfs(in(mnt, "inner"), 4, 4096) == 0, "mkfs inside");
    struct loop k = attach(in(mnt, "inner"), 0);
    yes(mount(k.dev, mnt2, "ext4", 0, NULL), "the inner one");
    yes(put(in(mnt2, "f"), big, sizeof big), "write to the inner one");
    no(umount(mnt), EBUSY, "umount the outer one first");
    int f = open(in(mnt2, "f"), O_RDONLY | O_CLOEXEC);
    yes(fsync(f), "fsync the inner one"), close(f), sync();
    yes(umount(mnt2), "umount the inner one"), close(k.fd);
    k = attach(in(mnt, "inner"), 0);
    yes(mount(k.dev, mnt2, "ext4", MS_RDONLY, NULL), "the inner one again");
    CK(same(in(mnt2, "f"), big, sizeof big), "the same file"), yes(umount(mnt2), "umount it"), close(k.fd);
    yes(umount(mnt), "umount the outer one"), close(l.fd), unlink(img);
}

/* 何人もで: それぞれ自分のファイルを作り、書き、fsync し、読み、消す。となりで sync と、キャッシュを捨てる */
static const char *busy_dir;
static void *busy(void *arg) {
    long me = (long)arg, miss = 0;
    char n[64], *b = malloc(100000);
    for (int i = 0; i < 25; i++) {
        size_t len = 1000 + (me * 7919 + i * 104729) % 99000;
        memset(b, 'a' + (me + i) % 26, len);
        snprintf(n, sizeof n, "t%ld-%d", me, i);
        char p[600];
        snprintf(p, sizeof p, "%s/%s", busy_dir, n);
        miss += put(p, b, len) != 0;
        int f = open(p, O_RDONLY | O_CLOEXEC);
        miss += i % 4 == 0 && fsync(f) != 0;
        close(f);
        miss += !same(p, b, len);
        if (i % 2)
            miss += unlink(p) != 0;
    }
    free(b);
    return (void *)miss;
}
static void crowd(void) {
    char img[2][300];
    struct loop l[2];
    long miss = 0;
    for (int i = 0; i < 2; i++) {
        snprintf(img[i], 300, "%s/c%d.img", dir, i), mkfs(img[i], i ? 2 : 4, 8192), l[i] = attach(img[i], 0);
        yes(mount(l[i].dev, i ? mnt2 : mnt, i ? "ext2" : "ext4", 0, NULL), "mount for the crowd");
    }
    for (int i = 0; i < 2; i++) {
        pid_t c = fork();
        if (!c) {
            pthread_t t[4];
            busy_dir = i ? mnt2 : mnt;
            for (long k = 0; k < 4; k++)
                pthread_create(&t[k], NULL, busy, (void *)k);
            for (int k = 0; k < 4; k++) {
                void *r;
                pthread_join(t[k], &r), miss += (long)r;
            }
            _exit(miss != 0);
        }
    }
    int st, left = 2;
    while (left) {
        pid_t p = waitpid(-1, &st, WNOHANG);
        if (p > 0)
            left--, miss += st != 0;
        else {
            put("/proc/sys/vm/drop_caches", "3", 1), sync(), usleep(5000);
        }
    }
    ck(miss == 0, "%s", "8 threads on two file systems", miss);
    yes(umount(mnt), "umount one"), yes(umount(mnt2), "umount the other");
    for (int i = 0; i < 2; i++)
        close(l[i].fd);
}

/* 同じ番号の inode が 2 つのファイルシステムにあり、片方をもう片方の上にかぶせる: 名前と番号だけで引くと、とりちがえる */
static void twins(void) {
    char img[2][300], a[300], b[300], ad[300], bd[300], p[320], q[320];
    struct loop l[2];
    struct stat s, u;
    long miss = 0;
    for (int i = 0; i < 2; i++) {
        snprintf(img[i], 300, "%s/c%d.img", dir, i), mkfs(img[i], 4, 4096), l[i] = attach(img[i], 0);
        yes(mount(l[i].dev, i ? mnt2 : mnt, "ext4", 0, NULL), "mount a twin");
    }
    snprintf(a, 300, "%s/x", mnt), snprintf(b, 300, "%s/x", mnt2), snprintf(ad, 300, "%s/d", mnt), snprintf(bd, 300, "%s/d", mnt2);
    miss |= put(a, "A", 1) | put(b, "B", 1) | mkdir(ad, 0755) | mkdir(bd, 0755);
    snprintf(p, 320, "%s/1", ad), snprintf(q, 320, "%s/1", bd);
    miss |= put(p, "a1", 2) | put(q, "b1", 2);
    stat(a, &s), stat(b, &u);
    ck(!miss && s.st_ino == u.st_ino && s.st_dev != u.st_dev, "%s", "the twins have the same inode numbers", s.st_ino);
    for (int i = 0; i < 20; i++)
        miss += !same(a, "A", 1) + !same(b, "B", 1) + !same(p, "a1", 2) + !same(q, "b1", 2);
    yes(mount(b, a, NULL, MS_BIND, NULL), "bind a file over its twin"), yes(mount(bd, ad, NULL, MS_BIND, NULL), "bind a directory over its twin");
    for (int i = 0; i < 20; i++) {
        miss += !same(a, i ? "BB" : "B", i ? 2 : 1) + !same(p, "b1", 2);
        /* 親のディレクトリも、カーネルの表にいるように */
        miss += put(in(mnt, "t"), "t", 1) | unlink(in(mnt, "t")), miss += !same(a, i ? "BB" : "B", i ? 2 : 1);
        miss += stat(a, &s) != 0 || s.st_dev != u.st_dev;
        int f = open(a, O_WRONLY | O_CLOEXEC);
        miss += f < 0 || fstat(f, &s) != 0 || s.st_dev != u.st_dev || write(f, "BB", 2) != 2;
        close(f);
        snprintf(p, 320, "%s/n%d", ad, i);
        miss += put(p, "new", 3) != 0;
        if (i % 2)
            miss += unlink(p) != 0;
        snprintf(p, 320, "%s/1", ad);
    }
    ck(miss == 0, "%s", "the one on top answers", miss);
    no(unlink(a), EBUSY, "unlink what is mounted on");
    yes(umount(a), "umount the file"), yes(umount(ad), "umount the directory");
    miss = 0;
    for (int i = 0; i < 20; i++) {
        miss += !same(a, "A", 1) + !same(b, "BB", 2) + !same(p, "a1", 2);
        snprintf(q, 320, "%s/n%d", ad, i), miss += access(q, F_OK) == 0;
        snprintf(q, 320, "%s/n%d", bd, i), miss += (access(q, F_OK) == 0) != (i % 2 == 0);
    }
    ck(miss == 0, "%s", "and the one below is as it was", miss);
    /* 片方だけ読むだけに */
    yes(mount(NULL, mnt2, NULL, MS_REMOUNT | MS_RDONLY, NULL), "one twin read-only");
    no(open(b, O_WRONLY | O_CLOEXEC), EROFS, "write to it"), no(open(in(mnt2, "y"), O_CREAT | O_WRONLY | O_CLOEXEC, 0644), EROFS, "create in it"), no(unlink(b), EROFS, "unlink in it");
    ck(same(b, "BB", 2) && put(a, "AA", 2) == 0 && put(in(mnt, "y"), "y", 1) == 0 && unlink(in(mnt, "y")) == 0, "%s", "the other is not", -1);
    yes(umount(mnt), "umount one twin"), yes(umount(mnt2), "umount the other twin");
    for (int i = 0; i < 2; i++)
        close(l[i].fd);
}

/* 作る・開く・消すのとちゅうに外す: 外せたなら、もうだれも使っていない (すぐ O_EXCL で開ける、きれいに止めた印)。外せないなら EBUSY。
   像は in_dir に (tmpfs なら、マウントも外すのも速いので、開いているとちゅうの人にあたりやすい) */
static void comego_in(const char *in_dir) {
    char img[300], b[16];
    long miss = 0, out = 0, busy_n = 0, odd = 0, dirty = 0;
    snprintf(img, sizeof img, "%s/c0.img", in_dir), mkfs(img, 4, 8192);
    struct loop l = attach(img, 0);
    struct statfs s, e;
    yes(mount(l.dev, mnt, "ext4", 0, NULL), "mount to come and go");
    mkdir(in(mnt, "w"), 0777), sync(), statfs(mnt, &s);
    int *stop = mmap(NULL, BS, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pid_t c[3];
    for (int k = 0; k < 3; k++)
        if (!(c[k] = fork())) {
            char p[400];
            for (unsigned i = 0; !*stop; i++) {
                int n = snprintf(b, sizeof b, "%d-%u", k, i);
                snprintf(p, sizeof p, "%s/w/%d-%u", mnt, k, i % 8);
                int f = open(p, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
                if (f < 0) {
                    miss += errno != ENOENT, usleep(50);
                    continue;
                }
                miss += write(f, b, n) != n;
                close(f);
                f = open(p, O_RDONLY | O_CLOEXEC);
                miss += f < 0 ? errno != ENOENT : read(f, p + 380, 16) != n || memcmp(p + 380, b, n);
                if (f >= 0)
                    close(f);
                struct stat st;
                for (int j = 0; j < 40; j++)
                    miss += stat(p, &st) < 0 && errno != ENOENT;
                if (i % 3 == 0)
                    miss += unlink(p) < 0 && errno != ENOENT;
            }
            _exit(miss != 0);
        }
    for (int i = 0; i < 400; i++) {
        if (umount(mnt) < 0) {
            busy_n++, odd += errno != EBUSY, usleep(i * 37 % 400);
            continue;
        }
        out++;
        int f = open(l.dev, O_RDWR | O_EXCL | O_CLOEXEC);
        odd += f < 0, close(f);
        dirty += (sb16(l.dev, 58) & 1) != 1;
        odd += mount(l.dev, mnt, "ext4", 0, NULL) != 0;
        usleep(i * 37 % 400);
    }
    *stop = 1;
    for (int k = 0, st; k < 3; k++)
        waitpid(c[k], &st, 0), miss += st != 0;
    printf("     unmounted %ld times, busy %ld times\n", out, busy_n);
    ck(out > 5 && odd == 0, "%s", "umount while others open and create", odd);
    ck(dirty == 0, "%s", "every umount left it clean", dirty);
    ck(miss == 0, "%s", "and they never saw anything else", miss);
    for (int i = 0; i < 24; i++) {
        char n[16];
        snprintf(n, sizeof n, "w/%d-%d", i / 8, i % 8), unlink(in(mnt, n));
    }
    sync(), statfs(mnt, &e);
    ck(s.f_bfree == e.f_bfree && s.f_ffree == e.f_ffree, "%s", "nothing leaked", s.f_bfree - e.f_bfree);
    yes(umount(mnt), "umount for good"), close(l.fd);
}

static void comego(void) {
    comego_in(dir);
    yes(mount("t", mnt2, "tmpfs", 0, NULL), "a tmpfs for the image"), comego_in(mnt2), yes(umount(mnt2), "umount the tmpfs");
}

/* loop がひとつも残っていない (この像を指すもの) */
static void leaks(void) {
    int left = 0;
    for (int tries = 0; tries < 50; tries++, usleep(20000)) {
        left = 0;
        for (int i = 0; i < 8; i++) {
            char d[32];
            struct loop_info64 k;
            snprintf(d, sizeof d, "/dev/loop%d", i);
            int f = open(d, O_RDONLY | O_CLOEXEC);
            left += f >= 0 && ioctl(f, LOOP_GET_STATUS64, &k) == 0, close(f);
        }
        if (!left)
            break;
    }
    ck(left == 0, "%s", "every loop is free", left);
}

int main(int argc, char **argv) {
    /* test/mountcmds.sh のために: extmount mkfs FILE KIND BLOCKS (像を作る)、extmount attach FILE SEC (SEC 秒、loop につなぐ) */
    if (argc == 5 && !strcmp(argv[1], "mkfs"))
        return mkfs(argv[2], atoi(argv[3]), atoi(argv[4])) != 0;
    if (argc == 4 && !strcmp(argv[1], "attach"))
        return attach(argv[2], 0), sleep(atoi(argv[3])), 0;
    snprintf(dir, sizeof dir, "%s/extmount.%d", argc > 1 ? argv[1] : "/tmp", getpid());
    snprintf(mnt, sizeof mnt, "%s/m", dir), snprintf(mnt2, sizeof mnt2, "%s/m2", dir);
    if (mkdir(dir, 0755) || mkdir(mnt, 0755) || mkdir(mnt2, 0755) || unshare(CLONE_NEWNS) || mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL)) {
        perror("extmount");
        return 1;
    }
    for (size_t i = 0; i < sizeof big; i++)
        big[i] = i * 2654435761u >> 13;
    void (*all[])(void) = {answers, broken, newway, given_up, unprivileged, detach, replay, full, nested, crowd, twins, comego, leaks};
    kinds(2), kinds(3), kinds(4);
    for (size_t i = 0; i < sizeof all / sizeof *all; i++)
        all[i]();
    if (!getenv("KEEP")) {
        const char *f[] = {"ext2.img", "ext3.img", "ext4.img", "c0.img", "c1.img", "m", "m2"};
        for (int i = 0; i < 7; i++)
            remove(in(dir, f[i]));
        rmdir(dir);
    }
    printf("extmount: %d failed\n", bad);
    return bad != 0;
}
