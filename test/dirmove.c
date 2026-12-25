// 名前を変えたあとの、いまのディレクトリと開いているディレクトリとファイル (Linux は名前でなく dentry を持つので、ついていく):
//   ほかのプロセスが cwd を a から b に変え、新しい a を作ったあとの、相対の名前で作る・見る・上へ (..)、getcwd、/proc/self/cwd
//   上のディレクトリの名前が変わったとき、深いところへ動いたとき、2 つを入れかえた (RENAME_EXCHANGE) とき
//   dirfd からの openat、fstatat、renameat、fchdir、/proc/self/fd/N の名前、maps の名前、動かしている実行ファイル (/proc/self/exe)
//   開いているファイルの名前を変えたとき、上書きされて消えたとき (deleted)
//   cwd が消されたとき (rmdir、rename の上書き): 同じ名前で作りなおしても、中を見たり、そこに書いたりしない
//   ほかのプロセスが名前を変えつづけるあいだ、その中のスレッドの相対の名前の open、stat、作って消すのと getcwd がしくじらない
// dirmove [DIR...] (なければいまのディレクトリ) で。Linux と同じ答え。失敗した数を返す
// gcc -O2 -static -pthread -o dirmove test/dirmove.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef RENAME_EXCHANGE
#define RENAME_EXCHANGE 2
#endif
static int bad;
static char top[4096];
static void yes(const char *what, int ok) {
    printf("%s %s\n", ok ? "ok  " : "FAIL", what);
    bad += !ok;
}
// top からの名前か (what は "b/f" のように)
static void name(const char *what, const char *got, const char *want) {
    char w[8192];
    snprintf(w, sizeof w, "%s/%s", top, want);
    int ok = !strcmp(got, w);
    printf("%s %s: %s\n", ok ? "ok  " : "FAIL", what, strncmp(got, top, strlen(top)) ? got : got + strlen(top) + 1);
    bad += !ok;
}
static const char *link_of(const char *p) {
    static char l[4096];
    ssize_t n = readlink(p, l, sizeof l - 1);
    l[n < 0 ? 0 : n] = 0;
    return l;
}
static const char *fd_name(int fd) {
    char p[64];
    snprintf(p, sizeof p, "/proc/self/fd/%d", fd);
    return link_of(p);
}
static int there(const char *p) { return access(p, F_OK) == 0; }
static int make(int dir, const char *p) {
    int fd = openat(dir, p, O_CREAT | O_RDWR | O_EXCL, 0644);
    if (fd >= 0) close(fd);
    return fd >= 0;
}
// ほかのプロセスで: f のあいだ、呼んだプロセスは待つ
#define OTHER(body) do { pid_t p_ = fork(); if (!p_) { if (chdir(top)) _exit(9); body; _exit(0); } int s_; waitpid(p_, &s_, 0); if (s_) { yes("the other process", 0); } } while (0)
#define DO(e) do { if (e) { perror(#e); _exit(1); } } while (0)

static const char *map_name(void *at) {
    static char line[4200];
    FILE *f = fopen("/proc/self/maps", "r");
    char *r = "";
    while (fgets(line, sizeof line, f))
        if (strtoul(line, 0, 16) == (unsigned long)at) {
            line[strcspn(line, "\n")] = 0;
            r = strchr(line, '/') ?: "";
            break;
        }
    fclose(f);
    return r;
}

// 名前を変えられているあいだ: cwd は 1 つなので、どの答えも変わらない
static volatile int stop;
static const char *miss[4];
static void *user(void *a) {
    long n = (long)a;
    char f[32], b[4096], x[4200], y[4200];
    snprintf(f, sizeof f, "t%ld", n);
    snprintf(x, sizeof x, "%s/x/in", top);
    snprintf(y, sizeof y, "%s/y/in", top);
    while (!stop && !miss[n]) {
        struct stat st;
        int fd = open("file", O_RDONLY);
        if (fd < 0) miss[n] = "open";
        else close(fd);
        if (stat("file", &st)) miss[n] = "stat";
        if (stat("../in/file", &st)) miss[n] = "stat ..";
        if (!make(AT_FDCWD, f)) miss[n] = "create";
        else if (unlink(f)) miss[n] = "unlink";
        if (!getcwd(b, sizeof b) || (strcmp(b, x) && strcmp(b, y))) miss[n] = "getcwd";
    }
    return 0;
}
static void busy(void) {
    if (mkdir("x", 0755) || mkdir("x/in", 0755) || chdir("x/in") || !make(AT_FDCWD, "file")) {
        yes("make x", 0);
        return;
    }
    stop = 0;
    memset(miss, 0, sizeof miss);
    pthread_t t[3];
    for (long i = 0; i < 3; i++) pthread_create(&t[i], 0, user, (void *)i);
    OTHER(for (int i = 0; i < 500; i++) DO(rename("x", "y") || rename("y", "x")));
    stop = 1;
    for (int i = 0; i < 3; i++) {
        pthread_join(t[i], 0);
        if (miss[i]) printf("     thread %d: %s: %s\n", i, miss[i], strerror(errno));
    }
    yes("relative names while the directory is being renamed", !miss[0] && !miss[1] && !miss[2]);
    if (chdir(top)) _exit(1);
}

