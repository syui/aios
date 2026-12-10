// IGMP の問い合わせへの答え (Linux の net/ipv4/igmp.c: igmp_heard_query → igmp_gq_start_timer と igmp_mod_timer、
// igmp_marksources、igmpv3_send_report、v1 / v2 のルーターがいるときの igmp_send_report と離れるとき)。問い合わせは
// raw の IGMP のソケット (root) で eth0 から 224.0.0.1 (組あてのものは組) へ送り、IP_MULTICAST_LOOP で自分にも
// 折りかえして igmp_rcv に読ませる (ip_mc_output)。eth0 へ出る報告を、ファイアウォール (nftables の output の鎖の
// counter) で、IGMP の種類、v3 のはじめの記録の種類、記録の数、送り元の数、組、はじめの送り元ごとに数える
// 出すだけのテスト: root で、手本の Linux は ip=dhcp の virtio-net と静的な nft
//   LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net igmpq
//   aios の中で: sudo ./igmpq (nftables のパッケージがいる)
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
    case IP_BLOCK_SOURCE: return "block";
    case IP_UNBLOCK_SOURCE: return "unblock";
    }
    return "?";
}

// 組 grp (口は eth0) に入る・出る (src が NULL なら ASM)、送り元を足す・しぼる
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

static unsigned short csum(const unsigned char *b, int n) {
    unsigned long s = 0;
    for (int i = 0; i + 1 < n; i += 2)
        s += (b[i] << 8) | b[i + 1];
    if (n & 1)
        s += b[n - 1] << 8;
    while (s >> 16)
        s = (s & 0xffff) + (s >> 16);
    return ~s & 0xffff;
}

static int raw = -1;

// 問い合わせを dst へ送る。len 8 は v1 / v2 (code 0 が v1)、12 からは v3 (QRV、QQIC、送り元)
static void query(const char *what, const char *dst, const char *grp, int code, int len, int qrv, int qqic, int n, const char **srcs) {
    unsigned char q[64];
    memset(q, 0, sizeof q);
    q[0] = 0x11;
    q[1] = code;
    if (grp)
        inet_pton(AF_INET, grp, q + 4);
    if (len > 8) {
        q[8] = qrv & 7;
        q[9] = qqic;
        q[10] = n >> 8;
        q[11] = n & 0xff;
        for (int i = 0; i < n; i++)
            inet_pton(AF_INET, srcs[i], q + 12 + 4 * i);
    }
    unsigned short c = csum(q, len);
    q[2] = c >> 8;
    q[3] = c & 0xff;
    struct sockaddr_in a = {.sin_family = AF_INET};
    inet_pton(AF_INET, dst, &a.sin_addr);
    ssize_t r = sendto(raw, q, len, 0, (struct sockaddr *)&a, sizeof a);
    printf("query %s: %s\n", what, r == len ? "ok" : strerror(errno));
}

// v3 の問い合わせ (Max Resp Code 10: 1 秒まで)
static void query3(const char *what, const char *dst, const char *grp, int qrv, int n, const char **srcs) {
    query(what, dst, grp, 10, 12 + 4 * n, qrv, 125, n, srcs);
}

// /proc/net/igmp の eth0 のところ (タイマーののこりは毎回ちがうので、動いているかだけ)
static void proc_igmp(void) {
    FILE *f = fopen("/proc/net/igmp", "r");
    if (!f) {
        printf("/proc/net/igmp: %s\n", strerror(errno));
        return;
    }
    char l[256];
    int eth = 0;
    while (fgets(l, sizeof l, f)) {
        if (l[0] != '\t') {
            eth = !strncmp(l, "2\teth0", 6);
            if (eth)
                printf("igmp: %s", l);
            continue;
        }
        unsigned g, users, tm, rep;
        unsigned long left;
        if (eth && sscanf(l, " %x %u %u:%lx %u", &g, &users, &tm, &left, &rep) == 5)
            printf("igmp:   %08X users %u timer %u reporter %u\n", g, users, tm, rep);
    }
    fclose(f);
}

// 報告が出おわるまで ms 待って、ここまでの数を出す
static void counters(const char *what, int ms) {
    ms_sleep(ms);
    printf("== %s\n", what);
    nft_run("list chain ip q out");
}

