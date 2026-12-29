// 見張り (inotify、fanotify、F_NOTIFY) や開いたファイルがたくさんあっても、ほかのファイルを作る・消す・書く・開くのは遅くならないか。
// できごとのたびに機械じゅうの見張りを、消すたびに機械じゅうの fd を、リースを置くたびに同じファイルの口どうしを見て回ると、1 人が
// たくさん置くだけで、みなが何十倍も遅くなる (aios のルートでないふつうの人でもできた)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/fanotify.h>
#include <sys/inotify.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define FILES 20000
static int bad;
static char dir[200];

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}
static char *at(const char *sub, int i) {
    static char p[300];
    snprintf(p, sizeof p, "%s/%s%d", dir, sub, i);
    return p;
}

// 1 回の時間 (us。いちばん速かった組で: ほかの仕事にじゃまされた組は見ない)
struct cost { double make, write, open; };
static struct cost cost(void) {
    struct cost c = {1e9, 1e9, 1e9};
    char x[300], y[300];
    strcpy(x, at("x", 0)), strcpy(y, at("y", 0));
    int f = open(y, O_CREAT | O_RDWR, 0600);
    for (int k = 0; k < 8; k++) {
        double t = now(), u;
        for (int i = 0; i < 40; i++)
            close(open(x, O_CREAT | O_RDWR, 0600)), unlink(x);
        u = now(), c.make = u - t < c.make * 40 ? (u - t) / 40 : c.make, t = u;
        for (int i = 0; i < 40; i++)
            if (pwrite(f, "x", 1, 0) != 1)
                perror("pwrite"), bad++;
        u = now(), c.write = u - t < c.write * 40 ? (u - t) / 40 : c.write, t = u;
        for (int i = 0; i < 40; i++)
            close(open(y, O_RDONLY));
        u = now(), c.open = u - t < c.open * 40 ? (u - t) / 40 : c.open;
    }
    close(f);
    return c;
}
static void check(const char *what, int n, struct cost few, struct cost many) {
    int ok = many.make < few.make * 6 && many.write < few.write * 6 + 1 && many.open < few.open * 6;
    printf("%s %d %s: create and unlink %.1f -> %.1f us, a write %.1f -> %.1f us, open and close %.1f -> %.1f us\n", ok ? "ok" : "FAIL", n, what, few.make, many.make, few.write, many.write, few.open, many.open);
    bad += !ok, fflush(stdout);
}

static int fd[70000];
// 1 つのファイルを n 回開いて、リースを置く時間と、消す時間 (us)
static void same(int in, int n, double *lease, double *gone) {
    *lease = *gone = 1e9;
    for (int k = 0; k < 3; k++) {
        close(open(at("s", 0), O_CREAT | O_WRONLY, 0600));
        for (int i = 0; i < n; i++)
            if ((fd[i] = open(at("s", 0), O_RDONLY)) < 0)
                perror("open"), bad++;
        inotify_add_watch(in, at("s", 0), IN_DELETE_SELF);
        double t = now(), u;
        if (fcntl(fd[0], F_SETLEASE, (long)F_RDLCK))
            perror("F_SETLEASE"), bad++;
        u = now() - t, *lease = u < *lease ? u : *lease;
        fcntl(fd[0], F_SETLEASE, (long)F_UNLCK);
        t = now(), unlink(at("s", 0)), u = now() - t, *gone = u < *gone ? u : *gone;
        for (int i = 0; i < n; i++)
            close(fd[i]);
    }
}

