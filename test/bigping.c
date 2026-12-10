// 大きい echo の要求 (16KB をこえるもの): ping のソケット (v4 と v6) と raw の ICMP で lo (127.0.0.1 と ::1) へ送り、
// 答えの大きさを見る。v4 は ICMP のメッセージが 65515 バイト (IP の頭とあわせて 65535) まで、ping のソケットは
// 65535 バイトをこえれば EMSGSIZE (ping_common_sendmsg と ip_append_data)。受ける入れ物が小さければ MSG_TRUNC
// 出すだけのテスト: root で (test/ldiff.sh --root bigping)
//   aios の中で: sudo ./bigping      aarch64-linux-gnu-gcc -O2 -static -o bigping test/bigping.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/icmp6.h>
#include <netinet/in.h>
#include <netinet/ip_icmp.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static unsigned char buf[70000], rb[70000];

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

// echo の要求 (id 0x4321、seq) を len バイトで (中身は 0 から数える)
static ssize_t send_echo(int s, int v6, const char *to, int seq, size_t len) {
    for (size_t i = 8; i < len; i++)
        buf[i] = (unsigned char)i;
    buf[0] = v6 ? ICMP6_ECHO_REQUEST : ICMP_ECHO;
    buf[1] = 0;
    buf[2] = buf[3] = 0;
    buf[4] = 0x43;
    buf[5] = 0x21;
    buf[6] = seq >> 8;
    buf[7] = seq;
    if (!v6) {
        unsigned short c = csum(buf, len);
        memcpy(buf + 2, &c, 2);
    }
    if (v6) {
        struct sockaddr_in6 d = {.sin6_family = AF_INET6};
        inet_pton(AF_INET6, to, &d.sin6_addr);
        return sendto(s, buf, len, 0, (struct sockaddr *)&d, sizeof d);
    }
    struct sockaddr_in d = {.sin_family = AF_INET};
    inet_pton(AF_INET, to, &d.sin_addr);
    return sendto(s, buf, len, 0, (struct sockaddr *)&d, sizeof d);
}

// 答えを待って、大きさと型と seq と中身があっているか (raw は IP の頭をとばす。要求の折りかえしはとばす)
static void recv_reply(int s, int raw, int seq, size_t cap) {
    for (int k = 0; k < 4; k++) {
        struct pollfd p = {s, POLLIN, 0};
        if (poll(&p, 1, 2000) <= 0) {
            printf("  no reply\n");
            return;
        }
        struct iovec iov = {rb, cap};
        struct msghdr m = {0};
        m.msg_iov = &iov;
        m.msg_iovlen = 1;
        ssize_t n = recvmsg(s, &m, MSG_DONTWAIT);
        if (n < 0) {
            printf("  recv: errno %d\n", errno);
            return;
        }
        unsigned char *ic = rb;
        ssize_t got = n < (ssize_t)cap ? n : (ssize_t)cap;
        if (raw) {
            int ihl = (rb[0] & 15) * 4;
            ic = rb + ihl;
            got -= ihl;
        }
        if (ic[0] == ICMP_ECHO || ic[0] == ICMP6_ECHO_REQUEST)
            continue;
        if (((ic[6] << 8) | ic[7]) != seq) {
            printf("  other seq %d\n", (ic[6] << 8) | ic[7]);
            continue;
        }
        int ok = 1;
        for (ssize_t i = 8; i < got; i++)
            if (ic[i] != (unsigned char)i) {
                ok = 0;
                break;
            }
        printf("  reply %zd type %u flags %#x data %s\n", n, ic[0], m.msg_flags, ok ? "ok" : "differs");
        return;
    }
}

static void one(int s, int v6, int raw, const char *to, int seq, size_t len, size_t cap) {
    ssize_t n = send_echo(s, v6, to, seq, len);
    printf("send %s %zu: %zd", to, len, n);
    if (n < 0) {
        printf(" errno %d\n", errno);
        return;
    }
    printf("\n");
    recv_reply(s, raw, seq, cap);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    int g = open("/proc/sys/net/ipv4/ping_group_range", O_WRONLY);
    if (g >= 0) {
        ssize_t w = write(g, "0 2147483647", 12);
        (void)w;
        close(g);
    }
    size_t sizes[] = {8, 16384, 16385, 20000, 40000, 65507, 65515, 65516, 65535, 65536};
    int nsz = sizeof sizes / sizeof sizes[0];

    printf("== ping v4\n");
    int s = socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP);
    for (int i = 0; i < nsz; i++)
        one(s, 0, 0, "127.0.0.1", i + 1, sizes[i], sizeof rb);
    printf("small buffer\n");
    one(s, 0, 0, "127.0.0.1", 50, 30000, 1000);
    close(s);

    printf("== ping v6\n");
    s = socket(AF_INET6, SOCK_DGRAM, IPPROTO_ICMPV6);
    for (int i = 0; i < nsz; i++)
        one(s, 1, 0, "::1", i + 101, sizes[i], sizeof rb);
    close(s);

    printf("== raw ICMP\n");
    s = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
    if (s < 0) {
        printf("raw: errno %d\n", errno);
        return 0;
    }
    for (int i = 0; i < nsz; i++)
        one(s, 0, 1, "127.0.0.1", i + 201, sizes[i], sizeof rb);
    close(s);

    printf("== raw ICMPv6\n");
    s = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    for (int i = 0; i < nsz; i++)
        one(s, 1, 0, "::1", i + 301, sizes[i], sizeof rb);
    close(s);
    return 0;
}