static void rule(const char *match) {
    char b[256];
    snprintf(b, sizeof b, "add rule ip q out ip protocol igmp oifname eth0 %s counter", match);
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
        printf("igmpq: no %s (skipped)\n", nft);
        return 0;
    }
    if (!wait_addr()) {
        printf("no IPv4 address on eth0\n");
        return 1;
    }
    raw = socket(AF_INET, SOCK_RAW, IPPROTO_IGMP);
    if (raw < 0) {
        printf("raw igmp socket: %s\n", strerror(errno));
        return 1;
    }
    struct ip_mreqn mi = {.imr_ifindex = 2};
    int r = setsockopt(raw, IPPROTO_IP, IP_MULTICAST_IF, &mi, sizeof mi);
    printf("raw igmp socket: multicast if eth0: %s\n", r ? strerror(errno) : "ok");

    nft_run("add table ip q");
    nft_run("add chain ip q out { type filter hook output priority 0 ; }");
    // IGMP の種類: 問い合わせ (自分で送ったもの)、v3 の報告、v2 の報告、v1 の報告、v2 の離れる知らせ
    rule("@th,0,8 0x11");
    rule("@th,0,8 0x22");
    rule("@th,0,8 0x16");
    rule("@th,0,8 0x12");
    rule("@th,0,8 0x17");
    // v3: はじめの記録の種類 (IS_IN、IS_EX、TO_IN、TO_EX)、記録の数、はじめの記録の送り元の数
    rule("@th,0,8 0x22 @th,64,8 1");
    rule("@th,0,8 0x22 @th,64,8 2");
    rule("@th,0,8 0x22 @th,64,8 3");
    rule("@th,0,8 0x22 @th,64,8 4");
    rule("@th,0,8 0x22 @th,48,16 1");
    rule("@th,0,8 0x22 @th,48,16 2");
    rule("@th,0,8 0x22 @th,48,16 3");
    rule("@th,0,8 0x22 @th,80,16 0");
    rule("@th,0,8 0x22 @th,80,16 1");
    rule("@th,0,8 0x22 @th,80,16 2");
    // v3: はじめの記録の組とはじめの送り元
    rule("@th,0,8 0x22 @th,96,32 0xef030001");
    rule("@th,0,8 0x22 @th,96,32 0xef030002");
    rule("@th,0,8 0x22 @th,96,32 0xef030003");
    rule("@th,0,8 0x22 @th,96,32 0xef030004");
    rule("@th,0,8 0x22 @th,128,32 0x0a000001");
    rule("@th,0,8 0x22 @th,128,32 0x0a000002");
    rule("@th,0,8 0x22 @th,128,32 0x0a000005");
    // v1 / v2: 組 (離れる知らせは 224.0.0.2 へ)
    rule("@th,0,8 != 0x22 @th,32,32 0xef030001");
    rule("@th,0,8 != 0x22 @th,32,32 0xef030002");
    rule("@th,0,8 != 0x22 @th,32,32 0xef030003");
    rule("@th,0,8 != 0x22 @th,32,32 0xef030005");
    rule("@th,0,8 0x17 ip daddr 224.0.0.2");

    // 組: ASM (EXCLUDE {})、INCLUDE {.1 .2}、EXCLUDE {.5}
    int s1 = socket(AF_INET, SOCK_DGRAM, 0), s2 = socket(AF_INET, SOCK_DGRAM, 0), s3 = socket(AF_INET, SOCK_DGRAM, 0);
    member(s1, IP_ADD_MEMBERSHIP, "239.3.0.1", NULL);
    member(s2, IP_ADD_SOURCE_MEMBERSHIP, "239.3.0.2", "10.0.0.1");
    member(s2, IP_ADD_SOURCE_MEMBERSHIP, "239.3.0.2", "10.0.0.2");
    member(s3, IP_ADD_MEMBERSHIP, "239.3.0.3", NULL);
    member(s3, IP_BLOCK_SOURCE, "239.3.0.3", "10.0.0.5");
    counters("joined", 2500);
    proc_igmp();

    // 組みなへの問い合わせ: 1 つの報告に組みなの IS_EX / IS_IN (224.0.0.1 はのぞく)
    query3("general", "224.0.0.1", NULL, 2, 0, NULL);
    counters("general query", 1500);
    proc_igmp();
    // 組への問い合わせ (組あて): その組だけ
    query3("group 239.3.0.1", "239.3.0.1", "239.3.0.1", 2, 0, NULL);
    counters("group query 239.3.0.1", 1500);
    proc_igmp();
    // 組と送り元への問い合わせ: INCLUDE の組はたずねた送り元のうち受けるものだけ
    const char *s13[] = {"10.0.0.1", "10.0.0.3"};
    query3("239.3.0.2 {.1 .3}", "239.3.0.2", "239.3.0.2", 2, 2, s13);
    counters("source query 239.3.0.2 {.1 .3}", 1500);
    // 受ける送り元がなければ答えない
    const char *s3only[] = {"10.0.0.3"};
    query3("239.3.0.2 {.3}", "239.3.0.2", "239.3.0.2", 2, 1, s3only);
    counters("source query 239.3.0.2 {.3}", 1500);
    // EXCLUDE の組: たずねた送り元がみなしぼられていれば答えず、ほかがあれば IS_EX と送り元みな
    const char *s5only[] = {"10.0.0.5"};
    query3("239.3.0.3 {.5}", "239.3.0.3", "239.3.0.3", 2, 1, s5only);
    counters("source query 239.3.0.3 {.5}", 1500);
    const char *s56[] = {"10.0.0.5", "10.0.0.6"};
    query3("239.3.0.3 {.5 .6}", "239.3.0.3", "239.3.0.3", 2, 2, s56);
    counters("source query 239.3.0.3 {.5 .6}", 1500);
    const char *s7[] = {"10.0.0.7"};
    query3("239.3.0.1 {.7}", "239.3.0.1", "239.3.0.1", 2, 1, s7);
    counters("source query 239.3.0.1 {.7}", 1500);
    // 組みなへの問い合わせに送り元があれば捨てる。入っていない組へのものは届かない
    query3("general with a source", "224.0.0.1", NULL, 2, 1, s7);
    query3("group 239.3.0.9", "239.3.0.9", "239.3.0.9", 2, 0, NULL);
    counters("bad and unjoined queries", 1500);
    // 答える前に組への問い合わせが来れば、送り元の問い合わせは組の問い合わせに (gsquery を消す)
    const char *s1only[] = {"10.0.0.1"};
    query3("239.3.0.2 {.1}", "239.3.0.2", "239.3.0.2", 2, 1, s1only);
    query3("group 239.3.0.2", "239.3.0.2", "239.3.0.2", 2, 0, NULL);
    counters("source then group query 239.3.0.2", 1500);
    query3("group 239.3.0.2", "239.3.0.2", "239.3.0.2", 2, 0, NULL);
    query3("239.3.0.2 {.1}", "239.3.0.2", "239.3.0.2", 2, 1, s1only);
    counters("group then source query 239.3.0.2", 1500);
    proc_igmp();

    // QRV 3 の問い合わせのあとは、組ができる・なくなるときの報告が 3 回
    query3("general qrv 3", "224.0.0.1", NULL, 3, 0, NULL);
    counters("general query qrv 3", 1500);
    int s4 = socket(AF_INET, SOCK_DGRAM, 0);
    member(s4, IP_ADD_MEMBERSHIP, "239.3.0.4", NULL);
    counters("join 239.3.0.4 with qrv 3", 4000);
    close(s4);
    counters("leave 239.3.0.4 with qrv 3", 4000);
    // QRV 0 ならきまりの 2 にもどる
    query3("general qrv 0", "224.0.0.1", NULL, 0, 0, NULL);
    counters("general query qrv 0", 1500);
    s4 = socket(AF_INET, SOCK_DGRAM, 0);
    member(s4, IP_ADD_MEMBERSHIP, "239.3.0.4", NULL);
    counters("join 239.3.0.4 with qrv 2", 2500);
    close(s4);
    counters("leave 239.3.0.4 with qrv 2", 2500);
    // QRV 1 と QQIC 15 秒: v1 / v2 のルーターがいるとみなすのは QRV * QI + QRI (10 秒) の 25 秒に
    query("general qrv 1 qqic 15", "224.0.0.1", NULL, 10, 12, 1, 15, 0, NULL);
    counters("general query qrv 1 qqic 15", 1500);

    // v2 のルーター (8 バイト、code が 0 でない): 組ごとに v2 の報告 (組あて)。/proc/net/igmp の Querier は V2
    query("v2 general", "224.0.0.1", NULL, 10, 8, 0, 0, 0, NULL);
    counters("v2 general query", 1500);
    proc_igmp();
    // v2 のあいだに入ると、すぐに v2 の報告と、10 秒までにもう 1 度。出ると (さいごに報告したので) 離れる知らせ
    int s5 = socket(AF_INET, SOCK_DGRAM, 0);
    member(s5, IP_ADD_MEMBERSHIP, "239.3.0.5", NULL);
    counters("v2: join 239.3.0.5", 10500);
    proc_igmp();
    close(s5);
    counters("v2: leave 239.3.0.5", 1000);
    // v2 のあいだは送り元を変えても報告しない。v3 の送り元の問い合わせは組の問い合わせとして v2 で答える
    member(s3, IP_UNBLOCK_SOURCE, "239.3.0.3", "10.0.0.5");
    counters("v2: unblock .5", 2500);
    query3("239.3.0.2 {.3} under v2", "239.3.0.2", "239.3.0.2", 2, 1, s3only);
    counters("v2: source query 239.3.0.2 {.3}", 1500);
    proc_igmp();

    // v1 のルーター (code 0): 組への問い合わせでも組みなへ、10 秒までに v1 の報告。出ても知らせない
    query("v1 group 239.3.0.1", "239.3.0.1", "239.3.0.1", 0, 8, 0, 0, 0, NULL);
    counters("v1 query", 10500);
    proc_igmp();
    close(s1);
    counters("v1: leave 239.3.0.1", 1000);
    proc_igmp();
    // 25 秒すぎれば V3 にもどる。QRV 0 と QQIC 0 の問い合わせで、きまりの 2 と 125 秒に
    ms_sleep(16000);
    proc_igmp();
    query("general qrv 0 qqic 0", "224.0.0.1", NULL, 10, 12, 0, 0, 0, NULL);
    counters("general query qrv 0 qqic 0", 1500);
    close(s2);
    close(s3);
    close(raw);
    nft_run("delete table ip q");
    return 0;
}
