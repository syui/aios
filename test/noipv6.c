// IPv6 を切るスイッチ。
//   net.ipv6.conf.{all,default,lo,eth0}.disable_ipv6 (Linux の addrconf_disable_ipv6 と dev_disable_change): どの値がどこへ
//     写るか、1 で番地と道がなくなること (知らせも)、番地と道を足せないこと (EACCES)、ソケットの答え、0 で戻ること、
//     分けた NET の中のもの
//   ipv6.disable=1 (起動の引数) で起きているとき: AF_INET6 のソケットは EAFNOSUPPORT で、/proc/sys/net/ipv6 と
//     /proc/net の IPv6 のファイルはなく、netlink の AF_INET6 は PF_UNSPEC のものになる
// 出すだけのテスト: root で、手本の Linux は virtio-net と QEMU のユーザーネットワーク (fec0::/64 の RA。MAC は既定の
// 52:54:00:12:34:56)。知らせは順をならべかえて出す
//   test/ldiff.sh --root --net noipv6        aios の中で: sudo ./noipv6 [eth0] [lo] [all] [net] (言わなければみな)
//   aarch64-linux-gnu-gcc -O2 -static -o noipv6 test/noipv6.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/if_link.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <net/if.h>
#include <netinet/in.h>
#include <poll.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const char *en(int e) {
    switch (e) {
    case 0: return "ok";
    case EINVAL: return "EINVAL";
    case ENETUNREACH: return "ENETUNREACH";
    case EHOSTUNREACH: return "EHOSTUNREACH";
    case ECONNREFUSED: return "ECONNREFUSED";
    case EADDRNOTAVAIL: return "EADDRNOTAVAIL";
    case EADDRINUSE: return "EADDRINUSE";
    case EACCES: return "EACCES";
    case EPERM: return "EPERM";
    case EAGAIN: return "EAGAIN";
    case EINPROGRESS: return "EINPROGRESS";
    case ENODEV: return "ENODEV";
    case ENOENT: return "ENOENT";
    case ESRCH: return "ESRCH";
    case EEXIST: return "EEXIST";
    case EOPNOTSUPP: return "EOPNOTSUPP";
    case EAFNOSUPPORT: return "EAFNOSUPPORT";
    case EPROTONOSUPPORT: return "EPROTONOSUPPORT";
    case ESOCKTNOSUPPORT: return "ESOCKTNOSUPPORT";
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

static char out[128][256];
static int nout;

static int by_text(const void *a, const void *b) {
    return strcmp(a, b);
}

static void flush_sorted(const char *what) {
    qsort(out, nout, sizeof out[0], by_text);
    if (!nout)
        printf("  %s: none\n", what);
    for (int i = 0; i < nout; i++)
        printf("  %s: %s\n", what, out[i]);
    nout = 0;
}

// ---- netlink ----

static char buf[65536];

static int nl(unsigned groups) {
    int s = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_ROUTE);
    struct sockaddr_nl a = {.nl_family = AF_NETLINK, .nl_groups = groups};
    bind(s, (struct sockaddr *)&a, sizeof a);
    return s;
}

static const char *ip6(const void *p) {
    static char b[4][INET6_ADDRSTRLEN];
    static int i;
    i = (i + 1) % 4;
    return inet_ntop(AF_INET6, p, b[i], sizeof b[i]);
}

