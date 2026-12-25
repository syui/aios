// ソケットの、カーネルが止まったりこわれたりしていたところ:
//   ping (ICMP と ICMPv6) と raw のソケットで、1 つのスレッドが recv で待つあいだに、ほかのスレッドが同じソケットを fstat、
//   poll、getsockopt して送る (答えで recv が起きる)。SO_RCVTIMEO、MSG_PEEK、IPV6_UNICAST_HOPS の 0、0.0.0.0 と :: あて
//   sendmsg のありえない大きさ (iovec のあわせて 2 GiB は EMSGSIZE、付帯データ 1 GiB は ENOBUFS)
//   AF_UNIX の口を口で送ってつないだ長い鎖 (SCM_RIGHTS) をまとめて閉じる
//   TCP の MSG_WAITALL と SO_RCVLOWAT、つながりを切ったあとの TCP_CORK ののこり
//   短い入れ物の getsockopt (IPv6)、iovec が多すぎる recvmsg、ほかの人の番地への ping と raw の bind、ふつうの人の netlink の
//   組と相手、/proc/net/unix に見えるもの (自分の NET の namespace だけ)、root が作った NET の lo を UP にするのと、道のない
//   ところからの組あてとブロードキャスト (ENETUNREACH。IP_MULTICAST_IF の口があれば送れる)
//   HOST PORT PATH をつけると、eth0 で HTTP の相手から MSG_WAITALL と SO_RCVLOWAT、近所にいない相手への UDP も
// Linux と同じ答え。失敗した数を返す。root で (ping_group_range を書いて、もとに戻す)
// gcc -O2 -static -pthread -o sockbugs test/sockbugs.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/icmp6.h>
#include <netinet/in.h>
#include <netinet/ip_icmp.h>
#include <netinet/tcp.h>
#include <linux/netlink.h>
#include <net/if.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int bad;
static void is(const char *what, long got, long want) {
    printf("%s %s: %ld%s\n", got == want ? "ok  " : "FAIL", what, got, got == want ? "" : " (wrong)");
    bad += got != want;
}
#define R(e) ({ errno = 0; long r_ = (e); r_ < 0 ? (long)-errno : r_; })

static long ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static unsigned short sum(const void *p, int n) {
    const unsigned short *w = p;
    unsigned s = 0;
    for (; n > 1; n -= 2) s += *w++;
    while (s >> 16) s = (s & 0xffff) + (s >> 16);
    return ~s;
}

// echo の要求 (16 バイト)
static void echo(unsigned char *b, int v6, int seq) {
    memset(b, 0, 16);
    b[0] = v6 ? 128 : 8;
    b[4] = 0x12;
    b[7] = seq;
    memcpy(b + 8, "sockbugs", 8);
    if (!v6) {
        unsigned short s = sum(b, 16);
        memcpy(b + 2, &s, 2);
    }
}

struct waiter {
    int fd, v6, raw;
    long got;
};
// 自分の echo の答えが来るまで読む
static void *reader(void *p) {
    struct waiter *w = p;
    unsigned char b[256];
    for (;;) {
        long n = R(recv(w->fd, b, sizeof b, 0));
        w->got = n;
        if (n < 0) return NULL;
        unsigned char *c = b;
        if (w->raw && !w->v6) c += (b[0] & 15) * 4, n -= (b[0] & 15) * 4;
        if (n == 16 && c[0] == (w->v6 ? 129 : 0) && !memcmp(c + 8, "sockbugs", 8)) {
            w->got = n;
            return NULL;
        }
    }
}

