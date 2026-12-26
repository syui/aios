// /dev/uhid (kernel/src/uhid.rs、Linux の drivers/hid/uhid.c) と DualSense のドライバ (playstation.rs、Linux の
// hid-playstation.c): マウスとキーボードとコントローラーを作って、書いた report が /dev/input/eventN から Linux と同じ
// イベントになって出るか、震えと LED の出力、/sys、消したあと
//   aios の中で: sudo ./uhid      aarch64-linux-gnu-gcc -O2 -static -o uhid test/uhid.c
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <linux/uhid.h>
#include <poll.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <unistd.h>

static int bad;
#define OK(c, ...) do { if (!(c)) { bad++; printf("FAIL %d: ", __LINE__); printf(__VA_ARGS__); puts(""); } } while (0)

// マウス (ID 2: ボタン 5、X と Y は 12 ビット、縦と横のホイール) とキー (ID 1) と音量 (ID 3: Consumer の配列)
static const uint8_t RD[] = {
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x19, 0x00, 0x2a, 0xff, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x06, 0x81, 0x00, 0xc0,
    0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x05, 0x15, 0x00, 0x25, 0x01,
    0x95, 0x08, 0x75, 0x01, 0x81, 0x02, 0x05, 0x01, 0x16, 0x01, 0xf8, 0x26, 0xff, 0x07, 0x75, 0x0c, 0x95, 0x02, 0x09, 0x30, 0x09, 0x31, 0x81, 0x06,
    0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x01, 0x09, 0x38, 0x81, 0x06, 0x05, 0x0c, 0x0a, 0x38, 0x02, 0x81, 0x06, 0xc0, 0xc0,
    0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x85, 0x03, 0x15, 0x00, 0x26, 0xff, 0x03, 0x19, 0x00, 0x2a, 0xff, 0x03, 0x75, 0x10, 0x95, 0x01, 0x81, 0x00, 0xc0,
};

// コントローラーの report 0x31 (77 バイト)
static const uint8_t PAD[] = {0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, 0x85, 0x31, 0x06, 0x00, 0xff, 0x09, 0x31, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x4d, 0x81, 0x02, 0xc0};

static int put(int fd, struct uhid_event *e) {
    return write(fd, e, sizeof *e) < 0 ? -errno : 0;
}

static int create(int fd, const char *name, int vendor, int product, int version, const void *rd, int n) {
    static struct uhid_event e;
    memset(&e, 0, sizeof e);
    e.type = UHID_CREATE2;
    strcpy((char *)e.u.create2.name, name);
    strcpy((char *)e.u.create2.phys, "00:11:22:33:44:55");
    strcpy((char *)e.u.create2.uniq, "66:77:88:99:aa:bb");
    e.u.create2.bus = BUS_BLUETOOTH;
    e.u.create2.vendor = vendor;
    e.u.create2.product = product;
    e.u.create2.version = version;
    e.u.create2.rd_size = n;
    memcpy(e.u.create2.rd_data, rd, n);
    return put(fd, &e);
}

static int input(int fd, const void *d, int n) {
    static struct uhid_event e;
    memset(&e, 0, sizeof e);
    e.type = UHID_INPUT2;
    e.u.input2.size = n;
    memcpy(e.u.input2.data, d, n);
    return put(fd, &e);
}

// 1 秒まで待って 1 つ読む (なければ type は ~0)
static struct uhid_event *get(int fd) {
    static struct uhid_event e;
    struct pollfd p = {fd, POLLIN, 0};
    memset(&e, 0, sizeof e);
    if (poll(&p, 1, 1000) <= 0 || read(fd, &e, sizeof e) != sizeof e)
        e.type = ~0u;
    return &e;
}

