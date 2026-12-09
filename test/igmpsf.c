// IPv4 の送り元をしぼるマルチキャスト (Linux の net/ipv4/igmp.c と ip_sockglue.c): IP_ADD_SOURCE_MEMBERSHIP /
// DROP_SOURCE_MEMBERSHIP / BLOCK_SOURCE / UNBLOCK_SOURCE (ip_mc_source: 前に入っていること、同じモード、
// igmp_max_msf (10))、MCAST_JOIN_SOURCE_GROUP など (struct group_source_req)、IP_MSFILTER と MCAST_MSFILTER の
// set と get (ip_mc_msfilter、ip_mc_msfget、ip_mc_gsfget)、/proc/net/mcfilter と /proc/net/igmp、組あてに送った
// ものを自分で受けるときのしぼり (口の ip_check_mc_rcu と、ソケットの ip_mc_sf_allow)
// 出すだけのテスト: 手本の Linux は ip=dhcp の virtio-net (test/ldiff.sh --net igmpsf)
//   aios の中で: ./igmpsf      aarch64-linux-gnu-gcc -O2 -static -o igmpsf test/igmpsf.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <net/if.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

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
    case EAGAIN: return "EAGAIN";
    case ENOBUFS: return "ENOBUFS";
    case EFAULT: return "EFAULT";
    case ESRCH: return "ESRCH";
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

// eth0 の IPv4 の番地 (DHCP) ができるまで
static int wait_addr(void) {
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    for (int i = 0; i < 300; i++) {
        struct ifreq r;
        memset(&r, 0, sizeof r);
        strcpy(r.ifr_name, "eth0");
        if (!ioctl(s, SIOCGIFADDR, &r) && ((struct sockaddr_in *)&r.ifr_addr)->sin_addr.s_addr) {
            close(s);
            return 1;
        }
        ms_sleep(100);
    }
    close(s);
    return 0;
}

static unsigned a4(const char *s) {
    struct in_addr a;
    inet_pton(AF_INET, s, &a);
    return a.s_addr;
}

static const char *ntoa(unsigned a) {
    static char b[4][INET_ADDRSTRLEN];
    static int k;
    k = (k + 1) & 3;
    inet_ntop(AF_INET, &a, b[k], sizeof b[k]);
    return b[k];
}

static const char *optname(int opt) {
    switch (opt) {
    case IP_ADD_MEMBERSHIP: return "IP_ADD_MEMBERSHIP";
    case IP_DROP_MEMBERSHIP: return "IP_DROP_MEMBERSHIP";
    case IP_UNBLOCK_SOURCE: return "IP_UNBLOCK_SOURCE";
    case IP_BLOCK_SOURCE: return "IP_BLOCK_SOURCE";
    case IP_ADD_SOURCE_MEMBERSHIP: return "IP_ADD_SOURCE_MEMBERSHIP";
    case IP_DROP_SOURCE_MEMBERSHIP: return "IP_DROP_SOURCE_MEMBERSHIP";
    case MCAST_BLOCK_SOURCE: return "MCAST_BLOCK_SOURCE";
    case MCAST_UNBLOCK_SOURCE: return "MCAST_UNBLOCK_SOURCE";
    case MCAST_JOIN_SOURCE_GROUP: return "MCAST_JOIN_SOURCE_GROUP";
    case MCAST_LEAVE_SOURCE_GROUP: return "MCAST_LEAVE_SOURCE_GROUP";
    default: return "?";
    }
}

// ip_mreq_source (組、口の番地、送り元) を長さ len で
static int src_opt(int s, int opt, const char *grp, const char *iface, const char *src, int len) {
    unsigned char b[32];
    memset(b, 0, sizeof b);
    unsigned g = a4(grp), i = a4(iface), r = a4(src);
    memcpy(b, &g, 4);
    memcpy(b + 4, &i, 4);
    memcpy(b + 8, &r, 4);
    int e = setsockopt(s, IPPROTO_IP, opt, b, len) ? errno : 0;
    printf("%s %s src %s", optname(opt), grp, src);
    if (len != 12)
        printf(" len %d", len);
    printf(": %s\n", en(e));
    return e;
}

