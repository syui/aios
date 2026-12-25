// ptrace でシステムコールを見て変える (strace、gdb: Linux と同じ)。PTRACE_GET_SYSCALL_INFO と SET_SYSCALL_INFO、入口と出口の
// GETEVENTMSG、seccomp の止まり、番号を -1 にしてとばす、PTRACE_SYSEMU、シグナルのマスク、1 命令ずつのあとの CONT と DETACH、
// グループの止まりの GETSIGINFO、rseq の場所。x86_64 では GETREGS、PEEKUSR、GETFPREGS、ARCH_PRCTL、NT_X86_XSTATE、FS と GS の
// 土台、arm64 では x7 (入口 0、出口 1) と NT_ARM_TLS も
// gcc -O2 -static -pthread -o ptrace6 test/ptrace6.c
#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

#define P_CONT 7
#define P_SINGLESTEP 9
#define P_DETACH 17
#define P_SYSCALL 24
#define P_SYSEMU 31
#define P_SETOPTIONS 0x4200
#define P_GETEVENTMSG 0x4201
#define P_GETSIGINFO 0x4202
#define P_GETREGSET 0x4204
#define P_SETREGSET 0x4205
#define P_GETSIGMASK 0x420a
#define P_SETSIGMASK 0x420b
#define P_GET_INFO 0x420e
#define P_GET_RSEQ 0x420f
#define P_SET_INFO 0x4212
#define O_SYSGOOD 1
#define O_SECCOMP 0x80
#define O_EXITKILL 0x100000

struct info {
  uint8_t op, reserved;
  uint16_t flags;
  uint32_t arch;
  uint64_t ip, sp;
  union {
    struct {
      uint64_t nr, args[6];
      uint32_t ret_data, reserved2;
    } entry;
    struct {
      int64_t rval;
      uint8_t is_error;
    } exit;
  };
};
_Static_assert(sizeof(struct info) == 88, "size");

static int fails;
static void check(const char *what, long got, long want) {
  int ok = got == want;
  printf("%s: %s: %ld%s", ok ? "ok" : "FAIL", what, got, ok ? "\n" : "");
  if (!ok) printf(" (want %ld)\n", want);
  fails += !ok;
}

static long pt(long req, pid_t p, unsigned long addr, void *data) {
  long r = syscall(SYS_ptrace, req, (long)p, addr, data);
  return r < 0 ? -errno : r;
}

static long sys1(long nr, long a) { long r = syscall(nr, a); return r < 0 ? -errno : r; }

// 子を TRACEME と SIGSTOP で止めて返す。子は fn の戻り値で終わる
static pid_t start(int (*fn)(void), long opts) {
  fflush(stdout);
  pid_t c = fork();
  if (!c) {
    prctl(PR_SET_PDEATHSIG, SIGKILL);
    if (pt(PTRACE_TRACEME, 0, 0, 0)) _exit(120);
    raise(SIGSTOP);
    _exit(fn());
  }
  int st;
  if (waitpid(c, &st, 0) != c || !WIFSTOPPED(st) || WSTOPSIG(st) != SIGSTOP) printf("FAIL: start %x\n", st), fails++;
  if (pt(P_SETOPTIONS, c, 0, (void *)(opts | O_EXITKILL))) printf("FAIL: options\n"), fails++;
  return c;
}

static int go(pid_t c, long req, long sig) {
  int st = -1;
  long r = pt(req, c, 0, (void *)sig);
  if (r) return r;
  if (waitpid(c, &st, 0) != c) return -errno;
  return st;
}

// 番号 nr の入口まで進める (TRACESYSGOOD)
static int to(pid_t c, long nr) {
  for (int i = 0; i < 1000; i++) {
    int st = go(c, P_SYSCALL, 0);
    if (!WIFSTOPPED(st) || WSTOPSIG(st) != (SIGTRAP | 0x80)) return st;
    struct info in = {0};
    pt(P_GET_INFO, c, sizeof in, &in);
    if (in.op == 1 && (nr < 0 || in.entry.nr == (uint64_t)nr)) return 0;
  }
  return -1;
}

static int end(pid_t c) {
  int st;
  do st = go(c, P_CONT, 0); while (st >= 0 && WIFSTOPPED(st));
  return WIFEXITED(st) ? WEXITSTATUS(st) : 1000 + st;
}

