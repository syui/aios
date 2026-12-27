// 書いたファイルを閉じるのも、小さいファイルの中身を返すのも、大きなロックなし (カーネルの file::fast_close と
// ExtFs::fast_unlink) になっても、Linux と同じ答えになり、ブロックが二重に使われないか:
//   holders   閉じるときの仕事: flock と POSIX のロックが外れ、IN_CLOSE_WRITE が来て、消したあとに閉じると場所がすぐもどる。
//             dup したもの、子が持つものは、片方を閉じてももう片方で書ける
//   blocks    書きたして閉じると、先にとっておいた分も返る (st_blocks と statfs の空きが、書いた分だけ)
//   churn     4 つのプロセスが、中身のちがうファイル (0 から 90 KiB) をいつも 32 こ持ちながら、作る・書く・閉じる・
//             読みなおす・消すをくりかえす。読んだ中身はいつも自分の書いたもの。終わったら空きがもとにもどる
//   threads   表を分けあう 3 つのスレッドが書いて閉じるあいだ、1 つが dup と fstat を、ほかのプロセスが /proc/PID/fd と
//             pidfd_getfd をくりかえす。中身はそのままで、fd が残らない
//   closefast DIR [秒]
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/inotify.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int bad;
#define NEED(c, ...) ((c) ? 0 : (bad++, printf("FAIL %d: ", __LINE__), printf(__VA_ARGS__), printf(" (errno %d)\n", errno), fflush(stdout), 1))

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static long long space(void) {
    struct statfs s;
    return statfs(".", &s) ? -1 : (long long)s.f_bfree * s.f_bsize;
}

// 空きが want にもどるまで待つ (ほかの人の書き出しが少し動かすので、slack まではよい)
static int back(long long want, long long slack) {
    for (int i = 0; i < 100; i++) {
        if (space() >= want - slack) return 1;
        sync();
        usleep(20000);
    }
    return 0;
}

