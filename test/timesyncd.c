// timesyncd (user/src/bin/timesyncd.rs) を、にせの NTP のサーバー (127.0.0.1:123) で試す。root で (時計を変えて、もどす)。
//   timesyncd [PROGRAM]   PROGRAM は試すもの (なければ /usr/bin/timesyncd)
// -q: 正しい答え、ほかのものへの答え (乱数がちがう。読みとばす)、断り (stratum 0)、合っていないサーバー、答えない
// 合わせる: 1 時間のずれはすぐ、0.1 秒のずれは少しずつ。STA_UNSYNC がなくなり、nobody で CAP_SYS_TIME だけになる
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <fcntl.h>
#include <math.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/timex.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { GOOD, FORGED, KOD, UNSYNC, SILENT };
// ahead は 127.0.0.1 の、ahead2 は 127.0.0.2 のサーバーの時計の進み
static volatile struct { int how; double ahead, ahead2, base; } *sh;
static int failed;
static const char *prog = "/usr/bin/timesyncd";

static void ok(int c, const char *what, const char *more) {
  printf("%s %s%s%s\n", c ? "ok  " : "FAIL", what, more[0] ? ": " : "", more);
  failed += !c;
}
static double clk(int c) {
  struct timespec t;
  clock_gettime(c, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}
// 壁の時計と、起動からの時計の差 (壁の時計が動けば変わる)
static double gap(void) { return clk(CLOCK_REALTIME) - clk(CLOCK_MONOTONIC); }

static void put(unsigned char *p, double t) {
  unsigned s = htonl((unsigned)((long long)t + 2208988800LL)), f = htonl((unsigned)((t - floor(t)) * 4294967296.0));
  memcpy(p, &s, 4);
  memcpy(p + 4, &f, 4);
}

static void server(int second) {
  prctl(PR_SET_PDEATHSIG, SIGKILL);
  int s = socket(AF_INET, SOCK_DGRAM, 0);
  struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(123), .sin_addr.s_addr = htonl(INADDR_LOOPBACK + second)};
  if (bind(s, (void *)&a, sizeof a)) { perror("bind port 123"); _exit(1); }
  for (;;) {
    unsigned char q[512], r[48] = {0};
    struct sockaddr_in from;
    socklen_t l = sizeof from;
    if (recvfrom(s, q, sizeof q, 0, (void *)&from, &l) < 48 || sh->how == SILENT) continue;
    double t = clk(CLOCK_MONOTONIC) + sh->base + (second ? sh->ahead2 : sh->ahead);
    r[0] = (sh->how == UNSYNC ? 3 << 6 : 0) | 4 << 3 | 4;
    r[1] = sh->how == KOD ? 0 : 2;
    if (sh->how == KOD) memcpy(r + 12, "RATE", 4);
    memcpy(r + 24, q + 40, 8);
    put(r + 32, t);
    put(r + 40, t);
    if (sh->how == FORGED) { // 先に、乱数のちがう 1 日先の答えを
      unsigned char w[48];
      memcpy(w, r, 48);
      w[24] ^= 1;
      put(w + 32, t + 86400);
      put(w + 40, t + 86400);
      sendto(s, w, 48, 0, (void *)&from, l);
    }
    sendto(s, r, 48, 0, (void *)&from, l);
  }
}

static pid_t start(int once, int two, int *fd) {
  int p[2];
  pipe(p);
  pid_t pid = fork();
  if (!pid) {
    dup2(p[1], 1);
    dup2(p[1], 2);
    close(p[0]);
    close(p[1]);
    if (once) execl(prog, "timesyncd", "-q", "127.0.0.1", (char *)0);
    execl(prog, "timesyncd", "127.0.0.1", two ? "127.0.0.2" : (char *)0, (char *)0);
    _exit(127);
  }
  close(p[1]);
  *fd = p[0];
  return pid;
}

// want: 出すことば。なければ、ずれが ahead か (0.05 秒まで)
static void once(int how, double ahead, int code, const char *want, const char *what) {
  char b[512] = "";
  int fd, st, n, at = 0;
  sh->how = how;
  sh->ahead = ahead;
  pid_t pid = start(1, 0, &fd);
  while (at < 511 && (n = read(fd, b + at, 511 - at)) > 0) at += n;
  b[at] = 0;
  close(fd);
  waitpid(pid, &st, 0);
  b[strcspn(b, "\n")] = 0;
  const char *off = strstr(b, "off by ");
  ok(WIFEXITED(st) && WEXITSTATUS(st) == code && (want ? !!strstr(b, want) : off && fabs(atof(off + 7) - ahead) < 0.05), what, b);
}

static int field(pid_t pid, const char *name, char *out) {
  char p[64], l[256];
  snprintf(p, sizeof p, "/proc/%d/status", pid);
  FILE *f = fopen(p, "r");
  int got = 0;
  while (f && fgets(l, sizeof l, f))
    if (!strncmp(l, name, strlen(name))) got = sscanf(l + strlen(name), " %63s", out);
  if (f) fclose(f);
  return got == 1;
}