int main(int argc, char **argv) {
    struct rlimit r;
    // 開ける数は、上限 (RLIMIT_NOFILE) と、1 人が持てる fd の数 (fs.nr_open。aios は 65536) の小さいほうまで
    unsigned long open_max = 70000;
    FILE *nr = fopen("/proc/sys/fs/nr_open", "r");
    if (nr) {
        unsigned long v;
        if (fscanf(nr, "%lu", &v) == 1 && v < open_max)
            open_max = v;
        fclose(nr);
    }
    getrlimit(RLIMIT_NOFILE, &r), r.rlim_cur = r.rlim_max < open_max ? r.rlim_max : open_max, setrlimit(RLIMIT_NOFILE, &r);
    int most = r.rlim_cur < FILES + 100 ? (int)r.rlim_cur - 100 : FILES;
    struct cost few, many;
    signal(SIGIO, SIG_IGN);
    snprintf(dir, sizeof dir, "%s/manywatch.%d", argc > 1 ? argv[1] : "/tmp", getpid());
    if (mkdir(dir, 0755))
        return perror("mkdir"), 1;
    for (int i = 0; i < FILES; i++)
        if (mkdir(at("d", i), 0755))
            return perror("mkdir"), 1;

    // inotify
    int in = inotify_init1(IN_NONBLOCK), n = 1;
    inotify_add_watch(in, at("d", 0), IN_ALL_EVENTS);
    few = cost();
    for (; n < FILES && inotify_add_watch(in, at("d", n), IN_ALL_EVENTS) >= 0; n++)
        ;
    many = cost();
    check("inotify watches", n, few, many);
    close(in);

    // fanotify (ルートでなくても、FID のものなら)
    int fa = fanotify_init(FAN_CLASS_NOTIF | FAN_REPORT_FID | FAN_NONBLOCK, O_RDONLY);
    if (fa >= 0) {
        const unsigned long ev = FAN_MODIFY | FAN_OPEN | FAN_CLOSE | FAN_CREATE | FAN_DELETE | FAN_ATTRIB | FAN_EVENT_ON_CHILD;
        if (fanotify_mark(fa, FAN_MARK_ADD, ev, AT_FDCWD, at("d", 0)))
            perror("fanotify_mark"), bad++;
        few = cost();
        for (n = 1; n < FILES && !fanotify_mark(fa, FAN_MARK_ADD, ev, AT_FDCWD, at("d", n)); n++)
            ;
        many = cost();
        check("fanotify marks", n, few, many);
        close(fa);
    } else
        printf("no fanotify here (%s)\n", strerror(errno));

    // F_NOTIFY
    const int dn = DN_CREATE | DN_DELETE | DN_MODIFY | DN_ATTRIB | DN_ACCESS | DN_MULTISHOT;
    for (n = 0; n < most; n++) {
        if ((fd[n] = open(at("d", n), O_RDONLY)) < 0 || fcntl(fd[n], F_NOTIFY, (long)dn))
            break;
        if (!n)
            few = cost();
    }
    many = cost();
    check("F_NOTIFY", n, few, many);
    double t = now();
    for (int i = 0; i < n; i++)
        close(fd[i]);
    printf("  (closed in %.1f ms)\n", (now() - t) / 1e3);

    // 見張りが 1 つあって、ほかのファイルがたくさん開いている (消したものが、開いているかを見る)
    in = inotify_init1(IN_NONBLOCK), inotify_add_watch(in, at("d", 0), IN_ALL_EVENTS);
    few = cost();
    for (n = 0; n < most; n++) {
        close(open(at("f", n), O_CREAT | O_WRONLY, 0600));
        if ((fd[n] = open(at("f", n), O_RDONLY)) < 0)
            break;
    }
    many = cost();
    check("open files, and one watch", n, few, many);
    for (int i = 0; i < n; i++)
        close(fd[i]), unlink(at("f", i));

    // 1 つのファイルをたくさん開いて、リースを置く、見張っているそれを消す (口の数の 2 乗にならないか: 8 倍で 64 倍)
    double lease[2], gone[2];
    n = (int)r.rlim_cur - 100;
    for (int k = 0; k < 2; k++)
        same(in, k ? n : n / 8, &lease[k], &gone[k]);
    int ok = lease[1] < lease[0] * 24 + 20 && gone[1] < gone[0] * 24 + 20;
    printf("%s %d and %d opens of one file: a lease %.1f and %.1f us, unlink %.1f and %.1f us\n", ok ? "ok" : "FAIL", n / 8, n, lease[0], lease[1], gone[0], gone[1]), bad += !ok;
    close(in);

    for (int i = 0; i < FILES; i++)
        rmdir(at("d", i));
    unlink(at("y", 0)), rmdir(dir);
    printf("manywatch: %d bad\n", bad);
    return bad != 0;
}
