// hw_random (Linux の drivers/char/hw_random/core.c): /dev/hwrng (misc 10:183) と /sys/class/misc/hw_random の
// rng_available、rng_current、rng_selected、rng_quality と、virtio_rng のドライバの unbind と bind (Linux の
// drivers/base/bus.c の unbind_store と bind_store: ドライバが外れると rng は none、/dev/hwrng は ENODEV)。
// misc の装置の /sys (Linux の drivers/char/misc.c: /sys/class/misc と /sys/devices/virtual/misc、/sys/dev/char の
// 10:N) は aios にある fuse、hw_random、loop-control を
// 出すだけのテスト (root で: test/ldiff.sh --root hwrng。手本の Linux は LINUX_QEMU_ARGS='-device virtio-rng-device')
//   aios の中で: sudo ./hwrng      aarch64-linux-gnu-gcc -O2 -static -o hwrng test/hwrng.c
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

#define CLS "/sys/class/misc/hw_random/"
#define DRV "/sys/bus/virtio/drivers/virtio_rng/"

static void cat(const char *p) {
    char b[256];
    int fd = open(p, O_RDONLY);
    if (fd < 0) {
        printf("  %s: errno %d\n", p, errno);
        return;
    }
    ssize_t n = read(fd, b, sizeof b - 1);
    close(fd);
    if (n < 0) {
        printf("  %s: read errno %d\n", p, errno);
        return;
    }
    b[n] = 0;
    // virtio_rng.N の N は装置の順で変わるので、数は出さない
    for (char *s = b; *s; s++)
        if (s[0] == '.' && s[1] >= '0' && s[1] <= '9')
            s[1] = 'N';
    printf("  %s: %s", strncmp(p, CLS, strlen(CLS)) ? p + strlen("/sys/class/misc/") : p + strlen(CLS), n ? b : "(empty)\n");
}

static void dev(void) {
    struct stat st;
    if (stat("/dev/hwrng", &st) < 0)
        printf("  /dev/hwrng: stat errno %d\n", errno);
    else
        printf("  /dev/hwrng: %s %u:%u mode %o\n", S_ISCHR(st.st_mode) ? "chr" : "?", major(st.st_rdev), minor(st.st_rdev),
               st.st_mode & 07777);
    int fd = open("/dev/hwrng", O_RDONLY);
    if (fd < 0) {
        printf("  open /dev/hwrng: errno %d\n", errno);
        return;
    }
    char b[64];
    ssize_t n = read(fd, b, sizeof b);
    printf("  read /dev/hwrng: %zd%s\n", n, n < 0 ? (errno == ENODEV ? " ENODEV" : " ?") : "");
    int fl = fcntl(fd, F_GETFL);
    fcntl(fd, F_SETFL, fl | O_NONBLOCK);
    n = read(fd, b, 8);
    printf("  read nonblock: %s\n", n > 0 ? "some" : n == 0 ? "0" : errno == EAGAIN ? "EAGAIN" : errno == ENODEV ? "ENODEV" : "?");
    printf("  write: %zd errno %d\n", write(fd, "x", 1), errno);
    close(fd);
}

static void state(const char *when) {
    printf("%s\n", when);
    cat(CLS "rng_available");
    cat(CLS "rng_current");
    cat(CLS "rng_selected");
    cat(CLS "rng_quality");
    dev();
}

