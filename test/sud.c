// Syscall User Dispatch (Linux の kernel/entry/syscall_user_dispatch.c。prctl の PR_SET_SYSCALL_USER_DISPATCH): x86_64 だけの
// もの (ほかでは EINVAL)。x86_64 では、くらべる相手は手もとの x86_64 の Linux (gcc でそのまま動かす)
//   まちがった頼み、selector の ALLOW と BLOCK、知らない値 (SIGSYS で終わる) と読めない番地 (SIGSEGV で終わる)、SIGSYS の
//   siginfo とレジスタ、「いつも動かす範囲」と「その中だけ」、fork と exec と スレッド、はずす、tracer には見えないこと、
//   ptrace で読み書き、ありえない番号、シグナルのマスクと無視、SIGSYS のあいだの rt_sigreturn、kernel.syscall_user_dispatch
// gcc -O2 -static -pthread -o sud test/sud.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/audit.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <ucontext.h>
#include <unistd.h>

#undef PR_SET_SYSCALL_USER_DISPATCH
#define PR_SET_SYSCALL_USER_DISPATCH 59
#define SET_CONFIG 0x4210
#define GET_CONFIG 0x4211
#define KNOB "/proc/sys/kernel/syscall_user_dispatch"

static int bad;
__attribute__((format(printf, 3, 4))) static void T(const char *at, const char *want, const char *f, ...) {
  char g[600];
  va_list a;
  va_start(a, f);
  vsnprintf(g, sizeof g, f, a);
  va_end(a);
  if (!strcmp(g, want)) printf("%s: %s\n", at, g);
  else printf("%s: %s  <- want %s\n", at, g, want), bad++;
  fflush(stdout);
}
static int sud(unsigned long mode, unsigned long off, unsigned long len, volatile void *sel) { return prctl(PR_SET_SYSCALL_USER_DISPATCH, mode, off, len, sel) ? -errno : 0; }

#ifndef __x86_64__
int main(void) {
  static char sel;
  T("not here", "-22 -22 -22", "%d %d %d", sud(1, 0, 0, &sel), sud(2, 0, 4096, &sel), sud(0, 0, 0, 0));
  T("knob", "missing", "%s", access(KNOB, F_OK) ? "missing" : "there");
  printf("%d failed\n", bad);
  return bad != 0;
}
#else

struct config { uint64_t mode, selector, offset, len; };
static volatile char sel;
extern char raw_at[], raw_end[];
// ほかの決まりのシステムコール: 番号と引数 6 つをそのまま。raw_at..raw_end が、その命令のところ
long raw(long nr, long a, long b, long c, long d, long e, long f);
__asm__(".text\n.globl raw, raw_at, raw_end\nraw:\n  mov %rdi, %rax\n  mov %rsi, %rdi\n  mov %rdx, %rsi\n  mov %rcx, %rdx\n  mov %r8, %r10\n  mov %r9, %r8\n  mov 8(%rsp), %r9\nraw_at:\n  syscall\nraw_end:\n  ret\n");

static volatile int hits;
static siginfo_t last;
static ucontext_t luc;
static void sys(int s, siginfo_t *i, void *u) {
  ucontext_t *uc = u;
  last = *i;
  luc.uc_mcontext = uc->uc_mcontext;
  hits++;
  sel = 0;
  uc->uc_mcontext.gregs[REG_RAX] = 0x1234;
}
static void on(void) {
  struct sigaction sa = {.sa_sigaction = sys, .sa_flags = SA_SIGINFO};
  sigaction(SIGSYS, &sa, 0);
}
static const char *how(int st) {
  static char b[4][24];
  static int k;
  char *o = b[k = (k + 1) % 4];
  snprintf(o, 24, WIFSIGNALED(st) ? "signal %d" : WIFSTOPPED(st) ? "stop %d" : "exit %d", WIFSIGNALED(st) ? WTERMSIG(st) : WIFSTOPPED(st) ? WSTOPSIG(st) : WEXITSTATUS(st));
  return o;
}
static const char *kid(int (*f)(void)) {
  int st, p = fork();
  if (!p) _exit(f());
  waitpid(p, &st, 0);
  return how(st);
}

