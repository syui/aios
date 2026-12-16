// ユーザーのベクタのレジスタ (aarch64 は v0-v31、x86_64 は ymm0-15、AVX がなければ xmm0-15) が混ざらないか。
// プロセスとスレッドを CPU の数の 3 倍走らせ、どれも自分だけの値を全部のレジスタに入れて、アセンブリの中で
//   spin     しばらく回る (タイマの割り込みでほかに切りかわる)
//   yield    sched_yield をくりかえす (システムコールの中で切りかわり、ほかの CPU へ移ることもある)
//   signal   回っているあいだに、レジスタをみな書きかえるシグナルのハンドラが来る
// のあとに、全部のレジスタがもとのままか見る。1 行に ok NAME か FAIL NAME、おしまいに fpregs: N failed
#define _GNU_SOURCE
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifdef __x86_64__
#define REGS 16
#define WIDTH 32
static int avx;
#define EACH(F) F(0) F(1) F(2) F(3) F(4) F(5) F(6) F(7) F(8) F(9) F(10) F(11) F(12) F(13) F(14) F(15)
#define S(x) #x
#define YLD(n) "vmovdqu " S(n) "*32(%[in]), %%ymm" S(n) "\n"
#define YST(n) "vmovdqu %%ymm" S(n) ", " S(n) "*32(%[out])\n"
#define XLD(n) "movdqu " S(n) "*32(%[in]), %%xmm" S(n) "\n"
#define XST(n) "movdqu %%xmm" S(n) ", " S(n) "*32(%[out])\n"
#define CLOB "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7", "xmm8", "xmm9", "xmm10", "xmm11", "xmm12", "xmm13", "xmm14", "xmm15"
// nr が負なら n 回まわるだけ、でなければ n 回そのシステムコールを
#define BODY(LD, ST)                                                                                                             \
  asm volatile(EACH(LD) "1: test %[nr], %[nr]\n js 2f\n mov %[nr], %%rax\n syscall\n 2: pause\n dec %[n]\n jnz 1b\n" EACH(ST)     \
               : [n] "+r"(n)                                                                                                      \
               : [in] "r"(in), [out] "r"(out), [nr] "r"(nr)                                                                       \
               : "rax", "rcx", "r11", "cc", "memory", CLOB)
static void hold(const uint8_t *in, uint8_t *out, long n, long nr) {
  if (avx)
    BODY(YLD, YST);
  else
    BODY(XLD, XST);
}
static int width(void) { return avx ? 32 : 16; }
#else
#define REGS 32
#define WIDTH 16
static void hold(const uint8_t *in, uint8_t *out, long n, long nr) {
  register const uint8_t *i asm("x9") = in;
  register uint8_t *o asm("x10") = out;
  register long c asm("x11") = n, k asm("x12") = nr;
  asm volatile("ld1 {v0.16b-v3.16b}, [x9], #64\n ld1 {v4.16b-v7.16b}, [x9], #64\n ld1 {v8.16b-v11.16b}, [x9], #64\n"
               "ld1 {v12.16b-v15.16b}, [x9], #64\n ld1 {v16.16b-v19.16b}, [x9], #64\n ld1 {v20.16b-v23.16b}, [x9], #64\n"
               "ld1 {v24.16b-v27.16b}, [x9], #64\n ld1 {v28.16b-v31.16b}, [x9], #64\n"
               "1: tbnz x12, #63, 2f\n mov x8, x12\n svc #0\n 2: yield\n subs x11, x11, #1\n b.ne 1b\n"
               "st1 {v0.16b-v3.16b}, [x10], #64\n st1 {v4.16b-v7.16b}, [x10], #64\n st1 {v8.16b-v11.16b}, [x10], #64\n"
               "st1 {v12.16b-v15.16b}, [x10], #64\n st1 {v16.16b-v19.16b}, [x10], #64\n st1 {v20.16b-v23.16b}, [x10], #64\n"
               "st1 {v24.16b-v27.16b}, [x10], #64\n st1 {v28.16b-v31.16b}, [x10], #64\n"
               : "+r"(i), "+r"(o), "+r"(c), "+r"(k)
               :
               : "x0", "x8", "cc", "memory", "v0", "v1", "v2", "v3", "v4", "v5", "v6", "v7", "v8", "v9", "v10", "v11", "v12", "v13", "v14", "v15",
                 "v16", "v17", "v18", "v19", "v20", "v21", "v22", "v23", "v24", "v25", "v26", "v27", "v28", "v29", "v30", "v31");
}
static int width(void) { return 16; }
#endif

