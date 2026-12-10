// ソケットを口にむすぶ (SO_BINDTODEVICE、SO_BINDTOIFINDEX: sk_bound_dev_if): 名前と番号の読み書き、むすんだあとに変える
// のは CAP_NET_RAW だけ、むすんだ口とちがう IP_MULTICAST_IF / IP_UNICAST_IF / IPV6_MULTICAST_IF は EINVAL、口がちがえば
// 同じポートに bind できる、むすんだ口から来たものだけを受ける、むすんだ口から送る (lo へ外の番地、eth0 へ 127.0.0.1)。
// IPv6 の link-local に scope id で bind / connect すると、その口にむすぶ
// 出すだけのテスト: 手本の Linux は ip=dhcp の virtio-net (test/ldiff.sh --root --net bindif)
//   aios の中で: sudo ./bindif      aarch64-linux-gnu-gcc -O2 -static -o bindif test/bindif.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <net/if.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef SO_BINDTOIFINDEX
#define SO_BINDTOIFINDEX 62
#endif
#ifndef IP_UNICAST_IF
#define IP_UNICAST_IF 50
#endif
#ifndef IPV6_UNICAST_IF
#define IPV6_UNICAST_IF 76
#endif

static const char *en(int e) {
    switch (e) {
    case 0: return "ok";
    case EINVAL: return "EINVAL";
    case ENODEV: return "ENODEV";
    case EPERM: return "EPERM";
    case EFAULT: return "EFAULT";
    case EADDRINUSE: return "EADDRINUSE";
    case EADDRNOTAVAIL: return "EADDRNOTAVAIL";
    case EAGAIN: return "EAGAIN";
    case ENETUNREACH: return "ENETUNREACH";
    case EHOSTUNREACH: return "EHOSTUNREACH";
    case ECONNREFUSED: return "ECONNREFUSED";
    case ENOPROTOOPT: return "ENOPROTOOPT";
    case EOPNOTSUPP: return "EOPNOTSUPP";
    default: {
        static char b[32];
        snprintf(b, sizeof b, "errno%d", e);
        return b;
    }
    }
}

static void ms_sleep(int ms) {
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    nanosleep(&t, NULL);
}

static struct in_addr a4(const char *s) {
    struct in_addr a;
    inet_pton(AF_INET, s, &a);
    return a;
}

static struct in6_addr a6(const char *s) {
    struct in6_addr a;
    inet_pton(AF_INET6, s, &a);
    return a;
}

static long stat_of(const char *dev, const char *what) {
    char p[96];
    snprintf(p, sizeof p, "/sys/class/net/%s/statistics/%s", dev, what);
    FILE *f = fopen(p, "r");
    long n = -1;
    if (f) {
        if (fscanf(f, "%ld", &n) != 1)
            n = -1;
        fclose(f);
    }
    return n;
}

// eth0 の SLAAC の番地ができて DAD が終わるまで
static int wait_slaac(void) {
    for (int i = 0; i < 300; i++) {
        FILE *f = fopen("/proc/net/if_inet6", "r");
        char line[256];
        int ok = 0, tent = 0;
        while (f && fgets(line, sizeof line, f)) {
            unsigned idx, plen, scope, flags;
            char addr[40], name[32];
            if (sscanf(line, "%39s %x %x %x %x %31s", addr, &idx, &plen, &scope, &flags, name) == 6 && !strcmp(name, "eth0")) {
                if (scope != 0x20)
                    ok = 1;
                if (flags & 0x40)
                    tent = 1;
            }
        }
        if (f)
            fclose(f);
        if (ok && !tent)
            return 1;
        ms_sleep(100);
    }
    return 0;
}

// SO_BINDTODEVICE を名前と長さで
static void setdev(int s, const char *what, const void *name, int len) {
    int r = setsockopt(s, SOL_SOCKET, SO_BINDTODEVICE, name, len);
    printf("%s: %s\n", what, r ? en(errno) : "ok");
}

