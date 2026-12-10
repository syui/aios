// lo の口へ送るマルチキャスト (IP_MULTICAST_IF / IPV6_MULTICAST_IF を lo に): Linux は lo の道で ip_mc_output を
// 使わず (__mkroute_output: IFF_LOOPBACK の口は ip_output のまま) ip_output で lo に出し、lo で受ける。lo がその組に
// 入っていれば (ip_check_mc_rcu。RTCF_LOCAL) 自分のソケットに届く。IPv6 は ip6_finish_output2 の折りかえしを lo では
// しない。IP_MULTICAST_LOOP と TTL 0 がどうなるか、受けたソケットの IP_PKTINFO の口と送り元を見る
// 出すだけのテスト: 手本の Linux は ip=dhcp の virtio-net (test/ldiff.sh --net lomc)
//   aios の中で: ./lomc      aarch64-linux-gnu-gcc -O2 -static -o lomc test/lomc.c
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

static const char *en(int e) {
    switch (e) {
    case 0: return "ok";
    case EINVAL: return "EINVAL";
    case ENODEV: return "ENODEV";
    case EADDRINUSE: return "EADDRINUSE";
    case EADDRNOTAVAIL: return "EADDRNOTAVAIL";
    case EAGAIN: return "EAGAIN";
    case ENETUNREACH: return "ENETUNREACH";
    case EHOSTUNREACH: return "EHOSTUNREACH";
    case EPERM: return "EPERM";
    case ENOPROTOOPT: return "ENOPROTOOPT";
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

static struct in_addr a4(const char *s) {
    struct in_addr a;
    inet_pton(AF_INET, s, &a);
    return a;
}

static struct in6_addr a6(const char *s) {
    struct in6_addr a;
    inet_pton(AF_INET6, s, &a);
    return a;
}

// eth0 から出したパケットの数
static long txp(void) {
    FILE *f = fopen("/sys/class/net/eth0/statistics/tx_packets", "r");
    long n = -1;
    if (f) {
        if (fscanf(f, "%ld", &n) != 1)
            n = -1;
        fclose(f);
    }
    return n;
}

static void wire6(int t, struct sockaddr_in6 *d, const char *what) {
    long n0 = txp();
    for (int i = 0; i < 5; i++)
        sendto(t, "h0", 2, 0, (struct sockaddr *)d, sizeof *d);
    ms_sleep(200);
    printf("%s: %s\n", what, txp() - n0 >= 5 ? "out" : "kept");
}

static void wire4(int s, const char *grp, const char *what) {
    struct sockaddr_in d = {.sin_family = AF_INET, .sin_port = htons(6000), .sin_addr = a4(grp)};
    long n0 = txp();
    for (int i = 0; i < 5; i++)
        sendto(s, "t0", 2, 0, (struct sockaddr *)&d, sizeof d);
    ms_sleep(200);
    printf("%s: %s\n", what, txp() - n0 >= 5 ? "out" : "kept");
}

// 受けた数だけ
static void recv_count(int s, const char *name) {
    char b[64];
    int n = 0;
    while (recv(s, b, sizeof b, MSG_DONTWAIT) >= 0)
        n++;
    printf("  %s: %d\n", name, n);
}

static int udp4(int port) {
    int s = socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0), one = 1;
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    setsockopt(s, IPPROTO_IP, IP_PKTINFO, &one, sizeof one);
    setsockopt(s, IPPROTO_IP, IP_RECVTTL, &one, sizeof one);
    if (port) {
        struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
        if (bind(s, (struct sockaddr *)&a, sizeof a))
            printf("bind %d: %s\n", port, en(errno));
    }
    return s;
}

static int udp6(int port) {
    int s = socket(AF_INET6, SOCK_DGRAM | SOCK_NONBLOCK, 0), one = 1;
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    setsockopt(s, IPPROTO_IPV6, IPV6_V6ONLY, &one, sizeof one);
    setsockopt(s, IPPROTO_IPV6, IPV6_RECVPKTINFO, &one, sizeof one);
    setsockopt(s, IPPROTO_IPV6, IPV6_RECVHOPLIMIT, &one, sizeof one);
    if (port) {
        struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
        if (bind(s, (struct sockaddr *)&a, sizeof a))
            printf("bind6 %d: %s\n", port, en(errno));
    }
    return s;
}

static int join4(int s, const char *grp, int ifindex) {
    struct ip_mreqn m = {.imr_multiaddr = a4(grp), .imr_ifindex = ifindex};
    return setsockopt(s, IPPROTO_IP, IP_ADD_MEMBERSHIP, &m, sizeof m) ? errno : 0;
}

static int join6(int s, const char *grp, int ifindex) {
    struct ipv6_mreq m = {.ipv6mr_multiaddr = a6(grp), .ipv6mr_interface = ifindex};
    return setsockopt(s, IPPROTO_IPV6, IPV6_JOIN_GROUP, &m, sizeof m) ? errno : 0;
}

static void send4(int s, const char *dst, int port, const char *msg) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port), .sin_addr = a4(dst)};
    int r = sendto(s, msg, strlen(msg), 0, (struct sockaddr *)&a, sizeof a);
    printf("send %s %s: %s\n", dst, msg, r < 0 ? en(errno) : "ok");
}

