// ディスク (/dev/loopN) からの splice と sendfile の位置、ディスクへの splice の位置: root で動かす
// (cat /dev/sda | sha256sum が、先頭をくりかえして終わらなかった)
// test/ldiff.sh --root blksplice
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/loop.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/sendfile.h>
#include <unistd.h>

#define SIZE (3 * 1048576 + 8192)
static unsigned char data[SIZE], buf[SIZE + 65536];
static int fails;

static const char *err(ssize_t n) { return n < 0 ? strerror(errno) : "ok"; }

static size_t drain(int r, size_t n, unsigned char *to) {
    size_t got = 0;
    while (got < n) {
        ssize_t k = read(r, to + got, n - got);
        if (k <= 0) break;
        got += k;
    }
    return got;
}

int main(void) {
    char name[64], back[] = "/tmp/blksplice.XXXXXX", out[] = "/tmp/blksplice.XXXXXX";
    int p[2];
    setvbuf(stdout, 0, _IONBF, 0);
    for (int i = 0; i < SIZE; i++) data[i] = (i / 4096 * 31 + i * 7 + i / 251) & 255;
    int fd = mkstemp(back);
    unlink(back);
    if (write(fd, data, SIZE) != SIZE) return perror("write"), 2;
    int ctl = open("/dev/loop-control", O_RDWR), n = ioctl(ctl, LOOP_CTL_GET_FREE);
    snprintf(name, sizeof name, "/dev/loop%d", n);
    int d = open(name, O_RDWR);
    if (n < 0 || d < 0 || ioctl(d, LOOP_SET_FD, fd)) return perror("loop"), 2;
    pipe(p);

    // 位置をわたさない: 開いたファイルの位置がすすみ、終わりで 0
    size_t tot = 0, bad = 0;
    int calls = 0;
    ssize_t k;
    while ((k = splice(d, 0, p[1], 0, 65536, 0)) > 0 && calls++ < 1000) {
        size_t g = drain(p[0], k, buf);
        for (size_t i = 0; i < g; i++) bad += tot + i >= SIZE || buf[i] != data[tot + i];
        tot += g;
        if (lseek(d, 0, SEEK_CUR) != (off_t)tot) bad++;
    }
    printf("splice: %zu bytes, bad %zu, last %zd %s\n", tot, bad, k, err(k));
    fails += tot != SIZE || bad || k;

    // 途中の位置から、ページの途中から
    lseek(d, 1000001, SEEK_SET);
    k = splice(d, 0, p[1], 0, 20000, 0);
    drain(p[0], k, buf);
    printf("splice at 1000001: %zd, %s, at %ld\n", k, memcmp(buf, data + 1000001, k) ? "bad" : "same", (long)lseek(d, 0, SEEK_CUR));
    fails += k != 20000 || memcmp(buf, data + 1000001, 20000) || lseek(d, 0, SEEK_CUR) != 1020001;

    // 位置をわたす: 開いたファイルの位置はそのまま
    loff_t off = 2000000;
    lseek(d, 4096, SEEK_SET);
    k = splice(d, &off, p[1], 0, 30000, 0);
    drain(p[0], k, buf);
    printf("splice off: %zd, %s, off %ld, at %ld\n", k, memcmp(buf, data + 2000000, k) ? "bad" : "same", (long)off, (long)lseek(d, 0, SEEK_CUR));
    fails += k != 30000 || memcmp(buf, data + 2000000, 30000) || off != 2030000 || lseek(d, 0, SEEK_CUR) != 4096;

    // sendfile: パイプへ、ファイルへ、/dev/null へ
    lseek(d, 8192, SEEK_SET);
    k = sendfile(p[1], d, 0, 40000);
    drain(p[0], k > 0 ? k : 0, buf);
    printf("sendfile pipe: %zd %s, %s, at %ld\n", k, err(k), k > 0 && memcmp(buf, data + 8192, k) ? "bad" : "same", (long)lseek(d, 0, SEEK_CUR));
    fails += k != 40000 || memcmp(buf, data + 8192, 40000) || lseek(d, 0, SEEK_CUR) != 48192;
    int o = mkstemp(out);
    unlink(out);
    off_t at = 100;
    tot = 0;
    while ((k = sendfile(o, d, &at, 1 << 20)) > 0) tot += k;
    ssize_t g = pread(o, buf, sizeof buf, 0);
    printf("sendfile file: %zu %s, read %zd, %s, off %ld, at %ld, out at %ld\n", tot, err(k), g, g > 0 && memcmp(buf, data + 100, g) ? "bad" : "same", (long)at, (long)lseek(d, 0, SEEK_CUR), (long)lseek(o, 0, SEEK_CUR));
    fails += tot != SIZE - 100 || g != SIZE - 100 || memcmp(buf, data + 100, g) || at != SIZE;
    k = copy_file_range(d, 0, o, 0, 4096, 0);
    printf("copy_file_range: %zd %s\n", k, err(k));

    // パイプからディスクへ: 位置をわたせば、そこへ (開いたファイルの位置はそのまま)
    memset(buf, 'x', 8192);
    write(p[1], buf, 8192);
    off = 1 << 20;
    lseek(d, 12288, SEEK_SET);
    k = splice(p[0], 0, d, &off, 8192, 0);
    printf("to disk off: %zd %s, off %ld, at %ld\n", k, err(k), (long)off, (long)lseek(d, 0, SEEK_CUR));
    fails += k != 8192 || off != (1 << 20) + 8192 || lseek(d, 0, SEEK_CUR) != 12288;
    memset(buf, 'y', 4096);
    write(p[1], buf, 4096);
    k = splice(p[0], 0, d, 0, 4096, 0);
    printf("to disk: %zd %s, at %ld\n", k, err(k), (long)lseek(d, 0, SEEK_CUR));
    fails += k != 4096 || lseek(d, 0, SEEK_CUR) != 16384;
    fsync(d);
    memset(data + (1 << 20), 'x', 8192);
    memset(data + 12288, 'y', 4096);
    g = pread(d, buf, SIZE, 0);
    bad = 0;
    for (int i = 0; i < SIZE; i++) bad += buf[i] != data[i];
    printf("disk after: %zd, bad %zu\n", g, bad);
    fails += g != SIZE || bad;

    // ディスクの終わりをこえて書く
    memset(buf, 'z', 8192);
    write(p[1], buf, 8192);
    off = SIZE - 4096;
    k = splice(p[0], 0, d, &off, 8192, 0);
    printf("to disk end: %zd %s, off %ld\n", k, err(k), (long)(off - SIZE));
    fails += k != 4096 || off != SIZE;
    ioctl(d, LOOP_CLR_FD, 0);
    return fails;
}
