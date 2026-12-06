// getcwd の答え (aios がえらんだちがいの getcwd-unreachable): Linux とくらべる (test/ldiff.sh --root getcwd)。
//   plain       ふつうのディレクトリ: システムコールの答えはパスの長さ (NUL まで)、小さい入れものは ERANGE
//   deleted     消したディレクトリにいる: ENOENT
//   outside     chroot の外にいる (chdir せずに chroot): Linux のシステムコールは "(unreachable)" ではじまるパス、libc の
//               getcwd は ENOENT。aios はシステムコールも ENOENT (aios がえらんだちがい getcwd-unreachable: その 2 行だけちがう)
//   inside      chroot の中に入りなおすと、中から見たパス
// 1 行ずつ答え。DIR (既定 /tmp) の下に作る
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *dir = "/tmp";
static char base[4096];

// システムコールの getcwd: (答え, パス)。パスの先頭の base は "BASE" に
static void raw(const char *what, size_t size) {
    char b[8192];
    memset(b, 'x', sizeof b);
    long r = syscall(SYS_getcwd, b, size);
    if (r < 0) {
        printf("%s: syscall -> %s\n", what, strerrorname_np(errno));
        return;
    }
    char *p = b, out[8300];
    size_t n = strlen(base);
    char *at = strstr(p, base);
    if (n && at) {
        snprintf(out, sizeof out, "%.*sBASE%s", (int)(at - p), p, at + n);
        p = out;
    }
    printf("%s: syscall -> \"%s\" (returns len+1: %s)\n", what, p, (size_t)r == strlen(b) + 1 ? "yes" : "no");
}

static void libc(const char *what) {
    char b[8192];
    errno = 0;
    char *r = getcwd(b, sizeof b);
    if (!r) {
        printf("%s: getcwd -> %s\n", what, strerrorname_np(errno));
        return;
    }
    size_t n = strlen(base);
    printf("%s: getcwd -> \"%s%s\"\n", what, n && !strncmp(b, base, n) ? "BASE" : "", n && !strncmp(b, base, n) ? b + n : b);
}

int main(int argc, char **argv) {
    if (argc > 1)
        dir = argv[1];
    setvbuf(stdout, NULL, _IONBF, 0);
    snprintf(base, sizeof base, "%s/.getcwd-%d", dir, getpid());
    char path[4200];
    mkdir(base, 0755);
    if (chdir(base) < 0) {
        printf("cannot chdir %s: %s\n", base, strerrorname_np(errno));
        return 1;
    }
    // 自分のいるところの、ほんとうのパス (/tmp がリンクでも)
    if (!getcwd(base, sizeof base)) {
        printf("cannot getcwd\n");
        return 1;
    }
    raw("plain", 8192);
    libc("plain");
    raw("plain size 1", 1);
    raw("plain size 0", 0);
    raw("plain size exact", strlen(base) + 1);
    raw("plain size short", strlen(base));

    // 消したディレクトリ
    snprintf(path, sizeof path, "%s/gone", base);
    mkdir(path, 0755);
    pid_t c = fork();
    if (c == 0) {
        if (chdir(path) == 0 && rmdir(path) == 0) {
            raw("deleted", 8192);
            libc("deleted");
            // 同じ名前で作りなおしても、いるのは消したほう
            if (mkdir(path, 0755) == 0) {
                raw("deleted, same name made again", 8192);
                rmdir(path);
            }
        }
        _exit(0);
    }
    waitpid(c, NULL, 0);

    // 消したディレクトリの fd へ fchdir
    mkdir(path, 0755);
    c = fork();
    if (c == 0) {
        int fd = open(path, O_RDONLY | O_DIRECTORY);
        if (fd >= 0 && rmdir(path) == 0 && fchdir(fd) == 0) {
            raw("fchdir to deleted", 8192);
            struct stat st;
            fstat(fd, &st);
            printf("fchdir to deleted: nlink %ld\n", (long)st.st_nlink);
        }
        _exit(0);
    }
    waitpid(c, NULL, 0);

    // 消したディレクトリにいる子が、べつのところへ chdir すれば元どおり
    mkdir(path, 0755);
    c = fork();
    if (c == 0) {
        if (chdir(path) == 0 && rmdir(path) == 0 && chdir(base) == 0)
            raw("deleted, then chdir back", 8192);
        _exit(0);
    }
    waitpid(c, NULL, 0);

    // chroot の外
    snprintf(path, sizeof path, "%s/root", base);
    mkdir(path, 0755);
    snprintf(path, sizeof path, "%s/root/in", base);
    mkdir(path, 0755);
    snprintf(path, sizeof path, "%s/root", base);
    c = fork();
    if (c == 0) {
        if (chroot(path) < 0) {
            printf("outside: chroot -> %s\n", strerrorname_np(errno));
            _exit(0);
        }
        raw("outside", 8192);
        libc("outside");
        // 外のディレクトリの上へ (.. も外のまま): BASE の上のパス (DIR) が見えるか
        if (chdir("..") == 0) {
            char b[8192], want[8300];
            long r = syscall(SYS_getcwd, b, sizeof b);
            snprintf(want, sizeof want, "(unreachable)%.*s", (int)(strrchr(base, '/') - base), base);
            printf("outside ..: syscall -> %s\n", r < 0 ? strerrorname_np(errno) : !strcmp(b, want) ? "\"(unreachable)DIR\"" : b);
        }
        // 中へ入りなおす
        if (chdir("/in") == 0) {
            raw("inside", 8192);
            libc("inside");
        }
        if (chdir("/") == 0)
            raw("inside /", 8192);
        _exit(0);
    }
    waitpid(c, NULL, 0);

    // 片づけ
    snprintf(path, sizeof path, "%s/root/in", base);
    rmdir(path);
    snprintf(path, sizeof path, "%s/root", base);
    rmdir(path);
    if (chdir(dir) == 0)
        rmdir(base);
    return 0;
}
