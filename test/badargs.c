// ふつうの人 (root なら uid 1000 になる) の、とほうもない大きさの iov と、許しのない init_module / finit_module:
//   大きさの合計が 1.5 GiB の iov (ほんとうのメモリは 1 ページ) を、いろいろな口に渡しても、カーネルが先にその大きさを
//   確保しないか (しても落ちないか)。netlink とデータグラムは EMSGSIZE、ほかは落ちないこと
//   finit_module は、許しがなければ、ファイルを読む (眠る) 前に EPERM
// Linux と同じ答え。失敗した数を返す
// gcc -O2 -static -pthread -o badargs test/badargs.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <unistd.h>

#define BIG 0x60000000ul

static int bad;
static void is(const char *what, long got, long want) {
    int e = errno;      // 引数で受けない: 呼び出しと errno のどちらを先に読むかは、コンパイラしだい (x86_64 の gcc は errno が先)
    // want: 負なら -errno、BIG なら、落ちなければよい (Linux は、写っているところまで運ぶ。aios は、1 つの iov の途中で
    // 写っていないところに当たると、そのひとまとまりを運ばないで EFAULT)
    long r = got < 0 ? -e : got;
    int ok = want == (long)BIG ? r >= 0 || r == -EFAULT : r == want;
    printf("%s %s: %ld%s%s\n", ok ? "ok  " : "FAIL", what, r, r < 0 ? " " : "", r < 0 ? strerror(-r) : "");
    bad += !ok;
}
#define T(what, want, call) (errno = 0, is(what, (call), want))

static void late(int s) {
    static const char m[] = "FAIL still waiting after 20 s\n";
    (void)!write(1, m, sizeof m - 1);
    _exit(1);
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (geteuid() == 0 && (setgroups(0, 0) || setgid(1000) || setuid(1000))) return 2;
    signal(SIGALRM, late), signal(SIGPIPE, SIG_IGN);
    alarm(20);

    // ---- 許しのないモジュール ----
    int p[2], q[2];
    (void)!pipe(p);
    T("finit_module on an empty pipe", -EPERM, syscall(SYS_finit_module, p[0], "", 0));
    T("finit_module on a bad fd", -EPERM, syscall(SYS_finit_module, -1, "", 0));
    T("init_module with a bad pointer", -EPERM, syscall(SYS_init_module, 8, BIG, ""));

    // ---- 大きな iov: 同じページを 1 GiB の終わりまで指す (ほかは写っていない) ----
    // 上のほうに置くと、終わりがアドレスの上限をこえて EFAULT になる
    char *m = mmap((void *)0x100000000ul, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    memset(m, 1, 4096);
    // 1 つで BIG、いくつもに分けて BIG (おなじ 1 ページを 1000 個と、残り)
    static struct iovec many[1024];
    for (int i = 0; i < 1023; i++) many[i] = (struct iovec){m, 4096};
    many[1023] = (struct iovec){m, BIG - 1023 * 4096ul};
    struct iovec one = {m, BIG};
    for (int k = 0; k < 2; k++) {
        struct msghdr h = {.msg_iov = k ? many : &one, .msg_iovlen = k ? 1024 : 1};
        printf("-- %s\n", k ? "1024 pieces" : "one piece");
        for (int proto = 0; proto <= 16; proto++) {
            int s = socket(AF_NETLINK, SOCK_RAW | SOCK_NONBLOCK, proto);
            if (s < 0) continue;
            char w[64];
            snprintf(w, sizeof w, "sendmsg on netlink %d", proto);
            T(w, -EMSGSIZE, sendmsg(s, &h, MSG_DONTWAIT));
            snprintf(w, sizeof w, "recvmsg on netlink %d", proto);
            T(w, -EAGAIN, recvmsg(s, &h, MSG_DONTWAIT));
            close(s);
        }
        for (int t = 0; t < 2; t++) {
            int ty = t ? SOCK_SEQPACKET : SOCK_DGRAM;
            socketpair(AF_UNIX, ty | SOCK_NONBLOCK, 0, q);
            T("sendmsg on a unix datagram", -EMSGSIZE, sendmsg(q[0], &h, MSG_DONTWAIT));
            T("writev on it", -EMSGSIZE, writev(q[0], h.msg_iov, h.msg_iovlen));
            T("recvmsg on it", -EAGAIN, recvmsg(q[1], &h, MSG_DONTWAIT));
            (void)!write(q[0], "0123456789", 10);
            T("recvmsg of 10 bytes", 10, recvmsg(q[1], &h, MSG_DONTWAIT));
            close(q[0]), close(q[1]);
        }
        int u = socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0);
        struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(9), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
        struct msghdr to = h;
        to.msg_name = &a, to.msg_namelen = sizeof a;
        T("sendmsg on UDP", -EMSGSIZE, sendmsg(u, &to, MSG_DONTWAIT));
        close(u);
        socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, q);
        T("recvmsg on an empty unix stream", -EAGAIN, recvmsg(q[1], &h, MSG_DONTWAIT));
        (void)!write(q[0], "0123456789", 10);
        T("readv of 10 bytes", 10, readv(q[1], h.msg_iov, h.msg_iovlen));
        close(q[0]), close(q[1]);
        (void)!pipe2(q, O_NONBLOCK);
        T("readv on an empty pipe", -EAGAIN, readv(q[0], h.msg_iov, h.msg_iovlen));
        close(q[0]), close(q[1]);
        int e = eventfd(1, EFD_NONBLOCK), z = open("/dev/zero", O_RDWR), n = open("/dev/null", O_RDWR);
        T("readv on an eventfd", 8, readv(e, h.msg_iov, h.msg_iovlen));
        T("writev on /dev/null", (long)BIG, writev(n, h.msg_iov, h.msg_iovlen));
        T("readv on /dev/zero", (long)BIG, readv(z, h.msg_iov, h.msg_iovlen));
        close(e), close(z), close(n);
        char f[] = "./badargsXXXXXX";
        int fd = mkstemp(f);
        unlink(f);
        T("writev on a file", (long)BIG, writev(fd, h.msg_iov, h.msg_iovlen));
        long len = lseek(fd, 0, SEEK_END);
        T("preadv on it", (long)BIG, preadv(fd, h.msg_iov, h.msg_iovlen, 0));
        printf("     (%ld bytes written)\n", len);
        close(fd);
    }
    printf("badargs: %d failed\n", bad);
    return bad != 0;
}
