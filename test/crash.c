// /proc/ai/crash (kernel/src/crash.rs): フォールトや abort で終わったプロセスの、終わるまぎわの記録
//   子にいろいろな落ちかたをさせて、記録の中身と、残さないもの (TERM、KILL、自分で受けたもの)、poll の知らせを見る
#include <dirent.h>
#include <errno.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define DIR_ "/proc/ai/crash"
static int bad;
static char rec[300000];
static volatile int sink;

static void check(int ok, const char *what) {
    if (!ok) bad++, printf("crash: %s: errno %d, %.700s\n", what, errno, rec);
}

// 見えるものの、いちばん大きい番号
static int newest(void) {
    int n = 0;
    DIR *d = opendir(DIR_);
    for (struct dirent *e; d && (e = readdir(d));)
        if (atoi(e->d_name) > n) n = atoi(e->d_name);
    if (d) closedir(d);
    return n;
}

static int load(int n) {
    char p[64];
    snprintf(p, sizeof p, DIR_ "/%d", n);
    int fd = open(p, O_RDONLY), len = 0, r;
    rec[0] = 0;
    if (fd < 0) return 0;
    while (len < (int)sizeof rec - 1 && (r = read(fd, rec + len, sizeof rec - 1 - len)) > 0) len += r;
    close(fd);
    rec[len] = 0;
    return len;
}

static int has(const char *s) { return strstr(rec, s) != 0; }

__attribute__((noinline)) static int deep(int n) {
    volatile char room[2000];
    room[n % 2000] = n;
    return deep(n + 1) + room[0];
}

static void quiet(int s) { _exit(s ? 7 : 0); }

static void *null(void *a) {
    char room[1000]; // (musl のスレッドのスタックは、sp のすぐ上で終わる)
    __asm__ volatile("" : : "r"(room) : "memory");
    *(volatile int *)0x10 = 1;
    return a;
}

static void die(const char *how) {
    if (!strcmp(how, "null")) null(0);
    void (*volatile nowhere)(void) = 0; // (じかに 0 を呼ぶと、clang は起きないこととして消す)
    if (!strcmp(how, "call0")) nowhere();
    if (!strcmp(how, "abort")) abort();
    if (!strcmp(how, "private")) prctl(PR_SET_DUMPABLE, 0), null(0);
    if (!strcmp(how, "gone")) {
        volatile char *p = mmap(0, 4096, 3, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        *p = 1;
        munmap((void *)p, 4096);
        sink = *p;
    }
    if (!strcmp(how, "thread")) {
        pthread_t t;
        pthread_create(&t, 0, null, 0);
        pthread_join(t, 0);
    }
    // 決まりで止められた (シグナルとしては届かない)
    if (!strcmp(how, "seccomp")) {
        struct sock_filter f[] = {
            BPF_STMT(BPF_LD | BPF_W | BPF_ABS, 0),
            BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_getppid, 0, 1),
            BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
            BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
        };
        struct sock_fprog p = {4, f};
        prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
        prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &p);
        syscall(SYS_getppid);
    }
    // 受ける関数はあるのに、それを動かすスタックがない
    if (!strcmp(how, "deep")) signal(SIGSEGV, quiet), sink = deep(1);
    if (!strcmp(how, "caught")) signal(SIGSEGV, quiet), null(0);
    pause();
}

// how で落とし (sig があれば親から送り)、その記録を読む。番号がふえていなければ 0
static int once(const char *how, int sig, int *pid, int *st) {
    int was = newest();
    fflush(stdout);
    *pid = fork();
    if (!*pid) die(how), _exit(0);
    if (sig) usleep(50000), kill(*pid, sig);
    waitpid(*pid, st, 0);
    int n = newest();
    rec[0] = 0;
    return n > was ? load(n) : 0;
}

// 残るはずのもの: カーネルが残すのは 5 秒に 10 まで (signal.rs の report_allowed) なので、こえたのなら待ってもう 1 度
static int crash(const char *how, int sig, int *pid, int *st) {
    int n = once(how, sig, pid, st);
    return n ? n : (sleep(5), once(how, sig, pid, st));
}

