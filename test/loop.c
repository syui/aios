// loop 装置のテスト (root で: test/ldiff.sh --root loop /tmp と @home)。Linux の drivers/block/loop.c:
//   /dev/loop-control の LOOP_CTL_GET_FREE / ADD / REMOVE、/dev/loopN の LOOP_SET_FD / CONFIGURE / CLR_FD /
//   SET_STATUS64 / GET_STATUS64 / SET_STATUS / GET_STATUS / SET_CAPACITY / SET_BLOCK_SIZE / CHANGE_FD、つないでいない
//   ときの答え (ENXIO と大きさ 0)、読み書き (終わりで 0 と ENOSPC、短く)、offset と sizelimit、読むだけ (EPERM)、
//   autoclear と CLR_FD (最後に閉じたとき外れる)、自分や つないでいない loop の上の loop、BLKGETSIZE64 / BLKSSZGET /
//   BLKROGET。ブロック装置のキャッシュに見えるちがいが出ないよう、書いたら fsync してから元のファイルを読み、元の
//   ファイルを書いたあとに同じところを loop から読まない
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <linux/loop.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

static const char *err(long r) {
    static char b[8][32];
    static int i;
    char *s = b[i++ % 8];
    if (r >= 0)
        snprintf(s, 32, "%ld", r);
    else
        snprintf(s, 32, "%s", strerrorname_np(errno) ? strerrorname_np(errno) : "?");
    return s;
}

static char dir[256];
static char *at(const char *name) {
    static char b[4][512];
    static int i;
    char *s = b[i++ % 4];
    snprintf(s, 512, "%s/%s", dir, name);
    return s;
}

static long size64(int fd) {
    uint64_t n = 0;
    if (ioctl(fd, BLKGETSIZE64, &n) < 0)
        return -1;
    return (long)n;
}

static int ssz(int fd) {
    int n = 0;
    if (ioctl(fd, BLKSSZGET, &n) < 0)
        return -1;
    return n;
}

static void status(const char *what, int fd, const struct stat *back) {
    struct loop_info64 i;
    memset(&i, 0xaa, sizeof i);
    if (ioctl(fd, LOOP_GET_STATUS64, &i) < 0) {
        printf("%s: status %s\n", what, err(-1));
        return;
    }
    printf("%s: status number %u offset %llu sizelimit %llu flags 0x%x name \"%s\" crypt \"%s\" encrypt %u/%u", what, i.lo_number, (unsigned long long)i.lo_offset,
           (unsigned long long)i.lo_sizelimit, i.lo_flags, (char *)i.lo_file_name, (char *)i.lo_crypt_name, i.lo_encrypt_type, i.lo_encrypt_key_size);
    if (back)
        printf(" dev %s ino %s rdev %llu", i.lo_device == back->st_dev ? "same" : "differ", i.lo_inode == back->st_ino ? "same" : "differ", (unsigned long long)i.lo_rdevice);
    printf(" (size %ld, sector %d)\n", size64(fd), ssz(fd));
}

static void get_free(const char *what, int ctl) { printf("%s: get free %s\n", what, err(ioctl(ctl, LOOP_CTL_GET_FREE))); }

static int set_status(int fd, uint64_t off, uint64_t limit, uint32_t flags, const char *name) {
    struct loop_info64 i;
    memset(&i, 0, sizeof i);
    i.lo_offset = off;
    i.lo_sizelimit = limit;
    i.lo_flags = flags;
    snprintf((char *)i.lo_file_name, sizeof i.lo_file_name, "%s", name);
    return ioctl(fd, LOOP_SET_STATUS64, &i);
}

static int configure(int fd, int back, uint32_t bs, uint32_t flags, const char *name) {
    struct loop_config c;
    memset(&c, 0, sizeof c);
    c.fd = back;
    c.block_size = bs;
    c.info.lo_flags = flags;
    snprintf((char *)c.info.lo_file_name, sizeof c.info.lo_file_name, "%s", name);
    return ioctl(fd, LOOP_CONFIGURE, &c);
}

static void rd(const char *what, int fd, size_t n, off_t off) {
    char b[64] = {0};
    ssize_t r = pread(fd, b, n, off);
    printf("%s: read %zu at %ld: %s", what, n, (long)off, err(r));
    if (r > 0)
        printf(" \"%.*s\"", (int)(r < 16 ? r : 16), b);
    printf("\n");
}

static void wr(const char *what, int fd, const char *s, size_t n, off_t off) { printf("%s: write %zu at %ld: %s\n", what, n, (long)off, err(pwrite(fd, s, n, off))); }

