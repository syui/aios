// nftables: 枝わかれして何度も同じ鎖に着く決まりでも、たしかめ (nft_chain_validate) はすぐ終わる (Linux の nft_chain_vstate)。前は着く
// たびにたどりなおし、14 段で 8 つずつなら 8 の 14 乗回で、カーネルが止まった。それから、輪と、短い属性・短い batch の頭は断る。root で
// パケットが通るときは、着くたびにたどる。aios は 1 つのパケットにつき jump 65536 回までで、こえたら捨てる (aios がえらんだちがい
// nft-jumps。Linux には上限がなく、14 段ならパケット 1 つで止まるので、Linux では 14 段の表にパケットを通さない)
#include <arpa/inet.h>
#include <errno.h>
#include <linux/netfilter.h>
#include <linux/netfilter/nf_tables.h>
#include <linux/netfilter/nfnetlink.h>
#include <linux/netlink.h>
#include <net/if.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static char b[65536];
static int at, bad, s;
static void put(const void *p, int n) { memcpy(b + at, p, n), at += n; while (at & 3) b[at++] = 0; }
static int open_(int t) { struct nlattr a = { 0, t }; int o = at; put(&a, 4); return o; }
static void close_(int o) { ((struct nlattr *)(b + o))->nla_len = at - o; }
static void attr(int t, const void *p, int n) { int o = open_(t); put(p, n); ((struct nlattr *)(b + o))->nla_len = 4 + n; }
static void str(int t, const char *p) { attr(t, p, strlen(p) + 1); }
static void num(int t, unsigned v) { v = htonl(v), attr(t, &v, 4); }
static int msg(int type, int flags, int family, int res) {
    struct nlmsghdr h = { 0, type, NLM_F_REQUEST | flags };
    struct nfgenmsg g = { family, 0, htons(res) };
    int o = at;
    put(&h, 16), put(&g, 4);
    return o;
}
static void end(int o) { ((struct nlmsghdr *)(b + o))->nlmsg_len = at - o; }
#define NFT(t) (NFNL_SUBSYS_NFTABLES << 8 | (t))
static void begin(void) { at = 0, end(msg(NFNL_MSG_BATCH_BEGIN, 0, 0, NFNL_SUBSYS_NFTABLES)); }

// 送って、はじめのエラーの番号 (なければ 0)
static int commit(void) {
    static char r[65536];
    struct sockaddr_nl k = { AF_NETLINK };
    end(msg(NFNL_MSG_BATCH_END, NLM_F_ACK, 0, NFNL_SUBSYS_NFTABLES));
    if (sendto(s, b, at, 0, (void *)&k, sizeof k) < 0) return errno;
    int n, e = 0, got = 0;
    while ((n = recv(s, r, sizeof r, got ? MSG_DONTWAIT : 0)) > 0)
        for (struct nlmsghdr *h = (void *)r; NLMSG_OK(h, n); h = NLMSG_NEXT(h, n))
            if (h->nlmsg_type == NLMSG_ERROR) got = 1, e = e ? e : -((struct nlmsgerr *)NLMSG_DATA(h))->error;
    return e;
}
// 表は眠ったまま (dormant) 作る: たしかめは同じで、パケットは通らない。起きていると、このあいだにだれかのパケットが 1 つでも出たとき、
// 鎖を本当に 8 の 14 乗回たどって、カーネルが止まる (Linux も、着くたびにたどる)
static int awake;
static void table(int type) {
    int o = msg(NFT(type), type == NFT_MSG_NEWTABLE ? NLM_F_CREATE : 0, NFPROTO_IPV4, 0);
    str(NFTA_TABLE_NAME, "deep");
    if (type == NFT_MSG_NEWTABLE && !awake) num(NFTA_TABLE_FLAGS, NFT_TABLE_F_DORMANT);
    end(o);
}
static void chain(const char *name, int hook) {
    int o = msg(NFT(NFT_MSG_NEWCHAIN), NLM_F_CREATE, NFPROTO_IPV4, 0);
    str(NFTA_CHAIN_TABLE, "deep"), str(NFTA_CHAIN_NAME, name);
    if (hook >= 0) { int h = open_(NFTA_CHAIN_HOOK | NLA_F_NESTED); num(NFTA_HOOK_HOOKNUM, hook), num(NFTA_HOOK_PRIORITY, 0), close_(h), str(NFTA_CHAIN_TYPE, "filter"); }
    end(o);
}
static void jump(const char *from, const char *to, int reg_len) {
    int o = msg(NFT(NFT_MSG_NEWRULE), NLM_F_CREATE | NLM_F_APPEND, NFPROTO_IPV4, 0);
    str(NFTA_RULE_TABLE, "deep"), str(NFTA_RULE_CHAIN, from);
    int l = open_(NFTA_RULE_EXPRESSIONS | NLA_F_NESTED), e = open_(NFTA_LIST_ELEM | NLA_F_NESTED);
    str(NFTA_EXPR_NAME, "immediate");
    int d = open_(NFTA_EXPR_DATA | NLA_F_NESTED);
    unsigned zero = 0;
    attr(NFTA_IMMEDIATE_DREG, &zero, reg_len);
    int v = open_(NFTA_IMMEDIATE_DATA | NLA_F_NESTED), c = open_(NFTA_DATA_VERDICT | NLA_F_NESTED);
    num(NFTA_VERDICT_CODE, NFT_JUMP), str(NFTA_VERDICT_CHAIN, to);
    close_(c), close_(v), close_(d), close_(e), close_(l), end(o);
}
static void expect(const char *what, int got, int want) { if (got != want) printf("  %s: errno %d, not %d\n", what, got, want), bad++; }
static char n[15][4];
// 8 つずつ枝わかれする jump を levels 段
static void tree(int levels) {
    begin(), table(NFT_MSG_NEWTABLE);
    for (int i = 0; i <= levels; i++) sprintf(n[i], "c%d", i), chain(n[i], i ? -1 : NF_INET_LOCAL_OUT);
    for (int i = 0; i < levels; i++) for (int k = 0; k < 8; k++) jump(n[i], n[i + 1], 4);
}
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }

