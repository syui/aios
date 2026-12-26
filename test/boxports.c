// 外へのポートは、この機械のものみなで分けて使う: 1 つの箱 (分けた NET。gate.rs) が、開けるだけつないでも、この機械とほかの箱は外へ
// つなげる。aios だけのもの (setsockopt の SOL_AIOS)。つなぐ先は、だれもいない LAN の番地なので、外へは何も出ない。
// eth0 に IPv4 の番地がなければ何もしない
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <net/if.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define SOL_AIOS 0xa105
#define GATE_OUT 2
#define PART 7058 // (60999 - 32768 + 1) / 4

struct rule { unsigned kind, addr; unsigned short port, inner; unsigned char prefix, pad[3]; };

static int fails;
static unsigned lan; // だれもいない番地 (host の順)

static void ck(int ok, const char *what, double got) {
  fails += !ok;
  printf("%s %s (%.0f)\n", ok ? "ok  " : "FAIL", what, got);
}

static double ms(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

// 外へつなぎはじめる: fd か -errno
static int out(int type, unsigned addr) {
  int s = socket(AF_INET, type | SOCK_NONBLOCK, 0);
  struct sockaddr_in d = {.sin_family = AF_INET, .sin_port = htons(80), .sin_addr.s_addr = htonl(addr)};
  int bad = s < 0 || (connect(s, (void *)&d, sizeof d) && errno != EINPROGRESS) || (type == SOCK_DGRAM && send(s, "x", 1, 0) != 1);
  int e = errno;
  if (bad && s >= 0) close(s);
  return bad ? -e : s;
}

// 箱を 1 つ: type のものを開けるだけ開いて (多くても PART の 2 倍)、数を say に。go が閉じるまで持っている
static pid_t box(int outside, int type, int again, int say, int go) {
  pid_t c = fork();
  if (c) return c;
  if (unshare(CLONE_NEWUSER | CLONE_NEWNET)) _exit(2);
  struct ifreq q = {.ifr_name = "lo", .ifr_flags = IFF_UP};
  int l = socket(AF_INET, SOCK_DGRAM, 0);
  struct rule r = {.kind = 2, .addr = lan & 0xffffff00, .prefix = 24};
  if (ioctl(l, SIOCSIFFLAGS, &q) || setsockopt(outside, SOL_AIOS, GATE_OUT, &r, sizeof r)) _exit(3);
  close(l);
  int n = 0;
  static int fd[PART * 2];
  for (int k = 0; k <= again; k++) {
    for (int i = 0; i < n; i++) close(fd[i]);
    for (n = 0; n < PART * 2 && (fd[n] = out(type, lan)) >= 0;) n++;
    if (n < PART * 2 && fd[n] != -EADDRNOTAVAIL) n = fd[n];
  }
  if (write(say, &n, sizeof n) != sizeof n) _exit(4);
  char x;
  _exit(read(go, &x, 1) != 0);
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  struct rlimit l = {65536, 65536};
  if (setrlimit(RLIMIT_NOFILE, &l)) { // root でなければ、上げられるところまで
    getrlimit(RLIMIT_NOFILE, &l);
    l.rlim_cur = l.rlim_max;
    setrlimit(RLIMIT_NOFILE, &l);
  }
  int s = socket(AF_INET, SOCK_STREAM, 0);
  struct ifreq q = {.ifr_name = "eth0"};
  if (ioctl(s, SIOCGIFADDR, &q) || l.rlim_cur < PART * 2 + 100) {
    printf("boxports: skipped (no address on eth0, or too few descriptors)\n");
    return 0;
  }
  lan = (ntohl(((struct sockaddr_in *)&q.ifr_addr)->sin_addr.s_addr) & 0xffffff00) | 213;
  int n = 0, say[2], go[2];
  if (access("/proc/bkl", F_OK)) {
    printf("boxports: skipped (not aios)\n");
    return 0;
  }
  if (pipe(say) || pipe(go)) return 2;
  pid_t b[4];
  for (int i = 0; i < 4; i++) {
    double t = ms();
    b[i] = box(s, i == 3 ? SOCK_DGRAM : SOCK_STREAM, i == 0, say[1], go[0]);
    n = 0;
    ck(read(say[0], &n, sizeof n) == sizeof n && n == PART, i == 0 ? "a box, twice: a quarter of the ports" : i == 3 ? "UDP: a quarter too" : "another box: as many", n);
    ck((t = ms() - t) < 20000, "  ms", t);
  }
  int k = out(SOCK_STREAM, lan);
  ck(k >= 0, "outside: a TCP connection still finds a port", k);
  k = out(SOCK_DGRAM, lan);
  ck(k >= 0, "outside: UDP too", k);
  close(go[1]);
  close(go[0]);
  for (int i = 0; i < 4; i++) {
    kill(b[i], SIGKILL);
    waitpid(b[i], 0, 0);
  }
  pid_t c = box(s, SOCK_STREAM, 0, say[1], go[0]);
  n = 0;
  ck(read(say[0], &n, sizeof n) == sizeof n && n == PART, "after they are gone, a new box: a quarter again", n);
  kill(c, SIGKILL);
  waitpid(c, 0, 0);
  printf("boxports: %d failed\n", fails);
  return fails != 0;
}