// 名前の合う evdev (1 秒まで待つ)。番号も
static int num;
static int find(const char *want) {
    for (int t = 0; t < 50; t++) {
        for (num = 0; num < 32; num++) {
            char p[64], name[256] = "";
            sprintf(p, "/dev/input/event%d", num);
            int fd = open(p, O_RDWR | O_NONBLOCK);
            if (fd < 0)
                continue;
            if (ioctl(fd, EVIOCGNAME(sizeof name), name) >= 0 && !strcmp(name, want))
                return fd;
            close(fd);
        }
        usleep(20000);
    }
    return -1;
}

// 溜まっているイベントを "種類:番号:値 " のならびに (MSC_SCAN ははぶく。SYN_REPORT は |、値が 1 なら /)
static char *events(int fd) {
    static char s[4096];
    struct input_event e;
    char *o = s;
    *o = 0;
    while (read(fd, &e, sizeof e) == sizeof e && o < s + 4000) {
        if (e.type == EV_MSC)
            continue;
        if (e.type == EV_SYN)
            o += sprintf(o, e.value ? "/" : "|");
        else
            o += sprintf(o, "%x:%x:%d ", e.type, e.code, e.value);
    }
    return s;
}

#define SAME(fd, want) do { char *s = events(fd); OK(!strcmp(s, want), "got \"%s\" want \"%s\"", s, want); } while (0)

// Linux の hid-generic は、マウスと、キーボード (と音量) を、べつの入力の装置に分ける (HID_QUIRK_INPUT_PER_APP)。aios は 1 つ
static int part(const char *name, int whole) {
    int n = num, fd = find(name);
    if (fd < 0)
        num = n;
    return fd < 0 ? dup(whole) : fd;
}

static uint32_t crc(uint8_t seed, const uint8_t *d, int n) {
    uint32_t c = ~0u;
    for (int i = -1; i < n; i++) {
        c ^= i < 0 ? seed : d[i];
        for (int k = 0; k < 8; k++)
            c = c >> 1 ^ (c & 1 ? 0xedb88320 : 0);
    }
    return ~c;
}

static void seal(uint8_t seed, uint8_t *d, int n) {
    uint32_t c = crc(seed, d, n - 4);
    memcpy(d + n - 4, &c, 4);
}

static int feature(int fd, int num, int size) {
    static struct uhid_event r;
    struct uhid_event *e = get(fd);
    OK(e->type == UHID_GET_REPORT && e->u.get_report.rnum == num && e->u.get_report.rtype == UHID_FEATURE_REPORT, "feature %x: type %d rnum %x", num, e->type, e->u.get_report.rnum);
    memset(&r, 0, sizeof r);
    r.type = UHID_GET_REPORT_REPLY;
    r.u.get_report_reply.id = e->u.get_report.id;
    r.u.get_report_reply.size = size;
    uint8_t *d = r.u.get_report_reply.data;
    d[0] = num;
    if (num == 9)
        for (int i = 0; i < 6; i++)
            d[1 + i] = 0xa0 + i;
    if (num == 0x20) {
        d[24] = 0x17;
        d[28] = 0x2a;
        d[44] = 21;
        d[45] = 2;
    }
    seal(0xa3, d, size);
    return put(fd, &r);
}

// OUTPUT の report (DualSense の 0x31)
static uint8_t *output(int fd) {
    struct uhid_event *e = get(fd);
    uint8_t *d = e->u.output.data;
    uint32_t c = crc(0xa2, d, 74);
    OK(e->type == UHID_OUTPUT && e->u.output.size == 78 && e->u.output.rtype == UHID_OUTPUT_REPORT, "output: type %d size %d", e->type, e->u.output.size);
    OK(d[0] == 0x31 && d[2] == 0x10 && !memcmp(d + 74, &c, 4), "output: %x %x %x", d[0], d[1], d[2]);
    return d + 3;
}

static int sysdir(const char *fmt, ...) {
    char p[256];
    va_list a;
    va_start(a, fmt);
    vsprintf(p, fmt, a);
    va_end(a);
    return access(p, F_OK);
}

