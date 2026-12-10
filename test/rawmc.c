// raw のソケットのマルチキャストの組 (Linux の raw も inet_sock と ipv6_pinfo の組の一覧を持つ: ipv6_sock_mc_join と
// ip_mc_join_group は UDP と同じ)。raw の ICMPv6 で IPV6_JOIN_GROUP / LEAVE_GROUP、MCAST_JOIN_SOURCE_GROUP、
// MCAST_BLOCK_SOURCE、MCAST_MSFILTER の getsockopt、IPV6_MULTICAST_ALL。raw の ICMP で IP_ADD_MEMBERSHIP、
// MCAST_JOIN_SOURCE_GROUP、IP_MSFILTER、IP_MULTICAST_ALL。ちがう版の level は ENOPROTOOPT。閉じると組を出る。
// 口の組は /proc/net/igmp6、igmp、mcfilter6、mcfilter で見る (組と users と送り元だけ: タイマーは見ない)
// 出すだけのテスト: 手本の Linux は ip=dhcp の virtio-net (test/ldiff.sh --root --net rawmc)
//   aios の中で: ./rawmc (root)      aarch64-linux-gnu-gcc -O2 -static -o rawmc test/rawmc.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <net/if.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#ifndef IPV6_MULTICAST_ALL
#define IPV6_MULTICAST_ALL 29
#endif
#ifndef IP_MULTICAST_ALL
#define IP_MULTICAST_ALL 49
#endif

static const char *en(int e) {
    switch (e) {
    case 0: return "ok";
    case EINVAL: return "EINVAL";
    case ENODEV: return "ENODEV";
    case EADDRINUSE: return "EADDRINUSE";
    case EADDRNOTAVAIL: return "EADDRNOTAVAIL";
    case ENOPROTOOPT: return "ENOPROTOOPT";
    case EPROTO: return "EPROTO";
    default: {
        static char b[32];
        snprintf(b, sizeof b, "errno%d", e);
        return b;
    }
    }
}

static int eth;

static struct in6_addr a6(const char *s) {
    struct in6_addr a;
    inet_pton(AF_INET6, s, &a);
    return a;
}

static int join6(int s, int opt, const char *grp) {
    struct ipv6_mreq m = {.ipv6mr_multiaddr = a6(grp), .ipv6mr_interface = eth};
    return setsockopt(s, IPPROTO_IPV6, opt, &m, sizeof m) ? errno : 0;
}

// struct group_source_req (MCAST_JOIN_SOURCE_GROUP、MCAST_BLOCK_SOURCE): family の組と送り元
static int gsr(int s, int level, int opt, int family, const char *grp, const char *src) {
    struct group_source_req r;
    memset(&r, 0, sizeof r);
    r.gsr_interface = eth;
    if (family == AF_INET6) {
        struct sockaddr_in6 *g = (struct sockaddr_in6 *)&r.gsr_group, *o = (struct sockaddr_in6 *)&r.gsr_source;
        g->sin6_family = o->sin6_family = AF_INET6;
        g->sin6_addr = a6(grp);
        o->sin6_addr = a6(src);
    } else {
        struct sockaddr_in *g = (struct sockaddr_in *)&r.gsr_group, *o = (struct sockaddr_in *)&r.gsr_source;
        g->sin_family = o->sin_family = AF_INET;
        inet_pton(AF_INET, grp, &g->sin_addr);
        inet_pton(AF_INET, src, &o->sin_addr);
    }
    return setsockopt(s, level, opt, &r, sizeof r) ? errno : 0;
}

static int join4(int s, int opt, const char *grp) {
    struct ip_mreqn m;
    memset(&m, 0, sizeof m);
    inet_pton(AF_INET, grp, &m.imr_multiaddr);
    m.imr_ifindex = eth;
    return setsockopt(s, IPPROTO_IP, opt, &m, sizeof m) ? errno : 0;
}

static void get_int(int s, int level, int opt, const char *name) {
    int v = -1;
    socklen_t l = sizeof v;
    if (getsockopt(s, level, opt, &v, &l))
        printf("get %s: %s\n", name, en(errno));
    else
        printf("get %s: %d (len %u)\n", name, v, l);
}

static void set_int(int s, int level, int opt, const char *name, int v) {
    printf("set %s %d: %s\n", name, v, setsockopt(s, level, opt, &v, sizeof v) ? en(errno) : "ok");
}

