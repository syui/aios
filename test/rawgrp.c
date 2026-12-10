// raw のソケットが受ける組あてのもの (ff02::1 と solicited-node のほかに、ソケットが入った組。Linux の ip6_mc_input と
// ipv6_chk_mcast_addr、raw_v6_match の inet6_mc_check) と、hop-by-hop の頭のついたもの (ip6_input の
// ipv6_parse_hopopts のあとの raw6_local_deliver: ICMPv6 の頭から読める)。組あての echo には自分が答える
// (icmpv6_echo_reply)。IPv4 は入った組あてのもの (ip_check_mc_rcu と ip_mc_sf_allow。組あての echo には答えない)
// 出すだけのテスト: 手本の Linux は ip=dhcp の virtio-net (test/ldiff.sh --root --net rawgrp)
//   aios の中で: ./rawgrp (root)      aarch64-linux-gnu-gcc -O2 -static -o rawgrp test/rawgrp.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <net/if.h>
#include <netinet/icmp6.h>
#include <netinet/in.h>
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

// ICMP6_FILTER: echo request と reply だけ
static int raw6(void) {
    int s = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    struct icmp6_filter f;
    ICMP6_FILTER_SETBLOCKALL(&f);
    ICMP6_FILTER_SETPASS(ICMP6_ECHO_REQUEST, &f);
    ICMP6_FILTER_SETPASS(ICMP6_ECHO_REPLY, &f);
    setsockopt(s, IPPROTO_ICMPV6, ICMP6_FILTER, &f, sizeof f);
    return s;
}

// 読めるものをみな: 自分の番地からの、このテストの id のもの。長さと中身の頭も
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
        printf("  %s: %s seq %u from %s len %zd\n", name, b[0] == 128 ? "echo-request" : b[0] == 129 ? "echo-reply" : "other",
               (b[6] << 8) | b[7], w, k);
        n++;
    }
    if (!n)
        printf("  %s: nothing\n", name);
}

static void ping6(int s, const char *dst, unsigned scope, unsigned id, unsigned seq) {
    unsigned char m[12] = {128, 0, 0, 0, id >> 8, id & 0xff, seq >> 8, seq & 0xff, 'a', 'i', 'o', 's'};
    struct sockaddr_in6 to = {.sin6_family = AF_INET6, .sin6_scope_id = scope};
    inet_pton(AF_INET6, dst, &to.sin6_addr);
    if (sendto(s, m, sizeof m, 0, (struct sockaddr *)&to, sizeof to) < 0)
        printf("  send %s: errno %d\n", dst, errno);
}

static const char *join6(int s, const char *g) {
    struct ipv6_mreq m = {.ipv6mr_interface = eth};
    inet_pton(AF_INET6, g, &m.ipv6mr_multiaddr);
    return setsockopt(s, IPPROTO_IPV6, IPV6_JOIN_GROUP, &m, sizeof m) ? strerror(errno) : "ok";
}

static void set(int s, int level, int opt, int v) {
    if (setsockopt(s, level, opt, &v, sizeof v))
        printf("  setsockopt %d %d: errno %d\n", level, opt, errno);
}

static struct in_addr me4;

