// TCP の受けるときの時刻 (Linux の tcp_recvmsg の tcp_update_recv_tstamps と tcp_recv_timestamp): lo の TCP と TCP6 で
// 受けたものにつく SO_TIMESTAMP、SO_TIMESTAMPNS (_NEW も)、SCM_TIMESTAMPING (_NEW も、RX_SOFTWARE、OPT_RX_FILTER)、
// listen したソケットからうけつぐもの、MSG_PEEK、2 つを 1 度に読む、読む前に止めたとき、EOF、入れ物がないときの
// MSG_CTRUNC。時刻は 0 かどうかと、送る前から読んだあとのあいだか。Linux はどれかのソケットが時刻をたのむと受けた
// ものみなに印をつける (netstamp_needed_key) ので、たのまないソケットのものをはじめに見て、そのあとは時刻をたのんだ
// UDP のソケットをひとつ開いたままにする
// 出すだけのテスト (test/ldiff.sh tcptstamp)
//   aios の中で: ./tcptstamp      aarch64-linux-gnu-gcc -O2 -static -o tcptstamp test/tcptstamp.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#ifndef SO_TIMESTAMP_NEW
#define SO_TIMESTAMP_NEW 63
#endif
#ifndef SO_TIMESTAMPNS_NEW
#define SO_TIMESTAMPNS_NEW 64
#endif
#ifndef SO_TIMESTAMPING_NEW
#define SO_TIMESTAMPING_NEW 65
#endif
#define RX_SW (1 << 3)
#define SW (1 << 4)
#define RX_FILTER (1 << 17)

static int port = 7500;

static uint64_t now(void) {
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    return (uint64_t)t.tv_sec * 1000000000ull + t.tv_nsec;
}

static int so(int fd, int opt, int v) {
    return setsockopt(fd, SOL_SOCKET, opt, &v, sizeof v) < 0 ? errno : 0;
}

