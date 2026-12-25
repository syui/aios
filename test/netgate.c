// 分けた NET の口 (kernel/src/gate.rs。aibox --image の -p、--link、--allow): aios だけのもの (setsockopt の SOL_AIOS)
//   外の 127.0.0.1 の口から中の listen へ、中の 127.0.0.1 の口から外の listen へ、ほかの分けた NET の中へ。頼んでいないところ
//   (外のほかのサービス、この機械の番地、LAN) へは出られず、中からは広げられない。
//   netgate serve PORT WORD は来たものに WORD を返しつづけ、netgate say IP PORT は返ってきたものかエラーを出す (test/image-guard.sh の
//   image の中で)
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <net/if.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define SOL_AIOS 0xa105
enum { GATE_PORT = 1, GATE_OUT = 2 };
struct rule { unsigned kind, addr; unsigned short port, inner; unsigned char prefix, pad[3]; };

static int fails;
static void check(const char *what, long got, long want) {
    if (got == want) { printf("ok %s\n", what); return; }
    printf("FAIL %s: %ld (want %ld)\n", what, got, want);
    fails++;
}

static struct sockaddr_in at(unsigned ip, int port) {
    return (struct sockaddr_in){ .sin_family = AF_INET, .sin_port = htons(port), .sin_addr.s_addr = htonl(ip) };
}

static int tcp(void) { return socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0); }

// ip:port に bind したもの (port 0 なら空いているもの)。できたポートを *port に
static int bound(unsigned ip, int *port, int listening) {
    int s = tcp();
    struct sockaddr_in a = at(ip, *port);
    socklen_t n = sizeof a;
    if (bind(s, (void *)&a, n) || (listening && listen(s, 8)) || getsockname(s, (void *)&a, &n)) { perror("bind"); exit(2); }
    *port = ntohs(a.sin_port);
    return s;
}

// つなぐ: 0 か errno (1 秒で ETIMEDOUT)。*fd につながったもの
static int dial(unsigned ip, int port, int *fd) {
    int s = tcp(), e = 0;
    struct sockaddr_in a = at(ip, port);
    int fl = 1;
    ioctl(s, FIONBIO, &fl);
    if (connect(s, (void *)&a, sizeof a)) {
        e = errno;
        if (e == EINPROGRESS) {
            struct pollfd p = { s, POLLOUT, 0 };
            socklen_t n = sizeof e;
            if (poll(&p, 1, 1000) < 1) e = ETIMEDOUT;
            else getsockopt(s, SOL_SOCKET, SO_ERROR, &e, &n);
        }
    }
    fl = 0;
    ioctl(s, FIONBIO, &fl);
    if (e || !fd) close(s); else *fd = s;
    return e;
}

static long gate_port(int s, unsigned inner) { return setsockopt(s, SOL_AIOS, GATE_PORT, &inner, sizeof inner) ? errno : 0; }
static long gate_out(int s, const struct rule *r, int n) { return setsockopt(s, SOL_AIOS, GATE_OUT, r, n * sizeof *r) ? errno : 0; }

static void enter(void) {
    if (unshare(CLONE_NEWUSER | CLONE_NEWNET)) { perror("unshare"); exit(2); }
    struct ifreq q = { .ifr_name = "lo", .ifr_flags = IFF_UP };
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    if (ioctl(s, SIOCSIFFLAGS, &q)) { perror("lo"); exit(2); }
    close(s);
}

// 中で port を listen して、来たものに "word" を返しつづける子
static pid_t server(int outside, int inner, const char *word) {
    int p[2];
    if (pipe(p)) exit(2);
    pid_t k = fork();
    if (k < 0) { perror("fork"); exit(2); }
    if (k == 0) {
        enter();
        long e = gate_port(outside, inner);
        close(outside);
        int l = bound(INADDR_ANY, &inner, 1);
        (void)!write(p[1], &e, sizeof e);
        for (;;) {
            int c = accept(l, 0, 0);
            if (c < 0) _exit(1);
            (void)!write(c, word, strlen(word));
            close(c);
        }
    }
    long e = -1;
    (void)!read(p[0], &e, sizeof e);
    check("hand a port to the inside", e, 0);
    close(p[0]);
    close(p[1]);
    return k;
}

