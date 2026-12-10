// ping6 のソケット (SOCK_DGRAM + IPPROTO_ICMPV6: Linux の net/ipv6/ping.c と net/ipv4/ping.c の共通のところ): 作る、
// bind の決まり (長さ、family、番地、ident の重なり)、getsockname と getpeername、echo の要求の送り (たしかめの順と
// errno)、::1 からの答え (名前と中身、MSG_TRUNC)、connect、ICMPv6 のエラー (IPV6_RECVERR、SO_ERROR、poll、hard の
// もの)、送るときの時刻。ident はカーネルがえらぶので数は見せない
// 出すだけのテスト: root で (test/ldiff.sh --root ping6)
//   aios の中で: sudo ./ping6      aarch64-linux-gnu-gcc -O2 -static -o ping6 test/ping6.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/errqueue.h>
#include <linux/icmp.h>
#include <linux/icmpv6.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#define TX_SW (1 << 1)
#define SW (1 << 4)
#define OPT_ID (1 << 7)
#define TX_SCHED (1 << 8)
#define OPT_CMSG (1 << 10)
#define TSONLY (1 << 11)

static const char *tsname(int t) {
    switch (t) {
    case SCM_TSTAMP_SND: return "SND";
    case SCM_TSTAMP_SCHED: return "SCHED";
    case SCM_TSTAMP_ACK: return "ACK";
    }
    return "?";
}

static void hex(const unsigned char *b, size_t n) {
    for (size_t i = 0; i < n; i++)
        printf("%02x", b[i]);
}

// エラーの行列を空になるまで読む (名前、中身の頭、付帯データ)
static void errq(int fd) {
    usleep(50000);
    for (;;) {
        unsigned char buf[256], cb[512];
        struct sockaddr_in6 name;
        memset(&name, 0, sizeof name);
        struct iovec iov = {buf, sizeof buf};
        struct msghdr m = {0};
        m.msg_name = &name;
        m.msg_namelen = sizeof name;
        m.msg_iov = &iov;
        m.msg_iovlen = 1;
        m.msg_control = cb;
        m.msg_controllen = sizeof cb;
        ssize_t n = recvmsg(fd, &m, MSG_ERRQUEUE | MSG_DONTWAIT);
        if (n < 0) {
            printf("  errq: errno %d\n", errno);
            return;
        }
        printf("  errq %zd flags %#x namelen %u", n, m.msg_flags, m.msg_namelen);
        if (m.msg_namelen >= 2) {
            printf(" fam %u", name.sin6_family);
            if (name.sin6_family == AF_INET) {
                struct sockaddr_in *a = (struct sockaddr_in *)&name;
                char s[32];
                printf(" %s port %u", inet_ntop(AF_INET, &a->sin_addr, s, sizeof s), ntohs(a->sin_port));
            } else if (name.sin6_family == AF_INET6) {
                char s[64];
                printf(" %s port %u", inet_ntop(AF_INET6, &name.sin6_addr, s, sizeof s), ntohs(name.sin6_port));
            }
        }
        // echo の要求の id (ping のソケットはカーネルがえらぶ) は見せない
        if (n >= 8 && (buf[0] == ICMP_ECHO || buf[0] == ICMPV6_ECHO_REQUEST))
            buf[4] = buf[5] = 0;
        printf(" head ");
        hex(buf, n < 12 ? (size_t)n : 12);
        printf("\n");
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
            printf("    cmsg %d/%d len %zu", c->cmsg_level, c->cmsg_type, (size_t)(c->cmsg_len - CMSG_LEN(0)));
            if ((c->cmsg_level == SOL_IP && c->cmsg_type == IP_RECVERR) ||
                (c->cmsg_level == SOL_IPV6 && c->cmsg_type == IPV6_RECVERR)) {
                struct sock_extended_err e;
                memcpy(&e, CMSG_DATA(c), sizeof e);
                unsigned char *off = CMSG_DATA(c) + sizeof e;
                size_t rest = c->cmsg_len - CMSG_LEN(sizeof e);
                printf(" errno %u origin %u type %u code %u info %u data %u", e.ee_errno, e.ee_origin, e.ee_type,
                       e.ee_code, e.ee_info, e.ee_data);
                if (e.ee_origin == SO_EE_ORIGIN_TIMESTAMPING)
                    printf(" %s", tsname(e.ee_info));
                if (rest >= 2) {
                    unsigned short fam;
                    memcpy(&fam, off, 2);
                    char s[64] = "-";
                    if (fam == AF_INET)
                        inet_ntop(AF_INET, off + 4, s, sizeof s);
                    else if (fam == AF_INET6)
                        inet_ntop(AF_INET6, off + 8, s, sizeof s);
                    printf(" offender fam %u %s", fam, s);
                }
            } else if (c->cmsg_level == SOL_IP && c->cmsg_type == IP_PKTINFO) {
                struct in_pktinfo p;
                memcpy(&p, CMSG_DATA(c), sizeof p);
                printf(" if %d", p.ipi_ifindex);
            } else if (c->cmsg_level == SOL_IPV6 && c->cmsg_type == IPV6_PKTINFO) {
                struct in6_pktinfo p;
                memcpy(&p, CMSG_DATA(c), sizeof p);
                printf(" if %d", p.ipi6_ifindex);
            }
            printf("\n");
        }
    }
}