static void node(const char *what, const char *path) {
    struct stat st;
    if (stat(path, &st) < 0) {
        printf("%s: stat %s\n", what, err(-1));
        return;
    }
    printf("%s: %s %u:%u\n", what, S_ISBLK(st.st_mode) ? "block" : S_ISCHR(st.st_mode) ? "char" : "other", major(st.st_rdev), minor(st.st_rdev));
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    snprintf(dir, sizeof dir, "%s/looptest.%d", argc > 1 ? argv[1] : "/tmp", getpid());
    if (mkdir(dir, 0755))
        return 1;

    // 元のファイル: 1 MiB と 100 バイト。512 バイトごとに "blkNNNN" の印
    int back = open(at("back"), O_RDWR | O_CREAT, 0644);
    {
        char *b = calloc(1, 1048576 + 100);
        for (int i = 0; i < (1048576 + 100) / 512 + 1; i++)
            if (i * 512 + 8 <= 1048576 + 100)
                memcpy(b + i * 512, "blk", 3), snprintf(b + i * 512 + 3, 6, "%04d", i);
        memcpy(b + 1000, "middle of blk1", 14);
        if (write(back, b, 1048576 + 100) < 0)
            return 1;
        free(b);
    }
    struct stat bst;
    fstat(back, &bst);

    printf("== nodes\n");
    node("loop-control", "/dev/loop-control");
    node("loop0", "/dev/loop0");
    node("loop7", "/dev/loop7");
    node("loop8", "/dev/loop8");

    int ctl = open("/dev/loop-control", O_RDWR);
    printf("open loop-control: %s\n", ctl >= 0 ? "ok" : err(ctl));
    get_free("start", ctl);

    printf("== unbound\n");
    int l0 = open("/dev/loop0", O_RDWR);
    printf("open loop0: %s\n", l0 >= 0 ? "ok" : err(l0));
    printf("size %ld, sector %d, seek end %s\n", size64(l0), ssz(l0), err(lseek(l0, 0, SEEK_END)));
    rd("unbound", l0, 16, 0);
    wr("unbound", l0, "x", 1, 0);
    status("unbound", l0, NULL);
    printf("clr %s, set status %s, capacity %s, block size %s, dio %s, change fd %s\n", err(ioctl(l0, LOOP_CLR_FD)), err(set_status(l0, 0, 0, 0, "")), err(ioctl(l0, LOOP_SET_CAPACITY)),
           err(ioctl(l0, LOOP_SET_BLOCK_SIZE, 4096)), err(ioctl(l0, LOOP_SET_DIRECT_IO, 0)), err(ioctl(l0, LOOP_CHANGE_FD, back)));

    printf("== set fd\n");
    printf("set fd -1: %s\n", err(ioctl(l0, LOOP_SET_FD, -1)));
    int d = open(dir, O_RDONLY | O_DIRECTORY);
    printf("set fd dir: %s\n", err(ioctl(l0, LOOP_SET_FD, d)));
    close(d);
    printf("set fd itself: %s\n", err(ioctl(l0, LOOP_SET_FD, l0)));
    int l2 = open("/dev/loop2", O_RDWR);
    printf("set fd unbound loop2: %s\n", err(ioctl(l0, LOOP_SET_FD, l2)));
    printf("set fd back: %s\n", err(ioctl(l0, LOOP_SET_FD, back)));
    printf("set fd again: %s\n", err(ioctl(l0, LOOP_SET_FD, back)));
    printf("configure bound: %s\n", err(configure(l0, back, 0, 0, "x")));
    get_free("loop0 bound", ctl);
    status("set fd", l0, &bst);
    printf("seek end %s\n", err(lseek(l0, 0, SEEK_END)));

    printf("== read and write\n");
    rd("loop0", l0, 14, 1000);
    rd("loop0", l0, 7, 512 * 300);
    rd("end", l0, 16, 1048576);
    rd("over end", l0, 16, 1048576 - 7);
    wr("end", l0, "x", 1, 1048576);
    wr("over end", l0, "ABCDEFGHIJ", 10, 1048576 - 4);
    wr("middle", l0, "WXYZ", 4, 2000);
    printf("fsync loop0: %s\n", err(fsync(l0)));
    rd("back", back, 4, 2000);
    rd("back", back, 10, 1048576 - 4);
    rd("loop0 again", l0, 4, 2000);
    // read(2) と lseek と位置
    lseek(l0, 512 * 3, SEEK_SET);
    char b[8] = {0};
    printf("read: %s \"%.7s\", pos %s\n", err(read(l0, b, 7)), b, err(lseek(l0, 0, SEEK_CUR)));

    printf("== status\n");
    printf("set status offset 512 limit 4096: %s\n", err(set_status(l0, 512, 4096, 0, "first")));
    status("offset", l0, &bst);
    rd("offset", l0, 7, 0);
    rd("offset", l0, 7, 4096 - 512);
    rd("offset end", l0, 7, 4096);
    printf("set status autoclear partscan readonly: %s\n", err(set_status(l0, 512, 4096, LO_FLAGS_AUTOCLEAR | LO_FLAGS_PARTSCAN | LO_FLAGS_READ_ONLY, "flags")));
    status("flags", l0, &bst);
    printf("set status clear: %s\n", err(set_status(l0, 0, 0, 0, "cleared")));
    status("clear", l0, &bst);
    {
        struct loop_info64 i;
        memset(&i, 0, sizeof i);
        i.lo_encrypt_type = 1;
        printf("set status xor: %s\n", err(ioctl(l0, LOOP_SET_STATUS64, &i)));
        i.lo_encrypt_type = 18;
        printf("set status cryptoapi: %s\n", err(ioctl(l0, LOOP_SET_STATUS64, &i)));
        i.lo_encrypt_type = 0;
        i.lo_encrypt_key_size = 33;
        printf("set status key 33: %s\n", err(ioctl(l0, LOOP_SET_STATUS64, &i)));
        i.lo_encrypt_key_size = 32;
        printf("set status key 32: %s\n", err(ioctl(l0, LOOP_SET_STATUS64, &i)));
        i.lo_encrypt_key_size = 0;
        i.lo_offset = 1ULL << 63;
        printf("set status huge offset: %s\n", err(ioctl(l0, LOOP_SET_STATUS64, &i)));
        i.lo_offset = 0;
        i.lo_sizelimit = 1ULL << 63;
        printf("set status huge limit: %s\n", err(ioctl(l0, LOOP_SET_STATUS64, &i)));
        i.lo_sizelimit = 2000;
        printf("set status limit 2000: %s\n", err(ioctl(l0, LOOP_SET_STATUS64, &i)));
        status("limit 2000", l0, &bst);
        i.lo_sizelimit = 0;
        i.lo_offset = 1048576 + 200;
        printf("set status offset past end: %s\n", err(ioctl(l0, LOOP_SET_STATUS64, &i)));
        status("past end", l0, &bst);
        printf("get status NULL: %s\n", err(ioctl(l0, LOOP_GET_STATUS64, NULL)));
        // 古い形 (struct loop_info)
        struct loop_info o;
        memset(&o, 0, sizeof o);
        o.lo_offset = 1024;
        snprintf(o.lo_name, sizeof o.lo_name, "old");
        printf("set status old: %s\n", err(ioctl(l0, LOOP_SET_STATUS, &o)));
        memset(&o, 0, sizeof o);
        printf("get status old: %s number %d offset %d flags 0x%x name \"%s\" ino %s\n", err(ioctl(l0, LOOP_GET_STATUS, &o)), o.lo_number, o.lo_offset, o.lo_flags, o.lo_name,
               o.lo_inode == bst.st_ino ? "same" : "differ");
        status("old", l0, &bst);
        printf("set status back: %s\n", err(set_status(l0, 0, 0, 0, "")));
    }

    printf("== capacity\n");
    printf("truncate back to 2 MiB: %s\n", err(ftruncate(back, 2 << 20)));
    printf("size before capacity %ld\n", size64(l0));
    printf("set capacity: %s\n", err(ioctl(l0, LOOP_SET_CAPACITY)));
    printf("size after capacity %ld\n", size64(l0));
    printf("truncate back to 1 MiB + 100: %s\n", err(ftruncate(back, 1048576 + 100)));
    printf("set capacity: %s, size %ld\n", err(ioctl(l0, LOOP_SET_CAPACITY)), size64(l0));

    printf("== block size\n");
    unsigned bss[] = {4096, 1000, 256, 8192, 65536, 131072, 512, 1024};
    for (unsigned i = 0; i < sizeof bss / sizeof bss[0]; i++)
        printf("block size %u: %s, sector %d, size %ld\n", bss[i], err(ioctl(l0, LOOP_SET_BLOCK_SIZE, bss[i])), ssz(l0), size64(l0));
    printf("block size 512: %s\n", err(ioctl(l0, LOOP_SET_BLOCK_SIZE, 512)));
    printf("dio 0: %s, unknown ioctl: %s, BLKROGET: ", err(ioctl(l0, LOOP_SET_DIRECT_IO, 0)), err(ioctl(l0, 0x4C99, 0)));
    int ro = -1;
    printf("%s %d\n", err(ioctl(l0, BLKROGET, &ro)), ro);

    printf("== stacked and read-only\n");
    int l1 = open("/dev/loop1", O_RDWR);
    printf("set fd loop0 under loop1: %s\n", err(ioctl(l1, LOOP_SET_FD, l0)));
    rd("loop1", l1, 14, 1000);
    printf("set fd loop1 under loop2: %s\n", err(ioctl(l2, LOOP_SET_FD, l1)));
    status("loop2 on loop1", l2, NULL);
    printf("clr loop2: %s\n", err(ioctl(l2, LOOP_CLR_FD)));
    close(l2);
    printf("clr loop1: %s\n", err(ioctl(l1, LOOP_CLR_FD)));
    close(l1);
    int bro = open(at("back"), O_RDONLY);
    l1 = open("/dev/loop1", O_RDWR);
    printf("configure loop1 read-only back, bs 4096, autoclear: %s\n", err(configure(l1, bro, 4096, LO_FLAGS_AUTOCLEAR, "ro")));
    status("loop1", l1, &bst);
    ro = -1;
    printf("BLKROGET %s %d\n", err(ioctl(l1, BLKROGET, &ro)), ro);
    wr("read-only", l1, "x", 1, 0);
    rd("read-only", l1, 14, 1000);
    get_free("loop0 loop1 bound", ctl);
    close(l1);
    close(bro);
    l1 = open("/dev/loop1", O_RDONLY);
    status("loop1 after close (autoclear)", l1, NULL);
    printf("configure flags 0x100: %s\n", err(configure(l1, back, 0, 0x100, "")));
    printf("configure bs 1000: %s\n", err(configure(l1, back, 1000, 0, "")));
    status("loop1 after bad configure", l1, NULL);
    printf("configure loop1 (opened read-only): %s\n", err(configure(l1, back, 0, LO_FLAGS_READ_ONLY, "rdonly")));
    status("loop1", l1, &bst);
    printf("set status as reader: %s\n", err(set_status(l1, 0, 0, 0, "")));
    printf("clr loop1: %s\n", err(ioctl(l1, LOOP_CLR_FD)));
    close(l1);

    printf("== clear\n");
    int l0b = open("/dev/loop0", O_RDONLY);
    printf("clr with 2 openers: %s\n", err(ioctl(l0, LOOP_CLR_FD)));
    status("after clr", l0, &bst);
    printf("clr again: %s\n", err(ioctl(l0, LOOP_CLR_FD)));
    close(l0b);
    status("one closed", l0, &bst);
    int again = open("/dev/loop0", O_RDONLY);
    printf("open again: %s\n", again >= 0 ? "ok" : err(again));
    close(again);
    get_free("before last close", ctl);
    close(l0);
    get_free("after last close", ctl);
    l0 = open("/dev/loop0", O_RDWR);
    status("loop0", l0, NULL);
    printf("set fd: %s, clr (only opener): %s\n", err(ioctl(l0, LOOP_SET_FD, back)), err(ioctl(l0, LOOP_CLR_FD)));
    status("rundown", l0, NULL);
    again = open("/dev/loop0", O_RDONLY);
    printf("open while rundown: %s\n", again >= 0 ? "ok" : err(again));
    if (again >= 0)
        close(again);
    rd("rundown", l0, 14, 1000);
    close(l0);

    printf("== control\n");
    printf("add 20: %s\n", err(ioctl(ctl, LOOP_CTL_ADD, 20)));
    printf("add 20 again: %s\n", err(ioctl(ctl, LOOP_CTL_ADD, 20)));
    node("loop20", "/dev/loop20");
    printf("add -1: %s\n", err(ioctl(ctl, LOOP_CTL_ADD, -1)));
    node("loop8", "/dev/loop8");
    printf("remove 8: %s\n", err(ioctl(ctl, LOOP_CTL_REMOVE, 8)));
    int l20 = open("/dev/loop20", O_RDWR);
    printf("remove 20 while open: %s\n", err(ioctl(ctl, LOOP_CTL_REMOVE, 20)));
    printf("set fd loop20: %s\n", err(ioctl(l20, LOOP_SET_FD, back)));
    close(l20);
    printf("remove 20 bound: %s\n", err(ioctl(ctl, LOOP_CTL_REMOVE, 20)));
    l20 = open("/dev/loop20", O_RDWR);
    printf("clr loop20: %s\n", err(ioctl(l20, LOOP_CLR_FD)));
    close(l20);
    printf("remove 20: %s\n", err(ioctl(ctl, LOOP_CTL_REMOVE, 20)));
    printf("remove 20 again: %s\n", err(ioctl(ctl, LOOP_CTL_REMOVE, 20)));
    printf("remove -1: %s\n", err(ioctl(ctl, LOOP_CTL_REMOVE, -1)));
    printf("remove 99: %s\n", err(ioctl(ctl, LOOP_CTL_REMOVE, 99)));
    printf("unknown: %s\n", err(ioctl(ctl, 0x4C99, 0)));
    l20 = open("/dev/loop20", O_RDWR);
    printf("open removed loop20: %s\n", l20 >= 0 ? "ok" : err(l20));
    get_free("end", ctl);
    close(ctl);

    close(back);
    unlink(at("back"));
    rmdir(dir);
    return 0;
}
