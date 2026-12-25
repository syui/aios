// 代表のスレッド (main) だけが先に終わっても、プロセスはつづく (pthread_exit を main で)。と、プロセスに来たシグナルは、
// どのスレッドも止めていれば、あとで受けられるようになったスレッドがどれでも受ける
// 使い方: deadleader (引数 1 つは、exec した先のたしかめ)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int bad;
#define CHECK(c, ...) do { int e_ = errno; if (!(c)) { bad++; printf("FAIL %d: ", __LINE__); printf(__VA_ARGS__); printf(" (%s)\n", strerror(e_)); } } while (0)

static volatile int hits, hit_tid;
static void hit(int sig) { hits++, hit_tid = gettid(); }

static char leader_state(void) {
  char b[512] = { 0 }, f[64];
  snprintf(f, sizeof f, "/proc/%d/task/%d/stat", getpid(), getpid());
  int d = open(f, O_RDONLY);
  read(d, b, sizeof b - 1);
  close(d);
  char *p = strrchr(b, ')');
  return p ? p[2] : '?';
}

static int how;
static void *rest(void *a) {
  int st, r = 0;
  for (int i = 0; i < 200 && leader_state() != 'Z'; i++) usleep(1000);
  if (leader_state() != 'Z') printf("FAIL: the leader is %c\n", leader_state()), r = 40;
  // プロセスに来たシグナルは、のこったスレッドに
  signal(SIGUSR1, hit);
  kill(getpid(), SIGUSR1);
  for (int i = 0; i < 200 && !hits; i++) usleep(1000);
  if (hits != 1 || hit_tid != gettid()) printf("FAIL: %d signals\n", hits), r = 41;
  signal(SIGALRM, hit);
  hits = 0;
  alarm(1);
  for (int i = 0; i < 3000 && !hits; i++) usleep(1000);
  if (hits != 1) printf("FAIL: no alarm\n"), r = 42;
  pid_t k = fork();
  if (!k) _exit(getppid() == getpid() ? 1 : 11);
  if (waitpid(k, &st, 0) != k || WEXITSTATUS(st) != 11) printf("FAIL: a child of the rest: %x\n", st), r = 43;
  if (r) exit(r);
  switch (how) {
  case 0: syscall(SYS_exit, 7);
  case 1: exit(9);
  case 2: execl("/proc/thread-self/exe", "deadleader", "again", (char *)0); exit(44);
  default: for (;;) pause();
  }
}

static pid_t start(int h) {
  pid_t p = fork();
  if (p) return p;
  how = h;
  pthread_t t;
  sigset_t s;
  // exec したあとのマスクは、exec したスレッドのもの
  sigemptyset(&s);
  sigaddset(&s, SIGUSR2);
  pthread_create(&t, 0, rest, 0);
  pthread_sigmask(SIG_BLOCK, &s, 0);
  syscall(SYS_exit, 5);
  _exit(99);
}

static void left(void) {
  int st;
  pid_t p = start(0);
  usleep(300000);
  CHECK(waitpid(p, &st, WNOHANG) == 0, "the process ended with its leader");
  CHECK(waitpid(p, &st, 0) == p && WIFEXITED(st) && WEXITSTATUS(st) == 7, "the status of the last thread: %x", st);
  p = start(1);
  CHECK(waitpid(p, &st, 0) == p && WIFEXITED(st) && WEXITSTATUS(st) == 9, "exit from the rest: %x", st);
  p = start(2);
  CHECK(waitpid(p, &st, 0) == p && WIFEXITED(st) && WEXITSTATUS(st) == 12, "exec from the rest: %x", st);
  p = start(3);
  usleep(1500000);
  CHECK(!kill(p, SIGSTOP) && waitpid(p, &st, WUNTRACED) == p && WIFSTOPPED(st), "stop: %x", st);
  CHECK(!kill(p, SIGCONT) && waitpid(p, &st, WCONTINUED) == p && WIFCONTINUED(st), "continue: %x", st);
  kill(p, SIGTERM);
  CHECK(waitpid(p, &st, 0) == p && WIFSIGNALED(st) && WTERMSIG(st) == SIGTERM, "SIGTERM: %x", st);
  p = start(3);
  usleep(200000);
  kill(p, SIGKILL);
  CHECK(waitpid(p, &st, 0) == p && WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL, "SIGKILL: %x", st);
}

static volatile int step;
static void *other(void *a) {
  sigset_t s, w;
  siginfo_t in;
  struct timespec t = { 1, 0 };
  sigemptyset(&s);
  sigaddset(&s, SIGUSR1), sigaddset(&s, SIGUSR2), sigaddset(&s, SIGRTMIN);
  while (step != 1) usleep(1000);
  CHECK(!sigpending(&w) && sigismember(&w, SIGUSR1) && sigismember(&w, SIGUSR2), "sigpending in another thread");
  int r = sigtimedwait(&s, &in, &t);
  CHECK(r == SIGUSR1, "sigtimedwait in another thread: %d", r);
  hits = 0;
  pthread_sigmask(SIG_UNBLOCK, &s, 0);
  CHECK(hits == 3 && hit_tid == gettid(), "unblocked in another thread: %d", hits);
  CHECK(!sigpending(&w) && !sigismember(&w, SIGUSR2) && !sigismember(&w, SIGRTMIN), "still pending");
  return 0;
}

static void pending(void) {
  sigset_t s;
  pthread_t t;
  sigemptyset(&s);
  sigaddset(&s, SIGUSR1), sigaddset(&s, SIGUSR2), sigaddset(&s, SIGRTMIN);
  signal(SIGUSR1, hit), signal(SIGUSR2, hit), signal(SIGRTMIN, hit);
  pthread_sigmask(SIG_BLOCK, &s, 0);
  pthread_create(&t, 0, other, 0);
  kill(getpid(), SIGUSR1), kill(getpid(), SIGUSR2), kill(getpid(), SIGRTMIN), kill(getpid(), SIGRTMIN);
  step = 1;
  pthread_join(t, 0);
  pthread_sigmask(SIG_UNBLOCK, &s, 0);
  CHECK(hits == 3, "%d signals, not 3", hits);
}

int main(int c, char **v) {
  setvbuf(stdout, 0, _IONBF, 0);
  if (c > 1) {
    sigset_t s;
    sigprocmask(SIG_BLOCK, 0, &s);
    _exit(getpid() == gettid() && !sigismember(&s, SIGUSR2) && !sigismember(&s, SIGINT) ? 12 : 13);
  }
  pid_t p = fork();
  if (!p) {
    pending();
    _exit(bad);
  }
  int st;
  waitpid(p, &st, 0);
  if (st) bad++;
  left();
  printf(bad ? "deadleader: %d bad\n" : "deadleader: ok\n", bad);
  return bad != 0;
}
