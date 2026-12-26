// こわれた HID の report descriptor (USB や Bluetooth の装置が送ってくるもの) で、カーネルが落ちないか: /dev/uhid で装置を作り、
// report をいくつか送って、消す。決まったもの (Count や Size が大きすぎる、足りない、入れ子がおかしい) と、正しいものを
// でたらめに変えたもの (種は決まっている)。root で
//   ./badhid [SECS [SEED]]
// gcc -O2 -static -pthread -o badhid test/badhid.c
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <linux/uhid.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>

typedef uint8_t u8;
static uint64_t seed = 1;
static uint32_t rnd(void) { return (seed = seed * 6364136223846793005ull + 1442695040888963407ull) >> 33; }

// キーボードとマウスと音量 (test/uhid.c と同じ形)
static const u8 GOOD[] = {
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x19, 0x00, 0x2a, 0xff, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x06, 0x81, 0x00, 0xc0,
    0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x05, 0x15, 0x00, 0x25, 0x01,
    0x95, 0x08, 0x75, 0x01, 0x81, 0x02, 0x05, 0x01, 0x16, 0x01, 0xf8, 0x26, 0xff, 0x07, 0x75, 0x0c, 0x95, 0x02, 0x09, 0x30, 0x09, 0x31, 0x81, 0x06,
    0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x01, 0x09, 0x38, 0x81, 0x06, 0x05, 0x0c, 0x0a, 0x38, 0x02, 0x81, 0x06, 0xc0, 0xc0,
    0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x85, 0x03, 0x15, 0x00, 0x26, 0xff, 0x03, 0x19, 0x00, 0x2a, 0xff, 0x03, 0x75, 0x10, 0x95, 0x01, 0x81, 0x00, 0xc0,
};
// 番号のない report のマウス
static const u8 MOUSE[] = {0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x05, 0x09, 0x19, 0x01, 0x29, 0x03, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x03, 0x81, 0x02, 0x75, 0x05, 0x95, 0x01, 0x81, 0x01, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x02, 0x81, 0x06, 0xc0};

static const struct { const char *what; int n; u8 d[40]; } FIXED[] = {
    {"Report Count 0xffffffff of one bit", 18, {0x05, 0x09, 0x19, 0x01, 0x29, 0x08, 0x15, 0, 0x25, 1, 0x75, 1, 0x97, 0xff, 0xff, 0xff, 0xff, 0x81}},
    {"Report Count 0xffffffff (whole item)", 19, {0x05, 0x09, 0x19, 0x01, 0x29, 0x08, 0x15, 0, 0x25, 1, 0x75, 1, 0x97, 0xff, 0xff, 0xff, 0xff, 0x81, 2}},
    {"Report Size 0xffffffff", 19, {0x05, 0x01, 0x09, 0x30, 0x15, 0, 0x25, 1, 0x95, 1, 0x77, 0xff, 0xff, 0xff, 0xff, 0x81, 2, 0xc0}},
    {"Report Size 0 and Count 0xffff", 16, {0x05, 0x01, 0x09, 0x30, 0x15, 0, 0x25, 1, 0x75, 0, 0x96, 0xff, 0xff, 0x81, 2, 0xc0}},
    {"Size 0x10000 times Count 0x10000", 22, {0x05, 0x01, 0x09, 0x30, 0x15, 0, 0x25, 1, 0x77, 0, 0, 1, 0, 0x97, 0, 0, 1, 0, 0x81, 2, 0xc0}},
    {"many fields that add up", 38, {0x05, 0x09, 0x19, 1, 0x29, 8, 0x75, 32, 0x96, 0xff, 0xff, 0x81, 2, 0x81, 2, 0x81, 2, 0x81, 2, 0x81, 2, 0x81, 2, 0x81, 2, 0x81, 2, 0x81, 2, 0x81, 2, 0x81, 2, 0x81, 2, 0xc0}},
    {"Usage Minimum above Usage Maximum", 21, {0x05, 0x07, 0x2a, 0xff, 0xff, 0x1a, 0xff, 0xff, 0x2a, 0, 0, 0x15, 0, 0x25, 1, 0x75, 1, 0x95, 8, 0x81, 2}},
    {"a usage range of 0xffff0000", 23, {0x05, 0x07, 0x1b, 0, 0, 7, 0, 0x2b, 0xff, 0xff, 0xff, 0xff, 0x15, 0, 0x25, 1, 0x75, 8, 0x95, 8, 0x81, 0}},
    {"Logical Minimum above Logical Maximum", 24, {0x05, 0x01, 0x09, 0x30, 0x17, 0xff, 0xff, 0xff, 0x7f, 0x27, 0, 0, 0, 0x80, 0x75, 32, 0x95, 1, 0x81, 2, 0xc0}},
    {"End Collection first", 6, {0xc0, 0xc0, 0xc0, 0x81, 2, 0xc0}},
    {"Pop without Push", 5, {0xb4, 0xb4, 0x81, 2, 0xc0}},
    {"a long item that runs out", 3, {0xfe, 0xff, 0x01}},
    {"a cut item", 3, {0x05, 0x01, 0x97}},
    {"nothing", 0, {0}},
    {"one byte", 1, {0x05}},
};