static volatile int got;
static double until;

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

// 自分だけの値で回って、変わっていたレジスタの数
static int once(uint32_t seed, long n, long nr) {
  uint8_t in[REGS * WIDTH], out[REGS * WIDTH];
  for (int i = 0; i < REGS * WIDTH; i += 4) {
    seed = seed * 1664525 + 1013904223;
    memcpy(in + i, &seed, 4);
  }
  memset(out, 0, sizeof out);
  hold(in, out, n, nr);
  int bad = 0;
  for (int r = 0; r < REGS; r++)
    bad += memcmp(in + r * WIDTH, out + r * WIDTH, width()) != 0;
  return bad;
}

static void on_signal(int s) {
  uint8_t junk[REGS * WIDTH], out[REGS * WIDTH];
  memset(junk, 0xa5 ^ s, sizeof junk);
  hold(junk, out, 1, -1);
  got++;
}

static long n_of, nr_of;
static void *worker(void *a) {
  long me = (long)a, bad = 0;
  for (uint32_t k = 1; now() < until; k++)
    bad += once(me * 7919 + k * 104729, n_of, nr_of);
  return (void *)bad;
}

static int run(int jobs, double secs, long n, long nr) {
  n_of = n, nr_of = nr, until = now() + secs;
  long bad = 0;
  // 半分はプロセス (1 つずつ)、半分はスレッド
  pid_t c[64];
  pthread_t t[64];
  for (int i = 0; i < jobs; i++)
    if (i % 2) {
      if ((c[i] = fork()) == 0)
        _exit(worker((void *)(long)(i + 1)) != NULL);
    } else {
      c[i] = 0;
    }
  for (int i = 0; i < jobs; i += 2)
    pthread_create(&t[i], NULL, worker, (void *)(long)(i + 1));
  for (int i = 0; i < jobs; i++) {
    void *r = NULL;
    int s = 0;
    if (i % 2)
      waitpid(c[i], &s, 0);
    else
      pthread_join(t[i], &r);
    bad += s != 0 || r != NULL;
  }
  return bad;
}

static int fails;
static void check(const char *name, int bad) {
  printf("%s %s (%d registers of %d bytes)\n", bad ? "FAIL" : "ok", name, REGS, width());
  fails += bad != 0;
}

int main(void) {
#ifdef __x86_64__
  avx = __builtin_cpu_supports("avx");
#endif
  int jobs = sysconf(_SC_NPROCESSORS_ONLN) * 3;
  if (jobs > 64)
    jobs = 64;
  setvbuf(stdout, NULL, _IONBF, 0);
  check("spin", run(jobs, 1.5, 200000, -1));
  check("yield", run(jobs, 1.5, 50, SYS_sched_yield));
  struct sigaction sa = {.sa_handler = on_signal};
  sigaction(SIGALRM, &sa, NULL);
  struct itimerval it = {{0, 500}, {0, 500}};
  setitimer(ITIMER_REAL, &it, NULL);
  until = now() + 1;
  int bad = worker((void *)99) != NULL;
  memset(&it, 0, sizeof it);
  setitimer(ITIMER_REAL, &it, NULL);
  check("signal", bad || got < 10);
  printf("fpregs: %d failed\n", fails);
  return fails != 0;
}
