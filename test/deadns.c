// 1 番が終わった PID の namespace では、もうだれも生まれない (Linux の alloc_pid の PIDNS_ADDING: ENOMEM)。
// fork のとちゅうで 1 番が終わっても、生まれた子はのこらない
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
#define CHECK(c, ...) do { if (!(c)) { bad++; printf("FAIL: " __VA_ARGS__); printf(" (errno %d)\n", errno); } } while (0)

static void after_init(void) {
  int st;
  if (unshare(CLONE_NEWUSER | CLONE_NEWPID)) { CHECK(0, "unshare"); return; }
  pid_t one = fork();
  if (!one) _exit(3);
  CHECK(one > 0 && waitpid(one, &st, 0) == one && WEXITSTATUS(st) == 3, "init of the namespace");
  for (int i = 0; i < 3; i++) {
    errno = 0;
    pid_t p = fork();
    if (!p) _exit(0);
    CHECK(p == -1 && errno == ENOMEM, "fork in a dead namespace: %d", p);
    if (p > 0) waitpid(p, &st, 0);
  }
}

// 中のものが fork しつづけるあいだに 1 番を殺す: みな終わって、パイプの書く口がのこらない
static void race(int round) {
  int p[2], ready[2], st;
  if (pipe(p) || pipe(ready)) { CHECK(0, "pipe"); return; }
  pid_t outer = fork();
  if (!outer) {
    if (unshare(CLONE_NEWUSER | CLONE_NEWPID)) _exit(1);
    pid_t one = fork();
    if (!one) {
      close(p[0]);
      for (int i = 0; i < 3; i++)
        if (!fork())
          for (;;) {
            pid_t c = fork();
            if (!c) _exit(0);
            if (c > 0) waitpid(c, 0, 0);
          }
      if (write(ready[1], "x", 1) != 1) _exit(1);
      for (;;) pause();
    }
    char c;
    if (read(ready[0], &c, 1) != 1) _exit(1);
    usleep(500 + round * 137 % 3000);
    kill(one, SIGKILL);
    waitpid(one, 0, 0);
    // 1 番が wait できたときには、中のものはもうだれもいない (zap_pid_ns_processes が待つ)
    close(p[1]);
    struct pollfd f = {p[0], POLLIN};
    _exit(poll(&f, 1, 0) == 1 && f.revents & POLLHUP ? 0 : 2);
  }
  close(p[1]);
  close(ready[1]);
  close(ready[0]);
  waitpid(outer, &st, 0);
  CHECK(WIFEXITED(st) && !WEXITSTATUS(st), "outer %x", st);
  // みな終われば EOF
  char c;
  alarm(10);
  ssize_t n = read(p[0], &c, 1);
  alarm(0);
  CHECK(n == 0, "someone is left in the namespace: %zd", n);
  close(p[0]);
}

static int go[2];
static void *stay(void *a) {
  char c;
  usleep(100000);
  // 代表のスレッドが終わっても、1 番はまだいる: 子を作れて、ほかのものも生きている
  pid_t k = fork();
  if (!k) _exit(7);
  int st = 0;
  if (k < 0 || waitpid(k, &st, 0) != k || WEXITSTATUS(st) != 7) _exit(4);
  if (kill(2, 0)) _exit(5);
  _exit(read(go[0], &c, 1) == 0 ? 6 : 9);
}

static void leader_leaves(void) {
  int st;
  if (pipe(go)) return;
  if (!fork()) {
    if (unshare(CLONE_NEWUSER | CLONE_NEWPID)) _exit(1);
    pid_t one = fork();
    if (!one) {
      pthread_t t;
      close(go[1]);
      if (!fork()) for (;;) pause();
      pthread_create(&t, 0, stay, 0);
      syscall(SYS_exit, 0);
    }
    close(go[0]);
    usleep(300000);
    close(go[1]);
    waitpid(one, &st, 0);
    _exit(WIFEXITED(st) ? WEXITSTATUS(st) : 100 + WTERMSIG(st));
  }
  close(go[0]);
  close(go[1]);
  wait(&st);
  CHECK(WEXITSTATUS(st) == 9 || WEXITSTATUS(st) == 6, "the leader thread of init left: %x", st);
}

int main(void) {
  setvbuf(stdout, 0, _IONBF, 0);
  signal(SIGALRM, SIG_DFL);
  if (!fork()) {
    after_init();
    _exit(bad);
  }
  int st;
  wait(&st);
  if (st) bad++;
  leader_leaves();
  for (int i = 0; i < 40; i++) race(i);
  printf(bad ? "deadns: %d bad\n" : "deadns: ok\n", bad);
  return bad != 0;
}
