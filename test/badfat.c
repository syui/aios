// こわれた (だれかが作った) FAT のディスクで、カーネルが落ちないか、終わらなくならないか: FAT16 と FAT32 の小さな像を作り、
// BPB、FAT の鎖、ディレクトリのエントリをこわして、区画 DEV に書いてマウントし、たどって、読み書きして、外す。決まったものと、
// でたらめなもの (種は決まっている)。答えは見ない (落ちないことと、おわりに正しい像がまた読めること)。DEV の中身は消える。
// root で。区画のあるディスクで起こすのは test/badfat.py (そのときは /init で、/dev/vda2 を)
//   ./badfat DEV [SECS [SEED]]
// gcc -O2 -static -pthread -o badfat test/badfat.c
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

typedef uint8_t u8;
#define SEC 512
#define T32 70000   // FAT32 の像のセクタの数 (クラスタは 65525 より多く)
#define T16 9000

static uint64_t seed = 1;
static uint32_t rnd(void) { return (seed = seed * 6364136223846793005ull + 1442695040888963407ull) >> 33; }
static void w16(u8 *p, unsigned v) { p[0] = v, p[1] = v >> 8; }
static void w32(u8 *p, uint32_t v) { memcpy(p, &v, 4); }

static u8 *img;         // 像 (loop の元のファイルの写し)
static int back, bad;
static const char *disk = "/dev/vda2";
static char at[] = "/tmp/badfatXXXXXX";

// 像の形: 予約 res セクタ、FAT 2 つ (各 fs セクタ)、FAT16 ならルート 32 セクタ、あとは 1 セクタのクラスタ
struct shape { int f32, total, res, fs, root, data; } S;

static u8 *sector(long n) { return img + n * SEC; }
static u8 *cluster(unsigned c) { return sector(S.data + c - 2); }
static void link_(unsigned c, uint32_t v) {
    for (int k = 0; k < 2; k++) {
        u8 *f = sector(S.res + k * S.fs);
        if (S.f32) w32(f + c * 4, v); else w16(f + c * 2, v);
    }
}
#define END (S.f32 ? 0x0fffffffu : 0xffffu)

static u8 *entry(u8 *p, const char *name, int attr, unsigned c, uint32_t size) {
    memset(p, 0, 32), memcpy(p, name, 11), p[11] = attr, w16(p + 20, c >> 16), w16(p + 26, c), w32(p + 28, size);
    return p + 32;
}