static int put(const char *p, const char *v) {
    int fd = open(p, O_WRONLY);
    if (fd < 0)
        return -errno;
    ssize_t n = write(fd, v, strlen(v));
    int e = n < 0 ? -errno : (int)n;
    close(fd);
    return e;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    // /sys/class/misc/NAME の中 (aios にある misc の装置)
    const char *misc[][2] = {{"fuse", "10:229"}, {"hw_random", "10:183"}, {"loop-control", "10:237"}};
    for (int m = 0; m < 3; m++) {
        char dir[128], p[512], t[256];
        snprintf(dir, sizeof dir, "/sys/class/misc/%s/", misc[m][0]);
        struct dirent **l;
        int n = scandir(dir, &l, NULL, alphasort);
        printf("%s: %d\n", misc[m][0], n);
        for (int i = 0; i < n; i++) {
            if (l[i]->d_name[0] != '.') {
                struct stat st;
                snprintf(p, sizeof p, "%s%s", dir, l[i]->d_name);
                lstat(p, &st);
                printf("  %s %s %o\n", l[i]->d_name, S_ISLNK(st.st_mode) ? "link" : S_ISDIR(st.st_mode) ? "dir" : "file",
                       S_ISLNK(st.st_mode) ? 0 : st.st_mode & 0777);
            }
            free(l[i]);
        }
        dir[strlen(dir) - 1] = 0;
        ssize_t k = readlink(dir, t, sizeof t - 1);
        t[k > 0 ? k : 0] = 0;
        printf("  link %s\n", t);
        snprintf(p, sizeof p, "%s/subsystem", dir);
        k = readlink(p, t, sizeof t - 1);
        t[k > 0 ? k : 0] = 0;
        printf("  subsystem %s\n", t);
        snprintf(p, sizeof p, "/sys/dev/char/%s", misc[m][1]);
        k = readlink(p, t, sizeof t - 1);
        t[k > 0 ? k : 0] = 0;
        printf("  %s %s\n", p, k > 0 ? t : "none");
        snprintf(p, sizeof p, "%s/dev", dir);
        cat(p);
        snprintf(p, sizeof p, "%s/uevent", dir);
        cat(p);
    }
    {
        struct stat st;
        printf("/sys/devices/virtual/misc: %s\n", stat("/sys/devices/virtual/misc", &st) == 0 ? "dir" : "none");
    }
    state("bound");
    // ドライバのディレクトリの virtioN (つかんでいる装置)
    char name[64] = "";
    DIR *d = opendir(DRV);
    if (!d) {
        printf("no %s: errno %d\n", DRV, errno);
        return 0;
    }
    struct dirent *e;
    while ((e = readdir(d)))
        if (!strncmp(e->d_name, "virtio", 6))
            snprintf(name, sizeof name, "%s", e->d_name);
    closedir(d);
    if (!name[0]) {
        printf("no device under virtio_rng\n");
        return 0;
    }
    char p[256];
    printf("unbind: %d\n", put(DRV "unbind", name));
    printf("unbind again: %d\n", put(DRV "unbind", name));
    snprintf(p, sizeof p, DRV "%s", name);
    printf("  driver dir has it: %s\n", access(p, F_OK) == 0 ? "yes" : "no");
    snprintf(p, sizeof p, "/sys/bus/virtio/devices/%s/driver", name);
    printf("  device driver link: %s\n", access(p, F_OK) == 0 ? "yes" : "no");
    snprintf(p, sizeof p, "/sys/bus/virtio/devices/%s/status", name);
    {
        char b[64];
        int fd = open(p, O_RDONLY);
        ssize_t n = fd < 0 ? -1 : read(fd, b, sizeof b - 1);
        b[n > 0 ? n : 0] = 0;
        printf("  status: %s", n > 0 ? b : "?\n");
        if (fd >= 0)
            close(fd);
    }
    state("unbound");
    printf("bind nothing: %d\n", put(DRV "bind", "virtio99"));
    printf("bind: %d\n", put(DRV "bind", name));
    printf("bind again: %d\n", put(DRV "bind", name));
    snprintf(p, sizeof p, "/sys/bus/virtio/devices/%s/driver", name);
    printf("  device driver link: %s\n", access(p, F_OK) == 0 ? "yes" : "no");
    state("rebound");
    // rng_current に書く: none は外す、ないものは ENODEV
    printf("set none: %d\n", put(CLS "rng_current", "none"));
    state("none");
    printf("set bogus: %d\n", put(CLS "rng_current", "bogus"));
    char cur[64] = "";
    {
        int fd = open(CLS "rng_available", O_RDONLY);
        ssize_t n = fd < 0 ? -1 : read(fd, cur, sizeof cur - 1);
        cur[n > 0 ? n : 0] = 0;
        char *sp = strpbrk(cur, " \n");
        if (sp)
            *sp = 0;
        if (fd >= 0)
            close(fd);
    }
    printf("set back: %d\n", put(CLS "rng_current", cur));
    state("back");
    return 0;
}
