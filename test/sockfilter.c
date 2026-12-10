// SOL_SOCKET のフィルター (classic BPF): SO_ATTACH_FILTER の確かめ (sock_fprog の長さ、命令、跳び先、M[] の読み書き、
// SKF_AD_*)、SO_GET_FILTER、SO_DETACH_FILTER、SO_LOCK_FILTER と、動かしたときのふるまい: AF_UNIX の dgram と seqpacket
// (受ける側のもの。stream は動かさない)、UDP と UDP6 の lo (捨てる、切る (UDP の頭より短くはならない)、IP と MAC の
// 頭の読み、SKF_AD_*)、NETLINK_ROUTE (答え、ACK、dump、組の知らせ、ほかのソケットから)。TCP につけるのは
// CAP_NET_ADMIN。SO_ATTACH_REUSEPORT_CBPF / SO_DETACH_REUSEPORT_BPF の確かめと、UDP と TCP (v4 と v6) の SO_REUSEPORT
// の組からえらぶもの (番号、組より大きい番号、SKF_AD_*、頭の読み、閉じたあとの並び、bind や listen の前につけたもの)。
// root なら raw の ICMP と ICMPv6、ping のソケット (127.0.0.1 と ::1 への echo: 捨てる、切る、頭の読み、SKF_AD_*、GET
// と LOCK) と TCP と TCP6 の lo (listen しているものは SYN、つなぐものは SYN-ACK、つながったものはデータ: 捨てたものは
// はずすと送りなおしで届く、切ったものは少しずつ届く、子が引きつぐ)
// 出すだけのテスト (test/ldiff.sh sockfilter)
//   aios の中で: ./sockfilter      aarch64-linux-gnu-gcc -O2 -static -o sockfilter test/sockfilter.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/filter.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#ifndef RTM_DELMULTICAST
#define RTM_DELMULTICAST 57
#endif
#ifndef SO_ATTACH_REUSEPORT_CBPF
#define SO_ATTACH_REUSEPORT_CBPF 51
#endif
#ifndef SO_DETACH_REUSEPORT_BPF
#define SO_DETACH_REUSEPORT_BPF 68
#endif
#ifndef SO_LOCK_FILTER
#define SO_LOCK_FILTER 44
#endif
#ifndef SO_GET_FILTER
#define SO_GET_FILTER SO_ATTACH_FILTER
#endif

#define N(a) (int)(sizeof(a) / sizeof((a)[0]))
#define S BPF_STMT
#define J BPF_JUMP
#define RET(k) S(BPF_RET | BPF_K, k)
#define RETA S(BPF_RET | BPF_A, 0)
#define AD(x) (SKF_AD_OFF + SKF_AD_##x)
// A が v なら受けて、ほかは捨てる
#define IS(v) J(BPF_JMP | BPF_JEQ | BPF_K, v, 0, 1), RET(0xffff), RET(0)

static const char *en(int e) {
    static char b[16];
    switch (e) {
    case 0: return "ok";
    case EINVAL: return "EINVAL";
    case EPERM: return "EPERM";
    case EFAULT: return "EFAULT";
    case ENOENT: return "ENOENT";
    case EAGAIN: return "EAGAIN";
    case ENOPROTOOPT: return "ENOPROTOOPT";
    }
    snprintf(b, sizeof b, "e%d", e);
    return b;
}

static int attach(int fd, struct sock_filter *f, int n) {
    struct sock_fprog p = {.len = (unsigned short)n, .filter = f};
    return setsockopt(fd, SOL_SOCKET, SO_ATTACH_FILTER, &p, sizeof p) < 0 ? errno : 0;
}

static int opt(int fd, int o, int v) {
    return setsockopt(fd, SOL_SOCKET, o, &v, sizeof v) < 0 ? errno : 0;
}

// ---- 確かめ (UDP のソケットにつける) ----

static void check(const char *what, struct sock_filter *f, int n) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    printf("check %-24s %s\n", what, en(attach(fd, f, n)));
    close(fd);
}
#define CHECK(what, ...)                          \
    do {                                          \
        struct sock_filter f_[] = {__VA_ARGS__};  \
        check(what, f_, N(f_));                   \
    } while (0)

static void checks(void) {
    CHECK("ret k", RET(0));
    CHECK("ret a", RETA);
    CHECK("ret x", S(BPF_RET | BPF_X, 0));
    CHECK("unknown code", {0xffff, 0, 0, 0}, RET(0));
    CHECK("no ret at the end", S(BPF_LD | BPF_IMM, 1));
    CHECK("div k 0", S(BPF_ALU | BPF_DIV | BPF_K, 0), RET(0));
    CHECK("mod k 0", S(BPF_ALU | BPF_MOD | BPF_K, 0), RET(0));
    CHECK("div x", S(BPF_ALU | BPF_DIV | BPF_X, 0), RET(0));
    CHECK("lsh k 31", S(BPF_ALU | BPF_LSH | BPF_K, 31), RET(0));
    CHECK("lsh k 32", S(BPF_ALU | BPF_LSH | BPF_K, 32), RET(0));
    CHECK("rsh k 32", S(BPF_ALU | BPF_RSH | BPF_K, 32), RET(0));
    CHECK("neg", S(BPF_ALU | BPF_NEG, 0), RET(0));
    CHECK("neg x", S(BPF_ALU | BPF_NEG | BPF_X, 0), RET(0));
    CHECK("xor x", S(BPF_ALU | BPF_XOR | BPF_X, 0), RET(0));
    CHECK("ja 0", J(BPF_JMP | BPF_JA, 0, 0, 0), RET(0));
    CHECK("ja past the end", J(BPF_JMP | BPF_JA, 1, 0, 0), RET(0));
    CHECK("jeq", J(BPF_JMP | BPF_JEQ | BPF_K, 0, 0, 0), RET(0));
    CHECK("jeq jt past the end", J(BPF_JMP | BPF_JEQ | BPF_K, 0, 1, 0), RET(0));
    CHECK("jgt jf past the end", J(BPF_JMP | BPF_JGT | BPF_X, 0, 0, 1), RET(0));
    CHECK("jset x", J(BPF_JMP | BPF_JSET | BPF_X, 0, 0, 0), RET(0));
    CHECK("st 16", S(BPF_ST, 16), RET(0));
    CHECK("ld mem 16", S(BPF_ST, 0), S(BPF_LD | BPF_MEM, 16), RET(0));
    CHECK("ld mem not stored", S(BPF_LD | BPF_MEM, 0), RET(0));
    CHECK("ld mem after st", S(BPF_ST, 3), S(BPF_LD | BPF_MEM, 3), RET(0));
    CHECK("ldx mem after stx", S(BPF_STX, 15), S(BPF_LDX | BPF_MEM, 15), RET(0));
    CHECK("ld mem other word", S(BPF_ST, 3), S(BPF_LD | BPF_MEM, 4), RET(0));
    CHECK("st on one path", J(BPF_JMP | BPF_JEQ | BPF_K, 0, 0, 1), S(BPF_ST, 0), S(BPF_LD | BPF_MEM, 0), RET(0));
    CHECK("st on both paths", S(BPF_ST, 0), J(BPF_JMP | BPF_JEQ | BPF_K, 0, 0, 1), S(BPF_LD | BPF_IMM, 1),
          S(BPF_LD | BPF_MEM, 0), RET(0));
    CHECK("st after a jump", J(BPF_JMP | BPF_JA, 1, 0, 0), S(BPF_ST, 0), S(BPF_LD | BPF_MEM, 0), RET(0));
    CHECK("ld protocol", S(BPF_LD | BPF_W | BPF_ABS, AD(PROTOCOL)), RET(0));
    CHECK("ldb protocol", S(BPF_LD | BPF_B | BPF_ABS, AD(PROTOCOL)), RET(0));
    CHECK("ld vlan tpid", S(BPF_LD | BPF_W | BPF_ABS, AD(VLAN_TPID)), RET(0));
    CHECK("ld ad 64", S(BPF_LD | BPF_W | BPF_ABS, SKF_AD_OFF + 64), RET(0));
    CHECK("ld ad 2", S(BPF_LD | BPF_W | BPF_ABS, SKF_AD_OFF + 2), RET(0));
    CHECK("ld ad - 1", S(BPF_LD | BPF_W | BPF_ABS, SKF_AD_OFF - 1), RET(0));
    CHECK("ld ind ad", S(BPF_LD | BPF_W | BPF_IND, SKF_AD_OFF), RET(0));
    CHECK("ldx msh ad", S(BPF_LDX | BPF_B | BPF_MSH, SKF_AD_OFF + 64), RET(0));
    CHECK("ld net off", S(BPF_LD | BPF_W | BPF_ABS, SKF_NET_OFF), RET(0));
    CHECK("ldx abs", S(BPF_LDX | BPF_W | BPF_ABS, 0), RET(0));
    CHECK("ldh imm", S(BPF_LD | BPF_H | BPF_IMM, 0), RET(0));
    CHECK("ldx msh h", S(BPF_LDX | BPF_H | BPF_MSH, 0), RET(0));
    CHECK("ld len, ldx len", S(BPF_LD | BPF_W | BPF_LEN, 0), S(BPF_LDX | BPF_W | BPF_LEN, 0), RET(0));
    CHECK("tax, txa", S(BPF_MISC | BPF_TAX, 0), S(BPF_MISC | BPF_TXA, 0), RET(0));
    CHECK("misc 0x10", S(BPF_MISC | 0x10, 0), RET(0));

    static struct sock_filter big[BPF_MAXINSNS + 1];
    for (int i = 0; i < N(big); i++)
        big[i] = (struct sock_filter)RET(0);
    check("4096 insns", big, BPF_MAXINSNS);
    check("4097 insns", big, BPF_MAXINSNS + 1);
    check("len 0", big, 0);
    check("NULL filter", NULL, 1);
    check("bad address", (struct sock_filter *)8, 1);

    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    struct sock_fprog p = {.len = 1, .filter = big};
    errno = 0;
    printf("check %-24s %s\n", "optlen 15", en(setsockopt(fd, SOL_SOCKET, SO_ATTACH_FILTER, &p, 15) < 0 ? errno : 0));
    printf("check %-24s %s\n", "optlen 17", en(setsockopt(fd, SOL_SOCKET, SO_ATTACH_FILTER, &p, 17) < 0 ? errno : 0));
    printf("check %-24s %s\n", "optlen 3", en(setsockopt(fd, SOL_SOCKET, SO_ATTACH_FILTER, &p, 3) < 0 ? errno : 0));
    close(fd);

    // TCP は CAP_NET_ADMIN、AF_UNIX の stream はつけられる (動かさない)
    fd = socket(AF_INET, SOCK_STREAM, 0);
    printf("check %-24s %s\n", "tcp", en(attach(fd, big, 1)));
    close(fd);
    fd = socket(AF_UNIX, SOCK_STREAM, 0);
    printf("check %-24s %s\n", "unix stream", en(attach(fd, big, 1)));
    close(fd);
}

