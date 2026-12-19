// パイプと疑似端末への大きな write は、頼まれた分を終わりまで (Linux の pipe_write、iterate_tty_write)。
// 64 KiB で短く戻ると、残りを書きなおさないプログラム (uutils の dd) のデータが欠ける
// test/ldiff.sh pipefull
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/uio.h>
#include <termios.h>
#include <unistd.h>

static unsigned char *data;
static int rfd;
static size_t want, got, bad;
static int fails;

static void *reader(void *a) {
    static unsigned char b[50000];
    long slow = (long)a;
    while (got < want) {
        if (slow) usleep(slow);
        ssize_t n = read(rfd, b, sizeof b);
        if (n <= 0) break;
        for (ssize_t i = 0; i < n; i++) bad += b[i] != data[got + i];
        got += n;
    }
    return 0;
}

static void blocking(const char *name, int r, int w, size_t len, long slow, int vec) {
    pthread_t t;
    rfd = r, want = len, got = bad = 0;
    pthread_create(&t, 0, reader, (void *)slow);
    ssize_t n;
    if (vec) {
        struct iovec v[3] = {{data, 100}, {data + 100, 200000}, {data + 200100, len - 200100}};
        n = writev(w, v, 3);
    } else {
        n = write(w, data, len);
    }
    if (n != (ssize_t)len) want = n > 0 ? n : 0, close(w);
    pthread_join(t, 0);
    printf("%s: write %zu = %zd, read %zu, bad %zu\n", name, len, n, got, bad);
    fails += n != (ssize_t)len || got != len || bad;
}

static void onusr1(int s) { (void)s; }

static void *kicker(void *a) {
    usleep(300000);
    pthread_kill(*(pthread_t *)a, SIGUSR1);
    return 0;
}

int main(void) {
    size_t max = 5 << 20;
    int p[2];
    setvbuf(stdout, 0, _IONBF, 0);
    signal(SIGPIPE, SIG_IGN);
    data = malloc(max);
    for (size_t i = 0; i < max; i++) data[i] = 'a' + (i * 7 + i / 4096) % 26;

    pipe(p);
    blocking("pipe", p[0], p[1], 65536, 0, 0);
    blocking("pipe", p[0], p[1], 65537, 0, 0);
    blocking("pipe", p[0], p[1], 1 << 20, 0, 0);
    blocking("pipe slow", p[0], p[1], 1 << 20, 1000, 0);
    blocking("pipe", p[0], p[1], max, 0, 0);
    blocking("pipe writev", p[0], p[1], 1 << 20, 0, 1);

    // 待たないパイプは、入るところまで
    fcntl(p[1], F_SETFL, O_NONBLOCK);
    ssize_t n = write(p[1], data, 1 << 20);
    printf("nonblock: %zd\n", n);
    fails += n != 65536;
    n = write(p[1], data, 1 << 20);
    printf("nonblock full: %zd %s\n", n, strerror(errno));
    fails += n != -1;
    close(p[0]), close(p[1]);

    // 大きさを広げたパイプ
    pipe(p);
    printf("set size: %d\n", fcntl(p[1], F_SETPIPE_SZ, 1 << 20));
    n = write(p[1], data, 300000);
    int q = 0;
    ioctl(p[0], FIONREAD, &q);
    printf("big pipe: %zd, queued %d\n", n, q);
    fails += n != 300000 || q != 300000;
    close(p[0]), close(p[1]);

    // とちゅうでシグナル: 書けた分
    pipe(p);
    struct sigaction sa = {.sa_handler = onusr1, .sa_flags = SA_RESTART};
    sigaction(SIGUSR1, &sa, 0);
    pthread_t me = pthread_self(), t;
    pthread_create(&t, 0, kicker, &me);
    n = write(p[1], data, 1 << 20);
    printf("signal: %zd\n", n);
    fails += n != 65536;
    pthread_join(t, 0);
    close(p[0]), close(p[1]);

    // 入れ物のうしろ (128 KiB から先) にさわれない: 待たないパイプに入った分
    pipe(p);
    fcntl(p[1], F_SETPIPE_SZ, 1 << 20);
    unsigned char *m = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memcpy(m, data, 1 << 20);
    mprotect(m + (128 << 10), (1 << 20) - (128 << 10), PROT_NONE);
    n = write(p[1], m, 1 << 20);
    printf("fault: %zd\n", n);
    fails += n != 128 << 10;
    close(p[0]), close(p[1]);

    // 疑似端末 (なにも変えない端末)
    int mfd = posix_openpt(O_RDWR | O_NOCTTY);
    grantpt(mfd), unlockpt(mfd);
    int sfd = open(ptsname(mfd), O_RDWR | O_NOCTTY);
    struct termios tio;
    tcgetattr(sfd, &tio);
    cfmakeraw(&tio);
    tcsetattr(sfd, TCSANOW, &tio);
    blocking("pty slave", mfd, sfd, 300000, 0, 0);
    return fails;
}
