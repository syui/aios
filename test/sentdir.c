// ディレクトリの名前を変えても、もう持っている人は、同じディレクトリにいる: ソケットで送っている途中の fd、ほかのスレッドが使っている途中の
// fd、眠っている人の cwd と開いたもの、写したファイル。もとの名前には、べつのディレクトリ (にせもの) を作っておく
//
//   sent    送っている途中 (fork した子にも)。readlink、openat、fchdir してから、相対で開く
//   lent    ほかのスレッドが flock で待っている途中
//   above   上のディレクトリを 2 段とも変える。写したファイルの名前 (/proc/self/maps) も
//   swap    2 つを入れかえる (RENAME_EXCHANGE)
//   gone    消して、同じ名前で作りなおす
//   many    3000 回変えるあいだ、眠っているだけの人と、送っている途中のもの (控えを捨てるところ)
//   deep    とても長い名前のディレクトリを何度も変えても、かかわりのない人の名前はそのまま
//   race    入れかえつづけるあいだに開いたものの名前は、みなその inode を指す
//   storm   6 人が、変える、入れかえる、消す、作る、移る、開く、送りあう、fork するのを同時にして、止まるたびに、みなの cwd と fd の名前が、
//           その inode を指すか
//   bind    bind のもとの上のディレクトリを変える (root のときだけ)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#ifndef RENAME_EXCHANGE
#define RENAME_EXCHANGE 2
#endif

static int bad;
static char top[600];

static void say(int ok, const char *name, const char *why) {
    printf("%s %s: %s\n", ok ? "ok" : "FAIL", name, why);
    fflush(stdout);
    bad += !ok;
}

static void need(int r, const char *what) {
    if (r < 0) {
        fprintf(stderr, "%s: %s\n", what, strerror(errno));
        exit(2);
    }
}

static void put(const char *p, const char *s) {
    int f = open(p, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    need(f, p);
    need(write(f, s, strlen(s)), p);
    close(f);
}

// 名前 name のディレクトリと、その中の who
static void room(const char *name, const char *who) {
    char p[300];
    need(mkdir(name, 0755), name);
    snprintf(p, sizeof p, "%s/who", name);
    put(p, who);
}

static const char *get(int dir, const char *p) {
    static char b[64];
    int f = openat(dir, p, O_RDONLY), n = f < 0 ? -1 : (int)read(f, b, sizeof b - 1);
    if (f >= 0)
        close(f);
    b[n < 0 ? 0 : n] = 0;
    return n < 0 ? strerror(errno) : b;
}

static const char *link_of(int fd) {
    static char b[5000];
    char p[64];
    snprintf(p, sizeof p, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(p, b, sizeof b - 1);
    b[n < 0 ? 0 : n] = 0;
    return b;
}

// いま、fd のディレクトリは name (top から) で、中は who か。fchdir して相対でも。だめなら、どこがちがうか
static const char *at(int fd, const char *name, const char *who) {
    static char why[1200];
    char want[900], cwd[900];
    snprintf(want, sizeof want, "%s/%s", top, name);
    if (strcmp(link_of(fd), want))
        return snprintf(why, sizeof why, "the link says %.300s, not %.300s", link_of(fd), want), why;
    if (strcmp(get(fd, "who"), who))
        return snprintf(why, sizeof why, "openat finds %s", get(fd, "who")), why;
    int back = open(".", O_RDONLY | O_DIRECTORY);
    need(back, ".");
    need(fchdir(fd), "fchdir");
    const char *r = 0;
    // 2 度め (大きなロックなしの道) も
    for (int i = 0; i < 2 && !r; i++) {
        if (strcmp(get(AT_FDCWD, "who"), who))
            r = why, snprintf(why, sizeof why, "after fchdir, open finds %s", get(AT_FDCWD, "who"));
        else if (!getcwd(cwd, sizeof cwd) || strcmp(cwd, want))
            r = why, snprintf(why, sizeof why, "after fchdir, getcwd says %.300s", cwd);
    }
    need(fchdir(back), "fchdir");
    close(back);
    return r;
}

static void check(const char *name, const char *r) {
    say(!r, name, r ? r : "the same directory");
}

static void give(int s, int fd) {
    char b = 0, c[CMSG_SPACE(sizeof(int))] = {0};
    struct iovec v = {&b, 1};
    struct msghdr h = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = c, .msg_controllen = sizeof c};
    struct cmsghdr *m = CMSG_FIRSTHDR(&h);
    m->cmsg_level = SOL_SOCKET, m->cmsg_type = SCM_RIGHTS, m->cmsg_len = CMSG_LEN(sizeof fd);
    memcpy(CMSG_DATA(m), &fd, sizeof fd);
    need(sendmsg(s, &h, 0), "sendmsg");
}

static int take(int s) {
    int fd = -1;
    char b, c[CMSG_SPACE(sizeof(int))] = {0};
    struct iovec v = {&b, 1};
    struct msghdr h = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = c, .msg_controllen = sizeof c};
    need(recvmsg(s, &h, 0), "recvmsg");
    if (CMSG_FIRSTHDR(&h))
        memcpy(&fd, CMSG_DATA(CMSG_FIRSTHDR(&h)), sizeof fd);
    need(fd, "no descriptor came");
    return fd;
}

