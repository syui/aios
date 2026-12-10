// UDP が受ける IPv4 の ICMP のエラー (Linux の icmp_unreach → icmp_socket_deliver → __udp4_lib_err と ip_icmp_error):
// raw の ICMP のソケットから lo に流したエラー (中は自分の UDP のデータグラムの IP の頭と UDP の頭と中身):
//   - 型ごとの errno: 到達不能は icmp_err_convert (frag needed は EMSGSIZE で IP_MTU_DISCOVER が DONT なら知らせない)、
//     時間切れは EHOSTUNREACH (断片の組みたての時間切れは知らせない)、parameter problem は EPROTO (致命)、source
//     quench と redirect は知らせない。code が 15 をこえる到達不能も捨てる
//   - IP_RECVERR ならエラーの行列 (中身は UDP の頭のうしろ、名前は中のあて先、info は frag needed の MTU と
//     parameter problem の場所) と sk_err。でなければ、致命のもので connect したものだけ sk_err
//   - ソケットをさがすのは中の送り元とあて先 (connect の相手とちがうもの、bind した番地とちがうものには来ない)
// QEMU のユーザーネットワーク (slirp) は UDP の閉じたポートに port unreachable を返さないので、eth0 で受けるものは
// たしかめられない
// 出すだけのテスト: root で (test/ldiff.sh --root udperr)
//   aios の中で: sudo ./udperr      aarch64-linux-gnu-gcc -O2 -static -o udperr test/udperr.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/errqueue.h>
#include <netinet/in.h>
#include <netinet/ip_icmp.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static void hex(const unsigned char *b, size_t n) {
    for (size_t i = 0; i < n; i++)
        printf("%02x", b[i]);
}

// エラーの行列を空になるまで読む (名前、中身の頭、付帯データ)
static void errq(int fd) {
    for (;;) {
        unsigned char buf[256], cb[512];
        struct sockaddr_in name;
        memset(&name, 0, sizeof name);
        struct iovec iov = {buf, sizeof buf};
        struct msghdr m = {0};
        m.msg_name = &name;
        m.msg_namelen = sizeof name;
        m.msg_iov = &iov;
        m.msg_iovlen = 1;
        m.msg_control = cb;
        m.msg_controllen = sizeof cb;
        ssize_t n = recvmsg(fd, &m, MSG_ERRQUEUE | MSG_DONTWAIT);
        if (n < 0) {
            printf("  errq: errno %d\n", errno);
            return;
        }
        char s[32] = "-";
        if (m.msg_namelen >= sizeof name && name.sin_family == AF_INET)
            inet_ntop(AF_INET, &name.sin_addr, s, sizeof s);
        printf("  errq %zd flags %#x name %s:%u head ", n, m.msg_flags, s, ntohs(name.sin_port));
        hex(buf, n < 8 ? (size_t)n : 8);
        printf("\n");
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
            printf("    cmsg %d/%d len %zu", c->cmsg_level, c->cmsg_type, (size_t)(c->cmsg_len - CMSG_LEN(0)));
            if (c->cmsg_level == SOL_IP && c->cmsg_type == IP_RECVERR) {
                struct sock_extended_err e;
                memcpy(&e, CMSG_DATA(c), sizeof e);
                struct sockaddr_in off;
                memcpy(&off, CMSG_DATA(c) + sizeof e, sizeof off);
                char o[32] = "-";
                if (off.sin_family == AF_INET)
                    inet_ntop(AF_INET, &off.sin_addr, o, sizeof o);
                printf(" errno %u origin %u type %u code %u info %u data %u offender %s", e.ee_errno, e.ee_origin,
                       e.ee_type, e.ee_code, e.ee_info, e.ee_data, o);
            } else if (c->cmsg_level == SOL_IP && c->cmsg_type == IP_PKTINFO) {
                struct in_pktinfo p;
                memcpy(&p, CMSG_DATA(c), sizeof p);
                char a[32], d[32];
                inet_ntop(AF_INET, &p.ipi_spec_dst, a, sizeof a);
                inet_ntop(AF_INET, &p.ipi_addr, d, sizeof d);
                printf(" if %d spec_dst %s addr %s", p.ipi_ifindex, a, d);
            }
            printf("\n");
        }
    }
}

// poll の events と SO_ERROR (読むと 0 に)
static void state(int fd) {
    struct pollfd p = {fd, POLLIN | POLLOUT, 0};
    poll(&p, 1, 0);
    int e = 0;
    socklen_t l = sizeof e;
    getsockopt(fd, SOL_SOCKET, SO_ERROR, &e, &l);
    printf("  poll %#x so_error %d\n", p.revents, e);
}