// ---- SO_GET_FILTER、SO_DETACH_FILTER、SO_LOCK_FILTER ----

static void get(int fd, const char *what, int len) {
    unsigned char buf[256];
    memset(buf, 0xee, sizeof buf);
    socklen_t l = (socklen_t)len;
    int r = getsockopt(fd, SOL_SOCKET, SO_GET_FILTER, buf, &l);
    printf("get %-22s %s", what, r < 0 ? en(errno) : "ok");
    if (r == 0) {
        printf(" optlen %d", (int)l);
        int n = (int)l * 8 < (int)sizeof buf ? (int)l * 8 : (int)sizeof buf;
        if (len == 0)
            n = 0;
        printf(" [");
        for (int i = 0; i < n; i++)
            printf("%02x", buf[i]);
        printf("] next %02x", buf[n]);
    }
    printf("\n");
}

static void getdetach(void) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    get(fd, "none", 8);
    struct sock_filter f[] = {S(BPF_LD | BPF_H | BPF_ABS, 2), J(BPF_JMP | BPF_JGT | BPF_K, 0x1234, 0, 1), RET(0x56789a),
                              RET(0)};
    printf("attach %s\n", en(attach(fd, f, N(f))));
    get(fd, "len 0", 0);
    get(fd, "len 3", 3);
    get(fd, "len 4", 4);
    get(fd, "len 100", 100);
    get(fd, "len -1", -1);
    // しくじったものは前のものを残す
    struct sock_filter bad[] = {S(BPF_LD | BPF_IMM, 1)};
    printf("attach bad %s\n", en(attach(fd, bad, N(bad))));
    get(fd, "after bad", 8);
    // 置きかえる
    struct sock_filter one[] = {RET(7)};
    printf("attach one %s\n", en(attach(fd, one, N(one))));
    get(fd, "after one", 8);
    printf("detach %s\n", en(opt(fd, SO_DETACH_FILTER, 0)));
    printf("detach again %s\n", en(opt(fd, SO_DETACH_FILTER, 0)));
    get(fd, "after detach", 8);

    printf("attach %s\n", en(attach(fd, one, N(one))));
    printf("lock 1 %s\n", en(opt(fd, SO_LOCK_FILTER, 1)));
    printf("attach locked %s\n", en(attach(fd, f, N(f))));
    printf("detach locked %s\n", en(opt(fd, SO_DETACH_FILTER, 0)));
    printf("lock 0 %s\n", en(opt(fd, SO_LOCK_FILTER, 0)));
    printf("lock 1 again %s\n", en(opt(fd, SO_LOCK_FILTER, 1)));
    get(fd, "locked", 8);
    close(fd);

    // フィルターなしで止めても、あとからつけられない
    fd = socket(AF_UNIX, SOCK_DGRAM, 0);
    printf("unix detach none %s\n", en(opt(fd, SO_DETACH_FILTER, 0)));
    printf("unix lock 1 %s\n", en(opt(fd, SO_LOCK_FILTER, 1)));
    printf("unix attach locked %s\n", en(attach(fd, one, N(one))));
    get(fd, "unix locked none", 8);
    close(fd);
}

// ---- AF_UNIX: 受ける側のフィルターを動かす ----

static void show(const char *what, ssize_t sent, int fd) {
    unsigned char buf[512];
    ssize_t n = recv(fd, buf, sizeof buf, MSG_DONTWAIT);
    printf("%-30s sent %zd got ", what, sent);
    if (n < 0) {
        printf("%s\n", en(errno));
        return;
    }
    printf("%zd [", n);
    for (ssize_t i = 0; i < n && i < 8; i++)
        printf("%02x", buf[i]);
    printf("]\n");
}

static void urun(const char *what, int type, struct sock_filter *f, int n, const void *msg, int len) {
    int sv[2];
    if (socketpair(AF_UNIX, type, 0, sv) < 0) {
        printf("%s: socketpair %s\n", what, en(errno));
        return;
    }
    int e = attach(sv[1], f, n);
    if (e) {
        printf("%-30s attach %s\n", what, en(e));
    } else {
        ssize_t s = send(sv[0], msg, len, 0);
        show(what, s < 0 ? -errno : s, sv[1]);
    }
    close(sv[0]);
    close(sv[1]);
}
#define URUN(what, type, msg, len, ...)                 \
    do {                                                \
        struct sock_filter f_[] = {__VA_ARGS__};        \
        urun(what, type, f_, N(f_), msg, len);          \
    } while (0)
#define D(what, ...) URUN(what, SOCK_DGRAM, M, 16, __VA_ARGS__)

static const char M[] = "0123456789ABCDEF";

