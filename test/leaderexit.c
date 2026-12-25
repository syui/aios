// はじめのスレッド (代表) が先に終わったプロセスと、プロセスあてのシグナルを受けとるスレッド (Linux と同じ)。
// pthread_exit した main のあともほかのスレッドは働き、プロセスが終わるのは最後のスレッドが終わったとき: それまで
// /proc/PID/stat は Z、kill(PID, 0) は 0、waitpid(WNOHANG) は 0。終わりの値は exit_group のもの、なければ最後に終わったスレッドのもの。
// プロセスあてのシグナルは、受けとれるスレッドならどれが受けてもよい: みながふさいでいるときに来たものは、あとで
// ふさぐのをやめたスレッド、sigwait や signalfd で待ったスレッドが受けとる。代表でないスレッドの execve は、呼んだ
// スレッドのマスクとスレッドあてのシグナルと nice を受けつぐ (test/exec-thread.c は PID と終わりかただけ)
// gcc -O2 -static -pthread -o leaderexit test/leaderexit.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/ptrace.h>
#include <sys/resource.h>
#include <sys/signalfd.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int fails;
static char self[4096];

static void check(int ok, const char *what) {
    printf("%s: %s\n", ok ? "ok" : "FAIL", what);
    fails += !ok;
}

static void ms(int n) {
    struct timespec t = {n / 1000, (n % 1000) * 1000000L};
    while (nanosleep(&t, &t) < 0 && errno == EINTR)
        ;
}

static int tid(void) { return syscall(SYS_gettid); }

// 親と子で分ける数
static volatile int *sh;

// /proc/PID/stat の状態の文字
static int state(int pid) {
    char p[64], b[512] = "";
    snprintf(p, sizeof p, "/proc/%d/stat", pid);
    int fd = open(p, O_RDONLY);
    if (fd < 0)
        return 0;
    ssize_t n = read(fd, b, sizeof b - 1);
    close(fd);
    if (n <= 0)
        return 0;
    char *e = strrchr(b, ')');
    return e ? e[2] : 0;
}

static int nap(int pid, int want) {
    for (int i = 0; i < 300; i++) {
        if (state(pid) == want)
            return 1;
        ms(10);
    }
    return 0;
}

// f を子で。(wait の status)
static int run(void (*f)(void)) {
    fflush(stdout);
    pid_t c = fork();
    if (c == 0) {
        alarm(20);
        f();
        _exit(99);
    }
    int st = -1;
    waitpid(c, &st, 0);
    return st;
}

static pthread_t start(void *(*f)(void *), void *a) {
    pthread_t t;
    if (pthread_create(&t, 0, f, a))
        _exit(98);
    return t;
}

static void leave(int code) { syscall(SYS_exit, code); }

// ---- 代表が先に終わる ----

static void *late7(void *a) {
    ms(200);
    sh[0] = 1;
    syscall(SYS_exit_group, 7);
    return a;
}

static void go7(void) {
    start(late7, 0);
    leave(3);
}

static void *late0(void *a) {
    ms(200);
    sh[1] = 1;
    leave(5);
    return a;
}

static void go5(void) {
    start(late0, 0);
    leave(3);
}

static void *joiner(void *m) {
    void *r = 0;
    int e = pthread_join(*(pthread_t *)m, &r);
    exit(e == 0 && r == (void *)0x55 ? 21 : 22);
}

static void gojoin(void) {
    static pthread_t me;
    me = pthread_self();
    start(joiner, &me);
    pthread_exit((void *)0x55);
}

static void onusr1(int s) {
    (void)s;
    sh[2] = tid();
}

static void *waiter(void *a) {
    sh[3] = tid();
    for (;;)
        pause();
    return a;
}

static void gosig(void) {
    signal(SIGUSR1, onusr1);
    start(waiter, 0);
    while (!sh[3])
        ms(1);
    leave(4);
}

