// aios がえらんだちがい (doc/linux.md の表、test/sysdiff.c の chosen) を 1 つずつ確かめる (カーネル)。
// aios の中では、aios がえらんだとおりに動くか (vm-ctests.sh)。Linux では、Linux がまだちがうふるまいか
// (test/linux-vm.sh rootexec でいちばん新しい Linux の中で: Linux が aios と同じになったら SAME と出す。表を見なおすとき)。
// root でないと memcg-exact-charge は skip (cgroup2 をマウントする。aios の vm-ctests.sh も sudo で)。
//   cc -O2 -o chosen test/chosen.c (aios の中は zig cc -target aarch64-linux-musl -O2 -static)
//   ./chosen DIR...   DIR ごとに (ext4 のホームと tmpfs の /tmp)
// 1 行に ok NAME、SAME NAME (Linux だけ)、FAIL NAME。おしまいに chosen failed: N
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <linux/uhid.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <sys/epoll.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/select.h>
#include <sys/sendfile.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/timerfd.h>
#include <sys/utsname.h>
#include <sys/vfs.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef FALLOC_FL_KEEP_SIZE
#define FALLOC_FL_KEEP_SIZE 0x01
#endif
#ifndef FALLOC_FL_ZERO_RANGE
#define FALLOC_FL_ZERO_RANGE 0x10
#endif
#ifndef SEEK_DATA
#define SEEK_DATA 3
#endif
#define K_TMPFS_MAGIC 0x01021994

static int on_aios, fails, same;
static char dir[4096];

// aios なら aios のふるまいか、Linux なら Linux のふるまいか。どちらでもなければ FAIL。Linux が aios と同じなら SAME
static void check(const char *name, int is_aios, int is_linux, const char *got) {
    if (on_aios ? is_aios : is_linux)
        printf("ok %s (%s): %s\n", name, dir, got);
    else if (!on_aios && is_aios) {
        printf("SAME %s (%s): Linux now does what aios chose: %s\n", name, dir, got);
        same++;
    } else {
        printf("FAIL %s (%s): %s\n", name, dir, got);
        fails++;
    }
}

static int mkfile(const char *name, const char *data, int flags) {
    char p[4200];
    snprintf(p, sizeof p, "%s/%s", dir, name);
    unlink(p);
    int fd = open(p, O_RDWR | O_CREAT | O_TRUNC, 0600);
    if (fd < 0 || write(fd, data, strlen(data)) != (ssize_t)strlen(data)) {
        perror(p);
        exit(2);
    }
    if (flags) {
        close(fd);
        fd = open(p, flags);
    }
    return fd;
}

static void rm(const char *name) {
    char p[4200];
    snprintf(p, sizeof p, "%s/%s", dir, name);
    unlink(p);
}

// ファイルの中身 (0 は . に)
static const char *body(int fd, char *b, size_t n) {
    ssize_t r = pread(fd, b, n - 1, 0);
    if (r < 0)
        r = 0;
    b[r] = 0;
    for (ssize_t i = 0; i < r; i++)
        if (!b[i])
            b[i] = '.';
    return b;
}

static void pwrite_append(void) {
    int fd = mkfile(".ch-pa", "abcd", O_RDWR | O_APPEND);
    char b[64], got[160];
    long r = pwrite(fd, "X", 1, 1);
    snprintf(got, sizeof got, "pwrite = %ld, file %s", r, body(fd, b, sizeof b));
    check("pwrite-append", r == 1 && !strcmp(b, "aXcd"), r == 1 && !strcmp(b, "abcdX"), got);
    close(fd);
    rm(".ch-pa");
}

static void seek_unwritten(int tmpfs) {
    // tmpfs は Linux でもいつも穴なので、ext4 だけ
    if (tmpfs)
        return;
    int fd = mkfile(".ch-su", "", 0);
    char b[4096], got[160];
    if (fallocate(fd, 0, 0, 8192) < 0) {
        printf("FAIL seek-unwritten (%s): fallocate: %s\n", dir, strerror(errno));
        fails++;
        close(fd);
        return;
    }
    // 読むと、Linux の ext4 ではページキャッシュに入り、そこはデータになる
    long n = pread(fd, b, sizeof b, 0);
    long d = lseek(fd, 0, SEEK_DATA);
    int e = errno;
    snprintf(got, sizeof got, "read %ld, SEEK_DATA = %ld%s%s", n, d, d < 0 ? " " : "", d < 0 ? strerror(e) : "");
    check("seek-unwritten", d < 0 && e == ENXIO, d == 0, got);
    close(fd);
    rm(".ch-su");
}

static void utimensat_omit(void) {
    struct timespec omit[2] = {{0, UTIME_OMIT}, {0, UTIME_OMIT}};
    char p[4200], got[200];
    snprintf(p, sizeof p, "%s/.ch-no-such-file", dir);
    long r1 = syscall(SYS_utimensat, AT_FDCWD, p, omit, 0);
    int e1 = errno;
    long r2 = syscall(SYS_utimensat, 999, NULL, omit, 0);
    int e2 = errno;
    // あるファイルは、どちらでも 0 で、時刻は変わらない
    int fd = mkfile(".ch-uo", "x", 0);
    struct timespec t[2] = {{1000000000, 0}, {1000000000, 0}};
    futimens(fd, t);
    struct stat a, b;
    fstat(fd, &a);
    snprintf(p, sizeof p, "%s/.ch-uo", dir);
    long r3 = syscall(SYS_utimensat, AT_FDCWD, p, omit, 0);
    fstat(fd, &b);
    int kept = a.st_mtim.tv_sec == b.st_mtim.tv_sec && a.st_mtim.tv_nsec == b.st_mtim.tv_nsec && a.st_ctim.tv_sec == b.st_ctim.tv_sec &&
               a.st_ctim.tv_nsec == b.st_ctim.tv_nsec;
    snprintf(got, sizeof got, "no file = %ld%s%s, closed fd = %ld%s%s, file = %ld%s", r1, r1 < 0 ? " " : "", r1 < 0 ? strerror(e1) : "", r2,
             r2 < 0 ? " " : "", r2 < 0 ? strerror(e2) : "", r3, kept ? " (times kept)" : " (times changed)");
    check("utimensat-omit", r1 < 0 && e1 == ENOENT && r2 < 0 && e2 == EBADF && r3 == 0 && kept, r1 == 0 && r2 == 0 && r3 == 0 && kept, got);
    close(fd);
    rm(".ch-uo");
}

static void copy_append(void) {
    int in = mkfile(".ch-ca-in", "hello", 0);
    int out = mkfile(".ch-ca-out", "xy", O_WRONLY | O_APPEND);
    lseek(in, 0, SEEK_SET);
    char b[64], got[300];
    // 位置なし: 終わりに足して、書くほうの位置は終わり
    long r1 = syscall(SYS_copy_file_range, in, NULL, out, NULL, 5, 0);
    int e1 = errno;
    long at = lseek(out, 0, SEEK_CUR);
    // 位置あり: そこへ (pwrite-append と同じ)
    long long i0 = 0, o1 = 1;
    long r2 = syscall(SYS_copy_file_range, in, &i0, out, &o1, 2, 0);
    int e2 = errno;
    // sendfile: 終わりに足す
    lseek(in, 0, SEEK_SET);
    long r3 = sendfile(out, in, NULL, 5);
    int e3 = errno;
    char p[4200];
    snprintf(p, sizeof p, "%s/.ch-ca-out", dir);
    int rd = open(p, O_RDONLY);
    body(rd, b, sizeof b);
    close(rd);
    snprintf(got, sizeof got, "copy_file_range = %ld%s%s (pos %ld), at 1 = %ld%s%s, sendfile = %ld%s%s, file %s", r1, r1 < 0 ? " " : "",
             r1 < 0 ? strerror(e1) : "", at, r2, r2 < 0 ? " " : "", r2 < 0 ? strerror(e2) : "", r3, r3 < 0 ? " " : "", r3 < 0 ? strerror(e3) : "",
             b);
    check("copy-append", r1 == 5 && at == 7 && r2 == 2 && o1 == 3 && r3 == 5 && !strcmp(b, "xheellohello"),
          r1 < 0 && e1 == EBADF && r2 < 0 && e2 == EBADF && r3 < 0 && e3 == EINVAL && !strcmp(b, "xy"), got);
    close(in);
    close(out);
    rm(".ch-ca-in");
    rm(".ch-ca-out");
}

static void sendfile_self(void) {
    char got[200];
    // 重なる: 0 からの 8 バイトを 4 へ。aios は EINVAL (copy_file_range と同じ)、Linux は写す
    int fd = mkfile(".ch-ss", "abcdefgh", 0);
    lseek(fd, 4, SEEK_SET);
    off_t at = 0;
    long r1 = sendfile(fd, fd, &at, 8);
    int e1 = errno;
    close(fd);
    // 重ならない: 終わりの先 (1000) へ 20 バイトたのむと、aios は読みはじめたときの終わりまで (8 バイト)。Linux は
    // 書いてのびたところ (穴) も読む
    fd = mkfile(".ch-ss", "abcdefgh", 0);
    lseek(fd, 1000, SEEK_SET);
    at = 0;
    long r2 = sendfile(fd, fd, &at, 20);
    struct stat st;
    fstat(fd, &st);
    snprintf(got, sizeof got, "overlapping = %ld%s%s, past the end = %ld, size %lld", r1, r1 < 0 ? " " : "", r1 < 0 ? strerror(e1) : "", r2,
             (long long)st.st_size);
    check("sendfile-self", r1 < 0 && e1 == EINVAL && r2 == 8 && st.st_size == 1008, r1 == 8 && r2 == 20 && st.st_size == 1020, got);
    close(fd);
    rm(".ch-ss");
}

