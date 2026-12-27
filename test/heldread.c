// キャッシュを捨てつづける人がいるとき、ファイルを作る・書く・読む・消す人が、大きなロックを持ったままディスクを待たないか
// (書きかえる操作は、読むものを先に眠って読んでおく (Inode::ready)。そのあいだと、書きかえるまでのあいだに捨てられると、持ったまま
// 読みなおしていた: 答えないディスクなら、機械じゅうが止まる):
//   heldread DIR [秒]   root で (drop_caches)。DIR は ext4
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fiemap.h>
#include <linux/fs.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/vfs.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

// これまでに、大きなロックを持ったままディスクを待った回数 (/proc/ai/bkl)。aios でなければ -1
static char who[1000];
static long held(void) {
    FILE *f = fopen("/proc/bkl", "r");
    char l[1000];
    long n = -1;
    while (f && fgets(l, sizeof l, f)) {
        char *p = strstr(l, "ディスクを眠らずに待った: ");
        if (p) n = atol(p + strlen("ディスクを眠らずに待った: ")), snprintf(who, sizeof who, "%s", p);
    }
    if (f) fclose(f);
    return n;
}

static int put(const char *p, const char *s) {
    int fd = open(p, O_WRONLY), r = fd < 0 || write(fd, s, strlen(s)) < 0;
    if (fd >= 0) close(fd);
    return r;
}

static char buf[64 << 10];

// ディスクに頼んだ FLUSH の数 (/proc/diskstats)
static long flushes(void) {
    FILE *f = fopen("/proc/diskstats", "r");
    char l[500];
    long sum = 0;
    while (f && fgets(l, sizeof l, f)) {
        int k = 0;
        for (char *p = strtok(l, " \n"); p; p = strtok(0, " \n")) sum += ++k == 19 ? atol(p) : 0;
    }
    if (f) fclose(f);
    return sum;
}

// msync(MS_SYNC) は fsync と同じに、ディスクの書きこみのキャッシュも出す (場所のもうあるファイルの中身だけを書きかえても)
static int flushed(const char *d) {
    char a[200];
    snprintf(a, sizeof a, "%s/flush", d);
    int fd = open(a, O_RDWR | O_CREAT, 0644), bad = 0;
    if (fd < 0 || write(fd, buf, 4096) != 4096 || fsync(fd)) return perror(a), 1;
    char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    long n[2];
    for (int k = 0; k < 2; k++) {
        sleep(1), sync(), n[k] = -flushes();
        m[0]++;
        if (k ? msync(m, 4096, MS_SYNC) : fdatasync(fd)) bad++, perror("sync");
        n[k] += flushes();
    }
    munmap(m, 4096), close(fd);
    printf("a disk cache flush: %ld by fdatasync, %ld by msync\n", n[0], n[1]);
    if (n[0] && !n[1]) bad++, printf("  FAIL msync does not flush the disk cache\n");
    return bad;
}

static int one(const char *d, int p, int i) {
    char a[200], b[200], c[200];
    int n = (i % 8 + 1) << 13, bad = 0;
    snprintf(a, sizeof a, "%s/d%d/f%d", d, p, i % 40), snprintf(b, sizeof b, "%s/d%d/g%d", d, p, i % 7), snprintf(c, sizeof c, "%s/d%d/s%d", d, p, i % 5);
    memset(buf, 'a' + i % 26, sizeof buf);
    int fd = open(a, O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0 || write(fd, buf, n) != n) bad++, perror(a);
    if (i % 4 == 0 && fsync(fd)) bad++, perror("fsync");
    static char back[64 << 10];
    if (pread(fd, back, n, 0) != n || memcmp(back, buf, n)) bad++, printf("  FAIL %s reads wrong\n", a);
    if (i % 3 == 0 && ftruncate(fd, 5000)) bad++, perror("ftruncate");
    if (i % 3 == 1 && pwrite(fd, buf, 100, 200000) != 100) bad++, perror("pwrite");
    close(fd);
    if (i % 5 == 0 && rename(a, b)) bad++, perror("rename");
    if (i % 6 == 0) unlink(b);
    if (i % 9 == 0 && (unlink(c), rmdir(c), mkdir(c, 0755))) bad++, perror("mkdir");
    if (i % 11 == 0 && (rmdir(c), unlink(c), symlink("x", c))) bad++, perror("symlink");
    struct stat st;
    stat(a, &st), chmod(a, 0600 + i % 2);
    // 写しているファイルを切る・穴をあける・場所をとる・まん中に書く、リンク、拡張属性、ディレクトリをまたぐ rename、足し書き
    snprintf(c, sizeof c, "%s/d%d/m%d", d, p, i % 3);
    if ((fd = open(c, O_RDWR | O_CREAT, 0644)) < 0) return perror(c), 1;
    int got = 0;
    switch (i % 9) {
    case 0: got = fallocate(fd, 0, (i % 50) * 40000, 300000); break;
    case 1: got = fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 5000 + (i % 10) * 9000, 50000); break;
    case 2: got = ftruncate(fd, 1 + (i % 77) * 7001); break;
    case 3: got = pwrite(fd, buf, 5000, (i % 90) * 11001) != 5000; break;
    case 4: snprintf(a, sizeof a, "%s/d%d/l%d", d, p, i % 4), unlink(a), got = link(c, a); break;
    case 5: got = fsetxattr(fd, "user.x", buf, 40 + i % 1500, 0); break;
    case 6: snprintf(a, sizeof a, "%s/m%d-%d", d, p, i % 4), got = rename(c, a); break;
    case 7: got = fallocate(fd, FALLOC_FL_ZERO_RANGE, 3000 + (i % 10) * 9000, 60000); break;
    default: got = lseek(fd, 0, SEEK_END) < 0 || write(fd, buf, 9000) != 9000; break;
    }
    if (got) bad++, printf("  FAIL case %d: %s\n", i % 9, strerror(errno));
    char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (m != MAP_FAILED && !fstat(fd, &st) && st.st_size) m[i % st.st_size % 4096] = 1, i % 2 && msync(m, 4096, MS_SYNC);
    if (m != MAP_FAILED && ftruncate(fd, 4096 + i % 9000)) bad++, perror("ftruncate, mapped");
    if (m != MAP_FAILED) munmap(m, 4096);
    close(fd);
    return bad;
}