static u8 *root_;       // ルートのエントリ
static void build(int f32) {
    S.f32 = f32, S.total = f32 ? T32 : T16, S.res = f32 ? 32 : 1;
    S.fs = f32 ? 550 : 36, S.root = f32 ? 0 : 32, S.data = S.res + 2 * S.fs + S.root;
    memset(img, 0, T32 * SEC);
    u8 *b = img;
    memcpy(b, "\xeb\x58\x90MSDOS5.0", 11);
    w16(b + 11, SEC), b[13] = 1, w16(b + 14, S.res), b[16] = 2, w16(b + 17, f32 ? 0 : 512), w16(b + 19, f32 ? 0 : S.total), b[21] = 0xf8;
    w16(b + 22, f32 ? 0 : S.fs), w16(b + 24, 63), w16(b + 26, 255), w32(b + 32, f32 ? S.total : 0);
    if (f32) {
        w32(b + 36, S.fs), w32(b + 44, 2), w16(b + 48, 1), w16(b + 50, 6), b[64] = 0x80, b[66] = 0x29, memcpy(b + 71, "BADFAT     FAT32   ", 19);
        u8 *i = sector(1);
        w32(i, 0x41615252), w32(i + 484, 0x61417272), w32(i + 488, 60000), w32(i + 492, 100), w32(i + 508, 0xaa550000);
    } else
        b[36] = 0x80, b[38] = 0x29, memcpy(b + 43, "BADFAT     FAT16   ", 19);
    w16(b + 510, 0xaa55);
    link_(0, f32 ? 0x0ffffff8 : 0xfff8), link_(1, END), link_(2, END);
    // /A.TXT (クラスタ 10→11→12)、/DIR (20→21) の中に /DIR/B.TXT (30) と 長い名前のもの (31)、/EMPTY
    root_ = f32 ? cluster(2) : sector(S.res + 2 * S.fs);
    u8 *p = root_;
    p = entry(p, "BADFAT     ", 8, 0, 0);
    p = entry(p, "A       TXT", 0x20, 10, 1300);
    p = entry(p, "DIR        ", 0x10, 20, 0);
    p = entry(p, "EMPTY   TXT", 0x20, 0, 0);
    link_(10, 11), link_(11, 12), link_(12, END), link_(20, 21), link_(21, END), link_(30, END), link_(31, END);
    for (int c = 10; c < 13; c++) memset(cluster(c), 'a' + c - 10, SEC);
    p = cluster(20);
    p = entry(p, ".          ", 0x10, 20, 0);
    p = entry(p, "..         ", 0x10, 0, 0);
    p = entry(p, "B       TXT", 0x20, 30, 100);
    u8 sum = 0;
    for (int i = 0; i < 11; i++) sum = ((sum & 1) << 7) + (sum >> 1) + (u8) "LONGNA~1TXT"[i];
    memset(p, 0xff, 32), p[0] = 0x41, p[11] = 0x0f, p[12] = 0, p[13] = sum, w16(p + 26, 0);
    static const u8 pos[13] = {1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30};
    for (int i = 0; i < 13; i++) w16(p + pos[i], i < 12 ? "longname.txt"[i] : 0);
    p = entry(p + 32, "LONGNA~1TXT", 0x20, 31, 200);
}

static int depth, seen;
static void walk(const char *d) {
    DIR *o = opendir(d);
    struct dirent *e;
    if (!o || depth > 6) { if (o) closedir(o); return; }
    depth++;
    while (seen < 200 && (e = readdir(o))) {
        char p[800], b[2000];
        struct stat st;
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        seen++;
        snprintf(p, sizeof p, "%.400s/%.300s", d, e->d_name);
        if (stat(p, &st)) continue;
        if (S_ISDIR(st.st_mode)) { walk(p); continue; }
        int fd = open(p, O_RDWR);
        if (fd < 0) continue;
        (void)!read(fd, b, sizeof b), (void)!pread(fd, b, 100, st.st_size > 50 ? st.st_size - 50 : 0), (void)!pread(fd, b, 100, 0x7ffffff0);
        char *m = mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, 0);
        if (m != MAP_FAILED) munmap(m, 4096);
        switch (rnd() % 4) {
        case 0: (void)!pwrite(fd, "xyz", 3, rnd() % 3000); break;
        case 1: (void)!ftruncate(fd, rnd() % 5000); break;
        case 2: (void)!pwrite(fd, b, sizeof b, st.st_size & 0xffffff); break;
        }
        fsync(fd), close(fd);
    }
    closedir(o);
    depth--;
}

// 像を区画に書いて、マウントして、ひととおり使う。答えは errno (マウントできれば 0)
static int try_(int ro) {
    // 使うのは、管理のところと、はじめのクラスタだけ (前の像の残りがないように、いつも同じだけ)
    long used = (S.data + 100) * SEC;
    if (pwrite(back, img, used, 0) != used || fsync(back)) { perror("write the image"); exit(2); }
    int e = mount(disk, at, "vfat", ro ? MS_RDONLY : 0, 0) ? errno : 0;
    if (!e) {
        char p[80], q[80];
        struct statfs f;
        depth = seen = 0;
        walk(at);
        statfs(at, &f);
        snprintf(p, sizeof p, "%s/new long name.dat", at), snprintf(q, sizeof q, "%s/DIR/moved", at);
        int fd = open(p, O_RDWR | O_CREAT, 0644);
        if (fd >= 0) { (void)!write(fd, img, 3000); close(fd); }
        rename(p, q), unlink(q), snprintf(q, sizeof q, "%s/sub", at), mkdir(q, 0755), rmdir(q);
        snprintf(q, sizeof q, "%s/A.TXT", at), unlink(q), snprintf(q, sizeof q, "%s/DIR", at), rmdir(q);
        if (umount(at)) { printf("FAIL umount: %s\n", strerror(errno)); bad++; umount2(at, MNT_DETACH); }
    }
    return e;
}