static void setidx(int s, const char *what, int idx, int len) {
    int r = setsockopt(s, SOL_SOCKET, SO_BINDTOIFINDEX, &idx, len);
    printf("%s: %s\n", what, r ? en(errno) : "ok");
}

// SO_BINDTODEVICE と SO_BINDTOIFINDEX を読む
static void getdev(int s, const char *what, int buflen) {
    char b[32];
    memset(b, 'x', sizeof b);
    socklen_t l = buflen;
    int r = getsockopt(s, SOL_SOCKET, SO_BINDTODEVICE, b, &l);
    int idx = -7;
    socklen_t il = sizeof idx;
    int r2 = getsockopt(s, SOL_SOCKET, SO_BINDTOIFINDEX, &idx, &il);
    if (r)
        printf("%s: get %s", what, en(errno));
    else
        printf("%s: get len %d \"%.*s\"", what, (int)l, (int)(l > 0 ? l - 1 : 0), b);
    if (r2)
        printf(" index %s\n", en(errno));
    else
        printf(" index %d\n", idx);
}

static int udp4(int port, const char *dev) {
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    int one = 1;
    setsockopt(s, IPPROTO_IP, IP_PKTINFO, &one, sizeof one);
    if (dev)
        setsockopt(s, SOL_SOCKET, SO_BINDTODEVICE, dev, strlen(dev) + 1);
    if (port) {
        struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
        if (bind(s, (struct sockaddr *)&a, sizeof a)) {
            printf("bind %d %s: %s\n", port, dev ? dev : "-", en(errno));
            close(s);
            return -1;
        }
    }
    return s;
}

static void send4(int s, const char *what, const char *dst, int port) {
    struct sockaddr_in d = {.sin_family = AF_INET, .sin_port = htons(port), .sin_addr = a4(dst)};
    int r = sendto(s, what, strlen(what), 0, (struct sockaddr *)&d, sizeof d);
    printf("send %s: %s\n", what, r < 0 ? en(errno) : "ok");
}

// 受けたものを、受けた口 (IP_PKTINFO の ipi_ifindex) と
static void recv_all(int s, const char *name) {
    for (;;) {
        char b[64], c[256];
        struct iovec v = {b, sizeof b - 1};
        struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = c, .msg_controllen = sizeof c};
        int n = recvmsg(s, &m, MSG_DONTWAIT);
        if (n < 0)
            break;
        b[n] = 0;
        int ifi = -1;
        for (struct cmsghdr *h = CMSG_FIRSTHDR(&m); h; h = CMSG_NXTHDR(&m, h))
            if (h->cmsg_level == IPPROTO_IP && h->cmsg_type == IP_PKTINFO)
                ifi = ((struct in_pktinfo *)CMSG_DATA(h))->ipi_ifindex;
            else if (h->cmsg_level == IPPROTO_IPV6 && h->cmsg_type == IPV6_PKTINFO)
                ifi = ((struct in6_pktinfo *)CMSG_DATA(h))->ipi6_ifindex;
        printf("  %s got %s if %d\n", name, b, ifi);
    }
}