// 起きている表に、パケットを 1 つ通す (自分あての UDP)
static void packet(int levels, int want) {
    struct sockaddr_in me = { AF_INET, 0, { htonl(INADDR_LOOPBACK) } };
    socklen_t l = sizeof me;
    int u = socket(AF_INET, SOCK_DGRAM, 0);
    struct ifreq lo = { .ifr_name = "lo" };
    if (!ioctl(u, SIOCGIFFLAGS, &lo) && !(lo.ifr_flags & IFF_UP)) lo.ifr_flags |= IFF_UP, ioctl(u, SIOCSIFFLAGS, &lo);
    if (bind(u, (void *)&me, l) || getsockname(u, (void *)&me, &l)) printf("  bind: errno %d\n", errno), bad++;
    char what[60];
    awake = 1, tree(levels);
    int e = commit();
    double t = now();
    int r = e ? 0 : sendto(u, "x", 1, 0, (void *)&me, sizeof me) < 0 ? errno : 0;
    t = now() - t;
    awake = 0, begin(), table(NFT_MSG_DELTABLE);
    sprintf(what, "an awake tree, %d levels", levels), expect(what, e, 0), expect("it goes away", commit(), 0);
    sprintf(what, "a packet through %d levels", levels), expect(what, r, want);
    if (t > 3) printf("  %s took %.1f s\n", what, t), bad++;
    close(u);
}

int main(void) {
    s = socket(AF_NETLINK, SOCK_RAW, NETLINK_NETFILTER);
    double t = now();
    tree(14);
    expect("a wide tree of chains", commit(), 0);
    t = now() - t;
    if (t > 3) printf("  it took %.1f s\n", t), bad++;
    begin(), jump(n[14], n[3], 4);
    expect("a loop", commit(), EMLINK);
    begin(), jump(n[14], n[13], 2);
    expect("a short register", commit(), ERANGE);
    // batch の頭の長さが、頭より短い
    begin(), ((struct nlmsghdr *)b)->nlmsg_len = 17, table(NFT_MSG_DELTABLE);
    struct sockaddr_nl k = { AF_NETLINK };
    sendto(s, b, at, 0, (void *)&k, sizeof k);
    char r[8192];
    while (recv(s, r, sizeof r, MSG_DONTWAIT) > 0);
    begin(), table(NFT_MSG_DELTABLE);
    expect("the table goes away", commit(), 0);
    int aios = !access("/proc/ai", F_OK);
    packet(5, 0); // 37448 回
    packet(6, aios ? EPERM : 0); // 299592 回
    if (aios) packet(14, EPERM);
    printf("nftdeep: %d bad\n", bad);
    return !!bad;
}
