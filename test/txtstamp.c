// 送るときの時刻 (SO_TIMESTAMPING の TX_SCHED と TX_SOFTWARE: Linux の __dev_queue_xmit と loopback_xmit の
// __skb_tstamp_tx、ip_recv_error と ipv6_recv_error): UDP と UDP6 の lo で送ったもののエラーの行列 (MSG_ERRQUEUE) に
// 来るもの (中身の長さと頭 (MAC の頭から)、SCM_TIMESTAMPING (_NEW も)、SO_TIMESTAMP、IP_RECVERR / IPV6_RECVERR の
// sock_extended_err、OPT_ID の番号、OPT_TSONLY、OPT_CMSG の IP_PKTINFO / IPV6_PKTINFO)、送るときの SCM_TIMESTAMPING と
// SCM_TS_OPT_ID、poll の POLLERR (SO_SELECT_ERR_QUEUE なら POLLPRI も)、ふつうの recv。時刻は 0 かどうかといまに近いか
// 出すだけのテスト (test/ldiff.sh txtstamp)
//   aios の中で: ./txtstamp      aarch64-linux-gnu-gcc -O2 -static -o txtstamp test/txtstamp.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/errqueue.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#ifndef SO_TIMESTAMPING_NEW
#define SO_TIMESTAMPING_NEW 65
#endif
#ifndef SCM_TS_OPT_ID
#define SCM_TS_OPT_ID 81
#endif
#ifndef SO_SELECT_ERR_QUEUE
#define SO_SELECT_ERR_QUEUE 45
#endif
#define TX_SW (1 << 1)
#define SW (1 << 4)
#define OPT_ID (1 << 7)
#define TSONLY (1 << 11)
#define OPT_CMSG (1 << 10)
#define TX_SCHED (1 << 8)
#define TX_ACK (1 << 9)

static const char *en(int e) {
    static char b[16];
    switch (e) {
    case 0: return "ok";
    case EINVAL: return "EINVAL";
    case EAGAIN: return "EAGAIN";
    case ENOMSG: return "ENOMSG";
    }
    snprintf(b, sizeof b, "e%d", e);
    return b;
}

static int port = 7400;

// lo の受け手 (r) と、それに connect した送り手 (s)
static void pair(int v6, int *s, int *r) {
    int f = v6 ? AF_INET6 : AF_INET;
    struct sockaddr_storage ss;
    socklen_t sl;
    memset(&ss, 0, sizeof ss);
    if (v6) {
        struct sockaddr_in6 *a = (struct sockaddr_in6 *)&ss;
        a->sin6_family = AF_INET6;
        a->sin6_addr = in6addr_loopback;
        a->sin6_port = htons(port);
        sl = sizeof *a;
    } else {
        struct sockaddr_in *a = (struct sockaddr_in *)&ss;
        a->sin_family = AF_INET;
        a->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        a->sin_port = htons(port);
        sl = sizeof *a;
    }
    port++;
    *r = socket(f, SOCK_DGRAM, 0);
    *s = socket(f, SOCK_DGRAM, 0);
    if (bind(*r, (struct sockaddr *)&ss, sl) < 0 || connect(*s, (struct sockaddr *)&ss, sl) < 0)
        printf("pair %s\n", en(errno));
}

static int tsopt(int fd, int opt, int f) {
    return setsockopt(fd, SOL_SOCKET, opt, &f, sizeof f) < 0 ? errno : 0;
}

static const char *near(const struct timespec *t) {
    struct timespec n;
    clock_gettime(CLOCK_REALTIME, &n);
    if (t->tv_sec == 0 && t->tv_nsec == 0)
        return "0";
    long d = (long)(n.tv_sec - t->tv_sec);
    return d >= -5 && d <= 5 ? "now" : "far";
}