#define NR SYS_lseek
static int fd;
// lseek(fd, 5, SEEK_SET) の答え。errno なら 100 + errno
static int seek(void) { long r = syscall(NR, fd, 5, SEEK_SET); return r < 0 ? 100 + errno : r; }

static void infos(void) {
  struct info in;
  uint64_t msg = 77;
  pid_t c = start(seek, O_SYSGOOD);
  memset(&in, 0xaa, sizeof in);
  check("signal stop: size", pt(P_GET_INFO, c, sizeof in, &in), 24);
  check("signal stop: op", in.op, 0);
  check("signal stop: msg", (pt(P_GETEVENTMSG, c, 0, &msg), msg), 0);
  check("signal stop: SET", pt(P_SET_INFO, c, sizeof in, (in.reserved = 0, in.flags = 0, &in)), -EINVAL);
  check("to lseek", to(c, NR), 0);
  memset(&in, 0xaa, sizeof in);
  check("entry: size", pt(P_GET_INFO, c, sizeof in, &in), 80);
  check("entry: op", in.op, 1);
  check("entry: flags", in.reserved | in.flags, 0);
  check("entry: nr", in.entry.nr, NR);
  check("entry: arg 0", in.entry.args[0], fd);
  check("entry: arg 1", in.entry.args[1], 5);
  check("entry: arg 2", in.entry.args[2], SEEK_SET);
  check("entry: ip and sp", in.ip && in.sp, 1);
  check("entry: msg", (pt(P_GETEVENTMSG, c, 0, &msg), msg), 1);
  uint8_t few[24];
  check("entry: short", pt(P_GET_INFO, c, sizeof few, few), 80);
  // 書くほうのまちがい
  struct info b = in;
  check("SET: short", pt(P_SET_INFO, c, sizeof in - 1, &b), -EINVAL);
  check("SET: bad address", pt(P_SET_INFO, c, sizeof in, (void *)8), -EFAULT);
  b.flags = 1;
  check("SET: flags", pt(P_SET_INFO, c, sizeof in, &b), -EINVAL);
  b = in, b.reserved = 1;
  check("SET: reserved", pt(P_SET_INFO, c, sizeof in, &b), -EINVAL);
  b = in, b.op = 2;
  check("SET: other op", pt(P_SET_INFO, c, sizeof in, &b), -EINVAL);
  b = in, b.entry.nr = 1UL << 32;
  check("SET: big number", pt(P_SET_INFO, c, sizeof in, &b), -ERANGE);
  // 引数を変える
  b = in, b.entry.args[1] = 7;
  check("SET: argument", pt(P_SET_INFO, c, sizeof in, &b), 0);
  memset(&in, 0, sizeof in);
  check("SET: seen", (pt(P_GET_INFO, c, sizeof in, &in), in.entry.args[1]), 7);
  check("exit stop", go(c, P_SYSCALL, 0), (SIGTRAP | 0x80) << 8 | 0x7f);
  memset(&in, 0xaa, sizeof in);
  check("exit: size", pt(P_GET_INFO, c, sizeof in, &in), 33);
  check("exit: op", in.op, 2);
  check("exit: rval", in.exit.rval, 7);
  check("exit: is_error", in.exit.is_error, 0);
  check("exit: msg", (pt(P_GETEVENTMSG, c, 0, &msg), msg), 2);
  b = in, b.reserved = 0, b.flags = 0, b.exit.rval = 42;
  check("exit: SET", pt(P_SET_INFO, c, sizeof in, &b), 0);
  check("changed result", end(c), 42);

  c = start(seek, O_SYSGOOD);
  to(c, NR);
  go(c, P_SYSCALL, 0);
  pt(P_GET_INFO, c, sizeof in, &in);
  b = in, b.reserved = 0, b.flags = 0, b.exit.is_error = 1, b.exit.rval = -EPERM;
  check("exit: SET error", pt(P_SET_INFO, c, sizeof in, &b), 0);
  memset(&in, 0, sizeof in);
  pt(P_GET_INFO, c, sizeof in, &in);
  check("exit: error seen", in.exit.is_error * 1000 - in.exit.rval, 1000 + EPERM);
  check("changed to EPERM", end(c), 100 + EPERM);

  // 番号を -1 に: 呼ばずに ENOSYS
  c = start(seek, O_SYSGOOD);
  to(c, NR);
  pt(P_GET_INFO, c, sizeof in, &in);
  b = in, b.entry.nr = -1, b.entry.args[1] = 9;
  check("SET: number -1", pt(P_SET_INFO, c, sizeof in, &b), 0);
  pt(P_GET_INFO, c, sizeof in, &in);
  check("number -1 seen", in.entry.nr, -1);
  check("argument kept", in.entry.args[1], 5);
  go(c, P_SYSCALL, 0);
  pt(P_GET_INFO, c, sizeof in, &in);
  check("skipped: rval", in.op * 1000 - in.exit.rval, 2000 + ENOSYS);
  check("skipped", end(c), 100 + ENOSYS);
  // ほかの番号に
  c = start(seek, O_SYSGOOD);
  to(c, NR);
  pt(P_GET_INFO, c, sizeof in, &in);
  b = in, b.entry.nr = SYS_umask, b.entry.args[0] = 022;
  pt(P_SET_INFO, c, sizeof in, &b);
  go(c, P_SYSCALL, 0);
  check("other number", end(c), 027);

  // TRACESYSGOOD なしでは op は 0 (msg はある)
  c = start(seek, 0);
  check("plain stop", go(c, P_SYSCALL, 0), SIGTRAP << 8 | 0x7f);
  check("plain: op", (pt(P_GET_INFO, c, sizeof in, &in), in.op), 0);
  check("plain: msg", (pt(P_GETEVENTMSG, c, 0, &msg), msg), 1);
  check("plain: size", pt(P_GET_INFO, c, sizeof in, &in), 24);
  check("plain: end", end(c), 5);
}

