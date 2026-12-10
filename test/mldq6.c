// MLD の問い合わせへの答え (Linux の net/ipv6/mcast.c: __mld_query_work → mld_gq_start_work と igmp6_group_queried、
// mld_marksources、mld_send_report、MLDv1 のルーターがいるときの igmp6_join_group と igmp6_leave_group)。問い合わせは
// raw の ICMPv6 のソケット (root) で eth0 から ff02::1 (組あてのものは組) へ、IPV6_HOPOPTS の Router Alert (MLD) を
// つけて送り、IPV6_MULTICAST_LOOP で自分にも折りかえして読ませる (ip6_finish_output2: 送り元を受ける組あてのものだけ)。
// eth0 へ出る報告を、ファイアウォール (nftables の output の鎖の counter) で、ICMPv6 の種類、MLDv2 のはじめの記録の
// 種類、記録の数、送り元の数、組、はじめの送り元ごとに数える
// 出すだけのテスト: root で、手本の Linux は ip=dhcp の virtio-net と静的な nft
//   LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net mldq6
//   aios の中で: sudo ./mldq6 (nftables のパッケージがいる)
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
    char buf[512], *argv[48];
    int n = 0;
    snprintf(buf, sizeof buf, "%s", line);
    argv[n++] = (char *)nft;
    for (char *t = strtok(buf, " "); t && n < 47; t = strtok(NULL, " "))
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
    if (strncmp(line, "add rule", 8))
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
    case MCAST_JOIN_SOURCE_GROUP: return "add source";
    case MCAST_BLOCK_SOURCE: return "block";
    case MCAST_UNBLOCK_SOURCE: return "unblock";
    }
    return "?";
}

// 組 grp に eth0 で入る (src が NULL なら ASM)、送り元を足す・しぼる
static void member(int s, int opt, const char *grp, const char *src) {
    int r;
    if (src) {
        struct group_source_req m;
        memset(&m, 0, sizeof m);
        m.gsr_interface = 2;
        struct sockaddr_in6 *g = (void *)&m.gsr_group, *a = (void *)&m.gsr_source;
        g->sin6_family = a->sin6_family = AF_INET6;
        inet_pton(AF_INET6, grp, &g->sin6_addr);
        inet_pton(AF_INET6, src, &a->sin6_addr);
        r = setsockopt(s, IPPROTO_IPV6, opt, &m, sizeof m);
    } else {
        struct ipv6_mreq m = {.ipv6mr_interface = 2};
        inet_pton(AF_INET6, grp, &m.ipv6mr_multiaddr);
        r = setsockopt(s, IPPROTO_IPV6, opt, &m, sizeof m);
    }
    printf("%s %s %s: %s\n", opt_name(opt), grp, src ? src : "", r ? strerror(errno) : "ok");
}

static int raw = -1;

// hop-by-hop: Router Alert (5、長さ 2) の MLD (0) と PadN
static void router_alert(int on) {
    unsigned char h[8] = {0, 0, 5, 2, 0, 0, 1, 0};
    int r = setsockopt(raw, IPPROTO_IPV6, IPV6_HOPOPTS, on ? h : NULL, on ? sizeof h : 0);
    printf("router alert %s: %s\n", on ? "on" : "off", r ? strerror(errno) : "ok");
}

static void mc_hops(int v) {
    int r = setsockopt(raw, IPPROTO_IPV6, IPV6_MULTICAST_HOPS, &v, sizeof v);
    printf("multicast hops %d: %s\n", v, r ? strerror(errno) : "ok");
}

// 問い合わせを dst へ送る。len 24 は MLDv1、28 からは MLDv2 (QRV、QQIC、送り元)。mrc は Maximum Response Code (ミリ秒)
static void query(const char *what, const char *dst, const char *grp, int mrc, int len, int qrv, int qqic, int n, const char **srcs) {
    unsigned char q[256];
    memset(q, 0, sizeof q);
    q[0] = 130;
    q[4] = mrc >> 8;
    q[5] = mrc & 0xff;
    if (grp)
        inet_pton(AF_INET6, grp, q + 8);
    if (len > 24) {
        q[24] = qrv & 7;
        q[25] = qqic;
        q[26] = n >> 8;
        q[27] = n & 0xff;
        for (int i = 0; i < n; i++)
            inet_pton(AF_INET6, srcs[i], q + 28 + 16 * i);
    }
    struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_scope_id = 2};
    inet_pton(AF_INET6, dst, &a.sin6_addr);
    ssize_t r = sendto(raw, q, len, 0, (struct sockaddr *)&a, sizeof a);
    printf("query %s: %s\n", what, r == len ? "ok" : strerror(errno));
}

