// raw の ICMPv6 のソケットの IPV6_HOPOPTS (rawv6_sendmsg → ip6_append_data の opt: ipv6_push_nfrag_opts で
// hop-by-hop を IPv6 の頭のすぐうしろに)。ユニキャストあて (近くのホスト fec0::2、ルーターの向こうの 2001:db8::1、
// link-local の fe80::2) もマルチキャストあて (ff02::1) も同じくつける。eth0 へ出るものを、ファイアウォール (nftables
// の output の鎖の counter) で、hop-by-hop のあるもの、echo request、hop-by-hop のある echo request、その hop-by-hop
// の中身 (知らないオプション 0x1e)、あて先ごとに数える。getsockopt の IPV6_HOPOPTS (決めたもの)、0 バイトで外した
// あと、長さのまちがい (EINVAL) も
// 出すだけのテスト: root で、手本の Linux は ip=dhcp の virtio-net と静的な nft
//   LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net hbh6
//   aios の中で: sudo ./hbh6 (nftables のパッケージがいる)
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/icmp6.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const char *nft = "/opt/c/bin/nft";

static void ms_sleep(int ms) {
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    nanosleep(&t, NULL);
}

// nft ARGS (空白で分ける) を動かし、出力 (空白の行はのぞく) と終わりの番号を出す
static void nft_run(const char *line) {
    char buf[512], *argv[48];
    int n = 0;
    snprintf(buf, sizeof buf, "%s", line);
    argv[n++] = (char *)nft;
    for (char *t = strtok(buf, " "); t && n < 47; t = strtok(NULL, " "))
        argv[n++] = t;
    argv[n] = NULL;
    int p[2];
    if (pipe(p) < 0) return;
    pid_t c = fork();
    if (c == 0) {
        dup2(p[1], 1);
        dup2(p[1], 2);
        close(p[0]);
        execv(nft, argv);
        printf("exec %s: %s\n", nft, strerror(errno));
        _exit(127);
    }
    close(p[1]);
    if (strncmp(line, "add rule", 8)) printf("-- nft %s\n", line);
    FILE *f = fdopen(p[0], "r");
    char l[1024];
    while (fgets(l, sizeof l, f))
        if (strspn(l, " \t\n") != strlen(l)) fputs(l, stdout);
    fclose(f);
    int st = 0;
    waitpid(c, &st, 0);
    if (!WIFEXITED(st) || WEXITSTATUS(st)) printf("-- exit %d\n", WIFEXITED(st) ? WEXITSTATUS(st) : 128 + WTERMSIG(st));
}

// eth0 の SLAAC の番地ができて DAD が終わるまで
static int wait_slaac(void) {
    for (int i = 0; i < 300; i++) {
        FILE *f = fopen("/proc/net/if_inet6", "r");
        char line[256];
        int ok = 0, tent = 0;
        while (f && fgets(line, sizeof line, f)) {
            unsigned idx, plen, scope, flags;
            char addr[40], name[32];
            if (sscanf(line, "%39s %x %x %x %x %31s", addr, &idx, &plen, &scope, &flags, name) == 6 && !strcmp(name, "eth0")) {
                if (scope != 0x20) ok = 1;
                if (flags & 0x40) tent = 1;
            }
        }
        if (f) fclose(f);
        if (ok && !tent) return 1;
        ms_sleep(100);
    }
    return 0;
}

static const char *en(int e) {
    switch (e) {
    case 0: return "ok";
    case EINVAL: return "EINVAL";
    case ENETUNREACH: return "ENETUNREACH";
    case EPERM: return "EPERM";
    default: return strerror(e);
    }
}

static void counters(const char *what) {
    ms_sleep(300);
    printf("== %s\n", what);
    nft_run("list chain ip6 h out");
}

// fd の IPV6_HOPOPTS を出す
static void show_opt(int fd, const char *what) {
    unsigned char b[64];
    socklen_t l = sizeof b;
    int r = getsockopt(fd, IPPROTO_IPV6, IPV6_HOPOPTS, b, &l);
    printf("getsockopt %s: %s len %u:", what, r ? en(errno) : "ok", r ? 0 : l);
    for (unsigned i = 0; !r && i < l; i++) printf(" %02x", b[i]);
    printf("\n");
}

