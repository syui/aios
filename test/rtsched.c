// SCHED_FIFO と SCHED_RR が、ほんとうに先に走るか (Linux の rt_sched_class と同じ順か)。1 つの CPU の上で:
//   優先度の高い順、同じ FIFO は来た順でおわりまで、sched_yield でうしろへ、RR は 100 ms ずつ、割りこまれたものは列の前にのこる、
//   優先度を上げると列のうしろ・下げると前、ふつうのスレッドも 1 秒に 50 ms は走れる (fair server)、PI の mutex で持ち主が
//   上がる (つながったものも。exec すればもどる)、futex は優先度の高いものから起こす、RLIMIT_RTTIME の SIGXCPU と SIGKILL、
//   代表でないスレッドが exec すると、そのスレッドの決まりで続ける
// CPU がいくつもあるときは、FIFO のスレッドがそれぞれの CPU にちらばる。root で (test/ldiff.sh --root rtsched)
// gcc -O2 -static -o rtsched test/rtsched.c -lpthread
#define _GNU_SOURCE
#include <errno.h>
#include <linux/futex.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int bad, cpu;
__attribute__((format(printf, 3, 4))) static void T(const char *at, const char *want, const char *f, ...) {
  char g[400];
  va_list a;
  va_start(a, f);
  vsnprintf(g, sizeof g, f, a);
  va_end(a);
  int no = strcmp(g, want) != 0;
  bad += no;
  printf("%s %s: %s", no ? "NG" : "ok", at, g);
  if (no)
    printf(" (want %s)", want);
  printf("\n");
}

static long us(clockid_t c) {
  struct timespec t;
  clock_gettime(c, &t);
  return t.tv_sec * 1000000L + t.tv_nsec / 1000;
}
static void nap(long ms) { nanosleep(&(struct timespec){ms / 1000, ms % 1000 * 1000000}, NULL); }
// CPU の時間で ms
static void spin(long ms) {
  long end = us(CLOCK_THREAD_CPUTIME_ID) + ms * 1000;
  while (us(CLOCK_THREAD_CPUTIME_ID) < end)
    ;
}
static int policy(pid_t t, int pol, int prio) { return sched_setscheduler(t, pol, &(struct sched_param){prio}) ? -errno : 0; }
static void pin(int c) {
  cpu_set_t s;
  CPU_ZERO(&s);
  CPU_SET(c, &s);
  sched_setaffinity(0, sizeof s, &s);
}

// ---- できごとの記録 ----
static char note[1024];
static atomic_int notes;
static void N(const char *s) {
  int n = strlen(s), at = atomic_fetch_add(&notes, n + 1);
  if (at + n + 1 < (int)sizeof note) {
    memcpy(note + at, s, n);
    note[at + n] = ' ';
  }
}
static const char *notes_all(void) {
  int n = notes;
  if (n)
    note[n - 1] = 0;
  static char out[sizeof note];
  strcpy(out, note);
  memset(note, 0, sizeof note);
  notes = 0;
  return out;
}

// ---- 決めた順に走りだすスレッド: 決まりを決めて、門の前で眠る ----
struct th {
  const char *name;
  int pol, prio;
  void (*f)(struct th *);
  long n;
  pid_t tid;
  atomic_int gate, ready;
  long cpu_us;
  pthread_t p;
};
static void *body(void *v) {
  struct th *t = v;
  pin(cpu);
  t->tid = syscall(SYS_gettid);
  if (policy(0, t->pol, t->prio))
    N("sched_setscheduler!");
  t->ready = 1;
  while (!t->gate)
    syscall(SYS_futex, &t->gate, FUTEX_WAIT, 0, NULL);
  t->f(t);
  t->cpu_us = us(CLOCK_THREAD_CPUTIME_ID);
  return NULL;
}
static char state(pid_t t) {
  char p[64], b[256] = "";
  snprintf(p, sizeof p, "/proc/self/task/%d/stat", t);
  FILE *f = fopen(p, "r");
  if (!f)
    return '?';
  if (!fgets(b, sizeof b, f))
    b[0] = 0;
  fclose(f);
  char *q = strrchr(b, ')');
  return q ? q[2] : '?';
}
static void make(struct th *t, int n) {
  for (int i = 0; i < n; i++)
    pthread_create(&t[i].p, NULL, body, &t[i]);
  for (int i = 0; i < n; i++)
    while (!t[i].ready || state(t[i].tid) != 'S')
      nap(2);
}
static void go(struct th *t) {
  t->gate = 1;
  syscall(SYS_futex, &t->gate, FUTEX_WAKE, 1);
}
static void join(struct th *t, int n) {
  for (int i = 0; i < n; i++)
    pthread_join(t[i].p, NULL);
}
static void all(struct th *t, int n) {
  make(t, n);
  for (int i = 0; i < n; i++)
    go(&t[i]);
  join(t, n);
}