static void shared(const char *name, int v6, int raw) {
    char what[80];
    int fd = socket(v6 ? AF_INET6 : AF_INET, raw ? SOCK_RAW : SOCK_DGRAM, v6 ? IPPROTO_ICMPV6 : IPPROTO_ICMP);
    if (fd < 0 && errno == EAFNOSUPPORT) {
        printf("     %s: no IPv6 here\n", name);
        return;
    }
    if (fd < 0) {
        printf("FAIL %s: socket %d\n", name, errno);
        bad++;
        return;
    }
    struct sockaddr_in a4 = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    struct sockaddr_in6 a6 = {.sin6_family = AF_INET6, .sin6_addr = IN6ADDR_LOOPBACK_INIT};
    struct sockaddr *to = v6 ? (void *)&a6 : (void *)&a4;
    socklen_t tl = v6 ? sizeof a6 : sizeof a4;
    unsigned char b[16], r[256];

    struct waiter w = {fd, v6, raw, 0};
    pthread_t t;
    pthread_create(&t, NULL, reader, &w);
    usleep(100000);
    struct stat st;
    snprintf(what, sizeof what, "%s: fstat while another thread waits", name);
    is(what, R(fstat(fd, &st)), 0);
    struct pollfd p = {fd, POLLIN | POLLOUT, 0};
    snprintf(what, sizeof what, "%s: poll", name);
    is(what, poll(&p, 1, 0) == 1 && p.revents & POLLOUT, 1);
    int v = 0;
    socklen_t l = sizeof v;
    snprintf(what, sizeof what, "%s: getsockopt", name);
    is(what, R(getsockopt(fd, SOL_SOCKET, SO_TYPE, &v, &l)), 0);
    echo(b, v6, 1);
    snprintf(what, sizeof what, "%s: send", name);
    is(what, R(sendto(fd, b, 16, 0, to, tl)), 16);
    pthread_join(t, NULL);
    snprintf(what, sizeof what, "%s: the waiting recv", name);
    is(what, w.got, 16);

    // MSG_PEEK は残す
    if (!raw) {
        echo(b, v6, 2);
        sendto(fd, b, 16, 0, to, tl);
        snprintf(what, sizeof what, "%s: MSG_PEEK", name);
        is(what, R(recv(fd, r, sizeof r, MSG_PEEK)), 16);
        is("  then recv", R(recv(fd, r, sizeof r, MSG_DONTWAIT)), 16);
    }
    while (recv(fd, r, sizeof r, MSG_DONTWAIT) >= 0) {}

    // SO_RCVTIMEO
    struct timeval tv = {0, 200000}, g = {0};
    snprintf(what, sizeof what, "%s: SO_RCVTIMEO", name);
    is(what, R(setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv)), 0);
    l = sizeof g;
    getsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &g, &l);
    is("  getsockopt", g.tv_usec / 10000, 20);
    long t0 = ms(), n;
    do n = R(recv(fd, r, sizeof r, 0)); while (n > 0);
    is("  recv", n, -EAGAIN);
    long d = ms() - t0;
    is("  after 0.2 s", d >= 190 && d < 1500, 1);

    // 番地なしへは自分へ
    a4.sin_addr.s_addr = 0;
    a6.sin6_addr = in6addr_any;
    echo(b, v6, 3);
    snprintf(what, sizeof what, "%s: send to the unspecified address", name);
    is(what, R(sendto(fd, b, 16, 0, to, tl)), 16);
    struct waiter w2 = {fd, v6, raw, 0};
    reader(&w2);
    is("  comes back", w2.got, 16);

    // 大きすぎるもの
    char *big = mmap(NULL, 1 << 30, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    struct iovec io[2] = {{big, 1 << 30}, {big, 1 << 30}};
    struct msghdr m = {.msg_name = to, .msg_namelen = tl, .msg_iov = io, .msg_iovlen = 2};
    snprintf(what, sizeof what, "%s: sendmsg of 2 GiB", name);
    is(what, R(sendmsg(fd, &m, 0)), -EMSGSIZE);
    struct iovec one = {b, 16};
    m.msg_iov = &one;
    m.msg_iovlen = 1;
    m.msg_control = big;
    m.msg_controllen = 1 << 30;
    snprintf(what, sizeof what, "%s: 1 GiB of control data", name);
    is(what, R(syscall(SYS_sendmsg, fd, &m, 0)), -ENOBUFS); // musl の sendmsg は大きな control を自分で断る
    munmap(big, 1 << 30);

    if (v6) {
        a6.sin6_addr = in6addr_loopback;
        v = 0;
        snprintf(what, sizeof what, "%s: IPV6_UNICAST_HOPS 0", name);
        is(what, R(setsockopt(fd, IPPROTO_IPV6, IPV6_UNICAST_HOPS, &v, sizeof v)), 0);
        echo(b, v6, 4);
        is("  send", R(sendto(fd, b, 16, 0, to, tl)), 16);
        v = 9;
        l = sizeof v;
        getsockopt(fd, IPPROTO_IPV6, IPV6_UNICAST_HOPS, &v, &l);
        is("  getsockopt", v, 0);
    }
    close(fd);
}

