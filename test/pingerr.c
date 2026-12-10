// ping のソケット (SOCK_DGRAM + IPPROTO_ICMP) と raw の ICMP / ICMPv6 のエラーの行列 (Linux の ping_err、
// raw_err と rawv6_err、ip_icmp_error と ipv6_icmp_error、ip_local_error): IP_RECVERR / IPV6_RECVERR で、raw の
// ソケットから lo に流した「たどりつけない」(中に自分の echo の要求) を受けたときのもの、大きすぎる送り
// (SO_EE_ORIGIN_LOCAL)、送るときの時刻 (SO_TIMESTAMPING の TX_SCHED と TX_SOFTWARE、OPT_ID、OPT_TSONLY)。recv と
// SO_ERROR と poll も。echo は 127.0.0.1 へ (エラーの中のあて先は 127.0.0.2)
// 出すだけのテスト: root で (test/ldiff.sh --root pingerr)
//   aios の中で: sudo ./pingerr      aarch64-linux-gnu-gcc -O2 -static -o pingerr test/pingerr.c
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

static unsigned short csum(const void *p, size_t n) {
    const unsigned char *b = p;
    uint32_t s = 0;
    for (size_t i = 0; i + 1 < n; i += 2)
        s += (b[i] << 8) | b[i + 1];
    if (n & 1)
        s += b[n - 1] << 8;
    while (s >> 16)
        s = (s & 0xffff) + (s >> 16);
    return htons(~s);
}

static int ping4(void) {
    int s = socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP);
    if (s < 0)
        printf("ping socket: errno %d\n", errno);
    return s;
}

static void setint(int s, int lvl, int opt, int v, const char *what) {
    if (setsockopt(s, lvl, opt, &v, sizeof v) < 0)
        printf("  %s: errno %d\n", what, errno);
}

