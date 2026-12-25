// /proc/sys の、プログラムがカーネルの限りを知るために読むもの (glibc の sysconf、libcap、bwrap の overflowuid、Go の
// somaxconn ほか) と、NET の namespace ごとの値 (書けば、その NET の中だけで効く)、IP_LOCAL_PORT_RANGE、
// fs.pipe-max-size と vm.memfd_noexec (root のときだけ)。Linux 7.4 でも通る
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/capability.h>
#include <net/if.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef IP_LOCAL_PORT_RANGE
#define IP_LOCAL_PORT_RANGE 51
#endif

static int bad, outer, odd_ok; // outer: 外から見た uid。odd_ok: 奇数の範囲をみな見る (7.5 から)

static void ok(int c, const char *what) {
    if (!c) {
        printf("FAILED: %s (errno %d %s)\n", what, errno, strerror(errno));
        bad++;
    }
}

static char *rd(const char *name) {
    static char b[4][512];
    static int k;
    char *c = b[k = (k + 1) % 4], p[200];
    snprintf(p, sizeof p, "/proc/sys/%s", name);
    c[0] = 0;
    int fd = open(p, O_RDONLY);
    if (fd < 0)
        return c;
    long n = read(fd, c, 511);
    c[n > 0 ? n : 0] = 0;
    close(fd);
    // さいごは改行 1 つ
    if (n > 0 && c[n - 1] == '\n')
        c[n - 1] = 0;
    else
        c[0] = 0;
    return c;
}

// 0 か -errno
static int wr(const char *name, const char *v) {
    char p[200];
    snprintf(p, sizeof p, "/proc/sys/%s", name);
    int fd = open(p, O_WRONLY);
    if (fd < 0)
        return -errno;
    long n = write(fd, v, strlen(v));
    int e = n < 0 ? -errno : 0;
    close(fd);
    return e;
}

static void is(const char *name, const char *want) {
    char *g = rd(name);
    if (strcmp(g, want)) {
        printf("FAILED: %s is \"%s\", not \"%s\"\n", name, g, want);
        bad++;
    }
}

static void put(const char *name, const char *v, int want) {
    int e = wr(name, v);
    if (e != want) {
        printf("FAILED: write \"%s\" to %s: %d, not %d\n", v, name, e, want);
        bad++;
    }
}

static void limits(void) {
    is("kernel/cap_last_cap", "40");
    is("kernel/ngroups_max", "65536");
    ok(sysconf(_SC_NGROUPS_MAX) == 65536, "sysconf(_SC_NGROUPS_MAX)");
    is("kernel/overflowuid", "65534");
    is("kernel/overflowgid", "65534");
    is("fs/overflowuid", "65534");
    is("fs/overflowgid", "65534");
    is("kernel/sysctl_writes_strict", "1");
    is("kernel/sem", "32000\t1024000000\t500\t32000");
    is("kernel/shmmax", "18446744073692774399");
    is("kernel/shmall", "18446744073692774399");
    is("kernel/shmmni", "4096");
    is("kernel/msgmax", "8192");
    is("kernel/msgmnb", "16384");
    is("kernel/pty/max", "4096");
    is("kernel/pty/reserve", "1024");
    is("kernel/seccomp/actions_avail", "kill_process kill_thread trap errno user_notif trace log allow");
    is("net/core/rmem_default", "212992");
    is("net/core/wmem_default", "212992");
    is("net/core/rmem_max", "4194304");
    is("net/core/wmem_max", "4194304");
    is("net/core/optmem_max", "131072");
    is("net/ipv4/ip_default_ttl", "64");
    is("net/ipv4/tcp_fin_timeout", "60");
    is("net/ipv4/tcp_retries2", "15");
    is("net/ipv4/tcp_syn_retries", "6");
    is("net/ipv4/tcp_available_congestion_control", "reno cubic");
    ok(strncmp(rd("net/ipv4/tcp_rmem"), "4096\t131072\t", 12) == 0, "tcp_rmem");
    ok(strncmp(rd("net/ipv4/tcp_wmem"), "4096\t16384\t", 11) == 0, "tcp_wmem");
    ok(atoi(rd("kernel/pid_max")) >= 32768, "pid_max");
    ok(atoi(rd("kernel/threads-max")) > 0, "threads-max");
    ok(prctl(PR_CAPBSET_READ, atoi(rd("kernel/cap_last_cap"))) >= 0, "the last capability exists");
    ok(prctl(PR_CAPBSET_READ, atoi(rd("kernel/cap_last_cap")) + 1) < 0, "and there is no more");
    struct utsname u;
    uname(&u);
    is("kernel/arch", u.machine);
    is("kernel/version", u.version);
    // 疑似端末を開けば 1 つ増える
    int n = atoi(rd("kernel/pty/nr"));
    int m = posix_openpt(O_RDWR | O_NOCTTY);
    if (m >= 0) {
        ok(atoi(rd("kernel/pty/nr")) >= n + 1 || n == 0, "pty/nr counts it");
        close(m);
    }
}