// 前の口を次の口の行列に入れて閉じる、をくりかえす。いちばん奥はパイプの書く口: みな閉じたら読む口が EOF
static void chain(int n) {
    int p[2];
    if (pipe(p)) return;
    int held = p[1], made = 0;
    for (int i = 0; i < n; i++) {
        int sv[2];
        if (socketpair(AF_UNIX, SOCK_DGRAM, 0, sv)) break;
        char c = 'x', cb[CMSG_SPACE(sizeof(int))] = {0};
        struct iovec io = {&c, 1};
        struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = cb, .msg_controllen = sizeof cb};
        struct cmsghdr *h = CMSG_FIRSTHDR(&m);
        h->cmsg_level = SOL_SOCKET;
        h->cmsg_type = SCM_RIGHTS;
        h->cmsg_len = CMSG_LEN(sizeof(int));
        memcpy(CMSG_DATA(h), &held, sizeof held);
        long r = R(sendmsg(sv[0], &m, 0));
        close(sv[0]);
        if (r != 1) {
            printf("     sendmsg %ld at %d\n", r, i);
            close(sv[1]);
            break;
        }
        close(held);
        held = sv[1];
        made++;
    }
    is("a chain of sockets in sockets", made, n);
    close(held);
    struct pollfd q = {p[0], POLLIN, 0};
    char c;
    is("  the pipe at its end closes", poll(&q, 1, 20000) == 1 && read(p[0], &c, 1) == 0, 1);
    close(p[0]);
}

struct slow {
    int fd;
};
static void *trickle(void *p) {
    int fd = ((struct slow *)p)->fd;
    for (int i = 0; i < 4; i++) {
        usleep(50000);
        if (send(fd, "abcd", 4, 0) != 4) break;
    }
    return NULL;
}
static void tcp(void) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t l = sizeof a;
    int s = socket(AF_INET, SOCK_STREAM, 0), one = 1, zero = 0;
    bind(s, (void *)&a, sizeof a);
    listen(s, 4);
    getsockname(s, (void *)&a, &l);
    int c = socket(AF_INET, SOCK_STREAM, 0);
    connect(c, (void *)&a, sizeof a);
    int d = accept(s, NULL, NULL);
    pthread_t t;
    struct slow w = {c};
    char b[64];
    pthread_create(&t, NULL, trickle, &w);
    is("MSG_WAITALL", R(recv(d, b, 16, MSG_WAITALL)), 16);
    pthread_join(t, NULL);
    int low = 12;
    setsockopt(d, SOL_SOCKET, SO_RCVLOWAT, &low, sizeof low);
    pthread_create(&t, NULL, trickle, &w);
    long n = R(recv(d, b, 64, 0));
    is("SO_RCVLOWAT 12", n >= 12, 1);
    pthread_join(t, NULL);

    // TCP_CORK でためたまま connect(AF_UNSPEC) して、つなぎなおす: 前のものは来ない
    setsockopt(c, IPPROTO_TCP, TCP_CORK, &one, sizeof one);
    send(c, "old", 3, 0);
    struct sockaddr un = {.sa_family = AF_UNSPEC};
    is("disconnect", R(connect(c, &un, sizeof un)), 0);
    is("connect again", R(connect(c, (void *)&a, sizeof a)), 0);
    int e = accept(s, NULL, NULL);
    setsockopt(c, IPPROTO_TCP, TCP_CORK, &zero, sizeof zero);
    send(c, "new", 3, 0);
    n = R(recv(e, b, sizeof b, 0));
    is("  only the new bytes", n == 3 && !memcmp(b, "new", 3), 1);
    close(c), close(d), close(e), close(s);
}

