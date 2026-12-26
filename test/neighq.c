// 近所さがしがしくじったとき、そのあて先を待っていたパケットをみな捨てるか (Linux の neigh_invalidate: arp_queue の
// ものそれぞれに error_report → ipv4_link_failure / ip6_link_failure で自分から自分へ「たどりつけない」)。近くに
// いないあて先 (QEMU のユーザーネットワーク: IPv4 は 10.0.2.210、IPv6 は SLAAC の fec0::/64 の fec0::210) へ、
// IPv4 と IPv6 で:
//   A: つながない UDP (IP_RECVERR / IPV6_RECVERR) から 0 秒に 3 つ (a1 a2 a3)
//   B: つないだ UDP から 0.5 秒に 1 つ (b1)。同じあて先なので、A のものといっしょに待つ
// - 0.3 秒: 表は INCOMPLETE
// - 3 秒ほどで 4 つともしくじる: raw のソケットに自分からの到達不能が 4 つ (どれも 3 秒ほど)、A のエラーの行列に 3 つ、
//   B の SO_ERROR は EHOSTUNREACH。4.5 秒の表は FAILED (aios は 1 つ目だけ捨て、うしろはまた 3 秒問い合わせていた)
// - 5 秒に A から a4 を送ると、また問い合わせはじめ (5.3 秒の表は INCOMPLETE)、8 秒ほどでしくじる。9 秒の表は FAILED
// 出すだけのテスト (root で: raw のソケット): 手本の Linux は ip=dhcp の virtio-net (test/ldiff.sh --root --net neighq)
//   aios の中で: sudo ./neighq      aarch64-linux-gnu-gcc -O2 -static -o neighq test/neighq.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/errqueue.h>
#include <linux/if_addr.h>
#include <linux/neighbour.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <netinet/icmp6.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static char buf[65536];
static struct timespec t0;

static const char *state_name(int s) {
    switch (s) {
    case NUD_INCOMPLETE: return "INCOMPLETE";
    case NUD_REACHABLE: return "REACHABLE";
    case NUD_STALE: return "STALE";
    case NUD_DELAY: return "DELAY";
    case NUD_PROBE: return "PROBE";
    case NUD_FAILED: return "FAILED";
    case NUD_NOARP: return "NOARP";
    case NUD_PERMANENT: return "PERMANENT";
    default: return "?";
    }
}

static long ms_since_t0(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (t.tv_sec - t0.tv_sec) * 1000 + (t.tv_nsec - t0.tv_nsec) / 1000000;
}

static const char *ename(int e) {
    switch (e) {
    case 0: return "ok";
    case EHOSTUNREACH: return "EHOSTUNREACH";
    case ENETUNREACH: return "ENETUNREACH";
    case ECONNREFUSED: return "ECONNREFUSED";
    case EAGAIN: return "EAGAIN";
    default: return strerror(e);
    }
}

struct fam {
    const char *name;
    int family;
    unsigned char dst[16];
    int alen;
    int a, b, raw;
    // raw のソケットに来た到達不能 (中の UDP の中身と、来た時刻を秒に丸めたもの)
    char got[16][8];
    long at[16];
    int ngot, shown;
};