// 終わった代表のプロセスを、親から見る
static void outside(void) {
    sh[2] = sh[3] = 0;
    fflush(stdout);
    pid_t c = fork();
    if (c == 0) {
        gosig();
    }
    check(nap(c, 'Z'), "stat is Z while other threads run");
    int st = 0;
    check(waitpid(c, &st, WNOHANG) == 0, "waitpid WNOHANG is 0");
    check(kill(c, 0) == 0, "kill 0");
    check(kill(c, SIGUSR1) == 0, "kill SIGUSR1");
    for (int i = 0; i < 300 && !sh[2]; i++)
        ms(10);
    check(sh[2] && sh[2] == sh[3], "the other thread ran the handler");
    check(syscall(SYS_tgkill, c, c, SIGUSR1) == 0, "tgkill to the dead leader");
    // 止めて動かす
    check(kill(c, SIGSTOP) == 0 && waitpid(c, &st, WUNTRACED) == c && WIFSTOPPED(st) && WSTOPSIG(st) == SIGSTOP, "SIGSTOP");
    check(kill(c, SIGCONT) == 0 && waitpid(c, &st, WCONTINUED) == c && WIFCONTINUED(st), "SIGCONT");
    sh[2] = 0;
    kill(c, SIGUSR1);
    for (int i = 0; i < 300 && !sh[2]; i++)
        ms(10);
    check(sh[2] == sh[3], "handler after SIGCONT");
    check(kill(c, SIGTERM) == 0 && waitpid(c, &st, 0) == c && WIFSIGNALED(st) && WTERMSIG(st) == SIGTERM, "SIGTERM ends it");

    sh[3] = 0;
    c = fork();
    if (c == 0)
        gosig();
    nap(c, 'Z');
    check(kill(c, SIGKILL) == 0 && waitpid(c, &st, 0) == c && WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL, "SIGKILL ends it");
}

static void *forker(void *a) {
    ms(100);
    pid_t c = fork();
    if (c == 0)
        _exit(9);
    int st = 0;
    int r = waitpid(c, &st, 0);
    exit(r == c && WEXITSTATUS(st) == 9 && getppid() == sh[5] ? 23 : 24);
    return a;
}

static void gofork(void) {
    start(forker, 0);
    leave(0);
}

// ---- 代表でないスレッドの execve ----

static void *execer(void *how) {
    if (how)
        ms(100);
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGUSR2);
    sigaddset(&s, SIGRTMIN);
    pthread_sigmask(SIG_BLOCK, &s, 0);
    syscall(SYS_tgkill, getpid(), tid(), SIGUSR2);
    setpriority(PRIO_PROCESS, tid(), 5);
    char pid[32];
    snprintf(pid, sizeof pid, "%d", getpid());
    execl(self, self, "after", pid, (char *)0);
    _exit(97);
}

static void goexec(void) {
    start(execer, 0);
    for (;;)
        pause();
}

static void goexecz(void) {
    start(execer, (void *)1);
    leave(3);
}

static int after(const char *pid) {
    if (getpid() != atoi(pid) || tid() != atoi(pid))
        return 41;
    sigset_t s;
    pthread_sigmask(SIG_BLOCK, 0, &s);
    if (!sigismember(&s, SIGUSR2) || !sigismember(&s, SIGRTMIN) || sigismember(&s, SIGUSR1) || sigismember(&s, SIGTERM))
        return 42;
    sigset_t p;
    sigpending(&p);
    if (!sigismember(&p, SIGUSR2))
        return 43;
    errno = 0;
    if (getpriority(PRIO_PROCESS, 0) != 5)
        return 44;
    if (state(getpid()) != 'R')
        return 45;
    // シグナルも受けとれる
    signal(SIGUSR1, onusr1);
    kill(getpid(), SIGUSR1);
    ms(10);
    return 40;
}

// ptrace されている: 代表でないスレッドの execve は、代表の番号の PTRACE_EVENT_EXEC (値は前の番号) で見え、呼んだ
// スレッドの番号は知らせずに消える。traceme のあとで exec するまでの止まりをみな続けさせる
static void traced(int lead_exits) {
    fflush(stdout);
    pid_t c = fork();
    if (c == 0) {
        alarm(20);
        raise(SIGSTOP);
        if (lead_exits)
            goexecz();
        goexec();
    }
    int st;
    waitpid(c, &st, WUNTRACED);
    long opt = PTRACE_O_TRACEEXEC | PTRACE_O_TRACECLONE | PTRACE_O_TRACEEXIT;
    int ok = ptrace(PTRACE_SEIZE, c, 0, opt) == 0, exec = 0, thread = 0, lexit = 0, early = 0;
    kill(c, SIGCONT);
    for (;;) {
        pid_t p = waitpid(-1, &st, __WALL);
        if (p < 0)
            break;
        if (WIFEXITED(st) || WIFSIGNALED(st)) {
            if (p == c)
                break;
            continue;
        }
        unsigned long msg = 0;
        int ev = st >> 16, sig = WSTOPSIG(st);
        ptrace(PTRACE_GETEVENTMSG, p, 0, &msg);
        if (ev == PTRACE_EVENT_CLONE)
            thread = msg;
        if (ev == PTRACE_EVENT_EXIT && p == c && !exec)
            lexit++;
        if (ev == PTRACE_EVENT_EXIT && p != c)
            early++;
        if (ev == PTRACE_EVENT_EXEC)
            exec += p == c && (int)msg == thread;
        if (ev)
            sig = 0;
        ptrace(PTRACE_CONT, p, 0, (long)(sig == SIGSTOP || sig == SIGTRAP ? 0 : sig));
    }
    ok = ok && exec == 1 && thread && WIFEXITED(st) && WEXITSTATUS(st) == 40 && early == 0;
    if (!ok)
        printf("  exec %d thread %d lexit %d early %d st %x\n", exec, thread, lexit, early, st);
    // (代表がまだいれば、execve に消されるときの PTRACE_EVENT_EXIT は見えても見えなくてもよい)
    check(ok && (lexit == 1 || !lead_exits), lead_exits ? "traced execve after the leader ended" : "traced execve by a thread");
}

