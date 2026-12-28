// 分けた NET の口 (kernel/src/gate.rs。aibox --image の -p、--link、--allow): aios だけのもの (setsockopt の SOL_AIOS)
//   外の 127.0.0.1 の口から中の listen へ、中の 127.0.0.1 の口から外の listen へ、ほかの分けた NET の中へ。頼んでいないところ
//   (外のほかのサービス、この機械の番地、LAN) へは出られず、中からは広げられない。
//   compose のように、分けた NET どうしが番地でつながる (戸口: GATE_NET)。またいだ相手には 127.0.0.1 からに見えない。
//   netgate serve PORT WORD は来たものに WORD を返しつづけ、netgate say IP PORT は返ってきたものかエラーを出す。UDP なら netgate echo PORT
//   (送り元の番地を返す) と netgate ask IP PORT (test/image-guard.sh の
//   image の中で)
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netdb.h>
#include <net/if.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define SOL_AIOS 0xa105
enum { GATE_PORT = 1, GATE_OUT = 2, GATE_NET = 3 };
struct rule { unsigned kind, addr; union { struct { unsigned short port, inner; }; int door; }; unsigned char prefix, pad[3]; };

static int fails, tcp_out = -1;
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
    int on = 1;
    if (listening) setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &on, sizeof on);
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

// /proc/net/tcp での、そのポートの状態 (なければ 0)
static unsigned shown(int port) {
    FILE *f = fopen("/proc/net/tcp", "r");
    char l[300];
    unsigned p, st, r = 0;
    while (f && fgets(l, sizeof l, f))
        if (sscanf(l, " %*d: %*x:%x %*x:%*x %x", &p, &st) == 2 && (int)p == port) r = st;
    if (f) fclose(f);
    return r;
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

// UDP で聞いて、答えを out に。errno か 0。from は bind する番地 (0 は決めない)
static long ask(unsigned from, unsigned ip, int port, const char *word, char *out) {
    struct sockaddr_in a = at(from, 0), to = at(ip, port), who;
    struct timeval t = { 0, 300000 };
    socklen_t n = sizeof who;
    int s = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &t, sizeof t);
    if (from && bind(s, (void *)&a, sizeof a)) return errno;
    long e = 0;
    // 答えが、聞いた番地とポートから来たか (connect したものは、ほかからのものを受けない)
    if ((!from && connect(s, (void *)&to, sizeof to)) || sendto(s, word, strlen(word), 0, from ? (void *)&to : 0, from ? sizeof to : 0) < 0) e = errno;
    int k = e ? 0 : recvfrom(s, out, 63, 0, (void *)&who, &n);
    if (k < 0) e = errno;
    else if (!e && (who.sin_addr.s_addr != to.sin_addr.s_addr || who.sin_port != to.sin_port)) e = -2;
    out[k > 0 ? k : 0] = 0;
    close(s);
    return e;
}

static long hears(unsigned ip, int port, const char *want) {
    char b[64];
    long e = ask(0, ip, port, "?", b);
    if (!e && strcmp(b, want)) { printf("     %s\n", b); e = -1; }
    return e;
}

// 来たものの送り元の番地を答えつづける。"!" には答えず、"last" には、そのまえのものの送り元を
static void echo(int s) {
    char b[64], last[64] = "";
    for (;;) {
        struct sockaddr_in from;
        socklen_t n = sizeof from;
        int k = recvfrom(s, b, sizeof b, 0, (void *)&from, &n);
        if (k < 0) _exit(1);
        if (!(k == 4 && !memcmp(b, "last", 4))) strcpy(last, inet_ntoa(from.sin_addr));
        if (b[0] != '!') sendto(s, last, strlen(last), 0, (void *)&from, n);
    }
}

static int bound_udp(unsigned ip, int *port) {
    struct sockaddr_in a = at(ip, *port);
    socklen_t n = sizeof a;
    int s = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (bind(s, (void *)&a, sizeof a) || getsockname(s, (void *)&a, &n)) { perror("bind udp"); exit(2); }
    *port = ntohs(a.sin_port);
    return s;
}

