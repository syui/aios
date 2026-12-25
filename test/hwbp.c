// x86_64 のハードウェアのブレークポイント (ptrace の PEEKUSR と POKEUSR の u_debugreg = DR0〜DR7) が Linux と同じか (gdb の hbreak
// と watch の使うもの):
//   regs    はじめの値、ない DR4 と DR5、まちがった種類と長さと番地 (前のものは残る)、番地だけ書いたスロット
//   exec    関数のはじめで止まる (命令の前)。CONT で同じところに止まりつづけない。シグナルのハンドラから戻っても
//   watch   書き、読み書き、またがるもの、4 つぜんぶ。カーネルが書いたもの (read(2)) では止まらない
//   step    1 命令ずつの DR6、いっしょに当たったとき、int1 の命令
//   life    fork した子と exec した先にはない。ほかのスレッドも止めない
//   perf    perf のブレークポイントとスロットを分けあう (合わせて 4 つ)
//   movss   mov ss のすぐあとの syscall と int3 (CVE-2018-8897) でも、カーネルが落ちない
// arm64 のものは ptrace4.c
#define _GNU_SOURCE
#include <errno.h>
#include <linux/hw_breakpoint.h>
#include <linux/perf_event.h>
#include <pthread.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
static void check(const char *what, long got, long want) {
  if (got == want) {
    printf("ok %s\n", what);
  } else {
    printf("FAIL %s: %ld (0x%lx), want %ld (0x%lx)\n", what, got, got, want, want);
    bad++;
  }
}

#ifdef __x86_64__
extern char fn[];
__asm__(".text\n.global fn\nfn:\n  nop\n  nop\n  ret\n");
static void call(void) { ((void (*)(void))fn)(); }

static volatile uint64_t var[4] __attribute__((aligned(32)));
#define DR(n) offsetof(struct user, u_debugreg[n])
#define NONE 0xffff0ff0

static long peek(pid_t c, long off) {
  errno = 0;
  long v = ptrace(PTRACE_PEEKUSER, c, off, 0);
  return errno ? -errno : v;
}
static long poke(pid_t c, long off, long v) { return ptrace(PTRACE_POKEUSER, c, off, v) < 0 ? -errno : 0; }
static long rip(pid_t c) { return peek(c, offsetof(struct user_regs_struct, rip)); }

// DR7 のスロット n: 種類 (0 実行、1 書き、3 読み書き) と長さ (0 = 1、1 = 2、3 = 4、2 = 8)
static long ctl(int n, int type, int len) { return 1l << (n * 2) | (long)(len << 2 | type) << (16 + n * 4); }

// SIGSTOP で止まってから body を走る子
static pid_t child(int (*body)(void)) {
  fflush(stdout);
  pid_t c = fork();
  if (!c) {
    ptrace(PTRACE_TRACEME, 0, 0, 0);
    raise(SIGSTOP);
    _exit(body());
  }
  int s;
  waitpid(c, &s, 0);
  return c;
}

// すすめて、終わったら 1000 + 番号、シグナルで死んだら 2000 + 番号、止まったらそのシグナル
static long go(pid_t c, int req, int sig) {
  if (ptrace(req, c, 0, sig) < 0)
    return -errno;
  int s;
  if (waitpid(c, &s, __WALL) < 0)
    return -errno;
  return WIFEXITED(s) ? 1000 + WEXITSTATUS(s) : WIFSIGNALED(s) ? 2000 + WTERMSIG(s) : WSTOPSIG(s);
}
static long code(pid_t c) {
  siginfo_t si;
  return ptrace(PTRACE_GETSIGINFO, c, 0, &si) < 0 ? -errno : si.si_code;
}
static long siaddr(pid_t c) {
  siginfo_t si;
  return ptrace(PTRACE_GETSIGINFO, c, 0, &si) < 0 ? -errno : (long)si.si_addr;
}
static void end(pid_t c) {
  kill(c, SIGKILL);
  int s;
  while (waitpid(c, &s, __WALL) == c && !WIFEXITED(s) && !WIFSIGNALED(s))
    ;
}