static int bound(int type, int port, int range) {
    int s = socket(AF_INET, type | SOCK_CLOEXEC, 0);
    if (range)
        setsockopt(s, IPPROTO_IP, IP_LOCAL_PORT_RANGE, &range, 4);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    if (bind(s, (void *)&a, sizeof a) < 0) {
        int e = errno;
        close(s);
        errno = e;
        return -1;
    }
    return s;
}

static int port_of(int s) {
    struct sockaddr_in a;
    socklen_t l = sizeof a;
    return getsockname(s, (void *)&a, &l) < 0 ? -1 : ntohs(a.sin_port);
}

static int opt(int level, int name) {
    int s = socket(AF_INET, SOCK_STREAM, 0), v = -1;
    socklen_t l = 4;
    getsockopt(s, level, name, &v, &l);
    close(s);
    return v;
}

static void ports(void) {
    is("net/ipv4/ip_local_port_range", "32768\t60999");
    is("net/ipv4/ip_unprivileged_port_start", "1024");
    put("net/ipv4/ip_local_port_range", "40000 40007", 0);
    is("net/ipv4/ip_local_port_range", "40000\t40007");
    // 1 つだけなら下の端だけ、16 進も
    put("net/ipv4/ip_local_port_range", "0x9c42\n", 0);
    is("net/ipv4/ip_local_port_range", "40002\t40007");
    put("net/ipv4/ip_local_port_range", "40008", -EINVAL);
    put("net/ipv4/ip_local_port_range", "40000 65536", -EINVAL);
    put("net/ipv4/ip_local_port_range", "0 40007", -EINVAL);
    put("net/ipv4/ip_local_port_range", "1000 40007", -EINVAL);
    put("net/ipv4/ip_local_port_range", "abc", -EINVAL);
    is("net/ipv4/ip_local_port_range", "40002\t40007");
    // 6 つを使いきれば、TCP の bind は EADDRINUSE
    int s[7], seen = 0;
    for (int i = 0; i < 6; i++) {
        s[i] = bound(SOCK_STREAM, 0, 0);
        int p = port_of(s[i]);
        ok(p >= 40002 && p <= 40007, "bind(0) takes a port in the range");
        seen |= 1 << (p - 40002);
    }
    ok(seen == 63, "all of them");
    s[6] = bound(SOCK_STREAM, 0, 0);
    ok(s[6] < 0 && errno == EADDRINUSE, "no port is left");
    // ほかの種類 (UDP) は別
    int d = bound(SOCK_DGRAM, 0, 0);
    ok(port_of(d) >= 40002 && port_of(d) <= 40007, "UDP too");
    close(d);
    for (int i = 0; i < 6; i++)
        close(s[i]);
    // connect が選ぶポート
    int l = bound(SOCK_STREAM, 5000, 0);
    listen(l, 5);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(5000), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    int c = socket(AF_INET, SOCK_STREAM, 0);
    ok(connect(c, (void *)&a, sizeof a) == 0, "connect");
    ok(port_of(c) >= 40002 && port_of(c) <= 40007, "connect takes a port in the range");
    close(c);
    close(l);

    // 1 つしかない範囲
    put("net/ipv4/ip_local_port_range", "41000 41000", 0);
    int o = bound(SOCK_STREAM, 0, 0);
    ok(port_of(o) == 41000, "a range of one port");
    close(o);
    put("net/ipv4/ip_local_port_range", "32768 60999", 0);

    // ソケットごとの範囲 (IP_LOCAL_PORT_RANGE)
    ok(opt(IPPROTO_IP, IP_LOCAL_PORT_RANGE) == 0, "no range of its own");
    int t = socket(AF_INET, SOCK_STREAM, 0), v = 42000 | 41000 << 16;
    ok(setsockopt(t, IPPROTO_IP, IP_LOCAL_PORT_RANGE, &v, 4) < 0 && errno == EINVAL, "a range upside down");
    ok(setsockopt(t, IPPROTO_IP, IP_LOCAL_PORT_RANGE, &v, 2) < 0 && errno == EINVAL, "a short one");
    v = 41000 | 41001 << 16;
    ok(setsockopt(t, IPPROTO_IP, IP_LOCAL_PORT_RANGE, &v, 4) == 0, "IP_LOCAL_PORT_RANGE");
    int g = 0;
    socklen_t gl = 4;
    ok(getsockopt(t, IPPROTO_IP, IP_LOCAL_PORT_RANGE, &g, &gl) == 0 && g == v, "and read it back");
    close(t);
    int x = bound(SOCK_STREAM, 0, v), y = bound(SOCK_STREAM, 0, v), z = bound(SOCK_STREAM, 0, v);
    int px = port_of(x), py = port_of(y);
    ok(x >= 0 && y >= 0 && z < 0, "two ports and no more");
    ok(px + py == 82001, "those two");
    close(x);
    close(y);
    // 数が奇数でも、空いているものは見つかる (7.4 までの Linux は、さいごの 1 つを見ないことがある)
    if (odd_ok) {
        int f[3], miss = 0;
        for (int k = 0; k < 20; k++) {
            f[0] = bound(SOCK_STREAM, 41000, 0);
            f[1] = bound(SOCK_STREAM, 41001, 0);
            f[2] = bound(SOCK_STREAM, 0, 41000 | 41002 << 16);
            miss += port_of(f[2]) != 41002;
            for (int i = 0; i < 3; i++)
                close(f[i]);
        }
        ok(miss == 0, "the last port of an odd range");
    }
    // NET の範囲の外の端は効かない
    int w = bound(SOCK_STREAM, 0, 20000 | 32769 << 16);
    ok(port_of(w) == 32768 || port_of(w) == 32769, "an end outside of the net's range does not count");
    close(w);
    int h = bound(SOCK_DGRAM, 0, 60999);
    ok(port_of(h) == 60999, "only the low end");
    close(h);
}