static void mouse(void) {
    // ほかに入力の装置のない機械では、/dev/input も作るときにできる
    int ino = inotify_init1(IN_NONBLOCK), dir = inotify_add_watch(ino, "/dev/input", IN_CREATE) < 0;
    OK(!dir || inotify_add_watch(ino, "/dev", IN_CREATE) >= 0, "watch /dev: %s", strerror(errno));
    int u = open("/dev/uhid", O_RDWR);
    OK(u >= 0, "/dev/uhid: %s", strerror(errno));
    struct uhid_event e = {.type = UHID_DESTROY};
    OK(put(u, &e) == -EINVAL, "destroy before create");
    OK(input(u, "\2", 1) == -EINVAL, "input before create");
    OK(create(u, "Test Mouse", 0x46d, 0xb03a, 9, RD, 0) == -EINVAL, "empty descriptor");
    OK(create(u, "Test Mouse", 0x46d, 0xb03a, 9, RD, sizeof RD) == 0, "create: %s", strerror(errno));
    OK(create(u, "Test Mouse", 0x46d, 0xb03a, 9, RD, sizeof RD) == -EALREADY, "create again");
    struct uhid_event *g = get(u);
    OK(g->type == UHID_START && g->u.start.dev_flags == UHID_DEV_NUMBERED_INPUT_REPORTS, "START: type %d flags %llx", g->type, (long long)g->u.start.dev_flags);
    g = get(u);
    OK(g->type == UHID_OPEN, "OPEN: type %d", g->type);
    int fd = find("Test Mouse");
    OK(fd >= 0, "no evdev");
    char b[4096];
    int n = read(ino, b, sizeof b), seen = 0;
    char want[32];
    sprintf(want, dir ? "input" : "event%d", num);
    for (int o = 0; o < n; o += sizeof(struct inotify_event) + ((struct inotify_event *)(b + o))->len) {
        struct inotify_event *i = (void *)(b + o);
        seen |= i->mask == (IN_CREATE | (dir ? IN_ISDIR : 0)) && i->len && !strcmp(i->name, want);
    }
    OK(seen, "inotify: no IN_CREATE %s", want);
    struct input_id id;
    char s[64];
    ioctl(fd, EVIOCGID, &id);
    OK(id.bustype == BUS_BLUETOOTH && id.vendor == 0x46d && id.product == 0xb03a && id.version == 9, "id");
    OK(ioctl(fd, EVIOCGPHYS(sizeof s), s) > 0 && !strcmp(s, "00:11:22:33:44:55"), "phys %s", s);
    OK(ioctl(fd, EVIOCGUNIQ(sizeof s), s) > 0 && !strcmp(s, "66:77:88:99:aa:bb"), "uniq %s", s);
    OK(!sysdir("/sys/class/input/event%d/dev", num) && !sysdir("/sys/class/input/event%d/device/capabilities/rel", num), "/sys/class/input/event%d", num);
    events(fd);
    // 右へ 5、上へ 3、左のボタン
    input(u, (uint8_t[]){2, 1, 5, 0xd0, 0xff, 0, 0}, 7);
    SAME(fd, "1:110:1 2:0:5 2:1:-3 |");
    input(u, (uint8_t[]){2, 0, 0, 0, 0, 0xff, 2}, 7);
    SAME(fd, "1:110:0 2:8:-1 2:b:-120 2:6:2 2:c:240 |");
    // 短い report は、のこりが 0
    input(u, (uint8_t[]){2, 0x10}, 2);
    SAME(fd, "1:114:1 |");
    input(u, (uint8_t[]){2}, 1);
    SAME(fd, "1:114:0 |");
    int mouse = num, fk = part("Test Mouse Keyboard", fd);
    input(u, (uint8_t[]){3, 0xe9, 0}, 3);
    input(u, (uint8_t[]){3, 0, 0}, 3);
    SAME(fk, "1:73:1 |1:73:0 |");
    input(u, (uint8_t[]){1, 2, 4, 0, 0, 0, 0, 0}, 8);
    input(u, (uint8_t[]){1, 0, 0, 0, 0, 0, 0, 0}, 8);
    SAME(fk, "1:2a:1 1:1e:1 |1:2a:0 1:1e:0 |");
    // 止める (/sys の inhibited) と、押したままのキーは放したことになり、そのあとのイベントは来ない
    char path[64];
    sprintf(path, "/sys/class/input/event%d/device/inhibited", num);
    int inh = open(path, O_RDWR);
    sprintf(path, "/dev/input/event%d", num);
    int fd2 = open(path, O_RDWR | O_NONBLOCK);
    OK(inh >= 0 && fd2 >= 0, "%s: %s", path, strerror(errno));
    input(u, (uint8_t[]){1, 2, 4, 0, 0, 0, 0, 0}, 8);
    SAME(fk, "1:2a:1 1:1e:1 |");
    OK(write(inh, "1", 1) == 1, "inhibit: %s", strerror(errno));
    SAME(fk, "1:1e:0 1:2a:0 /");
    input(u, (uint8_t[]){1, 2, 4, 5, 0, 0, 0, 0}, 8);
    struct input_event key[2] = {{.type = EV_KEY, .code = KEY_Z, .value = 1}, {.type = EV_SYN}}, up[2] = {{.type = EV_KEY, .code = KEY_Z}, {.type = EV_SYN}};
    OK(write(fk, key, sizeof key) == sizeof key, "write while inhibited: %s", strerror(errno));
    SAME(fk, "");
    OK(write(inh, "0", 1) == 1, "uninhibit: %s", strerror(errno));
    input(u, (uint8_t[]){1, 0, 0, 0, 0, 0, 0, 0}, 8);
    SAME(fk, "");
    // evdev に書いたイベントも出る。ほかの fd がつかんでいる (EVIOCGRAB) あいだは、だれの書いたものも、つかんでいる fd にだけ
    OK(write(fk, key, sizeof key) == sizeof key && write(fk, up, sizeof up) == sizeof up, "write: %s", strerror(errno));
    SAME(fk, "1:2c:1 |1:2c:0 |");
    events(fd2);
    OK(ioctl(fd2, EVIOCGRAB, 1) == 0, "EVIOCGRAB: %s", strerror(errno));
    OK(write(fk, key, sizeof key) == sizeof key && write(fk, up, sizeof up) == sizeof up, "write while grabbed: %s", strerror(errno));
    SAME(fk, "");
    SAME(fd2, "1:2c:1 |1:2c:0 |");
    OK(write(fd2, key, sizeof key) == sizeof key && write(fd2, up, sizeof up) == sizeof up, "write by the grabber: %s", strerror(errno));
    SAME(fk, "");
    SAME(fd2, "1:2c:1 |1:2c:0 |");
    close(fd2);
    close(inh);
    close(fk);
    num = mouse;
    // Linux は止めると装置を閉じて (UHID_CLOSE)、もどすと開く
    struct pollfd more = {u, POLLIN, 0};
    while (poll(&more, 1, 100) > 0)
        read(u, &e, sizeof e);
    // 知らない番号の report は捨てる
    input(u, (uint8_t[]){9, 1, 2, 3}, 4);
    SAME(fd, "");
    e.type = UHID_DESTROY;
    OK(put(u, &e) == 0, "destroy");
    OK(get(u)->type == UHID_CLOSE, "CLOSE");
    OK(get(u)->type == UHID_STOP, "STOP");
    struct pollfd p = {fd, POLLIN, 0};
    OK(poll(&p, 1, 0) == 1 && p.revents & POLLHUP, "poll after destroy: %x", p.revents);
    OK(read(fd, s, 24) < 0 && errno == ENODEV, "read after destroy");
    OK(sysdir("/dev/input/event%d", num) && sysdir("/sys/class/input/event%d", num), "event%d is still there", num);
    close(fd);
    e.type = 99;
    OK(put(u, &e) == -EOPNOTSUPP, "unknown type");
    close(u);
    close(ino);
}

