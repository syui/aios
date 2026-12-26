// ルートでないディスクの ext4 をマウントして使う (mount -t ext4 DEV DIR)。Linux でも同じ答え
//   ext4disk DEV DIR [again|ext2]   DEV はブロック装置 (中身は ext4 で、書ける)、DIR は空のディレクトリ (あいだに DIR.2 も使う)。
//   again は 2 度めの起動で: 前の回が残したものが、そのまま読めるか。ext2 なら DEV は ext2 (ジャーナルのないもの)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/swap.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>

static int bad;
static const char *dev, *dir;
static char dir2[200];

static void ok(int c, const char *what) {
    printf("%s %s%s%s\n", c ? "ok  " : "FAIL", what, c ? "" : ": ", c ? "" : strerror(errno));
    fflush(stdout);
    bad += !c;
}

/// r は -1 で、errno は e
static void no(long r, int e, const char *what) {
    int got = r == -1 ? errno : 0;
    if (got != e) printf("     errno %d (%s), wanted %d (%s)\n", got, strerror(got), e, strerror(e));
    ok(got == e, what);
}

static char *in(const char *d, const char *n) {
    static char b[8][300];
    static int k;
    k = (k + 1) % 8;
    snprintf(b[k], sizeof b[k], "%s/%s", d, n);
    return b[k];
}

static uint32_t mix(uint64_t x) {
    x ^= x >> 31, x *= 0x9e3779b97f4a7c15ull, x ^= x >> 29, x *= 0xbf58476d1ce4e5b9ull;
    return x >> 32;
}

static void fill(uint32_t *b, size_t n, uint32_t seed, uint64_t at) {
    for (size_t i = 0; i < n / 4; i++) b[i] = mix(((uint64_t)seed << 32) + at / 4 + i);
}

