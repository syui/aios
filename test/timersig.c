// timer_create のシグナル: 同じふつうのシグナルのタイマーが 2 つあれば 2 つとも来る、無視しているあいだに来たくり返しは、無視を
// やめると来る、来ていてまだ受けとっていないものは、settime と delete でなくなる、SIGEV_NONE は鳴らさずに残りだけ進む、
// もう過ぎた CPU の時計の時刻は、相手が走っていなくても来る、たくさんのタイマが期限の順に来る。Linux と同じ答え
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MS 1000000L
static int fails;

static void ck(int ok, const char *what, long got) {
  fails += !ok;
  printf("%s %s (%ld)\n", ok ? "ok  " : "FAIL", what, got);
}

static void nap(long ns) {
  struct timespec t = {ns / 1000000000, ns % 1000000000};
  while (nanosleep(&t, &t) && errno == EINTR)
    ;
}

static timer_t mk(clockid_t c, int how, int sig, int v) {
  struct sigevent e;
  memset(&e, 0, sizeof e);
  e.sigev_notify = how;
  e.sigev_signo = sig;
  e.sigev_value.sival_int = v;
  timer_t t = 0;
  if (timer_create(c, &e, &t))
    perror("timer_create");
  return t;
}

static void set(timer_t t, int abs, long first, long every) {
  struct itimerspec s = {{every / 1000000000, every % 1000000000}, {first / 1000000000, first % 1000000000}};
  if (timer_settime(t, abs ? TIMER_ABSTIME : 0, &s, 0))
    perror("timer_settime");
}

// sig を ms ms まで待つ: 来た値、来なければ -1
static int got(int sig, long ms, siginfo_t *i) {
  siginfo_t mine;
  struct timespec t = {ms / 1000, ms % 1000 * MS};
  sigset_t s;
  sigemptyset(&s);
  sigaddset(&s, sig);
  if (!i)
    i = &mine;
  return sigtimedwait(&s, i, &t) == sig ? i->si_value.sival_int : -1;
}

static volatile sig_atomic_t hits, over;
static void on(int s, siginfo_t *i, void *u) {
  // はじめの 1 回のもの (遅い機械では、見る前に次も来る)
  if (!hits++) over = i->si_overrun;
}

static void act(int sig, int ignore) {
  struct sigaction a;
  memset(&a, 0, sizeof a);
  a.sa_flags = SA_SIGINFO;
  if (ignore)
    a.sa_handler = SIG_IGN, a.sa_flags = 0;
  else
    a.sa_sigaction = on;
  sigaction(sig, &a, 0);
}

