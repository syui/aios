// たまったシグナルをユーザーに戻る前にみな受ける (Linux の exit_to_user_mode_loop が TIF_SIGPENDING のあいだ
// do_signal をくり返す): 2 つのハンドラはわくを重ね (番号の大きいほうが先に動く)、ハンドラの sa_mask にあるものは
// 待つ。ふつうなら終わらせるもの (SIGTERM) があれば、先のハンドラを動かさずに終わる。止めて (SIGSTOP) ためてから
// SIGCONT でも同じ
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static int pfd[2];

static void h(int sig) {
    char c = (char)sig;
    write(pfd[1], &c, 1);
}

static void handle(int sig, int maskusr1) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = h;
    if (maskusr1)
        sigaddset(&sa.sa_mask, SIGUSR1);
    sigaction(sig, &sa, 0);
}

// 子で動かすもの。how: 0 はマスクでためて外す、1 は sigsuspend で外す、2 は止めてもらってためる
static void child(int how, const int *sigs, int n, int maskusr1) {
    handle(SIGINT, maskusr1);
    handle(SIGUSR1, 0);
    handle(SIGUSR2, 0);
    sigset_t all, old;
    sigemptyset(&all);
    for (int i = 0; i < n; i++)
        sigaddset(&all, sigs[i]);
    if (how == 2) {
        for (;;)
            pause();
    }
    sigprocmask(SIG_BLOCK, &all, &old);
    for (int i = 0; i < n; i++)
        kill(getpid(), sigs[i]);
    if (how == 0)
        sigprocmask(SIG_SETMASK, &old, 0);
    else
        sigsuspend(&old);
    _exit(0);
}

static void run(const char *what, int how, const int *sigs, int n, int maskusr1) {
    pipe(pfd);
    pid_t pid = fork();
    if (pid == 0) {
        close(pfd[0]);
        child(how, sigs, n, maskusr1);
    }
    close(pfd[1]);
    if (how == 2) {
        // pause に入るまで待ってから止める
        usleep(50000);
        kill(pid, SIGSTOP);
        int st;
        waitpid(pid, &st, WUNTRACED);
        for (int i = 0; i < n; i++)
            kill(pid, sigs[i]);
        kill(pid, SIGCONT);
        usleep(50000);
        kill(pid, SIGKILL);
    }
    int st;
    waitpid(pid, &st, 0);
    char b[16];
    int k = (int)read(pfd[0], b, sizeof b);
    close(pfd[0]);
    printf("%-24s ran:", what);
    for (int i = 0; i < k; i++)
        printf(" %s", b[i] == SIGINT ? "INT" : b[i] == SIGUSR1 ? "USR1" : b[i] == SIGUSR2 ? "USR2" : "?");
    if (WIFSIGNALED(st))
        printf(" | killed by %s\n", WTERMSIG(st) == SIGTERM ? "TERM" : WTERMSIG(st) == SIGKILL ? "KILL" : "other");
    else
        printf(" | exit %d\n", WEXITSTATUS(st));
}

int main(void) {
    int two[] = {SIGINT, SIGUSR1};
    int three[] = {SIGUSR2, SIGINT, SIGUSR1};
    int term[] = {SIGINT, SIGTERM};
    int termusr[] = {SIGUSR1, SIGINT, SIGTERM};
    const char *hows[] = {"unblock", "sigsuspend", "stopped"};
    for (int how = 0; how < 3; how++) {
        char w[64];
        snprintf(w, sizeof w, "%s INT USR1", hows[how]);
        run(w, how, two, 2, 0);
        snprintf(w, sizeof w, "%s INT USR1 masked", hows[how]);
        run(w, how, two, 2, 1);
        snprintf(w, sizeof w, "%s USR2 INT USR1", hows[how]);
        run(w, how, three, 3, 0);
        snprintf(w, sizeof w, "%s INT TERM", hows[how]);
        run(w, how, term, 2, 0);
        snprintf(w, sizeof w, "%s USR1 INT TERM", hows[how]);
        run(w, how, termusr, 3, 0);
    }
    return 0;
}
