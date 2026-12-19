// 答えない相手と、RST を返す相手への TCP (test/tcpdead.py が外の相手をする)。場合ごとの子がいっしょに動き、1 行ずつ出す
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static char out[512];
static struct timespec t0;

static void say(const char *f, ...) {
  va_list a;
  size_t n = strlen(out);
  va_start(a, f), vsnprintf(out + n, sizeof out - n, f, a), va_end(a);
}

static double secs(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec - t0.tv_sec + (t.tv_nsec - t0.tv_nsec) / 1e9;
}

static const char *err(void) {
  switch (errno) {
  case ETIMEDOUT: return "ETIMEDOUT";
  case ECONNREFUSED: return "ECONNREFUSED";
  case ECONNRESET: return "ECONNRESET";
  case EINPROGRESS: return "EINPROGRESS";
  case EPIPE: return "EPIPE";
  case EAGAIN: return "EAGAIN";
  case 0: return "0";
  }
  return strerror(errno);
}

static void opt(int fd, int level, int name, int v) { setsockopt(fd, level, name, &v, sizeof v); }

static int dial(int fd, int port) {
  struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port), .sin_addr.s_addr = inet_addr("10.0.9.1")};
  return connect(fd, (void *)&a, sizeof a);
}

static void so_error(int fd) {
  socklen_t l = sizeof errno;
  int e = 0;
  getsockopt(fd, SOL_SOCKET, SO_ERROR, &e, &l);
  errno = e;
  say(" SO_ERROR=%s", err());
}

static void rd(int fd) {
  char b[16];
  int n = read(fd, b, sizeof b);
  if (n < 0) say(" read=%s", err()); else say(" read=%d", n);
}

static void wr(int fd) {
  int n = write(fd, "x", 1);
  if (n < 0) say(" write=%s", err()); else say(" write=%d", n);
}

static void ready(int fd) {
  struct pollfd p = {fd, POLLIN | POLLOUT | POLLRDHUP, 0};
  poll(&p, 1, 0);
  say(" poll=%x", p.revents);
}

// つなぐ: cnt は TCP_SYNCNT、user は TCP_USER_TIMEOUT (ms)、snd は SO_SNDTIMEO (ms)。0 は既定
static void syn(int fd, int port, int cnt, int user, int snd) {
  struct timeval tv = {snd / 1000, snd % 1000 * 1000};
  if (cnt) opt(fd, IPPROTO_TCP, TCP_SYNCNT, cnt);
  if (user) opt(fd, IPPROTO_TCP, TCP_USER_TIMEOUT, user);
  if (snd) setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
  int r = dial(fd, port);
  say(" connect=%s after %.1f s", r ? err() : "ok", secs());
}

static void nonblock(int fd, int port) {
  opt(fd, IPPROTO_TCP, TCP_SYNCNT, 1);
  fcntl(fd, F_SETFL, O_NONBLOCK);
  say(" connect=%s", dial(fd, port) ? err() : "ok");
  struct pollfd p = {fd, POLLOUT, 0};
  int n = poll(&p, 1, 20000);
  say(" poll=%d %x after %.1f s", n, p.revents, secs());
  so_error(fd), so_error(fd);
}

static void quit(int fd, int port) {
  fcntl(fd, F_SETFL, O_NONBLOCK);
  say(" connect=%s", dial(fd, port) ? err() : "ok");
  usleep(500000);
  close(fd);
}

// つながってから、相手に 1 文字でしてほしいことを言う
static void ask(int fd, int port, char c) {
  if (dial(fd, port)) say(" connect=%s", err());
  write(fd, &c, 1);
}

static void quiet(int fd, int port) {
  opt(fd, IPPROTO_TCP, TCP_USER_TIMEOUT, 3000);
  ask(fd, port, 'Q');
  rd(fd);
  say(" after %.1f s", secs());
  ready(fd), so_error(fd), rd(fd), wr(fd);
}

static void reset(int fd, int port) { ask(fd, port, 'R'), rd(fd), ready(fd), so_error(fd), rd(fd), wr(fd); }
static void data_reset(int fd, int port) { ask(fd, port, 'D'), sleep(1), ready(fd), rd(fd), rd(fd), rd(fd); }
static void fin_reset(int fd, int port) { ask(fd, port, 'F'), sleep(2), ready(fd), rd(fd), so_error(fd), rd(fd), wr(fd); }
static void orphan(int fd, int port) { ask(fd, port, 'Q'), close(fd); }
static void orphan_user(int fd, int port) { opt(fd, IPPROTO_TCP, TCP_USER_TIMEOUT, 2000), orphan(fd, port); }
static void half(int fd, int port) { ask(fd, port, 'H'), sleep(1), close(fd); }

int main(void) {
  signal(SIGPIPE, SIG_IGN);
  setvbuf(stdout, 0, _IONBF, 0);
  printf("tcpdead: ready\n");
#define CASE(name, call) \
  if (!fork()) { \
    int fd = socket(AF_INET, SOCK_STREAM, 0); \
    clock_gettime(CLOCK_MONOTONIC, &t0); \
    say("case %s:", name); \
    call; \
    say("\n"); \
    write(1, out, strlen(out)); \
    _exit(0); \
  }
  CASE("syn syncnt 1", syn(fd, 8001, 1, 0, 0))
  CASE("syn syncnt 3", syn(fd, 8003, 3, 0, 0))
  CASE("syn", syn(fd, 8006, 0, 0, 0))
  CASE("syn user timeout", syn(fd, 8025, 0, 2500, 0))
  CASE("syn send timeout", syn(fd, 8012, 0, 0, 2500))
  CASE("syn nonblock", nonblock(fd, 8010))
  CASE("syn closed", quit(fd, 8020))
  CASE("quiet", quiet(fd, 9001))
  CASE("reset", reset(fd, 9002))
  CASE("data then reset", data_reset(fd, 9003))
  CASE("fin then reset", fin_reset(fd, 9004))
  CASE("orphan", orphan(fd, 9005))
  CASE("orphan user timeout", orphan_user(fd, 9007))
  CASE("half closed", half(fd, 9006))
  while (wait(0) > 0);
  printf("tcpdead: done\n");
}