static void dualsense(void) {
    int u = open("/dev/uhid", O_RDWR);
    OK(create(u, "Test Pad", 0x54c, 0xce6, 0x100, PAD, sizeof PAD) == 0, "create");
    OK(get(u)->type == UHID_START, "START");
    OK(get(u)->type == UHID_OPEN, "OPEN");
    feature(u, 0x09, 20);
    feature(u, 0x20, 64);
    feature(u, 0x05, 41);
    uint8_t *c = output(u);
    OK(c[38] == 2 && c[41] == 2, "light out: %x %x", c[38], c[41]);
    c = output(u);
    OK(c[1] == 0x14 && c[43] == 4 && c[44] == 0 && c[45] == 0 && c[46] == 128, "lights: %x %x %d", c[1], c[43], c[46]);
    int fd = find("Test Pad");
    OK(fd >= 0, "no evdev");
    struct input_id id;
    struct input_absinfo a;
    char s[64];
    ioctl(fd, EVIOCGID, &id);
    OK(id.version == 0x8100, "version %x", id.version);
    OK(ioctl(fd, EVIOCGUNIQ(sizeof s), s) > 0 && !strcmp(s, "a5:a4:a3:a2:a1:a0"), "uniq %s", s);
    OK(ioctl(fd, EVIOCGABS(ABS_X), &a) == 0 && a.value == 128 && a.maximum == 255, "ABS_X %d %d", a.value, a.maximum);
    OK(ioctl(fd, EVIOCGABS(ABS_HAT0X), &a) == 0 && a.minimum == -1 && a.maximum == 1, "HAT0X");
    uint8_t r[78] = {0x31, 0, 128, 128, 128, 128, 0, 0, 1, 8};
    seal(0xa1, r, 78);
    input(u, r, 78);
    SAME(fd, "");
    r[2] = 0;
    r[7] = 255;
    r[9] = 0x22; // × と、十字の右
    r[10] = 0x08; // R2
    r[11] = 1; // PS
    seal(0xa1, r, 78);
    input(u, r, 78);
    SAME(fd, "3:0:0 3:5:255 3:10:1 1:130:1 1:139:1 1:13c:1 |");
    // CRC32 のちがうものと、小さな report (0x01) は捨てる
    r[2] = 77;
    input(u, r, 78);
    input(u, (uint8_t[]){1, 9, 9, 9, 9, 8, 0, 0, 0, 0}, 10);
    SAME(fd, "");
    // 震え: 100 ms で止まる。強さは 2 つの上の 8 ビット (版 2.21 なので valid_flag2)
    int n;
    OK(ioctl(fd, EVIOCGEFFECTS, &n) == 0 && n == 16, "effects %d", n);
    struct ff_effect f = {.type = FF_RUMBLE, .id = -1, .replay = {100, 0}, .u.rumble = {0x8000, 0x4000}};
    OK(ioctl(fd, EVIOCSFF, &f) == 0 && f.id == 0, "EVIOCSFF: %s, id %d", strerror(errno), f.id);
    struct input_event e = {.type = EV_FF, .code = f.id, .value = 1};
    OK(write(fd, &e, sizeof e) == sizeof e, "play");
    c = output(u);
    OK(c[0] == 2 && c[38] == 4 && c[2] == 0x40 && c[3] == 0x80, "rumble: %x %x %x %x", c[0], c[38], c[2], c[3]);
    c = output(u);
    OK(c[0] == 2 && c[2] == 0 && c[3] == 0, "rumble stop: %x %x", c[2], c[3]);
    // ひとの置いたものは消せない。閉じると止まる
    f.id = -1;
    f.replay.length = 0;
    int fd2 = find("Test Pad");
    OK(ioctl(fd2, EVIOCSFF, &f) == 0 && f.id == 1, "second effect %d", f.id);
    OK(ioctl(fd, EVIOCRMFF, 1) < 0 && errno == EACCES, "EVIOCRMFF of another: %s", strerror(errno));
    OK(ioctl(fd, EVIOCRMFF, 16) < 0 && errno == EINVAL, "EVIOCRMFF 16: %s", strerror(errno));
    e.code = 1;
    write(fd2, &e, sizeof e);
    c = output(u);
    OK(c[3] == 0x80, "second rumble %x", c[3]);
    close(fd2);
    c = output(u);
    OK(c[3] == 0, "rumble after close %x", c[3]);
    f.type = FF_CONSTANT;
    f.id = -1;
    OK(ioctl(fd, EVIOCSFF, &f) < 0 && errno == EINVAL, "FF_CONSTANT: %s", strerror(errno));
    // マイクを消すボタン
    r[11] = 4;
    r[2] = 0;
    seal(0xa1, r, 78);
    input(u, r, 78);
    c = output(u);
    OK(c[1] == 3 && c[8] == 1 && c[9] == 0x10, "mic: %x %x %x", c[1], c[8], c[9]);
    close(u);
    OK(read(fd, s, 24) < 0 && errno == ENODEV, "read after close");
    close(fd);
}