static void line_of(struct nlmsghdr *h) {
    if (nout >= 128)
        return;
    char *o = out[nout];
    int n = 0;
    if (h->nlmsg_type == RTM_NEWADDR || h->nlmsg_type == RTM_DELADDR) {
        struct ifaddrmsg *a = NLMSG_DATA(h);
        if (a->ifa_family != AF_INET6)
            return;
        int len = IFA_PAYLOAD(h);
        const char *ip = "?";
        unsigned fl = a->ifa_flags;
        for (struct rtattr *r = IFA_RTA(a); RTA_OK(r, len); r = RTA_NEXT(r, len)) {
            if (r->rta_type == IFA_ADDRESS)
                ip = ip6(RTA_DATA(r));
            if (r->rta_type == IFA_FLAGS)
                fl = *(unsigned *)RTA_DATA(r);
        }
        n = snprintf(o, 256, "addr if%u %s/%u scope %u flags %#x", a->ifa_index, ip, a->ifa_prefixlen, a->ifa_scope, fl);
    } else if (h->nlmsg_type == RTM_NEWROUTE || h->nlmsg_type == RTM_DELROUTE) {
        struct rtmsg *r = NLMSG_DATA(h);
        if (r->rtm_family != AF_INET6)
            return;
        int len = RTM_PAYLOAD(h);
        const char *dst = "::", *gw = "-";
        unsigned oif = 0, metric = 0;
        for (struct rtattr *a = RTM_RTA(r); RTA_OK(a, len); a = RTA_NEXT(a, len)) {
            if (a->rta_type == RTA_DST)
                dst = ip6(RTA_DATA(a));
            if (a->rta_type == RTA_GATEWAY)
                gw = ip6(RTA_DATA(a));
            if (a->rta_type == RTA_OIF)
                oif = *(unsigned *)RTA_DATA(a);
            if (a->rta_type == RTA_PRIORITY)
                metric = *(unsigned *)RTA_DATA(a);
        }
        n = snprintf(o, 256, "route type %u %s/%u via %s if%u metric %u proto %u", r->rtm_type, dst, r->rtm_dst_len, gw, oif, metric, r->rtm_protocol);
    } else
        return;
    (void)n;
    nout++;
}

// dump の答えの、はじめの知らせの型と family (何もなければ DONE)
static void dump(int s, int type, int family, void (*cb)(struct nlmsghdr *), const char *say) {
    struct {
        struct nlmsghdr h;
        struct ifinfomsg r;
    } req = {{NLMSG_LENGTH(sizeof(struct ifinfomsg)), type, NLM_F_REQUEST | NLM_F_DUMP, 9, 0}, {.ifi_family = family}};
    send(s, &req, req.h.nlmsg_len, 0);
    int seen = 0, fams[2] = {0, 0};
    for (int end = 0; !end;) {
        struct pollfd p = {s, POLLIN, 0};
        if (poll(&p, 1, 2000) <= 0) {
            printf("  %s: no answer\n", say ? say : "dump");
            return;
        }
        long got = recv(s, buf, sizeof buf, 0);
        for (struct nlmsghdr *h = (void *)buf; NLMSG_OK(h, got); h = NLMSG_NEXT(h, got)) {
            if (h->nlmsg_type == NLMSG_DONE || h->nlmsg_type == NLMSG_ERROR) {
                if (say && !seen)
                    printf("  %s: %s\n", say, h->nlmsg_type == NLMSG_DONE ? "done, nothing" : en(-((struct nlmsgerr *)NLMSG_DATA(h))->error));
                end = 1;
                break;
            }
            seen = 1;
            unsigned char f = *(unsigned char *)NLMSG_DATA(h);
            fams[0] |= f == AF_INET;
            fams[1] |= f == AF_INET6;
            if (cb)
                cb(h);
        }
    }
    if (say && seen)
        printf("  %s: messages%s%s\n", say, fams[0] ? " inet" : "", fams[1] ? " inet6" : "");
}

static void rta(struct nlmsghdr *h, int type, const void *d, int len) {
    struct rtattr *a = (void *)((char *)h + NLMSG_ALIGN(h->nlmsg_len));
    a->rta_type = type;
    a->rta_len = RTA_LENGTH(len);
    memcpy(RTA_DATA(a), d, len);
    h->nlmsg_len = NLMSG_ALIGN(h->nlmsg_len) + RTA_ALIGN(a->rta_len);
}

static int ask(struct nlmsghdr *h) {
    int s = nl(0);
    h->nlmsg_flags |= NLM_F_REQUEST | NLM_F_ACK;
    send(s, h, h->nlmsg_len, 0);
    long got = recv(s, buf, sizeof buf, 0);
    struct nlmsghdr *r = (void *)buf;
    int e = got > 0 && r->nlmsg_type == NLMSG_ERROR ? -((struct nlmsgerr *)NLMSG_DATA(r))->error : 0;
    close(s);
    return e;
}

