// ファイルのロックを待つ人が多いとき (kernel/src/locks.rs): だれかがほかのファイルのロックを外すたびに、機械じゅうの待つ人が起きないか、
// 持ち主がなくなるときや flock を外すときに、ほかの人のロックを見て回らないか。待つ人とロックがないときと、多いときの 1 回の時間を
// くらべる。待っている人が、外れたらかならず起きるか (flock、POSIX、OFD、切りかえ、一部だけ外す、持ち主の終わり) も見る。
// Linux でも通る。しくじった数を終了コードで
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef F_OFD_SETLK
#define F_OFD_SETLK 37
#define F_OFD_SETLKW 38
#endif

static int fails;
#define WAITERS 600
#define FILES 900

static double us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}

static int lk(int fd, int cmd, short type, off_t start, off_t len) {
    struct flock l = {.l_type = type, .l_whence = SEEK_SET, .l_start = start, .l_len = len};
    return fcntl(fd, cmd, &l);
}

static int file(void) {
    int fd = memfd_create("lk", 0);
    if (fd < 0) {
        perror("memfd_create");
        exit(2);
    }
    return fd;
}

// 開きなおす (べつの OpenFile)
static int again(int fd) {
    char p[64];
    snprintf(p, sizeof p, "/proc/self/fd/%d", fd);
    return open(p, O_RDWR);
}

static int cmp(const void *a, const void *b) {
    double x = *(double *)a, y = *(double *)b;
    return x < y ? -1 : x > y;
}

static int A, B;

static void posix_pair(void) {
    lk(A, F_SETLK, F_WRLCK, 0, 10);
    lk(A, F_SETLK, F_UNLCK, 0, 10);
}
static void flock_pair(void) {
    flock(B, LOCK_EX);
    flock(B, LOCK_UN);
}
static void owner_gone(void) {
    pid_t p = fork();
    if (p == 0) {
        lk(A, F_SETLK, F_WRLCK, 100, 1);
        _exit(0);
    }
    waitpid(p, 0, 0);
}
static void file_gone(void) {
    int fd = again(B);
    flock(fd, LOCK_SH);
    close(fd);
}

static const struct { const char *name; void (*f)(void); int n; } K[] = {
    {"fcntl lock and unlock", posix_pair, 400},
    {"flock and unlock", flock_pair, 400},
    {"a process with a lock ends", owner_gone, 60},
    {"a file with a flock is closed", file_gone, 200},
};
#define NK (int)(sizeof K / sizeof *K)

static double mid(int k) {
    static double t[400];
    K[k].f();
    for (int i = 0; i < K[k].n; i++) {
        double a = us();
        K[k].f();
        t[i] = us() - a;
    }
    qsort(t, K[k].n, sizeof *t, cmp);
    return t[K[k].n / 2];
}

// 待っている子が起きて、終わるか (5 秒まで)
static void ends(const char *what, pid_t p) {
    int st = 0;
    for (double t0 = us(); us() - t0 < 5e6; usleep(500))
        if (waitpid(p, &st, WNOHANG) == p) {
            if (st) {
                printf("FAIL %s: the waiter got an error (status %x)\n", what, st);
                fails++;
            } else {
                printf("ok %s\n", what);
            }
            return;
        }
    printf("FAIL %s: the waiter is still asleep\n", what);
    fails++;
    kill(p, SIGKILL);
    waitpid(p, 0, 0);
}

// 子がロックで眠るのを待つ: 1 回眠っているだけでは、まだ先かもしれないので、少しおく
static void asleep(pid_t p) {
    char path[64], s[256] = "";
    snprintf(path, sizeof path, "/proc/%d/stat", p);
    for (int n = 0, i = 0; n < 5 && i < 3000; i++, usleep(1000)) {
        int fd = open(path, O_RDONLY), r = fd < 0 ? 0 : read(fd, s, sizeof s - 1);
        close(fd);
        s[r > 0 ? r : 0] = 0;
        char *c = strrchr(s, ')');
        n = c && c[2] == 'S' ? n + 1 : 0;
    }
}

// 子は others を閉じる (受けついだままだと、親が閉じても最後の口にならない)
static int others = -1;
static pid_t waiter(int fd, int how, off_t start, off_t len) {
    pid_t p = fork();
    if (p == 0) {
        prctl(PR_SET_PDEATHSIG, SIGKILL);
        close(others);
        int f = again(fd);
        _exit(!!(how == 0 ? flock(f, LOCK_EX) : lk(f, how, F_WRLCK, start, len)));
    }
    asleep(p);
    return p;
}

