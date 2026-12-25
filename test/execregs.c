// スレッドごとの TLS のレジスタ (x86_64 の FS と GS の土台、arm64 の TPIDR_EL0) と、浮動小数の設定 (丸めかた): プロセスとスレッドの
// 切りかえで混ざらず、fork で受けつぎ、exec ではじめの形にもどる。x86_64 ではシグナルのハンドラも、はじめの形から (Linux と同じ)
// gcc -O2 -static -pthread -o execregs test/execregs.c
#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static int fails;
static void check(const char *what, long got, long want) {
  int ok = got == want;
  printf("%s: %s: %#lx%s", ok ? "ok" : "FAIL", what, got, ok ? "\n" : "");
  if (!ok) printf(" (want %#lx)\n", want);
  fails += !ok;
}

#ifdef __x86_64__
// 丸めかた (MXCSR と x87 の 2 ビット) を下向きに
static void set_round(void) {
  uint32_t m = 0x1f80 | 0x2000;
  uint16_t c = 0x37f | 0x400;
  asm volatile("ldmxcsr %0\n\tfldcw %1" : : "m"(m), "m"(c));
}
static long get_round(void) {
  uint32_t m;
  uint16_t c;
  asm volatile("stmxcsr %0\n\tfnstcw %1" : "=m"(m), "=m"(c));
  return (long)(m & ~0x3f) << 16 | c;
}
#define ROUND_DEFAULT 0x1f80037fL
#define ROUND_DOWN 0x3f80077fL
#define TLS_NOTE NT_PRSTATUS
#define TLS_AT 21
#else
static void set_round(void) { asm volatile("msr fpcr, %0" : : "r"(2L << 22)); }
static long get_round(void) { long v; asm volatile("mrs %0, fpcr" : "=r"(v)); return v; }
#define ROUND_DEFAULT 0L
#define ROUND_DOWN (2L << 22)
#define TLS_NOTE NT_ARM_TLS
#define TLS_AT 0
#endif

static void rounds(char *self) {
  set_round();
  check("rounding: set", get_round(), ROUND_DOWN);
  pid_t c = fork();
  if (!c) _exit(get_round() == ROUND_DOWN ? 3 : 4);
  int st;
  waitpid(c, &st, 0);
  check("rounding: the fork has it", WEXITSTATUS(st), 3);
  c = fork();
  if (!c) {
    ptrace(PTRACE_TRACEME, 0, 0, 0);
    execl(self, self, "round", NULL);
    _exit(9);
  }
  // exec したばかりで止まったところ
  waitpid(c, &st, 0);
  check("exec stop", st, SIGTRAP << 8 | 0x7f);
  uint64_t r[64];
  memset(r, 0xaa, sizeof r);
  struct iovec v = {r, sizeof r};
  check("exec stop: registers", ptrace(PTRACE_GETREGSET, c, TLS_NOTE, &v), 0);
  check("exec stop: TLS", r[TLS_AT], 0);
#ifdef __x86_64__
  check("exec stop: GS base", r[22], 0);
  check("exec stop: orig_rax", r[15], SYS_execve);
#endif
  ptrace(PTRACE_CONT, c, 0, 0);
  waitpid(c, &st, 0);
  check("rounding: exec starts afresh", st, 0);
}

#ifdef __x86_64__
static long sys2(long nr, long a, long b) { long r = syscall(nr, a, b); return r < 0 ? -errno : r; }
static int setgs(unsigned long v) { return sys2(SYS_arch_prctl, 0x1001, v); }
static unsigned long gs(void) { unsigned long v = 1; long r = sys2(SYS_arch_prctl, 0x1004, (long)&v); return r ? r : v; }
static unsigned long gs0(void) { unsigned long v; asm volatile("mov %%gs:0, %0" : "=r"(v)); return v; }

static unsigned long words[8];

// CPU を分けあいながら、自分の GS がかわらないか
static long loop(int i, int fsgsbase) {
  long bad = 0;
  words[i] = 100 + i;
  if (fsgsbase) asm volatile("wrgsbase %0" : : "r"(&words[i])); else setgs((long)&words[i]);
  for (int k = 0; k < 3000; k++) {
    sched_yield();
    if (gs0() != 100u + i) bad++;
  }
  return bad;
}
static int fsgs;
static void *thread(void *a) { return (void *)loop((long)a, fsgs); }

static long handler_round = -1;
static void handler(int s) { (void)s; handler_round = get_round(); }

static void segments(void) {
  fsgs = getauxval(AT_HWCAP2) >> 1 & 1;
  cpu_set_t one, old;
  sched_getaffinity(0, sizeof old, &old);
  CPU_ZERO(&one);
  CPU_SET(0, &one);
  sched_setaffinity(0, sizeof one, &one);
  check("GS base at first", gs(), 0);
  check("ARCH_SET_GS: a kernel address", setgs(1UL << 47), -EPERM);
  check("arch_prctl: unknown", sys2(SYS_arch_prctl, 0x1005, 0), -EINVAL);
  words[0] = 100;
  check("ARCH_SET_GS", setgs((long)words), 0);
  check("ARCH_GET_GS", gs() == (unsigned long)words, 1);
  check("%gs:0", gs0(), 100);
  // ほかのプロセスとスレッド
  pid_t c[3];
  for (int i = 0; i < 3; i++) {
    c[i] = fork();
    if (!c[i]) {
      if (gs() != (unsigned long)words || gs0() != 100) _exit(50);
      _exit(loop(i + 1, fsgs) != 0);
    }
  }
  long bad = 0;
  for (int k = 0; k < 3000; k++) sched_yield(), bad += gs0() != 100;
  check("GS of the parent", bad, 0);
  for (int i = 0; i < 3; i++) {
    int st;
    waitpid(c[i], &st, 0);
    check("GS of a child", st, 0);
  }
  pthread_t t[3];
  for (long i = 0; i < 3; i++) pthread_create(&t[i], NULL, thread, (void *)(i + 4));
  for (int i = 0; i < 3; i++) {
    void *r;
    pthread_join(t[i], &r);
    check("GS of a thread", (long)r, 0);
  }
  check("GS after them", gs() == (unsigned long)words, 1);
  sched_setaffinity(0, sizeof old, &old);
  // ハンドラは、はじめの丸めかたで。もどると、もとの
  signal(SIGUSR1, handler);
  set_round();
  raise(SIGUSR1);
  check("rounding in a handler", handler_round, ROUND_DEFAULT);
  check("rounding after it", get_round(), ROUND_DOWN);
}
#else
static void segments(void) {}
#endif

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IOLBF, 0);
  if (argc > 1) return get_round() == ROUND_DEFAULT ? 0 : 5;
  segments();
  rounds("/proc/self/exe");
  printf("execregs: %d failed\n", fails);
  return fails != 0;
}