// いまのディレクトリは消したもの (ino)
static void gone(const char *what, ino_t ino, const char *want) {
    struct stat st = {0}, up = {0};
    char b[4096];
    printf("%s:\n", what);
    yes("stat .", !stat(".", &st) && st.st_ino == ino && st.st_nlink == 0);
    yes("stat ..", !stat("..", &up) && !stat(top, &st) && st.st_ino == up.st_ino && !access("../here", F_OK));
    errno = 0;
    yes("a name in it", access("inside", F_OK) && errno == ENOENT);
    errno = 0;
    yes("open to create", open("made", O_CREAT | O_RDWR, 0644) < 0 && errno == ENOENT);
    errno = 0;
    yes("mkdir", mkdir("madedir", 0755) < 0 && errno == ENOENT);
    errno = 0;
    yes("getcwd", !getcwd(b, sizeof b) && errno == ENOENT);
    name("/proc/self/cwd", link_of("/proc/self/cwd"), want);
    yes("stat /proc/self/cwd", !stat("/proc/self/cwd", &st) && st.st_ino == ino);
    int fd = open(".", O_RDONLY | O_DIRECTORY);
    yes("open .", fd >= 0 && !fstat(fd, &st) && st.st_ino == ino);
    close(fd);
}

static void removed(void) {
    struct stat st;
    char b[4096], x[4200];
    DO(mkdir("p", 0755) || !make(AT_FDCWD, "here") || stat("p", &st));
    int fd = open("p", O_RDONLY | O_DIRECTORY);
    DO(chdir("p"));
    OTHER(DO(rmdir("p")));
    gone("the cwd is removed", st.st_ino, "p (deleted)");
    OTHER(DO(mkdir("p", 0755) || !make(AT_FDCWD, "p/inside")));
    gone("another one with its name", st.st_ino, "p (deleted)");
    yes("chdir .", !chdir("."));
    pid_t c = fork();
    if (!c) {
        bad = 0;
        gone("in a child", st.st_ino, "p (deleted)");
        _exit(bad);
    }
    int s;
    waitpid(c, &s, 0);
    bad += s != 0;
    yes("chdir ..", !chdir("..") && getcwd(b, sizeof b) && !strcmp(b, top));
    yes("fchdir", !fchdir(fd));
    gone("after fchdir", st.st_ino, "p (deleted)");
    yes("chdir to the path", snprintf(x, sizeof x, "%s/p", top) > 0 && !chdir(x) && there("inside"));
    DO(stat(".", &st));
    OTHER(DO(unlink("p/inside") || mkdir("q", 0755) || !make(AT_FDCWD, "q/inside") || rename("q", "p")));
    gone("another directory renamed over it", st.st_ino, "p (deleted)");
    close(fd);
    DO(chdir(top));
}

