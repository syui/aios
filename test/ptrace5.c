// ptrace でスレッドを追う (strace -f、gdb: Linux と同じ)。PTRACE_O_TRACECLONE の新しいスレッドは PTRACE_EVENT_STOP で
// 止まって見え (子のスレッドでも)、終わりの値は tracer の waitpid がスレッドの番号で受けとる。代表の終わりは、追っている
// スレッドをみな受けとってから。ほかの人の子を追っているときは、終わりを先に tracer が受けとり、それから本当の親に SIGCHLD。
// tracer が受けとらずに終わっても、親は受けとれる
// gcc -O2 -static -pthread -o ptrace5 test/ptrace5.c
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int fails;
static volatile int *sh;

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

static void *worker(void *a) {
    int i = (long)a;
    sh[i] = tid();
    ms(20 + 200 * i);
    syscall(SYS_exit, 10 + i);
    return a;
}

static void two(int leader_first) {
    pthread_t t[2];
    for (long i = 0; i < 2; i++)
        pthread_create(&t[i], 0, worker, (void *)i);
    if (leader_first)
        syscall(SYS_exit, 5);
    pthread_join(t[0], 0);
    pthread_join(t[1], 0);
    // (プロセスがみな終わってからスレッドの終わりを読むと、その値になる)
    ms(200);
    syscall(SYS_exit_group, 5);
}

static volatile int chld, chld_pid, chld_code;

static void onchld(int s, siginfo_t *i, void *u) {
    (void)s;
    (void)u;
    chld++;
    chld_pid = i->si_pid;
    chld_code = i->si_code;
}

// 子とそのスレッドをみな追って、終わりを受けとった順を見る
static void follow(int leader_first) {
    sh[0] = sh[1] = 0;
    fflush(stdout);
    pid_t c = fork();
    if (c == 0) {
        prctl(PR_SET_PDEATHSIG, SIGKILL);
        raise(SIGSTOP);
        two(leader_first);
    }
    int st;
    waitpid(c, &st, WUNTRACED);
    check(ptrace(PTRACE_SEIZE, c, 0, (long)(PTRACE_O_TRACECLONE | PTRACE_O_EXITKILL)) == 0, "seize");
    kill(c, SIGCONT);
    int clones = 0, stops = 0, ended[2] = {0, 0}, order = 0, lst = -1, lorder = 0, bad = 0;
    for (;;) {
        // __WALL がなくても、追っているスレッドは見える
        pid_t p = waitpid(-1, &st, clones & 1 ? 0 : __WALL);
        if (p < 0)
            break;
        if (WIFEXITED(st) || WIFSIGNALED(st)) {
            order++;
            if (p == c) {
                lst = st;
                lorder = order;
                break;
            }
            for (int i = 0; i < 2; i++)
                if (p == sh[i])
                    ended[i] = WIFEXITED(st) ? WEXITSTATUS(st) : -1;
            continue;
        }
        int ev = st >> 16, sig = WSTOPSIG(st);
        if (ev == PTRACE_EVENT_CLONE)
            clones++;
        else if (ev == 128 && p != c && sig == SIGTRAP)
            stops++;
        else if (ev != 128)
            bad += !(sig == SIGCONT || sig == SIGSTOP);
        ptrace(PTRACE_CONT, p, 0, (long)(ev || sig == SIGSTOP ? 0 : sig));
    }
    check(clones == 2 && stops == 2 && !bad, "both threads stop when created");
    check(ended[0] == 10 && ended[1] == 11, "the exit status of each thread");
    check(lorder == 3 && WIFEXITED(lst) && WEXITSTATUS(lst) == (leader_first ? 11 : 5), "the leader's status last");
    check(waitpid(-1, &st, __WALL) < 0 && errno == ECHILD, "nothing left");
}

