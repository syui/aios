// SOL_SOCKET の付帯データ: 受けるときの時刻 (SO_TIMESTAMP、SO_TIMESTAMPNS、_NEW、SO_TIMESTAMPING)、SO_RCVMARK、
// SO_RCVPRIORITY (UDP と、AF_UNIX の dgram と seqpacket)、送るときの SOL_SOCKET の付帯データのたしかめ、AF_UNIX の
// SO_INQ (SCM_INQ)、SO_PEERGROUPS、SO_PEERNAME、SO_BUF_LOCK。時刻は値でなく「いまに近いか」だけ
// 出すだけのテスト (test/ldiff.sh sockcmsg、test/ldiff.sh --root sockcmsg)
//   aios の中で: ./sockcmsg      aarch64-linux-gnu-gcc -O2 -static -o sockcmsg test/sockcmsg.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <grp.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#ifndef SO_TIMESTAMP_NEW
#define SO_TIMESTAMP_NEW 63
#define SO_TIMESTAMPNS_NEW 64
#define SO_TIMESTAMPING_NEW 65
#endif
#ifndef SO_RCVMARK
#define SO_RCVMARK 75
#endif
#ifndef SO_RCVPRIORITY
#define SO_RCVPRIORITY 82
#endif
#ifndef SO_INQ
#define SO_INQ 84
#endif
#ifndef SO_BUF_LOCK
#define SO_BUF_LOCK 72
#endif
#ifndef SO_PEERGROUPS
#define SO_PEERGROUPS 59
#endif
#define TS_RX_SOFTWARE (1 << 3)
#define TS_SOFTWARE (1 << 4)
#define TS_OPT_RX_FILTER (1 << 17)

static const char *en(int e) {
    static char b[16];
    switch (e) {
    case 0: return "ok";
    case EINVAL: return "EINVAL";
    case ENOPROTOOPT: return "ENOPROTOOPT";
    case EOPNOTSUPP: return "EOPNOTSUPP";
    case EPERM: return "EPERM";
    case ENOTCONN: return "ENOTCONN";
    case ENODATA: return "ENODATA";
    case ERANGE: return "ERANGE";
    case EAGAIN: return "EAGAIN";
    }
    snprintf(b, sizeof b, "e%d", e);
    return b;
}

// いまから 10 秒前までの時刻か
static const char *near(int64_t sec, int64_t sub, int64_t per) {
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    if (sub < 0 || sub >= per) return "bad-sub";
    if (sec > t.tv_sec + 1 || sec < t.tv_sec - 10) return "far";
    return "near";
}

static void dump(const char *what, struct msghdr *m, ssize_t n) {
    printf("%s: ret=%zd%s%s", what, n, m->msg_flags & MSG_CTRUNC ? " CTRUNC" : "", m->msg_flags & MSG_TRUNC ? " TRUNC" : "");
    if (m->msg_control) {
        for (struct cmsghdr *c = CMSG_FIRSTHDR(m); c; c = CMSG_NXTHDR(m, c)) {
            unsigned char *d = CMSG_DATA(c);
            size_t dl = c->cmsg_len >= CMSG_LEN(0) ? c->cmsg_len - CMSG_LEN(0) : 0;
            printf(" [%d,%d,%zu", c->cmsg_level, c->cmsg_type, (size_t)c->cmsg_len);
            int64_t q[6] = {0};
            memcpy(q, d, dl < sizeof q ? dl : sizeof q);
            uint32_t u = 0;
            memcpy(&u, d, dl < 4 ? dl : 4);
            if (c->cmsg_level == SOL_SOCKET) {
                switch (c->cmsg_type) {
                case SO_TIMESTAMP:
                case SO_TIMESTAMP_NEW:
                    if (dl >= 16) printf(" %s", near(q[0], q[1], 1000000));
                    break;
                case SO_TIMESTAMPNS:
                case SO_TIMESTAMPNS_NEW:
                    if (dl >= 16) printf(" %s", near(q[0], q[1], 1000000000));
                    break;
                case SO_TIMESTAMPING:
                case SO_TIMESTAMPING_NEW:
                    if (dl >= 48)
                        printf(" %s %lld.%lld %lld.%lld", near(q[0], q[1], 1000000000), (long long)q[2], (long long)q[3],
                               (long long)q[4], (long long)q[5]);
                    break;
                case SCM_CREDENTIALS: {
                    struct ucred uc;
                    memcpy(&uc, d, sizeof uc);
                    // uid は 0 か、それ以外か (手本の Linux のテストは nobody で動くので、overflowuid と自分を
                    // 見分けられない)
                    printf(" pid=%s uid=%s", uc.pid == getpid() ? "me" : uc.pid == 0 ? "0" : "other",
                           uc.uid == 0 ? "0" : (uc.uid == getuid() || uc.uid == 65534) ? "me/ovf" : "other");
                    break;
                }
                case SO_MARK:
                case SO_PRIORITY:
                case SO_INQ:
                    printf(" %u", u);
                    break;
                }
            } else if (c->cmsg_level == IPPROTO_IP && c->cmsg_type == IP_PKTINFO) {
                printf(" pktinfo");
            } else if (c->cmsg_level == IPPROTO_IPV6 && c->cmsg_type == IPV6_PKTINFO) {
                printf(" pktinfo6");
            }
            printf("]");
        }
    }
    printf(" controllen=%zu\n", (size_t)m->msg_controllen);
}

