// MAP_PRIVATE で写して読んだだけのページに、あとからの write / ftruncate / 穴あけが映るか (Linux では、まだ書いていない私有の
// 写しはページキャッシュのページそのものなので、映る)。ページで持たないファイルシステム (ブロックが 4 KiB でない ext4 と vfat:
// kernel/src/vm.rs の own) でも同じ答えになること。
//   privwrite [-i WORK] DIR...   DIR ごとに、そこのファイルで。-i なら (root で) WORK に 1 KiB のブロックの ext4 と FAT16 の小さな像を
//                                作って loop でマウントし、そこでも
//   - 読んだページに自分と子が pwrite すると、写しに映る (ページのとちゅうだけ、ページをまたぐもの、まるごと)
//   - 私有の写しに書いたページ (コピーオンライト) は、あとの write で変わらない
//   - 共有の写しが先にあれば、そこへのメモリの書きこみも私有の写しに映る
//   - 切りつめると、残った終わりのページの、終わりの先は 0。穴をあけたところは 0
//   - 書く人と、写して読みつづける人を同時に: write が返ったあとは、もう前の中身が見えない
//   - 書く人と、大きなアドレス空間の fork を同時に: 子の写しにも、前の中身が残らない
// しくじった数を終了コードで。Linux でも動く (みな ok)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/loop.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

enum { PG = 4096, PAGES = 16, LEN = PG * PAGES };
static int fails, checks;
static const char *where;

static void check(const char *what, long got, long want) {
    checks++;
    if (got != want) {
        fails++;
        printf("FAIL %s: %s: got %ld, want %ld\n", where, what, got, want);
        fflush(stdout);
    }
}

// fd の off から n バイトを c で
static int fill(int fd, long off, long n, int c) {
    static char b[LEN];
    memset(b, c, n);
    return pwrite(fd, b, n, off) == n ? 0 : -1;
}

// 子が fd の off から n バイトを c で書く (ほかのアドレス空間から)
static int child_fill(int fd, long off, long n, int c) {
    pid_t p = fork();
    if (p == 0)
        _exit(fill(fd, off, n, c) ? 1 : 0);
    int st = -1;
    waitpid(p, &st, 0);
    return WIFEXITED(st) && WEXITSTATUS(st) == 0 ? 0 : -1;
}

// m の [from, to) がみな c なら 1
static int all(const volatile unsigned char *m, long from, long to, int c) {
    for (long i = from; i < to; i++)
        if (m[i] != c)
            return 0;
    return 1;
}

// みなのページを読む (写しにページを入れる)
static long touch_all(const volatile unsigned char *m) {
    long s = 0;
    for (long i = 0; i < LEN; i += PG)
        s += m[i];
    return s;
}

