// 送られている途中の AF_UNIX のソケットの片づけ (Linux の net/unix/garbage.c) と、その数の限り:
//   random  でたらめな図: ソケット (つながったものと、accept されない口のある listen しているもの) を、たがいの行列に送り、
//           閉じ、受けとる。生きているはずのものと、相手から見て閉じたものが、いつも同じか (輪を見のがさない、生きているものを
//           捨てない)
//   chain   口を口で送ってつないだ長い鎖を作って閉じる時間: 前は、閉じるたびにぜんぶのソケットを見ていて、大きなロックを
//           50 秒持った。生きている輪があるときも
//   limit   送った人の、まだ受けとられていない fd は RLIMIT_NOFILE まで (こえていれば ETOOMANYREFS。root は別)
// Linux と同じ答え。失敗した数を返す。root で
// gcc -O2 -static -pthread -o unixgc test/unixgc.c
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int bad;
static void is(const char *what, long got, long want) {
    printf("%s %s: %ld%s\n", got == want ? "ok  " : "FAIL", what, got, got == want ? "" : " (wrong)");
    bad += got != want;
}

static long ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int give(int to, int fd) {
    char c = 'x', cb[CMSG_SPACE(sizeof(int))] = {0};
    struct iovec io = {&c, 1};
    struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = cb, .msg_controllen = sizeof cb};
    struct cmsghdr *h = CMSG_FIRSTHDR(&m);
    h->cmsg_level = SOL_SOCKET;
    h->cmsg_type = SCM_RIGHTS;
    h->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(h), &fd, sizeof fd);
    return sendmsg(to, &m, MSG_NOSIGNAL | MSG_DONTWAIT) == 1 ? 0 : -errno;
}

static int take(int from) {
    char c, cb[CMSG_SPACE(sizeof(int))] = {0};
    struct iovec io = {&c, 1};
    struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = cb, .msg_controllen = sizeof cb};
    if (recvmsg(from, &m, MSG_DONTWAIT) != 1 || !CMSG_FIRSTHDR(&m)) return -1;
    int fd;
    memcpy(&fd, CMSG_DATA(CMSG_FIRSTHDR(&m)), sizeof fd);
    return fd;
}

// ほかの AF_UNIX のソケットを閉じる (Linux はこれで、うしろの片づけがはじまる)
static void poke(void) {
    close(socket(AF_UNIX, SOCK_STREAM, 0));
}

// ---- random ----
#define N 8
#define Q 24
static struct {
    int fd;       // 閉じていれば -1
    int to;       // これに書けば、その行列に入る
    int listens;  // listen しているもの (行列は、accept されない口のもの)
    int q[Q], n;  // 行列にあるもの
} node[N];
static unsigned seed;
static int roll(int n) {
    seed = seed * 1103515245 + 12345;
    return (seed >> 16) % n;
}

static void make(int i, int round) {
    int sv[2];
    node[i].n = 0;
    node[i].listens = roll(3) == 0;
    if (!node[i].listens) {
        if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv)) exit(99);
        node[i].fd = sv[1];
        node[i].to = sv[0];
        return;
    }
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    socklen_t al = offsetof(struct sockaddr_un, sun_path) + 1 + sprintf(a.sun_path + 1, "unixgc-%d-%d-%d", getpid(), round, i);
    node[i].fd = socket(AF_UNIX, SOCK_STREAM, 0);
    node[i].to = socket(AF_UNIX, SOCK_STREAM, 0);
    if (bind(node[i].fd, (void *)&a, al) || listen(node[i].fd, 4) || connect(node[i].to, (void *)&a, al)) exit(98);
}

// 生きているはずのもの: fd のあるものと、その行列からたどれるもの
static unsigned alive(void) {
    unsigned s = 0, was;
    for (int i = 0; i < N; i++)
        if (node[i].fd >= 0) s |= 1u << i;
    do {
        was = s;
        for (int i = 0; i < N; i++)
            for (int k = 0; k < node[i].n && s >> i & 1; k++) s |= 1u << node[i].q[k];
    } while (s != was);
    return s;
}

static unsigned seen(void) {
    unsigned s = 0;
    for (int i = 0; i < N; i++) {
        struct pollfd p = {node[i].to, POLLIN, 0};
        poll(&p, 1, 0);
        if (!(p.revents & POLLHUP)) s |= 1u << i;
    }
    return s;
}

static int same(unsigned dead) {
    for (int k = 0; k < 400; k++) {
        if (seen() == (alive() & ~dead)) return 1;
        if (k % 20 == 0) poke();
        usleep(k < 20 ? 200 : 10000);
    }
    return 0;
}

