// TCP の送るときの時刻 (SO_TIMESTAMPING の TX_SCHED、TX_SOFTWARE、TX_ACK: Linux の tcp_tx_timestamp と
// __skb_tstamp_tx と tcp_ack_tstamp): lo の TCP と TCP6 で送ったもののエラーの行列 (MSG_ERRQUEUE) に来るもの
// (中身の長さ、ee_info の種類、OPT_ID の番号 (バイトの数え、OPT_ID_TCP)、OPT_TSONLY、OPT_CMSG と PKTINFO、付帯データの
// SO_TIMESTAMPING、TCP_CORK でためたもの)、CLOSE と LISTEN の TCP の OPT_ID は EINVAL
// 出すだけのテスト (test/ldiff.sh tcptxts)
//   aios の中で: ./tcptxts      aarch64-linux-gnu-gcc -O2 -static -o tcptxts test/tcptxts.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/errqueue.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define TX_SW (1 << 1)
#define SW (1 << 4)
#define OPT_ID (1 << 7)
#define TX_SCHED (1 << 8)
#define TX_ACK (1 << 9)
#define OPT_CMSG (1 << 10)
#define TSONLY (1 << 11)
#define OPT_STATS (1 << 12)
#define OPT_ID_TCP (1 << 16)
// one() で IP_PKTINFO / IPV6_RECVPKTINFO もつける (SO_TIMESTAMPING の印ではない)
#define PKTINFO (1 << 30)

static int port = 7700;

