// マルチキャストの組や、知らせを聞く netlink の口がたくさんあっても、組に入る・出る、ソケットを作る・閉じるのは遅くならないか。
// 入るたびに口の組をみなくらべると、1 人が何千も入るだけで、入るたびに (そのあいだのみなも) 何十 ms も待つ。ふつうの人でもできる
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/netlink.h>
#include <net/if.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static int bad;
static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}
static void check(const char *what, int n, double few, double many) {
    int ok = many < few * 8 + 2;
    printf("%s %d %s: %.1f -> %.1f us\n", ok ? "ok" : "FAIL", n, what, few, many), bad += !ok, fflush(stdout);
}

// s を i 番めの組に入れる (on) か出す
static int member6(int s, int i, int on) {
    struct ipv6_mreq m = {.ipv6mr_interface = if_nametoindex("lo")};
    inet_pton(AF_INET6, "ff05::7:0:0", &m.ipv6mr_multiaddr);
    m.ipv6mr_multiaddr.s6_addr32[3] = htonl(i + 1);
    return setsockopt(s, IPPROTO_IPV6, on ? IPV6_ADD_MEMBERSHIP : IPV6_DROP_MEMBERSHIP, &m, sizeof m);
}
static int member4(int s, int i, int on) {
    struct ip_mreq m = {{htonl(0xef070000 + i)}, {htonl(INADDR_LOOPBACK)}};
    return setsockopt(s, IPPROTO_IP, on ? IP_ADD_MEMBERSHIP : IP_DROP_MEMBERSHIP, &m, sizeof m);
}
// 組を 1 つ、出たり入ったりする時間 (いちばん速かった組で)
static double turn(int family, int (*member)(int, int, int)) {
    int s = socket(family, SOCK_DGRAM, 0);
    double best = 1e9;
    for (int k = 0; k < 10; k++) {
        double t = now();
        for (int i = 0; i < 10; i++)
            if (member(s, 60000, 1) || member(s, 60000, 0))
                perror("membership"), bad++;
        t = (now() - t) / 10, best = t < best ? t : best;
    }
    close(s);
    return best;
}
static void groups(int family, int each, int most, int (*member)(int, int, int), const char *what) {
    static int fd[4096];
    int n = 0, k = 0;
    double few = turn(family, member);
    for (; n < most && k < 1000; k++) {
        fd[k] = socket(family, SOCK_DGRAM, 0);
        for (int i = 0; i < each && n < most && !member(fd[k], n, 1); i++)
            n++;
    }
    check(what, n, few, turn(family, member));
    double t = now();
    while (k)
        close(fd[--k]);
    check("of them left, each", n, few, (now() - t) / n);
}
static double sockets(void) {
    double best = 1e9;
    for (int k = 0; k < 10; k++) {
        double t = now();
        for (int i = 0; i < 20; i++)
            close(socket(AF_INET, SOCK_STREAM, 0));
        t = (now() - t) / 20, best = t < best ? t : best;
    }
    return best;
}

int main(void) {
    struct rlimit r;
    getrlimit(RLIMIT_NOFILE, &r), r.rlim_cur = r.rlim_max < 20000 ? r.rlim_max : 20000, setrlimit(RLIMIT_NOFILE, &r);
    groups(AF_INET6, 2000, 12000, member6, "IPv6 groups, and one more in and out");
    groups(AF_INET, 20, 12000, member4, "IPv4 groups, and one more in and out");
    double few = sockets();
    int n = 0;
    for (; n < 19000; n++) {
        int s = socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE);
        struct sockaddr_nl a = {.nl_family = AF_NETLINK, .nl_groups = 0x7ff};
        if (s < 0 || bind(s, (void *)&a, sizeof a))
            break;
    }
    check("netlink listeners, and a socket made and closed", n, few, sockets());
    printf("netcrowd: %d bad\n", bad);
    return bad != 0;
}