static int filtered(void) {
  struct sock_filter f[] = {
      BPF_STMT(BPF_LD | BPF_W | BPF_ABS, 0),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, NR, 0, 1),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_TRACE | 0x1234),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
  };
  struct sock_fprog p = {4, f};
  if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) || prctl(PR_SET_SECCOMP, 2, &p)) return 121;
  return seek();
}

static void seccomp_stop(void) {
  struct info in;
  uint64_t msg = 0;
  pid_t c = start(filtered, O_SYSGOOD | O_SECCOMP);
  check("seccomp stop", go(c, P_CONT, 0), (7 << 8 | SIGTRAP) << 8 | 0x7f);
  memset(&in, 0, sizeof in);
  check("seccomp: size", pt(P_GET_INFO, c, sizeof in, &in), 84);
  check("seccomp: op", in.op, 3);
  check("seccomp: nr", in.entry.nr, NR);
  check("seccomp: arg 1", in.entry.args[1], 5);
  check("seccomp: ret_data", in.entry.ret_data, 0x1234);
  check("seccomp: msg", (pt(P_GETEVENTMSG, c, 0, &msg), msg), 0x1234);
  in.entry.args[1] = 11;
  check("seccomp: SET", pt(P_SET_INFO, c, sizeof in, &in), 0);
  check("seccomp: changed", end(c), 11);
  c = start(filtered, O_SYSGOOD | O_SECCOMP);
  go(c, P_CONT, 0);
  pt(P_GET_INFO, c, sizeof in, &in);
  in.entry.nr = -1;
  pt(P_SET_INFO, c, sizeof in, &in);
  check("seccomp: skipped", end(c), 100 + ENOSYS);
  c = start(filtered, 0);
  check("seccomp: no tracer option", end(c), 100 + ENOSYS);
}

static int blocked(void) {
  sigset_t s;
  sigprocmask(SIG_SETMASK, NULL, &s);
  return sigismember(&s, SIGUSR1) | sigismember(&s, SIGKILL) << 1 | sigismember(&s, SIGHUP) << 2;
}