static void privileged(void) {
    // 下の端は ip_local_port_range をこえられない
    put("net/ipv4/ip_unprivileged_port_start", "32769", -EINVAL);
    put("net/ipv4/ip_unprivileged_port_start", "65536", -EINVAL);
    put("net/ipv4/ip_unprivileged_port_start", "80", 0);
    is("net/ipv4/ip_unprivileged_port_start", "80");
    pid_t p = fork();
    if (p == 0) {
        // CAP_NET_BIND_SERVICE をはなす
        struct __user_cap_header_struct hd = {_LINUX_CAPABILITY_VERSION_3, 0};
        struct __user_cap_data_struct d[2] = {{0}};
        syscall(SYS_capset, &hd, d);
        int s = bound(SOCK_STREAM, 80, 0);
        ok(s >= 0, "port 80 is for everyone");
        close(s);
        s = bound(SOCK_DGRAM, 79, 0);
        ok(s < 0 && errno == EACCES, "port 79 is not");
        // 外の root なら、力がなくても持ち主のビットで書ける
        put("net/ipv4/ip_unprivileged_port_start", "0", outer ? -EACCES : 0);
        exit(bad != 0);
    }
    int st = 0;
    waitpid(p, &st, 0);
    bad += st != 0;
    put("net/ipv4/ip_unprivileged_port_start", "0", 0);
    is("net/ipv4/ip_unprivileged_port_start", "0");
    put("net/ipv4/ip_unprivileged_port_start", "1024", 0);
}