static void basic(const char *path) {
    int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        check("create", -errno, 0);
        return;
    }
    check("fill a", fill(fd, 0, LEN, 'a'), 0);
    check("fsync", fsync(fd), 0);
    unsigned char *p = mmap(NULL, LEN, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    check("mmap private", p != MAP_FAILED, 1);
    if (p == MAP_FAILED)
        return;
    check("read the pages", touch_all(p), (long)'a' * PAGES);

    // ページのとちゅうだけ (自分で)
    check("pwrite inside page 1", fill(fd, PG + 100, 10, 'b'), 0);
    check("page 1: the written bytes", all(p, PG + 100, PG + 110, 'b'), 1);
    check("page 1: the bytes around", p[PG + 99] == 'a' && p[PG + 110] == 'a', 1);
    // ページをまたぐ (子が)
    check("child pwrite across pages 2 and 3", child_fill(fd, 3 * PG - 50, 100, 'c'), 0);
    check("pages 2 and 3: the written bytes", all(p, 3 * PG - 50, 3 * PG + 50, 'c'), 1);
    check("pages 2 and 3: the bytes around", p[3 * PG - 51] == 'a' && p[3 * PG + 50] == 'a', 1);
    // まるごと (子が)、2 度
    check("child pwrite pages 4 and 5", child_fill(fd, 4 * PG, 2 * PG, 'd'), 0);
    check("pages 4 and 5", all(p, 4 * PG, 6 * PG, 'd'), 1);
    check("pwrite pages 4 and 5 again", fill(fd, 4 * PG, 2 * PG, 'e'), 0);
    check("pages 4 and 5 again", all(p, 4 * PG, 6 * PG, 'e'), 1);
    // write(2) と O_APPEND でない lseek の道
    check("lseek", lseek(fd, 6 * PG + 7, SEEK_SET), 6 * PG + 7);
    check("write", write(fd, "ffff", 4), 4);
    check("page 6", all(p, 6 * PG + 7, 6 * PG + 11, 'f') && p[6 * PG + 6] == 'a' && p[6 * PG + 11] == 'a', 1);
    // read でも同じものが見える
    char one = 0;
    check("pread", pread(fd, &one, 1, 6 * PG + 8) == 1 && one == 'f', 1);

    // 私有の写しに書いたページは、あとの write で変わらない (自分のもの)
    p[8 * PG] = 'X';
    check("pwrite page 8 after a private write", fill(fd, 8 * PG, PG, 'g'), 0);
    check("page 8 stays private", p[8 * PG] == 'X' && all(p, 8 * PG + 1, 9 * PG, 'a'), 1);
    check("pread page 8", pread(fd, &one, 1, 8 * PG) == 1 && one == 'g', 1);

    // fork した子の写しにも映る (子は親の表を受けついでいる)
    pid_t c = fork();
    if (c == 0) {
        int bad = fill(fd, 9 * PG, PG, 'h') != 0 || !all(p, 9 * PG, 10 * PG, 'h') || p[8 * PG] != 'X';
        _exit(bad);
    }
    int st = -1;
    waitpid(c, &st, 0);
    check("a forked child writes and sees page 9", st, 0);
    check("the parent sees page 9", all(p, 9 * PG, 10 * PG, 'h'), 1);

    // 共有の写しが先にあれば、そこへのメモリの書きこみも私有の写しに映る
    int fd2 = open(path, O_RDWR);
    unsigned char *s = mmap(NULL, LEN, PROT_READ | PROT_WRITE, MAP_SHARED, fd2, 0);
    unsigned char *q = MAP_FAILED;
    check("mmap shared", s != MAP_FAILED, 1);
    if (s != MAP_FAILED) {
        check("shared sees page 4", all(s, 4 * PG, 5 * PG, 'e'), 1);
        q = mmap(NULL, LEN, PROT_READ, MAP_PRIVATE, fd2, 0);
        check("mmap private again", q != MAP_FAILED, 1);
    }
    if (q != MAP_FAILED) {
        check("the second private mapping reads page 10", all(q, 10 * PG, 11 * PG, 'a'), 1);
        check("pwrite page 10", fill(fd, 10 * PG + 1, 1, 'i'), 0);
        check("shared sees it", s[10 * PG + 1], 'i');
        check("private sees it", q[10 * PG + 1], 'i');
        check("the first private mapping sees it", p[10 * PG + 1], 'i');
        s[10 * PG + 2] = 'j';
        check("a store through the shared mapping shows in the private one", q[10 * PG + 2], 'j');
        check("msync", msync(s, LEN, MS_SYNC), 0);
        check("after msync", q[10 * PG + 2] == 'j' && q[10 * PG + 1] == 'i' && q[10 * PG] == 'a', 1);
        munmap(q, LEN);
    }
    if (s != MAP_FAILED)
        munmap(s, LEN);
    close(fd2);

    // 穴あけ (ないファイルシステムもある): ページのとちゅうから、とちゅうまで
    check("read the pages again", touch_all(p) > 0, 1);
    if (fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 11 * PG + 500, 2 * PG) == 0) {
        check("the punched bytes are 0", all(p, 11 * PG + 500, 13 * PG + 500, 0), 1);
        check("the bytes around the hole", p[11 * PG + 499] == 'a' && p[13 * PG + 500] == 'a', 1);
    } else if (errno != EOPNOTSUPP) {
        check("punch hole", -errno, 0);
    }

    // 切りつめ: 残った終わりのページの、終わりの先は 0。伸ばしても 0
    check("the last pages", all(p, 14 * PG, 16 * PG, 'a'), 1);
    check("ftruncate shorter", ftruncate(fd, 14 * PG + 1000), 0);
    check("page 14 before the end", all(p, 14 * PG, 14 * PG + 1000, 'a'), 1);
    check("page 14 after the end is 0", all(p, 14 * PG + 1000, 15 * PG, 0), 1);
    check("ftruncate longer", ftruncate(fd, LEN), 0);
    check("page 14 after growing", all(p, 14 * PG, 14 * PG + 1000, 'a') && all(p, 14 * PG + 1000, 15 * PG, 0), 1);
    check("page 15 after growing is 0", all(p, 15 * PG, 16 * PG, 0), 1);
    check("pwrite page 15", fill(fd, 15 * PG, PG, 'k'), 0);
    check("page 15", all(p, 15 * PG, 16 * PG, 'k'), 1);

    munmap(p, LEN);
    close(fd);
}