static void masks(void) {
  uint64_t m = 0;
  sigset_t s;
  sigemptyset(&s), sigaddset(&s, SIGHUP);
  sigprocmask(SIG_BLOCK, &s, NULL);
  pid_t c = start(blocked, 0);
  sigprocmask(SIG_UNBLOCK, &s, NULL);
  check("GETSIGMASK: size", pt(P_GETSIGMASK, c, 4, &m), -EINVAL);
  check("GETSIGMASK", pt(P_GETSIGMASK, c, 8, &m), 0);
  check("GETSIGMASK: mask", m, 1 << (SIGHUP - 1));
  m = 1 << (SIGUSR1 - 1) | 1 << (SIGKILL - 1);
  check("SETSIGMASK: size", pt(P_SETSIGMASK, c, 16, &m), -EINVAL);
  check("SETSIGMASK: bad address", pt(P_SETSIGMASK, c, 8, (void *)8), -EFAULT);
  check("SETSIGMASK", pt(P_SETSIGMASK, c, 8, &m), 0);
  pt(P_GETSIGMASK, c, 8, &m);
  check("SETSIGMASK: mask", m, 1 << (SIGUSR1 - 1));
  check("SETSIGMASK: child", end(c), 1);
}

static volatile int spin;
static int work(void) {
  for (int i = 0; i < 1000; i++) spin += i & 1;
  return spin == 500 ? 6 : 7;
}

static void steps(void) {
  int st = 0, n = 0;
  pid_t c = start(work, O_SYSGOOD);
  for (; n < 20 && st == 0; n++) {
    st = go(c, P_SINGLESTEP, 0);
    if (st == (SIGTRAP << 8 | 0x7f)) st = 0;
  }
  check("single steps", n * 1000 + st, 20000);
  // もう 1 命令ずつではない
  check("CONT after steps", go(c, P_CONT, 0), 6 << 8);
  c = start(work, O_SYSGOOD);
  go(c, P_SINGLESTEP, 0);
  go(c, P_SINGLESTEP, 0);
  check("SYSCALL after steps", go(c, P_SYSCALL, 0), (SIGTRAP | 0x80) << 8 | 0x7f);
  check("... end", end(c), 6);
  c = start(work, O_SYSGOOD);
  go(c, P_SINGLESTEP, 0);
  check("DETACH after a step", pt(P_DETACH, c, 0, 0), 0);
  waitpid(c, &st, 0);
  check("... end", st, 6 << 8);
}

// 1 命令ずつのあいだに fork した子は、ふつうに走る
static int forker(void) {
  int st = 0;
  long p = syscall(SYS_clone, SIGCHLD, 0, 0, 0, 0);
  if (!p) syscall(SYS_exit_group, 5);
  syscall(SYS_wait4, p, &st, 0, 0);
  return st == 5 << 8 ? 9 : st & 0x7f;
}

static void step_fork(void) {
  int st = 0;
  pid_t c = start(forker, 0);
  for (int n = 0; n < 5000; n++) {
    st = go(c, P_SINGLESTEP, 0);
    if (!WIFSTOPPED(st)) break;
    if (WSTOPSIG(st) == SIGCHLD) st = go(c, P_SINGLESTEP, SIGCHLD);
  }
  check("fork while stepping", st, 9 << 8);
}

static int bare(void) { return sys1(SYS_umask, 0) == 033 ? 9 : 8; }

static void emu(void) {
  struct info in;
  pid_t c = start(bare, O_SYSGOOD);
  int st = go(c, P_SYSEMU, 0);
  if (st == -EIO) { check("SYSEMU", st, 0); end(c); return; }
  for (int i = 0; i < 100; i++) {
    memset(&in, 0, sizeof in);
    pt(P_GET_INFO, c, sizeof in, &in);
    if (in.op != 1 || in.entry.nr == SYS_umask) break;
    if (st != ((SIGTRAP | 0x80) << 8 | 0x7f)) break;
    st = go(c, P_SYSEMU, 0);
  }
  // 入口だけで止まり (出口はない)、呼ばれない
  check("SYSEMU: stops at entries", in.op * 1000 + (in.entry.nr == SYS_umask), 1001);
#ifdef __x86_64__
  long rax = pt(PTRACE_POKEUSER, c, offsetof(struct user_regs_struct, rax), (void *)033);
  check("SYSEMU: set rax", rax, 0);
#else
  struct user_regs_struct r;
  struct iovec v = {&r, sizeof r};
  pt(P_GETREGSET, c, NT_PRSTATUS, &v);
  r.regs[0] = 033;
  check("SYSEMU: set x0", pt(P_SETREGSET, c, NT_PRSTATUS, &v), 0);
#endif
  check("SYSEMU: result", end(c), 9);
}

static int napper(void) { raise(SIGSTOP); return 3; }

