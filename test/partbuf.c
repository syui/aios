// 途中からさわれない入れ物の read / write (Linux は、さわれる分だけ運んでその数を返す):
//   ふつうのファイル (いまのディレクトリと /tmp) の read、pread、readv、write、pwrite、writev、pwritev。運んだ数、位置、中身、大きさ
//   /proc の read (さわれる分) と write (1 回が 1 つの値なので EFAULT)、短いパイプの write (EFAULT)、/dev/zero
//   16 MiB より大きい write と pwrite の終わりだけがさわれないとき (書けた分の数)
//   パイプの大きな read のあいだ、読まれなかったところにほかのスレッドが書いたものが消えないか
// Linux と同じ答え。失敗した数を返す
// gcc -O2 -static -pthread -o partbuf test/partbuf.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

static int bad;
static void is(const char *what, long got, long want) {
    printf("%s %s: %ld%s\n", got == want ? "ok  " : "FAIL", what, got, got == want ? "" : " (wrong)");
    bad += got != want;
}
#define R(e) ({ errno = 0; long r_ = (e); r_ < 0 ? (long)-errno : r_; })

static long size(int fd) {
    struct stat st;
    fstat(fd, &st);
    return st.st_size;
}

// 2 ページのうしろがない。返すのは、なくなるところの k バイト前
static char *hole;
static char *edge(long k) { return hole - k; }

static void files(const char *dir) {
    char f[64];
    snprintf(f, sizeof f, "%s/partbufXXXXXX", dir);
    int fd = mkstemp(f);
    unlink(f);
    char data[8192], b[8192];
    for (int i = 0; i < 8192; i++) data[i] = 'a' + i % 26;
    (void)!pwrite(fd, data, 8192, 0);
    printf("-- %s\n", dir);

    memset(hole - 8192, 0, 8192);
    is("read of 8192, 5000 reachable", R(read(fd, edge(5000), 8192)), 5000);
    is("the position", lseek(fd, 0, SEEK_CUR), 5000);
    is("the bytes", memcmp(edge(5000), data, 5000), 0);
    is("read, none reachable", R(read(fd, hole, 100)), -EFAULT);
    is("the position", lseek(fd, 0, SEEK_CUR), 5000);
    is("pread of 100, 7 reachable", R(pread(fd, edge(7), 100, 1000)), 7);
    is("the bytes", memcmp(edge(7), data + 1000, 7), 0);
    struct iovec v[3] = {{b, 10}, {edge(3), 20}, {b + 100, 10}};
    b[100] = 1;
    is("preadv, the second of 3 reachable for 3", R(preadv(fd, v, 3, 0)), 13);
    is("the third is not touched", b[100], 1);
    lseek(fd, 0, SEEK_SET);
    is("readv", R(readv(fd, v, 3)), 13);
    is("the position", lseek(fd, 0, SEEK_CUR), 13);

    memcpy(edge(5000), data, 5000);
    (void)!ftruncate(fd, 0);
    lseek(fd, 0, SEEK_SET);
    is("write of 8192, 5000 reachable", R(write(fd, edge(5000), 8192)), 5000);
    is("the size", size(fd), 5000);
    is("the position", lseek(fd, 0, SEEK_CUR), 5000);
    (void)!pread(fd, b, 5000, 0);
    is("the bytes", memcmp(b, data, 5000), 0);
    is("write, none reachable", R(write(fd, hole, 100)), -EFAULT);
    is("the size", size(fd), 5000);
    is("pwrite of 100, 7 reachable", R(pwrite(fd, edge(7), 100, 6000)), 7);
    is("the size", size(fd), 6007);
    is("pwritev, 3 of the second reachable", R(pwritev(fd, v, 3, 7000)), 13);
    is("the size", size(fd), 7013);
    lseek(fd, 0, SEEK_END);
    is("writev", R(writev(fd, v, 3)), 13);
    is("the size", size(fd), 7026);

    // 16 MiB より大きく、終わりの 100 バイトのあとがない
    size_t big = 20 << 20;
    char *m = mmap(0, big + 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memset(m, 'x', big);
    munmap(m + big, 4096);
    (void)!ftruncate(fd, 0);
    lseek(fd, 0, SEEK_SET);
    is("write of 20 MiB and more", R(write(fd, m, big + 4096)), big);
    is("pwrite of it", R(pwrite(fd, m, big + 4096, 0)), big);
    is("pread of it", R(pread(fd, m + 4096, big, 0)), big - 4096);
    munmap(m, big);
    close(fd);
}

// パイプの read は、来た 1 バイトのほかにはさわらない
static volatile unsigned long *count;
static volatile int stop;
static void *counter(void *a) {
    unsigned long n = 0;
    while (!stop) *count = ++n;
    *(unsigned long *)a = n;
    return 0;
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    char *m = mmap(0, 5 * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    hole = m + 4 * 4096;
    munmap(hole, 4096);
    files(".");
    files("/tmp");

    printf("-- others\n");
    int s = open("/proc/self/status", O_RDONLY);
    is("read of /proc/self/status, 5 reachable", R(read(s, edge(5), 100)), 5);
    is("the bytes", memcmp(edge(5), "Name:", 5), 0);
    close(s);
    int c = open("/proc/self/comm", O_RDWR);
    memcpy(edge(4), "abcd", 4);
    is("write to /proc/self/comm, 4 reachable", R(write(c, edge(4), 8)), -EFAULT);
    close(c);
    int z = open("/dev/zero", O_RDONLY);
    is("read of /dev/zero, 9 reachable", R(read(z, edge(9), 100)), 9);
    close(z);
    int p[2];
    (void)!pipe2(p, O_NONBLOCK);
    is("write of 8 to a pipe, 4 reachable", R(write(p[1], edge(4), 8)), -EFAULT);
    is("the pipe is empty", R(read(p[0], m, 8)), -EAGAIN);

    count = (void *)(m + 64);
    pthread_t t;
    unsigned long last = 0, lost = 0;
    pthread_create(&t, 0, counter, &last);
    unsigned long seen = 0;
    for (int i = 0; i < 20000; i++) {
        (void)!write(p[1], "x", 1);
        (void)!read(p[0], m, 4096);
        // 数はふえるだけのはず
        unsigned long n = *count;
        lost += n < seen;
        seen = n;
    }
    stop = 1;
    pthread_join(t, 0);
    is("a counter next to the byte read never goes back", lost, 0);
    is("its last value stays", *count == last, 1);

    printf("partbuf: %d failed\n", bad);
    return bad != 0;
}
