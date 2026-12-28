// 開いたファイルを使う呼び出しが、答えの遅いファイルシステムを待っているあいだに、ほかのスレッドも同じ口を使う (Linux ではみな、
// そのまま動く)。前の aios は、開いた口を借りたまま待つところがいくつもあり、機械ごと panic した:
//   read、write、名前つきのパイプ、fchmod、ftruncate の知らせ (inotify、fanotify: 親のディレクトリをたどる)、装置の fstat と statx
//   と /proc/PID/fdinfo (ノードを名前でたどる)
//   ./fuseheld [N]   (N 番めだけ)
// 遅いファイルシステムは自分で (FUSE。LOOKUP に 1 ms かけて答え、名前を覚えさせない)。その中に tmpfs を置く。root で
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fuse.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/fanotify.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define TOP "/tmp/fuseheld"
#define IN TOP "/a/b"
static int bad, fd;
static atomic_int stop;
static atomic_long used;

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

// サーバー: どの名前もディレクトリ。番号は名前から
static void serve(int dev, atomic_int *looked) {
    static union { struct fuse_in_header h; char b[1 << 17]; } q;
    while (read(dev, &q, sizeof q) > 0) {
        struct { struct fuse_out_header h; union { struct fuse_init_out i; struct fuse_entry_out e; struct fuse_attr_out a; struct fuse_open_out o; struct fuse_statfs_out s; } u; } r = {.h = {.unique = q.h.unique}};
        struct fuse_attr a = {.ino = q.h.nodeid, .mode = S_IFDIR | 0755, .nlink = 2};
        size_t n = 0;
        switch (q.h.opcode) {
        case FUSE_INIT: r.u.i = (struct fuse_init_out){.major = 7, .minor = 31, .max_write = 4096, .max_readahead = 4096}, n = sizeof r.u.i; break;
        case FUSE_LOOKUP:
            usleep(1000), ++*looked;
            a.ino = 2 + (q.b[sizeof q.h] & 31), r.u.e = (struct fuse_entry_out){.nodeid = a.ino, .attr = a}, n = sizeof r.u.e;
            break;
        case FUSE_GETATTR: usleep(1000), r.u.a.attr = a, n = sizeof r.u.a; break;
        case FUSE_OPENDIR: n = sizeof r.u.o; break;
        case FUSE_STATFS: usleep(1000), n = sizeof r.u.s; break;
        case FUSE_FORGET: case FUSE_BATCH_FORGET: case FUSE_INTERRUPT: continue;
        case FUSE_RELEASEDIR: case FUSE_FLUSH: case FUSE_ACCESS: break;
        default: r.h.error = -ENOSYS;
        }
        r.h.len = sizeof r.h + n;
        if (write(dev, &r, r.h.len) < 0 && errno != ENOENT) break;
    }
    _exit(0);
}

// 同じ口を、ずっと使う: 覚え書き (借りるだけ) と、位置と印 (書きかえる)
static void *user(void *a) {
    while (!stop) {
        int fl = fcntl(fd, F_GETFL);
        used += fl >= 0 && !fcntl(fd, F_SETFL, fl ^ O_NONBLOCK) && !fcntl(fd, F_SETFL, fl);
        close(dup(fd));
        sched_yield();
    }
    return a;
}

static int nfy, fan;
static void drain(void) {
    char b[8192];
    while (read(nfy, b, sizeof b) > 0);
    if (fan >= 0)
        for (ssize_t n; (n = read(fan, b, sizeof b)) > 0;) {
            struct fanotify_event_metadata *m = (void *)b;
            for (; FAN_EVENT_OK(m, n); m = FAN_EVENT_NEXT(m, n)) if (m->fd >= 0) close(m->fd);
        }
}

static atomic_int *looked;
static int only, at;
// what を 0.7 秒くりかえす。slow なら、サーバーを待つことも見る
static void during(const char *what, int f, int slow, int (*go)(void)) {
    if (++at != only && only) { close(f); return; }
    pthread_t th[2];
    fd = f, stop = 0, used = 0;
    if (f < 0) { printf("FAIL %s: open: %s\n", what, strerror(errno)), bad++; return; }
    for (int i = 0; i < 2; i++) pthread_create(&th[i], 0, user, 0);
    int n = 0, good = 0, l0 = *looked;
    for (double t0 = now(); now() - t0 < 0.7; n++) good += go(), drain();
    stop = 1;
    for (int i = 0; i < 2; i++) pthread_join(th[i], 0);
    int l = *looked - l0, ok = good == n && n > 0 && used > 0 && (!slow || l >= n);
    printf("%s %s (%d of %d, %ld uses, %d lookups)\n", ok ? "ok  " : "FAIL", what, good, n, (long)used, l);
    bad += !ok, close(f);
}

