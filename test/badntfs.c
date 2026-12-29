// NTFS を読む (kernel/src/ntfs.rs): Windows が作った像 DEV をマウントして、LIST (Windows から見た名前、大きさ、sha256、日時) と
// くらべ、いろいろな読みかたをする。そのあと、こわれた (だれかが作った) 像で、カーネルが落ちないか、終わらなくならないか:
// ブート、レコード、属性、場所の並び、名前の木をこわして、マウントし、たどって、読んで、外す。決まったものと、でたらめな
// もの (種は決まっている)。こわしたものの答えは見ない (落ちないことと、おわりに正しい像がまた読めること)。
// root で。区画のあるディスクで起こすのは test/badntfs.py (そのときは /init で)
//   ./badntfs DEV LIST [SECS [SEED]]      SECS が 0 なら、こわさない (DEV に書かない)
// gcc -O2 -static -o badntfs test/badntfs.c
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <linux/fs.h>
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
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

typedef uint8_t u8;
static uint64_t seed = 1;
static uint32_t rnd(void) { return (seed = seed * 6364136223846793005ull + 1442695040888963407ull) >> 33; }

// sha256
static const uint32_t K[64] = {
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2};
struct sha { uint32_t h[8]; uint64_t n; u8 b[64]; };
#define ROR(x, n) ((x) >> (n) | (x) << (32 - (n)))
static void block(struct sha *s, const u8 *p) {
    uint32_t w[64], v[8];
    for (int i = 0; i < 16; i++) w[i] = p[i * 4] << 24 | p[i * 4 + 1] << 16 | p[i * 4 + 2] << 8 | p[i * 4 + 3];
    for (int i = 16; i < 64; i++)
        w[i] = w[i - 16] + (ROR(w[i - 15], 7) ^ ROR(w[i - 15], 18) ^ w[i - 15] >> 3) + w[i - 7] + (ROR(w[i - 2], 17) ^ ROR(w[i - 2], 19) ^ w[i - 2] >> 10);
    memcpy(v, s->h, 32);
    for (int i = 0; i < 64; i++) {
        uint32_t a = v[7] + (ROR(v[4], 6) ^ ROR(v[4], 11) ^ ROR(v[4], 25)) + ((v[4] & v[5]) ^ (~v[4] & v[6])) + K[i] + w[i];
        uint32_t b = (ROR(v[0], 2) ^ ROR(v[0], 13) ^ ROR(v[0], 22)) + ((v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]));
        memmove(v + 1, v, 28), v[4] += a, v[0] = a + b;
    }
    for (int i = 0; i < 8; i++) s->h[i] += v[i];
}
static void sha_start(struct sha *s) {
    static const uint32_t H[8] = {0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19};
    memcpy(s->h, H, 32), s->n = 0;
}
static void sha_add(struct sha *s, const u8 *p, size_t n) {
    while (n) {
        size_t o = s->n % 64, k = 64 - o < n ? 64 - o : n;
        if (!o && n >= 64) { block(s, p), p += 64, n -= 64, s->n += 64; continue; }
        memcpy(s->b + o, p, k), p += k, n -= k, s->n += k;
        if (s->n % 64 == 0) block(s, s->b);
    }
}
static void sha_end(struct sha *s, char *hex) {
    uint64_t bits = s->n * 8;
    u8 z = 0x80, l[8];
    sha_add(s, &z, 1), z = 0;
    while (s->n % 64 != 56) sha_add(s, &z, 1);
    for (int i = 0; i < 8; i++) l[i] = bits >> (56 - 8 * i);
    sha_add(s, l, 8);
    for (int i = 0; i < 8; i++) sprintf(hex + i * 8, "%08x", s->h[i]);
}

static const char *disk;
static char at[] = "/tmp/badntfsXXXXXX";
static int bad, seen, depth;
static u8 buf[1 << 20];
#define CHECK(ok, ...) do { if (!(ok)) { bad++; printf("FAIL "); printf(__VA_ARGS__); printf("\n"); } } while (0)
static const char *err(int r) { return r ? strerror(errno) : "ok"; }

static int hash(const char *p, char *hex) {
    struct sha s;
    sha_start(&s);
    int fd = open(p, O_RDONLY);
    if (fd < 0) return -1;
    ssize_t n;
    // 大きさを変えながら
    for (int i = 0; (n = read(fd, buf, (size_t[]){1 << 20, 4096, 777, 65536, 200001}[i % 5])) > 0; i++) sha_add(&s, buf, n);
    int e = errno;
    close(fd), errno = e;
    if (n < 0) return -1;
    sha_end(&s, hex);
    return 0;
}