// MCAST_MSFILTER の getsockopt (struct group_filter: 送り元を 4 つまで)
static void msf6(int s, const char *grp) {
    char b[sizeof(struct group_filter) + 4 * sizeof(struct sockaddr_storage)];
    memset(b, 0, sizeof b);
    struct group_filter *f = (struct group_filter *)b;
    f->gf_interface = eth;
    struct sockaddr_in6 *g = (struct sockaddr_in6 *)&f->gf_group;
    g->sin6_family = AF_INET6;
    g->sin6_addr = a6(grp);
    f->gf_numsrc = 4;
    socklen_t l = sizeof b;
    if (getsockopt(s, IPPROTO_IPV6, MCAST_MSFILTER, f, &l)) {
        printf("msfilter %s: %s\n", grp, en(errno));
        return;
    }
    printf("msfilter %s: fmode %s numsrc %u len %u", grp, f->gf_fmode == MCAST_INCLUDE ? "INCLUDE" : "EXCLUDE", f->gf_numsrc, l);
    for (unsigned i = 0; i < f->gf_numsrc && i < 4; i++) {
        char t[64];
        inet_ntop(AF_INET6, &((struct sockaddr_in6 *)&f->gf_slist[i])->sin6_addr, t, sizeof t);
        printf(" %s", t);
    }
    printf("\n");
}

// IP_MSFILTER の getsockopt (struct ip_msfilter: 送り元を 4 つまで)
static void msf4(int s, const char *grp) {
    char b[IP_MSFILTER_SIZE(4)];
    memset(b, 0, sizeof b);
    struct ip_msfilter *f = (struct ip_msfilter *)b;
    inet_pton(AF_INET, grp, &f->imsf_multiaddr);
    f->imsf_numsrc = 4;
    socklen_t l = sizeof b;
    if (getsockopt(s, IPPROTO_IP, IP_MSFILTER, f, &l)) {
        printf("ip_msfilter %s: %s\n", grp, en(errno));
        return;
    }
    printf("ip_msfilter %s: fmode %s numsrc %u len %u", grp, f->imsf_fmode == MCAST_INCLUDE ? "INCLUDE" : "EXCLUDE", f->imsf_numsrc, l);
    for (unsigned i = 0; i < f->imsf_numsrc && i < 4; i++) {
        char t[32];
        inet_ntop(AF_INET, &f->imsf_slist[i], t, sizeof t);
        printf(" %s", t);
    }
    printf("\n");
}

// /proc/net/igmp6 と mcfilter6 の eth0 の行のうち、このテストの組 (ff024321、ff150077) のもの
static void show6(const char *when) {
    printf("%s:\n", when);
    char line[256];
    FILE *f = fopen("/proc/net/igmp6", "r");
    while (f && fgets(line, sizeof line, f)) {
        unsigned idx, users;
        char dev[32], grp[40];
        if (sscanf(line, "%u %31s %39s %u", &idx, dev, grp, &users) == 4 && !strcmp(dev, "eth0")
            && (strstr(grp, "ff020000000000000000000000004321") || strstr(grp, "ff150000000000000000000000000077")))
            printf("  igmp6 %s users %u\n", grp, users);
    }
    if (f)
        fclose(f);
    f = fopen("/proc/net/mcfilter6", "r");
    while (f && fgets(line, sizeof line, f)) {
        unsigned idx, inc, exc;
        char dev[32], grp[40], src[40];
        if (sscanf(line, "%u %31s %39s %39s %x %x", &idx, dev, grp, src, &inc, &exc) == 6 && !strcmp(dev, "eth0")
            && (strstr(grp, "ff020000000000000000000000004321") || strstr(grp, "ff150000000000000000000000000077")))
            printf("  mcfilter6 %s %s inc %u exc %u\n", grp, src, inc, exc);
    }
    if (f)
        fclose(f);
}