static long says(unsigned ip, int port, const char *word) {
    char b[64] = "";
    int s;
    long e = dial(ip, port, &s);
    if (e) return e;
    int n = read(s, b, sizeof b - 1);
    close(s);
    return n > 0 && !strcmp(b, word) ? 0 : -1;
}

static void stop(pid_t k) {
    if (k > 0) { kill(k, SIGKILL); waitpid(k, 0, 0); }
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    signal(SIGPIPE, SIG_IGN);
    if (argc == 4 && !strcmp(argv[1], "serve")) {
        int port = atoi(argv[2]), l = bound(INADDR_ANY, &port, 1), c;
        while ((c = accept(l, 0, 0)) >= 0) {
            (void)!write(c, argv[3], strlen(argv[3]));
            close(c);
        }
        return 1;
    }
    if (argc == 4 && !strcmp(argv[1], "say")) {
        char b[64] = "";
        int c, e = dial(ntohl(inet_addr(argv[2])), atoi(argv[3]), &c);
        if (!e && read(c, b, sizeof b - 1) < 0) e = errno;
        printf("%s\n", e ? strerror(e) : b);
        return e != 0;
    }
    unsigned lo = INADDR_LOOPBACK;
    // この機械の外の番地 (なければ 0): 外へ向けた UDP の送り元
    unsigned mine = 0;
    {
        int u = socket(AF_INET, SOCK_DGRAM, 0);
        struct sockaddr_in a = at(0x01010101, 53);
        socklen_t n = sizeof a;
        if (!connect(u, (void *)&a, n) && !getsockname(u, (void *)&a, &n)) mine = ntohl(a.sin_addr.s_addr);
        close(u);
    }
    check("the option is not for the first network", gate_port(tcp(), 80), ENOPROTOOPT);

    // 受ける: 外の口 a → 中の 80
    int pa = 0, a = bound(INADDR_ANY, &pa, 0);
    pid_t ka = server(a, 8080, "inside");
    check("from 127.0.0.1", says(lo, pa, "inside"), 0);
    if (mine) check("from our own address", says(mine, pa, "inside"), 0);
    check("the inner port is not outside", says(lo, 8080, "inside"), ECONNREFUSED);
    int b = tcp();
    struct sockaddr_in same = at(INADDR_ANY, pa);
    check("the port is taken", bind(b, (void *)&same, sizeof same) ? errno : 0, EADDRINUSE);
    close(b);

    // 127.0.0.1 だけの口は、機械の番地からは受けない
    int pl = 0, l = bound(lo, &pl, 0);
    pid_t kl = server(l, 8080, "local");
    check("a port on 127.0.0.1", says(lo, pl, "local"), 0);
    if (mine) check("and not on our address", says(mine, pl, "local"), ECONNREFUSED);

    // 出る: 外のサービス s と、頼んでいない t
    int ps = 0, s = bound(lo, &ps, 1), pt = 0, t = bound(INADDR_ANY, &pt, 1);
    fflush(stdout);
    pid_t k = fork();
    if (k < 0) { perror("fork"); return 2; }
    if (k == 0) {
        int out = tcp(), fd = -1;
        fails = 0;
        enter();
        check("inside: nothing without a gate", dial(0x01010101, 80, 0), ENETUNREACH);
        check("inside: our own socket opens nothing", gate_out(tcp(), &(struct rule){ 1 }, 1), ENOPROTOOPT);
        check("a rule of no kind", gate_out(out, &(struct rule){ 9 }, 1), EINVAL);
        struct rule r[] = {
            { 1 },
            { 3, lo, ps, 5432 },
            { 3, lo, pa, 5433 },
            { 2, 0x0a000203, 53, 0, 32 },
            { 4 },
        };
        struct sockaddr_in low = at(INADDR_ANY, 80);
        int lp = tcp();
        long le = bind(lp, (void *)&low, sizeof low) ? errno : 0;
        check("rules", gate_out(out, r, 5), 0);
        check("only once", gate_out(out, r, 5), EPERM);
        if (le) check("a low port, with the rule for it", bind(lp, (void *)&low, sizeof low) ? errno : 0, 0);
        check("a link to a service outside", dial(lo, 5432, &fd), 0);
        char x[8] = "";
        int c = accept(s, 0, 0);
        (void)!write(fd, "ping", 4);
        check("what goes through it", read(c, x, sizeof x) == 4 && !memcmp(x, "ping", 4), 1);
        (void)!write(c, "pong", 4);
        check("and back", read(fd, x, sizeof x) == 4 && !memcmp(x, "pong", 4), 1);
        close(c);
        check("and its end", read(fd, x, sizeof x), 0);
        close(fd);
        check("a link into another box", says(lo, 5433, "inside"), 0);
        check("a service nobody linked", dial(lo, ps, 0), ECONNREFUSED);
        check("one that listens everywhere", dial(lo, pt, 0), ECONNREFUSED);
        if (mine) {
            check("our own address", dial(mine, pt, 0), ENETUNREACH);
            check("the network we are on", dial((mine & ~0xffu) | 2, 80, 0), ENETUNREACH);
            check("a port of an allowed address that is not", dial(0x0a000203, 80, 0), ENETUNREACH);
        }
        check("10.0.0.0/8", dial(0x0a141e28, 80, 0), ENETUNREACH);
        check("192.168.0.0/16", dial(0xc0a8fe01, 80, 0), ENETUNREACH);
        check("169.254.169.254", dial(0xa9fea9fe, 80, 0), ENETUNREACH);
        int u = socket(AF_INET, SOCK_DGRAM, 0);
        struct sockaddr_in to = at(0x0a141e28, 53);
        check("udp to 10.0.0.0/8", sendto(u, "x", 1, 0, (void *)&to, sizeof to) < 0 ? errno : 0, ENETUNREACH);
        if (mine) {
            to = at(0x01010101, 9);
            check("udp to the internet", sendto(u, "x", 1, 0, (void *)&to, sizeof to), 1);
            int e = dial(0x01010101, 9, 0);
            check("tcp to the internet leaves", e != ENETUNREACH && e != EADDRNOTAVAIL, 1);
        }
        // QEMU の名前引き (10.0.2.3): example.com の A
        if (mine >> 8 == 0x0a0002) {
            static const char q[] = "\x12\x34\x01\0\0\1\0\0\0\0\0\0\7example\3com\0\0\1\0\1";
            char ans[512];
            to = at(0x0a000203, 53);
            struct pollfd p = { u, POLLIN, 0 };
            check("a question to the allowed name server", sendto(u, q, sizeof q - 1, 0, (void *)&to, sizeof to), sizeof q - 1);
            if (poll(&p, 1, 3000) == 1) check("its answer", recv(u, ans, sizeof ans, 0) > 12 && !memcmp(ans, q, 2), 1);
            else printf("(no answer from the name server)\n");
        }
        _exit(fails);
    }
    int st;
    waitpid(k, &st, 0);
    fails += WIFEXITED(st) ? WEXITSTATUS(st) : 1;

    // 外の口を閉じれば、もう入れない。中で listen しているものがいなくなっても
    close(l);
    check("a closed gate", says(lo, pl, "local"), ECONNREFUSED);
    stop(kl);
    stop(ka);
    check("nobody inside", says(lo, pa, "inside"), ECONNREFUSED);
    close(a);
    int again = bound(INADDR_ANY, &pa, 1);
    check("the port is free again", dial(lo, pa, 0), 0);
    close(again);
    close(t);
    printf("netgate: %d failed\n", fails);
    return fails != 0;
}