static void unixrun(void) {
    D("ret 0", RET(0));
    D("ret 5", RET(5));
    D("ret -1", RET(0xffffffff));
    D("ld len; ret a", S(BPF_LD | BPF_W | BPF_LEN, 0), RETA);
    D("ld len; sub 3", S(BPF_LD | BPF_W | BPF_LEN, 0), S(BPF_ALU | BPF_SUB | BPF_K, 3), RETA);
    D("ldx len; txa", S(BPF_LDX | BPF_W | BPF_LEN, 0), S(BPF_MISC | BPF_TXA, 0), RETA);
    D("ldb [0] is '0'", S(BPF_LD | BPF_B | BPF_ABS, 0), IS('0'));
    D("ldb [0] is 'X'", S(BPF_LD | BPF_B | BPF_ABS, 0), IS('X'));
    D("ldb [1] - '0'", S(BPF_LD | BPF_B | BPF_ABS, 1), S(BPF_ALU | BPF_SUB | BPF_K, '0'), RETA);
    D("ldh [2]", S(BPF_LD | BPF_H | BPF_ABS, 2), IS(0x3233));
    D("ld [12]", S(BPF_LD | BPF_W | BPF_ABS, 12), IS(0x43444546));
    D("ld [13] past the end", S(BPF_LD | BPF_W | BPF_ABS, 13), RET(0xffff));
    D("ldb [15]", S(BPF_LD | BPF_B | BPF_ABS, 15), IS('F'));
    D("ldb [16]", S(BPF_LD | BPF_B | BPF_ABS, 16), RET(0xffff));
    D("ld [100000]", S(BPF_LD | BPF_W | BPF_ABS, 100000), RET(0xffff));
    D("ldx 2; ldb [x+1]", S(BPF_LDX | BPF_IMM, 2), S(BPF_LD | BPF_B | BPF_IND, 1), S(BPF_ALU | BPF_SUB | BPF_K, '0'), RETA);
    D("ldx -1; ldb [x+2]", S(BPF_LDX | BPF_IMM, 0xffffffff), S(BPF_LD | BPF_B | BPF_IND, 2), IS('1'));
    D("ldb [net+1]", S(BPF_LD | BPF_B | BPF_ABS, SKF_NET_OFF + 1), IS('1'));
    D("ldb [net+16]", S(BPF_LD | BPF_B | BPF_ABS, SKF_NET_OFF + 16), RET(0xffff));
    D("ldb [ll]", S(BPF_LD | BPF_B | BPF_ABS, SKF_LL_OFF), RET(0xffff));
    D("ldb [ll-1]", S(BPF_LD | BPF_B | BPF_ABS, SKF_LL_OFF - 1), RET(0xffff));
    static const unsigned char ip[] = {0x45, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                                       0, 0, 0, 0, 0, 0};
    URUN("ldxb msh [0]", SOCK_DGRAM, ip, 32, S(BPF_LDX | BPF_B | BPF_MSH, 0), S(BPF_MISC | BPF_TXA, 0), RETA);
    URUN("ldxb msh [32]", SOCK_DGRAM, ip, 32, S(BPF_LDX | BPF_B | BPF_MSH, 32), RET(0xffff));
    D("alu chain", S(BPF_LD | BPF_IMM, 10), S(BPF_ALU | BPF_MUL | BPF_K, 3), S(BPF_ALU | BPF_SUB | BPF_K, 4),
      S(BPF_ALU | BPF_DIV | BPF_K, 2), S(BPF_ALU | BPF_MOD | BPF_K, 5), S(BPF_ALU | BPF_OR | BPF_K, 0x100),
      S(BPF_ALU | BPF_AND | BPF_K, 0xff), S(BPF_ALU | BPF_XOR | BPF_K, 1), S(BPF_ALU | BPF_LSH | BPF_K, 2),
      S(BPF_ALU | BPF_RSH | BPF_K, 1), RETA);
    D("alu x chain", S(BPF_LDX | BPF_IMM, 3), S(BPF_LD | BPF_IMM, 7), S(BPF_ALU | BPF_ADD | BPF_X, 0),
      S(BPF_ALU | BPF_MUL | BPF_X, 0), S(BPF_ALU | BPF_MOD | BPF_X, 0), S(BPF_ALU | BPF_ADD | BPF_K, 9), RETA);
    D("neg", S(BPF_LD | BPF_IMM, 0xfffffffb), S(BPF_ALU | BPF_NEG, 0), RETA);
    D("wrap add", S(BPF_LD | BPF_IMM, 0xfffffffe), S(BPF_ALU | BPF_ADD | BPF_K, 5), RETA);
    D("lsh x 33", S(BPF_LDX | BPF_IMM, 33), S(BPF_LD | BPF_IMM, 3), S(BPF_ALU | BPF_LSH | BPF_X, 0), S(BPF_ALU | BPF_ADD | BPF_K, 1),
      RETA);
    D("div x 0", S(BPF_LDX | BPF_IMM, 0), S(BPF_LD | BPF_IMM, 10), S(BPF_ALU | BPF_DIV | BPF_X, 0), RET(0xffff));
    D("mod x 0", S(BPF_LDX | BPF_IMM, 0), S(BPF_LD | BPF_IMM, 10), S(BPF_ALU | BPF_MOD | BPF_X, 0), RET(0xffff));
    D("st, ldx mem", S(BPF_LD | BPF_IMM, 7), S(BPF_ST, 2), S(BPF_LD | BPF_IMM, 0), S(BPF_LDX | BPF_MEM, 2),
      S(BPF_MISC | BPF_TXA, 0), RETA);
    D("stx, ld mem", S(BPF_LDX | BPF_IMM, 9), S(BPF_STX, 15), S(BPF_LD | BPF_MEM, 15), RETA);
    D("jgt", S(BPF_LD | BPF_W | BPF_LEN, 0), J(BPF_JMP | BPF_JGT | BPF_K, 10, 0, 1), RET(3), RET(4));
    D("jge", S(BPF_LD | BPF_W | BPF_LEN, 0), J(BPF_JMP | BPF_JGE | BPF_K, 16, 0, 1), RET(5), RET(6));
    D("jset", S(BPF_LD | BPF_W | BPF_LEN, 0), J(BPF_JMP | BPF_JSET | BPF_K, 1, 0, 1), RET(7), RET(8));
    D("jeq x", S(BPF_LDX | BPF_IMM, 16), S(BPF_LD | BPF_W | BPF_LEN, 0), J(BPF_JMP | BPF_JEQ | BPF_X, 0, 0, 1), RET(9),
      RET(10));
    D("jgt x unsigned", S(BPF_LDX | BPF_IMM, 1), S(BPF_LD | BPF_IMM, 0xffffffff), J(BPF_JMP | BPF_JGT | BPF_X, 0, 0, 1),
      RET(11), RET(12));
    D("ja", J(BPF_JMP | BPF_JA, 1, 0, 0), RET(0), RET(13));
    D("ad protocol", S(BPF_LD | BPF_W | BPF_ABS, AD(PROTOCOL)), S(BPF_ALU | BPF_ADD | BPF_K, 1), RETA);
    D("ad pkttype", S(BPF_LD | BPF_W | BPF_ABS, AD(PKTTYPE)), S(BPF_ALU | BPF_ADD | BPF_K, 2), RETA);
    D("ad ifindex", S(BPF_LD | BPF_IMM, 7), S(BPF_LD | BPF_W | BPF_ABS, AD(IFINDEX)), S(BPF_ALU | BPF_ADD | BPF_K, 1), RETA);
    D("ad hatype", S(BPF_LD | BPF_IMM, 9), S(BPF_LDX | BPF_IMM, 5), S(BPF_LD | BPF_H | BPF_ABS, AD(HATYPE)), RETA);
    D("ad mark", S(BPF_LD | BPF_W | BPF_ABS, AD(MARK)), S(BPF_ALU | BPF_ADD | BPF_K, 3), RETA);
    D("ad queue", S(BPF_LD | BPF_W | BPF_ABS, AD(QUEUE)), S(BPF_ALU | BPF_ADD | BPF_K, 4), RETA);
    D("ad xor x", S(BPF_LD | BPF_IMM, 5), S(BPF_LDX | BPF_IMM, 3), S(BPF_LD | BPF_W | BPF_ABS, AD(ALU_XOR_X)), RETA);
    D("ad vlan tag", S(BPF_LD | BPF_W | BPF_ABS, AD(VLAN_TAG)), S(BPF_ALU | BPF_ADD | BPF_K, 6), RETA);
    D("ad vlan present", S(BPF_LD | BPF_B | BPF_ABS, AD(VLAN_TAG_PRESENT)), S(BPF_ALU | BPF_ADD | BPF_K, 7), RETA);
    D("ad pay offset", S(BPF_LD | BPF_W | BPF_ABS, AD(PAY_OFFSET)), S(BPF_ALU | BPF_ADD | BPF_K, 8), RETA);
    D("ad cpu", S(BPF_LD | BPF_W | BPF_ABS, AD(CPU)), J(BPF_JMP | BPF_JGT | BPF_K, 4096, 0, 1), RET(0), RET(14));

    // netlink の属性 (型 5、型 7、入れ子の 0x8001 の中に型 3、長さ 4 の型 0x4009)
    static const unsigned char nl[] = {8, 0, 5, 0, 'a', 'b', 'c', 'd', 8, 0, 7, 0, 'e', 'f', 'g', 'h',
                                       12, 0, 1, 0x80, 8, 0, 3, 0, 'i', 'j', 'k', 'l', 4, 0, 9, 0x40};
    URUN("nla 7", SOCK_DGRAM, nl, 32, S(BPF_LD | BPF_IMM, 0), S(BPF_LDX | BPF_IMM, 7), S(BPF_LD | BPF_W | BPF_ABS, AD(NLATTR)),
         RETA);
    URUN("nla 9 (type mask)", SOCK_DGRAM, nl, 32, S(BPF_LD | BPF_IMM, 0), S(BPF_LDX | BPF_IMM, 9),
         S(BPF_LD | BPF_W | BPF_ABS, AD(NLATTR)), RETA);
    URUN("nla 3 (not nested)", SOCK_DGRAM, nl, 32, S(BPF_LD | BPF_IMM, 0), S(BPF_LDX | BPF_IMM, 3),
         S(BPF_LD | BPF_W | BPF_ABS, AD(NLATTR)), RETA);
    URUN("nla 5 from 8", SOCK_DGRAM, nl, 32, S(BPF_LD | BPF_IMM, 8), S(BPF_LDX | BPF_IMM, 5),
         S(BPF_LD | BPF_W | BPF_ABS, AD(NLATTR)), RETA);
    URUN("nla a past the end", SOCK_DGRAM, nl, 32, S(BPF_LD | BPF_IMM, 29), S(BPF_LDX | BPF_IMM, 9),
         S(BPF_LD | BPF_W | BPF_ABS, AD(NLATTR)), RETA);
    URUN("nla nest 3", SOCK_DGRAM, nl, 32, S(BPF_LD | BPF_IMM, 16), S(BPF_LDX | BPF_IMM, 3),
         S(BPF_LD | BPF_W | BPF_ABS, AD(NLATTR_NEST)), RETA);
    URUN("nla nest 9", SOCK_DGRAM, nl, 32, S(BPF_LD | BPF_IMM, 16), S(BPF_LDX | BPF_IMM, 9),
         S(BPF_LD | BPF_W | BPF_ABS, AD(NLATTR_NEST)), RETA);
    URUN("nla nest bad len", SOCK_DGRAM, nl, 32, S(BPF_LD | BPF_IMM, 4), S(BPF_LDX | BPF_IMM, 3),
         S(BPF_LD | BPF_W | BPF_ABS, AD(NLATTR_NEST)), RETA);

    URUN("seqpacket ret 0", SOCK_SEQPACKET, M, 16, RET(0));
    URUN("seqpacket ret 3", SOCK_SEQPACKET, M, 16, RET(3));
    URUN("stream ret 0", SOCK_STREAM, M, 16, RET(0));

    // 送る側のフィルターは送るものを見ない。名前へ送る dgram も受ける側のもの
    int sv[2];
    socketpair(AF_UNIX, SOCK_DGRAM, 0, sv);
    struct sock_filter drop[] = {RET(0)};
    attach(sv[0], drop, 1);
    show("sender's filter", send(sv[0], M, 16, 0), sv[1]);
    show("back to the filter", send(sv[1], M, 16, 0), sv[0]);
    close(sv[0]);
    close(sv[1]);
    int a = socket(AF_UNIX, SOCK_DGRAM, 0), b = socket(AF_UNIX, SOCK_DGRAM, 0);
    struct sockaddr_un un = {.sun_family = AF_UNIX};
    memcpy(un.sun_path, "\0sockfilter", 11);
    socklen_t ul = offsetof(struct sockaddr_un, sun_path) + 11;
    bind(a, (struct sockaddr *)&un, ul);
    attach(a, drop, 1);
    show("sendto a name", sendto(b, M, 16, 0, (struct sockaddr *)&un, ul), a);
    printf("detach %s\n", en(opt(a, SO_DETACH_FILTER, 0)));
    show("after detach", sendto(b, M, 16, 0, (struct sockaddr *)&un, ul), a);
    close(a);
    close(b);
}

// ---- UDP と UDP6 の lo ----

static void urecv(const char *what, ssize_t sent, int fd) {
    struct pollfd p = {.fd = fd, .events = POLLIN};
    poll(&p, 1, 200);
    show(what, sent, fd);
}