static void random_graphs(int rounds) {
    int wrong = 0, collected = 0, refused = 0;
    for (int r = 0; r < rounds && !wrong; r++) {
        seed = r * 7919 + 1;
        for (int i = 0; i < N; i++) make(i, r);
        unsigned dead = 0;  // もう片づいたもの (alive は、行列をたどるだけなので、いちど死んだものは戻らない)
        for (int step = 0; step < 60 && !wrong; step++) {
            int i = roll(N), j = roll(N), op = roll(10);
            if (op < 6) {
                // j を i の行列に
                if (node[j].fd < 0 || dead >> i & 1 || node[i].n == Q) continue;
                int e = give(node[i].to, node[j].fd);
                if (e) refused++;
                else node[i].q[node[i].n++] = j;
            } else if (op < 8) {
                if (node[i].fd < 0) continue;
                close(node[i].fd);
                node[i].fd = -1;
            } else {
                // i の行列のはじめのものを受けとる (閉じたものなら、また持つ)。listen しているものは、つないできた口を受けて閉じる
                if (node[i].fd < 0 || !node[i].n) continue;
                if (node[i].listens) continue;
                int fd = take(node[i].fd), k = node[i].q[0];
                if (fd < 0) {
                    wrong = 1;
                    break;
                }
                memmove(node[i].q, node[i].q + 1, --node[i].n * sizeof(int));
                if (node[k].fd < 0) node[k].fd = fd;
                else close(fd);
            }
            unsigned now = alive();
            if (!same(dead)) {
                printf("     round %d step %d: alive %02x, seen %02x\n", r, step, now & ~dead, seen());
                wrong = 1;
            }
            for (int k = 0; k < N; k++)
                if (!(now >> k & 1) && !(dead >> k & 1)) {
                    dead |= 1u << k;
                    collected++;
                    node[k].n = 0;
                }
        }
        for (int i = 0; i < N; i++) {
            if (node[i].fd >= 0) close(node[i].fd);
            node[i].fd = -1;
        }
        if (!wrong && !same(dead)) {
            printf("     round %d end: seen %02x\n", r, seen());
            wrong = 1;
        }
        for (int i = 0; i < N; i++) close(node[i].to);
    }
    printf("     %d collected\n", collected);
    is("random graphs: what is alive is what a queue or a fd holds", wrong, 0);
    is("  no send was refused", refused, 0);
}

// ---- chain ----
static void chain(const char *what, int n) {
    int p[2], made = 0;
    long t = ms();
    if (pipe(p)) exit(97);
    int held = p[1];
    for (; made < n; made++) {
        int sv[2];
        if (socketpair(AF_UNIX, SOCK_DGRAM, 0, sv)) break;
        int r = give(sv[0], held);
        close(sv[0]);
        if (r) {
            close(sv[1]);
            break;
        }
        close(held);
        held = sv[1];
    }
    is(what, made, n);
    close(held);
    struct pollfd q = {p[0], POLLIN, 0};
    char c;
    is("  the pipe at its end closes", poll(&q, 1, 20000) == 1 && read(p[0], &c, 1) == 0, 1);
    close(p[0]);
    t = ms() - t;
    if (t >= 12000) printf("     %ld ms\n", t);
    is("  without looking at every socket for each close", t < 12000, 1);
}

static void with_a_live_ring(void) {
    int sv[2], p[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv) || pipe(p)) exit(96);
    is("a socket in its own queue, and a pipe", give(sv[0], sv[1]) || give(sv[0], p[1]), 0);
    close(p[1]);
    chain("a chain while that ring is alive", 2500);
    int fd = take(sv[1]);
    is("  the ring is still there", fd >= 0, 1);
    is("  and goes back", give(sv[0], fd), 0);
    close(fd);
    close(sv[1]);
    char c;
    int gone = 0;
    struct pollfd q = {p[0], POLLIN, 0};
    for (int i = 0; i < 100 && !gone; i++) {
        gone = poll(&q, 1, 50) == 1 && read(p[0], &c, 1) == 0;
        if (!gone) poke();
    }
    is("  closed, it is collected with what it holds", gone, 1);
    close(sv[0]);
    close(p[0]);
}

// ---- limit ----
static void limit(void) {
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        int sv[2], n = 0, e = 0;
        struct rlimit l = {50, 50};
        if (setrlimit(RLIMIT_NOFILE, &l) || socketpair(AF_UNIX, SOCK_STREAM, 0, sv)) _exit(90);
        while (n < 60 && !(e = give(sv[0], 0))) n++;
        is("root sends more fds than RLIMIT_NOFILE", n, 60);
        while (n--) close(take(sv[1]));
        if (setresuid(54321, 54321, 54321)) _exit(91);
        for (n = 0; n < 60 && !(e = give(sv[0], 0)); n++) {}
        is("anyone else, one more than RLIMIT_NOFILE", n, 51);
        is("  then ETOOMANYREFS", e, -ETOOMANYREFS);
        is("  a byte without a fd", send(sv[0], "y", 1, MSG_DONTWAIT), 1);
        close(take(sv[1]));
        is("  one more after one is received", give(sv[0], 0), 0);
        is("  and no more", give(sv[0], 0), -ETOOMANYREFS);
        close(sv[1]);
        close(sv[0]);
        if (socketpair(AF_UNIX, SOCK_DGRAM, 0, sv)) _exit(92);
        is("  all of them after the socket closes", give(sv[0], 0), 0);
        fflush(stdout);
        _exit(bad);
    }
    int st;
    waitpid(pid, &st, 0);
    bad = WIFEXITED(st) ? WEXITSTATUS(st) : bad + 1;
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    struct rlimit l = {8192, 8192};
    if (setrlimit(RLIMIT_NOFILE, &l)) perror("setrlimit");
    random_graphs(argc > 1 ? atoi(argv[1]) : 40);
    chain("a chain of sockets in sockets", 3000);
    with_a_live_ring();
    limit();
    printf("unixgc: %d failed\n", bad);
    return bad;
}
