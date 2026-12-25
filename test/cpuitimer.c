// setitimer の ITIMER_VIRTUAL (ユーザーの時間で SIGVTALRM) と ITIMER_PROF (ユーザーとシステムの時間で SIGPROF)、timer_create の
// SIGEV_THREAD と SIGEV_THREAD_ID の相手のたしかめ (カーネル: posix_timers.rs)。PHP の max_execution_time、Python の
// signal.setitimer、gprof が使う
// gcc -O2 -static -pthread -o cpuitimer test/cpuitimer.c (Linux でも通る)
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int n, fail;
static volatile int got[65], code;

static void ok(const char *what, int good) {
  n++;
  if (!good) {
    fail++;
    printf("FAIL %s (errno %d)\n", what, errno);
  }
}

static void h(int sig, siginfo_t *si, void *c) {
  (void)c;
  got[sig]++;
  code = si->si_code;
}

static long now_ms(clockid_t c) {
  struct timespec t;
  clock_gettime(c, &t);
  return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

/// CPU を ms だけ使う (sys なら、ほとんどをシステムコールで)
static void burn(int ms, int sys) {
  long end = now_ms(CLOCK_PROCESS_CPUTIME_ID) + ms;
  volatile unsigned x = 0;
  while (now_ms(CLOCK_PROCESS_CPUTIME_ID) < end)
    for (int i = 0; i < (sys ? 1000 : 100000); i++) {
      if (sys) syscall(SYS_getppid);
      else x = x * 31 + i;
    }
}

static void *burner(void *a) {
  (void)a;
  burn(300, 0);
  return 0;
}

static int set(int which, int first_ms, int every_ms, struct itimerval *old) {
  struct itimerval v = {{every_ms / 1000, every_ms % 1000 * 1000}, {first_ms / 1000, first_ms % 1000 * 1000}};
  errno = 0;
  return setitimer(which, &v, old);
}

static int create(int notify, int sig, int tid, timer_t *t) {
  struct sigevent e;
  memset(&e, 0, sizeof e);
  e.sigev_notify = notify, e.sigev_signo = sig;
  e._sigev_un._tid = tid;
  errno = 0;
  return syscall(SYS_timer_create, CLOCK_MONOTONIC, &e, t);
}

int main(void) {
  struct sigaction sa = {.sa_sigaction = h, .sa_flags = SA_SIGINFO | SA_RESTART};
  sigaction(SIGVTALRM, &sa, 0), sigaction(SIGPROF, &sa, 0), sigaction(SIGALRM, &sa, 0), sigaction(SIGUSR1, &sa, 0);
  struct itimerval v;

  ok("unknown timer", set(3, 1, 0, 0) == -1 && errno == EINVAL && getitimer(3, &v) == -1 && errno == EINVAL);
  ok("bad microseconds", setitimer(ITIMER_PROF, &(struct itimerval){{0, 0}, {0, 1000000}}, 0) == -1 && errno == EINVAL);
  ok("off at first", getitimer(ITIMER_VIRTUAL, &v) == 0 && !v.it_value.tv_sec && !v.it_value.tv_usec && !v.it_interval.tv_usec);

  // 眠っていても進まない
  ok("set", set(ITIMER_PROF, 50, 0, 0) == 0 && set(ITIMER_VIRTUAL, 50, 0, 0) == 0);
  usleep(300000);
  ok("sleeping does not count", !got[SIGPROF] && !got[SIGVTALRM]);
  ok("time left", getitimer(ITIMER_PROF, &v) == 0 && v.it_value.tv_sec == 0 && v.it_value.tv_usec > 0 && v.it_value.tv_usec <= 60000);
  burn(400, 0);
  ok("both once", got[SIGPROF] == 1 && got[SIGVTALRM] == 1 && code == SI_KERNEL);
  ok("stopped", getitimer(ITIMER_PROF, &v) == 0 && !v.it_value.tv_usec && !v.it_value.tv_sec);

  // くり返し。前のものが読める
  got[SIGPROF] = 0;
  set(ITIMER_PROF, 1000, 20, 0);
  ok("old value", set(ITIMER_PROF, 20, 20, &v) == 0 && v.it_interval.tv_usec == 20000 && (v.it_value.tv_sec == 1 || v.it_value.tv_usec > 800000));
  burn(600, 0);
  int k = got[SIGPROF];
  ok("many times", k >= 8 && k <= 40);
  set(ITIMER_PROF, 0, 0, 0);
  got[SIGPROF] = 0;
  burn(100, 0);
  ok("stopped again", !got[SIGPROF]);

  // プロセスの時間: ほかのスレッドの分も
  set(ITIMER_VIRTUAL, 150, 0, 0);
  got[SIGVTALRM] = 0;
  pthread_t t;
  pthread_create(&t, 0, burner, 0);
  pthread_join(t, 0);
  ok("other threads count", got[SIGVTALRM] == 1);

  // fork した子は受けつがない。exec は受けつぐ (sleep はならない)
  set(ITIMER_PROF, 100, 100, 0);
  pid_t c = fork();
  if (!c) _exit(getitimer(ITIMER_PROF, &v) || v.it_value.tv_usec || v.it_interval.tv_usec);
  int st;
  waitpid(c, &st, 0);
  ok("not inherited by fork", st == 0);
  set(ITIMER_PROF, 0, 0, 0);
  c = fork();
  if (!c) {
    // だれも受けとらなければ、終わる
    signal(SIGPROF, SIG_DFL);
    set(ITIMER_PROF, 50, 0, 0);
    burn(3000, 1);
    _exit(0);
  }
  waitpid(c, &st, 0);
  ok("SIGPROF kills", WIFSIGNALED(st) && WTERMSIG(st) == SIGPROF);

  // timer_create
  timer_t id;
  ok("SIGEV_THREAD", create(SIGEV_THREAD, SIGUSR1, 0, &id) == 0);
  struct itimerspec it = {{0, 0}, {0, 1000000}};
  syscall(SYS_timer_settime, id, 0, &it, 0);
  usleep(100000);
  ok("SIGEV_THREAD sends the signal", got[SIGUSR1] == 1 && code == SI_TIMER);
  syscall(SYS_timer_delete, id);
  ok("SIGEV_THREAD_ID to ourselves", create(SIGEV_THREAD_ID, SIGUSR1, syscall(SYS_gettid), &id) == 0);
  syscall(SYS_timer_delete, id);
  ok("SIGEV_THREAD_ID to another process", create(SIGEV_THREAD_ID, SIGUSR1, getppid(), &id) == -1 && errno == EINVAL);
  ok("SIGEV_THREAD_ID to nobody", create(SIGEV_THREAD_ID, SIGUSR1, 0, &id) == -1 && errno == EINVAL);
  ok("unknown notify", create(3, SIGUSR1, 0, &id) == -1 && errno == EINVAL);
  ok("bad place for the id", create(SIGEV_SIGNAL, SIGUSR1, 0, (timer_t *)8) == -1 && errno == EFAULT);
  printf("cpuitimer: %d checks, %d failed\n", n, fail);
  return fail != 0;
}