// SO_ERROR と poll の events と、ふつうの recv (待たずに)
static void state(int fd) {
    struct pollfd p = {fd, POLLIN | POLLOUT, 0};
    poll(&p, 1, 0);
    int e = 0;
    socklen_t l = sizeof e;
    getsockopt(fd, SOL_SOCKET, SO_ERROR, &e, &l);
    printf("  poll %#x so_error %d\n", p.revents, e);
}

static void drain(int fd) {
    char b[256];
    for (;;) {
        ssize_t n = recv(fd, b, sizeof b, MSG_DONTWAIT);
        if (n < 0) {
            printf("  recv: errno %d\n", errno);
            return;
        }
        printf("  recv %zd type %u\n", n, (unsigned char)b[0]);
    }
}

static void setint(int s, int lvl, int opt, int v, const char *what) {
    if (setsockopt(s, lvl, opt, &v, sizeof v) < 0)
        printf("  %s: errno %d\n", what, errno);
}

static void echo6(int s, const char *to, int seq, int len) {
    unsigned char b[70000];
    memset(b, 0xab, sizeof b);
    struct icmp6hdr *h = (struct icmp6hdr *)b;
    h->icmp6_type = ICMPV6_ECHO_REQUEST;
    h->icmp6_code = 0;
    h->icmp6_identifier = 0;
    h->icmp6_sequence = htons(seq);
    h->icmp6_cksum = 0;
    struct sockaddr_in6 d = {.sin6_family = AF_INET6};
    inet_pton(AF_INET6, to, &d.sin6_addr);
    ssize_t n = sendto(s, b, len, 0, (struct sockaddr *)&d, sizeof d);
    printf("  send %s %d: %zd", to, len, n);
    if (n < 0)
        printf(" errno %d", errno);
    printf("\n");
}

static int port_of(int s) {
    struct sockaddr_in6 a;
    socklen_t l = sizeof a;
    getsockname(s, (struct sockaddr *)&a, &l);
    return ntohs(a.sin6_port);
}

// raw の ICMPv6 で ::1 へ「たどりつけない」(type 1 code) を: 中は ::1 から inner への echo の要求
static void unreach6(int r, int type, int code, const char *inner, int id, uint32_t info) {
    unsigned char b[8 + 40 + 8];
    memset(b, 0, sizeof b);
    b[0] = type;
    b[1] = code;
    b[4] = info >> 24;
    b[5] = info >> 16;
    b[6] = info >> 8;
    b[7] = info;
    unsigned char *ip = b + 8;
    ip[0] = 0x60;
    ip[5] = 8;
    ip[6] = 58;
    ip[7] = 64;
    inet_pton(AF_INET6, "::1", ip + 8);
    inet_pton(AF_INET6, inner, ip + 24);
    unsigned char *e = ip + 40;
    e[0] = ICMPV6_ECHO_REQUEST;
    e[4] = id >> 8;
    e[5] = id;
    e[7] = 1;
    struct sockaddr_in6 d = {.sin6_family = AF_INET6};
    inet_pton(AF_INET6, "::1", &d.sin6_addr);
    if (sendto(r, b, sizeof b, 0, (struct sockaddr *)&d, sizeof d) < 0)
        printf("  unreach6 send: errno %d\n", errno);
}

static int ping6(void) {
    int s = socket(AF_INET6, SOCK_DGRAM, IPPROTO_ICMPV6);
    if (s < 0)
        printf("ping6 socket: errno %d\n", errno);
    return s;
}