static int addr6(int add, int ifi, const char *ip, int plen) {
    struct {
        struct nlmsghdr h;
        struct ifaddrmsg a;
        char x[64];
    } q = {{NLMSG_LENGTH(sizeof q.a), add ? RTM_NEWADDR : RTM_DELADDR, add ? NLM_F_CREATE | NLM_F_EXCL : 0, 1, 0}, {AF_INET6, plen, IFA_F_NODAD, 0, ifi}, {0}};
    struct in6_addr a;
    inet_pton(AF_INET6, ip, &a);
    rta(&q.h, IFA_LOCAL, &a, 16);
    return ask(&q.h);
}

static int route6(int typ, const char *dst, int plen, const char *gw, int ifi) {
    struct {
        struct nlmsghdr h;
        struct rtmsg r;
        char x[128];
    } q = {{NLMSG_LENGTH(sizeof q.r), typ, typ == RTM_NEWROUTE ? NLM_F_CREATE | NLM_F_EXCL : 0, 1, 0},
           {.rtm_family = AF_INET6, .rtm_dst_len = plen, .rtm_table = typ == RTM_GETROUTE ? 0 : RT_TABLE_MAIN, .rtm_protocol = typ == RTM_NEWROUTE ? RTPROT_BOOT : 0, .rtm_type = typ == RTM_NEWROUTE ? RTN_UNICAST : 0},
           {0}};
    struct in6_addr a;
    inet_pton(AF_INET6, dst, &a);
    rta(&q.h, RTA_DST, &a, 16);
    if (gw) {
        inet_pton(AF_INET6, gw, &a);
        rta(&q.h, RTA_GATEWAY, &a, 16);
    }
    if (ifi)
        rta(&q.h, RTA_OIF, &ifi, 4);
    return ask(&q.h);
}

// IFLA_AF_SPEC の AF_INET6: DEVCONF_DISABLE_IPV6 (26) と IFLA_INET6_FLAGS の IF_READY
static void link_cb(struct nlmsghdr *h) {
    if (h->nlmsg_type != RTM_NEWLINK || nout >= 128)
        return;
    struct ifinfomsg *m = NLMSG_DATA(h);
    int len = h->nlmsg_len - NLMSG_LENGTH(sizeof *m), has = 0;
    long off = -1;
    unsigned fl = 0;
    for (struct rtattr *a = (void *)((char *)m + NLMSG_ALIGN(sizeof *m)); RTA_OK(a, len); a = RTA_NEXT(a, len)) {
        if (a->rta_type != IFLA_AF_SPEC)
            continue;
        int l = RTA_PAYLOAD(a);
        for (struct rtattr *b = RTA_DATA(a); RTA_OK(b, l); b = RTA_NEXT(b, l)) {
            if ((b->rta_type & NLA_TYPE_MASK) != AF_INET6)
                continue;
            has = 1;
            int k = RTA_PAYLOAD(b);
            for (struct rtattr *c = RTA_DATA(b); RTA_OK(c, k); c = RTA_NEXT(c, k)) {
                if (c->rta_type == IFLA_INET6_CONF)
                    off = ((int *)RTA_DATA(c))[26];
                if (c->rta_type == IFLA_INET6_FLAGS)
                    fl = *(unsigned *)RTA_DATA(c);
            }
        }
    }
    char name[IF_NAMESIZE] = "?";
    if_indextoname(m->ifi_index, name);
    if (strcmp(name, "lo") && strcmp(name, "eth0"))
        return;
    if (has)
        snprintf(out[nout++], 256, "%s disable_ipv6 %ld, IF_READY %u", name, off, fl >> 31);
    else
        snprintf(out[nout++], 256, "%s no AF_INET6", name);
}

// ---- 値と様子 ----

static int wr(const char *conf, const char *v) {
    char p[128];
    snprintf(p, sizeof p, "/proc/sys/net/ipv6/conf/%s/disable_ipv6", conf);
    int fd = open(p, O_WRONLY);
    if (fd < 0)
        return errno;
    int r = write(fd, v, strlen(v)) < 0 ? errno : 0;
    close(fd);
    return r;
}