// eth0 で (HOST PORT PATH: 64 KiB より大きいファイルのある HTTP の相手)
static void eth(const char *host, int port, const char *path) {
    static char b[60000], req[256];
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(AF_INET, host, &a.sin_addr);
    int n = snprintf(req, sizeof req, "GET %s HTTP/1.0\r\n\r\n", path);

    int s = socket(AF_INET, SOCK_STREAM, 0);
    long r = R(connect(s, (void *)&a, sizeof a));
    if (r == -ECONNREFUSED) {
        printf("     eth0: nobody serves %s:%d here\n", host, port);
        goto udp;
    }
    is("eth0: connect", r, 0);
    send(s, req, n, 0);
    is("eth0: MSG_PEEK | MSG_WAITALL", R(recv(s, b, 5000, MSG_PEEK | MSG_WAITALL)), 5000);
    is("eth0: MSG_WAITALL", R(recv(s, b, sizeof b, MSG_WAITALL)), sizeof b);
    close(s);
    s = socket(AF_INET, SOCK_STREAM, 0);
    int low = 20000;
    connect(s, (void *)&a, sizeof a);
    setsockopt(s, SOL_SOCKET, SO_RCVLOWAT, &low, sizeof low);
    send(s, req, n, 0);
    struct pollfd p = {s, POLLIN, 0};
    is("eth0: poll with SO_RCVLOWAT", poll(&p, 1, 20000), 1);
    is("eth0: recv after it", R(recv(s, b, sizeof b, MSG_DONTWAIT)) >= low, 1);
    close(s);

udp:
    // 近所にいない相手へ: 近所さがしのあいだ、とまらず、しくじらない (さがしてだめなら EHOSTUNREACH が来ることはある)
    a.sin_addr.s_addr = htonl((ntohl(a.sin_addr.s_addr) & ~0xffu) | 77);
    a.sin_port = htons(9);
    s = socket(AF_INET, SOCK_DGRAM, 0);
    long t0 = ms(), again = 0;
    for (int i = 0; i < 200; i++) again += R(sendto(s, b, 1000, i & 1 ? MSG_DONTWAIT : 0, (void *)&a, sizeof a)) == -EAGAIN;
    is("eth0: 200 datagrams to a host that is not there: EAGAIN", again, 0);
    is("  at once", ms() - t0 < 5000, 1);
    // その口で、いる相手 (と自分) にもまだ送れる
    struct sockaddr_in lo = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t l = sizeof lo;
    int d = socket(AF_INET, SOCK_DGRAM, 0);
    bind(d, (void *)&lo, sizeof lo);
    getsockname(d, (void *)&lo, &l);
    is("  the socket still sends to others", R(sendto(s, "x", 1, 0, (void *)&lo, sizeof lo)), 1);
    close(s), close(d);
}

static int in_unix(const char *name) {
    FILE *f = fopen("/proc/net/unix", "r");
    char l[512];
    int n = 0;
    while (f && fgets(l, sizeof l, f)) n += strstr(l, name) != NULL;
    if (f) fclose(f);
    return n;
}

