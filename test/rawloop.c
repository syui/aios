// raw のソケットが受けるもの (Linux の raw_v4_match と raw_v6_match: connect した相手、bind した番地、組のしぼり
// ip_mc_sf_allow と inet6_mc_check) と、組あてに送ったものの折りかえし (ip_mc_output と ip6_finish_output2 の
// IP_MULTICAST_LOOP / IPV6_MULTICAST_LOOP)、組あての echo への自分の答え (icmpv6_echo_reply。IPv4 は
// icmp_echo_ignore_broadcasts で答えない)。数えるのは自分の番地からのもの (QEMU のネットワークからのものは見ない)
// 出すだけのテスト: 手本の Linux は ip=dhcp の virtio-net (test/ldiff.sh --root --net rawloop)
//   aios の中で: ./rawloop (root)      aarch64-linux-gnu-gcc -O2 -static -o rawloop test/rawloop.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <net/if.h>
#include <netinet/icmp6.h>
#include <netinet/in.h>
#include <netinet/ip_icmp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#ifndef IPV6_MULTICAST_ALL
#define IPV6_MULTICAST_ALL 29
#endif
#ifndef IP_MULTICAST_ALL
#define IP_MULTICAST_ALL 49
#endif

static int eth;
static struct in6_addr ll, global6;

static void ms_sleep(int ms) {
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    nanosleep(&t, NULL);
}