// /proc/net/igmp の eth0 の組 (010004EF と 020004E8) と mcfilter
static void show4(const char *when) {
    printf("%s:\n", when);
    char line[256];
    FILE *f = fopen("/proc/net/igmp", "r");
    int in_eth = 0;
    while (f && fgets(line, sizeof line, f)) {
        unsigned idx;
        char dev[32];
        if (line[0] != '\t' && line[0] != ' ' && sscanf(line, "%u %31s", &idx, dev) == 2) {
            in_eth = !strcmp(dev, "eth0");
            continue;
        }
        char grp[16];
        unsigned users;
        if (in_eth && sscanf(line, " %15s %u", grp, &users) == 2 && (!strcmp(grp, "010004EF") || !strcmp(grp, "020004E8")))
            printf("  igmp %s users %u\n", grp, users);
    }
    if (f)
        fclose(f);
    f = fopen("/proc/net/mcfilter", "r");
    while (f && fgets(line, sizeof line, f)) {
        unsigned idx, inc, exc;
        char dev[32], grp[16], src[16];
        if (sscanf(line, "%u %31s %15s %15s %u %u", &idx, dev, grp, src, &inc, &exc) == 6 && !strcmp(dev, "eth0")
            && (!strcmp(grp, "0xef040001") || !strcmp(grp, "0xe8040002")))
            printf("  mcfilter %s %s inc %u exc %u\n", grp, src, inc, exc);
    }
    if (f)
        fclose(f);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    eth = if_nametoindex("eth0");
    if (!eth) {
        printf("no eth0\n");
        return 1;
    }

    // raw の ICMPv6
    int r6 = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    if (r6 < 0) {
        printf("raw6: %s\n", en(errno));
        return 1;
    }
    printf("join ff02::4321: %s\n", en(join6(r6, IPV6_JOIN_GROUP, "ff02::4321")));
    printf("join ff02::4321 again: %s\n", en(join6(r6, IPV6_JOIN_GROUP, "ff02::4321")));
    printf("join unicast: %s\n", en(join6(r6, IPV6_JOIN_GROUP, "2001:db8::1")));
    printf("join source ff15::77 fec0::9: %s\n", en(gsr(r6, IPPROTO_IPV6, MCAST_JOIN_SOURCE_GROUP, AF_INET6, "ff15::77", "fec0::9")));
    printf("block ff02::4321 fec0::8: %s\n", en(gsr(r6, IPPROTO_IPV6, MCAST_BLOCK_SOURCE, AF_INET6, "ff02::4321", "fec0::8")));
    msf6(r6, "ff02::4321");
    msf6(r6, "ff15::77");
    msf6(r6, "ff02::999");
    get_int(r6, IPPROTO_IPV6, IPV6_MULTICAST_ALL, "IPV6_MULTICAST_ALL");
    set_int(r6, IPPROTO_IPV6, IPV6_MULTICAST_ALL, "IPV6_MULTICAST_ALL", 0);
    get_int(r6, IPPROTO_IPV6, IPV6_MULTICAST_ALL, "IPV6_MULTICAST_ALL");
    printf("raw6 IP_ADD_MEMBERSHIP: %s\n", en(join4(r6, IP_ADD_MEMBERSHIP, "239.4.0.1")));
    show6("raw6 joined");
    printf("leave ff02::4321: %s\n", en(join6(r6, IPV6_LEAVE_GROUP, "ff02::4321")));
    printf("leave ff02::4321 again: %s\n", en(join6(r6, IPV6_LEAVE_GROUP, "ff02::4321")));
    show6("raw6 left one");
    printf("join ff02::4321: %s\n", en(join6(r6, IPV6_JOIN_GROUP, "ff02::4321")));
    close(r6);
    show6("raw6 closed");

    // raw の ICMP
    int r4 = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
    if (r4 < 0) {
        printf("raw4: %s\n", en(errno));
        return 1;
    }
    printf("IP_ADD_MEMBERSHIP 239.4.0.1: %s\n", en(join4(r4, IP_ADD_MEMBERSHIP, "239.4.0.1")));
    printf("IP_ADD_MEMBERSHIP 239.4.0.1 again: %s\n", en(join4(r4, IP_ADD_MEMBERSHIP, "239.4.0.1")));
    printf("IP_ADD_MEMBERSHIP unicast: %s\n", en(join4(r4, IP_ADD_MEMBERSHIP, "10.0.2.9")));
    printf("join source 232.4.0.2 10.0.0.9: %s\n", en(gsr(r4, IPPROTO_IP, MCAST_JOIN_SOURCE_GROUP, AF_INET, "232.4.0.2", "10.0.0.9")));
    printf("block 239.4.0.1 10.0.0.8: %s\n", en(gsr(r4, IPPROTO_IP, MCAST_BLOCK_SOURCE, AF_INET, "239.4.0.1", "10.0.0.8")));
    msf4(r4, "239.4.0.1");
    msf4(r4, "232.4.0.2");
    msf4(r4, "239.4.0.99");
    get_int(r4, IPPROTO_IP, IP_MULTICAST_ALL, "IP_MULTICAST_ALL");
    set_int(r4, IPPROTO_IP, IP_MULTICAST_ALL, "IP_MULTICAST_ALL", 0);
    get_int(r4, IPPROTO_IP, IP_MULTICAST_ALL, "IP_MULTICAST_ALL");
    printf("raw4 IPV6_JOIN_GROUP: %s\n", en(join6(r4, IPV6_JOIN_GROUP, "ff02::4321")));
    show4("raw4 joined");
    printf("IP_DROP_MEMBERSHIP 239.4.0.1: %s\n", en(join4(r4, IP_DROP_MEMBERSHIP, "239.4.0.1")));
    printf("IP_DROP_MEMBERSHIP 239.4.0.1 again: %s\n", en(join4(r4, IP_DROP_MEMBERSHIP, "239.4.0.1")));
    show4("raw4 left one");
    close(r4);
    show4("raw4 closed");
    return 0;
}
