// UDP の recv で眠っているものが、同じマシンの中から届いたもので起きるか。いろいろな bind (なし、0.0.0.0、127.0.0.1、::) の
// 受けるほうが眠ってから、50 ms あとに送る。起きなければ SO_RCVTIMEO (1 秒) で EAGAIN になる。エラー (だれもいない
// ポートからの ECONNREFUSED) でも起きるか
#include <arpa/inet.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int failed;

static void ok(int c, const char *what, int n, double ms) {
  printf("%s %s (recv %d, %.1f ms)\n", c ? "ok  " : "FAIL", what, n, ms);
  failed += !c;
}
static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}
static int sock(int af, const char *ip, int port) {
  int s = socket(af, SOCK_DGRAM, 0);
  struct timeval tv = {1, 0};
  setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
  if (ip && af == AF_INET) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(af, ip, &a.sin_addr);
    if (bind(s, (void *)&a, sizeof a)) perror("bind"), exit(1);
  } else if (ip) {
    struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
    inet_pton(af, ip, &a.sin6_addr);
    if (bind(s, (void *)&a, sizeof a)) perror("bind"), exit(1);
  }
  return s;
}
static void to4(struct sockaddr_in *a, int port) {
  memset(a, 0, sizeof *a);
  a->sin_family = AF_INET;
  a->sin_port = htons(port);
  a->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
}

// s で眠り、子が 50 ms あとに s へ送る
static void wakes(int s, const char *what) {
  struct sockaddr_in6 me;
  socklen_t l = sizeof me;
  getsockname(s, (void *)&me, &l);
  struct sockaddr_in a;
  to4(&a, ntohs(me.sin6_port));
  pid_t pid = fork();
  if (!pid) {
    int c = socket(AF_INET, SOCK_DGRAM, 0);
    usleep(50000);
    sendto(c, "hello", 5, 0, (void *)&a, sizeof a);
    _exit(0);
  }
  char b[64];
  double t = now();
  int n = recv(s, b, sizeof b, 0);
  t = now() - t;
  ok(n == 5 && t < 500, what, n, t);
  waitpid(pid, 0, 0);
  close(s);
}

int main(void) {
  setvbuf(stdout, 0, _IONBF, 0);
  wakes(sock(AF_INET, "127.0.0.1", 0), "bound to 127.0.0.1");
  wakes(sock(AF_INET, "0.0.0.0", 0), "bound to 0.0.0.0");
  wakes(sock(AF_INET6, "::", 0), "bound to ::");

  // つないだ客 (bind しない、0.0.0.0 に bind): 答えは 50 ms あとに
  int srv = sock(AF_INET, "127.0.0.1", 0);
  struct sockaddr_in a, from;
  socklen_t l = sizeof a;
  getsockname(srv, (void *)&a, &l);
  pid_t pid = fork();
  if (!pid) {
    char b[64];
    for (int i = 0; i < 2; i++) {
      l = sizeof from;
      int n = recvfrom(srv, b, sizeof b, 0, (void *)&from, &l);
      usleep(50000);
      if (n > 0) sendto(srv, b, n, 0, (void *)&from, l);
    }
    _exit(0);
  }
  for (int bound = 0; bound < 2; bound++) {
    int c = sock(AF_INET, bound ? "0.0.0.0" : 0, 0);
    connect(c, (void *)&a, sizeof a);
    char b[64] = "ask";
    double t = now();
    send(c, b, 3, 0);
    int n = recv(c, b, sizeof b, 0);
    t = now() - t;
    ok(n == 3 && t < 500, bound ? "connected, bound to 0.0.0.0" : "connected, not bound", n, t);
    close(c);
  }
  waitpid(pid, 0, 0);

  // だれもいないポート: 眠っている recv が ECONNREFUSED で起きる (送るのは子)
  close(srv);
  int c = sock(AF_INET, "0.0.0.0", 0);
  connect(c, (void *)&a, sizeof a);
  pid = fork();
  if (!pid) {
    usleep(50000);
    send(c, "x", 1, 0);
    _exit(0);
  }
  char b[8];
  double t = now();
  int n = recv(c, b, sizeof b, 0), e = errno;
  t = now() - t;
  ok(n < 0 && e == ECONNREFUSED && t < 500, "an error wakes it too", n, t);
  waitpid(pid, 0, 0);
  printf("udpwake: %d failed\n", failed);
  return failed;
}