// キーボードの LED (Linux の hidinput_led_worker): evdev に EV_LED を書くと、装置へ出力の report が出る。変わらないものと、ない LED は出ない
static void leds(int id) {
    // キー 6 つと、出力に LED 5 つ (NumLock、CapsLock、ScrollLock、Compose、Kana)、その前に 3 ビットの空き。0x85 と 0x07 は Report ID
    static const uint8_t KB[] = {
        0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x07, 0x05, 0x07, 0x15, 0x00, 0x26, 0xff, 0x00, 0x19, 0x00, 0x2a, 0xff, 0x00, 0x75, 0x08, 0x95, 0x06, 0x81, 0x00,
        0x95, 0x03, 0x75, 0x01, 0x91, 0x01, 0x05, 0x08, 0x25, 0x01, 0x19, 0x01, 0x29, 0x05, 0x95, 0x05, 0x91, 0x02, 0xc0,
    };
    uint8_t rd[sizeof KB];
    int n = 0;
    for (unsigned i = 0; i < sizeof KB; i++)
        if (id || (i != 6 && i != 7))
            rd[n++] = KB[i];
    int u = open("/dev/uhid", O_RDWR);
    OK(create(u, "Test LEDs", 0x46d, 0xb03b, 1, rd, n) == 0, "create: %s", strerror(errno));
    struct uhid_event *g = get(u);
    OK(g->type == UHID_START && g->u.start.dev_flags == (id ? UHID_DEV_NUMBERED_INPUT_REPORTS | UHID_DEV_NUMBERED_OUTPUT_REPORTS : 0), "START: type %d flags %llx", g->type, (long long)g->u.start.dev_flags);
    int fd = find("Test LEDs");
    OK(fd >= 0, "no evdev");
    uint16_t has = 0;
    OK(ioctl(fd, EVIOCGBIT(EV_LED, sizeof has), &has) > 0 && has == 0x1f, "EV_LED bits %x", has);
    // (キーボードは、コンソールが開くので OPEN が先に来る。コンソールが LED を消すこともある)
    while (poll(&(struct pollfd){u, POLLIN, 0}, 1, 200) > 0)
        get(u);
    // CapsLock、それに NumLock も、CapsLock だけ消す、NumLock も消す
    static const struct { int code, on, want; } T[] = {{LED_CAPSL, 1, 2}, {LED_NUML, 1, 3}, {LED_CAPSL, 0, 1}, {LED_KANA, 1, 0x11}, {LED_KANA, 0, 1}, {LED_NUML, 0, 0}};
    for (unsigned i = 0; i < sizeof T / sizeof *T; i++) {
        struct input_event e[2] = {{.type = EV_LED, .code = T[i].code, .value = T[i].on}, {.type = EV_SYN}};
        events(fd);
        OK(write(fd, e, sizeof e) == sizeof e, "write: %s", strerror(errno));
        g = get(u);
        uint8_t *d = g->u.output.data;
        OK(g->type == UHID_OUTPUT && g->u.output.size == 1 + !!id && g->u.output.rtype == UHID_OUTPUT_REPORT, "led %d: type %d size %d", i, g->type, g->u.output.size);
        OK((!id || d[0] == 7) && d[!!id] == T[i].want << 3, "led %d: %x %x", i, d[0], d[1]);
        char want[32];
        sprintf(want, "11:%x:%d |", T[i].code, T[i].on);
        SAME(fd, want);
        // もう 1 度おなじものと、ない LED (Suspend)
        OK(write(fd, e, sizeof e) == sizeof e, "write again: %s", strerror(errno));
        e[0].code = LED_SUSPEND;
        e[0].value = 1;
        OK(write(fd, e, sizeof e) == sizeof e, "write a LED it has not: %s", strerror(errno));
        SAME(fd, "");
        OK(poll(&(struct pollfd){u, POLLIN, 0}, 1, 50) == 0, "led %d: something for no change", i);
    }
    close(fd);
    close(u);
}

