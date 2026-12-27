// connect が自分で取るポートは、つなぐ先がちがえば分け合える (Linux の __inet_hash_connect)。8 このポートしか使えなくても、相手ごとに
// 8 本ずつつなげる。bind で取ったポートは分け合わない。閉じて 60 秒のこっているもの (TIME_WAIT) も、ほかの相手へのじゃまをしない
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>
#ifndef IP_LOCAL_PORT_RANGE
#define IP_LOCAL_PORT_RANGE 51
#endif
#define LO 41000
#define N 8

static int bad, v6;
static void ck(int ok, const char *what, long got) { printf("%s %s: %s (%ld)\n", ok ? "ok" : "FAIL", v6 ? "v6" : "v4", what, got), bad += !ok; }

union sa { struct sockaddr a; struct sockaddr_in i4; struct sockaddr_in6 i6; };
static union sa lo(int port) {
    union sa s;
    memset(&s, 0, sizeof s);
    if (v6)
        s.i6.sin6_family = AF_INET6, s.i6.sin6_port = htons(port), s.i6.sin6_addr = in6addr_loopback;
    else
        s.i4.sin_family = AF_INET, s.i4.sin_port = htons(port), s.i4.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    return s;
}
static int tcp(void) { return socket(v6 ? AF_INET6 : AF_INET, SOCK_STREAM, 0); }
static int port_of(int s) {
    union sa a;
    socklen_t l = sizeof a;
    return getsockname(s, &a.a, &l) ? -errno : ntohs(v6 ? a.i6.sin6_port : a.i4.sin_port);
}
static int server(int *port) {
    int s = tcp();
    union sa a = lo(0);
    if (bind(s, &a.a, sizeof a) || listen(s, 64))
        perror("listen"), bad++;
    *port = port_of(s);
    return s;
}
// LO から n こだけのポートから port へ
static int to(int port, int n) {
    int s = tcp();
    unsigned range = (LO + n - 1) << 16 | LO;
    if (setsockopt(s, IPPROTO_IP, IP_LOCAL_PORT_RANGE, &range, 4))
        perror("IP_LOCAL_PORT_RANGE"), bad++;
    union sa a = lo(port);
    if (connect(s, &a.a, sizeof a)) {
        int e = errno;
        return close(s), -e;
    }
    return s;
}

static void run(void) {
    int pa, pb, a = server(&pa), b = server(&pb), ca[N], cb[N], sa[N], sb[N], ok = 0;
    unsigned seen = 0;
    for (int i = 0; i < N; i++)
        ok += (ca[i] = to(pa, N)) >= 0, sa[i] = ca[i] >= 0 ? accept(a, 0, 0) : -1, seen |= ca[i] >= 0 ? 1 << (port_of(ca[i]) - LO) : 0;
    ck(ok == N && seen == (1 << N) - 1, "as many connections as ports", ok);
    ck(to(pa, N) == -EADDRNOTAVAIL, "one more to the same place: EADDRNOTAVAIL", 0);
    ok = 0, seen = 0;
    for (int i = 0; i < N; i++)
        ok += (cb[i] = to(pb, N)) >= 0, sb[i] = cb[i] >= 0 ? accept(b, 0, 0) : -1, seen |= cb[i] >= 0 ? 1 << (port_of(cb[i]) - LO) : 0;
    ck(ok == N && seen == (1 << N) - 1, "as many again to another place, from the same ports", ok);
    // どれも、まちがえずに届く
    ok = 0;
    for (int i = 0; i < N; i++) {
        char x[2] = {'a' + i, 'A' + i}, y[2] = {0, 0};
        if (ca[i] >= 0 && write(ca[i], x, 1) == 1 && read(sa[i], y, 1) == 1 && cb[i] >= 0 && write(cb[i], x + 1, 1) == 1 && read(sb[i], y + 1, 1) == 1)
            ok += !memcmp(x, y, 2);
        if (cb[i] >= 0 && write(sb[i], x, 1) == 1 && read(cb[i], y, 1) == 1)
            ok += y[0] == x[0];
    }
    ck(ok == 2 * N, "each byte to its own connection", ok);
    // connect が取ったポートへ bind はできない。空いたポートを bind で取れば、connect はそれを使わない
    int s = tcp();
    union sa x = lo(LO);
    ck(bind(s, &x.a, sizeof x) < 0 && errno == EADDRINUSE, "bind to a port that connects took: EADDRINUSE", errno), close(s);
    for (int i = 0; i < N; i++)
        if (cb[i] >= 0)
            close(cb[i]), close(sb[i]);
    s = tcp(), x = lo(LO + N);
    ck(!bind(s, &x.a, sizeof x), "bind to the next port", errno);
    ck(to(pb, 1) == -EADDRNOTAVAIL, "right after a close, the same port to the same place: EADDRNOTAVAIL", 0);
    int d = 0;
    for (int i = 0; i < N + 1; i++) {
        int f = i < N ? to(pb, N + 1) : -1;
        d += f >= 0, f >= 0 ? close(f) : 0;
    }
    ck(!d, "  and never the port that a bind took", d);
    // 閉じたばかりのもの (TIME_WAIT) は、ほかの相手へのじゃまをしない
    int pc, c = server(&pc), f = to(pc, 1);
    ck(f >= 0 && port_of(f) == LO, "a third place, from a port in TIME_WAIT", f), close(f), close(s), close(c);
    for (int i = 0; i < N; i++)
        if (ca[i] >= 0)
            close(ca[i]), close(sa[i]);
    close(a), close(b);
}

int main(void) {
    run(), v6 = 1, run();
    printf("portshare: %d bad\n", bad);
    return bad != 0;
}