static void send6(int s, const char *dst, int port, const char *msg) {
    struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_port = htons(port), .sin6_addr = a6(dst)};
    int r = sendto(s, msg, strlen(msg), 0, (struct sockaddr *)&a, sizeof a);
    printf("send %s %s: %s\n", dst, msg, r < 0 ? en(errno) : "ok");
}

// 受けたものを 1 つずつ (送り元、あて先と口 (PKTINFO)、TTL / hop limit)。なければ EAGAIN
static void recv_all(int s, const char *name) {
    ms_sleep(100);
    int got = 0;
    for (;;) {
        char data[256], cbuf[256];
        struct sockaddr_storage from;
        struct iovec iov = {data, sizeof data - 1};
        struct msghdr m = {.msg_name = &from, .msg_namelen = sizeof from, .msg_iov = &iov, .msg_iovlen = 1, .msg_control = cbuf, .msg_controllen = sizeof cbuf};
        int k = recvmsg(s, &m, MSG_DONTWAIT);
        if (k < 0) {
            if (!got)
                printf("  %s: %s\n", name, en(errno));
            return;
        }
        got = 1;
        data[k] = 0;
        char f[INET6_ADDRSTRLEN] = "?", to[INET6_ADDRSTRLEN] = "?";
        int ttl = -1, ifi = -1;
        if (from.ss_family == AF_INET)
            inet_ntop(AF_INET, &((struct sockaddr_in *)&from)->sin_addr, f, sizeof f);
        else
            inet_ntop(AF_INET6, &((struct sockaddr_in6 *)&from)->sin6_addr, f, sizeof f);
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
            if (c->cmsg_level == IPPROTO_IP && c->cmsg_type == IP_PKTINFO) {
                struct in_pktinfo *pi = (void *)CMSG_DATA(c);
                inet_ntop(AF_INET, &pi->ipi_addr, to, sizeof to);
                ifi = pi->ipi_ifindex;
            } else if (c->cmsg_level == IPPROTO_IP && c->cmsg_type == IP_TTL) {
                ttl = *(int *)CMSG_DATA(c);
            } else if (c->cmsg_level == IPPROTO_IPV6 && c->cmsg_type == IPV6_PKTINFO) {
                struct in6_pktinfo *pi = (void *)CMSG_DATA(c);
                inet_ntop(AF_INET6, &pi->ipi6_addr, to, sizeof to);
                ifi = pi->ipi6_ifindex;
            } else if (c->cmsg_level == IPPROTO_IPV6 && c->cmsg_type == IPV6_HOPLIMIT) {
                ttl = *(int *)CMSG_DATA(c);
            }
        }
        printf("  %s: \"%s\" from %s to %s if%d ttl=%d\n", name, data, f, to, ifi, ttl);
    }
}

static void setint(int s, int level, int opt, int v, const char *what) {
    printf("%s %d: %s\n", what, v, setsockopt(s, level, opt, &v, sizeof v) ? en(errno) : "ok");
}

int main(void) {
    int eth = if_nametoindex("eth0");
    // IPv4: r1 は lo で 239.1.2.3 に、r2 は eth0 で、r3 は入らない、r4 は入らず IP_MULTICAST_ALL 0
    int r1 = udp4(6000), r2 = udp4(6000), r3 = udp4(6000), r4 = udp4(6000);
    printf("r1 join 239.1.2.3 lo: %s\n", en(join4(r1, "239.1.2.3", 1)));
    printf("r2 join 239.1.2.3 eth0: %s\n", en(join4(r2, "239.1.2.3", eth)));
    setint(r4, IPPROTO_IP, IP_MULTICAST_ALL, 0, "r4 IP_MULTICAST_ALL");
    int s = udp4(0);
    struct ip_mreqn mn = {.imr_ifindex = 1};
    printf("IP_MULTICAST_IF lo: %s\n", setsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, &mn, sizeof mn) ? en(errno) : "ok");
    const char *names[] = {"r1", "r2", "r3", "r4"};
    int rs[] = {r1, r2, r3, r4};