int main(void) {
  sigset_t all, old;
  sigemptyset(&all);
  sigaddset(&all, SIGUSR1);
  sigaddset(&all, SIGRTMIN);
  sigprocmask(SIG_BLOCK, &all, &old);

  timer_t a = mk(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, 1), b = mk(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, 2);
  set(a, 0, MS, 0);
  set(b, 0, 2 * MS, 0);
  nap(20 * MS);
  int x = got(SIGUSR1, 0, 0), y = got(SIGUSR1, 0, 0), z = got(SIGUSR1, 0, 0);
  ck(x == 1 && y == 2 && z == -1, "two timers with one ordinary signal: both come", x * 100 + y * 10 + z);

  // kill で来たものの上にも
  union sigval v = {.sival_int = 7};
  sigqueue(getpid(), SIGUSR1, v);
  set(a, 0, MS, 0);
  nap(20 * MS);
  x = got(SIGUSR1, 0, 0), y = got(SIGUSR1, 0, 0);
  ck(x == 7 && y == 1, "a timer's signal waits behind one from sigqueue", x * 10 + y);

  set(a, 0, MS, 0);
  nap(20 * MS);
  set(a, 0, 0, 0);
  ck(got(SIGUSR1, 0, 0) == -1, "timer_settime drops the pending signal", 0);
  set(a, 0, MS, 0);
  set(b, 0, 2 * MS, 0);
  nap(20 * MS);
  timer_delete(a);
  x = got(SIGUSR1, 0, 0), y = got(SIGUSR1, 0, 0);
  ck(x == 2 && y == -1, "timer_delete drops its signal and only its", x * 10 + y);

  // くり返し: ためるのは 1 つ、とばした数は si_overrun
  siginfo_t i;
  set(b, 0, MS, MS);
  nap(30 * MS);
  x = got(SIGUSR1, 0, &i);
  ck(x == 2 && i.si_overrun >= 20, "a repeating timer queues once and counts the rest", i.si_overrun);
  set(b, 0, 0, 0);
  while (got(SIGUSR1, 0, 0) != -1)
    ;

  // 無視しているあいだ
  timer_t c = mk(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR2, 3), d = mk(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGWINCH, 4);
  act(SIGUSR2, 1);
  set(c, 0, MS, 5 * MS);
  nap(40 * MS);
  struct itimerspec s;
  timer_gettime(c, &s);
  ck(s.it_value.tv_nsec > 0 && s.it_value.tv_nsec <= 5 * MS, "an ignored repeating timer still counts down", s.it_value.tv_nsec);
  act(SIGUSR2, 0);
  ck(hits >= 1 && over >= 4, "it comes when the signal is no longer ignored", over);
  nap(30 * MS);
  ck(hits >= 3, "and goes on", hits);
  set(c, 0, 0, 0);
  act(SIGWINCH, 1);
  hits = 0;
  set(d, 0, MS, 0);
  nap(20 * MS);
  act(SIGWINCH, 0);
  nap(10 * MS);
  ck(hits == 0, "an ignored one-shot is gone", hits);

  timer_t n = mk(CLOCK_MONOTONIC, SIGEV_NONE, 0, 0);
  set(n, 0, MS, 4 * MS);
  nap(10 * MS);
  timer_gettime(n, &s);
  ck(s.it_value.tv_nsec > 0 && s.it_value.tv_nsec <= 4 * MS, "SIGEV_NONE counts down through its interval", s.it_value.tv_nsec);
  set(n, 0, MS, 0);
  nap(5 * MS);
  timer_gettime(n, &s);
  ck(!s.it_value.tv_nsec && !s.it_value.tv_sec, "a one-shot SIGEV_NONE ends at 0", s.it_value.tv_nsec);

  // 眠っている子の CPU の時計: もう過ぎた時刻
  int p[2];
  if (pipe(p))
    return 1;
  pid_t kid = fork();
  if (!kid) {
    for (volatile long k = 0; k < 20000000; k++)
      ;
    write(p[1], "x", 1);
    pause();
    _exit(0);
  }
  char ch;
  read(p[0], &ch, 1);
  nap(20 * MS);
  clockid_t kc;
  clock_getcpuclockid(kid, &kc);
  timer_t k = mk(kc, SIGEV_SIGNAL, SIGUSR1, 5);
  set(k, 1, 1, 0);
  ck(got(SIGUSR1, 500, 0) == 5, "a CPU time already used comes at once", 0);
  kill(kid, SIGKILL);
  waitpid(kid, 0, 0);

  // 自分の CPU の時計
  timer_t m = mk(CLOCK_PROCESS_CPUTIME_ID, SIGEV_SIGNAL, SIGUSR1, 6);
  struct timespec t0, t1;
  clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &t0);
  set(m, 0, 30 * MS, 0);
  nap(60 * MS);
  x = got(SIGUSR1, 0, 0);
  do
    y = got(SIGUSR1, 0, 0), clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &t1);
  while (y == -1 && t1.tv_sec - t0.tv_sec < 3);
  long used = (t1.tv_sec - t0.tv_sec) * 1000000 + (t1.tv_nsec - t0.tv_nsec) / 1000;
  ck(x == -1 && y == 6 && used >= 30000 && used < 100000, "a CPU clock timer waits for CPU time, not for time", used);

  // たくさん: ちがう期限に、期限の順に
  enum { N = 1000 };
  static timer_t many[N];
  for (int j = 0; j < N; j++)
    many[j] = mk(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGRTMIN, j);
  // (置きおわる前に期限が来たら、もっと先にして置きなおす: settime は、来ていたシグナルも捨てる)
  for (long lead = 20 * MS; lead < 2000 * MS; lead *= 3) {
    clock_gettime(CLOCK_MONOTONIC, &t0);
    long base = t0.tv_sec * 1000000000 + t0.tv_nsec + lead;
    for (int j = 0; j < N; j++)
      set(many[j], 0, 0, 0);
    for (int j = 0; j < N; j++) {
      int w = j * 617 % N;
      set(many[w], 1, base + w * 20000L, 0);
    }
    clock_gettime(CLOCK_MONOTONIC, &t1);
    if (t1.tv_sec * 1000000000 + t1.tv_nsec < base)
      break;
  }
  int bad = 0, next = 0;
  while (next < N && (x = got(SIGRTMIN, 1000, 0)) != -1)
    bad += x != next++;
  ck(next == N && !bad, "many timers come in the order of their times", next * 1000L + bad);
  printf("timersig: %d failed\n", fails);
  return fails != 0;
}
