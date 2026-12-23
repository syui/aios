// mount -o remount,ro (Linux の reconfigure_super と sb_prepare_remount_readonly。root で): 書ける口で開いたファイルや、
// 消したのにまだ開いているファイルがあれば EBUSY、なければ読むだけになって、書くものはみな EROFS。rw でもどる
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static int fails;
static void is(const char *what, long got, int want) {
    int ok = got == want;
    printf("%s %s", ok ? "ok" : "FAIL", what);
    if (!ok) printf(": %ld, wanted %d", got, want), fails++;
    printf("\n");
}
#define R(call) ((call) < 0 ? -errno : 0)
static char d[] = "/tmp/remountro-XXXXXX", f[64], g[64];
static long again(unsigned long fl) { return R(mount(0, d, 0, MS_REMOUNT | fl, 0)); }
static long put(const char *p) {
    int fd = open(p, O_WRONLY | O_CREAT, 0644);
    if (fd < 0) return -errno;
    long r = R(write(fd, "x", 1));
    close(fd);
    return r;
}

int main(void) {
    if (geteuid()) return puts("skip: needs root"), 0;
    if (unshare(CLONE_NEWNS) || mount(0, "/", 0, MS_REC | MS_PRIVATE, 0)) return perror("unshare"), 1;
    if (!mkdtemp(d) || mount("t", d, "tmpfs", 0, 0)) return perror("tmpfs"), 1;
    snprintf(f, sizeof f, "%s/f", d), snprintf(g, sizeof g, "%s/g", d);
    is("write a file", put(f), 0);
    int fd = open(f, O_WRONLY);
    is("ro while a file is open to write", again(MS_RDONLY), -EBUSY);
    is("it still takes a write", R(write(fd, "y", 1)), 0);
    close(fd);

    fd = open(f, O_RDWR);
    char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    close(fd);
    is("ro while a shared mapping can write", again(MS_RDONLY), -EBUSY);
    munmap(m, 4096);

    fd = open(f, O_RDWR);
    m = mmap(0, 4096, PROT_READ, MAP_SHARED, fd, 0);
    close(fd);
    is("ro while a mapping of a file open to write is there", again(MS_RDONLY), -EBUSY);
    munmap(m, 4096);

    put(g);
    fd = open(g, O_RDONLY);
    unlink(g);
    is("ro while a removed file is open", again(MS_RDONLY), -EBUSY);
    close(fd);

    fd = open(f, O_RDONLY);
    is("ro while a file is open to read", again(MS_RDONLY), 0);
    is("open to write", put(f), -EROFS);
    is("make a file", put(g), -EROFS);
    is("mkdir", R(mkdir(g, 0755)), -EROFS);
    is("unlink", R(unlink(f)), -EROFS);
    is("chmod", R(chmod(f, 0600)), -EROFS);
    is("truncate", R(truncate(f, 0)), -EROFS);
    is("ro again", again(MS_RDONLY), 0);
    is("rw", again(0), 0);
    is("write after rw", put(f), 0);
    close(fd);

    // 新しい口 (fspick)
    int c = syscall(SYS_fspick, AT_FDCWD, d, 0);
    if (c >= 0) {
        fd = open(f, O_WRONLY);
        is("fsconfig ro", R(syscall(SYS_fsconfig, c, 0, "ro", 0, 0)), 0);
        is("reconfigure while a file is open to write", R(syscall(SYS_fsconfig, c, 7, 0, 0, 0)), -EBUSY);
        close(fd), close(c);
        c = syscall(SYS_fspick, AT_FDCWD, d, 0);
        is("fsconfig ro, a new context", R(syscall(SYS_fsconfig, c, 0, "ro", 0, 0)), 0);
        is("reconfigure", R(syscall(SYS_fsconfig, c, 7, 0, 0, 0)), 0);
        is("open to write after it", put(f), -EROFS);
        close(c);
    }
    umount2(d, MNT_DETACH), rmdir(d);
    printf("remountro: %d failed\n", fails);
    return fails != 0;
}