// 引数の端と、許し
static void edges(void) {
    int s = socket(AF_INET6, SOCK_STREAM, 0);
    unsigned char b[8];
    socklen_t n = 2;
    memset(b, 0xee, sizeof b);
    if (s >= 0) {
        is("getsockopt(IPV6_UNICAST_HOPS) into 2 bytes", R(getsockopt(s, IPPROTO_IPV6, IPV6_UNICAST_HOPS, b, &n)), 0);
        is("  its length", n, 2);
        is("  and nothing after them", b[2] == 0xee && b[3] == 0xee, 1);
    }
    close(s);

    s = socket(AF_INET, SOCK_DGRAM, 0);
    static struct iovec v[1025];
    struct msghdr m = {.msg_iov = v, .msg_iovlen = 1025};
    is("recvmsg with 1025 pieces", R(recvmsg(s, &m, MSG_DONTWAIT)), -EMSGSIZE);
    is("sendmsg with 1025 pieces", R(sendmsg(s, &m, 0)), -EMSGSIZE);
    close(s);

    struct sockaddr_in a = {.sin_family = AF_INET};
    for (int raw = 0; raw < 2; raw++) {
        static const struct { const char *ip; int ping, raw; } t[] = {{"127.0.0.1", 0, 0}, {"192.0.2.1", -EADDRNOTAVAIL, -EADDRNOTAVAIL}, {"224.0.0.1", -EADDRNOTAVAIL, 0}, {"255.255.255.255", -EADDRNOTAVAIL, 0}};
        for (int i = 0; i < 4; i++) {
            char what[64];
            snprintf(what, sizeof what, "bind a %s socket to %s", raw ? "raw" : "ping", t[i].ip);
            s = socket(AF_INET, raw ? SOCK_RAW : SOCK_DGRAM, IPPROTO_ICMP);
            inet_pton(AF_INET, t[i].ip, &a.sin_addr);
            is(what, R(bind(s, (void *)&a, sizeof a)), raw ? t[i].raw : t[i].ping);
            close(s);
        }
    }

    // 自分の NET の namespace のものだけ
    struct sockaddr_un u = {.sun_family = AF_UNIX, .sun_path = "\0sockbugs-here"};
    s = socket(AF_UNIX, SOCK_STREAM, 0);
    is("bind an abstract name", R(bind(s, (void *)&u, sizeof(sa_family_t) + 14)), 0);
    is("/proc/net/unix has it", in_unix("@sockbugs-here"), 1);
    pid_t c = fork();
    if (!c) _exit(unshare(CLONE_NEWUSER | CLONE_NEWNET) ? 77 : in_unix("@sockbugs-here"));
    int st;
    waitpid(c, &st, 0);
    if (WEXITSTATUS(st) != 77) is("/proc/net/unix of another network", WEXITSTATUS(st), 0);
    close(s);

    // root が作った NET: はじめは lo も DOWN
    fflush(stdout);
    c = fork();
    if (!c) {
        bad = 0;
        if (unshare(CLONE_NEWNET)) _exit(0);
        struct ifreq q = {.ifr_name = "lo", .ifr_flags = IFF_UP};
        struct in_addr lo = {htonl(INADDR_LOOPBACK)}, none = {0};
        int one = 1, up = 0;
        s = socket(AF_INET, SOCK_DGRAM, 0);
        setsockopt(s, SOL_SOCKET, SO_BROADCAST, &one, sizeof one);
        a.sin_port = htons(9);
    again:
        printf("     a new network, lo %s\n", up ? "up" : "down");
        for (int i = 0; i < 4; i++) {
            static const char *ip[] = {"224.0.0.5", "255.255.255.255", "224.0.0.5", "255.255.255.255"};
            char what[80];
            setsockopt(s, IPPROTO_IP, IP_MULTICAST_IF, i < 2 ? &none : &lo, sizeof lo);
            inet_pton(AF_INET, ip[i], &a.sin_addr);
            snprintf(what, sizeof what, "send to %s%s", ip[i], i < 2 ? "" : " with IP_MULTICAST_IF lo");
            is(what, R(sendto(s, "x", 1, 0, (void *)&a, sizeof a)), up && i == 2 ? 1 : -ENETUNREACH);
        }
        if (!up++) {
            is("lo up", R(ioctl(s, SIOCSIFFLAGS, &q)), 0);
            goto again;
        }
        fflush(stdout);
        _exit(bad);
    }
    waitpid(c, &st, 0);
    bad += WEXITSTATUS(st);

    // ふつうの人は、netlink でほかのソケットへ送れない。nftables と conntrack の知らせも聞けない
    fflush(stdout);
    c = fork();
    if (!c) {
        bad = 0;
        if (setresgid(1234, 1234, 1234) || setresuid(1234, 1234, 1234)) _exit(1);
        struct sockaddr_nl to = {.nl_family = AF_NETLINK, .nl_pid = 1234}, group = {.nl_family = AF_NETLINK, .nl_groups = 1}, kernel = {.nl_family = AF_NETLINK};
        int g = 1;
        s = socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE);
        is("netlink: connect to a port", R(connect(s, (void *)&to, sizeof to)), -EPERM);
        is("netlink: connect to a group", R(connect(s, (void *)&group, sizeof group)), -EPERM);
        is("netlink: connect to the kernel", R(connect(s, (void *)&kernel, sizeof kernel)), 0);
        close(s);
        s = socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE);
        is("netlink: listen to NETLINK_ROUTE", R(bind(s, (void *)&group, sizeof group)), 0);
        close(s);
        s = socket(AF_NETLINK, SOCK_RAW, NETLINK_NETFILTER);
        if (s >= 0) {
            is("netlink: listen to NETLINK_NETFILTER", R(bind(s, (void *)&group, sizeof group)), -EPERM);
            is("netlink: join a group of NETLINK_NETFILTER", R(setsockopt(s, SOL_NETLINK, NETLINK_ADD_MEMBERSHIP, &g, 4)), -EPERM);
        }
        fflush(stdout);
        _exit(bad);
    }
    waitpid(c, &st, 0);
    bad += WEXITSTATUS(st);
}

int main(int argc, char **argv) {
    char old[64] = "";
    int f = open("/proc/sys/net/ipv4/ping_group_range", O_RDWR);
    if (f >= 0) {
        if (read(f, old, sizeof old - 1) < 0) old[0] = 0;
        if (pwrite(f, "0 2147483647", 12, 0) < 0) perror("ping_group_range");
    }
    struct rlimit r = {65536, 65536};
    setrlimit(RLIMIT_NOFILE, &r);
    shared("ping", 0, 0);
    shared("ping6", 1, 0);
    shared("raw ICMP", 0, 1);
    shared("raw ICMPv6", 1, 1);
    edges();
    tcp();
    chain(3000);
    if (argc == 4) eth(argv[1], atoi(argv[2]), argv[3]);
    if (f >= 0 && old[0]) {
        if (pwrite(f, old, strlen(old), 0) < 0) perror("ping_group_range");
    }
    printf("%d failed\n", bad);
    return bad != 0;
}
