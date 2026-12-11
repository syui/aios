// virtio_input のドライバの unbind と bind (Linux の drivers/base/bus.c の unbind_store と bind_store、
// drivers/virtio/virtio_input.c の virtinput_remove と virtinput_probe): はなすと inputN と /dev/input/eventN が消え、
// 開いている fd は ENODEV (読んで待っている人も起きる。poll は POLLHUP | POLLERR)、装置の status は 0x1。つかみ
// なおすと新しい inputN (番号は通し) と、空いているいちばん小さい eventN。virtioN と inputN の番号と、装置の数は
// VM の装置で変わるので出さない (/sys/class/input の数ははじめとのちがい。キーボードを 1 つえらぶ)
// root で: test/ldiff.sh --root vinput。装置は 1 つ: 手本の Linux は LINUX_QEMU_ARGS='-device virtio-keyboard-device'、
// aios は AIOS_QEMU_ARGS に同じものを (modprobe virtio_input はこのテストがする)
//   aios の中で: sudo ./vinput      aarch64-linux-gnu-gcc -O2 -static -o vinput test/vinput.c
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define DRV "/sys/bus/virtio/drivers/virtio_input/"
#define DEVS "/sys/bus/virtio/devices/"

static int put(const char *p, const char *v) {
    int fd = open(p, O_WRONLY);
    if (fd < 0)
        return -errno;
    ssize_t n = write(fd, v, strlen(v));
    int e = n < 0 ? -errno : (int)n;
    close(fd);
    return e;
}

static const char *en(int e) {
    switch (e) {
    case ENODEV:
        return "ENODEV";
    case ENOENT:
        return "ENOENT";
    case EBUSY:
        return "EBUSY";
    case EAGAIN:
        return "EAGAIN";
    case EINVAL:
        return "EINVAL";
    case 0:
        return "0";
    }
    static char b[16];
    snprintf(b, sizeof b, "errno %d", e);
    return b;
}

// DIR の中で PREFIX ではじまるはじめの名前の数 (なければ -1)
static int num(const char *dir, const char *prefix) {
    DIR *d = opendir(dir);
    if (!d)
        return -1;
    struct dirent *e;
    int n = -1;
    while ((e = readdir(d)))
        if (!strncmp(e->d_name, prefix, strlen(prefix)) && e->d_name[strlen(prefix)] >= '0' &&
            e->d_name[strlen(prefix)] <= '9') {
            n = atoi(e->d_name + strlen(prefix));
            break;
        }
    closedir(d);
    return n;
}

// DIR の中の PREFIX ではじまる名前の数
static int count(const char *dir, const char *prefix) {
    DIR *d = opendir(dir);
    if (!d)
        return -1;
    struct dirent *e;
    int n = 0;
    while ((e = readdir(d)))
        n += !strncmp(e->d_name, prefix, strlen(prefix));
    closedir(d);
    return n;
}

static void show(const char *p, const char *label) {
    char b[128];
    int fd = open(p, O_RDONLY);
    if (fd < 0) {
        printf("  %s: %s\n", label, en(errno));
        return;
    }
    ssize_t n = read(fd, b, sizeof b - 1);
    close(fd);
    b[n > 0 ? n : 0] = 0;
    printf("  %s: %s", label, n > 0 ? b : "(empty)\n");
}

static int exists(const char *p) {
    struct stat st;
    return lstat(p, &st) == 0;
}

// はじめの /sys/class/input の inputN と eventN の数
static int inputs0 = -1, events0 = -1;

// virtioN のいまの様子。inputN の N と eventN の N を返す (なければ -1)
static void state(const char *when, const char *v, int *inp, int *ev) {
    char p[256], q[256];
    printf("%s\n", when);
    snprintf(p, sizeof p, DRV "%s", v);
    printf("  driver dir has it: %s\n", exists(p) ? "yes" : "no");
    snprintf(p, sizeof p, DEVS "%s/driver", v);
    printf("  device driver link: %s\n", exists(p) ? "yes" : "no");
    snprintf(p, sizeof p, DEVS "%s/status", v);
    show(p, "status");
    snprintf(p, sizeof p, DEVS "%s/input", v);
    *inp = num(p, "input");
    printf("  input dir: %s\n", exists(p) ? "yes" : "no");
    *ev = -1;
    if (*inp >= 0) {
        snprintf(q, sizeof q, "%s/input%d", p, *inp);
        *ev = num(q, "event");
        snprintf(q, sizeof q, "%s/input%d/name", p, *inp);
        show(q, "name");
    }
    int ni = count("/sys/class/input", "input"), ne = count("/sys/class/input", "event");
    if (inputs0 < 0)
        inputs0 = ni, events0 = ne;
    printf("  /sys/class/input: input %+d event %+d\n", ni - inputs0, ne - events0);
    if (*ev >= 0) {
        snprintf(p, sizeof p, "/dev/input/event%d", *ev);
        struct stat st;
        printf("  /dev/input/eventN: %s\n", stat(p, &st) == 0 ? (S_ISCHR(st.st_mode) ? "chr" : "?") : en(errno));
    }
}

