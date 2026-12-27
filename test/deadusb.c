// 答えなくなった USB のディスクから、カーネルがもどるか: test/deadusb.py の中で /init として動く (aios でも、手本の Linux でも)。
// どこで答えなくなるかは deadusb.py の NBD のサーバーが、読み書きする場所 (MiB) で決めている。ここでは、かかった時間と答えを言う
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MB (1 << 20)
static char *buf;

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void modules(void) {
    char b[200];
    FILE *f = fopen("/mods/list", "r");  // Linux
    if (!f) syscall(SYS_init_module, "aios-module usb_storage", 23, "");
    while (f && fgets(b, sizeof b, f)) {
        b[strcspn(b, "\n")] = 0;
        int fd = open(b, O_RDONLY);
        if (syscall(SYS_finit_module, fd, "", 0)) printf("insmod %s: %s\n", b, strerror(errno));
        close(fd);
    }
}

static int put(const char *p, const char *s) {
    int fd = open(p, O_WRONLY), r = write(fd, s, strlen(s));
    close(fd);
    return r == (int)strlen(s) ? 0 : -errno;
}

static char *get(const char *p) {
    static char b[100];
    int fd = open(p, O_RDONLY), n = read(fd, b, sizeof b - 1);
    close(fd);
    b[n > 0 ? n : 0] = 0, b[strcspn(b, "\n")] = 0;
    return b;
}

/// ディスク p が出るか (want) 消えるまで、secs 秒まで
static int until(const char *p, int want, double secs) {
    for (double end = now() + secs; now() < end; usleep(20000)) if ((access(p, F_OK) == 0) == want) return 1;
    return 0;
}

// EIO のことばは、libc でちがう (glibc は Input/output error)
static void say(const char *what, long r, int e, double t, const char *more) {
    int ms = (now() - t) * 1000;
    usleep(200000);  // カーネルの言うことが、行のまん中に入らないように
    printf("deadusb: %s: %s%s in %d ms\n", what, r >= 0 ? "ok" : e == EIO ? "I/O error" : strerror(e), more, ms);
}

/// MiB mb の 4 KiB。読みは、どのセクタにも番号が入っている (deadusb.py)
static void io(const char *what, int fd, int mb, int wr) {
    unsigned *w = (unsigned *)buf;
    double t = now();
    errno = 0;
    if (wr) for (int i = 0; i < 1024; i++) w[i] = i % 128 ? 0x5a5a0000 + mb : mb * 2048 + i / 128;
    else memset(buf, 0, 4096);
    long r = wr ? pwrite(fd, buf, 4096, (off_t)mb * MB) : pread(fd, buf, 4096, (off_t)mb * MB);
    int e = errno, bad = 0;
    for (int i = 0; !wr && r > 0 && i < 8; i++) bad += w[i * 128] != mb * 2048 + i;
    say(what, r, e, t, bad ? " WRONG DATA" : r >= 0 && r != 4096 ? " SHORT" : "");
}