static int tell;        // 見つけた名前を出す (数が合わないとき)
static int count(const char *d, int dirs) {
    DIR *o = opendir(d);
    struct dirent *e;
    int n = 0;
    while (o && (e = readdir(o))) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..") || !strcmp(e->d_name, "System Volume Information") || !strcmp(e->d_name, "$RECYCLE.BIN")) continue;
        n++;
        if (tell) printf("at   has %s/%s\n", d + strlen(at), e->d_name);
        if (e->d_type == DT_DIR && dirs) {
            char p[2000];
            snprintf(p, sizeof p, "%.1000s/%.900s", d, e->d_name), n += count(p, 1);
        }
    }
    if (o) closedir(o);
    return n;
}

// 正しい像: LIST (種類、大きさ、sha256、1970 年からの 100 ns、名前) とくらべる
static void good(const char *list) {
    FILE *f = fopen(list, "r");
    char *l = 0, p[4200], hex[70], kind, sum[70];
    size_t cap = 0;
    int names = 0, opaque = 0;
    long long size, when;
    struct timespec t0, t;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    if (!f) { CHECK(0, "%s: %s", list, strerror(errno)); return; }
    while (getline(&l, &cap, f) > 0) {
        l[strcspn(l, "\r\n")] = 0;
        char *tab = strrchr(l, '\t');
        if (!tab || sscanf(l, "%c\t%lld\t%69s\t%lld", &kind, &size, sum, &when) < 3) continue;
        names++;
        snprintf(p, sizeof p, "%s/%.4000s", at, tab + 1);
        if (names % 256 == 1) printf("at   %s\n", tab + 1);
        struct stat st;
        if (lstat(p, &st)) { CHECK(0, "%s: %s", tab + 1, strerror(errno)); continue; }
        CHECK((kind == 'd' && S_ISDIR(st.st_mode)) || (kind == 'l' && S_ISLNK(st.st_mode)) || (kind == 'f' && S_ISREG(st.st_mode)), "%s: a %c is mode %o", tab + 1, kind, st.st_mode);
        if (kind == 'l') continue;
        long long ns = st.st_mtim.tv_sec * 10000000ll + st.st_mtim.tv_nsec / 100;
        CHECK(ns == when, "%s: time %lld, not %lld", tab + 1, ns, when);
        if (kind != 'f') continue;
        CHECK(st.st_size == size, "%s: %lld bytes, not %lld", tab + 1, (long long)st.st_size, size);
        if (!strncmp(tab + 1, "wof", 3)) {
            // compact /exe のもの: 読めない
            int fd = open(p, O_RDONLY);
            CHECK(fd >= 0 && read(fd, buf, 10) < 0 && errno == EOPNOTSUPP, "%s: a WOF file is read (%s)", tab + 1, strerror(errno));
            close(fd), opaque++;
            continue;
        }
        if (!strcmp(sum, "big")) continue;
        if (hash(p, hex)) { CHECK(0, "%s: read: %s", tab + 1, strerror(errno)); continue; }
        CHECK(!strcmp(hex, sum), "%s: sha256 %s, not %s", tab + 1, hex, sum);
    }
    free(l), fclose(f);
    int n = count(at, 1);
    CHECK(n == names, "%d names in the folders, not %d", n, names);
    if (n != names) tell = 1, printf("at   again: %d\n", count(at, 1)), tell = 0;
    clock_gettime(CLOCK_MONOTONIC, &t);
    printf("%s %d names and what is in them, %d ms\n", bad ? "FAIL" : "ok  ", names, (int)((t.tv_sec - t0.tv_sec) * 1000 + (t.tv_nsec - t0.tv_nsec) / 1000000));

    int b0 = bad;
    char q[300];
    ssize_t k;
#define P(name) (snprintf(p, sizeof p, "%s/%s", at, name), p)
#define LINK(name, want) do { k = readlink(P(name), q, sizeof q - 1); q[k < 0 ? 0 : k] = 0; CHECK(!strcmp(q, want), "%s -> %s, not %s", name, q, want); } while (0)
    LINK("rel.lnk", "Program Files Long Name/in.txt");
    LINK("dir.lnk", "deep/d1");
    LINK("abs.lnk", "C:/Windows/win.ini");
    LINK("deep/d1/junction", "./../../many");
    struct stat a, c;
    CHECK(!stat(P("rel.lnk"), &a) && a.st_size == 50, "through a link: %s", strerror(errno));
    CHECK(!stat(P("deep/d1/junction"), &a) && !stat(P("many"), &c) && a.st_ino == c.st_ino, "through a junction: %s", strerror(errno));
    CHECK(!stat(P("hello.txt"), &a) && !stat(P("hard2"), &c) && a.st_ino == c.st_ino && a.st_nlink == 2, "a hard link: nlink %d", (int)a.st_nlink);
    CHECK(!stat(P("readonly.txt"), &a) && !(a.st_mode & 0222), "read-only: mode %o", a.st_mode);
    // 短い名前 (8.3) でも引ける。ならべたときには出ない (上の count)
    CHECK(!stat(P("PROGRA~1"), &a), "a short name: %s", strerror(errno));
    CHECK(stat(P("HELLO.TXT"), &a) && errno == ENOENT, "the case of a name");
    CHECK(stat(P("no such name"), &a) && errno == ENOENT, "a name that is not there: %s", strerror(errno));
    CHECK(stat(P("$MFT"), &a) == 0 || errno == ENOENT, "$MFT: %s", strerror(errno));
    // すきま
    int fd = open(P("sparse.bin"), O_RDONLY);
    CHECK(fd >= 0 && !fstat(fd, &a) && a.st_blocks * 512ll < 10 << 20, "a sparse file takes %lld bytes", a.st_blocks * 512ll);
    static u8 x[10000], y[10000];
    CHECK(pread(fd, x, sizeof x, 0) == sizeof x && pread(fd, y, sizeof y, 3000000000ll) == sizeof y && !memcmp(x, y, sizeof x) && x[1] | x[2] | x[3], "the end of a sparse file");
    CHECK(pread(fd, y, sizeof y, 100000000) == sizeof y && !memcmp(x, y, sizeof x), "the middle of a sparse file");
    CHECK(pread(fd, y, sizeof y, 1500000000) == sizeof y && !memchr(y, 1, sizeof y) && !y[0] && !memcmp(y, y + 1, sizeof y - 1), "a hole is not zero");
    CHECK(pread(fd, y, sizeof y, 3000009990ll) == 10 && pread(fd, y, sizeof y, 3000010000ll) == 0, "the end of the file");
    close(fd);
    // でたらめなところから、読むのと mmap がおなじ
    static const char *const M[] = {"big.bin", "pieces.bin", "packed/text.txt", "packed/mixed.bin", "unwritten.bin", "hello.txt"};
    for (int i = 0; i < 6; i++) {
        fd = open(P(M[i]), O_RDONLY);
        if (fd < 0) continue;
        fstat(fd, &a);
        u8 *m = mmap(0, a.st_size, PROT_READ, MAP_PRIVATE, fd, 0);
        CHECK(m != MAP_FAILED, "%s: mmap: %s", M[i], strerror(errno));
        if (m == MAP_FAILED) continue;
        for (int j = 0; j < 300; j++) {
            size_t o = (rnd() * 1ull << 10 | rnd() % 1024) % a.st_size, w = rnd() % 20000, z = a.st_size - o < w ? a.st_size - o : w;
            k = pread(fd, buf, w, o);
            if (k != (ssize_t)z || memcmp(buf, m + o, z)) { CHECK(0, "%s: pread %zu at %zu is %zd (%s)", M[i], w, o, k, strerror(errno)); break; }
        }
        munmap(m, a.st_size), close(fd);
    }
    printf("%s links, short names, holes, pread and mmap%s\n", bad > b0 ? "FAIL" : "ok  ", opaque ? ", and the WOF file is refused" : "");

    // 4 人で同じものを読む (1 人が読んでいるところを、ほかの人が待つ)
    b0 = bad;
    char want[70] = "";
    hash(P("big.bin"), want);
    fd = open("/proc/sys/vm/drop_caches", O_WRONLY), (void)!write(fd, "3", 1), close(fd);
    for (int i = 0; i < 4; i++)
        if (!fork()) {
            seed = i + 7;
            for (int j = 0; j < 3; j++) if (hash(P("big.bin"), hex) || strcmp(hex, want)) _exit(1);
            _exit(0);
        }
    for (int st; wait(&st) > 0;) CHECK(!st, "a reader: status %x", st);
    printf("%s 4 readers of one file\n", bad > b0 ? "FAIL" : "ok  ");

    // 書けない
    b0 = bad;
#define ROFS(e) do { errno = 0; int r_ = (e); CHECK(r_ < 0 && errno == EROFS, #e ": %s", err(r_)); } while (0)
    for (int i = 0; i < 2; i++) {
        ROFS(open(P("new"), O_CREAT | O_RDWR, 0644));
        ROFS(open(P("hello.txt"), O_RDWR));
        ROFS(open(P("hello.txt"), O_WRONLY | O_TRUNC));
        ROFS(mkdir(P("newdir"), 0755));
        ROFS(unlink(P("hello.txt")));
        ROFS(rmdir(P("many")));
        ROFS(chmod(P("hello.txt"), 0600));
        ROFS(chown(P("hello.txt"), 1, 1));
        ROFS(truncate(P("hello.txt"), 1));
        ROFS(utimes(P("hello.txt"), 0));
        ROFS(symlink("x", P("newlink")));
        snprintf(q, sizeof q, "%s/moved", at);
        ROFS(rename(P("hello.txt"), q));
        ROFS(link(P("hello.txt"), q));
        // 書けるように付けなおしても、読むだけのまま
        if (!i) (void)!mount(0, at, 0, MS_REMOUNT, 0);
    }
    struct statfs fs;
    CHECK(!statfs(at, &fs) && fs.f_type == 0x7366746e && fs.f_flags & ST_RDONLY && fs.f_bfree > 0 && fs.f_bfree < fs.f_blocks, "statfs: type %lx, flags %lx, %lld of %lld free", (long)fs.f_type, (long)fs.f_flags, (long long)fs.f_bfree, (long long)fs.f_blocks);
    printf("%s nothing can be changed (%lld MB, %lld MB free, %d-byte clusters)\n", bad > b0 ? "FAIL" : "ok  ", (long long)fs.f_blocks * fs.f_bsize >> 20, (long long)fs.f_bfree * fs.f_bsize >> 20, (int)fs.f_bsize);
}

