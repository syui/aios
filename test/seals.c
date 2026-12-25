// memfd の封 (fcntl の F_ADD_SEALS / F_GET_SEALS) が Linux と同じか: 書ける共有の写しが残っているあいだは F_SEAL_WRITE が
// EBUSY (封のあとに中身が変わらないと、受けとった人が信じられるように。ほかのプロセスの写しも)、F_SEAL_EXEC のあとは実行の
// ビットを変えられず (EPERM)、実行できるものにかければ、ほかの封もみなつく。伸びる・縮む・書くの封、tmpfs のふつうのファイル
// want は Linux 7.4 の答え (test/ldiff.sh seals): ちがう行には "<- want" をつけて、1 で終わる
// aarch64-linux-gnu-gcc -O2 -static -o seals test/seals.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define PG 4096
#define SEAL 1
#define SHRINK 2
#define GROW 4
#define WRITE 8
#define FUTURE 16
#define EXEC 32
#define NOEXEC_SEAL 8U
#define EXECUTABLE 16U

static const char *const want[] = {
    "no sealing: add 0x8: EPERM, now 1",
    "no sealing: chmod 700 0, 600 0, mode 600",
    "noexec_seal: seals 32",
    "noexec_seal: chmod 700 EPERM, 600 0, mode 600",
    "noexec_seal: add 0x2: 0, now 34",
    "executable: add 0x20: 0, now 62",
    "executable, sealed: chmod 700 EPERM, 600 EPERM, mode 777",
    "not executable any more: add 0x20: 0, now 32",
    "shared writable: ok",
    "mapped writable: add 0x8: EBUSY, now 0",
    "mapped writable, with others: add 0xc: EBUSY, now 0",
    "mprotected to read: add 0x8: EBUSY, now 0",
    "shared read only: ok",
    "mapped read only (may write): add 0x8: EBUSY, now 0",
    "mapped by a child: add 0x8: EBUSY, now 0",
    "from a read-only fd: ok",
    "private writable: ok",
    "read-only fd: add 0x8: EPERM, now 0",
    "private and read only: add 0x8: 0, now 8",
    "write EPERM, shared writable EPERM, shared read only ok, private ok",
    "mprotect to write EACCES, punch EPERM, truncate 0, grow 0",
    "again: add 0x8: 0, now 8",
    "seal: add 0x1: 0, now 9",
    "after seal: add 0x4: EPERM, now 9",
    "after seal, unknown: add 0x100: EINVAL, now 9",
    "future write: add 0x10: 0, now 16",
    "written through the old mapping: 1, new one EPERM, write EPERM",
    "and write: add 0x8: EBUSY, now 16",
    "a mapping made after it: add 0x8: 0, now 24",
    "grow: add 0x4: 0, now 4",
    "pwrite over the end 4096, at the end EPERM, inside 1, fallocate EPERM, keep size EPERM, shrink 0, grow EPERM",
    "shrink: add 0x2: 0, now 6",
    "shrink EPERM, same 0, punch 0",
    "sendfile over the end 4096, then EPERM",
    "a file on tmpfs: add 0x8: EPERM, now 1",
    "/dev/null: add 0x8: EINVAL, now EINVAL",
    "a closed fd: add 0x8: EBADF, now EBADF",
    "0 failed",
};

static int bad, lines;

// 出す。1 行できるごとに want とくらべる
__attribute__((format(printf, 1, 2))) static void say(const char *f, ...) {
    static char b[400];
    static size_t n;
    va_list a;
    va_start(a, f);
    n += vsnprintf(b + n, sizeof b - n, f, a);
    va_end(a);
    if (n >= sizeof b || b[n - 1] != '\n')
        return;
    b[n - 1] = 0;
    n = 0;
    const char *w = lines < (int)(sizeof want / sizeof *want) ? want[lines] : "nothing";
    lines++;
    if (strcmp(b, w)) {
        bad++;
        printf("%s  <- want %s\n", b, w);
    } else
        puts(b);
}

static const char *en(long r) {
    static char b[4][24];
    static int k;
    char *s = b[k++ % 4];
    if (r >= 0)
        snprintf(s, 24, "%ld", r);
    else
        switch (errno) {
        case EPERM: return "EPERM";
        case EINVAL: return "EINVAL";
        case EBUSY: return "EBUSY";
        case EACCES: return "EACCES";
        case EBADF: return "EBADF";
        default: snprintf(s, 24, "errno %d", errno);
        }
    return s;
}

static int mk(unsigned flags) {
    int fd = syscall(SYS_memfd_create, "seals", flags | MFD_CLOEXEC);
    if (fd < 0 || ftruncate(fd, 2 * PG)) {
        perror("memfd_create");
        exit(2);
    }
    return fd;
}

static void add(const char *what, int fd, int s) {
    const char *r = en(fcntl(fd, F_ADD_SEALS, s));
    say("%s: add %#x: %s, now ", what, s, r);
    say("%s\n", en(fcntl(fd, F_GET_SEALS)));
}

static const char *map(int fd, int prot, int flags, char **at) {
    char *m = mmap(0, PG, prot, flags, fd, 0);
    if (at)
        *at = m == MAP_FAILED ? 0 : m;
    else if (m != MAP_FAILED)
        munmap(m, PG);
    return m == MAP_FAILED ? en(-1) : "ok";
}

static void perm(const char *what, int fd) {
    struct stat st;
    const char *a = en(fchmod(fd, 0700)), *b = en(fchmod(fd, 0600));
    fstat(fd, &st);
    say("%s: chmod 700 %s, 600 %s, mode %o\n", what, a, b, st.st_mode & 0777);
}

