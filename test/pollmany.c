// たくさんの fd を見張るとき: 見て回るとちゅうで起きたことを落とさないか (カーネルは、見て回るあいだに大きなロックをゆずる)、
// epoll_wait が 1 度にたくさん渡しても、同じものを 2 度渡さず、書けないところで止まるか。Linux と同じ答え
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/select.h>
#include <time.h>
#include <unistd.h>

static int fails, n, fd[60000];
static volatile int go, target;

static void ck(int ok, const char *what, long got) {
  fails += !ok;
  printf("%s %s (%ld)\n", ok ? "ok  " : "FAIL", what, got);
}

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

// go が変わるたびに、少し (0 から 3 ms) あとで、target に書く
static void *ringer(void *a) {
  uint64_t one = 1;
  for (int seen = 0;;) {
    while (go == seen) usleep(50);
    seen = go;
    if (seen < 0) return a;
    double end = now() + (seen * 7919 % 3000) / 1e6;
    while (now() < end);
    if (write(fd[target], &one, 8) != 8) perror("write");
  }
}

static void quiet(void) {
  uint64_t v;
  if (read(fd[target], &v, 8) != 8) perror("read");
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  struct rlimit l = {30000, 30000};
  setrlimit(RLIMIT_NOFILE, &l); // (root なら、ふやせる)
  getrlimit(RLIMIT_NOFILE, &l);
  l.rlim_cur = l.rlim_max;
  setrlimit(RLIMIT_NOFILE, &l);
  int most = l.rlim_max > 20100 ? 20000 : l.rlim_max > 300 ? (int)l.rlim_max - 100 : 200;
  while (n < most && (fd[n] = eventfd(0, 0)) >= 0) n++;
  printf("%d\n", n >= 200);
  pthread_t t;
  pthread_create(&t, 0, ringer, 0);

  static struct pollfd p[60000];
  for (int i = 0; i < n; i++) p[i] = (struct pollfd){fd[i], POLLIN, 0};
  // 回すのは 200 回か 20 秒まで (遅い機械)。回した分は、どれも見えること
  int ok = 0, rounds = 200, done = 0;
  double t0 = now();
  for (int r = 0; r < rounds && now() - t0 < 20; r++, done++) {
    target = r % 3 ? r * 31 % 200 : r * 104729 % n;
    go++;
    int k = poll(p, n, 2000);
    ok += k == 1 && p[target].revents == POLLIN;
    if (k == 1) quiet();
    else { done = rounds; break; }
  }
  ck(ok == done && done > 20, "poll: every write was seen", ok);

  size_t bytes = (fd[n - 1] / 64 + 1) * 8;
  unsigned char *want = calloc(1, bytes), *got = calloc(1, bytes);
  for (int i = 0; i < n; i++) want[fd[i] / 8] |= 1 << fd[i] % 8;
  ok = done = 0;
  for (int r = 0; r < rounds && now() - t0 < 40; r++, done++) {
    target = r % 3 ? r * 31 % 200 : r * 104729 % n;
    memcpy(got, want, bytes);
    go++;
    struct timeval tv = {2, 0};
    int k = select(fd[n - 1] + 1, (fd_set *)got, 0, 0, &tv);
    ok += k == 1 && got[fd[target] / 8] == 1 << fd[target] % 8;
    if (k == 1) quiet();
    else { done = rounds; break; }
  }
  ck(ok == done && done > 20, "select: every write was seen", ok);

  int e = epoll_create1(0);
  for (int i = 0; i < n; i++) {
    struct epoll_event v = {EPOLLIN, {.u32 = i}};
    if (epoll_ctl(e, EPOLL_CTL_ADD, fd[i], &v)) perror("epoll_ctl");
  }
  static struct epoll_event out[60000];
  ok = 0;
  for (int r = 0; r < rounds; r++) {
    target = r * 104729 % n;
    go++;
    int k = epoll_wait(e, out, n, 2000);
    ok += k == 1 && out[0].data.u32 == (unsigned)target;
    if (k == 1) quiet();
    else break;
  }
  ck(ok == rounds, "epoll: every write was seen", ok);
  go = -1;
  pthread_join(t, 0);

  // みな読めるように: 1 度に、1 つずつ、書いた順で (さっき知らせたものが、列にのこっているので、先に見て外す)
  epoll_wait(e, out, n, 0);
  uint64_t one = 1;
  for (int i = 0; i < n; i++) (void)!write(fd[(i * 7 + 3) % n], &one, 8);
  static char seen[60000];
  int k = epoll_wait(e, out, n, 0), dup = 0, order = 0;
  for (int i = 0; i < k; i++) {
    dup += seen[out[i].data.u32]++;
    order += n % 7 && out[i].data.u32 == (unsigned)((i * 7 + 3) % n);
  }
  ck(k == n && !dup, "epoll_wait gives each of them once", k);
  ck(order == (n % 7 ? n : 0), "  in the order they were written", order);
  k = epoll_wait(e, out, n - 10, 0);
  ck(k == n - 10 && out[0].data.u32 == 3 % (unsigned)n, "with a smaller buffer: the first ones again", k);
  k = epoll_wait(e, out, n, 0);
  ck(k == n && (n % 7 == 0 || out[0].data.u32 == (unsigned)((n - 10) * 7 + 3) % n), "  and then the rest first", k);

  // 入れ物のとちゅうから書けない: 書けたところまで。はじめから書けなければ EFAULT
  long pg = sysconf(_SC_PAGESIZE);
  char *m = mmap(0, 2 * pg, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  mprotect(m + pg, pg, PROT_NONE);
  k = epoll_wait(e, (void *)(m + pg), 100, 0);
  ck(k == -1 && errno == EFAULT, "a buffer that cannot be written: EFAULT", k);
  k = epoll_wait(e, out, n, 0);
  ck(k == n, "  and nothing is lost", k);

  // ONESHOT は 1 度だけ
  for (int i = 0; i < n; i++) {
    struct epoll_event v = {EPOLLIN | EPOLLONESHOT, {.u32 = i}};
    epoll_ctl(e, EPOLL_CTL_MOD, fd[i], &v);
  }
  k = epoll_wait(e, out, n, 0);
  ck(k == n, "ONESHOT: all of them", k);
  k = epoll_wait(e, out, n, 0);
  ck(k == 0, "  and then none", k);
  printf("pollmany: %d failed\n", fails);
  return fails != 0;
}