// lo の TCP: 待つもの (l、lopt があれば listen の前に) に c がつながり、受けたものが a
static void tpair(int v6, int lopt, int lval, int *c, int *a) {
    int f = v6 ? AF_INET6 : AF_INET;
    struct sockaddr_storage ss;
    socklen_t sl;
    memset(&ss, 0, sizeof ss);
    if (v6) {
        struct sockaddr_in6 *x = (struct sockaddr_in6 *)&ss;
        x->sin6_family = AF_INET6;
        x->sin6_addr = in6addr_loopback;
        x->sin6_port = htons(port);
        sl = sizeof *x;
    } else {
        struct sockaddr_in *x = (struct sockaddr_in *)&ss;
        x->sin_family = AF_INET;
        x->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        x->sin_port = htons(port);
        sl = sizeof *x;
    }
    port++;
    int l = socket(f, SOCK_STREAM, 0);
    int one = 1;
    setsockopt(l, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    if (lopt)
        so(l, lopt, lval);
    *c = socket(f, SOCK_STREAM, 0);
    if (bind(l, (struct sockaddr *)&ss, sl) < 0 || listen(l, 4) < 0 || connect(*c, (struct sockaddr *)&ss, sl) < 0)
        printf("  pair: errno %d\n", errno);
    *a = accept(l, NULL, NULL);
    close(l);
}

// 時刻がいま (送る前の t0 から読んだあとまで) か。g は時刻の細かさ (ns)
static const char *when(uint64_t ns, uint64_t g, uint64_t t0) {
    if (ns == 0)
        return "0";
    return ns + g > t0 && ns <= now() ? "now" : "off";
}

static void show(struct msghdr *m, uint64_t t0) {
    for (struct cmsghdr *c = CMSG_FIRSTHDR(m); c; c = CMSG_NXTHDR(m, c)) {
        unsigned char *d = CMSG_DATA(c);
        size_t n = c->cmsg_len - CMSG_LEN(0);
        printf("  cmsg %d/%d len %zu", c->cmsg_level, c->cmsg_type, n);
        if (c->cmsg_level == SOL_SOCKET && n == 16) {
            int64_t a, b;
            memcpy(&a, d, 8);
            memcpy(&b, d + 8, 8);
            int us = c->cmsg_type == SO_TIMESTAMP || c->cmsg_type == SO_TIMESTAMP_NEW;
            printf(" %s", when(a * 1000000000ull + b * (us ? 1000 : 1), us ? 1000 : 1, t0));
        } else if (c->cmsg_level == SOL_SOCKET && n == 48) {
            for (int i = 0; i < 3; i++) {
                int64_t a, b;
                memcpy(&a, d + 16 * i, 8);
                memcpy(&b, d + 16 * i + 8, 8);
                printf(" [%d] %s", i, when(a * 1000000000ull + b, 1, t0));
            }
        }
        printf("\n");
    }
}

// recvmsg して、返した数、中身、msg_flags、付帯データ
static void rd(int fd, int flags, size_t clen, uint64_t t0) {
    char buf[64];
    union {
        char b[256];
        struct cmsghdr h;
    } cb;
    struct iovec iov = {buf, sizeof buf - 1};
    struct msghdr m = {0};
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    m.msg_control = clen ? cb.b : NULL;
    m.msg_controllen = clen;
    ssize_t n = recvmsg(fd, &m, flags | MSG_DONTWAIT);
    if (n < 0) {
        printf("  recv: errno %d\n", errno);
        return;
    }
    buf[n] = 0;
    printf("  recv %zd \"%s\" flags 0x%x controllen %zu\n", n, buf, m.msg_flags, (size_t)m.msg_controllen);
    show(&m, t0);
}

// a に opt (2 つまで) をつけて、c から送り、a で読む
static void one(int v6, const char *name, int o1, int v1, int o2, int v2) {
    int c, a;
    printf("%s %s\n", v6 ? "v6" : "v4", name);
    tpair(v6, 0, 0, &c, &a);
    int e = o1 ? so(a, o1, v1) : 0;
    int e2 = o2 ? so(a, o2, v2) : 0;
    if (e || e2)
        printf("  setsockopt: %d %d\n", e, e2);
    uint64_t t0 = now();
    send(c, "hello", 5, 0);
    usleep(20000);
    rd(a, 0, 256, t0);
    close(c);
    close(a);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    // まだどのソケットも時刻をたのんでいない: 印はつかない
    one(0, "none", 0, 0, 0, 0);
    one(0, "timestamping software", SO_TIMESTAMPING, SW, 0, 0);
    one(0, "timestamping rx_software", SO_TIMESTAMPING, RX_SW, 0, 0);

    // ここから時刻をたのんだソケットをひとつ開いたまま
    int keep = socket(AF_INET, SOCK_DGRAM, 0);
    so(keep, SO_TIMESTAMP, 1);
    usleep(100000);

    for (int v6 = 0; v6 < 2; v6++) {
        one(v6, "so_timestamp", SO_TIMESTAMP, 1, 0, 0);
        one(v6, "so_timestampns", SO_TIMESTAMPNS, 1, 0, 0);
        one(v6, "timestamping sw rx_sw", SO_TIMESTAMPING, SW | RX_SW, 0, 0);
    }
    one(0, "so_timestamp_new", SO_TIMESTAMP_NEW, 1, 0, 0);
    one(0, "so_timestampns_new", SO_TIMESTAMPNS_NEW, 1, 0, 0);
    one(0, "timestamping_new sw rx_sw", SO_TIMESTAMPING_NEW, SW | RX_SW, 0, 0);
    one(0, "so_timestamp + timestamping sw rx_sw", SO_TIMESTAMP, 1, SO_TIMESTAMPING, SW | RX_SW);
    one(0, "so_timestamp + timestamping sw rx_filter", SO_TIMESTAMP, 1, SO_TIMESTAMPING, SW | RX_FILTER);
    one(0, "so_timestamp + timestamping sw", SO_TIMESTAMP, 1, SO_TIMESTAMPING, SW);
    one(0, "so_timestampns + so_timestamp_new", SO_TIMESTAMPNS, 1, SO_TIMESTAMP_NEW, 1);
    one(0, "timestamping rx_sw (no report)", SO_TIMESTAMPING, RX_SW, 0, 0);

    int c, a, v;
    socklen_t vl = sizeof v;
    uint64_t t0;
    for (int v6 = 0; v6 < 2; v6++) {
        printf("%s inherit from listener\n", v6 ? "v6" : "v4");
        tpair(v6, SO_TIMESTAMP, 1, &c, &a);
        v = -1;
        getsockopt(a, SOL_SOCKET, SO_TIMESTAMP, &v, &vl);
        printf("  accepted SO_TIMESTAMP %d\n", v);
        t0 = now();
        send(c, "hello", 5, 0);
        usleep(20000);
        rd(a, 0, 256, t0);
        close(c);
        close(a);
    }

    printf("v4 client side\n");
    tpair(0, 0, 0, &c, &a);
    so(c, SO_TIMESTAMPNS, 1);
    t0 = now();
    send(a, "back", 4, 0);
    usleep(20000);
    rd(c, 0, 256, t0);
    close(c);
    close(a);

    printf("v4 peek then read\n");
    tpair(0, 0, 0, &c, &a);
    so(a, SO_TIMESTAMP, 1);
    t0 = now();
    send(c, "hello", 5, 0);
    usleep(20000);
    rd(a, MSG_PEEK, 256, t0);
    rd(a, 0, 256, t0);
    rd(a, 0, 256, t0);
    close(c);
    close(a);

    printf("v4 two sends, one read\n");
    tpair(0, 0, 0, &c, &a);
    so(a, SO_TIMESTAMP, 1);
    t0 = now();
    send(c, "ab", 2, 0);
    usleep(20000);
    send(c, "cd", 2, 0);
    usleep(20000);
    rd(a, 0, 256, t0);
    close(c);
    close(a);

    printf("v4 off before read\n");
    tpair(0, 0, 0, &c, &a);
    so(a, SO_TIMESTAMP, 1);
    t0 = now();
    send(c, "hello", 5, 0);
    usleep(20000);
    so(a, SO_TIMESTAMP, 0);
    rd(a, 0, 256, t0);
    close(c);
    close(a);

    printf("v4 data then eof\n");
    tpair(0, 0, 0, &c, &a);
    so(a, SO_TIMESTAMP, 1);
    t0 = now();
    send(c, "bye", 3, 0);
    close(c);
    usleep(20000);
    rd(a, 0, 256, t0);
    rd(a, 0, 256, t0);
    close(a);

    printf("v4 no control buffer\n");
    tpair(0, 0, 0, &c, &a);
    so(a, SO_TIMESTAMP, 1);
    t0 = now();
    send(c, "hello", 5, 0);
    usleep(20000);
    rd(a, 0, 0, t0);
    close(c);
    close(a);

    printf("v4 short control buffer\n");
    tpair(0, 0, 0, &c, &a);
    so(a, SO_TIMESTAMP, 1);
    t0 = now();
    send(c, "hello", 5, 0);
    usleep(20000);
    rd(a, 0, CMSG_LEN(8), t0);
    close(c);
    close(a);

    close(keep);
    return 0;
}
