// ことわられた TCP の connect のあとの名前 (getsockname の番地とポート) と IP_MTU: RST、2 度めの connect (sock_error
// で tcp_disconnect)、待つ connect、AF_UNSPEC で切ったもの、そのあとの listen (Linux 7.4 の unhashed_state で EINVAL。
// listen の前にポートを持っていなければ、とったポートを返して名前のポートは 0: inet_csk_listen_start)、bind で決めた
// ポートは持ったまま。IP_MTU は sk_dst_cache があるあいだ (つなぎかけ、ことわられたあとも) 答える。UDP の IP_MTU は
// あて先へのみちの MTU
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static void name(const char *what, int fd) {
    struct sockaddr_in a;
    socklen_t l = sizeof a;
    memset(&a, 0, sizeof a);
    int r = getsockname(fd, (struct sockaddr *)&a, &l);
    char b[32];
    inet_ntop(AF_INET, &a.sin_addr, b, sizeof b);
    printf("%-28s getsockname %d %s port %s\n", what, r, b, ntohs(a.sin_port) ? "nonzero" : "0");
    int mtu = 0;
    socklen_t ml = sizeof mtu;
    r = getsockopt(fd, IPPROTO_IP, IP_MTU, &mtu, &ml);
    printf("%-28s IP_MTU %d %s %d\n", what, r, r < 0 ? strerror(errno) : "", mtu);
}

static int conn(int fd, int port) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int r = connect(fd, (struct sockaddr *)&a, sizeof a);
    return r < 0 ? -errno : r;
}

int main(void) {
    // 1: 待たない connect をことわられる
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    name("fresh", fd);
    printf("connect %d\n", conn(fd, 80));
    struct pollfd p = {.fd = fd, .events = POLLOUT};
    poll(&p, 1, 1000);
    name("after rst", fd);
    // 2 度めの connect (ちがう family)
    struct sockaddr_un un = {.sun_family = AF_UNIX};
    int r = connect(fd, (struct sockaddr *)&un, sizeof un);
    printf("connect2 %d\n", r < 0 ? -errno : r);
    name("after connect2", fd);
    r = listen(fd, 0);
    printf("listen %d\n", r < 0 ? -errno : r);
    name("after listen", fd);
    close(fd);

    // 2: RST のあとの listen
    fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    printf("connect %d\n", conn(fd, 80));
    poll(&p, 1, 1000);
    p.fd = fd;
    r = listen(fd, 0);
    printf("listen %d\n", r < 0 ? -errno : r);
    name("rst then listen", fd);
    int e = 0;
    socklen_t el = sizeof e;
    getsockopt(fd, SOL_SOCKET, SO_ERROR, &e, &el);
    printf("so_error %d\n", e);
    name("after so_error", fd);
    r = listen(fd, 0);
    printf("listen %d\n", r < 0 ? -errno : r);
    close(fd);

    // 3: 待つ connect をことわられる
    fd = socket(AF_INET, SOCK_STREAM, 0);
    printf("connect %d\n", conn(fd, 80));
    name("blocking refused", fd);
    r = listen(fd, 0);
    printf("listen %d\n", r < 0 ? -errno : r);
    name("blocking then listen", fd);
    close(fd);

    // 4: つながったものを AF_UNSPEC で切る
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET};
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    bind(l, (struct sockaddr *)&a, sizeof a);
    listen(l, 4);
    socklen_t al = sizeof a;
    getsockname(l, (struct sockaddr *)&a, &al);
    fd = socket(AF_INET, SOCK_STREAM, 0);
    printf("connect %d\n", conn(fd, ntohs(a.sin_port)));
    name("established", fd);
    struct sockaddr un2 = {.sa_family = AF_UNSPEC};
    r = connect(fd, &un2, sizeof un2);
    printf("unspec %d\n", r < 0 ? -errno : r);
    name("after unspec", fd);
    r = listen(fd, 0);
    printf("listen %d\n", r < 0 ? -errno : r);
    name("unspec then listen", fd);
    close(fd);

    // 5: ポートを決めて bind したもの (listen の前にポートを持っている)
    int t = socket(AF_INET, SOCK_STREAM, 0);
    a.sin_port = 0;
    bind(t, (struct sockaddr *)&a, sizeof a);
    al = sizeof a;
    getsockname(t, (struct sockaddr *)&a, &al);
    close(t);
    fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    r = bind(fd, (struct sockaddr *)&a, sizeof a);
    printf("bind %d\n", r < 0 ? -errno : r);
    printf("connect %d\n", conn(fd, 80));
    p.fd = fd;
    poll(&p, 1, 1000);
    r = connect(fd, (struct sockaddr *)&un, sizeof un);
    printf("connect2 %d\n", r < 0 ? -errno : r);
    r = listen(fd, 0);
    printf("listen %d\n", r < 0 ? -errno : r);
    struct sockaddr_in b;
    socklen_t bl = sizeof b;
    getsockname(fd, (struct sockaddr *)&b, &bl);
    printf("bound then listen same port %d\n", b.sin_port == a.sin_port);
    t = socket(AF_INET, SOCK_STREAM, 0);
    r = bind(t, (struct sockaddr *)&a, sizeof a);
    printf("bind same port %d\n", r < 0 ? -errno : r);

    // 6: UDP の IP_MTU はあて先へのみちの MTU (lo なら 65535)。bind した番地 (0.0.0.0 でも) にはよらない
    const char *how[] = {"udp unbound", "udp any", "udp lo"};
    for (int i = 0; i < 3; i++)
        for (int port = 0; port <= 9; port += 9) {
            fd = socket(AF_INET, SOCK_DGRAM, 0);
            struct sockaddr_in u = {.sin_family = AF_INET};
            if (i == 2)
                u.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
            if (i)
                bind(fd, (struct sockaddr *)&u, sizeof u);
            name(how[i], fd);
            printf("connect port %d: %d\n", port, conn(fd, port));
            name(how[i], fd);
            close(fd);
        }
    fd = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in any = {.sin_family = AF_INET, .sin_port = htons(9)};
    r = connect(fd, (struct sockaddr *)&any, sizeof any);
    printf("udp connect 0.0.0.0 %d\n", r < 0 ? -errno : r);
    name("udp to any", fd);
    return 0;
}
