// rlimit が守られるか (aish の ulimit -t -f -u -v -d): Linux とくらべる (test/ldiff.sh ulimits)。
//   cpu        RLIMIT_CPU のソフト 1 秒・ハード 3 秒で回りつづける: ハンドラなしなら SIGXCPU で落ちる。ハンドラがあれば
//              SIGXCPU を何回受けたか、そのときの getrlimit のソフト、おしまいに SIGKILL か (getrlimit(2) の BUGS)
//   fsize      RLIMIT_FSIZE 100 バイト: 150 バイトの write は 100、その先は EFBIG と SIGXFSZ、ftruncate も。ハンドラなしは
//              SIGXFSZ で落ちる
//   nproc      RLIMIT_NPROC 1 で fork (root でなければ EAGAIN)
//   as         RLIMIT_AS をいまの大きさ + 16 MiB に: 64 MiB の mmap は ENOMEM、4 MiB はとれる、brk も
//   data       RLIMIT_DATA をいまの VmData + 16 MiB に: 書けるプライベートの 64 MiB は ENOMEM、読むだけはとれる
// 1 行ずつ答え。時間や番地は出さない (秒は四捨五入)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *dir = "/tmp";
static volatile unsigned long sink;
static volatile int nsig;
static int pfd[2];

static const char *how(int st) {
    static char b[64];
    if (WIFEXITED(st))
        snprintf(b, sizeof b, "exit %d", WEXITSTATUS(st));
    else if (WIFSIGNALED(st))
        snprintf(b, sizeof b, "killed by %s", sigabbrev_np(WTERMSIG(st)) ? sigabbrev_np(WTERMSIG(st)) : "?");
    else
        snprintf(b, sizeof b, "status %#x", st);
    return b;
}

static void spin(void) {
    for (;;)
        for (int i = 0; i < 100000; i++)
            sink += i;
}

static void on_xcpu(int s) {
    (void)s;
    struct rlimit r;
    getrlimit(RLIMIT_CPU, &r);
    long v = (long)r.rlim_cur;
    (void)!write(pfd[1], &v, sizeof v);
    nsig++;
}

static void cpu(int handler) {
    if (pipe(pfd) < 0)
        return;
    pid_t c = fork();
    if (c == 0) {
        close(pfd[0]);
        if (handler)
            signal(SIGXCPU, on_xcpu);
        struct rlimit r = {1, 3};
        setrlimit(RLIMIT_CPU, &r);
        // 上限を守らないなら、10 秒で SIGALRM で落ちる
        alarm(10);
        spin();
    }
    close(pfd[1]);
    long v, soft[16];
    int n = 0;
    while (read(pfd[0], &v, sizeof v) == sizeof v)
        if (n < 16)
            soft[n++] = v;
    close(pfd[0]);
    int st;
    struct rusage ru;
    wait4(c, &st, 0, &ru);
    // 秒は四捨五入 (Linux の cputime の見つもりは、上限の時刻より少し小さく見えることがある)
    long sec = ru.ru_utime.tv_sec + ru.ru_stime.tv_sec + (ru.ru_utime.tv_usec + ru.ru_stime.tv_usec + 500000) / 1000000;
    if (!handler) {
        printf("cpu 1/3, no handler: %s after %ld s\n", how(st), sec);
        return;
    }
    printf("cpu 1/3, handler: SIGXCPU %d times, soft then:", n);
    for (int i = 0; i < n; i++)
        printf(" %ld", soft[i]);
    printf(", %s after %ld s\n", how(st), sec);
}

static volatile int xfsz;
static void on_xfsz(int s) {
    (void)s;
    xfsz++;
}

