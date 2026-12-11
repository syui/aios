// 切りつめたときの時刻: truncate(2) は大きさが変わらなければ mtime も ctime も変えない (Linux の shmem_setattr と
// ext4_truncate_down)。ftruncate(2) と open の O_TRUNC は、大きさが変わらなくても (0 のファイルを O_TRUNC で開いても)
// mtime と ctime をいまにする (Linux の do_truncate に ATTR_MTIME | ATTR_CTIME を渡す)。引数のディレクトリで
// (既定 /tmp。@home で ext4)。ctime は 1 秒あけてから見る (aios の ext4 の時刻は秒まで)
// (aarch64-linux-gnu-gcc -O2 -static -o trunctime test/trunctime.c。test/ldiff.sh trunctime と trunctime @home で
// Linux とくらべる)
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static char path[512];

// 大きさを size にし、mtime を 1000000000 にもどして、1 秒あける
static void reset(long size, struct stat *st) {
    int fd = open(path, O_WRONLY | O_CREAT, 0644);
    if (fd < 0 || ftruncate(fd, size) < 0)
        perror("reset");
    close(fd);
    struct timespec ts[2] = {{0, UTIME_OMIT}, {1000000000, 0}};
    utimensat(AT_FDCWD, path, ts, 0);
    stat(path, st);
    usleep(1100000);
}

static void show(const char *what, int r, const struct stat *b) {
    struct stat a;
    stat(path, &a);
    printf("%s: %s size %lld mtime %s ctime %s\n", what, r < 0 ? "error" : "ok", (long long)a.st_size,
           a.st_mtim.tv_sec == 1000000000 ? "kept" : "now", a.st_ctim.tv_sec == b->st_ctim.tv_sec ? "kept" : "changed");
}

int main(int argc, char **argv) {
    const char *dir = argc > 1 ? argv[1] : "/tmp";
    snprintf(path, sizeof path, "%s/trunctime.%d", dir, getpid());
    struct stat b;
    int fd, r;

    reset(0, &b);
    show("truncate 0 -> 0", truncate(path, 0), &b);
    reset(100, &b);
    show("truncate 100 -> 100", truncate(path, 100), &b);
    reset(100, &b);
    show("truncate 100 -> 50", truncate(path, 50), &b);
    reset(100, &b);
    show("truncate 100 -> 200", truncate(path, 200), &b);

    reset(0, &b);
    fd = open(path, O_WRONLY);
    show("ftruncate 0 -> 0", ftruncate(fd, 0), &b);
    close(fd);
    reset(100, &b);
    fd = open(path, O_WRONLY);
    show("ftruncate 100 -> 100", ftruncate(fd, 100), &b);
    close(fd);

    reset(0, &b);
    r = fd = open(path, O_WRONLY | O_TRUNC);
    show("open O_TRUNC size 0", r, &b);
    close(fd);
    reset(0, &b);
    r = fd = open(path, O_RDONLY | O_TRUNC);
    show("open O_RDONLY|O_TRUNC size 0", r, &b);
    close(fd);
    reset(100, &b);
    r = fd = open(path, O_RDWR | O_TRUNC);
    show("open O_TRUNC size 100", r, &b);
    close(fd);
    reset(0, &b);
    r = fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    show("open O_CREAT|O_TRUNC existing size 0", r, &b);
    close(fd);
    // ない名前を O_CREAT | O_TRUNC で作る: 作った時刻
    unlink(path);
    r = fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    struct stat a;
    fstat(fd, &a);
    printf("open O_CREAT|O_TRUNC new: %s size %lld mtime==ctime %s\n", r < 0 ? "error" : "ok", (long long)a.st_size,
           a.st_mtim.tv_sec == a.st_ctim.tv_sec && a.st_mtim.tv_nsec == a.st_ctim.tv_nsec ? "yes" : "no");
    close(fd);
    unlink(path);
    return 0;
}
