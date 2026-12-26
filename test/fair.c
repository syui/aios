// CPU の分けかた (kernel/src/sched.rs): セッションごとの組 (autogroup)、nice、tick をよけて眠るもの、fork の連なり、
// sched_yield、sched_setaffinity、/proc/PID/autogroup。Linux と同じ答え
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#define MS 1000000L
static int bad;
static void ck(int ok, const char *what, long v) {
  printf("  %s %s (%ld)\n", ok ? "ok  " : "FAIL", what, v);
  bad += !ok;
}
static long at(clockid_t c) {
  struct timespec t = {0, 0};
  clock_gettime(c, &t);
  return t.tv_sec * 1000000000 + t.tv_nsec;
}
static long now(void) { return at(CLOCK_MONOTONIC); }
static void nap(long ns) {
  struct timespec t = {ns / 1000000000, ns % 1000000000};
  nanosleep(&t, 0);
}
static void pin(int cpu) {
  cpu_set_t s;
  CPU_ZERO(&s);
  CPU_SET(cpu, &s);
  sched_setaffinity(0, sizeof s, &s);
}
static void spin(long ns) {
  for (long e = now() + ns; now() < e;)
    ;
}

// ---- 走らせるもの ----
static long phase;
static void hog(void) {
  for (;;)
    spin(MS);
}
static void nice5(void) {
  setpriority(PRIO_PROCESS, 0, 5);
  hog();
}
// 10 ms ごとに、phase のまわりの 1 ms だけ眠る (tick で数えるカーネルでは、使っていないことになる)
static void dodge(void) {
  for (;;) {
    long t = now(), in = (t + 10 * MS - phase) % (10 * MS);
    long to = t - in + 10 * MS - MS / 2;
    if (to > t)
      spin(to - t);
    struct timespec s = {(to + MS) / 1000000000, (to + MS) % 1000000000};
    clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &s, 0);
  }
}
static void chain(void) {
  for (;;) {
    pid_t p = fork();
    if (!p) {
      spin(3 * MS);
      _exit(0);
    }
    waitpid(p, 0, 0);
  }
}
static void *spin3(void *a) {
  spin(3 * MS);
  return a;
}
static void threads(void) {
  for (;;) {
    pthread_t t;
    pthread_create(&t, 0, spin3, 0);
    pthread_join(t, 0);
  }
}
// 次の子を作ってから終わる
static void relay(void) {
  for (;;) {
    spin(3 * MS);
    if (fork())
      _exit(0);
    prctl(PR_SET_PDEATHSIG, 0);
  }
}
static void each_session(long ns) {
  for (;;) {
    pid_t p = fork();
    if (!p) {
      setsid();
      spin(ns);
      _exit(0);
    }
    waitpid(p, 0, 0);
  }
}
static void sessions(void) { each_session(3 * MS); }
// (1 スライスより短く: 終わったときの使いすぎを、同じセッションのほかの人にはらわせない)
static void brief(void) { each_session(MS); }
static void yielder(void) {
  for (;;)
    sched_yield();
}
static void *napper(void *a) {
  for (;;) {
    nap(MS);
    spin(50000);
  }
  return a;
}
static void crowd(void) {
  pthread_attr_t a;
  pthread_attr_init(&a);
  pthread_attr_setstacksize(&a, 65536);
  for (int i = 0; i < 200; i++) {
    pthread_t t;
    pthread_create(&t, &a, napper, 0);
  }
  pause();
}
static void loose(void) {
  cpu_set_t s;
  memset(&s, 255, sizeof s);
  sched_setaffinity(0, sizeof s, &s);
  hog();
}

static pid_t kid[64];
static int kids;
// f を n こ。own なら、みなで 1 つの新しいセッションに。はじめのものの pid
static pid_t start(void (*f)(void), int n, int own) {
  pid_t p = fork();
  if (!p) {
    prctl(PR_SET_PDEATHSIG, SIGKILL);
    pin(0);
    if (own)
      setsid();
    for (int i = 1; i < n; i++)
      if (!fork()) {
        prctl(PR_SET_PDEATHSIG, SIGKILL);
        f();
      }
    f();
  }
  return kid[kids++] = p;
}
static void stop(void) {
  while (kids > 0) {
    kill(kid[--kids], SIGKILL);
    waitpid(kid[kids], 0, 0);
  }
  nap(20 * MS);
}
// p が ms のあいだに使った CPU の時間 (%)
static long share(pid_t p, long ms) {
  clockid_t c;
  nap(100 * MS);
  if (clock_getcpuclockid(p, &c))
    return -1;
  long a = at(c), t = now();
  nap(ms * MS);
  return (at(c) - a) * 100 / (now() - t);
}

