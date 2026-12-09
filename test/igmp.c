// IPv4 のマルチキャストの組 (Linux の net/ipv4/igmp.c): ソケットが組に入る・出る (IP_ADD_MEMBERSHIP / DROP_MEMBERSHIP
// の ip_mreq と ip_mreqn、MCAST_JOIN_GROUP / LEAVE_GROUP: ip_mc_join_group / leave_group のエラーと口の決めかた、
// igmp_max_memberships)、IP_MULTICAST_IF、口の組の一覧 (RTM_GETMULTICAST の users、RTNLGRP_IPV4_MCADDR への
// RTM_NEWMULTICAST / DELMULTICAST の知らせ、/proc/net/igmp)、組あてに送ったものを自分で受ける (ip_mc_output の
// IP_MULTICAST_LOOP と、__udp4_lib_mcast_deliver: 同じポートのソケットのみなに。IP_MULTICAST_ALL、bind した番地)、
// ソケットを閉じると組を出る。IGMP の報告そのものは外に出るだけなので見ない
// 出すだけのテスト: 手本の Linux は ip=dhcp の virtio-net (test/ldiff.sh --net igmp)
//   aios の中で: ./igmp      aarch64-linux-gnu-gcc -O2 -static -o igmp test/igmp.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <net/if.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#ifndef RTM_NEWMULTICAST
#define RTM_NEWMULTICAST 56
#define RTM_DELMULTICAST 57
#define RTM_GETMULTICAST 58
#endif
#ifndef IFA_MULTICAST
#define IFA_MULTICAST 7
#endif
#ifndef IFA_MC_USERS
#define IFA_MC_USERS 12
#endif
#ifndef IP_MULTICAST_ALL
#define IP_MULTICAST_ALL 49
#endif
// RTNLGRP_IPV4_MCADDR (6.14 から)
#define GRP_IPV4_MCADDR 37

static char buf[65536];
static unsigned seqno = 900;
static int notes;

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

// eth0 の link-local の番地の DAD が終わるまで (10 秒まで)。DAD をはじめると solicited-node の組 (33:33:ff:..) が装置の
// マルチキャストの MAC の表に入るので (addrconf_join_solict)、表を見る前にそろえておく
static void wait_ll6(void) {
    for (int i = 0; i < 100; i++) {
        FILE *f = fopen("/proc/net/if_inet6", "r");
        char a[64], name[32];
        unsigned idx, plen, scope, flags;
        int ok = 0;
        while (f && fscanf(f, "%63s %x %x %x %x %31s", a, &idx, &plen, &scope, &flags, name) == 6)
            if (!strncmp(a, "fe80", 4) && !strcmp(name, "eth0") && !(flags & 0x40)) ok = 1;
        if (f) fclose(f);
        if (ok) return;
        ms_sleep(100);
    }
}

static struct in_addr a4(const char *s) {
    struct in_addr a;
    inet_pton(AF_INET, s, &a);
    return a;
}

// ip_mreq (組と口の番地)
static int join(int s, int opt, const char *grp, const char *ifaddr) {
    struct ip_mreq m = {.imr_multiaddr = a4(grp), .imr_interface = a4(ifaddr)};
    return setsockopt(s, IPPROTO_IP, opt, &m, sizeof m) ? errno : 0;
}

// ip_mreqn (組、口の番地、口の番号)
static int joinn(int s, int opt, const char *grp, const char *ifaddr, int ifindex) {
    struct ip_mreqn m = {.imr_multiaddr = a4(grp), .imr_address = a4(ifaddr), .imr_ifindex = ifindex};
    return setsockopt(s, IPPROTO_IP, opt, &m, sizeof m) ? errno : 0;
}

static int gjoin(int s, int opt, const char *grp, int ifindex, int family) {
    struct group_req g;
    memset(&g, 0, sizeof g);
    g.gr_interface = ifindex;
    struct sockaddr_in *p = (struct sockaddr_in *)&g.gr_group;
    p->sin_family = family;
    p->sin_addr = a4(grp);
    return setsockopt(s, IPPROTO_IP, opt, &g, sizeof g) ? errno : 0;
}