static int dir(const char *p) {
    int d = open(p, O_RDONLY | O_DIRECTORY);
    need(d, p);
    return d;
}

static void sent(void) {
    room("s", "the real one");
    int s[2], d = dir("s");
    need(socketpair(AF_UNIX, SOCK_DGRAM, 0, s), "socketpair");
    give(s[0], d), give(s[0], d);
    close(d);
    need(rename("s", "s2"), "rename");
    room("s", "an impostor");
    d = take(s[1]);
    check("sent", at(d, "s2", "the real one"));
    fflush(stdout);
    pid_t p = fork();
    if (!p) {
        const char *r = at(take(s[1]), "s2", "the real one");
        if (r)
            check("sent, in a child", r);
        _exit(r != 0);
    }
    int st;
    waitpid(p, &st, 0);
    say(st == 0, "sent, in a child", st ? "see above" : "the same directory");
    close(d), close(s[0]), close(s[1]);
}

static void *lock_it(void *a) {
    flock((int)(long)a, LOCK_EX);
    return 0;
}

static void lent(void) {
    room("l", "the real one");
    int d = dir("l"), e = dir("l");
    need(flock(e, LOCK_EX), "flock");
    pthread_t t;
    pthread_create(&t, 0, lock_it, (void *)(long)d);
    usleep(30000);
    need(rename("l", "l2"), "rename");
    room("l", "an impostor");
    check("lent", at(d, "l2", "the real one"));
    close(e);
    pthread_join(t, 0);
    check("lent, after it", at(d, "l2", "the real one"));
    close(d);
}

static void above(void) {
    need(mkdir("a", 0755), "a"), need(mkdir("a/b", 0755), "a/b");
    room("a/b/c", "the real one");
    int d = dir("a/b/c"), f = open("a/b/c/who", O_RDONLY);
    void *m = mmap(0, 4096, PROT_READ, MAP_PRIVATE, f, 0);
    if (m == MAP_FAILED)
        need(-1, "mmap");
    close(f);
    need(rename("a/b", "a/y"), "rename"), need(rename("a", "x"), "rename");
    need(mkdir("a", 0755), "a"), need(mkdir("a/b", 0755), "a/b");
    room("a/b/c", "an impostor");
    check("above", at(d, "x/y/c", "the real one"));
    char want[900], line[1200];
    int hit = 0, old = 0;
    snprintf(want, sizeof want, "%s/x/y/c/who", top);
    FILE *p = fopen("/proc/self/maps", "r");
    while (p && fgets(line, sizeof line, p))
        hit |= strstr(line, want) != 0, old |= strstr(line, "/a/b/c/who") != 0;
    if (p)
        fclose(p);
    say(hit && !old, "above, a mapped file", hit ? "the new name" : old ? "the old name" : "no name");
    munmap(m, 4096);
    close(d);
}

static int swap(const char *a, const char *b) {
    return syscall(SYS_renameat2, AT_FDCWD, a, AT_FDCWD, b, RENAME_EXCHANGE);
}

static void swaps(void) {
    need(mkdir("p", 0755), "p"), need(mkdir("q", 0755), "q");
    room("p/in", "p's"), room("q/in", "q's");
    int d = dir("p/in"), e = dir("q/in");
    need(swap("p", "q"), "exchange");
    const char *r = at(d, "q/in", "p's");
    check("swap", r ? r : at(e, "p/in", "q's"));
    need(swap("p", "q/in"), "exchange");
    r = at(e, "q/in/in", "q's");
    check("swap, up and down", r ? r : at(d, "p", "p's"));
    close(d), close(e);
}