static const struct { const char *what; int f32, at, size; uint32_t v; } BPB[] = {
    {"FAT32: sectors per FAT 0xffffffff", 1, 36, 4, 0xffffffff}, {"FAT32: sectors per FAT 0x7fffffff", 1, 36, 4, 0x7fffffff}, {"FAT32: sectors per FAT 1", 1, 36, 4, 1}, {"FAT32: sectors per FAT 0", 1, 36, 4, 0},
    {"FAT32: root cluster 0", 1, 44, 4, 0}, {"FAT32: root cluster 0x0ffffff0", 1, 44, 4, 0x0ffffff0}, {"FAT32: root cluster 0xffffffff", 1, 44, 4, 0xffffffff},
    {"FAT32: total sectors 1", 1, 32, 4, 1}, {"FAT32: total sectors 0xffffffff", 1, 32, 4, 0xffffffff}, {"FAT32: total sectors 0", 1, 32, 4, 0}, {"FAT32: total smaller than the data start", 1, 32, 4, 100},
    {"FAT32: FSInfo sector 0xffff", 1, 48, 2, 0xffff}, {"FAT32: 0 sectors per cluster", 1, 13, 1, 0}, {"FAT32: 3 sectors per cluster", 1, 13, 1, 3}, {"FAT32: 128 sectors per cluster", 1, 13, 1, 128}, {"FAT32: 255 FATs", 1, 16, 1, 255}, {"FAT32: 0 FATs", 1, 16, 1, 0},
    {"FAT32: 0 reserved sectors", 1, 14, 2, 0}, {"FAT32: 0xffff reserved sectors", 1, 14, 2, 0xffff}, {"FAT32: 0 bytes per sector", 1, 11, 2, 0}, {"FAT32: 4096 bytes per sector", 1, 11, 2, 4096}, {"FAT32: 1 byte per sector", 1, 11, 2, 1},
    {"FAT16: 0xffff sectors per FAT", 0, 22, 2, 0xffff}, {"FAT16: 1 sector per FAT", 0, 22, 2, 1}, {"FAT16: 0xffff root entries", 0, 17, 2, 0xffff}, {"FAT16: 1 root entry", 0, 17, 2, 1}, {"FAT16: 0 root entries", 0, 17, 2, 0}, {"FAT16: total sectors 2", 0, 19, 2, 2},
};

