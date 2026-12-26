// 閉じたつながりの TIME_WAIT がたまらないか (inet.rs の WAITS): 同じ組 (番地とポート) のものは 1 つで、全部は
// net.ipv4.tcp_max_tw_buckets まで (こえた分は、残らずに終わる)。Linux と同じ。root で (sysctl を変えて、もどす)。
// 同じ相手へ続けてつなぐと、つぎつぎに先のポートから (Linux の table_perturb): でたらめに選ぶと、閉じたばかりのポートをまた引いて、
// 同じ組になる
#include <arpa/inet.h>
#include <fcntl.h>
#include <net/if.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <unistd.h>

#define MAX "/proc/sys/net/ipv4/tcp_max_tw_buckets"

static int fails, srv;
static struct sockaddr_in at;
// once(0) が使ったポートと、その数
static unsigned char seen[65536];
static int ports;

static void ck(int ok, const char *what, long got) {
  fails += !ok;
  printf("%s %s (%ld)\n", ok ? "ok  " : "FAIL", what, got);
}

static long knob(long set) {
  char b[32] = {0};
  int d = open(MAX, set ? O_WRONLY : O_RDONLY);
  if (d < 0) return -1;
  if (set) snprintf(b, sizeof b, "%ld", set);
  long r = set ? write(d, b, strlen(b)) : read(d, b, 31);
  close(d);
  return r <= 0 ? -1 : set ? set : atol(b);
}

// 自分の口の TIME_WAIT の数 (peer が 0 でなければ、その相手のポートのもの)
static int waits(int peer) {
  FILE *f = fopen("/proc/net/tcp", "r");
  char l[400];
  unsigned lp, rp, st;
  int n = 0;
  while (f && fgets(l, sizeof l, f))
    if (sscanf(l, " %*d: %*x:%x %*x:%x %x", &lp, &rp, &st) == 3 && st == 6 && lp == ntohs(at.sin_port) && (!peer || (int)rp == peer)) n++;
  if (f) fclose(f);
  return n;
}

// つないで、受けた側から閉じる。from は自分のポート (0 ならどれでも)
static int once(int from) {
  int s = socket(AF_INET, SOCK_STREAM, 0), one = 1;
  if (from) {
    struct sockaddr_in a = at;
    a.sin_port = htons(from);
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    if (bind(s, (void *)&a, sizeof a)) { perror("bind"); close(s); return 0; }
  }
  if (connect(s, (void *)&at, sizeof at)) { perror("connect"); close(s); return 0; }
  struct sockaddr_in me = {0};
  socklen_t n = sizeof me;
  getsockname(s, (void *)&me, &n);
  ports += !seen[ntohs(me.sin_port)]++;
  int c = accept(srv, 0, 0);
  char x;
  close(c);
  int r = read(s, &x, 1);
  close(s);
  return c >= 0 && r == 0;
}

// 受ける口を作る
static int door(void) {
  srv = socket(AF_INET, SOCK_STREAM, 0);
  struct ifreq q = {.ifr_name = "lo", .ifr_flags = IFF_UP | IFF_RUNNING};
  ioctl(srv, SIOCSIFFLAGS, &q); // 小さな VM では、まだ上がっていない
  at = (struct sockaddr_in){.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
  socklen_t n = sizeof at;
  return bind(srv, (void *)&at, n) || listen(srv, 100) || getsockname(srv, (void *)&at, &n);
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  // ほかの口の TIME_WAIT で、下の 50 の枠をうめておく (前に動いたテストのものがあってもなくても、同じになるように)
  if (door()) return 2;
  for (int i = 0; i < 80; i++) once(0);
  close(srv);
  if (door()) return 2;
  long was = knob(0);
  ck(was >= 1024, "tcp_max_tw_buckets", was);
  int port = 21000 + getpid() % 5000, ok = 0;
  for (int i = 0; i < 30; i++) ok += once(port);
  ck(ok == 30, "the same port again and again: every connection", ok);
  ck(waits(port) == 1, "  and one TIME_WAIT", waits(port));
  if (knob(50) < 0) {
    printf("timewait: cannot set the limit\n");
    return 1;
  }
  ok = 0;
  for (int i = 0; i < 300; i++) ok += once(0);
  int w = waits(0);
  knob(was);
  ck(ok == 300, "a limit of 50: every connection", ok);
  ck(w >= 1 && w <= 51, "  and no more than 50 TIME_WAIT", w);
  ck(knob(0) == was, "the limit is back", knob(0));
  memset(seen, 0, sizeof seen);
  ports = 0;
  for (int i = ok = 0; i < 300; i++) ok += once(0);
  w = waits(0);
  ck(ports == 300, "every one from another port", ports);
  ck(ok == 300 && w >= 300, "with the old limit: they stay", w);
  printf("timewait: %d failed\n", fails);
  return fails != 0;
}
