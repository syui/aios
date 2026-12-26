// 大きなロックなしの道 (開く、読む、書く、閉じる、stat、作る、消す、一覧、パイプ、ソケット) と、それを止める印を付けたり外したりする人を、
// いっしょに。印は、道に入るときに見る: 入ったあとで付けられたものに気づいて、大きなロックの中のものにさわらないか。
// カーネルのログに bkl: (大きなロックなしでさわった) が出ていないか見るので、root で。
//   togglerace DIR [秒]   DIR は ext4 に。窓はとても短いので、AIOS_YIELD=1 のカーネル (doc/debug.md) だとよく見つかる
#define _GNU_SOURCE
#include <dirent.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/fanotify.h>
#include <sys/file.h>
#include <sys/inotify.h>
#include <sys/klog.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static long end;

static long now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000L + t.tv_nsec / 1000000;
}

static unsigned rnd(unsigned *r, unsigned n) {
    *r = *r * 1103515245 + 12345;
    return (*r >> 16) % n;
}

static char *file(char *f, unsigned *r) {
    sprintf(f, "t%u/f%u", rnd(r, 3), rnd(r, 6));
    return f;
}

// ---- 速い道を通る人 ----

static void one(unsigned *r, char *b, int *sv, int *pp) {
    char f[40], g[40];
    struct stat st;
    int d = -1;
    ssize_t n = 0;
    file(f, r);
    switch (rnd(r, 11)) {
    case 0:
    case 1:
        if ((d = open(f, O_RDONLY)) >= 0)
            n = read(d, b, 100) + pread(d, b, 4096, 10) + fstat(d, &st);
        break;
    case 2:
        if ((d = open(f, O_RDWR | O_CREAT, 0644)) >= 0)
            n = write(d, b, rnd(r, 5000)) + pwrite(d, b, 100, 50);
        break;
    case 3:
        if ((d = open(f, O_WRONLY | O_CREAT | O_APPEND, 0644)) >= 0) n = write(d, b, 100);
        break;
    case 4: unlink(f); break;
    case 5: n = stat(f, &st) + access(f, R_OK); break;
    case 6: rename(f, file(g, r)); break;
    case 7: {
        DIR *q = opendir("t0");
        while (q && readdir(q)) {}
        if (q) closedir(q);
        break;
    }
    case 8: n = write(sv[0], b, 50) + read(sv[1], b, 50) + write(pp[1], b, 50) + read(pp[0], b, 50); break;
    case 9:
        if ((d = open(f, O_RDONLY)) >= 0) {
            char *m = mmap(0, 4096, PROT_READ, MAP_PRIVATE, d, 0);
            struct iovec v = {b, 64};
            n = preadv(d, &v, 1, 0);
            if (m != MAP_FAILED) munmap(m, 4096);
        }
        break;
    case 10:
        if ((d = open(f, O_RDWR | O_CREAT | O_TRUNC, 0644)) >= 0) {
            n = write(d, b, 4096);
            if (rnd(r, 8) == 0) fdatasync(d);
            close(dup(d));
        }
    }
    (void)n;
    if (d >= 0) close(d);
}

static void *work(void *a) {
    unsigned r = (unsigned)(long)a * 7919 + getpid();
    char *b = calloc(1, 9000);
    int sv[2], pp[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv) || pipe(pp)) return 0;
    while (now() < end)
        for (int i = 0; i < 200; i++) one(&r, b, sv, pp);
    return 0;
}

// ---- 印を付けたり外したりする人 ----

static char b[65536];

static void watch(unsigned *r, const char *f, const char *dir, int in) {
    static const int m[] = {IN_CLOSE, IN_OPEN, IN_ACCESS, IN_MODIFY, IN_ATTRIB, IN_CREATE | IN_DELETE, IN_MOVE, IN_ALL_EVENTS, IN_DELETE_SELF};
    int w = inotify_add_watch(in, rnd(r, 2) ? f : dir, m[rnd(r, 9)]);
    if (rnd(r, 4) == 0) usleep(rnd(r, 100));
    if (w >= 0) inotify_rm_watch(in, w);
    while (read(in, b, sizeof b) > 0) {}
}

static void fan(unsigned *r, const char *dir, int fa) {
    static const unsigned long m[] = {FAN_OPEN, FAN_CLOSE, FAN_ACCESS, FAN_MODIFY, FAN_OPEN | FAN_CLOSE | FAN_ACCESS | FAN_MODIFY};
    unsigned long x = m[rnd(r, 5)] | (rnd(r, 2) ? FAN_EVENT_ON_CHILD : 0);
    if (!fanotify_mark(fa, FAN_MARK_ADD | (rnd(r, 3) ? 0 : FAN_MARK_MOUNT), x, AT_FDCWD, dir) && rnd(r, 4) == 0) usleep(rnd(r, 100));
    fanotify_mark(fa, FAN_MARK_FLUSH, 0, AT_FDCWD, 0);
    fanotify_mark(fa, FAN_MARK_FLUSH | FAN_MARK_MOUNT, 0, AT_FDCWD, 0);
    ssize_t n;
    while ((n = read(fa, b, sizeof b)) > 0)
        for (struct fanotify_event_metadata *e = (void *)b; FAN_EVENT_OK(e, n); e = FAN_EVENT_NEXT(e, n))
            if (e->fd >= 0) close(e->fd);
}