static void addr(int fam, const void *p, char *out) {
    if (fam == AF_INET)
        inet_ntop(AF_INET, &((const struct sockaddr_in *)p)->sin_addr, out, 64);
    else if (fam == AF_INET6)
        inet_ntop(AF_INET6, &((const struct sockaddr_in6 *)p)->sin6_addr, out, 64);
    else
        strcpy(out, "-");
}

// エラーの行列から 1 つ読んで出す (なければ EAGAIN を出して 0)
static int one(int fd, int v6, int cap) {
    char data[4096], ctl[512];
    struct sockaddr_storage name;
    struct iovec iov = {data, cap};
    struct msghdr m = {.msg_name = &name, .msg_namelen = sizeof name, .msg_iov = &iov, .msg_iovlen = 1};
    m.msg_control = ctl;
    m.msg_controllen = sizeof ctl;
    int n = recvmsg(fd, &m, MSG_ERRQUEUE | MSG_DONTWAIT);
    if (n < 0) {
        printf("    errq %s\n", en(errno));
        return 0;
    }
    printf("    errq %d namelen %u flags%s%s", n, m.msg_namelen, m.msg_flags & MSG_ERRQUEUE ? " errqueue" : "",
           m.msg_flags & MSG_TRUNC ? " trunc" : "");
    unsigned char *d = (unsigned char *)data;
    if (n >= 14 + 2) {
        printf(" eth %02x%02x", d[12], d[13]);
        int ip = 14, l4 = v6 ? ip + 40 : ip + 20;
        if (n >= l4 + 8) {
            int proto = v6 ? d[ip + 6] : d[ip + 9];
            printf(" proto %d dport %d len %d", proto, d[l4 + 2] << 8 | d[l4 + 3], d[l4 + 4] << 8 | d[l4 + 5]);
            if (n > l4 + 8)
                printf(" \"%.*s\"", n - l4 - 8 > 8 ? 8 : n - l4 - 8, data + l4 + 8);
        }
    }
    printf("\n");
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
        int len = (int)(c->cmsg_len - CMSG_LEN(0));
        printf("      cmsg %d/%d %d", c->cmsg_level, c->cmsg_type, len);
        if (c->cmsg_level == SOL_SOCKET && (c->cmsg_type == SO_TIMESTAMPING || c->cmsg_type == SO_TIMESTAMPING_NEW)) {
            struct timespec t[3];
            if (c->cmsg_type == SO_TIMESTAMPING)
                memcpy(t, CMSG_DATA(c), sizeof t);
            else {
                long long v[6];
                memcpy(v, CMSG_DATA(c), sizeof v);
                for (int i = 0; i < 3; i++) {
                    t[i].tv_sec = v[2 * i];
                    t[i].tv_nsec = v[2 * i + 1];
                }
            }
            printf(" ts %s %s %s", near(&t[0]), near(&t[1]), near(&t[2]));
        } else if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SO_TIMESTAMP) {
            struct timeval tv;
            memcpy(&tv, CMSG_DATA(c), sizeof tv);
            struct timespec t = {tv.tv_sec, tv.tv_usec * 1000};
            printf(" tv %s", near(&t));
        } else if ((c->cmsg_level == SOL_IP && c->cmsg_type == IP_RECVERR) ||
                   (c->cmsg_level == SOL_IPV6 && c->cmsg_type == IPV6_RECVERR)) {
            struct sock_extended_err e;
            memcpy(&e, CMSG_DATA(c), sizeof e);
            char a[64];
            const struct sockaddr *o = (const struct sockaddr *)((char *)CMSG_DATA(c) + sizeof e);
            addr(o->sa_family, o, a);
            printf(" %s origin %u type %u code %u pad %u info %u data %u offender %u %s", en(e.ee_errno), e.ee_origin,
                   e.ee_type, e.ee_code, e.ee_pad, e.ee_info, e.ee_data, o->sa_family, a);
        } else if (c->cmsg_level == SOL_IP && c->cmsg_type == IP_PKTINFO) {
            struct in_pktinfo p;
            memcpy(&p, CMSG_DATA(c), sizeof p);
            char a[64], b[64];
            inet_ntop(AF_INET, &p.ipi_spec_dst, a, sizeof a);
            inet_ntop(AF_INET, &p.ipi_addr, b, sizeof b);
            printf(" ifindex %d spec_dst %s addr %s", p.ipi_ifindex, a, b);
        } else if (c->cmsg_level == SOL_IPV6 && c->cmsg_type == IPV6_PKTINFO) {
            struct in6_pktinfo p;
            memcpy(&p, CMSG_DATA(c), sizeof p);
            char a[64];
            inet_ntop(AF_INET6, &p.ipi6_addr, a, sizeof a);
            printf(" ifindex %d addr %s", p.ipi6_ifindex, a);
        }
        printf("\n");
    }
    return 1;
}

