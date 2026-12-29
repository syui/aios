// 分けた NET の lo に、UP にする前に 127.0.0.1/8 を置く (bwrap --unshare-net の順: RTM_NEWADDR、RTM_NEWLINK)。EOPNOTSUPP だと、
// bwrap の砂場は 1 つも作れず、gdk-pixbuf (glycin) は絵を読めず、GTK のファイルを選ぶ窓が落ちた。ふつうの人で。Linux と同じ答え
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <net/if.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
static void same(const char *what, long got, long want) {
    printf("%s %s: %ld\n", got == want ? "ok  " : "FAIL", what, got), bad += got != want, fflush(stdout);
}
static int put(const char *file, const char *s) {
    int fd = open(file, O_WRONLY), r = fd >= 0 && write(fd, s, strlen(s)) > 0 ? 0 : -1;
    return close(fd), r;
}
static int talk(int type, int flags, const void *body, int len) {
    struct { struct nlmsghdr h; char b[256]; } q = {{NLMSG_LENGTH(len), type, NLM_F_REQUEST | NLM_F_ACK | flags, 0, getpid()}, {0}};
    struct sockaddr_nl me = {.nl_family = AF_NETLINK, .nl_pid = getpid()}, to = {.nl_family = AF_NETLINK};
    int s = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_ROUTE);
    memcpy(q.b, body, len);
    char r[1024];
    if (s < 0 || bind(s, (void *)&me, sizeof me) || sendto(s, &q, q.h.nlmsg_len, 0, (void *)&to, sizeof to) < 0 || recv(s, r, sizeof r, 0) < 0)
        return close(s), -errno;
    close(s);
    struct nlmsghdr *h = (void *)r;
    return h->nlmsg_type == NLMSG_ERROR && h->nlmsg_pid == (unsigned)getpid() ? ((struct nlmsgerr *)NLMSG_DATA(h))->error : -1;
}
static int give(int index, int flags) {
    struct { struct ifaddrmsg a; struct { struct rtattr h; unsigned v; } l, p; } b = {
        {AF_INET, 8, IFA_F_PERMANENT, RT_SCOPE_HOST, index},
        {{8, IFA_LOCAL}, htonl(INADDR_LOOPBACK)}, {{8, IFA_ADDRESS}, htonl(INADDR_LOOPBACK)}};
    return talk(RTM_NEWADDR, NLM_F_CREATE | flags, &b, sizeof b);
}
static int up(void) {
    struct ifinfomsg i = {.ifi_family = AF_UNSPEC, .ifi_index = 1, .ifi_flags = IFF_UP, .ifi_change = IFF_UP};
    return talk(RTM_NEWLINK, 0, &i, sizeof i);
}
// lo の番地と印
static long look(int up) {
    struct ifreq q = {.ifr_name = "lo"};
    int s = socket(AF_INET, SOCK_DGRAM, 0), r = ioctl(s, up ? SIOCGIFFLAGS : SIOCGIFADDR, &q);
    close(s);
    if (r)
        return -errno;
    return up ? !!(q.ifr_flags & IFF_UP) : (long)ntohl(((struct sockaddr_in *)&q.ifr_addr)->sin_addr.s_addr);
}
static int tcp(void) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(7403), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    int l = socket(AF_INET, SOCK_STREAM, 0), c = socket(AF_INET, SOCK_STREAM, 0);
    return !bind(l, (void *)&a, sizeof a) && !listen(l, 1) && !connect(c, (void *)&a, sizeof a) && accept(l, 0, 0) >= 0;
}
static void enter(void) {
    char m[64];
    int u = getuid(), g = getgid();
    if (unshare(CLONE_NEWUSER | CLONE_NEWNET))
        perror("unshare"), exit(1);
    put("/proc/self/setgroups", "deny");
    snprintf(m, sizeof m, "0 %d 1\n", u), put("/proc/self/uid_map", m);
    snprintf(m, sizeof m, "0 %d 1\n", g), put("/proc/self/gid_map", m);
}
static void run(void (*f)(void)) {
    int st;
    if (!fork())
        bad = 0, enter(), f(), exit(bad);
    wait(&st), bad += WIFEXITED(st) ? WEXITSTATUS(st) : 1;
}
static void first(void) {
    same("a new lo has no address", look(0), -EADDRNOTAVAIL);
    same("no such device", give(9, NLM_F_EXCL), -ENODEV);
    same("127.0.0.1/8 before it is up", give(1, NLM_F_EXCL), 0);
    same("the address is there", look(0), INADDR_LOOPBACK), same("and it is still down", look(1), 0);
    same("once more: EEXIST", give(1, NLM_F_EXCL), -EEXIST), same("replace", give(1, NLM_F_REPLACE), 0);
    same("up", up(), 0), same("it is up", look(1), 1), same("the same address", look(0), INADDR_LOOPBACK), same("TCP inside", tcp(), 1);
}
static void later(void) {
    same("up first", up(), 0), same("brings the address", look(0), INADDR_LOOPBACK), same("then adding it: EEXIST", give(1, NLM_F_EXCL), -EEXIST);
}
int main(void) {
    run(first), run(later);
    if (geteuid())
        same("outside, not by anyone", give(1, NLM_F_EXCL), -EPERM);
    printf("lofirst: %d bad\n", bad);
    return bad != 0;
}
