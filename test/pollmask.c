// ppoll / pselect / epoll_pwait の sigmask で止めているあいだに来たシグナルは、呼びだしが終わってもとのマスクにもどると
// すぐ (次の行より先に) 届く (Linux の restore_saved_sigmask のあとの exit_to_user_mode_loop)
// gcc -O2 -static -o pollmask test/pollmask.c
#define _GNU_SOURCE
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/epoll.h>
#include <sys/select.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int fails;
static volatile sig_atomic_t got;

static void check(int ok, const char *what) {
    printf("%s: %s\n", ok ? "ok" : "FAIL", what);
    fails += !ok;
}

static void h(int s) {
    (void)s;
    got++;
}

static pid_t later(void) {
    pid_t p = fork();
    if (p == 0) {
        struct timespec t = {0, 30000000};
        nanosleep(&t, 0);
        kill(getppid(), SIGUSR1);
        _exit(0);
    }
    return p;
}

int main(void) {
    signal(SIGUSR1, h);
    sigset_t m;
    sigemptyset(&m);
    sigaddset(&m, SIGUSR1);
    struct timespec t = {0, 200000000};
    int ep = epoll_create1(0);
    for (int i = 0; i < 3; i++) {
        static const char *name[] = {"ppoll", "pselect", "epoll_pwait"};
        got = 0;
        later();
        struct epoll_event e;
        int r = i == 0 ? ppoll(0, 0, &t, &m) : i == 1 ? pselect(0, 0, 0, 0, &t, &m) : epoll_pwait(ep, &e, 1, 200, &m);
        int g = got;
        printf("%s %d %d\n", name[i], r, g);
        check(r == 0 && g == 1, "the signal is delivered as soon as the mask is back");
        wait(0);
    }
    printf("%d failed\n", fails);
    return fails != 0;
}