static void drain(int fd, int v6) {
    while (one(fd, v6, 4096))
        ;
}

static void sendn(int s, const char *p, int n) {
    if (send(s, p, n, 0) != n)
        printf("    send %s\n", en(errno));
}

// 送るときの付帯データ (SOL_SOCKET の type と int の値) をつけて送る
static void sendc(int s, int type, int v) {
    char ctl[CMSG_SPACE(4)] = {0};
    struct iovec iov = {"abc", 3};
    struct msghdr m = {.msg_iov = &iov, .msg_iovlen = 1, .msg_control = ctl, .msg_controllen = sizeof ctl};
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = type;
    c->cmsg_len = CMSG_LEN(4);
    memcpy(CMSG_DATA(c), &v, 4);
    if (sendmsg(s, &m, 0) != 3)
        printf("    sendmsg %s\n", en(errno));
}

// SO_TIMESTAMPING (opt) を f にして "abc" を送り、エラーの行列を読む
static void tcase(const char *what, int v6, int opt, int f) {
    int s, r;
    pair(v6, &s, &r);
    printf("%s %s: set %s\n", v6 ? "udp6" : "udp ", what, en(tsopt(s, opt, f)));
    sendn(s, "abc", 3);
    drain(s, v6);
    close(s);
    close(r);
}