// MLDv2 の問い合わせ (Maximum Response Code 1000: 1 秒まで、QQIC 125)
static void query2(const char *what, const char *dst, const char *grp, int qrv, int n, const char **srcs) {
    query(what, dst, grp, 1000, 28 + 16 * n, qrv, 125, n, srcs);
}

// /proc/net/igmp6 の eth0 のところ (タイマーののこりは毎回ちがうので、flags の MAF_TIMER_RUNNING だけ)
static void proc_igmp6(void) {
    FILE *f = fopen("/proc/net/igmp6", "r");
    if (!f) {
        printf("/proc/net/igmp6: %s\n", strerror(errno));
        return;
    }
    char l[256];
    while (fgets(l, sizeof l, f)) {
        int idx;
        char name[32], addr[40];
        unsigned users, flags;
        long timer;
        if (sscanf(l, "%d %31s %39s %u %x %ld", &idx, name, addr, &users, &flags, &timer) == 6 && !strcmp(name, "eth0"))
            printf("igmp6: %s users %u flags %02X\n", addr, users, flags);
    }
    fclose(f);
}

// 報告が出おわるまで ms 待って、ここまでの数を出す
static void counters(const char *what, int ms) {
    ms_sleep(ms);
    printf("== %s\n", what);
    nft_run("list chain ip6 q out");
}

