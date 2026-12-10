// 外 (eth0) の TCP の送るときの時刻 (SO_TIMESTAMPING の TX_SCHED、TX_SOFTWARE、TX_ACK: Linux の tcp_tx_timestamp と
// __dev_queue_xmit と virtio-net の skb_tx_timestamp と tcp_ack_tstamp): QEMU のユーザーネットワークを一回りする
// TCP (中から 10.0.2.2:P1 へつなぐと、hostfwd で外 (10.0.2.2) から中の 7001 に来る) の両はしで送ったもののエラーの
// 行列 (中身の長さ (TCP の頭の長さはオプションでちがうので中身だけ) と ethertype、ee_info の種類、OPT_ID の番号
// (バイトの数え、OPT_ID_TCP)、OPT_TSONLY、OPT_CMSG と PKTINFO、付帯データの SO_TIMESTAMPING、大きい送り)。
// P1 が 0 ならしない
// 出すだけのテスト (test/ldiff.sh --net tcptxtsnet @fwd)
//   aios の中で: ./tcptxtsnet P1      aarch64-linux-gnu-gcc -O2 -static -o tcptxtsnet test/tcptxtsnet.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/errqueue.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#define TX_SW (1 << 1)
#define SW (1 << 4)
#define OPT_ID (1 << 7)
#define TX_SCHED (1 << 8)
#define TX_ACK (1 << 9)
#define OPT_CMSG (1 << 10)
#define TSONLY (1 << 11)
#define OPT_ID_TCP (1 << 16)
// one() で IP_PKTINFO もつける (SO_TIMESTAMPING の印ではない)
#define PKTINFO (1 << 30)

static int fwd, lis;
static char big[6000];

// 中から 10.0.2.2:fwd へつないで (c)、一回りして 7001 に来たものを受ける (a)
static int pair(int *c, int *a) {
    struct sockaddr_in to = {.sin_family = AF_INET, .sin_port = htons(fwd)};
    inet_pton(AF_INET, "10.0.2.2", &to.sin_addr);
    *c = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(*c, (struct sockaddr *)&to, sizeof to) < 0) {
        printf("  connect: errno %d\n", errno);
        close(*c);
        return -1;
    }
    struct pollfd p = {lis, POLLIN, 0};
    if (poll(&p, 1, 5000) != 1) {
        printf("  accept: nothing came\n");
        close(*c);
        return -1;
    }
    struct sockaddr_in from;
    socklen_t fl = sizeof from;
    *a = accept(lis, (struct sockaddr *)&from, &fl);
    char s[32];
    inet_ntop(AF_INET, &from.sin_addr, s, sizeof s);
    printf("  accepted from %s\n", s);
    return 0;
}

static const char *tsname(int t) {
    switch (t) {
    case SCM_TSTAMP_SND: return "SND";
    case SCM_TSTAMP_SCHED: return "SCHED";
    case SCM_TSTAMP_ACK: return "ACK";
    }
    return "?";
}

// lens: 中身の長さを出す (大きい送りは、segment の分けかたが MSS とオプションでちがうので出さない)
static void errq(int fd, int lens) {
    static char buf[65536];
    for (;;) {
        char cb[512];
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
        printf("  errq namelen %u flags 0x%x", m.msg_namelen, m.msg_flags);
        unsigned char *b = (unsigned char *)buf;
        if (n >= 54 && b[12] == 8 && b[13] == 0) {
            // MAC の頭から: IP と TCP の頭をのぞいた中身
            int ihl = (b[14] & 15) * 4, doff = (b[14 + ihl + 12] >> 4) * 4;
            printf(" eth 0800");
            if (lens)
                printf(" payload %zd", n - 14 - ihl - doff);
        } else if (lens || n == 0) {
            printf(" payload %zd", n);
        } else {
            printf(" payload some");
        }
        printf("\n");
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
            printf("    cmsg %d/%d len %zu", c->cmsg_level, c->cmsg_type, (size_t)(c->cmsg_len - CMSG_LEN(0)));
            if (c->cmsg_level == SOL_IP && c->cmsg_type == IP_RECVERR) {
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
                char s1[32], s2[32];
                inet_ntop(AF_INET, &p.ipi_spec_dst, s1, sizeof s1);
                inet_ntop(AF_INET, &p.ipi_addr, s2, sizeof s2);
                printf(" if %d spec %s addr %s", p.ipi_ifindex, s1, s2);
            }
            printf("\n");
        }
    }
}

static void drain(int r) {
    char b[4096];
    ssize_t n;
    int tot = 0;
    struct pollfd p = {r, POLLIN, 0};
    while (poll(&p, 1, 300) == 1 && (n = recv(r, b, sizeof b, MSG_DONTWAIT)) > 0)
        tot += n;
    printf("  receiver got %d\n", tot);
}

static void stamp(int s, int flags) {
    int one = 1;
    if (flags & PKTINFO) {
        flags &= ~PKTINFO;
        setsockopt(s, SOL_IP, IP_PKTINFO, &one, sizeof one);
    }
    if (setsockopt(s, SOL_SOCKET, SO_TIMESTAMPING, &flags, sizeof flags) < 0)
        printf("  SO_TIMESTAMPING: errno %d\n", errno);
}