// 知らせ (RTM_NEWMULTICAST / DELMULTICAST) と dump の 1 行
static void mc_line(struct nlmsghdr *h) {
    struct ifaddrmsg *a = NLMSG_DATA(h);
    if (a->ifa_index > 2)
        return;
    const char *t = h->nlmsg_type == RTM_NEWMULTICAST ? "NEWMULTICAST" : h->nlmsg_type == RTM_DELMULTICAST ? "DELMULTICAST" : "GETMULTICAST";
    printf("  %s flags=%#x seq=%u if%u fam=%u plen=%u ifa_flags=%#x scope=%u:", t, h->nlmsg_flags, h->nlmsg_seq ? 1 : 0, a->ifa_index, a->ifa_family,
           a->ifa_prefixlen, a->ifa_flags, a->ifa_scope);
    int len = IFA_PAYLOAD(h);
    for (struct rtattr *r = IFA_RTA(a); RTA_OK(r, len); r = RTA_NEXT(r, len)) {
        unsigned char *d = RTA_DATA(r);
        switch (r->rta_type) {
        case IFA_MULTICAST:
            if (RTA_PAYLOAD(r) == 4) {
                char ip[INET_ADDRSTRLEN];
                inet_ntop(AF_INET, d, ip, sizeof ip);
                printf(" %s", ip);
            } else if (RTA_PAYLOAD(r) == 6) {
                printf(" %02x:%02x:%02x:%02x:%02x:%02x", d[0], d[1], d[2], d[3], d[4], d[5]);
            } else {
                printf(" mc(%d)", (int)RTA_PAYLOAD(r));
            }
            break;
        case IFA_MC_USERS: printf(" users=%u", *(unsigned *)d); break;
        case IFA_CACHEINFO: {
            struct ifa_cacheinfo *c = (void *)d;
            printf(" cacheinfo(%#x %#x)", c->ifa_prefered, c->ifa_valid);
            break;
        }
        default: printf(" attr%d(%d)", r->rta_type, (int)RTA_PAYLOAD(r));
        }
    }
    printf("\n");
}

// とどいている知らせを読んで出す (quiet なら数えるだけ)
static void drain(int n, const char *what, int quiet) {
    if (!quiet)
        printf("%s:\n", what);
    for (;;) {
        struct pollfd p = {n, POLLIN, 0};
        if (poll(&p, 1, 150) <= 0)
            break;
        int k = recv(n, buf, sizeof buf, MSG_DONTWAIT);
        if (k <= 0)
            break;
        for (struct nlmsghdr *h = (void *)buf; NLMSG_OK(h, (unsigned)k); h = NLMSG_NEXT(h, k)) {
            notes++;
            if (!quiet)
                mc_line(h);
        }
    }
}

static void dump(int family, int index) {
    int s = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_ROUTE);
    struct {
        struct nlmsghdr h;
        struct ifaddrmsg a;
    } req = {{sizeof req, RTM_GETMULTICAST, NLM_F_REQUEST | NLM_F_DUMP, ++seqno, 0}, {.ifa_family = family, .ifa_index = index}};
    send(s, &req, sizeof req, 0);
    printf("-- dump family %d if%d\n", family, index);
    for (;;) {
        int k = recv(s, buf, sizeof buf, 0);
        if (k <= 0)
            break;
        for (struct nlmsghdr *h = (void *)buf; NLMSG_OK(h, (unsigned)k); h = NLMSG_NEXT(h, k)) {
            if (h->nlmsg_type == NLMSG_DONE) {
                close(s);
                return;
            }
            if (h->nlmsg_type == NLMSG_ERROR) {
                printf("  error %s\n", en(-((struct nlmsgerr *)NLMSG_DATA(h))->error));
                close(s);
                return;
            }
            mc_line(h);
        }
    }
    close(s);
}

static void proc_igmp(void) {
    printf("-- /proc/net/igmp\n");
    FILE *f = fopen("/proc/net/igmp", "r");
    if (!f) {
        printf("  open: %s\n", en(errno));
        return;
    }
    char line[256];
    while (fgets(line, sizeof line, f))
        printf("  %s", line);
    fclose(f);
}