static int wait_in(int fd) {
    struct pollfd p = {fd, POLLIN, 0};
    return poll(&p, 1, 2000);
}

// 1 つ受けて、付帯データを見せる (room は入れ物の長さ、-1 なら msg_control は NULL)
static void recv_wait(const char *what, int fd, int room, int flags) {
    char buf[64];
    union {
        char b[512];
        struct cmsghdr align;
    } ctl;
    memset(&ctl, 0, sizeof ctl);
    struct iovec iov = {buf, sizeof buf};
    struct msghdr m = {0};
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    if (room >= 0) {
        m.msg_control = ctl.b;
        m.msg_controllen = room;
    }
    wait_in(fd);
    ssize_t n = recvmsg(fd, &m, flags);
    if (n < 0) {
        printf("%s: %s\n", what, en(errno));
        return;
    }
    dump(what, &m, n);
}

static void recv_show(const char *what, int fd, int room, int flags) {
    recv_wait(what, fd, room, flags | MSG_DONTWAIT);
}

static int seti(int fd, int opt, int v) {
    return setsockopt(fd, SOL_SOCKET, opt, &v, sizeof v) ? errno : 0;
}

static int udp_pair(int fam, int *r, int *s) {
    *r = socket(fam, SOCK_DGRAM, 0);
    *s = socket(fam, SOCK_DGRAM, 0);
    struct sockaddr_storage a = {0};
    socklen_t al;
    if (fam == AF_INET) {
        struct sockaddr_in *i = (void *)&a;
        i->sin_family = AF_INET;
        i->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        al = sizeof *i;
    } else {
        struct sockaddr_in6 *i = (void *)&a;
        i->sin6_family = AF_INET6;
        i->sin6_addr = in6addr_loopback;
        al = sizeof *i;
    }
    if (bind(*r, (void *)&a, al) || getsockname(*r, (void *)&a, &al) || connect(*s, (void *)&a, al)) return -1;
    return 0;
}

// UDP: 受ける口に opt をつけて 1 つ送って受ける
static void udp_case(const char *what, int fam, int opt, const void *v, int vl, int opt2, int v2) {
    int r, s;
    if (udp_pair(fam, &r, &s)) {
        printf("%s: setup %s\n", what, en(errno));
        return;
    }
    if (opt && setsockopt(r, SOL_SOCKET, opt, v, vl)) printf("%s: set %s\n", what, en(errno));
    if (opt2 == -1) {
        int one = 1;
        if (fam == AF_INET) setsockopt(r, IPPROTO_IP, IP_PKTINFO, &one, sizeof one);
        else setsockopt(r, IPPROTO_IPV6, IPV6_RECVPKTINFO, &one, sizeof one);
    } else if (opt2) {
        seti(r, opt2, v2);
    }
    send(s, "hello", 5, 0);
    recv_show(what, r, 512, 0);
    close(r);
    close(s);
}