static void opts(void) {
    printf("== options\n");
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    getdev(s, "new", 16);
    setdev(s, "nosuch", "nosuch", 7);
    getdev(s, "after nosuch", 16);
    setdev(s, "eth0", "eth0", 5);
    getdev(s, "eth0", 16);
    getdev(s, "eth0 buf 8", 8);
    getdev(s, "eth0 buf 0", 0);
    setdev(s, "lo no nul", "lo", 2);
    getdev(s, "lo", 16);
    setdev(s, "eth0 and junk", "eth0\0junkjunkjunkjunk", 22);
    getdev(s, "eth0 and junk", 16);
    setdev(s, "len 0", "eth0", 0);
    getdev(s, "len 0", 16);
    setdev(s, "lo", "lo", 3);
    setdev(s, "empty", "", 1);
    getdev(s, "empty", 16);
    setdev(s, "long", "abcdefghijklmnopqrstu", 21);
    setdev(s, "eth0 long", "eth0xxxxxxxxxxxxxxxx", 20);
    setdev(s, "negative len", "eth0", -1);
    getdev(s, "negative len", 16);
    setidx(s, "index 2", 2, 4);
    getdev(s, "index 2", 16);
    setidx(s, "index 99", 99, 4);
    getdev(s, "index 99", 16);
    setidx(s, "index -1", -1, 4);
    setidx(s, "index 1 len 2", 1, 2);
    setidx(s, "index 1 len 8", 1, 8);
    getdev(s, "index 1", 16);
    setidx(s, "index 0", 0, 4);
    getdev(s, "index 0", 16);
    close(s);

    s = socket(AF_INET, SOCK_STREAM, 0);
    setdev(s, "tcp eth0", "eth0", 5);
    getdev(s, "tcp", 16);
    close(s);
    s = socket(AF_INET6, SOCK_DGRAM, 0);
    setdev(s, "udp6 lo", "lo", 3);
    getdev(s, "udp6", 16);
    close(s);
    s = socket(AF_UNIX, SOCK_DGRAM, 0);
    setdev(s, "unix lo", "lo", 3);
    getdev(s, "unix", 16);
    close(s);

    // むすんだあとに変えるのは CAP_NET_RAW だけ (はじめにむすぶのはだれでも)
    pid_t p = fork();
    if (p == 0) {
        if (setgid(65534) || setuid(65534)) {
            printf("setuid: %s\n", en(errno));
            _exit(1);
        }
        s = socket(AF_INET, SOCK_DGRAM, 0);
        setdev(s, "user eth0", "eth0", 5);
        setdev(s, "user eth0 again", "eth0", 5);
        setdev(s, "user lo", "lo", 3);
        setdev(s, "user empty", "", 1);
        setidx(s, "user index 0", 0, 4);
        getdev(s, "user", 16);
        close(s);
        s = socket(AF_INET, SOCK_DGRAM, 0);
        setdev(s, "user nosuch", "nosuch", 7);
        setidx(s, "user index 1", 1, 4);
        setidx(s, "user index 2", 2, 4);
        getdev(s, "user index", 16);
        close(s);
        fflush(stdout);
        _exit(0);
    }
    int st;
    waitpid(p, &st, 0);
}