static void gone(void) {
    room("g", "the real one");
    int d = dir("g"), in[2], out[2];
    need(pipe(in), "pipe"), need(pipe(out), "pipe");
    pid_t p = fork();
    if (!p) {
        char c, w[900] = "", l[900] = "";
        need(chdir("g"), "g");
        need(write(out[1], "", 1), "write");
        need(read(in[0], &c, 1), "read");
        ssize_t n = readlink("/proc/self/cwd", l, sizeof l - 1);
        int e = getcwd(w, sizeof w) ? 0 : errno;
        const char *g = get(AT_FDCWD, "who");
        int ok = e == ENOENT && n > 10 && !strcmp(l + n - 10, " (deleted)") && !strcmp(g, strerror(ENOENT));
        if (!ok)
            printf("  getcwd: %s, the link: %s, open: %s\n", e ? strerror(e) : w, l, g), fflush(stdout);
        _exit(!ok);
    }
    char c;
    need(read(out[0], &c, 1), "read");
    need(unlink("g/who"), "unlink"), need(rmdir("g"), "rmdir");
    room("g", "an impostor");
    need(write(in[1], "", 1), "write");
    int st;
    waitpid(p, &st, 0);
    say(st == 0, "gone", st ? "a removed directory came back" : "a removed directory stays removed");
    say(!strcmp(get(d, "who"), strerror(ENOENT)), "gone, by its descriptor", get(d, "who"));
    close(d);
    close(in[0]), close(in[1]), close(out[0]), close(out[1]);
}

// 眠っている人: cwd は name、fd も。起こされたら、名前が want で中が who か見る
struct sleeper {
    pid_t p;
    int in, out;
};

static struct sleeper sleeper(const char *name, const char *want, const char *who, const char *what) {
    int in[2], out[2];
    char c;
    need(pipe(in), "pipe"), need(pipe(out), "pipe");
    struct sleeper s = {fork(), in[1], out[0]};
    if (!s.p) {
        char w[900], full[900];
        close(in[1]);
        int d = dir(name);
        need(chdir(name), name);
        need(write(out[1], "", 1), "write");
        need(read(in[0], &c, 1), "read");
        snprintf(full, sizeof full, "%s/%s", top, want);
        const char *g = get(AT_FDCWD, "who");
        int ok = getcwd(w, sizeof w) && !strcmp(w, full) && !strcmp(g, who);
        if (!ok)
            printf("  %s: cwd %s, open finds %s\n", what, w, g), fflush(stdout);
        const char *r = at(d, want, who);
        if (r)
            printf("  %s: %s\n", what, r), fflush(stdout);
        _exit(!ok || r);
    }
    close(in[0]), close(out[1]);
    need(read(s.out, &c, 1), "read");
    return s;
}

static void wake(struct sleeper s, const char *what) {
    int st;
    need(write(s.in, "", 1), "write");
    waitpid(s.p, &st, 0);
    close(s.in), close(s.out);
    say(st == 0, what, st ? "see above" : "the same directory");
}

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void many(void) {
    enum { N = 3000 };
    room("m", "the real one"), room("still", "nobody moves me");
    struct sleeper a = sleeper("m", "m2", "the real one", "asleep"), b = sleeper("still", "still", "nobody moves me", "elsewhere");
    int s[2], d = dir("m");
    need(socketpair(AF_UNIX, SOCK_DGRAM, 0, s), "socketpair");
    give(s[0], d);
    close(d);
    double t = now();
    for (int i = 0; i < N; i++)
        need(rename(i & 1 ? "m1" : "m", i & 1 ? "m" : "m1"), "rename");
    fprintf(stderr, "# many: %.1f us each\n", (now() - t) / N * 1e6);
    need(rename("m", "m2"), "rename");
    room("m", "an impostor"), room("m1", "an impostor");
    wake(a, "many, asleep"), wake(b, "many, elsewhere");
    check("many, sent", at(take(s[1]), "m2", "the real one"));
    close(s[0]), close(s[1]);
}

