// 外から来たおかしなパケットを受ける側 (test/netdoor.py。静的なものを /init に): eth0 に 10.0.9.15/24 と、もう 1 つの番地
// 10.0.9.16 をつけ、待ち受けのソケットを開いて、来たものを 1 つごとに 1 行出す
//   TCP 8000 AF_INET のどこでも、8001 AF_INET の 10.0.9.15、8002 AF_INET6 の v6only、8003 AF_INET6 の両方、8004 は
//   SO_KEEPALIVE (1 秒あとから 1 秒ごとに 2 回)、8005 と 8006 は
//   1 文字読んでからたくさん書いて閉じる (窓が 0 の相手: 孤児)。UDP 7000 と 7006 (AF_INET6)、7001 はどこからでものものと
//   10.0.9.1:7101 につないだものの 2 つ、7002 は逆の順に開いたもの (つないだものは 17001 と 17002 と言う)。UDP 7000 に命令:
//   Q 終わる、A IPv6 の番地の数、O 孤児の数、K SYN cookies を出した・受けた・ちがっていた、M いまの空きメモリ、C と番号 10.0.9.1 のその番号へ TCP でつなぎはじめる、
//   R と番号 自分の 6000 からそこへつなぎ、閉じて、すぐ同じ組でもう 1 度
//   aios では UDP 7053 を、分けた NET の中の 53 にわたす (kernel/src/gate.rs): 中にも、10.0.9.1:7101 につないだもの (10053 と
//   言う) と、どこからでものもの (53) の 2 つ。来たものをそのまま返す。C と番号、U と番号: 中から 10.0.9.1 のその番号へ TCP でつなぐ、
//   UDP で送る (1 秒待つ)
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <net/if.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

enum { N = 13 }; // 待ち受けるソケット

// エラーの名前 (strerror の文は libc でちがう: EHOSTUNREACH は glibc で No route to host、musl で Host is unreachable)
static const char *ename(int e) {
    static char other[32];
    switch (e) {
    case ECONNREFUSED: return "ECONNREFUSED";
    case ECONNRESET: return "ECONNRESET";
    case EHOSTUNREACH: return "EHOSTUNREACH";
    case ENETUNREACH: return "ENETUNREACH";
    case EADDRNOTAVAIL: return "EADDRNOTAVAIL";
    case EADDRINUSE: return "EADDRINUSE";
    case ETIMEDOUT: return "ETIMEDOUT";
    case EPROTO: return "EPROTO";
    }
    snprintf(other, sizeof other, "errno %d", e);
    return other;
}

static int tcp(int fam, const char *addr, int port, int only) {
    int s = socket(fam, SOCK_STREAM | SOCK_NONBLOCK, 0), one = 1;
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    struct sockaddr_in6 b = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
    if (addr) inet_pton(AF_INET, addr, &a.sin_addr);
    if (fam == AF_INET6) setsockopt(s, IPPROTO_IPV6, IPV6_V6ONLY, &only, sizeof only);
    if (bind(s, fam == AF_INET ? (void *)&a : (void *)&b, fam == AF_INET ? sizeof a : sizeof b) || listen(s, 64))
        printf("netdoor: port %d: %s\n", port, ename(errno));
    return s;
}

static int addr(const char *name, const char *ip) {
    struct ifreq r = {0};
    struct sockaddr_in *a = (void *)&r.ifr_addr;
    int s = socket(AF_INET, SOCK_DGRAM, 0), e;
    strcpy(r.ifr_name, name);
    a->sin_family = AF_INET;
    inet_pton(AF_INET, ip, &a->sin_addr);
    e = ioctl(s, SIOCSIFADDR, &r);
    inet_pton(AF_INET, !strcmp(ip, "127.0.0.1") ? "255.0.0.0" : "255.255.255.0", &a->sin_addr);
    e |= ioctl(s, SIOCSIFNETMASK, &r);
    ioctl(s, SIOCGIFFLAGS, &r);
    r.ifr_flags |= IFF_UP;
    e |= ioctl(s, SIOCSIFFLAGS, &r);
    close(s);
    return e;
}

