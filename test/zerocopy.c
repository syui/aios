// MSG_ZEROCOPY の知らせ (Linux の msg_zerocopy_realloc と skb_zerocopy_notify_extend と __msg_zerocopy_callback): lo の
// UDP、UDP6、TCP、TCP6 で SO_ZEROCOPY をつけて MSG_ZEROCOPY で送ると、エラーの行列 (MSG_ERRQUEUE) に来るもの
// (sock_extended_err の ee_errno、origin 5、ee_code の COPIED、ee_info から ee_data までの番号、続いた番号はひとつに
// まとまる)、SO_ZEROCOPY がないとき、長さ 0、送れなかったとき、poll の POLLERR、ふつうの recv、accept したものへの
// うけつぎ、送った時刻の知らせとまざったとき、sendmmsg、TCP の大きなもの
// 出すだけのテスト (test/ldiff.sh zerocopy)
//   aios の中で: ./zerocopy      aarch64-linux-gnu-gcc -O2 -static -o zerocopy test/zerocopy.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/errqueue.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#ifndef SO_ZEROCOPY
#define SO_ZEROCOPY 60
#endif
#ifndef MSG_ZEROCOPY
#define MSG_ZEROCOPY 0x4000000
#endif
#ifndef SO_EE_ORIGIN_ZEROCOPY
#define SO_EE_ORIGIN_ZEROCOPY 5
#endif

static int port = 7600;

static void addr(int v6, struct sockaddr_storage *ss, socklen_t *sl) {
    memset(ss, 0, sizeof *ss);
    if (v6) {
        struct sockaddr_in6 *a = (struct sockaddr_in6 *)ss;
        a->sin6_family = AF_INET6;
        a->sin6_addr = in6addr_loopback;
        a->sin6_port = htons(port);
        *sl = sizeof *a;
    } else {
        struct sockaddr_in *a = (struct sockaddr_in *)ss;
        a->sin_family = AF_INET;
        a->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        a->sin_port = htons(port);
        *sl = sizeof *a;
    }
    port++;
}

// 送り手 s と受け手 r (TCP なら accept したもの)。zc なら s に SO_ZEROCOPY を (connect の前に)
static void pair(int tcp, int v6, int zc, int *s, int *r) {
    struct sockaddr_storage ss;
    socklen_t sl;
    int f = v6 ? AF_INET6 : AF_INET, one = 1;
    addr(v6, &ss, &sl);
    *s = socket(f, tcp ? SOCK_STREAM : SOCK_DGRAM, 0);
    if (zc && setsockopt(*s, SOL_SOCKET, SO_ZEROCOPY, &one, sizeof one) < 0)
        printf("  SO_ZEROCOPY: errno %d\n", errno);
    if (tcp) {
        int l = socket(f, SOCK_STREAM, 0);
        setsockopt(l, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
        if (bind(l, (struct sockaddr *)&ss, sl) < 0 || listen(l, 4) < 0 || connect(*s, (struct sockaddr *)&ss, sl) < 0)
            printf("  pair: errno %d\n", errno);
        *r = accept(l, NULL, NULL);
        close(l);
    } else {
        *r = socket(f, SOCK_DGRAM, 0);
        if (bind(*r, (struct sockaddr *)&ss, sl) < 0 || connect(*s, (struct sockaddr *)&ss, sl) < 0)
            printf("  pair: errno %d\n", errno);
    }
}

static void pollerr(int fd, int ms) {
    struct pollfd p = {fd, POLLIN | POLLOUT | POLLPRI, 0};
    int n = poll(&p, 1, ms);
    printf("  poll %d revents 0x%x\n", n, p.revents);
}

// エラーの行列を空になるまで読む
static void errq(int fd) {
    for (;;) {
        char buf[64], cb[256];
        struct sockaddr_storage ss;
        struct iovec iov = {buf, sizeof buf};
        struct msghdr m = {0};
        memset(&ss, 0xee, sizeof ss);
        m.msg_name = &ss;
        m.msg_namelen = sizeof ss;
        m.msg_iov = &iov;
        m.msg_iovlen = 1;
        m.msg_control = cb;
        m.msg_controllen = sizeof cb;
        ssize_t n = recvmsg(fd, &m, MSG_ERRQUEUE | MSG_DONTWAIT);
        if (n < 0) {
            printf("  errq: errno %d\n", errno);
            return;
        }
        printf("  errq %zd namelen %u flags 0x%x\n", n, m.msg_namelen, m.msg_flags);
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
            printf("    cmsg %d/%d len %zu", c->cmsg_level, c->cmsg_type, (size_t)(c->cmsg_len - CMSG_LEN(0)));
            if ((c->cmsg_level == SOL_IP && c->cmsg_type == IP_RECVERR) ||
                (c->cmsg_level == SOL_IPV6 && c->cmsg_type == IPV6_RECVERR)) {
                struct sock_extended_err e;
                memcpy(&e, CMSG_DATA(c), sizeof e);
                printf(" errno %u origin %u type %u code %u info %u data %u", e.ee_errno, e.ee_origin, e.ee_type,
                       e.ee_code, e.ee_info, e.ee_data);
                unsigned char *off = CMSG_DATA(c) + sizeof e;
                size_t rest = c->cmsg_len - CMSG_LEN(sizeof e);
                int nz = 0;
                for (size_t i = 0; i < rest; i++)
                    nz |= off[i];
                printf(" offender %s", rest ? (nz ? "set" : "zero") : "none");
            }
            printf("\n");
        }
    }
}

