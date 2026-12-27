// ファイルの時刻の細かさ: 同じ秒のうちに 2 度書いても mtime がちがう (make と cargo は、これで作りなおすかを決める)。
// Linux の ext4 と tmpfs は tick の細かさ (current_time)、utimensat は ns まで持つ。引数のディレクトリごとに
// (既定 /tmp。ext4 は @home で):
//   steps     30 ms あけて 10 度書く (足す、その場で書きかえる、MAP_SHARED): mtime と ctime が毎回進む (tmpfs の写しは書き出しが
//             なく、時刻が進むのは、写してからはじめて書くときだけなので、毎回写しなおす)
//   seen      (tmpfs) 時刻を見て (fstat と stat)、すぐ書いて、また見ると、かならず進んでいる (Linux の mgtime: 見られた時刻は 2 度使わない)。
//             そのあとほかのファイルに書いた時刻も、それより前にならない
//   order     30 ms あけて作った 2 つのファイルとディレクトリの時刻が、作った順
//   fast      同じところを 300 ms 書きつづける (aios は大きなロックなしの pwrite): 終わりの mtime が 50 ms とおくれない
//   keep      utimensat の ns が、そのまま残る (2038 年と 2106 年より先も)。キャッシュを捨てて (root なら) 読みなおしても
//   atime     書いてから 30 ms あけて読むと、atime が mtime より新しい (relatime)。読むだけなら mtime は変わらない
//   born      statx の STATX_BTIME (作った時刻): 頼めば答え、頼まなければ答えない。作ったときの mtime と同じで、書く・
//             chmod・名前を変える・utimensat では変わらず、キャッシュを捨てて読みなおしても同じ。O_TMPFILE、mkdir、
//             シンボリックリンクにも。/proc にはない
//   data      その場で書いて fdatasync しても、mtime は進んでいて、あとの fsync と sync も通る
// 1 行に ok NAME か FAIL NAME、おしまいに fstime: N failed
// (zig cc -target aarch64-linux-musl -O2 -static -o fstime test/fstime.c)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/vfs.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static int fails;
static const char *dir;
#define CHECK(name, cond) do { int c_ = (cond); printf("%s %s\n", c_ ? "ok" : "FAIL", name); fails += !c_; } while (0)

static long long ns(struct timespec t) { return t.tv_sec * 1000000000LL + t.tv_nsec; }
static long long now(void) {
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    return ns(t);
}
static struct stat st(const char *p) {
    struct stat s;
    memset(&s, 0, sizeof s);
    if (stat(p, &s) < 0)
        perror(p);
    return s;
}
// 作った時刻 (ns)。答えになければ -1。*m に mtime
static long long born(int fd, const char *p, unsigned mask, long long *m) {
    struct statx x;
    memset(&x, 0xff, sizeof x);
    if (statx(fd, p, AT_SYMLINK_NOFOLLOW | (*p ? 0 : AT_EMPTY_PATH), mask, &x) < 0)
        return -errno * 1000LL;
    if (m)
        *m = x.stx_mtime.tv_sec * 1000000000LL + x.stx_mtime.tv_nsec;
    return x.stx_mask & STATX_BTIME ? x.stx_btime.tv_sec * 1000000000LL + x.stx_btime.tv_nsec : -1;
}
static void drop(void) {
    sync();
    int fd = open("/proc/sys/vm/drop_caches", O_WRONLY);
    if (fd >= 0) {
        if (write(fd, "3", 1) < 0)
            perror("drop_caches");
        close(fd);
    }
}

