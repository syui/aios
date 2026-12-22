// init の口 (/run/aiinit.sock: user/src/bin/init.rs の Door): 頼んだ人は SO_PEERCRED で見る。root でない人は見るだけで、
// だまってつないだままの人がいても root の頼みは待たない。root で動かす (sudo -n initctl)。aios だけのテスト
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define SOCK "/run/aiinit.sock"
static int fails;
static void check(const char *what, int ok) {
    printf("%s %s\n", ok ? "ok  " : "FAIL", what);
    fflush(stdout);
    fails += !ok;
}

static int dial(void) {
    struct sockaddr_un a = {.sun_family = AF_UNIX, .sun_path = SOCK};
    int s = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    return connect(s, (void *)&a, sizeof a) ? -1 : s;
}

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static char body[1 << 16];
/// 頼んで終了コードを (答えがなければ -1)。本文は body
static int ask(const char *line) {
    int s = dial(), n = 0, k;
    if (s < 0) return -2;
    dprintf(s, "%s\n", line);
    struct pollfd p = {s, POLLIN, 0};
    while (n < (int)sizeof body - 1 && poll(&p, 1, 8000) > 0 && (k = read(s, body + n, sizeof body - 1 - n)) > 0) n += k;
    body[n] = 0;
    close(s);
    return n ? atoi(body) : -1;
}

/// uid 1000 で (ns なら、自分の user namespace の root になって)
static int as_user(int ns, int (*f)(void)) {
    fflush(stdout);
    int p = fork(), st;
    if (!p) {
        if (setgid(1000) || setuid(1000)) _exit(90);
        if (ns) {
            // setuid で dumpable でなくなり、/proc/self のファイルが root のものになっている
            prctl(PR_SET_DUMPABLE, 1);
            if (unshare(CLONE_NEWUSER)) _exit(91);
            int m = open("/proc/self/uid_map", O_WRONLY);
            if (write(m, "0 1000 1", 8) != 8 || getuid()) _exit(92);
        }
        _exit(f());
    }
    waitpid(p, &st, 0);
    return WIFEXITED(st) ? WEXITSTATUS(st) : 200;
}

static int reload(void) { return ask("daemon-reload -"); }
static int off(void) { return ask("poweroff -"); }
static int stop(void) { return ask("stop aiosd"); }
/// 前の口では、3 つ目の言葉のファイルの持ち主が頼んだ人だった
static int lie(void) { return ask("daemon-reload - /etc/passwd"); }
static int list(void) { return ask("list-units -") ? 1 : !strstr(body, "UNIT"); }
static int idle(void) {
    for (int i = 0; i < 300; i++)
        if (dial() < 0) return 1;
    // 親が殺すまで持っている
    pause();
    return 0;
}

int main(void) {
    struct stat st, a, b;
    if (geteuid()) return puts("initctl: run as root"), 2;
    check("the door is a socket", !stat(SOCK, &st) && S_ISSOCK(st.st_mode));
    check("the old FIFO is gone", stat("/run/aiinit.ctl", &st) && errno == ENOENT);
    stat("/etc/passwd", &a);
    check("a user lists the units", as_user(0, list) == 0);
    check("a user cannot reload", as_user(0, reload) == 4);
    check("a user cannot stop a service", as_user(0, stop) == 4);
    check("a user cannot power off", as_user(0, off) == 4);
    check("a user naming a file of root cannot either", as_user(0, lie) == 4);
    check("root of a user namespace cannot either", as_user(1, reload) == 4 && as_user(1, off) == 4);
    stat("/etc/passwd", &b);
    check("and that file was not written", a.st_size == b.st_size && a.st_mtim.tv_sec == b.st_mtim.tv_sec && a.st_mtim.tv_nsec == b.st_mtim.tv_nsec);
    check("root reloads", ask("daemon-reload -") == 0);
    check("an unknown command", ask("nonsense -") == 1);
    check("an empty line", ask("") == 1);

    // 300 本つないでだまっている人
    fflush(stdout);
    int p = fork();
    if (!p) {
        setgid(1000);
        _exit(setuid(1000) ? 90 : idle());
    }
    usleep(700000);
    double t = now();
    int r = ask("daemon-reload -");
    t = now() - t;
    if (t > 1) printf("     %.1f s\n", t);
    check("root is served while a user holds 300 connections", r == 0 && t < 1);
    kill(p, SIGKILL);
    waitpid(p, 0, 0);

    int s = dial();
    dprintf(s, "list-units -\n");
    close(s);
    s = dial();
    static char big[10000];
    memset(big, 'a', sizeof big);
    signal(SIGPIPE, SIG_IGN);
    (void)!send(s, big, sizeof big, MSG_DONTWAIT);
    struct pollfd q = {s, POLLIN, 0};
    check("a line without an end is cut off", poll(&q, 1, 3000) == 1 && read(s, big, 1) <= 0);
    close(s);
    s = dial();
    q.fd = s;
    t = now();
    int k = poll(&q, 1, 9000);
    t = now() - t;
    check("a silent one is cut off after 5 s", k == 1 && read(s, big, 1) == 0 && t > 4 && t < 7);
    close(s);
    check("init is still there", as_user(0, list) == 0);
    printf("initctl: %d failed\n", fails);
    return fails != 0;
}