#define RECV4()                                                                                                                \
    for (int i = 0; i < 4; i++)                                                                                                \
    recv_all(rs[i], names[i])
    send4(s, "239.1.2.3", 6000, "lo-loop1");
    RECV4();
    send4(s, "239.1.2.5", 6000, "lo-notjoined");
    RECV4();
    send4(s, "224.0.0.1", 6000, "lo-allhosts");
    RECV4();
    setint(s, IPPROTO_IP, IP_MULTICAST_LOOP, 0, "IP_MULTICAST_LOOP");
    send4(s, "239.1.2.3", 6000, "lo-loop0");
    RECV4();
    setint(s, IPPROTO_IP, IP_MULTICAST_LOOP, 1, "IP_MULTICAST_LOOP");
    setint(s, IPPROTO_IP, IP_MULTICAST_TTL, 0, "IP_MULTICAST_TTL");
    send4(s, "239.1.2.3", 6000, "lo-ttl0");
    RECV4();
    setint(s, IPPROTO_IP, IP_MULTICAST_TTL, 1, "IP_MULTICAST_TTL");
    // IP_MULTICAST_IF を番地 127.0.0.1 で
    struct in_addr lo4 = a4("127.0.0.1");
    printf("IP_MULTICAST_IF 127.0.0.1: %s\n", setsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, &lo4, sizeof lo4) ? en(errno) : "ok");
    send4(s, "239.1.2.3", 6000, "lo-byaddr");
    RECV4();
    // eth0 にもどすと、lo で入った r1 は (入っていない口なので) IP_MULTICAST_ALL で受ける
    struct in_addr any = a4("0.0.0.0");
    setsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, &any, sizeof any);
    send4(s, "239.1.2.3", 6000, "eth0");
    RECV4();
    // lo の組を出る
    struct ip_mreqn m = {.imr_multiaddr = a4("239.1.2.3"), .imr_ifindex = 1};
    printf("r1 leave lo: %s\n", setsockopt(r1, IPPROTO_IP, IP_DROP_MEMBERSHIP, &m, sizeof m) ? en(errno) : "ok");
    setsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, &mn, sizeof mn);
    send4(s, "239.1.2.3", 6000, "lo-left");
    RECV4();
    for (int i = 0; i < 4; i++)
        close(rs[i]);
    close(s);

    // IPv6: q1 は lo で ff02::1:2:3 に、q2 は eth0 で、q3 は入らない
    int q1 = udp6(6001), q2 = udp6(6001), q3 = udp6(6001);
    printf("q1 join ff02::1:2:3 lo: %s\n", en(join6(q1, "ff02::1:2:3", 1)));
    printf("q2 join ff02::1:2:3 eth0: %s\n", en(join6(q2, "ff02::1:2:3", eth)));
    int t = udp6(0);
    const char *n6[] = {"q1", "q2", "q3"};
    int qs[] = {q1, q2, q3};
