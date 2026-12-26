// フレームポインタ (aarch64 の x29、x86_64 の rbp) にカーネルの番地の形の値を入れてシステムコールをしても、カーネルのスタックの
// たどり (heap.rs の callers_from: メモリの調べもののとき、返した人を覚える) が、その値の先を読まない。
// 前は、ヒープの調べもの (/proc/ai/ctl の heap poison on) のあいだ、これでカーネルが止まった。root で (でなければ、ふつうの
// カーネルのまま、同じことをするだけ)。1 行に ok、おしまいに N failed
#define _GNU_SOURCE
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <unistd.h>

static long sys(long fp, long n, long a, long b, long c, long d) {
#ifdef __aarch64__
  register long x8 asm("x8") = n, x0 asm("x0") = a, x1 asm("x1") = b, x2 asm("x2") = c, x3 asm("x3") = d;
  asm volatile("mov x9, x29\n mov x29, %5\n svc #0\n mov x29, x9" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(fp) : "x9", "memory");
  return x0;
#else
  long r = n;
  register long r10 asm("r10") = d;
  register long r12 asm("r12") = fp;
  asm volatile("mov %%rbp, %%r13\n mov %%r12, %%rbp\n syscall\n mov %%r13, %%rbp" : "+a"(r) : "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r12) : "rcx", "r11", "r13", "memory");
  return r;
#endif
}
static int ctl(const char *s) {
  int f = open("/proc/ai/ctl", O_WRONLY), r = f >= 0 && write(f, s, strlen(s)) == (ssize_t)strlen(s);
  if (f >= 0) close(f);
  return r;
}
static volatile int hits;
static void on(int s) { hits += s == SIGUSR1; }

int main(void) {
  // 写っていないカーネルの番地、終わりぎわ (足すとあふれる)、物理メモリの写しのはじめのあたり、ユーザーの番地、そろっていないもの
  static const unsigned long fp[] = {0xffffffff80000000, 0xfffffffffffffff0, 0xffffffffffffffe0, 0xffffff8000000000, 0xffff800000000000, 0xffff888000000000, 0xffffffc000000000, 0xfffffff000000000, 0x7ffffffff0, 0x10, 0xffffffff80000008};
  int bad = 0, on1 = ctl("heap poison on");
  signal(SIGUSR1, on);
  for (unsigned i = 0; i < sizeof fp / sizeof *fp; i++) {
    int n = hits, ok = 1;
    for (int k = 0; k < 50; k++) {
      int p[2];
      ok &= !sys(fp[i], SYS_pipe2, (long)p, O_CLOEXEC, 0, 0);
      ok &= !sys(fp[i], SYS_close, p[0], 0, 0, 0) && !sys(fp[i], SYS_close, p[1], 0, 0, 0);
      ok &= !sys(fp[i], SYS_socketpair, AF_UNIX, SOCK_DGRAM, 0, (long)p);
      ok &= sys(fp[i], SYS_write, p[0], (long)fp, sizeof fp, 0) == sizeof fp;
      ok &= !sys(fp[i], SYS_close, p[0], 0, 0, 0) && !sys(fp[i], SYS_close, p[1], 0, 0, 0);
      ok &= !sys(fp[i], SYS_kill, getpid(), SIGUSR1, 0, 0);
    }
    ok &= hits == n + 50;
    printf("%s frame pointer %#lx%s\n", ok ? "ok  " : "FAIL", fp[i], on1 ? "" : " (without the heap checks)");
    bad += !ok;
  }
  if (on1) ctl("heap poison off");
  printf("%d failed\n", bad);
  return bad != 0;
}
