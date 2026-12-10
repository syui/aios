// 外 (eth0) と組あての UDP の送るときの時刻 (SO_TIMESTAMPING の TX_SCHED と TX_SOFTWARE: Linux の __dev_queue_xmit と
// virtio-net の start_xmit の skb_tx_timestamp): QEMU のユーザーネットワークのゲートウェイ (10.0.2.2 と fec0::2) へ
// 送ったもの、eth0 と lo の組あて (折りかえしの写しには時刻はない) のエラーの行列 (中身の長さと ethertype、口、
// OPT_ID、OPT_TSONLY)。--net で
// 出すだけのテスト (test/ldiff.sh --net txtsnet)
//   aios の中で: ./txtsnet      aarch64-linux-gnu-gcc -O2 -static -o txtsnet test/txtsnet.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/errqueue.h>
#include <net/if.h>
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

// エラーの行列を待って (poll で 1 秒まで) 空になるまで読む
static void errq(int fd) {
    struct pollfd p = {fd, 0, 0};
    poll(&p, 1, 1000);
    usleep(100000);
    for (;;) {
        char buf[256], cb[512];
        struct iovec iov = {buf, sizeof buf};
        struct msghdr m = {0};
        m.msg_iov = &iov;
        m.msg_iovlen = 1;
        m.msg_control = cb;
        m.msg_controllen = sizeof cb;
        ssize_t n = recvmsg(fd, &m, MSG_ERRQUEUE | MSG_DONTWAIT);
        if (n < 0) {
            printf("  errq: errno %d\n", errno);
            return;
        }
        printf("  errq %zd", n);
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

static int sock(int v6, int flags) {
    int s = socket(v6 ? AF_INET6 : AF_INET, SOCK_DGRAM, 0), one = 1;
    if (v6)
        setsockopt(s, SOL_IPV6, IPV6_RECVPKTINFO, &one, sizeof one);
    else
        setsockopt(s, SOL_IP, IP_PKTINFO, &one, sizeof one);
    if (setsockopt(s, SOL_SOCKET, SO_TIMESTAMPING, &flags, sizeof flags) < 0)
        printf("  SO_TIMESTAMPING: errno %d\n", errno);
    return s;
}

static void to4(int s, const char *a, int port, const char *msg) {
    struct sockaddr_in d = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(AF_INET, a, &d.sin_addr);
    ssize_t n = sendto(s, msg, strlen(msg), 0, (struct sockaddr *)&d, sizeof d);
    printf("  send %s \"%s\": %zd%s\n", a, msg, n, n < 0 ? " (error)" : "");
}

static void to6(int s, const char *a, int port, const char *msg) {
    struct sockaddr_in6 d = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
    inet_pton(AF_INET6, a, &d.sin6_addr);
    ssize_t n = sendto(s, msg, strlen(msg), 0, (struct sockaddr *)&d, sizeof d);
    printf("  send %s \"%s\": %zd%s\n", a, msg, n, n < 0 ? " (error)" : "");
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    int s;

    printf("v4 gateway sched sw id cmsg\n");
    s = sock(0, TX_SCHED | TX_SW | SW | OPT_ID | OPT_CMSG);
    to4(s, "10.0.2.2", 9, "hello");
    errq(s);
    to4(s, "10.0.2.2", 9, "again");
    errq(s);
    close(s);

    printf("v4 gateway sw tsonly\n");
    s = sock(0, TX_SW | SW | TSONLY);
    to4(s, "10.0.2.2", 9, "hello");
    errq(s);
    close(s);

    // IPv6 のアドレスができるまで (RA と DAD) 待つ: 時刻をたのまないソケットで送れるまで
    {
        int w = socket(AF_INET6, SOCK_DGRAM, 0);
        struct sockaddr_in6 d = {.sin6_family = AF_INET6, .sin6_port = htons(9)};
        inet_pton(AF_INET6, "fec0::2", &d.sin6_addr);
        for (int i = 0; i < 100 && sendto(w, "w", 1, 0, (struct sockaddr *)&d, sizeof d) < 0; i++)
            usleep(100000);
        close(w);
    }

    printf("v6 gateway sched sw id\n");
    s = sock(1, TX_SCHED | TX_SW | SW | OPT_ID);
    to6(s, "fec0::2", 9, "hello");
    errq(s);
    to6(s, "fec0::2", 9, "again");
    errq(s);
    close(s);

    printf("v4 multicast eth0 sched sw cmsg\n");
    s = sock(0, TX_SCHED | TX_SW | SW | OPT_CMSG);
    to4(s, "239.1.2.3", 9, "mc");
    errq(s);
    close(s);

    printf("v4 multicast lo sched sw cmsg\n");
    s = sock(0, TX_SCHED | TX_SW | SW | OPT_CMSG);
    {
        struct ip_mreqn mr = {.imr_ifindex = if_nametoindex("lo")};
        if (setsockopt(s, SOL_IP, IP_MULTICAST_IF, &mr, sizeof mr) < 0)
            printf("  IP_MULTICAST_IF: errno %d\n", errno);
    }
    to4(s, "239.1.2.3", 9, "mc");
    errq(s);
    close(s);

    printf("v6 multicast eth0 sched sw\n");
    s = sock(1, TX_SCHED | TX_SW | SW);
    {
        int ifi = if_nametoindex("eth0");
        setsockopt(s, SOL_IPV6, IPV6_MULTICAST_IF, &ifi, sizeof ifi);
    }
    to6(s, "ff0e::123", 9, "mc6");
    errq(s);
    close(s);

    printf("v4 broadcast\n");
    s = sock(0, TX_SCHED | TX_SW | SW | OPT_CMSG);
    {
        int one = 1;
        setsockopt(s, SOL_SOCKET, SO_BROADCAST, &one, sizeof one);
    }
    to4(s, "10.0.2.255", 9, "bc");
    errq(s);
    close(s);
    return 0;
}