static void wakes(void) {
    int f = file(), g = others = again(f);
    pid_t p;
    flock(f, LOCK_EX);
    p = waiter(f, 0, 0, 0);
    flock(f, LOCK_UN);
    ends("flock: unlock wakes", p);

    flock(g, LOCK_EX);
    p = waiter(f, 0, 0, 0);
    close(g);
    ends("flock: the last close wakes", p);

    lk(f, F_SETLK, F_WRLCK, 0, 100);
    p = waiter(f, F_SETLKW, 40, 10);
    lk(f, F_SETLK, F_UNLCK, 40, 10);
    ends("fcntl: unlocking a part wakes", p);

    lk(f, F_SETLK, F_WRLCK, 0, 100);
    pid_t r = fork();
    if (r == 0) {
        int x = again(f);
        _exit(!!lk(x, F_SETLKW, F_RDLCK, 0, 100));
    }
    asleep(r);
    lk(f, F_SETLK, F_RDLCK, 0, 100);
    ends("fcntl: from write to read wakes a reader", r);

    p = waiter(f, F_OFD_SETLKW, 0, 1);
    close(dup(f));
    ends("fcntl: closing any fd of the file wakes", p);

    g = others = again(f);
    lk(g, F_OFD_SETLK, F_WRLCK, 0, 0);
    p = waiter(f, F_SETLKW, 5, 1);
    close(g);
    ends("OFD: the last close wakes", p);

    // 持ち主が終わる
    int up[2];
    char c;
    if (pipe(up))
        exit(2);
    pid_t o = fork();
    if (o == 0) {
        lk(f, F_SETLK, F_WRLCK, 0, 0);
        if (write(up[1], "x", 1) != 1)
            _exit(1);
        pause();
        _exit(0);
    }
    if (read(up[0], &c, 1) != 1)
        exit(2);
    p = waiter(f, F_SETLKW, 5, 1);
    kill(o, SIGKILL);
    waitpid(o, 0, 0);
    ends("fcntl: the owner's end wakes", p);
    close(f);
}

int main(void) {
    struct rlimit rl;
    getrlimit(RLIMIT_NOFILE, &rl);
    rl.rlim_cur = rl.rlim_max;
    setrlimit(RLIMIT_NOFILE, &rl);
    setvbuf(stdout, 0, _IOLBF, 0);
    wakes();
    A = file(), B = file();
    double before[NK], after[NK];
    for (int k = 0; k < NK; k++)
        before[k] = mid(k);
    // ほかのファイル: 1 つを持って、多くの人が待つ。多くのファイルに flock とレコードロック
    int held = file(), held2 = file();
    flock(held, LOCK_EX);
    lk(held2, F_SETLK, F_WRLCK, 0, 0);
    static pid_t w[WAITERS];
    for (int i = 0; i < WAITERS; i++) {
        w[i] = fork();
        if (w[i] == 0) {
            prctl(PR_SET_PDEATHSIG, SIGKILL);
            int f = again(i & 1 ? held : held2);
            i & 1 ? flock(f, LOCK_EX) : lk(f, F_SETLKW, F_WRLCK, i, 1);
            _exit(0);
        }
        if (w[i] < 0) {
            perror("fork");
            return 2;
        }
    }
    asleep(w[WAITERS - 1]);
    pid_t holder[8];
    int up[2];
    char c;
    if (pipe(up))
        return 2;
    for (int h = 0; h < 8; h++) {
        holder[h] = fork();
        if (holder[h] == 0) {
            prctl(PR_SET_PDEATHSIG, SIGKILL);
            for (int i = 0; i < FILES; i++) {
                int f = memfd_create("m", 0);
                if (f < 0)
                    break;
                flock(f, LOCK_SH);
                lk(f, F_SETLK, F_WRLCK, 0, 1);
            }
            if (write(up[1], "x", 1) != 1)
                _exit(1);
            pause();
            _exit(0);
        }
    }
    for (int h = 0; h < 8; h++)
        if (read(up[0], &c, 1) != 1)
            return 2;
    usleep(100000);
    for (int k = 0; k < NK; k++) {
        after[k] = mid(k);
        double most = before[k] * 4 + 15;
        int bad = after[k] > most;
        fails += bad;
        printf("%s %s: %.1f us, with %d waiters and %d locks of others %.1f us (at most %.1f)\n", bad ? "FAIL" : "ok", K[k].name, before[k], WAITERS, 8 * FILES * 2, after[k], most);
    }
    for (int i = 0; i < WAITERS; i++)
        kill(w[i], SIGKILL);
    for (int h = 0; h < 8; h++)
        kill(holder[h], SIGKILL);
    while (wait(0) > 0)
        ;
    printf("lockcrowd: %d failed\n", fails);
    return fails > 125 ? 125 : fails;
}
