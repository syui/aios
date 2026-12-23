// membarrier(2) が Linux と同じか (kernel/src/membarrier.rs)
//   答え       QUERY、知らないもの、flags、頼まずに使うと EPERM、fork は受けつぎ、exec で消え、スレッドは分けあう
//   バリア     片方は「書いて、読む」だけ、もう片方が「書いて、membarrier、読む」。両方が相手の書く前を見ることはない
//              (何もしない membarrier でも、呼ぶ手間のあいだに見えてしまって、まず落ちない)
//   届くか     だから、走っているスレッドがいるときの 1 回が、ただの呼び出しよりずっと長いことも見る (割り込みの往復)
#define _GNU_SOURCE
#include <errno.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { QUERY = 0, GLOBAL = 1, GLOBAL_EXP = 2, REG_GLOBAL = 4, PRIV = 8, REG_PRIV = 16, SYNC = 32, REG_SYNC = 64, RSEQ = 128, REG_RSEQ = 256, GET = 512 };
static int fails;
static void check(const char *name, int ok) {
  printf("%s %s\n", ok ? "ok" : "FAIL", name);
  fails += !ok;
}
static long mb(int cmd, unsigned flags) {
  long r = syscall(SYS_membarrier, cmd, flags, 0);
  return r < 0 ? -errno : r;
}
static int child(int (*f)(void)) {
  fflush(stdout);
  pid_t k = fork();
  if (!k) {
    int r = f();
    fflush(stdout);
    _exit(r);
  }
  int st = -1;
  waitpid(k, &st, 0);
  return WIFEXITED(st) ? WEXITSTATUS(st) : -1;
}
static char *self;
static int inherited(void) { return mb(GET, 0) == (REG_GLOBAL | REG_PRIV | REG_SYNC) && mb(PRIV, 0) == 0; }
static int after_exec(void) {
  execl(self, self, "exec", (char *)0);
  return 99;
}
static void *reg_thread(void *a) { return (void *)mb(REG_PRIV, 0); }

// 1 組 1 行に分ける
static struct { _Alignas(128) atomic_int v; } x, y, turn, done, stop;
static int seen;
static void *plain(void *a) {
  for (int n = 1; n <= *(int *)a; n++) {
    while (atomic_load_explicit(&turn.v, memory_order_acquire) != n)
      ;
    atomic_store_explicit(&x.v, 1, memory_order_relaxed);
    atomic_signal_fence(memory_order_seq_cst);
    seen = atomic_load_explicit(&y.v, memory_order_relaxed);
    atomic_store_explicit(&done.v, n, memory_order_release);
  }
  return 0;
}
// 両方が 0 を見た回数
static int both(int cmd, int rounds) {
  pthread_t t;
  int bad = 0;
  turn.v = done.v = 0;
  pthread_create(&t, 0, plain, &rounds);
  for (int n = 1; n <= rounds; n++) {
    x.v = y.v = 0;
    atomic_store_explicit(&turn.v, n, memory_order_release);
    for (volatile int i = 0; i < n % 97; i++)
      ;
    atomic_store_explicit(&y.v, 1, memory_order_relaxed);
    atomic_signal_fence(memory_order_seq_cst);
    if (cmd)
      mb(cmd, 0);
    int mine = atomic_load_explicit(&x.v, memory_order_relaxed);
    while (atomic_load_explicit(&done.v, memory_order_acquire) != n)
      ;
    bad += !mine && !seen;
  }
  pthread_join(t, 0);
  return bad;
}
static void *spin(void *a) {
  while (!stop.v)
    ;
  return 0;
}
static int by_size(const void *a, const void *b) {
  long x = *(const long *)a, y = *(const long *)b;
  return (x > y) - (x < y);
}
// 1 回の時間 (ns)。50 回ずつ 41 回測って、まんなかのもの
static long each(int cmd) {
  long t[41];
  for (int r = 0; r < 41; r++) {
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (int i = 0; i < 50; i++)
      mb(cmd, 0);
    clock_gettime(CLOCK_MONOTONIC, &b);
    t[r] = ((b.tv_sec - a.tv_sec) * 1000000000L + b.tv_nsec - a.tv_nsec) / 50;
  }
  qsort(t, 41, sizeof *t, by_size);
  return t[20];
}
// 8 つのスレッドで互いに頼みあう。あいだに、カーネルの中で待つことのあるもの (umask) も呼ぶ
static void *storm(void *a) {
  long bad = 0;
  for (int i = 0; i < 1000; i++) {
    bad += mb(i & 1 ? PRIV : i & 2 ? SYNC : GLOBAL_EXP, 0) != 0;
    umask(022);
  }
  return (void *)bad;
}
static int each_other(void) {
  pthread_t t[8];
  void *r;
  long bad = 0;
  for (int i = 0; i < 8; i++)
    pthread_create(t + i, 0, storm, 0);
  for (int i = 0; i < 8; i++)
    pthread_join(t[i], &r), bad += (long)r;
  return bad == 0;
}
// membarrier の引数を見るフィルタをつけて (aios では、大きなロックを持って待つ道になる)
static int filtered(void) {
  struct sock_filter f[] = {
      BPF_STMT(BPF_LD | BPF_W | BPF_ABS, 0),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_membarrier, 0, 3),
      BPF_STMT(BPF_LD | BPF_W | BPF_ABS, 16),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 7777, 0, 1),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EDOM),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
  };
  struct sock_fprog g = {sizeof f / sizeof *f, f};
  if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) || prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &g))
    return 2;
  return mb(7777, 0) == -EDOM && each_other();
}
static void pin(int nth) {
  cpu_set_t all, one;
  CPU_ZERO(&one);
  sched_getaffinity(0, sizeof all, &all);
  for (int c = 0; c < CPU_SETSIZE; c++)
    if (CPU_ISSET(c, &all) && !nth--)
      CPU_SET(c, &one);
  sched_setaffinity(0, sizeof one, &one);
}
static void *spin1(void *a) {
  pin(1);
  return spin(a);
}
static int reaches(void) {
  pthread_t t;
  pthread_create(&t, 0, spin1, 0);
  usleep(20000);
  pin(0);
  // 相手の CPU をほかの仕事が使っているあいだは速いので、3 回まで。エミュレーションでは呼び出しだけでも遅いので、1.3 倍から
  long call, priv;
  int ok = 0;
  for (int i = 0; i < 3 && !ok; i++) {
    call = each(QUERY), priv = each(PRIV);
    ok = priv > call + call * 3 / 10;
  }
  stop.v = 1;
  pthread_join(t, 0);
  printf("a call %ld ns, with a busy thread %ld ns, alone %ld ns\n", call, priv, each(PRIV));
  return ok;
}