static void sockets(void) {
    is("net/core/somaxconn", "4096");
    put("net/core/somaxconn", "2", 0);
    is("net/core/somaxconn", "2");
    put("net/core/somaxconn", "-1", -EINVAL);
    put("net/core/somaxconn", "2147483648", -EINVAL);
    // 長い backlog も 2 まで (tcp_info の tcpi_sacked が listen の上限)
    int l = bound(SOCK_STREAM, 5001, 0);
    listen(l, 100);
    struct tcp_info ti = {0};
    socklen_t tl = sizeof ti;
    getsockopt(l, IPPROTO_TCP, TCP_INFO, &ti, &tl);
    ok(ti.tcpi_sacked == 2, "listen takes somaxconn at most");
    close(l);

    is("net/unix/max_dgram_qlen", "10");
    put("net/unix/max_dgram_qlen", "3", 0);
    int r = socket(AF_UNIX, SOCK_DGRAM, 0), s = socket(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0), n = 0;
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    snprintf(a.sun_path + 1, 100, "procsys%d", getpid());
    ok(bind(r, (void *)&a, sizeof a) == 0, "bind");
    while (n < 100 && sendto(s, "x", 1, 0, (void *)&a, sizeof a) == 1)
        n++;
    ok(n == 4 && errno == EAGAIN, "a queue of 3 (and the one over it)");
    close(r);
    close(s);

    is("net/ipv4/tcp_keepalive_time", "7200");
    put("net/ipv4/tcp_keepalive_time", "600", 0);
    put("net/ipv4/tcp_keepalive_intvl", "20", 0);
    put("net/ipv4/tcp_keepalive_probes", "4", 0);
    put("net/ipv4/tcp_keepalive_probes", "256", -EINVAL);
    int idle = opt(IPPROTO_TCP, TCP_KEEPIDLE), intvl = opt(IPPROTO_TCP, TCP_KEEPINTVL), cnt = opt(IPPROTO_TCP, TCP_KEEPCNT);
    ok(idle == 600 && intvl == 20 && cnt == 4, "the defaults of TCP_KEEPIDLE, TCP_KEEPINTVL and TCP_KEEPCNT");

    is("net/ipv4/tcp_congestion_control", "cubic");
    put("net/ipv4/tcp_congestion_control", "nothing", -ENOENT);
    put("net/ipv4/tcp_congestion_control", "reno\n", 0);
    is("net/ipv4/tcp_congestion_control", "reno");
    char cc[16] = "";
    socklen_t cl = sizeof cc;
    int t = socket(AF_INET, SOCK_STREAM, 0);
    getsockopt(t, IPPROTO_TCP, TCP_CONGESTION, cc, &cl);
    ok(strcmp(cc, "reno") == 0, "new sockets use it");
    close(t);
}

static void put_map(const char *path, const char *v) {
    int fd = open(path, O_WRONLY);
    if (write(fd, v, strlen(v)) < 0)
        printf("%s: %s\n", path, strerror(errno));
    close(fd);
}

// 新しい NET の中: 書いてもほかの NET は変わらない
static void netns(void) {
    int uid = getuid(), gid = getgid();
    outer = uid;
    pid_t p = fork();
    if (p == 0) {
        if (unshare(CLONE_NEWUSER | CLONE_NEWNET) < 0) {
            printf("unshare: %s\n", strerror(errno));
            exit(1);
        }
        char b[40];
        put_map("/proc/self/setgroups", "deny");
        snprintf(b, sizeof b, "0 %d 1", uid);
        put_map("/proc/self/uid_map", b);
        snprintf(b, sizeof b, "0 %d 1", gid);
        put_map("/proc/self/gid_map", b);
        int s = socket(AF_INET, SOCK_DGRAM, 0);
        struct ifreq r = {.ifr_name = "lo", .ifr_flags = IFF_UP};
        ok(ioctl(s, SIOCSIFFLAGS, &r) == 0, "lo up");
        close(s);
        struct stat st;
        ok(stat("/proc/sys/net/core/somaxconn", &st) == 0 && st.st_uid == 0 && (st.st_mode & 0777) == 0644, "the owner is the root of the namespace");
        ports();
        privileged();
        sockets();
        fflush(stdout);
        exit(bad != 0);
    }
    int st = 0;
    waitpid(p, &st, 0);
    bad += st != 0;
    is("net/core/somaxconn", "4096");
    is("net/unix/max_dgram_qlen", "10");
    is("net/ipv4/ip_local_port_range", "32768\t60999");
    is("net/ipv4/ip_unprivileged_port_start", "1024");
    is("net/ipv4/tcp_keepalive_time", "7200");
    is("net/ipv4/tcp_congestion_control", "cubic");
}