// ほかの、ファイルシステムにさわる命令: 1 人が順に
static int rest(const char *d, int i, const char *self) {
    char a[200], b[200], x[1000];
    int bad = 0, fd, g, st;
    struct stat t;
    struct statfs sf;
    snprintf(a, sizeof a, "%s/r/n%d", d, i % 30), snprintf(b, sizeof b, "%s/r/dir%d", d, i % 6);
    long got = 0;
    errno = 0;
    switch (i % 25) {
    case 0: if ((fd = open(a, O_RDWR | O_CREAT | O_SYNC, 0644)) >= 0) got = write(fd, buf, 7000) != 7000, close(fd); break;
    case 1: if ((fd = open(a, O_RDWR | O_CREAT, 0644)) >= 0) got = pwrite(fd, buf, 9000, i * 777) != 9000 || sync_file_range(fd, 0, 0, 7), close(fd); break;
    case 2: got = chown(a, i % 3, i % 5) && errno != ENOENT; break;
    case 3: got = utimensat(AT_FDCWD, a, 0, 0) && errno != ENOENT; break;
    case 4: got = truncate(a, i * 31 % 90000) && errno != ENOENT; break;
    case 5: mkdir(b, 0755), snprintf(a, sizeof a, "%s/r/dir%d", d, (i + 3) % 6), rename(b, a);
        // ほかのディレクトリへ動かすのと、入れかえるの (ディレクトリも)
        snprintf(a, sizeof a, "%s/r/p/x%d", d, i % 5), snprintf(b, sizeof b, "%s/r/p/q/y%d", d, i % 3), snprintf(x, sizeof x, "%s/r/p", d);
        mkdir(x, 0755), strcat(x, "/q"), mkdir(x, 0755), i / 24 % 2 ? mkdir(a, 0755) : mkdir(b, 0755);
        if ((fd = open(i / 24 % 4 < 2 ? a : b, O_RDWR | O_CREAT | O_EXCL, 0644)) >= 0) close(fd);
        i / 24 % 3 ? rename(a, b) : syscall(SYS_renameat2, AT_FDCWD, a, AT_FDCWD, b, 2 /* RENAME_EXCHANGE */);
        break;
    case 6: { DIR *o = opendir(d); while (o && readdir(o)) {} if (o) closedir(o); break; }
    case 7: got = statfs(d, &sf); break;
    case 8: memset(x, 'y', 200), x[200] = 0, unlink(a), got = symlink(x, a) || readlink(a, x, sizeof x) != 200 || unlink(a); break;
    case 9: if ((fd = open(d, O_TMPFILE | O_RDWR, 0600)) >= 0) {
            snprintf(x, sizeof x, "/proc/self/fd/%d", fd), unlink(a), got = write(fd, buf, 6000) != 6000 || linkat(AT_FDCWD, x, AT_FDCWD, a, AT_SYMLINK_FOLLOW), close(fd);
        } break;
    case 10: case 11: fd = open(self, O_RDONLY), g = open(a, O_RDWR | O_CREAT | O_TRUNC, 0755);
        got = (i % 2 ? sendfile(g, fd, 0, 60000) : copy_file_range(fd, 0, g, 0, 60000, 0)) != 60000, close(fd), close(g); break;
    case 12: case 13: if (!fork()) execl(self, self, "nothing", (char *)0), _exit(1); wait(&st), got = st != 0; break;
    case 14: got = getxattr(a, "user.x", x, sizeof x) < 0 && errno != ENODATA && errno != ENOENT; break;
    case 15: got = setxattr(d, "user.x", buf, i % 900 + 1, 0); break;
    case 16: removexattr(d, "user.x"); break;
    case 17: if ((fd = open(a, O_RDONLY)) >= 0) { long fl = 0; got = ioctl(fd, FS_IOC_GETFLAGS, &fl) || (fl ^= FS_NODUMP_FL, ioctl(fd, FS_IOC_SETFLAGS, &fl)), close(fd); } break;
    case 18: if ((fd = open(a, O_RDWR | O_DIRECT)) >= 0) { static char __attribute__((aligned(4096))) z[8192]; got = pwrite(fd, z, 8192, 0) != 8192 || pread(fd, z, 8192, 0) != 8192, close(fd); } break;
    case 19: if ((fd = open(a, O_RDWR)) >= 0) { char *m = mmap(0, 40000, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_POPULATE, fd, 0); if (m != MAP_FAILED && !fstat(fd, &t) && t.st_size) m[0]++, munmap(m, 40000); close(fd); } break;
    case 20: snprintf(b, sizeof b, "%s/holes", d);  // extent の葉が inode の外にあるもの
        if ((fd = open(b, O_RDWR | O_CREAT, 0644)) >= 0) {
            for (int k = 0; k < 20 && i < 24; k++) pwrite(fd, buf, 4096, k * 8192);
            got = lseek(fd, 4096, i % 48 < 24 ? SEEK_DATA : SEEK_HOLE) != (i % 48 < 24 ? 8192 : 4096), close(fd);
        }
        if ((fd = open(a, O_RDONLY)) >= 0) posix_fadvise(fd, 0, 0, POSIX_FADV_WILLNEED), readahead(fd, 0, 50000), lseek(fd, 0, SEEK_HOLE), lseek(fd, 0, SEEK_DATA), close(fd);
        break;
    case 21: if ((fd = open(a, O_RDONLY)) >= 0) { struct { struct fiemap f; struct fiemap_extent e[20]; } q = {{.fm_length = ~0ull, .fm_extent_count = 20, .fm_flags = FIEMAP_FLAG_SYNC}}; got = ioctl(fd, FS_IOC_FIEMAP, &q), close(fd); } break;
    case 22: fd = open(d, O_RDONLY | O_DIRECTORY), got = fsync(fd) || syncfs(fd), close(fd); break;
    case 24: // とっただけで書いていないものと、終わりの先にとったもの、ばらばらなものを消す
        for (int k = 0; k < 3; k++) {
            snprintf(b, sizeof b, "%s/r/z%d", d, k);
            if ((fd = open(b, O_RDWR | O_CREAT, 0644)) < 0) continue;
            for (int j = 0; j < (k == 2 ? 12 : 1); j++) got |= fallocate(fd, k ? FALLOC_FL_KEEP_SIZE : 0, j * 400000L, 200000);
            close(fd), got |= unlink(b);
        }
        break;
    case 23: rmdir(b), unlink(a), got = mknod(a, S_IFIFO | 0600, 0) || unlink(a); break;
    }
    if (got) bad++, printf("  FAIL other %d: %s\n", i % 25, strerror(errno));
    return bad;
}

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    if (!strcmp(argv[1], "nothing")) return 0;
    double secs = argc > 2 ? atof(argv[2]) : 5;
    setlinebuf(stdout);
    char d[100], cmd[300];
    snprintf(d, sizeof d, "%s/heldread.d", argv[1]);
    mkdir(d, 0755);
    int bad = flushed(d), st;
    sync();
    long h = held();
    if (put("/proc/sys/vm/drop_caches", "3\n")) return perror("drop_caches"), 1;
    int *n = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    double end = now() + secs;
    pid_t c[5], k;
    char self[200];
    snprintf(self, sizeof self, "%s/self", d), snprintf(cmd, sizeof cmd, "cp /proc/%d/exe %s", getpid(), self);
    if (system(cmd)) return perror(cmd), 1;
    for (int p = 0; p < 5; p++)
        if (!(c[p] = fork())) {
            char q[200];
            snprintf(q, sizeof q, p < 4 ? "%s/d%d" : "%s/r", d, p), mkdir(q, 0755);
            int b = 0, i = 0;
            while (now() < end) b += p < 4 ? one(d, p, i++) : rest(d, i++, self), __atomic_add_fetch(n + (p == 4) * 2, 1, __ATOMIC_RELAXED);
            _exit(b != 0);
        }
    if (!(k = fork()))
        for (;; usleep(300)) put("/proc/sys/vm/drop_caches", "3\n"), n[1]++;
    for (int p = 0; p < 5; p++) waitpid(c[p], &st, 0), bad += st != 0;
    kill(k, SIGKILL), waitpid(k, 0, 0);
    snprintf(cmd, sizeof cmd, "rm -rf %s", d);
    // のこりをみな消すのも
    put("/proc/sys/vm/drop_caches", "3\n");
    if (system(cmd)) bad++;
    long got = held() - h;
    printf("%d + %d rounds, %d times without a cache, %ld waits for the disk with the kernel lock held\n", n[0], n[2], n[1], got);
    if (got > 0) bad++, printf("  FAIL the kernel lock was held: %s", who);
    printf("heldread: %d failed\n", bad);
    return bad != 0;
}