static void splice_snapshot(void) {
    // 5000 バイトの z をパイプへ splice してから、ファイルの頭を Y にし、5 バイトに切りつめる。パイプから読むと、
    // aios は入れたときのまま (z が 5000)。Linux はページそのものを入れているので、Y が見え、切りつめた端のページの
    // 残り (5 から 4096) は 0
    char data[5001], b[5001], got[200];
    memset(data, 'z', 5000);
    data[5000] = 0;
    int fd = mkfile(".ch-ss2", data, 0);
    int p[2];
    if (pipe2(p, O_NONBLOCK) != 0) {
        printf("FAIL splice-snapshot (%s): pipe2\n", dir);
        fails++;
        return;
    }
    long long at = 0;
    long r1 = syscall(SYS_splice, fd, &at, p[1], NULL, 5000, 0);
    int e1 = errno;
    pwrite(fd, "Y", 1, 0);
    ftruncate(fd, 5);
    long n = read(p[0], b, 5000);
    long zeros = 0;
    for (long i = 0; i < n; i++)
        zeros += b[i] == 0;
    snprintf(got, sizeof got, "splice = %ld%s%s, read %ld: first %c, %ld zero", r1, r1 < 0 ? " " : "", r1 < 0 ? strerror(e1) : "", n,
             n > 0 ? (b[0] ? b[0] : '0') : '-', zeros);
    check("splice-snapshot", r1 == 5000 && n == 5000 && b[0] == 'z' && zeros == 0, r1 == 5000 && n == 5000 && b[0] == 'Y' && zeros > 0, got);
    close(p[0]);
    close(p[1]);
    close(fd);
    rm(".ch-ss2");
}

static void vmsplice_snapshot(void) {
    // "abc" を vmsplice でパイプに入れてから、そのメモリを "XYZ" に書きかえる。パイプから読むと、aios は入れたときの
    // 写し (abc)。Linux はページそのものを入れているので、書きかえたもの (XYZ) が見える
    char got[200], b[8] = {0};
    char *m = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int p[2];
    if (m == MAP_FAILED || pipe(p) != 0) {
        printf("FAIL vmsplice-snapshot (%s): mmap or pipe\n", dir);
        fails++;
        return;
    }
    memcpy(m, "abc", 3);
    struct iovec v = {m, 3};
    long r = vmsplice(p[1], &v, 1, 0);
    int e = errno;
    memcpy(m, "XYZ", 3);
    long n = read(p[0], b, 3);
    snprintf(got, sizeof got, "vmsplice = %ld%s%s, read %ld: %.3s", r, r < 0 ? " " : "", r < 0 ? strerror(e) : "", n, b);
    check("vmsplice-snapshot", r == 3 && n == 3 && !memcmp(b, "abc", 3), r == 3 && n == 3 && !memcmp(b, "XYZ", 3), got);
    close(p[0]);
    close(p[1]);
    munmap(m, 4096);
}

#ifndef SYS_preadv2
#if defined(__x86_64__)
#define SYS_preadv2 327
#else
#define SYS_preadv2 286
#endif
#endif

static void pipe_fault(void) {
    // パイプへ writev [3 バイト][さわれない 4 バイト]: aios はさわれる 3 を書く。Linux はページごとに写して足りないページを
    // 捨てるので、なにも書けず EFAULT
    int p[2];
    void *bad = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (pipe2(p, O_NONBLOCK) != 0 || bad == MAP_FAILED) {
        printf("FAIL pipe-fault (%s): pipe2 / mmap\n", dir);
        fails++;
        return;
    }
    struct iovec iov[2] = {{"abc", 3}, {bad, 4}};
    long r = writev(p[1], iov, 2);
    int e = errno;
    char b[8], got[160];
    long n = read(p[0], b, sizeof b);
    snprintf(got, sizeof got, "writev = %ld%s%s, then read %ld", r, r < 0 ? " " : "", r < 0 ? strerror(e) : "", n);
    check("pipe-fault", r == 3 && n == 3, r < 0 && e == EFAULT && n < 0, got);
    close(p[0]);
    close(p[1]);
    munmap(bad, 4096);
}

static void pipe_nowait(void) {
    // パイプの両端で splice (EINVAL) をしたあとの preadv2 RWF_NOWAIT: aios は EAGAIN (空なので)。Linux は splice に使った
    // パイプの FMODE_NOWAIT を消すので EOPNOTSUPP
    int p[2];
    if (pipe2(p, O_NONBLOCK) != 0) {
        printf("FAIL pipe-nowait (%s): pipe2\n", dir);
        fails++;
        return;
    }
    long s = syscall(SYS_splice, p[0], NULL, p[1], NULL, 1, 0);
    int es = errno;
    char b[8], got[160];
    struct iovec iov = {b, sizeof b};
    long r = syscall(SYS_preadv2, p[0], &iov, 1, -1L, 0L, 8);
    int e = errno;
    snprintf(got, sizeof got, "splice = %ld%s%s, preadv2 NOWAIT = %ld%s%s", s, s < 0 ? " " : "", s < 0 ? strerror(es) : "", r, r < 0 ? " " : "",
             r < 0 ? strerror(e) : "");
    check("pipe-nowait", s < 0 && es == EINVAL && r < 0 && e == EAGAIN, s < 0 && es == EINVAL && r < 0 && e == EOPNOTSUPP, got);
    close(p[0]);
    close(p[1]);
}

static void unix_gc_now(void) {
    // socketpair の片方の fd を、もう片方からそれ自身の行列へ送って閉じる (メッセージの中にしかない輪)。aios は閉じた
    // ときに片づけるので、のこった口の read はすぐ 0 (EOF)。Linux はほかの AF_UNIX のソケットが閉じるまで片づけず、EAGAIN
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, sv) != 0) {
        printf("FAIL unix-gc-now (%s): socketpair\n", dir);
        fails++;
        return;
    }
    char c = 'x', cb[CMSG_SPACE(sizeof(int))];
    struct iovec iov = {&c, 1};
    struct msghdr m = {.msg_iov = &iov, .msg_iovlen = 1, .msg_control = cb, .msg_controllen = sizeof cb};
    struct cmsghdr *h = CMSG_FIRSTHDR(&m);
    h->cmsg_level = SOL_SOCKET;
    h->cmsg_type = SCM_RIGHTS;
    h->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(h), &sv[1], sizeof(int));
    long s = sendmsg(sv[0], &m, 0);
    close(sv[1]);
    usleep(20000);
    char b[8], got[120];
    long r = read(sv[0], b, sizeof b);
    int e = errno;
    snprintf(got, sizeof got, "sendmsg = %ld, read after close = %ld%s%s", s, r, r < 0 ? " " : "", r < 0 ? strerror(e) : "");
    check("unix-gc-now", s == 1 && r == 0, s == 1 && r < 0 && e == EAGAIN, got);
    close(sv[0]);
}

static void select_ebadf(void) {
    // 開いていない fd 1000 (fd の表の大きさ 64 より先) のビット: aios は EBADF (POSIX)、Linux は見ずに 0
    fd_set r;
    FD_ZERO(&r);
    FD_SET(1000, &r);
    struct timeval tv = {0, 0};
    int n = select(1001, &r, NULL, NULL, &tv);
    int e = errno;
    char got[80];
    snprintf(got, sizeof got, "select of an unopened fd 1000 = %d%s%s", n, n < 0 ? " " : "", n < 0 ? strerror(e) : "");
    check("select-ebadf", n < 0 && e == EBADF, n == 0, got);
}

static void on_alarm(int s) { (void)s; }

static void lock_deadlock(void) {
    // 13 のプロセスが 1 バイトずつロックを持ち、i は i+1 を待つ。最後のものが 0 を待って輪を閉じる。aios はそこで
    // EDEADLK、Linux は 11 たどるとやめるので見のがし、alarm の EINTR まで待つ
    enum { N = 13 };
    char p[4200];
    snprintf(p, sizeof p, "%s/.ch-lock", dir);
    unlink(p);
    int fd = open(p, O_RDWR | O_CREAT | O_TRUNC, 0600);
    if (fd < 0 || ftruncate(fd, N) != 0) {
        printf("FAIL lock-deadlock (%s): %s\n", dir, strerror(errno));
        fails++;
        return;
    }
    close(fd);
    int ready[2], go[2], res[2];
    if (pipe(ready) || pipe(go) || pipe(res)) {
        printf("FAIL lock-deadlock (%s): pipe\n", dir);
        fails++;
        return;
    }
    // SA_RESTART なしで (signal() は glibc ではやりなおすので、見のがした Linux ではいつまでも待つ)
    struct sigaction sa = {.sa_handler = on_alarm};
    sigaction(SIGALRM, &sa, NULL);
    pid_t kids[N];
    for (int i = 0; i < N; i++) {
        kids[i] = fork();
        if (kids[i] == 0) {
            int f = open(p, O_RDWR);
            struct flock fl = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = i, .l_len = 1};
            fcntl(f, F_SETLK, &fl);
            char x = 'r';
            if (write(ready[1], &x, 1) != 1 || read(go[0], &x, 1) != 1)
                _exit(2);
            if (i == N - 1)
                usleep(300000);
            fl.l_start = (i + 1) % N;
            // 輪を閉じるものの alarm が先に来るように (ほかがあきらめてロックを外すと、取れてしまう)
            alarm(i == N - 1 ? 2 : 4);
            int r = fcntl(f, F_SETLKW, &fl);
            int e = r < 0 ? errno : 0;
            if (i == N - 1 && write(res[1], &e, sizeof e) != sizeof e)
                _exit(2);
            _exit(0);
        }
    }
    close(res[1]);
    char x = 'g';
    for (int i = 0; i < N; i++)
        if (read(ready[0], &x, 1) != 1)
            break;
    for (int i = 0; i < N; i++)
        if (write(go[1], &x, 1) != 1)
            break;
    int e = -1;
    if (read(res[0], &e, sizeof e) != sizeof e)
        e = -1;
    for (int i = 0; i < N; i++)
        waitpid(kids[i], NULL, 0);
    close(ready[0]);
    close(ready[1]);
    close(go[0]);
    close(go[1]);
    close(res[0]);
    unlink(p);
    signal(SIGALRM, SIG_DFL);
    char got[80];
    snprintf(got, sizeof got, "F_SETLKW that closes a ring of %d = %s", N, e < 0 ? "?" : e ? strerror(e) : "0");
    check("lock-deadlock", e == EDEADLK, e == EINTR, got);
}

