// tracer が死んだとき、止まっている tracee はどうなるか (Linux の exit_ptrace): 動きだし、tracer が見ていないシグナルは届く。
// EXITKILL なら終わる。どれも、あとの SIGKILL で終わる
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/ptrace.h>
#include <sys/wait.h>
#include <sys/prctl.h>
#include <time.h>
#include <unistd.h>
static volatile int *sh;
static int bad;
static char st(int pid) { char f[40], b[300] = "?"; snprintf(f, 40, "/proc/%d/stat", pid); int d = open(f, 0); if (d < 0) return '-'; read(d, b, 299); close(d); char *s = strrchr(b, ')'); return s ? s[2] : '?'; }
static void h(int s) { sh[2]++; }
int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    sh = mmap(0, 4096, 3, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    prctl(PR_SET_CHILD_SUBREAPER, 1);
    const char *name[] = { "traceme, signal stop, tracer exits", "traceme, signal stop, seen, tracer exits", "attach, tracer exits", "attach, tracer killed", "syscall stop, tracer exits", "exitkill", "group stop then tracer exits", "stopped, tracer gone, SIGKILL" };
    for (int c = 0; c < 8; c++) {
        memset((void *)sh, 0, 4096);
        pid_t p = fork();
        if (p == 0) {
            pid_t k = fork();
            if (k == 0) {
                sh[0] = getpid();
                signal(SIGUSR1, h);
                if (c < 2 || c >= 4) ptrace(PTRACE_TRACEME, 0, 0, 0);
                sh[3] = 1;
                if (c == 6) raise(SIGSTOP); else raise(SIGUSR1);
                for (;;) { sh[1]++; usleep(1000); }
            }
            int s;
            if (c < 2 || c == 7) { usleep(100000); if (c == 1) { waitpid(k, &s, 0); } _exit(0); }
            if (c == 2 || c == 3) { usleep(50000); if (ptrace(PTRACE_ATTACH, k, 0, 0)) _exit(1); waitpid(k, &s, 0); sh[4] = 1; if (c == 3) pause(); _exit(0); }
            if (c == 4) { waitpid(k, &s, 0); ptrace(PTRACE_SETOPTIONS, k, 0, PTRACE_O_TRACESYSGOOD); ptrace(PTRACE_SYSCALL, k, 0, 0); waitpid(k, &s, 0); _exit(0); }
            if (c == 5) { waitpid(k, &s, 0); ptrace(PTRACE_SETOPTIONS, k, 0, PTRACE_O_EXITKILL); _exit(0); }
            if (c == 6) { waitpid(k, &s, 0); _exit(0); }
        }
        if (c == 3) { usleep(200000); kill(p, SIGKILL); }
        int s;
        waitpid(p, &s, 0);
        usleep(150000);
        int a = sh[1];
        usleep(100000);
        int k = sh[0];
        // 動いているか、ハンドラを呼んだ数 (c == 5 はもう終わっている)
        static const int runs[] = { 1, 1, 1, 1, 1, 0, 1, 1 }, handled[] = { 1, 0, 1, 1, 0, 0, 0, 1 };
        int now = sh[1] > a, n = sh[2];
        char was = st(k);
        kill(k, SIGKILL);
        int r = 0;
        for (int i = 0; i < 100 && (r = waitpid(k, &s, WNOHANG)) == 0; i++) usleep(5000);
        if (now != runs[c] || n != handled[c] || r != k || !WIFSIGNALED(s))
            printf("  %s: state %c, %s, handler %d (not %d), after SIGKILL wait %d status %#x\n", name[c], was, now ? "runs" : "does not run", n, handled[c], r, s), bad++;
    }
    printf("ptracerdies: %d bad\n", bad);
    return !!bad;
}