static void sa6(struct sockaddr_in6 *a, const char *ip, int port, unsigned scope) {
    memset(a, 0, sizeof *a);
    a->sin6_family = AF_INET6;
    a->sin6_port = htons(port);
    a->sin6_scope_id = scope;
    inet_pton(AF_INET6, ip, &a->sin6_addr);
}

// 名前 (ident が 0 でなければ "id" と出す)
static void show(const char *what, struct sockaddr_in6 *a, socklen_t l) {
    char s[64];
    printf("%s len %u fam %u %s port %s flow %u scope %u", what, l, a->sin6_family,
           inet_ntop(AF_INET6, &a->sin6_addr, s, sizeof s), a->sin6_port ? "id" : "0", a->sin6_flowinfo, a->sin6_scope_id);
}

static void names(int s) {
    struct sockaddr_in6 a;
    socklen_t l = sizeof a;
    memset(&a, 0, sizeof a);
    printf("  ");
    if (getsockname(s, (struct sockaddr *)&a, &l) < 0)
        printf("sockname errno %d", errno);
    else
        show("sockname", &a, l);
    memset(&a, 0, sizeof a);
    l = sizeof a;
    printf(", ");
    if (getpeername(s, (struct sockaddr *)&a, &l) < 0)
        printf("peername errno %d", errno);
    else
        show("peername", &a, l);
    printf("\n");
}

static void bind6(int s, const char *ip, int port, unsigned scope, socklen_t len, const char *what) {
    struct sockaddr_in6 a;
    sa6(&a, ip, port, scope);
    int r = bind(s, (struct sockaddr *)&a, len);
    printf("  bind %s: %s", what, r < 0 ? "errno " : "ok");
    if (r < 0)
        printf("%d", errno);
    printf("\n");
}

static void bind_one(const char *ip, int port, unsigned scope, socklen_t len, const char *what) {
    int s = ping6();
    bind6(s, ip, port, scope, len, what);
    close(s);
}

// echo の要求をいろいろな形で (msg の名前の長さ、type、code、長さ、flags)
static void sendx(int s, const char *to, int namelen, int fam, int type, int code, int len, int flags, const char *what) {
    static unsigned char b[70000];
    memset(b, 0xab, sizeof b);
    struct icmp6hdr *h = (struct icmp6hdr *)b;
    h->icmp6_type = type;
    h->icmp6_code = code;
    h->icmp6_identifier = 0;
    h->icmp6_sequence = htons(1);
    h->icmp6_cksum = 0;
    struct sockaddr_in6 d;
    sa6(&d, to ? to : "::", 0, 0);
    d.sin6_family = fam;
    ssize_t n = sendto(s, b, len, flags, to ? (struct sockaddr *)&d : NULL, to ? namelen : 0);
    printf("  send %s: %zd", what, n);
    if (n < 0)
        printf(" errno %d", errno);
    printf("\n");
}