static char *slurp(const char *path) {
  static char b[200];
  int f = open(path, O_RDONLY);
  ssize_t n = f < 0 ? -1 : read(f, b, sizeof b - 1);
  b[n < 0 ? 0 : n] = 0;
  close(f);
  return b;
}
static int put(const char *path, const char *s) {
  int f = open(path, O_WRONLY);
  int r = f < 0 || write(f, s, strlen(s)) < 0 ? errno : 0;
  close(f);
  return r;
}
static int cmp(const void *a, const void *b) { return *(long *)a < *(long *)b ? -1 : *(long *)a > *(long *)b; }

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  long v;
  pid_t p;
  int two = sysconf(_SC_NPROCESSORS_ONLN) > 1;
  if (two)
    pin(1);

  p = start(hog, 1, 1);
  start(hog, 8, 1);
  v = share(p, 600);
  // (Linux は、組の重みを、同時に走れる数だけふやす: 2 つの CPU で 3 分の 1)
  ck(v >= 28 && v <= 60, "one against eight in another session (%)", v);
  stop();

  p = start(hog, 1, 1);
  start(crowd, 1, 1);
  v = share(p, 600);
  ck(v >= 28, "one against 200 threads in another session (%)", v);
  stop();

  p = start(hog, 1, 0);
  start(hog, 3, 0);
  v = share(p, 600);
  ck(v >= 18 && v <= 34, "one against three in the same session: a quarter (%)", v);
  stop();

  p = start(hog, 1, 0);
  start(nice5, 1, 0);
  v = share(p, 800);
  ck(v >= 68 && v <= 82, "nice 0 against nice 5: three quarters (%)", v);
  stop();

  long worst = 100;
  for (phase = 0; phase < 10 * MS; phase += MS) {
    p = start(hog, 1, 0);
    start(dodge, 1, 0);
    v = share(p, 250);
    if (v < worst)
      worst = v;
    stop();
  }
  ck(worst >= 35, "against one that sleeps through every tick, at the worst (%)", worst);

  // 短いものを次々に作っても、多くは取れない
  struct {
    void (*f)(void);
    const char *what;
  } c[] = {{chain, "against a chain of short children (%)"}, {threads, "against a chain of short threads (%)"},
           {sessions, "against a chain of short sessions (%)"}, {relay, "against one that forks and leaves (%)"},
           {brief, "against a chain of sessions of 1 ms (%)"}};
  for (int i = 0; i < 5; i++) {
    p = start(hog, 1, 0);
    pid_t q = start(c[i].f, 1, i == 3);
    v = share(p, 600);
    ck(v >= 30, c[i].what, v);
    // (relay のはじめの pid はもういない。組の番号は残る)
    if (i == 3)
      for (int j = 0; j < 200 && !kill(-q, SIGKILL); j++)
        nap(MS);
    stop();
  }

  p = start(hog, 1, 0);
  start(yielder, 1, 0);
  v = share(p, 600);
  ck(v >= 45, "against one that only yields (%)", v);
  stop();

  if (two) {
    pin(1);
    start(hog, 3, 0);
    p = start(loose, 1, 0);
    v = share(p, 600);
    ck(v >= 80, "three pinned to one CPU, a free one has the other (%)", v);
    stop();
  }

  // 計算しつづけるものが 10 こ: 1 まわりは、番の長さ (3 ms ほど) の 9 こぶん。まん中の長さで
  start(hog, 9, 0);
  if (!(p = fork())) {
    static long t[1000];
    pin(0);
    nap(100 * MS);
    int n = 0;
    for (long last = now(), end = last + 800 * MS; last < end && n < 1000;) {
      long a = now();
      if (a - last > MS)
        t[n++] = a - last;
      last = a;
    }
    qsort(t, n, sizeof *t, cmp);
    _exit(t[n / 2] / MS > 255 ? 255 : t[n / 2] / MS);
  }
  int st;
  waitpid(p, &st, 0);
  ck(WEXITSTATUS(st) < 60, "one of ten hogs on one CPU comes back (ms)", WEXITSTATUS(st));
  stop();

  // 起こされたものは、計算しつづけるものの間でもすぐ走る
  start(hog, 4, 0);
  if (!(p = fork())) {
    static long t[200];
    pin(0);
    for (int i = 0; i < 200; i++) {
      long a = now();
      nap(2 * MS);
      t[i] = now() - a - 2 * MS;
    }
    qsort(t, 200, sizeof *t, cmp);
    _exit(t[100] / 100000 > 255 ? 255 : t[100] / 100000);
  }
  waitpid(p, &st, 0);
  ck(WEXITSTATUS(st) < 60, "a sleeper wakes up among four hogs (0.1 ms)", WEXITSTATUS(st));
  stop();

  // /proc/PID/autogroup (はじめのセッションには組がない)
  setsid();
  char path[64], mine[200];
  long id = -1, id2 = -1, nice = -1;
  strcpy(mine, slurp("/proc/self/autogroup"));
  sscanf(mine, "/autogroup-%ld nice %ld\n", &id, &nice);
  ck(id >= 0 && nice == 0 && mine[strlen(mine) - 1] == '\n', "/proc/self/autogroup", nice);
  p = start(hog, 1, 1);
  pid_t q = start(hog, 1, 1);
  nap(50 * MS);
  snprintf(path, sizeof path, "/proc/%d/autogroup", p);
  sscanf(slurp(path), "/autogroup-%ld nice %ld\n", &id2, &nice);
  ck(id2 > 0 && id2 != id, "a new session has its own", id2 != id);
  ck(put(path, "5") == 0, "nice 5 for the session", errno);
  nap(120 * MS);
  sscanf(slurp(path), "/autogroup-%ld nice %ld\n", &id2, &nice);
  ck(nice == 5, "it is there", nice);
  v = share(q, 800);
  ck(v >= 68 && v <= 82, "nice 0 against nice 5 between sessions (%)", v);
  const char *w[] = {"", "x", "20", "-21", "3 4", "1234567890123", "5\n", " 5 ", "0x5"};
  long r = 0;
  for (int i = 0; i < 9; i++) {
    int e = put(path, w[i]);
    if (e == EAGAIN)
      nap(120 * MS), e = put(path, w[i]);
    r |= (e != (i < 5 ? EINVAL : i == 5 ? ERANGE : 0)) << i;
  }
  ck(!r, "what it takes and what not", r);
  stop();
  if (!(p = fork())) {
    setsid();
    struct rlimit l = {0, 0};
    setrlimit(RLIMIT_NICE, &l);
    if (!getuid() && (setgid(1000) || setuid(1000)))
      _exit(99);
    prctl(PR_SET_DUMPABLE, 1);
    int e = put("/proc/self/autogroup", "-5");
    nap(120 * MS);
    int a = put("/proc/self/autogroup", "3"), b = put("/proc/self/autogroup", "2");
    _exit(e == EPERM && a == 0 && b == EAGAIN ? 0 : 1 + (e != EPERM) + 2 * (a != 0) + 4 * (b != EAGAIN));
  }
  waitpid(p, &st, 0);
  ck(st == 0, "without rights: no negative one, and not more than ten in a second", st >> 8);

  const char *on = "/proc/sys/kernel/sched_autogroup_enabled";
  if (!getuid()) {
    ck(slurp(on)[0] == '1' && put(on, "0") == 0, "sched_autogroup_enabled", errno);
    p = start(hog, 1, 1);
    start(hog, 3, 1);
    v = share(p, 600);
    ck(v >= 18 && v <= 34, "without it, one against three is a quarter (%)", v);
    stop();
    ck(put(on, "2") == EINVAL && put(on, "1") == 0, "on again", errno);
  }
  printf("fair: %d failed\n", bad);
  return bad != 0;
}