// 送るときの SOL_SOCKET の付帯データ (__sock_cmsg_send)
static void send_cmsg(const char *what, int type, int len, uint32_t val, int rcv) {
    int r, s;
    if (udp_pair(AF_INET, &r, &s)) return;
    if (rcv) seti(r, rcv, 1);
    union {
        char b[64];
        struct cmsghdr align;
    } ctl;
    memset(&ctl, 0, sizeof ctl);
    struct cmsghdr *c = (void *)ctl.b;
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = type;
    c->cmsg_len = len;
    memcpy(CMSG_DATA(c), &val, 4);
    struct iovec iov = {"x", 1};
    struct msghdr m = {0};
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    m.msg_control = ctl.b;
    m.msg_controllen = CMSG_SPACE(8);
    ssize_t n = sendmsg(s, &m, 0);
    printf("%s: send %s\n", what, n < 0 ? en(errno) : "ok");
    if (n >= 0 && rcv) recv_show(what, r, 512, 0);
    close(r);
    close(s);
}

static void unix_dgram(int typ, const char *name) {
    char w[64];
    int sv[2];
    socketpair(AF_UNIX, typ, 0, sv);
    snprintf(w, sizeof w, "%s none", name);
    send(sv[0], "a", 1, 0);
    recv_show(w, sv[1], 512, 0);

    seti(sv[1], SO_TIMESTAMP, 1);
    seti(sv[1], SO_PASSCRED, 1);
    send(sv[0], "b", 1, 0);
    snprintf(w, sizeof w, "%s ts+cred", name);
    recv_show(w, sv[1], 512, 0);
    send(sv[0], "c", 1, 0);
    snprintf(w, sizeof w, "%s ts+cred room=%d", name, (int)CMSG_SPACE(16));
    recv_show(w, sv[1], CMSG_SPACE(16), 0);
    send(sv[0], "d", 1, 0);
    snprintf(w, sizeof w, "%s ts+cred room=20", name);
    recv_show(w, sv[1], 20, 0);
    send(sv[0], "e", 1, 0);
    snprintf(w, sizeof w, "%s ts+cred null", name);
    recv_show(w, sv[1], -1, 0);
    send(sv[0], "f", 1, 0);
    snprintf(w, sizeof w, "%s ts+cred peek", name);
    recv_show(w, sv[1], 512, MSG_PEEK);
    recv_show(w, sv[1], 512, 0);
    seti(sv[1], SO_PASSCRED, 0);
    seti(sv[1], SO_TIMESTAMP, 0);

    seti(sv[1], SO_TIMESTAMPNS_NEW, 1);
    send(sv[0], "g", 1, 0);
    snprintf(w, sizeof w, "%s tsns_new", name);
    recv_show(w, sv[1], 512, 0);
    seti(sv[1], SO_TIMESTAMPNS_NEW, 0);

    // SO_TIMESTAMPING だけ: AF_UNIX は SOCK_RCVTSTAMP のときしか時刻を見ない
    int f = TS_SOFTWARE | TS_RX_SOFTWARE;
    setsockopt(sv[1], SOL_SOCKET, SO_TIMESTAMPING, &f, sizeof f);
    send(sv[0], "h", 1, 0);
    snprintf(w, sizeof w, "%s tsing", name);
    recv_show(w, sv[1], 512, 0);
    seti(sv[1], SO_TIMESTAMP_NEW, 1);
    send(sv[0], "i", 1, 0);
    snprintf(w, sizeof w, "%s tsing+ts_new", name);
    recv_show(w, sv[1], 512, 0);
    seti(sv[1], SO_TIMESTAMP_NEW, 0);
    f = 0;
    setsockopt(sv[1], SOL_SOCKET, SO_TIMESTAMPING, &f, sizeof f);

    // 送ったあとで入れる (受けるときの時刻) と、送ったあとで切る
    send(sv[0], "j", 1, 0);
    seti(sv[1], SO_TIMESTAMP, 1);
    snprintf(w, sizeof w, "%s ts-after-send", name);
    recv_show(w, sv[1], 512, 0);
    send(sv[0], "k", 1, 0);
    seti(sv[1], SO_TIMESTAMP, 0);
    snprintf(w, sizeof w, "%s ts-off-after-send", name);
    recv_show(w, sv[1], 512, 0);

    // SO_RCVMARK と SO_RCVPRIORITY は AF_UNIX にはない (sock_recv_cmsgs を呼ばない)
    seti(sv[1], SO_RCVMARK, 1);
    seti(sv[1], SO_RCVPRIORITY, 1);
    send(sv[0], "l", 1, 0);
    snprintf(w, sizeof w, "%s rcvmark+rcvprio", name);
    recv_show(w, sv[1], 512, 0);

    // EOF: メッセージがなければ付帯データもない
    seti(sv[1], SO_PASSCRED, 1);
    seti(sv[1], SO_TIMESTAMP, 1);
    shutdown(sv[1], SHUT_RD);
    snprintf(w, sizeof w, "%s eof", name);
    recv_wait(w, sv[1], 512, 0);
    close(sv[0]);
    close(sv[1]);
}