static void groupstop(void) {
  siginfo_t si;
  struct info in;
  pid_t c = start(napper, O_SYSGOOD);
  check("STOP: signal stop", go(c, P_CONT, 0), SIGSTOP << 8 | 0x7f);
  check("STOP: GETSIGINFO", pt(P_GETSIGINFO, c, 0, &si), 0);
  check("STOP: signo", si.si_signo, SIGSTOP);
  // シグナルを渡すとグループの止まり: siginfo はない (これで見わける: ptrace(2))
  check("group stop", go(c, P_CONT, SIGSTOP), SIGSTOP << 8 | 0x7f);
  check("group stop: GETSIGINFO", pt(P_GETSIGINFO, c, 0, &si), -EINVAL);
  check("group stop: op", (pt(P_GET_INFO, c, sizeof in, &in), in.op), 0);
  kill(c, SIGCONT);
  check("end", end(c), 3);
}

static void rseqs(void) {
  struct { uint64_t ptr; uint32_t size, sig, flags, pad; } q;
  memset(&q, 0xff, sizeof q);
  // rseq のないカーネル
  if (syscall(SYS_rseq, 0, 0, 0, 0) && errno == ENOSYS) return;
  pid_t c = start(work, 0);
  check("rseq: size", pt(P_GET_RSEQ, c, sizeof q, &q), sizeof q);
  check("rseq: registered", (q.ptr != 0) * 10 + (q.size >= 32), 11);
  check("rseq: flags", q.flags, 0);
  end(c);
}

#ifdef __x86_64__
#define R(f) offsetof(struct user_regs_struct, f)
#define DBG(i) offsetof(struct user, u_debugreg[i])
static long peek(pid_t c, unsigned long off) { long v = -1; long r = pt(PTRACE_PEEKUSER, c, off, &v); return r ? r : v; }
static long poke(pid_t c, unsigned long off, long v) { return pt(PTRACE_POKEUSER, c, off, (void *)v); }
static double fval;
static int fpu(void) {
  double x = 1.5, y;
  asm volatile("movsd %1, %%xmm7\n\tmov $39, %%eax\n\tsyscall\n\tmovsd %%xmm7, %0" : "=m"(y) : "m"(x) : "rax", "rcx", "r11", "xmm7");
  return y == 2.5 ? 20 : 21;
}

