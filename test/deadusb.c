// 答えなくなった USB のディスクから、カーネルがもどるか: test/deadusb.py の中で /init として動く (aios でも、手本の Linux でも)。
// どこで答えなくなるかは deadusb.py の NBD のサーバーが、読み書きする場所 (MiB) で決めている。ここでは、かかった時間と答えを言う
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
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
/// long_ なら 8 秒くりかえす (つながりを何度も切られながら)
static void files(int root, int long_) {
    const char *d = root ? "/w" : "/m";
    mkdir(d, 0755);
    if (!root && mount("/dev/sda", d, "ext4", 0, 0)) return (void)printf("deadusb: mount: %s\n", strerror(errno));
    double t = now(), *gap = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    int bad = 0, tick = fork();
    if (!tick) mlockall(MCL_CURRENT);  // このプログラムそのもののページも、だまるディスクから読むので、先に
    if (!tick) for (double a = now(), b;; a = b) {
        usleep(5000), b = now();
        if (b - a > *gap) *gap = b - a;
    }
    for (int p = 0; p < 4; p++) {
        if (fork()) continue;
        char n[40];
        int fails = 0;
        char *back = aligned_alloc(4096, 64 << 10);
        for (int i = 0; i < 40 || (long_ && now() < t + 8 && (i = 0, 1)); i++) {
            snprintf(n, sizeof n, "%s/f%d-%d", d, p, i);
            if (i % 5 == 2) put("/proc/sys/vm/drop_caches", "3\n");  // メタデータも、ディスクから読みなおす
            memset(buf, 'a' + (p * 40 + i) % 26, 64 << 10);
            int fd = open(n, O_RDWR | O_CREAT | O_TRUNC, 0644);
            if (fd < 0 || write(fd, buf, (i % 8 + 1) << 13) != (i % 8 + 1) << 13) fails++, printf("deadusb: %s: %s\n", n, strerror(errno));
            else if (i % 4 == 0 && fsync(fd)) fails++, printf("deadusb: fsync %s: %s\n", n, strerror(errno));
            if (fd >= 0 && (pread(fd, back, 64 << 10, 0) != (i % 8 + 1) << 13 || memcmp(back, buf, (i % 8 + 1) << 13))) fails++, printf("deadusb: %s: read back: %s\n", n, strerror(errno));
            close(fd);
        }
        _exit(fails);
    }
    for (int s, i = 0; i < 4; i++) wait(&s), bad += s != 0;
    sync();
    kill(tick, SIGKILL), waitpid(tick, 0, 0);
    printf("deadusb: the others waited %d ms at most\n", (int)(*gap * 1000));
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
    int many = strstr(c, "deadusb.files") != 0, r = put("/sys/block/sda/device/timeout", many ? "3\n" : "1\n");
    printf("deadusb: timeout %s s%s%s\n", get("/sys/block/sda/device/timeout"), r ? ": " : "", r ? strerror(-r) : "");
    many ? files(strstr(c, "root=/dev/sda") != 0, strstr(c, "deadusb.files=long") != 0) : strstr(c, "deadusb.cable") ? cable() : raw();
    printf("deadusb: done\n");
    sync();
    reboot(RB_POWER_OFF);
    for (;;) pause();
}
