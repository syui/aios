// tmpfs の中身を大きなロックなしで読み書きしても (カーネルの tmpfs.rs)、Linux と同じか: aios の中で動かす
// (aarch64-linux-gnu-gcc -O2 -static -o tmprace test/tmprace.c)。DIR ごとに、4 つの組を SECS 秒 (既定 1) ずつ:
//   pages    同じファイルに、2 人が書き、2 人が読み、1 人が写しから読み、1 人が切りつめと穴あけ。読んだバイトは 0 か、その場所に
//            書いたもの (返したページを、ほかの人が使いはじめたあとに読んでいない: もう 1 人が、ほかのファイルに 0xee を
//            書いて消しつづける)
//   append   3 人が O_APPEND で、長さのちがう記録を書きたす。終わったあと、記録はみなそろい、切れても重なってもいない
//   names    3 人が、作る・書く・読む・名前を変える (ほかのディレクトリへも)・リンク・消す・mkdir / rmdir をくりかえす。
//            終わったら空で、tmpfs なら、空いているページと inode の数 (statfs) がはじめと同じ
//   list     2 人が作って消しつづけるディレクトリを、小さい入れ物の getdents64 で並べる。ずっとある名前は、ちょうど 1 度ずつ
// Linux でも通る。1 行に ok NAME か FAIL NAME、おしまいに tmprace: N failed
//   tmprace [-s SECS] [DIR...]   DIR (既定 /tmp) ごとに、その下に tr-PID を作って
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define BLOCKS 48
#define BS 4096

static int fails, secs = 1;
static double end;

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void verdict(const char *dir, const char *name, int bad, const char *why) {
    printf("%s %s %s%s%s\n", bad ? "FAIL" : "ok", name, dir, bad ? ": " : "", bad ? why : "");
    fflush(stdout);
    fails += !!bad;
}

static uint32_t rnd(uint32_t *s) {
    *s ^= *s << 13, *s ^= *s >> 17, *s ^= *s << 5;
    return *s;
}

// 子を n 人。みなの終わりの答えの和 (0 なら、みなうまくいった)
static int crew(int n, int (*work)(int)) {
    int bad = 0, st;
    end = now() + secs;
    fflush(stdout);
    for (int i = 0; i < n; i++) {
        pid_t p = fork();
        if (p < 0) return perror("fork"), 1;
        if (!p) _exit(work(i));
    }
    for (int i = 0; i < n; i++) {
        if (wait(&st) < 0 || !WIFEXITED(st) || WEXITSTATUS(st)) bad++;
    }
    return bad;
}

// ---- pages
// ブロック b のバイトは、書いた人 (0 か 1) ごとに 2 * b + 1 + 人。Linux は、書いているとちゅうの語が切れて見えることがある
static int see(const unsigned char *p, size_t n, int b, const char *who) {
    for (size_t i = 0; i < n; i++) {
        unsigned char c = ((volatile const unsigned char *)p)[i];
        if (c && c != 2 * b + 1 && c != 2 * b + 2) return printf("  %s: block %d byte %zu is %#x\n", who, b, i, c), 1;
    }
    return 0;
}

static sigjmp_buf jb;
static void bus(int s) {
    (void)s;
    siglongjmp(jb, 1);
}

static int page_work(int me) {
    static unsigned char buf[3 * BS];
    uint32_t s = 0x9e3779b9u * (me + 1);
    int fd = open("pages", O_RDWR), n = 0;
    if (fd < 0) return perror("pages"), 1;
    unsigned char *map = mmap(0, BLOCKS * BS, PROT_READ, MAP_SHARED, fd, 0);
    if (map == MAP_FAILED) return perror("mmap"), 1;
    signal(SIGBUS, bus);
    for (; now() < end; n++) {
        int b = rnd(&s) % (BLOCKS - 2), k = 1 + rnd(&s) % 3;
        if (me < 2) {
            for (int j = 0; j < k; j++) memset(buf + j * BS, 2 * (b + j) + 1 + me, BS);
            // ときどき、ブロックのとちゅうから
            int cut = rnd(&s) % 4 ? 0 : rnd(&s) % BS;
            if (pwrite(fd, buf + cut, k * BS - cut, b * BS + cut) != k * BS - cut) return perror("pwrite"), 1;
        } else if (me < 4) {
            ssize_t r = pread(fd, buf, k * BS, b * BS);
            if (r < 0) return perror("pread"), 1;
            for (int j = 0; j * BS < r; j++)
                if (see(buf + j * BS, r - j * BS < BS ? r - j * BS : BS, b + j, "pread")) return 1;
        } else if (me == 4) {
            if (!sigsetjmp(jb, 1) && see(map + b * BS, BS, b, "mmap")) return 1;
        } else if (me == 5) {
            int r = rnd(&s) % 3 ? ftruncate(fd, rnd(&s) % (BLOCKS * BS)) : fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, b * BS + rnd(&s) % BS, k * BS);
            if (r && errno != EOPNOTSUPP) return perror("cut"), 1;
        } else {
            memset(buf, 0xee, sizeof buf);
            int o = open("other", O_RDWR | O_CREAT, 0600);
            if (o < 0) return perror("other"), 1;
            for (int j = 0; j < 8; j++)
                if (write(o, buf, sizeof buf) != sizeof buf) return perror("other write"), 1;
            unlink("other");
            close(o);
        }
    }
    return 0;
}

