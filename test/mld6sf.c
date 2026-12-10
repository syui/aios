// IPv6 の送り元をしぼるマルチキャスト (Linux の net/ipv6/mcast.c と ipv6_sockglue.c): MCAST_JOIN_SOURCE_GROUP /
// LEAVE_SOURCE_GROUP / BLOCK_SOURCE / UNBLOCK_SOURCE (ip6_mc_source: 前に入っていること (口が 0 ならどの口でも)、同じ
// モード、mld_max_msf (64))、MCAST_MSFILTER の set と get (ip6_mc_msfilter と ip6_mc_msfget: 口の番号がそのまま合う
// もの)、/proc/net/igmp6 と /proc/net/mcfilter6、組あてに送ったものを自分で受けるときのしぼり (口の
// ipv6_chk_mcast_addr と、ソケットの inet6_mc_check)
// 出すだけのテスト: 手本の Linux は ip=dhcp の virtio-net (test/ldiff.sh --net mld6sf)
//   aios の中で: ./mld6sf      aarch64-linux-gnu-gcc -O2 -static -o mld6sf test/mld6sf.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <net/if.h>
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

static const char *en(int e) {
    switch (e) {
    case 0: return "ok";
    case EINVAL: return "EINVAL";
    case ENODEV: return "ENODEV";
    case EADDRINUSE: return "EADDRINUSE";
    case EADDRNOTAVAIL: return "EADDRNOTAVAIL";
    case ENOPROTOOPT: return "ENOPROTOOPT";
    case EPROTO: return "EPROTO";
    case EAGAIN: return "EAGAIN";
    case ENOBUFS: return "ENOBUFS";
    case EFAULT: return "EFAULT";
    case ENETUNREACH: return "ENETUNREACH";
    case EOPNOTSUPP: return "EOPNOTSUPP";
    default: {
        static char b[32];
        snprintf(b, sizeof b, "errno%d", e);
        return b;
    }
    }
}

static void ms_sleep(int ms) {
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    nanosleep(&t, NULL);
}

// eth0 の番地: link-local と SLAAC のもの (DAD が終わるまで待つ)
static char ll[64], gl[64];