static void ifopts(void) {
    printf("== IP_MULTICAST_IF, IP_UNICAST_IF, IPV6_MULTICAST_IF on a bound socket\n");
    int s = udp4(0, "eth0");
    struct ip_mreqn m = {.imr_ifindex = 1};
    int r = setsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, &m, sizeof m);
    printf("IP_MULTICAST_IF index 1: %s\n", r ? en(errno) : "ok");
    m.imr_ifindex = 2;
    r = setsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, &m, sizeof m);
    printf("IP_MULTICAST_IF index 2: %s\n", r ? en(errno) : "ok");
    m.imr_ifindex = 0;
    m.imr_address = a4("127.0.0.1");
    r = setsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, &m, sizeof m);
    printf("IP_MULTICAST_IF 127.0.0.1: %s\n", r ? en(errno) : "ok");
    struct in_addr ia = a4("127.0.0.1");
    r = setsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, &ia, sizeof ia);
    printf("IP_MULTICAST_IF in_addr 127.0.0.1: %s\n", r ? en(errno) : "ok");
    m.imr_address.s_addr = 0;
    r = setsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, &m, sizeof m);
    printf("IP_MULTICAST_IF none: %s\n", r ? en(errno) : "ok");
    for (int i = 0; i < 4; i++) {
        int ifs[] = {1, 2, 99, 0};
        int v = htonl(ifs[i]);
        r = setsockopt(s, IPPROTO_IP, IP_UNICAST_IF, &v, sizeof v);
        printf("IP_UNICAST_IF %d: %s\n", ifs[i], r ? en(errno) : "ok");
    }
    close(s);
    s = socket(AF_INET, SOCK_DGRAM, 0);
    for (int i = 0; i < 3; i++) {
        int ifs[] = {1, 99, 0};
        int v = htonl(ifs[i]);
        r = setsockopt(s, IPPROTO_IP, IP_UNICAST_IF, &v, sizeof v);
        int g = -7;
        socklen_t gl = sizeof g;
        getsockopt(s, IPPROTO_IP, IP_UNICAST_IF, &g, &gl);
        printf("unbound IP_UNICAST_IF %d: %s get %d\n", ifs[i], r ? en(errno) : "ok", g);
    }
    close(s);

    s = socket(AF_INET6, SOCK_DGRAM, 0);
    setsockopt(s, SOL_SOCKET, SO_BINDTODEVICE, "eth0", 5);
    for (int i = 0; i < 3; i++) {
        int ifs[] = {1, 2, 0};
        r = setsockopt(s, IPPROTO_IPV6, IPV6_MULTICAST_IF, &ifs[i], sizeof(int));
        printf("IPV6_MULTICAST_IF %d: %s\n", ifs[i], r ? en(errno) : "ok");
    }
    for (int i = 0; i < 4; i++) {
        int ifs[] = {1, 2, 99, 0};
        int v = htonl(ifs[i]);
        r = setsockopt(s, IPPROTO_IPV6, IPV6_UNICAST_IF, &v, sizeof v);
        int g = -7;
        socklen_t gl = sizeof g;
        getsockopt(s, IPPROTO_IPV6, IPV6_UNICAST_IF, &g, &gl);
        printf("IPV6_UNICAST_IF %d: %s get %d\n", ifs[i], r ? en(errno) : "ok", g);
    }
    close(s);
    s = socket(AF_INET6, SOCK_DGRAM, 0);
    for (int i = 0; i < 3; i++) {
        int ifs[] = {1, 99, 0};
        int v = htonl(ifs[i]);
        r = setsockopt(s, IPPROTO_IPV6, IPV6_UNICAST_IF, &v, sizeof v);
        int g = -7;
        socklen_t gl = sizeof g;
        getsockopt(s, IPPROTO_IPV6, IPV6_UNICAST_IF, &g, &gl);
        printf("unbound IPV6_UNICAST_IF %d: %s get %d\n", ifs[i], r ? en(errno) : "ok", g);
    }
    int v = htonl(1);
    r = setsockopt(s, IPPROTO_IPV6, IPV6_UNICAST_IF, &v, 2);
    printf("IPV6_UNICAST_IF len 2: %s\n", r ? en(errno) : "ok");
    close(s);

    // UDP の切りはなし (AF_UNSPEC の connect) は口のむすびも消す (__udp_disconnect)。TCP は消さない
    s = udp4(0, "eth0");
    struct sockaddr_in d = {.sin_family = AF_INET, .sin_port = htons(9), .sin_addr = a4("10.0.2.2")};
    r = connect(s, (struct sockaddr *)&d, sizeof d);
    printf("udp eth0 connect: %s\n", r ? en(errno) : "ok");
    getdev(s, "udp connected", 16);
    struct sockaddr un = {.sa_family = AF_UNSPEC};
    r = connect(s, &un, sizeof un);
    printf("udp unconnect: %s\n", r ? en(errno) : "ok");
    getdev(s, "udp unconnected", 16);
    close(s);
    s = socket(AF_INET, SOCK_STREAM, 0);
    setsockopt(s, SOL_SOCKET, SO_BINDTODEVICE, "eth0", 5);
    r = connect(s, &un, sizeof un);
    printf("tcp unconnect: %s\n", r ? en(errno) : "ok");
    getdev(s, "tcp unconnected", 16);
    close(s);
}

