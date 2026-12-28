// sigaltstack(2) と、別のスタックで受けるハンドラ (カーネル: signal.rs の AltStack)。知らない印は EINVAL、小さければ ENOMEM、
// 使っているあいだは EPERM。SS_AUTODISARM ならハンドラの中では外れていて、戻ると戻る。ハンドラが uc_stack を書きかえれば、
// 戻ったときにそれになる。別のスタックからあふれたら SIGSEGV で終わる (x86_64)
// gcc -O2 -static -o altstack test/altstack.c (Linux でも通る)
#define _GNU_SOURCE
#include <alloca.h>
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <ucontext.h>
#include <unistd.h>

#ifndef SS_AUTODISARM
#define SS_AUTODISARM (1U << 31)
#endif
#ifdef __aarch64__
enum { MIN = 5120 };
#else
enum { MIN = 2048 };
#endif

static int n, fail;

static void ok(const char *what, int good) {
  n++;
  if (!good) {
    fail++;
    printf("FAIL %s (errno %d)\n", what, errno);
  }
}

static int sas(const stack_t *a, stack_t *b) {
  errno = 0;
  return syscall(SYS_sigaltstack, a, b);
}

static char big[65536] __attribute__((aligned(16))), other[65536] __attribute__((aligned(16)));
// raise は呼びもどさない (leaf) と gcc が思うので volatile
static volatile stack_t in_handler, uc_stack;
static volatile int set_errno, on_big, change;

static void handler(int sig, siginfo_t *si, void *ctx) {
  (void)si;
  char here;
  ucontext_t *uc = ctx;
  on_big = &here > big && &here < big + sizeof big;
  sas(0, (stack_t *)&in_handler);
  uc_stack = uc->uc_stack;
  stack_t s = {.ss_sp = other, .ss_size = sizeof other};
  set_errno = sas(&s, 0) ? errno : 0;
  if (change) uc->uc_stack = s;
  (void)sig;
}

#ifdef __x86_64__
static char *low;

/// 別のスタックの底の 256 バイト上まで使って、もう 1 つ受ける (枠は 256 バイトより大きい)
static void deep(int sig) {
  static int again;
  if (again++) _exit(3);
  char here;
  // (volatile: 使わないものとして消されないように。clang)
  volatile char *a = alloca(&here - low - 512);
  a[0] = 1;
  long r, sp;
  __asm__ volatile("mov %%rsp, %0" : "=r"(sp));
  if (sp < (long)low || sp > (long)low + 1024) _exit(4);
  __asm__ volatile("syscall" : "=a"(r) : "a"(SYS_tgkill), "D"(getpid()), "S"(syscall(SYS_gettid)), "d"(sig) : "rcx", "r11", "memory");
  _exit(5);
}
#endif

static void arm(int flags) {
  struct sigaction sa = {.sa_sigaction = handler, .sa_flags = SA_SIGINFO | flags};
  sigaction(SIGUSR1, &sa, 0);
}

static int off(void) {
  stack_t s = {.ss_flags = SS_DISABLE};
  return sas(&s, 0);
}

static void *thread(void *a) {
  // 新しいスレッドは、別のスタックを受けつがない
  sas(0, a);
  return 0;
}