static void in(const char *where) {
    char b[4096];
    snprintf(top, sizeof top, "%s/dirmoveXXXXXX", where);
    if (!mkdtemp(top) || chdir(top)) {
        perror(top);
        exit(2);
    }
    printf("-- %s\n", where);

    // cwd の名前が変わる
    DO(mkdir("a", 0755) || chdir("a"));
    yes("make before", make(AT_FDCWD, "before"));
    int da = open(".", O_RDONLY | O_DIRECTORY);
    struct stat was, now;
    fstat(da, &was);
    OTHER(DO(rename("a", "b") || mkdir("a", 0755)));
    yes("stat . is the same directory", !stat(".", &now) && now.st_ino == was.st_ino);
    yes("the old file is there", there("before"));
    yes("make in it", make(AT_FDCWD, "after"));
    name("getcwd", getcwd(b, sizeof b) ?: strerror(errno), "b");
    name("/proc/self/cwd", link_of("/proc/self/cwd"), "b");
    name("the directory's fd", fd_name(da), "b");
    yes("the new file is in b", there("../b/after") && !there("../a/after"));
    yes("openat makes in it", make(da, "at") && there("../b/at") && !there("../a/at"));
    yes("mkdir and rmdir in it", !mkdirat(da, "d", 0755) && there("../b/d") && !unlinkat(da, "d", AT_REMOVEDIR));
    yes("renameat in it", !renameat(da, "at", AT_FDCWD, "at2") && there("../b/at2"));
    yes("unlinkat in it", !unlinkat(da, "at2", 0) && !there("../b/at2"));

    // 上のディレクトリの名前
    DO(mkdir("sub", 0755) || chdir("sub"));
    int f = open("file", O_CREAT | O_RDWR, 0644);
    (void)!write(f, "x", 1);
    void *m = mmap(0, 4096, PROT_READ, MAP_SHARED, f, 0);
    OTHER(DO(rename("b", "c") || mkdir("b", 0755) || mkdir("b/sub", 0755)));
    name("getcwd under a renamed directory", getcwd(b, sizeof b) ?: strerror(errno), "c/sub");
    name("a file's fd", fd_name(f), "c/sub/file");
    name("maps", map_name(m), "c/sub/file");
    yes("make in it", make(AT_FDCWD, "deep") && there("../../c/sub/deep") && !there("../../b/sub/deep"));

    // 深いところへ動く
    OTHER(DO(rename("c/sub", "a/moved")));
    name("getcwd after a move", getcwd(b, sizeof b) ?: strerror(errno), "a/moved");
    yes(".. is the new parent", !make(AT_FDCWD, "../moved") && errno == EEXIST && !there("../before"));
    name("the file's fd", fd_name(f), "a/moved/file");

    // 入れかえ
    OTHER(DO(syscall(SYS_renameat2, AT_FDCWD, "a", AT_FDCWD, "c", RENAME_EXCHANGE)));
    name("getcwd after an exchange", getcwd(b, sizeof b) ?: strerror(errno), "c/moved");
    name("the other one's fd", fd_name(da), "a");
    yes("the old file is in a", there("../../a/before"));
    yes("fchdir", !fchdir(da) && there("before"));
    name("getcwd", getcwd(b, sizeof b) ?: strerror(errno), "a");

    // ファイル
    DO(chdir(top));
    int g = open("one", O_CREAT | O_RDWR, 0644), h = open("two", O_CREAT | O_RDWR, 0644);
    OTHER(DO(rename("one", "two")));
    name("a renamed file's fd", fd_name(g), "two");
    name("the replaced file's fd", fd_name(h), "two (deleted)");
    char p[64];
    snprintf(p, sizeof p, "/proc/self/fd/%d", g);
    int again = open(p, O_RDONLY);
    yes("open it again", again >= 0 && !fstat(again, &now) && !fstat(g, &was) && now.st_ino == was.st_ino);
    if (again >= 0) close(again);
    // 名前の頭が同じだけのものは、そのまま
    DO(mkdir("x", 0755) || mkdir("xy", 0755));
    int y = open("xy", O_RDONLY | O_DIRECTORY);
    OTHER(DO(rename("x", "z")));
    name("a name with the same beginning", fd_name(y), "xy");
    // 名前が 2 つあるファイル: 開いた名前だけがついていく
    int l1 = open("two", O_RDONLY);
    DO(link("two", "three"));
    int l2 = open("three", O_RDONLY);
    OTHER(DO(rename("three", "four")));
    name("the link not renamed", fd_name(l1), "two");
    name("the link renamed", fd_name(l2), "four");
    close(l1), close(l2), close(g), close(h), close(y), close(f), close(da);
    munmap(m, 4096);

    // 動かしている実行ファイル
    OTHER({
        snprintf(b, sizeof b, "cp /proc/%d/exe %s/prog", getppid(), top);
        DO(system(b));
    });
    pid_t c = fork();
    if (!c) {
        execl("./prog", "prog", "exe", (char *)0);
        _exit(9);
    }
    int s;
    waitpid(c, &s, 0);
    yes("a running program's name", s == 0);
    busy();
    DO(chdir(top));
    removed();
    DO(chdir("/"));
    snprintf(b, sizeof b, "rm -rf %s", top);
    (void)!system(b);
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    char here[2048];
    if (argc > 1 && !strcmp(argv[1], "exe")) {  // prog を prog2 に変えてから、自分の名前
        (void)!getcwd(top, sizeof top);
        OTHER(DO(rename("prog", "prog2")));
        name("/proc/self/exe", link_of("/proc/self/exe"), "prog2");
        return bad;
    }
    for (int i = 1; i < argc; i++) in(argv[i]);
    if (argc < 2) {
        if (!getcwd(here, sizeof here)) return 2;
        in(here);
    }
    printf("dirmove: %d failed\n", bad);
    return bad != 0;
}
