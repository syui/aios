// マウントの namespace の口 (/proc/PID/ns/mnt) を bind できるのは、いまの namespace よりあとに作られたものだけ (Linux の mnt_ns_loop)。
// 自分や、前からあるものを置けると、持ちあって輪になり、だれも使わなくなっても消えない。置いた口は、そのマウントの中のもの: 名前は置いた
// ところ、開いているあいだは外せない (前は、使っている途中でも外せて、mountinfo の種類は / のものだった)。root で (Linux でも同じ答え)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define OPEN_TREE 428
#define MOVE_MOUNT 429
#define T "/tmp/nsloop"

static int bad;
static void is(const char *what, long got, long want) {
    printf("%s %s: %ld (want %ld)\n", got == want ? "ok" : "FAIL", what, got, want);
    bad += got != want, fflush(stdout);
}
static int err(long r) { return r < 0 ? errno : 0; }
static void file(const char *p) { close(open(p, O_CREAT | O_WRONLY, 0600)); }
// いまの namespace で、p の上にマウントがあるか
static int on(const char *p) {
    char l[4096], w[300];
    int n = 0;
    FILE *f = fopen("/proc/self/mountinfo", "r");
    snprintf(w, sizeof w, " %s ", p);
    while (f && fgets(l, sizeof l, f))
        n += strstr(l, w) != 0;
    if (f)
        fclose(f);
    return n;
}

// p のマウントの、mountinfo の根と、種類から先
static void line(const char *what, const char *p, const char *want) {
    char l[4096], w[300], root[300] = "", at[300] = "", rest[300] = "", got[1000] = "";
    FILE *f = fopen("/proc/self/mountinfo", "r");
    while (f && fgets(l, sizeof l, f))
        if (sscanf(l, "%*d %*d %*s %299s %299s %*s - %299[^\n]", w, at, rest) == 3 && !strcmp(at, p))
            strcpy(root, w), snprintf(got, sizeof got, "%.4s %s", root, rest);
    if (f)
        fclose(f);
    printf("%s %s: [%s] (want [%s])\n", !strcmp(got, want) ? "ok" : "FAIL", what, got, want);
    bad += strcmp(got, want) != 0, fflush(stdout);
}
// fd の名前が want か
static int called(int f, const char *want) {
    char p[40], l[300] = "";
    snprintf(p, sizeof p, "/proc/self/fd/%d", f);
    return readlink(p, l, sizeof l - 1) > 0 && !strncmp(l, want, strlen(want));
}

int main(void) {
    char p[64];
    int up[2], to[2];
    mkdir(T, 0755);
    if (unshare(CLONE_NEWNS) || mount(0, "/", 0, MS_REC | MS_PRIVATE, 0) || mount("t", T, "tmpfs", 0, 0) || pipe(up) || pipe(to))
        return perror("nsloop"), 1;
    file(T "/own"), file(T "/kid"), file(T "/old"), file(T "/net"), file(T "/tree"), mkdir(T "/a", 0755), mkdir(T "/b", 0755), file(T "/a/kid");
    is("bind my own", err(mount("/proc/self/ns/mnt", T "/own", 0, MS_BIND, 0)), EINVAL);
    is("bind an older one", err(mount("/proc/1/ns/mnt", T "/old", 0, MS_BIND, 0)), EINVAL);
    is("bind the network's", err(mount("/proc/self/ns/net", T "/net", 0, MS_BIND, 0)), 0);
    line("it in mountinfo", T "/net", "net: nsfs nsfs rw");
    int n = open("/proc/self/ns/net", O_RDONLY), b = open(T "/net", O_RDONLY);
    is("the name of the open one", called(n, "net:["), 1);
    is("the name of the bound one", called(b, T "/net"), 1);
    is("umount while it is open", err(umount(T "/net")), EBUSY);
    close(b);
    is("umount", err(umount(T "/net")), 0);
    snprintf(p, sizeof p, "/proc/self/fd/%d", n);
    is("bind through the descriptor", err(mount(p, T "/net", 0, MS_BIND, 0)), 0);
    line("it in mountinfo", T "/net", "net: nsfs nsfs rw");
    is("setns through it", err(setns(b = open(T "/net", O_RDONLY), CLONE_NEWNET)), 0);
    close(b), close(n);
    int mine = syscall(OPEN_TREE, AT_FDCWD, "/proc/self/ns/mnt", 1);
    is("open_tree of my own", err(mine), 0);
    is("move_mount of it here", err(syscall(MOVE_MOUNT, mine, "", AT_FDCWD, T "/tree", 4)), ELOOP);
    close(mine);
    // 子の namespace は、あとからのもの
    pid_t c = fork();
    if (!c) {
        char x;
        unshare(CLONE_NEWNS);
        (void)!write(up[1], "x", 1), (void)!read(to[0], &x, 1);
        _exit(0);
    }
    char x;
    (void)!read(up[0], &x, 1);
    snprintf(p, sizeof p, "/proc/%d/ns/mnt", c);
    is("bind a newer one", err(mount(p, T "/kid", 0, MS_BIND, 0)), 0);
    is("another in a directory", err(mount(T "/a", T "/a", 0, MS_BIND, 0)) | err(mount(p, T "/a/kid", 0, MS_BIND, 0)), 0);
    is("copy the directory with it", err(mount(T "/a", T "/b", 0, MS_BIND | MS_REC, 0)), 0);
    is("the copy is there", on(T "/b/kid"), 1);
    int tree = syscall(OPEN_TREE, AT_FDCWD, T "/a", 1 | 0x8000);
    is("open_tree with it", err(tree), 0);
    // もっと新しい namespace: 写しには入らない。口からも置けない
    pid_t d = fork();
    if (!d) {
        int was = bad;
        unshare(CLONE_NEWNS);
        is("a new copy: the file for the network", on(T "/net"), 1);
        is("a new copy: without the newer one", on(T "/kid"), 0);
        is("a new copy: the directory, without it", on(T "/b") * 10 + on(T "/b/kid"), 10);
        is("a new copy: put the tree there", err(syscall(MOVE_MOUNT, tree, "", AT_FDCWD, T "/b", 4)), ELOOP);
        is("a new copy: bind it again", err(mount(p, T "/kid", 0, MS_BIND, 0)), EINVAL);
        _exit(bad != was);
    }
    int st;
    waitpid(d, &st, 0), bad += st != 0;
    (void)!write(to[1], "x", 1), waitpid(c, 0, 0);
    // 子が終わっても、置いた口で入れる
    int f = open(T "/kid", O_RDONLY);
    if (!(d = fork()))
        _exit(setns(f, CLONE_NEWNS) ? 1 : on(T "/kid"));
    waitpid(d, &st, 0);
    is("setns through the bound file", st, 0);
    printf("nsloop: %d bad\n", bad);
    return bad != 0;
}
