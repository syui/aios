// 壁の時計を合わせたとき (clock_settime、adjtimex の ADJ_TAI) に、その時計の時刻で待っているものがどうなるか。Linux と同じか
// (出すだけ: test/ldiff.sh --root clockset。CLOCK_TAI の timerfd は Linux 7.5 から)。root でなければ何もしない。
// 1 時間進めて、もどす: 時刻 (ABSTIME) で待つもの (timerfd、clock_nanosleep、futex、timer_settime) は合わせた時計で起き、
// 長さで待つものは変わらない。TFD_TIMER_CANCEL_ON_SET の timerfd は ECANCELED。おしまいに時計をもどす
#define _GNU_SOURCE
#include <errno.h>
#include <linux/futex.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/timex.h>
#include <time.h>
#include <unistd.h>

#define HOUR 3600
#ifndef CLOCK_TAI
#define CLOCK_TAI 11
#endif

static const char *E(long r) {
  static char b[4][32];
  static int i;
  char *p = b[i++ & 3];
  if (r >= 0) return "ok";
  const char *n = strerrorname_np(errno);
  snprintf(p, 32, "%s", n ? n : "?");
  return p;
}

static double mono(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static struct timespec after(int clk, double s) {
  struct timespec t;
  syscall(SYS_clock_gettime, clk, &t);
  int64_t ns = t.tv_sec * 1000000000LL + t.tv_nsec + (int64_t)(s * 1e9);
  return (struct timespec){ns / 1000000000, ns % 1000000000};
}

static void jump(long s) {
  struct timespec t = after(CLOCK_REALTIME, s);
  if (clock_settime(CLOCK_REALTIME, &t)) printf("clock_settime %s\n", E(-1));
}

static int tai(int s) {
  struct timex t = {.modes = ADJ_TAI, .constant = s};
  return adjtimex(&t);
}

static int ready(int fd, int ms) {
  struct pollfd p = {.fd = fd, .events = POLLIN};
  return poll(&p, 1, ms);
}

// read の答え: 期限の数か errno
static const char *rd(int fd) {
  static char b[4][32];
  static int i;
  char *p = b[i++ & 3];
  uint64_t v = 0;
  if (read(fd, &v, 8) == 8) snprintf(p, 32, "%llu", (unsigned long long)v);
  else snprintf(p, 32, "%s", E(-1));
  return p;
}

// のこり (100 秒ごとに切り捨てた秒)
static long left(int fd) {
  struct itimerspec v;
  if (timerfd_gettime(fd, &v)) return -errno;
  return (v.it_value.tv_sec + 10) / 100 * 100;
}

static int timer(int clk, int flags, struct timespec at, long every) {
  int fd = timerfd_create(clk, TFD_NONBLOCK);
  struct itimerspec v = {{every, 0}, at};
  if (fd < 0 || timerfd_settime(fd, flags, &v, NULL)) {
    printf("timerfd %d: %s\n", clk, E(-1));
    return -1;
  }
  return fd;
}

struct wait {
  int kind;
  long r;
  double took;
};

static void *waiter(void *a) {
  struct wait *w = a;
  double t = mono();
  static int word;
  struct timespec at = after(CLOCK_REALTIME, HOUR / 2), ten = {1, 500000000};
  switch (w->kind) {
  case 0: w->r = -syscall(SYS_clock_nanosleep, CLOCK_REALTIME, TIMER_ABSTIME, &at, NULL) ? errno : 0; break;
  case 1: w->r = syscall(SYS_futex, &word, FUTEX_WAIT_BITSET | FUTEX_CLOCK_REALTIME | FUTEX_PRIVATE_FLAG, 0, &at, NULL, ~0) ? errno : 0; break;
  // 長さで待つものは、時計を合わせても変わらない
  case 2: w->r = syscall(SYS_clock_nanosleep, CLOCK_REALTIME, 0, &ten, NULL) ? errno : 0; break;
  // timerfd の read (眠って待つ)
  case 3:
  case 4: {
    int fd = timerfd_create(CLOCK_REALTIME, 0);
    struct itimerspec v = {{0, 0}, at};
    timerfd_settime(fd, TFD_TIMER_ABSTIME | (w->kind == 4 ? TFD_TIMER_CANCEL_ON_SET : 0), &v, NULL);
    uint64_t n = 0;
    w->r = read(fd, &n, 8) == 8 ? -(long)n : errno;
  }
  }
  w->took = mono() - t;
  return NULL;
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  if (geteuid()) {
    puts("clockset: not root, nothing to do");
    return 0;
  }
  signal(SIGALRM, SIG_IGN);
  // 手本の Linux の VM は 1970 年から始まるので、まず今ごろに (1 時間もどせるように)。起動より前になる時刻は EINVAL
  struct timespec now, zero = {0, 0};
  clock_gettime(CLOCK_REALTIME, &now);
  if (now.tv_sec < 1700000000) jump(1700000000);
  printf("set to 1970: %s, ", E(clock_settime(CLOCK_REALTIME, &zero)));
  struct timex so = {.modes = ADJ_SETOFFSET, .time = {-1600000000L * 2, 0}};
  printf("offset to before 1970: %s\n", E(adjtimex(&so)));
  int both = TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET;
  struct timespec half = after(CLOCK_REALTIME, HOUR / 2), len = {HOUR / 2, 0};
  int abs = timer(CLOCK_REALTIME, TFD_TIMER_ABSTIME, half, 0), rel = timer(CLOCK_REALTIME, 0, len, 0);
  int far = timer(CLOCK_REALTIME, TFD_TIMER_ABSTIME, after(CLOCK_REALTIME, 2 * HOUR), 0);
  int mon = timer(CLOCK_MONOTONIC, both, after(CLOCK_MONOTONIC, HOUR / 2), 0);
  int many = timer(CLOCK_REALTIME, TFD_TIMER_ABSTIME, after(CLOCK_REALTIME, 500), 1000);
  int can = timer(CLOCK_REALTIME, both, after(CLOCK_REALTIME, 2 * HOUR), 0), can2 = timer(CLOCK_REALTIME, both, half, 0);
  int off = timer(CLOCK_REALTIME, both, (struct timespec){0, 0}, 0), relcan = timer(CLOCK_REALTIME, TFD_TIMER_CANCEL_ON_SET, len, 0);
  int alarm = timer(CLOCK_REALTIME_ALARM, both, after(CLOCK_REALTIME, 2 * HOUR), 0);
  timer_t pt, pr;
  struct sigevent none = {.sigev_notify = SIGEV_NONE};
  timer_create(CLOCK_REALTIME, &none, &pt);
  timer_create(CLOCK_REALTIME, &none, &pr);
  struct itimerspec pv = {{0, 0}, after(CLOCK_REALTIME, 2 * HOUR)}, rv = {{0, 0}, len};
  timer_settime(pt, TIMER_ABSTIME, &pv, NULL);
  timer_settime(pr, 0, &rv, NULL);
  struct wait w[5];
  pthread_t th[5];
  for (int i = 0; i < 5; i++) {
    w[i] = (struct wait){.kind = i, .r = -99};
    pthread_create(&th[i], NULL, waiter, &w[i]);
  }
  usleep(300000);
  printf("before: abs %d rel %d far %d many %d cancel %d %d off %d alarm %d\n", ready(abs, 0), ready(rel, 0), ready(far, 0), ready(many, 0), ready(can, 0), ready(can2, 0), ready(off, 0), ready(alarm, 0));
  double t = mono();
  jump(HOUR);
  int soon = ready(abs, 1000);
  printf("an hour on: abs %d within 0.1 s %d, read %s, then %s\n", soon, mono() - t < 0.1, rd(abs), rd(abs));
  printf("rel ready %d left %ld, far ready %d left %ld, monotonic ready %d left %ld read %s\n", ready(rel, 0), left(rel), ready(far, 0), left(far), ready(mon, 0), left(mon), rd(mon));
  printf("many ready %d read %s left %ld\n", ready(many, 0), rd(many), left(many));
  printf("cancel: ready %d read %s then %s ready %d left %ld\n", ready(can, 0), rd(can), rd(can), ready(can, 0), left(can));
  printf("cancel and due: ready %d read %s then %s left %ld\n", ready(can2, 0), rd(can2), rd(can2), left(can2));
  printf("cancel, stopped: ready %d read %s then %s\n", ready(off, 0), rd(off), rd(off));
  printf("cancel, relative: ready %d read %s left %ld\n", ready(relcan, 0), rd(relcan), left(relcan));
  printf("cancel, alarm: ready %d read %s then %s left %ld\n", ready(alarm, 0), rd(alarm), rd(alarm), left(alarm));
  timer_gettime(pt, &pv);
  timer_gettime(pr, &rv);
  printf("posix timer: abs left %ld, rel left %ld\n", (pv.it_value.tv_sec + 10) / 100 * 100, (rv.it_value.tv_sec + 10) / 100 * 100);
  static const char *names[] = {"clock_nanosleep", "futex", "nanosleep 1.5 s", "timerfd read", "timerfd read, cancel"};
  for (int i = 0; i < 5; i++) {
    pthread_join(th[i], NULL);
    printf("%s: %ld %s\n", names[i], w[i].r, w[i].took < 0.29 ? "too early" : w[i].took < 1.2 ? "at once" : w[i].took > 1.49 && w[i].took < 2.5 ? "in 1.5 s" : "late");
  }
  // 合わせられたのを知らせる前に settime すると、それが ECANCELED (期限は新しいもの)
  jump(0);
  struct itimerspec v = {{0, 0}, after(CLOCK_REALTIME, HOUR)}, old;
  memset(&old, 0xee, sizeof old);
  int r = timerfd_settime(can, both, &v, &old);
  printf("settime after a set: %s old untouched %d ready %d left %ld again %s\n", E(r), old.it_value.tv_nsec == (long)0xeeeeeeeeeeeeeeeeL, ready(can, 0), left(can), E(timerfd_settime(can, both, &v, NULL)));
  jump(0);
  printf("settime without cancel: %s ready %d, ", E(timerfd_settime(can, TFD_TIMER_ABSTIME, &v, NULL)), ready(can, 0));
  printf("with it again: %s, then %s\n", E(timerfd_settime(can, both, &v, NULL)), E(timerfd_settime(can, both, &v, NULL)));
  jump(0);
  v.it_value = (struct timespec){0, 0};
  printf("stop after a set: %s ready %d read %s\n", E(timerfd_settime(can, both, &v, NULL)), ready(can, 0), rd(can));
  // 1 時間もどす: まだ来ない
  int near = timer(CLOCK_REALTIME, TFD_TIMER_ABSTIME, after(CLOCK_REALTIME, 0.4), 0), nrel = timer(CLOCK_REALTIME, 0, (struct timespec){0, 400000000}, 0);
  jump(-HOUR);
  printf("an hour back: 0.4 s abs ready %d left %ld, rel ready %d\n", ready(near, 700), left(near), ready(nrel, 0));
  printf("far left %ld, rel left %ld\n", left(far), left(rel));
  // TAI
  int none0 = tai(37) < 0;
  struct timespec a, b, c;
  clock_gettime(CLOCK_REALTIME, &a);
  clock_gettime(CLOCK_TAI, &b);
  syscall(SYS_clock_gettime, CLOCK_TAI, &c);
  printf("tai: %d ahead %.0f %.0f\n", none0, (b.tv_sec - a.tv_sec) + (b.tv_nsec - a.tv_nsec) / 1e9, (c.tv_sec - a.tv_sec) + (c.tv_nsec - a.tv_nsec) / 1e9);
  v = (struct itimerspec){{0, 0}, after(CLOCK_TAI, HOUR)};
  timer_t tt;
  timer_create(CLOCK_TAI, &none, &tt);
  timer_settime(tt, TIMER_ABSTIME, &v, NULL);
  int ta = timer(CLOCK_TAI, both, after(CLOCK_TAI, HOUR), 0), tr = timer(CLOCK_TAI, 0, (struct timespec){HOUR, 0}, 0), re = timer(CLOCK_REALTIME, both, after(CLOCK_REALTIME, HOUR), 0);
  tai(1037);
  timer_gettime(tt, &v);
  printf("tai 1000 s on: posix timer left %ld\n", (v.it_value.tv_sec + 10) / 100 * 100);
  if (ta >= 0) printf("tai timerfd: ready %d read %s left %ld, relative ready %d left %ld\n", ready(ta, 0), rd(ta), left(ta), ready(tr, 0), left(tr));
  printf("realtime timerfd: ready %d read %s left %ld\n", ready(re, 0), rd(re), left(re));
  tai(0);
  jump(0);
  if (ta >= 0) printf("tai timerfd after a set: ready %d read %s\n", ready(ta, 0), rd(ta));
  return 0;
}
