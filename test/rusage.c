// getrusage と wait4 の rusage の欄 (aish の time): Linux とくらべる (test/ldiff.sh rusage)。
//   self      ページを 1000 枚さわると ru_minflt が 1000 ふえる (ru_majflt はふえない)。32 MiB さわると ru_maxrss
//             (KiB) が 32 MiB ぶんふえ、munmap しても減らない (いちばん大きかったとき)
//   thread    べつのスレッドがさわったページは RUSAGE_THREAD にはつかず、RUSAGE_SELF にはつく (終わったスレッドの分も)
//   sleep     5 回ねむると ru_nvcsw (自分でゆずった数) が 5 ふえる
//   children  子がさわったページと大きさは、回収してから RUSAGE_CHILDREN に (WNOWAIT で見ただけではつかない)。
//             wait4 の rusage は子 1 つの分。子が回収した孫の分も。SIGCHLD を無視して自動で片づいた子はつかない
//   exec      exec のまえに 48 MiB さわった子は、exec したあとの ru_maxrss も 48 MiB より大きい
//   fork      fork した子の数はみな 0 から
//   other     ru_ixrss ru_idrss ru_isrss ru_nswap ru_msgsnd ru_msgrcv ru_nsignals (Linux はいつも 0)
//   proc      /proc/self/stat の minflt と cminflt は getrusage と同じ
// 1 行ずつ答え。数はゆれるので、あてはまるかを出す
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

#define PG 4096L
#define MIB (1L << 20)

static struct rusage ru(int who) {
    struct rusage r;
    memset(&r, 0xff, sizeof r);
    if (getrusage(who, &r) < 0)
        printf("getrusage %d: %s\n", who, strerrorname_np(errno));
    return r;
}

// 新しいページを n 枚さわる (THP で大きなページにならないように)。さわったまま返す
static char *touch(long n) {
    char *p = mmap(NULL, n * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED)
        return NULL;
    madvise(p, n * PG, MADV_NOHUGEPAGE);
    for (long i = 0; i < n; i++)
        p[i * PG] = 1;
    return p;
}

static const char *near(long d, long want) {
    return d >= want && d < want + want / 10 + 64 ? "yes" : "no";
}

static void self(void) {
    struct rusage a = ru(RUSAGE_SELF);
    char *p = touch(1000);
    struct rusage b = ru(RUSAGE_SELF);
    printf("self: minflt +1000 after 1000 pages: %s, majflt +%ld\n", near(b.ru_minflt - a.ru_minflt, 1000), b.ru_majflt - a.ru_majflt);
    munmap(p, 1000 * PG);
    // いちばん大きかったときには、さっきの 1000 枚 (4 MiB) も入っている
    a = ru(RUSAGE_SELF);
    p = touch(32 * MIB / PG);
    b = ru(RUSAGE_SELF);
    long grow = b.ru_maxrss - a.ru_maxrss;
    munmap(p, 32 * MIB);
    struct rusage c = ru(RUSAGE_SELF);
    printf("self: maxrss +32 MiB: %s, after munmap: %s\n", grow >= 24 * 1024 ? "yes" : "no", c.ru_maxrss >= b.ru_maxrss ? "kept" : "dropped");
    // 同じ大きさをもう一度さわっても、いちばん大きかったときより大きくならない
    p = touch(16 * MIB / PG);
    struct rusage d = ru(RUSAGE_SELF);
    munmap(p, 16 * MIB);
    printf("self: maxrss after 16 MiB again: %s\n", d.ru_maxrss - c.ru_maxrss < 8 * 1024 ? "same" : "grew");
}

static struct rusage tthread;
static void *worker(void *arg) {
    (void)arg;
    struct rusage a = ru(RUSAGE_THREAD);
    char *p = touch(1000);
    tthread = ru(RUSAGE_THREAD);
    tthread.ru_minflt -= a.ru_minflt;
    munmap(p, 1000 * PG);
    return NULL;
}