// 開いたファイルの種類や大きさ (meta) を聞くのは、口を借りたままのところがたくさんある。前の FAT は、覚えていないディレクトリのセクタを
// そこで読んで眠ったので、そのあいだに同じ口を読む、閉じる人がいると、機械ごと panic した。覚え (512 セクタ) は、大きなディレクトリを
// 並べつづけて、いつも追いだす
#define MANY 640
static void shared(void) {
    int st, b0 = bad;
    build(1);
    // /BIG: クラスタ 1000 から MANY 個の、エントリでいっぱいのディレクトリ
    entry(root_ + 128, "BIG        ", 0x10, 1000, 0);
    for (int c = 0; c < MANY; c++) {
        link_(1000 + c, c < MANY - 1 ? 1001 + c : END);
        for (int i = 0; i < 16; i++) {
            char n[12];
            snprintf(n, sizeof n, "F%07d   ", c * 16 + i);
            entry(cluster(1000 + c) + i * 32, n, 0x20, 0, c);
        }
    }
    long used = (S.data + 1000 + MANY) * SEC;
    if (pwrite(back, img, used, 0) != used || fsync(back)) { perror("write the image"); exit(2); }
    char a[80], d[80], big[80];
    snprintf(a, sizeof a, "%s/DIR/longname.txt", at), snprintf(d, sizeof d, "%s/DIR", at), snprintf(big, sizeof big, "%s/BIG", at);
    if (mount(disk, at, "vfat", 0, 0)) { printf("FAIL shared: mount: %s\n", strerror(errno)); bad++; return; }
    int fd = open(a, O_RDWR), dfd = open(d, O_RDONLY | O_DIRECTORY), kids = 0;
    time_t end = time(0) + 8;
    for (int k = 0; k < 7; k++, kids++)
        if (!fork()) {
            static char buf[1 << 16];
            struct flock l = {.l_type = F_WRLCK, .l_whence = SEEK_END, .l_len = 1};
            struct stat s;
            int no = 0;
            for (long n = 0; time(0) < end; n++)
                switch (k) {
                case 0: { int f = open(big, O_RDONLY | O_DIRECTORY), g, t = 0; while ((g = syscall(SYS_getdents64, f, buf, sizeof buf)) > 0) t += g; close(f); no |= !t; break; }
                case 1: { void *m = mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, 0); no |= m == MAP_FAILED; munmap(m, 4096); break; }
                case 2: fcntl(fd, F_SETLK, &l), l.l_type = l.l_type == F_WRLCK ? F_UNLCK : F_WRLCK; break;
                case 3: no |= fstatat(dfd, "B.TXT", &s, 0) || s.st_size != 100; break;
                case 4: lseek(dfd, 0, SEEK_SET), (void)!syscall(SYS_getdents64, dfd, buf, sizeof buf); break;
                case 5: lseek(fd, n % 100, SEEK_SET), (void)!read(fd, buf, 10); break;
                case 6: { int f = dup(fd), g = dup(dfd); lseek(g, 0, SEEK_SET), (void)!read(f, buf, 1), close(f), close(g); no |= fstat(fd, &s) || s.st_size != 200; break; }
                }
            _exit(no);
        }
    while (kids--) if (wait(&st) < 0 || st) bad++, printf("FAIL shared: a child: status %x\n", st);
    close(fd), close(dfd);
    if (umount(at)) printf("FAIL shared: umount: %s\n", strerror(errno)), bad++, umount2(at, MNT_DETACH);
    printf("%s files are asked about while the directories are read again\n", bad > b0 ? "FAIL" : "ok  ");
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (geteuid()) { printf("ok   needs root\n"); return 0; }
    if (getpid() == 1) mount("proc", "/proc", "proc", 0, 0), mount("tmpfs", "/tmp", "tmpfs", 0, 0);
    else if (argc < 2) { printf("usage: badfat DEV [SECS [SEED]]\n"); return 2; }
    int secs = argc > 2 ? atoi(argv[2]) : 15;
    if (argc > 1) disk = argv[1];
    // --usb: 少しあとに見つかる (ふつうは init がドライバを読みこむもの)
    else if (access(disk, F_OK)) {
        disk = "/dev/sda1";
        syscall(SYS_init_module, "aios-module usb_storage", 23, "");
        for (int i = 0; i < 100 && access(disk, F_OK); i++) usleep(100000);
    }
    if (argc > 3) seed = strtoull(argv[3], 0, 0);
    if (getpid() == 1 && !access("/fatfull", X_OK)) {
        int st = -1;
        if (!fork()) execl("/fatfull", "fatfull", disk, (char *)0), _exit(127);
        wait(&st);
        printf("%s fatfull: status %x\n", st ? "FAIL" : "ok  ", st);
        bad += st != 0;
    }
    img = mmap(0, T32 * SEC, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    back = open(disk, O_RDWR);
    if (!mkdtemp(at) || back < 0) { perror("badfat"); return 2; }
    int e;
    for (int f = 0; f < 2; f++) {
        build(f), e = try_(0);
        printf("%s a good FAT%d: %s, %d entries\n", !e && seen == 5 ? "ok  " : "FAIL", f ? 32 : 16, e ? strerror(e) : "mounted", seen);
        bad += e || seen != 5;
    }
    shared();
    for (unsigned i = 0; i < sizeof BPB / sizeof *BPB; i++) {
        printf("at   %s", BPB[i].what);
        build(BPB[i].f32), memcpy(img + BPB[i].at, &BPB[i].v, BPB[i].size), e = try_(0);
        printf(": %s\n", e ? strerror(e) : "mounted");
    }
    static const uint32_t C[] = {0x0ffffff0, 0x0ffffff7, 0x0fffffff, 0xffffffff, 1, 0, 70000, 65535, 20, 2};
    for (int f = 0; f < 2; f++)
        for (unsigned i = 0; i < sizeof C / sizeof *C; i++)
            for (int w = 0; w < 5; w++) {
                printf("at   FAT%d: %s is 0x%x", f ? 32 : 16, (const char *[]){"a file's first cluster", "a directory's first cluster", "a file's next cluster", "a directory's next cluster", "the root's next cluster"}[w], C[i]);
                build(f);
                u8 *en = root_ + (w == 1 ? 64 : 32);
                if (w < 2) w16(en + 20, C[i] >> 16), w16(en + 26, C[i]);
                else link_(w == 2 ? 10 : w == 3 ? 20 : 2, C[i]);
                e = try_(0);
                printf(": %s, %d entries\n", e ? strerror(e) : "mounted", seen);
            }
    build(1), w32(root_ + 32 + 28, 0xffffffff), printf("at   a file of 4 GiB on 3 clusters"), e = try_(0), printf(": %s\n", e ? strerror(e) : "mounted");

    struct timespec t0, t;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    int rounds = 0, mounted = 0;
    do {
        int f = rnd() & 1;
        build(f);
        for (int k = 1 + rnd() % 8; k--;) {
            u8 *p;
            switch (rnd() % 5) {
            case 0: p = img + 11 + rnd() % 60; break;                              // BPB
            case 1: p = sector(S.res) + rnd() % 160; break;                        // FAT のはじめ
            case 2: p = root_ + rnd() % 160; break;                                // ルート
            case 3: p = cluster(20) + rnd() % 200; break;                          // DIR
            default: p = f ? sector(1) + 484 + rnd() % 28 : sector(S.res + S.fs) + rnd() % 160;  // FSInfo か、FAT の写し
            }
            switch (rnd() % 4) {
            case 0: *p = rnd(); break;
            case 1: *p ^= 1 << rnd() % 8; break;
            case 2: w16(p, (unsigned[]){0, 1, 0xffff, 0xfff0, 0x8000}[rnd() % 5]); break;
            case 3: w32(p, (uint32_t[]){0, 0xffffffff, 0x0ffffff0, 0x7fffffff, rnd()}[rnd() % 5]); break;
            }
        }
        mounted += !try_(rnd() % 8 == 0);
        rounds++;
        clock_gettime(CLOCK_MONOTONIC, &t);
    } while (t.tv_sec - t0.tv_sec < secs);
    build(1), e = try_(0);
    printf("%s a good FAT32 at the end\n", !e && seen == 5 ? "ok  " : "FAIL");
    bad += e || seen != 5;
    close(back), rmdir(at);
    printf("badfat: %d broken disks (%d mounted), %d failed\n", rounds, mounted, bad);
    if (getpid() == 1) for (sync(), reboot(RB_POWER_OFF);;) pause();
    return bad != 0;
}