static int nothing(void) { return 0; }
static void regs(void) {
  pid_t c = child(nothing);
  long v = 0;
  for (int i = 0; i < 6; i++)
    v |= peek(c, DR(i));
  check("regs: dr0-5 at first", v, 0);
  check("regs: dr6 at first", peek(c, DR(6)), NONE);
  check("regs: dr7 at first", peek(c, DR(7)), 0);
  check("regs: dr4", poke(c, DR(4), 0), -EIO);
  check("regs: dr5", poke(c, DR(5), 1), -EIO);
  check("regs: dr6 write", poke(c, DR(6), 0), 0);
  check("regs: dr6 back", peek(c, DR(6)), 0);
  check("regs: addr only", poke(c, DR(2), (long)fn), 0);
  check("regs: addr back", peek(c, DR(2)), (long)fn);
  check("regs: kernel addr", poke(c, DR(3), 0xffffffff81000000), -EINVAL);
  check("regs: last page", poke(c, DR(3), 0x7ffffffff000), -EINVAL);
  check("regs: noncanonical", poke(c, DR(3), 0x800000000000), -EINVAL);
  check("regs: not set", peek(c, DR(3)), 0);
  check("regs: dr7", poke(c, DR(7), ctl(2, 0, 0)), 0);
  check("regs: dr7 back", peek(c, DR(7)), ctl(2, 0, 0));
  check("regs: io type", poke(c, DR(7), ctl(2, 2, 0)), -EINVAL);
  check("regs: exec len 2", poke(c, DR(7), ctl(2, 0, 1)), -EINVAL);
  check("regs: dr7 kept", peek(c, DR(7)), ctl(2, 0, 0));
  check("regs: reserved bits", poke(c, DR(7), 0xfc00 | 0x300), 0);
  check("regs: reserved back", peek(c, DR(7)), 0xfc00 | 0x300);
  // 長さにそろわない番地
  poke(c, DR(0), (long)var + 2);
  check("regs: +2 len 4", poke(c, DR(7), ctl(0, 1, 3)), -EINVAL);
  check("regs: +2 len 2", poke(c, DR(7), ctl(0, 1, 1)), 0);
  check("regs: +3 with len 2", poke(c, DR(0), (long)var + 3), -EINVAL);
  check("regs: +4 with len 2", poke(c, DR(0), (long)var + 4), 0);
  check("regs: addr moved", peek(c, DR(0)), (long)var + 4);
  // 番地を書いていないスロットを有効に: 番地 0
  check("regs: enable without addr", poke(c, DR(7), ctl(1, 1, 0)), 0);
  check("regs: its addr", peek(c, DR(1)), 0);
  check("regs: runs", go(c, PTRACE_CONT, 0), 1000);
}

static volatile int handled;
static void onusr(int s) { handled += s == SIGUSR1; }
static int twice(void) {
  signal(SIGUSR1, onusr);
  call();
  call();
  return handled;
}
static void exec_(void) {
  pid_t c = child(twice);
  check("exec: set", poke(c, DR(0), (long)fn) | poke(c, DR(7), ctl(0, 0, 0)), 0);
  check("exec: first", go(c, PTRACE_CONT, 0), SIGTRAP);
  check("exec: rip", rip(c), (long)fn);
  check("exec: code", code(c), 4);
  check("exec: si_addr", siaddr(c), (long)fn);
  check("exec: dr6", peek(c, DR(6)), NONE | 1);
  check("exec: RF", peek(c, offsetof(struct user_regs_struct, eflags)) >> 16 & 1, 1);
  check("exec: second", go(c, PTRACE_CONT, 0), SIGTRAP);
  check("exec: rip again", rip(c), (long)fn);
  // ハンドラから戻ったところでも、また止まらない
  check("exec: end", go(c, PTRACE_CONT, SIGUSR1), 1001);

  c = child(twice);
  poke(c, DR(3), (long)fn + 1);
  poke(c, DR(7), ctl(3, 0, 0));
  check("exec: slot 3", go(c, PTRACE_CONT, 0), SIGTRAP);
  check("exec: slot 3 rip", rip(c), (long)fn + 1);
  check("exec: slot 3 dr6", peek(c, DR(6)), NONE | 8);
  poke(c, DR(7), 0);
  check("exec: disabled", go(c, PTRACE_CONT, 0), 1000);
}

