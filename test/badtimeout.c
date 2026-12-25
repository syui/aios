// 時間切れの timespec: 秒が負か、ns が 0 から 999999999 でなければ EINVAL (Linux の timespec64_valid)。とても先の時間は、
// あふれてすぐ終わったりせずに待つ
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/select.h>
#include <sys/sem.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/timerfd.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int sem, ep, tfd;
static timer_t timer;
static sigset_t set;
struct ts { long s, n; };

static long call(int k, struct ts *t) {
  struct ts it[2] = { { 0, 0 }, *t };
  struct sembuf b = { 0, -1, 0 };
  struct epoll_event e;
  int word = 0;
  switch (k) {
  case 0: return syscall(SYS_ppoll, 0L, 0L, t, 0L, 8L);
  case 1: return syscall(SYS_pselect6, 0L, 0L, 0L, 0L, t, 0L);
  case 2: return syscall(SYS_rt_sigtimedwait, &set, 0L, t, 8L);
  case 3: return syscall(SYS_semtimedop, sem, &b, 1L, t);
  case 4: return syscall(SYS_nanosleep, t, 0L);
  case 5: return syscall(SYS_clock_nanosleep, CLOCK_MONOTONIC, 0L, t, 0L);
  case 6: return syscall(SYS_epoll_pwait2, ep, &e, 1L, t, 0L, 8L);
  case 7: return syscall(SYS_futex, &word, 0L, 0L, t, 0L, 0L);
  case 8: return syscall(SYS_timer_settime, timer, 0L, it, 0L);
  case 9: return syscall(SYS_timerfd_settime, tfd, 0L, it, 0L);
  }
  return 0;
}
static const char *name[] = { "ppoll", "pselect6", "rt_sigtimedwait", "semtimedop", "nanosleep", "clock_nanosleep", "epoll_pwait2", "futex", "timer_settime", "timerfd_settime" };

static void ring(int sig) {}

int main(void) {
  struct ts wrong[] = { { -1, 0 }, { 0, -1 }, { 0, 1000000000 }, { 1L << 62, 1L << 62 } }, far[] = { { 0x7fffffffffffffff, 999999999 }, { 18446744074, 0 }, { 1L << 40, 0 } };
  int bad = 0;
  setvbuf(stdout, 0, _IOLBF, 0);
  struct sigevent ev = { .sigev_notify = SIGEV_NONE };
  sem = semget(IPC_PRIVATE, 1, 0600), ep = epoll_create1(0), tfd = timerfd_create(CLOCK_MONOTONIC, 0);
  sigemptyset(&set), sigaddset(&set, SIGUSR1), sigprocmask(SIG_BLOCK, &set, 0);
  struct sigaction sa = { .sa_handler = ring };
  sigaction(SIGALRM, &sa, 0);
  for (int k = 0; k < 10; k++) {
    // 1 つずつ子で: 戻ってこなければ殺す
    pid_t p = fork();
    if (p) {
      int st, n = 0;
      while (waitpid(p, &st, WNOHANG) == 0 && ++n < 500) usleep(10000);
      if (n >= 500) printf("FAIL: %s does not come back\n", name[k]), kill(p, SIGKILL), waitpid(p, &st, 0), st = 1;
      bad += st != 0;
      continue;
    }
    bad = 0;
    timer_create(CLOCK_MONOTONIC, &ev, &timer);
    for (int i = 0; i < 4; i++) {
      errno = 0;
      long r = call(k, &wrong[i]);
      if (r != -1 || errno != EINVAL) printf("FAIL: %s {%ld, %ld}: %ld (%s)\n", name[k], wrong[i].s, wrong[i].n, r, strerror(errno)), bad++;
    }
    for (int i = 0; i < 3; i++) {
      struct itimerval v = { { 0, 0 }, { 0, 50000 } };
      setitimer(ITIMER_REAL, &v, 0);
      errno = 0;
      long r = call(k, &far[i]);
      if (k < 8 ? r != -1 || errno != EINTR : r != 0) printf("FAIL: %s {%ld, %ld}: %ld (%s)\n", name[k], far[i].s, far[i].n, r, strerror(errno)), bad++;
      v.it_value.tv_usec = 0;
      setitimer(ITIMER_REAL, &v, 0);
    }
    fflush(stdout);
    _exit(bad);
  }
  semctl(sem, 0, IPC_RMID);
  printf(bad ? "badtimeout: %d bad\n" : "badtimeout: ok\n", bad);
  return bad != 0;
}