static void arch(void) {
  struct user_regs_struct r, q;
  unsigned long fs = 0, gs = 1;
  pid_t c = start(seek, O_SYSGOOD);
  to(c, NR);
  memset(&r, 0xaa, sizeof r);
  check("GETREGS", pt(PTRACE_GETREGS, c, 0, &r), 0);
  check("GETREGS: orig_rax", r.orig_rax, NR);
  check("GETREGS: rax", r.rax, -ENOSYS);
  check("GETREGS: rdi rsi", r.rdi * 100 + r.rsi, fd * 100 + 5);
  check("GETREGS: cs ss", r.cs * 0x100 + r.ss, 0x332b);
  check("GETREGS: ds es fs gs", r.ds | r.es | r.fs | r.gs, 0);
  check("ARCH_GET_FS", pt(PTRACE_ARCH_PRCTL, c, (unsigned long)&fs, (void *)0x1003), 0);
  check("fs_base", r.fs_base == fs && fs, 1);
  check("ARCH_GET_GS", pt(PTRACE_ARCH_PRCTL, c, (unsigned long)&gs, (void *)0x1004), 0);
  check("gs_base", r.gs_base | gs, 0);
  struct iovec v = {&q, sizeof q};
  check("NT_PRSTATUS", pt(P_GETREGSET, c, NT_PRSTATUS, &v), 0);
  check("NT_PRSTATUS: length", v.iov_len, sizeof q);
  check("NT_PRSTATUS: same", memcmp(&q, &r, sizeof r), 0);
  v.iov_len = 12;
  check("NT_PRSTATUS: odd length", pt(P_GETREGSET, c, NT_PRSTATUS, &v), -EINVAL);
  check("PEEKUSR: rsi", peek(c, R(rsi)), 5);
  check("PEEKUSR: fs_base", peek(c, R(fs_base)) == (long)fs, 1);
  check("PEEKUSR: odd", peek(c, R(rsi) + 4), -EIO);
  check("PEEKUSR: after regs", peek(c, offsetof(struct user, u_tsize)), 0);
  check("PEEKUSR: too far", peek(c, 928), -EIO);
  check("PEEKUSR: DR7", peek(c, DBG(7)), 0);
  check("PEEKUSR: DR6", peek(c, DBG(6)), 0xffff0ff0);
  check("POKEUSR: rsi", poke(c, R(rsi), 13), 0);
  check("POKEUSR: cs 0", poke(c, R(cs), 0), -EIO);
  check("POKEUSR: ss 0x18", poke(c, R(ss), 0x18), -EIO);
  check("POKEUSR: gs 1", poke(c, R(gs), 1), -EIO);
  check("POKEUSR: fs_base too big", poke(c, R(fs_base), 1L << 47), -EIO);
  check("POKEUSR: gs_base", poke(c, R(gs_base), 0x12345000), 0);
  check("PEEKUSR: gs_base", peek(c, R(gs_base)), 0x12345000);
  check("ARCH_SET_GS", pt(PTRACE_ARCH_PRCTL, c, 0x777000, (void *)0x1001), 0);
  check("PEEKUSR: gs_base set", peek(c, R(gs_base)), 0x777000);
  check("ARCH_SET_GS: too big", pt(PTRACE_ARCH_PRCTL, c, -4096UL, (void *)0x1001), -EPERM);
  go(c, P_SYSCALL, 0);
  check("exit: orig_rax", peek(c, R(orig_rax)), NR);
  check("exit: rax", peek(c, R(rax)), 13);
  check("exit: gs_base", peek(c, R(gs_base)), 0x777000);
  pt(PTRACE_GETREGS, c, 0, &r);
  r.rax = 14;
  check("SETREGS", pt(PTRACE_SETREGS, c, 0, &r), 0);
  check("SETREGS: result", end(c), 14);

  // 番号を -1 に: 呼ばずに rax のまま
  c = start(seek, O_SYSGOOD);
  to(c, NR);
  poke(c, R(orig_rax), -1);
  poke(c, R(rax), 55);
  check("skip: stop", go(c, P_SYSCALL, 0), (SIGTRAP | 0x80) << 8 | 0x7f);
  check("skip: rax", peek(c, R(rax)), 55);
  check("skip: result", end(c), 55);
  c = start(filtered, O_SECCOMP);
  go(c, P_CONT, 0);
  check("seccomp: rax", peek(c, R(rax)), -ENOSYS);
  poke(c, R(orig_rax), -1);
  poke(c, R(rax), 56);
  check("seccomp skip: result", end(c), 56);
  c = start(filtered, O_SECCOMP);
  go(c, P_CONT, 0);
  poke(c, R(rsi), 57);
  check("seccomp: argument", end(c), 57);

  // 1 命令ずつの印は、読むときには見えない
  c = start(work, 0);
  go(c, P_SINGLESTEP, 0);
  check("eflags: no TF", peek(c, R(eflags)) & 0x100, 0);
  check("eflags: IF", peek(c, R(eflags)) & 0x200, 0x200);
  long ip = peek(c, R(rip));
  go(c, P_SINGLESTEP, 0);
  check("rip moved", peek(c, R(rip)) != ip, 1);
  check("... end", end(c), 6);

  // FP
  struct user_fpregs_struct f;
  c = start(fpu, O_SYSGOOD);
  to(c, SYS_getpid);
  memset(&f, 0, sizeof f);
  check("GETFPREGS", pt(PTRACE_GETFPREGS, c, 0, &f), 0);
  memcpy(&fval, &f.xmm_space[7 * 4], 8);
  check("GETFPREGS: xmm7 * 2", fval * 2, 3);
  check("GETFPREGS: cwd", f.cwd, 0x37f);
  fval = 2.5;
  memcpy(&f.xmm_space[7 * 4], &fval, 8);
  uint32_t mx = f.mxcsr;
  f.mxcsr |= 1U << 31;
  check("SETFPREGS: bad mxcsr", pt(PTRACE_SETFPREGS, c, 0, &f), -EINVAL);
  f.mxcsr = mx;
  check("SETFPREGS", pt(PTRACE_SETFPREGS, c, 0, &f), 0);
  static uint64_t x[2048];
  struct iovec w = {x, sizeof x};
  check("NT_X86_XSTATE", pt(P_GETREGSET, c, NT_X86_XSTATE, &w), 0);
  check("NT_X86_XSTATE: length", w.iov_len >= 576 && w.iov_len % 8 == 0, 1);
  check("NT_X86_XSTATE: xcr0", x[58] & 3, 3);
  check("NT_X86_XSTATE: same xmm7", memcmp((char *)x + 160 + 7 * 16, &fval, 8), 0);
  size_t len = w.iov_len;
  w.iov_len = 576;
  check("NT_X86_XSTATE: short write", pt(P_SETREGSET, c, NT_X86_XSTATE, &w), len == 576 ? 0 : -EFAULT);
  w.iov_len = len;
  uint64_t bv = x[64];
  x[64] = 1UL << 62;
  check("NT_X86_XSTATE: unknown part", pt(P_SETREGSET, c, NT_X86_XSTATE, &w), -EINVAL);
  x[64] = bv, x[66] = 1;
  check("NT_X86_XSTATE: reserved", pt(P_SETREGSET, c, NT_X86_XSTATE, &w), -EINVAL);
  x[66] = 0;
  check("NT_X86_XSTATE: write", pt(P_SETREGSET, c, NT_X86_XSTATE, &w), 0);
  check("FP result", end(c), 20);
}
#else
static long x7;
static int seven(void) {
  register long x0 asm("x0") = 0;
  register long x7r asm("x7") = 0x7777;
  register long x8 asm("x8") = SYS_getpid;
  asm volatile("svc #0" : "+r"(x0), "+r"(x7r) : "r"(x8) : "memory");
  x7 = x7r;
  return x7 == 0x7777 ? 30 : 31;
}

