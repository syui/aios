// ファイルの時刻の細かさ: 同じ秒のうちに 2 度書いても mtime がちがう (make と cargo は、これで作りなおすかを決める)。
// Linux の ext4 と tmpfs は tick の細かさ (current_time)、utimensat は ns まで持つ。引数のディレクトリごとに
// (既定 /tmp。ext4 は @home で):
//   steps     30 ms あけて 10 度書く (足す、その場で書きかえる、MAP_SHARED): mtime と ctime が毎回進む
//   order     30 ms あけて作った 2 つのファイルとディレクトリの時刻が、作った順
//   fast      同じところを 300 ms 書きつづける (aios は大きなロックなしの pwrite): 終わりの mtime が 50 ms とおくれない
//   keep      utimensat の ns が、そのまま残る (2038 年と 2106 年より先も)。キャッシュを捨てて (root なら) 読みなおしても
//   atime     書いてから 30 ms あけて読むと、atime が mtime より新しい (relatime)。読むだけなら mtime は変わらない
//   data      その場で書いて fdatasync しても、mtime は進んでいて、あとの fsync と sync も通る
// 1 行に ok NAME か FAIL NAME、おしまいに fstime: N failed
// (zig cc -target aarch64-linux-musl -O2 -static -o fstime test/fstime.c)
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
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
        const char *how[] = {"steps-append", "steps-inplace", "steps-mmap"};
        for (int h = 0; h < 3; h++) {
            int bad = 0;
            struct stat was = st(a);
            for (int i = 0; i < 10; i++) {
                usleep(30000);
                if (h == 0 ? pwrite(fd, buf, 100, st(a).st_size) < 0 : h == 1 ? pwrite(fd, buf, 100, 7) < 0 : 0)
                    perror("pwrite");
                if (h == 2) {
                    m[i]++;
                    msync(m, 4096, MS_SYNC);
                }
                struct stat s = st(a);
                bad += ns(s.st_mtim) <= ns(was.st_mtim) || ns(s.st_ctim) <= ns(was.st_ctim) || ns(s.st_mtim) > now();
                was = s;
            }
            CHECK(how[h], bad == 0);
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