static void trace(const char *f) {
    pid_t p = fork();
    if (!p) {
        for (int i = 0; i < 20; i++) {
            int d = open(f, O_RDONLY);
            if (d >= 0 && read(d, b, 9) >= 0) close(d);
        }
        _exit(0);
    }
    int st;
    if (ptrace(PTRACE_SEIZE, p, 0, PTRACE_O_TRACESYSGOOD | PTRACE_O_EXITKILL) == 0) {
        ptrace(PTRACE_INTERRUPT, p, 0, 0);
        for (int i = 0; i < 30 && waitpid(p, &st, 0) == p && WIFSTOPPED(st); i++) ptrace(PTRACE_SYSCALL, p, 0, 0);
        ptrace(PTRACE_DETACH, p, 0, 0);
    }
    kill(p, SIGKILL);
    waitpid(p, &st, 0);
}

static void toggle(int k) {
    unsigned r = k * 31 + getpid();
    int in = inotify_init1(IN_NONBLOCK), fa = fanotify_init(FAN_CLASS_NOTIF | FAN_NONBLOCK, O_RDONLY), d;
    signal(SIGIO, SIG_IGN);
    if (k == 2 && fa < 0) return;
    while (now() < end) {
        char f[40], dir[8];
        file(f, &r);
        snprintf(dir, sizeof dir, "t%u", rnd(&r, 3));
        switch (k) {
        case 0: watch(&r, f, dir, in); break;
        case 1: // リース
            if ((d = open(f, O_RDONLY)) < 0) break;
            if (fcntl(d, F_SETLEASE, rnd(&r, 2) ? F_RDLCK : F_WRLCK) == 0 && rnd(&r, 2)) usleep(rnd(&r, 50));
            fcntl(d, F_SETLEASE, F_UNLCK);
            close(d);
            break;
        case 2: fan(&r, dir, fa); break;
        case 3: { // ロック
            struct flock l = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_len = 10};
            if ((d = open(f, O_RDWR)) < 0) break;
            if (rnd(&r, 2)) flock(d, LOCK_EX | LOCK_NB);
            else fcntl(d, rnd(&r, 2) ? F_OFD_SETLK : F_SETLK, &l);
            close(d);
            break;
        }
        case 4: trace(f); break;
        case 5: // マウント
            if (mount("t1", "t1", 0, MS_BIND, 0) == 0) {
                mount(0, "t1", 0, MS_REMOUNT | MS_BIND | (rnd(&r, 2) ? MS_RDONLY : MS_NOATIME), 0);
                umount2("t1", MNT_DETACH);
            }
            usleep(rnd(&r, 300));
            break;
        case 6: // dnotify
            if ((d = open(dir, O_RDONLY | O_DIRECTORY)) < 0) break;
            fcntl(d, F_NOTIFY, DN_CREATE | DN_DELETE | DN_MODIFY | DN_ACCESS | DN_MULTISHOT);
            if (rnd(&r, 2)) usleep(rnd(&r, 60));
            close(d);
            break;
        case 7:
            d = chmod(f, rnd(&r, 2) ? 0644 : 0600) + chown(f, 0, rnd(&r, 3)) + truncate(f, rnd(&r, 9000));
            if (link(f, "t0/ln") == 0) unlink("t0/ln");
        }
    }
}

int main(int argc, char **argv) {
    if (argc < 2 || chdir(argv[1])) return perror("DIR"), 1;
    char f[40];
    for (int i = 0; i < 3; i++) sprintf(f, "t%d", i), mkdir(f, 0755);
    int k = open("/dev/kmsg", O_WRONLY), st, bad = 0;
    dprintf(k, "togglerace: start\n");
    end = now() + (argc > 2 ? atoi(argv[2]) : 8) * 1000;
    for (int i = 0; i < 11; i++)
        if (!fork()) {
            prctl(PR_SET_PDEATHSIG, SIGKILL);
            if (i < 8) toggle(i);
            else if (i == 8) work((void *)9);
            else {
                pthread_t t[3];
                for (long j = 0; j < 3; j++) pthread_create(&t[j], 0, work, (void *)(j + 1));
                for (int j = 0; j < 3; j++) pthread_join(t[j], 0);
            }
            _exit(0);
        }
    while (wait(&st) > 0)
        if (st) printf("  FAIL a child ended with %x\n", st), bad++;
    for (int i = 0; i < 18; i++) sprintf(f, "t%d/f%d", i / 6, i % 6), unlink(f);
    for (int i = 0; i < 3; i++) sprintf(f, "t%d", i), rmdir(f);
    static char m[1 << 18];
    int c = klogctl(3, m, sizeof m - 1);
    if (c < 0) return perror("klogctl"), 1;
    char *s = m, *e;
    while ((e = strstr(s, "togglerace: start"))) s = e + 1;
    for (e = s; (e = strstr(e, "bkl: ")); e++) printf("  FAIL %.80s\n", e), bad++;
    printf("togglerace: %d failed\n", bad);
    return bad != 0;
}