static void recvmmsg_timeout(void) {
    // 自分に 2 つ送って、3 つを timeout 0.2 秒で受ける (MSG_WAITFORONE なし)。aios は締め切りで 2 を返し、残りの時間
    // (0) を書きもどす。Linux は datagram のあとにしか見ないので、3 つ目を待ちつづける (alarm の 1 秒で 2 を返す)
    int u = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t al = sizeof a;
    if (u < 0 || bind(u, (struct sockaddr *)&a, sizeof a) != 0 || getsockname(u, (struct sockaddr *)&a, &al) != 0) {
        printf("FAIL recvmmsg-timeout (%s): socket %s\n", dir, strerror(errno));
        fails++;
        return;
    }
    sendto(u, "a", 1, 0, (struct sockaddr *)&a, sizeof a);
    sendto(u, "b", 1, 0, (struct sockaddr *)&a, sizeof a);
    char bufs[3][4];
    struct iovec iov[3];
    struct mmsghdr m[3];
    memset(m, 0, sizeof m);
    for (int i = 0; i < 3; i++) {
        iov[i].iov_base = bufs[i];
        iov[i].iov_len = sizeof bufs[i];
        m[i].msg_hdr.msg_iov = &iov[i];
        m[i].msg_hdr.msg_iovlen = 1;
    }
    struct sigaction sa = {.sa_handler = on_alarm};
    sigaction(SIGALRM, &sa, NULL);
    struct timespec to = {0, 200000000}, t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    alarm(1);
    int n = recvmmsg(u, m, 3, 0, &to);
    int e = errno;
    alarm(0);
    clock_gettime(CLOCK_MONOTONIC, &t1);
    signal(SIGALRM, SIG_DFL);
    close(u);
    long ms = (t1.tv_sec - t0.tv_sec) * 1000 + (t1.tv_nsec - t0.tv_nsec) / 1000000;
    char got[120];
    snprintf(got, sizeof got, "2 of 3 with timeout 0.2 s = %d%s%s after %ld ms, timeout left %ld.%09ld", n, n < 0 ? " " : "",
             n < 0 ? strerror(e) : "", ms, (long)to.tv_sec, to.tv_nsec);
    check("recvmmsg-timeout", n == 2 && ms >= 150 && ms < 800 && to.tv_sec == 0 && to.tv_nsec == 0, n == 2 && ms >= 800, got);
}

static void send_notconn(void) {
    // 一度もつないでいない TCP と、listen している TCP へ送る。aios は ENOTCONN (POSIX。AF_UNIX の stream は Linux
    // でも ENOTCONN)、Linux は EPIPE と SIGPIPE (MSG_NOSIGNAL なので SIGPIPE は来ない)
    int s = socket(AF_INET, SOCK_STREAM, 0);
    long r = send(s, "x", 1, MSG_NOSIGNAL);
    int e = errno;
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    long r2 = -1;
    int e2 = 0;
    if (bind(l, (struct sockaddr *)&a, sizeof a) == 0 && listen(l, 1) == 0) {
        r2 = send(l, "x", 1, MSG_NOSIGNAL);
        e2 = errno;
    }
    close(s);
    close(l);
    char got[120];
    snprintf(got, sizeof got, "never connected = %ld %s, listening = %ld %s", r, r < 0 ? strerror(e) : "", r2, r2 < 0 ? strerror(e2) : "");
    check("send-notconn", r < 0 && e == ENOTCONN && r2 < 0 && e2 == ENOTCONN, r < 0 && e == EPIPE && r2 < 0 && e2 == EPIPE, got);
}

static void zero_range(int tmpfs) {
    char data[8193], b[9100], got[200];
    for (int i = 0; i < 8192; i++)
        data[i] = 'a' + i % 26;
    data[8192] = 0;
    int fd = mkfile(".ch-zr", data, 0);
    // まん中を 0 に、終わりをこえて (大きくなる)、KEEP_SIZE で終わりの先 (大きさは変わらない)
    long r1 = fallocate(fd, FALLOC_FL_ZERO_RANGE, 100, 5000);
    int e1 = errno;
    long r2 = fallocate(fd, FALLOC_FL_ZERO_RANGE, 8000, 1000);
    long r3 = fallocate(fd, FALLOC_FL_ZERO_RANGE | FALLOC_FL_KEEP_SIZE, 8500, 4096);
    struct stat st;
    fstat(fd, &st);
    long n = pread(fd, b, sizeof b, 0);
    int ok = n == 9000;
    for (long i = 0; ok && i < n; i++)
        ok = b[i] == ((i >= 100 && i < 5100) || i >= 8000 ? 0 : data[i]);
    snprintf(got, sizeof got, "ZERO_RANGE = %ld%s%s, past the end = %ld, KEEP_SIZE = %ld, size %lld, %s", r1, r1 < 0 ? " " : "",
             r1 < 0 ? strerror(e1) : "", r2, r3, (long long)st.st_size, ok ? "zeros right" : "contents wrong");
    // ext4 はどちらでもできる。tmpfs は aios だけ
    int works = r1 == 0 && r2 == 0 && r3 == 0 && st.st_size == 9000 && ok;
    if (tmpfs)
        check("zero-range-tmpfs", works, r1 < 0 && e1 == EOPNOTSUPP && st.st_size == 8192, got);
    else if (works)
        printf("ok zero-range (ext4, the same on Linux) (%s): %s\n", dir, got);
    else {
        printf("FAIL zero-range (%s): %s\n", dir, got);
        fails++;
    }
    close(fd);
    rm(".ch-zr");
}

static void recvmmsg_error(void) {
    // UDP の loopback で 2 つ受けるつもりで、2 つめの入れ物を読めないところにした recvmmsg: 1 つ受けて 1 を返し、2 つめは
    // EFAULT。aios は recvmmsg のエラーをソケットのエラーとは別にとっておき、次の受けとりで返す: そのあいだの send は
    // ふつうに送れて、次の recv が EFAULT。Linux は EFAULT を sk_err に書くので、次の send が持っていき (送らずに EFAULT)、
    // 受けとる側には返らない (ICMP のエラーや SO_ERROR でも上書き・消える。recvmmsg(2) の BUGS)
    int s = socket(AF_INET, SOCK_DGRAM, 0), t = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)}, b = a;
    socklen_t al = sizeof a;
    bind(s, (struct sockaddr *)&a, sizeof a);
    getsockname(s, (struct sockaddr *)&a, &al);
    bind(t, (struct sockaddr *)&b, sizeof b);
    al = sizeof b;
    getsockname(t, (struct sockaddr *)&b, &al);
    sendto(t, "one", 3, 0, (struct sockaddr *)&a, sizeof a);
    sendto(t, "two", 3, 0, (struct sockaddr *)&a, sizeof a);
    struct timespec sl = {0, 50000000};
    nanosleep(&sl, NULL);
    char b0[16];
    struct iovec iv[2] = {{b0, sizeof b0}, {(void *)8, 16}};
    struct mmsghdr mv[2];
    memset(mv, 0, sizeof mv);
    mv[0].msg_hdr.msg_iov = &iv[0];
    mv[0].msg_hdr.msg_iovlen = 1;
    mv[1].msg_hdr.msg_iov = &iv[1];
    mv[1].msg_hdr.msg_iovlen = 1;
    int n = recvmmsg(s, mv, 2, MSG_DONTWAIT, NULL);
    long sr = sendto(s, "x", 1, 0, (struct sockaddr *)&b, sizeof b);
    int es = errno;
    char rb[16];
    long r[2];
    int e[2];
    for (int k = 0; k < 2; k++) {
        r[k] = recv(s, rb, sizeof rb, MSG_DONTWAIT);
        e[k] = errno;
    }
    close(s);
    close(t);
    char got[240];
    snprintf(got, sizeof got, "recvmmsg = %d, then send = %ld %s, recv = %ld %s, %ld %s", n, sr, sr < 0 ? strerror(es) : "", r[0],
             r[0] < 0 ? strerror(e[0]) : "", r[1], r[1] < 0 ? strerror(e[1]) : "");
    check("recvmmsg-error", n == 1 && sr == 1 && r[0] < 0 && e[0] == EFAULT && r[1] < 0 && e[1] == EAGAIN,
          n == 1 && sr < 0 && es == EFAULT && r[0] < 0 && e[0] == EAGAIN, got);
}

static long sysctl_num(const char *path) {
    char b[32] = "";
    int fd = open(path, O_RDONLY);
    long n = read(fd, b, sizeof b - 1);
    close(fd);
    return n > 0 ? atol(b) : -1000;
}

static void panic_reboot(void) {
    // 起動のとき何も言わなければ: aios は落ちたら 10 秒で起こしなおし、止まった CPU を見つけたら落ちたことにする。Linux は
    // 落ちたら止まったままで (0)、止まった CPU は知らせるだけ (0)。コマンドラインに書いてあれば、その値なので見ない
    char b[4096] = "", got[100];
    int fd = open("/proc/cmdline", O_RDONLY);
    read(fd, b, sizeof b - 1);
    close(fd);
    if (strstr(b, "panic=")) {
        printf("ok panic-reboot: the command line says it\n");
        return;
    }
    long p = sysctl_num("/proc/sys/kernel/panic"), l = sysctl_num("/proc/sys/kernel/softlockup_panic");
    snprintf(got, sizeof got, "kernel.panic = %ld, kernel.softlockup_panic = %ld", p, l);
    check("panic-reboot", p == 10 && l == 1, p == 0 && l <= 0, got);
}

static void sendmmsg_error(void) {
    // UDP の loopback へ 2 つ送るつもりで、2 つめの中身を読めないところにした sendmmsg: 1 つ送って 1 を返し、2 つめは
    // EFAULT。aios はそのエラーをとっておき、SO_ERROR か次の送り (send、sendto、sendmsg、sendmmsg、write) で返す
    // (それまで POLLERR)。Linux はなくす: 次の send はふつうに送れ、SO_ERROR も 0 (sendmmsg(2) の BUGS)
    int s = socket(AF_INET, SOCK_DGRAM, 0), t = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t al = sizeof a;
    bind(t, (struct sockaddr *)&a, sizeof a);
    getsockname(t, (struct sockaddr *)&a, &al);
    connect(s, (struct sockaddr *)&a, sizeof a);
    struct iovec iv[2] = {{"one", 3}, {(void *)8, 16}};
    struct mmsghdr mv[2];
    memset(mv, 0, sizeof mv);
    mv[0].msg_hdr.msg_iov = &iv[0];
    mv[0].msg_hdr.msg_iovlen = 1;
    mv[1].msg_hdr.msg_iov = &iv[1];
    mv[1].msg_hdr.msg_iovlen = 1;
    int n = sendmmsg(s, mv, 2, 0);
    struct pollfd pf = {s, POLLOUT, 0};
    poll(&pf, 1, 0);
    long sr[2];
    int es[2];
    for (int k = 0; k < 2; k++) {
        sr[k] = send(s, "x", 1, 0);
        es[k] = errno;
    }
    // もう一度しくじらせて、こんどは SO_ERROR で
    int n2 = sendmmsg(s, mv, 2, 0), so = -1;
    socklen_t sl = sizeof so;
    getsockopt(s, SOL_SOCKET, SO_ERROR, &so, &sl);
    long sr2 = send(s, "y", 1, 0);
    close(s);
    close(t);
    char got[260];
    snprintf(got, sizeof got, "sendmmsg = %d (POLLERR %d), then send = %ld %s, %ld %s; sendmmsg = %d, SO_ERROR %s, send = %ld", n,
             !!(pf.revents & POLLERR), sr[0], sr[0] < 0 ? strerror(es[0]) : "", sr[1], sr[1] < 0 ? strerror(es[1]) : "", n2,
             so ? strerror(so) : "0", sr2);
    check("sendmmsg-error",
          n == 1 && (pf.revents & POLLERR) && sr[0] < 0 && es[0] == EFAULT && sr[1] == 1 && n2 == 1 && so == EFAULT && sr2 == 1,
          n == 1 && !(pf.revents & POLLERR) && sr[0] == 1 && sr[1] == 1 && n2 == 1 && so == 0 && sr2 == 1, got);
}

