// 相手の SO_ATTACH_FILTER が落として、送りなおしを待つデータのあるまま、自分あての TCP のつながりが終わる: 相手の RST と、
// AF_UNSPEC の connect。前は、終わったあとも送りなおしの時計がのこり、時計の割りこみが同じものをくりかえして機械ごと止まった
// (落とすのが nftables の決まりなら、ふつうの人のつながりでも)。aios では root で (Linux なら自分の namespace でよい)。つなぎなおしたものに、前のデータが届いてもいけない
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/filter.h>
#include <net/if.h>
#include <netinet/in.h>
#include <poll.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <unistd.h>

static int bad;
#define CHECK(x) ((x) ? 0 : (printf("  line %d: %s (errno %d)\n", __LINE__, #x, errno), bad++))

static void one(int reset) {
    struct sockaddr_in a = { AF_INET, 0, { htonl(INADDR_LOOPBACK) } };
    struct sockaddr un = { AF_UNSPEC };
    socklen_t n = sizeof a;
    int l = socket(AF_INET, SOCK_STREAM, 0), c = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(!bind(l, (void *)&a, n) && !listen(l, 2) && !getsockname(l, (void *)&a, &n) && !connect(c, (void *)&a, n));
    int p = accept(l, 0, 0);
    // みな落とす
    struct sock_filter none = BPF_STMT(BPF_RET | BPF_K, 0);
    struct sock_fprog f = { 1, &none };
    CHECK(!setsockopt(p, SOL_SOCKET, SO_ATTACH_FILTER, &f, sizeof f));
    CHECK(write(c, "held", 4) == 4);
    if (reset) {
        struct linger g = { 1, 0 };
        CHECK(!setsockopt(p, SOL_SOCKET, SO_LINGER, &g, sizeof g));
        close(p);
    } else {
        CHECK(!connect(c, &un, sizeof un));
        CHECK(!connect(c, (void *)&a, n));
        int q = accept(l, 0, 0);
        struct pollfd w = { q, POLLIN };
        CHECK(poll(&w, 1, 700) == 0); // はじめの送りなおしは 200 ms のあと
        CHECK(write(c, "new", 3) == 3);
        char b[8];
        CHECK(read(q, b, sizeof b) == 3);
        close(q), close(p);
    }
    usleep(700000);
    close(c), close(l);
}

int main(void) {
    alarm(20);
    if (getuid()) {
        struct ifreq i = { .ifr_flags = IFF_UP | IFF_RUNNING };
        strcpy(i.ifr_name, "lo");
        CHECK(!unshare(CLONE_NEWUSER | CLONE_NEWNET));
        CHECK(!ioctl(socket(AF_INET, SOCK_DGRAM, 0), SIOCSIFFLAGS, &i));
    }
    one(0), one(1);
    printf(bad ? "heldclose: %d bad\n" : "heldclose: ok\n", bad);
    return !!bad;
}