// べつのプロセスで (いまのものが終われば、いっしょに)
static void echoer(int s) {
    if (fork()) return;
    prctl(PR_SET_PDEATHSIG, SIGKILL);
    // 受けついだ listen の口は閉じる: 終わるのは親よりすこしあとなので、持ったままだと、そのあいだ、止めたサービスにつながる
    for (int f = 3; f < 64; f++)
        if (f != s) close(f);
    echo(s);
}

// -p の UDP: 外の口 a (127.0.0.1) と b (0.0.0.0) を、中の 53 と 54 へ。55 はだれも bind しない
static void published(void) {
    int a = 0, b = 0, c = 0, p[2];
    int sa = bound_udp(INADDR_LOOPBACK, &a), sb = bound_udp(INADDR_ANY, &b), sc = bound_udp(INADDR_LOOPBACK, &c);
    if (pipe(p)) exit(2);
    fflush(stdout);
    pid_t k = fork();
    if (k < 0) { perror("fork"); exit(2); }
    if (k == 0) {
        enter();
        struct rule r[] = { { 4 } };
        long e = gate_out(tcp_out, r, 1);
        if (!e) e = gate_port(sa, 53);
        if (!e) e = gate_port(sb, 54);
        if (!e) e = gate_port(sc, 55);
        if (!e && gate_port(sc, 56) != EINVAL) e = -1;
        int i = 53, j = 54;
        int x = bound_udp(INADDR_ANY, &i), y = bound_udp(INADDR_LOOPBACK, &j);
        // こちらから先には、外へ出せない
        struct sockaddr_in to = at(0xac110001, a);
        if (!e && (sendto(x, "x", 1, 0, (void *)&to, sizeof to) >= 0 || errno != ENETUNREACH)) e = -3;
        (void)!write(p[1], &e, sizeof e);
        echoer(x);
        echo(y);
    }
    long e = -1;
    char w[64];
    (void)!read(p[0], &e, sizeof e);
    check("hand udp ports to the inside", e, 0);
    check("udp to a published port, and who is seen", hears(INADDR_LOOPBACK, a, "172.17.0.1"), 0);
    check("udp to one of 0.0.0.0", hears(INADDR_LOOPBACK, b, "172.17.0.1"), 0);
    check("udp from a named address", ask(INADDR_LOOPBACK, INADDR_LOOPBACK, b, "?", w), 0);
    check("a published udp port nobody has", ask(0, INADDR_LOOPBACK, c, "?", w), ECONNREFUSED);
    // たくさんの相手から来ても、さいごの相手には答える
    for (int i = 0; i < 600; i++) {
        struct sockaddr_in to = at(INADDR_LOOPBACK, a);
        int s = socket(AF_INET, SOCK_DGRAM, 0);
        sendto(s, "!", 1, 0, (void *)&to, sizeof to);
        close(s);
    }
    // (600 通が受ける人の箱をいっぱいにしていれば、この 1 通も捨てられる: UDP なので、聞きなおす)
    long r = hears(INADDR_LOOPBACK, a, "172.17.0.1");
    for (int i = 0; i < 3 && r == EAGAIN; i++)
        r = hears(INADDR_LOOPBACK, a, "172.17.0.1");
    check("udp after 600 others", r, 0);
    int st;
    kill(k, SIGKILL);
    waitpid(k, &st, 0);
    close(sa), close(sb), close(sc);
    // 53 に答える人 (echoer) は、親が終わった知らせで終わるので、すこしのこっていることがある
    for (int i = 0; i < 20 && (e = ask(0, INADDR_LOOPBACK, a, "?", w)) == EAGAIN; i++);
    check("after the inside ended", e, ECONNREFUSED);
}