static void values(void) {
    const char *n[] = {"all", "default", "lo", "eth0"};
    printf("  disable_ipv6:");
    for (int i = 0; i < 4; i++) {
        char p[128], v[32] = "";
        snprintf(p, sizeof p, "/proc/sys/net/ipv6/conf/%s/disable_ipv6", n[i]);
        int fd = open(p, O_RDONLY);
        if (fd < 0) {
            printf(" %s=%s", n[i], en(errno));
            continue;
        }
        long k = read(fd, v, sizeof v - 1);
        v[k > 0 ? k - 1 : 0] = 0;
        printf(" %s=%s", n[i], v);
        close(fd);
    }
    printf("\n");
}

static void file_lines(const char *path, const char *what) {
    FILE *f = fopen(path, "r");
    if (!f) {
        printf("  %s: %s\n", what, en(errno));
        return;
    }
    char l[256];
    while (nout < 128 && fgets(l, sizeof l, f)) {
        l[strcspn(l, "\n")] = 0;
        // igmp6 のタイマーと flags は時間で変わる: 口と組だけ
        if (strstr(path, "igmp6")) {
            char idx[16], dev[32], g[64];
            if (sscanf(l, "%15s %31s %63s", idx, dev, g) == 3)
                snprintf(l, sizeof l, "%s %s", dev, g);
        }
        snprintf(out[nout++], 256, "%s", l);
    }
    fclose(f);
    flush_sorted(what);
}

static void state(void) {
    values();
    int s = nl(0);
    dump(s, RTM_GETADDR, AF_INET6, line_of, NULL);
    flush_sorted("addrs");
    dump(s, RTM_GETROUTE, AF_INET6, line_of, NULL);
    flush_sorted("routes");
    dump(s, RTM_GETLINK, AF_UNSPEC, link_cb, NULL);
    flush_sorted("link");
    close(s);
    file_lines("/proc/net/if_inet6", "if_inet6");
    file_lines("/proc/net/igmp6", "igmp6");
}

// 知らせ (RTNLGRP_IPV6_IFADDR と RTNLGRP_IPV6_ROUTE): quiet ミリ秒だけ静かになるまで。RA が来るたびの、いまある番地の
// 知らせ (lifetime が新しくなった) は、いつ来るかがわからないので、もう出たものと同じなら出さない (only があれば、その口だけ)
static void events(int s, int quiet, const char *only) {
    static char ev[128][256];
    int n = 0;
    struct pollfd p = {s, POLLIN, 0};
    while (n < 128 && poll(&p, 1, quiet) > 0) {
        long got = recv(s, buf, sizeof buf, MSG_DONTWAIT);
        for (struct nlmsghdr *h = (void *)buf; got > 0 && NLMSG_OK(h, got); h = NLMSG_NEXT(h, got)) {
            nout = 0;
            line_of(h);
            if (nout && only && !strstr(out[0], only))
                continue;
            if (nout && n < 128)
                snprintf(ev[n++], 256, "%s %.240s", h->nlmsg_type == RTM_NEWADDR || h->nlmsg_type == RTM_NEWROUTE ? "+" : "-", out[0]);
        }
    }
    memcpy(out, ev, sizeof ev);
    nout = n;
    flush_sorted("event");
}

// eth0 に link-local でない、DAD のおわった番地ができるまで (30 秒まで)
static int wait_global(void) {
    for (int i = 0; i < 300; i++) {
        FILE *f = fopen("/proc/net/if_inet6", "r");
        char l[256], a[40], dev[32];
        unsigned x, y, sc, fl;
        int ok = 0;
        while (f && fgets(l, sizeof l, f))
            if (sscanf(l, "%39s %x %x %x %x %31s", a, &x, &y, &sc, &fl, dev) == 6 && !strcmp(dev, "eth0") && sc != 0x20 && !(fl & 0x40))
                ok = 1;
        if (f)
            fclose(f);
        if (ok)
            return 1;
        ms_sleep(100);
    }
    return 0;
}

// ---- ソケット ----

static struct sockaddr_in6 sa6(const char *ip, int port, unsigned scope) {
    struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_port = htons(port), .sin6_scope_id = scope};
    inet_pton(AF_INET6, ip, &a.sin6_addr);
    return a;
}