static void udprun(const char *what, int v6, struct sock_filter *f, int n) {
    int r = socket(v6 ? AF_INET6 : AF_INET, SOCK_DGRAM, 0), s = socket(v6 ? AF_INET6 : AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_storage ss = {0};
    socklen_t sl;
    if (v6) {
        struct sockaddr_in6 *a = (struct sockaddr_in6 *)&ss;
        a->sin6_family = AF_INET6;
        a->sin6_addr = in6addr_loopback;
        sl = sizeof *a;
    } else {
        struct sockaddr_in *a = (struct sockaddr_in *)&ss;
        a->sin_family = AF_INET;
        a->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        sl = sizeof *a;
    }
    bind(r, (struct sockaddr *)&ss, sl);
    getsockname(r, (struct sockaddr *)&ss, &sl);
    char w[64];
    snprintf(w, sizeof w, "%s %s", v6 ? "udp6" : "udp", what);
    int e = attach(r, f, n);
    if (e)
        printf("%-30s attach %s\n", w, en(e));
    else
        urecv(w, sendto(s, M, 16, 0, (struct sockaddr *)&ss, sl), r);
    close(r);
    close(s);
}
#define UDP(what, v6, ...)                               \
    do {                                                 \
        struct sock_filter f_[] = {__VA_ARGS__};         \
        udprun(what, v6, f_, N(f_));                     \
    } while (0)
#define LDB(k) S(BPF_LD | BPF_B | BPF_ABS, k)
#define LDH(k) S(BPF_LD | BPF_H | BPF_ABS, k)
#define LDW(k) S(BPF_LD | BPF_W | BPF_ABS, k)
#define ADD(k) S(BPF_ALU | BPF_ADD | BPF_K, k)
#define SUB(k) S(BPF_ALU | BPF_SUB | BPF_K, k)

static void udpruns(void) {
    for (int v6 = 0; v6 <= 1; v6++) {
        UDP("ret 0", v6, RET(0));
        UDP("ret -1", v6, RET(0xffffffff));
        UDP("ret 12", v6, RET(12));
        UDP("ret 4 (cap 8)", v6, RET(4));
        UDP("ret 1", v6, RET(1));
        UDP("ld len", v6, S(BPF_LD | BPF_W | BPF_LEN, 0), IS(24));
        UDP("ldh [4] udp len", v6, LDH(4), SUB(2), RETA);
        UDP("ldb [8] payload", v6, LDB(8), SUB('0'), ADD(10), RETA);
        UDP("ldb [24]", v6, LDB(24), RET(0xffff));
        UDP("ldb [23]", v6, LDB(23), IS('F'));
        UDP("ldx 2; ldh [x+2] (udp len)", v6, S(BPF_LDX | BPF_IMM, 2), S(BPF_LD | BPF_H | BPF_IND, 2), IS(24));
        UDP("ad protocol", v6, LDW(AD(PROTOCOL)), IS(v6 ? 0x86dd : 0x800));
        UDP("ad pkttype", v6, LDW(AD(PKTTYPE)), IS(0));
        UDP("ad ifindex", v6, LDW(AD(IFINDEX)), IS(1));
        UDP("ad hatype", v6, LDW(AD(HATYPE)), IS(772));
        UDP("ad mark", v6, LDW(AD(MARK)), IS(0));
        UDP("ad pay offset", v6, LDW(AD(PAY_OFFSET)), IS(8));
        UDP("ad vlan present", v6, LDW(AD(VLAN_TAG_PRESENT)), IS(0));
        UDP("ll ethertype", v6, LDH(SKF_LL_OFF + 12), IS(v6 ? 0x86dd : 0x800));
        UDP("ll dst", v6, LDW(SKF_LL_OFF), IS(0));
        UDP("ll src", v6, LDH(SKF_LL_OFF + 10), IS(0));
        UDP("ll past the end", v6, LDB(SKF_LL_OFF + (v6 ? 78 : 58)), RET(0xffff));
        UDP("ll last byte", v6, LDB(SKF_LL_OFF + (v6 ? 77 : 57)), IS('F'));
        UDP("net past the end", v6, LDB(SKF_NET_OFF + (v6 ? 64 : 44)), RET(0xffff));
        if (!v6) {
            UDP("net ver ihl", 0, LDB(SKF_NET_OFF), IS(0x45));
            UDP("net tot len", 0, LDH(SKF_NET_OFF + 2), IS(44));
            UDP("net ttl", 0, LDB(SKF_NET_OFF + 8), IS(64));
            UDP("net proto", 0, LDB(SKF_NET_OFF + 9), RETA);
            UDP("net saddr", 0, LDW(SKF_NET_OFF + 12), IS(0x7f000001));
            UDP("net daddr", 0, LDW(SKF_NET_OFF + 16), IS(0x7f000001));
            UDP("net udp len after msh", 0, S(BPF_LDX | BPF_B | BPF_MSH, SKF_NET_OFF), S(BPF_LD | BPF_H | BPF_IND, SKF_NET_OFF + 4),
                IS(24));
            UDP("msh then txa", 0, S(BPF_LDX | BPF_B | BPF_MSH, SKF_NET_OFF), S(BPF_MISC | BPF_TXA, 0), IS(20));
        } else {
            UDP("net version", 1, LDB(SKF_NET_OFF), S(BPF_ALU | BPF_RSH | BPF_K, 4), IS(6));
            UDP("net payload len", 1, LDH(SKF_NET_OFF + 4), IS(24));
            UDP("net next header", 1, LDB(SKF_NET_OFF + 6), RETA);
            UDP("net hop limit", 1, LDB(SKF_NET_OFF + 7), IS(64));
            UDP("net saddr low", 1, LDW(SKF_NET_OFF + 20), IS(1));
            UDP("net daddr", 1, LDW(SKF_NET_OFF + 24), IS(0));
            UDP("net daddr low", 1, LDB(SKF_NET_OFF + 39), ADD(8), RETA);
        }
    }

    // つけて、置きかえて、外す
    int r = socket(AF_INET, SOCK_DGRAM, 0), s = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t al = sizeof a;
    bind(r, (struct sockaddr *)&a, al);
    getsockname(r, (struct sockaddr *)&a, &al);
    struct sock_filter drop[] = {RET(0)}, keep2[] = {RET(10)};
    attach(r, drop, 1);
    urecv("udp drop", sendto(s, M, 16, 0, (struct sockaddr *)&a, al), r);
    attach(r, keep2, 1);
    urecv("udp replaced", sendto(s, M, 16, 0, (struct sockaddr *)&a, al), r);
    opt(r, SO_DETACH_FILTER, 0);
    urecv("udp detached", sendto(s, M, 16, 0, (struct sockaddr *)&a, al), r);
    // 0 バイトに切ったもの: MSG_TRUNC の答えも 0
    attach(r, drop, 1);
    attach(r, keep2, 1);
    struct sock_filter cut[] = {RET(8)};
    attach(r, cut, 1);
    sendto(s, M, 16, 0, (struct sockaddr *)&a, al);
    struct pollfd p = {.fd = r, .events = POLLIN};
    poll(&p, 1, 200);
    char buf[64];
    ssize_t n = recv(r, buf, sizeof buf, MSG_DONTWAIT | MSG_TRUNC);
    printf("udp cut to 0, MSG_TRUNC: %zd\n", n);
    close(r);
    close(s);
}

// ---- netlink (NETLINK_ROUTE): 答え、ACK、dump、組の知らせ、ほかのソケットから ----

static int nlsock(unsigned groups) {
    int fd = socket(AF_NETLINK, SOCK_RAW | SOCK_NONBLOCK, NETLINK_ROUTE);
    struct sockaddr_nl a = {.nl_family = AF_NETLINK, .nl_groups = groups};
    bind(fd, (struct sockaddr *)&a, sizeof a);
    return fd;
}

static unsigned nlport(int fd) {
    struct sockaddr_nl a;
    socklen_t l = sizeof a;
    getsockname(fd, (struct sockaddr *)&a, &l);
    return a.nl_pid;
}

// RTM_GETLINK (index の口、dump)
static int getlink(int fd, int index, int flags) {
    struct {
        struct nlmsghdr h;
        struct ifinfomsg i;
    } r = {.h = {.nlmsg_len = sizeof r, .nlmsg_type = RTM_GETLINK, .nlmsg_flags = NLM_F_REQUEST | flags, .nlmsg_seq = 1},
           .i = {.ifi_family = AF_UNSPEC, .ifi_index = index}};
    return send(fd, &r, sizeof r, 0) < 0 ? -errno : (int)sizeof r;
}

// 受けたデータグラムをみな出す: 長さ (64 より長ければ big)、型、NLMSG_ERROR ならその番号。dump なら 1 つめだけ
static void nlshow(const char *what, int fd, int first) {
    static unsigned char buf[65536];
    printf("%-30s", what);
    for (int k = 0;; k++) {
        ssize_t n = recv(fd, buf, sizeof buf, 0);
        if (n < 0) {
            if (k == 0)
                printf(" %s", en(errno));
            break;
        }
        struct nlmsghdr *h = (struct nlmsghdr *)buf;
        printf(n > 64 ? " [big" : " [%zd", n);
        if (n >= 6)
            printf(" t %d", h->nlmsg_type);
        if (n >= 20 && h->nlmsg_type == NLMSG_ERROR)
            printf(" e %d", ((struct nlmsgerr *)NLMSG_DATA(h))->error);
        printf("]");
        if (first) {
            while (recv(fd, buf, sizeof buf, 0) >= 0)
                ;
            break;
        }
    }
    printf("\n");
}

static void nlrun(const char *what, int index, int flags, struct sock_filter *f, int n) {
    int fd = nlsock(0);
    int e = n ? attach(fd, f, n) : 0;
    if (e) {
        printf("%-30s attach %s\n", what, en(e));
    } else {
        int r = getlink(fd, index, flags);
        if (r < 0)
            printf("%-30s send %s\n", what, en(-r));
        else
            nlshow(what, fd, flags & NLM_F_DUMP);
    }
    close(fd);
}
#define NL(what, index, flags, ...)                     \
    do {                                                \
        struct sock_filter f_[] = {__VA_ARGS__};        \
        nlrun(what, index, flags, f_, N(f_));           \
    } while (0)

// RTNLGRP_IPV4_MCADDR (6.14 から) の知らせを待つソケット
static int mclistener(void) {
    int fd = nlsock(0), g = 37;
    setsockopt(fd, SOL_NETLINK, NETLINK_ADD_MEMBERSHIP, &g, sizeof g);
    return fd;
}

// lo で 239.1.2.3 に入る・出る (RTM_NEWMULTICAST と RTM_DELMULTICAST の知らせ)
static int mcjoin(int fd, int o) {
    struct ip_mreqn m = {.imr_multiaddr.s_addr = htonl(0xef010203), .imr_ifindex = 1};
    return setsockopt(fd, IPPROTO_IP, o, &m, sizeof m) < 0 ? errno : 0;
}

static void nlruns(void) {
    nlrun("nl getlink lo, no filter", 1, NLM_F_ACK, NULL, 0);
    NL("nl getlink lo, ret 0", 1, NLM_F_ACK, RET(0));
    NL("nl getlink lo, ret -1", 1, NLM_F_ACK, RET(0xffffffff));
    NL("nl getlink lo, ret 20", 1, NLM_F_ACK, RET(20));
    NL("nl getlink lo, ret 1", 1, NLM_F_ACK, RET(1));
    NL("nl getlink lo, no ack, ret 20", 1, 0, RET(20));
    // nlmsg_type はホストの順 (little endian) なので、ldh は 8 ビットずらしたもの
    NL("nl drop newlink", 1, NLM_F_ACK, LDH(4), J(BPF_JMP | BPF_JEQ | BPF_K, RTM_NEWLINK << 8, 0, 1), RET(0), RET(0xffff));
    NL("nl keep newlink", 1, NLM_F_ACK, LDH(4), IS(RTM_NEWLINK << 8));
    NL("nl keep ack (ldb)", 1, NLM_F_ACK, LDB(4), IS(NLMSG_ERROR));
    NL("nl ld len", 1, NLM_F_ACK, S(BPF_LD | BPF_W | BPF_LEN, 0), IS(36));
    NL("nl ldw [16] ack error", 1, NLM_F_ACK, LDW(16), IS(0));
    NL("nl ifname attr at 32", 1, NLM_F_ACK, S(BPF_LD | BPF_IMM, 32), S(BPF_LDX | BPF_IMM, IFLA_IFNAME), LDW(AD(NLATTR)),
       IS(32));
    NL("nl ifname attr past the end", 1, NLM_F_ACK, S(BPF_LD | BPF_IMM, 33), S(BPF_LDX | BPF_IMM, IFLA_IFNAME),
       LDW(AD(NLATTR)), IS(0));
    NL("nl ad protocol", 1, NLM_F_ACK, LDW(AD(PROTOCOL)), IS(0));
    NL("nl ad pkttype", 1, NLM_F_ACK, LDW(AD(PKTTYPE)), IS(0));
    NL("nl ad ifindex (no dev)", 1, NLM_F_ACK, S(BPF_LD | BPF_IMM, 24), LDW(AD(IFINDEX)), RET(0));
    NL("nl ad mark", 1, NLM_F_ACK, LDW(AD(MARK)), IS(0));
    NL("nl getlink 999", 999, 0, S(BPF_LD | BPF_W | BPF_LEN, 0), RETA);
    NL("nl getlink 999, ret 0", 999, 0, RET(0));
    NL("nl getlink 999, ret 40", 999, 0, RET(40));
    NL("nl getlink 999, ret 20", 999, NLM_F_ACK, RET(20));
    NL("nl dump, ret 0", 0, NLM_F_DUMP, RET(0));
    NL("nl dump, ret 20", 0, NLM_F_DUMP, RET(20));
    NL("nl dump, ret -1", 0, NLM_F_DUMP, RET(0xffffffff));

    // SO_GET_FILTER、SO_DETACH_FILTER、SO_LOCK_FILTER
    int fd = nlsock(0);
    struct sock_filter two[] = {LDH(4), RETA};
    printf("nl attach %s\n", en(attach(fd, two, N(two))));
    get(fd, "nl len 0", 0);
    get(fd, "nl len 2", 2);
    printf("nl detach %s\n", en(opt(fd, SO_DETACH_FILTER, 0)));
    printf("nl detach again %s\n", en(opt(fd, SO_DETACH_FILTER, 0)));
    printf("nl lock 1 %s\n", en(opt(fd, SO_LOCK_FILTER, 1)));
    printf("nl attach locked %s\n", en(attach(fd, two, N(two))));
    nlshow("nl locked none, getlink", fd, 0);
    getlink(fd, 1, NLM_F_ACK);
    nlshow("nl locked none, getlink", fd, 0);
    close(fd);

    // 組 (RTNLGRP_IPV4_MCADDR) の知らせ: RTM_DELMULTICAST だけを受ける、20 バイトに切る
    int l1 = mclistener(), l2 = mclistener(), l3 = mclistener();
    struct sock_filter del[] = {LDH(4), IS(RTM_DELMULTICAST << 8)}, cut[] = {RET(20)};
    attach(l1, del, N(del));
    attach(l2, cut, N(cut));
    fd = socket(AF_INET, SOCK_DGRAM, 0);
    printf("nl join 239.1.2.3 on lo %s\n", en(mcjoin(fd, IP_ADD_MEMBERSHIP)));
    printf("nl leave %s\n", en(mcjoin(fd, IP_DROP_MEMBERSHIP)));
    close(fd);
    nlshow("nl group, only delmulticast", l1, 0);
    nlshow("nl group, ret 20", l2, 0);
    nlshow("nl group, no filter", l3, 0);
    close(l1);
    close(l2);
    close(l3);

    // ほかのソケットから (NETLINK_ROUTE では CAP_NET_ADMIN)
    int a = nlsock(0), b = nlsock(0);
    struct sockaddr_nl to = {.nl_family = AF_NETLINK, .nl_pid = nlport(b)};
    struct nlmsghdr h = {.nlmsg_len = 24, .nlmsg_type = 0x77};
    unsigned char m[24] = {0};
    memcpy(m, &h, sizeof h);
    struct sock_filter four[] = {RET(4)}, none[] = {RET(0)};
    attach(b, four, 1);
    char w[64];
    ssize_t s = sendto(a, m, sizeof m, 0, (struct sockaddr *)&to, sizeof to);
    snprintf(w, sizeof w, "nl to a socket, ret 4: %s", s < 0 ? en(errno) : "sent");
    nlshow(w, b, 0);
    attach(b, none, 1);
    s = sendto(a, m, sizeof m, 0, (struct sockaddr *)&to, sizeof to);
    snprintf(w, sizeof w, "nl to a socket, ret 0: %s", s < 0 ? en(errno) : "sent");
    nlshow(w, b, 0);
    close(a);
    close(b);
}

// ---- SO_ATTACH_REUSEPORT_CBPF: UDP と TCP の SO_REUSEPORT の組からプログラムの答えの番号のものをえらぶ ----

static int rattach(int fd, struct sock_filter *f, int n) {
    struct sock_fprog p = {.len = (unsigned short)n, .filter = f};
    return setsockopt(fd, SOL_SOCKET, SO_ATTACH_REUSEPORT_CBPF, &p, sizeof p) < 0 ? errno : 0;
}

static int rsock(int v6, int type, int reuseport) {
    int fd = socket(v6 ? AF_INET6 : AF_INET, type | SOCK_NONBLOCK, 0);
    if (reuseport)
        opt(fd, SO_REUSEPORT, 1);
    return fd;
}

// lo の port に bind (0 なら空いているもの)。答えはポート (しくじりは -errno)
static int rbind(int fd, int v6, int port) {
    struct sockaddr_storage ss = {0};
    socklen_t sl;
    if (v6) {
        struct sockaddr_in6 *a = (struct sockaddr_in6 *)&ss;
        a->sin6_family = AF_INET6;
        a->sin6_addr = in6addr_loopback;
        a->sin6_port = htons(port);
        sl = sizeof *a;
    } else {
        struct sockaddr_in *a = (struct sockaddr_in *)&ss;
        a->sin_family = AF_INET;
        a->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        a->sin_port = htons(port);
        sl = sizeof *a;
    }
    if (bind(fd, (struct sockaddr *)&ss, sl) < 0)
        return -errno;
    getsockname(fd, (struct sockaddr *)&ss, &sl);
    return ntohs(v6 ? ((struct sockaddr_in6 *)&ss)->sin6_port : ((struct sockaddr_in *)&ss)->sin_port);
}

// port へ len バイト (はじめのバイトは b) を送って、fds のどれが受けたか (名前は fds の番号。-1 は閉じたもの)。
// 名前に hash のあるものはハッシュでえらぶ (どれになるかは決まらない) ので、1 つが受けたら one
static void which(const char *what, int *fds, int n, int v6, int port, unsigned char b, int len) {
    int s = socket(v6 ? AF_INET6 : AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_storage ss = {0};
    socklen_t sl;
    if (v6) {
        struct sockaddr_in6 *a = (struct sockaddr_in6 *)&ss;
        a->sin6_family = AF_INET6;
        a->sin6_addr = in6addr_loopback;
        a->sin6_port = htons(port);
        sl = sizeof *a;
    } else {
        struct sockaddr_in *a = (struct sockaddr_in *)&ss;
        a->sin_family = AF_INET;
        a->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        a->sin_port = htons(port);
        sl = sizeof *a;
    }
    unsigned char m[16];
    memset(m, 'x', sizeof m);
    m[0] = b;
    sendto(s, m, len, 0, (struct sockaddr *)&ss, sl);
    close(s);
    struct pollfd p[8];
    for (int i = 0; i < n; i++)
        p[i] = (struct pollfd){.fd = fds[i], .events = POLLIN};
    poll(p, n, 200);
    printf("%s %-34s got by", v6 ? "rp6" : "rp ", what);
    int got = 0, hash = strstr(what, "hash") != NULL;
    char out[32] = "";
    for (int i = 0; i < n; i++) {
        char buf[64];
        if (fds[i] >= 0 && recv(fds[i], buf, sizeof buf, MSG_DONTWAIT) >= 0) {
            snprintf(out + strlen(out), sizeof out - strlen(out), " %d", i);
            got++;
        }
    }
    printf("%s\n", got == 0 ? " none" : hash && got == 1 ? " one" : out);
}

static void rerrs(void) {
    struct sock_filter ret0[] = {RET(0)}, bad[] = {S(BPF_LD | BPF_IMM, 1)};
    int fd = rsock(0, SOCK_DGRAM, 0);
    printf("rp unbound, no reuseport          %s\n", en(rattach(fd, ret0, 1)));
    printf("rp detach, no group, no reuseport %s\n", en(opt(fd, SO_DETACH_REUSEPORT_BPF, 0)));
    opt(fd, SO_REUSEPORT, 1);
    printf("rp detach, no group               %s\n", en(opt(fd, SO_DETACH_REUSEPORT_BPF, 0)));
    struct sock_fprog p = {.len = 1, .filter = ret0};
    printf("rp optlen 8                       %s\n",
           setsockopt(fd, SOL_SOCKET, SO_ATTACH_REUSEPORT_CBPF, &p, 8) < 0 ? en(errno) : "ok");
    printf("rp bad program                    %s\n", en(rattach(fd, bad, 1)));
    printf("rp unbound, reuseport             %s\n", en(rattach(fd, ret0, 1)));
    printf("rp detach                         %s\n", en(opt(fd, SO_DETACH_REUSEPORT_BPF, 0)));
    printf("rp detach again                   %s\n", en(opt(fd, SO_DETACH_REUSEPORT_BPF, 0)));
    printf("rp bind                           %s\n", rbind(fd, 0, 0) > 0 ? "ok" : "fail");
    printf("rp bound, reuseport               %s\n", en(rattach(fd, ret0, 1)));
    printf("rp lock filter                    %s\n", en(opt(fd, SO_LOCK_FILTER, 1)));
    printf("rp locked                         %s\n", en(rattach(fd, ret0, 1)));
    printf("rp detach locked                  %s\n", en(opt(fd, SO_DETACH_REUSEPORT_BPF, 0)));
    printf("rp detach locked again            %s\n", en(opt(fd, SO_DETACH_REUSEPORT_BPF, 0)));
    close(fd);
    fd = rsock(0, SOCK_DGRAM, 0);
    rbind(fd, 0, 0);
    printf("rp bound, no reuseport            %s\n", en(rattach(fd, ret0, 1)));
    opt(fd, SO_REUSEPORT, 1);
    printf("rp reuseport after bind           %s\n", en(rattach(fd, ret0, 1)));
    printf("rp detach, reuseport after bind   %s\n", en(opt(fd, SO_DETACH_REUSEPORT_BPF, 0)));
    close(fd);
    fd = socket(AF_UNIX, SOCK_DGRAM, 0);
    printf("rp unix                           %s\n", en(rattach(fd, ret0, 1)));
    printf("rp unix detach                    %s\n", en(opt(fd, SO_DETACH_REUSEPORT_BPF, 0)));
    close(fd);
    fd = rsock(0, SOCK_STREAM, 1);
    printf("rp tcp unbound, reuseport         %s\n", en(rattach(fd, ret0, 1)));
    rbind(fd, 0, 0);
    printf("rp tcp bound                      %s\n", en(rattach(fd, ret0, 1)));
    listen(fd, 1);
    printf("rp tcp listen                     %s\n", en(rattach(fd, ret0, 1)));
    printf("rp tcp detach                     %s\n", en(opt(fd, SO_DETACH_REUSEPORT_BPF, 0)));
    printf("rp tcp detach again               %s\n", en(opt(fd, SO_DETACH_REUSEPORT_BPF, 0)));
    close(fd);
    fd = rsock(0, SOCK_STREAM, 0);
    rbind(fd, 0, 0);
    listen(fd, 1);
    printf("rp tcp listen, no reuseport       %s\n", en(rattach(fd, ret0, 1)));
    close(fd);
}

#define RP(fd, ...)                                     \
    do {                                                \
        struct sock_filter f_[] = {__VA_ARGS__};        \
        int e_ = rattach(fd, f_, N(f_));                \
        if (e_)                                         \
            printf("rp attach %s\n", en(e_));           \
    } while (0)

static void rpick(int v6) {
    int fds[4];
    for (int i = 0; i < 3; i++)
        fds[i] = rsock(v6, SOCK_DGRAM, 1);
    int port = rbind(fds[0], v6, 0);
    rbind(fds[1], v6, port);
    rbind(fds[2], v6, port);
    fds[3] = -1;
    // 組のどれにつけても組のもの
    RP(fds[1], LDB(0), RETA);
    which("byte 0", fds, 3, v6, port, 0, 4);
    which("byte 1", fds, 3, v6, port, 1, 4);
    which("byte 2", fds, 3, v6, port, 2, 4);
    which("byte 3 (hash)", fds, 3, v6, port, 3, 4);
    which("byte 255 (hash)", fds, 3, v6, port, 255, 4);
    // データは UDP の頭のうしろから
    RP(fds[0], S(BPF_LD | BPF_W | BPF_LEN, 0), RETA);
    which("len 1", fds, 3, v6, port, 9, 1);
    which("len 2", fds, 3, v6, port, 9, 2);
    RP(fds[0], LDW(AD(PROTOCOL)), SUB(v6 ? 0x86dc : 0x7ff), RETA);
    which("ad protocol", fds, 3, v6, port, 9, 4);
    RP(fds[0], LDW(AD(PKTTYPE)), ADD(2), RETA);
    which("ad pkttype", fds, 3, v6, port, 9, 4);
    RP(fds[0], LDW(AD(IFINDEX)), RETA);
    which("ad ifindex", fds, 3, v6, port, 9, 4);
    RP(fds[0], LDH(SKF_NET_OFF + (v6 ? 4 : 2)), SUB(v6 ? 10 : 30), RETA);
    which("net len", fds, 3, v6, port, 9, 4);
    RP(fds[0], LDB(SKF_LL_OFF + 13), SUB(v6 ? 0xdc : 0), ADD(v6 ? 0 : 1), RETA);
    which("ll ethertype", fds, 3, v6, port, 9, 4);
    // えらんだもののフィルターはそのあと: 捨てても、ほかのものにはしない
    RP(fds[0], LDB(0), RETA);
    struct sock_filter drop[] = {RET(0)};
    attach(fds[1], drop, 1);
    which("byte 1, its filter drops", fds, 3, v6, port, 1, 4);
    opt(fds[1], SO_DETACH_FILTER, 0);
    // 外れたら最後のものがその穴へ
    close(fds[0]);
    fds[0] = -1;
    which("closed 0, byte 0", fds, 3, v6, port, 0, 4);
    which("closed 0, byte 1", fds, 3, v6, port, 1, 4);
    which("closed 0, byte 2 (hash)", fds, 3, v6, port, 2, 4);
    fds[3] = rsock(v6, SOCK_DGRAM, 1);
    rbind(fds[3], v6, port);
    which("added 3, byte 2", fds, 4, v6, port, 2, 4);
    // 組のプログラムを外す
    printf("rp%s detach %s\n", v6 ? "6" : " ", en(opt(fds[3], SO_DETACH_REUSEPORT_BPF, 0)));
    which("detached, byte 0 (hash)", fds, 4, v6, port, 0, 4);
    for (int i = 0; i < 4; i++)
        if (fds[i] >= 0)
            close(fds[i]);

    // bind する前につける: 組ができればそのまま、ほかの組に入れば組のもの
    int a[3];
    a[0] = rsock(v6, SOCK_DGRAM, 1);
    RP(a[0], RET(1));
    port = rbind(a[0], v6, 0);
    a[1] = rsock(v6, SOCK_DGRAM, 1);
    rbind(a[1], v6, port);
    which("attached before bind", a, 2, v6, port, 0, 4);
    a[2] = rsock(v6, SOCK_DGRAM, 1);
    RP(a[2], RET(2));
    rbind(a[2], v6, port);
    which("joined, its program dropped", a, 3, v6, port, 0, 4);
    for (int i = 0; i < 3; i++)
        close(a[i]);
}

// TCP: port に listen している fds へつないで、どれが受けたか (accept できたもの。名前に hash のあるものは which
// と同じ)
static void twhich(const char *what, int *fds, int n, int v6, int port) {
    int c = socket(v6 ? AF_INET6 : AF_INET, SOCK_STREAM, 0);
    struct sockaddr_storage ss = {0};
    socklen_t sl;
    if (v6) {
        struct sockaddr_in6 *a = (struct sockaddr_in6 *)&ss;
        a->sin6_family = AF_INET6;
        a->sin6_addr = in6addr_loopback;
        a->sin6_port = htons(port);
        sl = sizeof *a;
    } else {
        struct sockaddr_in *a = (struct sockaddr_in *)&ss;
        a->sin_family = AF_INET;
        a->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        a->sin_port = htons(port);
        sl = sizeof *a;
    }
    int r = connect(c, (struct sockaddr *)&ss, sl) < 0 ? errno : 0;
    struct pollfd p[8];
    for (int i = 0; i < n; i++)
        p[i] = (struct pollfd){.fd = fds[i], .events = POLLIN};
    poll(p, n, 200);
    printf("%s %-34s", v6 ? "rpt6" : "rpt ", what);
    if (r) {
        printf(" connect %s\n", en(r));
        close(c);
        return;
    }
    int got = 0, hash = strstr(what, "hash") != NULL;
    char out[32] = "";
    for (int i = 0; i < n; i++) {
        int a = fds[i] >= 0 ? accept(fds[i], NULL, NULL) : -1;
        if (a >= 0) {
            snprintf(out + strlen(out), sizeof out - strlen(out), " %d", i);
            got++;
            close(a);
        }
    }
    printf(" got by%s\n", got == 0 ? " none" : hash && got == 1 ? " one" : out);
    close(c);
}

// TCP の listen しているものの組: listen で組に入り (listen した順)、SYN の TCP の頭のうしろから動かす
static void tpick(int v6) {
    int fds[4], ip = v6 ? 40 : 20;
    for (int i = 0; i < 3; i++)
        fds[i] = rsock(v6, SOCK_STREAM, 1);
    int port = rbind(fds[0], v6, 0);
    rbind(fds[1], v6, port);
    rbind(fds[2], v6, port);
    for (int i = 0; i < 3; i++)
        listen(fds[i], 8);
    fds[3] = -1;
    RP(fds[2], RET(0));
    twhich("ret 0", fds, 3, v6, port);
    RP(fds[0], RET(1));
    twhich("ret 1", fds, 3, v6, port);
    RP(fds[0], RET(2));
    twhich("ret 2", fds, 3, v6, port);
    RP(fds[0], RET(3));
    twhich("ret 3 (hash)", fds, 3, v6, port);
    // SYN の中身はない
    RP(fds[0], S(BPF_LD | BPF_W | BPF_LEN, 0), ADD(1), RETA);
    twhich("len", fds, 3, v6, port);
    RP(fds[0], LDW(AD(PROTOCOL)), SUB(v6 ? 0x86dc : 0x7ff), RETA);
    twhich("ad protocol", fds, 3, v6, port);
    RP(fds[0], LDW(AD(PKTTYPE)), ADD(2), RETA);
    twhich("ad pkttype", fds, 3, v6, port);
    RP(fds[0], LDW(AD(IFINDEX)), RETA);
    twhich("ad ifindex", fds, 3, v6, port);
    RP(fds[0], LDB(SKF_NET_OFF + (v6 ? 6 : 9)), SUB(5), RETA);
    twhich("net protocol", fds, 3, v6, port);
    RP(fds[0], LDH(SKF_NET_OFF + (v6 ? 4 : 2)), SUB(v6 ? 38 : 58), RETA);
    twhich("net len", fds, 3, v6, port);
    RP(fds[0], LDB(SKF_NET_OFF + (v6 ? 7 : 8)), SUB(63), RETA);
    twhich("net ttl", fds, 3, v6, port);
    RP(fds[0], LDH(SKF_NET_OFF + ip + 2), SUB(port), ADD(2), RETA);
    twhich("tcp dport", fds, 3, v6, port);
    RP(fds[0], LDB(SKF_NET_OFF + ip + 12), S(BPF_ALU | BPF_RSH | BPF_K, 4), SUB(9), RETA);
    twhich("tcp doff", fds, 3, v6, port);
    RP(fds[0], LDB(SKF_NET_OFF + ip + 13), RETA);
    twhich("tcp flags", fds, 3, v6, port);
    RP(fds[0], LDB(SKF_LL_OFF + 13), SUB(v6 ? 0xdc : 0), ADD(v6 ? 0 : 1), RETA);
    twhich("ll ethertype", fds, 3, v6, port);
    // 外れたら最後のものがその穴へ
    close(fds[0]);
    fds[0] = -1;
    RP(fds[1], RET(0));
    twhich("closed 0, ret 0", fds, 3, v6, port);
    RP(fds[1], RET(1));
    twhich("closed 0, ret 1", fds, 3, v6, port);
    RP(fds[1], RET(2));
    twhich("closed 0, ret 2 (hash)", fds, 3, v6, port);
    fds[3] = rsock(v6, SOCK_STREAM, 1);
    rbind(fds[3], v6, port);
    listen(fds[3], 8);
    twhich("added 3, ret 2", fds, 4, v6, port);
    printf("rpt%s detach %s\n", v6 ? "6" : " ", en(opt(fds[3], SO_DETACH_REUSEPORT_BPF, 0)));
    twhich("detached (hash)", fds, 4, v6, port);
    for (int i = 0; i < 4; i++)
        if (fds[i] >= 0)
            close(fds[i]);

    // listen する前につける: 組ができればそのまま、ほかの組に入れば組のもの
    int a[3];
    a[0] = rsock(v6, SOCK_STREAM, 1);
    port = rbind(a[0], v6, 0);
    RP(a[0], RET(1));
    listen(a[0], 8);
    a[1] = rsock(v6, SOCK_STREAM, 1);
    rbind(a[1], v6, port);
    listen(a[1], 8);
    twhich("attached before listen", a, 2, v6, port);
    a[2] = rsock(v6, SOCK_STREAM, 1);
    rbind(a[2], v6, port);
    RP(a[2], RET(2));
    listen(a[2], 8);
    twhich("joined, its program dropped", a, 3, v6, port);
    for (int i = 0; i < 3; i++)
        close(a[i]);
}

// ---- raw の ICMP と ICMPv6: lo へ echo を送ると、raw のソケットは要求と答えを受ける。IPv4 は IP の頭から、IPv6 は
// ICMPv6 の頭から動かす。ping のソケット (SOCK_DGRAM の ICMP) は答えだけを ICMP の頭から (ping_rcv) ----

// 0 は raw の ICMP、1 は raw の ICMPv6、2 は ping
static const char *kname(int kind) {
    return kind == 2 ? "ping" : kind ? "raw6" : "raw ";
}

static unsigned short icsum(const unsigned char *p, int n) {
    unsigned long s = 0;
    for (int i = 0; i + 1 < n; i += 2)
        s += p[i] << 8 | p[i + 1];
    if (n & 1)
        s += p[n - 1] << 8;
    while (s >> 16)
        s = (s & 0xffff) + (s >> 16);
    return ~s & 0xffff;
}

// echo を送って、受けたものの ICMP の type と長さ
static void rawecho(const char *what, int fd, int kind) {
    int v6 = kind == 1;
    unsigned char m[64] = {0};
    m[0] = v6 ? 128 : 8;
    m[5] = 0x42;
    for (int i = 8; i < 64; i++)
        m[i] = i;
    if (!v6) {
        unsigned short c = icsum(m, sizeof m);
        m[2] = c >> 8;
        m[3] = c & 0xff;
    }
    struct sockaddr_storage ss = {0};
    socklen_t sl;
    if (v6) {
        struct sockaddr_in6 *a = (struct sockaddr_in6 *)&ss;
        a->sin6_family = AF_INET6;
        a->sin6_addr = in6addr_loopback;
        sl = sizeof *a;
    } else {
        struct sockaddr_in *a = (struct sockaddr_in *)&ss;
        a->sin_family = AF_INET;
        a->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        sl = sizeof *a;
    }
    printf("%s %-24s", kname(kind), what);
    if (sendto(fd, m, sizeof m, 0, (struct sockaddr *)&ss, sl) < 0) {
        printf(" send %s\n", en(errno));
        return;
    }
    int got = 0;
    for (;;) {
        struct pollfd p = {.fd = fd, .events = POLLIN};
        if (poll(&p, 1, got < 2 ? 100 : 0) <= 0)
            break;
        unsigned char b[256];
        int k = recv(fd, b, sizeof b, MSG_DONTWAIT);
        if (k < 0)
            break;
        int t = kind ? b[0] : k > 20 ? b[20] : -1;
        printf(" %d/%d", t, k);
        got++;
    }
    printf("%s\n", got ? "" : " none");
}

#define RW(fd, kind, what, ...)                                 \
    do {                                                        \
        struct sock_filter f_[] = {__VA_ARGS__};                \
        int e_ = attach(fd, f_, N(f_));                         \
        if (e_)                                                 \
            printf("%s attach %s\n", kname(kind), en(e_));      \
        rawecho(what, fd, kind);                                \
    } while (0)

// kind は rawecho と同じ。ping は Linux の net.ipv4.ping_group_range を広げてから (aios はだれでも)
static void rawrun(int kind) {
    int v6 = kind == 1;
    if (kind == 2) {
        int g = open("/proc/sys/net/ipv4/ping_group_range", O_WRONLY);
        if (g >= 0) {
            ssize_t w = write(g, "0 2147483647", 12);
            (void)w;
            close(g);
        }
    }
    int fd = kind == 2 ? socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP)
                       : socket(v6 ? AF_INET6 : AF_INET, SOCK_RAW, v6 ? IPPROTO_ICMPV6 : IPPROTO_ICMP);
    const char *k = kname(kind);
    if (fd < 0) {
        printf("%s socket %s\n", k, en(errno));
        return;
    }
    int t = v6 ? 129 : 0, ip = kind ? 0 : 20;
    rawecho("no filter", fd, kind);
    RW(fd, kind, "ret 0xffff", RET(0xffff));
    RW(fd, kind, "ret 0", RET(0));
    RW(fd, kind, "ret 30", RET(30));
    RW(fd, kind, "ret 1", RET(1));
    RW(fd, kind, "reply only", LDB(ip), J(BPF_JMP | BPF_JEQ | BPF_K, t, 0, 1), RET(0xffff), RET(0));
    RW(fd, kind, "len - 40", S(BPF_LD | BPF_W | BPF_LEN, 0), SUB(40), RETA);
    RW(fd, kind, "ad protocol", LDW(AD(PROTOCOL)), SUB(v6 ? 0x86b5 : 0x7d0), RETA);
    RW(fd, kind, "ad pkttype + 40", LDW(AD(PKTTYPE)), ADD(40), RETA);
    RW(fd, kind, "ad ifindex + 39", LDW(AD(IFINDEX)), ADD(39), RETA);
    RW(fd, kind, "ad hatype - 732", LDW(AD(HATYPE)), SUB(732), RETA);
    RW(fd, kind, "net protocol", LDB(SKF_NET_OFF + (v6 ? 6 : 9)), ADD(v6 ? 0 : 39), RETA);
    RW(fd, kind, "net len - 30", LDH(SKF_NET_OFF + (v6 ? 4 : 2)), SUB(30), RETA);
    RW(fd, kind, "net ttl", LDB(SKF_NET_OFF + (v6 ? 7 : 8)), RETA);
    RW(fd, kind, "ll ethertype", LDH(SKF_LL_OFF + 12), SUB(v6 ? 0x86b5 : 0x7d0), RETA);
    char g[16];
    snprintf(g, sizeof g, "%s get", kind == 2 ? "ping" : v6 ? "raw6" : "raw");
    get(fd, g, 8);
    printf("%s detach %s\n", k, en(opt(fd, SO_DETACH_FILTER, 0)));
    printf("%s detach again %s\n", k, en(opt(fd, SO_DETACH_FILTER, 0)));
    rawecho("detached", fd, kind);
    struct sock_filter drop[] = {RET(0)};
    printf("%s attach %s\n", k, en(attach(fd, drop, 1)));
    printf("%s lock %s\n", k, en(opt(fd, SO_LOCK_FILTER, 1)));
    printf("%s detach locked %s\n", k, en(opt(fd, SO_DETACH_FILTER, 0)));
    rawecho("locked", fd, kind);
    close(fd);
}

// ---- TCP (lo): 受けるものに tcp_filter (TCP の頭から動かし、TCP の頭より短くは切らない)。listen しているものは
// SYN に、つなぐものは SYN-ACK に、つながったものはデータに。落ちたものは送りなおしで届く。子は listen のものを
// 引きつぐ ----

static int tport = 7310;

static socklen_t tlo(int v6, int port, struct sockaddr_storage *ss) {
    memset(ss, 0, sizeof *ss);
    if (v6) {
        struct sockaddr_in6 *a = (struct sockaddr_in6 *)ss;
        a->sin6_family = AF_INET6;
        a->sin6_addr = in6addr_loopback;
        a->sin6_port = htons(port);
        return sizeof *a;
    }
    struct sockaddr_in *a = (struct sockaddr_in *)ss;
    a->sin_family = AF_INET;
    a->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    a->sin_port = htons(port);
    return sizeof *a;
}

static int tlisten(int v6, int port) {
    struct sockaddr_storage ss;
    socklen_t sl = tlo(v6, port, &ss);
    int l = socket(v6 ? AF_INET6 : AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    opt(l, SO_REUSEADDR, 1);
    if (bind(l, (struct sockaddr *)&ss, sl) < 0 || listen(l, 8) < 0)
        printf("tcp listen %s\n", en(errno));
    return l;
}

static int tconnect(int v6, int port) {
    struct sockaddr_storage ss;
    socklen_t sl = tlo(v6, port, &ss);
    int c = socket(v6 ? AF_INET6 : AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    if (connect(c, (struct sockaddr *)&ss, sl) < 0 && errno != EINPROGRESS)
        printf("tcp connect %s\n", en(errno));
    return c;
}

// ms まで待って、つながったか、listen しているほうで accept できたか (できたものを返す)
static int tdone(const char *what, int v6, int l, int c, int ms) {
    struct pollfd p = {.fd = c, .events = POLLOUT};
    int r = poll(&p, 1, ms), e = 0;
    socklen_t el = sizeof e;
    getsockopt(c, SOL_SOCKET, SO_ERROR, &e, &el);
    printf("%s %-28s %s", v6 ? "tcp6" : "tcp ", what, r > 0 && !e ? "connected" : r > 0 ? en(e) : "in progress");
    if (r > 0 && !e) {
        struct pollfd q = {.fd = l, .events = POLLIN};
        poll(&q, 1, 200);
    }
    int a = accept4(l, NULL, NULL, SOCK_NONBLOCK);
    printf(" accept %s\n", a >= 0 ? "ok" : en(errno));
    return a;
}

// listen しているものにつけて (side 0) か、つなぐものにつけて (side 1) つなぐ。get なら子の SO_GET_FILTER も
static void tconn(const char *what, int v6, int side, struct sock_filter *f, int n, int get_child) {
    int port = tport++;
    int l = tlisten(v6, port);
    int c = socket(v6 ? AF_INET6 : AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    int e = attach(side ? c : l, f, n);
    if (e)
        printf("tcp attach %s\n", en(e));
    struct sockaddr_storage ss;
    socklen_t sl = tlo(v6, port, &ss);
    if (connect(c, (struct sockaddr *)&ss, sl) < 0 && errno != EINPROGRESS)
        printf("tcp connect %s\n", en(errno));
    int a = tdone(what, v6, l, c, 200);
    if (a < 0) {
        // はずすと、送りなおしでつながる
        printf("%s detach %s\n", v6 ? "tcp6" : "tcp ", en(opt(side ? c : l, SO_DETACH_FILTER, 0)));
        a = tdone("  after detach", v6, l, c, 2500);
    }
    if (a >= 0 && get_child)
        get(a, v6 ? "tcp6 child" : "tcp child", 8);
    if (a >= 0)
        close(a);
    close(c);
    close(l);
}
#define TC(what, v6, side, ...)                      \
    do {                                             \
        struct sock_filter f_[] = {__VA_ARGS__};     \
        tconn(what, v6, side, f_, N(f_), 0);         \
    } while (0)

// ms のあいだ (合わせて) a から読んで got に足す (recv ごとに | でつなぐ)。5 バイトで終わり
static void trecv(int a, char *got, int *k, int ms) {
    struct timespec t0, t;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    while (*k < 5) {
        clock_gettime(CLOCK_MONOTONIC, &t);
        int left = ms - (int)((t.tv_sec - t0.tv_sec) * 1000 + (t.tv_nsec - t0.tv_nsec) / 1000000);
        struct pollfd p = {.fd = a, .events = POLLIN};
        if (left <= 0 || poll(&p, 1, left) <= 0)
            break;
        char b[8];
        int r = recv(a, b, sizeof b, 0);
        if (r <= 0)
            break;
        if (*k)
            strcat(got, "|");
        strncat(got, b, r);
        *k += r;
    }
}

// つながったものの受けるほうにつけて "hello" を送る。mode 0: 300 ms で届いたものと送り手の SIOCOUTQ、はずして 3 秒
// までに届いたもの。1: 300 ms で届いたものだけ (届かないまま)。2: 3 秒までにみな (フィルターが切ったものは送りなおしで
// 少しずつ届く)
static void tdata(const char *what, int v6, struct sock_filter *f, int n, int mode) {
    int port = tport++;
    int l = tlisten(v6, port);
    int c = tconnect(v6, port);
    int a = tdone(what, v6, l, c, 200);
    if (a < 0) {
        close(c);
        close(l);
        return;
    }
    int e = attach(a, f, n);
    if (e)
        printf("tcp attach %s\n", en(e));
    if (send(c, "hello", 5, 0) != 5)
        printf("tcp send %s\n", en(errno));
    char got[32] = "";
    int k = 0;
    for (int round = 0; round < (mode ? 1 : 2); round++) {
        trecv(a, got, &k, round || mode == 2 ? 3000 : 300);
        int q = -1;
        ioctl(c, TIOCOUTQ, &q);
        const char *when = round ? "then" : mode == 2 ? "in 3 s" : "in 300 ms";
        printf("%s   %-26s got \"%s\" outq %d\n", v6 ? "tcp6" : "tcp ", when, got, q);
        if (round == 0 && mode == 0)
            printf("%s detach %s\n", v6 ? "tcp6" : "tcp ", en(opt(a, SO_DETACH_FILTER, 0)));
    }
    close(a);
    close(c);
    close(l);
}
#define TD(what, v6, mode, ...)                      \
    do {                                             \
        struct sock_filter f_[] = {__VA_ARGS__};     \
        tdata(what, v6, f_, N(f_), mode);            \
    } while (0)

static void tfilt(int v6) {
    int proto = v6 ? 0x86dd : 0x800;
    TC("listen no filter", v6, 0, RET(0xffff));
    TC("listen ret 0", v6, 0, RET(0));
    TC("listen ret 1", v6, 0, RET(1));
    TC("listen dport", v6, 0, LDH(2), IS(tport));
    TC("listen other dport", v6, 0, LDH(2), IS(tport + 1));
    TC("listen ad protocol", v6, 0, LDW(AD(PROTOCOL)), IS(proto));
    TC("listen ad pkttype", v6, 0, LDW(AD(PKTTYPE)), IS(0));
    TC("listen ad ifindex", v6, 0, LDW(AD(IFINDEX)), IS(1));
    TC("listen net protocol", v6, 0, LDB(SKF_NET_OFF + (v6 ? 6 : 9)), IS(6));
    TC("listen ll ethertype", v6, 0, LDH(SKF_LL_OFF + 12), IS(proto));
    TC("connect ret 0", v6, 1, RET(0));
    TC("connect ret 1", v6, 1, RET(1));
    TC("connect syn-ack", v6, 1, LDB(13), IS(0x12));
    TC("connect sport", v6, 1, LDH(0), IS(tport));
    {
        struct sock_filter f[] = {LDH(2), IS(tport)};
        tconn("listen child", v6, 0, f, N(f), 1);
    }
    TD("data ret 0", v6, 0, RET(0));
    TD("data ret 1", v6, 1, RET(1));
    TD("data hdr + 2", v6, 2, LDB(12), S(BPF_ALU | BPF_RSH | BPF_K, 4), S(BPF_ALU | BPF_LSH | BPF_K, 2), ADD(2), RETA);
    TD("data psh", v6, 2, LDB(13), J(BPF_JMP | BPF_JSET | BPF_K, 0x08, 0, 1), RET(0xffff), RET(0));
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    checks();
    getdetach();
    unixrun();
    udpruns();
    nlruns();
    rerrs();
    rpick(0);
    rpick(1);
    tpick(0);
    tpick(1);
    rawrun(0);
    rawrun(1);
    // ping のソケットはだれでも作れる aios と、ping_group_range が 1 0 の Linux でちがうので root だけ
    if (geteuid() == 0)
        rawrun(2);
    // TCP につけるのは CAP_NET_ADMIN
    if (geteuid() == 0) {
        tfilt(0);
        tfilt(1);
    }
    return 0;
}