int main(void) {
    setvbuf(stdout, 0, _IOLBF, 0);
    char b[3 * PG], *m, *r;
    memset(b, 'x', sizeof b);

    int fd = mk(0);
    add("no sealing", fd, WRITE);
    perm("no sealing", fd);
    close(fd);

    // 実行のビット
    fd = mk(NOEXEC_SEAL);
    say("noexec_seal: seals %s\n", en(fcntl(fd, F_GET_SEALS)));
    perm("noexec_seal", fd);
    add("noexec_seal", fd, SHRINK);
    close(fd);
    fd = mk(MFD_ALLOW_SEALING | EXECUTABLE);
    add("executable", fd, EXEC);
    perm("executable, sealed", fd);
    close(fd);
    fd = mk(MFD_ALLOW_SEALING | EXECUTABLE);
    fchmod(fd, 0600);
    add("not executable any more", fd, EXEC);
    close(fd);

    // 書ける共有の写し
    fd = mk(MFD_ALLOW_SEALING);
    say("shared writable: %s\n", map(fd, PROT_READ | PROT_WRITE, MAP_SHARED, &m));
    add("mapped writable", fd, WRITE);
    add("mapped writable, with others", fd, WRITE | GROW);
    mprotect(m, PG, PROT_READ);
    add("mprotected to read", fd, WRITE);
    munmap(m, PG);
    say("shared read only: %s\n", map(fd, PROT_READ, MAP_SHARED, &m));
    add("mapped read only (may write)", fd, WRITE);
    munmap(m, PG);
    // 子の写し
    map(fd, PROT_READ | PROT_WRITE, MAP_SHARED, &m);
    int p[2];
    if (pipe(p))
        return 2;
    pid_t pid = fork();
    if (!pid) {
        close(p[1]);
        _exit(read(p[0], b, 1) != 0);
    }
    munmap(m, PG);
    add("mapped by a child", fd, WRITE);
    close(p[1]);
    waitpid(pid, 0, 0);
    // 読むだけの口からの共有の写しと、私有の写しは、じゃまをしない
    char path[64];
    snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
    int ro = open(path, O_RDONLY);
    say("from a read-only fd: %s\n", map(ro, PROT_READ, MAP_SHARED, &r));
    say("private writable: %s\n", map(fd, PROT_READ | PROT_WRITE, MAP_PRIVATE, &m));
    add("read-only fd", ro, WRITE);
    add("private and read only", fd, WRITE);
    m[0] = 'p';
    say("write %s, ", en(write(fd, b, 1)));
    say("shared writable %s, shared read only %s, ", map(fd, PROT_READ | PROT_WRITE, MAP_SHARED, 0), map(fd, PROT_READ, MAP_SHARED, 0));
    say("private %s\n", map(fd, PROT_READ | PROT_WRITE, MAP_PRIVATE, 0));
    map(fd, PROT_READ, MAP_SHARED, &r);
    say("mprotect to write %s, ", en(mprotect(r, PG, PROT_READ | PROT_WRITE)));
    say("punch %s, ", en(fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 0, PG)));
    say("truncate %s, ", en(ftruncate(fd, PG)));
    say("grow %s\n", en(ftruncate(fd, 3 * PG)));
    add("again", fd, WRITE);
    add("seal", fd, SEAL);
    add("after seal", fd, GROW);
    add("after seal, unknown", fd, 0x100);
    close(ro);
    close(fd);

    // これからの写しだけ
    fd = mk(MFD_ALLOW_SEALING);
    map(fd, PROT_READ | PROT_WRITE, MAP_SHARED, &m);
    add("future write", fd, FUTURE);
    m[1] = 'w';
    say("written through the old mapping: %d, ", pread(fd, b, 2, 0) == 2 && b[1] == 'w');
    say("new one %s, write %s\n", map(fd, PROT_READ | PROT_WRITE, MAP_SHARED, 0), en(write(fd, b, 1)));
    add("and write", fd, WRITE);
    munmap(m, PG);
    map(fd, PROT_READ, MAP_SHARED, &r);
    add("a mapping made after it", fd, WRITE);
    close(fd);

    // 伸びると縮む
    fd = mk(MFD_ALLOW_SEALING);
    add("grow", fd, GROW);
    say("pwrite over the end %s, ", en(pwrite(fd, b, 2 * PG, PG)));
    say("at the end %s, inside %s, ", en(pwrite(fd, b, 1, 2 * PG)), en(pwrite(fd, b, 1, 2 * PG - 1)));
    say("fallocate %s, keep size %s, ", en(fallocate(fd, 0, 0, 3 * PG)), en(fallocate(fd, FALLOC_FL_KEEP_SIZE, 0, 3 * PG)));
    say("shrink %s, ", en(ftruncate(fd, PG)));
    say("grow %s\n", en(ftruncate(fd, 2 * PG)));
    add("shrink", fd, SHRINK);
    say("shrink %s, same %s, punch %s\n", en(ftruncate(fd, 1)), en(ftruncate(fd, PG)), en(fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 0, PG)));
    int src = mk(0);
    off_t at = 0;
    lseek(fd, 0, SEEK_SET);
    say("sendfile over the end %s, ", en(sendfile(fd, src, &at, 2 * PG)));
    say("then %s\n", en(sendfile(fd, src, &at, 1)));
    close(src);
    close(fd);

    // memfd でないもの
    fd = open("/tmp", O_TMPFILE | O_RDWR, 0600);
    add("a file on tmpfs", fd, WRITE);
    close(fd);
    fd = open("/dev/null", O_RDWR);
    add("/dev/null", fd, WRITE);
    close(fd);
    add("a closed fd", fd, WRITE);
    say("%d failed\n", bad);
    return bad != 0;
}
