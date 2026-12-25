// FUSE のファイルを写したところのページフォルトは、サーバーの答えを待つあいだ眠る。そのあいだに、ほかのスレッドが同じ
// ところを munmap したり、mprotect したり、相手のプロセスが終わったりしても、待っていたフォルトが返したテーブルやページに
// 書かないか (root で)。サーバーは自分の中のスレッドで、READ の答えを、言われるまで遅らせる。失敗した数を返す
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { LOOKUP = 1, FORGET = 2, GETATTR = 3, OPEN = 14, READ = 15, WRITE = 16, RELEASE = 18, FLUSH = 25, INIT = 26, INTERRUPT = 36, BATCH_FORGET = 42 };
struct in_h { uint32_t len, op; uint64_t unique, nodeid; uint32_t uid, gid, pid, pad; };
struct out_h { uint32_t len; int32_t error; uint64_t unique; };
struct attr { uint64_t ino, size, blocks, atime, mtime, ctime; uint32_t ansec, mnsec, cnsec, mode, nlink, uid, gid, rdev, blksize, flags; };

#define PG 4096L
#define MB (1L << 20)
#define FSIZE (4 * MB + 100)

static int bad, dev;
static char mnt[64], path[80];
// hold: 0 なら READ にすぐ答える。1 なら、READ が来たら (reads を増やして) go を待つ
static atomic_int hold, reads, go;

static void ok(int c, const char *what) {
    printf("%s %s\n", c ? "ok  " : "FAIL", what);
    bad += !c;
}

static void nap(int ms) {
    struct timespec t = {ms / 1000, ms % 1000 * 1000000L};
    nanosleep(&t, 0);
}

static void answer(uint64_t unique, int err, const void *d, size_t n) {
    static char b[MB + 64];
    struct out_h h = {sizeof h + n, err, unique};
    memcpy(b, &h, sizeof h);
    if (n) memcpy(b + sizeof h, d, n);
    if (write(dev, b, h.len) < 0 && errno != ENOENT) perror("fuse answer");
}

static void attr_of(struct attr *a, uint64_t id) {
    memset(a, 0, sizeof *a);
    a->ino = id;
    a->mode = id == 1 ? S_IFDIR | 0755 : S_IFREG | 0666;
    a->nlink = 1;
    a->size = id == 1 ? 0 : FSIZE;
    a->mtime = 1000;
    a->blksize = PG;
}

// ファイルの off の中身: ページの番号からつくる
static unsigned char content(long off) { return 1 + off / PG % 250; }

static void *serve(void *x) {
    static char b[MB + PG * 4], d[MB];
    for (;;) {
        ssize_t n = read(dev, b, sizeof b);
        if (n < 0) {
            if (errno == EINTR || errno == ENOENT || errno == EAGAIN) continue;
            return 0;
        }
        struct in_h *h = (void *)b;
        uint64_t *a = (void *)(h + 1);
        struct { uint64_t nodeid, gen, ev, av; uint32_t en, an; struct attr a; } e;
        struct { uint64_t av; uint32_t an, pad; struct attr a; } g;
        struct { uint64_t fh; uint32_t flags, pad; } o = {1, 0, 0};
        struct { uint32_t size, pad; } w;
        switch (h->op) {
        case INIT: {
            uint32_t r[16] = {7, 31, 0x20000, 0, 0, 0x20000, 0};
            answer(h->unique, 0, r, 64);
            break;
        }
        case LOOKUP:
            memset(&e, 0, sizeof e);
            e.nodeid = 2; e.gen = 1; e.ev = e.av = 1000;
            attr_of(&e.a, 2);
            answer(h->unique, strcmp((char *)a, "f") ? -ENOENT : 0, &e, strcmp((char *)a, "f") ? 0 : sizeof e);
            break;
        case GETATTR:
            memset(&g, 0, sizeof g);
            g.av = 1000;
            attr_of(&g.a, h->nodeid);
            answer(h->unique, 0, &g, sizeof g);
            break;
        case OPEN: answer(h->unique, 0, &o, sizeof o); break;
        case READ: {
            long off = a[1], len = *(uint32_t *)&a[2];
            if (off >= FSIZE) len = 0;
            else if (len > FSIZE - off) len = FSIZE - off;
            for (long i = 0; i < len; i++) d[i] = content(off + i);
            uint64_t u = h->unique;
            atomic_fetch_add(&reads, 1);
            for (int i = 0; atomic_load(&hold) && !atomic_load(&go) && i < 5000; i++) nap(1);
            answer(u, 0, d, len);
            break;
        }
        case WRITE: w.size = *(uint32_t *)&a[2]; w.pad = 0; answer(h->unique, 0, &w, sizeof w); break;
        case FORGET: case BATCH_FORGET: case INTERRUPT: break;
        case RELEASE: case FLUSH: answer(h->unique, 0, 0, 0); break;
        default: answer(h->unique, -ENOSYS, 0, 0);
        }
    }
}

static __thread sigjmp_buf jb;
static void segv(int s) { siglongjmp(jb, s); }