static void unix_inq(void) {
    int sv[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    int one = 1;
    printf("inq set: %s\n", en(seti(sv[1], SO_INQ, 1)));
    int two = 2;
    printf("inq set 2: %s\n", setsockopt(sv[1], SOL_SOCKET, SO_INQ, &two, sizeof two) ? en(errno) : "ok");
    long l = 1;
    printf("inq set long: %s\n", setsockopt(sv[1], SOL_SOCKET, SO_INQ, &l, sizeof l) ? en(errno) : "ok");
    socklen_t gl = sizeof one;
    printf("inq get: %s\n", getsockopt(sv[1], SOL_SOCKET, SO_INQ, &one, &gl) ? en(errno) : "ok");
    send(sv[0], "0123456789", 10, 0);
    char buf[4];
    struct iovec iov = {buf, 4};
    union {
        char b[256];
        struct cmsghdr align;
    } ctl;
    struct msghdr m = {0};
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    m.msg_control = ctl.b;
    m.msg_controllen = sizeof ctl.b;
    ssize_t n = recvmsg(sv[1], &m, 0);
    dump("inq read4", &m, n);
    m.msg_controllen = sizeof ctl.b;
    m.msg_flags = 0;
    iov.iov_len = 2;
    n = recvmsg(sv[1], &m, MSG_PEEK);
    dump("inq peek2", &m, n);
    seti(sv[1], SO_PASSCRED, 1);
    send(sv[0], "ab", 2, 0);
    m.msg_controllen = sizeof ctl.b;
    m.msg_flags = 0;
    iov.iov_len = 4;
    n = recvmsg(sv[1], &m, 0);
    dump("inq+cred read4", &m, n);
    m.msg_controllen = 0;
    m.msg_control = NULL;
    m.msg_flags = 0;
    n = recvmsg(sv[1], &m, 0);
    dump("inq+cred null", &m, n);
    m.msg_control = ctl.b;
    m.msg_controllen = sizeof ctl.b;
    m.msg_flags = 0;
    n = recvmsg(sv[1], &m, MSG_DONTWAIT);
    if (n < 0) printf("inq empty: %s\n", en(errno));
    shutdown(sv[0], SHUT_WR);
    n = recvmsg(sv[1], &m, MSG_DONTWAIT);
    dump("inq eof", &m, n);
    close(sv[0]);
    close(sv[1]);

    // dgram には SO_INQ はない
    socketpair(AF_UNIX, SOCK_DGRAM, 0, sv);
    printf("inq dgram: %s\n", en(seti(sv[1], SO_INQ, 1)));
    close(sv[0]);
    close(sv[1]);

    // accept した口に写す
    int ls = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un a = {AF_UNIX};
    memcpy(a.sun_path, "\0sockcmsg-inq", 13);
    socklen_t al = offsetof(struct sockaddr_un, sun_path) + 13;
    bind(ls, (void *)&a, al);
    seti(ls, SO_INQ, 1);
    listen(ls, 1);
    int c = socket(AF_UNIX, SOCK_STREAM, 0);
    connect(c, (void *)&a, al);
    int x = accept(ls, NULL, NULL);
    send(c, "xyz", 3, 0);
    m.msg_controllen = sizeof ctl.b;
    m.msg_flags = 0;
    iov.iov_len = 1;
    n = recvmsg(x, &m, 0);
    dump("inq accepted", &m, n);
    close(x);
    close(c);
    close(ls);
}

static void peergroups(void) {
    gid_t want[64];
    int ng = getgroups(64, want);
    int sv[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    gid_t g[64];
    socklen_t l = 0;
    int r = getsockopt(sv[0], SOL_SOCKET, SO_PEERGROUPS, g, &l);
    int e = r ? errno : 0;
    if (ng > 0) printf("peergroups len0: %s need=%s\n", en(e), l == ng * sizeof(gid_t) ? "n*4" : "other");
    else printf("peergroups len0: %s need=%s\n", e == 0 ? "ERANGE" : en(e), l == 0 ? "n*4" : "other");
    l = sizeof g;
    r = getsockopt(sv[0], SOL_SOCKET, SO_PEERGROUPS, g, &l);
    int same = !r && l == ng * sizeof(gid_t);
    for (int i = 0; same && i < ng; i++) same = g[i] == want[i];
    printf("peergroups: %s same-as-getgroups=%s\n", r ? en(errno) : "ok", same ? "yes" : "no");
    close(sv[0]);
    close(sv[1]);
    int u = socket(AF_UNIX, SOCK_STREAM, 0);
    l = sizeof g;
    printf("peergroups unconnected: %s\n", getsockopt(u, SOL_SOCKET, SO_PEERGROUPS, g, &l) ? en(errno) : "ok");
    listen(u, 1);
    l = sizeof g;
    printf("peergroups listen: %s\n", getsockopt(u, SOL_SOCKET, SO_PEERGROUPS, g, &l) ? en(errno) : "ok");
    close(u);
    int t = socket(AF_INET, SOCK_STREAM, 0);
    l = sizeof g;
    printf("peergroups tcp: %s\n", getsockopt(t, SOL_SOCKET, SO_PEERGROUPS, g, &l) ? en(errno) : "ok");
    close(t);
    // root なら決めたグループで (並べなおされる)
    gid_t mine[3] = {7, 3, 5};
    if (setgroups(3, mine) == 0) {
        socketpair(AF_UNIX, SOCK_DGRAM, 0, sv);
        l = sizeof g;
        r = getsockopt(sv[1], SOL_SOCKET, SO_PEERGROUPS, g, &l);
        printf("peergroups set: %s len=%u", r ? en(errno) : "ok", l);
        for (unsigned i = 0; !r && i < l / 4; i++) printf(" %u", g[i]);
        l = 8;
        r = getsockopt(sv[1], SOL_SOCKET, SO_PEERGROUPS, g, &l);
        printf(" short=%s need=%u\n", r ? en(errno) : "ok", l);
        close(sv[0]);
        close(sv[1]);
        setgroups(ng > 0 ? ng : 0, want);
    }
}

static void peername(void) {
    unsigned char b[256];
    socklen_t l;
    int sv[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    for (int want = 1; want <= 16; want *= 2) {
        l = want;
        int r = getsockopt(sv[0], SOL_SOCKET, SO_PEERNAME, b, &l);
        printf("peername pair len=%d: %s", want, r ? en(errno) : "ok");
        if (!r) printf(" got=%u fam=%u", l, b[0] | b[1] << 8);
        printf("\n");
    }
    close(sv[0]);
    close(sv[1]);
    int ls = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un a = {AF_UNIX};
    memcpy(a.sun_path, "\0sockcmsg-pn", 12);
    socklen_t al = offsetof(struct sockaddr_un, sun_path) + 12;
    bind(ls, (void *)&a, al);
    listen(ls, 1);
    int c = socket(AF_UNIX, SOCK_STREAM, 0);
    l = 4;
    printf("peername unconnected: %s\n", getsockopt(c, SOL_SOCKET, SO_PEERNAME, b, &l) ? en(errno) : "ok");
    connect(c, (void *)&a, al);
    for (int want = 2; want <= 16; want += 7) {
        l = want;
        int r = getsockopt(c, SOL_SOCKET, SO_PEERNAME, b, &l);
        printf("peername abstract len=%d: %s", want, r ? en(errno) : "ok");
        if (!r) printf(" got=%u %s", l, l > 3 && !memcmp(b + 3, "sockcmsg-pn", l - 3 < 11 ? l - 3 : 11) ? "name" : "?");
        printf("\n");
    }
    l = sizeof b;
    printf("peername abstract big: %s\n", getsockopt(c, SOL_SOCKET, SO_PEERNAME, b, &l) ? en(errno) : "ok");
    close(c);
    close(ls);

    int r, s;
    udp_pair(AF_INET, &r, &s);
    l = 16;
    int x = getsockopt(s, SOL_SOCKET, SO_PEERNAME, b, &l);
    printf("peername udp len=16: %s", x ? en(errno) : "ok");
    if (!x) printf(" got=%u fam=%u lo=%s", l, b[0] | b[1] << 8, b[4] == 127 ? "yes" : "no");
    printf("\n");
    l = 8;
    printf("peername udp len=8: %s got=%u\n", getsockopt(s, SOL_SOCKET, SO_PEERNAME, b, &l) ? en(errno) : "ok", l);
    l = 32;
    printf("peername udp len=32: %s\n", getsockopt(s, SOL_SOCKET, SO_PEERNAME, b, &l) ? en(errno) : "ok");
    l = 16;
    printf("peername udp unconnected: %s\n", getsockopt(r, SOL_SOCKET, SO_PEERNAME, b, &l) ? en(errno) : "ok");
    close(r);
    close(s);
}

static void buflock(int fam, int typ, const char *name) {
    int fd = socket(fam, typ, 0);
    int v;
    socklen_t l = sizeof v;
    getsockopt(fd, SOL_SOCKET, SO_BUF_LOCK, &v, &l);
    printf("buflock %s: %d", name, v);
    seti(fd, SO_SNDBUF, 65536);
    l = sizeof v;
    getsockopt(fd, SOL_SOCKET, SO_BUF_LOCK, &v, &l);
    printf(" snd=%d", v);
    seti(fd, SO_RCVBUF, 65536);
    l = sizeof v;
    getsockopt(fd, SOL_SOCKET, SO_BUF_LOCK, &v, &l);
    printf(" rcv=%d", v);
    printf(" set4=%s", en(seti(fd, SO_BUF_LOCK, 4)));
    printf(" set2=%s", en(seti(fd, SO_BUF_LOCK, 2)));
    l = sizeof v;
    getsockopt(fd, SOL_SOCKET, SO_BUF_LOCK, &v, &l);
    printf(" now=%d", v);
    printf(" sndforce=%s", en(seti(fd, SO_SNDBUFFORCE, 4096)));
    l = sizeof v;
    getsockopt(fd, SOL_SOCKET, SO_BUF_LOCK, &v, &l);
    printf(" now=%d\n", v);
    close(fd);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    // ほかのソケットで時刻を入れておく (Linux は、だれかが入れていないと受けたものに時刻をつけない:
    // netstamp_needed_key)
    int keep = socket(AF_INET, SOCK_DGRAM, 0);
    seti(keep, SO_TIMESTAMP, 1);

    int one = 1, f;
    udp_case("udp none", AF_INET, 0, NULL, 0, 0, 0);
    udp_case("udp ts", AF_INET, SO_TIMESTAMP, &one, 4, 0, 0);
    udp_case("udp tsns", AF_INET, SO_TIMESTAMPNS, &one, 4, 0, 0);
    udp_case("udp ts_new", AF_INET, SO_TIMESTAMP_NEW, &one, 4, 0, 0);
    udp_case("udp tsns_new", AF_INET, SO_TIMESTAMPNS_NEW, &one, 4, 0, 0);
    f = TS_SOFTWARE | TS_RX_SOFTWARE;
    udp_case("udp tsing sw+rx", AF_INET, SO_TIMESTAMPING, &f, 4, 0, 0);
    udp_case("udp tsing_new sw+rx", AF_INET, SO_TIMESTAMPING_NEW, &f, 4, 0, 0);
    f = TS_SOFTWARE;
    udp_case("udp tsing sw", AF_INET, SO_TIMESTAMPING, &f, 4, 0, 0);
    f = TS_SOFTWARE | TS_OPT_RX_FILTER;
    udp_case("udp tsing sw+filter", AF_INET, SO_TIMESTAMPING, &f, 4, 0, 0);
    f = TS_RX_SOFTWARE;
    udp_case("udp tsing rx", AF_INET, SO_TIMESTAMPING, &f, 4, 0, 0);
    f = TS_SOFTWARE | TS_RX_SOFTWARE;
    udp_case("udp tsing+ts", AF_INET, SO_TIMESTAMPING, &f, 4, SO_TIMESTAMP, 1);
    udp_case("udp tsing+tsns", AF_INET, SO_TIMESTAMPING, &f, 4, SO_TIMESTAMPNS, 1);
    udp_case("udp rcvmark", AF_INET, SO_RCVMARK, &one, 4, 0, 0);
    udp_case("udp rcvprio", AF_INET, SO_RCVPRIORITY, &one, 4, 0, 0);
    udp_case("udp rcvmark+rcvprio+ts", AF_INET, SO_RCVMARK, &one, 4, SO_RCVPRIORITY, 1);
    udp_case("udp ts+pktinfo", AF_INET, SO_TIMESTAMP, &one, 4, -1, 0);
    udp_case("udp6 tsns+pktinfo", AF_INET6, SO_TIMESTAMPNS, &one, 4, -1, 0);
    udp_case("udp6 rcvprio", AF_INET6, SO_RCVPRIORITY, &one, 4, 0, 0);

    // 送る口の SO_PRIORITY が届く
    {
        int r, s;
        udp_pair(AF_INET, &r, &s);
        seti(r, SO_RCVPRIORITY, 1);
        seti(r, SO_RCVMARK, 1);
        seti(s, SO_PRIORITY, 5);
        printf("udp sender mark: %s\n", en(seti(s, SO_MARK, 9)));
        send(s, "p", 1, 0);
        recv_show("udp sender prio", r, 512, 0);
        recv_show("udp room=20", r, 20, 0);
        send(s, "q", 1, 0);
        recv_show("udp room=20", r, 20, 0);
        send(s, "q", 1, 0);
        recv_show("udp null", r, -1, 0);
        close(r);
        close(s);
    }

    send_cmsg("cmsg prio 3", SO_PRIORITY, CMSG_LEN(4), 3, SO_RCVPRIORITY);
    send_cmsg("cmsg prio 7", SO_PRIORITY, CMSG_LEN(4), 7, SO_RCVPRIORITY);
    send_cmsg("cmsg prio len8", SO_PRIORITY, CMSG_LEN(8), 3, 0);
    send_cmsg("cmsg mark 4", SO_MARK, CMSG_LEN(4), 4, SO_RCVMARK);
    send_cmsg("cmsg mark len2", SO_MARK, CMSG_LEN(2), 4, 0);
    send_cmsg("cmsg tsing txhw", SO_TIMESTAMPING, CMSG_LEN(4), 1, 0);
    send_cmsg("cmsg tsing rxsw", SO_TIMESTAMPING, CMSG_LEN(4), TS_RX_SOFTWARE, 0);
    send_cmsg("cmsg tsing_new txhw", SO_TIMESTAMPING_NEW, CMSG_LEN(4), 1, 0);
    send_cmsg("cmsg txtime", 61, CMSG_LEN(8), 0, 0);
    send_cmsg("cmsg ts_opt_id", 81, CMSG_LEN(4), 1, 0);
    send_cmsg("cmsg devmem", 79, CMSG_LEN(4), 1, 0);
    send_cmsg("cmsg rights", SCM_RIGHTS, CMSG_LEN(4), 0, 0);
    send_cmsg("cmsg 99", 99, CMSG_LEN(4), 0, 0);
    send_cmsg("cmsg ts", SO_TIMESTAMP, CMSG_LEN(4), 0, 0);

    unix_dgram(SOCK_DGRAM, "unix dgram");
    unix_dgram(SOCK_SEQPACKET, "unix seqpacket");
    // stream には時刻はない。EOF の資格情報は 0
    {
        int sv[2];
        socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
        seti(sv[1], SO_TIMESTAMP, 1);
        send(sv[0], "s", 1, 0);
        recv_show("unix stream ts", sv[1], 512, 0);
        seti(sv[1], SO_PASSCRED, 1);
        send(sv[0], "t", 1, 0);
        recv_show("unix stream cred", sv[1], 512, 0);
        shutdown(sv[0], SHUT_WR);
        recv_show("unix stream eof", sv[1], 512, 0);
        recv_show("unix stream eof room=20", sv[1], 20, 0);
        close(sv[0]);
        close(sv[1]);
    }
    unix_inq();
    peergroups();
    peername();
    buflock(AF_INET, SOCK_STREAM, "tcp");
    buflock(AF_INET, SOCK_DGRAM, "udp");
    buflock(AF_UNIX, SOCK_STREAM, "unix");
    close(keep);
    return 0;
}