static void holders(void) {
    int fd = open("h", O_RDWR | O_CREAT | O_TRUNC, 0644), b, st;
    NEED(fd >= 0 && write(fd, "abcd", 4) == 4, "create");
    NEED(flock(fd, LOCK_EX) == 0, "flock");
    b = open("h", O_RDWR);
    NEED(flock(b, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK, "the lock is held");
    close(fd);
    NEED(flock(b, LOCK_EX | LOCK_NB) == 0, "closing a written file drops its flock");
    close(b);

    fd = open("h", O_RDWR);
    struct flock l = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    NEED(fcntl(fd, F_SETLK, &l) == 0, "posix lock");
    b = open("h", O_RDWR);
    close(b);
    if (!fork()) {
        int c = open("h", O_RDWR);
        _exit(fcntl(c, F_SETLK, &l) != 0);
    }
    wait(&st);
    NEED(st == 0, "closing any descriptor of the file drops the posix locks");
    close(fd);

    int in = inotify_init1(IN_NONBLOCK);
    char ev[4096];
    NEED(inotify_add_watch(in, "h", IN_CLOSE_WRITE | IN_CLOSE_NOWRITE) > 0, "watch");
    fd = open("h", O_WRONLY);
    write(fd, "x", 1);
    close(fd);
    ssize_t n = read(in, ev, sizeof ev);
    NEED(n > 0 && ((struct inotify_event *)ev)->mask == IN_CLOSE_WRITE, "IN_CLOSE_WRITE");
    close(open("h", O_RDONLY));
    n = read(in, ev, sizeof ev);
    NEED(n > 0 && ((struct inotify_event *)ev)->mask == IN_CLOSE_NOWRITE, "IN_CLOSE_NOWRITE");
    close(in);

    // dup と、子の持つもの
    fd = open("h", O_RDWR | O_TRUNC);
    b = dup(fd);
    write(fd, "12", 2);
    close(fd);
    NEED(write(b, "34", 2) == 2, "the other descriptor still writes");
    if (!fork()) {
        usleep(20000);
        _exit(write(b, "56", 2) != 2);
    }
    close(b);
    wait(&st);
    char r[16] = "";
    fd = open("h", O_RDONLY);
    NEED(st == 0 && read(fd, r, 16) == 6 && !memcmp(r, "123456", 6), "all three wrote at the shared position");
    close(fd);
    NEED(close(fd) == -1 && errno == EBADF, "closed is closed");

    // 消してから閉じる: 場所は閉じたときに
    sync();
    long long s0 = space();
    static char big[1 << 20];
    memset(big, 7, sizeof big);
    fd = open("g", O_RDWR | O_CREAT, 0644);
    for (int i = 0; i < 8; i++) write(fd, big, sizeof big);
    unlink("g");
    NEED(space() < s0 - (4 << 20), "an open deleted file keeps its blocks");
    struct stat t;
    NEED(fstat(fd, &t) == 0 && t.st_nlink == 0 && pread(fd, r, 1, 5 << 20) == 1 && r[0] == 7, "and reads");
    close(fd);
    NEED(back(s0, 1 << 20), "closing it gives them back: %lld of %lld", space(), s0);
    unlink("h");
}

static void blocks(void) {
    sync();
    long long s0 = space();
    char b[4096];
    memset(b, 1, sizeof b);
    for (int i = 0; i < 20; i++) {
        char n[16];
        snprintf(n, 16, "b%d", i);
        int fd = open(n, O_WRONLY | O_CREAT | O_APPEND, 0644);
        for (int k = 0; k < 10; k++) write(fd, b, 4096);
        close(fd);
        struct stat t;
        NEED(stat(n, &t) == 0 && t.st_size == 40960 && t.st_blocks >= 80 && t.st_blocks <= 96, "%s: %lld blocks", n, (long long)t.st_blocks);
    }
    long long used = s0 - space();
    NEED(used < 20 * 40960 + (1 << 20), "20 files of 40 KiB take %lld bytes", used);
    for (int i = 0; i < 20; i++) {
        char n[16];
        snprintf(n, 16, "b%d", i);
        unlink(n);
    }
}

#define LIVE 32
#define TOP (90 << 10)

static void fill(char *b, int len, unsigned seed) {
    unsigned x = seed * 2654435761u + 1;
    for (int i = 0; i + 4 <= len; i += 4) {
        x = x * 1103515245 + 12345;
        memcpy(b + i, &x, 4);
    }
    for (int i = len & ~3; i < len; i++) b[i] = seed;
}

static int same(const char *n, unsigned seed, int len) {
    static char a[TOP + 8], b[TOP + 8];
    int fd = open(n, O_RDONLY);
    int k = read(fd, a, sizeof a);
    close(fd);
    fill(b, len, seed);
    return fd >= 0 && k == len && !memcmp(a, b, len);
}

static int churner(int id, double until) {
    static char b[TOP + 8];
    unsigned seed[LIVE] = {0}, s = id * 1000003 + 1, x = id + 1;
    int len[LIVE], wrong = 0;
    char d[16], n[16];
    snprintf(d, 16, "c%d", id);
    mkdir(d, 0755);
    if (chdir(d)) return 1;
    for (long k = 0; now() < until && !wrong; k++) {
        x = x * 1103515245 + 12345;
        int i = x >> 16 & (LIVE - 1);
        snprintf(n, 16, "f%d", i);
        if (seed[i]) {
            if (!same(n, seed[i], len[i])) wrong++, printf("FAIL churn: %s/%s is not what was written\n", d, n);
            if (unlink(n)) wrong++, printf("FAIL churn: unlink %s (errno %d)\n", n, errno);
        }
        // たいてい小さく、ときどき大きく
        len[i] = x >> 24 & 7 ? x >> 8 & 0x1fff : (x >> 4) % TOP;
        seed[i] = ++s;
        fill(b, len[i], seed[i]);
        int fd = open(n, (k & 1 ? O_WRONLY : O_RDWR) | O_CREAT | O_EXCL, 0644), at = 0;
        // 1 度か、分けて
        while (fd >= 0 && at < len[i]) {
            int w = k % 3 ? len[i] - at : len[i] - at < 3000 ? len[i] - at : 3000;
            if (write(fd, b + at, w) != w) {
                wrong++, printf("FAIL churn: write %d (errno %d)\n", w, errno);
                break;
            }
            at += w;
        }
        if (fd < 0 || close(fd)) wrong++, printf("FAIL churn: open or close (errno %d)\n", errno);
    }
    for (int i = 0; i < LIVE; i++) {
        snprintf(n, 16, "f%d", i);
        if (!seed[i]) continue;
        if (!same(n, seed[i], len[i])) wrong++, printf("FAIL churn: %s/%s at the end\n", d, n);
        unlink(n);
    }
    fflush(stdout);
    if (chdir("..") || rmdir(d)) wrong++, printf("FAIL churn: rmdir (errno %d)\n", errno);
    fflush(stdout);
    return wrong;
}

static void churn(double sec) {
    sync();
    long long s0 = space();
    double until = now() + sec;
    fflush(stdout);
    for (int i = 0; i < 4; i++)
        if (!fork()) _exit(churner(i, until) != 0);
    int st;
    for (int i = 0; i < 4; i++) {
        wait(&st);
        NEED(st == 0, "a churner found something wrong (status %#x)", st);
    }
    NEED(back(s0, 1 << 20), "the space comes back: %lld of %lld", space(), s0);
}

static volatile int stop;
static double until_t;

static void *writer(void *a) {
    long id = (long)a, wrong = 0;
    char n[16], b[5000], r[5000];
    for (unsigned k = 0; now() < until_t; k++) {
        snprintf(n, 16, "t%ld.%u", id, k & 7);
        int len = 1 + k * 37 % 5000;
        fill(b, len, k + id * 77);
        int fd = open(n, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        if (fd < 0 || write(fd, b, len) != len || close(fd)) wrong++;
        fd = open(n, O_RDONLY);
        if (fd < 0 || read(fd, r, sizeof r) != len || memcmp(b, r, len) || close(fd)) wrong++;
        if (k & 1) unlink(n);
    }
    for (int k = 0; k < 8; k++) snprintf(n, 16, "t%ld.%d", id, k), unlink(n);
    return (void *)wrong;
}

static void *looker(void *a) {
    (void)a;
    while (!stop) {
        for (int fd = 3; fd < 10; fd++) {
            struct stat t;
            fstat(fd, &t);
            int d = fcntl(fd, F_DUPFD, 40);
            if (d >= 0) close(d);
        }
    }
    return 0;
}

static int fds(void) {
    int n = 0;
    DIR *d = opendir("/proc/self/fd");
    while (d && readdir(d)) n++;
    if (d) closedir(d);
    return n;
}

static void threads(double sec) {
    int before = fds(), me = getpid(), st;
    fflush(stdout);
    pid_t k = fork();
    if (!k) {
        int p = syscall(SYS_pidfd_open, me, 0);
        char n[64], l[256];
        for (;;) {
            if (getppid() != me) _exit(0);
            for (int fd = 3; fd < 10; fd++) {
                snprintf(n, 64, "/proc/%d/fd/%d", me, fd);
                if (readlink(n, l, sizeof l) < 0) continue;
                int g = syscall(SYS_pidfd_getfd, p, fd, 0);
                if (g >= 0) close(g);
            }
        }
    }
    until_t = now() + sec;
    pthread_t t[4];
    for (long i = 0; i < 3; i++) pthread_create(&t[i], 0, writer, (void *)i);
    pthread_create(&t[3], 0, looker, 0);
    for (int i = 0; i < 3; i++) {
        void *r;
        pthread_join(t[i], &r);
        NEED(!r, "a thread read something else %ld times", (long)r);
    }
    stop = 1;
    pthread_join(t[3], 0);
    kill(k, SIGKILL);
    waitpid(k, &st, 0);
    NEED(fds() == before, "%d descriptors left", fds() - before);
}

int main(int argc, char **argv) {
    double sec = argc > 2 ? atof(argv[2]) : 3;
    if (argc < 2 || chdir(argv[1])) return perror("closefast DIR"), 1;
    mkdir("closefast.d", 0755);
    if (chdir("closefast.d")) return perror("closefast.d"), 1;
    signal(SIGPIPE, SIG_IGN);
    // POSIX のロックを取った fd の表は、そのあとずっとふつうの道で閉じる: 子で
    fflush(stdout);
    if (!fork()) {
        holders();
        fflush(stdout);
        _exit(bad != 0);
    }
    int st;
    wait(&st);
    NEED(st == 0, "holders (status %#x)", st);
    blocks();
    churn(sec);
    threads(sec / 2);
    if (chdir("..") || rmdir("closefast.d")) NEED(0, "rmdir");
    printf("closefast: %d failed\n", bad);
    return bad != 0;
}