static void lcf_alarm(int s) {
    (void)s;
}

static int lcf_lock(int fd, int cmd, short type, off_t start) {
    struct flock l = {.l_type = type, .l_whence = SEEK_SET, .l_start = start, .l_len = 1};
    return fcntl(fd, cmd, &l);
}

static void lock_clone_files(void) {
    // ファイルの表を分けあう (CLONE_FILES) 2 つのプロセス M と A は、POSIX のロックの持ち主が同じ。M が 0 を持ち、別の
    // プロセス B が 1 を持って 0 を待つ。そこで A が 1 を待つ: M は待っていない (0 を外せる) ので行きどまりではない。
    // aios は待つ (ここでは alarm の EINTR まで)。Linux は持ち主だけ見るので、A が B を、B が M と A の持ち主を待つ輪と
    // 見て EDEADLK (fcntl(2) の BUGS)
    char p[4200], got[200];
    snprintf(p, sizeof p, "%s/.ch-lcf", dir);
    unlink(p);
    int fd = open(p, O_RDWR | O_CREAT | O_TRUNC, 0600), ready[2];
    if (fd < 0 || ftruncate(fd, 2) != 0 || pipe(ready) != 0 || lcf_lock(fd, F_SETLK, F_WRLCK, 0) != 0) {
        printf("FAIL lock-clone-files (%s): %s\n", dir, strerror(errno));
        fails++;
        return;
    }
    pid_t b = fork();
    if (b == 0) {
        int r = lcf_lock(fd, F_SETLK, F_WRLCK, 1);
        if (write(ready[1], "r", 1) != 1 || r != 0)
            _exit(1);
        lcf_lock(fd, F_SETLKW, F_WRLCK, 0);
        _exit(0);
    }
    char c;
    if (b < 0 || read(ready[0], &c, 1) != 1) {
        printf("FAIL lock-clone-files (%s): fork\n", dir);
        fails++;
        return;
    }
    // B が 0 を待つまで
    usleep(200000);
    // A: M とファイルの表を分けあう子
    long a = syscall(SYS_clone, CLONE_FILES | SIGCHLD, 0, 0, 0, 0);
    if (a == 0) {
        struct sigaction sa;
        memset(&sa, 0, sizeof sa);
        sa.sa_handler = lcf_alarm;
        sigaction(SIGALRM, &sa, NULL);
        // くり返し鳴らす: 混んでいて、待つ前に鳴ってしまうと、1 度きりではいつまでも待つ
        struct itimerval it = {{0, 100000}, {0, 300000}};
        setitimer(ITIMER_REAL, &it, NULL);
        int r = lcf_lock(fd, F_SETLKW, F_WRLCK, 1);
        _exit(r == 0 ? 0 : errno == EDEADLK ? 2 : errno == EINTR ? 3 : 4);
    }
    int st = 0;
    if (a > 0)
        waitpid((pid_t)a, &st, 0);
    int code = a > 0 && WIFEXITED(st) ? WEXITSTATUS(st) : -1;
    // M が 0 を外すと B が取れて終わる
    lcf_lock(fd, F_SETLK, F_UNLCK, 0);
    waitpid(b, NULL, 0);
    close(fd);
    close(ready[0]);
    close(ready[1]);
    unlink(p);
    snprintf(got, sizeof got, "A (sharing the file table with M, which holds byte 0) waits for byte 1 held by B, which waits for byte 0: %s",
             code == 0 ? "got it" : code == 2 ? "EDEADLK" : code == 3 ? "waited (EINTR by alarm)" : code == 4 ? "other error" : "?");
    check("lock-clone-files", code == 3, code == 2, got);
}

// fanotify (ヘッダは使わない: musl にはない)
#define CH_FAN_CLASS_NOTIF 0
#define CH_FAN_NONBLOCK 0x2
#define CH_FAN_MARK_ADD 0x1
#define CH_FAN_CLOSE_NOWRITE 0x10
#define CH_FAN_CLASS_CONTENT 0x4
#define CH_FAN_OPEN_PERM 0x10000
#define CH_FAN_ALLOW 0x1

static void fanotify_read_error(void) {
    // 2 つのファイルを開いて閉じる (別のできごと)。空いた fd を 1 つにして read すると、1 つめの fd はとれ、2 つめは
    // EMFILE。aios は写せた分 (1 つ) を返し、2 つめのできごとはためたまま: 1 つめの fd を閉じて読みなおすと届く。Linux は
    // 2 つめのできごとをなくす (エラーも分からない: fanotify(7) の BUGS)
    char a[300], b[300], got[200];
    snprintf(a, sizeof a, "%s/.ch-fre-a", dir);
    snprintf(b, sizeof b, "%s/.ch-fre-b", dir);
    int fa = open(a, O_WRONLY | O_CREAT | O_TRUNC, 0600), fb = open(b, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    close(fa);
    close(fb);
    int fan = (int)syscall(SYS_fanotify_init, CH_FAN_CLASS_NOTIF | CH_FAN_NONBLOCK, O_RDONLY);
    if (fan < 0 || syscall(SYS_fanotify_mark, fan, CH_FAN_MARK_ADD, (uint64_t)CH_FAN_CLOSE_NOWRITE, AT_FDCWD, a) != 0 ||
        syscall(SYS_fanotify_mark, fan, CH_FAN_MARK_ADD, (uint64_t)CH_FAN_CLOSE_NOWRITE, AT_FDCWD, b) != 0) {
        printf("FAIL fanotify-read-error (%s): %s\n", dir, strerror(errno));
        fails++;
        return;
    }
    close(open(a, O_RDONLY));
    close(open(b, O_RDONLY));
    // いちばん小さい空いた fd だけが使えるように
    int n = dup(0);
    close(n);
    struct rlimit old, lim;
    getrlimit(RLIMIT_NOFILE, &old);
    lim = old;
    lim.rlim_cur = n + 1;
    setrlimit(RLIMIT_NOFILE, &lim);
    char buf[256];
    ssize_t r1 = read(fan, buf, sizeof buf);
    if (r1 >= 24)
        close(*(int *)(buf + 16));
    ssize_t r2 = read(fan, buf, sizeof buf);
    int e2 = errno;
    if (r2 >= 24 && *(int *)(buf + 16) >= 0)
        close(*(int *)(buf + 16));
    setrlimit(RLIMIT_NOFILE, &old);
    close(fan);
    unlink(a);
    unlink(b);
    snprintf(got, sizeof got, "with one free fd, reading two events returned %zd bytes; after closing that fd, the next read returned %s", r1,
             r2 >= 0 ? (r2 == 24 ? "the second event" : "?") : e2 == EAGAIN ? "EAGAIN (the second event is lost)" : strerror(e2));
    check("fanotify-read-error", r1 == 24 && r2 == 24, r1 == 24 && r2 < 0 && e2 == EAGAIN, got);
}

static void fanotify_fd_perm(void) {
    // root が自分だけ読めるファイル (0600) を開いて閉じる。fanotify の fd を持ったまま euid を nobody にした子が読む。aios は
    // 読む人が開けないファイルの fd を渡さない (FAN_NOFD)。Linux は読む人の許可を見ずに開いた fd を渡す (中身も読める:
    // fanotify(7) の BUGS)
    char p[300], got[200];
    snprintf(p, sizeof p, "%s/.ch-ffp", dir);
    int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (fd < 0 || write(fd, "secret", 6) != 6 || fchmod(fd, 0600) != 0) {
        printf("FAIL fanotify-fd-perm (%s): %s\n", dir, strerror(errno));
        fails++;
        return;
    }
    close(fd);
    int fan = (int)syscall(SYS_fanotify_init, CH_FAN_CLASS_NOTIF | CH_FAN_NONBLOCK, O_RDONLY);
    if (fan < 0 || syscall(SYS_fanotify_mark, fan, CH_FAN_MARK_ADD, (uint64_t)CH_FAN_CLOSE_NOWRITE, AT_FDCWD, p) != 0) {
        printf("FAIL fanotify-fd-perm (%s): %s (root?)\n", dir, strerror(errno));
        fails++;
        unlink(p);
        return;
    }
    close(open(p, O_RDONLY));
    int pp[2];
    pipe(pp);
    pid_t c = fork();
    if (c == 0) {
        char r = '?';
        if (seteuid(65534) == 0) {
            char buf[256], data[8] = "";
            ssize_t n = read(fan, buf, sizeof buf);
            int efd = n >= 24 ? *(int *)(buf + 16) : -9;
            r = efd >= 0 ? (pread(efd, data, 6, 0) == 6 && !memcmp(data, "secret", 6) ? 'R' : 'F') : efd == -1 ? 'N' : 'E';
        }
        write(pp[1], &r, 1);
        _exit(0);
    }
    char r = '?';
    read(pp[0], &r, 1);
    waitpid(c, NULL, 0);
    close(pp[0]);
    close(pp[1]);
    close(fan);
    unlink(p);
    snprintf(got, sizeof got, "a reader with euid nobody got %s for root's 0600 file",
             r == 'R' ? "an fd it could read the file through" : r == 'F' ? "an fd (reading failed)" : r == 'N' ? "no fd (FAN_NOFD)" : r == 'E' ? "no event" : "?");
    check("fanotify-fd-perm", r == 'N', r == 'R', got);
}

static void fanotify_fd_perm_wait(void) {
    // 許しを待つできごと (FAN_OPEN_PERM) で、読む人 (euid nobody) が開けないファイル (root の 0600)。aios は答える fd を
    // 渡せないので、そのできごとを許さない (read は EACCES、開こうとした子は EPERM)。Linux は fd を渡し、読む人が答える
    char p[300], got[300];
    snprintf(p, sizeof p, "%s/.ch-ffpw", dir);
    int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (fd < 0 || fchmod(fd, 0600) != 0) {
        printf("FAIL fanotify-fd-perm (%s): %s\n", dir, strerror(errno));
        fails++;
        return;
    }
    close(fd);
    int fan = (int)syscall(SYS_fanotify_init, CH_FAN_CLASS_CONTENT | CH_FAN_NONBLOCK, O_RDONLY);
    if (fan < 0 || syscall(SYS_fanotify_mark, fan, CH_FAN_MARK_ADD, (uint64_t)CH_FAN_OPEN_PERM, AT_FDCWD, p) != 0) {
        printf("FAIL fanotify-fd-perm (%s): %s (root?)\n", dir, strerror(errno));
        fails++;
        unlink(p);
        return;
    }
    pid_t o = fork();
    if (o == 0) {
        close(fan);
        int f = open(p, O_RDONLY);
        _exit(f >= 0 ? 0 : errno);
    }
    struct pollfd pf = {fan, POLLIN, 0};
    poll(&pf, 1, 3000);
    int pp[2];
    pipe(pp);
    pid_t c = fork();
    if (c == 0) {
        char r = '?';
        if (seteuid(65534) == 0) {
            char buf[256];
            ssize_t n = read(fan, buf, sizeof buf);
            int efd = n >= 24 ? *(int *)(buf + 16) : -9;
            if (efd >= 0) {
                int resp[2] = {efd, CH_FAN_ALLOW};
                r = write(fan, resp, sizeof resp) == sizeof resp ? 'F' : 'W';
            } else
                r = n < 0 ? (errno == EACCES ? 'A' : 'E') : 'N';
        }
        write(pp[1], &r, 1);
        _exit(0);
    }
    char r = '?';
    read(pp[0], &r, 1);
    waitpid(c, NULL, 0);
    close(pp[0]);
    close(pp[1]);
    // 答えられなかったものは、グループを閉じれば許される
    close(fan);
    int st = 0;
    waitpid(o, &st, 0);
    int oe = WIFEXITED(st) ? WEXITSTATUS(st) : -1;
    unlink(p);
    snprintf(got, sizeof got, "for OPEN_PERM on root's 0600 file, a reader with euid nobody %s; the open %s",
             r == 'F' ? "got an fd and allowed it" : r == 'A' ? "got EACCES from read" : r == 'N' ? "got no fd" : r == 'E' ? "got an error" : "?",
             oe == 0 ? "succeeded" : oe == EPERM ? "failed with EPERM" : "?");
    check("fanotify-fd-perm", r == 'A' && oe == EPERM, r == 'F' && oe == 0, got);
}

static void mmap_eof_zero(void) {
    // 100 バイトのファイルを MAP_SHARED で写し、終わりの先 (同じページの 200) に書く。写したまま別のプロセスが写すと、
    // aios は終わりの先を 0 にしてから写す (書いたほうの写しにも映る)。munmap して閉じて写しなおしても 0。Linux は
    // 書いたものがページキャッシュに残るので、どれにも見える (mmap(2) の BUGS)。ファイルの大きさは変わらない
    char p[4200], got[260];
    snprintf(p, sizeof p, "%s/.ch-eof", dir);
    unlink(p);
    int fd = open(p, O_RDWR | O_CREAT | O_TRUNC, 0600), pp[2];
    char data[100];
    memset(data, 'a', sizeof data);
    if (fd < 0 || write(fd, data, sizeof data) != sizeof data || pipe(pp) != 0) {
        printf("FAIL mmap-eof-zero (%s): %s\n", dir, strerror(errno));
        fails++;
        return;
    }
    char *m1 = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (m1 == MAP_FAILED) {
        printf("FAIL mmap-eof-zero (%s): mmap %s\n", dir, strerror(errno));
        fails++;
        return;
    }
    m1[200] = 'X';
    // 別のプロセスが写す (書いたほうが写しているあいだ)
    pid_t pid = fork();
    if (pid == 0) {
        char *m = mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 0);
        char c = m == MAP_FAILED ? '?' : m[200];
        _exit(write(pp[1], &c, 1) == 1 ? 0 : 1);
    }
    char c2 = '?';
    if (pid < 0 || read(pp[0], &c2, 1) != 1)
        c2 = '?';
    if (pid > 0)
        waitpid(pid, NULL, 0);
    char c1 = m1[200];
    munmap(m1, 4096);
    close(fd);
    fd = open(p, O_RDONLY);
    char *m3 = mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 0);
    char c3 = m3 == MAP_FAILED ? '?' : m3[200];
    struct stat st;
    fstat(fd, &st);
    if (m3 != MAP_FAILED)
        munmap(m3, 4096);
    close(fd);
    close(pp[0]);
    close(pp[1]);
    unlink(p);