// family の近くの番地の表の、f->dst の状態
static void show(struct fam *f, const char *when) {
    const char *st = "(none)";
    int s = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_ROUTE);
    struct {
        struct nlmsghdr h;
        struct ndmsg n;
    } req = {{sizeof req, RTM_GETNEIGH, NLM_F_REQUEST | NLM_F_DUMP, 1, 0}, {.ndm_family = f->family}};
    if (s < 0 || send(s, &req, sizeof req, 0) < 0) {
        printf("%s %s: netlink: %s\n", f->name, when, strerror(errno));
        if (s >= 0) close(s);
        return;
    }
    for (int done = 0; !done;) {
        int n = recv(s, buf, sizeof buf, 0);
        if (n <= 0) break;
        for (struct nlmsghdr *h = (struct nlmsghdr *)buf; NLMSG_OK(h, (unsigned)n); h = NLMSG_NEXT(h, n)) {
            if (h->nlmsg_type == NLMSG_DONE || h->nlmsg_type == NLMSG_ERROR) {
                done = 1;
                break;
            }
            if (h->nlmsg_type != RTM_NEWNEIGH) continue;
            struct ndmsg *nd = NLMSG_DATA(h);
            int alen = h->nlmsg_len - NLMSG_LENGTH(sizeof *nd);
            for (struct rtattr *a = (struct rtattr *)((char *)nd + NLMSG_ALIGN(sizeof *nd)); RTA_OK(a, alen); a = RTA_NEXT(a, alen))
                if (a->rta_type == NDA_DST && RTA_PAYLOAD(a) == (unsigned)f->alen && !memcmp(RTA_DATA(a), f->dst, f->alen))
                    st = state_name(nd->ndm_state);
        }
    }
    close(s);
    char a[64];
    inet_ntop(f->family, f->dst, a, sizeof a);
    printf("%s %s: neigh %s %s\n", f->name, when, a, st);
}

static socklen_t sa_of(struct fam *f, int port, struct sockaddr_storage *ss) {
    memset(ss, 0, sizeof *ss);
    if (f->family == AF_INET) {
        struct sockaddr_in *s = (struct sockaddr_in *)ss;
        s->sin_family = AF_INET;
        s->sin_port = htons(port);
        memcpy(&s->sin_addr, f->dst, 4);
        return sizeof *s;
    }
    struct sockaddr_in6 *s = (struct sockaddr_in6 *)ss;
    s->sin6_family = AF_INET6;
    s->sin6_port = htons(port);
    memcpy(&s->sin6_addr, f->dst, 16);
    return sizeof *s;
}

static void send_a(struct fam *f, const char *what) {
    struct sockaddr_storage ss;
    socklen_t sl = sa_of(f, 9, &ss);
    if (sendto(f->a, what, 2, 0, (struct sockaddr *)&ss, sl) != 2) printf("%s A %s: %s\n", f->name, what, ename(errno));
}

// eth0 に fec0::/64 の番地ができて、DAD が終わる (IFA_F_TENTATIVE がとれる) まで (15 秒まで)
static int slaac_ready(void) {
    int s = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_ROUTE);
    if (s < 0) return 0;
    struct {
        struct nlmsghdr h;
        struct ifaddrmsg a;
    } req = {{sizeof req, RTM_GETADDR, NLM_F_REQUEST | NLM_F_DUMP, 1, 0}, {.ifa_family = AF_INET6}};
    int ok = 0;
    if (send(s, &req, sizeof req, 0) == sizeof req) {
        for (int done = 0; !done;) {
            int n = recv(s, buf, sizeof buf, 0);
            if (n <= 0) break;
            for (struct nlmsghdr *h = (struct nlmsghdr *)buf; NLMSG_OK(h, (unsigned)n); h = NLMSG_NEXT(h, n)) {
                if (h->nlmsg_type == NLMSG_DONE || h->nlmsg_type == NLMSG_ERROR) {
                    done = 1;
                    break;
                }
                struct ifaddrmsg *a = NLMSG_DATA(h);
                unsigned flags = a->ifa_flags;
                const unsigned char *addr = NULL;
                int alen = IFA_PAYLOAD(h);
                for (struct rtattr *r = IFA_RTA(a); RTA_OK(r, alen); r = RTA_NEXT(r, alen)) {
                    if (r->rta_type == IFA_ADDRESS) addr = RTA_DATA(r);
                    if (r->rta_type == IFA_FLAGS) flags = *(unsigned *)RTA_DATA(r);
                }
                if (addr && addr[0] == 0xfe && addr[1] == 0xc0 && !(flags & IFA_F_TENTATIVE)) ok = 1;
            }
        }
    }
    close(s);
    return ok;
}

