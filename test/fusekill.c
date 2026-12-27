// 答えない FUSE のサーバーを待つ人が、SIGKILL で終わるか。root で
//   サーバーが読む前の要求なら、すぐ終わる (Linux も)。読んだあとは、答えを 5 秒まで待って終わる (aios がえらんだちがい
//   fuse-killed-wait: Linux は答えまでずっと)。待つ人が /dev/fuse の口を自分でも持っていると、サーバーが死んでもつながりは切れない。
//   SIGKILL からの 5 秒なので、開いた口やマウントがいくつあっても 5 秒。遅れて来た答えの inode は FORGET で、開いた口は
//   RELEASE で返る。そのあとも、ファイルシステムは使える
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fuse.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define DIR "/tmp/fusekill"
static int bad, dev;
static void say(int ok, const char *what, long v) {
    printf("%s %s (%ld)\n", ok ? "ok" : "FAIL", what, v);
    bad += !ok;
}
static long ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static union {
    struct fuse_in_header h;
    char b[1 << 17];
} q;
static void reply(unsigned long unique, int err, const void *p, size_t n) {
    char b[512];
    struct fuse_out_header o = {sizeof o + n, err, unique};
    memcpy(b, &o, sizeof o);
    if (n)
        memcpy(b + sizeof o, p, n);
    if (write(dev, b, sizeof o + n) < 0 && errno != ENOENT)
        perror("reply"), bad++;
}
// いま q にある要求に、ふつうに答える
static void answer(void) {
    struct fuse_attr a = {.ino = q.h.nodeid, .mode = q.h.nodeid == 1 ? S_IFDIR | 0755 : S_IFREG | 0644, .nlink = 1};
    if (q.h.opcode == FUSE_INIT) {
        struct fuse_init_out o = {.major = 7, .minor = 31, .max_write = 4096, .max_readahead = 4096};
        reply(q.h.unique, 0, &o, sizeof o);
    } else if (q.h.opcode == FUSE_LOOKUP) {
        a.ino = 2, a.mode = S_IFREG | 0644;
        struct fuse_entry_out o = {.nodeid = 2, .attr = a};
        reply(q.h.unique, 0, &o, sizeof o);
    } else if (q.h.opcode == FUSE_GETATTR) {
        struct fuse_attr_out o = {.attr = a};
        reply(q.h.unique, 0, &o, sizeof o);
    } else if (q.h.opcode == FUSE_OPEN) {
        struct fuse_open_out o = {.fh = 77};
        reply(q.h.unique, 0, &o, sizeof o);
    } else if (q.h.opcode == FUSE_FLUSH || q.h.opcode == FUSE_RELEASE) {
        reply(q.h.unique, 0, 0, 0);
    } else if (q.h.opcode != FUSE_FORGET && q.h.opcode != FUSE_BATCH_FORGET && q.h.opcode != FUSE_INTERRUPT) {
        reply(q.h.unique, -ENOSYS, 0, 0);
    }
}
// 種類が op の要求が来るまで読む (答えずに q にのこす)。ほかには答える。t ms のうちに来なければ 0
static int take(unsigned op, int t) {
    for (long end = ms() + t; ms() < end;) {
        struct pollfd p = {dev, POLLIN, 0};
        if (poll(&p, 1, 50) > 0 && read(dev, &q, sizeof q) > 0) {
            if (q.h.opcode == op)
                return 1;
            answer();
        }
    }
    return 0;
}
// p が終わるまでの ms (15 秒で -1)。そのあいだ、サーバーは黙っている
static long ends(pid_t p) {
    for (long a = ms(); ms() < a + 15000; usleep(5000))
        if (waitpid(p, 0, WNOHANG) == p)
            return ms() - a;
    return -1;
}
static pid_t child(void (*f)(void)) {
    fflush(stdout);
    pid_t p = fork();
    if (!p)
        f(), _exit(0);
    return p;
}
static void do_stat(void) {
    struct stat s;
    _exit(stat(DIR "/a", &s) != 0);
}
static void do_open(void) { open(DIR "/a", O_RDONLY); }
static void do_two(void) {
    open(DIR "/a", O_RDONLY), open(DIR "2/a", O_RDONLY);
}
static void do_many(void) {
    for (int i = 0; i < 8; i++)
        open(DIR "/a", O_RDONLY);
    struct stat s;
    stat(DIR "/last", &s);
}
static void do_ns(void) {
    if (unshare(CLONE_NEWPID))
        _exit(1);
    pid_t p = fork();
    if (!p) {
        if (!fork())
            do_stat();
        pause();
    }
    int st;
    signal(SIGTERM, SIG_IGN);
    waitpid(p, &st, 0);
}