#define EOFC(c) ((c) == 'X' ? "X" : (c) == 0 ? "0" : "?")
    snprintf(got, sizeof got,
             "wrote X past the end (200 of 100): another process's new mapping sees %s (the writer then %s), a mapping after munmap %s, size %lld",
             EOFC(c2), EOFC(c1), EOFC(c3), (long long)st.st_size);
#undef EOFC
    check("mmap-eof-zero", c2 == 0 && c1 == 0 && c3 == 0 && st.st_size == 100,
          c2 == 'X' && c1 == 'X' && c3 == 'X' && st.st_size == 100, got);
}

static int pds_pipe[2], pds_ready[2];
static volatile sig_atomic_t pds_got;
static void pds_hand(int s) {
    (void)s;
    pds_got = 1;
}

static void *pds_thread(void *a) {
    pid_t *pid = a;
    *pid = fork();
    if (*pid == 0) {
        signal(SIGUSR1, pds_hand);
        prctl(PR_SET_PDEATHSIG, SIGUSR1);
        pid_t pp = getppid();
        if (write(pds_ready[1], "r", 1) != 1)
            _exit(1);
        // 親のスレッドが終わってから 300 ms 待つ
        for (int k = 0; k < 60 && !pds_got; k++)
            usleep(5000);
        char out[2] = {pds_got ? 'S' : 'N', getppid() == pp ? '=' : '!'};
        if (write(pds_pipe[1], out, 2) != 2)
            _exit(1);
        _exit(0);
    }
    char c;
    if (*pid > 0 && read(pds_ready[0], &c, 1) != 1)
        *pid = -1;
    return NULL;
}

static void pdeathsig_thread(void) {
    // スレッドが fork した子が PR_SET_PDEATHSIG をつけ、そのスレッドが終わる (プロセスはつづく)。aios は親のプロセスが
    // 終わったときだけ送るので、子にシグナルは来ない。Linux は子を作ったスレッドが終わると送る (ppid は変わらないのに:
    // PR_SET_PDEATHSIG(2const))
    char got[200];
    if (pipe(pds_pipe) != 0 || pipe(pds_ready) != 0) {
        printf("FAIL pdeathsig-thread (%s): pipe\n", dir);
        fails++;
        return;
    }
    pds_got = 0;
    pthread_t t;
    pid_t pid = -1;
    pthread_create(&t, NULL, pds_thread, &pid);
    pthread_join(t, NULL);
    char r[2] = {'?', '?'};
    struct pollfd p = {pds_pipe[0], POLLIN, 0};
    if (pid > 0 && poll(&p, 1, 3000) == 1 && read(pds_pipe[0], r, 2) != 2)
        r[1] = '?';
    if (pid > 0)
        waitpid(pid, NULL, 0);
    close(pds_pipe[0]);
    close(pds_pipe[1]);
    close(pds_ready[0]);
    close(pds_ready[1]);
    snprintf(got, sizeof got, "after the forking thread exited, the child %s SIGUSR1 (PDEATHSIG), ppid %s",
             r[0] == 'S' ? "got" : r[0] == 'N' ? "did not get" : "did not answer",
             r[1] == '=' ? "unchanged" : r[1] == '!' ? "changed" : "?");
    check("pdeathsig-thread", r[0] == 'N' && r[1] == '=', r[0] == 'S' && r[1] == '=', got);
}

static long long mono_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000000LL + t.tv_nsec;
}

static volatile unsigned long spin_sink;

static void timerfd_cputime(void) {
    // CPU の時計の timerfd: aios は作れて、眠っているあいだは来ず、CPU を 30 ms 使ったら読める。Linux は EINVAL
    // (timerfd_create(2) の BUGS: timer_create はできる)
    int fd = timerfd_create(CLOCK_PROCESS_CPUTIME_ID, TFD_NONBLOCK);
    int e = errno;
    char got[160];
    if (fd < 0) {
        snprintf(got, sizeof got, "timerfd_create(CLOCK_PROCESS_CPUTIME_ID) = -1 %s", strerror(e));
        check("timerfd-cputime", 0, e == EINVAL, got);
        return;
    }
    struct itimerspec its = {{0, 0}, {0, 30000000}};
    timerfd_settime(fd, 0, &its, NULL);
    struct timespec sl = {0, 100000000};
    nanosleep(&sl, NULL);
    uint64_t n = 0;
    long r1 = read(fd, &n, 8);
    int e1 = errno;
    struct pollfd p = {fd, POLLIN, 0};
    long long start = mono_ns();
    int ready = 0;
    while (mono_ns() - start < 2000000000LL) {
        if (poll(&p, 1, 0) == 1) {
            ready = 1;
            break;
        }
        for (int i = 0; i < 10000; i++)
            spin_sink += i;
    }
    long r2 = read(fd, &n, 8);
    snprintf(got, sizeof got, "after 100 ms asleep: %s, after spinning: %s, read %ld ticks %llu", r1 < 0 ? strerror(e1) : "readable",
             ready ? "readable" : "not readable", r2, (unsigned long long)n);
    check("timerfd-cputime", r1 < 0 && e1 == EAGAIN && ready && r2 == 8 && n == 1, 0, got);
    close(fd);
}

// 子が待つあいだに SIGSTOP で止めて (400 ms)、SIGCONT でつづける。ハンドラはない。子の答え (戻り値、errno、ms)
static void stopped_wait(int which, long out[3]) {
    int pfd[2];
    out[0] = -2, out[1] = 0, out[2] = 0;
    if (pipe(pfd) < 0)
        return;
    pid_t c = fork();
    if (c == 0) {
        close(pfd[0]);
        long r, res[3];
        long long t0 = mono_ns();
        if (which == 0) {
            int ep = epoll_create1(0);
            struct epoll_event ev;
            r = epoll_wait(ep, &ev, 1, 1000);
        } else {
            struct timeval tv = {1, 0};
            r = select(0, NULL, NULL, NULL, &tv);
        }
        res[0] = r, res[1] = errno, res[2] = (mono_ns() - t0) / 1000000;
        (void)!write(pfd[1], res, sizeof res);
        _exit(0);
    }
    close(pfd[1]);
    struct timespec a = {0, 100000000}, b = {0, 400000000};
    nanosleep(&a, NULL);
    kill(c, SIGSTOP);
    nanosleep(&b, NULL);
    kill(c, SIGCONT);
    if (read(pfd[0], out, 3 * sizeof(long)) != 3 * sizeof(long))
        out[0] = -2;
    close(pfd[0]);
    waitpid(c, NULL, 0);
}

