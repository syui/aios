// wakehere.c: 同じ CPU で眠っている人を起こしたら、起こした人が計算をつづけても、すぐ順番がまわるか。
//
// 書く人は、時刻をパイプか socketpair に書いてから 8 ms 計算する。読む人は、眠って待ち、受けとるまでの時間を測る。前の aios は、大きな
// ロックなしの速い write で起こすと、「この CPU をゆずる」印をつけるだけで、つぎの tick (10 ms) まで見なかった。
// 40 回の、まんなかのもの
#define _GNU_SOURCE
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}

static int cmp(const void *a, const void *b) {
  double x = *(double *)a, y = *(double *)b;
  return (x > y) - (x < y);
}

static int run(const char *what, int unixsock) {
  int p[2];
  if (unixsock ? socketpair(AF_UNIX, SOCK_STREAM, 0, p) : pipe(p)) { printf("FAIL %s\n", what); return 1; }
  int r = p[0], w = p[1];
  pid_t c = fork();
  if (!c) {
    for (;;) {
      double t = now();
      if (write(w, &t, sizeof t) != sizeof t) _exit(1);
      while (now() < t + 8000)
        ;
    }
  }
  double d[40], t;
  for (int i = -5; i < 40; i++) {
    if (read(r, &t, sizeof t) != sizeof t) break;
    if (i >= 0) d[i] = now() - t;
  }
  kill(c, SIGKILL);
  waitpid(c, 0, 0);
  qsort(d, 40, sizeof *d, cmp);
  int ok = d[20] < 3000;
  printf("%s %s: %.0f us in the middle, %.0f at most\n", ok ? "ok  " : "FAIL", what, d[20], d[39]);
  return !ok;
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  cpu_set_t s;
  CPU_ZERO(&s);
  CPU_SET(0, &s);
  sched_setaffinity(0, sizeof s, &s);
  int bad = run("a pipe reader on the writer's CPU", 0);
  bad += run("a socket reader on the writer's CPU", 1);
  printf("%d failed\n", bad);
  return bad != 0;
}
