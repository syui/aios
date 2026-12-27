// ファイルのブロックがディスクのどこにあるか (FIEMAP、FIBMAP) と、どのファイルにもある ioctl (FIGETBSZ、FIOQSIZE、FICLONE)。
// 答えは Linux 7.4 の ext4 と同じ (同じテストがそのまま通る)
//   fiemap DIR     DIR は ext4。root なら FIBMAP と、装置のその場所に中身があるかも。1 行に FAIL NAME ...、しくじった数を終了コードで
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fiemap.h>
#include <linux/fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/xattr.h>
#include <unistd.h>

#define B 4096
enum { N = 1024 };
static struct { struct fiemap f; struct fiemap_extent e[N]; } q;
static int fails;

static void is(const char *what, long long got, long long want) {
    if (got == want) return;
    fails++;
    printf("  FAIL %s: %lld (0x%llx), not %lld (0x%llx)\n", what, got, got, want, want);
}

// 答えは 0 か -errno
static int ask(int fd, unsigned long long start, unsigned long long len, unsigned flags, unsigned count) {
    memset(&q, 0x55, sizeof q);
    q.f.fm_start = start, q.f.fm_length = len, q.f.fm_flags = flags, q.f.fm_extent_count = count;
    return ioctl(fd, FS_IOC_FIEMAP, &q) ? -errno : 0;
}

static void piece(const char *what, int i, long long logical, long long len, unsigned flags) {
    char a[100];
    snprintf(a, sizeof a, "%s: extent %d", what, i);
    if (q.e[i].fe_logical != (unsigned long long)logical) is(strcat(a, " logical"), q.e[i].fe_logical, logical);
    else if (q.e[i].fe_length != (unsigned long long)len) is(strcat(a, " length"), q.e[i].fe_length, len);
    else is(strcat(a, " flags"), q.e[i].fe_flags, flags);
}

static int file(const char *n) {
    int fd = open(n, O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) perror(n), exit(9);
    return fd;
}

static void fill(char *b, int block, int n) {
    for (int i = 0; i < n * B / 4; i++) ((unsigned *)b)[i] = (block + i / (B / 4)) * 2654435761u + i;
}