static void tpair(int v6, int *c, int *a) {
    int f = v6 ? AF_INET6 : AF_INET, one = 1;
    struct sockaddr_storage ss;
    socklen_t sl;
    memset(&ss, 0, sizeof ss);
    if (v6) {
        struct sockaddr_in6 *x = (struct sockaddr_in6 *)&ss;
        x->sin6_family = AF_INET6;
        x->sin6_addr = in6addr_loopback;
        x->sin6_port = htons(port);
        sl = sizeof *x;
    } else {
        struct sockaddr_in *x = (struct sockaddr_in *)&ss;
        x->sin_family = AF_INET;
        x->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        x->sin_port = htons(port);
        sl = sizeof *x;
    }
    port++;
    int l = socket(f, SOCK_STREAM, 0);
    setsockopt(l, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    *c = socket(f, SOCK_STREAM, 0);
    if (bind(l, (struct sockaddr *)&ss, sl) < 0 || listen(l, 4) < 0 || connect(*c, (struct sockaddr *)&ss, sl) < 0)
        printf("  pair: errno %d\n", errno);
    *a = accept(l, NULL, NULL);
    close(l);
}

static const char *tsname(int t) {
    switch (t) {
    case SCM_TSTAMP_SND: return "SND";
    case SCM_TSTAMP_SCHED: return "SCHED";
    case SCM_TSTAMP_ACK: return "ACK";
    }
    return "?";
}

static void errq(int fd) {
    for (;;) {
        char buf[256], cb[512];
        struct sockaddr_storage ss;
        struct iovec iov = {buf, sizeof buf};
        struct msghdr m = {0};
        m.msg_name = &ss;
        m.msg_namelen = sizeof ss;
        m.msg_iov = &iov;
        m.msg_iovlen = 1;
        m.msg_control = cb;
        m.msg_controllen = sizeof cb;
        ssize_t n = recvmsg(fd, &m, MSG_ERRQUEUE | MSG_DONTWAIT);
        if (n < 0) {
            printf("  errq: errno %d\n", errno);
            return;
        }
        printf("  errq %zd namelen %u flags 0x%x", n, m.msg_namelen, m.msg_flags);
        if (n >= 14)
            printf(" eth %02x%02x", (unsigned char)buf[12], (unsigned char)buf[13]);
        printf("\n");
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
            printf("    cmsg %d/%d len %zu", c->cmsg_level, c->cmsg_type, (size_t)(c->cmsg_len - CMSG_LEN(0)));
            if ((c->cmsg_level == SOL_IP && c->cmsg_type == IP_RECVERR) ||
                (c->cmsg_level == SOL_IPV6 && c->cmsg_type == IPV6_RECVERR)) {
                struct sock_extended_err e;
                memcpy(&e, CMSG_DATA(c), sizeof e);
                unsigned char *off = CMSG_DATA(c) + sizeof e;
                size_t rest = c->cmsg_len - CMSG_LEN(sizeof e);
                int nz = 0;
                for (size_t i = 0; i < rest; i++)
                    nz |= off[i];
                printf(" errno %u origin %u %s data %u offender %s", e.ee_errno, e.ee_origin, tsname(e.ee_info), e.ee_data,
                       rest ? (nz ? "set" : "zero") : "none");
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

static void drain(int r) {
    char b[4096];
    ssize_t n;
    int tot = 0;
    while ((n = recv(r, b, sizeof b, MSG_DONTWAIT)) > 0)
        tot += n;
    printf("  receiver got %d\n", tot);
}

static void one(int v6, const char *name, int flags, const char **msgs, int nmsg) {
    int c, a, one = 1;
    printf("%s %s\n", v6 ? "v6" : "v4", name);
    tpair(v6, &c, &a);
    setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    if (flags & PKTINFO) {
        flags &= ~PKTINFO;
        if (v6)
            setsockopt(c, SOL_IPV6, IPV6_RECVPKTINFO, &one, sizeof one);
        else
            setsockopt(c, SOL_IP, IP_PKTINFO, &one, sizeof one);
    }
    if (setsockopt(c, SOL_SOCKET, SO_TIMESTAMPING, &flags, sizeof flags) < 0)
        printf("  SO_TIMESTAMPING: errno %d\n", errno);
    for (int i = 0; i < nmsg; i++) {
        printf("  send \"%s\": %zd\n", msgs[i], send(c, msgs[i], strlen(msgs[i]), 0));
        usleep(50000);
    }
    struct pollfd p = {c, POLLIN | POLLOUT, 0};
    printf("  poll %d revents 0x%x\n", poll(&p, 1, 0), p.revents);
    errq(c);
    drain(a);
    close(c);
    close(a);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    const char *hello[] = {"hello"};
    const char *two[] = {"hello", "abc"};
    for (int v6 = 0; v6 < 2; v6++) {
        one(v6, "sw", TX_SW | SW, hello, 1);
        one(v6, "sched sw ack id tsonly", TX_SCHED | TX_SW | TX_ACK | SW | OPT_ID | TSONLY, two, 2);
        one(v6, "sw id", TX_SW | SW | OPT_ID, two, 2);
        one(v6, "ack id tsonly", TX_ACK | SW | OPT_ID | TSONLY, two, 2);
        one(v6, "sw cmsg", TX_SW | SW | OPT_CMSG, hello, 1);
        one(v6, "ack id", TX_ACK | SW | OPT_ID, hello, 1);
        one(v6, "sched ack cmsg pktinfo", TX_SCHED | TX_ACK | SW | OPT_CMSG | PKTINFO, hello, 1);
        one(v6, "no report", TX_SW | TX_ACK, hello, 1);
    }

    // OPT_ID は CLOSE と LISTEN の TCP にはつけられない
    {
        int f = SW | OPT_ID, t = socket(AF_INET, SOCK_STREAM, 0);
        printf("closed tcp OPT_ID %d errno %d\n", setsockopt(t, SOL_SOCKET, SO_TIMESTAMPING, &f, sizeof f), errno);
        int g = SW;
        errno = 0;
        printf("closed tcp SW %d errno %d\n", setsockopt(t, SOL_SOCKET, SO_TIMESTAMPING, &g, sizeof g), errno);
        struct sockaddr_in x = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
        bind(t, (struct sockaddr *)&x, sizeof x);
        listen(t, 1);
        errno = 0;
        printf("listen tcp OPT_ID %d errno %d\n", setsockopt(t, SOL_SOCKET, SO_TIMESTAMPING, &f, sizeof f), errno);
        close(t);
        t = socket(AF_INET, SOCK_DGRAM, 0);
        errno = 0;
        printf("udp OPT_ID %d errno %d\n", setsockopt(t, SOL_SOCKET, SO_TIMESTAMPING, &f, sizeof f), errno);
        close(t);
    }

    // TCP_CORK でためたもの: 印をつけた sendmsg の最後のバイトの skb (ためたものみな) に。OPT_ID_TCP は write_seq から
    for (int idtcp = 0; idtcp < 2; idtcp++) {
        int c, a, on = 1, off = 0;
        printf("v4 cork%s\n", idtcp ? " id_tcp" : "");
        tpair(0, &c, &a);
        setsockopt(c, IPPROTO_TCP, TCP_CORK, &on, sizeof on);
        send(c, "abcd", 4, 0);
        int f = TX_SW | SW | OPT_ID | (idtcp ? OPT_ID_TCP : 0);
        setsockopt(c, SOL_SOCKET, SO_TIMESTAMPING, &f, sizeof f);
        send(c, "ef", 2, 0);
        usleep(50000);
        printf("  corked:\n");
        errq(c);
        setsockopt(c, IPPROTO_TCP, TCP_CORK, &off, sizeof off);
        usleep(50000);
        printf("  uncorked:\n");
        errq(c);
        drain(a);
        close(c);
        close(a);
    }

    // OPT_ID をあとからつける: 番号はそのときから
    int c, a, one_ = 1;
    printf("v4 id after data\n");
    tpair(0, &c, &a);
    setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &one_, sizeof one_);
    send(c, "12345678", 8, 0);
    usleep(50000);
    int f = TX_SW | SW | OPT_ID | TSONLY;
    setsockopt(c, SOL_SOCKET, SO_TIMESTAMPING, &f, sizeof f);
    send(c, "xy", 2, 0);
    usleep(50000);
    errq(c);
    drain(a);
    close(c);
    close(a);

    // 付帯データの SO_TIMESTAMPING (TCP では EINVAL ?)
    printf("v4 cmsg so_timestamping\n");
    tpair(0, &c, &a);
    f = SW | OPT_ID | TSONLY;
    setsockopt(c, SOL_SOCKET, SO_TIMESTAMPING, &f, sizeof f);
    {
        char cb[CMSG_SPACE(4)];
        struct iovec iov = {"cm", 2};
        struct msghdr m = {0};
        m.msg_iov = &iov;
        m.msg_iovlen = 1;
        m.msg_control = cb;
        m.msg_controllen = sizeof cb;
        struct cmsghdr *h = CMSG_FIRSTHDR(&m);
        h->cmsg_level = SOL_SOCKET;
        h->cmsg_type = SO_TIMESTAMPING;
        h->cmsg_len = CMSG_LEN(4);
        int tf = TX_SW;
        memcpy(CMSG_DATA(h), &tf, 4);
        ssize_t n = sendmsg(c, &m, 0);
        printf("  sendmsg %zd errno %d\n", n, n < 0 ? errno : 0);
    }
    usleep(50000);
    errq(c);
    drain(a);
    close(c);
    close(a);
    return 0;
}
