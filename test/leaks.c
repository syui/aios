// くりかえすだけで、カーネルのメモリがへっていかないか。root で
//   listen したソケットを、つなぎに来る人がないまま閉じる (socket、listen、close だけで 1 回に 1.5 KB ずつ、もどらなくなっていた)
//   FUSE のサーバーが、ディレクトリの中の名前に、そのディレクトリ自身の番号を答える (名前の覚えどうしが輪になって、umount しても、
//   読んだページごともどらなかった)。その番号の種類があとで変わっても
//   リースや O_ASYNC を置いた口を、外さないまま閉じる (置いた人の表に、閉じた口が 1 つ 450 バイトずつのこっていた)
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fuse.h>
#include <netinet/in.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/mount.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;

// 使っているカーネルのメモリ (KB)。aios はヒープの数で。なければ、空きのへった分で
static long used(void) {
    static char b[1 << 16];
    for (int k = 0; k < 2; k++) {
        int f = open(k ? "/proc/meminfo" : "/proc/ai/heap", O_RDONLY), n = read(f, b, sizeof b - 1);
        close(f), b[n > 0 ? n : 0] = 0;
        char *p = strstr(b, k ? "MemAvailable:" : "\"used\":");
        if (p)
            return k ? -atol(p + 13) : atol(p + 7) / 1024;
    }
    return 0;
}

// ---- listen して閉じる ----

static int lis(int family, int port, int reuse) {
    int s = socket(family, SOCK_STREAM, 0), on = 1;
    struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
    struct sockaddr_in b = {.sin_family = AF_INET, .sin_port = htons(port)};
    if (reuse)
        setsockopt(s, SOL_SOCKET, SO_REUSEPORT, &on, sizeof on);
    if (port && bind(s, family == AF_INET ? (void *)&b : &a, family == AF_INET ? sizeof b : sizeof a))
        perror("bind"), bad++;
    if (listen(s, 5))
        perror("listen"), bad++;
    return s;
}
static void plain(int i) { close(lis(AF_INET, 0, 0)); }
static void six(int i) { close(lis(AF_INET6, 0, 0)); }
// k 番めの、だれも使っていないポート (前のテストの受け手がのこっていることがある)
static int port(int k) {
    static int p[4], next = 7300;
    while (!p[k]) {
        struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(++next)};
        int s = socket(AF_INET, SOCK_STREAM, 0);
        if (!bind(s, (void *)&a, sizeof a) && !listen(s, 1))
            p[k] = next;
        close(s);
    }
    return p[k];
}
static void fixed(int i) { close(lis(AF_INET, port(i % 3), 0)); }
static void group(int i) {
    int a = lis(AF_INET, port(3), 1), b = lis(AF_INET, port(3), 1);
    close(a), close(b);
}
static void shut(int i) {
    int s = lis(AF_INET, 0, 0);
    shutdown(s, SHUT_RD), listen(s, 5), close(s);
}
static void undo(int i) {
    struct sockaddr a = {.sa_family = AF_UNSPEC};
    int s = lis(AF_INET, 0, 0);
    connect(s, &a, sizeof a), listen(s, 5), close(s);
}

// ---- 置いたまま閉じる ----

static void lease(int i) {
    int f = open("/tmp/leaklease", O_CREAT | O_RDWR, 0600);
    if (fcntl(f, F_SETLEASE, (long)F_WRLCK))
        perror("F_SETLEASE"), bad++;
    close(f);
}
static void async(int i) {
    int p[2] = {-1, -1}, k = i % 5;
    if (k == 0 && pipe(p) || k == 1 && socketpair(AF_UNIX, SOCK_STREAM, 0, p))
        perror("pipe"), bad++;
    if (k > 1)
        p[0] = k == 2 ? inotify_init() : k == 3 ? open("/dev/urandom", O_RDONLY) : socket(AF_INET, SOCK_DGRAM, 0);
    for (int j = 0; j < 2; j++)
        if (p[j] >= 0) {
            fcntl(p[j], F_SETOWN, getpid());
            if (fcntl(p[j], F_SETFL, O_ASYNC))
                perror("O_ASYNC"), bad++;
            close(p[j]);
        }
}
static void signame(int i) {
    int f = open("/tmp", O_RDONLY | O_DIRECTORY);
    if (fcntl(f, F_NOTIFY, (long)(DN_CREATE | DN_MULTISHOT)))
        perror("F_NOTIFY"), bad++;
    close(f);
}

// ---- 輪になる FUSE ----

static union {
    struct fuse_in_header h;
    char b[1 << 18];
} q;
static char page[1 << 17];
static int dev;

