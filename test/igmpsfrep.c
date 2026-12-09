// 送り元をしぼる組の IGMPv3 の報告 (Linux の net/ipv4/igmp.c: ip_mc_add_src / ip_mc_del_src → sf_setstate →
// igmpv3_send_cr と add_grec): 送り元が受けるようになれば ALLOW_NEW_SOURCES (5)、受けなくなれば BLOCK_OLD_SOURCES (6)、
// しぼりかたが変われば CHANGE_TO_EXCLUDE (4) / CHANGE_TO_INCLUDE (3) (送り元つき) を robustness (2) 回。新しい
// INCLUDE の組はしぼりかたの変わりを出さず (RFC 3376 の 5.1)、なくなった INCLUDE の組はのこりの送り元の BLOCK を出す。
// eth0 へ出る報告の、はじめの記録の種類、送り元の数、はじめの送り元をファイアウォール (nftables の output の鎖の
// counter) で数える
// 出すだけのテスト: root で、手本の Linux は ip=dhcp の virtio-net と静的な nft
//   LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net igmpsfrep
//   aios の中で: sudo ./igmpsfrep (nftables のパッケージがいる)
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <net/if.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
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
    char buf[512], *argv[32];
    int n = 0;
    snprintf(buf, sizeof buf, "%s", line);
    argv[n++] = (char *)nft;
    for (char *t = strtok(buf, " "); t && n < 31; t = strtok(NULL, " "))
        argv[n++] = t;
    argv[n] = NULL;
    int p[2];
    if (pipe(p) < 0)
        return;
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
    printf("-- nft %s\n", line);
    FILE *f = fdopen(p[0], "r");
    char l[1024];
    while (fgets(l, sizeof l, f))
        if (strspn(l, " \t\n") != strlen(l))
            fputs(l, stdout);
    fclose(f);
    int st = 0;
    waitpid(c, &st, 0);
    if (!WIFEXITED(st) || WEXITSTATUS(st))
        printf("-- exit %d\n", WIFEXITED(st) ? WEXITSTATUS(st) : 128 + WTERMSIG(st));
}

// eth0 の IPv4 の番地 (DHCP) ができるまで
static int wait_addr(void) {
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    for (int i = 0; i < 300; i++) {
        struct ifreq r;
        memset(&r, 0, sizeof r);
        strcpy(r.ifr_name, "eth0");
        if (!ioctl(s, SIOCGIFADDR, &r) && ((struct sockaddr_in *)&r.ifr_addr)->sin_addr.s_addr) {
            close(s);
            return 1;
        }
        ms_sleep(100);
    }
    close(s);
    return 0;
}

static const char *opt_name(int opt) {
    switch (opt) {
    case IP_ADD_MEMBERSHIP: return "join";
    case IP_DROP_MEMBERSHIP: return "leave";
    case IP_ADD_SOURCE_MEMBERSHIP: return "add source";
    case IP_DROP_SOURCE_MEMBERSHIP: return "drop source";
    case IP_BLOCK_SOURCE: return "block";
    case IP_UNBLOCK_SOURCE: return "unblock";
    }
    return "?";
}

// 組 grp (口は eth0 の番地) に入る・出る (src が NULL なら ASM)、送り元を足す・外す
static void member(int s, int opt, const char *grp, const char *src) {
    int r;
    if (src) {
        struct ip_mreq_source m;
        memset(&m, 0, sizeof m);
        inet_pton(AF_INET, grp, &m.imr_multiaddr);
        inet_pton(AF_INET, "10.0.2.15", &m.imr_interface);
        inet_pton(AF_INET, src, &m.imr_sourceaddr);
        r = setsockopt(s, IPPROTO_IP, opt, &m, sizeof m);
    } else {
        struct ip_mreqn m = {.imr_ifindex = 2};
        inet_pton(AF_INET, grp, &m.imr_multiaddr);
        r = setsockopt(s, IPPROTO_IP, opt, &m, sizeof m);
    }
    printf("%s %s %s: %s\n", opt_name(opt), grp, src ? src : "", r ? strerror(errno) : "ok");
}

// IP_MSFILTER で送り元をまとめて決める (口は eth0 の番地)
static void msfilter(int s, const char *grp, int fmode, int n, const char **srcs) {
    char buf[64];
    struct ip_msfilter *f = (struct ip_msfilter *)buf;
    memset(buf, 0, sizeof buf);
    inet_pton(AF_INET, grp, &f->imsf_multiaddr);
    inet_pton(AF_INET, "10.0.2.15", &f->imsf_interface);
    f->imsf_fmode = fmode;
    f->imsf_numsrc = n;
    for (int i = 0; i < n; i++)
        inet_pton(AF_INET, srcs[i], &f->imsf_slist[i]);
    int r = setsockopt(s, IPPROTO_IP, IP_MSFILTER, f, IP_MSFILTER_SIZE(n));
    printf("msfilter %s %s %d: %s\n", grp, fmode == MCAST_INCLUDE ? "INCLUDE" : "EXCLUDE", n, r ? strerror(errno) : "ok");
}

