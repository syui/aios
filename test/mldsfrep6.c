// 送り元をしぼる組の MLDv2 の報告 (Linux の net/ipv6/mcast.c: ip6_mc_add_src / ip6_mc_del_src → sf_setstate →
// mld_send_cr と add_grec): 送り元が受けるようになれば ALLOW_NEW_SOURCES (5)、受けなくなれば BLOCK_OLD_SOURCES (6)、
// しぼりかたが変われば CHANGE_TO_EXCLUDE (4) / CHANGE_TO_INCLUDE (3) (送り元つき) を robustness (2) 回。新しい
// INCLUDE の組はしぼりかたの変わりを出さず (RFC 3810 の 6.1)、なくなった INCLUDE の組はのこりの送り元の BLOCK を出す。
// ff02::16 へ出る報告の、出る口、はじめの記録の種類、送り元の数、組とはじめの送り元 (の下の 32 ビット) を
// ファイアウォール (nftables の output の鎖の counter) で数える
// 出すだけのテスト: root で、手本の Linux は ip=dhcp の virtio-net と静的な nft
//   LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net mldsfrep6
//   aios の中で: sudo ./mldsfrep6 (nftables のパッケージがいる)
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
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
                if (scope != 0x20)
                    ok = 1;
                if (flags & 0x40)
                    tent = 1;
            }
        }
        if (f)
            fclose(f);
        if (ok && !tent)
            return 1;
        ms_sleep(100);
    }
    return 0;
}

static const char *opt_name(int opt) {
    switch (opt) {
    case IPV6_JOIN_GROUP: return "join";
    case IPV6_LEAVE_GROUP: return "leave";
    case MCAST_JOIN_SOURCE_GROUP: return "add source";
    case MCAST_LEAVE_SOURCE_GROUP: return "drop source";
    case MCAST_BLOCK_SOURCE: return "block";
    case MCAST_UNBLOCK_SOURCE: return "unblock";
    }
    return "?";
}

// 組 grp に口 ifindex で入る・出る (src が NULL なら ASM)、送り元を足す・外す
static void member(int s, int opt, const char *grp, const char *src, int ifindex) {
    int r;
    if (src) {
        struct group_source_req m;
        memset(&m, 0, sizeof m);
        m.gsr_interface = ifindex;
        struct sockaddr_in6 *g = (void *)&m.gsr_group, *a = (void *)&m.gsr_source;
        g->sin6_family = a->sin6_family = AF_INET6;
        inet_pton(AF_INET6, grp, &g->sin6_addr);
        inet_pton(AF_INET6, src, &a->sin6_addr);
        r = setsockopt(s, IPPROTO_IPV6, opt, &m, sizeof m);
    } else {
        struct ipv6_mreq m = {.ipv6mr_interface = ifindex};
        inet_pton(AF_INET6, grp, &m.ipv6mr_multiaddr);
        r = setsockopt(s, IPPROTO_IPV6, opt, &m, sizeof m);
    }
    printf("%s %s %s if%d: %s\n", opt_name(opt), grp, src ? src : "", ifindex, r ? strerror(errno) : "ok");
}

// MCAST_MSFILTER で送り元をまとめて決める (口は eth0)
static void msfilter(int s, const char *grp, int fmode, int n, const char **srcs) {
    static unsigned char b[144 + 128 * 4];
    memset(b, 0, sizeof b);
    struct group_filter *f = (struct group_filter *)b;
    f->gf_interface = 2;
    struct sockaddr_in6 *g = (void *)&f->gf_group;
    g->sin6_family = AF_INET6;
    inet_pton(AF_INET6, grp, &g->sin6_addr);
    f->gf_fmode = fmode;
    f->gf_numsrc = n;
    for (int i = 0; i < n; i++) {
        struct sockaddr_in6 *a = (void *)&f->gf_slist[i];
        a->sin6_family = AF_INET6;
        inet_pton(AF_INET6, srcs[i], &a->sin6_addr);
    }
    int r = setsockopt(s, IPPROTO_IPV6, MCAST_MSFILTER, f, GROUP_FILTER_SIZE(n));
    printf("msfilter %s %s %d: %s\n", grp, fmode == MCAST_INCLUDE ? "INCLUDE" : "EXCLUDE", n, r ? strerror(errno) : "ok");
}