static void stop_eintr(void) {
    // 待つあいだに止めて (ハンドラなし) つづけたら: aios は、はじめの期限 (1000 ms) で 0。Linux は epoll_wait が EINTR、
    // select は止まっていたぶん (400 ms) おそい (signal(7) の「Interruption of system calls ... by stop signals」)
    long e[3], s[3];
    stopped_wait(0, e);
    stopped_wait(1, s);
    char got[200];
    snprintf(got, sizeof got, "epoll_wait %ld (%s) after %ld ms, select %ld after %ld ms", e[0], e[0] < 0 ? strerror(e[1]) : "-", e[2],
             s[0], s[2]);
    int ontime = e[0] == 0 && e[2] >= 950 && e[2] < 1250 && s[0] == 0 && s[2] >= 950 && s[2] < 1250;
    check("stop-eintr", ontime, e[0] == -1 && e[1] == EINTR && s[0] == 0 && s[2] >= 1300, got);
}

static int xcpu_pipe[2];
static void on_xcpu(int s) {
    (void)s;
    struct rlimit r;
    getrlimit(RLIMIT_CPU, &r);
    long v = (long)r.rlim_cur;
    (void)!write(xcpu_pipe[1], &v, sizeof v);
}

static void rlimit_cpu_raise(void) {
    // RLIMIT_CPU のソフト 1 秒・ハード 10 秒で回り、SIGXCPU のハンドラで getrlimit のソフトを見る (2 回)。aios は 1 のまま。
    // Linux は送るたびに 1 秒上げる (2、3: getrlimit(2) の BUGS)
    if (pipe(xcpu_pipe) < 0)
        return;
    pid_t c = fork();
    if (c == 0) {
        close(xcpu_pipe[0]);
        signal(SIGXCPU, on_xcpu);
        struct rlimit r = {1, 10};
        setrlimit(RLIMIT_CPU, &r);
        alarm(8);
        for (;;)
            for (int i = 0; i < 100000; i++)
                spin_sink += i;
    }
    close(xcpu_pipe[1]);
    long v[2] = {-1, -1};
    int n = 0;
    while (n < 2 && read(xcpu_pipe[0], &v[n], sizeof(long)) == sizeof(long))
        n++;
    kill(c, SIGKILL);
    waitpid(c, NULL, 0);
    close(xcpu_pipe[0]);
    char got[120];
    snprintf(got, sizeof got, "SIGXCPU %d times, soft then %ld %ld", n, v[0], v[1]);
    check("rlimit-cpu-raise", n == 2 && v[0] == 1 && v[1] == 1, n == 2 && v[0] == 2 && v[1] == 3, got);
}

static void getcwd_unreachable(void) {
    // chroot の外にいる (chdir せずに chroot: ユーザーの namespace の中で) ときのシステムコールの getcwd。aios は ENOENT、
    // Linux は "(unreachable)" ではじまるパス (/ ではじまらない: CVE-2018-1000001)
    char base[4200], root[4300];
    snprintf(base, sizeof base, "%s/.chosen-cwd", dir);
    snprintf(root, sizeof root, "%s/root", base);
    mkdir(base, 0755);
    mkdir(root, 0755);
    int p[2];
    if (pipe(p) < 0)
        return;
    pid_t c = fork();
    if (c == 0) {
        close(p[0]);
        char b[4200] = "";
        long r = -1;
        int e = 0;
        if (chdir(base) < 0 || unshare(CLONE_NEWUSER) < 0 || chroot("root") < 0)
            e = -errno;
        else {
            r = syscall(SYS_getcwd, b, sizeof b);
            e = r < 0 ? errno : 0;
        }
        dprintf(p[1], "%ld %d %.40s", r, e, r > 0 ? b : "-");
        _exit(0);
    }
    close(p[1]);
    char got[200] = "";
    long n = read(p[0], got, sizeof got - 1);
    got[n > 0 ? n : 0] = 0;
    close(p[0]);
    waitpid(c, NULL, 0);
    rmdir(root);
    rmdir(base);
    long r = 0;
    int e = 0;
    char path[64] = "";
    sscanf(got, "%ld %d %63s", &r, &e, path);
    char out[300];
    snprintf(out, sizeof out, "getcwd -> %s", r < 0 ? (e < 0 ? "setup failed" : strerrorname_np(e)) : path);
    check("getcwd-unreachable", r < 0 && e == ENOENT, r > 0 && !strncmp(path, "(unreachable)/", 14), out);
}

static long long ts_ns(struct timespec t) { return t.tv_sec * 1000000000LL + t.tv_nsec; }

static void nanosleep_remain(void) {
    // SIGALRM を 20 us ごとに (ハンドラあり) 受けながら、nanosleep(rem) をくりかえす。aios の rem は、はじめに決めた
    // 締め切りまでの差なので、渡した長さをこえない。Linux は締め切りに timer slack (50 us) を足したところまでの差を返す
    // ので、早く起こされると渡したより長くなる (nanosleep(2) の BUGS)。400 回か 1 秒まで。1 度も起こされなければ
    // (CI で 1 度あった)、はじめの nanosleep の答えと眠った長さを出して 3 回までやりなおす
    struct sigaction sa = {.sa_handler = on_alarm};
    int tries = 0, grew = 0;
    char miss[200] = "";
    for (int round = 0; round < 3 && tries == 0; round++) {
        sigaction(SIGALRM, &sa, NULL);
        struct itimerval it = {{0, 20}, {0, 20}}, off = {{0, 0}, {0, 0}}, left;
        struct timespec req = {0, 10000000}, rem;
        int first = 1, rc0 = 0, e0 = 0;
        long long t0 = mono_ns(), slept0 = 0;
        setitimer(ITIMER_REAL, &it, NULL);
        while (tries < 400 && mono_ns() - t0 < 1000000000LL) {
            long long a = mono_ns();
            int rc = nanosleep(&req, &rem);
            if (first) {
                first = 0;
                rc0 = rc;
                e0 = rc ? errno : 0;
                slept0 = mono_ns() - a;
            }
            if (rc == 0 || errno != EINTR)
                break;
            tries++;
            if (ts_ns(rem) > ts_ns(req))
                grew++;
            req = rem;
        }
        getitimer(ITIMER_REAL, &left);
        setitimer(ITIMER_REAL, &off, NULL);
        signal(SIGALRM, SIG_DFL);
        if (tries == 0) {
            snprintf(miss, sizeof miss, "; round %d never interrupted: first nanosleep %d (%s) after %lld us, itimer left %ld us", round + 1,
                     rc0, e0 ? strerror(e0) : "-", slept0 / 1000, (long)left.it_value.tv_usec);
            printf("note nanosleep-remain (%s)%s\n", dir, miss);
        }
    }
    char out[300];
    snprintf(out, sizeof out, "rem above the req given: %d of %d%s", grew, tries, miss);
    check("nanosleep-remain", tries > 0 && grew == 0, grew > 0, out);
}

static void flock_convert(void) {
    // 同じファイルを 3 つ開き (開いたものが別)、1 つめと 2 つめで LOCK_SH。1 つめを LOCK_EX|LOCK_NB に上げようとすると
    // EWOULDBLOCK。2 つめを外してから 3 つめで LOCK_EX|LOCK_NB: aios は 1 つめが共有のロックを持ったままなので取れない。
    // Linux は切りかえで 1 つめのロックを外してしまっていて取れる
    int a = mkfile("flock", "x", 0);
    char p[4200];
    snprintf(p, sizeof p, "%s/flock", dir);
    int b = open(p, O_RDWR), c = open(p, O_RDWR);
    int sh = flock(a, LOCK_SH | LOCK_NB) == 0 && flock(b, LOCK_SH | LOCK_NB) == 0;
    errno = 0;
    int up = flock(a, LOCK_EX | LOCK_NB), upe = errno;
    flock(b, LOCK_UN);
    int third = flock(c, LOCK_EX | LOCK_NB), thirde = errno;
    close(a);
    close(b);
    close(c);
    rm("flock");
    char out[200];
    snprintf(out, sizeof out, "upgrade -> %s, then another LOCK_EX|LOCK_NB -> %s", up < 0 ? strerrorname_np(upe) : "0", third < 0 ? strerrorname_np(thirde) : "0 (the old lock was gone)");
    int failed = sh && up < 0 && upe == EWOULDBLOCK;
    check("flock-convert", failed && third < 0 && thirde == EWOULDBLOCK, failed && third == 0, out);
}

static volatile sig_atomic_t sigios;
static void on_sigio(int s) {
    (void)s;
    sigios++;
}

static void open_async(void) {
    // FIFO を O_ASYNC つきで開き (O_RDWR | O_NONBLOCK)、F_SETOWN で自分に。書くと aios は SIGIO が来る (F_SETFL で立てたの
    // と同じ)。Linux は open の O_ASYNC を効かせない (F_GETFL には見えるが、来ない: open(2) の BUGS)
    char p[4200], out[200];
    snprintf(p, sizeof p, "%s/.chosen-fifo", dir);
    unlink(p);
    if (mkfifo(p, 0600) < 0) {
        snprintf(out, sizeof out, "mkfifo -> %s", strerrorname_np(errno));
        check("open-async", 0, 0, out);
        return;
    }
    signal(SIGIO, on_sigio);
    sigios = 0;
    int fd = open(p, O_RDWR | O_NONBLOCK | O_ASYNC);
    int fl = fcntl(fd, F_GETFL);
    fcntl(fd, F_SETOWN, getpid());
    ssize_t w = write(fd, "x", 1);
    int got = sigios;
    close(fd);
    unlink(p);
    signal(SIGIO, SIG_DFL);
    snprintf(out, sizeof out, "F_GETFL has O_ASYNC %d, write %zd, SIGIO %d", fd >= 0 && fl >= 0 && (fl & O_ASYNC) != 0, w, got);
    check("open-async", w == 1 && got > 0, w == 1 && got == 0, out);
}