static void walk(const char *d) {
    DIR *o = opendir(d);
    struct dirent *e;
    if (!o || depth > 6) { if (o) closedir(o); return; }
    depth++;
    while (seen < 150 && (e = readdir(o))) {
        char p[2000], q[300];
        struct stat st;
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        seen++;
        snprintf(p, sizeof p, "%.1000s/%.900s", d, e->d_name);
        if (lstat(p, &st)) continue;
        if (S_ISLNK(st.st_mode)) { (void)!readlink(p, q, sizeof q); continue; }
        if (S_ISDIR(st.st_mode)) { walk(p); continue; }
        int fd = open(p, O_RDONLY);
        if (fd < 0) continue;
        (void)!read(fd, buf, 70000), (void)!pread(fd, buf, 100, st.st_size > 50 ? st.st_size - 50 : 0), (void)!pread(fd, buf, 300000, (rnd() * 1ull << 12) % (st.st_size | 1));
        (void)!pread(fd, buf, 100, 0x7ffffffffffff000);
        char *m = mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, 0);
        if (m != MAP_FAILED) munmap(m, 4096);
        close(fd);
    }
    closedir(o);
    depth--;
}

static int try_(void) {
    int e = mount(disk, at, "ntfs3", MS_RDONLY, 0) ? errno : 0;
    if (!e) {
        struct statfs f;
        depth = seen = 0;
        walk(at), statfs(at, &f);
        if (umount(at)) { printf("FAIL umount: %s\n", strerror(errno)); bad++; umount2(at, MNT_DETACH); }
    }
    return e;
}