static int wait_slaac(void) {
    for (int i = 0; i < 300; i++) {
        FILE *f = fopen("/proc/net/if_inet6", "r");
        char line[256];
        int ok = 0, tent = 0;
        while (f && fgets(line, sizeof line, f)) {
            unsigned idx, plen, scope, flags;
            char addr[40], name[32];
            if (sscanf(line, "%39s %x %x %x %x %31s", addr, &idx, &plen, &scope, &flags, name) == 6 && !strcmp(name, "eth0")) {
                char *out = scope == 0x20 ? ll : gl;
                int k = 0;
                for (int j = 0; j < 32; j++) {
                    out[k++] = addr[j];
                    if (j % 4 == 3 && j != 31)
                        out[k++] = ':';
                }
                out[k] = 0;
                struct in6_addr a;
                inet_pton(AF_INET6, out, &a);
                inet_ntop(AF_INET6, &a, out, 64);
                if (scope != 0x20)
                    ok = 1;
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

static struct in6_addr a6(const char *s) {
    struct in6_addr a;
    inet_pton(AF_INET6, s, &a);
    return a;
}

static const char *ntop(const struct in6_addr *a) {
    static char b[4][INET6_ADDRSTRLEN];
    static int k;
    k = (k + 1) & 3;
    inet_ntop(AF_INET6, a, b[k], sizeof b[k]);
    return b[k];
}

// 自分の番地は名前で出す (手本と aios で同じ MAC なので同じはずだが、ちがっても行がずれないように)
static const char *nm(const char *s) {
    if (!strcmp(s, gl))
        return "GLOBAL";
    if (!strcmp(s, ll))
        return "LINKLOCAL";
    return s;
}

static const char *optname(int opt) {
    switch (opt) {
    case IPV6_JOIN_GROUP: return "IPV6_JOIN_GROUP";
    case IPV6_LEAVE_GROUP: return "IPV6_LEAVE_GROUP";
    case MCAST_BLOCK_SOURCE: return "MCAST_BLOCK_SOURCE";
    case MCAST_UNBLOCK_SOURCE: return "MCAST_UNBLOCK_SOURCE";
    case MCAST_JOIN_SOURCE_GROUP: return "MCAST_JOIN_SOURCE_GROUP";
    case MCAST_LEAVE_SOURCE_GROUP: return "MCAST_LEAVE_SOURCE_GROUP";
    default: return "?";
    }
}

static int asm_opt(int s, int opt, const char *grp, int ifindex) {
    struct ipv6_mreq m = {.ipv6mr_multiaddr = a6(grp), .ipv6mr_interface = ifindex};
    int e = setsockopt(s, IPPROTO_IPV6, opt, &m, sizeof m) ? errno : 0;
    printf("%s %s if%d: %s\n", optname(opt), grp, ifindex, en(e));
    return e;
}

// struct group_source_req (口、組、送り元: sockaddr_storage の家族も選ぶ)
static int gsr_opt(int s, int opt, int ifindex, const char *grp, const char *src, int gfam, int sfam, int len) {
    unsigned char b[300];
    memset(b, 0, sizeof b);
    memcpy(b, &ifindex, 4);
    struct sockaddr_in6 *g = (void *)(b + 8), *r = (void *)(b + 136);
    g->sin6_family = gfam;
    g->sin6_addr = a6(grp);
    r->sin6_family = sfam;
    r->sin6_addr = a6(src);
    int e = setsockopt(s, IPPROTO_IPV6, opt, b, len) ? errno : 0;
    printf("%s if%d %s src %s", optname(opt), ifindex, grp, nm(src));
    if (gfam != AF_INET6 || sfam != AF_INET6)
        printf(" fam %d/%d", gfam, sfam);
    if (len != 264)
        printf(" len %d", len);
    printf(": %s\n", en(e));
    return e;
}

// MCAST_MSFILTER の set: struct group_filter (口、組、モード、数、送り元の sockaddr_storage)。len が 0 なら数に合う長さ
static void gf_set(int s, int ifindex, const char *grp, unsigned fmode, unsigned n, const char **srcs, int gfam, int sfam, int len) {
    static unsigned char b[144 + 128 * 70];
    memset(b, 0, sizeof b);
    memcpy(b, &ifindex, 4);
    struct sockaddr_in6 *g = (void *)(b + 8);
    g->sin6_family = gfam;
    g->sin6_addr = a6(grp);
    memcpy(b + 136, &fmode, 4);
    memcpy(b + 140, &n, 4);
    for (unsigned k = 0; k < n && k < 70; k++) {
        struct sockaddr_in6 *r = (void *)(b + 144 + 128 * k);
        r->sin6_family = sfam;
        r->sin6_addr = a6(srcs[k]);
    }
    if (!len)
        len = 144 + 128 * (n < 70 ? n : 70);
    int e = setsockopt(s, IPPROTO_IPV6, MCAST_MSFILTER, b, len) ? errno : 0;
    printf("MCAST_MSFILTER set if%d %s %s %u srcs", ifindex, grp, fmode == MCAST_INCLUDE ? "INCLUDE" : fmode == MCAST_EXCLUDE ? "EXCLUDE" : "mode?", n);
    if (gfam != AF_INET6 || sfam != AF_INET6)
        printf(" fam %d/%d", gfam, sfam);
    printf(" len %d: %s\n", len, en(e));
}

static void gf_get(int s, int ifindex, const char *grp, unsigned want, int gfam, int len) {
    static unsigned char b[144 + 128 * 12];
    memset(b, 0xee, sizeof b);
    memcpy(b, &ifindex, 4);
    struct sockaddr_in6 *g = (void *)(b + 8);
    memset(b + 8, 0, 128);
    g->sin6_family = gfam;
    g->sin6_addr = a6(grp);
    memcpy(b + 140, &want, 4);
    socklen_t l = len;
    if (getsockopt(s, IPPROTO_IPV6, MCAST_MSFILTER, b, &l)) {
        printf("MCAST_MSFILTER get if%d %s want %u len %d: %s\n", ifindex, grp, want, len, en(errno));
        return;
    }
    unsigned fmode, n;
    memcpy(&fmode, b + 136, 4);
    memcpy(&n, b + 140, 4);
    printf("MCAST_MSFILTER get if%d %s want %u len %d: optlen %u %s numsrc %u:", ifindex, grp, want, len, l, fmode == MCAST_INCLUDE ? "INCLUDE" : fmode == MCAST_EXCLUDE ? "EXCLUDE" : "?", n);
    for (unsigned k = 0; k < want && k < 12; k++) {
        struct sockaddr_in6 *r = (void *)(b + 144 + 128 * k);
        if (r->sin6_family == 0xeeee)
            printf(" -");
        else
            printf(" %d/%s/%u/%d", r->sin6_family, ntop(&r->sin6_addr), r->sin6_scope_id, b[144 + 128 * k + 127]);
    }
    printf("\n");
}

// /proc の行 (手本の Linux の sit0 は見ない)
static void proc_file(const char *path) {
    printf("-- %s\n", path);
    FILE *f = fopen(path, "r");
    if (!f) {
        printf("  open: %s\n", en(errno));
        return;
    }
    char line[256];
    while (fgets(line, sizeof line, f))
        if (!strstr(line, "sit0"))
            printf("  %s", line);
    fclose(f);
}

static int udp_on(int port, const char *addr, int scope) {
    int s = socket(AF_INET6, SOCK_DGRAM | SOCK_NONBLOCK, 0);
    int one = 1;
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_port = htons(port), .sin6_addr = a6(addr), .sin6_scope_id = scope};
    if (bind(s, (struct sockaddr *)&a, sizeof a))
        printf("bind %s:%d: %s\n", nm(addr), port, en(errno));
    return s;
}

static void send_to(int s, const char *dst, int port, const char *msg) {
    struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_port = htons(port), .sin6_addr = a6(dst)};
    int r = sendto(s, msg, strlen(msg), 0, (struct sockaddr *)&a, sizeof a);
    printf("send %s:%d %s: %s\n", dst, port, msg, r < 0 ? en(errno) : "ok");
}

static void recv_all(int s, const char *name) {
    int got = 0;
    for (;;) {
        char data[256];
        struct sockaddr_in6 from;
        socklen_t fl = sizeof from;
        int k = recvfrom(s, data, sizeof data - 1, MSG_DONTWAIT, (struct sockaddr *)&from, &fl);
        if (k < 0) {
            if (!got)
                printf("  %s: %s\n", name, en(errno));
            return;
        }
        got = 1;
        data[k] = 0;
        printf("  %s: \"%s\" from %s\n", name, data, nm(ntop(&from.sin6_addr)));
    }
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (!wait_slaac()) {
        printf("no SLAAC address on eth0\n");
        return 1;
    }
    const char *d2 = "2001:db8::2", *d3 = "2001:db8::3", *d4 = "2001:db8::4";

    printf("== group_source_req\n");
    int u = socket(AF_INET6, SOCK_DGRAM, 0);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "ff0e::1:1", d2, AF_INET6, AF_INET6, 263);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "ff0e::1:1", d2, AF_INET, AF_INET6, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "ff0e::1:1", d2, AF_INET6, 0, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 9, "ff0e::1:1", d2, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "2001:db8::1", d2, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_BLOCK_SOURCE, 0, "ff0e::1:1", d2, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_UNBLOCK_SOURCE, 0, "ff0e::1:1", d2, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_LEAVE_SOURCE_GROUP, 0, "ff0e::1:1", d2, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "ff0e::1:1", d2, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "ff0e::1:1", d2, AF_INET6, AF_INET6, 300);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 2, "ff0e::1:1", d3, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 2, "ff0e::1:1", "2001:db8::1", AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_BLOCK_SOURCE, 2, "ff0e::1:1", d4, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_UNBLOCK_SOURCE, 2, "ff0e::1:1", d4, AF_INET6, AF_INET6, 264);
    asm_opt(u, IPV6_JOIN_GROUP, "ff0e::1:1", 0);
    asm_opt(u, IPV6_JOIN_GROUP, "ff0e::1:1", 2);
    // 同じ組を lo にも (口の番号がちがえば入れる)
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 1, "ff0e::1:1", "::1", AF_INET6, AF_INET6, 264);
    gf_get(u, 0, "ff0e::1:1", 4, AF_INET6, 1024);
    gf_get(u, 2, "ff0e::1:1", 4, AF_INET6, 1024);
    gf_get(u, 2, "ff0e::1:1", 1, AF_INET6, 1024);
    gf_get(u, 1, "ff0e::1:1", 4, AF_INET6, 1024);
    gf_get(u, 2, "ff0e::1:1", 4, AF_INET, 1024);
    gf_get(u, 2, "ff0e::1:1", 4, AF_INET6, 100);
    gf_get(u, 2, "2001:db8::1", 4, AF_INET6, 1024);
    gf_get(u, 3, "ff0e::1:1", 4, AF_INET6, 1024);
    proc_file("/proc/net/igmp6");
    proc_file("/proc/net/mcfilter6");
    // 口が 0 なら新しく入ったもの (lo のもの) を見る
    gsr_opt(u, MCAST_LEAVE_SOURCE_GROUP, 0, "ff0e::1:1", d2, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_LEAVE_SOURCE_GROUP, 2, "ff0e::1:1", d2, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_LEAVE_SOURCE_GROUP, 2, "ff0e::1:1", d2, AF_INET6, AF_INET6, 264);
    gf_get(u, 2, "ff0e::1:1", 4, AF_INET6, 1024);
    gsr_opt(u, MCAST_LEAVE_SOURCE_GROUP, 2, "ff0e::1:1", "2001:db8::1", AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_LEAVE_SOURCE_GROUP, 2, "ff0e::1:1", d3, AF_INET6, AF_INET6, 264);
    gf_get(u, 2, "ff0e::1:1", 4, AF_INET6, 1024);
    gsr_opt(u, MCAST_LEAVE_SOURCE_GROUP, 0, "ff0e::1:1", "::1", AF_INET6, AF_INET6, 264);
    gf_get(u, 1, "ff0e::1:1", 4, AF_INET6, 1024);
    proc_file("/proc/net/mcfilter6");

    printf("== exclude\n");
    asm_opt(u, IPV6_JOIN_GROUP, "ff0e::1:2", 0);
    gf_get(u, 2, "ff0e::1:2", 4, AF_INET6, 1024);
    gsr_opt(u, MCAST_BLOCK_SOURCE, 0, "ff0e::1:2", d2, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_BLOCK_SOURCE, 2, "ff0e::1:2", d3, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_BLOCK_SOURCE, 2, "ff0e::1:2", d3, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 2, "ff0e::1:2", d4, AF_INET6, AF_INET6, 264);
    gf_get(u, 2, "ff0e::1:2", 4, AF_INET6, 1024);
    proc_file("/proc/net/mcfilter6");
    gsr_opt(u, MCAST_UNBLOCK_SOURCE, 2, "ff0e::1:2", d2, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_UNBLOCK_SOURCE, 2, "ff0e::1:2", d2, AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_UNBLOCK_SOURCE, 2, "ff0e::1:2", d3, AF_INET6, AF_INET6, 264);
    gf_get(u, 2, "ff0e::1:2", 4, AF_INET6, 1024);
    // 送り元の表が空になった (EXCLUDE): IPv4 とちがって INCLUDE に変えられる
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 2, "ff0e::1:2", d4, AF_INET6, AF_INET6, 264);
    // 送り元の表がないなら、ASM から INCLUDE に変わる
    asm_opt(u, IPV6_JOIN_GROUP, "ff0e::1:3", 2);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 2, "ff0e::1:3", d4, AF_INET6, AF_INET6, 264);
    gf_get(u, 2, "ff0e::1:3", 4, AF_INET6, 1024);
    // mld_max_msf (64)
    int ok = 0, e = 0;
    asm_opt(u, IPV6_JOIN_GROUP, "ff0e::1:4", 2);
    for (int k = 0; k < 66; k++) {
        char src[64];
        snprintf(src, sizeof src, "2001:db8:3::%x", k + 1);
        unsigned char b[264];
        memset(b, 0, sizeof b);
        int two = 2;
        memcpy(b, &two, 4);
        struct sockaddr_in6 *g = (void *)(b + 8), *r = (void *)(b + 136);
        g->sin6_family = AF_INET6;
        g->sin6_addr = a6("ff0e::1:4");
        r->sin6_family = AF_INET6;
        r->sin6_addr = a6(src);
        if (setsockopt(u, IPPROTO_IPV6, MCAST_BLOCK_SOURCE, b, sizeof b)) {
            e = errno;
            break;
        }
        ok++;
    }
    printf("block 66 sources: %d ok, then %s\n", ok, en(e));
    gf_get(u, 2, "ff0e::1:4", 2, AF_INET6, 1024);
    asm_opt(u, IPV6_LEAVE_GROUP, "ff0e::1:4", 0);
    proc_file("/proc/net/igmp6");
    proc_file("/proc/net/mcfilter6");

    printf("== tcp\n");
    int t = socket(AF_INET6, SOCK_STREAM, 0);
    gsr_opt(t, MCAST_JOIN_SOURCE_GROUP, 0, "ff0e::1:5", d2, AF_INET6, AF_INET6, 264);
    gf_set(t, 2, "ff0e::1:5", MCAST_EXCLUDE, 0, NULL, AF_INET6, AF_INET6, 0);
    gf_get(t, 2, "ff0e::1:5", 4, AF_INET6, 1024);
    asm_opt(t, IPV6_JOIN_GROUP, "ff0e::1:6", 0);
    close(t);

    printf("== MCAST_MSFILTER\n");
    const char *ab[] = {d2, d3, d4};
    const char *many[70];
    char manyb[70][32];
    for (int k = 0; k < 70; k++) {
        snprintf(manyb[k], sizeof manyb[k], "2001:db8:4::%x", k + 1);
        many[k] = manyb[k];
    }
    gf_set(u, 2, "ff0e::2:1", MCAST_EXCLUDE, 0, NULL, AF_INET6, AF_INET6, 140);
    gf_set(u, 2, "ff0e::2:1", MCAST_EXCLUDE, 65, many, AF_INET6, AF_INET6, 0);
    gf_set(u, 2, "ff0e::2:1", MCAST_EXCLUDE, 2, ab, AF_INET6, AF_INET6, 144 + 128);
    gf_set(u, 2, "ff0e::2:1", 5, 0, NULL, AF_INET6, AF_INET6, 0);
    gf_set(u, 2, "2001:db8::1", MCAST_EXCLUDE, 0, NULL, AF_INET6, AF_INET6, 0);
    gf_set(u, 9, "ff0e::2:1", MCAST_EXCLUDE, 0, NULL, AF_INET6, AF_INET6, 0);
    gf_set(u, 2, "ff0e::2:1", MCAST_INCLUDE, 0, NULL, AF_INET6, AF_INET6, 0);
    gf_set(u, 2, "ff0e::2:1", MCAST_EXCLUDE, 2, ab, AF_INET6, AF_INET6, 0);
    asm_opt(u, IPV6_JOIN_GROUP, "ff0e::2:1", 2);
    gf_set(u, 0, "ff0e::2:1", MCAST_EXCLUDE, 2, ab, AF_INET6, AF_INET6, 0);
    gf_set(u, 2, "ff0e::2:1", MCAST_EXCLUDE, 2, ab, AF_INET, AF_INET, 0);
    gf_get(u, 2, "ff0e::2:1", 4, AF_INET6, 1024);
    proc_file("/proc/net/mcfilter6");
    gf_set(u, 2, "ff0e::2:1", MCAST_EXCLUDE, 64, many, AF_INET6, AF_INET6, 0);
    gf_get(u, 2, "ff0e::2:1", 2, AF_INET6, 1024);
    gf_set(u, 2, "ff0e::2:1", MCAST_INCLUDE, 3, ab, AF_INET6, AF_INET6, 0);
    gf_get(u, 2, "ff0e::2:1", 4, AF_INET6, 1024);
    proc_file("/proc/net/mcfilter6");
    gsr_opt(u, MCAST_BLOCK_SOURCE, 2, "ff0e::2:1", "2001:db8::5", AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 2, "ff0e::2:1", "2001:db8::5", AF_INET6, AF_INET6, 264);
    gf_set(u, 2, "ff0e::2:1", MCAST_EXCLUDE, 0, NULL, AF_INET6, AF_INET6, 0);
    gf_get(u, 2, "ff0e::2:1", 4, AF_INET6, 1024);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 2, "ff0e::2:1", "2001:db8::6", AF_INET6, AF_INET6, 264);
    gsr_opt(u, MCAST_BLOCK_SOURCE, 2, "ff0e::2:1", "2001:db8::6", AF_INET6, AF_INET6, 264);
    gf_get(u, 2, "ff0e::2:1", 4, AF_INET6, 1024);
    gf_set(u, 2, "ff0e::2:1", MCAST_INCLUDE, 0, NULL, AF_INET6, AF_INET6, 0);
    gf_get(u, 2, "ff0e::2:1", 4, AF_INET6, 1024);
    gf_set(u, 2, "ff0e::2:1", MCAST_INCLUDE, 0, NULL, AF_INET6, AF_INET6, 0);
    close(u);
    proc_file("/proc/net/igmp6");
    proc_file("/proc/net/mcfilter6");

    printf("== deliver on eth0\n");
    // 自分あてに折りかえしたもの: 口の組の送り元のしぼり (ip6_finish_output2 の ipv6_chk_mcast_addr) と、ソケットごとの
    // しぼり (inet6_mc_check)。送り元は eth0 の SLAAC の番地 (GLOBAL) か link-local (LINKLOCAL)
    const char *grp = "ff0e::5:1";
    int ra = udp_on(6100, "::", 0), rb = udp_on(6100, "::", 0), rc = udp_on(6100, "::", 0), rd = udp_on(6100, "::", 0), re = udp_on(6100, "::", 0);
    gsr_opt(ra, MCAST_JOIN_SOURCE_GROUP, 2, grp, gl, AF_INET6, AF_INET6, 264);
    gsr_opt(rb, MCAST_JOIN_SOURCE_GROUP, 2, grp, ll, AF_INET6, AF_INET6, 264);
    asm_opt(rc, IPV6_JOIN_GROUP, grp, 2);
    gsr_opt(rc, MCAST_BLOCK_SOURCE, 2, grp, gl, AF_INET6, AF_INET6, 264);
    asm_opt(rd, IPV6_JOIN_GROUP, grp, 2);
    int tg = udp_on(0, gl, 0), tl = udp_on(0, ll, 2);
    int two = 2;
    setsockopt(tg, IPPROTO_IPV6, IPV6_MULTICAST_IF, &two, sizeof two);
    setsockopt(tl, IPPROTO_IPV6, IPV6_MULTICAST_IF, &two, sizeof two);
    send_to(tg, grp, 6100, "one global");
    send_to(tl, grp, 6100, "one link-local");
    ms_sleep(200);
    recv_all(ra, "include GLOBAL");
    recv_all(rb, "include LINKLOCAL");
    recv_all(rc, "exclude GLOBAL");
    recv_all(rd, "any source");
    recv_all(re, "not joined");
    // ASM と INCLUDE {GLOBAL} が出ると、口は GLOBAL をしぼる (EXCLUDE {GLOBAL} と INCLUDE {LINKLOCAL})
    close(ra);
    close(rd);
    send_to(tg, grp, 6100, "two global");
    send_to(tl, grp, 6100, "two link-local");
    ms_sleep(200);
    recv_all(rb, "include LINKLOCAL");
    recv_all(rc, "exclude GLOBAL");
    recv_all(re, "not joined");
    // 送り元の表をかえる
    gf_set(rc, 2, grp, MCAST_EXCLUDE, 0, NULL, AF_INET6, AF_INET6, 0);
    send_to(tg, grp, 6100, "three global");
    ms_sleep(200);
    recv_all(rb, "include LINKLOCAL");
    recv_all(rc, "exclude none");
    recv_all(re, "not joined");
    // IPV6_MULTICAST_ALL を切ると、入っていないソケットは受けない
    int zero = 0;
    setsockopt(re, IPPROTO_IPV6, IPV6_MULTICAST_ALL, &zero, sizeof zero);
    send_to(tl, grp, 6100, "four link-local");
    ms_sleep(200);
    recv_all(re, "not joined, mc_all 0");
    recv_all(rb, "include LINKLOCAL");
    close(rb);
    close(rc);
    close(re);
    close(tg);
    close(tl);
    proc_file("/proc/net/igmp6");
    proc_file("/proc/net/mcfilter6");
    return 0;
}