// 書く人が 1 人、写して読みつづける人が READERS 人。書く人は、ファイルをまるごと k で書いて、write が返ってから done に k を置く。
// 読む人は、done を読んでからページを読む: それより前の中身が見えたら、しくじり
enum { READERS = 3, ROUNDS = 60 };

static void race(const char *path) {
    int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        check("create", -errno, 0);
        return;
    }
    check("fill 0", fill(fd, 0, LEN, 0), 0);
    volatile int *sh = mmap(NULL, PG, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    check("shared counters", sh != MAP_FAILED, 1);
    if (sh == MAP_FAILED)
        return;
    // sh[0] は done、sh[1] は終わりの印、sh[2 + i] は読む人 i の見つけた古いものの数、sh[8 + i] は読んだ回数
    pid_t r[READERS];
    for (int i = 0; i < READERS; i++) {
        r[i] = fork();
        if (r[i] == 0) {
            unsigned seed = i * 7919 + 1;
            while (!sh[1]) {
                // 写しなおす人と、写したままの人
                unsigned char *m = mmap(NULL, LEN, PROT_READ | (i == 1 ? PROT_WRITE : 0), MAP_PRIVATE, fd, 0);
                if (m == MAP_FAILED)
                    _exit(2);
                for (int n = 0; n < (i == 0 ? 8 : 400) && !sh[1]; n++) {
                    seed = seed * 1103515245 + 12345;
                    long at = (seed >> 8) % LEN;
                    int d = sh[0];
                    int v = ((volatile unsigned char *)m)[at];
                    if (v < d)
                        sh[2 + i]++;
                    sh[8 + i]++;
                }
                munmap(m, LEN);
            }
            _exit(0);
        }
    }
    int wrote = 0;
    for (int k = 1; k <= ROUNDS; k++) {
        // ページにそろわない大きさで、いくつかに分けて
        long at = 0;
        int ok = 1;
        while (at < LEN && ok) {
            long n = 3000 + (k * 37 + at) % 9000;
            if (n > LEN - at)
                n = LEN - at;
            ok = fill(fd, at, n, k) == 0;
            at += n;
        }
        if (!ok)
            break;
        sh[0] = k;
        wrote = k;
        if (k % 8 == 0)
            usleep(1000);
    }
    check("rounds written", wrote, ROUNDS);
    usleep(20000);
    sh[1] = 1;
    long reads = 0;
    for (int i = 0; i < READERS; i++) {
        int st = -1;
        waitpid(r[i], &st, 0);
        check("a reader ends", st, 0);
        check("stale bytes seen after write returned", sh[2 + i], 0);
        reads += sh[8 + i];
    }
    check("the readers read", reads > 0, 1);
    munmap((void *)sh, PG);
    close(fd);
}

// 大きなアドレス空間の fork (ページが多いと、とちゅうでゆずる) と、書く人を同時に: fork のあいだに write が外したページが、
// 子の写しに古いまま残らない
enum { FORKS = 24, BIG = 48 << 20 };