int main(int argc, char **argv) {
    char d[200], b[8 * B];
    if (argc < 2) return 2;
    setlinebuf(stdout);
    snprintf(d, sizeof d, "%s/fiemap.d", argv[1]);
    mkdir(d, 0755);
    if (chdir(d)) return perror(d), 9;
    int root = geteuid() == 0;

    // 書いたところ 2 つ (間は穴) と、とっただけのところ (終わりの先まで)
    int fd = file("a");
    fill(b, 0, 2), pwrite(fd, b, 2 * B, 0);
    fill(b, 5, 3), pwrite(fd, b, 3 * B, 5 * B);
    if (fallocate(fd, FALLOC_FL_KEEP_SIZE, 20 * B, 4 * B)) return perror("fallocate"), 9;
    is("sync", ask(fd, 0, ~0ull, FIEMAP_FLAG_SYNC, N), 0);
    is("sync: flags", q.f.fm_flags, FIEMAP_FLAG_SYNC);
    is("three pieces", q.f.fm_mapped_extents, 3);
    piece("all", 0, 0, 2 * B, 0), piece("all", 1, 5 * B, 3 * B, 0), piece("all", 2, 20 * B, 4 * B, FIEMAP_EXTENT_UNWRITTEN | FIEMAP_EXTENT_LAST);
    is("reserved", q.e[0].fe_reserved64[0] | q.e[0].fe_reserved64[1] | q.e[0].fe_reserved[0] | q.e[0].fe_reserved[2], 0);
    unsigned long long phys[3] = {q.e[0].fe_physical, q.e[1].fe_physical, q.e[2].fe_physical};
    is("count only", ask(fd, 0, ~0ull, 0, 0), 0), is("count only", q.f.fm_mapped_extents, 3);
    is("room for one", ask(fd, 0, ~0ull, 0, 1), 0), is("room for one", q.f.fm_mapped_extents, 1), piece("room for one", 0, 0, 2 * B, 0);
    is("room for all", ask(fd, 0, ~0ull, 0, 3), 0), is("room for all", q.f.fm_mapped_extents, 3), piece("room for all", 2, 20 * B, 4 * B, FIEMAP_EXTENT_UNWRITTEN | FIEMAP_EXTENT_LAST);
    // 途中から途中まで: ブロックにそろえて切る
    is("a part", ask(fd, 6 * B + 5, 15 * B, 0, N), 0), is("a part", q.f.fm_mapped_extents, 2);
    piece("a part", 0, 6 * B, 2 * B, 0), piece("a part", 1, 20 * B, 2 * B, FIEMAP_EXTENT_UNWRITTEN | FIEMAP_EXTENT_LAST);
    is("a part: physical", q.e[0].fe_physical, phys[1] + B);
    is("a hole", ask(fd, 2 * B, 3 * B, 0, N), 0), is("a hole", q.f.fm_mapped_extents, 0);
    is("behind the end", ask(fd, 1ull << 40, B, 0, N), 0), is("behind the end", q.f.fm_mapped_extents, 0);

    // しくじり
    is("no length", ask(fd, 0, 0, 0, N), -EINVAL), is("no length", q.f.fm_mapped_extents, 0);
    is("too far", ask(fd, 1ull << 62, B, 0, N), -EFBIG);
    is("unknown flags", ask(fd, 0, B, FIEMAP_FLAG_SYNC | 0x100, N), -EBADR), is("unknown flags", q.f.fm_flags, 0x100);
    is("too many", ask(fd, 0, B, 0, ~0u / 56 + 1), -EINVAL);
    is("cache", ask(fd, 0, B, FIEMAP_FLAG_CACHE, N), 0), is("cache", q.f.fm_flags, 0);
    is("bad pointer", ioctl(fd, FS_IOC_FIEMAP, 8) ? -errno : 0, -EFAULT);
    int e = file("empty");
    is("empty", ask(e, 0, ~0ull, FIEMAP_FLAG_SYNC, N), 0), is("empty", q.f.fm_mapped_extents, 0);

    // ディレクトリと、拡張属性 (inode の中)
    int dir = open(".", O_RDONLY | O_DIRECTORY);
    is("directory", ask(dir, 0, ~0ull, 0, N), 0), is("directory", q.f.fm_mapped_extents, 1), piece("directory", 0, 0, B, FIEMAP_EXTENT_LAST);
    is("no xattr", ask(e, 0, ~0ull, FIEMAP_FLAG_XATTR, N), 0), is("no xattr", q.f.fm_mapped_extents, 0);
    if (!fsetxattr(e, "user.x", "y", 1, 0)) {
        is("xattr", ask(e, 0, ~0ull, FIEMAP_FLAG_XATTR, N), 0), is("xattr", q.f.fm_mapped_extents, 1), is("xattr: flags", q.f.fm_flags, 0);
        is("xattr: extent", q.e[0].fe_flags, FIEMAP_EXTENT_DATA_INLINE | FIEMAP_EXTENT_NOT_ALIGNED | FIEMAP_EXTENT_LAST);
        is("xattr: at", q.e[0].fe_logical, 0);
    }

    // 持たないもの
    int p[2], t = open("/proc/self/status", O_RDONLY), m = open("/dev/shm", O_RDONLY | O_DIRECTORY), o = open("a", O_PATH);
    if (pipe(p)) return 9;
    is("pipe", ask(p[0], 0, 1, 0, 0), -EOPNOTSUPP), is("proc", ask(t, 0, 1, 0, 0), -EOPNOTSUPP), is("O_PATH", ask(o, 0, 1, 0, 0), -EBADF);
    if (m >= 0) is("tmpfs", ask(m, 0, 1, 0, 0), -EOPNOTSUPP);

    // たくさんのかけら (木の葉が 2 つより多い): 数と、少しずつ聞いても同じこと
    int f = file("many");
    fill(b, 0, 1);
    for (int i = 0; i < 900; i++) pwrite(f, b, B, (off_t)i * 2 * B);
    is("many", ask(f, 0, ~0ull, FIEMAP_FLAG_SYNC, 0), 0), is("many", q.f.fm_mapped_extents, 900);
    int n = 0, last = 0;
    for (unsigned long long at = 0; !last && n < 2000; n += q.f.fm_mapped_extents) {
        if (ask(f, at, ~0ull, 0, 7) || !q.f.fm_mapped_extents) break;
        for (unsigned i = 0; i < q.f.fm_mapped_extents; i++) {
            last = q.e[i].fe_flags & FIEMAP_EXTENT_LAST, at = q.e[i].fe_logical + q.e[i].fe_length;
            if (q.e[i].fe_logical != (n + i) * 2ull * B || q.e[i].fe_length != B) is("many: a piece", q.e[i].fe_logical, (n + i) * 2ull * B);
        }
    }
    is("many: 7 at once", n, 900), is("many: the last", last, FIEMAP_EXTENT_LAST);

    // どのファイルにもある ioctl
    struct stat st;
    int bs = 0;
    long long size = -1;
    fstat(fd, &st);
    is("FIGETBSZ", ioctl(fd, FIGETBSZ, &bs) ? -errno : bs, st.st_blksize);
    is("FIGETBSZ of a pipe", ioctl(p[0], FIGETBSZ, &bs) ? -errno : bs, 4096);
    is("FIOQSIZE", ioctl(fd, _IO('T', 0x60), &size) ? -errno : size, st.st_blocks * 512LL);
    is("FIOQSIZE of a pipe", ioctl(p[0], _IO('T', 0x60), &size) ? -errno : 0, -ENOTTY);
    int ro = open("a", O_RDONLY), ap = open("empty", O_WRONLY | O_APPEND);
    struct file_clone_range r = {fd, 0, B, 0};
    is("FICLONE", ioctl(e, FICLONE, fd) ? -errno : 0, -EOPNOTSUPP), is("FICLONERANGE", ioctl(e, FICLONERANGE, &r) ? -errno : 0, -EOPNOTSUPP);
    is("FICLONE to a read-only fd", ioctl(ro, FICLONE, e) ? -errno : 0, -EBADF), is("FICLONE to O_APPEND", ioctl(ap, FICLONE, fd) ? -errno : 0, -EBADF);
    is("FICLONE of a directory", ioctl(e, FICLONE, dir) ? -errno : 0, -EISDIR), is("FICLONE of no fd", ioctl(e, FICLONE, 999) ? -errno : 0, -EBADF);
    is("FICLONE from another", ioctl(e, FICLONE, t) ? -errno : 0, -EXDEV), is("FICLONE of a pipe", ioctl(e, FICLONE, p[0]) ? -errno : 0, -EXDEV);

    if (root) {
        for (int i = 0; i < 24; i++) {
            int v = i, want = i < 2 ? phys[0] / B + i : i >= 5 && i < 8 ? phys[1] / B + i - 5 : 0;
            char a[40];
            snprintf(a, sizeof a, "FIBMAP %d", i);
            is(a, ioctl(fd, FIBMAP, &v) ? -errno : v, want);
        }
        int v = -1;
        is("FIBMAP -1", ioctl(fd, FIBMAP, &v) ? -errno : v, -EINVAL);
        // 装置のその場所に、書いたものがある
        char *x = aligned_alloc(B, 3 * B);
        unlink("dev");
        int k = mknod("dev", S_IFBLK | 0600, st.st_dev) ? -1 : open("dev", O_RDONLY | O_DIRECT);
        if (k >= 0) {
            fill(b, 5, 3);
            is("read the disk", pread(k, x, 3 * B, phys[1]), 3 * B), is("the same on the disk", memcmp(x, b, 3 * B), 0);
        } else printf("  (no device for %u:%u: %s)\n", major(st.st_dev), minor(st.st_dev), strerror(errno));
    }
    unlink("a"), unlink("many"), unlink("empty"), unlink("dev");
    if (chdir("..") || rmdir("fiemap.d")) perror("rmdir");
    printf("fiemap: %d failed\n", fails);
    return fails != 0;
}