static int asm_opt(int s, int opt, const char *grp, int ifindex) {
    struct ip_mreqn m = {.imr_ifindex = ifindex};
    m.imr_multiaddr.s_addr = a4(grp);
    int e = setsockopt(s, IPPROTO_IP, opt, &m, sizeof m) ? errno : 0;
    printf("%s %s if%d: %s\n", optname(opt), grp, ifindex, en(e));
    return e;
}

// struct group_source_req (口、組、送り元: sockaddr_storage の家族も選ぶ)
static int gsr_opt(int s, int opt, int ifindex, const char *grp, const char *src, int gfam, int sfam, int len) {
    unsigned char b[300];
    memset(b, 0, sizeof b);
    memcpy(b, &ifindex, 4);
    struct sockaddr_in *g = (void *)(b + 8), *r = (void *)(b + 136);
    g->sin_family = gfam;
    g->sin_addr.s_addr = a4(grp);
    r->sin_family = sfam;
    r->sin_addr.s_addr = a4(src);
    int e = setsockopt(s, IPPROTO_IP, opt, b, len) ? errno : 0;
    printf("%s if%d %s src %s", optname(opt), ifindex, grp, src);
    if (gfam != AF_INET || sfam != AF_INET)
        printf(" fam %d/%d", gfam, sfam);
    if (len != 264)
        printf(" len %d", len);
    printf(": %s\n", en(e));
    return e;
}

// IP_MSFILTER の set: ip_msfilter (組、口の番地、モード、数、送り元)。len が 0 なら数に合う長さ
static void msf_set(int s, const char *grp, const char *iface, unsigned fmode, unsigned n, const char **srcs, int len) {
    unsigned char b[256];
    memset(b, 0, sizeof b);
    unsigned g = a4(grp), i = a4(iface);
    memcpy(b, &g, 4);
    memcpy(b + 4, &i, 4);
    memcpy(b + 8, &fmode, 4);
    memcpy(b + 12, &n, 4);
    for (unsigned k = 0; k < n && k < 50; k++) {
        unsigned r = a4(srcs[k]);
        memcpy(b + 16 + 4 * k, &r, 4);
    }
    if (!len)
        len = 16 + 4 * (n < 50 ? n : 50);
    int e = setsockopt(s, IPPROTO_IP, IP_MSFILTER, b, len) ? errno : 0;
    printf("IP_MSFILTER set %s %s %u srcs len %d: %s\n", grp, fmode == MCAST_INCLUDE ? "INCLUDE" : fmode == MCAST_EXCLUDE ? "EXCLUDE" : "mode?", n, len, en(e));
}

// IP_MSFILTER の get: 送り元を want まで (len はわたす長さ)
static void msf_get(int s, const char *grp, const char *iface, unsigned want, int len) {
    unsigned char b[256];
    memset(b, 0xee, sizeof b);
    unsigned g = a4(grp), i = a4(iface);
    memcpy(b, &g, 4);
    memcpy(b + 4, &i, 4);
    memcpy(b + 12, &want, 4);
    socklen_t l = len;
    if (getsockopt(s, IPPROTO_IP, IP_MSFILTER, b, &l)) {
        printf("IP_MSFILTER get %s want %u len %d: %s\n", grp, want, len, en(errno));
        return;
    }
    unsigned fmode, n;
    memcpy(&fmode, b + 8, 4);
    memcpy(&n, b + 12, 4);
    printf("IP_MSFILTER get %s want %u len %d: optlen %u %s numsrc %u:", grp, want, len, l, fmode == MCAST_INCLUDE ? "INCLUDE" : fmode == MCAST_EXCLUDE ? "EXCLUDE" : "?", n);
    for (unsigned k = 0; k < want && k < 16; k++) {
        unsigned r;
        memcpy(&r, b + 16 + 4 * k, 4);
        printf(" %s", r == 0xeeeeeeee ? "-" : ntoa(r));
    }
    printf("\n");
}