static void sendit(int s, const char *m, size_t len) {
    printf("  send %zu: %zd\n", len, send(s, m, len, 0));
    // 相手 (QEMU) の ACK が来るまで
    usleep(300000);
}

// server: 受けたほう (a) から送る
static void one(const char *name, int flags, const char **msgs, int nmsg, int server) {
    int c, a, one = 1;
    printf("%s\n", name);
    if (pair(&c, &a) < 0)
        return;
    int s = server ? a : c, r = server ? c : a;
    setsockopt(s, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    stamp(s, flags);
    for (int i = 0; i < nmsg; i++)
        sendit(s, msgs[i], strlen(msgs[i]));
    struct pollfd p = {s, POLLIN | POLLOUT, 0};
    printf("  poll %d revents 0x%x\n", poll(&p, 1, 0), p.revents);
    errq(s, 1);
    drain(r);
    close(c);
    close(a);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    fwd = argc > 1 ? atoi(argv[1]) : 0;
    if (!fwd) {
        printf("no hostfwd port\n");
        return 0;
    }
    int on = 1;
    lis = socket(AF_INET, SOCK_STREAM, 0);
    setsockopt(lis, SOL_SOCKET, SO_REUSEADDR, &on, sizeof on);
    struct sockaddr_in la = {.sin_family = AF_INET, .sin_port = htons(7001)};
    if (bind(lis, (struct sockaddr *)&la, sizeof la) < 0 || listen(lis, 8) < 0)
        printf("listen: errno %d\n", errno);

    const char *hello[] = {"hello"};
    const char *two[] = {"hello", "abc"};
    one("sw", TX_SW | SW, hello, 1, 0);
    one("sched sw ack id", TX_SCHED | TX_SW | TX_ACK | SW | OPT_ID, two, 2, 0);
    one("sched sw ack id tsonly", TX_SCHED | TX_SW | TX_ACK | SW | OPT_ID | TSONLY, two, 2, 0);
    one("ack id", TX_ACK | SW | OPT_ID, two, 2, 0);
    one("sched ack cmsg pktinfo", TX_SCHED | TX_ACK | SW | OPT_CMSG | PKTINFO, hello, 1, 0);
    one("sw cmsg", TX_SW | SW | OPT_CMSG, hello, 1, 0);
    one("no report", TX_SW | TX_ACK, hello, 1, 0);
    one("server sched sw ack id", TX_SCHED | TX_SW | TX_ACK | SW | OPT_ID, two, 2, 1);

    // OPT_ID は snd_una から (OPT_ID_TCP なら write_seq から): 印のない送りのあとでつける
    for (int idtcp = 0; idtcp < 2; idtcp++) {
        int c, a;
        printf("later id%s\n", idtcp ? " id_tcp" : "");
        if (pair(&c, &a) < 0)
            continue;
        setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on);
        sendit(c, "abcd", 4);
        stamp(c, TX_SW | TX_ACK | SW | OPT_ID | (idtcp ? OPT_ID_TCP : 0));
        sendit(c, "ef", 2);
        errq(c, 1);
        drain(a);
        close(c);
        close(a);
    }

    // 付帯データの SO_TIMESTAMPING (その送りだけ)
    {
        int c, a;
        printf("cmsg tx\n");
        if (pair(&c, &a) == 0) {
            setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on);
            stamp(c, SW | OPT_ID);
            char cb[CMSG_SPACE(sizeof(int))] = {0};
            struct iovec iov = {"xyz", 3};
            struct msghdr m = {0};
            m.msg_iov = &iov;
            m.msg_iovlen = 1;
            m.msg_control = cb;
            m.msg_controllen = sizeof cb;
            struct cmsghdr *h = CMSG_FIRSTHDR(&m);
            h->cmsg_level = SOL_SOCKET;
            h->cmsg_type = SO_TIMESTAMPING;
            h->cmsg_len = CMSG_LEN(sizeof(int));
            int f = TX_SW | TX_ACK;
            memcpy(CMSG_DATA(h), &f, sizeof f);
            printf("  sendmsg: %zd\n", sendmsg(c, &m, 0));
            usleep(300000);
            sendit(c, "plain", 5);
            errq(c, 1);
            drain(a);
            close(c);
            close(a);
        }
    }

    // 大きい送り (いくつもの segment): 印は最後のバイトのものだけ
    {
        int c, a;
        printf("big\n");
        if (pair(&c, &a) == 0) {
            memset(big, 'b', sizeof big);
            stamp(c, TX_SCHED | TX_SW | TX_ACK | SW | OPT_ID);
            struct pollfd p = {a, POLLIN, 0};
            printf("  send %zu: %zd\n", sizeof big, send(c, big, sizeof big, 0));
            int tot = 0;
            while (tot < (int)sizeof big && poll(&p, 1, 2000) == 1) {
                char b[4096];
                ssize_t n = recv(a, b, sizeof b, 0);
                if (n <= 0)
                    break;
                tot += n;
            }
            printf("  receiver got %d\n", tot);
            usleep(300000);
            errq(c, 0);
            close(c);
            close(a);
        }
    }
    close(lis);
    return 0;
}