static void pages(const char *dir) {
    int fd = open("pages", O_RDWR | O_CREAT | O_TRUNC, 0600);
    close(fd);
    verdict(dir, "pages", fd < 0 || crew(7, page_work), "wrong contents (above)");
    unlink("pages");
}

// ---- append
// 記録: 長さ (2)、人 (1)、番号 (4)、あとは (人 + 番号) の下 8 ビット
static int append_work(int me) {
    unsigned char b[6000];
    uint32_t s = 77u * (me + 1);
    int fd = open("log", O_WRONLY | O_APPEND);
    if (fd < 0) return perror("log"), 1;
    for (uint32_t n = 0; now() < end && n < 20000; n++) {
        uint16_t len = 7 + rnd(&s) % (rnd(&s) % 16 ? 200 : 5900);
        memcpy(b, &len, 2), b[2] = me, memcpy(b + 3, &n, 4);
        memset(b + 7, (me + n) & 0xff, len - 7);
        if (write(fd, b, len) != len) return perror("append"), 1;
    }
    return 0;
}

static void append(const char *dir) {
    char why[200] = "a writer failed";
    int fd = open("log", O_RDWR | O_CREAT | O_TRUNC, 0600), bad = fd < 0 || crew(3, append_work);
    struct stat st;
    if (!bad && !fstat(fd, &st) && st.st_size) {
        unsigned char *p = mmap(0, st.st_size, PROT_READ, MAP_PRIVATE, fd, 0);
        uint32_t next[3] = {0};
        off_t at = 0;
        for (; p != MAP_FAILED && at + 7 <= st.st_size && !bad; ) {
            uint16_t len;
            uint32_t n;
            memcpy(&len, p + at, 2), memcpy(&n, p + at + 3, 4);
            int who = p[at + 2];
            if (len < 7 || at + len > st.st_size || who > 2 || n != next[who]) bad = 1;
            for (int i = 7; !bad && i < len; i++) bad |= p[at + i] != ((who + n) & 0xff);
            if (bad) snprintf(why, sizeof why, "bad record at %lld (len %u, writer %d, number %u)", (long long)at, len, who, n);
            else next[who]++, at += len;
        }
        if (!bad && at != st.st_size) bad = 1, snprintf(why, sizeof why, "%lld bytes left over", (long long)(st.st_size - at));
    }
    close(fd);
    unlink("log");
    verdict(dir, "append", bad, why);
}

// ---- names
static int name_work(int me) {
    char a[64], b[64], c[64], d[64];
    static unsigned char buf[70000], back[70000];
    uint32_t s = 1234567u * (me + 1);
    for (uint32_t n = 0; now() < end; n++) {
        snprintf(a, 64, "d%d/f%u", me, n % 5), snprintf(b, 64, "d%d/g%d", (me + 1) % 3, me), snprintf(c, 64, "d%d/l%d", me, me);
        snprintf(d, 64, "d%d/s%u", (int)(rnd(&s) % 3), rnd(&s) % 2);
        int fd = open(a, O_RDWR | O_CREAT | O_EXCL, 0600);
        size_t len = rnd(&s) % (rnd(&s) % 8 ? 300 : sizeof buf);
        memset(buf, n, len);
        if (fd < 0 || write(fd, buf, len) != (ssize_t)len) return printf("  %s: %m\n", a), 1;
        if (pread(fd, back, sizeof back, 0) != (ssize_t)len || memcmp(buf, back, len)) return printf("  %s: read back differs\n", a), 1;
        if (rnd(&s) % 2) close(fd), fd = -1;
        if (link(a, c)) return printf("  link %s: %m\n", c), 1;
        if (rename(a, b)) return printf("  rename %s: %m\n", b), 1;
        struct stat st;
        if (stat(b, &st) || st.st_size != (off_t)len || st.st_nlink != 2) return printf("  stat %s: %m (size %lld, nlink %d)\n", b, (long long)st.st_size, (int)st.st_nlink), 1;
        if (unlink(c) || unlink(b)) return printf("  unlink %s: %m\n", b), 1;
        if (!stat(b, &st) || errno != ENOENT) return printf("  %s is still there\n", b), 1;
        // みなで同じ名前のディレクトリを
        if (mkdir(d, 0700) && errno != EEXIST) return printf("  mkdir %s: %m\n", d), 1;
        if (rmdir(d) && errno != ENOENT && errno != ENOTEMPTY) return printf("  rmdir %s: %m\n", d), 1;
        if (fd >= 0 && (fstat(fd, &st) || st.st_nlink != 0)) return printf("  fstat: nlink %d\n", (int)st.st_nlink), 1;
        close(fd);
    }
    return 0;
}