int main(int c, char **v) {
  setvbuf(stdout, 0, _IONBF, 0);
  if (c > 1) prog = v[1];
  if (geteuid()) { puts("timesyncd: needs root"); return 1; }
  sh = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  double was = gap();
  sh->base = was;
  // 動いている timesyncd.service は、本物の時刻にもどすので、終わるまで止めておく
  int had = !system("systemctl is-active timesyncd >/dev/null 2>&1 && systemctl stop timesyncd >/dev/null 2>&1");
  pid_t srv = fork();
  if (!srv) server(0);
  pid_t srv2 = fork();
  if (!srv2) server(1);
  usleep(200000);
  once(GOOD, 100, 0, 0, "-q: 100 s ahead");
  once(FORGED, -5, 0, 0, "-q: an answer to something else is skipped");
  once(KOD, 0, 1, "told to go away (RATE)", "-q: told to go away");
  once(UNSYNC, 0, 1, "its clock is not right itself", "-q: a server that is not in sync");
  once(SILENT, 0, 1, "no answer", "-q: no answer");
  ok(fabs(gap() - was) < 0.01, "-q does not touch the clock", "");

  char b[128], more[128];
  int fd;
  struct timex t = {0};
  sh->how = GOOD;
  sh->ahead = 3600;
  pid_t pid = start(0, 0, &fd);
  for (int i = 0; i < 50 && gap() - was < 3599; i++) usleep(100000);
  usleep(200000);
  snprintf(more, sizeof more, "moved by %.3f s", gap() - was);
  ok(fabs(gap() - was - 3600) < 0.05, "1 hour: at once", more);
  int state = adjtimex(&t);
  snprintf(more, sizeof more, "state %d, status %#x, maxerror %ld", state, t.status, (long)t.maxerror);
  ok(state == TIME_OK && !(t.status & STA_UNSYNC) && t.maxerror < 100000, "the kernel knows it is in sync", more);
  ok(field(pid, "Uid:", b) && !strcmp(b, "65534"), "runs as nobody", b);
  ok(field(pid, "CapEff:", b) && strtoull(b, 0, 16) == 1ull << 25, "only CAP_SYS_TIME", b);
  kill(pid, SIGTERM);
  int st;
  waitpid(pid, &st, 0);
  close(fd);
  struct stat s;
  ok(WIFEXITED(st) && !WEXITSTATUS(st) && !stat("/var/lib/systemd/timesync/clock", &s) && labs(s.st_mtime - time(0)) < 3, "the time is kept in a file at the end", "");

  // 時計が、残した時刻より前なら、サーバーが答えなくても、そこまで進む
  struct timespec back = {time(0) - 100000, 0};
  clock_settime(CLOCK_REALTIME, &back);
  sh->how = SILENT;
  pid = start(0, 0, &fd);
  usleep(500000);
  snprintf(more, sizeof more, "%.1f s from it", (double)(time(0) - s.st_mtime));
  ok(labs(time(0) - s.st_mtime) < 4, "without a server: not before the time kept", more);
  kill(pid, SIGTERM);
  waitpid(pid, &st, 0);
  close(fd);

  // 小さいずれ: 飛ばず、少しずつ (1 秒に 500 us)
  sh->how = GOOD;
  sh->ahead = gap() - was + 0.1;
  double g = gap();
  pid = start(0, 0, &fd);
  usleep(3500000);
  double d = gap() - g;
  snprintf(more, sizeof more, "%.0f us in 3.5 s", d * 1e6);
  ok(d > 0.0005 && d < 0.004, "0.1 s: little by little", more);
  kill(pid, SIGTERM);
  waitpid(pid, &st, 0);
  close(fd);

  // 1 日より大きく動かすのは、もう 1 つのサーバーも同じ時刻を言うときだけ (はじめのサーバーがおかしくても動かない)
  g = gap();
  sh->ahead = g - was + 10 * 86400;
  sh->ahead2 = g - was;
  pid = start(0, 1, &fd);
  usleep(2500000);
  d = gap() - g;
  snprintf(more, sizeof more, "moved by %.3f s", d);
  ok(fabs(d) < 0.1, "10 days ahead, and the other server does not agree: not moved", more);
  sh->ahead2 = sh->ahead + 1;
  for (int i = 0; i < 100 && gap() - g < 86400; i++) usleep(100000);
  usleep(200000);
  d = gap() - g;
  snprintf(more, sizeof more, "moved by %.3f s", d);
  ok(fabs(d - 10 * 86400) < 1.1, "10 days ahead, and the other server agrees: moved", more);
  kill(pid, SIGTERM);
  waitpid(pid, &st, 0);
  close(fd);

  // もどす
  double w = clk(CLOCK_MONOTONIC) + was;
  struct timespec now = {(time_t)w, (long)((w - floor(w)) * 1e9)};
  clock_settime(CLOCK_REALTIME, &now);
  utimensat(AT_FDCWD, "/var/lib/systemd/timesync/clock", 0, 0);
  kill(srv, SIGKILL);
  kill(srv2, SIGKILL);
  if (had) system("systemctl start timesyncd >/dev/null 2>&1");
  printf("timesyncd: %d failed\n", failed);
  return failed;
}