static int mode_of(int flags) {
    int fd = memfd_create("x", flags);
    if (fd < 0)
        return -errno;
    struct stat st;
    fstat(fd, &st);
    close(fd);
    return st.st_mode & 0777;
}

static void root_only(void) {
    is("fs/pipe-max-size", "1048576");
    put("fs/pipe-max-size", "5000", 0);
    is("fs/pipe-max-size", "8192");
    put("fs/pipe-max-size", "4294967295", -EINVAL);
    put("fs/pipe-max-size", "1048576x", -EINVAL);
    // 32 ビットに入らない数: 7.4 までは下の 32 ビットだけを見て、0 (1 ページ) にしてしまう
    int big = wr("fs/pipe-max-size", "4294967296");
    ok(big == -EINVAL || (big == 0 && atoi(rd("fs/pipe-max-size")) == 4096), "a size of 33 bits");
    put("fs/pipe-max-size", "8192", 0);
    fflush(stdout);
    pid_t p = fork();
    if (p == 0) {
        ok(setresgid(1234, 1234, 1234) == 0 && setresuid(1234, 1234, 1234) == 0, "become a user");
        int f[2];
        ok(pipe(f) == 0 && fcntl(f[0], F_GETPIPE_SZ) == 8192, "a new pipe of a user");
        ok(fcntl(f[0], F_SETPIPE_SZ, 4096) == 4096, "smaller");
        ok(fcntl(f[0], F_SETPIPE_SZ, 8192) == 8192, "up to the limit");
        ok(fcntl(f[0], F_SETPIPE_SZ, 8193) < 0 && errno == EPERM, "and not over it");
        put("fs/pipe-max-size", "1048576", -EACCES);
        put("net/core/somaxconn", "1", -EACCES);
        put("vm/memfd_noexec", "0", -EACCES);
        fflush(stdout);
        exit(bad != 0);
    }
    int st = 0;
    waitpid(p, &st, 0);
    bad += st != 0;
    put("fs/pipe-max-size", "1048576", 0);
    int f[2];
    ok(pipe(f) == 0 && fcntl(f[0], F_SETPIPE_SZ, 2 << 20) == 2 << 20, "CAP_SYS_RESOURCE goes over the limit");
    close(f[0]);
    close(f[1]);

    is("vm/memfd_noexec", "0");
    ok(mode_of(0) == 0777, "memfd_create: executable");
    put("vm/memfd_noexec", "1", 0);
    ok(mode_of(0) == 0666 && mode_of(0x10 /* MFD_EXEC */) == 0777, "memfd_noexec 1: only when asked");
    put("vm/memfd_noexec", "2", 0);
    ok(mode_of(0) == 0666 && mode_of(0x10) == -EACCES, "memfd_noexec 2: never");
    put("vm/memfd_noexec", "3", -EINVAL);
    put("vm/memfd_noexec", "0", 0);
}

int main(void) {
    setvbuf(stdout, 0, _IOLBF, 0);
    struct utsname u;
    int maj = 0, min = 0;
    uname(&u);
    odd_ok = strstr(u.release, "aios") || (sscanf(u.release, "%d.%d", &maj, &min) == 2 && (maj > 7 || (maj == 7 && min >= 5)));
    limits();
    netns();
    if (getuid() == 0)
        root_only();
    printf(bad ? "FAILED %d\n" : "ok procsys\n", bad);
    return bad != 0;
}
