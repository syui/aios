// 穴のあるファイルを mmap で写してさわったとき、ファイルにページ (ブロック) ができるか: SEEK_DATA / SEEK_HOLE で見える
// データのところ、st_blocks、ファイルの中身。tmpfs は写しでさわると、読むだけでも MAP_PRIVATE に書いても、そのページが
// ファイルにできる (Linux の shmem_fault の SGP_CACHE)。read(2) で穴を読んでもできない。ext4 は MAP_SHARED に書いたとき
// だけ。引数のディレクトリで (既定 /tmp。@home で ext4)
// (aarch64-linux-gnu-gcc -O2 -static -o mmaphole test/mmaphole.c。test/ldiff.sh mmaphole と mmaphole @home で
// Linux とくらべる)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/vfs.h>
#include <unistd.h>

#define PG 4096
#define NPG 6

static int fd;

// データのところ (ページの番号で) と st_blocks
static void show(const char *what) {
    char out[256] = "";
    off_t pos = 0;
    for (;;) {
        off_t d = lseek(fd, pos, SEEK_DATA);
        if (d < 0)
            break;
        off_t h = lseek(fd, d, SEEK_HOLE);
        if (h < 0)
            break;
        snprintf(out + strlen(out), sizeof out - strlen(out), " %lld-%lld", (long long)(d / PG), (long long)((h + PG - 1) / PG));
        pos = h;
    }
    struct stat st;
    fstat(fd, &st);
    printf("%s: data%s blocks %lld\n", what, out[0] ? out : " none", (long long)st.st_blocks);
}

// ファイルの p ページめがみな 0 か (読むのは pread: ページはできない)
static void zero(int p) {
    char b[PG];
    ssize_t n = pread(fd, b, PG, (off_t)p * PG);
    int z = n == PG;
    for (int i = 0; z && i < PG; i++)
        z = b[i] == 0;
    printf("  page %d: %s\n", p, n < 0 ? strerror(errno) : z ? "zero" : "data");
}

int main(int argc, char **argv) {
    const char *dir = argc > 1 ? argv[1] : "/tmp";
    char path[512];
    snprintf(path, sizeof path, "%s/mmaphole.%d", dir, getpid());
    struct statfs sf;
    if (statfs(dir, &sf) < 0) {
        perror("statfs");
        return 1;
    }
    printf("fs: %s\n", sf.f_type == 0x01021994 ? "tmpfs" : sf.f_type == 0xEF53 ? "ext4" : "other");
    fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0600);
    if (fd < 0) {
        perror("open");
        return 1;
    }
    unlink(path);
    if (ftruncate(fd, NPG * PG) < 0)
        perror("ftruncate");
    show("start");

    // read(2) で穴を読む
    zero(0);
    show("read p0");

    char *pm = mmap(NULL, NPG * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    char *sm = mmap(NULL, NPG * PG, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (pm == MAP_FAILED || sm == MAP_FAILED) {
        perror("mmap");
        return 1;
    }
    volatile char c = pm[1 * PG];
    (void)c;
    show("private read p1");
    pm[2 * PG + 5] = 'x';
    show("private write p2");
    zero(2);
    c = sm[3 * PG];
    show("shared read p3");
    sm[4 * PG + 5] = 'y';
    show("shared write p4");
    zero(4);
    // 前に写しで読んだページに MAP_PRIVATE で書く (コピーオンライト)
    pm[1 * PG] = 'z';
    show("private write p1");
    zero(1);
    // 5 ページめだけを写して MAP_PRIVATE に書く
    char *pm2 = mmap(NULL, PG, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 5 * PG);
    pm2[100] = 'w';
    show("private write p5");
    munmap(pm2, PG);
    munmap(pm, NPG * PG);
    munmap(sm, NPG * PG);
    show("unmapped");
    // 伸ばしたところの写しに書く (MAP_PRIVATE)
    if (ftruncate(fd, (NPG + 2) * PG) < 0)
        perror("ftruncate");
    pm = mmap(NULL, (NPG + 2) * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    pm[(NPG + 1) * PG] = 'v';
    show("extended private write p7");
    munmap(pm, (NPG + 2) * PG);
    // FALLOC_FL_PUNCH_HOLE で穴をあけなおしてから、写しで読む
    if (fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 0, (NPG + 2) * PG) == 0) {
        show("punched");
        pm = mmap(NULL, PG, PROT_READ, MAP_PRIVATE, fd, 3 * PG);
        c = pm[0];
        show("private read p3 again");
        munmap(pm, PG);
    } else
        printf("punch: %s\n", strerror(errno));
    close(fd);
    return 0;
}