static long reg(pid_t c, int i) {
  struct user_regs_struct r;
  struct iovec v = {&r, sizeof r};
  long e = pt(P_GETREGSET, c, NT_PRSTATUS, &v);
  return e ? e : (long)r.regs[i];
}

static void arch(void) {
  struct user_regs_struct r;
  struct iovec v = {&r, sizeof r};
  pid_t c = start(seven, O_SYSGOOD);
  to(c, SYS_getpid);
  check("x7 at the entry", reg(c, 7), 0);
  go(c, P_SYSCALL, 0);
  check("x7 at the exit", reg(c, 7), 1);
  pt(P_GETREGSET, c, NT_PRSTATUS, &v);
  r.regs[7] = 5;
  pt(P_SETREGSET, c, NT_PRSTATUS, &v);
  check("x7 in the child", end(c), 30);
  c = start(seek, O_SYSGOOD);
  uint64_t tls[2] = {0, 9};
  struct iovec w = {tls, sizeof tls};
  check("NT_ARM_TLS", pt(P_GETREGSET, c, NT_ARM_TLS, &w), 0);
  check("NT_ARM_TLS: set", tls[0] != 0, 1);
  check("NT_ARM_TLS: length", w.iov_len >= 8, 1);
  w.iov_len = 8;
  check("NT_ARM_TLS: write", pt(P_SETREGSET, c, NT_ARM_TLS, &w), 0);
  v.iov_len = 12;
  check("NT_PRSTATUS: odd length", pt(P_GETREGSET, c, NT_PRSTATUS, &v), -EINVAL);
  to(c, NR);
  // 番号を -1 に: 呼ばずに x0 のまま
  int nr = -1;
  struct iovec n = {&nr, 4};
  check("NT_ARM_SYSTEM_CALL", pt(P_SETREGSET, c, NT_ARM_SYSTEM_CALL, &n), 0);
  v.iov_len = sizeof r;
  pt(P_GETREGSET, c, NT_PRSTATUS, &v);
  r.regs[0] = 55;
  pt(P_SETREGSET, c, NT_PRSTATUS, &v);
  check("skip: stop", go(c, P_SYSCALL, 0), (SIGTRAP | 0x80) << 8 | 0x7f);
  check("skip: x0", reg(c, 0), 55);
  check("skip: result", end(c), 55);
}
#endif

int main(void) {
  setvbuf(stdout, NULL, _IOLBF, 0);
  umask(027);
  fd = open("/proc/self/exe", O_RDONLY);
  infos();
  seccomp_stop();
  masks();
  steps();
  step_fork();
  emu();
  groupstop();
  rseqs();
  arch();
  printf("ptrace6: %d failed\n", fails);
  return fails != 0;
}