// MCAST_MSFILTER の set: struct group_filter (口、組、モード、数、送り元の sockaddr_storage)
static void gf_set(int s, int ifindex, const char *grp, unsigned fmode, unsigned n, const char **srcs, int gfam, int sfam, int len) {
    static unsigned char b[144 + 128 * 12];
    memset(b, 0, sizeof b);
    memcpy(b, &ifindex, 4);
    struct sockaddr_in *g = (void *)(b + 8);
    g->sin_family = gfam;
    g->sin_addr.s_addr = a4(grp);
    memcpy(b + 136, &fmode, 4);
    memcpy(b + 140, &n, 4);
    for (unsigned k = 0; k < n && k < 12; k++) {
        struct sockaddr_in *r = (void *)(b + 144 + 128 * k);
        r->sin_family = sfam;
        r->sin_addr.s_addr = a4(srcs[k]);
    }
    if (!len)
        len = 144 + 128 * (n < 12 ? n : 12);
    int e = setsockopt(s, IPPROTO_IP, MCAST_MSFILTER, b, len) ? errno : 0;
    printf("MCAST_MSFILTER set if%d %s %s %u srcs", ifindex, grp, fmode == MCAST_INCLUDE ? "INCLUDE" : fmode == MCAST_EXCLUDE ? "EXCLUDE" : "mode?", n);
    if (gfam != AF_INET || sfam != AF_INET)
        printf(" fam %d/%d", gfam, sfam);
    printf(" len %d: %s\n", len, en(e));
}

static void gf_get(int s, int ifindex, const char *grp, unsigned want, int gfam, int len) {
    static unsigned char b[144 + 128 * 12];
    memset(b, 0xee, sizeof b);
    memcpy(b, &ifindex, 4);
    struct sockaddr_in *g = (void *)(b + 8);
    memset(b + 8, 0, 128);
    g->sin_family = gfam;
    g->sin_addr.s_addr = a4(grp);
    memcpy(b + 140, &want, 4);
    socklen_t l = len;
    if (getsockopt(s, IPPROTO_IP, MCAST_MSFILTER, b, &l)) {
        printf("MCAST_MSFILTER get if%d %s want %u len %d: %s\n", ifindex, grp, want, len, en(errno));
        return;
    }
    unsigned fmode, n;
    memcpy(&fmode, b + 136, 4);
    memcpy(&n, b + 140, 4);
    printf("MCAST_MSFILTER get if%d %s want %u len %d: optlen %u %s numsrc %u:", ifindex, grp, want, len, l, fmode == MCAST_INCLUDE ? "INCLUDE" : fmode == MCAST_EXCLUDE ? "EXCLUDE" : "?", n);
    for (unsigned k = 0; k < want && k < 12; k++) {
        struct sockaddr_in *r = (void *)(b + 144 + 128 * k);
        if (r->sin_family == 0xeeee)
            printf(" -");
        else
            printf(" %d/%s/%d", r->sin_family, ntoa(r->sin_addr.s_addr), b[144 + 128 * k + 127]);
    }
    printf("\n");
}

static void proc_file(const char *path) {
    printf("-- %s\n", path);
    FILE *f = fopen(path, "r");
    if (!f) {
        printf("  open: %s\n", en(errno));
        return;
    }
    char line[256];
    while (fgets(line, sizeof line, f))
        printf("  %s", line);
    fclose(f);
}

static int udp_on(int port, const char *addr) {
    int s = socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0);
    int one = 1;
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    a.sin_addr.s_addr = a4(addr);
    if (bind(s, (struct sockaddr *)&a, sizeof a))
        printf("bind %s:%d: %s\n", addr, port, en(errno));
    return s;
}

