// poll が、見て回るとちゅうで眠っても (FUSE のサーバーの答えを待つ)、もう見たものの知らせをなくさないか。root で
//   パイプと FUSE のファイルを poll する。サーバーは、POLL を聞かれたら、パイプに書いて、少しおいてから「まだ何もない」と答える。
//   poll はすぐ戻る (Linux は、はじめに見るときに、それぞれの待ち行列に入る)。前の aios は、時間切れまで眠った
#include <errno.h>
#include <fcntl.h>
#include <linux/fuse.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int bad;
static void say(int ok, const char *what, long ms) {
    printf("%s %s", ok ? "ok" : "FAIL", what);
    if (!ok)
        printf(" (%ld ms)", ms), bad++;
    printf("\n");
}
static long ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void reply(int fd, unsigned long unique, int err, const void *p, size_t n) {
    char b[512];
    struct fuse_out_header o = {sizeof o + n, err, unique};
    memcpy(b, &o, sizeof o);
    if (n)
        memcpy(b + sizeof o, p, n);
    if (write(fd, b, sizeof o + n) < 0 && errno != ENOENT)
        _exit(3);
}

static void serve(int fd, int wr) {
    static char b[1 << 17];
    for (ssize_t n; (n = read(fd, b, sizeof b)) > 0;) {
        struct fuse_in_header *h = (void *)b;
        void *arg = h + 1;
        struct fuse_attr a = {.ino = h->nodeid, .mode = h->nodeid == 1 ? S_IFDIR | 0755 : S_IFREG | 0644, .nlink = 1};
        switch (h->opcode) {
        case FUSE_INIT: {
            struct fuse_init_out o = {.major = 7, .minor = 31, .max_write = 4096, .max_readahead = 4096};
            reply(fd, h->unique, 0, &o, sizeof o);
            break;
        }
        case FUSE_LOOKUP: {
            a.ino = 2, a.mode = S_IFREG | 0644;
            struct fuse_entry_out o = {.nodeid = 2, .attr = a};
            reply(fd, h->unique, 0, &o, sizeof o);
            break;
        }
        case FUSE_GETATTR: {
            struct fuse_attr_out o = {.attr = a};
            reply(fd, h->unique, 0, &o, sizeof o);
            break;
        }
        case FUSE_OPEN: {
            struct fuse_open_out o = {.fh = 7};
            reply(fd, h->unique, 0, &o, sizeof o);
            break;
        }
        case FUSE_POLL: {
            struct fuse_poll_out o = {0};
            (void)arg;
            if (write(wr, "x", 1) != 1)
                _exit(4);
            usleep(50000);
            reply(fd, h->unique, 0, &o, sizeof o);
            break;
        }
        case FUSE_FORGET:
        case FUSE_INTERRUPT:
            break;
        default:
            reply(fd, h->unique, h->opcode == FUSE_RELEASE ? 0 : -ENOSYS, NULL, 0);
        }
    }
    _exit(0);
}

int main(void) {
    if (geteuid()) {
        printf("run as root (test/ldiff.sh --root fusepoll)\n");
        return 2;
    }
    setvbuf(stdout, NULL, _IONBF, 0);
    char dir[] = "/tmp/fusepoll.XXXXXX", opts[128], c;
    int fd = open("/dev/fuse", O_RDWR | O_CLOEXEC), p[2];
    if (fd < 0 || !mkdtemp(dir) || pipe(p))
        return perror("setup"), 2;
    snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
    if (mount("fusepoll", dir, "fuse", MS_NOSUID | MS_NODEV, opts))
        return perror("mount"), 2;
    pid_t srv = fork();
    if (!srv)
        serve(fd, p[1]);
    char name[64];
    snprintf(name, sizeof name, "%s/f", dir);
    int f = open(name, O_RDONLY);
    if (f < 0)
        return perror("open"), 2;

    struct pollfd v[2] = {{p[0], POLLIN, 0}, {f, POLLIN, 0}};
    long t = ms();
    int r = poll(v, 2, 2000);
    t = ms() - t;
    say(r == 1 && v[0].revents == POLLIN && t < 1000, "poll sees what came while it asked", t);
    (void)!read(p[0], &c, 1);

    // select は小さい番号から見る: パイプのほうが先に見られる
    fd_set s;
    FD_ZERO(&s);
    FD_SET(p[0], &s);
    FD_SET(f, &s);
    struct timeval tv = {2, 0};
    t = ms();
    r = select((f > p[0] ? f : p[0]) + 1, &s, NULL, NULL, &tv);
    t = ms() - t;
    say(r == 1 && FD_ISSET(p[0], &s) && t < 1000, "select sees what came while it asked", t);

    close(f);
    umount2(dir, MNT_DETACH);
    kill(srv, SIGKILL);
    waitpid(srv, NULL, 0);
    rmdir(dir);
    printf("fusepoll: %d failed\n", bad);
    return bad != 0;
}