// ---- プロセスあてのシグナル ----

static sigset_t usr1;

static void *w_unblock(void *a) {
    while (!sh[4])
        ms(1);
    pthread_sigmask(SIG_UNBLOCK, &usr1, 0);
    sh[6] = sh[2] == tid();
    leave(0);
    return a;
}

static void *w_sigwait(void *a) {
    while (!sh[4])
        ms(1);
    struct timespec t = {2, 0};
    siginfo_t i;
    int r = sigtimedwait(&usr1, &i, &t);
    sh[6] = r == SIGUSR1 && i.si_pid == getpid();
    return a;
}

static void *w_signalfd(void *a) {
    int fd = signalfd(-1, &usr1, SFD_NONBLOCK);
    while (!sh[4])
        ms(1);
    struct pollfd p = {fd, POLLIN, 0};
    struct signalfd_siginfo i;
    int ready = poll(&p, 1, 2000) == 1 && p.revents == POLLIN;
    sh[6] = ready && read(fd, &i, sizeof i) == sizeof i && i.ssi_signo == SIGUSR1;
    return a;
}

static void *w_pending(void *a) {
    while (!sh[4])
        ms(1);
    sigset_t s;
    sigpending(&s);
    sh[6] = sigismember(&s, SIGUSR1);
    return a;
}

static void *w_suspend(void *a) {
    while (!sh[4])
        ms(1);
    sigset_t s;
    pthread_sigmask(SIG_BLOCK, 0, &s);
    sigdelset(&s, SIGUSR1);
    alarm(5);
    sh[6] = sigsuspend(&s) == -1 && errno == EINTR && sh[2] == tid();
    alarm(0);
    return a;
}

static void *w_idle(void *a) {
    while (!sh[4])
        ms(1);
    ms(5);
    return a;
}

static int shared(void *(*f)(void *)) {
    sh[2] = sh[4] = sh[6] = 0;
    sigemptyset(&usr1);
    sigaddset(&usr1, SIGUSR1);
    signal(SIGUSR1, onusr1);
    pthread_sigmask(SIG_BLOCK, &usr1, 0);
    pthread_t a = start(w_idle, 0), b = start(f, 0), c = start(w_idle, 0);
    ms(20);
    kill(getpid(), SIGUSR1);
    sh[4] = 1;
    pthread_join(b, 0);
    int ok = sh[6];
    pthread_join(a, 0);
    pthread_join(c, 0);
    // 1 度しか届かない
    sh[2] = 0;
    pthread_sigmask(SIG_UNBLOCK, &usr1, 0);
    return ok && sh[2] == 0;
}

// 同じシグナルを 2 度: ふつうのものは 1 つ、RT のものは 2 つ、送った順
static void *w_rt(void *a) {
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGRTMIN);
    struct timespec t = {1, 0};
    siginfo_t i;
    int v[3] = {0, 0, 0};
    for (int k = 0; k < 3; k++) {
        if (sigtimedwait(&s, &i, &t) == SIGRTMIN)
            v[k] = i.si_value.sival_int;
        t.tv_sec = 0;
    }
    sh[6] = v[0] == 11 && v[1] == 12 && v[2] == 0;
    return a;
}

// 待っているスレッドが 2 つ: 2 つ送れば、1 つずつ
static void *w_two(void *a) {
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGRTMIN);
    struct timespec t = {5, 0};
    sh[(long)a] = sigtimedwait(&s, 0, &t) == SIGRTMIN;
    return 0;
}

// 預かっているスレッドが終わっても、なくならない
static void *w_hold(void *a) {
    union sigval v = {.sival_int = 33};
    sigqueue(getpid(), SIGRTMIN, v);
    return a;
}