static char c;
static struct stat st;
static struct statx sx;
static char info[64];
static int infos;
static int do_write(void) { return pwrite(fd, "x", 1, 0) == 1 && lseek(fd, 0, SEEK_SET) == 0 && write(fd, "x", 1) == 1; }
static int do_append(void) { struct iovec v = {"x", 1}; return pwritev2(fd, &v, 1, -1, RWF_APPEND) == 1 && !ftruncate(fd, 1); }
static int do_read(void) { return lseek(fd, 0, SEEK_SET) == 0 && read(fd, &c, 1) == 1 && c == 'x'; }
static int do_fifo(void) { return write(fd, "y", 1) == 1 && read(fd, &c, 1) == 1 && c == 'y'; }
static int do_chmod(void) { return !fchmod(fd, 0600) && !fchown(fd, 0, 0); }
static int do_cut(void) { return !ftruncate(fd, 5) && !ftruncate(fd, 1); }
static int do_stat(void) { return !fstat(fd, &st) && S_ISCHR(st.st_mode) && major(st.st_rdev) == 1; }
static int do_statx(void) { return !statx(fd, "", AT_EMPTY_PATH, STATX_BASIC_STATS, &sx) && S_ISCHR(sx.stx_mode); }
static int do_dir(void) { return !statx(fd, "", AT_EMPTY_PATH, STATX_BASIC_STATS, &sx) && S_ISDIR(sx.stx_mode) && !fstat(fd, &st); }
static int do_info(void) {
    char b[400];
    snprintf(info, sizeof info, "%d", fd);
    int f = openat(infos, info, O_RDONLY), n = read(f, b, sizeof b - 1);
    close(f);
    return n > 0 && (b[n] = 0, strstr(b, "ino:"));
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    only = argc > 1 ? atoi(argv[1]) : 0;
    if (geteuid()) { printf("ok   needs root\n"); return 0; }
    looked = mmap(0, 4096, 3, 0x21 /* MAP_SHARED | MAP_ANONYMOUS */, -1, 0);
    if (unshare(CLONE_NEWNS) || mount("none", "/", 0, MS_REC | MS_PRIVATE, 0)) { perror("unshare"); return 1; }
    mkdir(TOP, 0755);
    int dev = open("/dev/fuse", O_RDWR);
    char o[99];
    snprintf(o, sizeof o, "fd=%d,rootmode=40000,user_id=0,group_id=0,allow_other", dev);
    if (dev < 0 || mount("fuseheld", TOP, "fuse", 0, o)) { printf("ok   no fuse (%s)\n", strerror(errno)); return 0; }
    pid_t p = fork();
    if (!p) serve(dev, looked);
    close(dev);
    if (mount("tmpfs", IN, "tmpfs", 0, 0)) { perror(IN); kill(p, SIGKILL); return 1; }
    nfy = inotify_init1(IN_NONBLOCK), fan = fanotify_init(FAN_CLASS_NOTIF | FAN_NONBLOCK, O_RDONLY);
    // 親をたどるのは、ほかのもの (ディレクトリかもしれない) を見張っているとき
    if (inotify_add_watch(nfy, IN, IN_ALL_EVENTS) < 0) perror("inotify"), bad++;
    if (fan >= 0 && fanotify_mark(fan, FAN_MARK_ADD, FAN_MODIFY | FAN_ACCESS | FAN_EVENT_ON_CHILD, AT_FDCWD, IN)) perror("fanotify"), bad++;
    mkfifo(IN "/fifo", 0600);
    int x = open(IN "/f", O_WRONLY | O_CREAT, 0600);
    if (write(x, "x", 1) != 1) perror(IN "/f"), bad++;
    close(x);
    during("write", open(IN "/f", O_RDWR), 1, do_write);
    during("write at the end", open(IN "/f", O_RDWR), 1, do_append);
    during("read", open(IN "/f", O_RDWR), 1, do_read);
    during("fchmod and fchown", open(IN "/f", O_RDWR), 1, do_chmod);
    during("ftruncate", open(IN "/f", O_RDWR), 0, do_cut);
    during("a named pipe", open(IN "/fifo", O_RDWR), 1, do_fifo);
    during("a directory on the slow file system", open(TOP "/a", O_RDONLY | O_DIRECTORY), 0, do_dir);
    if (!fork()) {
        // chroot すると、/dev/null は遅いところの下のものになる
        infos = open("/proc/self/fdinfo", O_RDONLY | O_DIRECTORY);
        if (infos < 0 || mount("tmpfs", TOP "/a/dev", "tmpfs", 0, 0) || mknod(TOP "/a/dev/null", S_IFCHR | 0666, makedev(1, 3)) || chroot(TOP "/a") || chdir("/")) perror("chroot"), _exit(1);
        bad = 0;
        during("fstat of a device", open("/dev/null", O_RDWR), 1, do_stat);
        during("statx of a device", open("/dev/null", O_RDWR), 1, do_statx);
        during("fdinfo of a device", open("/dev/null", O_RDWR), 1, do_info);
        exit(bad != 0);
    }
    int s;
    wait(&s), bad += s != 0;
    close(nfy), close(fan);
    umount2(TOP, MNT_DETACH), kill(p, SIGKILL), waitpid(p, 0, 0), rmdir(TOP);
    printf("fuseheld: %d failed\n", bad);
    return bad != 0;
}