int main(int c, char **v) {
  if (c > 1 && !strcmp(v[1], "exec"))
    return mb(GET, 0) == 0 && mb(PRIV, 0) == -EPERM ? 7 : 1;
  setvbuf(stdout, 0, _IOLBF, 0);
  self = v[0];
  // RSEQ の 2 つは、カーネルの CONFIG_RSEQ による
  check("query", (mb(QUERY, 0) & ~(RSEQ | REG_RSEQ)) == (GLOBAL | GLOBAL_EXP | REG_GLOBAL | PRIV | REG_PRIV | SYNC | REG_SYNC | GET));
  check("unknown", mb(-1, 0) == -EINVAL && mb(3, 0) == -EINVAL && mb(1024, 0) == -EINVAL);
  check("flags", mb(QUERY, 1) == -EINVAL && mb(PRIV, 1) == -EINVAL && mb(REG_PRIV, 2) == -EINVAL);
  check("not registered", mb(GET, 0) == 0 && mb(PRIV, 0) == -EPERM && mb(SYNC, 0) == -EPERM);
  check("global", mb(GLOBAL, 0) == 0 && mb(GLOBAL_EXP, 0) == 0);
  check("register sync core", mb(REG_SYNC, 0) == 0 && mb(SYNC, 0) == 0 && mb(PRIV, 0) == -EPERM);
  check("says private too", mb(GET, 0) == (REG_PRIV | REG_SYNC));
  pthread_t t;
  void *r = (void *)1;
  pthread_create(&t, 0, reg_thread, 0);
  pthread_join(t, &r);
  check("register in a thread", !r && mb(PRIV, 0) == 0 && mb(REG_PRIV, 0) == 0);
  check("register global", mb(REG_GLOBAL, 0) == 0 && mb(GET, 0) == (REG_GLOBAL | REG_PRIV | REG_SYNC));
  check("fork", child(inherited) == 1);
  check("exec", child(after_exec) == 7);
  if (sysconf(_SC_NPROCESSORS_ONLN) > 1) {
    int none = both(0, 20000);
    printf("without it: %d of 20000\n", none);
    check("private", both(PRIV, 20000) == 0);
    check("sync core", both(SYNC, 20000) == 0);
    check("global expedited", both(GLOBAL_EXP, 20000) == 0);
  }
  check("each other", each_other());
  check("each other, with a seccomp filter", child(filtered) == 1);
  if (sysconf(_SC_NPROCESSORS_ONLN) > 1)
    check("reaches a busy thread", child(reaches) == 1);
  printf("%d failed\n", fails);
  return fails;
}
