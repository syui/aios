// SOL_SOCKET のオプションを 1 から 90 まで順に: getsockopt (int の大きさ)、setsockopt (int の 1)、もう 1 度
// getsockopt。TCP、UDP、TCP6、UDP6、AF_UNIX の stream と dgram で、返りと errno と値と長さ。ソケットごと、
// 場所ごとにちがう値 (cookie、meminfo、CPU の番号) は「値あり」だけ
// 出すだけのテスト (test/ldiff.sh sockopt)
//   aios の中で: ./sockopt      aarch64-linux-gnu-gcc -O2 -static -o sockopt test/sockopt.c
#define _GNU_SOURCE
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static const char *en(int e) {
    static char b[16];
    switch (e) {
    case 0: return "ok";
    case EINVAL: return "EINVAL";
    case ENOPROTOOPT: return "ENOPROTOOPT";
    case EOPNOTSUPP: return "EOPNOTSUPP";
    case EPERM: return "EPERM";
    case EFAULT: return "EFAULT";
    case ENOTCONN: return "ENOTCONN";
    case ENODEV: return "ENODEV";
    case EBADF: return "EBADF";
    case ENOMEM: return "ENOMEM";
    case ENOBUFS: return "ENOBUFS";
    case EACCES: return "EACCES";
    case ENODATA: return "ENODATA";
    case ERANGE: return "ERANGE";
    case ENOENT: return "ENOENT";
    case EISCONN: return "EISCONN";
    case EBUSY: return "EBUSY";
    }
    snprintf(b, sizeof b, "e%d", e);
    return b;
}

// 値をそのまま見せないもの: SO_PEERSEC (31) の中身、SO_INCOMING_CPU (49)、SO_MEMINFO (55)、SO_INCOMING_NAPI_ID (56)、
// SO_COOKIE (57)、SO_NETNS_COOKIE (71)
static int vague(int opt) {
    return opt == 31 || opt == 49 || opt == 55 || opt == 56 || opt == 57 || opt == 71;
}

static void get(int fd, int opt, char *out, size_t n) {
    unsigned char buf[64];
    memset(buf, 0, sizeof buf);
    socklen_t len = 4;
    int r = getsockopt(fd, SOL_SOCKET, opt, buf, &len);
    if (r < 0) {
        snprintf(out, n, "%s", en(errno));
        return;
    }
    int v;
    memcpy(&v, buf, 4);
    if (vague(opt))
        snprintf(out, n, "ok len=%u", len);
    else
        snprintf(out, n, "%d len=%u", v, len);
}

static void sweep(const char *name, int dom, int type) {
    printf("== %s\n", name);
    for (int opt = 1; opt <= 90; opt++) {
        int fd = socket(dom, type, 0);
        if (fd < 0) {
            printf("socket: %s\n", en(errno));
            return;
        }
        char g1[64], g2[64];
        get(fd, opt, g1, sizeof g1);
        int one = 1;
        int r = setsockopt(fd, SOL_SOCKET, opt, &one, sizeof one);
        const char *s = r < 0 ? en(errno) : "ok";
        get(fd, opt, g2, sizeof g2);
        printf("%2d get %s set %s get %s\n", opt, g1, s, g2);
        close(fd);
    }
}

int main(void) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    sweep("tcp", AF_INET, SOCK_STREAM);
    sweep("udp", AF_INET, SOCK_DGRAM);
    sweep("tcp6", AF_INET6, SOCK_STREAM);
    sweep("udp6", AF_INET6, SOCK_DGRAM);
    sweep("unix stream", AF_UNIX, SOCK_STREAM);
    sweep("unix dgram", AF_UNIX, SOCK_DGRAM);
    return 0;
}