// 報告が出おわるまで待って (robustness の 2 回目は 1 秒まで、3 回目のタイマーはなにも出さない)、ここまでの数を出す
static void counters(const char *what) {
    ms_sleep(2500);
    printf("== %s\n", what);
    nft_run("list chain ip mc out");
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc > 1)
        nft = argv[1];
    // 手本の Linux は /nft (LINUX_FILES)、aios は /opt/c/bin/nft: あるほうを
    if (access(nft, X_OK) != 0)
        nft = access("/opt/c/bin/nft", X_OK) == 0 ? "/opt/c/bin/nft" : "/nft";
    if (access(nft, X_OK) != 0) {
        printf("igmpsfrep: no %s (skipped)\n", nft);
        return 0;
    }
    if (!wait_addr()) {
        printf("no IPv4 address on eth0\n");
        return 1;
    }
    nft_run("add table ip mc");
    nft_run("add chain ip mc out { type filter hook output priority 0 ; }");
    nft_run("add rule ip mc out ip protocol igmp oifname eth0 counter");
    // はじめの記録の種類
    nft_run("add rule ip mc out ip protocol igmp @th,64,8 3 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,64,8 4 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,64,8 5 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,64,8 6 counter");
    // 記録の数と、はじめの記録の送り元の数
    nft_run("add rule ip mc out ip protocol igmp @th,48,16 1 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,48,16 2 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,80,16 0 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,80,16 1 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,80,16 2 counter");
    // はじめの記録の組とはじめの送り元
    nft_run("add rule ip mc out ip protocol igmp @th,96,32 0xef020001 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,96,32 0xef020002 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,96,32 0xef020003 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,128,32 0x0a000202 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,128,32 0x0a000203 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,128,32 0x0a000204 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,128,32 0x0a000209 counter");
    counters("baseline");

    // INCLUDE の組: 送り元を足す・外すたびに ALLOW / BLOCK (組ができたときの TO_IN はない)
    int s1 = socket(AF_INET, SOCK_DGRAM, 0), s2 = socket(AF_INET, SOCK_DGRAM, 0);
    member(s1, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.1", "10.0.2.2");
    counters("include 239.2.0.1 {.2}");
    member(s1, IP_ADD_SOURCE_MEMBERSHIP, "239.2.0.1", "10.0.2.3");
    counters("include add .3");
    member(s1, IP_DROP_SOURCE_MEMBERSHIP, "239.2.0.1", "10.0.2.2");
    counters("include drop .2");
    // ほかのソケットが ASM で入ると EXCLUDE に (TO_EX、送り元なし)。出ると INCLUDE にもどる (TO_IN {.3})
    member(s2, IP_ADD_MEMBERSHIP, "239.2.0.1", NULL);
    counters("asm join: to exclude");
    close(s2);
    counters("asm closed: to include");
    // 組がなくなると、のこりの送り元の BLOCK
    close(s1);
    counters("include closed");

    // EXCLUDE の組: 組ができると TO_EX、しぼると BLOCK、しぼりをやめると ALLOW、なくなると TO_IN
    int s3 = socket(AF_INET, SOCK_DGRAM, 0);
    member(s3, IP_ADD_MEMBERSHIP, "239.2.0.2", NULL);
    counters("exclude 239.2.0.2");
    member(s3, IP_BLOCK_SOURCE, "239.2.0.2", "10.0.2.9");
    counters("block .9");
    member(s3, IP_UNBLOCK_SOURCE, "239.2.0.2", "10.0.2.9");
    counters("unblock .9");
    member(s3, IP_BLOCK_SOURCE, "239.2.0.2", "10.0.2.9");
    counters("block .9 again");
    close(s3);
    counters("exclude closed");

    // IP_MSFILTER: ASM の組を INCLUDE {.4, .2} に (TO_IN と 2 つの送り元)、EXCLUDE {} にもどす (TO_EX)
    int s4 = socket(AF_INET, SOCK_DGRAM, 0);
    member(s4, IP_ADD_MEMBERSHIP, "239.2.0.3", NULL);
    counters("exclude 239.2.0.3");
    const char *two[] = {"10.0.2.4", "10.0.2.2"};
    msfilter(s4, "239.2.0.3", MCAST_INCLUDE, 2, two);
    counters("msfilter include {.4 .2}");
    msfilter(s4, "239.2.0.3", MCAST_EXCLUDE, 0, NULL);
    counters("msfilter exclude {}");
    msfilter(s4, "239.2.0.3", MCAST_INCLUDE, 0, NULL);
    counters("msfilter include {}: leave");
    close(s4);
    counters("closed");
    nft_run("delete table ip mc");
    return 0;
}