static void tx(int s, const char *msg, int flags) {
    ssize_t n = send(s, msg, strlen(msg), flags);
    if (n < 0)
        printf("  send \"%s\": errno %d\n", msg, errno);
    else
        printf("  send \"%s\": %zd\n", msg, n);
}

static void drain(int r) {
    char b[256];
    ssize_t n;
    int tot = 0;
    while ((n = recv(r, b, sizeof b, MSG_DONTWAIT)) > 0)
        tot += n;
    printf("  receiver got %d\n", tot);
}

static void run(int tcp, int v6) {
    const char *nm = tcp ? (v6 ? "tcp6" : "tcp") : (v6 ? "udp6" : "udp");
    int s, r;

    printf("%s: no SO_ZEROCOPY\n", nm);
    pair(tcp, v6, 0, &s, &r);
    tx(s, "a", MSG_ZEROCOPY);
    usleep(50000);
    pollerr(s, 0);
    errq(s);
    drain(r);
    close(s);
    close(r);

    printf("%s: one\n", nm);
    pair(tcp, v6, 1, &s, &r);
    tx(s, "one", MSG_ZEROCOPY);
    pollerr(s, 1000);
    errq(s);
    pollerr(s, 0);
    char b[16];
    printf("  plain recv %zd errno %d\n", recv(s, b, sizeof b, MSG_DONTWAIT), errno);
    drain(r);
    close(s);
    close(r);

    printf("%s: three apart, then read\n", nm);
    pair(tcp, v6, 1, &s, &r);
    for (int i = 0; i < 3; i++) {
        tx(s, "x", MSG_ZEROCOPY);
        usleep(50000);
        if (tcp)
            drain(r);
    }
    errq(s);
    drain(r);
    close(s);
    close(r);

    printf("%s: read between\n", nm);
    pair(tcp, v6, 1, &s, &r);
    tx(s, "p", MSG_ZEROCOPY);
    usleep(50000);
    errq(s);
    tx(s, "q", MSG_ZEROCOPY);
    usleep(50000);
    errq(s);
    drain(r);
    close(s);
    close(r);

    printf("%s: plain send between\n", nm);
    pair(tcp, v6, 1, &s, &r);
    tx(s, "z1", MSG_ZEROCOPY);
    usleep(50000);
    tx(s, "plain", 0);
    usleep(50000);
    tx(s, "z2", MSG_ZEROCOPY);
    usleep(50000);
    errq(s);
    drain(r);
    close(s);
    close(r);

    printf("%s: zero length\n", nm);
    pair(tcp, v6, 1, &s, &r);
    tx(s, "", MSG_ZEROCOPY);
    usleep(50000);
    tx(s, "after", MSG_ZEROCOPY);
    usleep(50000);
    errq(s);
    drain(r);
    close(s);
    close(r);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    for (int tcp = 0; tcp < 2; tcp++)
        for (int v6 = 0; v6 < 2; v6++)
            run(tcp, v6);

    // UDP: 送れなかったもの (大きすぎる) は番号をつかわない
    int s, r, one = 1;
    printf("udp: too big\n");
    pair(0, 0, 1, &s, &r);
    static char big[70000];
    memset(big, 'b', sizeof big);
    printf("  send big %zd errno %d\n", send(s, big, sizeof big, MSG_ZEROCOPY), errno);
    tx(s, "ok", MSG_ZEROCOPY);
    usleep(50000);
    errq(s);
    close(s);
    close(r);

    // listen したものの SO_ZEROCOPY は accept したものにうつる (番号は 0 から)
    printf("tcp: accepted inherits\n");
    {
        struct sockaddr_storage ss;
        socklen_t sl;
        addr(0, &ss, &sl);
        int l = socket(AF_INET, SOCK_STREAM, 0), v = -1;
        socklen_t vl = sizeof v;
        setsockopt(l, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
        setsockopt(l, SOL_SOCKET, SO_ZEROCOPY, &one, sizeof one);
        bind(l, (struct sockaddr *)&ss, sl);
        listen(l, 4);
        int c = socket(AF_INET, SOCK_STREAM, 0);
        connect(c, (struct sockaddr *)&ss, sl);
        int a = accept(l, NULL, NULL);
        getsockopt(a, SOL_SOCKET, SO_ZEROCOPY, &v, &vl);
        printf("  accepted SO_ZEROCOPY %d\n", v);
        tx(a, "from-accepted", MSG_ZEROCOPY);
        usleep(50000);
        errq(a);
        drain(c);
        close(a);
        close(c);
        close(l);
    }

    // 送った時刻の知らせがあいだにあると、まとまらない
    printf("udp: with tx timestamps\n");
    pair(0, 0, 1, &s, &r);
    int tsf = (1 << 1) | (1 << 4);
    setsockopt(s, SOL_SOCKET, SO_TIMESTAMPING, &tsf, sizeof tsf);
    tx(s, "t1", MSG_ZEROCOPY);
    usleep(50000);
    tx(s, "t2", MSG_ZEROCOPY);
    usleep(50000);
    errq(s);
    close(s);
    close(r);

    // sendmmsg: ひとつずつ番号をとる
    printf("udp: sendmmsg\n");
    pair(0, 0, 1, &s, &r);
    {
        struct mmsghdr mm[3];
        struct iovec iv[3];
        memset(mm, 0, sizeof mm);
        for (int i = 0; i < 3; i++) {
            iv[i].iov_base = "m";
            iv[i].iov_len = 1;
            mm[i].msg_hdr.msg_iov = &iv[i];
            mm[i].msg_hdr.msg_iovlen = 1;
        }
        printf("  sendmmsg %d\n", sendmmsg(s, mm, 3, MSG_ZEROCOPY));
    }
    usleep(50000);
    errq(s);
    close(s);
    close(r);

    // TCP の大きなもの: sendmsg ひとつに番号ひとつ
    printf("tcp: big\n");
    pair(1, 0, 1, &s, &r);
    {
        static char b2[100000];
        memset(b2, 'z', sizeof b2);
        printf("  send big %zd\n", send(s, b2, sizeof b2, MSG_ZEROCOPY));
        usleep(100000);
        drain(r);
        usleep(50000);
        errq(s);
    }
    close(s);
    close(r);

    // AF_UNIX は SO_ZEROCOPY をうけつけない
    int u = socket(AF_UNIX, SOCK_DGRAM, 0);
    printf("unix SO_ZEROCOPY %d errno %d\n", setsockopt(u, SOL_SOCKET, SO_ZEROCOPY, &one, sizeof one), errno);
    close(u);
    return 0;
}