static void raw(void) {
    int fd = open("/dev/sda", O_RDWR | O_DIRECT);
    if (fd < 0) return (void)printf("deadusb: /dev/sda: %s\n", strerror(errno));
    io("plain read", fd, 0, 0);
    io("read, no answer once", fd, 1, 0);
    io("write, no answer once", fd, 2, 1);
    io("read it back", fd, 2, 0);
    io("arm the flush", fd, 6, 1);
    double t = now();
    long r = fsync(fd);
    say("flush, no answer once", r, errno, t, "");
    io("read, error once", fd, 5, 0);
    io("write, error once", fd, 8, 1);
    io("read, always an error", fd, 4, 0);
    io("read, never an answer", fd, 3, 0);
    io("plain read after it", fd, 0, 0);
    printf("deadusb: state %s\n", access("/sys/block/sda/device/state", 0) ? "gone" : get("/sys/block/sda/device/state"));
    if (access("/sys/block/sda", F_OK)) return;
    // 答えを待っているときに抜く (deadusb.py が、読みが来たら抜いて、2 秒あとにまたつなぐ)
    io("read, unplugged while waiting", fd, 7, 0);
    printf("deadusb: the disk went away: %s\n", until("/sys/block/sda", 0, 10) ? "yes" : "NO");
    io("read after the unplug", fd, 0, 0);
    close(fd);
    printf("deadusb: a new disk: %s\n", until("/sys/block/sda", 1, 10) || until("/sys/block/sdb", 1, 1) ? "yes" : "NO");
    usleep(300000);
    fd = open(access("/dev/sda", F_OK) ? "/dev/sdb" : "/dev/sda", O_RDWR | O_DIRECT);
    io("read from the new disk", fd, 0, 0);
    // ポートをリセットしても、装置が答えない (aios の /proc/ai/ctl の fail usb): 1 度だけなら、もう 1 度リセットする。いつもなら、
    // 抜いて差したことになって、別のディスクとして出る
    if (put("/sys/block/sda/device/timeout", "1\n") == 0 && put("/proc/ai/ctl", "fail pid 1 usb 1\n") == 0) {
        io("read, one more reset", fd, 9, 0);
        put("/proc/ai/ctl", "fail pid 1 usb 3\n");
        io("read, lost after the resets", fd, 10, 0);
        printf("deadusb: it came back as another disk: %s\n", until("/sys/block/sdb", 1, 10) ? "yes" : "NO");
        close(fd), usleep(300000), fd = open("/dev/sdb", O_RDWR | O_DIRECT);
        io("read from the disk that came back", fd, 0, 0);
    }
    // つないだとたんに答えないディスクがあっても、次につないだもの (キーボード) は、すぐ見える
    t = now();
    printf("deadusb: two more, please\n");
    int seen = 0;
    while (!seen && now() < t + 15) {
        char p[100];
        for (int i = 1; i < 9; i++) for (int k = 1; k < 3; k++) snprintf(p, sizeof p, "/sys/bus/usb/devices/%d-%d/product", k, i), seen |= !access(p, F_OK) && strstr(get(p), "Keyboard");
        usleep(20000);
    }
    say("a keyboard, next to a disk that does not answer", seen ? 0 : -1, ETIMEDOUT, t, "");
}

