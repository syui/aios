// こわれた (だれかが作った) ext4 で、カーネルが落ちないか、止まらないか: test/badext.py の中で /init として動く。
//   カーネルのコマンドラインに badext.make があれば: いろいろな形のもの (索引つきのディレクトリ、深い extent の木、大きな xattr、シンボリックリンク、消したまま
//   開いているもの) を作って、書いて、"badext: made" と言って待つ (ここで切る: orphan とジャーナルののこった像になる)
//   badext.data があれば: こわした像 (/img) を loop につないで /mnt にマウントし (書けなければ、読むだけで)、その中へ chroot して同じことをして、外して、
//   もう 1 度マウントして読む
//   なければ (像はこわしてある): /tmp に写した自分に替わってから、みなたどって、読んで、書いて、消す。答えは見ない
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/falloc.h>
#include <linux/loop.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>

static char buf[64 << 10];
static sigjmp_buf env;
static void onbus(int s) { siglongjmp(env, s); }

static void put(const char *p, size_t n) {
    int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    for (size_t k; n; n -= k) if (write(fd, buf, k = n < sizeof buf ? n : sizeof buf) <= 0) break;
    close(fd);
}

static void make(void) {
    char p[300], q[300];
    memset(buf, 'x', sizeof buf);
    mkdir("/d", 0755), mkdir("/s", 0755), mkdir("/s/t", 0755), mkdir("/s/t/u", 0755);
    for (int i = 0; i < 420; i++) snprintf(p, sizeof p, "/d/a-name-that-takes-some-room-%d", i), close(open(p, O_WRONLY | O_CREAT, 0644));
    // 穴だらけ: extent (か間接ブロック) の木が深くなる
    int fd = open("/holes", O_RDWR | O_CREAT, 0644);
    for (int i = 0; i < 500; i++) pwrite(fd, buf, 1024, (off_t)i * 8192);
    pwrite(fd, buf, 1024, 90ll << 20);
    close(fd);
    fd = open("/pre", O_RDWR | O_CREAT, 0644), fallocate(fd, 0, 0, 300 << 10), pwrite(fd, buf, 5000, 100000), close(fd);
    put("/plain", 200 << 10), put("/small", 100), put("/s/t/u/deep", 3000);
    link("/plain", "/s/hard");
    symlink("small", "/fast");
    memset(q, 'n', 200), q[200] = 0, symlink(q, "/slow");
    for (int i = 0; i < 6; i++) snprintf(p, sizeof p, "user.n%d", i), setxattr("/small", p, buf, 20 + i * 60, 0), setxattr("/plain", p, buf, 10, 0);
    setxattr("/d", "user.d", buf, 300, 0);
    mknod("/fifo", S_IFIFO | 0644, 0);
    for (int i = 0; i < 3; i++) snprintf(p, sizeof p, "/gone%d", i), put(p, 40000 * i + 10), open(p, O_RDWR), unlink(p);
    open("/holes", O_RDWR);
    sync();
    printf("badext: made\n");
    for (;;) pause();
}

static int seen, wrote;
static void look(const char *p, int depth, int change);
static void walk(const char *d, int depth, int change) {
    DIR *o = opendir(d);
    if (!o) return;
    struct dirent *e;
    char p[4096];
    for (int n = 0; n < 600 && (e = readdir(o)); n++) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..") || (depth == 0 && (!strcmp(e->d_name, "tmp") || !strcmp(e->d_name, "dev") || !strcmp(e->d_name, "run") || !strcmp(e->d_name, "proc") || !strcmp(e->d_name, "sys")))) continue;
        if (snprintf(p, sizeof p, "%s/%s", depth ? d : "", e->d_name) >= (int)sizeof p) continue;
        look(p, depth + 1, change);
    }
    seekdir(o, 3), readdir(o), rewinddir(o), readdir(o);
    closedir(o);
}

