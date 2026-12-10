// 127.0.0.1 でない 127.0.0.0/8 の番地 (Linux の local 127.0.0.0/8 dev lo の道: どれも自分の番地): ping のソケットと
// raw の ICMP の echo の答え (送り元はそのあて先)、送り元をえらぶ (道の src の 127.0.0.1)、bind した番地から送る、
// UDP と TCP (bind とつなぐ相手と、getsockname)
// 出すだけのテスト: root で (test/ldiff.sh --root lo8)
//   aios の中で: sudo ./lo8      aarch64-linux-gnu-gcc -O2 -static -o lo8 test/lo8.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/ip.h>
#include <netinet/ip_icmp.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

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

static struct sockaddr_in sin4(const char *a, int port) {
    struct sockaddr_in s = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(AF_INET, a, &s.sin_addr);
    return s;
}

static const char *ntop(const void *a) {
    static char b[4][32];
    static int i;
    i = (i + 1) & 3;
    return inet_ntop(AF_INET, a, b[i], sizeof b[i]);
}

static int wait_in(int s, int ms) {
    struct pollfd p = {s, POLLIN, 0};
    return poll(&p, 1, ms);
}

static void echo(int s, const char *to, int seq) {
    unsigned char b[64];
    memset(b, 0xab, sizeof b);
    struct icmphdr *h = (struct icmphdr *)b;
    h->type = ICMP_ECHO;
    h->code = 0;
    h->un.echo.id = htons(0x1234);
    h->un.echo.sequence = htons(seq);
    h->checksum = 0;
    h->checksum = csum(b, 16);
    struct sockaddr_in d = sin4(to, 0);
    ssize_t n = sendto(s, b, 16, 0, (struct sockaddr *)&d, sizeof d);
    printf("  send %s: %zd", to, n);
    if (n < 0)
        printf(" errno %d", errno);
    printf("\n");
}

// ping のソケット: 答え (送り元と型と seq) を待つ
static void ping_recv(int s) {
    for (;;) {
        if (wait_in(s, 1000) <= 0) {
            printf("  no reply\n");
            return;
        }
        unsigned char b[128];
        struct sockaddr_in f;
        socklen_t l = sizeof f;
        ssize_t n = recvfrom(s, b, sizeof b, MSG_DONTWAIT, (struct sockaddr *)&f, &l);
        if (n < 0) {
            printf("  recv: errno %d\n", errno);
            return;
        }
        printf("  recv %zd from %s type %u seq %u\n", n, ntop(&f.sin_addr), b[0], (b[6] << 8) | b[7]);
        if (b[0] == ICMP_ECHOREPLY)
            return;
    }
}

// raw の ICMP: 受けたもの (要求の折りかえしと答え) の IP の送り元とあて先と型を
static void raw_recv(int s, int seq) {
    for (int k = 0; k < 4; k++) {
        if (wait_in(s, 1000) <= 0) {
            printf("  no more\n");
            return;
        }
        unsigned char b[256];
        ssize_t n = recv(s, b, sizeof b, MSG_DONTWAIT);
        if (n < 28)
            continue;
        int ihl = (b[0] & 15) * 4;
        unsigned char *ic = b + ihl;
        if ((ic[6] << 8 | ic[7]) != seq || (ic[4] << 8 | ic[5]) != 0x1234)
            continue;
        printf("  raw %zd %s -> %s type %u ttl %u\n", n, ntop(b + 12), ntop(b + 16), ic[0], b[8]);
        if (ic[0] == ICMP_ECHOREPLY)
            return;
    }
}

static void ping_part(void) {
    int g = open("/proc/sys/net/ipv4/ping_group_range", O_WRONLY);
    if (g >= 0) {
        ssize_t w = write(g, "0 2147483647", 12);
        (void)w;
        close(g);
    }
    printf("== ping socket\n");
    const char *to[] = {"127.0.0.1", "127.0.0.2", "127.1.2.3", "127.255.255.254"};
    for (int i = 0; i < 4; i++) {
        int s = socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP);
        echo(s, to[i], i + 1);
        ping_recv(s);
        close(s);
    }
    printf("bound to 127.0.0.3, to 127.0.0.4\n");
    int s = socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP);
    struct sockaddr_in a = sin4("127.0.0.3", 0);
    if (bind(s, (struct sockaddr *)&a, sizeof a) < 0)
        printf("  bind: errno %d\n", errno);
    echo(s, "127.0.0.4", 9);
    ping_recv(s);
    close(s);
    printf("connect 127.0.0.5\n");
    s = socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP);
    a = sin4("127.0.0.5", 0);
    if (connect(s, (struct sockaddr *)&a, sizeof a) < 0)
        printf("  connect: errno %d\n", errno);
    struct sockaddr_in me;
    socklen_t l = sizeof me;
    getsockname(s, (struct sockaddr *)&me, &l);
    printf("  sockname %s\n", ntop(&me.sin_addr));
    close(s);
}

static void raw_part(void) {
    printf("== raw ICMP\n");
    int r = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
    if (r < 0) {
        printf("raw: errno %d\n", errno);
        return;
    }
    echo(r, "127.0.0.2", 21);
    raw_recv(r, 21);
    echo(r, "127.9.9.9", 22);
    raw_recv(r, 22);
    close(r);
}

static void udp_part(void) {
    printf("== UDP\n");
    int a = socket(AF_INET, SOCK_DGRAM, 0), b = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in x = sin4("127.0.0.7", 7007);
    if (bind(a, (struct sockaddr *)&x, sizeof x) < 0)
        printf("  bind 127.0.0.7: errno %d\n", errno);
    ssize_t n = sendto(b, "hi", 2, 0, (struct sockaddr *)&x, sizeof x);
    printf("  sendto 127.0.0.7: %zd\n", n);
    wait_in(a, 1000);
    char buf[16];
    struct sockaddr_in f;
    socklen_t l = sizeof f;
    n = recvfrom(a, buf, sizeof buf, MSG_DONTWAIT, (struct sockaddr *)&f, &l);
    printf("  recv %zd from %s\n", n, n >= 0 ? ntop(&f.sin_addr) : "-");
    close(a);
    close(b);
}

static void tcp_part(void) {
    printf("== TCP\n");
    int l = socket(AF_INET, SOCK_STREAM, 0);
    int one = 1;
    setsockopt(l, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in x = sin4("0.0.0.0", 7008);
    bind(l, (struct sockaddr *)&x, sizeof x);
    listen(l, 4);
    int c = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in to = sin4("127.0.0.8", 7008);
    if (connect(c, (struct sockaddr *)&to, sizeof to) < 0)
        printf("  connect: errno %d\n", errno);
    int s = accept(l, NULL, NULL);
    struct sockaddr_in me, peer;
    socklen_t ml = sizeof me, pl = sizeof peer;
    getsockname(c, (struct sockaddr *)&me, &ml);
    getsockname(s, (struct sockaddr *)&peer, &pl);
    printf("  client %s, server side %s\n", ntop(&me.sin_addr), ntop(&peer.sin_addr));
    close(s);
    close(c);
    close(l);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    ping_part();
    raw_part();
    udp_part();
    tcp_part();
    return 0;
}