// 答えを 1 つ (名前と中身)
static void reply(int s, int id, size_t cap) {
    usleep(20000);
    unsigned char b[256];
    struct sockaddr_in6 a;
    memset(&a, 0xee, sizeof a);
    struct iovec iov = {b, cap};
    struct msghdr m = {0};
    m.msg_name = &a;
    m.msg_namelen = sizeof a;
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    ssize_t n = recvmsg(s, &m, MSG_DONTWAIT);
    if (n < 0) {
        printf("  reply: errno %d\n", errno);
        return;
    }
    printf("  reply %zd flags %#x ", n, m.msg_flags);
    show("from", &a, m.msg_namelen);
    printf(" type %u code %u id %s seq %u", b[0], b[1], (b[4] << 8 | b[5]) == id ? "same" : "other", b[6] << 8 | b[7]);
    if (n > 8)
        printf(" data %02x", b[8]);
    printf("\n");
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    int g = open("/proc/sys/net/ipv4/ping_group_range", O_WRONLY);
    if (g >= 0) {
        ssize_t w = write(g, "0 2147483647", 12);
        (void)w;
        close(g);
    }
    int r6 = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    if (r6 < 0) {
        printf("raw socket: errno %d\n", errno);
        return 1;
    }
    int s, s2, id;

    printf("create\n");
    s = ping6();
    {
        int v;
        socklen_t l = sizeof v;
        int opts[] = {SO_TYPE, SO_PROTOCOL, SO_DOMAIN};
        for (int i = 0; i < 3; i++) {
            l = sizeof v;
            v = -1;
            if (getsockopt(s, SOL_SOCKET, opts[i], &v, &l) < 0)
                printf("  opt %d: errno %d\n", opts[i], errno);
            else
                printf("  opt %d: %d\n", opts[i], v);
        }
        l = sizeof v;
        if (getsockopt(s, SOL_IPV6, IPV6_UNICAST_HOPS, &v, &l) < 0)
            printf("  hops: errno %d\n", errno);
        else
            printf("  hops: %d\n", v);
    }
    names(s);
    close(s);

    printf("bind\n");
    bind_one("::1", 0, 0, 24, "len 24");
    {
        s = ping6();
        struct sockaddr_in6 a;
        sa6(&a, "::1", 0, 0);
        a.sin6_family = AF_INET;
        printf("  bind AF_INET: %d errno %d\n", bind(s, (struct sockaddr *)&a, sizeof a), errno);
        close(s);
    }
    bind_one("ff02::1", 0, 0, 28, "ff02::1");
    bind_one("::ffff:127.0.0.1", 0, 0, 28, "mapped");
    bind_one("fe80::1", 0, 0, 28, "fe80::1 no scope");
    bind_one("fe80::1", 0, 99, 28, "fe80::1 scope 99");
    bind_one("fe80::1", 0, 1, 28, "fe80::1 scope 1");
    bind_one("2001:db8::1", 0, 0, 28, "2001:db8::1");
    s = ping6();
    bind6(s, "::1", 0, 0, 28, "::1 port 0");
    names(s);
    bind6(s, "::1", 0, 0, 28, "again");
    close(s);
    s = ping6();
    bind6(s, "::", 4242, 0, 28, ":: port 4242");
    names(s);
    s2 = ping6();
    bind6(s2, "::1", 4242, 0, 28, "::1 port 4242 again");
    close(s2);
    close(s);

    printf("send checks\n");
    s = ping6();
    sendx(s, NULL, 0, AF_INET6, ICMPV6_ECHO_REQUEST, 0, 16, 0, "no name");
    sendx(s, "::1", 28, AF_INET6, ICMPV6_ECHO_REQUEST, 0, 4, 0, "len 4");
    sendx(s, "::1", 28, AF_INET6, ICMPV6_ECHO_REPLY, 0, 16, 0, "type 129");
    sendx(s, "::1", 28, AF_INET6, ICMPV6_ECHO_REQUEST, 1, 16, 0, "code 1");
    sendx(s, "::1", 24, AF_INET6, ICMPV6_ECHO_REQUEST, 0, 16, 0, "namelen 24");
    sendx(s, "::1", 28, AF_INET, ICMPV6_ECHO_REQUEST, 0, 16, 0, "AF_INET");
    sendx(s, "fe80::1", 28, AF_INET6, ICMPV6_ECHO_REQUEST, 0, 16, 0, "fe80::1 no scope");
    sendx(s, "::ffff:127.0.0.1", 28, AF_INET6, ICMPV6_ECHO_REQUEST, 0, 16, 0, "mapped");
    sendx(s, "::1", 28, AF_INET6, ICMPV6_ECHO_REQUEST, 0, 16, MSG_OOB, "MSG_OOB");
    sendx(s, "::1", 28, AF_INET6, ICMPV6_ECHO_REQUEST, 0, 65536, 0, "len 65536");
    sendx(s, NULL, 0, AF_INET6, ICMPV6_ECHO_REQUEST, 0, 65536, 0, "len 65536 no name");
    names(s);
    close(s);

    printf("echo ::1\n");
    s = ping6();
    sendx(s, "::1", 28, AF_INET6, ICMPV6_ECHO_REQUEST, 0, 16, 0, "16");
    names(s);
    id = port_of(s);
    reply(s, id, 256);
    sendx(s, "::1", 28, AF_INET6, ICMPV6_ECHO_REQUEST, 0, 24, 0, "24");
    reply(s, id, 10);
    reply(s, id, 256);
    state(s);
    close(s);

    printf("connect\n");
    s = ping6();
    {
        struct sockaddr_in6 a;
        sa6(&a, "::1", 0, 0);
        printf("  connect len 20: %d errno %d\n", connect(s, (struct sockaddr *)&a, 20), errno);
        a.sin6_family = AF_INET;
        printf("  connect AF_INET: %d errno %d\n", connect(s, (struct sockaddr *)&a, sizeof a), errno);
        a.sin6_family = AF_INET6;
        printf("  connect ::1: %d\n", connect(s, (struct sockaddr *)&a, sizeof a));
        names(s);
        sendx(s, NULL, 0, AF_INET6, ICMPV6_ECHO_REQUEST, 0, 16, 0, "no name");
        reply(s, port_of(s), 256);
        struct sockaddr un = {.sa_family = AF_UNSPEC};
        printf("  connect AF_UNSPEC: %d\n", connect(s, &un, sizeof un));
        names(s);
    }
    close(s);

    printf("ping6 unreach no recverr\n");
    s = ping6();
    echo6(s, "::1", 1, 16);
    id = port_of(s);
    drain(s);
    unreach6(r6, ICMPV6_DEST_UNREACH, ICMPV6_ADDR_UNREACH, "::2", id, 0);
    usleep(50000);
    state(s);
    errq(s);
    drain(s);
    close(s);

    printf("ping6 unreach recverr\n");
    s = ping6();
    setint(s, SOL_IPV6, IPV6_RECVERR, 1, "IPV6_RECVERR");
    echo6(s, "::1", 1, 16);
    id = port_of(s);
    drain(s);
    unreach6(r6, ICMPV6_DEST_UNREACH, ICMPV6_ADDR_UNREACH, "::2", id, 0);
    unreach6(r6, ICMPV6_PKT_TOOBIG, 0, "::2", id, 1280);
    unreach6(r6, ICMPV6_TIME_EXCEED, 0, "::2", id, 0);
    unreach6(r6, ICMPV6_PARAMPROB, 0, "::2", id, 6);
    unreach6(r6, ICMPV6_DEST_UNREACH, ICMPV6_ADDR_UNREACH, "::2", id + 1, 0);
    usleep(50000);
    state(s);
    errq(s);
    state(s);
    drain(s);
    close(s);

    printf("ping6 connected port unreach\n");
    s = ping6();
    {
        struct sockaddr_in6 a;
        sa6(&a, "::1", 0, 0);
        if (connect(s, (struct sockaddr *)&a, sizeof a) < 0)
            printf("  connect: errno %d\n", errno);
    }
    echo6(s, "::1", 1, 16);
    id = port_of(s);
    drain(s);
    unreach6(r6, ICMPV6_DEST_UNREACH, ICMPV6_PORT_UNREACH, "::2", id, 0);
    usleep(50000);
    state(s);
    drain(s);
    state(s);
    close(s);

    printf("ping6 connected too big pmtudisc do\n");
    s = ping6();
    setint(s, SOL_IPV6, IPV6_MTU_DISCOVER, IPV6_PMTUDISC_DO, "IPV6_MTU_DISCOVER");
    {
        struct sockaddr_in6 a;
        sa6(&a, "::1", 0, 0);
        if (connect(s, (struct sockaddr *)&a, sizeof a) < 0)
            printf("  connect: errno %d\n", errno);
    }
    echo6(s, "::1", 1, 16);
    id = port_of(s);
    drain(s);
    unreach6(r6, ICMPV6_PKT_TOOBIG, 0, "::2", id, 1280);
    usleep(50000);
    state(s);
    unreach6(r6, ICMPV6_PARAMPROB, 0, "::2", id, 6);
    usleep(50000);
    drain(s);
    state(s);
    close(s);

    printf("ping6 tx timestamps\n");
    s = ping6();
    setint(s, SOL_IPV6, IPV6_RECVPKTINFO, 1, "IPV6_RECVPKTINFO");
    setint(s, SOL_SOCKET, SO_TIMESTAMPING, TX_SCHED | TX_SW | SW | OPT_ID | OPT_CMSG, "SO_TIMESTAMPING");
    echo6(s, "::1", 1, 16);
    echo6(s, "::1", 2, 20);
    state(s);
    errq(s);
    drain(s);
    close(s);

    printf("ping6 tx tsonly\n");
    s = ping6();
    setint(s, SOL_SOCKET, SO_TIMESTAMPING, TX_SW | SW | TSONLY, "SO_TIMESTAMPING");
    echo6(s, "::1", 1, 16);
    errq(s);
    drain(s);
    close(s);

    printf("ping4 and ping6 ident\n");
    s = ping6();
    bind6(s, "::", 4243, 0, 28, "ping6 :: port 4243");
    s2 = socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP);
    {
        struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(4243)};
        printf("  bind ping4 port 4243: %d errno %d\n", bind(s2, (struct sockaddr *)&a, sizeof a), errno);
    }
    close(s2);
    close(s);
    return 0;
}