static void thread(void) {
    struct rusage a = ru(RUSAGE_SELF), at = ru(RUSAGE_THREAD);
    pthread_t t;
    pthread_create(&t, NULL, worker, NULL);
    pthread_join(t, NULL);
    struct rusage b = ru(RUSAGE_SELF), bt = ru(RUSAGE_THREAD);
    printf("thread: in the thread +1000: %s, main RUSAGE_THREAD +1000: %s, RUSAGE_SELF after join +1000: %s\n",
           near(tthread.ru_minflt, 1000), bt.ru_minflt - at.ru_minflt >= 1000 ? "yes" : "no", near(b.ru_minflt - a.ru_minflt, 1000));
}

static void sleeps(void) {
    struct rusage a = ru(RUSAGE_SELF), at = ru(RUSAGE_THREAD);
    for (int i = 0; i < 5; i++)
        usleep(2000);
    struct rusage b = ru(RUSAGE_SELF), bt = ru(RUSAGE_THREAD);
    long d = b.ru_nvcsw - a.ru_nvcsw, dt = bt.ru_nvcsw - at.ru_nvcsw;
    printf("sleep 5 times: nvcsw +5: %s, thread +5: %s\n", d >= 5 && d < 10 ? "yes" : "no", dt >= 5 && dt < 10 ? "yes" : "no");
}

static void children(void) {
    struct rusage a = ru(RUSAGE_CHILDREN);
    pid_t c = fork();
    if (c == 0) {
        touch(2000);
        touch(24 * MIB / PG);
        _exit(0);
    }
    siginfo_t si;
    waitid(P_PID, c, &si, WEXITED | WNOWAIT);
    struct rusage b = ru(RUSAGE_CHILDREN);
    struct rusage w;
    int st;
    wait4(c, &st, 0, &w);
    struct rusage d = ru(RUSAGE_CHILDREN);
    long n = 2000 + 24 * MIB / PG;
    printf("children: after WNOWAIT +0: %s, after wait4 +%ld: %s, wait4 rusage minflt: %s, maxrss >= 24 MiB: %s %s\n",
           b.ru_minflt == a.ru_minflt ? "yes" : "no", n, near(d.ru_minflt - a.ru_minflt, n), near(w.ru_minflt, n),
           w.ru_maxrss >= 24 * 1024 ? "yes" : "no", d.ru_maxrss >= 24 * 1024 ? "yes" : "no");

    // 子が孫を回収すると、孫の分も子の分といっしょに親へ
    a = ru(RUSAGE_CHILDREN);
    c = fork();
    if (c == 0) {
        pid_t g = fork();
        if (g == 0) {
            touch(3000);
            _exit(0);
        }
        waitpid(g, NULL, 0);
        _exit(0);
    }
    wait4(c, &st, 0, &w);
    d = ru(RUSAGE_CHILDREN);
    printf("grandchild reaped by the child: wait4 minflt >= 3000: %s, RUSAGE_CHILDREN >= 3000: %s\n", w.ru_minflt >= 3000 ? "yes" : "no",
           d.ru_minflt - a.ru_minflt >= 3000 ? "yes" : "no");

    // 孫を回収しないで (孫が終わったあと) 子が終わると、孫の分はつかない
    a = ru(RUSAGE_CHILDREN);
    int pfd[2];
    if (pipe(pfd) < 0)
        return;
    c = fork();
    if (c == 0) {
        if (fork() == 0) {
            touch(3000);
            close(pfd[0]);
            (void)!write(pfd[1], "x", 1);
            _exit(0);
        }
        char x;
        close(pfd[1]);
        (void)!read(pfd[0], &x, 1);
        _exit(0);
    }
    close(pfd[1]);
    wait4(c, &st, 0, &w);
    close(pfd[0]);
    d = ru(RUSAGE_CHILDREN);
    printf("grandchild not reaped: wait4 minflt < 3000: %s, RUSAGE_CHILDREN < 3000: %s\n", w.ru_minflt < 3000 ? "yes" : "no",
           d.ru_minflt - a.ru_minflt < 3000 ? "yes" : "no");

    // SIGCHLD を無視すると子は自動で片づき、RUSAGE_CHILDREN にはつかない
    a = ru(RUSAGE_CHILDREN);
    signal(SIGCHLD, SIG_IGN);
    c = fork();
    if (c == 0) {
        touch(3000);
        _exit(0);
    }
    int r = waitpid(c, &st, 0), e = errno;
    signal(SIGCHLD, SIG_DFL);
    d = ru(RUSAGE_CHILDREN);
    printf("SIGCHLD ignored: waitpid -> %s, RUSAGE_CHILDREN +0: %s\n", r < 0 ? strerrorname_np(e) : "ok", d.ru_minflt == a.ru_minflt ? "yes" : "no");
}