// 像をこわす: 変えたところを覚えて、あとでもどす
static int back;
static struct { off_t at; int n; u8 old[8]; } undo[64];
static int undos;
static void poke(off_t o, const void *v, int n) {
    if (undos == 64 || pread(back, undo[undos].old, n, o) != n) return;
    undo[undos].at = o, undo[undos].n = n, undos++;
    (void)!pwrite(back, v, n, o);
}
static void restore(void) {
    while (undos) undos--, (void)!pwrite(back, undo[undos].old, undo[undos].n, undo[undos].at);
    fsync(back);
}
static unsigned g16(const u8 *p) { return p[0] | p[1] << 8; }
static uint32_t g32(const u8 *p) { return g16(p) | (uint32_t)g16(p + 2) << 16; }
static uint64_t g64(const u8 *p) { return g32(p) | (uint64_t)g32(p + 4) << 32; }

static off_t mft;       // MFT のはじまり
static int rec, csize;  // レコードとクラスタの大きさ
static off_t record_(int n) { return mft + (off_t)n * rec; }

// レコード r の、種類 ty の k 番めの属性の場所 (なければ 0)
static off_t attr(int r, unsigned ty, u8 *b) {
    if (pread(back, b, rec, record_(r)) != rec) return 0;
    if (memcmp(b, "FILE", 4)) return 0;
    for (int o = g16(b + 20); o + 24 < rec && g32(b + o) != 0xffffffff && g32(b + o + 4) - 24 < 4096; o += g32(b + o + 4))
        if (g32(b + o) == ty) return record_(r) + o;
    return 0;
}