static int pfd[2];
static int touch(void) {
  uint64_t x = 0x1122334455667788;
  var[0] = 1;             // 0: 書き (8 バイト)
  __asm__ volatile("nop");
  x += var[1];            // 1: 読み書き
  *(volatile uint8_t *)((char *)var + 21) = 1;  // 2: 書き 2 バイト (20、21)
  *(volatile uint32_t *)((char *)var + 22) = 1; // となりは、見張るところにかからない
  x += var[2];            // 書きだけのものは、読みでは当たらない
  *(volatile uint64_t *)((char *)var + 23) = 1; // 3: またがる書き (23〜30 と、28〜31 に 4 バイト)
  // カーネルが書いても止まらない
  if (pipe(pfd) || write(pfd[1], &x, 8) != 8 || read(pfd[0], (void *)var, 8) != 8)
    return 9;
  return 7;
}
static void watch(void) {
  pid_t c = child(touch);
  long r = poke(c, DR(0), (long)&var[0]) | poke(c, DR(1), (long)&var[1]) | poke(c, DR(2), (long)var + 20) | poke(c, DR(3), (long)var + 28);
  check("watch: addrs", r, 0);
  check("watch: dr7", poke(c, DR(7), ctl(0, 1, 2) | ctl(1, 3, 2) | ctl(2, 1, 1) | ctl(3, 1, 3)), 0);
  const char *name[] = {"watch: write 8", "watch: read", "watch: write in 2", "watch: across"};
  for (int i = 0; i < 4; i++) {
    check(name[i], go(c, PTRACE_CONT, 0), SIGTRAP);
    check("watch:   dr6", peek(c, DR(6)), NONE | 1 << i);
    check("watch:   code", code(c), 4);
    // 命令のあとで止まる
    check("watch:   si_addr is rip", siaddr(c) == rip(c), 1);
    if (!i)
      check("watch:   written", ptrace(PTRACE_PEEKDATA, c, &var[0], 0), 1);
  }
  check("watch: end", go(c, PTRACE_CONT, 0), 1007);
}

static int stepped(void) {
  __asm__ volatile("int3\n nop\n movq $5, %0\n nop\n" : "=m"(var[0]));
  __asm__ volatile(".byte 0xf1");
  return 3;
}
// QEMU の TCG か: 1 命令ずつと見張りの番地がいっしょに当たると、#DB の入口の 1 命令めでもう 1 度 #DB を出す (本物の CPU はしない)
static int tcg(void) {
  unsigned a = 0x40000000, b, c, d;
  __asm__ volatile("cpuid" : "+a"(a), "=b"(b), "=c"(c), "=d"(d));
  return b == 0x54474354;
}

static void step(void) {
  pid_t c = child(stepped);
  check("step: int3", go(c, PTRACE_CONT, 0), SIGTRAP);
  long at = rip(c);
  poke(c, DR(0), (long)&var[0]);
  poke(c, DR(1), at + 1);
  poke(c, DR(7), ctl(0, 1, 2) | ctl(1, 0, 0));
  check("step: one", go(c, PTRACE_SINGLESTEP, 0), SIGTRAP);
  check("step: rip", rip(c), at + 1);
  check("step: code", code(c), 2);
  check("step: dr6 has the step", peek(c, DR(6)) & 0x4000, 0x4000);
  // 着いたところの実行のブレークポイントは、次に
  check("step: exec next", go(c, PTRACE_SINGLESTEP, 0), SIGTRAP);
  check("step: same rip", rip(c), at + 1);
  check("step: its code", code(c), 4);
  check("step: its dr6", peek(c, DR(6)), NONE | 2);
  if (tcg()) {
    // aios はそのプロセスだけを終わらせる (前の aios と Linux は、カーネルが #DB の入口をまわりつづける)。int1 の命令もない
    if (!access("/proc/ai", F_OK))
      check("step: lost in tcg", go(c, PTRACE_SINGLESTEP, 0), 2009);
    end(c);
    return;
  }
  check("step: store", go(c, PTRACE_SINGLESTEP, 0), SIGTRAP);
  check("step: moved", rip(c) > at + 1, 1);
  check("step: both code", code(c), 2);
  check("step: both dr6", peek(c, DR(6)), NONE | 0x4001);
  poke(c, DR(7), 0);
  check("step: int1", go(c, PTRACE_CONT, 0), SIGTRAP);
  check("step: int1 code", code(c), 1);
  check("step: int1 dr6", peek(c, DR(6)), NONE);
  // 戻り先を決めるのは CPU (VM の中なら KVM) で、カーネルではない。int1 の上のままなら、1 つ進めて続ける (そのままでは、同じ int1 で
  // もう 1 度止まる)
  long on = rip(c);
  errno = 0;
  if ((ptrace(PTRACE_PEEKTEXT, c, on, 0) & 0xff) == 0xf1 && !errno) {
    printf("  note step: int1: the CPU left rip on the instruction\n");
    poke(c, offsetof(struct user_regs_struct, rip), on + 1);
  }
  check("step: end", go(c, PTRACE_CONT, 0), 1003);
}