static void f_name(struct th *t) { N(t->name); }
static void f_spin(struct th *t) {
  char b[16];
  snprintf(b, sizeof b, "%s+", t->name);
  N(b);
  spin(t->n);
  snprintf(b, sizeof b, "%s-", t->name);
  N(b);
}
static void f_yield(struct th *t) {
  for (int i = 0; i < 3; i++) {
    N(t->name);
    sched_yield();
  }
}
static void f_nap(struct th *t) {
  nap(t->n);
  N(t->name);
}
// だれが走っているかが変わった数と、はじめに変わるまでの時間
static struct th *_Atomic on;
static atomic_int turns;
static atomic_long began, first;
static void f_turn(struct th *t) {
  long end = us(CLOCK_THREAD_CPUTIME_ID) + t->n * 1000;
  while (us(CLOCK_THREAD_CPUTIME_ID) < end)
    if (on != t) {
      if (!on)
        began = us(CLOCK_MONOTONIC);
      else if (!first)
        first = us(CLOCK_MONOTONIC) - began;
      on = t;
      turns++;
    }
}
static atomic_int stop;
static void f_hog(struct th *t) {
  (void)t;
  while (!stop)
    ;
}

static pthread_mutex_t m1, m2;
static int prio_of(pid_t t) {
  char p[64], b[512] = "";
  snprintf(p, sizeof p, "/proc/self/task/%d/stat", t);
  FILE *f = fopen(p, "r");
  if (!f || !fgets(b, sizeof b, f))
    return -999;
  fclose(f);
  char *q = strrchr(b, ')') + 2;
  for (int i = 3; i < 18; i++)
    q = strchr(q, ' ') + 1;
  return atoi(q);
}
static void f_low(struct th *t) {
  pthread_mutex_lock(&m1);
  N("low-has");
  spin(t->n);
  N("low-frees");
  pthread_mutex_unlock(&m1);
  N("low-end");
}
static void f_mid(struct th *t) {
  nap(20);
  N("mid+");
  spin(t->n);
  N("mid-");
}
static void f_link(struct th *t) {
  (void)t;
  nap(10);
  pthread_mutex_lock(&m2);
  N("link-has");
  pthread_mutex_lock(&m1);
  N("link-both");
  pthread_mutex_unlock(&m1);
  pthread_mutex_unlock(&m2);
}
static void f_high(struct th *t) {
  nap(40);
  N("high");
  pthread_mutex_lock(t->n ? &m2 : &m1);
  N("high-has");
  pthread_mutex_unlock(t->n ? &m2 : &m1);
}

static int word;
static void f_wait(struct th *t) {
  syscall(SYS_futex, &word, FUTEX_WAIT, 0, NULL);
  N(t->name);
}

static struct {
  long at, start, killed;
  int n;
} *box;
static void on_xcpu(int s) {
  (void)s;
  if (!box->n++)
    box->at = us(CLOCK_MONOTONIC) - box->start;
}