/// ときどき答えない (deadusb.py) ディスクの ext4 に、4 人で書いて fsync し、読みなおす。中身は deadusb.py も見る。aios では、その
/// ディスクが root (/w に)。そのあいだ、ディスクに触らない人が、いちばん長くて何 ms 動けなかったかも
/// long_ なら 8 秒くりかえす (つながりを何度も切られながら)。power なら、電気ごと切られて fsync がしくじるまで、新しいファイルを
/// 書いては fsync し、いくつ fsync できたかを言う
static void files(int root, int long_, int power) {
    const char *d = root ? "/w" : "/m";
    mkdir(d, 0755);
    if (!root && mount("/dev/sda", d, "ext4", 0, 0)) return (void)printf("deadusb: mount: %s\n", strerror(errno));
    double t = now(), *gap = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    int bad = 0, tick = fork();
    if (!tick) mlockall(MCL_CURRENT);  // このプログラムそのもののページも、だまるディスクから読むので、先に
    struct rusage was;
    getrusage(RUSAGE_SELF, &was);
    if (!tick) for (double a = now(), b;; a = b) {
        usleep(5000), b = now();
        if (b - a > *gap) *gap = b - a;
        // 長ければ、その場で (カーネルの言ったことのあいだに出る)。自分のページを読みなおしたのなら、フォルトの数が増えている
        struct rusage r;
        getrusage(RUSAGE_SELF, &r);
        if (b - a > 1) printf("deadusb: another process stood still for %d ms (%ld page faults, %ld from the disk, %ld times asleep)\n", (int)((b - a) * 1000), r.ru_minflt - was.ru_minflt, r.ru_majflt - was.ru_majflt, r.ru_nvcsw - was.ru_nvcsw);
        was = r;
    }
    for (int p = 0; p < 4; p++) {
        if (fork()) continue;
        char n[40];
        int fails = 0;
        char *back = aligned_alloc(4096, 64 << 10);
        for (int i = 0; power; i++) {
            snprintf(n, sizeof n, "%s/f%d-%d", d, p, i);
            memset(buf, 'a' + (p * 40 + i) % 26, 64 << 10);
            int fd = open(n, O_RDWR | O_CREAT, 0644), len = (i % 8 + 1) << 10;
            if (now() < t + 12 && fd >= 0 && write(fd, buf, len) == len && !fsync(fd) && !close(fd)) continue;
            usleep(p * 100000);
            printf("deadusb: kept %d %d: %s\n", p, i, now() < t + 12 ? strerror(errno) : "to the end");
            _exit(0);
        }
        for (int i = 0; i < 40 || (long_ && now() < t + 8 && (i = 0, 1)); i++) {
            snprintf(n, sizeof n, "%s/f%d-%d", d, p, i);
            if (i % 5 == 2) put("/proc/sys/vm/drop_caches", "3\n");  // メタデータも、ディスクから読みなおす
            memset(buf, 'a' + (p * 40 + i) % 26, 64 << 10);
            int fd = open(n, O_RDWR | O_CREAT | O_TRUNC, 0644);
            if (fd < 0 || write(fd, buf, (i % 8 + 1) << 13) != (i % 8 + 1) << 13) fails++, printf("deadusb: %s: %s\n", n, strerror(errno));
            else if (i % 4 == 0 && fsync(fd)) fails++, printf("deadusb: fsync %s: %s\n", n, strerror(errno));
            else if (i % 4 == 2) {  // 写しから書いて msync するのも
                char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
                if (m == MAP_FAILED || (memset(m, buf[0], 4096), msync(m, 4096, MS_SYNC))) fails++, printf("deadusb: msync %s: %s\n", n, strerror(errno));
                if (m != MAP_FAILED) munmap(m, 4096);
            }
            if (fd >= 0 && (pread(fd, back, 64 << 10, 0) != (i % 8 + 1) << 13 || memcmp(back, buf, (i % 8 + 1) << 13))) fails++, printf("deadusb: %s: read back: %s\n", n, strerror(errno));
            close(fd);
        }
        _exit(fails);
    }
    for (int s, i = 0; i < 4; i++) wait(&s), bad += s != 0;
    sync();
    kill(tick, SIGKILL), waitpid(tick, 0, 0);
    printf("deadusb: the others waited %d ms at most\n", (int)(*gap * 1000));
    // aios なら、カーネルが大きなロックを持ったままだったか (なければ、止まったのは QEMU: 装置のリセットは、だまった読み書きの終わりを待つ)
    FILE *f = fopen("/proc/bkl", "r");
    for (char l[1000]; f && fgets(l, sizeof l, f);) if (strstr(l, "放さずに持ちつづけた") || strstr(l, "眠らずに待った")) printf("deadusb: held: %s", l);
    if (f) fclose(f);
    if (!root && umount(d)) bad++, printf("deadusb: umount: %s\n", strerror(errno));
    printf("deadusb: files: %d failed in %d ms\n", bad, (int)((now() - t) * 1000));
}

/// USB 3 のポートの、つながりだけが切れる (SS.Inactive: deadusb.py が、行を見て切る)。装置は抜けていないので、同じディスクのまま、
/// 読み書きがつづくはず
static void cable(void) {
    int fd = open("/dev/sda", O_RDWR | O_DIRECT);
    if (fd < 0) return (void)printf("deadusb: /dev/sda: %s\n", strerror(errno));
    io("plain read", fd, 0, 0);
    printf("deadusb: cut: idle\n"), usleep(1500000);
    printf("deadusb: still the same disk: %s\n", until("/sys/block/sda", 1, 0.1) && !until("/sys/block/sdb", 1, 0.1) ? "yes" : "NO");
    io("read, cut while idle", fd, 1, 0);
    // 読みつづけているあいだに切る。もどしているところで、もう 1 度切るのも
    for (int k = 0; k < 2; k++) {
        double t = now(), most = 0;
        int n = 0, bad = 0;
        printf("deadusb: cut: %s\n", k ? "twice" : "busy");
        while (now() < t + 4) {
            double a = now();
            long r = pread(fd, buf, 4096, (off_t)(n++ % 8) * MB);
            bad += r != 4096 || *(unsigned *)buf != (n - 1) % 8 * 2048u;
            if (now() - a > most) most = now() - a;
        }
        printf("deadusb: reads, cut %s: %d bad, the longest %d ms\n", k ? "twice" : "once", bad, (int)(most * 1000));
    }
    io("write after it", fd, 2, 1);
    io("read it back", fd, 2, 0);
    // だれもいないポートのつながりが切れていて、そこへつなぐ
    printf("deadusb: cut: empty\n");
    printf("deadusb: a disk in the port that was cut: %s\n", until("/sys/block/sdb", 1, 10) ? "yes" : "NO");
    // warm reset でももどらない: 外れて、読みはエラー。直ってつなぎなおせば、また出る
    printf("deadusb: cut: dead\n"), usleep(500000);
    double t = now();
    long r = pread(fd, buf, 4096, 0);
    say("read, cut for good", r > 0 ? r : -1, r < 0 ? errno : EIO, t, "");
    printf("deadusb: the disk went away: %s\n", until("/sys/block/sda", 0, 15) ? "yes" : "NO");
    close(fd);
    printf("deadusb: cut: mended\n");
    printf("deadusb: a new disk: %s\n", until("/sys/block/sda", 1, 10) || until("/sys/block/sdc", 1, 1) ? "yes" : "NO");
}