// 2 つ目の番地 (RTM_NEWADDR)
static void second(const char *ip) {
    struct { unsigned len; unsigned short type, flags; unsigned seq, pid; unsigned char fam, plen, fl, scope; unsigned idx; unsigned short l1, t1; struct in_addr a1; unsigned short l2, t2; struct in_addr a2; } m = {0};
    m.len = sizeof m; m.type = 20; m.flags = 1 | 4 | 0x400; m.fam = AF_INET; m.plen = 24; m.idx = if_nametoindex("eth0");
    m.l1 = m.l2 = 8; m.t1 = 2; m.t2 = 1;
    inet_pton(AF_INET, ip, &m.a1);
    m.a2 = m.a1;
    int s = socket(AF_NETLINK, SOCK_RAW, 0);
    char b[4096];
    send(s, &m, sizeof m, 0);
    int n = recv(s, b, sizeof b, 0);
    printf("netdoor: second address: %d\n", n >= 20 ? *(int *)(b + 16) : 1);
    close(s);
}

// /modules に並ぶカーネルのモジュール (Linux のとき)
static void modules(void) {
    char l[256];
    FILE *f = fopen("/modules", "r");
    while (f && fgets(l, sizeof l, f)) {
        l[strcspn(l, "\n")] = 0;
        int m = open(l, O_RDONLY);
        if (syscall(SYS_finit_module, m, "", 0) && errno != EEXIST) printf("netdoor: module %s: %s\n", l, ename(errno));
        close(m);
    }
    if (f) fclose(f);
}

static int lines(const char *path, const char *need) {
    FILE *f = fopen(path, "r");
    char l[512];
    int n = 0;
    while (f && fgets(l, sizeof l, f)) n += !need || strstr(l, need) != 0;
    if (f) fclose(f);
    return n;
}

// UDP のもう 1 つのソケット (from なら 10.0.9.1 のその番号につないで)
static int udp(int port, int from) {
    int s = socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0), one = 1;
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)}, b = {.sin_family = AF_INET, .sin_port = htons(from)};
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    inet_pton(AF_INET, "10.0.9.1", &b.sin_addr);
    if (bind(s, (void *)&a, sizeof a) || (from && connect(s, (void *)&b, sizeof b))) printf("netdoor: udp %d: %s\n", port, ename(errno));
    return s;
}

// 分けた NET の中から 10.0.9.1:to へ: TCP でつなぐか、UDP で送って、来たエラーを出す
static void say(int type, int to) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(to)};
    inet_pton(AF_INET, "10.0.9.1", &a.sin_addr);
    int s = socket(AF_INET, type | SOCK_NONBLOCK, 0), e = 0;
    socklen_t n = sizeof e;
    if (connect(s, (void *)&a, sizeof a) && errno != EINPROGRESS) printf("box: connect: %s\n", ename(errno));
    if (type == SOCK_DGRAM && send(s, "xy", 2, 0) != 2) printf("box: send: %s\n", ename(errno));
    struct pollfd p = {s, type == SOCK_DGRAM ? POLLIN : POLLOUT};
    if (poll(&p, 1, 1000) > 0 && !getsockopt(s, SOL_SOCKET, SO_ERROR, &e, &n)) printf("end %d %s\n", to, e ? ename(e) : "connected");
    close(s);
}

static void box(void) {
    int out = udp(7053, 0), t = socket(AF_INET, SOCK_STREAM, 0), inner = 53;
    if (fork()) { close(out); close(t); return; }
    // GATE_OUT: 出てよいのは 10.0.9.1/32 の 7101 (つなぐために) と 7110 から 7119 (say) だけ
    struct { unsigned kind, addr; unsigned short port, inner; unsigned char prefix, pad[3]; } rule[11];
    for (int i = 0; i < 11; i++) rule[i] = (__typeof__(rule[0])){2, 0x0a000901, i ? 7109 + i : 7101, 0, 32};
    struct ifreq lo = {.ifr_name = "lo", .ifr_flags = IFF_UP};
    int s, e = unshare(CLONE_NEWNET) || (s = socket(AF_INET, SOCK_DGRAM, 0)) < 0 || ioctl(s, SIOCSIFFLAGS, &lo);
    const char *what = e ? "lo" : setsockopt(t, 0xa105, 2, rule, sizeof rule) ? "GATE_OUT" : setsockopt(out, 0xa105, 1, &inner, 4) ? "GATE_PORT" : 0;
    if (what) { printf("box: no %s: %s\n", what, ename(errno)); _exit(0); }
    struct pollfd p[2] = {{udp(53, 7101), POLLIN}, {udp(53, 0), POLLIN}};
    printf("box: ready\n");
    for (;;) {
        poll(p, 2, -1);
        for (int i = 0; i < 2; i++) {
            struct sockaddr_in f;
            socklen_t n = sizeof f;
            char b[100];
            int r = p[i].revents ? recvfrom(p[i].fd, b, sizeof b - 1, 0, (void *)&f, &n) : -1;
            if (r < 0) {
                if (p[i].revents && errno != EAGAIN) printf("end %d %s\n", i ? 53 : 10053, ename(errno));
                continue;
            }
            b[r] = 0;
            if (*b == 'C' || *b == 'U') {
                say(*b == 'C' ? SOCK_STREAM : SOCK_DGRAM, atoi(b + 1));
                continue;
            }
            printf("got udp %d %d from %s\n", ntohs(f.sin_port), i ? 53 : 10053, inet_ntoa(f.sin_addr));
            if (sendto(p[i].fd, b, r, 0, (void *)&f, n) != r) printf("box: answer: %s\n", ename(errno));
        }
    }
}