// 報告が出おわるまで待って (robustness の 2 回目は 1 秒まで)、ここまでの数を出す
static void counters(const char *what) {
    ms_sleep(2500);
    printf("== %s\n", what);
    nft_run("list chain ip6 mld out");
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc > 1)
        nft = argv[1];
    // 手本の Linux は /nft (LINUX_FILES)、aios は /opt/c/bin/nft: あるほうを
    if (access(nft, X_OK) != 0)
        nft = access("/opt/c/bin/nft", X_OK) == 0 ? "/opt/c/bin/nft" : "/nft";
    if (access(nft, X_OK) != 0) {
        printf("mldsfrep6: no %s (skipped)\n", nft);
        return 0;
    }
    if (!wait_slaac()) {
        printf("no SLAAC address on eth0\n");
        return 1;
    }
    nft_run("add table ip6 mld");
    nft_run("add chain ip6 mld out { type filter hook output priority 0 ; }");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report oifname eth0 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report oifname lo counter");
    // はじめの記録の種類
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,64,8 3 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,64,8 4 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,64,8 5 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,64,8 6 counter");
    // 記録の数と、はじめの記録の送り元の数
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,48,16 1 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,48,16 2 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,80,16 0 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,80,16 1 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,80,16 2 counter");
    // はじめの記録の組とはじめの送り元 (下の 32 ビット)
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,192,32 0x00060001 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,192,32 0x00060002 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,192,32 0x00060003 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,320,32 0x00000002 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,320,32 0x00000003 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,320,32 0x00000004 counter");
    nft_run("add rule ip6 mld out icmpv6 type mld2-listener-report @th,320,32 0x00000009 counter");
    counters("baseline");

    // INCLUDE の組: 送り元を足す・外すたびに ALLOW / BLOCK (組ができたときの TO_IN はない)
    int s1 = socket(AF_INET6, SOCK_DGRAM, 0), s2 = socket(AF_INET6, SOCK_DGRAM, 0);
    member(s1, MCAST_JOIN_SOURCE_GROUP, "ff0e::6:1", "2001:db8::2", 2);
    counters("include ff0e::6:1 {::2}");
    member(s1, MCAST_JOIN_SOURCE_GROUP, "ff0e::6:1", "2001:db8::3", 2);
    counters("include add ::3");
    member(s1, MCAST_LEAVE_SOURCE_GROUP, "ff0e::6:1", "2001:db8::2", 2);
    counters("include drop ::2");
    // ほかのソケットが ASM で入ると EXCLUDE に (TO_EX、送り元なし)。出ると INCLUDE にもどる (TO_IN {::3})
    member(s2, IPV6_JOIN_GROUP, "ff0e::6:1", NULL, 2);
    counters("asm join: to exclude");
    close(s2);
    counters("asm closed: to include");
    // 組がなくなると、のこりの送り元の BLOCK
    close(s1);
    counters("include closed");

    // EXCLUDE の組: 組ができると TO_EX、しぼると BLOCK、しぼりをやめると ALLOW、なくなると TO_IN
    int s3 = socket(AF_INET6, SOCK_DGRAM, 0);
    member(s3, IPV6_JOIN_GROUP, "ff0e::6:2", NULL, 2);
    counters("exclude ff0e::6:2");
    member(s3, MCAST_BLOCK_SOURCE, "ff0e::6:2", "2001:db8::9", 2);
    counters("block ::9");
    member(s3, MCAST_UNBLOCK_SOURCE, "ff0e::6:2", "2001:db8::9", 2);
    counters("unblock ::9");
    member(s3, MCAST_BLOCK_SOURCE, "ff0e::6:2", "2001:db8::9", 2);
    counters("block ::9 again");
    close(s3);
    counters("exclude closed");

    // MCAST_MSFILTER: ASM の組を INCLUDE {::4, ::2} に (TO_IN と 2 つの送り元)、EXCLUDE {} にもどす (TO_EX)
    int s4 = socket(AF_INET6, SOCK_DGRAM, 0);
    member(s4, IPV6_JOIN_GROUP, "ff0e::6:3", NULL, 2);
    counters("exclude ff0e::6:3");
    const char *two[] = {"2001:db8::4", "2001:db8::2"};
    msfilter(s4, "ff0e::6:3", MCAST_INCLUDE, 2, two);
    counters("msfilter include {::4 ::2}");
    msfilter(s4, "ff0e::6:3", MCAST_EXCLUDE, 0, NULL);
    counters("msfilter exclude {}");
    msfilter(s4, "ff0e::6:3", MCAST_INCLUDE, 0, NULL);
    counters("msfilter include {}: leave");
    close(s4);
    counters("closed");

    // lo の組: 報告は lo にも出るか。入るのは 1 つずつ (2 つの setsockopt のあいだに報告が出るかは時しだいなので)、
    // 閉じると 2 つの組の記録が 1 つの報告に
    int s5 = socket(AF_INET6, SOCK_DGRAM, 0);
    member(s5, MCAST_JOIN_SOURCE_GROUP, "ff0e::6:1", "2001:db8::2", 1);
    counters("include on lo");
    member(s5, IPV6_JOIN_GROUP, "ff0e::6:2", NULL, 1);
    counters("exclude on lo");
    close(s5);
    counters("lo closed");
    nft_run("delete table ip6 mld");
    return 0;
}
