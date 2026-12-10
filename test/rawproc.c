// /proc/net/raw と /proc/net/raw6 (Linux の raw_seq_show と raw6_seq_show: プロトコルのバケツの順、同じバケツは新しい
// ものが先。番地は bind したものか connect で決まった送り元、ポートはプロトコル、st は 7 (CLOSE) か connect して 1)、
// sockstat の RAW と sockstat6 の RAW6。sl (バケツ) は NET ごとのでたらめ (net_hash_mix) で決まるので、伏せて ':' の
// 位置だけを見て、行はプロトコルごとに出す。inode は fstat の st_ino とくらべて名前に、rx_queue と ref と pointer は
// 伏せる (受けたものや作りかたで変わる)
// 出すだけのテスト: 手本の Linux は ip=dhcp の virtio-net (test/ldiff.sh --root --net rawproc)
//   aios の中で: ./rawproc (root)      aarch64-linux-gnu-gcc -O2 -static -o rawproc test/rawproc.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define MAXS 16
static struct {
    int fd;
    const char *name;
    unsigned long ino;
} socks[MAXS];
static int nsocks;

static void add(int fd, const char *name) {
    struct stat st;
    if (fd < 0) {
        printf("%s: errno %d\n", name, errno);
        return;
    }
    fstat(fd, &st);
    socks[nsocks].fd = fd;
    socks[nsocks].name = name;
    socks[nsocks].ino = st.st_ino;
    nsocks++;
}

static void drop(const char *name) {
    for (int i = 0; i < nsocks; i++)
        if (!strcmp(socks[i].name, name)) {
            close(socks[i].fd);
            socks[i] = socks[--nsocks];
            return;
        }
}

static const char *name_of(unsigned long ino) {
    for (int i = 0; i < nsocks; i++)
        if (socks[i].ino == ino)
            return socks[i].name;
    return NULL;
}

static void ms_sleep(int ms) {
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    nanosleep(&t, NULL);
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

// 1 行: 空白でわけた欄の場所を見て、sl と rx_queue と ref と pointer を伏せ、inode を名前に。ほかの欄は空白も
// そのまま出す
static void show_line(const char *line) {
    const char *start[16];
    int len[16], n = 0;
    for (const char *p = line; *p && *p != '\n' && n < 16;) {
        while (*p == ' ')
            p++;
        if (!*p || *p == '\n')
            break;
        start[n] = p;
        while (*p && *p != ' ' && *p != '\n')
            p++;
        len[n] = p - start[n];
        n++;
    }
    if (n < 13) {
        printf("  short: %s", line);
        return;
    }
    unsigned long ino = strtoul(start[9], NULL, 10);
    const char *nm = name_of(ino);
    if (!nm) {
        printf("  (another socket)\n");
        return;
    }
    // sl のあとから tx_queue: まで
    const char *colon = memchr(start[4], ':', len[4]);
    const char *after = start[0] + len[0];
    printf("  SL@%d:%.*sRX%.*s %s R P %.*s\n", (int)(after - 1 - line), (int)(colon + 1 - after), after, (int)(start[9] - (start[4] + len[4])),
           start[4] + len[4], nm, len[12], start[12]);
}

// ローカルの番地のポート (プロトコル)
static unsigned proto_of(const char *line) {
    const char *p = line;
    while (*p == ' ')
        p++;
    while (*p && *p != ' ')
        p++;
    while (*p == ' ')
        p++;
    const char *c = strchr(p, ':');
    return c ? strtoul(c + 1, NULL, 16) : 0;
}

static void show(const char *path) {
    FILE *f = fopen(path, "r");
    if (!f) {
        printf("%s: errno %d\n", path, errno);
        return;
    }
    static char lines[64][512];
    int n = 0;
    printf("%s:\n", path);
    while (n < 64 && fgets(lines[n], sizeof lines[n], f))
        n++;
    fclose(f);
    if (n)
        printf("  %s", lines[0]);
    // プロトコルの小さい順に、同じプロトコルはファイルの順に
    unsigned last = 0;
    for (;;) {
        unsigned next = 0x10000;
        for (int i = 1; i < n; i++) {
            unsigned p = proto_of(lines[i]);
            if (p > last && p < next)
                next = p;
        }
        if (next == 0x10000)
            break;
        for (int i = 1; i < n; i++)
            if (proto_of(lines[i]) == next)
                show_line(lines[i]);
        last = next;
    }
}

// sockstat と sockstat6 の RAW の行
static void sockstat(void) {
    const char *files[] = {"/proc/net/sockstat", "/proc/net/sockstat6"};
    for (int i = 0; i < 2; i++) {
        FILE *f = fopen(files[i], "r");
        char line[256];
        while (f && fgets(line, sizeof line, f))
            if (!strncmp(line, "RAW", 3))
                printf("  %s", line);
        if (f)
            fclose(f);
    }
}

static void all(const char *when) {
    printf("== %s\n", when);
    show("/proc/net/raw");
    show("/proc/net/raw6");
    sockstat();
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (!wait_slaac())
        printf("no SLAAC address\n");
    all("none");

    add(socket(AF_INET, SOCK_RAW, IPPROTO_ICMP), "icmp");
    add(socket(AF_INET, SOCK_RAW, IPPROTO_IGMP), "igmp");
    int b = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
    struct sockaddr_in a4 = {.sin_family = AF_INET};
    inet_pton(AF_INET, "127.0.0.1", &a4.sin_addr);
    printf("bind 127.0.0.1: %s\n", bind(b, (struct sockaddr *)&a4, sizeof a4) ? strerror(errno) : "ok");
    add(b, "icmp-bound");
    int c = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
    inet_pton(AF_INET, "10.0.2.2", &a4.sin_addr);
    a4.sin_port = htons(99);
    printf("connect 10.0.2.2: %s\n", connect(c, (struct sockaddr *)&a4, sizeof a4) ? strerror(errno) : "ok");
    add(c, "icmp-conn");

    add(socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6), "icmp6");
    int b6 = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    struct sockaddr_in6 a6 = {.sin6_family = AF_INET6};
    inet_pton(AF_INET6, "::1", &a6.sin6_addr);
    printf("bind ::1: %s\n", bind(b6, (struct sockaddr *)&a6, sizeof a6) ? strerror(errno) : "ok");
    add(b6, "icmp6-bound");
    int c6 = socket(AF_INET6, SOCK_RAW, IPPROTO_ICMPV6);
    inet_pton(AF_INET6, "fec0::2", &a6.sin6_addr);
    printf("connect fec0::2: %s\n", connect(c6, (struct sockaddr *)&a6, sizeof a6) ? strerror(errno) : "ok");
    add(c6, "icmp6-conn");
    all("seven");

    drop("icmp-bound");
    drop("icmp6");
    all("two closed");

    while (nsocks)
        drop(socks[0].name);
    all("all closed");
    return 0;
}
