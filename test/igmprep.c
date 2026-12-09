// IGMPv3 の報告 (Linux の net/ipv4/igmp.c: igmp_group_added / igmp_group_dropped → igmp_ifc_event → igmpv3_send_cr):
// 口 (eth0 と lo) に新しい組ができると CHANGE_TO_EXCLUDE (4)、なくなると CHANGE_TO_INCLUDE (3) の記録を robustness
// (2) 回、224.0.0.22 へ、TTL 1、TOS 0xc0、Router Alert つき (頭は 24 バイト)、送り元は eth0 の番地 (lo では 0.0.0.0)。
// 224.0.0.1 の組、もうある組 (users が増えるだけ) は報告しない。出るものをファイアウォール (nftables の output の鎖の
// counter) で数える
// 出すだけのテスト: root で、手本の Linux は ip=dhcp の virtio-net と静的な nft
//   LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net igmprep
//   aios の中で: sudo ./igmprep (nftables のパッケージがいる)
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

// nft ARGS (空白で分ける) を動かし、出力 (handle の番号と空白の行はのぞく) と終わりの番号を出す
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

static void member(int s, int opt, const char *grp, int ifindex) {
    struct ip_mreqn m = {.imr_ifindex = ifindex};
    inet_pton(AF_INET, grp, &m.imr_multiaddr);
    int r = setsockopt(s, IPPROTO_IP, opt, &m, sizeof m);
    printf("%s %s if%d: %s\n", opt == IP_ADD_MEMBERSHIP ? "join" : "leave", grp, ifindex, r ? strerror(errno) : "ok");
}

static void counters(const char *what, int ms) {
    ms_sleep(ms);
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
        printf("igmprep: no %s (skipped)\n", nft);
        return 0;
    }
    if (!wait_addr()) {
        printf("no IPv4 address on eth0\n");
        return 1;
    }
    nft_run("add table ip mc");
    nft_run("add chain ip mc out { type filter hook output priority 0 ; }");
    nft_run("add rule ip mc out ip protocol igmp oifname lo counter");
    nft_run("add rule ip mc out ip protocol igmp oifname eth0 counter");
    nft_run("add rule ip mc out ip daddr 224.0.0.22 ip ttl 1 ip saddr 10.0.2.15 counter");
    // lo の報告の送り元は 0.0.0.0 (道の送り元の eth0 の番地は lo のものでない: igmpv3_get_srcaddr)
    nft_run("add rule ip mc out oifname lo ip daddr 224.0.0.22 ip ttl 1 ip saddr 0.0.0.0 counter");
    nft_run("add rule ip mc out ip protocol igmp ip dscp cs6 ip hdrlength 6 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,0,8 0x22 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,64,8 4 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,64,8 3 counter");
    nft_run("add rule ip mc out ip protocol igmp @th,48,16 1 counter");
    counters("baseline", 1500);

    int r1 = socket(AF_INET, SOCK_DGRAM, 0), r2 = socket(AF_INET, SOCK_DGRAM, 0);
    member(r1, IP_ADD_MEMBERSHIP, "239.1.2.3", 2);
    counters("join 239.1.2.3", 2500);
    // もうある組 (224.0.0.1) と、同じ組にもう 1 つ: 報告しない
    member(r1, IP_ADD_MEMBERSHIP, "224.0.0.1", 2);
    member(r2, IP_ADD_MEMBERSHIP, "239.1.2.3", 2);
    counters("no new group", 2000);
    // lo の組
    member(r1, IP_ADD_MEMBERSHIP, "239.1.2.3", 1);
    counters("join lo", 2500);
    // 1 つ出ても組は残る。2 つめが出ると組がなくなる
    member(r1, IP_DROP_MEMBERSHIP, "239.1.2.3", 2);
    counters("one left", 2000);
    member(r2, IP_DROP_MEMBERSHIP, "239.1.2.3", 2);
    counters("group gone", 2500);
    // 閉じると出る (224.0.0.251 は link-local の組: igmp_llm_reports が 1 なので報告する)
    member(r1, IP_ADD_MEMBERSHIP, "224.0.0.251", 2);
    counters("join 224.0.0.251", 2500);
    close(r1);
    close(r2);
    counters("closed", 2500);
    nft_run("delete table ip mc");
    return 0;
}
