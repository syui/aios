// パスは 1 度だけ読んで、1 度だけ引く: ほかのスレッドがパスの文字 (rw/f と ro/f) を入れかえつづけているあいだに、属性を変えるものと
// link を呼びつづけても、読むだけのマウントのもの (ro/f) は変わらず、ほかのマウントのもののリンクはできない (Linux の struct path)。
// 2 度読むと、読むだけかを rw/f で見て、ro/f を変えてしまう。root で、マウントの namespace を分けて
//   ./pathtwice [ms]   1 つにかける時間 (なければ 400)
// gcc -O2 -static -pthread -o pathtwice test/pathtwice.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>

static char path[] = "rw/f";
static atomic_int stop;
static void *flip(void *x) {
    volatile char *c = &path[1];
    for (unsigned i = 0; !atomic_load_explicit(&stop, memory_order_relaxed); i++) {
        *c = i & 1 ? 'o' : 'w';
        for (volatile int k = 0; k < (int)(i % 64); k++);
    }
    return x;
}
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }

static long do_chmod(void) { return chmod(path, 0601); }
static long do_chmod2(void) { long r = syscall(452, AT_FDCWD, path, 0601, 0); return r < 0 && errno == ENOSYS ? chmod(path, 0601) : r; }
static long do_chown(void) { return chown(path, 7, 7); }
static long do_utimes(void) { struct timespec t[2] = {{77, 0}, {77, 0}}; return utimensat(AT_FDCWD, path, t, 0); }
static long do_setx(void) { return setxattr(path, "user.t", "x", 1, 0); }
static long do_link(void) { unlink("rw/l"); return linkat(AT_FDCWD, path, AT_FDCWD, "rw/l", 0); }
static long do_access(void) { return access(path, W_OK); }

static int same(const char *a, const char *b) {
    struct stat x, y;
    return !stat(a, &x) && !stat(b, &y) && x.st_ino == y.st_ino && x.st_dev == y.st_dev;
}
// ro/f が変わったか
static int broken(void) {
    struct stat s;
    char v[4];
    if (stat("ro/f", &s)) return 1;
    return (s.st_mode & 07777) != 0640 || s.st_uid || s.st_mtime == 77 || getxattr("ro/f", "user.t", v, sizeof v) > 0 || same("rw/l", "ro/f");
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (geteuid()) { printf("needs root\n"); return 0; }
    int ms = argc > 1 ? atoi(argv[1]) : 400, bad = 0;
    char b[64];
    snprintf(b, sizeof b, "/tmp/pathtwice.%d", getpid());
    if (unshare(CLONE_NEWNS)) { perror("unshare"); return 1; }
    mount(0, "/", 0, MS_REC | MS_PRIVATE, 0);
    mkdir("/tmp", 01777), mkdir(b, 0755);
    if (mount("base", b, "tmpfs", 0, 0) || chdir(b)) { perror("tmpfs"); return 1; }
    mkdir("rw", 0755), mkdir("hidden", 0755), mkdir("ro", 0755);
    close(open("rw/f", O_CREAT | O_RDWR, 0640)), close(open("hidden/f", O_CREAT | O_RDWR, 0640));
    chmod("hidden/f", 0640);
    if (mount("hidden", "ro", 0, MS_BIND, 0) || mount(0, "ro", 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0)) { perror("ro"); return 1; }
    pthread_t t;
    pthread_create(&t, 0, flip, 0);
    static const struct { const char *name; long (*f)(void); int other; } ops[] = {
        {"chmod", do_chmod, EROFS}, {"fchmodat2", do_chmod2, EROFS}, {"chown", do_chown, EROFS}, {"utimensat", do_utimes, EROFS},
        {"setxattr", do_setx, EROFS}, {"linkat", do_link, EXDEV}, {"access", do_access, EROFS},
    };
    for (unsigned i = 0; i < sizeof ops / sizeof *ops; i++) {
        int won = 0, lost = 0, odd = 0, broke = 0;
        // 両方の答えを見るまで (1 つの CPU でも)、おそくとも 10 倍の時間で
        for (double t0 = now(), d; (d = now() - t0) < ms || (d < 10 * ms && !(won && lost));) {
            for (int k = 0; k < 64 && !broke; k++) {
                long r = ops[i].f();
                // 拡張属性のない tmpfs でも、読むだけかはその前に見る
                if (!r || (errno == EOPNOTSUPP && ops[i].f == do_setx)) won++;
                else if (errno == ops[i].other) lost++;
                else odd = errno;
                if (ops[i].f == do_link && !r) broke = same("rw/l", "ro/f");
            }
            if (broke || (broke = broken())) break;
        }
        int good = !broke && !odd && won && lost;
        printf("%s %s: %s\n", good ? "ok  " : "FAIL", ops[i].name, broke ? "the read-only side was changed" : odd ? strerror(odd) : won && lost ? "each call saw one name" : "only one name was seen");
        bad += !good;
        if (broke) break;
    }
    atomic_store(&stop, 1);
    pthread_join(t, 0);
    chdir("/");
    umount2(b, MNT_DETACH), rmdir(b);
    printf("pathtwice: %d failed\n", bad);
    return bad != 0;
}
