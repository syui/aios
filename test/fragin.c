// 外から断片で来た UDP を受けて、1 つごとに 1 行出す (test/fragin.py の受ける側。x86_64 の静的なもの): IPv4 か IPv6 か、
// 送り元のポート、長さ、中身の FNV-1a。送り元のポート 1 から来たら終わる
#include <arpa/inet.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static unsigned char b[70000];

int main(void) {
    struct sockaddr_in a4 = {.sin_family = AF_INET, .sin_port = htons(7000)};
    struct sockaddr_in6 a6 = {.sin6_family = AF_INET6, .sin6_port = htons(7000)};
    int s[2] = {socket(AF_INET, SOCK_DGRAM, 0), socket(AF_INET6, SOCK_DGRAM, 0)}, one = 1;
    setsockopt(s[1], IPPROTO_IPV6, IPV6_V6ONLY, &one, sizeof one);
    if (bind(s[0], (void *)&a4, sizeof a4) || bind(s[1], (void *)&a6, sizeof a6)) {
        perror("fragin: bind");
        return 1;
    }
    printf("fragin: ready\n");
    for (;;) {
        fflush(stdout);
        struct pollfd p[2] = {{s[0], POLLIN, 0}, {s[1], POLLIN, 0}};
        poll(p, 2, -1);
        for (int i = 0; i < 2; i++) {
            if (!(p[i].revents & POLLIN))
                continue;
            struct sockaddr_in6 from;
            socklen_t l = sizeof from;
            ssize_t n = recvfrom(s[i], b, sizeof b, 0, (void *)&from, &l);
            unsigned h = 2166136261u;
            for (ssize_t k = 0; k < n; k++)
                h = (h ^ b[k]) * 16777619u;
            int port = ntohs(i ? from.sin6_port : ((struct sockaddr_in *)&from)->sin_port);
            if (port == 1)
                return 0;
            printf("got v%d %d %zd %08x\n", i ? 6 : 4, port, n, h);
        }
    }
}