static void setfl_sync(void) {
    // ふつうに開いたファイルに F_SETFL で O_DSYNC と O_SYNC を立てる: aios は F_GETFL に出て効く (write がディスクまで
    // 書く: test/osync.c)。Linux は黙って無視する (F_GETFL に出ない)
    int fd = mkfile("setfl", "x", 0);
    int r1 = fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_DSYNC);
    int d = (fcntl(fd, F_GETFL) & O_DSYNC) == O_DSYNC;
    int r2 = fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_SYNC);
    int sy = (fcntl(fd, F_GETFL) & O_SYNC) == O_SYNC;
    int r3 = fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) & ~O_SYNC);
    int off = (fcntl(fd, F_GETFL) & O_DSYNC) == 0;
    close(fd);
    rm("setfl");
    char out[200];
    snprintf(out, sizeof out, "F_SETFL %d %d %d, F_GETFL shows O_DSYNC %d, O_SYNC %d, cleared again %d", r1, r2, r3, d, sy, off);
    int ok = r1 == 0 && r2 == 0 && r3 == 0;
    check("setfl-sync", ok && d && sy && off, ok && !d && !sy && off, out);
}

static long long cg_num(const char *p) {
    char b[64];
    int fd = open(p, O_RDONLY);
    if (fd < 0)
        return -1;
    ssize_t n = read(fd, b, sizeof b - 1);
    close(fd);
    if (n <= 0)
        return -1;
    b[n] = 0;
    return atoll(b);
}

static int cg_wr(const char *p, const char *s) {
    int fd = open(p, O_WRONLY);
    if (fd < 0)
        return -1;
    int r = write(fd, s, strlen(s)) == (ssize_t)strlen(s) ? 0 : -1;
    close(fd);
    return r;
}

static void memcg_exact_charge(void) {
    // 新しい cgroup に入った子が、ページ表のできている 2 枚めのページを触ったときの memory.current の増え。aios はページ
    // ごとに charge するので 4096。Linux は CPU ごとに 64 ページずつまとめて charge して先にとっておく
    // (MEMCG_CHARGE_BATCH) ので、とっておいたぶんから出せば 0、足りなければ 64 ページ。root でだけ (cgroup2 を mount する)
    if (getuid() != 0) {
        printf("skip memcg-exact-charge: not root\n");
        return;
    }
    const char *M = "/tmp/.chosen-cg";
    char sub[300], grp[300], procs[300], cur[300];
    mkdir(M, 0755);
    if (mount("none", M, "cgroup2", 0, 0) < 0) {
        printf("skip memcg-exact-charge: mount cgroup2: %s\n", strerror(errno));
        rmdir(M);
        return;
    }
    snprintf(sub, sizeof sub, "%s/cgroup.subtree_control", M);
    snprintf(grp, sizeof grp, "%s/chosen-memcg", M);
    snprintf(procs, sizeof procs, "%s/cgroup.procs", grp);
    snprintf(cur, sizeof cur, "%s/memory.current", grp);
    char had[256] = "";
    int fd = open(sub, O_RDONLY);
    if (fd >= 0) {
        ssize_t n = read(fd, had, sizeof had - 1);
        had[n > 0 ? n : 0] = 0;
        close(fd);
    }
    int added = !strstr(had, "memory");
    if (added)
        cg_wr(sub, "+memory");
    mkdir(grp, 0755);
    int go[2], done[2];
    long long c0 = -1, c1 = -1;
    if (pipe(go) == 0 && pipe(done) == 0) {
        pid_t c = fork();
        if (c == 0) {
            char x = 'x';
            if (cg_wr(procs, "0") < 0)
                _exit(1);
            volatile char *a = mmap(NULL, 3 * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            if (a == MAP_FAILED)
                _exit(1);
            // 2 枚が 2 MB の境目をまたぐと、2 枚めでページ表も 1 枚増える (アドレスはランダムなので、512 回に 1 回)
            if ((unsigned long)(a + 4096) % (2 << 20) == 0)
                a += 4096;
            a[0] = 1;
            if (write(done[1], &x, 1) != 1 || read(go[0], &x, 1) != 1)
                _exit(1);
            a[4096] = 1;
            if (write(done[1], &x, 1) != 1 || read(go[0], &x, 1) != 1)
                _exit(1);
            _exit(0);
        }
        char x = 'x';
        if (read(done[0], &x, 1) == 1) {
            c0 = cg_num(cur);
            if (write(go[1], &x, 1) == 1 && read(done[0], &x, 1) == 1) {
                c1 = cg_num(cur);
                (void)!write(go[1], &x, 1);
            }
        }
        waitpid(c, NULL, 0);
        close(go[0]);
        close(go[1]);
        close(done[0]);
        close(done[1]);
    }
    rmdir(grp);
    if (added)
        cg_wr(sub, "-memory");
    umount(M);
    rmdir(M);
    long long d = c1 - c0;
    char got[160];
    snprintf(got, sizeof got, "memory.current %lld then %lld after touching 1 page (+%lld)", c0, c1, d);
    int ok = c0 >= 0 && c1 >= 0;
    check("memcg-exact-charge", ok && d == 4096, ok && (d == 0 || d == 64 * 4096), got);
}

static void on_usr1(int s) { (void)s; }

static void getrusage_fields(void) {
    // ハンドラで受けたシグナル 3 つと、ソケットで送った 2 つ (send と write) と受けた 2 つ (recv と read) の、getrusage
    // (RUSAGE_THREAD) の ru_nsignals、ru_msgsnd、ru_msgrcv のふえかた。aios は 3、2、2 (BSD と同じく数える)。Linux は
    // いつも 0 (getrusage(2) の unmaintained の欄)
    struct rusage a, b;
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, sv) < 0)
        return;
    struct sigaction sa = {0}, old;
    sa.sa_handler = on_usr1;
    sigaction(SIGUSR1, &sa, &old);
    getrusage(RUSAGE_THREAD, &a);
    for (int i = 0; i < 3; i++)
        raise(SIGUSR1);
    char c[4];
    int ok = send(sv[0], "a", 1, 0) == 1 && write(sv[0], "b", 1) == 1 && recv(sv[1], c, sizeof c, 0) == 1 && read(sv[1], c, sizeof c) == 1;
    getrusage(RUSAGE_THREAD, &b);
    sigaction(SIGUSR1, &old, NULL);
    close(sv[0]);
    close(sv[1]);
    long ns = b.ru_nsignals - a.ru_nsignals, ms = b.ru_msgsnd - a.ru_msgsnd, mr = b.ru_msgrcv - a.ru_msgrcv;
    char got[160];
    snprintf(got, sizeof got, "nsignals +%ld, msgsnd +%ld, msgrcv +%ld (totals %ld %ld %ld)", ns, ms, mr, b.ru_nsignals, b.ru_msgsnd,
             b.ru_msgrcv);
    check("getrusage-fields", ok && ns == 3 && ms == 2 && mr == 2,
          ok && b.ru_nsignals == 0 && b.ru_msgsnd == 0 && b.ru_msgrcv == 0, got);
}

// fsync-error-sticky: ディスクへの書き出しにしくじったら、aios はページを書いていないままのこして次の書き出しでまた書き、
// 書けるまで fsync がそのエラーを返す (書けたら 0)。Linux は 1 度だけ知らせて (fd ごと、errseq)、ページは書いたことに
// する (やりなおしの fsync は 0 なのに、データはディスクにない)。aios は /proc/ai/ctl の fail io で、このプロセスの
// ディスクへの書き出しを 2 回しくじらせる (root か wheel)。手本の Linux にはしくじらせる口がないので skip。ext4 だけ
static void fsync_error_sticky(int tmpfs) {
    if (tmpfs)
        return;
    if (!on_aios) {
        printf("skip fsync-error-sticky: the reference Linux has no write fault injection\n");
        return;
    }
    int fd = mkfile(".ch-fe", "sticky", 0);
    fsync(fd);
    int c = open("/proc/ai/ctl", O_WRONLY);
    char rule[64], got[160], b[64];
    snprintf(rule, sizeof rule, "fail pid %d io 2", (int)getpid());
    int e[4] = {0};
    // 書き出しのスレッドが先に書くと (しくじらせるのはこのプロセスの書き出しだけ)、fsync に書くものがない: 3 回まで
    for (int t = 0; t < 3; t++) {
        if (c < 0 || write(c, rule, strlen(rule)) < 0) {
            printf("skip fsync-error-sticky: /proc/ai/ctl: %s\n", strerror(errno));
            if (c >= 0)
                close(c);
            close(fd);
            rm(".ch-fe");
            return;
        }
        if (pwrite(fd, t & 1 ? "sticky" : "STICKY", 6, 0) != 6) {
            perror("pwrite");
            exit(2);
        }
        for (int k = 0; k < 4; k++)
            e[k] = fsync(fd) < 0 ? errno : 0;
        if (e[0])
            break;
    }
    if (write(c, "fail off", 8) < 0)
        perror("fail off");
    close(c);
    snprintf(got, sizeof got, "fsync = %s, %s, %s, %s; file %s", e[0] ? strerror(e[0]) : "0", e[1] ? strerror(e[1]) : "0",
             e[2] ? strerror(e[2]) : "0", e[3] ? strerror(e[3]) : "0", body(fd, b, sizeof b));
    check("fsync-error-sticky", e[0] == EIO && e[1] == EIO && !e[2] && !e[3], e[0] == EIO && !e[1], got);
    close(fd);
    rm(".ch-fe");
}

static void put(const char *p, const char *s) {
    int f = open(p, O_WRONLY);
    if (f >= 0 && write(f, s, strlen(s)) < 0) {}
    close(f);
}

static void deep_path(void) {
    // 255 文字の名前で 300 段掘る: aios は根から 64 KiB より深いところを cwd にできない (ENAMETOOLONG)
    char top[4200], name[256];
    snprintf(top, sizeof top, "%s/.chosen-deep", dir);
    memset(name, 'd', 255), name[255] = 0;
    mkdir(top, 0755);
    int p[2];
    if (pipe(p) < 0)
        return;
    pid_t c = fork();
    if (c == 0) {
        int n = 0, e = 0, made = 0;
        if (chdir(top) < 0)
            _exit(1);
        while (n < 300 && !e) {
            made = mkdir(name, 0755) == 0;
            if (!made || chdir(name) < 0)
                e = errno;
            else
                n++;
        }
        dprintf(p[1], "%d %d", n, e);
        if (e && made)
            rmdir(name);
        for (int i = 0; i < n && chdir("..") == 0; i++)
            rmdir(name);
        _exit(0);
    }
    close(p[1]);
    char b[64] = "", got[120];
    int n = 0, e = -1;
    if (read(p[0], b, sizeof b - 1) > 0)
        sscanf(b, "%d %d", &n, &e);
    close(p[0]);
    waitpid(c, NULL, 0);
    int clean = rmdir(top) == 0;
    snprintf(got, sizeof got, "%d levels of 256 bytes, then %s%s", n, e ? strerror(e) : "no error", clean ? "" : " (left behind)");
    check("deep-path", n > 200 && n <= 256 && e == ENAMETOOLONG && clean, n == 300 && !e && clean, got);
}