/// つながっている USB のキーボードを開く (secs 秒まで待つ)
static int keyboard(double secs) {
    for (double end = now() + secs; now() < end; usleep(20000)) for (int i = 0; i < 32; i++) {
        char p[40], n[100] = "";
        snprintf(p, sizeof p, "/dev/input/event%d", i);
        int fd = open(p, O_RDONLY | O_NONBLOCK);
        if (fd >= 0 && ioctl(fd, EVIOCGNAME(sizeof n), n) > 0 && strstr(n, "USB Keyboard")) return fd;
        if (fd >= 0) close(fd);
    }
    return -1;
}

/// deadusb.py が key を押す (押しなおす) ので、それが fd に来るか
static void key(const char *what, int fd, const char *key, int code) {
    double t = now();
    int seen = 0, up = 0, e = 0;
    printf("deadusb: do: key %s\n", key);
    while (now() < t + 3 && !(seen && up) && !e) {
        struct pollfd f = {fd, POLLIN, 0};
        struct input_event ev;
        poll(&f, 1, 100);
        long r;
        while ((r = read(fd, &ev, sizeof ev)) == sizeof ev) if (ev.type == EV_KEY && ev.code == code) *(ev.value ? &seen : &up) = 1;
        if (r < 0 && errno != EAGAIN) e = errno;
    }
    printf("deadusb: %s: %s\n", what, e ? strerror(e) : !seen ? "nothing came" : up ? "ok" : "stuck");
}

/// ポートがおかしくなる (qemu-inactive.patch の usb-hub の glitch と、xHCI の +0x400): ハブの 1 にキーボード、2 にディスク (a)、
/// ルートのポート 2 にもう 1 つ (b)。sda と sdb のどちらになるかは、見つかった順
static void ports(void) {
    char at[300] = "";
    int k = keyboard(5), a = open("/dev/sda", O_RDWR | O_DIRECT), b = until("/dev/sdb", 1, 5) ? open("/dev/sdb", O_RDWR | O_DIRECT) : -1;
    if (readlink("/sys/block/sda", at, sizeof at - 1) > 0 && !strstr(at, "-1.2:")) { int x = a; a = b, b = x; }
    if (k < 0 || a < 0 || b < 0) return (void)printf("deadusb: keyboard %d, disks %d %d\n", k, a, b);
    key("a key", k, "a", KEY_A);
    // 雑音で止まったポート: 同じキーボードのまま、また使える
    printf("deadusb: do: hub 0x101\n"), usleep(1200000);
    key("a key after the port was disabled", k, "b", KEY_B);
    // 何も言わずに、しくじりつづける: 1 秒でリセットする。押したままのキーは、離したことになる
    printf("deadusb: do: hub 0x401\n"), usleep(100000);
    printf("deadusb: do: key c\n"), usleep(2500000);
    while (read(k, buf, 4096) > 0);
    key("a key after errors for a second", k, "d", KEY_D);
    // 電気を流しすぎて切れたポート: 入れなおして、数えなおす
    printf("deadusb: do: hub 0x201\n"), usleep(300000);
    key("the old keyboard, after its power was cut", k, "e", KEY_E);
    close(k), k = keyboard(5);
    key("the new keyboard", k, "f", KEY_F);
    // ディスクのポート
    io("read", a, 0, 0);
    printf("deadusb: do: hub 0x102\n"), usleep(500000);
    io("read after the port was disabled", a, 1, 0);
    // つなぎなおした (電気も切れた): キャッシュが空なら、そのまま。書いただけのものがあれば、次の fsync が言う
    for (int i = 0; i < 2; i++) {
        io("write", a, 2 + i, 1);
        double t = now();
        if (!i) say("fsync", fsync(a), errno, t, "");
        printf("deadusb: do: hub 0x802\n"), usleep(1500000);
        io(i ? "read, plugged again with writes in its cache" : "read, plugged again", a, 4 + i, 0);
        t = now(), errno = 0;
        long r = fsync(a);
        say(i ? "fsync, the writes are lost" : "fsync, nothing was lost", r, errno, t, "");
    }
    io("write it again", a, 3, 1);
    double t = now();
    long r = fsync(a);
    say("fsync of that", r, errno, t, "");
    // ルートのポート
    io("read the other disk", b, 0, 0);
    printf("deadusb: do: root 0x402\n"), usleep(1500000);
    io("read the other disk, after its power was cut", b, 1, 0);
    printf("deadusb: still the same disks: %s\n", !access("/sys/block/sda", F_OK) && !access("/sys/block/sdb", F_OK) && access("/sys/block/sdc", F_OK) ? "yes" : "NO");
}

