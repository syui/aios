// 疑似端末の、信号の行き先とエコー (Linux の tiocspgrp、tiocgpgrp、pty_signal、tty_check_change):
//   制御端末でない端末の TIOCGPGRP、TIOCSPGRP、TIOCGSID は ENOTTY (親の口からの TIOCGPGRP は 0)
//   ほかのセッションのグループは前に出せない (EPERM)、ない番号は ESRCH、負の数は EINVAL
//   TIOCSIG は SIGINT、SIGQUIT、SIGTSTP だけ (ほかは EINVAL)
//   孤児のグループがうしろから端末を変えたり読んだりすると EIO (止まらない)
//   親が読まずに「1 文字と、それを消す」を書きつづけても、エコーはたまりつづけない
// ptyctl。Linux と同じ答え。失敗した数を返す
// gcc -O2 -static -o ptyctl test/ptyctl.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>
#ifndef TIOCSIG
#define TIOCSIG _IOW('T', 0x36, int)
#endif
static int bad;
static void is(const char *what, long got, long want) {
    long r = got < 0 ? -errno : got;
    int ok = r == want;
    printf("%s %s: %ld%s%s\n", ok ? "ok  " : "FAIL", what, r, r < 0 ? " " : "", r < 0 ? strerror(-r) : "");
    bad += !ok;
}
#define T(what, want, call) (errno = 0, is(what, (call), want))
static int spgrp(int fd, int pg) { return ioctl(fd, TIOCSPGRP, &pg); }
static int gpgrp(int fd) {
    int pg = -2;
    int r = ioctl(fd, TIOCGPGRP, &pg);
    return r < 0 ? r : pg;
}
static int gsid(int fd) {
    int s = -2;
    int r = ioctl(fd, TIOCGSID, &s);
    return r < 0 ? r : s;
}
static int pty(int *m, char *name) {
    *m = posix_openpt(O_RDWR | O_NOCTTY);
    if (*m < 0 || grantpt(*m) || unlockpt(*m)) return -1;
    strcpy(name, ptsname(*m));
    return 0;
}
static int join(pid_t p) {
    int s;
    waitpid(p, &s, 0);
    return WIFEXITED(s) ? WEXITSTATUS(s) : 100 + WTERMSIG(s);
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    int m;
    char name[64];
    if (pty(&m, name)) return 2;
    int s = open(name, O_RDWR | O_NOCTTY);
    puts("-- not the controlling terminal");
    T("the slave's TIOCGPGRP", -ENOTTY, gpgrp(s));
    T("the slave's TIOCGSID", -ENOTTY, gsid(s));
    T("the slave's TIOCSPGRP", -ENOTTY, spgrp(s, getpgrp()));
    T("the master's TIOCGPGRP", 0, gpgrp(m));
    T("the master's TIOCGSID", -ENOTTY, gsid(m));
    T("the master's TIOCSPGRP", -ENOTTY, spgrp(m, getpgrp()));
    T("TIOCSIG SIGKILL", -EINVAL, ioctl(m, TIOCSIG, SIGKILL));
    T("TIOCSIG SIGTERM", -EINVAL, ioctl(m, TIOCSIG, SIGTERM));
    T("TIOCSIG 0", -EINVAL, ioctl(m, TIOCSIG, 0));
    T("TIOCSIG SIGINT", 0, ioctl(m, TIOCSIG, SIGINT));

    puts("-- a session of its own");
    pid_t out = getpgrp(), p = fork();
    if (!p) {
        bad = 0;
        signal(SIGHUP, SIG_IGN);
        setsid();
        T("open", 0, open(name, O_RDWR) < 0);
        T("TIOCGPGRP", getpid(), gpgrp(s));
        T("TIOCGSID", getpid(), gsid(s));
        T("the master's TIOCGPGRP", getpid(), gpgrp(m));
        T("a group of another session", -EPERM, spgrp(s, out));
        T("the same from the master", -EPERM, spgrp(m, out));
        T("no such group", -ESRCH, spgrp(s, 0x3ffffff));
        T("a negative one", -EINVAL, spgrp(s, -5));
        pid_t c = fork();
        if (!c) {
            setpgid(0, 0);
            pause();
            _exit(0);
        }
        setpgid(c, c);
        T("its own child", 0, spgrp(m, c));
        T("TIOCGPGRP", c, gpgrp(s));
        T("TIOCSIG SIGINT", 0, ioctl(m, TIOCSIG, SIGINT));
        T("the child took it", 100 + SIGINT, join(c));

        // 孤児のグループ: 親が先に終わる
        int q[2];
        T("pipe", 0, pipe(q));
        signal(SIGTTOU, SIG_IGN);
        T("to the front", 0, spgrp(s, getpid()));
        signal(SIGTTOU, SIG_DFL);
        c = fork();
        if (!c) {
            setpgid(0, 0);
            if (!fork()) {
                while (getppid() != 1 && poll(0, 0, 1) == 0 && kill(getpgrp(), 0) == 0) {
                    static int n;
                    if (n++ > 100) break;
                }
                alarm(5);
                struct termios t;
                tcgetattr(s, &t);
                int r[3], b;
                errno = 0, r[0] = tcsetattr(s, TCSANOW, &t) ? errno : 0;
                errno = 0, r[1] = read(s, &b, 1) < 0 ? errno : 0;
                errno = 0, r[2] = spgrp(s, getpgrp()) ? errno : 0;
                (void)!write(q[1], r, sizeof r);
                _exit(0);
            }
            _exit(0);
        }
        close(q[1]);
        join(c);
        int r[3] = {-1, -1, -1};
        (void)!read(q[0], r, sizeof r);
        T("an orphan's tcsetattr", EIO, r[0]);
        T("an orphan's read", EIO, r[1]);
        T("an orphan's tcsetpgrp", ENOTTY, r[2]);
        _exit(bad);
    }
    bad += join(p);

    puts("-- echo nobody reads");
    int m2;
    if (pty(&m2, name)) return 2;
    int s2 = open(name, O_RDWR | O_NOCTTY);
    fcntl(m2, F_SETFL, O_NONBLOCK);
    char b[4096];
    for (size_t i = 0; i < sizeof b; i += 2) b[i] = 'a', b[i + 1] = 0x7f;
    long put = 0, got = 0, n;
    for (int i = 0; i < 1024; i++)
        if ((n = write(m2, b, sizeof b)) > 0) put += n;
    while ((n = read(m2, b, sizeof b)) > 0) got += n;
    printf("     wrote %ld KiB\n", put >> 10);
    is("the echo is bounded", got < 1 << 20, 1);
    T("the slave still works", 3, write(m2, "ok\n", 3));
    T("read", 3, read(s2, b, sizeof b));
    printf("ptyctl: %d failed\n", bad);
    return bad != 0;
}