static void binds(void) {
    printf("== bind with devices\n");
    int a = udp4(7001, "eth0");
    int b = udp4(7001, "lo");
    int c = udp4(7001, NULL);
    int d = udp4(7001, "eth0");
    printf("eth0 %s, lo %s, none %s, eth0 again %s\n", a >= 0 ? "ok" : "-", b >= 0 ? "ok" : "-", c >= 0 ? "ok" : "-",
           d >= 0 ? "ok" : "-");
    if (c >= 0)
        close(c);
    if (d >= 0)
        close(d);

    printf("== receive\n");
    int s = udp4(0, NULL);
    send4(s, "to-127", "127.0.0.1", 7001);
    send4(s, "to-own", "10.0.2.15", 7001);
    int se = udp4(0, "eth0");
    send4(se, "eth0-to-own", "10.0.2.15", 7001);
    long ew = stat_of("eth0", "tx_packets");
    for (int i = 0; i < 5; i++)
        send4(se, "eth0-to-127", "127.0.0.1", 7001);
    ms_sleep(200);
    printf("eth0-to-127: eth0 tx %s\n", stat_of("eth0", "tx_packets") - ew >= 5 ? "5" : "less");
    int sl = udp4(0, "lo");
    send4(sl, "lo-to-127", "127.0.0.1", 7001);
    send4(sl, "lo-to-own", "10.0.2.15", 7001);
    long lo0 = stat_of("lo", "tx_packets"), e0 = stat_of("eth0", "tx_packets");
    for (int i = 0; i < 5; i++)
        send4(sl, "lo-to-gw", "10.0.2.2", 7009);
    ms_sleep(200);
    printf("lo-to-gw: lo tx %s, eth0 tx %s\n", stat_of("lo", "tx_packets") - lo0 >= 5 ? "5" : "less",
           stat_of("eth0", "tx_packets") - e0 >= 5 ? "5" : "less");
    // 組あて: eth0 の口で折りかえすもの
    struct ip_mreqn mr = {.imr_multiaddr = a4("239.1.2.20"), .imr_ifindex = 2};
    setsockopt(a, IPPROTO_IP, IP_ADD_MEMBERSHIP, &mr, sizeof mr);
    setsockopt(b, IPPROTO_IP, IP_ADD_MEMBERSHIP, &mr, sizeof mr);
    send4(s, "mc-eth0", "239.1.2.20", 7001);
    send4(sl, "lo-mc", "239.1.2.20", 7001);
    ms_sleep(100);
    recv_all(a, "eth0");
    recv_all(b, "lo");
    close(s);
    close(se);
    close(sl);
    close(a);
    close(b);
}

