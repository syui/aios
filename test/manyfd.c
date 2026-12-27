// fd の表は、RLIMIT_NOFILE のとおり、fs.nr_open (はじめは 1024 * 1024) まで伸びるか。前は、setrlimit は通るのに、65536 番から先は開けなかった
//   番号   大きい番号への dup2 と F_DUPFD、上限のところの答え
//   待つ   poll は RLIMIT_NOFILE をこえる数なら EINVAL。65536 より多く並べても起きる。select の大きすぎる nfds は、表の大きさまで
//   ほかの人   fd を 30 万こ持つ人が fork して終わっても、閉じても、ほかの人を長く待たせない (大きなロックは、とちゅうでゆずる)
// 1 行に ok NAME か FAIL NAME、おしまいに manyfd: N failed。Linux でも同じ
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/select.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { HIGH = 150000, MANY = 300000 };
static int fails;

static void ck(int ok, const char *what, long got) {
  fails += !ok;
  printf("%s %s (%ld)\n", ok ? "ok" : "FAIL", what, got);
  fflush(stdout);
}
static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}
static long err(long r) { return r < 0 ? -errno : r; }

// 30 ms あとに p に書く子
static pid_t later(int p) {
  pid_t c = fork();
  if (!c) usleep(30000), _exit(write(p, "x", 1) != 1);
  return c;
}

// ほかの人: 大きなロックのいるシステムコールをくりかえして、いちばん長くかかった時間を *worst (us) に
static pid_t other(volatile long *worst) {
  pid_t c = fork();
  if (c) return c;
  for (;;) {
    double t = now();
    int s[2];
    if (pipe(s) == 0) close(s[0]), close(s[1]);
    long us = (now() - t) * 1e6;
    if (us > *worst) *worst = us;
  }
}

int main(void) {
  struct rlimit l;
  getrlimit(RLIMIT_NOFILE, &l);
  if (geteuid() == 0) l.rlim_max = 1024 * 1024;
  l.rlim_cur = l.rlim_max;
  if (setrlimit(RLIMIT_NOFILE, &l)) getrlimit(RLIMIT_NOFILE, &l), l.rlim_cur = l.rlim_max, setrlimit(RLIMIT_NOFILE, &l);
  if (l.rlim_cur < MANY + 100) {
    printf("ok skipped: RLIMIT_NOFILE is %ld at most\nmanyfd: 0 failed\n", (long)l.rlim_cur);
    return 0;
  }
  int p[2];
  if (pipe(p)) return perror("pipe"), 1;

  long r = err(dup2(p[0], HIGH));
  ck(r == HIGH, "dup2 to a high number", r);
  r = err(fcntl(p[0], F_DUPFD, HIGH));
  ck(r == HIGH + 1, "F_DUPFD from there", r);
  ck(err(dup2(p[0], (int)l.rlim_cur)) == -EBADF, "dup2 to the limit", 0);
  ck(err(fcntl(p[0], F_DUPFD, (int)l.rlim_cur)) == -EINVAL, "F_DUPFD from the limit", 0);

  struct pollfd *f = calloc(l.rlim_cur + 1, sizeof *f);
  for (long i = 0; i <= (long)l.rlim_cur; i++) f[i].fd = -1;
  ck(err(poll(f, l.rlim_cur + 1, 0)) == -EINVAL, "poll above the limit", 0);
  ck(err(poll(f, l.rlim_cur, 0)) == 0, "poll at the limit", 0);
  f[MANY - 1] = (struct pollfd){HIGH, POLLIN, 0};
  char c;
  pid_t w = later(p[1]);
  r = err(poll(f, MANY, 3000));
  ck(r == 1 && f[MANY - 1].revents == POLLIN, "poll waits for the last of many", r);
  waitpid(w, 0, 0), r = read(p[0], &c, 1);
  free(f);

  unsigned char *set = calloc(1, INT_MAX / 8 + 1);
  struct timeval tv = {3, 0};
  set[HIGH / 8] = 1 << HIGH % 8;
  w = later(p[1]);
  r = err(syscall(SYS_pselect6, HIGH + 1, set, 0, 0, &(struct timespec){3, 0}, 0));
  ck(r == 1 && set[HIGH / 8] == 1 << HIGH % 8, "select waits for a high number", r);
  waitpid(w, 0, 0);
  r = err(syscall(SYS_pselect6, INT_MAX, set, 0, 0, &(struct timespec){0, 0}, 0));
  ck(r == 1, "select with the largest nfds", r);
  ck(err(select(-1, 0, 0, 0, &tv)) == -EINVAL, "select with -1", 0);
  r = read(p[0], &c, 1);

  // ほかの人の待ち
  volatile long *worst = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  pid_t o = other(worst);
  usleep(100000);
  long best[3] = {LONG_MAX, LONG_MAX, LONG_MAX};
  for (int k = 0; k < 3; k++) {
    long at[3];
    *worst = 0;
    int n = 3;
    while (n < MANY && dup2(p[0], n + (n >= p[0]) + (n >= p[1] - 1)) >= 0) n++;
    at[0] = *worst, *worst = 0;
    if (k == 0) ck(n == MANY, "fill the table", n);
    pid_t d = fork();
    if (!d) _exit(0);
    waitpid(d, 0, 0), usleep(50000);
    at[1] = *worst, *worst = 0;
    int hi = p[0] > p[1] ? p[0] : p[1];
    syscall(SYS_close_range, hi + 1, ~0U, 0), usleep(50000);
    at[2] = *worst;
    for (int i = 0; i < 3; i++) best[i] = at[i] < best[i] ? at[i] : best[i];
  }
  kill(o, SIGKILL), waitpid(o, 0, 0);
  ck(best[0] < 100000, "the others wait while the table grows (us)", best[0]);
  ck(best[1] < 100000, "while it is copied by fork and dropped (us)", best[1]);
  ck(best[2] < 100000, "while it is closed (us)", best[2]);
  printf("manyfd: %d failed\n", fails);
  return fails > 0;
}