static void queued(void) {
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGRTMIN);
    pthread_sigmask(SIG_BLOCK, &s, 0);
    union sigval v = {.sival_int = 11};
    sigqueue(getpid(), SIGRTMIN, v);
    v.sival_int = 12;
    sigqueue(getpid(), SIGRTMIN, v);
    sh[6] = 0;
    pthread_join(start(w_rt, 0), 0);
    check(sh[6], "two queued signals, in order, by another thread");

    sh[8] = sh[9] = 0;
    pthread_t a = start(w_two, (void *)8), b = start(w_two, (void *)9);
    ms(100);
    v.sival_int = 1;
    sigqueue(getpid(), SIGRTMIN, v);
    sigqueue(getpid(), SIGRTMIN, v);
    struct timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    pthread_join(a, 0);
    pthread_join(b, 0);
    clock_gettime(CLOCK_MONOTONIC, &t1);
    check(sh[8] && sh[9] && t1.tv_sec - t0.tv_sec < 4, "two waiters get one each");

    pthread_join(start(w_hold, 0), 0);
    siginfo_t i;
    struct timespec z = {1, 0};
    check(sigtimedwait(&s, &i, &z) == SIGRTMIN && i.si_value.sival_int == 33, "kept after the sender thread ended");
}

// 受けとるはずのスレッドがふさいだら、ほかの受けとれるスレッドへ: ハンドラの中 (sa_mask) で来たもの
static void onusr2(int s) {
    (void)s;
    sh[10] = tid();
    kill(getpid(), SIGUSR1); // このスレッドはふさいでいる (sa_mask)。ほかのスレッドが受ける
    for (int i = 0; i < 200 && !sh[2]; i++)
        ms(10);
    sh[11] = sh[2];
}

static void *w_pause(void *a) {
    sh[7] = tid();
    while (!sh[12])
        ms(5);
    return a;
}

static void inhandler(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = onusr2;
    sigaddset(&sa.sa_mask, SIGUSR1);
    sigaction(SIGUSR2, &sa, 0);
    signal(SIGUSR1, onusr1);
    sh[2] = sh[7] = sh[10] = sh[11] = sh[12] = 0;
    pthread_t t = start(w_pause, 0);
    while (!sh[7])
        ms(1);
    syscall(SYS_tgkill, getpid(), getpid(), SIGUSR2);
    sh[12] = 1;
    pthread_join(t, 0);
    check(sh[10] == getpid() && sh[11] == sh[7], "another thread takes it while the handler blocks it");
}

int main(int argc, char **argv) {
    sh = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (argc == 3 && strcmp(argv[1], "after") == 0)
        return after(argv[2]);
    ssize_t n = readlink("/proc/self/exe", self, sizeof self - 1);
    self[n > 0 ? n : 0] = 0;
    sh[5] = getpid();
    int st = run(go7);
    check(sh[0] == 1, "the other thread goes on after the leader ends");
    check(WIFEXITED(st) && WEXITSTATUS(st) == 7, "exit_group of the other thread is the status");
    st = run(go5);
    check(sh[1] == 1 && WIFEXITED(st) && WEXITSTATUS(st) == 5, "the status of the last thread to end");
    st = run(gojoin);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 21, "pthread_join of the main thread");
    outside();
    st = run(gofork);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 23, "fork and wait after the leader ends");
    st = run(goexec);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 40, "execve by a thread keeps its mask, pending signals and nice");
    if (WEXITSTATUS(st) != 40)
        printf("  (status %x)\n", st);
    st = run(goexecz);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 40, "execve by a thread after the leader ended");
    if (WEXITSTATUS(st) != 40)
        printf("  (status %x)\n", st);

    traced(0);
    traced(1);
    check(shared(w_unblock), "a thread that unblocks gets it");
    check(shared(w_sigwait), "a thread in sigtimedwait gets it");
    check(shared(w_signalfd), "a thread reading a signalfd gets it");
    check(shared(w_suspend), "a thread in sigsuspend gets it");
    sh[2] = 0;
    pthread_sigmask(SIG_BLOCK, &usr1, 0);
    sh[4] = sh[6] = 0;
    kill(getpid(), SIGUSR1);
    sh[4] = 1;
    pthread_join(start(w_pending, 0), 0);
    check(sh[6], "sigpending in another thread shows it");
    pthread_sigmask(SIG_UNBLOCK, &usr1, 0);
    check(sh[2] == getpid(), "and the main thread gets it");
    queued();
    inhandler();
    printf("%d failed\n", fails);
    return fails != 0;
}