static void bind6(int type, const char *ip, unsigned scope) {
    int s = socket(AF_INET6, type | SOCK_CLOEXEC, 0);
    struct sockaddr_in6 a = sa6(ip, 0, scope);
    int r = bind(s, (void *)&a, sizeof a) ? errno : 0;
    printf("  bind %s %s: %s\n", type == SOCK_STREAM ? "tcp" : "udp", ip, en(r));
    close(s);
}

static void conn6(int type, const char *ip, int port, unsigned scope) {
    // TCP は 1 秒だけ待つ (だれも答えないところへは、何分も待つ)
    int s = socket(AF_INET6, type | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    struct sockaddr_in6 a = sa6(ip, port, scope), me;
    socklen_t l = sizeof me;
    int r = connect(s, (void *)&a, sizeof a) ? errno : 0;
    struct pollfd p = {s, POLLOUT, 0};
    if (r == EINPROGRESS && poll(&p, 1, 1000) > 0) {
        socklen_t n = sizeof r;
        getsockopt(s, SOL_SOCKET, SO_ERROR, &r, &n);
    }
    printf("  connect %s %s: %s", type == SOCK_STREAM ? "tcp" : "udp", ip, en(r));
    if (!r && !getsockname(s, (void *)&me, &l))
        printf(", from %s", ip6(&me.sin6_addr));
    printf("\n");
    close(s);
}

static void send6(const char *ip, unsigned scope) {
    int s = socket(AF_INET6, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    struct sockaddr_in6 a = sa6(ip, 9, scope);
    int r = sendto(s, "x", 1, 0, (void *)&a, sizeof a) < 0 ? errno : 0;
    printf("  sendto udp %s: %s\n", ip, en(r));
    close(s);
}

// [::] で待つ TCP に、v4 (127.0.0.1) と v6 (::1) から
static void dual(void) {
    int l = socket(AF_INET6, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct sockaddr_in6 a = sa6("::", 0, 0);
    socklen_t n = sizeof a;
    int r = bind(l, (void *)&a, sizeof a) || listen(l, 4) ? errno : 0;
    getsockname(l, (void *)&a, &n);
    printf("  listen [::]: %s\n", en(r));
    int c = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct sockaddr_in v4 = {.sin_family = AF_INET, .sin_port = a.sin6_port, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    printf("  v4 to [::]: %s\n", en(connect(c, (void *)&v4, sizeof v4) ? errno : 0));
    close(c);
    c = socket(AF_INET6, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct sockaddr_in6 m = sa6("::ffff:127.0.0.1", ntohs(a.sin6_port), 0);
    printf("  mapped v4 to [::]: %s\n", en(connect(c, (void *)&m, sizeof m) ? errno : 0));
    close(c);
    conn6(SOCK_STREAM, "::1", ntohs(a.sin6_port), 0);
    close(l);
}

static void join6(int ifi) {
    int s = socket(AF_INET6, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    struct ipv6_mreq m = {.ipv6mr_interface = ifi};
    inet_pton(AF_INET6, "ff02::1234", &m.ipv6mr_multiaddr);
    printf("  join ff02::1234 if%d: %s\n", ifi, en(setsockopt(s, IPPROTO_IPV6, IPV6_ADD_MEMBERSHIP, &m, sizeof m) ? errno : 0));
    file_lines("/proc/net/igmp6", "igmp6 joined");
    close(s);
}

static void sockets(int eth0) {
    bind6(SOCK_STREAM, "::", 0);
    bind6(SOCK_STREAM, "::1", 0);
    bind6(SOCK_DGRAM, "::1", 0);
    bind6(SOCK_DGRAM, "fec0::5054:ff:fe12:3456", 0);
    bind6(SOCK_DGRAM, "fe80::5054:ff:fe12:3456", eth0);
    conn6(SOCK_DGRAM, "::1", 9, 0);
    conn6(SOCK_DGRAM, "fec0::2", 9, 0);
    conn6(SOCK_DGRAM, "fec0::5054:ff:fe12:3456", 9, 0);
    conn6(SOCK_DGRAM, "fe80::2", 9, eth0);
    conn6(SOCK_DGRAM, "ff02::1", 9, eth0);
    conn6(SOCK_DGRAM, "2001:db8::1", 9, 0);
    conn6(SOCK_DGRAM, "::", 9, 0);
    send6("::1", 0);
    send6("fec0::2", 0);
    send6("ff02::1", eth0);
    dual();
    printf("  route get ::1: %s\n", en(route6(RTM_GETROUTE, "::1", 128, NULL, 0)));
    printf("  route get fec0::2: %s\n", en(route6(RTM_GETROUTE, "fec0::2", 128, NULL, 0)));
}

// ---- disable_ipv6 ----

static void write_and_see(int ev, const char *conf, const char *v) {
    printf("-- %s <- %s\n", conf, v);
    printf("  write: %s\n", en(wr(conf, v)));
    events(ev, 400, strcmp(conf, "lo") ? NULL : "if1");
}

static int listener(void) {
    int ev = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_ROUTE);
    struct sockaddr_nl na = {.nl_family = AF_NETLINK, .nl_groups = 1 << (RTNLGRP_IPV6_IFADDR - 1) | 1 << (RTNLGRP_IPV6_ROUTE - 1)};
    bind(ev, (void *)&na, sizeof na);
    return ev;
}

// つないだ UDP のソケット (切る前からあるもの)
static int udp_to(const char *ip) {
    int u = socket(AF_INET6, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    struct sockaddr_in6 a = sa6(ip, 9, 0);
    printf("  udp to %s: %s\n", ip, en(connect(u, (void *)&a, sizeof a) ? errno : 0));
    return u;
}

static void old_socket(int u, const char *to) {
    printf("  send on the old socket to %s: %s\n", to, en(send(u, "x", 1, 0) < 0 ? errno : 0));
}

static void back_on(int ev) {
    printf("-- all <- 0\n  write: %s\n", en(wr("all", "0")));
    printf("  global address: %s\n", wait_global() ? "yes" : "no");
    events(ev, 400, NULL);
    state();
}

static void part_eth0(int eth0) {
    printf("== eth0\n");
    state();
    int ev = listener(), u = udp_to("fec0::2");
    write_and_see(ev, "default", "1");
    values();
    write_and_see(ev, "default", "0");
    printf("-- ip -6 addr / route add\n");
    printf("  addr eth0: %s\n", en(addr6(1, eth0, "2001:db8:9::1", 64)));
    printf("  route eth0: %s\n", en(route6(RTM_NEWROUTE, "2001:db8:a::", 48, "fe80::2", eth0)));
    events(ev, 400, NULL);
    write_and_see(ev, "eth0", "1");
    state();
    old_socket(u, "fec0::2");
    sockets(eth0);
    join6(eth0);
    printf("  addr add eth0: %s\n", en(addr6(1, eth0, "2001:db8:9::1", 64)));
    printf("  addr add eth0 /129: %s\n", en(addr6(1, eth0, "2001:db8:9::1", 129)));
    printf("  addr add eth0 ff02::9: %s\n", en(addr6(1, eth0, "ff02::9", 64)));
    printf("  addr del eth0: %s\n", en(addr6(0, eth0, "2001:db8:9::1", 64)));
    printf("  route add eth0 via link-local: %s\n", en(route6(RTM_NEWROUTE, "2001:db8:a::", 48, "fe80::2", eth0)));
    printf("  route add eth0 via global: %s\n", en(route6(RTM_NEWROUTE, "2001:db8:a::", 48, "fec0::2", eth0)));
    printf("  route add eth0: %s\n", en(route6(RTM_NEWROUTE, "2001:db8:a::", 48, NULL, eth0)));
    printf("  route add via global: %s\n", en(route6(RTM_NEWROUTE, "2001:db8:a::", 48, "fec0::2", 0)));
    printf("  route del: %s\n", en(route6(RTM_DELROUTE, "2001:db8:a::", 48, NULL, eth0)));
    write_and_see(ev, "eth0", "2");
    values();
    back_on(ev);
    old_socket(u, "fec0::2");
    close(ev);
    close(u);
}

static void part_lo(int eth0) {
    printf("== lo\n");
    int ev = listener(), w = udp_to("::1");
    write_and_see(ev, "lo", "1");
    state();
    sockets(eth0);
    printf("  addr add lo: %s\n", en(addr6(1, 1, "2001:db8:9::1", 64)));
    printf("  route add lo: %s\n", en(route6(RTM_NEWROUTE, "2001:db8:a::", 48, NULL, 1)));
    write_and_see(ev, "lo", "0");
    state();
    conn6(SOCK_DGRAM, "::1", 9, 0);
    old_socket(w, "::1");
    close(ev);
    close(w);
}

static void part_all(int eth0) {
    printf("== all\n");
    int ev = listener(), u = udp_to("fec0::2"), w = udp_to("::1");
    write_and_see(ev, "all", "1");
    state();
    sockets(eth0);
    old_socket(u, "fec0::2");
    write_and_see(ev, "all", "7");
    values();
    write_and_see(ev, "lo", "0");
    values();
    write_and_see(ev, "all", "x");
    write_and_see(ev, "all", "99999999999");
    write_and_see(ev, "all", "-1");
    values();
    back_on(ev);
    sockets(eth0);
    printf("-- not root\n");
    fflush(stdout);
    if (!fork()) {
        if (setresgid(65534, 65534, 65534) || setresuid(65534, 65534, 65534))
            _exit(1);
        printf("  write all: %s\n", en(wr("all", "1")));
        fflush(stdout);
        _exit(0);
    }
    wait(NULL);
    values();
    close(ev);
    close(u);
    close(w);
}

// ---- 分けた NET の中 ----

static void lo_updown(int up) {
    int s = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    struct ifreq r = {0};
    strcpy(r.ifr_name, "lo");
    r.ifr_flags = up ? IFF_UP : 0;
    printf("  lo %s: %s\n", up ? "up" : "down", en(ioctl(s, SIOCSIFFLAGS, &r) ? errno : 0));
    close(s);
}

static void mine(void) {
    values();
    int s = nl(0);
    dump(s, RTM_GETADDR, AF_INET6, line_of, NULL);
    flush_sorted("addrs");
    close(s);
    file_lines("/proc/net/if_inet6", "if_inet6");
    bind6(SOCK_DGRAM, "::1", 0);
    conn6(SOCK_DGRAM, "::1", 9, 0);
}

static void apart(int outside) {
    printf("== a new NET (outside: all %d)\n", outside);
    fflush(stdout);
    if (!fork()) {
        if (unshare(CLONE_NEWNET)) {
            printf("  unshare: %s\n", en(errno));
            fflush(stdout);
            _exit(1);
        }
        printf("-- new\n");
        mine();
        printf("-- up\n");
        lo_updown(1);
        mine();
        printf("-- lo <- 1\n  write: %s\n", en(wr("lo", "1")));
        mine();
        printf("-- lo <- 0\n  write: %s\n", en(wr("lo", "0")));
        mine();
        printf("-- all <- 1, down, up\n  write: %s\n", en(wr("all", "1")));
        lo_updown(0);
        lo_updown(1);
        mine();
        printf("-- down, all <- 0, up\n");
        lo_updown(0);
        printf("  write: %s\n", en(wr("all", "0")));
        mine();
        lo_updown(1);
        mine();
        printf("-- all <- 1 (and leave)\n  write: %s\n", en(wr("all", "1")));
        fflush(stdout);
        _exit(0);
    }
    wait(NULL);
    printf("-- outside\n");
    values();
}

// ---- ipv6.disable=1 ----

static void sock(int type, int proto) {
    int s = socket(AF_INET6, type, proto);
    printf("  socket(AF_INET6, %d, %d): %s\n", type, proto, en(s < 0 ? errno : 0));
    if (s >= 0)
        close(s);
}

static void off_at_boot(void) {
    const char *f[] = {"/proc/sys/net/ipv6", "/proc/sys/net/ipv6/conf/all/disable_ipv6", "/proc/sys/net/ipv4", "/proc/net/if_inet6", "/proc/net/ipv6_route", "/proc/net/tcp6", "/proc/net/udp6",
                       "/proc/net/raw6", "/proc/net/igmp6", "/proc/net/mcfilter6", "/proc/net/sockstat6", "/proc/net/tcp", "/proc/net/sockstat"};
    for (unsigned i = 0; i < sizeof f / sizeof *f; i++)
        printf("  %s: %s\n", f[i], en(access(f[i], F_OK) ? errno : 0));
    sock(SOCK_STREAM, 0);
    sock(SOCK_DGRAM, 0);
    sock(SOCK_DGRAM, 58);
    sock(SOCK_RAW, 58);
    sock(SOCK_RAW, 0);
    sock(SOCK_STREAM, 17);
    sock(SOCK_STREAM, 300);
    sock(SOCK_SEQPACKET, 0);
    sock(0, 0);
    sock(11, 0);
    int sv[2];
    printf("  socketpair(AF_INET6): %s\n", en(socketpair(AF_INET6, SOCK_STREAM, 0, sv) ? errno : 0));
    int s = nl(0);
    dump(s, RTM_GETADDR, AF_INET6, NULL, "dump addr inet6");
    dump(s, RTM_GETADDR, AF_UNSPEC, NULL, "dump addr");
    dump(s, RTM_GETROUTE, AF_INET6, NULL, "dump route inet6");
    dump(s, RTM_GETROUTE, AF_UNSPEC, NULL, "dump route");
    dump(s, RTM_GETNEIGH, AF_INET6, NULL, "dump neigh inet6");
    dump(s, RTM_GETMULTICAST, AF_INET6, NULL, "dump multicast inet6");
    dump(s, RTM_GETLINK, AF_UNSPEC, link_cb, NULL);
    flush_sorted("link");
    close(s);
    int eth0 = if_nametoindex("eth0");
    printf("  addr add eth0: %s\n", en(addr6(1, eth0, "2001:db8:9::1", 64)));
    printf("  addr del eth0: %s\n", en(addr6(0, eth0, "2001:db8:9::1", 64)));
    printf("  route add eth0: %s\n", en(route6(RTM_NEWROUTE, "2001:db8:a::", 48, NULL, eth0)));
    printf("  route del eth0: %s\n", en(route6(RTM_DELROUTE, "2001:db8:a::", 48, NULL, eth0)));
    printf("  route get ::1: %s\n", en(route6(RTM_GETROUTE, "::1", 128, NULL, 0)));
    // IPv4 はそのまま
    int l = socket(AF_INET, SOCK_STREAM, 0), c = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t n = sizeof a;
    bind(l, (void *)&a, sizeof a);
    listen(l, 1);
    getsockname(l, (void *)&a, &n);
    printf("  v4 tcp: %s\n", en(connect(c, (void *)&a, sizeof a) ? errno : 0));
    close(c);
    close(l);
    printf("-- a new NET\n");
    fflush(stdout);
    if (!fork()) {
        if (!unshare(CLONE_NEWNET)) {
            sock(SOCK_STREAM, 0);
            printf("  /proc/net/if_inet6: %s\n", en(access("/proc/thread-self/net/if_inet6", F_OK) ? errno : 0));
            printf("  /proc/sys/net/ipv6: %s\n", en(access("/proc/sys/net/ipv6", F_OK) ? errno : 0));
        }
        fflush(stdout);
        _exit(0);
    }
    wait(NULL);
}

static int part(int c, char **v, const char *name) {
    for (int i = 1; i < c; i++)
        if (!strcmp(v[i], name))
            return 1;
    return c == 1;
}

int main(int c, char **v) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    int s = socket(AF_INET6, SOCK_DGRAM, 0), eth0 = if_nametoindex("eth0");
    if (s < 0) {
        printf("== off at boot (%s)\n", en(errno));
        off_at_boot();
        return 0;
    }
    close(s);
    // 起動の引数の ipv6.disable_ipv6=1 で起きたなら、まずそれを
    printf("== at boot\n");
    values();
    wr("all", "0");
    printf("  global address: %s\n", wait_global() ? "yes" : "no");
    if (part(c, v, "eth0"))
        part_eth0(eth0);
    if (part(c, v, "lo"))
        part_lo(eth0);
    if (part(c, v, "all"))
        part_all(eth0);
    if (part(c, v, "net")) {
        apart(0);
        wr("all", "1");
        apart(1);
        wr("all", "0");
    }
    return 0;
}