static int unknown(void) { return on(), sud(1, 0, 0, &sel), sel = 7, raw(SYS_getpid, 0, 0, 0, 0, 0, 0), 1; }
static int masked(void) {
  sigset_t s;
  on();
  sigfillset(&s);
  sigprocmask(SIG_BLOCK, &s, 0);
  sud(1, 0, 0, &sel);
  sel = 1;
  raw(SYS_getpid, 0, 0, 0, 0, 0, 0);
  sel = 0;
  return 1;
}
static int ignored(void) {
  signal(SIGSYS, SIG_IGN);
  sud(1, 0, 0, &sel);
  sel = 1;
  raw(SYS_getpid, 0, 0, 0, 0, 0, 0);
  sel = 0;
  return 1;
}
static int in_child(void) {
  sel = 1;
  int r = raw(SYS_getpid, 0, 0, 0, 0, 0, 0) != 0x1234 && hits == 0;
  sel = 0;
  return r;
}
static void *in_thread(void *a) { return (void *)(long)in_child(); }
static int no_selector(void) {
  // selector なし: 範囲のほかはみな。範囲は、この raw のほかの命令ぜんぶ (ライブラリの出口も、ハンドラの戻りも)
  on();
  int r = sud(2, (long)raw_at, raw_end - raw_at + 1, 0);
  raw(SYS_getpid, 1, 2, 3, 4, 5, 6);
  int one = hits;
  pid_t me = syscall(SYS_getpid);
  return r == 0 && one == 1 && hits == 1 && me > 0;
}
static int exec_self(void) {
  on();
  sud(1, 0, 0, &sel);
  execl("/proc/self/exe", "sud", "exec", (char *)0);
  return 1;
}
static int tracee(void) {
  on();
  ptrace(PTRACE_TRACEME, 0, 0, 0);
  sud(1, 0, 0, &sel);
  raise(SIGSTOP);
  sel = 1;
  raw(SYS_getppid, 0, 0, 0, 0, 0, 0);
  raw(SYS_getuid, 0, 0, 0, 0, 0, 0);
  return hits;
}
static int knob_off(void) {
  int a = sud(1, 0, 0, &sel), b = sud(0, 0, 0, 0);
  return a == -EPERM && b == 0;
}