static void tcp_one(const char *what, const char *cdev, const char *dst, int port) {
    int c = socket(AF_INET, SOCK_STREAM, 0);
    if (cdev)
        setsockopt(c, SOL_SOCKET, SO_BINDTODEVICE, cdev, strlen(cdev) + 1);
    struct sockaddr_in d = {.sin_family = AF_INET, .sin_port = htons(port), .sin_addr = a4(dst)};
    struct timeval tv = {2, 0};
    setsockopt(c, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
    int r = connect(c, (struct sockaddr *)&d, sizeof d);
    printf("tcp %s: %s\n", what, r ? en(errno) : "ok");
    close(c);
}

static void tcp(void) {
    printf("== tcp\n");
    int le = socket(AF_INET, SOCK_STREAM, 0);
    int ll = socket(AF_INET, SOCK_STREAM, 0);
    int one = 1;
    setsockopt(le, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    setsockopt(ll, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    setsockopt(le, SOL_SOCKET, SO_BINDTODEVICE, "eth0", 5);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(7002)};
    int r = bind(le, (struct sockaddr *)&a, sizeof a);
    printf("listen eth0 bind: %s\n", r ? en(errno) : "ok");
    listen(le, 8);
    a.sin_port = htons(7003);
    setsockopt(ll, SOL_SOCKET, SO_BINDTODEVICE, "lo", 3);
    r = bind(ll, (struct sockaddr *)&a, sizeof a);
    printf("listen lo bind: %s\n", r ? en(errno) : "ok");
    listen(ll, 8);
    tcp_one("eth0 listener via 127", NULL, "127.0.0.1", 7002);
    tcp_one("eth0 listener via own", NULL, "10.0.2.15", 7002);
    tcp_one("eth0 client to eth0 listener", "eth0", "10.0.2.15", 7002);
    tcp_one("lo listener via 127", NULL, "127.0.0.1", 7003);
    tcp_one("lo listener via own", NULL, "10.0.2.15", 7003);
    tcp_one("lo client to lo listener via own", "lo", "10.0.2.15", 7003);
    close(le);
    close(ll);
}

static void v6(void) {
    printf("== ipv6 link-local scope\n");
    int s = socket(AF_INET6, SOCK_DGRAM, 0);
    struct sockaddr_in6 d = {.sin6_family = AF_INET6, .sin6_port = htons(7004), .sin6_addr = a6("fe80::2")};
    d.sin6_scope_id = 2;
    int r = connect(s, (struct sockaddr *)&d, sizeof d);
    printf("connect fe80::2%%2: %s\n", r ? en(errno) : "ok");
    getdev(s, "after connect", 16);
    d.sin6_scope_id = 1;
    r = connect(s, (struct sockaddr *)&d, sizeof d);
    printf("connect fe80::2%%1: %s\n", r ? en(errno) : "ok");
    getdev(s, "after connect lo", 16);
    struct sockaddr_in6 un = {.sin6_family = AF_UNSPEC};
    connect(s, (struct sockaddr *)&un, sizeof un);
    getdev(s, "after unconnect", 16);
    close(s);

    s = socket(AF_INET6, SOCK_DGRAM, 0);
    d.sin6_addr = a6("ff02::1");
    d.sin6_scope_id = 0;
    int one = 2;
    setsockopt(s, IPPROTO_IPV6, IPV6_MULTICAST_IF, &one, sizeof one);
    r = connect(s, (struct sockaddr *)&d, sizeof d);
    printf("connect ff02::1 with IPV6_MULTICAST_IF 2: %s\n", r ? en(errno) : "ok");
    getdev(s, "after connect ff02::1", 16);
    close(s);

    s = socket(AF_INET6, SOCK_DGRAM, 0);
    setsockopt(s, SOL_SOCKET, SO_BINDTODEVICE, "eth0", 5);
    d.sin6_addr = a6("fe80::2");
    d.sin6_scope_id = 1;
    r = connect(s, (struct sockaddr *)&d, sizeof d);
    printf("eth0 bound, connect fe80::2%%1: %s\n", r ? en(errno) : "ok");
    d.sin6_scope_id = 0;
    r = connect(s, (struct sockaddr *)&d, sizeof d);
    printf("eth0 bound, connect fe80::2 no scope: %s\n", r ? en(errno) : "ok");
    getdev(s, "eth0 bound", 16);
    close(s);

    s = socket(AF_INET6, SOCK_DGRAM, 0);
    struct sockaddr_in6 b = {.sin6_family = AF_INET6, .sin6_addr = a6("ff02::1"), .sin6_scope_id = 2};
    r = bind(s, (struct sockaddr *)&b, sizeof b);
    printf("bind ff02::1%%2: %s\n", r ? en(errno) : "ok");
    getdev(s, "after bind", 16);
    close(s);
    s = socket(AF_INET6, SOCK_DGRAM, 0);
    setsockopt(s, SOL_SOCKET, SO_BINDTODEVICE, "lo", 3);
    r = bind(s, (struct sockaddr *)&b, sizeof b);
    printf("lo bound, bind ff02::1%%2: %s\n", r ? en(errno) : "ok");
    b.sin6_scope_id = 0;
    r = bind(s, (struct sockaddr *)&b, sizeof b);
    printf("lo bound, bind ff02::1: %s\n", r ? en(errno) : "ok");
    getdev(s, "lo bound", 16);
    close(s);
    s = socket(AF_INET6, SOCK_DGRAM, 0);
    setsockopt(s, SOL_SOCKET, SO_BINDTODEVICE, "lo", 3);
    r = bind(s, (struct sockaddr *)&b, sizeof b);
    printf("lo bound, fresh bind ff02::1: %s\n", r ? en(errno) : "ok");
    getdev(s, "lo bound fresh", 16);
    close(s);
    s = socket(AF_INET6, SOCK_DGRAM, 0);
    r = bind(s, (struct sockaddr *)&b, sizeof b);
    printf("unbound, bind ff02::1: %s\n", r ? en(errno) : "ok");
    close(s);
    s = socket(AF_INET6, SOCK_DGRAM, 0);
    b.sin6_scope_id = 9;
    r = bind(s, (struct sockaddr *)&b, sizeof b);
    printf("bind ff02::1%%9: %s\n", r ? en(errno) : "ok");
    close(s);

    printf("== ipv6 send\n");
    s = socket(AF_INET6, SOCK_DGRAM, 0);
    setsockopt(s, SOL_SOCKET, SO_BINDTODEVICE, "eth0", 5);
    d.sin6_addr = a6("::1");
    d.sin6_scope_id = 0;
    r = sendto(s, "x", 1, 0, (struct sockaddr *)&d, sizeof d);
    printf("eth0 bound to ::1: %s\n", r < 0 ? en(errno) : "ok");
    d.sin6_addr = a6("fe80::2");
    r = sendto(s, "x", 1, 0, (struct sockaddr *)&d, sizeof d);
    printf("eth0 bound to fe80::2: %s\n", r < 0 ? en(errno) : "ok");
    d.sin6_scope_id = 1;
    r = sendto(s, "x", 1, 0, (struct sockaddr *)&d, sizeof d);
    printf("eth0 bound to fe80::2%%1: %s\n", r < 0 ? en(errno) : "ok");
    close(s);
    s = socket(AF_INET6, SOCK_DGRAM, 0);
    setsockopt(s, SOL_SOCKET, SO_BINDTODEVICE, "lo", 3);
    d.sin6_addr = a6("ff02::1");
    d.sin6_scope_id = 0;
    r = sendto(s, "x", 1, 0, (struct sockaddr *)&d, sizeof d);
    printf("lo bound to ff02::1: %s\n", r < 0 ? en(errno) : "ok");
    d.sin6_addr = a6("fec0::2");
    r = sendto(s, "x", 1, 0, (struct sockaddr *)&d, sizeof d);
    printf("lo bound to fec0::2: %s\n", r < 0 ? en(errno) : "ok");
    d.sin6_addr = a6("::1");
    r = sendto(s, "x", 1, 0, (struct sockaddr *)&d, sizeof d);
    printf("lo bound to ::1: %s\n", r < 0 ? en(errno) : "ok");
    close(s);
}

static int udp6(int port, const char *dev, const char *addr) {
    int s = socket(AF_INET6, SOCK_DGRAM, 0);
    int one = 1;
    setsockopt(s, IPPROTO_IPV6, IPV6_RECVPKTINFO, &one, sizeof one);
    if (dev)
        setsockopt(s, SOL_SOCKET, SO_BINDTODEVICE, dev, strlen(dev) + 1);
    if (port) {
        struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
        if (addr)
            a.sin6_addr = a6(addr);
        if (bind(s, (struct sockaddr *)&a, sizeof a)) {
            printf("bind6 %d %s: %s\n", port, dev ? dev : "-", en(errno));
            close(s);
            return -1;
        }
    }
    return s;
}

static void send6(int s, const char *what, struct in6_addr *dst, int port) {
    struct sockaddr_in6 d = {.sin6_family = AF_INET6, .sin6_port = htons(port), .sin6_addr = *dst};
    int r = sendto(s, what, strlen(what), 0, (struct sockaddr *)&d, sizeof d);
    printf("send %s: %s\n", what, r < 0 ? en(errno) : "ok");
}

static void recv6(void) {
    printf("== ipv6 receive\n");
    // 自分の番地 (fec0::2 への道の送り元)
    int t = socket(AF_INET6, SOCK_DGRAM, 0);
    struct sockaddr_in6 g = {.sin6_family = AF_INET6, .sin6_port = htons(9), .sin6_addr = a6("fec0::2")};
    struct sockaddr_in6 me;
    socklen_t ml = sizeof me;
    if (connect(t, (struct sockaddr *)&g, sizeof g) || getsockname(t, (struct sockaddr *)&me, &ml)) {
        printf("own address: %s\n", en(errno));
        return;
    }
    close(t);
    struct in6_addr own = me.sin6_addr, lo6 = a6("::1");
    int a = udp6(7006, "eth0", NULL), b = udp6(7006, "lo", NULL), c = udp6(7007, NULL, "::1");
    int s = udp6(0, NULL, NULL), se = udp6(0, "eth0", NULL), sl = udp6(0, "lo", NULL);
    send6(s, "to-::1", &lo6, 7006);
    send6(s, "to-own", &own, 7006);
    send6(se, "eth0-to-::1", &lo6, 7006);
    send6(se, "eth0-to-own", &own, 7006);
    send6(sl, "lo-to-::1", &lo6, 7006);
    send6(sl, "lo-to-own", &own, 7006);
    send6(se, "eth0-to-::1-7007", &lo6, 7007);
    ms_sleep(100);
    recv_all(a, "eth0");
    recv_all(b, "lo");
    recv_all(c, "::1");
    close(a);
    close(b);
    close(c);
    close(s);
    close(se);
    close(sl);

    printf("== ipv6 tcp\n");
    int le = socket(AF_INET6, SOCK_STREAM, 0), ll = socket(AF_INET6, SOCK_STREAM, 0);
    int one = 1;
    setsockopt(le, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    setsockopt(ll, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    setsockopt(le, SOL_SOCKET, SO_BINDTODEVICE, "eth0", 5);
    setsockopt(ll, SOL_SOCKET, SO_BINDTODEVICE, "lo", 3);
    struct sockaddr_in6 la = {.sin6_family = AF_INET6, .sin6_port = htons(7008)};
    printf("listen6 eth0 bind: %s\n", bind(le, (struct sockaddr *)&la, sizeof la) ? en(errno) : "ok");
    la.sin6_port = htons(7009);
    printf("listen6 lo bind: %s\n", bind(ll, (struct sockaddr *)&la, sizeof la) ? en(errno) : "ok");
    listen(le, 8);
    listen(ll, 8);
    struct {
        const char *what, *dev;
        struct in6_addr *dst;
        int port;
    } cs[] = {
        {"eth0 listener via ::1", NULL, &lo6, 7008},     {"eth0 listener via own", NULL, &own, 7008},
        {"eth0 client to eth0 listener", "eth0", &own, 7008}, {"lo listener via ::1", NULL, &lo6, 7009},
        {"lo listener via own", NULL, &own, 7009},       {"lo client to own", "lo", &own, 7009},
    };
    for (unsigned i = 0; i < sizeof cs / sizeof cs[0]; i++) {
        int c = socket(AF_INET6, SOCK_STREAM, 0);
        if (cs[i].dev)
            setsockopt(c, SOL_SOCKET, SO_BINDTODEVICE, cs[i].dev, strlen(cs[i].dev) + 1);
        struct sockaddr_in6 d = {.sin6_family = AF_INET6, .sin6_port = htons(cs[i].port), .sin6_addr = *cs[i].dst};
        int r = connect(c, (struct sockaddr *)&d, sizeof d);
        printf("tcp6 %s: %s\n", cs[i].what, r ? en(errno) : "ok");
        close(c);
    }
    close(le);
    close(ll);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (!wait_slaac())
        printf("no SLAAC address on eth0\n");
    opts();
    ifopts();
    binds();
    tcp();
    v6();
    recv6();
    return 0;
}