static int put(const char *p, uint32_t seed, size_t len) {
    static __thread uint32_t b[16384];
    int f = open(p, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    if (f < 0) return -1;
    for (size_t at = 0; at < len;) {
        size_t n = len - at < sizeof b ? len - at : sizeof b;
        fill(b, sizeof b, seed, at);
        if (write(f, b, n) != (ssize_t)n) return close(f), -1;
        at += n;
    }
    return close(f);
}

/// p の中身が put(p, seed, len) のものか
static int same(const char *p, uint32_t seed, size_t len) {
    static __thread uint32_t b[16384], w[16384];
    struct stat st;
    int f = open(p, O_RDONLY);
    if (f < 0) return 0;
    if (fstat(f, &st) || (size_t)st.st_size != len) return close(f), 0;
    for (size_t at = 0; at < len;) {
        ssize_t n = read(f, b, sizeof b);
        fill(w, sizeof w, seed, at);
        if (n <= 0 || memcmp(b, w, n)) return printf("     %s differs near %zu (read %zd)\n", p, at, n), close(f), 0;
        at += n;
    }
    close(f);
    return 1;
}

/// /proc/self/mountinfo の、そこの行 (なければ空)
static const char *mine(const char *at) {
    static char l[1000];
    char p[300];
    FILE *f = fopen("/proc/self/mountinfo", "r");
    snprintf(p, sizeof p, " %s ", at);
    while (f && fgets(l, sizeof l, f))
        if (strstr(l, p)) return fclose(f), l;
    if (f) fclose(f);
    return "";
}

static uint32_t sb32(int off) {
    uint32_t v = 0;
    int f = open(dev, O_RDONLY);
    // 装置の読みが、覚えたものでなくディスクのものになるように
    posix_fadvise(f, 0, 0, POSIX_FADV_DONTNEED);
    if (pread(f, &v, 4, 1024 + off) != 4) v = ~0u;
    close(f);
    return v;
}

/// ひとりじめで開けるか (だれもマウントしていない)
static int freed(void) {
    for (int i = 0; i < 50; i++) {
        int f = open(dev, O_RDONLY | O_EXCL);
        if (f >= 0) return close(f), 1;
        if (errno != EBUSY) return 0;
        usleep(20000);
    }
    return 0;
}

static void drop(void) {
    sync();
    int f = open("/proc/sys/vm/drop_caches", O_WRONLY);
    if (write(f, "3", 1) != 1) printf("     drop_caches: %s\n", strerror(errno));
    close(f);
}

static void basics(void) {
    struct stat a, b, r;
    struct statfs s;
    ok(!mount(dev, dir, "ext4", 0, ""), "mount -t ext4");
    ok(!stat(dev, &a) && !stat(dir, &b) && b.st_dev == a.st_rdev && b.st_ino == 2, "the root is inode 2 of that device");
    ok(!stat("/", &r) && r.st_dev != b.st_dev, "it is not the root's device");
    ok(!statfs(dir, &s) && s.f_type == 0xef53, "statfs says ext4");
    ok(strstr(mine(dir), " - ext4 ") && strstr(mine(dir), dev), "mountinfo has the type and the device");
    ok(!put(in(dir, "a"), 1, 3000000) && same(in(dir, "a"), 1, 3000000), "write and read a file");
    ok(access("/a", F_OK) == -1, "it is not in the root file system");
    ok(!mkdir(in(dir, "d"), 0755) && !put(in(dir, "d/b"), 2, 70000), "a file in a directory");
    ok(!rename(in(dir, "a"), in(dir, "d/a")) && same(in(dir, "d/a"), 1, 3000000), "rename");
    ok(!link(in(dir, "d/a"), in(dir, "l")) && !stat(in(dir, "l"), &a) && a.st_nlink == 2, "link");
    ok(!symlink("d/b", in(dir, "s")) && same(in(dir, "s"), 2, 70000), "symlink");
    ok(!setxattr(in(dir, "l"), "user.x", "hello", 5, 0) && getxattr(in(dir, "d/a"), "user.x", NULL, 0) == 5, "xattr");
    ok(!truncate(in(dir, "l"), 1000000) && same(in(dir, "l"), 1, 1000000), "truncate");
    int f = open(in(dir, "m"), O_CREAT | O_RDWR, 0644);
    ok(f >= 0 && !ftruncate(f, 1 << 20), "a sparse file");
    char *m = mmap(NULL, 1 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
    ok(m != MAP_FAILED, "mmap it");
    fill((void *)m, 1 << 20, 3, 0);
    ok(!munmap(m, 1 << 20) && !close(f) && same(in(dir, "m"), 3, 1 << 20), "written through the map");
    f = open(in(dir, "p"), O_CREAT | O_RDWR, 0644);
    ok(!fallocate(f, 0, 0, 4 << 20) && !fallocate(f, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 1 << 20, 1 << 20), "fallocate and punch");
    ok(!fstat(f, &a) && a.st_blocks == 3 * 2048, "3 MiB are left");
    close(f);
    f = open(in(dir, "o"), O_CREAT | O_RDWR | O_DIRECT, 0644);
    uint32_t *q = aligned_alloc(4096, 65536);
    fill(q, 65536, 4, 0);
    ok(f >= 0 && write(f, q, 65536) == 65536 && !close(f) && same(in(dir, "o"), 4, 65536), "O_DIRECT");
    free(q);
    f = open(in(dir, "d/b"), O_RDWR);
    ok(!fsync(f) && !fdatasync(f) && !syncfs(f), "fsync, fdatasync, syncfs");
    close(f);
}

/// ルートと同じ番号の inode を、いっしょに使う
static void twins(void) {
    struct stat st;
    char n[40];
    int hit = 0, wrong = 0;
    ok(!mkdir("/twin", 0755) && !mkdir(in(dir, "twin"), 0755), "a directory on both");
    ino_t here[400];
    for (int i = 0; i < 400; i++) {
        sprintf(n, "twin/%d", i);
        put(in(dir, n), 1000 + i, 5000 + i);
        here[i] = stat(in(dir, n), &st) ? 0 : st.st_ino;
    }
    for (int i = 0; i < 400; i++) {
        sprintf(n, "twin/%d", i);
        put(in("", n), 5000 + i, 9000 - i);
        if (!stat(in("", n), &st))
            for (int k = 0; k < 400; k++) hit += here[k] == st.st_ino;
    }
    for (int pass = 0; pass < 2; pass++) {
        for (int i = 0; i < 400; i++) {
            sprintf(n, "twin/%d", i);
            wrong += !same(in(dir, n), 1000 + i, 5000 + i);
            wrong += !same(in("", n), 5000 + i, 9000 - i);
        }
        drop();
    }
    printf("     %d files have the same inode number on both\n", hit);
    ok(!wrong, "files with the same numbers on both keep their own data");
    for (int i = 0; i < 400; i++) sprintf(n, "twin/%d", i), unlink(in("", n)), i % 2 && unlink(in(dir, n));
    rmdir("/twin");
    for (int i = 0; i < 400; i += 2) sprintf(n, "twin/%d", i), wrong += !same(in(dir, n), 1000 + i, 5000 + i);
    ok(!wrong, "what is left is right after the others are gone");
}

static void across(void) {
    ok(!put("/x", 7, 300000), "a file on the root");
    no(rename("/x", in(dir, "x")), EXDEV, "rename across is EXDEV");
    no(link("/x", in(dir, "x")), EXDEV, "link across is EXDEV");
    int a = open("/x", O_RDONLY), b = open(in(dir, "x"), O_CREAT | O_RDWR, 0644);
    ok(sendfile(b, a, NULL, 300000) == 300000 && same(in(dir, "x"), 7, 300000), "sendfile across");
    close(a), close(b);
    unlink("/x"), unlink(in(dir, "x"));
}

static void twice(void) {
    struct stat a, b;
    ok(!mount(dev, dir2, "ext4", 0, NULL), "mount the same device again");
    ok(!stat(dir, &a) && !stat(dir2, &b) && a.st_dev == b.st_dev, "it is the same file system");
    ok(!put(in(dir2, "t"), 9, 10000) && same(in(dir, "t"), 9, 10000), "a file made in one is in the other");
    ok(!umount(dir2) && same(in(dir, "t"), 9, 10000), "unmount one, the other stays");
    no(mount(dev, dir2, "ext4", MS_RDONLY, NULL), EBUSY, "read-only at the same time is EBUSY");
    no(mount(dev, dir2, "vfat", 0, NULL), EBUSY, "as vfat is EBUSY");
    no(open(dev, O_RDWR | O_EXCL), EBUSY, "O_EXCL on the device is EBUSY");
    ok(!mount("tmpfs", dir2, "tmpfs", 0, NULL) && !umount(dir2), "other mounts still work there");
}

static void leaving(void) {
    int f = open(in(dir, "keep"), O_CREAT | O_RDWR, 0644);
    no(umount(dir), EBUSY, "umount with an open file is EBUSY");
    if (chdir(dir)) printf("     chdir: %s\n", strerror(errno));
    close(f);
    no(umount(dir), EBUSY, "umount with a cwd inside is EBUSY");
    if (chdir("/")) printf("     chdir: %s\n", strerror(errno));
    f = open(in(dir, "keep"), O_RDWR);
    ok(!umount2(dir, MNT_DETACH) && access(in(dir, "d"), F_OK) == -1, "MNT_DETACH takes it away");
    ok(write(f, "late", 4) == 4 && !fsync(f), "the open file still works");
    no(open(dev, O_RDONLY | O_EXCL), EBUSY, "the device is still in use");
    close(f);
    ok(freed(), "closing it frees the device");
    ok(!(sb32(0x60) & 4) && sb32(0x3a) & 1, "it was left clean");
    char b[8] = "";
    ok(!mount(dev, dir, "ext4", 0, NULL) && (f = open(in(dir, "keep"), O_RDONLY)) >= 0 && read(f, b, 8) == 4 && !strcmp(b, "late"), "the late write is there");
    close(f);
    // 外したあとも写したままのファイル (閉じて、書くのは写しから)
    char *m = MAP_FAILED;
    ok(!put(in(dir, "map"), 3, 3 * 4096) && (f = open(in(dir, "map"), O_RDWR)) >= 0 && (m = mmap(NULL, 3 * 4096, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0)) != MAP_FAILED, "map a file");
    close(f);
    if (m != MAP_FAILED) {
        no(umount(dir), EBUSY, "umount with a mapping is EBUSY");
        // (EBUSY の umount も書き出すことがある: そのあとで)
        m[0] = 'a';
        ok(!umount2(dir, MNT_DETACH), "MNT_DETACH with a mapping");
        sleep(1);
        // 書き出しのスレッドが何度か回るあいだ、書きつづける
        unsigned *n = (unsigned *)m + 100, last = 0;
        for (time_t end = time(NULL) + 12; time(NULL) < end; usleep(500))
            last++, n[0] = n[1024] = n[2048] = last;
        no(open(dev, O_RDONLY | O_EXCL), EBUSY, "the mapping keeps the device");
        ok(!munmap(m, 3 * 4096) && freed(), "unmapping it frees the device");
        ok(!mount(dev, dir, "ext4", 0, NULL) && (f = open(in(dir, "map"), O_RDONLY)) >= 0, "mount it again");
        unsigned p[3 * 1024];
        ok(read(f, p, sizeof p) == sizeof p && *(char *)p == 'a' && p[100] == last && p[1124] == last && p[2148] == last, "what was written through the mapping is there");
        close(f);
    }
    // 消したまま開いているファイル
    f = open(in(dir, "gone"), O_CREAT | O_RDWR, 0644);
    ok(!unlink(in(dir, "gone")) && write(f, "x", 1) == 1 && !umount2(dir, MNT_DETACH), "MNT_DETACH with a deleted open file");
    close(f);
    ok(freed() && !(sb32(0x60) & 4) && !sb32(0xe8), "the deleted file is freed, no orphans are left");
}

static void readonly(void) {
    ok(!mount(dev, dir, "ext4", MS_RDONLY, "noload"), "mount read-only with noload");
    ok(same(in(dir, "t"), 9, 10000), "read");
    no(open(in(dir, "n"), O_CREAT | O_WRONLY, 0644), EROFS, "create is EROFS");
    ok(strstr(mine(dir), " ro") && !umount(dir), "unmount it");
    ok(!mount(dev, dir, "ext4", MS_RDONLY, NULL), "mount read-only");
    no(unlink(in(dir, "t")), EROFS, "unlink is EROFS");
    ok(!mount(NULL, dir, NULL, MS_REMOUNT, NULL) && !put(in(dir, "n"), 5, 5000), "remount read-write, and write");
    int f = open(in(dir, "n"), O_RDWR);
    no(mount(NULL, dir, NULL, MS_REMOUNT | MS_RDONLY, NULL), EBUSY, "remount read-only with a writer is EBUSY");
    close(f);
    ok(!mount(NULL, dir, NULL, MS_REMOUNT | MS_RDONLY, NULL) && !(sb32(0x60) & 4), "remount read-only leaves it clean");
    ok(!umount(dir) && freed(), "unmount");
}

static void refusals(void) {
    no(mount(dev, dir, "ext4", 0, "nosuchoption"), EINVAL, "an unknown option is EINVAL");
    ok(!mount(dev, dir, "ext4", 0, "noload") && !umount(dir), "noload without ro, when nothing needs a replay");
    ok(!mount(dev, dir, "ext4", 0, "errors=continue,data=ordered,barrier=1,commit=5") && !umount(dir), "options that say what it does anyway");
    no(mount("/proc", dir, "ext4", 0, NULL), ENOTBLK, "a directory is ENOTBLK");
    no(mount("/dev/null", dir, "ext4", 0, NULL), ENOTBLK, "a character device is ENOTBLK");
    no(mount("/dev/nosuchdisk", dir, "ext4", 0, NULL), ENOENT, "no device is ENOENT");
    no(mount(dev, dir, "ext2", 0, NULL), EINVAL, "ext4 features do not mount as ext2");
    no(mount(dev, dir, "vfat", 0, NULL), EINVAL, "it is not vfat");
    ok(freed(), "nobody holds the device after that");
}

static void swapping(void) {
    char *p = in(dir, "swap");
    ok(!mount(dev, dir, "ext4", 0, NULL) && !put(p, 11, 16 << 20), "a swap file");
    int f = open(p, O_RDWR);
    static char h[4096];
    uint32_t *w = (void *)(h + 1024);
    w[0] = 1, w[1] = (16 << 20) / 4096 - 1;
    memcpy(h + 4086, "SWAPSPACE2", 10);
    ok(pwrite(f, h, 4096, 0) == 4096 && !fsync(f) && !close(f), "its header");
    p = in(dir, "swap");
    ok(!swapon(p, 0), "swapon");
    size_t n = 12 << 20;
    char *m = mmap(NULL, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    fill((void *)m, n, 12, 0);
    ok(!madvise(m, n, MADV_PAGEOUT), "push memory out to it");
    no(umount(dir), EBUSY, "umount with a swap file in use is EBUSY");
    static uint32_t b[1024];
    int wrong = 0;
    for (size_t at = 0; at < n; at += 4096) fill(b, 4096, 12, at), wrong += !!memcmp(b, m + at, 4096);
    ok(!wrong, "the memory comes back right");
    ok(!swapoff(p) && !unlink(p), "swapoff");
    munmap(m, n);
    ok(!umount(dir) && freed(), "unmount");
}

static int stop;
static void *churn(void *a) {
    const char *d = a;
    char p[300], q[300];
    long n = 0, wrong = 0;
    for (int i = 0; !__atomic_load_n(&stop, __ATOMIC_RELAXED); i++) {
        int k = mix(i) % 40;
        snprintf(p, sizeof p, "%s/c%d", d, k), snprintf(q, sizeof q, "%s/r%d", d, k);
        if (put(p, i, 100 + mix(i) % 200000)) wrong++;
        if (!same(p, i, 100 + mix(i) % 200000)) wrong++;
        if (i % 3 == 0) rename(p, q);
        if (i % 7 == 0) unlink(q);
        if (i % 16 == 0) { int f = open(p, O_RDWR | O_CREAT, 0644); if (fsync(f)) wrong++; close(f); }
        n++;
    }
    for (int k = 0; k < 40; k++) snprintf(p, sizeof p, "%s/c%d", d, k), unlink(p), snprintf(p, sizeof p, "%s/r%d", d, k), unlink(p);
    printf("     %s: %ld rounds\n", d, n);
    return (void *)wrong;
}

/// ルートとこちらに、いっしょに書きながら。その横で、もう 1 つのところにマウントしては外す
static void together(void) {
    pthread_t t[4];
    long wrong = 0;
    ok(!mount(dev, dir, "ext4", 0, NULL), "mount");
    char *d[4] = {in("", "churn0"), in("", "churn1"), in(dir, "churn0"), in(dir, "churn1")};
    for (int i = 0; i < 4; i++) d[i] = strdup(d[i]), mkdir(d[i], 0755);
    for (int i = 0; i < 4; i++) pthread_create(&t[i], NULL, churn, d[i]);
    time_t end = time(NULL) + 15;
    int turns = 0, fail = 0;
    while (time(NULL) < end) {
        fail += !!mount(dev, dir2, "ext4", 0, NULL), usleep(3000), fail += !!umount(dir2);
        turns++;
        if (turns % 50 == 0) drop();
    }
    stop = 1;
    for (int i = 0; i < 4; i++) { void *r; pthread_join(t[i], &r), wrong += (long)r; }
    for (int i = 0; i < 4; i++) rmdir(d[i]);
    printf("     mounted and unmounted %d times\n", turns);
    ok(!fail && !wrong, "writers on both file systems at once");
    ok(!umount(dir) && freed(), "unmount");
    // マウントして、書いて、外すのを、何度も
    fail = 0;
    for (int i = 0; i < 40; i++) {
        fail += !!mount(dev, dir, "ext4", 0, NULL);
        fail += !!put(in(dir, "turn"), i, 100000) || (i && !same(in(dir, "turn.old"), i - 1, 100000));
        fail += !!rename(in(dir, "turn"), in(dir, "turn.old")), fail += !!umount(dir);
    }
    ok(!fail, "mount, write, unmount, 40 times");
}

static long memfree(void) {
    char l[200];
    long kb = -1;
    drop();
    FILE *f = fopen("/proc/meminfo", "r");
    while (f && fgets(l, sizeof l, f) && sscanf(l, "MemFree: %ld", &kb) != 1);
    if (f) fclose(f);
    return kb;
}

/// 外すたびに、覚えていたものを返しているか
static void leaks(void) {
    long before = 0, fail = 0;
    for (int i = 0; i < 90; i++) {
        if (i == 30) before = memfree();
        fail += !!mount(dev, dir, "ext4", 0, NULL) || !!put(in(dir, "leak"), i, 1000000) || !same(in(dir, "leak"), i, 1000000) || !!umount(dir);
    }
    long lost = before - memfree();
    printf("     60 mounts later there is %ld KiB less\n", lost);
    ok(!fail && lost < 6000, "unmounting gives the memory back");
}

/// ジャーナルのないもの: 書いているあいだは、きれいに外した印がない
static void ext2(void) {
    int f;
    ok(sb32(0x3a) & 1, "it is marked clean");
    no(mount(dev, dir, "ext3", 0, NULL), EINVAL, "without a journal it does not mount as ext3");
    ok(!mount(dev, dir, "ext2", 0, NULL) && strstr(mine(dir), " - ext2 "), "mount -t ext2");
    ok(!put(in(dir, "a"), 1, 5000000) && !mkdir(in(dir, "d"), 0755) && !rename(in(dir, "a"), in(dir, "d/a")), "write");
    sync();
    ok(!(sb32(0x3a) & 1), "in use it is not marked clean");
    ok(!mount(NULL, dir, NULL, MS_REMOUNT | MS_RDONLY, NULL) && sb32(0x3a) & 1, "read-only it is");
    ok(!mount(NULL, dir, NULL, MS_REMOUNT, NULL) && !put(in(dir, "b"), 2, 70000) && (f = open(in(dir, "b"), O_RDWR)) >= 0 && !fsync(f) && !close(f), "and written again");
    ok(!(sb32(0x3a) & 1), "not");
    ok(!umount(dir) && freed() && sb32(0x3a) & 1, "unmounted it is");
    ok(!mount(dev, dir, "ext4", 0, NULL) && same(in(dir, "d/a"), 1, 5000000) && same(in(dir, "b"), 2, 70000) && !umount(dir), "ext4 reads it");
}

int main(int c, char **v) {
    if (c < 3) return fprintf(stderr, "ext4disk DEV DIR [again]\n"), 2;
    dev = v[1], dir = v[2];
    snprintf(dir2, sizeof dir2, "%s.2", dir);
    mkdir(dir, 0755), mkdir(dir2, 0755);
    if (c > 3 && !strcmp(v[3], "ext2")) {
        ext2();
        printf("ext4disk: %d failed\n", bad);
        return bad;
    }
    if (c > 3) {
        ok(!mount(dev, dir, "ext4", 0, NULL), "mount");
    } else {
        basics();
        twins();
        across();
        twice();
        leaving();
        readonly();
        refusals();
        swapping();
        together();
        leaks();
        ok(!mount(dev, dir, "ext4", 0, NULL), "mount once more");
    }
    ok(same(in(dir, "d/a"), 1, 1000000) && same(in(dir, "l"), 1, 1000000), "the renamed and truncated file");
    ok(same(in(dir, "s"), 2, 70000) && same(in(dir, "m"), 3, 1 << 20) && same(in(dir, "o"), 4, 65536), "the others");
    ok(same(in(dir, "t"), 9, 10000) && same(in(dir, "n"), 5, 5000) && same(in(dir, "turn.old"), 39, 100000), "and the later ones");
    char n[40];
    int wrong = 0;
    for (int i = 0; i < 400; i += 2) sprintf(n, "twin/%d", i), wrong += !same(in(dir, n), 1000 + i, 5000 + i);
    ok(!wrong, "and the many small ones");
    ok(!umount(dir), "unmount");
    printf("ext4disk: %d failed\n", bad);
    return bad;
}