int main(int c, char **v) {
  if (c > 1) {
    // exec のあとは、はずれている
    hits = 0;
    return in_child() ? 42 : 1;
  }
  char hole = 0;
  on();
  T("bad", "-22 -22 -22 -22 -22 -22 -22 -22", "%d %d %d %d %d %d %d %d", sud(0, 1, 0, 0), sud(0, 0, 1, 0), sud(0, 0, 0, &hole), sud(3, 0, 0, 0), sud(1, 1, 0, &sel), sud(1, 1, -1UL, &sel), sud(2, 1, -1UL, &sel), sud(2, 0, 0, &sel));
  T("selector place", "-14 0 -14", "%d %d %d", sud(1, 0, 0, (void *)-4096L), sud(1, 0, -1UL, &sel), sud(1, 0, 0, (void *)0x8000000000000000));
  T("on and off", "0 0", "%d %d", sud(1, 0, 0, &sel), sud(0, 0, 0, 0));

  // ALLOW ならふつうに、BLOCK なら SIGSYS。siginfo は番号と、次の命令の番地。レジスタは呼んだときのまま (rax は番号)
  sud(1, 0, 0, &sel);
  long pid = raw(SYS_getpid, 0, 0, 0, 0, 0, 0);
  T("allow", "same, 0 hits", "%s, %d hits", pid == getpid() ? "same" : "other", hits);
  sel = 1;
  long r = raw(SYS_getpid, 11, 22, 33, 44, 55, 66);
  greg_t *g = luc.uc_mcontext.gregs;
  T("block", "0x1234, 1 hits, sel 0", "%#lx, %d hits, sel %d", r, hits, sel);
  T("siginfo", "signo 31 code 2 errno 0 nr 39 arch 0xc000003e at 0", "signo %d code %d errno %d nr %d arch %#x at %ld", last.si_signo, last.si_code, last.si_errno, last.si_syscall, last.si_arch, (long)((char *)last.si_call_addr - raw_end));
  T("regs", "rax 39, 11 22 33 44 55 66, rip 0", "rax %lld, %lld %lld %lld %lld %lld %lld, rip %ld", (long long)g[REG_RAX], (long long)g[REG_RDI], (long long)g[REG_RSI], (long long)g[REG_RDX], (long long)g[REG_R10], (long long)g[REG_R8], (long long)g[REG_R9], (long)((char *)g[REG_RIP] - raw_end));
  // Linux にない番号 (Windows のもの) も
  hits = 0;
  sel = 1;
  r = raw(0x7fffff01, 1, 0, 0, 0, 0, 0);
  T("odd number", "0x1234, 1 hits, nr 0x7fffff01", "%#lx, %d hits, nr %#x", r, hits, last.si_syscall);
  sel = 1;
  r = raw(-1, 1, 0, 0, 0, 0, 0);
  T("minus one", "0x1234, 2 hits, nr -1", "%#lx, %d hits, nr %d", r, hits, last.si_syscall);

  // 範囲の中からなら、selector を見ない
  hits = 0;
  sud(1, (long)raw_at, raw_end - raw_at + 1, &sel);
  sel = 1;
  r = raw(SYS_getpid, 0, 0, 0, 0, 0, 0);
  sel = 0;
  T("inside", "same, 0 hits", "%s, %d hits", r == pid ? "same" : "other", hits);
  // 範囲は「次の命令」の番地で見る
  sud(1, (long)raw_at, raw_end - raw_at, &sel);
  sel = 1;
  r = raw(SYS_getpid, 0, 0, 0, 0, 0, 0);
  T("one short", "0x1234, 1 hits", "%#lx, %d hits", r, hits);
  // その中だけを横取り
  hits = 0;
  sud(2, (long)raw_at, raw_end - raw_at + 1, &sel);
  sel = 1;
  int fd = open("/dev/null", O_RDONLY);
  int n = hits;
  r = raw(SYS_getpid, 0, 0, 0, 0, 0, 0);
  T("only inside", "opened, 0 hits, then 0x1234, 1 hits", "%s, %d hits, then %#lx, %d hits", fd >= 0 ? "opened" : "no", n, r, hits);
  sud(0, 0, 0, 0);
  hits = 0;
  T("off", "1", "%d", in_child());
  T("no selector", "exit 1", "%s", kid(no_selector));

  T("unknown value", "signal 31", "%s", kid(unknown));
  int p = fork(), st;
  if (!p) {
    signal(SIGSEGV, SIG_IGN);
    char *m = mmap(0, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    sud(1, 0, 0, m);
    // まだ写していないページ (0 = ALLOW) は読める
    if (raw(SYS_getpid, 0, 0, 0, 0, 0, 0) <= 0) _exit(1);
    munmap(m, 4096);
    raw(SYS_getpid, 0, 0, 0, 0, 0, 0);
    _exit(2);
  }
  waitpid(p, &st, 0);
  T("lost selector", "signal 11", "%s", how(st));
  T("blocked, ignored", "signal 31, signal 31", "%s, %s", kid(masked), kid(ignored));

  // fork した子、スレッド、exec したものにはうつらない
  hits = 0;
  sud(1, 0, 0, &sel);
  p = fork();
  if (!p) _exit(in_child() ? 40 : 1);
  waitpid(p, &st, 0);
  pthread_t t;
  void *tr;
  sud(1, 0, 0, &sel);
  pthread_create(&t, 0, in_thread, 0);
  // 待つほうは futex を呼ぶので、そのあいだ (子が selector を 1 に) は自分のをはずす
  sud(0, 0, 0, 0);
  pthread_join(t, &tr);
  T("fork, thread, exec", "exit 40, 1, exit 42", "%s, %ld, %s", how(st), (long)tr, kid(exec_self));

  // tracer: 横取りしたものの入口と出口は見えない (見えるのは SIGSYS)。CONFIG で読み書き
  p = fork();
  if (!p) _exit(tracee());
  waitpid(p, &st, 0);
  struct config f = {0}, w;
  long g0 = ptrace(GET_CONFIG, p, sizeof f - 1, &f) ? -errno : 0, g1 = ptrace(GET_CONFIG, p, sizeof f, &f) ? -errno : 0;
  T("config", "-22 0 mode 1 sel same off 0 len 0", "%ld %ld mode %lu sel %s off %lu len %lu", g0, g1, (long)f.mode, f.selector == (long)&sel ? "same" : "other", (long)f.offset, (long)f.len);
  w = (struct config){.mode = 2, .selector = (long)&sel, .offset = 0x1000, .len = 0x2000};
  long s0 = ptrace(SET_CONFIG, p, sizeof w, &w) ? -errno : 0;
  ptrace(GET_CONFIG, p, sizeof w, &w);
  T("inclusive config", "0 mode 1 off 0x3000 len 0xffffffffffffe000", "%ld mode %lu off %#lx len %#lx", s0, (long)w.mode, (long)w.offset, (long)w.len);
  w = (struct config){.mode = 1, .selector = -4096L};
  long s1 = ptrace(SET_CONFIG, p, sizeof w, &w) ? -errno : 0, s2 = ptrace(SET_CONFIG, p, sizeof w, 8) ? -errno : 0;
  w = (struct config){.mode = 5};
  long s3 = ptrace(SET_CONFIG, p, sizeof w, &w) ? -errno : 0;
  T("bad config", "-14 -14 -22", "%ld %ld %ld", s1, s2, s3);
  ptrace(SET_CONFIG, p, sizeof f, &f);
  ptrace(PTRACE_SETOPTIONS, p, 0, PTRACE_O_TRACESYSGOOD | PTRACE_O_EXITKILL);
  char seen[300] = "";
  for (int k = 0, sg = 0; k < 40; k++) {
    if (ptrace(PTRACE_SYSCALL, p, 0, sg)) break;
    waitpid(p, &st, 0);
    if (!WIFSTOPPED(st)) break;
    sg = WSTOPSIG(st);
    struct user_regs_struct u;
    ptrace(PTRACE_GETREGS, p, 0, &u);
    if (sg == (SIGTRAP | 0x80)) {
      if (u.orig_rax == SYS_getppid || u.orig_rax == SYS_getuid) strcat(seen, u.orig_rax == SYS_getppid ? "getppid " : "getuid ");
      sg = 0;
    } else if (sg == SIGSYS) strcat(seen, u.orig_rax == SYS_getppid && u.rax == SYS_getppid ? "SIGSYS(getppid) " : "SIGSYS ");
  }
  T("traced", "SIGSYS(getppid) getuid getuid exit 1", "%s%s", seen, how(st));

  // seccomp より先に
  p = fork();
  if (!p) {
    on();
    sud(1, 0, 0, &sel);
    sel = 0;
    prctl(PR_SET_SECCOMP, 1);
    sel = 1;
    r = raw(SYS_getppid, 0, 0, 0, 0, 0, 0);
    sel = 0;
    raw(SYS_exit, r == 0x1234 ? 5 : 6, 0, 0, 0, 0, 0);
  }
  waitpid(p, &st, 0);
  T("before seccomp", "exit 5", "%s", how(st));

  // 止めるつまみ (Linux 7.4 から)
  int k = open(KNOB, O_RDWR);
  char b[8] = "";
  if (k < 0) printf("knob: %s\n", errno == ENOENT ? "missing" : "not root");
  else {
    n = read(k, b, 7);
    int w0 = pwrite(k, "0", 1, 0) == 1;
    const char *kd = kid(knob_off);
    char b2[8] = "";
    int w1 = pwrite(k, "7", 1, 0) == 1, n2 = pread(k, b2, 7, 0);
    T("knob", "1, write 1, exit 1, write 1, 1", "%.*s, write %d, %s, write %d, %.*s", n - 1, b, w0, kd, w1, n2 - 1, b2);
  }
  printf("%d failed\n", bad);
  return bad != 0;
}
#endif