int main(void) {
    setvbuf(stdout, 0, _IOLBF, 0);
    mkdir(DIR, 0755);
    dev = open("/dev/fuse", O_RDWR | O_NONBLOCK);
    char o[99];
    snprintf(o, sizeof o, "fd=%d,rootmode=40000,user_id=0,group_id=0", dev);
    if (dev < 0 || mount("fusekill", DIR, "fuse", 0, o)) {
        perror("SKIP: fuse");
        return 0;
    }
    if (take(FUSE_INIT, 2000))
        answer();
    pid_t p = child(do_stat);
    usleep(100000), kill(p, SIGKILL);
    long t = ends(p);
    say(t >= 0 && t < 1000, "killed before the server reads: ends at once", t);

    p = child(do_stat);
    say(take(FUSE_LOOKUP, 2000), "a LOOKUP is read", 0);
    kill(p, SIGKILL), usleep(1000000);
    say(waitpid(p, 0, WNOHANG) == 0, "killed after the read: still waits for the answer", 0);
    answer(), t = ends(p);
    say(t >= 0 && t < 1000, "the answer comes: ends", t);

    p = child(do_stat);
    say(take(FUSE_LOOKUP, 2000), "a LOOKUP is read", 0);
    static char kept[4096];
    memcpy(kept, &q, sizeof kept);
    kill(p, SIGKILL), t = ends(p);
    say(t > 3000 && t < 9000, "no answer: ends in 5 s", t);
    memcpy(&q, kept, sizeof kept), answer();
    say(take(FUSE_FORGET, 2000) && q.h.nodeid == 2 && ((struct fuse_forget_in *)(&q.h + 1))->nlookup == 1, "the late LOOKUP is forgotten", q.h.nodeid);

    p = child(do_open);
    say(take(FUSE_OPEN, 2000), "an OPEN is read", 0);
    memcpy(kept, &q, sizeof kept);
    kill(p, SIGKILL), t = ends(p);
    say(t > 3000 && t < 9000, "no answer: ends in 5 s", t);
    memcpy(&q, kept, sizeof kept), answer();
    say(take(FUSE_RELEASE, 2000) && ((struct fuse_release_in *)(&q.h + 1))->fh == 77, "the late OPEN is released", 0);
    answer();

    p = child(do_many);
    while (take(FUSE_LOOKUP, 2000) && strcmp((char *)(&q.h + 1), "last"))
        answer();
    kill(p, SIGKILL), t = ends(p);
    say(t > 3000 && t < 9000, "eight open files and no answer: ends in 5 s", t);

    answer();
    p = child(do_open);
    say(take(FUSE_FLUSH, 2000), "a FLUSH of a process that exits is read", 0);
    usleep(200000), kill(p, SIGKILL), t = ends(p);
    say(t > 3000 && t < 9000, "killed while it exits: ends in 5 s", t);

    // 口が 2 つのマウントに: 1 つずつ 5 秒待たない
    answer();
    int one = dev, two = open("/dev/fuse", O_RDWR | O_NONBLOCK);
    snprintf(o, sizeof o, "fd=%d,rootmode=40000,user_id=0,group_id=0", two);
    mkdir(DIR "2", 0755);
    say(!mount("fusekill2", DIR "2", "fuse", 0, o), "a second mount", errno);
    dev = two;
    if (take(FUSE_INIT, 2000))
        answer();
    p = child(do_two);
    int got = 0;
    for (int i = 0; i < 20 && !got; i++)
        dev = i & 1 ? two : one, got = take(FUSE_FLUSH, 100);
    say(got, "a FLUSH of files on two mounts is read", 0);
    kill(p, SIGKILL), t = ends(p);
    say(t > 3000 && t < 7500, "files on two silent mounts: ends in 5 s", t);
    dev = one, umount2(DIR "2", MNT_DETACH), close(two), rmdir(DIR "2");

    p = child(do_stat);
    int st = -1;
    for (long end = ms() + 3000; ms() < end && waitpid(p, &st, WNOHANG) != p;)
        take(~0u, 20);
    say(st == 0, "the file system still works", st);

    p = child(do_ns);
    say(take(FUSE_LOOKUP, 2000), "a LOOKUP from a PID namespace is read", 0);
    char c[64];
    snprintf(c, sizeof c, "/proc/%d/task/%d/children", p, p);
    int f = open(c, O_RDONLY), n = f < 0 ? 0 : read(f, c, sizeof c - 1);
    c[n > 0 ? n : 0] = 0;
    pid_t in = atoi(c);
    if (in > 1)
        kill(in, SIGKILL);
    t = ends(p);
    say(in > 1 && t > 3000 && t < 9000, "a killed PID namespace ends in 5 s", t);

    umount2(DIR, MNT_DETACH), close(dev), rmdir(DIR);
    printf("%d bad\n", bad);
    return bad != 0;
}
