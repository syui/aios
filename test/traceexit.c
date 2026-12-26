// 終わりかけの親に PTRACE_TRACEME したもの (Linux の ptrace_traceme は、親が PF_EXITING なら、つながずに 0 を返す)。
// つないでしまうと、離す人がもういないので、終わりをだれも wait で受けとれないゾンビが残る。
//   1. 親が終わるのと同時に子が TRACEME して終わる (N 回、いくつも同時に): 子はみな、ひきとった人が wait で受けとれるか
//   2. 終わるプロセスのほかのスレッドが SEIZE したもの: 離されて、残らないか
// test/ldiff.sh traceexit で Linux とくらべる
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { ROUNDS = 400, AT_ONCE = 4 };

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static void spin(int n) {
  for (volatile int i = 0; i < n; i++) {}
}

/* 親と子が同じときに: 親は終わり、子は TRACEME して終わる */
static void traceme(atomic_int *go, int k) {
  pid_t p = fork();
  if (p == 0) {
    pid_t c = fork();
    if (c == 0) {
      atomic_fetch_add(go, 1);
      while (atomic_load(go) < 2) {}
      spin(k % 40 * 50);
      _exit(ptrace(PTRACE_TRACEME, 0, 0, 0) ? 2 : 3);
    }
    atomic_fetch_add(go, 1);
    while (atomic_load(go) < 2) {}
    _exit(1);
  }
}

static pid_t victim;
static atomic_int *start;
static void *seizer(void *a) {
  atomic_fetch_add(start, 1);
  while (atomic_load(start) < 2) {}
  spin((long)a % 40 * 50);
  ptrace(PTRACE_SEIZE, victim, 0, 0);
  return 0;
}

/* 子 (victim) を、終わるプロセスのスレッドが SEIZE する */
static void seize(atomic_int *go, int k) {
  if (fork()) return;
  victim = fork();
  if (victim == 0) {
    while (atomic_load(go) < 2) usleep(100);
    usleep(2000);
    _exit(3);
  }
  start = go;
  pthread_t t;
  pthread_create(&t, 0, seizer, (void *)(long)k);
  atomic_fetch_add(go, 1);
  while (atomic_load(go) < 2) {}
  _exit(1);
}

/* 1 回につき 2 つ (親と子) が終わる。みな受けとれるか */
static int round_of(void (*f)(atomic_int *, int), const char *what) {
  atomic_int *go = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  int got = 0, bad = 0, want = 0;
  for (int i = 0; i < ROUNDS / AT_ONCE; i++) {
    for (int j = 0; j < AT_ONCE; j++) atomic_store(&go[j], 0);
    for (int j = 0; j < AT_ONCE; j++) f(&go[j], i * AT_ONCE + j);
    want += 2 * AT_ONCE;
    double t = now();
    while (got < want && now() - t < 5) {
      int st;
      pid_t p = waitpid(-1, &st, WNOHANG);
      if (p > 0) got++, bad += !WIFEXITED(st) || (WEXITSTATUS(st) != 1 && WEXITSTATUS(st) != 3);
      else if (p < 0) break;
      else usleep(200);
    }
    if (got < want) break;
  }
  printf("%s: %s, %d of another status\n", what, got == want ? "every child was waited for" : "a child that nobody can wait for", bad);
  return got != want || bad;
}

int main(void) {
  setvbuf(stdout, 0, _IONBF, 0);
  prctl(PR_SET_CHILD_SUBREAPER, 1);
  int r = round_of(traceme, "TRACEME of a parent that exits");
  r |= round_of(seize, "SEIZE by a thread of a process that exits");
  return r;
}