int main(int argc, char **argv) {
    char *def[] = {argv[0], "/tmp"};
    if (argc < 2)
        argc = 2, argv = def;
    for (int k = 1; k < argc; k++) {
        dir = argv[k];
        char a[512], b[512], d[512], buf[4096];
        snprintf(a, sizeof a, "%s/fstime-%d-a", dir, getpid());
        snprintf(b, sizeof b, "%s/fstime-%d-b", dir, getpid());
        snprintf(d, sizeof d, "%s/fstime-%d-d", dir, getpid());
        memset(buf, 'x', sizeof buf);

        int fd = open(a, O_RDWR | O_CREAT | O_TRUNC, 0644);
        if (write(fd, buf, sizeof buf) < 0)
            perror("write");
        char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        struct statfs fs;
        int tmpfs = fstatfs(fd, &fs) == 0 && fs.f_type == 0x01021994;
        const char *how[] = {"steps-append", "steps-inplace", "steps-mmap"};
        for (int h = 0; h < 3; h++) {
            int bad = 0;
            struct stat was = st(a);
            for (int i = 0; i < 10; i++) {
                usleep(30000);
                if (h == 0 ? pwrite(fd, buf, 100, st(a).st_size) < 0 : h == 1 ? pwrite(fd, buf, 100, 7) < 0 : 0)
                    perror("pwrite");
                if (h == 2) {
                    if (tmpfs) {
                        munmap(m, 4096);
                        m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
                    }
                    m[i] = i + 1; // 読まない: 読むフォルトで写ると、書いてもフォルトにならない
                    msync(m, 4096, MS_SYNC);
                }
                struct stat s = st(a);
                bad += ns(s.st_mtim) <= ns(was.st_mtim) || ns(s.st_ctim) <= ns(was.st_ctim) || ns(s.st_mtim) > now();
                was = s;
            }
            CHECK(how[h], bad == 0);
        }
        if (tmpfs) {
            int bad = 0, bf = open(b, O_RDWR | O_CREAT | O_TRUNC, 0644);
            for (int i = 0; i < 3000; i++) {
                struct stat s, e, o;
                if (i & 1)
                    s = st(a);
                else
                    fstat(fd, &s);
                if (pwrite(fd, buf, 100, 0) != 100 || pwrite(bf, buf, 100, 0) != 100)
                    perror("pwrite");
                fstat(bf, &o);
                if (i & 2)
                    e = st(a);
                else
                    fstat(fd, &e);
                bad += ns(e.st_mtim) <= ns(s.st_mtim) || ns(e.st_ctim) <= ns(s.st_ctim) || ns(o.st_mtim) < ns(e.st_mtim);
            }
            close(bf);
            unlink(b);
            CHECK("seen", bad == 0);
        }

        usleep(30000);
        close(open(b, O_WRONLY | O_CREAT | O_TRUNC, 0644));
        usleep(30000);
        mkdir(d, 0755);
        CHECK("order", ns(st(a).st_mtim) < ns(st(b).st_mtim) && ns(st(b).st_mtim) < ns(st(d).st_mtim));

        long long end = now() + 300000000;
        while (now() < end)
            for (int i = 0; i < 100; i++)
                if (pwrite(fd, buf, 512, 1000) < 0)
                    perror("pwrite");
        CHECK("fast", now() - ns(st(a).st_mtim) < 50000000);

        long long want[][2] = {{1234567890, 123456789}, {2147483648LL, 999999999}, {4294967296LL + 5, 1}, {10000000000LL, 7}};
        int bad = 0;
        for (int i = 0; i < 4; i++) {
            struct timespec t[2] = {{want[i][0], want[i][1]}, {want[i][0] + 1, want[i][1] / 2}};
            utimensat(AT_FDCWD, b, t, 0);
            for (int n = 0; n < 2; n++) {
                struct stat s = st(b);
                bad += s.st_atim.tv_sec != t[0].tv_sec || s.st_atim.tv_nsec != t[0].tv_nsec || s.st_mtim.tv_sec != t[1].tv_sec || s.st_mtim.tv_nsec != t[1].tv_nsec;
                drop();
            }
        }
        CHECK("keep", bad == 0);

        if (pwrite(fd, buf, 100, 0) < 0)
            perror("pwrite");
        struct stat s0 = st(a);
        usleep(30000);
        int rd = open(a, O_RDONLY);
        if (read(rd, buf, 100) < 0)
            perror("read");
        close(rd);
        struct stat s1 = st(a);
        CHECK("atime", ns(s1.st_atim) > ns(s0.st_mtim) && ns(s1.st_mtim) == ns(s0.st_mtim) && ns(s1.st_ctim) == ns(s0.st_ctim));

        {
            const unsigned all = STATX_BASIC_STATS | STATX_BTIME;
            char c[600], e[600], l[600], s[600];
            snprintf(c, sizeof c, "%s-c", a);
            snprintf(e, sizeof e, "%s/e", d);
            snprintf(l, sizeof l, "%s-l", a);
            snprintf(s, sizeof s, "%s/s", d);
            long long m0, m1, t0 = now(), b0;
            int cf = open(c, O_RDWR | O_CREAT | O_EXCL, 0644), bad = 0;
            b0 = born(AT_FDCWD, c, all, &m0);
            // 粗い時計は 1 tick (10 ms まで) 前を言う
            bad |= (b0 != m0 || b0 < t0 - 20000000 || b0 > now()) << 0;
            usleep(30000);
            bad |= (write(cf, buf, 5000 > sizeof buf ? sizeof buf : 5000) < 0 || fchmod(cf, 0600) || link(c, l) || rename(c, e)) << 1;
            struct timespec old[2] = {{1000, 1}, {1000, 1}};
            bad |= (born(cf, "", all, &m1) != b0 || m1 <= m0) << 2;
            bad |= (utimensat(AT_FDCWD, e, old, 0) || born(AT_FDCWD, e, all, &m1) != b0 || m1 != 1000000000001LL) << 3;
            // 同じパスをくりかえし (aios は大きなロックなしの覚えから)、時刻のほかだけ、作った時刻だけ
            for (int i = 0; i < 5; i++)
                bad |= (born(AT_FDCWD, e, all, 0) != b0 || born(AT_FDCWD, e, STATX_BTIME, 0) != b0 || born(AT_FDCWD, l, STATX_SIZE | STATX_BTIME, 0) != b0) << 4;
            bad |= (born(AT_FDCWD, e, STATX_BASIC_STATS, 0) != -1 || born(AT_FDCWD, e, 0, 0) != -1) << 5;
            fsync(cf);
            drop();
            bad |= (born(AT_FDCWD, e, all, 0) != b0) << 6;
            int tf = open(dir, O_TMPFILE | O_RDWR, 0600);
            bad |= (tf < 0 || born(tf, "", all, &m1) != m1 || m1 <= b0) << 7;
            bad |= (symlink("x", s) || born(AT_FDCWD, s, all, &m1) != m1 || m1 <= b0) << 8;
            bad |= (born(AT_FDCWD, d, all, &m1) >= b0 || m1 < b0) << 9;
            bad |= (born(AT_FDCWD, "/proc/self/stat", all, 0) != -1) << 10;
            if (bad)
                printf("  born: 0x%x (%lld, mtime %lld, asked at %lld)\n", bad, b0, m0, t0);
            CHECK("born", bad == 0);
            close(cf), close(tf);
            unlink(e), unlink(l), unlink(s), unlink(c);
        }

        usleep(30000);
        int r = pwrite(fd, buf, 100, 50) != 100 || fdatasync(fd);
        struct stat s2 = st(a);
        r |= fsync(fd);
        drop();
        CHECK("data", r == 0 && ns(s2.st_mtim) > ns(s1.st_mtim) && ns(st(a).st_mtim) == ns(s2.st_mtim));

        munmap(m, 4096);
        close(fd);
        unlink(a);
        unlink(b);
        rmdir(d);
    }
    printf("fstime: %d failed\n", fails);
    return fails != 0;
}