struct job { volatile unsigned char *p; int write; atomic_int done; int sig, val; };
static void *touch(void *x) {
    struct job *j = x;
    j->sig = sigsetjmp(jb, 1);
    if (!j->sig) {
        if (j->write) *j->p = 0xee;
        j->val = *j->p;
    }
    atomic_store(&j->done, 1);
    return 0;
}

// 覚えているページを捨てる (毎回サーバーに聞かせる)
static void forget(void) {
    int f = open("/proc/sys/vm/drop_caches", O_WRONLY);
    if (f >= 0) { (void)!write(f, "1", 1); close(f); }
}

static void arm(void) {
    forget();
    atomic_store(&go, 0);
    atomic_store(&reads, 0);
    atomic_store(&hold, 1);
}
static int waited(void) {
    for (int i = 0; i < 3000 && !atomic_load(&reads); i++) nap(1);
    nap(5);
    return atomic_load(&reads) > 0;
}
static void release(void) {
    atomic_store(&go, 1);
    atomic_store(&hold, 0);
}

// 2 MiB にそろえた、ほかのものが写っていないところ
static char *hole(void) {
    char *p = mmap(0, 6 * MB, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    char *q = (char *)(((uintptr_t)p + 2 * MB - 1) & ~(2 * MB - 1));
    munmap(p, 6 * MB);
    return q;
}

#define ARENA (64 * MB)
// 待っているあいだに munmap して、返されたテーブルを無名のページに使わせる。答えたあと、だれもそこに書いていないか
static void unmapped(int fd, int shared, int write) {
    char what[100];
    int torn = 0, sigs = 0, stuck = 0, asked = 0;
    for (int round = 0; round < 8; round++) {
        char *at = hole();
        char *p = mmap(at, 2 * MB, PROT_READ | PROT_WRITE, (shared ? MAP_SHARED : MAP_PRIVATE) | MAP_FIXED, fd, 0);
        struct job j = {.p = (void *)(p + (round * 37 + 5) * PG), .write = write};
        pthread_t t;
        arm();
        pthread_create(&t, 0, touch, &j);
        asked += waited();
        munmap(p, 2 * MB);
        unsigned char *a = mmap(0, ARENA, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_POPULATE, -1, 0);
        for (long i = 0; i < ARENA; i += 8) *(uint64_t *)(a + i) = 0x5a5a5a5a5a5a5a5aul;
        release();
        for (int i = 0; i < 3000 && !atomic_load(&j.done); i++) nap(1);
        stuck += !atomic_load(&j.done);
        pthread_join(t, 0);
        for (long i = 0; i < ARENA; i += 8) torn += *(uint64_t *)(a + i) != 0x5a5a5a5a5a5a5a5aul;
        sigs += j.sig == SIGSEGV;
        munmap(a, ARENA);
    }
    snprintf(what, sizeof what, "munmap during a %s %s fault: nothing else is written (%d)", shared ? "shared" : "private", write ? "write" : "read", torn);
    ok(!torn, what);
    ok(asked == 8 && !stuck && sigs == 8, "  and the access is a SIGSEGV");
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (geteuid()) {
        printf("ok   needs root\n");
        return 0;
    }
    snprintf(mnt, sizeof mnt, "/tmp/fusefault.%d", getpid());
    mkdir(mnt, 0755);
    dev = open("/dev/fuse", O_RDWR | O_CLOEXEC);
    char opt[100];
    snprintf(opt, sizeof opt, "fd=%d,rootmode=40000,user_id=0,group_id=0", dev);
    if (dev < 0 || mount("fusefault", mnt, "fuse", MS_NOSUID | MS_NODEV, opt)) {
        perror("mount fuse");
        return 1;
    }
    pthread_t srv;
    pthread_create(&srv, 0, serve, 0);
    struct sigaction sa = {.sa_handler = segv, .sa_flags = SA_NODEFER};
    sigaction(SIGSEGV, &sa, 0);
    sigaction(SIGBUS, &sa, 0);
    snprintf(path, sizeof path, "%s/f", mnt);
    int fd = open(path, O_RDWR);
    ok(fd >= 0, "open");

    // 中身: 私有と共有、読みと書き、ファイルの終わりのページ
    {
        char *p = mmap(0, 5 * MB, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0), *q = mmap(0, 5 * MB, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        int wrong = 0;
        for (long o = 0; o < FSIZE; o += 511) wrong += (unsigned char)p[o] != content(o);
        ok(!wrong, "a private mapping reads the file");
        for (long o = 0, k = wrong = 0; o < FSIZE; o += 511, k++) wrong += (unsigned char)q[o] != content(o);
        ok(!wrong, "a shared mapping reads the file");
        long tail = FSIZE - 1;
        ok(p[tail + 1] == 0 && q[tail + 1] == 0 && p[tail] && q[tail], "zeros after the end of the file");
        struct job j = {.p = (void *)(p + FSIZE + PG)};
        touch(&j);
        ok(j.sig == SIGBUS, "a page after the end is a SIGBUS");
        j.p = (void *)(q + FSIZE + PG);
        touch(&j);
        ok(j.sig == SIGBUS, "and in the shared mapping");
        forget();
        munmap(p, 5 * MB);
        p = mmap(0, MB, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
        p[3 * PG + 7] = 'w';
        ok(p[3 * PG + 7] == 'w' && (unsigned char)p[3 * PG + 8] == content(3 * PG) && (unsigned char)q[3 * PG + 7] == content(3 * PG), "a private write copies the page");
        munmap(p, MB);
        munmap(q, 5 * MB);
    }

    unmapped(fd, 0, 0);
    unmapped(fd, 0, 1);
    unmapped(fd, 1, 0);
    unmapped(fd, 1, 1);

    // 待っているあいだに、同じところに無名のページが写った: 新しいほうが見える
    {
        int wrong = 0;
        for (int r = 0; r < 8; r++) {
            char *p = mmap(hole(), 2 * MB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED, fd, 0);
            struct job j = {.p = (void *)(p + (r * 11 + 3) * PG)};
            pthread_t t;
            arm();
            pthread_create(&t, 0, touch, &j);
            waited();
            mmap(p, 2 * MB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
            memset(p, 'N', 2 * MB);
            release();
            pthread_join(t, 0);
            wrong += j.sig || j.val != 'N';
            munmap(p, 2 * MB);
        }
        ok(!wrong, "a new mapping put there during the fault is what is read");
    }

    // 待っているあいだに書けなくなった: SIGSEGV で、中身はそのまま
    for (int shared = 0; shared < 2; shared++) {
        char *p = mmap(0, 2 * MB, PROT_READ | PROT_WRITE, shared ? MAP_SHARED : MAP_PRIVATE, fd, 0);
        struct job j = {.p = (void *)(p + 9 * PG), .write = 1};
        pthread_t t;
        arm();
        pthread_create(&t, 0, touch, &j);
        waited();
        mprotect(p, 2 * MB, PROT_READ);
        release();
        pthread_join(t, 0);
        ok(j.sig == SIGSEGV && (unsigned char)p[9 * PG] == content(9 * PG), shared ? "mprotect during a shared write fault" : "mprotect during a private write fault");
        munmap(p, 2 * MB);
    }

    // 2 つのスレッドが同じ共有のページを待つ: 同じ 1 枚になる
    {
        int wrong = 0;
        for (int r = 0; r < 8; r++) {
            char *p = mmap(0, MB, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0), *q = mmap(0, MB, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
            struct job a = {.p = (void *)(p + 20 * PG)}, b = {.p = (void *)(q + 20 * PG)};
            pthread_t t, u;
            arm();
            pthread_create(&t, 0, touch, &a);
            pthread_create(&u, 0, touch, &b);
            waited();
            release();
            pthread_join(t, 0);
            pthread_join(u, 0);
            p[20 * PG + 1] = 'A' + r;
            wrong += a.sig || b.sig || q[20 * PG + 1] != 'A' + r;
            munmap(p, MB);
            munmap(q, MB);
        }
        ok(!wrong, "two faults on one shared page make one page");
    }

    // /proc/PID/mem で相手のページを待つあいだに、相手が終わる
    {
        int wrong = 0;
        for (int r = 0; r < 8; r++) {
            char *p = mmap(hole(), 2 * MB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED, fd, 0);
            forget();
            // 相手は、ファイルと /dev/fuse を先に閉じておく (持ったまま終わると、FLUSH の答えを、READ を待たせているサーバーに待つ)
            int up[2];
            if (pipe(up)) return 2;
            pid_t c = fork();
            if (!c) {
                close(fd);
                close(dev);
                close(up[0]);
                close(up[1]);
                for (;;) pause();
            }
            char ready;
            close(up[1]);
            wrong += read(up[0], &ready, 1) != 0;
            close(up[0]);
            char mem[40];
            snprintf(mem, sizeof mem, "/proc/%d/mem", c);
            arm();
            pid_t c2 = fork();
            if (!c2) {
                char b[16];
                int f = open(mem, O_RDONLY);
                ssize_t n = pread(f, b, 16, (off_t)(uintptr_t)(p + 40 * PG));
                _exit(n == 16 && (unsigned char)b[0] == content(40 * PG) ? 0 : n <= 0 ? 0 : 1);
            }
            int w = waited(), st = 0;
            kill(c, SIGKILL);
            waitpid(c, &st, 0);
            unsigned char *a = mmap(0, ARENA, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_POPULATE, -1, 0);
            for (long i = 0; i < ARENA; i += 8) *(uint64_t *)(a + i) = 0x5a5a5a5a5a5a5a5aul;
            release();
            waitpid(c2, &st, 0);
            wrong += !w || st;
            for (long i = 0; i < ARENA; i += 8) wrong += *(uint64_t *)(a + i) != 0x5a5a5a5a5a5a5a5aul;
            munmap(a, ARENA);
            munmap(p, 2 * MB);
        }
        ok(!wrong, "the owner exits during a /proc/PID/mem read");
    }

    close(fd);
    umount2(mnt, MNT_DETACH);
    rmdir(mnt);
    printf("fusefault: %d failed\n", bad);
    fflush(stdout);
    _exit(bad != 0);
}