static int udp4(int port, const char *addr, int reuse) {
    int s = socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0);
    int one = 1;
    if (reuse)
        setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    setsockopt(s, IPPROTO_IP, IP_PKTINFO, &one, sizeof one);
    setsockopt(s, IPPROTO_IP, IP_RECVTTL, &one, sizeof one);
    if (port) {
        struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port), .sin_addr = a4(addr)};
        if (bind(s, (struct sockaddr *)&a, sizeof a))
            printf("bind %s:%d: %s\n", addr, port, en(errno));
    }
    return s;
}

static void send_to(int s, const char *dst, int port, const char *msg) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port), .sin_addr = a4(dst)};
    int r = sendto(s, msg, strlen(msg), 0, (struct sockaddr *)&a, sizeof a);
    printf("send %s:%d %s: %s\n", dst, port, msg, r < 0 ? en(errno) : "ok");
}

// 受けたものを 1 つずつ (送り元、あて先 (IP_PKTINFO)、TTL)。なければ EAGAIN
static void recv_all(int s, const char *name) {
    ms_sleep(100);
    int got = 0;
    for (;;) {
        char data[256], cbuf[256];
        struct sockaddr_in from;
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
        char f[INET_ADDRSTRLEN], to[INET_ADDRSTRLEN] = "?", spec[INET_ADDRSTRLEN] = "?";
        inet_ntop(AF_INET, &from.sin_addr, f, sizeof f);
        int ttl = -1, ifi = -1;
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
            if (c->cmsg_level == IPPROTO_IP && c->cmsg_type == IP_PKTINFO) {
                struct in_pktinfo *pi = (void *)CMSG_DATA(c);
                inet_ntop(AF_INET, &pi->ipi_addr, to, sizeof to);
                inet_ntop(AF_INET, &pi->ipi_spec_dst, spec, sizeof spec);
                ifi = pi->ipi_ifindex;
            } else if (c->cmsg_level == IPPROTO_IP && c->cmsg_type == IP_TTL) {
                ttl = *(int *)CMSG_DATA(c);
            }
        }
        printf("  %s: \"%s\" from %s:%s to %s spec %s if%d ttl=%d\n", name, data, f, ntohs(from.sin_port) ? "port" : "0", to, spec, ifi, ttl);
    }
}