// 長い名前のものを、使っている途中の fd (直せない) があっても、何度も変える
static void deep(void) {
    enum { N = 400 };
    char name[251];
    memset(name, 'n', 250), name[250] = 0;
    room("calm", "far away"), room("busy", "far away too");
    struct sleeper a = sleeper("calm", "calm", "far away", "elsewhere");
    int d = dir("busy"), e = dir("busy"), back = dir("."), n = 0;
    need(flock(e, LOCK_EX), "flock");
    pthread_t t;
    pthread_create(&t, 0, lock_it, (void *)(long)d);
    usleep(30000);
    need(rename("busy", "busy2"), "rename");
    for (; n < 100 && !mkdir(name, 0755) && !chdir(name); n++)
        ;
    int err = 0;
    need(mkdir("one", 0755), "one");
    double t0 = now();
    for (int i = 0; i < N && !err; i++)
        err = rename(i & 1 ? "two" : "one", i & 1 ? "one" : "two") ? errno : 0;
    fprintf(stderr, "# deep: %d levels, %.1f us each\n", n, (now() - t0) / N * 1e6);
    say(!err, "deep", err ? strerror(err) : "renamed");
    need(fchdir(back), "fchdir");
    wake(a, "deep, elsewhere");
    close(e);
    pthread_join(t, 0);
    say(!strcmp(get(d, "who"), "far away too"), "deep, in use", get(d, "who"));
    close(d), close(back);
}

static volatile int stop;

static void *swapper(void *a) {
    long n = 0;
    while (!stop)
        need(swap("r1", "r2"), "exchange"), n++;
    *(long *)a = n;
    return 0;
}

static void race(void) {
    enum { FDS = 400 };
    room("r1", "one"), room("r2", "two");
    pthread_t t;
    long swaps = 0, opened = 0, wrong = 0;
    char last[900] = "";
    for (int round = 0; round < 12; round++) {
        int fd[FDS];
        stop = 0;
        pthread_create(&t, 0, swapper, &swaps);
        for (int i = 0; i < FDS; i++) {
            fd[i] = i % 3 == 0 ? open("r1", O_RDONLY | O_DIRECTORY) : i % 3 == 1 ? open("r1/who", O_RDONLY) : open("r1/new", O_CREAT | O_RDWR, 0644);
            need(fd[i], "open");
            if (i % 3 == 2 && (i & 8))
                unlink(i & 16 ? "r1/new" : "r2/new");
        }
        stop = 1;
        pthread_join(t, 0);
        for (int i = 0; i < FDS; i++) {
            struct stat a, b;
            fstat(fd[i], &a);
            const char *l = link_of(fd[i]);
            if (a.st_nlink && (stat(l, &b) || a.st_ino != b.st_ino))
                wrong++, snprintf(last, sizeof last, "%.400s", l);
            opened++;
            close(fd[i]);
        }
    }
    char b[1200];
    snprintf(b, sizeof b, "%ld of %ld names lead elsewhere%s%s", wrong, opened, wrong ? ", like " : "", last);
    say(!wrong, "race", b);
}

enum { MEN = 6, HOLD = 8, ROUNDS = 12 };

static unsigned dice(unsigned n) {
    static unsigned long long x;
    if (!x)
        x = getpid() * 0x9e3779b97f4a7c15ull | 1;
    x ^= x << 13, x ^= x >> 7, x ^= x << 17;
    return (x >> 20) % n;
}

// storm の中の、どれか (1〜3 段)
static const char *any(char *b) {
    int n = sprintf(b, "%s/st", top);
    for (int d = dice(3) + 1; d; d--)
        n += sprintf(b + n, "/%c", 'a' + dice(4));
    return b;
}

// p は、いまも st のものか (消したものなら、そう言っているか)
static int leads(const char *p, const struct stat *st) {
    size_t n = strlen(p);
    struct stat a;
    if (!st->st_nlink)
        return n > 10 && !strcmp(p + n - 10, " (deleted)");
    return !stat(p, &a) && a.st_ino == st->st_ino;
}