static void names(const char *dir) {
    struct statfs a, b;
    char d[64], why[200] = "a worker failed (above)";
    for (int i = 0; i < 3; i++) snprintf(d, 64, "d%d", i), mkdir(d, 0700);
    statfs(".", &a);
    int bad = crew(3, name_work);
    for (int i = 0; i < 6; i++) snprintf(d, 64, "d%d/s%d", i / 2, i % 2), rmdir(d);
    if (!bad && a.f_type == 0x01021994) {
        // 閉じたもの、消したものを返すのは、すこしあとのことがある
        for (double t = now() + 2; statfs(".", &b), (b.f_ffree != a.f_ffree || b.f_blocks - b.f_bfree > a.f_blocks - a.f_bfree) && now() < t; usleep(1000));
        if (b.f_ffree != a.f_ffree) bad = 1, snprintf(why, sizeof why, "inodes left: %lld", (long long)a.f_ffree - (long long)b.f_ffree);
    }
    for (int i = 0; i < 3; i++) {
        snprintf(d, 64, "d%d", i);
        if (rmdir(d) && !bad) bad = 1, snprintf(why, sizeof why, "rmdir %s: %m", d);
    }
    verdict(dir, "names", bad, why);
}

// ---- list
#define KEEP 40
static int list_work(int me) {
    char p[64];
    if (me) {
        for (uint32_t n = 0; now() < end; n++) {
            snprintf(p, 64, "list/%d-%u", me, n % 50);
            if (unlink(p) && errno != ENOENT) return perror("unlink"), 1;
            int fd = open(p, O_WRONLY | O_CREAT, 0600);
            if (fd < 0) return perror("create"), 1;
            close(fd);
        }
        return 0;
    }
    int fd = open("list", O_RDONLY | O_DIRECTORY), rounds = 0;
    for (; now() < end; rounds++) {
        int seen[KEEP] = {0}, dots = 0;
        char b[400] __attribute__((aligned(8)));
        lseek(fd, 0, SEEK_SET);
        for (long n; (n = syscall(SYS_getdents64, fd, b, sizeof b)) != 0; ) {
            if (n < 0) return perror("getdents64"), 1;
            for (long i = 0; i < n; i += *(unsigned short *)(b + i + 16)) {
                const char *s = b + i + 19;
                if (!strncmp(s, "keep", 4)) seen[atoi(s + 4)]++;
                dots += !strcmp(s, ".") + !strcmp(s, "..");
            }
        }
        for (int i = 0; i < KEEP; i++)
            if (seen[i] != 1) return printf("  round %d: keep%d came %d times\n", rounds, i, seen[i]), 1;
        if (dots != 2) return printf("  round %d: %d dots\n", rounds, dots), 1;
    }
    return rounds == 0;
}

static void list(const char *dir) {
    char p[64];
    mkdir("list", 0700);
    for (int i = 0; i < KEEP; i++) snprintf(p, 64, "list/keep%d", i), close(open(p, O_WRONLY | O_CREAT, 0600));
    int bad = crew(3, list_work);
    for (int i = 0; i < KEEP; i++) snprintf(p, 64, "list/keep%d", i), unlink(p);
    for (int i = 0; i < 100; i++) snprintf(p, 64, "list/%d-%d", 1 + i / 50, i % 50), unlink(p);
    if (rmdir("list") && !bad) perror("  rmdir list"), bad = 1;
    verdict(dir, "list", bad, "wrong names (above)");
}

int main(int argc, char **argv) {
    int i = 1;
    if (argc > 2 && !strcmp(argv[1], "-s")) secs = atoi(argv[2]), i = 3;
    do {
        const char *dir = i < argc ? argv[i] : "/tmp";
        char top[300];
        snprintf(top, sizeof top, "%s/tr-%d", dir, (int)getpid());
        if (mkdir(top, 0700) || chdir(top)) return perror(top), 1;
        pages(dir);
        append(dir);
        names(dir);
        list(dir);
        if (chdir("/") || rmdir(top)) perror(top), fails++;
    } while (++i < argc);
    printf("tmprace: %d failed\n", fails);
    return !!fails;
}