// スレッドごとの SYSCALL と、siginfo の si_pid
static void perthread(void) {
    struct sigaction sa, old;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = onchld;
    sa.sa_flags = SA_SIGINFO | SA_RESTART;
    sigaction(SIGCHLD, &sa, &old);
    sh[0] = sh[1] = 0;
    fflush(stdout);
    pid_t c = fork();
    if (c == 0) {
        pthread_t t;
        pthread_create(&t, 0, worker, (void *)0);
        pause();
    }
    while (!sh[0])
        ms(1);
    int st, t = sh[0];
    // 働き手のスレッドだけを追う
    check(ptrace(PTRACE_SEIZE, t, 0, 0) == 0, "seize one thread");
    chld = 0;
    check(ptrace(PTRACE_INTERRUPT, t, 0, 0) == 0 && waitpid(t, &st, __WALL) == t && st >> 16 == 128, "interrupt it");
    check(chld_pid == t && chld_code == CLD_STOPPED, "SIGCHLD has the thread's number");
    ptrace(PTRACE_CONT, t, 0, 0);
    check(waitpid(t, &st, 0) == t && WIFEXITED(st) && WEXITSTATUS(st) == 10, "its exit");
    check(chld_pid == t && chld_code == CLD_EXITED, "SIGCHLD of the exit");
    check(waitpid(t, &st, __WALL) < 0 && errno == ECHILD, "gone");
    kill(c, SIGKILL);
    check(waitpid(c, &st, 0) == c && WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL, "the process");
    sigaction(SIGCHLD, &old, 0);
}

// 本当の親でない tracer: how 0 は終わりを受けとる、1 は受けとらずに終わる
static void reparented(int how) {
    struct sigaction sa, old;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = onchld;
    sa.sa_flags = SA_SIGINFO | SA_RESTART;
    sigaction(SIGCHLD, &sa, &old);
    sh[2] = sh[3] = 0;
    fflush(stdout);
    pid_t c = fork();
    if (c == 0) {
        prctl(PR_SET_PTRACER, PR_SET_PTRACER_ANY);
        sh[3] = 1;
        while (!sh[2])
            ms(1);
        _exit(6);
    }
    while (!sh[3])
        ms(1);
    pid_t t = fork();
    if (t == 0) {
        int st;
        if (ptrace(PTRACE_SEIZE, c, 0, 0))
            _exit(90);
        sh[2] = 1;
        siginfo_t i;
        // 終わるまで待つ (受けとらない)
        if (waitid(P_PID, c, &i, WEXITED | WNOWAIT) || i.si_pid != c || i.si_status != 6)
            _exit(91);
        sh[3] = 2;
        ms(100);
        if (how == 0) {
            if (waitpid(c, &st, 0) != c || !WIFEXITED(st) || WEXITSTATUS(st) != 6)
                _exit(92);
            sh[3] = 3;
            ms(100);
        }
        _exit(7);
    }
    while (sh[3] < 2)
        ms(1);
    int st;
    check(chld == 0 && waitpid(c, &st, WNOHANG) == 0, "the parent waits for the tracer");
    chld_pid = 0;
    if (how == 0) {
        for (int i = 0; i < 1000 && !chld; i++)
            ms(1);
        check(chld == 1 && chld_pid == c && chld_code == CLD_EXITED, "SIGCHLD to the parent after the tracer took it");
    }
    check(waitpid(c, &st, 0) == c && WIFEXITED(st) && WEXITSTATUS(st) == 6, how ? "the parent gets it when the tracer dies" : "the parent gets it");
    check(waitpid(t, &st, 0) == t && WIFEXITED(st) && WEXITSTATUS(st) == 7, "the tracer");
    chld = 0;
    sigaction(SIGCHLD, &old, 0);
}

int main(void) {
    sh = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    alarm(60);
    follow(0);
    follow(1);
    perthread();
    chld = 0;
    reparented(0);
    reparented(1);
    printf("%d failed\n", fails);
    return fails != 0;
}