static void setup(struct fam *f) {
    int one = 1;
    f->a = socket(f->family, SOCK_DGRAM | SOCK_NONBLOCK, 0);
    if (f->family == AF_INET)
        setsockopt(f->a, IPPROTO_IP, IP_RECVERR, &one, sizeof one);
    else
        setsockopt(f->a, IPPROTO_IPV6, IPV6_RECVERR, &one, sizeof one);
    f->b = socket(f->family, SOCK_DGRAM | SOCK_NONBLOCK, 0);
    struct sockaddr_storage ss;
    socklen_t sl = sa_of(f, 9, &ss);
    if (connect(f->b, (struct sockaddr *)&ss, sl) < 0) printf("%s B connect: %s\n", f->name, ename(errno));
    if (f->family == AF_INET) {
        f->raw = socket(AF_INET, SOCK_RAW | SOCK_NONBLOCK, IPPROTO_ICMP);
    } else {
        f->raw = socket(AF_INET6, SOCK_RAW | SOCK_NONBLOCK, IPPROTO_ICMPV6);
        struct icmp6_filter flt;
        ICMP6_FILTER_SETBLOCKALL(&flt);
        ICMP6_FILTER_SETPASS(ICMP6_DST_UNREACH, &flt);
        setsockopt(f->raw, IPPROTO_ICMPV6, ICMP6_FILTER, &flt, sizeof flt);
    }
    if (f->raw < 0) printf("%s raw: %s\n", f->name, ename(errno));
}

// raw のソケットから読めるだけ読む: f->dst あての UDP を写した到達不能だけ、中身 (2 バイト) と時刻を覚える
static void drain_raw(struct fam *f) {
    for (;;) {
        long len = recv(f->raw, buf, sizeof buf, 0);
        if (len < 0) return;
        const unsigned char *icmp = (const unsigned char *)buf, *in, *dst, *udp;
        if (f->family == AF_INET) {
            int ihl = (buf[0] & 15) * 4;
            icmp += ihl;
            len -= ihl;
            if (len < 8 + 20 + 8 + 2 || icmp[0] != 3) continue;
            in = icmp + 8;
            dst = in + 16;
            udp = in + (in[0] & 15) * 4;
            if (in[9] != IPPROTO_UDP) continue;
        } else {
            if (len < 8 + 40 + 8 + 2 || icmp[0] != ICMP6_DST_UNREACH) continue;
            in = icmp + 8;
            dst = in + 24;
            udp = in + 40;
            if (in[6] != IPPROTO_UDP) continue;
        }
        if (memcmp(dst, f->dst, f->alen) || udp + 10 > icmp + len || f->ngot == 16) continue;
        snprintf(f->got[f->ngot], sizeof f->got[0], "%.2s", (const char *)udp + 8);
        // type と code も (IPv4 は 3 と 1、IPv6 は 1 と 3)
        f->at[f->ngot++] = (ms_since_t0() + 500) / 1000 * 1000 + icmp[0] * 10 + icmp[1];
    }
}

// until ミリ秒まで、raw のソケットを見ながら待つ
static void pump(struct fam *fs, int nf, long until) {
    for (;;) {
        for (int i = 0; i < nf; i++) drain_raw(&fs[i]);
        long left = until - ms_since_t0();
        if (left <= 0) return;
        struct pollfd p[2];
        for (int i = 0; i < nf; i++) p[i] = (struct pollfd){fs[i].raw, POLLIN, 0};
        poll(p, nf, left);
    }
}

static int cmp_str(const void *a, const void *b) {
    return strcmp((const char *)a, (const char *)b);
}

// raw のソケットに、前に出してから来たもの (中身の順に)
static void raw_result(struct fam *f, const char *when) {
    char line[16][64];
    int n = 0;
    for (int i = f->shown; i < f->ngot; i++) {
        long t = f->at[i];
        snprintf(line[n++], sizeof line[0], "%s at %lds type %ld code %ld", f->got[i], t / 1000, t % 1000 / 10, t % 10);
    }
    f->shown = f->ngot;
    qsort(line, n, sizeof line[0], cmp_str);
    printf("%s %s: raw %d\n", f->name, when, n);
    for (int i = 0; i < n; i++) printf("  %s\n", line[i]);
}