static int forks(void) {
  pid_t c = fork();
  if (!c) {
    call();
    _exit(4);
  }
  int s = 0;
  waitpid(c, &s, 0);
  return WIFEXITED(s) ? WEXITSTATUS(s) : 99;
}
static int execs(void) {
  execl("/proc/self/exe", "hwbp", "call", NULL);
  return 98;
}
static void *caller(void *a) {
  call();
  return a;
}
static int threads(void) {
  pthread_t t;
  pthread_create(&t, 0, caller, 0);
  pthread_join(t, 0);
  call();
  return 5;
}
static void life(void) {
  pid_t c = child(forks);
  poke(c, DR(0), (long)fn);
  poke(c, DR(7), ctl(0, 0, 0));
  long r = go(c, PTRACE_CONT, 0);
  while (r == SIGCHLD)
    r = go(c, PTRACE_CONT, 0);
  check("life: not in the fork", r, 1004);

  c = child(execs);
  poke(c, DR(0), (long)fn);
  poke(c, DR(7), ctl(0, 0, 0));
  check("life: exec stop", go(c, PTRACE_CONT, 0), SIGTRAP);
  check("life: gone: dr0", peek(c, DR(0)), 0);
  check("life: gone: dr7", peek(c, DR(7)), 0);
  check("life: runs after exec", go(c, PTRACE_CONT, 0), 1006);

  c = child(threads);
  poke(c, DR(0), (long)fn);
  poke(c, DR(7), ctl(0, 0, 0));
  check("life: only this thread", go(c, PTRACE_CONT, 0), SIGTRAP);
  check("life: at fn", rip(c), (long)fn);
  check("life: end", go(c, PTRACE_CONT, 0), 1005);
}

static long perf_bp(pid_t pid, int type, long addr, int len) {
  struct perf_event_attr a;
  memset(&a, 0, sizeof a);
  a.type = PERF_TYPE_BREAKPOINT;
  a.size = sizeof a;
  a.bp_type = type;
  a.bp_addr = addr;
  a.bp_len = len;
  a.exclude_kernel = 1;
  a.exclude_hv = 1;
  long r = syscall(SYS_perf_event_open, &a, pid, -1, -1, 0);
  return r < 0 ? -errno : r;
}
static void perf(void) {
  pid_t c = child(twice);
  // 実行 2 つと書き 1 つ
  long a = perf_bp(c, HW_BREAKPOINT_X, (long)fn, sizeof(long));
  long b = perf_bp(c, HW_BREAKPOINT_X, (long)fn + 1, sizeof(long));
  long d = perf_bp(c, HW_BREAKPOINT_W, (long)&handled, 4);
  check("perf: three", a >= 0 && b >= 0 && d >= 0, 1);
  check("perf: read only", perf_bp(c, HW_BREAKPOINT_R, (long)&handled, 4), -EINVAL);
  check("perf: ptrace takes the 4th", poke(c, DR(0), (long)fn), 0);
  check("perf: ptrace 5th", poke(c, DR(1), (long)fn), -ENOSPC);
  check("perf: perf 5th", perf_bp(c, HW_BREAKPOINT_W, (long)&handled, 4), -ENOSPC);
  poke(c, DR(7), ctl(0, 0, 0));
  check("perf: ptrace still stops", go(c, PTRACE_CONT, 0), SIGTRAP);
  check("perf: with its own bit", peek(c, DR(6)), NONE | 1);
  poke(c, DR(7), 0);
  check("perf: end", go(c, PTRACE_CONT, SIGUSR1), 1001);
  uint64_t v[3] = {0};
  check("perf: read", (read(a, &v[0], 8) + read(b, &v[1], 8) + read(d, &v[2], 8)), 24);
  check("perf: counts", v[0] * 100 + v[1] * 10 + v[2], 221);
  close(a);
  close(b);
  close(d);
}

static uint16_t ss_[8];
static int movss(void) {
  __asm__ volatile("mov %%ss, %0" : "=m"(ss_[0]));
  for (int i = 0; i < 200; i++) {
    long r = 39;
    __asm__ volatile("mov %1, %%ss\n syscall" : "+a"(r) : "m"(ss_[0]) : "rcx", "r11", "memory");
    if (r != getpid())
      return 1;
    __asm__ volatile("mov %0, %%ss\n int3" : : "m"(ss_[0]) : "memory");
  }
  return 8;
}
static void movss_(void) {
  pid_t c = child(movss);
  poke(c, DR(0), (long)&ss_[0]);
  poke(c, DR(7), ctl(0, 3, 1));
  long r;
  int n = 0;
  while ((r = go(c, PTRACE_CONT, 0)) == SIGTRAP)
    n++;
  check("movss: end", r, 1008);
  // QEMU の TCG は mov ss のすぐあとに #DB を出すので、数は見ない
  check("movss: stopped at int3", n >= 200, 1);
}
#endif

int main(int argc, char **argv) {
  (void)argc, (void)argv;
#ifdef __x86_64__
  if (argc > 1) {
    call();
    return 6;
  }
  regs();
  exec_();
  watch();
  step();
  life();
  perf();
  movss_();
  (void)end;
#else
  (void)check;
  printf("ok hwbp: only x86_64\n");
#endif
  printf("hwbp: %d failed\n", bad);
  return bad != 0;
}