// 並べているディレクトリを、ほかの人が閉じる (fork した子の fd も、同じ開いたファイル)、同時に並べる、位置をたずねる。前は、一覧を
// ディスクから読んで眠るあいだ、開いたファイルを借りたままで、機械ごと panic した
static void shared(void) {
    int b0 = bad, whole = 0, n;
    char p[300];
    static char d[1 << 16];
    struct stat a;
    CHECK(!stat(P("many"), &a), "many: %s", strerror(errno));
    for (int r = 0; r < 60; r++) {
        // 覚えているものを捨てて、読むたびにディスクを待つように
        CHECK(!umount(at) && !mount(disk, at, "ntfs3", MS_RDONLY, 0), "mount again: %s", strerror(errno));
        int fd = open(P("many"), O_RDONLY | O_DIRECTORY), go[2];
        if (fd < 0 || pipe(go)) { CHECK(0, "open: %s", strerror(errno)); break; }
        for (int i = 0; i < 4; i++)
            if (!fork()) {
                char c;
                close(go[1]), (void)!read(go[0], &c, 1);
                for (volatile int w = 0; w < r * 2000 * (i + 1); w++);
                if (i == 1) lseek(fd, 0, SEEK_CUR);
                if (i == 2) syscall(SYS_getdents64, fd, d, sizeof d);
                close(fd);
                _exit(0);
            }
        close(go[0]), close(go[1]);
        while ((n = syscall(SYS_getdents64, fd, d, sizeof d)) > 0);
        CHECK(n == 0, "getdents64: %s", strerror(errno));
        for (int st; wait(&st) > 0;) CHECK(!st, "a child: status %x", st);
        // はじめから、ひとりで: みなある
        lseek(fd, 0, SEEK_SET);
        for (n = 0; (whole = syscall(SYS_getdents64, fd, d, sizeof d)) > 0;)
            for (int o = 0; o < whole; o += *(unsigned short *)(d + o + 16)) n++;
        CHECK(n == 262, "%d names, not 262", n);
        close(fd);
    }
    printf("%s a directory is closed while it is listed\n", bad > b0 ? "FAIL" : "ok  ");
}

// 開いた口に statx するあいだに、同じ口をほかの人が読む、閉じる。前は、口を借りたまま statfs を聞き、NTFS は空きの表をぜんぶ読んで
// 眠るので、機械ごと panic した
static void asked(void) {
    int b0 = bad;
    char p[300];
    struct stat a;
    for (int r = 0; r < 60; r++) {
        CHECK(!umount(at) && !mount(disk, at, "ntfs3", MS_RDONLY, 0), "mount again: %s", strerror(errno));
        int fd = open(P("many"), O_RDONLY | O_DIRECTORY), go[2];
        if (fd < 0 || pipe(go)) { CHECK(0, "open: %s", strerror(errno)); break; }
        for (int i = 0; i < 4; i++)
            if (!fork()) {
                char c;
                close(go[1]), (void)!read(go[0], &c, 1);
                for (volatile int w = 0; w < r * 1000 * (i + 1); w++);
                if (i & 1) lseek(fd, i, SEEK_SET);
                (void)!read(fd, &c, 1), close(fd);
                _exit(0);
            }
        close(go[0]), close(go[1]);
        struct statx x;
        CHECK(!statx(fd, "", AT_EMPTY_PATH, STATX_BASIC_STATS, &x) && !fstat(fd, &a) && x.stx_ino == a.st_ino && S_ISDIR(x.stx_mode), "statx: %s", strerror(errno));
        for (int st; wait(&st) > 0;) CHECK(!st, "a child: status %x", st);
        close(fd);
    }
    printf("%s a file is read and closed while it is asked about\n", bad > b0 ? "FAIL" : "ok  ");
}

// /proc/ai/fs の、パスの覚えになくて、たどった数 (aios でなければ -1)
static long walked(void) {
    static char b[1 << 16];
    int fd = open("/proc/ai/fs", O_RDONLY);
    ssize_t n = fd < 0 ? 0 : read(fd, b, sizeof b - 1);
    close(fd);
    b[n < 0 ? 0 : n] = 0;
    char *p = strstr(b, "\"paths\"");
    p = p ? strstr(p, "\"misses\":") : 0;
    return p ? atol(p + 9) : -1;
}

