// /dev/watchdog (Linux の drivers/watchdog/softdog.c と watchdog_dev.c。aios は kernel/src/watchdog.rs): 開けるのは 1 人、
// 'V' を書いてから閉じると止まる、ioctl、残りの秒数、/sys/class/misc/watchdog。鳴らさずに (鳴ると起こしなおす) 見る。
// 鳴るところは test/vm-boot.sh と test/mkusb.py --install
// 出すだけのテスト (root で: test/ldiff.sh --root watchdog)
//   aios の中で: sudo ./watchdog      aarch64-linux-gnu-gcc -O2 -static -o watchdog test/watchdog.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/watchdog.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>

#define DEV "/dev/watchdog"

static int fd;

static void val(const char *what, unsigned long req, int in) {
    int v = in, r = ioctl(fd, req, &v);
    printf("%s: %d errno %d val %#x\n", what, r, r ? errno : 0, v);
}

// 残りの秒数は、数えはじめてから少しでもたつと 1 へる: want か、その 1 つ前なら同じに見せる
static void left(int want) {
    int v = -1, r = ioctl(fd, WDIOC_GETTIMELEFT, &v);
    printf("timeleft: %d errno %d %s\n", r, r ? errno : 0, v == want || v == want - 1 ? "ok" : "wrong");
}

static void io(const char *what, ssize_t r) {
    printf("%s: %zd errno %d\n", what, r, r < 0 ? errno : 0);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    struct stat st;
    if (stat(DEV, &st))
        return printf("stat: errno %d\n", errno), 1;
    printf("chr %d %u:%u\n", S_ISCHR(st.st_mode), major(st.st_rdev), minor(st.st_rdev));
    char b[64];
    int s = open("/sys/class/misc/watchdog/uevent", O_RDONLY);
    ssize_t n = s < 0 ? 0 : read(s, b, sizeof b - 1);
    b[n > 0 ? n : 0] = 0;
    printf("uevent:\n%s", b);

    fd = open(DEV, O_WRONLY | O_CLOEXEC);
    io("open", fd < 0 ? -1 : 0);
    if (fd < 0)
        return 1;
    io("open twice", open(DEV, O_WRONLY));
    struct watchdog_info i;
    memset(&i, 0xaa, sizeof i);
    printf("support: %d options %#x version %u identity %s\n", ioctl(fd, WDIOC_GETSUPPORT, &i), i.options, i.firmware_version, i.identity);
    // 開いたのが、はじめの知らせ。読むと消える
    val("status", WDIOC_GETSTATUS, 0);
    val("status again", WDIOC_GETSTATUS, 0);
    val("bootstatus", WDIOC_GETBOOTSTATUS, 7);
    val("timeout", WDIOC_GETTIMEOUT, 0);
    left(60);
    val("set 30", WDIOC_SETTIMEOUT, 30);
    val("timeout", WDIOC_GETTIMEOUT, 0);
    left(30);
    val("set 0", WDIOC_SETTIMEOUT, 0);
    val("set 65536", WDIOC_SETTIMEOUT, 65536);
    val("set 65535", WDIOC_SETTIMEOUT, 65535);
    val("pretimeout", WDIOC_GETPRETIMEOUT, 7);
    val("set pretimeout", WDIOC_SETPRETIMEOUT, 5);
    io("a bad pointer", ioctl(fd, WDIOC_SETTIMEOUT, (void *)8));
    io("a bad pointer out", ioctl(fd, WDIOC_GETTIMEOUT, (void *)8));
    val("unknown", _IOR('W', 99, int), 0);
    val("temperature", WDIOC_GETTEMP, 0);
    val("keepalive", WDIOC_KEEPALIVE, 0);
    val("status", WDIOC_GETSTATUS, 0);
    // 書きこみ: 空は知らせでない。V は、さいごの書きこみにあったかだけ
    io("write nothing", write(fd, "", 0));
    val("status", WDIOC_GETSTATUS, 0);
    io("write V", write(fd, "xVx", 3));
    val("status", WDIOC_GETSTATUS, 0);
    io("write x", write(fd, "x", 1));
    val("status", WDIOC_GETSTATUS, 0);
    io("a bad buffer", write(fd, (void *)8, 1));
    io("read", read(fd, b, 1));
    struct pollfd p = {fd, POLLIN | POLLOUT, 0};
    int r = poll(&p, 1, 0);
    printf("poll: %d %#x\n", r, p.revents);
    io("lseek", lseek(fd, 0, SEEK_SET));
    // 止めて、また動かす
    val("disable", WDIOC_SETOPTIONS, WDIOS_DISABLECARD);
    val("timeleft", WDIOC_GETTIMELEFT, 7);
    val("status", WDIOC_GETSTATUS, 0);
    val("keepalive while stopped", WDIOC_KEEPALIVE, 0);
    val("status", WDIOC_GETSTATUS, 0);
    val("enable", WDIOC_SETOPTIONS, WDIOS_ENABLECARD);
    val("status", WDIOC_GETSTATUS, 0);
    left(65535);
    // V なしで閉じる: 数えつづける (65535 秒なので鳴らない)。また開いて、V で閉じれば止まる
    close(fd);
    fd = open(DEV, O_RDWR | O_CLOEXEC);
    io("open after a close without V", fd < 0 ? -1 : 0);
    val("status", WDIOC_GETSTATUS, 0);
    val("timeout stays", WDIOC_GETTIMEOUT, 0);
    val("set 60", WDIOC_SETTIMEOUT, 60);
    // fork した子が閉じても、親が持っているあいだは閉じたことにならない
    if (fork() == 0) {
        close(fd);
        _exit(0);
    }
    wait(NULL);
    io("still one owner", open(DEV, O_WRONLY));
    io("write V", write(fd, "V", 1));
    close(fd);
    fd = open(DEV, O_WRONLY | O_CLOEXEC);
    io("open after V", fd < 0 ? -1 : 0);
    val("status", WDIOC_GETSTATUS, 0);
    io("write V", write(fd, "V", 1));
    close(fd);
    // ふつうの人は開けない
    if (fork() == 0) {
        if (setgid(65534) || setuid(65534))
            _exit(1);
        io("open as nobody", open(DEV, O_WRONLY));
        _exit(0);
    }
    wait(NULL);
    return 0;
}