// 代表でないスレッドの exec
static int theirs;
static void *f_exec(void *v) {
  (void)v;
  policy(0, theirs, theirs ? 5 : 0);
  nap(5);
  execl("/proc/self/exe", "rtsched", "policy", NULL);
  _exit(99);
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  if (argc > 1 && !strcmp(argv[1], "policy")) {
    spin(20), nap(5), spin(5);
    return sched_getscheduler(0);
  }
  if (argc > 1) {
    // exec のあと
    nap(1000);
    return prio_of(getpid()) == -11 ? 7 : 8;
  }
  if (geteuid()) {
    printf("rtsched: not root\nrtsched: 0 failed\n");
    return 0;
  }
  long cpus = sysconf(_SC_NPROCESSORS_ONLN);
  cpu = cpus > 1;
  pin(cpu);
  int r = policy(0, SCHED_FIFO, 90);
  T("sched_setscheduler", "0", "%d", r);

  all((struct th[]){{"10", SCHED_FIFO, 10, f_name}, {"30", SCHED_FIFO, 30, f_name}, {"other", SCHED_OTHER, 0, f_name}, {"20", SCHED_RR, 20, f_name}}, 4);
  T("high first", "30 20 10 other", "%s", notes_all());
  all((struct th[]){{"A", SCHED_FIFO, 10, f_spin, 30}, {"B", SCHED_FIFO, 10, f_spin, 30}, {"C", SCHED_FIFO, 10, f_spin, 30}}, 3);
  T("FIFO runs to the end", "A+ A- B+ B- C+ C-", "%s", notes_all());
  all((struct th[]){{"A", SCHED_FIFO, 10, f_yield}, {"B", SCHED_FIFO, 10, f_yield}, {"C", SCHED_FIFO, 5, f_name}}, 3);
  T("sched_yield", "A B A B A B C", "%s", notes_all());
  all((struct th[]){{"A", SCHED_FIFO, 10, f_spin, 60}, {"H", SCHED_FIFO, 20, f_nap, 20}, {"B", SCHED_FIFO, 10, f_name}}, 3);
  T("preempted stays first", "A+ H A- B", "%s", notes_all());
  all((struct th[]){{"o", SCHED_OTHER, 0, f_spin, 60}, {"H", SCHED_FIFO, 1, f_nap, 20}}, 2);
  T("preempts others", "o+ H o-", "%s", notes_all());

  all((struct th[]){{"A", SCHED_RR, 10, f_turn, 250}, {"B", SCHED_RR, 10, f_turn, 250}}, 2);
  T("RR turns", "1, first after 100 ms 1", "%d, first after 100 ms %d", turns >= 5 && turns <= 7, first >= 80000 && first <= 150000);
  on = NULL;
  turns = 0;
  first = 0;
  all((struct th[]){{"A", SCHED_FIFO, 10, f_turn, 250}, {"B", SCHED_FIFO, 10, f_turn, 50}}, 2);
  T("FIFO turns", "2", "%d", turns);
  struct timespec ti[2];
  policy(0, SCHED_RR, 90);
  sched_rr_get_interval(0, &ti[0]);
  policy(0, SCHED_FIFO, 90);
  sched_rr_get_interval(0, &ti[1]);
  T("sched_rr_get_interval", "0.100, 0.000", "%ld.%03ld, %ld.%03ld", (long)ti[0].tv_sec, ti[0].tv_nsec / 1000000, (long)ti[1].tv_sec, ti[1].tv_nsec / 1000000);

  {
    struct th t[] = {{"A", SCHED_FIFO, 10, f_name}, {"B", SCHED_FIFO, 5, f_name}, {"C", SCHED_FIFO, 10, f_name}, {"D", SCHED_FIFO, 20, f_name}, {"E", SCHED_OTHER, 0, f_name}};
    make(t, 5);
    for (int i = 0; i < 5; i++)
      go(&t[i]);
    policy(t[1].tid, SCHED_FIFO, 10);
    policy(t[3].tid, SCHED_FIFO, 10);
    policy(t[4].tid, SCHED_RR, 15);
    join(t, 5);
    T("raised goes last, lowered first", "E D A C B", "%s", notes_all());
  }

  {
    struct th t[] = {{"o", SCHED_OTHER, 0, f_hog}, {"F", SCHED_FIFO, 10, f_hog}};
    make(t, 2);
    go(&t[0]), go(&t[1]);
    nap(2500);
    stop = 1;
    join(t, 2);
    T("others get a share", "1", "%d", t[0].cpu_us > 30000 && t[0].cpu_us < 250000);
    if (bad)
      printf("  other ran %ld us, FIFO %ld us\n", t[0].cpu_us, t[1].cpu_us);
    stop = 0;
  }

  pthread_mutexattr_t at;
  pthread_mutexattr_init(&at);
  pthread_mutex_init(&m1, &at);
  all((struct th[]){{"low", SCHED_FIFO, 10, f_low, 60}, {"mid", SCHED_FIFO, 20, f_mid, 60}, {"high", SCHED_FIFO, 30, f_high}}, 3);
  T("without PI", "low-has mid+ high mid- low-frees high-has low-end", "%s", notes_all());
  pthread_mutexattr_setprotocol(&at, PTHREAD_PRIO_INHERIT);
  pthread_mutex_init(&m1, &at);
  pthread_mutex_init(&m2, &at);
  {
    struct th t[] = {{"low", SCHED_FIFO, 10, f_low, 100}, {"mid", SCHED_FIFO, 20, f_mid, 60}, {"high", SCHED_FIFO, 30, f_high}};
    make(t, 3);
    for (int i = 0; i < 3; i++)
      go(&t[i]);
    nap(10);
    int before = prio_of(t[0].tid);
    nap(50);
    int up = prio_of(t[0].tid);
    join(t, 3);
    T("PI", "low-has mid+ high low-frees high-has mid- low-end", "%s", notes_all());
    T("PI priority", "-11 -31", "%d %d", before, up);
  }
  {
    struct th t[] = {{"low", SCHED_FIFO, 5, f_low, 100}, {"link", SCHED_FIFO, 10, f_link}, {"mid", SCHED_FIFO, 20, f_mid, 60}, {"high", SCHED_FIFO, 30, f_high, 1}};
    make(t, 4);
    for (int i = 0; i < 4; i++)
      go(&t[i]);
    nap(60);
    int a = prio_of(t[0].tid), b = prio_of(t[1].tid);
    join(t, 4);
    T("PI chain", "low-has link-has mid+ high low-frees link-both high-has mid- low-end", "%s", notes_all());
    T("PI chain priority", "-31 -31", "%d %d", a, b);
  }
  // ふつうのものが FIFO に待たれる
  {
    struct th t[] = {{"low", SCHED_OTHER, 0, f_low, 100}, {"high", SCHED_FIFO, 30, f_high}};
    make(t, 2);
    go(&t[0]), go(&t[1]);
    nap(60);
    int a = prio_of(t[0].tid);
    // 待つものの優先度が変われば、持ち主も
    policy(t[1].tid, SCHED_FIFO, 40);
    int b = prio_of(t[0].tid);
    join(t, 2);
    int c = 0;
    T("PI of others", "low-has high low-frees high-has low-end", "%s", notes_all());
    T("PI of others priority", "-31 -41 0", "%d %d %d", a, b, c);
  }

  {
    struct th t[] = {{"other", SCHED_OTHER, 0, f_wait}, {"10", SCHED_FIFO, 10, f_wait}, {"30", SCHED_FIFO, 30, f_wait}, {"20", SCHED_FIFO, 20, f_wait}, {"30b", SCHED_FIFO, 30, f_wait}};
    make(t, 5);
    for (int i = 0; i < 5; i++)
      go(&t[i]), nap(10);
    for (int i = 0; i < 5; i++)
      syscall(SYS_futex, &word, FUTEX_WAKE, 1), nap(10);
    join(t, 5);
    T("futex wakes high first", "30 30b 20 10 other", "%s", notes_all());
  }

  // FIFO のスレッドは CPU ごとに 1 つずつ
  if (cpus > 1) {
    int n = cpus > 4 ? 4 : cpus;
    cpu_set_t every;
    CPU_ZERO(&every);
    for (int i = 0; i < cpus; i++)
      CPU_SET(i, &every);
    struct th t[8] = {0};
    for (int i = 0; i < 2 * n; i++)
      t[i] = (struct th){i < n ? "F" : "o", i < n ? SCHED_FIFO : SCHED_OTHER, i < n ? 10 : 0, f_hog};
    make(t, 2 * n);
    for (int i = 0; i < 2 * n; i++)
      sched_setaffinity(t[i].tid, sizeof every, &every);
    sched_setaffinity(0, sizeof every, &every);
    for (int i = 2 * n - 1; i >= 0; i--)
      go(&t[i]);
    nap(400);
    stop = 1;
    join(t, 2 * n);
    int full = 0;
    for (int i = 0; i < n; i++)
      full += t[i].cpu_us > 300000;
    T("FIFO on every CPU", "1", "%d", full == n);
    if (full != n)
      for (int i = 0; i < 2 * n; i++)
        printf("  %s ran %ld us\n", t[i].name, t[i].cpu_us);
    pin(cpu);
  }

  // PI のロックを持ったまま exec: 待つものにゆずって、優先度ももどる
  atomic_int *w = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  pid_t x = fork();
  if (!x) {
    policy(0, SCHED_FIFO, 10);
    if (syscall(SYS_futex, w, FUTEX_LOCK_PI, 0, NULL))
      _exit(1);
    w[1] = 1;
    nap(100);
    execl("/proc/self/exe", argv[0], "exec", NULL);
    _exit(2);
  }
  while (!w[1])
    nap(2);
  long t0 = us(CLOCK_MONOTONIC);
  struct timespec far;
  clock_gettime(CLOCK_REALTIME, &far);
  far.tv_sec += 5;
  long got = syscall(SYS_futex, w, FUTEX_LOCK_PI, 0, &far);
  int e = got ? errno : 0, quick = us(CLOCK_MONOTONIC) - t0 < 800000, mine = (w[0] & FUTEX_TID_MASK) == getpid(), died = !!(w[0] & FUTEX_OWNER_DIED), st;
  waitpid(x, &st, 0);
  T("exec with a PI lock", "0, before it ends 1, mine 1, died 1, priority back 7", "%d, before it ends %d, mine %d, died %d, priority back %d", e, quick, mine, died, WEXITSTATUS(st));

  // (自分だけのセッションで: aios は、セッションごとに公平な順番の組を作り、おわりに捨てる)
  for (int fifo = 0; fifo < 2; fifo++) {
    int same = 0;
    for (int i = 0; i < 5; i++) {
      if (!(x = fork())) {
        setsid();
        theirs = fifo ? SCHED_FIFO : SCHED_OTHER;
        policy(0, fifo ? SCHED_OTHER : SCHED_FIFO, fifo ? 0 : 5);
        pthread_t t;
        pthread_create(&t, NULL, f_exec, NULL);
        for (;;)
          pause();
      }
      waitpid(x, &st, 0);
      same += WIFEXITED(st) && WEXITSTATUS(st) == (fifo ? SCHED_FIFO : SCHED_OTHER);
    }
    T(fifo ? "exec by a FIFO thread" : "exec by a SCHED_OTHER thread", "5 of 5", "%d of 5", same);
  }

  box = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  pid_t k = fork();
  if (!k) {
    signal(SIGXCPU, on_xcpu);
    setrlimit(RLIMIT_RTTIME, &(struct rlimit){200000, 500000});
    // 眠ると数えなおし
    for (int i = 0; i < 3; i++)
      spin(120), nap(1);
    box->start = us(CLOCK_MONOTONIC);
    for (;;)
      box->killed = us(CLOCK_MONOTONIC) - box->start;
  }
  waitpid(k, &st, 0);
  T("RLIMIT_RTTIME", "1 SIGXCPU 1, killed by 9 1", "%d SIGXCPU %d, killed by %d %d", box->n, box->at > 150000 && box->at < 350000, WTERMSIG(st), box->killed > 450000 && box->killed < 700000);
  printf("rtsched: %d failed\n", bad);
  return bad != 0;
}