static void cases(int v6) {
    const char *u = v6 ? "udp6" : "udp ";
    tcase("sw", v6, SO_TIMESTAMPING, TX_SW | SW);
    tcase("sched+sw", v6, SO_TIMESTAMPING, TX_SCHED | TX_SW | SW);
    tcase("sched", v6, SO_TIMESTAMPING, TX_SCHED | SW);
    tcase("ack (udp: none)", v6, SO_TIMESTAMPING, TX_ACK | SW);
    tcase("sw no report", v6, SO_TIMESTAMPING, TX_SW);
    tcase("sw tsonly", v6, SO_TIMESTAMPING, TX_SW | SW | TSONLY);
    tcase("sw new", v6, SO_TIMESTAMPING_NEW, TX_SW | SW);
    tcase("sw cmsg", v6, SO_TIMESTAMPING, TX_SW | SW | OPT_CMSG);
    tcase("sw cmsg tsonly", v6, SO_TIMESTAMPING, TX_SW | SW | OPT_CMSG | TSONLY);
    tcase("report only", v6, SO_TIMESTAMPING, SW);
    int s, r, one_ = 1;
    // OPT_CMSG と PKTINFO
    pair(v6, &s, &r);
    if (v6)
        setsockopt(s, SOL_IPV6, IPV6_RECVPKTINFO, &one_, sizeof one_);
    else
        setsockopt(s, SOL_IP, IP_PKTINFO, &one_, sizeof one_);
    printf("%s sw cmsg pktinfo: set %s\n", u, en(tsopt(s, SO_TIMESTAMPING, TX_SW | SW | OPT_CMSG)));
    sendn(s, "abc", 3);
    drain(s, v6);
    close(s);
    close(r);
    // SO_TIMESTAMP も
    pair(v6, &s, &r);
    setsockopt(s, SOL_SOCKET, SO_TIMESTAMP, &one_, sizeof one_);
    printf("%s sw + so_timestamp: set %s\n", u, en(tsopt(s, SO_TIMESTAMPING, TX_SW | SW)));
    sendn(s, "abc", 3);
    drain(s, v6);
    close(s);
    close(r);
    // OPT_ID: 送るごとに 0, 1, 2。同じものをまたつけても続き、はずしてつけると 0 から
    pair(v6, &s, &r);
    printf("%s id: set %s\n", u, en(tsopt(s, SO_TIMESTAMPING, TX_SW | SW | OPT_ID | TSONLY)));
    sendn(s, "a", 1);
    sendn(s, "b", 1);
    sendn(s, "c", 1);
    drain(s, v6);
    printf("%s id again: set %s\n", u, en(tsopt(s, SO_TIMESTAMPING, TX_SW | SW | OPT_ID | TSONLY)));
    sendn(s, "d", 1);
    drain(s, v6);
    tsopt(s, SO_TIMESTAMPING, 0);
    printf("%s id reset: set %s\n", u, en(tsopt(s, SO_TIMESTAMPING, TX_SW | SW | OPT_ID | TSONLY)));
    sendn(s, "e", 1);
    drain(s, v6);
    // SCM_TS_OPT_ID はその番号で、数は進めない
    printf("%s scm_ts_opt_id 42\n", u);
    sendc(s, SCM_TS_OPT_ID, 42);
    sendn(s, "f", 1);
    drain(s, v6);
    close(s);
    close(r);
    // 送るときの SCM_TIMESTAMPING: その 1 つだけ
    pair(v6, &s, &r);
    printf("%s scm_timestamping: set %s\n", u, en(tsopt(s, SO_TIMESTAMPING, SW)));
    sendc(s, SO_TIMESTAMPING, TX_SW);
    sendn(s, "xyz", 3);
    drain(s, v6);
    printf("%s scm_timestamping sched\n", u);
    sendc(s, SO_TIMESTAMPING, TX_SCHED);
    drain(s, v6);
    close(s);
    close(r);
    // poll、ふつうの recv、受け手、短い入れ物、いくつもためたもの
    pair(v6, &s, &r);
    tsopt(s, SO_TIMESTAMPING, TX_SW | SW | TSONLY);
    sendn(s, "abc", 3);
    struct pollfd p = {.fd = s, .events = POLLIN | POLLOUT};
    poll(&p, 1, 0);
    printf("%s poll %#x\n", u, p.revents);
    char b[16];
    int n = recv(s, b, sizeof b, MSG_DONTWAIT);
    printf("%s plain recv %s\n", u, n < 0 ? en(errno) : "data");
    int e = 0;
    socklen_t el = sizeof e;
    getsockopt(s, SOL_SOCKET, SO_ERROR, &e, &el);
    printf("%s so_error %s\n", u, en(e));
    n = recv(r, b, sizeof b, MSG_DONTWAIT);
    printf("%s receiver got %d\n", u, n);
    printf("%s receiver errq\n", u);
    one(r, v6, 4096);
    setsockopt(s, SOL_SOCKET, SO_SELECT_ERR_QUEUE, &one_, sizeof one_);
    poll(&p, 1, 0);
    printf("%s poll select_err_queue %#x\n", u, p.revents);
    drain(s, v6);
    poll(&p, 1, 0);
    printf("%s poll drained %#x\n", u, p.revents);
    tsopt(s, SO_TIMESTAMPING, TX_SW | SW);
    sendn(s, "0123456789", 10);
    printf("%s short buffer\n", u);
    one(s, v6, 20);
    sendn(s, "one", 3);
    sendn(s, "two", 3);
    sendn(s, "three", 5);
    printf("%s three sends\n", u);
    drain(s, v6);
    close(s);
    close(r);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    cases(0);
    cases(1);
    return 0;
}