// eth0 の SLAAC の番地ができて DAD が終わるまで。link-local と global の番地を覚える
static int wait_slaac(void) {
    for (int i = 0; i < 300; i++) {
        FILE *f = fopen("/proc/net/if_inet6", "r");
        char line[256];
        int ok = 0, tent = 0;
        while (f && fgets(line, sizeof line, f)) {
            unsigned idx, plen, scope, flags;
            char addr[40], name[32];
            if (sscanf(line, "%39s %x %x %x %x %31s", addr, &idx, &plen, &scope, &flags, name) == 6 && !strcmp(name, "eth0")) {
                struct in6_addr a;
                for (int k = 0; k < 16; k++) {
                    unsigned b;
                    sscanf(addr + 2 * k, "%2x", &b);
                    a.s6_addr[k] = b;
                }
                if (scope == 0x20)
                    ll = a;
                else {
                    ok = 1;
                    global6 = a;
                }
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

static const char *who6(const struct in6_addr *a) {
    if (!memcmp(a, &ll, 16))
        return "self-ll";
    if (!memcmp(a, &global6, 16))
        return "self-global";
    return NULL;
}

// ICMP6_FILTER: echo request と reply だけ (ほかの近所さがしや MLD を見ない)
static int raw6(void) {
    int s = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    struct icmp6_filter f;
    ICMP6_FILTER_SETBLOCKALL(&f);
    ICMP6_FILTER_SETPASS(ICMP6_ECHO_REQUEST, &f);
    ICMP6_FILTER_SETPASS(ICMP6_ECHO_REPLY, &f);
    setsockopt(s, IPPROTO_ICMPV6, ICMP6_FILTER, &f, sizeof f);
    return s;
}

// 読めるものをみな: 自分の番地からの、このテストの id のもの
static void drain6(int s, const char *name, unsigned id) {
    unsigned char b[2048];
    struct sockaddr_in6 from;
    int n = 0;
    for (;;) {
        socklen_t fl = sizeof from;
        ssize_t k = recvfrom(s, b, sizeof b, MSG_DONTWAIT, (struct sockaddr *)&from, &fl);
        if (k < 0)
            break;
        if (k < 8 || ((b[4] << 8) | b[5]) != id)
            continue;
        const char *w = who6(&from.sin6_addr);
        if (!w)
            continue;
        printf("  %s: %s id %#x seq %u from %s\n", name, b[0] == 128 ? "echo-request" : b[0] == 129 ? "echo-reply" : "other",
               (b[4] << 8) | b[5], (b[6] << 8) | b[7], w);
        n++;
    }
    if (!n)
        printf("  %s: nothing\n", name);
}

static void ping6(int s, unsigned id, unsigned seq) {
    unsigned char m[12] = {128, 0, 0, 0, id >> 8, id & 0xff, seq >> 8, seq & 0xff, 'a', 'i', 'o', 's'};
    struct sockaddr_in6 to = {.sin6_family = AF_INET6, .sin6_scope_id = eth};
    inet_pton(AF_INET6, "ff02::1", &to.sin6_addr);
    if (sendto(s, m, sizeof m, 0, (struct sockaddr *)&to, sizeof to) < 0)
        printf("  send: errno %d\n", errno);
}

static struct in_addr me4;

static int raw4(void) {
    return socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
}

static void drain4(int s, const char *name, unsigned id) {
    unsigned char b[2048];
    int n = 0;
    for (;;) {
        ssize_t k = recv(s, b, sizeof b, MSG_DONTWAIT);
        if (k < 0)
            break;
        int ihl = (b[0] & 15) * 4;
        if (k < ihl + 8 || ((b[ihl + 4] << 8) | b[ihl + 5]) != id)
            continue;
        if (memcmp(b + 12, &me4, 4))
            continue;
        char dst[32];
        inet_ntop(AF_INET, b + 16, dst, sizeof dst);
        printf("  %s: %s id %#x seq %u to %s from self\n", name, b[ihl] == 8 ? "echo-request" : b[ihl] == 0 ? "echo-reply" : "other",
               (b[ihl + 4] << 8) | b[ihl + 5], (b[ihl + 6] << 8) | b[ihl + 7], dst);
        n++;
    }
    if (!n)
        printf("  %s: nothing\n", name);
}

static unsigned short sum(const void *p, int n) {
    const unsigned char *b = p;
    unsigned s = 0;
    for (int i = 0; i + 1 < n; i += 2)
        s += (b[i] << 8) | b[i + 1];
    if (n & 1)
        s += b[n - 1] << 8;
    while (s >> 16)
        s = (s & 0xffff) + (s >> 16);
    return ~s;
}

static void ping4(int s, const char *dst, unsigned id, unsigned seq) {
    unsigned char m[12] = {8, 0, 0, 0, id >> 8, id & 0xff, seq >> 8, seq & 0xff, 'a', 'i', 'o', 's'};
    unsigned short c = sum(m, sizeof m);
    m[2] = c >> 8;
    m[3] = c & 0xff;
    struct sockaddr_in to = {.sin_family = AF_INET};
    inet_pton(AF_INET, dst, &to.sin_addr);
    if (sendto(s, m, sizeof m, 0, (struct sockaddr *)&to, sizeof to) < 0)
        printf("  send: errno %d\n", errno);
}

static void set(int s, int level, int opt, int v) {
    if (setsockopt(s, level, opt, &v, sizeof v))
        printf("  setsockopt %d %d: errno %d\n", level, opt, errno);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    eth = if_nametoindex("eth0");
    if (!wait_slaac())
        printf("no SLAAC address\n");

    // IPv6: a が送る。b はふつう、c は fec0::2 に connect、d は ::1 に bind
    int a = raw6(), b = raw6(), c = raw6(), d = raw6();
    struct sockaddr_in6 sa = {.sin6_family = AF_INET6};
    inet_pton(AF_INET6, "fec0::2", &sa.sin6_addr);
    printf("connect c: %s\n", connect(c, (struct sockaddr *)&sa, sizeof sa) ? strerror(errno) : "ok");
    inet_pton(AF_INET6, "::1", &sa.sin6_addr);
    printf("bind d: %s\n", bind(d, (struct sockaddr *)&sa, sizeof sa) ? strerror(errno) : "ok");
    const unsigned id6 = 0x4242;

    printf("ff02::1 loop:\n");
    ping6(a, id6, 1);
    ms_sleep(300);
    drain6(a, "a", id6);
    drain6(b, "b", id6);
    drain6(c, "c", id6);
    drain6(d, "d", id6);

    printf("ff02::1 no loop:\n");
    set(a, IPPROTO_IPV6, IPV6_MULTICAST_LOOP, 0);
    ping6(a, id6, 2);
    ms_sleep(300);
    drain6(a, "a", id6);
    drain6(b, "b", id6);
    drain6(d, "d", id6);

    printf("ff02::1 loop, d IPV6_MULTICAST_ALL 0:\n");
    set(a, IPPROTO_IPV6, IPV6_MULTICAST_LOOP, 1);
    set(d, IPPROTO_IPV6, IPV6_MULTICAST_ALL, 0);
    ping6(a, id6, 3);
    ms_sleep(300);
    drain6(a, "a", id6);
    drain6(d, "d", id6);

    printf("own global address:\n");
    struct sockaddr_in6 to = {.sin6_family = AF_INET6, .sin6_addr = global6};
    unsigned char m[12] = {128, 0, 0, 0, id6 >> 8, id6 & 0xff, 0, 4, 'a', 'i', 'o', 's'};
    sendto(a, m, sizeof m, 0, (struct sockaddr *)&to, sizeof to);
    ms_sleep(300);
    drain6(a, "a", id6);
    drain6(c, "c", id6);
    drain6(d, "d", id6);
    close(a);
    close(b);
    close(c);
    close(d);

    // IPv4: e が送る。f は 10.0.2.2 に connect、g は IP_MULTICAST_ALL 0、h は 224.0.0.1 に入って送り元をしぼる
    inet_pton(AF_INET, "10.0.2.15", &me4);
    int e = raw4(), f = raw4(), g = raw4(), h = raw4();
    struct sockaddr_in s4 = {.sin_family = AF_INET};
    inet_pton(AF_INET, "10.0.2.2", &s4.sin_addr);
    printf("connect f: %s\n", connect(f, (struct sockaddr *)&s4, sizeof s4) ? strerror(errno) : "ok");
    set(g, IPPROTO_IP, IP_MULTICAST_ALL, 0);
    struct ip_mreq_source ms = {0};
    inet_pton(AF_INET, "224.0.0.1", &ms.imr_multiaddr);
    inet_pton(AF_INET, "10.0.2.15", &ms.imr_interface);
    inet_pton(AF_INET, "10.0.2.15", &ms.imr_sourceaddr);
    struct ip_mreq mr = {.imr_multiaddr = ms.imr_multiaddr, .imr_interface = ms.imr_interface};
    printf("h join: %s\n", setsockopt(h, IPPROTO_IP, IP_ADD_MEMBERSHIP, &mr, sizeof mr) ? strerror(errno) : "ok");
    printf("h block self: %s\n", setsockopt(h, IPPROTO_IP, IP_BLOCK_SOURCE, &ms, sizeof ms) ? strerror(errno) : "ok");
    const unsigned id4 = 0x4343;

    printf("224.0.0.1 loop:\n");
    ping4(e, "224.0.0.1", id4, 1);
    ms_sleep(300);
    drain4(e, "e", id4);
    drain4(f, "f", id4);
    drain4(g, "g", id4);
    drain4(h, "h", id4);

    printf("224.0.0.1 no loop:\n");
    set(e, IPPROTO_IP, IP_MULTICAST_LOOP, 0);
    ping4(e, "224.0.0.1", id4, 2);
    ms_sleep(300);
    drain4(e, "e", id4);
    drain4(g, "g", id4);

    printf("own address:\n");
    ping4(e, "10.0.2.15", id4, 3);
    ms_sleep(300);
    drain4(e, "e", id4);
    drain4(f, "f", id4);
    drain4(g, "g", id4);
    return 0;
}