// 外したあとの fd
static void gone(int fd) {
    struct input_event e[4];
    ssize_t n = read(fd, e, sizeof e);
    printf("  read: %zd %s\n", n, n < 0 ? en(errno) : "");
    struct pollfd pf = {fd, POLLIN | POLLOUT, 0};
    int r = poll(&pf, 1, 0);
    printf("  poll: %d revents %#x\n", r, pf.revents);
    char name[64];
    r = ioctl(fd, EVIOCGNAME(sizeof name), name);
    printf("  EVIOCGNAME: %d %s\n", r, r < 0 ? en(errno) : "");
    struct input_event w = {.type = EV_SYN};
    n = write(fd, &w, sizeof w);
    printf("  write: %zd %s\n", n, n < 0 ? en(errno) : "");
    n = write(fd, &w, 3);
    printf("  write short: %zd %s\n", n, n < 0 ? en(errno) : "");
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (access(DRV, F_OK) != 0 && system("modprobe virtio_input 2>/dev/null") != 0)
        printf("modprobe virtio_input failed\n");
    DIR *d = opendir(DRV);
    if (!d) {
        printf("no %s: %s\n", DRV, en(errno));
        return 1;
    }
    // キーボード (名前に Keyboard のあるもの) の virtioN
    char v[64] = "";
    struct dirent *e;
    while (!v[0] && (e = readdir(d))) {
        char p[512], b[128] = "";
        if (strncmp(e->d_name, "virtio", 6))
            continue;
        snprintf(p, sizeof p, DEVS "%s/input", e->d_name);
        int i = num(p, "input");
        snprintf(p, sizeof p, DEVS "%s/input/input%d/name", e->d_name, i);
        int fd = open(p, O_RDONLY);
        if (fd >= 0) {
            ssize_t n = read(fd, b, sizeof b - 1);
            b[n > 0 ? n : 0] = 0;
            close(fd);
        }
        if (strstr(b, "Keyboard"))
            snprintf(v, sizeof v, "%s", e->d_name);
    }
    closedir(d);
    printf("keyboard: %s\n", v[0] ? "yes" : "no");
    if (!v[0])
        return 1;
    // ドライバのファイル
    const char *files[] = {"bind", "uevent", "unbind"};
    for (int i = 0; i < 3; i++) {
        char p[128];
        struct stat st;
        snprintf(p, sizeof p, DRV "%s", files[i]);
        printf("  %s: %s %o\n", files[i], stat(p, &st) == 0 ? "file" : en(errno), st.st_mode & 0777);
    }
    int inp0, ev0, inp, ev;
    state("bound", v, &inp0, &ev0);
    char p[256];
    snprintf(p, sizeof p, "/dev/input/event%d", ev0);
    int fd = open(p, O_RDWR);
    int fd2 = open(p, O_RDONLY);
    char name[64] = "";
    int r = ioctl(fd, EVIOCGNAME(sizeof name), name);
    printf("open: %s %s, EVIOCGNAME %d %s\n", fd >= 0 ? "ok" : en(errno), fd2 >= 0 ? "ok" : en(errno), r, name);
    // 読んで待っている子 (はなすと ENODEV で起きる)
    pid_t c = fork();
    if (c == 0) {
        struct input_event b;
        ssize_t n = read(fd2, &b, sizeof b);
        _exit(n < 0 ? errno : 100 + (int)n);
    }
    struct timespec ts = {0, 200 * 1000 * 1000};
    nanosleep(&ts, NULL);
    // ちがうドライバの装置へ unbind (つかんでいないので ENODEV)
    DIR *all = opendir(DEVS);
    char other[64] = "";
    while (all && (e = readdir(all))) {
        if (strncmp(e->d_name, "virtio", 6))
            continue;
        char t[256], l[256];
        snprintf(t, sizeof t, DEVS "%s/driver", e->d_name);
        ssize_t k = readlink(t, l, sizeof l - 1);
        l[k > 0 ? k : 0] = 0;
        if (k > 0 && !strstr(l, "virtio_input")) {
            snprintf(other, sizeof other, "%s", e->d_name);
            break;
        }
    }
    if (all)
        closedir(all);
    if (other[0]) {
        r = put(DRV "unbind", other);
        printf("unbind other: %s\n", en(-r));
    }
    r = put(DRV "unbind", v);
    printf("unbind: %s\n", r > 0 ? "ok" : en(-r));
    int st = 0;
    waitpid(c, &st, 0);
    printf("waiting reader: %s\n", WIFEXITED(st) ? (WEXITSTATUS(st) >= 100 ? "read some" : en(WEXITSTATUS(st))) : "killed");
    r = put(DRV "unbind", v);
    printf("unbind again: %s\n", en(-r));
    state("unbound", v, &inp, &ev);
    printf("old fd\n");
    gone(fd);
    printf("bind nothing: %s\n", en(-put(DRV "bind", "virtio99")));
    if (other[0])
        printf("bind other: %s\n", en(-put(DRV "bind", other)));
    r = put(DRV "bind", v);
    printf("bind: %s\n", r > 0 ? "ok" : en(-r));
    r = put(DRV "bind", v);
    printf("bind again: %s\n", en(-r));
    state("rebound", v, &inp, &ev);
    printf("  input number: %s, event number: %s\n", inp > inp0 ? "new" : inp == inp0 ? "same" : "smaller",
           ev == ev0 ? "same" : "other");
    snprintf(p, sizeof p, "/dev/input/event%d", ev);
    int fd3 = open(p, O_RDONLY | O_NONBLOCK);
    name[0] = 0;
    r = ioctl(fd3, EVIOCGNAME(sizeof name), name);
    printf("open new: %s, EVIOCGNAME %d %s\n", fd3 >= 0 ? "ok" : en(errno), r, name);
    struct input_event b;
    ssize_t n = read(fd3, &b, sizeof b);
    printf("  read new: %zd %s\n", n, n < 0 ? en(errno) : "");
    printf("old fd after bind\n");
    gone(fd);
    close(fd);
    close(fd2);
    close(fd3);
    return 0;
}