static void fsize(void) {
    char path[4200];
    snprintf(path, sizeof path, "%s/.ulimits-fsize", dir);
    // 子の答えはパイプで親が出す (出力がファイルなら、子の printf も 100 バイトをこえて EFBIG になる)
    int rp[2];
    if (pipe(rp) < 0)
        return;
    pid_t c = fork();
    if (c == 0) {
        close(rp[0]);
        signal(SIGXFSZ, on_xfsz);
        struct rlimit r = {100, 100};
        setrlimit(RLIMIT_FSIZE, &r);
        unlink(path);
        int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0600);
        char b[150];
        memset(b, 'x', sizeof b);
        long w1 = write(fd, b, 150);
        int s1 = xfsz;
        errno = 0;
        long w2 = write(fd, b, 10);
        int e2 = errno, s2 = xfsz;
        errno = 0;
        long w3 = pwrite(fd, b, 10, 95);
        int e3 = errno;
        errno = 0;
        long w4 = pwrite(fd, b, 10, 200);
        int e4 = errno, s4 = xfsz;
        errno = 0;
        int t1 = ftruncate(fd, 200);
        int et = errno, st = xfsz;
        int t2 = ftruncate(fd, 50);
        struct stat sb;
        fstat(fd, &sb);
        dprintf(rp[1], "fsize 100: write 150 -> %ld (SIGXFSZ %d), write 10 -> %ld %s (SIGXFSZ %d), pwrite at 95 -> %ld %s, "
               "pwrite at 200 -> %ld %s (SIGXFSZ %d), ftruncate 200 -> %d %s (SIGXFSZ %d), ftruncate 50 -> %d, size %ld\n",
               w1, s1, w2, w2 < 0 ? strerrorname_np(e2) : "", s2, w3, w3 < 0 ? strerrorname_np(e3) : "", w4,
               w4 < 0 ? strerrorname_np(e4) : "", s4, t1, t1 < 0 ? strerrorname_np(et) : "", st, t2, (long)sb.st_size);
        _exit(0);
    }
    close(rp[1]);
    char line[512];
    long n = read(rp[0], line, sizeof line - 1);
    close(rp[0]);
    if (n > 0)
        printf("%.*s", (int)n, line);
    int st;
    waitpid(c, &st, 0);
    c = fork();
    if (c == 0) {
        struct rlimit r = {100, 100};
        setrlimit(RLIMIT_FSIZE, &r);
        int fd = open(path, O_WRONLY | O_TRUNC);
        char b[200];
        memset(b, 'y', sizeof b);
        (void)!write(fd, b, 200);
        (void)!write(fd, b, 1);
        _exit(0);
    }
    waitpid(c, &st, 0);
    struct stat sb;
    stat(path, &sb);
    printf("fsize 100, no handler: %s, size %ld\n", how(st), (long)sb.st_size);
    unlink(path);
}

static void nproc(void) {
    pid_t c = fork();
    if (c == 0) {
        struct rlimit r = {1, 1};
        setrlimit(RLIMIT_NPROC, &r);
        pid_t g = fork();
        int e = errno;
        if (g == 0)
            _exit(0);
        if (g > 0)
            waitpid(g, NULL, 0);
        printf("nproc 1 (%s): fork -> %s\n", getuid() ? "user" : "root", g < 0 ? strerrorname_np(e) : "ok");
        fflush(stdout);
        _exit(0);
    }
    waitpid(c, NULL, 0);
}

// /proc/self/status の KEY (kB)
static long status_kb(const char *key) {
    FILE *f = fopen("/proc/self/status", "r");
    char line[256];
    long v = -1;
    size_t n = strlen(key);
    while (f && fgets(line, sizeof line, f))
        if (!strncmp(line, key, n) && line[n] == ':')
            v = atol(line + n + 1);
    if (f)
        fclose(f);
    return v;
}

static const char *mm(size_t len, int prot) {
    void *p = mmap(NULL, len, prot, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED)
        return strerrorname_np(errno);
    munmap(p, len);
    return "ok";
}

static void as(void) {
    pid_t c = fork();
    if (c == 0) {
        long kb = status_kb("VmSize");
        struct rlimit r = {(kb << 10) + (16 << 20), RLIM_INFINITY};
        setrlimit(RLIMIT_AS, &r);
        const char *big = mm(64 << 20, PROT_READ | PROT_WRITE), *small = mm(4 << 20, PROT_READ | PROT_WRITE);
        void *b0 = sbrk(0);
        int bad = sbrk(64 << 20) == (void *)-1;
        int e = errno;
        if (!bad)
            (void)!brk(b0);
        int ok = sbrk(1 << 20) != (void *)-1;
        printf("as +16M: mmap 64M -> %s, mmap 4M -> %s, sbrk 64M -> %s, sbrk 1M -> %s\n", big, small, bad ? strerrorname_np(e) : "ok",
               ok ? "ok" : "fail");
        fflush(stdout);
        _exit(0);
    }
    waitpid(c, NULL, 0);
}

static void data(void) {
    pid_t c = fork();
    if (c == 0) {
        long kb = status_kb("VmData");
        struct rlimit r = {(kb << 10) + (16 << 20), RLIM_INFINITY};
        setrlimit(RLIMIT_DATA, &r);
        const char *big = mm(64 << 20, PROT_READ | PROT_WRITE), *ro = mm(64 << 20, PROT_READ), *small = mm(4 << 20, PROT_READ | PROT_WRITE);
        printf("data +16M: rw 64M -> %s, ro 64M -> %s, rw 4M -> %s\n", big, ro, small);
        fflush(stdout);
        _exit(0);
    }
    waitpid(c, NULL, 0);
}

int main(int argc, char **argv) {
    if (argc > 1)
        dir = argv[1];
    setvbuf(stdout, NULL, _IONBF, 0);
    cpu(0);
    cpu(1);
    fsize();
    nproc();
    as();
    data();
    return 0;
}