/// 飛び飛びの 4 KiB を、w 人がいっしょに secs 秒: 読んだ (書いた) 数。中身がちがえば bad に
static long together(const char *dev, int w, double secs, int wr, int hole, int *bad) {
    struct { long n, eio, bad; } *sh = mmap(0, 64 * sizeof *sh, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    double end = now() + secs;
    for (int k = 0; k < w; k++) if (!fork()) {
        int fd = open(dev, O_RDWR | O_DIRECT);
        unsigned *p = mmap(0, 256 << 10, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0), x = 2463534242u + k * 7919;
        while (now() < end) {
            x ^= x << 13, x ^= x >> 17, x ^= x << 5;
            // 読みは前の半分 (どのセクタにも番号)、書きは後ろの半分に (人ごとに分けて、書いて読む)。4 MiB からの 1 MiB に始まるものは、いつもエラー
            int len = x % 5 ? 4096 : 65536, mb = wr ? 8 : 0, s = (wr ? (x / 8 % (2048 / w - 16) + 2048 / w * k) : x / 8 % 2032) * 8 + mb * 2048, holed = s >= 4 * 2048 && s < 5 * 2048;
            if (holed && !hole || s < 4 * 2048 && s + len / 512 > 4 * 2048) continue;
            if (wr) {
                for (int i = 0; i < len / 512; i++) p[i * 128] = s + i, p[i * 128 + 1] = x;
                if (pwrite(fd, p, len, s * 512L) != len) sh[k].bad++;
                memset(p, 0, len);
            }
            long r = pread(fd, p, len, s * 512L);
            if (holed) sh[k].eio += r < 0 && errno == EIO;
            if (holed ? r >= 0 : r != len) sh[k].bad++, printf("deadusb: %d bytes at sector %d: %ld (%s)\n", len, s, r, r < 0 ? strerror(errno) : holed ? "no error" : "short");
            for (int i = 0; r == len && i < len / 512; i++) if (p[i * 128] != s + i || wr && p[i * 128 + 1] != x) {
                sh[k].bad++, printf("deadusb: %d bytes at sector %d: %u, not %d\n", len, s + i, p[i * 128], s + i);
                break;
            }
            sh[k].n++;
        }
        _exit(0);
    }
    while (wait(0) > 0);
    long n = 0, eio = 0;
    for (int k = 0; k < w; k++) n += sh[k].n, eio += sh[k].eio, *bad += sh[k].bad;
    if (hole) printf("deadusb: errors among others: %s\n", eio > 0 ? "yes" : "no");
    munmap(sh, 64 * sizeof *sh);
    return n;
}

/// UAS: いくつも並べて出るか。読みは 1 つに 5 ms かかる
static void uas(void) {
    int bad = 0;
    printf("deadusb: a disk: %s\n", until("/dev/sda", 1, 20) ? "yes" : "no");
    printf("deadusb: driver %s, queue_depth %s\n", strrchr(realpath("/sys/block/sda/device/../../../driver", 0) ?: "/?", '/') + 1, get("/sys/block/sda/device/queue_depth"));
    long one = together("/dev/sda", 1, 2, 0, 0, &bad), eight = together("/dev/sda", 8, 2, 0, 0, &bad);
    printf("deadusb: reads by 1: %ld, by 8: %ld, %d bad\n", one, eight, bad);
    bad = 0;
    long w1 = together("/dev/sda", 1, 2, 1, 0, &bad), w8 = together("/dev/sda", 8, 2, 1, 0, &bad);
    printf("deadusb: writes by 1: %ld, by 8: %ld, %d bad\n", w1, w8, bad);
    bad = 0;
    long h = together("/dev/sda", 8, 4, 0, 1, &bad);
    printf("deadusb: reads with errors: %ld, %d bad\n", h, bad);
    bad = 0;
    long many = together("/dev/sda", 32, 3, 0, 0, &bad);
    printf("deadusb: reads by 32: %ld, %d bad\n", many, bad);
    bad = 0;
    // 1 つ (18 MiB のところ) が、はじめの 1 度は 3 秒答えない: リセットに巻きこまれた、ほかのものも、みな出しなおされる
    int fd = open("/dev/sda", O_RDWR | O_DIRECT), st;
    double t = now();
    if (!fork()) {
        long r = pread(fd, buf, 4096, 18L << 20);
        printf("deadusb: the silent one: %ld, %s, after %.1f s\n", r, r == 4096 && *(int *)buf == 18 * 2048 ? "right" : "wrong", now() - t);
        _exit(0);
    }
    long rest = together("/dev/sda", 8, 5, 0, 0, &bad);
    printf("deadusb: reads beside a silent one: %ld, %d bad\n", rest, bad);
    while (wait(&st) > 0);
    close(fd);
}

int main(void) {
    mount("devtmpfs", "/dev", "devtmpfs", 0, 0);
    if (fcntl(1, F_GETFD) < 0) for (int i = open("/dev/console", O_RDWR); i >= 0 && i < 2;) i = dup(i);
    setvbuf(stdout, 0, _IONBF, 0);
    mount("proc", "/proc", "proc", 0, 0), mount("sys", "/sys", "sysfs", 0, 0);
    buf = aligned_alloc(4096, 64 << 10);
    int fd = open("/proc/cmdline", O_RDONLY);
    char c[1000] = "";
    read(fd, c, sizeof c - 1), close(fd);
    modules();
    if (!until("/dev/sda", 1, 15)) printf("deadusb: no disk\n");
    usleep(300000);
    // どこに、どの速さでつながったか (USB のハブの下なら、2-1.4.1 など)
    char path[400] = "", speed[440];
    long n = readlink("/sys/block/sda", path, sizeof path - 1);
    char *end = n > 0 ? strstr(path, "/host") : 0;
    while (end && end > path && *--end != '/');
    if (end) *end = 0, snprintf(speed, sizeof speed, "/sys/block/%s/speed", path), printf("deadusb: at %s, %s Mb/s\n", strrchr(path, '/') + 1, get(speed));
    int many = strstr(c, "deadusb.files") != 0, r = put("/sys/block/sda/device/timeout", many ? "3\n" : "1\n");
    printf("deadusb: timeout %s s%s%s\n", get("/sys/block/sda/device/timeout"), r ? ": " : "", r ? strerror(-r) : "");
    many ? files(strstr(c, "root=/dev/sda") != 0, strstr(c, "deadusb.files=long") != 0, strstr(c, "deadusb.files=power") != 0) : strstr(c, "deadusb.cable") ? cable() : strstr(c, "deadusb.ports") ? ports() : strstr(c, "deadusb.uas") ? uas() : raw();
    printf("deadusb: done\n");
    sync();
    reboot(RB_POWER_OFF);
    for (;;) pause();
}