static struct uhid_event e;
static int made, sent;

static void put(int fd, int size) { (void)!write(fd, &e, size); }

// 装置を作って、report をいくつか送り、消す
static void one(int fd, const u8 *d, int n) {
    memset(&e, 0, sizeof e);
    e.type = UHID_CREATE2;
    strcpy((char *)e.u.create2.name, "bad");
    e.u.create2.bus = 3 + rnd() % 3;
    e.u.create2.vendor = 0x1234, e.u.create2.product = rnd() & 0xffff;
    e.u.create2.rd_size = n;
    memcpy(e.u.create2.rd_data, d, n);
    if (write(fd, &e, sizeof e) < 0) return;
    made++;
    for (int i = 0; i < 6; i++) {
        memset(&e, 0, sizeof e);
        e.type = UHID_INPUT2;
        int len = (int[]){0, 1, 3, 8, rnd() % 64, 4096}[i];
        e.u.input2.size = len;
        for (int k = 0; k < len; k++) e.u.input2.data[k] = rnd();
        if (len && i != 4) e.u.input2.data[0] = 1 + rnd() % 3;
        put(fd, sizeof e);
        sent++;
    }
    // カーネルから来たもの (OPEN、START など) を捨てる
    struct pollfd p = {fd, POLLIN};
    while (poll(&p, 1, 0) > 0 && read(fd, &e, sizeof e) > 0) {}
    memset(&e, 0, sizeof e);
    e.type = UHID_DESTROY;
    put(fd, sizeof e);
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    int fd = open("/dev/uhid", O_RDWR | O_CLOEXEC | O_NONBLOCK), secs = argc > 1 ? atoi(argv[1]) : 10;
    if (argc > 2) seed = strtoull(argv[2], 0, 0);
    if (fd < 0) {
        printf(geteuid() ? "ok   needs root\n" : "FAIL /dev/uhid: %s\n", strerror(errno));
        return geteuid() == 0;
    }
    // でたらめなキーが、Alt + SysRq + e (みな終わらせる) や b (起こしなおす) にならないように
    char was[16] = "";
    int q = open("/proc/sys/kernel/sysrq", O_RDWR | O_CLOEXEC);
    if (q >= 0) (void)!read(q, was, sizeof was - 1), (void)!pwrite(q, "0", 1, 0);
    for (unsigned i = 0; i < sizeof FIXED / sizeof *FIXED; i++) {
        printf("at   %s\n", FIXED[i].what);
        one(fd, FIXED[i].d, FIXED[i].n);
        // 正しいもののあとにも
        u8 b[400];
        memcpy(b, GOOD, sizeof GOOD), memcpy(b + sizeof GOOD, FIXED[i].d, FIXED[i].n);
        one(fd, b, sizeof GOOD + FIXED[i].n);
    }
    struct timespec t0, t;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    int rounds = 0;
    static u8 b[HID_MAX_DESCRIPTOR_SIZE];
    do {
        const u8 *g = rnd() % 3 ? GOOD : MOUSE;
        int n = g == GOOD ? sizeof GOOD : sizeof MOUSE;
        memcpy(b, g, n);
        for (int k = 1 + rnd() % 6; k--;) {
            int at = rnd() % n;
            switch (rnd() % 5) {
            case 0: b[at] = rnd(); break;
            case 1: b[at] ^= 1 << rnd() % 8; break;
            case 2: b[at] = (u8[]){0, 1, 0x7f, 0x80, 0xff}[rnd() % 5]; break;
            case 3: { // 大きな値の項目に
                static const u8 tags[] = {0x97, 0x77, 0x17, 0x27, 0x1b, 0x2b, 0x0b, 0x87, 0x07, 0x37, 0x47, 0x57, 0x67};
                if (at + 5 > n) break;
                b[at] = tags[rnd() % sizeof tags];
                uint32_t v = (uint32_t[]){0xffffffff, 0x7fffffff, 0x80000000, 0x10000, rnd()}[rnd() % 5];
                memcpy(b + at + 1, &v, 4);
                break;
            }
            case 4: // ひとかたまりを写して長く
                if (n < 3000) { int l = rnd() % 40 + 1; if (at + l <= n) memmove(b + n, b + at, l), n += l; }
            }
        }
        if (rnd() % 8 == 0) n = rnd() % n;
        // たまに、とても長く
        if (n && rnd() % 64 == 0) while (n * 2 < (int)sizeof b) memcpy(b + n, b, n), n *= 2;
        one(fd, b, n);
        rounds++;
        clock_gettime(CLOCK_MONOTONIC, &t);
    } while (t.tv_sec - t0.tv_sec < secs);
    close(fd);
    // まだふつうの装置が作れるか
    fd = open("/dev/uhid", O_RDWR | O_CLOEXEC | O_NONBLOCK);
    int before = made;
    one(fd, MOUSE, sizeof MOUSE);
    close(fd);
    if (q >= 0) (void)!pwrite(q, was, strlen(was), 0), close(q);
    int bad = made != before + 1;
    printf("%s a good mouse at the end\nbadhid: %d descriptors, %d taken, %d reports, %d failed\n", bad ? "FAIL" : "ok  ", rounds, made, sent, bad);
    return bad;
}