// echo の要求 (id は ping のソケットならカーネルがかえる)
static void echo4(int s, const char *to, int id, int seq, int len) {
    unsigned char b[70000];
    memset(b, 0xab, sizeof b);
    struct icmphdr *h = (struct icmphdr *)b;
    h->type = ICMP_ECHO;
    h->code = 0;
    h->un.echo.id = htons(id);
    h->un.echo.sequence = htons(seq);
    h->checksum = 0;
    h->checksum = csum(b, len);
    struct sockaddr_in d = {.sin_family = AF_INET};
    inet_pton(AF_INET, to, &d.sin_addr);
    ssize_t n = sendto(s, b, len, 0, (struct sockaddr *)&d, sizeof d);
    printf("  send %s %d: %zd", to, len, n);
    if (n < 0)
        printf(" errno %d", errno);
    printf("\n");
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

// raw の ICMP で 127.0.0.1 へ「たどりつけない」(type 3 code) を: 中は 127.0.0.1 から inner への proto の IP の頭と
// 8 バイト (echo の要求 id)
static void unreach4(int r, int code, const char *inner, int proto, int id, uint32_t info) {
    unsigned char b[8 + 20 + 8];
    memset(b, 0, sizeof b);
    b[0] = 3;
    b[1] = code;
    b[6] = info >> 8;
    b[7] = info;
    unsigned char *ip = b + 8;
    ip[0] = 0x45;
    ip[2] = 0;
    ip[3] = 28 + 8;
    ip[8] = 64;
    ip[9] = proto;
    inet_pton(AF_INET, "127.0.0.1", ip + 12);
    inet_pton(AF_INET, inner, ip + 16);
    unsigned short ic = csum(ip, 20);
    memcpy(ip + 10, &ic, 2);
    unsigned char *e = ip + 20;
    e[0] = ICMP_ECHO;
    e[4] = id >> 8;
    e[5] = id;
    e[7] = 1;
    unsigned short c = csum(b, sizeof b);
    memcpy(b + 2, &c, 2);
    struct sockaddr_in d = {.sin_family = AF_INET};
    inet_pton(AF_INET, "127.0.0.1", &d.sin_addr);
    if (sendto(r, b, sizeof b, 0, (struct sockaddr *)&d, sizeof d) < 0)
        printf("  unreach send: errno %d\n", errno);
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

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    int g = open("/proc/sys/net/ipv4/ping_group_range", O_WRONLY);
    if (g >= 0) {
        ssize_t w = write(g, "0 2147483647", 12);
        (void)w;
        close(g);
    }
    int r4 = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP), r6 = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    if (r4 < 0 || r6 < 0) {
        printf("raw socket: errno %d\n", errno);
        return 1;
    }
    int s, id;

    printf("ping unreach no recverr\n");
    s = ping4();
    echo4(s, "127.0.0.1", 0, 1, 16);
    id = port_of(s);
    drain(s);
    unreach4(r4, ICMP_HOST_UNREACH, "127.0.0.2", IPPROTO_ICMP, id, 0);
    usleep(50000);
    state(s);
    errq(s);
    drain(s);
    close(s);

    printf("ping unreach recverr\n");
    s = ping4();
    setint(s, SOL_IP, IP_RECVERR, 1, "IP_RECVERR");
    echo4(s, "127.0.0.1", 0, 1, 16);
    id = port_of(s);
    drain(s);
    unreach4(r4, ICMP_HOST_UNREACH, "127.0.0.2", IPPROTO_ICMP, id, 0);
    unreach4(r4, ICMP_FRAG_NEEDED, "127.0.0.2", IPPROTO_ICMP, id, 1200);
    unreach4(r4, ICMP_HOST_UNREACH, "127.0.0.2", IPPROTO_ICMP, id + 1, 0);
    usleep(50000);
    state(s);
    errq(s);
    state(s);
    drain(s);
    close(s);

    printf("ping connected unreach recverr\n");
    s = ping4();
    setint(s, SOL_IP, IP_RECVERR, 1, "IP_RECVERR");
    {
        struct sockaddr_in d = {.sin_family = AF_INET};
        inet_pton(AF_INET, "127.0.0.1", &d.sin_addr);
        if (connect(s, (struct sockaddr *)&d, sizeof d) < 0)
            printf("  connect: errno %d\n", errno);
    }
    echo4(s, "127.0.0.1", 0, 1, 16);
    id = port_of(s);
    drain(s);
    unreach4(r4, ICMP_PORT_UNREACH, "127.0.0.2", IPPROTO_ICMP, id, 0);
    usleep(50000);
    state(s);
    drain(s);
    state(s);
    errq(s);
    close(s);

    printf("ping too big recverr\n");
    s = ping4();
    setint(s, SOL_IP, IP_RECVERR, 1, "IP_RECVERR");
    setint(s, SOL_IP, IP_MTU_DISCOVER, IP_PMTUDISC_DO, "IP_MTU_DISCOVER");
    echo4(s, "127.0.0.1", 0, 1, 65520);
    state(s);
    errq(s);
    close(s);

    printf("ping tx timestamps\n");
    s = ping4();
    setint(s, SOL_IP, IP_PKTINFO, 1, "IP_PKTINFO");
    setint(s, SOL_SOCKET, SO_TIMESTAMPING, TX_SCHED | TX_SW | SW | OPT_ID | OPT_CMSG, "SO_TIMESTAMPING");
    echo4(s, "127.0.0.1", 0, 1, 16);
    echo4(s, "127.0.0.1", 0, 2, 20);
    state(s);
    errq(s);
    drain(s);
    close(s);

    printf("ping tx tsonly\n");
    s = ping4();
    setint(s, SOL_SOCKET, SO_TIMESTAMPING, TX_SW | SW | TSONLY, "SO_TIMESTAMPING");
    echo4(s, "127.0.0.1", 0, 1, 16);
    errq(s);
    drain(s);
    close(s);

    printf("raw unreach recverr\n");
    s = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
    setint(s, SOL_IP, IP_RECVERR, 1, "IP_RECVERR");
    unreach4(r4, ICMP_HOST_UNREACH, "127.0.0.2", IPPROTO_ICMP, 77, 0);
    unreach4(r4, ICMP_HOST_UNREACH, "127.0.0.2", IPPROTO_UDP, 77, 0);
    usleep(50000);
    state(s);
    errq(s);
    drain(s);
    close(s);

    printf("raw tx timestamps\n");
    s = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
    setint(s, SOL_SOCKET, SO_TIMESTAMPING, TX_SCHED | TX_SW | SW | OPT_ID, "SO_TIMESTAMPING");
    echo4(s, "127.0.0.1", 9, 1, 16);
    echo4(s, "127.0.0.1", 9, 2, 16);
    state(s);
    errq(s);
    drain(s);
    close(s);

    printf("raw6 unreach recverr\n");
    s = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    setint(s, SOL_IPV6, IPV6_RECVERR, 1, "IPV6_RECVERR");
    unreach6(r6, ICMPV6_DEST_UNREACH, ICMPV6_ADDR_UNREACH, "::2", 77, 0);
    usleep(50000);
    state(s);
    errq(s);
    close(s);

    printf("raw6 tx timestamps\n");
    s = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    setint(s, SOL_SOCKET, SO_TIMESTAMPING, TX_SCHED | TX_SW | SW, "SO_TIMESTAMPING");
    echo6(s, "::1", 1, 16);
    errq(s);
    close(s);
    return 0;
}