// 2 つのサービスの束 (aibox compose up のように): 番地 me で、door を戸口に、相手 peer の戸口は theirs
static void member(int door, unsigned me, int theirs, unsigned peer) {
    enter();
    struct rule r[] = { { 4 }, { 6, me }, { 5, peer, .door = theirs } };
    if (setsockopt(door, SOL_AIOS, GATE_NET, 0, 0) || gate_out(tcp_out, r, 3)) _exit(9);
}

// peer の番地でつないで来た相手の番地を返しつづける子 (5432 はどこからでも、5433 は 127.0.0.1 だけ)
static pid_t database(int door, unsigned me, int theirs, unsigned peer) {
    int p[2];
    if (pipe(p)) exit(2);
    pid_t k = fork();
    if (k < 0) { perror("fork"); exit(2); }
    if (k == 0) {
        member(door, me, theirs, peer);
        int a = 5432, b = 5433, l = bound(INADDR_ANY, &a, 1);
        bound(INADDR_LOOPBACK, &b, 1);
        echoer(bound_udp(INADDR_ANY, &a));
        bound_udp(INADDR_LOOPBACK, &b);
        (void)!write(p[1], "", 1);
        for (;;) {
            struct sockaddr_in from, mine;
            socklen_t n = sizeof from, m = sizeof mine;
            char w[64];
            int c = accept(l, (void *)&from, &n);
            if (c < 0 || getsockname(c, (void *)&mine, &m)) _exit(1);
            int len = sprintf(w, "%s ", inet_ntoa(from.sin_addr));
            len += sprintf(w + len, "%s", inet_ntoa(mine.sin_addr));
            (void)!write(c, w, len);
            close(c);
        }
    }
    char x;
    close(p[1]);
    check("a service with an address", read(p[0], &x, 1), 1);
    close(p[0]);
    return k;
}