static void exec_maxrss(const char *self) {
    pid_t c = fork();
    if (c == 0) {
        touch(48 * MIB / PG);
        execl(self, self, "--maxrss", (char *)NULL);
        _exit(127);
    }
    int st;
    waitpid(c, &st, 0);
}

static void forked(void) {
    touch(500);
    usleep(1000);
    pid_t c = fork();
    if (c == 0) {
        struct rusage r = ru(RUSAGE_SELF), t = ru(RUSAGE_THREAD), k = ru(RUSAGE_CHILDREN);
        printf("fork: child minflt small: %s, nvcsw 0: %s %s, children all 0: %s\n", r.ru_minflt < 400 ? "yes" : "no",
               r.ru_nvcsw == 0 ? "yes" : "no", t.ru_nvcsw == 0 ? "yes" : "no",
               k.ru_minflt == 0 && k.ru_maxrss == 0 && k.ru_nvcsw == 0 && k.ru_utime.tv_sec == 0 ? "yes" : "no");
        fflush(stdout);
        _exit(0);
    }
    waitpid(c, NULL, 0);
}

static void other(void) {
    for (int w = 0; w < 3; w++) {
        int who = (int[]){RUSAGE_SELF, RUSAGE_THREAD, RUSAGE_CHILDREN}[w];
        struct rusage r = ru(who);
        printf("other %s: ixrss %ld idrss %ld isrss %ld nswap %ld msgsnd %ld msgrcv %ld nsignals %ld\n",
               (const char *[]){"self", "thread", "children"}[w], r.ru_ixrss, r.ru_idrss, r.ru_isrss, r.ru_nswap, r.ru_msgsnd,
               r.ru_msgrcv, r.ru_nsignals);
    }
    struct rusage r;
    int e = getrusage(2, &r) < 0 ? errno : 0;
    printf("getrusage(2): %s\n", e ? strerrorname_np(e) : "ok");
}

// /proc/self/stat の 10 番目 (minflt) と 11 番目 (cminflt)
static void procstat(void) {
    char b[1024];
    FILE *f = fopen("/proc/self/stat", "r");
    if (!f || !fgets(b, sizeof b, f)) {
        printf("proc: no /proc/self/stat\n");
        return;
    }
    fclose(f);
    struct rusage s = ru(RUSAGE_SELF), k = ru(RUSAGE_CHILDREN);
    char *q = strrchr(b, ')');
    long v[12] = {0};
    // ) のあと: state(3) ppid pgrp session tty tpgid flags minflt(10) cminflt majflt cmajflt
    sscanf(q + 2, "%*c %*d %*d %*d %*d %*d %*u %lu %lu %lu %lu", &v[0], &v[1], &v[2], &v[3]);
    printf("proc stat: minflt ~ getrusage: %s, cminflt = children: %s, majflt %ld, cmajflt %ld\n",
           labs(s.ru_minflt - v[0]) < 64 ? "yes" : "no", v[1] == k.ru_minflt ? "yes" : "no", v[2], v[3]);
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "--maxrss")) {
        struct rusage r = ru(RUSAGE_SELF);
        printf("exec: maxrss after exec >= 48 MiB: %s\n", r.ru_maxrss >= 48 * 1024 ? "yes" : "no");
        return 0;
    }
    setvbuf(stdout, NULL, _IONBF, 0);
    self();
    thread();
    sleeps();
    children();
    exec_maxrss("/proc/self/exe");
    forked();
    other();
    procstat();
    return 0;
}