static void read_all(int fd, off_t size) {
    off_t at = 0;
    for (int i = 0; i < 24; i++) {
        off_t a = lseek(fd, at, SEEK_DATA);
        if (a < 0) a = at;
        ssize_t r = pread(fd, buf, sizeof buf, a);
        if (r <= 0) break;
        off_t h = lseek(fd, a, SEEK_HOLE);
        at = h > a + r ? h : a + r;
    }
    pread(fd, buf, 5000, size > 5000 ? size - 5000 : 0), pread(fd, buf, 5000, size / 2);
    if (sigsetjmp(env, 1) == 0) {
        volatile char c = 0;
        char *m = mmap(0, 64 << 10, PROT_READ, MAP_SHARED, fd, 0);
        if (m != MAP_FAILED) for (int i = 0; i < 16; i++) c += m[i << 12];
        if (m != MAP_FAILED) munmap(m, 64 << 10);
    }
}

static void look(const char *p, int depth, int change) {
    struct stat st;
    if (++seen > 4000) return;
    if (change == 2) {      // 消す
        if (lstat(p, &st) == 0 && S_ISDIR(st.st_mode) && depth < 12) walk(p, depth, change);
        if (unlink(p) && errno == EISDIR) rmdir(p);
        return;
    }
    int bad = lstat(p, &st);
    char v[2000];
    ssize_t n = llistxattr(p, buf, sizeof buf);
    if (n > 0) {
        char names[4096];
        n = n < 4000 ? n : 4000, memcpy(names, buf, n), names[n] = 0;
        for (char *x = names; x < names + n; x += strlen(x) + 1) lgetxattr(p, x, v, sizeof v);
    }
    if (bad) return;
    // 1 つのディレクトリに同じようなものがたくさんあるときは、いくつかだけ
    static int empty;
    int skip = S_ISREG(st.st_mode) && st.st_size == 0 && ++empty > 12;
    if (S_ISLNK(st.st_mode)) readlink(p, buf, sizeof buf), stat(p, &st);
    else if (S_ISDIR(st.st_mode)) {
        if (depth < 12) walk(p, depth, change);
        if (change) {
            char q[4096];
            for (int i = 0; i < 6; i++) if (snprintf(q, sizeof q, "%s/new-%d", p, i) < (int)sizeof q) put(q, i * 700);
            if (snprintf(q, sizeof q, "%s/new-dir", p) < (int)sizeof q) mkdir(q, 0755);
            char r[4096];
            if (snprintf(r, sizeof r, "%s/new-1", p) < (int)sizeof r) rename(r, q), rename(r, "/moved"), link("/moved", r);
        }
    } else if (S_ISREG(st.st_mode) && !skip) {
        int fd = open(p, O_RDONLY | O_NONBLOCK);
        if (fd >= 0) read_all(fd, st.st_size), close(fd);
        if (change && (fd = open(p, O_RDWR | O_NONBLOCK)) >= 0) {
            pwrite(fd, buf, 3000, 20000), pwrite(fd, buf, 100, st.st_size), pwrite(fd, buf, 100, st.st_size / 2);
            fallocate(fd, 0, 50000, 20000), fallocate(fd, FALLOC_FL_KEEP_SIZE | FALLOC_FL_PUNCH_HOLE, 4096, 30000);
            fallocate(fd, FALLOC_FL_COLLAPSE_RANGE, 4096, 4096), fallocate(fd, FALLOC_FL_INSERT_RANGE, 4096, 4096), fallocate(fd, FALLOC_FL_ZERO_RANGE, 9000, 9000);
            if (wrote++ % 3 == 0) fsync(fd);
            ftruncate(fd, 7777), ftruncate(fd, 100 << 10);
            close(fd);
        }
        if (change) lsetxattr(p, "user.new", v, 200, 0), lsetxattr(p, "user.n1", v, 1500, 0), lremovexattr(p, "user.n0"), chmod(p, 0600);
    }
}

