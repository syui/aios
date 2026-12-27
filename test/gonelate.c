// もう名前のないファイルを、開いている口の道 (/proc/self/fd/N) で見張る: 最後の口を閉じたときに IN_DELETE_SELF と IN_IGNORED。
// あとから名前がついたもの (O_TMPFILE) は、閉じても来ないで、その名前を消したときに来る
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

static int in, bad;
static char dir[200];

static char *at(const char *n) {
    static char p[2][300];
    static int k;
    snprintf(p[k ^= 1], 300, "%s/%s", dir, n);
    return p[k];
}
// ためてあるできごとの印を足したもの (0 なら来ていない)
static void got(unsigned want, const char *what) {
    char b[4096] __attribute__((aligned(8)));
    unsigned m = 0;
    for (long i = 0, n = read(in, b, sizeof b); i < n;) {
        struct inotify_event *e = (void *)(b + i);
        m |= e->mask, i += sizeof *e + e->len;
    }
    printf("%s %s: %x\n", m == want ? "ok" : "FAIL", what, m), bad += m != want;
}
static int watch(int fd) {
    char p[64];
    snprintf(p, sizeof p, "/proc/self/fd/%d", fd);
    int w = inotify_add_watch(in, p, IN_DELETE_SELF | IN_MODIFY);
    if (w < 0)
        perror("inotify_add_watch"), bad++;
    return w;
}

int main(int argc, char **argv) {
    const unsigned end = IN_DELETE_SELF | IN_IGNORED;
    snprintf(dir, sizeof dir, "%s/gonelate.%d", argc > 1 ? argv[1] : "/tmp", getpid());
    if (mkdir(dir, 0755))
        return perror("mkdir"), 1;
    in = inotify_init1(IN_NONBLOCK);
    char p[64];

    int f = open(at("a"), O_CREAT | O_RDWR, 0600), g;
    inotify_add_watch(in, at("a"), IN_DELETE_SELF), unlink(at("a"));
    got(0, "watched, then unlinked, still open"), close(f), got(end, "  closed");

    f = open(at("a"), O_CREAT | O_RDWR, 0600), g = dup(f), unlink(at("a")), watch(f);
    got(0, "unlinked, then watched"), close(f), got(0, "  one fd closed, its dup is left"), close(g), got(end, "  both closed");

    f = open(at("a"), O_CREAT | O_RDWR, 0600), g = open(at("a"), O_RDONLY), unlink(at("a")), watch(f), close(f);
    got(0, "opened twice, unlinked, watched, one closed"), close(g), got(end, "  both closed");

    f = open(dir, O_TMPFILE | O_RDWR, 0600);
    if (f >= 0) {
        watch(f), got(0, "O_TMPFILE, watched"), close(f), got(end, "  closed");
        f = open(dir, O_TMPFILE | O_RDWR, 0600), watch(f), snprintf(p, sizeof p, "/proc/self/fd/%d", f);
        if (linkat(AT_FDCWD, p, AT_FDCWD, at("b"), AT_SYMLINK_FOLLOW))
            perror("linkat"), bad++;
        close(f), got(0, "O_TMPFILE, watched, linked, closed"), unlink(at("b")), got(end, "  unlinked");
    }

    f = memfd_create("m", 0), watch(f), close(f), got(end, "a memfd, watched and closed");

    f = open(at("a"), O_CREAT | O_RDWR, 0600), unlink(at("a")), inotify_rm_watch(in, watch(f));
    got(IN_IGNORED, "unlinked, watched, and the watch removed"), close(f), got(0, "  closed");

    f = open(at("a"), O_CREAT | O_RDWR, 0600), close(open(at("c"), O_CREAT | O_RDWR, 0600));
    inotify_add_watch(in, at("a"), IN_DELETE_SELF), rename(at("c"), at("a"));
    got(0, "replaced by a rename, still open"), close(f), got(end, "  closed"), unlink(at("a"));

    rmdir(dir);
    printf("gonelate: %d bad\n", bad);
    return bad != 0;
}