static void axis(int fd, int code, int min, int max, int fuzz, int flat) {
    struct input_absinfo a = {0};
    OK(ioctl(fd, EVIOCGABS(code), &a) == 0 && a.minimum == min && a.maximum == max && a.fuzz == fuzz && a.flat == flat, "axis %x: %d to %d, fuzz %d, flat %d", code, a.minimum, a.maximum, a.fuzz, a.flat);
}

// ふつうのゲームパッド (HID の決まりだけで読めるもの) と、キーボードの電源のキー (System Control)
static void gamepad(void) {
    static const uint8_t GP[] = {
        // 1: スティック 2 つ (16 ビットの X、Y、Z、Rz)、十字キー (0 から 7、ほかは真ん中)、ボタン 20、アクセルとブレーキ (10 ビット)、Start、Select
        0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, 0x85, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x32, 0x09, 0x35, 0x15, 0x00, 0x27, 0xff, 0xff, 0x00, 0x00, 0x75, 0x10, 0x95, 0x04, 0x81, 0x02,
        0x09, 0x39, 0x25, 0x07, 0x75, 0x04, 0x95, 0x01, 0x81, 0x42, 0x05, 0x09, 0x19, 0x01, 0x29, 0x14, 0x25, 0x01, 0x75, 0x01, 0x95, 0x14, 0x81, 0x02,
        0x05, 0x02, 0x09, 0xc4, 0x09, 0xc5, 0x26, 0xff, 0x03, 0x75, 0x0a, 0x95, 0x02, 0x81, 0x02, 0x05, 0x01, 0x09, 0x3d, 0x09, 0x3e, 0x25, 0x01, 0x75, 0x01, 0x95, 0x02, 0x81, 0x02,
        0x95, 0x02, 0x81, 0x03, 0xc0,
        // 2: 電源、スリープ、起こす
        0x05, 0x01, 0x09, 0x80, 0xa1, 0x01, 0x85, 0x02, 0x19, 0x81, 0x29, 0x83, 0x95, 0x03, 0x81, 0x02, 0x95, 0x05, 0x81, 0x03, 0xc0,
    };
    int u = open("/dev/uhid", O_RDWR);
    OK(create(u, "Test Pad", 0x46d, 0xb03c, 1, GP, sizeof GP) == 0, "create: %s", strerror(errno));
    int fd = find("Test Pad");
    OK(fd >= 0, "no evdev");
    uint8_t keys[KEY_CNT / 8] = {0};
    uint64_t abs = 0;
    ioctl(fd, EVIOCGBIT(EV_KEY, sizeof keys), keys);
    ioctl(fd, EVIOCGBIT(EV_ABS, sizeof abs), &abs);
#define HAS(c) (keys[(c) / 8] >> (c) % 8 & 1)
    OK(HAS(BTN_GAMEPAD) && HAS(BTN_GAMEPAD + 15) && HAS(BTN_TRIGGER_HAPPY1) && HAS(BTN_TRIGGER_HAPPY4) && !HAS(BTN_TRIGGER_HAPPY5) && !HAS(BTN_MISC) && !HAS(BTN_JOYSTICK), "buttons");
    OK(abs == (1 << ABS_X | 1 << ABS_Y | 1 << ABS_Z | 1 << ABS_RZ | 1 << ABS_GAS | 1 << ABS_BRAKE | 1 << ABS_HAT0X | 1 << ABS_HAT0Y), "axes %llx", (long long)abs);
    axis(fd, ABS_X, 0, 65535, 255, 4095);
    axis(fd, ABS_RZ, 0, 65535, 255, 4095);
    axis(fd, ABS_GAS, 0, 1023, 3, 63);
    axis(fd, ABS_HAT0X, -1, 1, 0, 0);
    axis(fd, ABS_HAT0Y, -1, 1, 0, 0);
    // (手本の Linux は、2 つめの装置を作りおわるまで、届いた report を捨てる)
    usleep(100000);
    events(fd);
    // 右のほうへたおす。十字キーは上、それから右下、左上、真ん中
    uint8_t d[] = {1, 0, 0xc0, 0, 0x80, 0, 0x80, 0, 0x80, 0x00, 0, 0, 0, 0, 0};
    input(u, d, sizeof d);
    SAME(fd, "3:0:49152 3:1:32768 3:2:32768 3:5:32768 3:11:-1 |");
    d[9] = 3;
    input(u, d, sizeof d);
    SAME(fd, "3:10:1 3:11:1 |");
    d[9] = 7;
    input(u, d, sizeof d);
    SAME(fd, "3:10:-1 3:11:-1 |");
    d[9] = 8;
    input(u, d, sizeof d);
    SAME(fd, "3:10:0 3:11:0 |");
    // 小さなゆれは伝えない (fuzz 255 の半分まで)、それより大きければ寄せて
    d[1] = 100;
    input(u, d, sizeof d);
    SAME(fd, "");
    d[1] = 200;
    input(u, d, sizeof d);
    SAME(fd, "3:0:49202 |");
    input(u, d, sizeof d);
    SAME(fd, "");
    d[1] = 0, d[2] = 0x10;
    input(u, d, sizeof d);
    SAME(fd, "3:0:4096 |");
    // ボタン 1、16、17、20、アクセル 1023、ブレーキ 512、Start、Select
    d[9] = 0x18, d[11] = 0x08;
    input(u, d, sizeof d);
    SAME(fd, "1:130:1 1:13f:1 |");
    d[9] = 8, d[11] = 0x90, d[12] = 0xff, d[13] = 0x03, d[14] = 0x38;
    input(u, d, sizeof d);
    SAME(fd, "1:130:0 1:13f:0 1:2c0:1 1:2c3:1 3:9:1023 3:a:512 1:13b:1 1:13a:1 |");
    int f2 = part("Test Pad System Control", fd);
    events(f2);
    input(u, (uint8_t[]){2, 1}, 2);
    input(u, (uint8_t[]){2, 0}, 2);
    input(u, (uint8_t[]){2, 6}, 2);
    input(u, (uint8_t[]){2, 0}, 2);
    SAME(f2, "1:74:1 |1:74:0 |1:8e:1 1:8f:1 |1:8e:0 1:8f:0 |");
    close(f2);
    close(fd);
    close(u);
}

int main(void) {
    mouse();
    leds(0);
    leds(1);
    gamepad();
    dualsense();
    printf("uhid: %d failed\n", bad);
    return bad != 0;
}