static unsigned short csum(const void *p, size_t n) {
    const unsigned char *b = p;
    uint32_t s = 0;
    for (size_t i = 0; i + 1 < n; i += 2)
        s += (b[i] << 8) | b[i + 1];
    if (n & 1)
        s += b[n - 1] << 8;
    while (s >> 16)
        s = (s & 0xffff) + (s >> 16);
    return htons(~s);
}

static void setint(int s, int lvl, int opt, int v, const char *what) {
    if (setsockopt(s, lvl, opt, &v, sizeof v) < 0)
        printf("  %s: errno %d\n", what, errno);
}

static int udp(const char *addr, int recverr) {
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET};
    inet_pton(AF_INET, addr, &a.sin_addr);
    if (bind(s, (struct sockaddr *)&a, sizeof a) < 0)
        printf("bind %s: errno %d\n", addr, errno);
    if (recverr)
        setint(s, SOL_IP, IP_RECVERR, 1, "IP_RECVERR");
    return s;
}

static void conn(int s, const char *addr, int port) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(AF_INET, addr, &a.sin_addr);
    if (connect(s, (struct sockaddr *)&a, sizeof a) < 0)
        printf("connect %s:%d: errno %d\n", addr, port, errno);
}

static int port_of(int s) {
    struct sockaddr_in a;
    socklen_t l = sizeof a;
    getsockname(s, (struct sockaddr *)&a, &l);
    return ntohs(a.sin_port);
}

// raw の ICMP で 127.0.0.1 へエラー (type code、頭の 4 バイト rest) を: 中は src:sport から dst:dport への UDP の
// データグラムの IP の頭と UDP の頭と中身 ("hello" の頭から plen バイト)
static void icmp4(int r, int type, int code, uint32_t rest, const char *src, int sport, const char *dst, int dport, int plen) {
    unsigned char b[8 + 20 + 8 + 16];
    memset(b, 0, sizeof b);
    b[0] = type;
    b[1] = code;
    rest = htonl(rest);
    memcpy(b + 4, &rest, 4);
    unsigned char *ip = b + 8;
    ip[0] = 0x45;
    ip[3] = 28 + 5;
    ip[8] = 64;
    ip[9] = IPPROTO_UDP;
    inet_pton(AF_INET, src, ip + 12);
    inet_pton(AF_INET, dst, ip + 16);
    unsigned short ic = csum(ip, 20);
    memcpy(ip + 10, &ic, 2);
    unsigned char *u = ip + 20;
    u[0] = sport >> 8;
    u[1] = sport;
    u[2] = dport >> 8;
    u[3] = dport;
    u[5] = 8 + 5;
    memcpy(u + 8, "hello", 5);
    size_t len = 8 + 20 + 8 + plen;
    unsigned short c = csum(b, len);
    memcpy(b + 2, &c, 2);
    struct sockaddr_in d = {.sin_family = AF_INET};
    inet_pton(AF_INET, "127.0.0.1", &d.sin_addr);
    if (sendto(r, b, len, 0, (struct sockaddr *)&d, sizeof d) < 0)
        printf("  icmp send: errno %d\n", errno);
    usleep(30000);
}

// 1 つのエラーを流して、エラーの行列と SO_ERROR を見る
static void one(int r, int s, const char *what, int type, int code, uint32_t rest, const char *dst, int dport) {
    printf("%s (type %d code %d)\n", what, type, code);
    icmp4(r, type, code, rest, "127.0.0.1", port_of(s), dst, dport, 5);
    errq(s);
    state(s);
}