int main(void) {
  stack_t s, got;
  off();
  ok("none", sas(0, &got) == 0 && got.ss_flags == SS_DISABLE && got.ss_size == 0 && !got.ss_sp);
  s = (stack_t){.ss_sp = big, .ss_size = sizeof big, .ss_flags = 4};
  ok("unknown flag", sas(&s, 0) == -1 && errno == EINVAL);
  s.ss_flags = SS_ONSTACK | SS_DISABLE;
  ok("both flags", sas(&s, 0) == -1 && errno == EINVAL);
  s.ss_flags = 0, s.ss_size = MIN - 1;
  ok("too small", sas(&s, 0) == -1 && errno == ENOMEM);
  s.ss_size = 0;
  ok("empty", sas(&s, 0) == -1 && errno == ENOMEM);
  ok("still none", sas(0, &got) == 0 && got.ss_flags == SS_DISABLE);
  s.ss_size = MIN;
  ok("the smallest", sas(&s, 0) == 0);
  ok("bad pointer", sas((void *)8, 0) == -1 && errno == EFAULT);
  s.ss_size = sizeof big, s.ss_flags = SS_ONSTACK;
  ok("SS_ONSTACK is accepted", sas(&s, &got) == 0 && got.ss_size == MIN && got.ss_flags == 0);
  ok("and reads as 0", sas(0, &got) == 0 && got.ss_flags == 0 && got.ss_size == sizeof big && got.ss_sp == big);

  // ふつうの別のスタック
  s.ss_flags = 0;
  sas(&s, 0);
  arm(SA_ONSTACK);
  raise(SIGUSR1);
  ok("on the stack", on_big && in_handler.ss_flags == SS_ONSTACK && set_errno == EPERM);
  ok("uc_stack", uc_stack.ss_sp == big && uc_stack.ss_size == sizeof big && uc_stack.ss_flags == 0);
  ok("back", sas(0, &got) == 0 && got.ss_flags == 0 && got.ss_sp == big);
  arm(0);
  raise(SIGUSR1);
  ok("without SA_ONSTACK", !on_big && in_handler.ss_flags == 0);
  sas(&s, 0);

  // SS_AUTODISARM
  s.ss_flags = SS_AUTODISARM;
  ok("autodisarm", sas(&s, 0) == 0 && sas(0, &got) == 0 && (unsigned)got.ss_flags == SS_AUTODISARM);
  arm(SA_ONSTACK);
  raise(SIGUSR1);
  ok("autodisarm: on the stack, already off", on_big && in_handler.ss_flags == SS_DISABLE && in_handler.ss_size == 0 && set_errno == 0);
  ok("autodisarm: uc_stack", uc_stack.ss_sp == big && (unsigned)uc_stack.ss_flags == SS_AUTODISARM);
  ok("autodisarm: back", sas(0, &got) == 0 && (unsigned)got.ss_flags == SS_AUTODISARM && got.ss_sp == big && got.ss_size == sizeof big);

  // uc_stack を書きかえる
  change = 1;
  raise(SIGUSR1);
  change = 0;
  ok("uc_stack changed", sas(0, &got) == 0 && got.ss_sp == other && got.ss_flags == 0);

  // スレッドと fork
  pthread_t t;
  pthread_create(&t, 0, thread, &got);
  pthread_join(t, 0);
  ok("a new thread has none", got.ss_flags == SS_DISABLE);
  pid_t c = fork();
  if (!c) _exit(sas(0, &got) || got.ss_sp != other);
  int st;
  waitpid(c, &st, 0);
  ok("fork keeps it", st == 0);

#ifdef __x86_64__
  // あふれる: 下に書けるメモリがあっても、書かずに SIGSEGV
  c = fork();
  if (!c) {
    struct rlimit no = {0, 0};
    setrlimit(RLIMIT_CORE, &no);
    low = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    low += 1 << 19;
    s = (stack_t){.ss_sp = low, .ss_size = 65536};
    if (sas(&s, 0)) _exit(1);
    struct sigaction sa = {.sa_handler = deep, .sa_flags = SA_ONSTACK | SA_NODEFER};
    sigaction(SIGUSR1, &sa, 0);
    raise(SIGUSR1);
    _exit(2);
  }
  waitpid(c, &st, 0);
  ok("overflow", WIFSIGNALED(st) && WTERMSIG(st) == SIGSEGV);
#endif
  ok("off", off() == 0 && sas(0, &got) == 0 && got.ss_flags == SS_DISABLE && !got.ss_sp);
  printf("altstack: %d checks, %d failed\n", n, fail);
  return fail != 0;
}