static void mount_total(void) {
    // 特権のない人が、いくつもの namespace で、自分を自分の中に bind してマウントを倍々に: 1 つの namespace はどちらも fs.mount-max で
    // 止まる。aios は合わせた数でも止まる (ヒープの 4 KiB に 1 つ)。Linux は (cgroup の上限のほかは) namespace をふやしただけふえる
    enum { MOST = 12 };
    char top[4200];
    snprintf(top, sizeof top, "%s/.chosen-mounts", dir);
    mkdir(top, 0777), chmod(top, 0777);
    int back[2], hold[2], first = 0, n = 0, less = 0;
    if (pipe(back) < 0 || pipe(hold) < 0)
        return;
    for (; n < MOST && !less; n++) {
        if (fork() == 0) {
            close(hold[1]);
            int k = -1, uid = getuid() ? getuid() : 1000, gid = getuid() ? getgid() : 1000;
            char m[64];
            if ((getuid() || (setgid(gid) == 0 && setuid(uid) == 0)) && prctl(PR_SET_DUMPABLE, 1) == 0 && unshare(CLONE_NEWUSER | CLONE_NEWNS) == 0) {
                put("/proc/self/setgroups", "deny");
                snprintf(m, sizeof m, "0 %d 1", uid), put("/proc/self/uid_map", m);
                snprintf(m, sizeof m, "0 %d 1", gid), put("/proc/self/gid_map", m);
                if (mount("t", top, "tmpfs", 0, 0) == 0 && chdir(top) == 0)
                    for (k = 0; k < 30; k++) {
                        snprintf(m, sizeof m, "%d", k), mkdir(m, 0755);
                        if (mount(top, m, 0, MS_BIND | MS_REC, 0) < 0)
                            break;
                    }
            }
            if (write(back[1], &k, sizeof k) < 0 || read(hold[0], m, 1) < 0) {}
            _exit(0);
        }
        int k = -1;
        if (read(back[0], &k, sizeof k) != sizeof k || k < 0) {
            first = k;
            n++;
            break;
        }
        if (n == 0)
            first = k;
        less = k < first || k < 15;
    }
    close(hold[1]), close(hold[0]), close(back[0]), close(back[1]);
    while (wait(NULL) > 0) {}
    rmdir(top);
    char got[160];
    snprintf(got, sizeof got, "%d doublings in the first namespace, %s after %d of them", first, less ? "fewer" : "never fewer", n);
    if (first < 0)
        printf("skip mount-total: no user namespaces here\n");
    else
        check("mount-total", less, !less, got);
}

static void pipe_hard(void) {
    long n = -1;
    char got[80];
    FILE *f = fopen("/proc/sys/fs/pipe-user-pages-hard", "r");
    if (f) {
        if (fscanf(f, "%ld", &n) != 1) n = -1;
        fclose(f);
    }
    snprintf(got, sizeof got, "fs.pipe-user-pages-hard is %ld", n);
    check("pipe-hard", n > 0, n == 0, got);
}

// 1 つの CPU で、uid 1001 の 1 つのセッションが、uid 1000 の 8 つのセッションの横で使えた割合
static void user_share(void) {
    if (geteuid()) {
        printf("skip user-share: not root\n");
        return;
    }
    pid_t kid[9];
    for (int i = 0; i < 9; i++)
        if (!(kid[i] = fork())) {
            cpu_set_t s;
            CPU_ZERO(&s);
            CPU_SET(0, &s);
            sched_setaffinity(0, sizeof s, &s);
            prctl(PR_SET_PDEATHSIG, SIGKILL);
            if (setsid() < 0 || setuid(i ? 1000 : 1001)) _exit(1);
            for (;;) {}
        }
    usleep(1000000);
    double used[2] = {0, 0};
    for (int i = 0; i < 9; i++) kill(kid[i], SIGKILL);
    for (int i = 0; i < 9; i++) {
        struct rusage r;
        wait4(kid[i], NULL, 0, &r);
        used[i > 0] += r.ru_utime.tv_sec + r.ru_utime.tv_usec / 1e6;
    }
    int v = used[0] * 100 / (used[0] + used[1] + 1e-9);
    char got[80];
    snprintf(got, sizeof got, "one session against eight of another user: %d%% of the CPU", v);
    check("user-share", v >= 35 && v <= 65, v <= 25, got);
}

static void hid_put(int fd, struct uhid_event *e) {
    if (write(fd, e, sizeof *e) < 0) perror("uhid");
}

static void sysrq_grab(void) {
    // ふつうのキーボード (Alt などの 8 ビット、空き、キーが 6 つ)
    static const unsigned char desc[] = {
        0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02,
        0x75, 0x08, 0x95, 0x01, 0x81, 0x01, 0x19, 0x00, 0x29, 0x65, 0x25, 0x65, 0x95, 0x06, 0x81, 0x00, 0xc0,
    };
    // Alt、SysRq、h を順に押し、逆に放す
    static const unsigned char keys[][4] = {{4}, {4, 0, 0x46}, {4, 0, 0x46, 0x0b}, {4, 0, 0x46}, {4}, {0}};
    static struct uhid_event e;
    int h = open("/dev/uhid", O_RDWR | O_CLOEXEC | O_NONBLOCK), log = open("/dev/kmsg", O_RDONLY | O_NONBLOCK), kb = -1;
    if (h < 0 || log < 0) {
        printf("skip sysrq-grab: needs root and /dev/uhid\n");
        close(h), close(log);
        return;
    }
    char was[16] = "", b[9000], got[200] = "", name[32], path[40];
    int on = open("/proc/sys/kernel/sysrq", O_RDWR | O_CLOEXEC);
    if (read(on, was, sizeof was - 1) < 0 || pwrite(on, "1", 1, 0) < 0) perror("sysrq");
    memset(&e, 0, sizeof e);
    e.type = UHID_CREATE2;
    strcpy((char *)e.u.create2.name, "aios chosen keys");
    e.u.create2.bus = BUS_USB, e.u.create2.vendor = 0x1234, e.u.create2.product = 0x5678;
    e.u.create2.rd_size = sizeof desc;
    memcpy(e.u.create2.rd_data, desc, sizeof desc);
    hid_put(h, &e);
    for (int t = 0; t < 100 && kb < 0; t++, usleep(20000)) {
        for (int i = 0; i < 64 && kb < 0; i++) {
            snprintf(path, sizeof path, "/dev/input/event%d", i);
            int fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
            memset(name, 0, sizeof name);
            if (fd >= 0 && ioctl(fd, EVIOCGNAME(sizeof name - 1), name) >= 0 && !strcmp(name, "aios chosen keys"))
                kb = fd;
            else if (fd >= 0)
                close(fd);
        }
    }
    int grabbed = kb >= 0 && !ioctl(kb, EVIOCGRAB, 1), help = 0, n = 0;
    lseek(log, 0, SEEK_END);
    for (size_t i = 0; i < sizeof keys / sizeof *keys; i++) {
        memset(&e, 0, sizeof e);
        e.type = UHID_INPUT2;
        e.u.input2.size = 8;
        memcpy(e.u.input2.data, keys[i], 4);
        hid_put(h, &e);
        usleep(20000);
    }
    struct input_event v;
    for (int t = 0; t < 25; t++, usleep(20000)) {
        while (kb >= 0 && read(kb, &v, sizeof v) == sizeof v)
            if (v.type == EV_KEY && n < 150) n += snprintf(got + n, sizeof got - n, "%d/%d ", v.code, v.value);
        ssize_t r;
        while ((r = read(log, b, sizeof b - 1)) > 0 || (r < 0 && errno == EPIPE))
            if (r > 0) b[r] = 0, help |= strstr(b, "sysrq: HELP") != NULL;
    }
    int only_alt = !strcmp(got, "56/1 56/0 "), all = strstr(got, "35/1") != NULL;
    snprintf(got + n, sizeof got - n, "for the one with the grab, %s", help ? "and the kernel answers" : "no answer from the kernel");
    memset(&e, 0, sizeof e);
    e.type = UHID_DESTROY;
    hid_put(h, &e);
    if (pwrite(on, was, strlen(was), 0) < 0) perror("sysrq");
    close(on), close(h), close(log), close(kb);
    check("sysrq-grab", grabbed && help && only_alt, grabbed && !help && all, got);
}

int main(int argc, char **argv) {
    struct utsname u;
    on_aios = uname(&u) == 0 && !strcmp(u.sysname, "aios");
    printf("chosen: on %s %s\n", u.sysname, u.release);
    for (int i = 1; i < argc; i++) {
        snprintf(dir, sizeof dir, "%s", argv[i]);
        struct statfs sf;
        int tmpfs = statfs(dir, &sf) == 0 && sf.f_type == K_TMPFS_MAGIC;
        pwrite_append();
        seek_unwritten(tmpfs);
        utimensat_omit();
        copy_append();
        zero_range(tmpfs);
        sendfile_self();
        splice_snapshot();
        pipe_fault();
        pipe_nowait();
        unix_gc_now();
        mmap_eof_zero();
        fanotify_read_error();
        fanotify_fd_perm();
        fanotify_fd_perm_wait();
        fsync_error_sticky(tmpfs);
        // ファイルシステムによらないもの
        if (i == 1) {
            select_ebadf();
            vmsplice_snapshot();
            lock_deadlock();
            lock_clone_files();
            recvmmsg_timeout();
            send_notconn();
            timerfd_cputime();
            recvmmsg_error();
            sendmmsg_error();
            panic_reboot();
            pdeathsig_thread();
            stop_eintr();
            rlimit_cpu_raise();
            getcwd_unreachable();
            nanosleep_remain();
            flock_convert();
            open_async();
            setfl_sync();
            memcg_exact_charge();
            getrusage_fields();
            deep_path();
            mount_total();
            pipe_hard();
            user_share();
            sysrq_grab();
        }
    }
    if (!on_aios)
        printf("chosen: Linux does %d of them like aios now\n", same);
    printf("chosen failed: %d\n", fails);
    return fails != 0;
}