static void reply(const void *p, size_t n, int err) {
    static char b[sizeof page + 64];
    struct fuse_out_header o = {sizeof o + n, err, q.h.unique};
    memcpy(b, &o, sizeof o), memcpy(b + sizeof o, p, n);
    if (write(dev, b, sizeof o + n) < 0 && errno != ENOENT)
        _exit(1);
}
// 5 はディレクトリ (その中の up も 5)、6 はふつうのファイル。5 の中の odd は、ふつうのファイルの 5
static struct fuse_attr attr(int id, int dir) {
    return (struct fuse_attr){.ino = id, .mode = dir ? S_IFDIR | 0755 : S_IFREG | 0644, .nlink = 1, .size = sizeof page, .blksize = 4096};
}
static void serve(void) {
    while (read(dev, &q, sizeof q) > 0) {
        const char *arg = q.b + sizeof q.h;
        int id = q.h.nodeid;
        switch (q.h.opcode) {
        case FUSE_INIT: {
            struct fuse_init_out o = {.major = 7, .minor = 31, .max_write = 1 << 16, .max_readahead = 1 << 16};
            reply(&o, sizeof o, 0);
            break;
        }
        case FUSE_LOOKUP: {
            int file = !strcmp(arg, "f"), odd = !strcmp(arg, "odd");
            struct fuse_entry_out o = {.nodeid = file ? 6 : 5, .entry_valid = 1000, .attr_valid = 1000, .attr = attr(file ? 6 : 5, !file && !odd)};
            reply(&o, sizeof o, 0);
            break;
        }
        case FUSE_GETATTR: {
            struct fuse_attr_out o = {.attr_valid = 1000, .attr = attr(id, id != 6)};
            reply(&o, sizeof o, 0);
            break;
        }
        case FUSE_OPEN: {
            struct fuse_open_out o = {.fh = 1, .open_flags = FOPEN_KEEP_CACHE};
            reply(&o, sizeof o, 0);
            break;
        }
        case FUSE_READ: {
            const struct fuse_read_in *r = (const void *)arg;
            size_t n = r->offset >= sizeof page ? 0 : sizeof page - r->offset;
            reply(page, n < r->size ? n : r->size, 0);
            break;
        }
        case FUSE_FORGET: case FUSE_BATCH_FORGET: case FUSE_INTERRUPT: break;
        case FUSE_FLUSH: case FUSE_RELEASE: reply(0, 0, 0); break;
        default: reply(0, 0, -ENOSYS);
        }
    }
    _exit(0);
}
static int turned;
static void ring(int i) {
    char o[100];
    struct stat s;
    dev = open("/dev/fuse", O_RDWR);
    snprintf(o, sizeof o, "fd=%d,rootmode=40755,user_id=0,group_id=0", dev);
    mkdir("/tmp/leakring", 0755);
    if (mount("ring", "/tmp/leakring", "fuse", 0, o)) {
        perror("mount fuse"), bad++;
        return;
    }
    pid_t p = fork();
    if (!p)
        serve();
    close(dev);
    int f = open("/tmp/leakring/d/f", O_RDONLY);
    if (read(f, page, sizeof page) != sizeof page)
        perror("read"), bad++;
    close(f);
    stat("/tmp/leakring/d/up", &s); // (Linux は、輪になるものを ELOOP で断る)
    if (turned)
        stat("/tmp/leakring/d/odd", &s);
    if (umount2("/tmp/leakring", turned ? MNT_DETACH : 0))
        perror("umount"), bad++;
    kill(p, SIGKILL), waitpid(p, 0, 0);
}
static void turn(int i) { turned = 1, ring(i); }

// マウントの namespace の口を、その namespace の中に置く (断る: nsloop.c)
static void self(int i) {
    pid_t p = fork();
    if (!p) {
        unshare(CLONE_NEWNS), mount(0, "/", 0, MS_REC | MS_PRIVATE, 0), mount("t", "/tmp", "tmpfs", 0, 0);
        close(open("/tmp/n", O_CREAT | O_WRONLY, 0600)), mount("/proc/self/ns/mnt", "/tmp/n", 0, MS_BIND, 0);
        _exit(0);
    }
    waitpid(p, 0, 0);
}

static void many(void (*f)(int), int n, const char *what) {
    long a, b;
    for (int i = 0; i < n / 5 + 1; i++) // 表や覚えが、いつもの大きさになるまで
        f(i);
    a = used();
    for (int i = 0; i < n; i++)
        f(i);
    // (すこしあとで返るものもある)
    for (int t = 0; (b = used() - a) > 1500 && t < 20; t++)
        usleep(100000);
    printf("%s %s: %+ld KB after %d times\n", b <= 1500 ? "ok" : "FAIL", what, b, n);
    bad += b > 1500, fflush(stdout);
}

int main(void) {
    signal(SIGPIPE, SIG_IGN), signal(SIGIO, SIG_IGN);
    many(plain, 5000, "listen, then close");
    many(six, 5000, "listen on IPv6, then close");
    many(fixed, 5000, "listen on a fixed port, then close");
    many(group, 2500, "two in a SO_REUSEPORT group");
    many(shut, 3000, "shutdown, listen again, close");
    many(undo, 3000, "connect AF_UNSPEC, listen again, close");
    many(lease, 5000, "a lease, then close");
    many(async, 5000, "O_ASYNC, then close");
    many(signame, 5000, "F_NOTIFY, then close");
    many(ring, 60, "a FUSE directory inside itself, then umount");
    many(turn, 60, "the same, and the number turns into a file");
    many(self, 400, "a mount namespace bound inside itself");
    printf("leaks: %d bad\n", bad);
    return bad != 0;
}