static void forks(const char *path) {
    int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        check("create", -errno, 0);
        return;
    }
    check("fill 0", fill(fd, 0, LEN, 0), 0);
    volatile int *sh = mmap(NULL, PG, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    check("shared counters", sh != MAP_FAILED, 1);
    if (sh == MAP_FAILED)
        return;
    // 書く人: sh[1] が立つまで、まるごと k で書いて、返ってから sh[0] に k を
    pid_t w = fork();
    if (w == 0) {
        for (int k = 1; k <= 250 && !sh[1]; k++) {
            if (fill(fd, 0, LEN, k))
                _exit(1);
            sh[0] = k;
            usleep(3000);
        }
        _exit(0);
    }
    unsigned char *pad = mmap(NULL, BIG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    volatile unsigned char *m = mmap(NULL, LEN, PROT_READ, MAP_PRIVATE, fd, 0);
    check("mmap", pad != MAP_FAILED && m != MAP_FAILED, 1);
    if (pad == MAP_FAILED || m == MAP_FAILED)
        return;
    for (long i = 0; i < BIG; i += PG)
        pad[i] = 1;
    long stale = 0, mine = 0;
    for (int n = 0; n < FORKS; n++) {
        touch_all(m);
        pid_t c = fork();
        if (c == 0) {
            int bad = 0;
            for (int r = 0; r < 4; r++)
                for (long i = 0; i < LEN; i += PG) {
                    int d = sh[0];
                    if (m[i + 5] < d)
                        bad++;
                }
            _exit(bad > 200 ? 200 : bad);
        }
        for (long i = 0; i < LEN; i += PG) {
            int d = sh[0];
            if (m[i + 7] < d)
                mine++;
        }
        int st = -1;
        waitpid(c, &st, 0);
        stale += WIFEXITED(st) ? WEXITSTATUS(st) : 1000;
    }
    sh[1] = 1;
    int st = -1;
    waitpid(w, &st, 0);
    check("the writer ends", st, 0);
    check("the writer wrote", sh[0] > 0, 1);
    check("stale bytes in the forked children", stale, 0);
    check("stale bytes in the forking parent", mine, 0);
    munmap(pad, BIG), munmap((void *)m, LEN), munmap((void *)sh, PG);
    close(fd);
}

static void run(const char *dir, const char *name) {
    char path[600];
    where = name;
    snprintf(path, sizeof path, "%s/privwrite.%d", dir, (int)getpid());
    int before = fails;
    basic(path);
    unlink(path);
    race(path);
    unlink(path);
    forks(path);
    unlink(path);
    printf("%s %s\n", fails == before ? "ok" : "FAIL", name);
    fflush(stdout);
}

// ---- 小さな像 (-i) ----

static void p16(uint8_t *p, unsigned v) { p[0] = v, p[1] = v >> 8; }
static void p32(uint8_t *p, uint32_t v) { p16(p, v & 0xffff), p16(p + 2, v >> 16); }
static void set(uint8_t *map, int i) { map[i / 8] |= 1 << i % 8; }

// 1 KiB のブロックが n こ (8193 まで)、組は 1 つの ext4 (extent、ジャーナルなし)。ブロック 1 にスーパーブロック、2 に組の表、
// 3 と 4 に使っている印、5 から inode の表、そのあとに根と lost+found
enum { BS = 1024, INODES = 128, ITABLE = INODES * 256 / BS };

static int mkext(const char *path, int n) {
    static uint8_t b[(5 + ITABLE + 2) * BS];
    memset(b, 0, sizeof b);
    int root = 5 + ITABLE, lost = root + 1, used = lost; // ブロック 1 から lost までが使っている (used こ)
    uint8_t *s = b + 1024, *g = b + 2 * BS, *bm = b + 3 * BS, *im = b + 4 * BS, *it = b + 5 * BS;
    // 印の i は、ブロック i + 1
    for (int i = 0; i < used; i++)
        set(bm, i);
    for (int i = n - 1; i < BS * 8; i++)
        set(bm, i);
    for (int i = 0; i < 11; i++)
        set(im, i);
    for (int i = INODES; i < BS * 8; i++)
        set(im, i);
    int nfree = n - 1 - used;
    p32(s, INODES), p32(s + 4, n), p32(s + 12, nfree), p32(s + 16, INODES - 11), p32(s + 20, 1);
    p32(s + 32, BS * 8), p32(s + 36, BS * 8), p32(s + 40, INODES);
    p16(s + 54, 0xffff), p16(s + 56, 0xef53), p16(s + 58, 1), p16(s + 60, 1);
    p32(s + 76, 1), p32(s + 84, 11), p16(s + 88, 256);
    p32(s + 92, 8);     // ext_attr
    p32(s + 96, 0x42);  // filetype、extents
    p32(s + 100, 0x43); // sparse_super、large_file、extra_isize
    for (int i = 0; i < 16; i++)
        s[104 + i] = 0x50 + i;
    p16(s + 348, 32), p16(s + 350, 32);
    p32(g, 3), p32(g + 4, 4), p32(g + 8, 5), p16(g + 12, nfree), p16(g + 14, INODES - 11), p16(g + 16, 2);
    // 根 (2) と lost+found (11)
    for (int k = 0; k < 2; k++) {
        uint8_t *i = it + (k ? 10 : 1) * 256, *d = b + (k ? lost : root) * BS;
        p16(i, k ? 040700 : 040755), p32(i + 4, BS), p16(i + 26, k ? 2 : 3), p32(i + 28, BS / 512);
        p32(i + 32, 0x80000), p16(i + 40, 0xf30a), p16(i + 42, 1), p16(i + 44, 4);
        p16(i + 56, 1), p32(i + 60, k ? lost : root), p16(i + 128, 32);
        p32(d, k ? 11 : 2), p16(d + 4, 12), d[6] = 1, d[7] = 2, d[8] = '.';
        p32(d + 12, 2), p16(d + 16, k ? BS - 12 : 12), d[18] = 2, d[19] = 2, d[20] = d[21] = '.';
        if (!k)
            p32(d + 24, 11), p16(d + 28, BS - 24), d[30] = 10, d[31] = 2, memcpy(d + 32, "lost+found", 10);
    }
    int f = open(path, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
    int ok = f >= 0 && ftruncate(f, (off_t)n * BS) == 0 && pwrite(f, b, sizeof b, 0) == (ssize_t)sizeof b && fsync(f) == 0;
    close(f);
    return ok ? 0 : -1;
}

// 16 MiB の FAT16 (クラスタは 2 KiB)
static int mkfat(const char *path) {
    enum { SECS = 32768, FAT = 32 };
    uint8_t s[512] = {0xeb, 0x3c, 0x90, 'a', 'i', 'o', 's', ' ', ' ', ' ', ' '};
    s[12] = 2, s[13] = 4, s[14] = 1, s[16] = 2, s[18] = 2;
    s[19] = SECS & 255, s[20] = SECS >> 8, s[21] = 0xf8, s[22] = FAT, s[24] = 32, s[26] = 64;
    s[36] = 0x80, s[38] = 0x29, s[39] = 1;
    memcpy(s + 43, "NO NAME    FAT16   ", 19);
    s[510] = 0x55, s[511] = 0xaa;
    uint8_t t[4] = {0xf8, 0xff, 0xff, 0xff};
    int f = open(path, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
    int ok = f >= 0 && ftruncate(f, SECS * 512) == 0 && pwrite(f, s, 512, 0) == 512 && pwrite(f, t, 4, 512) == 4 && pwrite(f, t, 4, 512 * (1 + FAT)) == 4
        && fsync(f) == 0;
    close(f);
    return ok ? 0 : -1;
}

// path を空いた loop に (AUTOCLEAR: 口を閉じて、マウントも外せば外れる)。つないだ口
static int attach(const char *path, char *dev, size_t len) {
    int c = open("/dev/loop-control", O_RDWR | O_CLOEXEC), f = open(path, O_RDWR | O_CLOEXEC), l = -1;
    for (int i = 0; i < 20 && l < 0; i++) {
        snprintf(dev, len, "/dev/loop%d", ioctl(c, LOOP_CTL_GET_FREE));
        l = open(dev, O_RDWR | O_CLOEXEC);
        struct loop_config k = {.fd = f, .info.lo_flags = LO_FLAGS_AUTOCLEAR};
        if (l >= 0 && ioctl(l, LOOP_CONFIGURE, &k) < 0)
            close(l), l = -1;
    }
    close(c), close(f);
    return l;
}

static void image(const char *work, const char *type, const char *name) {
    char img[600], mnt[600], dev[32];
    where = name;
    snprintf(img, sizeof img, "%s/privwrite.%d.img", work, (int)getpid());
    snprintf(mnt, sizeof mnt, "%s/privwrite.%d.mnt", work, (int)getpid());
    int made = strcmp(type, "vfat") ? mkext(img, 8192) : mkfat(img);
    check("make the image", made, 0);
    int l = made ? -1 : attach(img, dev, sizeof dev);
    if (l >= 0 && mkdir(mnt, 0700) == 0 && mount(dev, mnt, type, 0, "") == 0) {
        run(mnt, name);
        check("umount", umount(mnt), 0);
    } else {
        check("attach and mount the image", -errno, 0);
        printf("FAIL %s\n", name);
    }
    if (l >= 0)
        close(l);
    rmdir(mnt);
    unlink(img);
}

int main(int argc, char **argv) {
    const char *work = NULL;
    int a = 1;
    if (argc > 2 && !strcmp(argv[1], "-i"))
        work = argv[2], a = 3;
    if (a >= argc && !work) {
        fprintf(stderr, "usage: privwrite [-i WORK] DIR...\n");
        return 2;
    }
    for (; a < argc; a++)
        run(argv[a], argv[a]);
    if (work) {
        image(work, "ext4", "ext4 with 1 KiB blocks");
        image(work, "vfat", "vfat");
    }
    printf("privwrite: %d checks, %d failed\n", checks, fails);
    return fails > 255 ? 255 : fails;
}