#define RECV6()                                                                                                                \
    for (int i = 0; i < 3; i++)                                                                                                \
    recv_all(qs[i], n6[i])
    // IPV6_MULTICAST_IF がなく scope id もないもの (link-local のユニキャストも)、eth0、ない口 (ENODEV)、TCP
    // (ENOPROTOOPT)。get は口の番号
    send6(t, "ff02::1:2:3", 6001, "noif");
    RECV6();
    send6(t, "fe80::2", 6001, "ll-noscope");
    setint(t, IPPROTO_IPV6, IPV6_MULTICAST_IF, eth, "IPV6_MULTICAST_IF eth0");
    send6(t, "ff02::1:2:3", 6001, "eth0");
    RECV6();
    setint(t, IPPROTO_IPV6, IPV6_MULTICAST_IF, 99, "IPV6_MULTICAST_IF");
    int tcp = socket(AF_INET6, SOCK_STREAM, 0);
    setint(tcp, IPPROTO_IPV6, IPV6_MULTICAST_IF, eth, "tcp IPV6_MULTICAST_IF eth0");
    close(tcp);
    setint(t, IPPROTO_IPV6, IPV6_MULTICAST_IF, 1, "IPV6_MULTICAST_IF");
    int v = -1;
    socklen_t vl = sizeof v;
    printf("get IPV6_MULTICAST_IF: %s %d\n", getsockopt(t, IPPROTO_IPV6, IPV6_MULTICAST_IF, &v, &vl) ? en(errno) : "ok", v);
    send6(t, "ff02::1:2:3", 6001, "lo6-loop1");
    RECV6();
    send6(t, "ff02::1", 6001, "lo6-allnodes");
    RECV6();
    send6(t, "ff05::1:2:3", 6001, "lo6-site");
    RECV6();
    setint(t, IPPROTO_IPV6, IPV6_MULTICAST_LOOP, 0, "IPV6_MULTICAST_LOOP");
    send6(t, "ff02::1:2:3", 6001, "lo6-loop0");
    RECV6();
    setint(t, IPPROTO_IPV6, IPV6_MULTICAST_LOOP, 1, "IPV6_MULTICAST_LOOP");
    setint(t, IPPROTO_IPV6, IPV6_MULTICAST_HOPS, 0, "IPV6_MULTICAST_HOPS");
    send6(t, "ff02::1:2:3", 6001, "lo6-hops0");
    RECV6();
    // 送るときの口 (sin6_scope_id) で lo を
    int u = udp6(0);
    struct sockaddr_in6 d = {.sin6_family = AF_INET6, .sin6_port = htons(6001), .sin6_addr = a6("ff02::1:2:3"), .sin6_scope_id = 1};
    int r = sendto(u, "scope", 5, 0, (struct sockaddr *)&d, sizeof d);
    printf("send ff02::1:2:3%%lo scope: %s\n", r < 0 ? en(errno) : "ok");
    RECV6();
    // IPV6_MULTICAST_IF が lo でも、scope id の口が先
    d.sin6_scope_id = eth;
    r = sendto(t, "scope-eth0", 10, 0, (struct sockaddr *)&d, sizeof d);
    printf("send ff02::1:2:3%%eth0 with if lo: %s\n", r < 0 ? en(errno) : "ok");
    RECV6();
    close(u);
    // hop limit 0 の組あてが eth0 から出るか (ip6_finish_output2: 自分に折りかえしたときだけ捨てる。IPv4 の
    // ip_mc_output は TTL 0 をいつも捨てる)。ほかのパケット (報告や近所さがし) もまじるので、5 つ送って eth0 の
    // tx_packets が 5 ふえたかを見る
    ms_sleep(1500);
    d.sin6_addr = a6("ff02::1:2:9");
    wire6(t, &d, "hops 0 to ff02::1:2:9 (not joined)");
    d.sin6_addr = a6("ff02::1:2:3");
    wire6(t, &d, "hops 0 to ff02::1:2:3 (joined)");
    for (int i = 0; i < 3; i++)
        recv_count(qs[i], n6[i]);
    setint(t, IPPROTO_IPV6, IPV6_MULTICAST_LOOP, 0, "IPV6_MULTICAST_LOOP");
    wire6(t, &d, "hops 0 to ff02::1:2:3 loop 0");
    for (int i = 0; i < 3; i++)
        recv_count(qs[i], n6[i]);
    // IPv4: eth0 がその組に入っていれば (ip_check_mc_rcu: RTCF_LOCAL のときだけ ip_mc_output) TTL 0 は出さない
    int s4 = udp4(0), zero = 0, j = udp4(6000);
    setsockopt(s4, IPPROTO_IP, IP_MULTICAST_TTL, &zero, sizeof zero);
    printf("j join 239.1.2.10 eth0: %s\n", en(join4(j, "239.1.2.10", eth)));
    wire4(s4, "239.1.2.9", "ttl 0 to 239.1.2.9 (not joined)");
    wire4(s4, "239.1.2.10", "ttl 0 to 239.1.2.10 (joined)");
    recv_count(j, "j");
    setint(s4, IPPROTO_IP, IP_MULTICAST_LOOP, 0, "IP_MULTICAST_LOOP");
    wire4(s4, "239.1.2.10", "ttl 0 to 239.1.2.10 loop 0");
    recv_count(j, "j");
    close(j);
    close(s4);
    close(t);
    for (int i = 0; i < 3; i++)
        close(qs[i]);
    return 0;
}