static void mcif(int s, const void *v, int len, const char *what) {
    int r = setsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, v, len);
    printf("IP_MULTICAST_IF %s: %s", what, r ? en(errno) : "ok");
    struct ip_mreqn g;
    memset(&g, 0xee, sizeof g);
    socklen_t gl = sizeof g;
    if (getsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, &g, &gl))
        printf(" get %s\n", en(errno));
    else
        printf(" get len %u %s\n", gl, inet_ntoa(g.imr_multiaddr));
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (!wait_addr()) {
        printf("no IPv4 address on eth0\n");
        return 1;
    }
    wait_ll6();
    int eth = if_nametoindex("eth0");
    printf("eth0 index %d\n", eth);
    struct ifreq ir;
    memset(&ir, 0, sizeof ir);
    strcpy(ir.ifr_name, "eth0");
    int q = socket(AF_INET, SOCK_DGRAM, 0);
    ioctl(q, SIOCGIFADDR, &ir);
    close(q);
    char me[INET_ADDRSTRLEN];
    inet_ntop(AF_INET, &((struct sockaddr_in *)&ir.ifr_addr)->sin_addr, me, sizeof me);
    printf("eth0 addr %s\n", strcmp(me, "10.0.2.15") ? me : "10.0.2.15 (as expected)");

    // 知らせ: RTNLGRP_IPV4_MCADDR に入る
    int n = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_ROUTE);
    struct sockaddr_nl na = {.nl_family = AF_NETLINK};
    bind(n, (struct sockaddr *)&na, sizeof na);
    int g = GRP_IPV4_MCADDR;
    printf("add membership %d: %s\n", g, setsockopt(n, SOL_NETLINK, NETLINK_ADD_MEMBERSHIP, &g, sizeof g) ? en(errno) : "ok");
    dump(AF_INET, 0);
    proc_igmp();

    // エラー
    int r1 = udp4(5555, "0.0.0.0", 1);
    struct ip_mreq m = {.imr_multiaddr = a4("239.1.2.3")};
    printf("short optlen: %s\n", setsockopt(r1, IPPROTO_IP, IP_ADD_MEMBERSHIP, &m, sizeof m - 1) ? en(errno) : "ok");
    printf("bad pointer: %s\n", setsockopt(r1, IPPROTO_IP, IP_ADD_MEMBERSHIP, (void *)8, sizeof m) ? en(errno) : "ok");
    printf("unicast group: %s\n", en(join(r1, IP_ADD_MEMBERSHIP, "10.0.2.99", "0.0.0.0")));
    printf("broadcast group: %s\n", en(join(r1, IP_ADD_MEMBERSHIP, "255.255.255.255", "0.0.0.0")));
    printf("no such if: %s\n", en(joinn(r1, IP_ADD_MEMBERSHIP, "239.1.2.3", "0.0.0.0", 99)));
    printf("no such if addr: %s\n", en(join(r1, IP_ADD_MEMBERSHIP, "239.1.2.3", "10.9.9.9")));
    printf("leave unicast: %s\n", en(join(r1, IP_DROP_MEMBERSHIP, "10.0.2.99", "0.0.0.0")));
    printf("leave not joined: %s\n", en(join(r1, IP_DROP_MEMBERSHIP, "239.1.2.3", "0.0.0.0")));
    printf("leave no such if: %s\n", en(joinn(r1, IP_DROP_MEMBERSHIP, "239.1.2.3", "0.0.0.0", 99)));
    printf("leave no such if addr: %s\n", en(join(r1, IP_DROP_MEMBERSHIP, "239.1.2.3", "10.9.9.9")));
    socklen_t ol = sizeof m;
    printf("getsockopt join: %s\n", getsockopt(r1, IPPROTO_IP, IP_ADD_MEMBERSHIP, &m, &ol) ? en(errno) : "ok");
    int t = socket(AF_INET, SOCK_STREAM, 0);
    printf("tcp join: %s\n", en(join(t, IP_ADD_MEMBERSHIP, "239.1.2.3", "0.0.0.0")));
    printf("tcp MCAST_JOIN_GROUP: %s\n", en(gjoin(t, MCAST_JOIN_GROUP, "239.1.2.3", eth, AF_INET)));
    printf("tcp IP_MULTICAST_IF: %s\n", setsockopt(t, IPPROTO_IP, IP_MULTICAST_IF, &m.imr_interface, 4) ? en(errno) : "ok");
    close(t);
    drain(n, "after errors", 0);

    // 入る: 口の番地も番号も 0 なら道 (eth0) から。同じ組と口に 2 度は EADDRINUSE、口がちがえばよい
    printf("join 239.1.2.3 any: %s\n", en(join(r1, IP_ADD_MEMBERSHIP, "239.1.2.3", "0.0.0.0")));
    drain(n, "notify", 0);
    printf("again any: %s\n", en(join(r1, IP_ADD_MEMBERSHIP, "239.1.2.3", "0.0.0.0")));
    printf("again eth0: %s\n", en(joinn(r1, IP_ADD_MEMBERSHIP, "239.1.2.3", "0.0.0.0", eth)));
    printf("again by addr: %s\n", en(join(r1, IP_ADD_MEMBERSHIP, "239.1.2.3", me)));
    printf("join lo: %s\n", en(joinn(r1, IP_ADD_MEMBERSHIP, "239.1.2.3", "0.0.0.0", 1)));
    printf("join lo by addr: %s\n", en(join(r1, IP_ADD_MEMBERSHIP, "239.1.2.4", "127.0.0.1")));
    printf("join 224.0.0.1 eth0: %s\n", en(joinn(r1, IP_ADD_MEMBERSHIP, "224.0.0.1", "0.0.0.0", eth)));
    printf("join 224.0.0.251 by addr: %s\n", en(join(r1, IP_ADD_MEMBERSHIP, "224.0.0.251", me)));
    int r2 = udp4(5555, "0.0.0.0", 1);
    printf("r2 join 239.1.2.3 eth0: %s\n", en(joinn(r2, IP_ADD_MEMBERSHIP, "239.1.2.3", "0.0.0.0", eth)));
    printf("r2 MCAST_JOIN_GROUP 239.7.7.7 eth0: %s\n", en(gjoin(r2, MCAST_JOIN_GROUP, "239.7.7.7", eth, AF_INET)));
    printf("r2 MCAST_JOIN_GROUP AF_INET6: %s\n", en(gjoin(r2, MCAST_JOIN_GROUP, "239.7.7.8", eth, AF_INET6)));
    printf("r2 MCAST_JOIN_GROUP if0: %s\n", en(gjoin(r2, MCAST_JOIN_GROUP, "239.7.7.9", 0, AF_INET)));
    printf("r2 MCAST_LEAVE_GROUP 239.7.7.7: %s\n", en(gjoin(r2, MCAST_LEAVE_GROUP, "239.7.7.7", 0, AF_INET)));
    printf("r2 MCAST_LEAVE_GROUP 239.7.7.9 eth0: %s\n", en(gjoin(r2, MCAST_LEAVE_GROUP, "239.7.7.9", eth, AF_INET)));
    drain(n, "notify", 0);
    dump(AF_INET, 0);
    dump(AF_PACKET, eth);
    proc_igmp();

    // AF_INET6 の UDP のソケットも IPv4 の組に入れる (v6only でなければ IPv4 のものも受ける)
    int six = socket(AF_INET6, SOCK_DGRAM, 0);
    printf("AF_INET6 join: %s\n", en(join(six, IP_ADD_MEMBERSHIP, "239.6.6.6", "0.0.0.0")));
    close(six);
    drain(n, "AF_INET6 join and close", 0);

    // 送って受ける: r1 (239.1.2.3 に入った)、r2 (入った)、r3 (入っていない)。IP_MULTICAST_LOOP は 1 がはじめ、TTL は 1
    int r3 = udp4(5555, "0.0.0.0", 1);
    int s = udp4(0, NULL, 0);
    int v;
    socklen_t vl = sizeof v;
    getsockopt(s, IPPROTO_IP, IP_MULTICAST_TTL, &v, &vl);
    printf("default IP_MULTICAST_TTL %d", v);
    vl = sizeof v;
    getsockopt(s, IPPROTO_IP, IP_MULTICAST_LOOP, &v, &vl);
    printf(" LOOP %d", v);
    vl = sizeof v;
    getsockopt(s, IPPROTO_IP, IP_MULTICAST_ALL, &v, &vl);
    printf(" ALL %d\n", v);
    send_to(s, "239.1.2.3", 5555, "group");
    recv_all(r1, "r1");
    recv_all(r2, "r2");
    recv_all(r3, "r3");
    send_to(s, "224.0.0.1", 5555, "allhosts");
    recv_all(r1, "r1");
    recv_all(r3, "r3");
    recv_all(r2, "r2");
    send_to(s, "239.5.6.7", 5555, "notjoined");
    recv_all(r1, "r1");
    send_to(s, "224.0.0.251", 5555, "mdns");
    recv_all(r1, "r1");
    recv_all(r2, "r2");
    // IP_MULTICAST_ALL を 0 に: 自分が入った組だけ
    int zero = 0;
    printf("r3 MULTICAST_ALL 0: %s\n", setsockopt(r3, IPPROTO_IP, IP_MULTICAST_ALL, &zero, sizeof zero) ? en(errno) : "ok");
    send_to(s, "239.1.2.3", 5555, "all0");
    recv_all(r1, "r1");
    recv_all(r3, "r3");
    recv_all(r2, "r2");
    // 組の番地に bind したもの: その組あてだけ
    int r4 = udp4(5555, "239.1.2.3", 1);
    send_to(s, "239.1.2.3", 5555, "bound");
    recv_all(r4, "r4");
    send_to(s, "224.0.0.1", 5555, "bound-other");
    recv_all(r4, "r4");
    close(r4);
    // TTL
    int ttl = 7;
    setsockopt(s, IPPROTO_IP, IP_MULTICAST_TTL, &ttl, sizeof ttl);
    send_to(s, "239.1.2.3", 5555, "ttl7");
    recv_all(r2, "r2");
    recv_all(r1, "r1");
    // IP_MULTICAST_LOOP 0
    printf("loop 0: %s\n", setsockopt(s, IPPROTO_IP, IP_MULTICAST_LOOP, &zero, sizeof zero) ? en(errno) : "ok");
    send_to(s, "239.1.2.3", 5555, "noloop");
    recv_all(r1, "r1");
    recv_all(r2, "r2");
    int one = 1;
    setsockopt(s, IPPROTO_IP, IP_MULTICAST_LOOP, &one, sizeof one);

    // IP_MULTICAST_IF: in_addr、ip_mreq、ip_mreqn。ない番地と口は EADDRNOTAVAIL、0 でもどす。get は番地 (4 バイト)
    struct in_addr ia = a4(me);
    mcif(s, &ia, 3, "short");
    mcif(s, &ia, 4, "in_addr me");
    struct in_addr bad = a4("10.9.9.9");
    mcif(s, &bad, 4, "in_addr 10.9.9.9");
    struct ip_mreq mq = {.imr_multiaddr = a4("239.1.2.3"), .imr_interface = a4("127.0.0.1")};
    mcif(s, &mq, sizeof mq, "ip_mreq lo");
    struct ip_mreqn mn = {.imr_address = a4("0.0.0.0"), .imr_ifindex = eth};
    mcif(s, &mn, sizeof mn, "ip_mreqn eth0");
    mn.imr_ifindex = 99;
    mcif(s, &mn, sizeof mn, "ip_mreqn 99");
    struct in_addr any = a4("0.0.0.0");
    mcif(s, &any, 4, "any");
    send_to(s, "239.1.2.3", 5555, "after-if");
    recv_all(r1, "r1");

    // 出る: r1 の eth0 の 239.1.2.3 (r2 がまだいる)。口の番号も番地も 0 なら道 (eth0) の口のものだけ
    printf("r1 leave 239.1.2.3 eth0: %s\n", en(joinn(r1, IP_DROP_MEMBERSHIP, "239.1.2.3", "0.0.0.0", eth)));
    drain(n, "notify", 0);
    printf("r1 leave 239.1.2.3 any (lo left): %s\n", en(join(r1, IP_DROP_MEMBERSHIP, "239.1.2.3", "0.0.0.0")));
    printf("r1 leave 239.1.2.3 lo: %s\n", en(joinn(r1, IP_DROP_MEMBERSHIP, "239.1.2.3", "0.0.0.0", 1)));
    drain(n, "notify", 0);
    printf("r2 leave 239.1.2.3 any: %s\n", en(join(r2, IP_DROP_MEMBERSHIP, "239.1.2.3", "0.0.0.0")));
    drain(n, "notify", 0);
    send_to(s, "239.1.2.3", 5555, "left");
    recv_all(r1, "r1");
    recv_all(r2, "r2");
    // 閉じると入っていた組を出る
    close(r1);
    drain(n, "close r1", 0);
    close(r2);
    close(r3);
    close(s);
    drain(n, "close rest", 0);

    // ソケットごとに 20 まで (igmp_max_memberships)
    int r5 = udp4(0, NULL, 0);
    int ok = 0, last = 0;
    for (int i = 1; i <= 21; i++) {
        char grp[32];
        snprintf(grp, sizeof grp, "239.0.0.%d", i);
        last = join(r5, IP_ADD_MEMBERSHIP, grp, "0.0.0.0");
        ok += !last;
    }
    notes = 0;
    drain(n, "", 1);
    printf("max memberships: %d joined, then %s, %d notes\n", ok, en(last), notes);
    close(r5);
    notes = 0;
    drain(n, "", 1);
    printf("close: %d notes\n", notes);
    dump(AF_INET, eth);
    dump(AF_INET, 1);
    dump(AF_PACKET, eth);
    proc_igmp();
    return 0;
}