/* こわした像を /mnt に。書けるようにできなければ、読むだけで */
static int bad_mount(const char *dev) {
    if (mount(dev, "/mnt", "ext4", 0, 0) == 0) return 0;
    printf("mount: %s\n", strerror(errno));
    return mount(dev, "/mnt", "ext4", MS_RDONLY, "noload");
}

static void say(const char *what) { printf("at %s\n", what); }

#include "mapmix.h"

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    mount("proc", "/proc", "proc", 0, 0);
    int c = open("/proc/cmdline", O_RDONLY);
    if (c >= 0) buf[read(c, buf, 4000) & 4095] = 0, close(c);
    if (argc < 2 && strstr(buf, "badext.make")) make();
    int data = argc < 2 && strstr(buf, "badext.data") != 0, loop = -1, mix = strstr(buf, "badext.mix") != 0;
    if (data) {
        mount("dev", "/dev", "devtmpfs", 0, 0);
        int img = open("/img", O_RDWR);
        loop = open("/dev/loop0", O_RDWR);
        if (loop < 0 || ioctl(loop, LOOP_SET_FD, img)) printf("badext: cannot make the loop: %s\n", strerror(errno));
        close(img);
        if (bad_mount("/dev/loop0")) printf("mount: %s\nbadext: done -1\n", strerror(errno)), reboot(RB_POWER_OFF);
    } else if (argc < 2) {
        // 自分のファイルの中身を、こわれたディスクから読まなくてよいように
        int in = open("/init", O_RDONLY), o = open("/tmp/init", O_WRONLY | O_CREAT, 0755);
        for (ssize_t n; (n = read(in, buf, sizeof buf)) > 0;) if (write(o, buf, n) != n) break;
        close(in), close(o);
        chdir("/tmp");
        execl("/tmp/init", "init", "again", NULL);
    }
    struct sigaction sa = {.sa_handler = onbus};
    sigaction(SIGBUS, &sa, 0), sigaction(SIGSEGV, &sa, 0);
    struct statfs sf;
    // 子で: 親 (init) は残る
    pid_t p = fork();
    if (!p) {
        if (data) chroot("/mnt"), chdir("/");
        statfs("/", &sf);
        say("read"), walk("/", 0, 0), look("/", 0, 0);
        say("write"), seen = 0, walk("/", 0, 1), look("/", 0, 1), sync();
        int fd = open("/", O_RDONLY);
        struct { unsigned long long a, b, c; } r = {0, -1ull, 0};
        ioctl(fd, _IOWR('X', 121, r), &r), close(fd);
        say("remove"), seen = 0, walk("/", 0, 2), sync();
        if (mix) {
            int bad = 0;
            say("mix");
            for (int seed = 1; seed <= 3; seed++) bad += mapmix("/", seed, 200);
            printf("mapmix: %d failed\n", bad);
        }
        say("fill");
        for (int i = 0; i < 40; i++) { char q[40]; snprintf(q, sizeof q, "/fill%d", i), put(q, 100000 * (i % 7)); }
        sync(), statfs("/", &sf);
        _exit(0);
    }
    int st;
    waitpid(p, &st, 0);
    if (data) {
        if (umount("/mnt")) printf("badext: cannot umount: %s\n", strerror(errno));
        int x = open("/dev/loop0", O_RDONLY | O_EXCL);
        if (x < 0) printf("badext: cannot take the disk back: %s\n", strerror(errno));
        close(x);
        if (bad_mount("/dev/loop0") == 0) {
            if (!(p = fork())) chroot("/mnt"), chdir("/"), walk("/", 0, 0), _exit(0);
            waitpid(p, 0, 0), umount("/mnt");
        }
    }
    printf("badext: done %d\n", st);
    sync();
    // (test/second.c が、外して、止める)
    if (getenv("SECOND")) return 0;
    reboot(RB_POWER_OFF);
    for (;;) pause();
}