static void send_to(int s, const char *dst, int port, const char *msg) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    a.sin_addr.s_addr = a4(dst);
    int r = sendto(s, msg, strlen(msg), 0, (struct sockaddr *)&a, sizeof a);
    printf("send %s:%d %s: %s\n", dst, port, msg, r < 0 ? en(errno) : "ok");
}

static void recv_all(int s, const char *name) {
    int got = 0;
    for (;;) {
        char data[256];
        struct sockaddr_in from;
        socklen_t fl = sizeof from;
        int k = recvfrom(s, data, sizeof data - 1, MSG_DONTWAIT, (struct sockaddr *)&from, &fl);
        if (k < 0) {
            if (!got)
                printf("  %s: %s\n", name, en(errno));
            return;
        }
        got = 1;
        data[k] = 0;
        printf("  %s: \"%s\" from %s\n", name, data, ntoa(from.sin_addr.s_addr));
    }
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (!wait_addr()) {
        printf("no IPv4 address on eth0\n");
        return 1;
    }
    const char *any = "0.0.0.0";

    printf("== ip_mreq_source\n");
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    src_opt(s, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.1", any, "10.0.2.2", 8);
    src_opt(s, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.1", any, "10.0.2.2", 16);
    src_opt(s, IP_ADD_SOURCE_MEMBERSHIP, "10.0.0.1", any, "10.0.2.2", 12);
    src_opt(s, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.1", "192.0.2.1", "10.0.2.2", 12);
    src_opt(s, IP_BLOCK_SOURCE, "239.2.0.1", any, "10.0.2.2", 12);
    src_opt(s, IP_UNBLOCK_SOURCE, "239.2.0.1", any, "10.0.2.2", 12);
    src_opt(s, IP_DROP_SOURCE_MEMBERSHIP, "239.2.0.1", any, "10.0.2.2", 12);
    src_opt(s, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.1", any, "10.0.2.2", 12);
    src_opt(s, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.1", any, "10.0.2.2", 12);
    src_opt(s, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.1", any, "10.0.2.3", 12);
    src_opt(s, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.1", any, "10.0.2.1", 12);
    src_opt(s, IP_BLOCK_SOURCE, "239.2.0.1", any, "10.0.2.4", 12);
    asm_opt(s, IP_ADD_MEMBERSHIP, "239.2.0.1", 0);
    msf_get(s, "239.2.0.1", any, 4, 64);
    proc_file("/proc/net/mcfilter");
    src_opt(s, IP_DROP_SOURCE_MEMBERSHIP, "239.2.0.1", any, "10.0.2.9", 12);
    src_opt(s, IP_DROP_SOURCE_MEMBERSHIP, "239.2.0.1", any, "10.0.2.2", 12);
    msf_get(s, "239.2.0.1", any, 4, 64);
    src_opt(s, IP_DROP_SOURCE_MEMBERSHIP, "239.2.0.1", any, "10.0.2.3", 12);
    src_opt(s, IP_DROP_SOURCE_MEMBERSHIP, "239.2.0.1", any, "10.0.2.1", 12);
    msf_get(s, "239.2.0.1", any, 4, 64);
    proc_file("/proc/net/igmp");
    proc_file("/proc/net/mcfilter");

    printf("== exclude\n");
    asm_opt(s, IP_ADD_MEMBERSHIP, "239.2.0.2", 0);
    msf_get(s, "239.2.0.2", any, 4, 64);
    src_opt(s, IP_BLOCK_SOURCE, "239.2.0.2", any, "10.0.2.2", 12);
    src_opt(s, IP_BLOCK_SOURCE, "239.2.0.2", any, "10.0.2.3", 12);
    src_opt(s, IP_BLOCK_SOURCE, "239.2.0.2", any, "10.0.2.3", 12);
    src_opt(s, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.2", any, "10.0.2.4", 12);
    msf_get(s, "239.2.0.2", any, 4, 64);
    proc_file("/proc/net/mcfilter");
    src_opt(s, IP_UNBLOCK_SOURCE, "239.2.0.2", any, "10.0.2.2", 12);
    src_opt(s, IP_UNBLOCK_SOURCE, "239.2.0.2", any, "10.0.2.2", 12);
    src_opt(s, IP_UNBLOCK_SOURCE, "239.2.0.2", any, "10.0.2.3", 12);
    msf_get(s, "239.2.0.2", any, 4, 64);
    // 送り元の表はあるが空 (EXCLUDE): INCLUDE には変えられない
    src_opt(s, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.2", any, "10.0.2.4", 12);
    // 送り元の表がないなら、ASM から INCLUDE に変わる
    asm_opt(s, IP_ADD_MEMBERSHIP, "239.2.0.3", 0);
    src_opt(s, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.3", any, "10.0.2.4", 12);
    msf_get(s, "239.2.0.3", any, 4, 64);
    // igmp_max_msf (10)
    char ip[16][16];
    int ok = 0, e = 0;
    asm_opt(s, IP_ADD_MEMBERSHIP, "239.2.0.4", 0);
    for (int k = 0; k < 12; k++) {
        snprintf(ip[k % 16], 16, "10.0.3.%d", k + 1);
        unsigned char b[12];
        unsigned g = a4("239.2.0.4"), r = a4(ip[k % 16]);
        memset(b, 0, sizeof b);
        memcpy(b, &g, 4);
        memcpy(b + 8, &r, 4);
        if (setsockopt(s, IPPROTO_IP, IP_BLOCK_SOURCE, b, 12)) {
            e = errno;
            break;
        }
        ok++;
    }
    printf("block 12 sources: %d ok, then %s\n", ok, en(e));
    msf_get(s, "239.2.0.4", any, 2, 64);
    asm_opt(s, IP_DROP_MEMBERSHIP, "239.2.0.4", 0);
    proc_file("/proc/net/igmp");
    proc_file("/proc/net/mcfilter");

    printf("== tcp\n");
    int t = socket(AF_INET, SOCK_STREAM, 0);
    src_opt(t, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.5", any, "10.0.2.2", 12);
    gsr_opt(t, MCAST_JOIN_SOURCE_GROUP, 0, "239.2.0.6", "10.0.2.2", AF_INET, AF_INET, 264);
    msf_set(t, "239.2.0.5", any, MCAST_EXCLUDE, 0, NULL, 0);
    close(t);

    printf("== group_source_req\n");
    int u = socket(AF_INET, SOCK_DGRAM, 0);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "239.2.1.1", "10.0.2.2", AF_INET, AF_INET, 136);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "239.2.1.1", "10.0.2.2", AF_INET, AF_INET, 300);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "239.2.1.1", "10.0.2.2", AF_INET6, AF_INET, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "239.2.1.1", "10.0.2.2", AF_INET, 0, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 9, "239.2.1.1", "10.0.2.2", AF_INET, AF_INET, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "10.1.1.1", "10.0.2.2", AF_INET, AF_INET, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 0, "239.2.1.1", "10.0.2.2", AF_INET, AF_INET, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 2, "239.2.1.1", "10.0.2.3", AF_INET, AF_INET, 264);
    gsr_opt(u, MCAST_BLOCK_SOURCE, 2, "239.2.1.1", "10.0.2.4", AF_INET, AF_INET, 264);
    gsr_opt(u, MCAST_UNBLOCK_SOURCE, 2, "239.2.1.1", "10.0.2.4", AF_INET, AF_INET, 264);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 1, "239.2.1.1", "127.0.0.1", AF_INET, AF_INET, 264);
    gf_get(u, 0, "239.2.1.1", 4, AF_INET, 1024);
    gf_get(u, 2, "239.2.1.1", 4, AF_INET, 1024);
    gf_get(u, 2, "239.2.1.1", 1, AF_INET, 1024);
    gf_get(u, 1, "239.2.1.1", 4, AF_INET, 1024);
    gf_get(u, 2, "239.2.1.1", 4, AF_INET6, 1024);
    gf_get(u, 2, "239.2.1.1", 4, AF_INET, 100);
    gf_get(u, 2, "10.1.1.1", 4, AF_INET, 1024);
    gf_get(u, 3, "239.2.1.1", 4, AF_INET, 1024);
    msf_get(u, "239.2.1.1", any, 4, 64);
    msf_get(u, "239.2.1.1", "127.0.0.1", 4, 64);
    msf_get(u, "239.2.1.1", any, 1, 64);
    msf_get(u, "239.2.1.1", any, 4, 12);
    msf_get(u, "10.1.1.1", any, 4, 64);
    msf_get(u, "239.2.1.1", "192.0.2.1", 4, 64);
    proc_file("/proc/net/igmp");
    proc_file("/proc/net/mcfilter");
    gsr_opt(u, MCAST_LEAVE_SOURCE_GROUP, 2, "239.2.1.1", "10.0.2.2", AF_INET, AF_INET, 264);
    gsr_opt(u, MCAST_LEAVE_SOURCE_GROUP, 2, "239.2.1.1", "10.0.2.2", AF_INET, AF_INET, 264);
    gsr_opt(u, MCAST_LEAVE_SOURCE_GROUP, 1, "239.2.1.1", "127.0.0.1", AF_INET, AF_INET, 264);
    gf_get(u, 1, "239.2.1.1", 4, AF_INET, 1024);
    proc_file("/proc/net/mcfilter");

    printf("== IP_MSFILTER\n");
    const char *ab[] = {"10.0.2.2", "10.0.2.3", "10.0.2.4"};
    const char *eleven[11] = {"10.0.4.1", "10.0.4.2", "10.0.4.3", "10.0.4.4", "10.0.4.5", "10.0.4.6", "10.0.4.7", "10.0.4.8", "10.0.4.9", "10.0.4.10", "10.0.4.11"};
    msf_set(u, "239.2.2.1", any, MCAST_EXCLUDE, 0, NULL, 12);
    msf_set(u, "239.2.2.1", any, MCAST_EXCLUDE, 2, ab, 20);
    msf_set(u, "239.2.2.1", any, MCAST_EXCLUDE, 11, eleven, 0);
    msf_set(u, "239.2.2.1", any, 5, 0, NULL, 0);
    msf_set(u, "10.2.2.1", any, MCAST_EXCLUDE, 0, NULL, 0);
    msf_set(u, "239.2.2.1", "192.0.2.1", MCAST_EXCLUDE, 0, NULL, 0);
    msf_set(u, "239.2.2.1", any, MCAST_EXCLUDE, 2, ab, 0);
    msf_set(u, "239.2.2.1", any, MCAST_INCLUDE, 0, NULL, 0);
    asm_opt(u, IP_ADD_MEMBERSHIP, "239.2.2.1", 0);
    msf_set(u, "239.2.2.1", any, MCAST_EXCLUDE, 2, ab, 0);
    msf_get(u, "239.2.2.1", any, 4, 64);
    proc_file("/proc/net/mcfilter");
    msf_set(u, "239.2.2.1", any, MCAST_EXCLUDE, 10, eleven, 0);
    msf_get(u, "239.2.2.1", any, 2, 64);
    msf_set(u, "239.2.2.1", any, MCAST_INCLUDE, 3, ab, 0);
    msf_get(u, "239.2.2.1", any, 4, 64);
    proc_file("/proc/net/mcfilter");
    src_opt(u, IP_BLOCK_SOURCE, "239.2.2.1", any, "10.0.2.5", 12);
    src_opt(u, IP_ADD_SOURCE_MEMBERSHIP, "239.2.2.1", any, "10.0.2.5", 12);
    msf_set(u, "239.2.2.1", any, MCAST_EXCLUDE, 0, NULL, 0);
    msf_get(u, "239.2.2.1", any, 4, 64);
    src_opt(u, IP_ADD_SOURCE_MEMBERSHIP, "239.2.2.1", any, "10.0.2.6", 12);
    src_opt(u, IP_BLOCK_SOURCE, "239.2.2.1", any, "10.0.2.6", 12);
    msf_get(u, "239.2.2.1", any, 4, 64);
    msf_set(u, "239.2.2.1", any, MCAST_INCLUDE, 0, NULL, 0);
    msf_get(u, "239.2.2.1", any, 4, 64);
    msf_set(u, "239.2.2.1", any, MCAST_INCLUDE, 0, NULL, 0);
    proc_file("/proc/net/igmp");

    printf("== MCAST_MSFILTER\n");
    gf_set(u, 0, "239.2.3.1", MCAST_EXCLUDE, 0, NULL, AF_INET, AF_INET, 140);
    gf_set(u, 0, "239.2.3.1", MCAST_EXCLUDE, 11, eleven, AF_INET, AF_INET, 144 + 128 * 12);
    gf_set(u, 0, "239.2.3.1", MCAST_EXCLUDE, 2, ab, AF_INET, AF_INET, 144 + 128);
    gf_set(u, 0, "239.2.3.1", MCAST_EXCLUDE, 2, ab, AF_INET6, AF_INET, 0);
    gf_set(u, 0, "239.2.3.1", MCAST_EXCLUDE, 2, ab, AF_INET, AF_INET6, 0);
    gf_set(u, 0, "239.2.3.1", MCAST_EXCLUDE, 2, ab, AF_INET, AF_INET, 0);
    gsr_opt(u, MCAST_JOIN_SOURCE_GROUP, 2, "239.2.3.1", "10.0.2.9", AF_INET, AF_INET, 264);
    gf_set(u, 0, "239.2.3.1", MCAST_EXCLUDE, 2, ab, AF_INET, AF_INET, 0);
    gf_set(u, 2, "239.2.3.1", MCAST_EXCLUDE, 2, ab, AF_INET, AF_INET, 0);
    gf_get(u, 2, "239.2.3.1", 4, AF_INET, 1024);
    gf_set(u, 2, "239.2.3.1", MCAST_INCLUDE, 0, NULL, AF_INET, AF_INET, 0);
    gf_get(u, 2, "239.2.3.1", 4, AF_INET, 1024);
    gf_set(u, 2, "239.2.3.1", MCAST_INCLUDE, 0, NULL, AF_INET, AF_INET, 0);
    close(u);
    close(s);
    proc_file("/proc/net/igmp");
    proc_file("/proc/net/mcfilter");

    printf("== deliver on eth0\n");
    // 自分あてに折りかえしたもの: 口の組の送り元のしぼりと、ソケットごとのしぼり
    int ra = udp_on(6000, any), rb = udp_on(6000, any), rc = udp_on(6000, any), rd = udp_on(6000, any), re = udp_on(6000, any);
    src_opt(ra, IP_ADD_SOURCE_MEMBERSHIP, "239.3.0.1", any, "10.0.2.15", 12);
    src_opt(rb, IP_ADD_SOURCE_MEMBERSHIP, "239.3.0.1", any, "10.0.2.2", 12);
    asm_opt(rc, IP_ADD_MEMBERSHIP, "239.3.0.1", 0);
    src_opt(rc, IP_BLOCK_SOURCE, "239.3.0.1", any, "10.0.2.15", 12);
    asm_opt(rd, IP_ADD_MEMBERSHIP, "239.3.0.1", 0);
    proc_file("/proc/net/mcfilter");
    int tx = socket(AF_INET, SOCK_DGRAM, 0);
    send_to(tx, "239.3.0.1", 6000, "one");
    ms_sleep(200);
    recv_all(ra, "include 10.0.2.15");
    recv_all(rb, "include 10.0.2.2");
    recv_all(rc, "exclude 10.0.2.15");
    recv_all(rd, "any source");
    recv_all(re, "not joined");
    // ASM と INCLUDE {10.0.2.15} が出ると、口は 10.0.2.15 をしぼる (EXCLUDE {10.0.2.15} と INCLUDE {10.0.2.2})
    close(ra);
    close(rd);
    proc_file("/proc/net/mcfilter");
    send_to(tx, "239.3.0.1", 6000, "two");
    ms_sleep(200);
    recv_all(rb, "include 10.0.2.2");
    recv_all(rc, "exclude 10.0.2.15");
    recv_all(re, "not joined");
    // 送り元の表をかえる
    msf_set(rc, "239.3.0.1", any, MCAST_EXCLUDE, 0, NULL, 0);
    send_to(tx, "239.3.0.1", 6000, "three");
    ms_sleep(200);
    recv_all(rb, "include 10.0.2.2");
    recv_all(rc, "exclude none");
    recv_all(re, "not joined");
    close(rb);
    close(rc);
    close(re);

    printf("== deliver on lo\n");
    int lf = udp_on(6001, any), lg = udp_on(6001, any), lh = udp_on(6001, any);
    struct ip_mreq_source ms = {0};
    ms.imr_multiaddr.s_addr = a4("239.3.0.2");
    ms.imr_interface.s_addr = a4("127.0.0.1");
    ms.imr_sourceaddr.s_addr = a4("127.0.0.2");
    printf("lo include 127.0.0.2: %s\n", setsockopt(lf, IPPROTO_IP, IP_ADD_SOURCE_MEMBERSHIP, &ms, sizeof ms) ? en(errno) : "ok");
    asm_opt(lg, IP_ADD_MEMBERSHIP, "239.3.0.2", 1);
    proc_file("/proc/net/mcfilter");
    int t1 = udp_on(0, "127.0.0.1"), t2 = udp_on(0, "127.0.0.2");
    struct ip_mreqn lo = {.imr_ifindex = 1};
    setsockopt(t1, IPPROTO_IP, IP_MULTICAST_IF, &lo, sizeof lo);
    setsockopt(t2, IPPROTO_IP, IP_MULTICAST_IF, &lo, sizeof lo);
    send_to(t1, "239.3.0.2", 6001, "from .1");
    send_to(t2, "239.3.0.2", 6001, "from .2");
    ms_sleep(200);
    recv_all(lf, "include 127.0.0.2");
    recv_all(lg, "any source");
    recv_all(lh, "not joined");
    // ASM を EXCLUDE {127.0.0.1} に: 口は 127.0.0.1 をしぼる
    const char *one[] = {"127.0.0.1"};
    msf_set(lg, "239.3.0.2", "127.0.0.1", MCAST_EXCLUDE, 1, one, 0);
    proc_file("/proc/net/mcfilter");
    send_to(t1, "239.3.0.2", 6001, "from .1");
    send_to(t2, "239.3.0.2", 6001, "from .2");
    ms_sleep(200);
    recv_all(lf, "include 127.0.0.2");
    recv_all(lg, "exclude 127.0.0.1");
    recv_all(lh, "not joined");
    // IP_MULTICAST_ALL を切ると、入っていないソケットは受けない
    int zero = 0;
    setsockopt(lh, IPPROTO_IP, IP_MULTICAST_ALL, &zero, sizeof zero);
    send_to(t2, "239.3.0.2", 6001, "from .2");
    ms_sleep(200);
    recv_all(lh, "not joined, mc_all 0");
    recv_all(lf, "include 127.0.0.2");
    close(lf);
    close(lg);
    close(lh);
    close(t1);
    close(t2);
    close(tx);
    proc_file("/proc/net/igmp");
    proc_file("/proc/net/mcfilter");
    return 0;
}