static void set_opt(int fd, const void *v, int len) {
    int r = setsockopt(fd, IPPROTO_IPV6, IPV6_HOPOPTS, v, len);
    printf("setsockopt IPV6_HOPOPTS len %d: %s\n", len, r ? en(errno) : "ok");
}

// echo request を dst へ (scope は link-local と ff02:: のときの口)
static void echo(int fd, const char *dst, unsigned scope, int seq) {
    struct sockaddr_in6 d = {.sin6_family = AF_INET6, .sin6_scope_id = scope};
    inet_pton(AF_INET6, dst, &d.sin6_addr);
    unsigned char e[16] = {ICMP6_ECHO_REQUEST, 0, 0, 0, 0x48, 0x42, 0, (unsigned char)seq, 'h', 'b', 'h', '6', 0, 0, 0, 0};
    long r = sendto(fd, e, sizeof e, 0, (struct sockaddr *)&d, sizeof d);
    printf("echo %s seq %d: %s\n", dst, seq, r == sizeof e ? "sent" : en(errno));
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc > 1) nft = argv[1];
    // 手本の Linux は /nft (LINUX_FILES)、aios は /opt/c/bin/nft: あるほうを
    if (access(nft, X_OK) != 0) nft = access("/opt/c/bin/nft", X_OK) == 0 ? "/opt/c/bin/nft" : "/nft";
    if (!wait_slaac()) printf("no SLAAC address on eth0\n");
    nft_run("add table ip6 h");
    nft_run("add chain ip6 h out { type filter hook output priority 0 ; }");
    nft_run("add rule ip6 h out oifname eth0 ip6 nexthdr 0 counter");
    nft_run("add rule ip6 h out oifname eth0 icmpv6 type echo-request counter");
    nft_run("add rule ip6 h out oifname eth0 ip6 nexthdr 0 icmpv6 type echo-request counter");
    nft_run("add rule ip6 h out oifname eth0 ip6 nexthdr 0 @nh,336,32 0x1e02abcd counter");
    nft_run("add rule ip6 h out oifname eth0 ip6 daddr fec0::2 ip6 nexthdr 0 counter");
    nft_run("add rule ip6 h out oifname eth0 ip6 daddr 2001:db8::1 ip6 nexthdr 0 counter");
    nft_run("add rule ip6 h out oifname eth0 ip6 daddr ff02::1 ip6 nexthdr 0 counter");

    int fd = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    if (fd < 0) {
        printf("socket: %s\n", en(errno));
        return 1;
    }
    struct icmp6_filter flt;
    ICMP6_FILTER_SETBLOCKALL(&flt);
    setsockopt(fd, IPPROTO_ICMPV6, ICMP6_FILTER, &flt, sizeof flt);
    int eth0 = 2;
    show_opt(fd, "none");
    // 知らないオプション (0x1e: 上の 2 ビットが 00 なので、受けたものは読みとばす) と PadN
    unsigned char hbh[8] = {0, 0, 0x1e, 2, 0xab, 0xcd, 1, 0};
    // 長さのまちがい: 8 の倍数でない、頭の長さより短い
    set_opt(fd, hbh, 6);
    unsigned char bad[8] = {0, 1, 0x1e, 2, 0xab, 0xcd, 1, 0};
    set_opt(fd, bad, 8);
    set_opt(fd, hbh, 8);
    show_opt(fd, "set");
    echo(fd, "fec0::2", 0, 1);
    echo(fd, "2001:db8::1", 0, 2);
    echo(fd, "ff02::1", eth0, 3);
    echo(fd, "fe80::2", eth0, 4);
    counters("with hop-by-hop");
    // 外すと、もうつけない
    set_opt(fd, NULL, 0);
    show_opt(fd, "cleared");
    echo(fd, "fec0::2", 0, 5);
    echo(fd, "ff02::1", eth0, 6);
    counters("cleared");
    // 16 バイトのもの (PadN で埋める)
    unsigned char hbh16[16] = {0, 1, 0x1e, 2, 0xab, 0xcd, 1, 8, 0, 0, 0, 0, 0, 0, 0, 0};
    set_opt(fd, hbh16, 16);
    show_opt(fd, "16 bytes");
    echo(fd, "fec0::2", 0, 7);
    counters("16 bytes");
    close(fd);
    nft_run("delete table ip6 h");
    return 0;
}
