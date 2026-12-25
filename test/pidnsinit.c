// PID の namespace の 1 番 (Linux の SIGNAL_UNKILLABLE): 受けると言っていないシグナルは届かない。中からは KILL と STOP も
// (自分から、子から、スレッドから、pidfd から)。外からは KILL と STOP だけ。フォールトでは終わる。
// test/ldiff.sh pidnsinit で Linux とくらべる
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int bad; // CI (vm-ctests) のため: Linux とちがう答えがあれば 1

static void is(const char *what, long got, long want) {
  printf("%s %ld\n", what, got);
  if (got != want) {
    printf("  want %ld\n", want);
    bad = 1;
  }
}

static volatile sig_atomic_t got;
static void on(int s) { got = s; }

static void nap(int ms) {
  struct timespec t = {ms / 1000, ms % 1000 * 1000000L};
  while (nanosleep(&t, &t) < 0 && errno == EINTR) {}
}

static int ended(pid_t p) {
  int st = 0;
  if (waitpid(p, &st, 0) != p) return -errno;
  return WIFSIGNALED(st) ? 1000 + WTERMSIG(st) : WEXITSTATUS(st);
}

// f を子で動かして、終わりかた (シグナルなら 1000 + 番号)
static int in_child(int (*f)(void)) {
  fflush(stdout);
  pid_t p = fork();
  if (p == 0) _exit(f());
  return ended(p);
}

static int from_child(void) {
  int r = 0;
  r |= kill(1, SIGTERM) ? 1 : 0;
  r |= kill(1, SIGKILL) ? 2 : 0;
  r |= kill(1, SIGSTOP) ? 4 : 0;
  int fd = syscall(SYS_pidfd_open, 1, 0);
  r |= syscall(SYS_pidfd_send_signal, fd, SIGKILL, NULL, 0) ? 8 : 0;
  return r;
}

static void *from_thread(void *a) {
  (void)a;
  kill(1, SIGKILL);
  syscall(SYS_tgkill, 1, 1, SIGKILL);
  syscall(SYS_tgkill, 1, syscall(SYS_gettid), SIGKILL);
  return NULL;
}

static int waits(void) {
  pause(); // 届かないものと、STOP と CONT では、もどらない
  return 3;
}

static int inside(void) {
  is("pid", getpid(), 1);
  is("self TERM", kill(1, SIGTERM), 0);
  is("self KILL", kill(1, SIGKILL), 0);
  is("self STOP", raise(SIGSTOP), 0);
  is("child TERM KILL STOP pidfd-KILL", in_child(from_child), 0);
  pthread_t t;
  pthread_create(&t, NULL, from_thread, NULL);
  is("thread KILL", pthread_join(t, NULL), 0);
  int p[2];
  if (pipe(p)) return 9;
  close(p[0]);
  is("SIGPIPE", write(p[1], "x", 1) < 0 ? errno : 0, EPIPE);
  // 受けると言ったものは届く
  signal(SIGUSR1, on);
  kill(1, SIGUSR1);
  is("handler", got, SIGUSR1);
  // ブロックしているあいだに来たものは、待てば受けとれる。待たずにブロックを外せば、消える
  sigset_t s;
  sigemptyset(&s);
  sigaddset(&s, SIGTERM);
  sigprocmask(SIG_BLOCK, &s, NULL);
  kill(1, SIGTERM);
  struct timespec z = {0, 0};
  is("sigtimedwait", sigtimedwait(&s, NULL, &z), SIGTERM);
  kill(1, SIGTERM);
  sigprocmask(SIG_UNBLOCK, &s, NULL);
  is("unblock", getpid(), 1);
  // 1 番でないものは、ふつうに終わる
  fflush(stdout);
  pid_t c = fork();
  if (c == 0) _exit(waits());
  kill(c, SIGTERM);
  is("pid 2", ended(c), 1000 + SIGTERM);
  fflush(stdout);
  return bad;
}

static int faults(void) {
  *(volatile int *)0 = 1;
  return 3;
}

// フォールトのシグナルをブロックしていても
static int blocked_fault(void) {
  sigset_t s;
  sigfillset(&s);
  sigprocmask(SIG_BLOCK, &s, NULL);
  return faults();
}

// 新しい namespace の 1 番として f を動かす
static pid_t first(int (*f)(void)) {
  if (unshare(CLONE_NEWUSER | CLONE_NEWPID)) {
    perror("unshare");
    _exit(99);
  }
  fflush(stdout);
  pid_t p = fork();
  if (p == 0) _exit(f());
  return p;
}

static int run_inside(void) { return ended(first(inside)); }
static int run_fault(void) { return ended(first(faults)) == 1000 + SIGSEGV; }
static int run_blocked(void) { return ended(first(blocked_fault)) == 1000 + SIGSEGV; }

static int outside(void) {
  pid_t p = first(waits);
  int st = 0;
  int sigs[] = {SIGTERM, SIGINT, SIGHUP, SIGABRT, SIGTSTP, SIGSEGV};
  for (unsigned i = 0; i < sizeof sigs / sizeof *sigs; i++) kill(p, sigs[i]);
  nap(50);
  is("outside TERM and others", waitpid(p, &st, WNOHANG | WUNTRACED), 0);
  kill(p, SIGSTOP);
  is("outside STOP", waitpid(p, &st, WUNTRACED) == p && WIFSTOPPED(st) ? WSTOPSIG(st) : -1, SIGSTOP);
  kill(p, SIGCONT);
  is("outside CONT", waitpid(p, &st, WCONTINUED) == p && WIFCONTINUED(st), 1);
  kill(p, SIGKILL);
  is("outside KILL", ended(p), 1000 + SIGKILL);
  fflush(stdout);
  return bad;
}

int main(void) {
  setvbuf(stdout, NULL, _IOFBF, 1 << 16);
  is("inside", in_child(run_inside), 0);
  is("outside", in_child(outside), 0);
  is("fault", in_child(run_fault), 1);
  is("blocked fault", in_child(run_blocked), 1);
  printf("pidnsinit: %s\n", bad ? "FAILED" : "ok");
  return bad;
}