int main(void) {
    int pid, st, n;
    char want[64];
    if (access(DIR_, F_OK)) return printf("crash: no " DIR_ "\n"), 1;
    static const struct { const char *how; int sig; const char *want[4]; } t[] = {
        {"null", SIGSEGV, {"\"addr\":\"0x10\"", "\"access\":\"write\"", "\"addr_is\":\"unmapped", "\"stack\":\""}},
        {"call0", SIGSEGV, {"\"addr\":\"0x0\"", "\"access\":\"exec\"", "\"pc\":0,", "\"stack\":\""}},
        {"gone", SIGSEGV, {"\"access\":\"read\"", "\"addr_is\":\"unmapped", "unmap", "\"stack\":\""}},
        {"abort", SIGABRT, {"\"signal\":6", "\"stack\":\"", "\"x\":[", "\"maps\":["}},
        {"thread", SIGSEGV, {"\"addr\":\"0x10\"", "\"access\":\"write\"", "\"threads\":2", "\"stack\":\""}},
        {"seccomp", SIGSYS, {"\"signal\":31", "\"code\":1", "\"last_syscall\":", "\"stack\":\""}},
        {"deep", SIGSEGV, {"\"signal\":11", "\"access\":\"write\"", "\"maps\":[", "\"stack\":\""}},
    };
    for (unsigned i = 0; i < sizeof t / sizeof *t; i++) {
        n = crash(t[i].how, 0, &pid, &st);
        check(WIFSIGNALED(st) && WTERMSIG(st) == t[i].sig, t[i].how);
        snprintf(want, sizeof want, "\"pid\":%d,", pid);
        check(n && has(want), t[i].how);
        for (int k = 0; k < 4; k++) check(has(t[i].want[k]), t[i].want[k]);
        // スタックの中身がある (あふれたものは sp がもう写っていないので、すぐ上から)
        char *s = strstr(rec, "\"stack\":\"");
        check(s && strlen(s) > 1000, "stack bytes");
        snprintf(want, sizeof want, "\"tid\":%d,", pid);
        check(!strcmp(t[i].how, "thread") ? !has(want) : has(want), "tid");
    }
    // ほかから送られた SEGV は、だれからか
    n = crash("wait", SIGSEGV, &pid, &st);
    snprintf(want, sizeof want, "\"by\":%d,", getpid());
    check(n && has(want), "sent by the parent");
    // dumpable でないもの: スタックもレジスタの文字列もない (root か wheel でなければ、記録も見えない)
    n = crash("private", 0, &pid, &st);
    check(WIFSIGNALED(st), "private");
    check(!n || (has("\"private\":true") && !has("\"stack\"") && !has("\"x\":") && !has("\"texts\"")), "private keeps no memory");
    // 残さないもの: ふつうに止めたもの、自分で受けたもの
    check(!once("wait", SIGTERM, &pid, &st) && WTERMSIG(st) == SIGTERM, "SIGTERM is not a crash");
    check(!once("wait", SIGKILL, &pid, &st) && WTERMSIG(st) == SIGKILL, "SIGKILL is not a crash");
    check(!once("caught", 0, &pid, &st) && WIFEXITED(st) && WEXITSTATUS(st) == 7, "a caught fault is not a crash");
    // last: ふえると poll の POLLPRI。位置 0 から読むと消える (root と wheel だけ)
    int fd = open(DIR_ "/last", O_RDONLY);
    char b[32] = "";
    if (fd < 0 || pread(fd, b, sizeof b - 1, 0) < 0) {
        check(errno == EACCES, "last");
    } else {
        struct pollfd p = {fd, POLLPRI, 0};
        check(pread(fd, b, sizeof b - 1, 0) > 0 && atoi(b) >= newest(), "last is the newest");
        n = atoi(b);
        check(poll(&p, 1, 0) == 0, "nothing new");
        crash("null", 0, &pid, &st);
        check(poll(&p, 1, 2000) == 1 && p.revents & POLLPRI, "poll wakes");
        check(pread(fd, b, sizeof b - 1, 0) > 0 && atoi(b) == n + 1, "last grew by one");
        check(poll(&p, 1, 0) == 0, "quiet again");
        close(fd);
    }
    printf("crash: %d failed\n", bad);
    return bad;
}