static void rule(const char *match) {
    char b[256];
    snprintf(b, sizeof b, "add rule ip6 q out oifname eth0 icmpv6 type %s counter", match);
    nft_run(b);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc > 1)
        nft = argv[1];
    // 手本の Linux は /nft (LINUX_FILES)、aios は /opt/c/bin/nft: あるほうを
    if (access(nft, X_OK) != 0)
        nft = access("/opt/c/bin/nft", X_OK) == 0 ? "/opt/c/bin/nft" : "/nft";
    if (access(nft, X_OK) != 0) {
        printf("mldq6: no %s (skipped)\n", nft);
        return 0;
    }
    if (!wait_slaac()) {
        printf("no SLAAC address on eth0\n");
        return 1;
    }
    raw = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    if (raw < 0) {
        printf("raw icmpv6 socket: %s\n", strerror(errno));
        return 1;
    }
    int ifi = 2;
    int r = setsockopt(raw, IPPROTO_IPV6, IPV6_MULTICAST_IF, &ifi, sizeof ifi);
    printf("raw icmpv6 socket: multicast if eth0: %s\n", r ? strerror(errno) : "ok");
    router_alert(1);

    nft_run("add table ip6 q");
    nft_run("add chain ip6 q out { type filter hook output priority 0 ; }");
    // ICMPv6 の種類: 問い合わせ (自分で送ったもの)、MLDv2 の報告、MLDv1 の報告、離れる知らせ
    rule("130");
    rule("143");
    rule("131");
    rule("132");
    // MLDv2: はじめの記録の種類 (IS_IN、IS_EX、TO_IN、TO_EX)、記録の数、はじめの記録の送り元の数
    rule("143 @th,64,8 1");
    rule("143 @th,64,8 2");
    rule("143 @th,64,8 3");
    rule("143 @th,64,8 4");
    rule("143 @th,48,16 1");
    rule("143 @th,48,16 2");
    rule("143 @th,48,16 3");
    rule("143 @th,48,16 4");
    rule("143 @th,80,16 0");
    rule("143 @th,80,16 1");
    rule("143 @th,80,16 2");
    // MLDv2: はじめの記録の組 (下の 32 ビット。solicited-node は ff02::1:ff00:0/104 の 1 のところ) とはじめの送り元
    rule("143 @th,192,32 0x00070001");
    rule("143 @th,192,32 0x00070002");
    rule("143 @th,192,32 0x00070003");
    rule("143 @th,192,32 0x00070004");
    rule("143 @th,160,32 0x00000001");
    rule("143 @th,320,32 0x00000001");
    rule("143 @th,320,32 0x00000002");
    rule("143 @th,320,32 0x00000005");
    // MLDv1: 報告の組 (組あて) と離れる知らせ (ff02::2 へ)
    rule("131 @th,160,32 0x00070001");
    rule("131 @th,160,32 0x00070002");
    rule("131 @th,160,32 0x00070003");
    rule("131 @th,160,32 0x00070005");
    rule("131 ip6 daddr ff02::7:5");
    rule("132 ip6 daddr ff02::2");
    rule("132 @th,160,32 0x00070001");
    rule("132 @th,160,32 0x00070005");

    // 組: ASM (EXCLUDE {})、INCLUDE {::1 ::2}、EXCLUDE {::5}
    int s1 = socket(AF_INET6, SOCK_DGRAM, 0), s2 = socket(AF_INET6, SOCK_DGRAM, 0), s3 = socket(AF_INET6, SOCK_DGRAM, 0);
    member(s1, IPV6_JOIN_GROUP, "ff02::7:1", NULL);
    member(s2, MCAST_JOIN_SOURCE_GROUP, "ff02::7:2", "2001:db8::1");
    member(s2, MCAST_JOIN_SOURCE_GROUP, "ff02::7:2", "2001:db8::2");
    member(s3, IPV6_JOIN_GROUP, "ff02::7:3", NULL);
    member(s3, MCAST_BLOCK_SOURCE, "ff02::7:3", "2001:db8::5");
    counters("joined", 2500);
    proc_igmp6();

    // 組みなへの問い合わせ: 1 つの報告に組みな (solicited-node も) の IS_EX / IS_IN (ff02::1 はのぞく)
    query2("general", "ff02::1", NULL, 2, 0, NULL);
    counters("general query", 1500);
    proc_igmp6();
    // 組への問い合わせ (組あて): その組だけ。答えた組は MAF_LAST_REPORTER
    query2("group ff02::7:1", "ff02::7:1", "ff02::7:1", 2, 0, NULL);
    counters("group query ff02::7:1", 1500);
    proc_igmp6();
    // 組と送り元への問い合わせ: INCLUDE の組はたずねた送り元のうち受けるものだけ (INCLUDE の組あてのものは送り元の
    // link-local を受けないので折りかえさない: ff02::1 へ送る)
    const char *s13[] = {"2001:db8::1", "2001:db8::3"};
    query2("ff02::7:2 {::1 ::3}", "ff02::1", "ff02::7:2", 2, 2, s13);
    counters("source query ff02::7:2 {::1 ::3}", 1500);
    query2("ff02::7:2 {::1 ::3} to the group", "ff02::7:2", "ff02::7:2", 2, 2, s13);
    counters("source query to the include group: not looped back", 1500);
    // 受ける送り元がなければ答えない
    const char *s3only[] = {"2001:db8::3"};
    query2("ff02::7:2 {::3}", "ff02::1", "ff02::7:2", 2, 1, s3only);
    counters("source query ff02::7:2 {::3}", 1500);
    // EXCLUDE の組: たずねた送り元がみなしぼられていれば答えず、ほかがあれば IS_EX と送り元みな
    const char *s5only[] = {"2001:db8::5"};
    query2("ff02::7:3 {::5}", "ff02::7:3", "ff02::7:3", 2, 1, s5only);
    counters("source query ff02::7:3 {::5}", 1500);
    const char *s56[] = {"2001:db8::5", "2001:db8::6"};
    query2("ff02::7:3 {::5 ::6}", "ff02::7:3", "ff02::7:3", 2, 2, s56);
    counters("source query ff02::7:3 {::5 ::6}", 1500);
    const char *s7[] = {"2001:db8::7"};
    query2("ff02::7:1 {::7}", "ff02::7:1", "ff02::7:1", 2, 1, s7);
    counters("source query ff02::7:1 {::7}", 1500);
    // 捨てるもの: 組みなへのものに送り元、入っていない組あて、Router Alert なし、hop limit 2、長さ 26
    query2("general with a source", "ff02::1", NULL, 2, 1, s7);
    query2("group ff02::7:9", "ff02::7:9", "ff02::7:9", 2, 0, NULL);
    router_alert(0);
    query2("general without router alert", "ff02::1", NULL, 2, 0, NULL);
    router_alert(1);
    mc_hops(2);
    query2("general with hop limit 2", "ff02::1", NULL, 2, 0, NULL);
    mc_hops(1);
    query("general of 26 bytes", "ff02::1", NULL, 1000, 26, 2, 125, 0, NULL);
    counters("bad and unjoined queries", 1500);
    // 答える前に組への問い合わせが来れば、送り元の問い合わせは組の問い合わせに (MAF_GSQUERY を消す)
    const char *s1only[] = {"2001:db8::1"};
    query2("ff02::7:2 {::1}", "ff02::1", "ff02::7:2", 2, 1, s1only);
    query2("group ff02::7:2", "ff02::1", "ff02::7:2", 2, 0, NULL);
    counters("source then group query ff02::7:2", 1500);
    query2("group ff02::7:2", "ff02::1", "ff02::7:2", 2, 0, NULL);
    query2("ff02::7:2 {::1}", "ff02::1", "ff02::7:2", 2, 1, s1only);
    counters("group then source query ff02::7:2", 1500);
    proc_igmp6();

    // QRV 3 の問い合わせのあとは、組ができる・なくなるときの報告が 3 回
    query2("general qrv 3", "ff02::1", NULL, 3, 0, NULL);
    counters("general query qrv 3", 1500);
    int s4 = socket(AF_INET6, SOCK_DGRAM, 0);
    member(s4, IPV6_JOIN_GROUP, "ff02::7:4", NULL);
    counters("join ff02::7:4 with qrv 3", 4000);
    close(s4);
    counters("leave ff02::7:4 with qrv 3", 4000);
    // QRV 0 ならそのまま (3)
    query2("general qrv 0", "ff02::1", NULL, 0, 0, NULL);
    counters("general query qrv 0", 1500);
    s4 = socket(AF_INET6, SOCK_DGRAM, 0);
    member(s4, IPV6_JOIN_GROUP, "ff02::7:4", NULL);
    counters("join ff02::7:4 after qrv 0", 4000);
    close(s4);
    counters("leave ff02::7:4 after qrv 0", 4000);
    // QRV 1 は 2 に
    query2("general qrv 1", "ff02::1", NULL, 1, 0, NULL);
    counters("general query qrv 1", 1500);
    s4 = socket(AF_INET6, SOCK_DGRAM, 0);
    member(s4, IPV6_JOIN_GROUP, "ff02::7:4", NULL);
    counters("join ff02::7:4 after qrv 1", 4000);
    close(s4);
    counters("leave ff02::7:4 after qrv 1", 4000);
    // QQIC 15 秒と QRI 1 秒: MLDv1 のルーターがいるとみなすのは QRV * QI + QRI の 31 秒に
    query("general qrv 2 qqic 15", "ff02::1", NULL, 1000, 28, 2, 15, 0, NULL);
    counters("general query qrv 2 qqic 15", 1500);

    // MLDv1 のルーター (24 バイト) の組への問い合わせ: その組の MLDv1 の報告 (組あて)
    query("v1 group ff02::7:1", "ff02::7:1", "ff02::7:1", 1000, 24, 0, 0, 0, NULL);
    counters("v1 group query ff02::7:1", 1500);
    proc_igmp6();
    // MLDv1 のあいだに入ると、すぐに MLDv1 の報告と、10 秒までにもう 1 度。出ると (最後に報告したので) 離れる知らせ
    int s5 = socket(AF_INET6, SOCK_DGRAM, 0);
    member(s5, IPV6_JOIN_GROUP, "ff02::7:5", NULL);
    counters("v1: join ff02::7:5", 10500);
    proc_igmp6();
    close(s5);
    counters("v1: leave ff02::7:5", 1000);
    // MLDv1 のあいだは送り元を変えても報告しない。MLDv2 の送り元の問い合わせは組の問い合わせとして MLDv1 で答える
    member(s3, MCAST_UNBLOCK_SOURCE, "ff02::7:3", "2001:db8::5");
    counters("v1: unblock ::5", 2500);
    query2("ff02::7:2 {::3} under v1", "ff02::1", "ff02::7:2", 2, 1, s3only);
    counters("v1: source query ff02::7:2 {::3}", 1500);
    proc_igmp6();
    // 最後に報告した組から出ると離れる知らせ
    close(s1);
    counters("v1: leave ff02::7:1", 1000);
    proc_igmp6();
    // 31 秒すぎれば MLDv2 にもどる: 組ができると TO_EX、なくなると TO_IN
    ms_sleep(14000);
    s4 = socket(AF_INET6, SOCK_DGRAM, 0);
    member(s4, IPV6_JOIN_GROUP, "ff02::7:4", NULL);
    counters("v2 again: join ff02::7:4", 2500);
    close(s4);
    counters("v2 again: leave ff02::7:4", 2500);
    query2("general", "ff02::1", NULL, 2, 0, NULL);
    counters("general query", 1500);
    close(s2);
    close(s3);
    counters("closed", 2500);
    close(raw);
    nft_run("delete table ip6 q");
    return 0;
}
