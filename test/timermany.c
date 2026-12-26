// timerfd: くりかえすタイマは、読まれるまで次を知らせない (EPOLLET で、読まないあいだに何度も起こさない)、読むと来た回数が
// みなわかる、たくさんのタイマがそれぞれの期限に来る、閉じたものは来ない。Linux と同じ答え
#include <errno.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/resource.h>
#include <sys/timerfd.h>
#include <time.h>
#include <unistd.h>

static int fails;

static void ck(int ok, const char *what, long got) {
  fails += !ok;
  printf("%s %s (%ld)\n", ok ? "ok  " : "FAIL", what, got);
}

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static void set(int t, long first, long every) {
  struct itimerspec s = {{every / 1000000000, every % 1000000000}, {first / 1000000000, first % 1000000000}};
  if (timerfd_settime(t, 0, &s, 0)) perror("timerfd_settime");
}

static long take(int t) {
  uint64_t v = 0;
  return read(t, &v, 8) == 8 ? (long)v : -errno;
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  struct epoll_event v = {EPOLLIN | EPOLLET, {0}}, o[4];
  int e = epoll_create1(0), t = timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK);
  epoll_ctl(e, EPOLL_CTL_ADD, t, &v);

  // 1 ms ごと: 読まないあいだ、知らせは 1 度だけ
  set(t, 1000000, 1000000);
  double end = now() + 0.2;
  int seen = 0;
  while (now() < end) seen += epoll_wait(e, o, 4, 20);
  ck(seen == 1, "a repeating timer nobody reads: one event", seen);
  long n = take(t);
  ck(n >= 195 && n < 1000, "  and the read tells every time it was due", n);
  // (おそい機械では、読んだすぐあとにもう次が来ていることもある)
  int none = 0;
  for (int i = 0; i < 50 && !none; i++) none = take(t) == -EAGAIN;
  ck(none, "  then nothing until the next", 0);

  // 読むたびに、次を知らせる
  end = now() + 0.1;
  seen = 0;
  long sum = 0;
  while (now() < end)
    if (epoll_wait(e, o, 4, 20) == 1) seen++, sum += take(t);
  ck(seen >= 20 && sum >= 95 && sum < 1000, "read each time: an event each time", seen);
  // gettime も、次を待ちはじめる (来た数はのこる)
  usleep(5000);
  epoll_wait(e, o, 4, 0);
  struct itimerspec s;
  timerfd_gettime(t, &s);
  ck(s.it_value.tv_nsec > 0 && s.it_value.tv_nsec <= 1000000 && s.it_interval.tv_nsec == 1000000, "gettime: the time to the next one", s.it_value.tv_nsec);
  ck(epoll_wait(e, o, 4, 50) == 1, "  and it comes", 0);
  n = take(t);
  ck(n >= 5, "  with the ones before", n);
  set(t, 0, 0);
  take(t);
  ck(epoll_wait(e, o, 4, 10) == 0, "stopped: nothing", 0);

  // 1 回きり
  set(t, 3000000, 0);
  ck(epoll_wait(e, o, 4, 100) == 1, "one shot: comes", 0);
  timerfd_gettime(t, &s);
  ck(!s.it_value.tv_sec && !s.it_value.tv_nsec, "  and is over", s.it_value.tv_nsec);
  ck(take(t) == 1 && take(t) == -EAGAIN, "  once", 0);

  // たくさん: 期限はみなちがう。みな来て、早いものから、おくれずに (用意が終わってから鳴るように、0.4 秒あとから)
  struct rlimit l;
  getrlimit(RLIMIT_NOFILE, &l);
  l.rlim_cur = l.rlim_max;
  setrlimit(RLIMIT_NOFILE, &l);
  enum { N = 900 };
  static int f[N];
  static double due[N];
  int e2 = epoll_create1(0), late = 0, order = 0, got = 0, made = 0;
  for (; made < N; made++) {
    if ((f[made] = timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK)) < 0) break;
    struct epoll_event w = {EPOLLIN, {.u32 = made}};
    epoll_ctl(e2, EPOLL_CTL_ADD, f[made], &w);
    long ns = 400000000 + (made * 7919 % N) * 200000L;
    due[made] = now() + ns / 1e9;
    set(f[made], ns, 0);
  }
  // 10 こに 1 つは、来る前に閉じる
  int closed = 0;
  for (int i = 0; i < made; i += 10) close(f[i]), closed++;
  double last = 0;
  while (got < made - closed) {
    int k = epoll_wait(e2, o, 4, 1000);
    if (k <= 0) break;
    double at = now();
    for (int i = 0; i < k; i++) {
      int j = o[i].data.u32;
      late += at - due[j] > 0.05 || at < due[j];
      order += due[j] < last - 0.001;
      last = due[j];
      got += j % 10 && take(f[j]) == 1;
    }
  }
  ck(made == N && got == made - closed, "many timers: each comes once", got);
  ck(late * 50 <= got && order * 50 <= got, "  in time, and in order", late + order);
  ck(epoll_wait(e2, o, 4, 50) == 0, "  and none that was closed", 0);
  printf("timermany: %d failed\n", fails);
  return fails != 0;
}