static void peers(void) {
    unsigned web = 0xac1f0002, db = 0xac1f0003;
    int dw = tcp(), dd = tcp();
    pid_t k = database(dd, db, dw, web);
    int go[2], done[2];
    if (pipe(go) || pipe(done)) exit(2);
    fflush(stdout);
    pid_t w = fork();
    if (w < 0) { perror("fork"); exit(2); }
    if (w == 0) {
        fails = 0;
        member(dw, web, dd, db);
        char x;
        check("a service of the same project, and who it sees", says(db, 5432, "172.31.0.2 172.31.0.3"), 0);
        check("what it keeps on 127.0.0.1", dial(db, 5433, 0), ECONNREFUSED);
        check("a port nobody listens on", dial(db, 80, 0), ECONNREFUSED);
        char w[64];
        check("udp to a service, and who it sees", hears(db, 5432, "172.31.0.2"), 0);
        check("udp on 127.0.0.1 there", ask(0, db, 5433, "?", w), ECONNREFUSED);
        check("udp to a port nobody has", ask(0, db, 53, "?", w), ECONNREFUSED);
        ask(INADDR_LOOPBACK, db, 5432, "!", w);
        check("udp from our 127.0.0.1 is not theirs", ask(0, db, 5432, "last", w) || strcmp(w, "172.31.0.2"), 0);
        check("its ports are not ours", dial(INADDR_LOOPBACK, 5432, 0), ECONNREFUSED);
        check("an address of nobody", dial(0xac1f0004, 5432, 0), ENETUNREACH);
        int port = 80, l = bound(web, &port, 1);
        check("our own address", dial(web, 80, 0), 0);
        close(l);
        (void)!write(done[1], "", 1);
        (void)!read(go[0], &x, 1);
        check("while it is down", dial(db, 5432, 0), ECONNREFUSED);
        (void)!write(done[1], "", 1);
        (void)!read(go[0], &x, 1);
        check("after it started again", says(db, 5432, "172.31.0.2 172.31.0.3"), 0);
        _exit(fails);
    }
    char x;
    (void)!read(done[0], &x, 1);
    kill(k, SIGKILL);
    waitpid(k, 0, 0);
    (void)!write(go[1], "", 1);
    (void)!read(done[0], &x, 1);
    k = database(dd, db, dw, web);
    (void)!write(go[1], "", 1);
    int st;
    waitpid(w, &st, 0);
    fails += WIFEXITED(st) ? WEXITSTATUS(st) : 1;
    check("the addresses are not outside", dial(db, 5432, 0) != 0, 1);
    kill(k, SIGKILL);
    waitpid(k, 0, 0);
    close(dw);
    close(dd);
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
    if (argc == 3 && !strcmp(argv[1], "echo")) {
        int port = atoi(argv[2]);
        echo(bound_udp(INADDR_ANY, &port));
    }
    if (argc == 4 && (!strcmp(argv[1], "say") || !strcmp(argv[1], "ask"))) {
        char b[64] = "";
        // 名前なら /etc/hosts から (compose のサービス)
        struct hostent *h = gethostbyname(argv[2]);
        if (!h) { printf("unknown host\n"); return 1; }
        unsigned ip = ntohl(*(unsigned *)h->h_addr);
        int udp = argv[1][0] == 'a', c, e = udp ? ask(0, ip, atoi(argv[3]), "?", b) : dial(ip, atoi(argv[3]), &c);
        if (!udp && !e && read(c, b, sizeof b - 1) < 0) e = errno;
        // strerror の文は、libc の版でちがう
        printf("%s\n", !e ? b : e == ECONNREFUSED ? "refused" : e == ENETUNREACH ? "unreachable" : strerror(e));
        return e != 0;
    }
    if (argc == 2 && !strcmp(argv[1], "kill1")) { // 1 番を、自分 (1 番なら) と子から止めてみる
        for (int i = 0; i < 2; i++) {
            kill(1, SIGTERM);
            kill(1, SIGKILL);
            kill(1, SIGSTOP);
            if (i == 0 && fork()) { wait(0); break; }
        }
        printf("alive %d\n", getpid());
        return 0;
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

    tcp_out = tcp();
    peers();
    published();

    // 受ける: 外の口 a → 中の 80
    int pa = 0, a = bound(INADDR_ANY, &pa, 0);
    check("only bound: not in /proc/net/tcp", shown(pa), 0);
    pid_t ka = server(a, 8080, "inside");
    check("the port shows as listening outside", shown(pa), 10);
    check("from 127.0.0.1", says(lo, pa, "inside"), 0);
    if (mine) check("from our own address", says(mine, pa, "inside"), 0);
    check("the inner port is not outside", says(lo, 8080, "inside"), ECONNREFUSED);
    int b = tcp();
    struct sockaddr_in same = at(INADDR_ANY, pa);
    check("the port is taken", bind(b, (void *)&same, sizeof same) ? errno : 0, EADDRINUSE);
    close(b);

    {
        int pw = 0, w = bound(lo, &pw, 0), dw = tcp(), dd = tcp();
        pid_t k = fork();
        if (k < 0) { perror("fork"); return 2; }
        if (k == 0) {
            member(dd, 0xac1f0003, dw, 0xac1f0002);
            unsigned in = 5432;
            int p = 5432, l = bound(INADDR_ANY, &p, 1);
            if (gate_port(w, in)) _exit(9);
            struct sockaddr_in from;
            socklen_t n = sizeof from;
            int c = accept(l, (void *)&from, &n);
            (void)!write(c, inet_ntoa(from.sin_addr), strlen(inet_ntoa(from.sin_addr)));
            _exit(0);
        }
        long e = ECONNREFUSED;
        for (int i = 0; i < 200 && e == ECONNREFUSED; i++, usleep(10000)) e = says(lo, pw, "172.17.0.1");
        check("127.0.0.1 outside is not 127.0.0.1 inside", e, 0);
        kill(k, SIGKILL);
        waitpid(k, 0, 0);
        close(w); close(dw); close(dd);
    }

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