// 1 人ぶん。止まるたびに見て、ちがった数を返す
static int man(int *s, pthread_barrier_t *all) {
    char a[900], b[900];
    int fd[HOLD], bad = 0;
    memset(fd, -1, sizeof fd);
    for (int r = 0; r < ROUNDS; r++) {
        pthread_barrier_wait(all);
        for (double end = now() + 0.05; now() < end;) {
            int k = dice(HOLD);
            switch (dice(12)) {
            case 0: case 1: case 2: rename(any(a), any(b)); break;
            case 3: swap(any(a), any(b)); break;
            case 4: case 5: mkdir(any(a), 0755); break;
            case 6: rmdir(any(a)); break;
            case 7: (void)!chdir(any(a)); break;
            case 8:
                close(fd[k]);
                fd[k] = open(any(a), O_RDONLY | O_DIRECTORY);
                break;
            case 9:
                if (fd[k] >= 0)
                    (void)!fchdir(fd[k]);
                break;
            case 10:
                if (fd[k] >= 0 && dice(2)) {
                    // 自分のものか、ほかの人の送ったものが、かならず 1 つある
                    give(s[0], fd[k]), close(fd[k]);
                    fd[k] = take(s[1]);
                }
                break;
            case 11:
                if (!dice(8)) {
                    pid_t p = fork();
                    if (!p)
                        _exit(0);
                    waitpid(p, 0, 0);
                }
            }
        }
        pthread_barrier_wait(all);
        struct stat st;
        for (int i = 0; i <= HOLD; i++) {
            if (i < HOLD && fd[i] < 0)
                continue;
            need(i < HOLD ? fstat(fd[i], &st) : stat(".", &st), "stat");
            ssize_t n = i < HOLD ? -1 : readlink("/proc/self/cwd", a, sizeof a - 1);
            snprintf(b, sizeof b, "%s", i < HOLD ? link_of(fd[i]) : (a[n < 0 ? 0 : n] = 0, a));
            if (!leads(b, &st))
                printf("  storm: %s says %s, which is not it\n", i < HOLD ? "a descriptor" : "the cwd", b), fflush(stdout), bad++;
            if (i == HOLD && st.st_nlink && (!getcwd(a, sizeof a) || strcmp(a, b)))
                printf("  storm: getcwd says %s, the link %s\n", a, b), fflush(stdout), bad++;
        }
    }
    return bad;
}

static void storm(void) {
    int s[2], bad = 0;
    pthread_barrier_t *all = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pthread_barrierattr_t at;
    pthread_barrierattr_init(&at);
    pthread_barrierattr_setpshared(&at, PTHREAD_PROCESS_SHARED);
    pthread_barrier_init(all, &at, MEN);
    need(socketpair(AF_UNIX, SOCK_DGRAM, 0, s), "socketpair");
    need(mkdir("st", 0755), "st");
    for (int i = 0; i < MEN; i++)
        if (!fork())
            _exit(man(s, all) != 0);
    for (int i = 0, st; i < MEN; i++)
        wait(&st), bad += st != 0;
    say(!bad, "storm", bad ? "see above" : "every name leads to its own");
    close(s[0]), close(s[1]);
}

static void binds(void) {
    if (geteuid()) {
        printf("# bind: not root\n");
        return;
    }
    pid_t p = fork();
    if (!p) {
        need(mkdir("o", 0755), "o"), need(mkdir("o/in", 0755), "o/in"), need(mkdir("t", 0755), "t"), need(mkdir("t/on", 0755), "t/on");
        room("o/in/sub", "the real one");
        need(unshare(CLONE_NEWNS), "unshare");
        need(mount(0, "/", 0, MS_REC | MS_PRIVATE, 0), "private");
        need(mount("o/in", "t/on", 0, MS_BIND, 0), "bind");
        int d = dir("t/on/sub"), e = dir("o/in/sub");
        need(rename("o", "o2"), "rename"), need(rename("t", "t2"), "rename");
        need(mkdir("o", 0755), "o"), need(mkdir("o/in", 0755), "o/in"), need(mkdir("t", 0755), "t"), need(mkdir("t/on", 0755), "t/on");
        room("o/in/sub", "an impostor"), room("t/on/sub", "an impostor");
        const char *r = at(d, "t2/on/sub", "the real one");
        if (!r)
            r = at(e, "o2/in/sub", "the real one");
        if (!r && rename("o2/in/sub", "o2/in/last"))
            r = strerror(errno);
        if (!r)
            r = at(d, "t2/on/last", "the real one");
        char line[2000];
        int hit = 0;
        FILE *m = fopen("/proc/self/mountinfo", "r");
        while (m && fgets(line, sizeof line, m))
            hit |= strstr(line, "o2/in ") && strstr(line, "t2/on ");
        if (!r && !hit)
            r = "mountinfo has the old names";
        if (r)
            check("bind", r);
        _exit(r != 0);
    }
    int st;
    waitpid(p, &st, 0);
    say(st == 0, "bind", st ? "see above" : "the same directory");
}

int main(int argc, char **argv) {
    char base[] = "sentdir.XXXXXX";
    if (argc > 1)
        need(chdir(argv[1]), argv[1]);
    if (!mkdtemp(base))
        need(-1, "mkdtemp");
    need(chdir(base), base);
    if (!getcwd(top, sizeof top))
        need(-1, "getcwd");
    sent(), lent(), above(), swaps(), gone(), many(), deep(), race(), storm(), binds();
    printf("sentdir: %d failed\n", bad);
    return bad != 0;
}