static void lo_part(void) {
    int r = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
    if (r < 0) {
        printf("raw: errno %d\n", errno);
        return;
    }
    printf("== lo, IP_RECVERR, not connected\n");
    int s = udp("127.0.0.1", 1);
    one(r, s, "net unreach", 3, 0, 0, "127.0.0.9", 7777);
    one(r, s, "host unreach", 3, 1, 0, "127.0.0.9", 7777);
    one(r, s, "prot unreach", 3, 2, 0, "127.0.0.9", 7777);
    one(r, s, "port unreach", 3, 3, 0, "127.0.0.9", 7777);
    one(r, s, "frag needed mtu 1000", 3, 4, 1000, "127.0.0.9", 7777);
    one(r, s, "source route failed", 3, 5, 0, "127.0.0.9", 7777);
    one(r, s, "host unknown", 3, 7, 0, "127.0.0.9", 7777);
    one(r, s, "pkt filtered", 3, 13, 0, "127.0.0.9", 7777);
    one(r, s, "prec cutoff", 3, 15, 0, "127.0.0.9", 7777);
    one(r, s, "unreach code 16", 3, 16, 0, "127.0.0.9", 7777);
    one(r, s, "source quench", 4, 0, 0, "127.0.0.9", 7777);
    one(r, s, "redirect", 5, 1, 0x7f000005, "127.0.0.9", 7777);
    one(r, s, "ttl exceeded", 11, 0, 0, "127.0.0.9", 7777);
    one(r, s, "frag reassembly exceeded", 11, 1, 0, "127.0.0.9", 7777);
    one(r, s, "parameter problem ptr 5", 12, 0, 5u << 24, "127.0.0.9", 7777);
    one(r, s, "parameter problem code 1", 12, 1, 0, "127.0.0.9", 7777);
    printf("two errors, then read\n");
    icmp4(r, 3, 1, 0, "127.0.0.1", port_of(s), "127.0.0.9", 7777, 5);
    icmp4(r, 3, 3, 0, "127.0.0.1", port_of(s), "127.0.0.9", 7777, 0);
    state(s);
    errq(s);
    state(s);
    printf("frag needed with IP_PMTUDISC_DONT\n");
    setint(s, SOL_IP, IP_MTU_DISCOVER, IP_PMTUDISC_DONT, "IP_MTU_DISCOVER");
    icmp4(r, 3, 4, 1000, "127.0.0.1", port_of(s), "127.0.0.9", 7777, 5);
    errq(s);
    state(s);
    printf("frag needed with IP_PMTUDISC_DO\n");
    setint(s, SOL_IP, IP_MTU_DISCOVER, IP_PMTUDISC_DO, "IP_MTU_DISCOVER");
    icmp4(r, 3, 4, 1000, "127.0.0.1", port_of(s), "127.0.0.9", 7777, 5);
    errq(s);
    state(s);
    printf("IP_PKTINFO too\n");
    setint(s, SOL_IP, IP_PKTINFO, 1, "IP_PKTINFO");
    icmp4(r, 3, 3, 0, "127.0.0.1", port_of(s), "127.0.0.9", 7777, 5);
    errq(s);
    state(s);
    printf("other source address (bound to 127.0.0.1)\n");
    icmp4(r, 3, 3, 0, "127.0.0.2", port_of(s), "127.0.0.9", 7777, 5);
    errq(s);
    state(s);
    printf("other port\n");
    icmp4(r, 3, 3, 0, "127.0.0.1", port_of(s) + 1, "127.0.0.9", 7777, 5);
    errq(s);
    state(s);
    close(s);

    printf("== lo, IP_RECVERR, bound to 0.0.0.0\n");
    s = udp("0.0.0.0", 1);
    icmp4(r, 3, 3, 0, "127.0.0.2", port_of(s), "127.0.0.9", 7777, 5);
    errq(s);
    state(s);
    close(s);

    printf("== lo, IP_RECVERR, connected to 127.0.0.9:7777\n");
    s = udp("127.0.0.1", 1);
    conn(s, "127.0.0.9", 7777);
    one(r, s, "host unreach", 3, 1, 0, "127.0.0.9", 7777);
    one(r, s, "other peer port", 3, 3, 0, "127.0.0.9", 7778);
    one(r, s, "other peer address", 3, 3, 0, "127.0.0.8", 7777);
    close(s);

    printf("== lo, no IP_RECVERR, connected to 127.0.0.9:7777\n");
    s = udp("127.0.0.1", 0);
    conn(s, "127.0.0.9", 7777);
    one(r, s, "net unreach", 3, 0, 0, "127.0.0.9", 7777);
    one(r, s, "prot unreach", 3, 2, 0, "127.0.0.9", 7777);
    one(r, s, "frag needed mtu 1000", 3, 4, 1000, "127.0.0.9", 7777);
    one(r, s, "pkt filtered", 3, 13, 0, "127.0.0.9", 7777);
    one(r, s, "ttl exceeded", 11, 0, 0, "127.0.0.9", 7777);
    one(r, s, "parameter problem", 12, 0, 0, "127.0.0.9", 7777);
    printf("port unreach, then send and recv\n");
    icmp4(r, 3, 3, 0, "127.0.0.1", port_of(s), "127.0.0.9", 7777, 5);
    ssize_t n = send(s, "x", 1, 0);
    printf("  send: %zd errno %d\n", n, n < 0 ? errno : 0);
    icmp4(r, 3, 3, 0, "127.0.0.1", port_of(s), "127.0.0.9", 7777, 5);
    char b[16];
    n = recv(s, b, sizeof b, MSG_DONTWAIT);
    printf("  recv: %zd errno %d\n", n, n < 0 ? errno : 0);
    state(s);
    close(s);

    printf("== lo, no IP_RECVERR, not connected\n");
    s = udp("127.0.0.1", 0);
    one(r, s, "port unreach", 3, 3, 0, "127.0.0.9", 7777);
    one(r, s, "parameter problem", 12, 0, 0, "127.0.0.9", 7777);
    close(s);
    close(r);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    lo_part();
    return 0;
}