static void drain4(int s, const char *name, unsigned id) {
    unsigned char b[2048];
    int n = 0;
    for (;;) {
        ssize_t k = recv(s, b, sizeof b, MSG_DONTWAIT);
        if (k < 0)
            break;
        int ihl = (b[0] & 15) * 4;
        if (k < ihl + 8 || ((b[ihl + 4] << 8) | b[ihl + 5]) != id || memcmp(b + 12, &me4, 4))
            continue;
        char dst[32];
        inet_ntop(AF_INET, b + 16, dst, sizeof dst);
        printf("  %s: %s seq %u to %s ttl %u\n", name, b[ihl] == 8 ? "echo-request" : b[ihl] == 0 ? "echo-reply" : "other",
               (b[ihl + 6] << 8) | b[ihl + 7], dst, b[8]);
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
        printf("  send %s: errno %d\n", dst, errno);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    eth = if_nametoindex("eth0");
    if (!wait_slaac())
        printf("no SLAAC address\n");

    // a は ff02::1:2:3 に入る。b が送る (入っていない、bind していない)。c は自分の link-local に bind、d はそれに
    // IPV6_MULTICAST_ALL 0
    int a = raw6(), b = raw6(), c = raw6(), d = raw6();
    printf("a join ff02::1:2:3: %s\n", join6(a, "ff02::1:2:3"));
    struct sockaddr_in6 sa = {.sin6_family = AF_INET6, .sin6_addr = ll, .sin6_scope_id = eth};
    printf("bind c: %s\n", bind(c, (struct sockaddr *)&sa, sizeof sa) ? strerror(errno) : "ok");
    printf("bind d: %s\n", bind(d, (struct sockaddr *)&sa, sizeof sa) ? strerror(errno) : "ok");
    set(d, IPPROTO_IPV6, IPV6_MULTICAST_ALL, 0);
    const unsigned id6 = 0x4747;

    printf("ff02::1:2:3 (a joined):\n");
    ping6(b, "ff02::1:2:3", eth, id6, 1);
    ms_sleep(300);
    drain6(a, "a", id6);
    drain6(b, "b", id6);
    drain6(c, "c", id6);
    drain6(d, "d", id6);

    printf("ff02::1:2:4 (nobody joined):\n");
    ping6(b, "ff02::1:2:4", eth, id6, 2);
    ms_sleep(300);
    drain6(a, "a", id6);
    drain6(b, "b", id6);

    // hop-by-hop (PadN だけ) をつけて
    unsigned char hbh[8] = {0, 0, 1, 4, 0, 0, 0, 0};
    printf("hopopts: %s\n", setsockopt(b, IPPROTO_IPV6, IPV6_HOPOPTS, hbh, sizeof hbh) ? strerror(errno) : "ok");
    printf("ff02::1 with hop-by-hop:\n");
    ping6(b, "ff02::1", eth, id6, 3);
    ms_sleep(300);
    drain6(a, "a", id6);
    drain6(b, "b", id6);
    drain6(d, "d", id6);
    printf("ff02::1:2:3 with hop-by-hop:\n");
    ping6(b, "ff02::1:2:3", eth, id6, 4);
    ms_sleep(300);
    drain6(a, "a", id6);
    drain6(b, "b", id6);
    printf("self link-local with hop-by-hop:\n");
    char lls[64];
    inet_ntop(AF_INET6, &ll, lls, sizeof lls);
    ping6(b, lls, eth, id6, 5);
    ms_sleep(300);
    drain6(a, "a", id6);
    drain6(b, "b", id6);
    drain6(c, "c", id6);
    close(a);
    printf("after a closed, ff02::1:2:3:\n");
    setsockopt(b, IPPROTO_IPV6, IPV6_HOPOPTS, NULL, 0);
    ping6(b, "ff02::1:2:3", eth, id6, 6);
    ms_sleep(300);
    drain6(b, "b", id6);
    close(b);
    close(c);
    close(d);

    // IPv4: e は 239.1.2.3 に入る。f が送る、g は IP_MULTICAST_ALL 0
    inet_pton(AF_INET, "10.0.2.15", &me4);
    int e = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP), f = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP), g = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
    struct ip_mreq mr = {0};
    inet_pton(AF_INET, "239.1.2.3", &mr.imr_multiaddr);
    mr.imr_interface = me4;
    printf("e join 239.1.2.3: %s\n", setsockopt(e, IPPROTO_IP, IP_ADD_MEMBERSHIP, &mr, sizeof mr) ? strerror(errno) : "ok");
    set(g, IPPROTO_IP, IP_MULTICAST_ALL, 0);
    const unsigned id4 = 0x4848;
    printf("239.1.2.3 (e joined):\n");
    ping4(f, "239.1.2.3", id4, 1);
    ms_sleep(300);
    drain4(e, "e", id4);
    drain4(f, "f", id4);
    drain4(g, "g", id4);
    printf("239.1.2.4 (nobody joined):\n");
    ping4(f, "239.1.2.4", id4, 2);
    ms_sleep(300);
    drain4(e, "e", id4);
    drain4(f, "f", id4);
    set(f, IPPROTO_IP, IP_MULTICAST_TTL, 0);
    printf("239.1.2.3 ttl 0:\n");
    ping4(f, "239.1.2.3", id4, 3);
    ms_sleep(300);
    drain4(e, "e", id4);
    drain4(f, "f", id4);
    return 0;
}