// /proc/net/netstat の TcpExt (名前の行と、数の行)
static void cookies(void) {
    static char k[8192], v[8192];
    FILE *f = fopen("/proc/net/netstat", "r");
    if (!f || !fgets(k, sizeof k, f) || !fgets(v, sizeof v, f)) { printf("cookies ?\n"); return; }
    fclose(f);
    char *a, *b, *x = strtok_r(k, " \n", &a), *y = strtok_r(v, " \n", &b), out[100] = "";
    for (; x && y; x = strtok_r(0, " \n", &a), y = strtok_r(0, " \n", &b)) {
        const char *w = !strcmp(x, "SyncookiesSent") ? "sent" : !strcmp(x, "SyncookiesRecv") ? "received" : !strcmp(x, "SyncookiesFailed") ? "failed" : 0;
        if (!strcmp(x, "ListenDrops")) printf("listen drops %s\n", y);
        if (w && atol(y) > 0) { if (*out) strcat(out, ", "); strcat(out, w); }
    }
    printf("cookies %s\n", *out ? out : "none");
}

int main(void) {
    mkdir("/proc", 0755); mkdir("/sys", 0755); mkdir("/dev", 0755);
    mount("proc", "/proc", "proc", 0, 0);
    mount("sys", "/sys", "sysfs", 0, 0);
    mount("dev", "/dev", "devtmpfs", 0, 0);
    int c = open("/dev/console", O_RDWR);
    if (c >= 0) { dup2(c, 0); dup2(c, 1); dup2(c, 2); }
    setvbuf(stdout, 0, _IONBF, 0);
    modules();
    addr("lo", "127.0.0.1");
    printf("netdoor: address: %d\n", addr("eth0", "10.0.9.15"));
    second("10.0.9.16");
    int l[N] = {tcp(AF_INET, 0, 8000, 0), tcp(AF_INET, "10.0.9.15", 8001, 0), tcp(AF_INET6, 0, 8002, 1), tcp(AF_INET6, 0, 8003, 0), tcp(AF_INET, 0, 8005, 0), tcp(AF_INET, 0, 8006, 0)};
    static const int port[N] = {8000, 8001, 8002, 8003, 8005, 8006, 7000, 7006, 7001, 17001, 17002, 7002, 8004};
    l[6] = socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0);
    l[7] = socket(AF_INET6, SOCK_DGRAM | SOCK_NONBLOCK, 0);
    int one = 1;
    setsockopt(l[7], IPPROTO_IPV6, IPV6_V6ONLY, &one, sizeof one);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(7000)};
    struct sockaddr_in6 b = {.sin6_family = AF_INET6, .sin6_port = htons(7006)};
    if (bind(l[6], (void *)&a, sizeof a) || bind(l[7], (void *)&b, sizeof b)) printf("netdoor: udp: %s\n", ename(errno));
    l[8] = udp(7001, 0), l[9] = udp(7001, 7101), l[10] = udp(7002, 7101), l[11] = udp(7002, 0), l[12] = tcp(AF_INET, 0, 8004, 0);
    box();
    // IPv6 の番地の DAD が終わるまで
    sleep(3);
    printf("netdoor: ready\n");
    static int con[4096], from[4096];
    int nc = 0;
    static char buf[70000], big[300000];
    for (;;) {
        static struct pollfd p[4200];
        for (int i = 0; i < N; i++) p[i] = (struct pollfd){l[i], POLLIN, 0};
        for (int i = 0; i < nc; i++) p[N + i] = (struct pollfd){con[i], POLLIN, 0};
        poll(p, N + nc, -1);
        int had = nc;
        for (int i = 0; i < N; i++) {
            struct sockaddr_in6 f;
            socklen_t n = sizeof f;
            char s[64] = "?";
            if (!(p[i].revents & POLLIN)) continue;
            int r = i < 6 || i == 12 ? accept4(l[i], (void *)&f, &n, SOCK_NONBLOCK) : (int)recvfrom(l[i], buf, sizeof buf, 0, (void *)&f, &n);
            if (r < 0) continue;
            int sport = ntohs(f.sin6_port);
            inet_ntop(f.sin6_family, f.sin6_family == AF_INET ? (void *)&((struct sockaddr_in *)&f)->sin_addr : (void *)&f.sin6_addr, s, sizeof s);
            if (i < 6 || i == 12) {
                int two = 2;
                if (i == 12 && (setsockopt(r, SOL_SOCKET, SO_KEEPALIVE, &one, 4) || setsockopt(r, IPPROTO_TCP, TCP_KEEPIDLE, &one, 4) ||
                                setsockopt(r, IPPROTO_TCP, TCP_KEEPINTVL, &one, 4) || setsockopt(r, IPPROTO_TCP, TCP_KEEPCNT, &two, 4)))
                    printf("netdoor: keepalive: %s\n", ename(errno));
                printf("got tcp %d %d from %s\n", sport, port[i], s);
                if (nc < 4096) { con[nc] = r; from[nc++] = sport * 10 + (i < 6 ? i : 3); }
                continue;
            }
            printf("got udp %d %d from %s\n", sport, port[i], s);
            if (i == 6 && buf[0] == 'C' && nc < 4096) {
                buf[r] = 0;
                struct sockaddr_in to = {.sin_family = AF_INET, .sin_port = htons(atoi(buf + 1))};
                inet_pton(AF_INET, "10.0.9.1", &to.sin_addr);
                int s = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
                if (connect(s, (void *)&to, sizeof to) && errno != EINPROGRESS) printf("connect: %s\n", ename(errno));
                con[nc] = s; from[nc++] = atoi(buf + 1) * 10 + 9;
            }
            if (i == 6 && buf[0] == 'R') {
                buf[r] = 0;
                struct sockaddr_in to = {.sin_family = AF_INET, .sin_port = htons(atoi(buf + 1))}, me = {.sin_family = AF_INET, .sin_port = htons(6000)};
                inet_pton(AF_INET, "10.0.9.1", &to.sin_addr);
                for (int k = 0; k < 2; k++) {
                    int s = socket(AF_INET, SOCK_STREAM | (k ? SOCK_NONBLOCK : 0), 0);
                    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
                    if (bind(s, (void *)&me, sizeof me)) printf("again: bind: %s\n", ename(errno));
                    errno = 0;
                    connect(s, (void *)&to, sizeof to);
                    printf("again %d: %s\n", k, errno ? ename(errno) : "connected");
                    close(s);
                }
            }
            if (i != 6 || r != 1) continue;
            if (buf[0] == 'A') printf("addresses %d\n", lines("/proc/net/if_inet6", "eth0"));
            if (buf[0] == 'O') {
                FILE *f = fopen("/proc/net/sockstat", "r");
                int n = -1;
                while (f && fgets(buf, 256, f)) sscanf(buf, "TCP: inuse %*d orphan %d", &n);
                if (f) fclose(f);
                printf("orphans %d\n", n);
            }
            if (buf[0] == 'K') cookies();
            if (buf[0] == 'Q') { printf("netdoor: done\n"); sync(); reboot(RB_POWER_OFF); }
        }
        for (int i = had - 1; i >= 0; i--) {
            if (!p[N + i].revents) continue;
            int which = from[i] % 10, sport = from[i] / 10, n = read(con[i], buf, sizeof buf);
            if (n < 0 && errno == EAGAIN) continue;
            if (n <= 0) printf("end %d %s\n", sport, n ? ename(errno) : "closed");
            else printf("read %d %d\n", sport, n);
            if (n > 0 && which < 4) continue;
            if (n > 0) {
                unsigned ms = which == 5 ? 3000 : 0;
                if (ms) setsockopt(con[i], IPPROTO_TCP, TCP_USER_TIMEOUT, &ms, sizeof ms);
                (void)!write(con[i], big, sizeof big);
            }
            close(con[i]);
            con[i] = con[--nc];
            from[i] = from[nc];
            p[N + i] = p[N + nc];
        }
    }
}