// A のエラーの行列 (中身、errno、どこから、type と code、知らせた番地が自分か)
static void errqueue(struct fam *f, const char *when) {
    int n = 0;
    printf("%s %s: A errqueue\n", f->name, when);
    for (;;) {
        char data[64], ctl[512];
        struct sockaddr_storage from;
        struct iovec iov = {data, sizeof data};
        struct msghdr m = {.msg_name = &from, .msg_namelen = sizeof from, .msg_iov = &iov, .msg_iovlen = 1, .msg_control = ctl, .msg_controllen = sizeof ctl};
        long r = recvmsg(f->a, &m, MSG_ERRQUEUE);
        if (r < 0) {
            if (errno != EAGAIN) printf("  recvmsg: %s\n", ename(errno));
            break;
        }
        n++;
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
            if (!((c->cmsg_level == IPPROTO_IP && c->cmsg_type == IP_RECVERR) ||
                  (c->cmsg_level == IPPROTO_IPV6 && c->cmsg_type == IPV6_RECVERR)))
                continue;
            struct sock_extended_err *e = (struct sock_extended_err *)CMSG_DATA(c);
            struct sockaddr *off = SO_EE_OFFENDER(e);
            char oa[64] = "none";
            if (off->sa_family == AF_INET) inet_ntop(AF_INET, &((struct sockaddr_in *)off)->sin_addr, oa, sizeof oa);
            if (off->sa_family == AF_INET6) inet_ntop(AF_INET6, &((struct sockaddr_in6 *)off)->sin6_addr, oa, sizeof oa);
            printf("  %.*s %s origin %u type %u code %u offender %s\n", (int)(r < 2 ? r : 2), data, ename(e->ee_errno),
                   e->ee_origin, e->ee_type, e->ee_code, oa);
        }
    }
    printf("  (%d)\n", n);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    struct fam fs[2] = {
        {.name = "v4", .family = AF_INET, .dst = {10, 0, 2, 210}, .alen = 4},
        {.name = "v6", .family = AF_INET6, .dst = {0xfe, 0xc0, [15] = 0x10, [14] = 0x02}, .alen = 16},
    };
    for (int i = 0; i < 150 && !slaac_ready(); i++) {
        struct timespec t = {0, 100000000};
        nanosleep(&t, NULL);
    }
    for (int i = 0; i < 2; i++) setup(&fs[i]);
    clock_gettime(CLOCK_MONOTONIC, &t0);
    for (int i = 0; i < 2; i++) {
        send_a(&fs[i], "a1");
        send_a(&fs[i], "a2");
        send_a(&fs[i], "a3");
    }
    pump(fs, 2, 300);
    for (int i = 0; i < 2; i++) show(&fs[i], "0.3s");
    pump(fs, 2, 500);
    for (int i = 0; i < 2; i++)
        if (send(fs[i].b, "b1", 2, 0) != 2) printf("%s B b1: %s\n", fs[i].name, ename(errno));
    pump(fs, 2, 4500);
    for (int i = 0; i < 2; i++) {
        raw_result(&fs[i], "4.5s");
        errqueue(&fs[i], "4.5s");
        int e = 0;
        socklen_t el = sizeof e;
        getsockopt(fs[i].b, SOL_SOCKET, SO_ERROR, &e, &el);
        printf("%s 4.5s: B SO_ERROR %s\n", fs[i].name, ename(e));
        show(&fs[i], "4.5s");
    }
    pump(fs, 2, 5000);
    for (int i = 0; i < 2; i++) send_a(&fs[i], "a4");
    pump(fs, 2, 5300);
    for (int i = 0; i < 2; i++) show(&fs[i], "5.3s");
    pump(fs, 2, 9000);
    for (int i = 0; i < 2; i++) {
        raw_result(&fs[i], "9s");
        errqueue(&fs[i], "9s");
        show(&fs[i], "9s");
    }
    return 0;
}