// 覚えたもの (パス、stat、レコード、ほどいた中身) で速く答えて、古いまま答えない: 付けなおす、上にかぶせる、入れない人、使っているあいだに外す
static void kept(void) {
    int b0 = bad, fd, d, st;
    char p[300];
    struct stat a, c;
#define AGAIN(o) CHECK(!umount(at) && !mount(disk, at, "ntfs3", MS_RDONLY, o), "mount again: %s", strerror(errno))
    long n = 0;
    for (int i = 0; i < 1010; i++) {
        if (i == 10) n = walked();
        CHECK(!lstat(P("hello.txt"), &a) && !stat(P("deep/d1/junction"), &a) && stat(P("no such name"), &a) && errno == ENOENT, "stat: %s", strerror(errno));
    }
    CHECK(n < 0 || walked() - n < 300, "3000 stats of 3 names walked %ld times", walked() - n);
    // 持ち主と許しは、新しい印のもの。入れない人には、root が覚えさせたものも見えない
    AGAIN("uid=5,gid=6,dmask=077,fmask=0177");
    for (int i = 0; i < 3; i++) CHECK(!stat(P("hello.txt"), &a) && a.st_uid == 5 && a.st_gid == 6 && (a.st_mode & 07777) == 0600 && stat(P("no such name"), &a) && errno == ENOENT, "mounted with other options: %o %d:%d", a.st_mode, a.st_uid, a.st_gid);
    for (int who = 5; who < 8; who += 2) {
        if (!fork()) {
            if (setgid(who) || setuid(who)) _exit(1);
            for (int i = 0; i < 3; i++) {
                int e[] = {stat(P("hello.txt"), &a) ? errno : 0, stat(P("no such name"), &a) ? errno : 0, (fd = open(P("hello.txt"), O_RDONLY)) < 0 ? errno : 0};
                close(fd);
                if (who == 5 ? e[0] || e[1] != ENOENT || e[2] : e[0] != EACCES || e[1] != EACCES || e[2] != EACCES) _exit(2 + i);
            }
            _exit(0);
        }
        wait(&st);
        CHECK(!st, "user %d: status %x", who, st);
    }
    AGAIN(0);
    CHECK(!stat(P("hello.txt"), &a) && a.st_uid == 0, "mounted without the options: %d:%d", a.st_uid, a.st_gid);
    // かぶせたものが見えて、外せばもどる
    CHECK(!stat(P("deep/d1"), &a) && !mount("t", P("deep"), "tmpfs", 0, 0), "a mount on a folder: %s", strerror(errno));
    CHECK(stat(P("deep/d1"), &c) && errno == ENOENT && !mkdir(P("deep/d1"), 0700) && !stat(P("deep/d1"), &c) && c.st_dev != a.st_dev, "the folder under a mount is seen");
    CHECK(!umount(P("deep")) && !stat(P("deep/d1"), &c) && c.st_dev == a.st_dev && c.st_ino == a.st_ino, "the folder is not back: %s", strerror(errno));
    // 圧縮した 2 つを、かわるがわる
    static const char *const Z[] = {"packed/text.txt", "packed/mixed.bin"};
    struct sha s[2];
    char want[2][70], hex[70];
    int f[2];
    ssize_t k[2] = {1, 1};
    for (int i = 0; i < 2; i++) hash(P(Z[i]), want[i]), sha_start(&s[i]), f[i] = open(P(Z[i]), O_RDONLY);
    while (k[0] > 0 || k[1] > 0)
        for (int i = 0; i < 2; i++) if (k[i] > 0 && (k[i] = read(f[i], buf, 5000 + 777 * i)) > 0) sha_add(&s[i], buf, k[i]);
    for (int i = 0; i < 2; i++) {
        sha_end(&s[i], hex), close(f[i]);
        CHECK(!k[i] && !strcmp(hex, want[i]), "%s, read in turns", Z[i]);
    }
    // 使っているあいだに外す: 名前では見えず、開いたものは読めて、閉じれば装置を手放す
    static u8 x[5000], y[5000], ent[1 << 16];
    fd = open(P("pieces.bin"), O_RDONLY), d = open(P("many"), O_RDONLY | O_DIRECTORY);
    CHECK(fd >= 0 && d >= 0 && pread(fd, x, sizeof x, 300000) == sizeof x, "open: %s", strerror(errno));
    CHECK(umount(at) && errno == EBUSY, "umount of a busy one: %s", strerror(errno));
    CHECK(!umount2(at, MNT_DETACH) && stat(P("hello.txt"), &a) && errno == ENOENT, "a name after MNT_DETACH: %s", strerror(errno));
    CHECK(pread(fd, y, sizeof y, 300000) == sizeof y && !memcmp(x, y, sizeof x) && !fstat(fd, &a), "read after MNT_DETACH: %s", strerror(errno));
    int names = 0, g;
    while ((g = syscall(SYS_getdents64, d, ent, sizeof ent)) > 0) for (int o = 0; o < g; o += *(unsigned short *)(ent + o + 16)) names++;
    CHECK(names == 262, "%d names after MNT_DETACH, not 262", names);
    CHECK((g = open(disk, O_RDONLY | O_EXCL)) < 0 && errno == EBUSY, "the device is free while a file is open");
    close(fd), close(d);
    CHECK((g = open(disk, O_RDONLY | O_EXCL)) >= 0, "the device after the last close: %s", strerror(errno));
    close(g);
    CHECK(!mount(disk, at, "ntfs3", MS_RDONLY, 0) && !stat(P("hello.txt"), &a) && !umount(at), "mount after MNT_DETACH: %s", strerror(errno));
    CHECK((g = open(disk, O_RDONLY | O_EXCL)) >= 0, "the device after umount: %s", strerror(errno));
    close(g);
    CHECK(!mount(disk, at, "ntfs3", MS_RDONLY, 0), "mount: %s", strerror(errno));
    printf("%s what is remembered is fast and not stale\n", bad > b0 ? "FAIL" : "ok  ");
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (geteuid()) { printf("ok   needs root\n"); return 0; }
    int init = getpid() == 1;
    if (init) mount("dev", "/dev", "devtmpfs", 0, 0), mount("sys", "/sys", "sysfs", 0, 0), mount("proc", "/proc", "proc", 0, 0), mount("tmpfs", "/tmp", "tmpfs", 0, 0);
    static char line[300], *arg[6] = {"badntfs"};
    if (init && argc < 3) {
        int fd = open("/args", O_RDONLY);
        if (read(fd, line, sizeof line - 1) > 0) for (argc = 1; argc < 5 && (arg[argc] = strtok(argc > 1 ? 0 : line, " \n")); argc++);
        argv = arg, close(fd);
    }
    if (argc < 3) { printf("usage: badntfs DEV LIST [SECS [SEED]]\n"); return 2; }
    disk = argv[1];
    int secs = argc > 3 ? atoi(argv[3]) : 15;
    if (argc > 4) seed = strtoull(argv[4], 0, 0);
    // USB のディスクは、少しあとに見つかる (ふつうは init が読みこむもの)
    if (init && strstr(disk, "/sd")) syscall(SYS_init_module, "aios-module usb_storage", 23, "");
    for (int i = 0; i < 100 && access(disk, F_OK); i++) usleep(100000);
    if (!mkdtemp(at)) { perror("badntfs"); return 2; }
    printf("at   %s\n", disk);
    // 書けるようにとたのんでも、読むだけになる
    int e = mount(disk, at, "ntfs3", 0, "nohidden,uid=5,gid=6,dmask=027,fmask=0137") ? errno : 0;
    CHECK(!e, "mount: %s", strerror(e));
    if (!e) {
        struct stat a;
        char p[300];
        CHECK(!stat(at, &a) && a.st_uid == 5 && a.st_gid == 6 && (a.st_mode & 07777) == 0750 && a.st_ino == 5, "the options: %o %d:%d", a.st_mode, a.st_uid, a.st_gid);
        CHECK(!stat(P("hello.txt"), &a) && (a.st_mode & 07777) == 0640, "fmask: %o", a.st_mode);
        CHECK(count(at, 0) == count(at, 0) && !stat(P("hidden.txt"), &a), "a hidden file: %s", strerror(errno));
        CHECK(!umount(at), "umount: %s", strerror(errno));
        CHECK(mount(disk, at, "ntfs3", MS_RDONLY, "nosuch=1") && errno == EINVAL, "an option that is not there: %s", strerror(errno));
        e = mount(disk, at, "ntfs3", 0, 0) ? errno : 0;
        CHECK(!e, "mount again: %s", strerror(e));
        good(argv[2]);
        shared(), asked(), kept();
        CHECK(!umount(at), "umount: %s", strerror(errno));
    }
    if (strstr(disk, "nvme")) {
        // rd.modules_load=nvme で起こしたディスク: 区画にも、ぜんたいにも書けない (変わっていないかは badntfs.py が見る)
        static u8 b[4096];
        for (int k = 0; k < 2; k++) {
            const char *d = k ? "/dev/nvme0n1" : disk;
            int f = open(d, O_RDONLY), w = open(d, O_WRONLY), on = -1;
            CHECK(f >= 0 && pread(f, b, sizeof b, 0) == sizeof b && !ioctl(f, BLKROGET, &on) && on == 1, "%s: read-only %d", d, on);
            CHECK(w < 0 || (pwrite(w, b, sizeof b, 0) < 0 && (errno == EPERM || errno == EROFS)), "%s can be written: %s", d, strerror(errno));
            uint64_t r[2] = {0, 1 << 20};
            CHECK(w < 0 || ioctl(w, BLKDISCARD, r) < 0, "%s can be discarded", d);
            close(f), close(w);
        }
        CHECK(mount(disk, at, "ext4", 0, 0) && mount(disk, at, "vfat", 0, 0), "it is not ext4 or vfat");
        if (!bad) printf("ok   the disk itself cannot be written\n");
    }
    if (secs && !bad) {
        static u8 b[4096], c[4096];
        back = open(disk, O_RDWR);
        if (back < 0 || pread(back, b, 512, 0) != 512) { perror(disk); return 2; }
        csize = g16(b + 11) * b[13], mft = g64(b + 48) * csize, rec = (int8_t)b[64] < 0 ? 1 << -(int8_t)b[64] : (int8_t)b[64] * csize;
        // ブート
        static const struct { const char *what; int at, n; uint64_t v; } B[] = {
            {"0 bytes per sector", 11, 2, 0}, {"4096 bytes per sector", 11, 2, 4096}, {"0xffff bytes per sector", 11, 2, 0xffff}, {"0 sectors per cluster", 13, 1, 0}, {"3 sectors per cluster", 13, 1, 3},
            {"2^127 sectors per cluster", 13, 1, 0x81}, {"2^12 sectors per cluster", 13, 1, 0xf4}, {"128 sectors per cluster", 13, 1, 128}, {"0 sectors", 40, 8, 0}, {"2^64-1 sectors", 40, 8, ~0ull}, {"2^63 sectors", 40, 8, 1ull << 63},
            {"100 sectors", 40, 8, 100}, {"the MFT at 0", 48, 8, 0}, {"the MFT at 1", 48, 8, 1}, {"the MFT at 2^63", 48, 8, 1ull << 63}, {"the MFT at the end", 48, 8, 0xffffff}, {"records of 0", 64, 1, 0}, {"records of 2^127", 64, 1, 0x81},
            {"records of 2^128", 64, 1, 0x80}, {"records of 4096", 64, 1, 0xf4}, {"records of 512", 64, 1, 0xf7}, {"records of 127 clusters", 64, 1, 127}, {"no name", 3, 4, 0}};
        for (unsigned i = 0; i < sizeof B / sizeof *B; i++) {
            printf("at   %s", B[i].what);
            poke(B[i].at, &B[i].v, B[i].n), fsync(back), e = try_(), restore();
            printf(": %s\n", e ? strerror(e) : "mounted");
        }
        // MFT そのもの、根、$UpCase、$Bitmap、はじめのファイルの属性の、頭のどの値も
        static const int R[] = {0, 5, 10, 6, 3, 38, 39, 40, 41, 42, 45, 50};
        static const unsigned T[] = {0x10, 0x30, 0x80, 0x90, 0xa0, 0xb0, 0xc0, 0x20};
        static const uint64_t V[] = {0, 1, 0xff, 0xffff, 0x7fffffff, 0xffffffff, ~0ull, 1ull << 63, 0x1000};
        for (unsigned r = 0; r < sizeof R / sizeof *R; r++)
            for (unsigned t = 0; t < 8; t++) {
                off_t o = attr(R[r], T[t], b);
                if (!o) continue;
                printf("at   record %d, attribute %x\n", R[r], T[t]);
                for (int f = 4; f < 72; f += f < 16 ? 1 : f < 24 ? 2 : 4) {
                    int k = rnd() % 9;
                    poke(o + f, &V[k], (int[]){1, 2, 4, 8}[rnd() % 4]), fsync(back), try_(), restore();
                }
            }
        // でたらめ
        struct timespec t0, t;
        clock_gettime(CLOCK_MONOTONIC, &t0);
        int rounds = 0, mounted = 0;
        uint64_t s0;
        do {
            s0 = seed;
            for (int k = 1 + rnd() % 6; k--;) {
                int r = (int[]){0, 5, rnd() % 16, 24 + rnd() % 80, 24 + rnd() % 80, rnd() % 400}[rnd() % 6];
                off_t o = record_(r) + rnd() % 512;
                unsigned ty = T[rnd() % 8];
                if (rnd() % 3) {
                    // 属性の頭か、場所の並びか、木の中
                    off_t a = attr(r, ty, c);
                    if (a) o = a + rnd() % (rnd() % 2 ? 72 : 256);
                    if (a && c[a - record_(r) + 8] && rnd() % 3 == 0) {
                        // 外にある中身の、はじめのところ (名前の木のかたまり、圧縮したもの)
                        u8 *q = c + (a - record_(r));
                        q += g16(q + 32);
                        if (q + 20 > c + rec) continue;
                        int n = q[0] & 15, m = q[0] >> 4;
                        uint64_t l = 0;
                        for (int i = m; i > 0 && m < 7; i--) l = l << 8 | q[n + i];
                        if (l) o = l * csize + rnd() % 4096;
                    }
                }
                uint32_t v = (uint32_t[]){0, 0xffffffff, 0x7fffffff, 1, rnd(), 0x80000000}[rnd() % 6];
                u8 one;
                if (pread(back, &one, 1, o) != 1) continue;
                switch (rnd() % 4) {
                case 0: one = v, poke(o, &one, 1); break;
                case 1: one ^= 1 << rnd() % 8, poke(o, &one, 1); break;
                case 2: poke(o, &v, 2); break;
                default: poke(o, &v, 4);
                }
            }
            fsync(back);
            if (rounds % 64 == 0) printf("at   round %d, seed %llu\n", rounds, (unsigned long long)s0);
            mounted += !try_(), restore();
            rounds++;
            clock_gettime(CLOCK_MONOTONIC, &t);
        } while (t.tv_sec - t0.tv_sec < secs);
        close(back);
        e = mount(disk, at, "ntfs3", MS_RDONLY, 0) ? errno : 0;
        CHECK(!e, "a good disk at the end: %s", strerror(e));
        if (!e) good(argv[2]), umount(at);
        printf("ok   %d broken disks (%d mounted)\n", rounds, mounted);
    }
    rmdir(at);
    printf("badntfs: %d failed\n", bad);
    if (init) for (sync(), reboot(RB_POWER_OFF);;) pause();
    return bad != 0;
}
