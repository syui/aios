// 閉じたポートへの connect は、いつも ECONNREFUSED: 自分のポートに、つなぐ先と同じ番号を選んで自分につながらない
// (TCP の self-connect。Linux では、connect で取って空いたばかりのポートへつなぐと、乱数で 14116 回に 1 回ほど起きる)。
//   selfconn [N]     IPv4 と IPv6 で N 回ずつ (既定 60000: 避けなければ 98.6% は起きる)
// 1 度起きるとそのポートは TIME_WAIT で 60 秒ふさがるので、多く回しても 1 回しか出ない。IPv6 は別のポートで見る
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static int dial(int fam, unsigned short port) {
    int fd = socket(fam, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct sockaddr_in6 a6 = {.sin6_family = AF_INET6, .sin6_port = htons(port), .sin6_addr = IN6ADDR_LOOPBACK_INIT};
    struct sockaddr_in a4 = {.sin_family = AF_INET, .sin_port = htons(port), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    int r = fam == AF_INET6 ? connect(fd, (void *)&a6, sizeof a6) : connect(fd, (void *)&a4, sizeof a4);
    int e = r ? errno : 0;
    close(fd);
    return e;
}

int main(int c, char **v) {
    int n = c > 1 ? atoi(v[1]) : 60000, bad = 0;
    for (int k = 0; k < 2; k++) {
        int fam = k ? AF_INET6 : AF_INET, made = 0, other = 0, last = 0;
        // だれもいない偶数のポート (connect は偶数を先に選ぶ)
        unsigned short port = 0;
        for (unsigned p = k ? 50000 : 40000; p < 60000 && !port; p += 2)
            if (dial(fam, p) == ECONNREFUSED)
                port = p;
        for (int i = 0; i < n; i++) {
            int e = dial(fam, port);
            if (e == 0)
                made++;
            else if (e != ECONNREFUSED)
                other++, last = e;
        }
        int ok = port && !made && !other;
        printf("%s %s: %d connects to a closed port, %d made a connection, %d other errors%s%s\n", ok ? "ok" : "FAIL",
               k ? "IPv6" : "IPv4", n, made, other, other ? ": " : "", other ? strerror(last) : "");
        bad += !ok;
    }
    printf("selfconn: %d failed\n", bad);
    return bad;
}
