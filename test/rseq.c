// rseq(2) (restartable sequences): 頼みかたとまちがい、番号 (cpu_id、mm_cid)、ひと続きの命令のやりなおし (切りかえ、シグナル、
// membarrier、ほかのスレッドの membarrier と重なったとき)、fork と clone と exec、CPU を移りながらの fork、おかしな rseq_cs、
// tracer がシステムコールの番号を書いたとき。Linux 7.4 と同じ答え
// gcc -O2 -static -pthread -o rseq test/rseq.c
//   ふつうの libc は自分で rseq を頼むので、GLIBC_TUNABLES=glibc.pthread.rseq=0 で自分をもう一度起こしてから
//   sudo ./rseq null: 番地 0 に頼む (写せるのは CAP_SYS_RAWIO のある人だけ)
#define _GNU_SOURCE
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
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <ucontext.h>
#ifdef __aarch64__
#include <elf.h>
#endif
#include <unistd.h>

#define SIG 0x53053053
#define UNREG 1
struct R {
  volatile uint32_t cpu_start, cpu;
  volatile uint64_t cs;
  volatile uint32_t flags, node, cid, slice;
  uint8_t rest[32];
} __attribute__((aligned(64)));
struct cs { uint32_t version, flags; uint64_t start, len, abort; } __attribute__((aligned(32)));

static int fails;
static void check(const char *what, long got, long want) {
  int ok = got == want;
  printf("%s: %s: %ld", ok ? "ok" : "FAIL", what, got);
  if (!ok) printf(" (want %ld)", want);
  printf("\n");
  fails += !ok;
}
static long rq(volatile void *r, uint32_t len, int flags, uint32_t sig) {
  long v = syscall(SYS_rseq, r, len, flags, sig);
  return v < 0 ? -errno : v;
}
static long mb(int cmd, unsigned flags, int cpu) {
  long v = syscall(SYS_membarrier, cmd, flags, cpu);
  return v < 0 ? -errno : v;
}
static int ncpu;
static void pin(int c) {
  cpu_set_t s;
  CPU_ZERO(&s);
  if (c >= 0) CPU_SET(c, &s);
  else for (int i = 0; i < ncpu; i++) CPU_SET(i, &s);
  sched_setaffinity(0, sizeof s, &s);
}
static long ms(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1000 + t.tv_nsec / 1000000; }

// ---- ひと続きの命令 ----
#ifdef __x86_64__
#define PC(u) ((u)->uc_mcontext.gregs[REG_RIP])
#define TABLE(sig) \
  ".pushsection __rseq_cs, \"aw\"\n\t.balign 32\n3:\t.long 0, 0\n\t.quad 1f, 2f - 1f, 4f\n\t.popsection\n\t" \
  ".pushsection __rseq_abort, \"ax\"\n\t.long " #sig "\n4:\tjmp %l[aborted]\n\t.popsection\n\t" \
  "leaq 3b(%%rip), %%rax\n\tmovq %%rax, 8(%[r])\n"
// ずっと回る (やりなおさせられるまで)。中に入ったら *in を 1 に
#define SPIN(name, sig) \
  static int name(struct R *r, volatile int *in) { \
    asm goto(TABLE(sig) "1:\tmovl $1, (%[in])\n\tpause\n\tjmp 1b\n2:\n" : : [r] "r"(r), [in] "r"(in) : "rax", "memory", "cc" : aborted); \
  aborted: \
    return 1; \
  }
// 番号 (r の at バイト目) が idx のままなら *c に 1 を足す (atomic でなく、読んで足して書く)
static int add(struct R *r, long at, uint32_t idx, volatile long *c) {
  asm goto(TABLE(0x53053053) "1:\tcmpl %[idx], (%[r], %[at])\n\tjne %l[aborted]\n\tmovq (%[c]), %%rax\n\taddq $1, %%rax\n\tmovq %%rax, (%[c])\n2:\n"
           : : [r] "r"(r), [at] "r"(at), [idx] "r"(idx), [c] "r"(c) : "rax", "memory", "cc" : aborted);
  return 1;
aborted:
  return 0;
}
#else
#define PC(u) ((u)->uc_mcontext.pc)
#define TABLE(sig) \
  ".pushsection __rseq_cs, \"aw\"\n\t.balign 32\n3:\t.long 0, 0\n\t.quad 1f, 2f - 1f, 4f\n\t.popsection\n\t" \
  ".pushsection __rseq_abort, \"ax\"\n\t.inst " #sig "\n4:\tb %l[aborted]\n\t.popsection\n\t" \
  "adrp x9, 3b\n\tadd x9, x9, :lo12:3b\n\tstr x9, [%[r], #8]\n"
#define SPIN(name, sig) \
  static int name(struct R *r, volatile int *in) { \
    asm goto(TABLE(sig) "1:\tmov w9, #1\n\tstr w9, [%[in]]\n\tb 1b\n2:\n" : : [r] "r"(r), [in] "r"(in) : "x9", "memory", "cc" : aborted); \
  aborted: \
    return 1; \
  }
static int add(struct R *r, long at, uint32_t idx, volatile long *c) {
  asm goto(TABLE(0x53053053) "1:\tldr w9, [%[r], %[at]]\n\tcmp w9, %w[idx]\n\tb.ne %l[aborted]\n\tldr x9, [%[c]]\n\tadd x9, x9, #1\n\tstr x9, [%[c]]\n2:\n"
           : : [r] "r"(r), [at] "r"(at), [idx] "r"(idx), [c] "r"(c) : "x9", "memory", "cc" : aborted);
  return 1;
aborted:
  return 0;
}
#endif
SPIN(spin, 0x53053053)
SPIN(spin_bad, 0x53053054)

// 同じ CPU でじゃまをするプロセス (切りかえを起こす)
static pid_t rival(int cpu) {
  pid_t c = fork();
  if (!c) {
    prctl(PR_SET_PDEATHSIG, SIGKILL);
    pin(cpu);
    for (long t = ms(); ms() - t < 20000;);
    _exit(0);
  }
  return c;
}
static void stop(pid_t c) { kill(c, SIGKILL); waitpid(c, NULL, 0); }

// 子で f をして、終わりかた (シグナルなら 1000 + その番号)
static int in_child(int (*f)(long), long a) {
  fflush(stdout);
  pid_t c = fork();
  if (!c) _exit(f(a));
  int st;
  waitpid(c, &st, 0);
  return WIFSIGNALED(st) ? 1000 + WTERMSIG(st) : WEXITSTATUS(st);
}

static struct R area[2];

static int readonly(long a) {
  (void)a;
  return -rq(mmap(NULL, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0), 32, 0, SIG);
}

static void errors(void) {
  char *p = (char *)area;
  check("feature size", getauxval(27), 33);
  check("align", getauxval(28), 64);
  check("length 0", rq(p, 0, 0, SIG), -EINVAL);
  check("length 31", rq(p, 31, 0, SIG), -EINVAL);
  check("length 32, at 16", rq(p + 16, 32, 0, SIG), -EINVAL);
  check("length 40, at 32", rq(p + 32, 40, 0, SIG), -EINVAL);
  rq(p + 32, 40, UNREG, SIG);
  check("flags 4", rq(p, 32, 4, SIG), -EINVAL);
  check("unregister: none", rq(p, 32, UNREG, SIG), -EINVAL);
  check("unregister: null", rq(0, 0, UNREG, 0), -EINVAL);
  check("null", rq(0, 32, 0, SIG), -EFAULT);
  check("a kernel address", rq((void *)(1UL << 63), 32, 0, SIG), -EFAULT);
  check("read only", in_child(readonly, 0), EFAULT);
  for (int v2 = 0; v2 < 2; v2++) {
    uint32_t len = v2 ? 64 : 32;
    printf("length %u\n", len);
    memset(area, 0xff, sizeof area);
    struct R *r = area;
    check("register at 32", rq(p + 32, len, 0, SIG), v2 ? -EINVAL : 0);
    rq(p + 32, len, UNREG, SIG);
    memset(area, 0xff, sizeof area);
    check("register", rq(r, len, v2 ? 2 : 0, SIG), 0);
    check("cpu", (r->cpu == r->cpu_start) * 10 + (r->cpu < (unsigned)ncpu), 11);
    check("cs", r->cs, 0);
    check("flags", r->flags, 0);
    check("node, cid", r->node * 10 + r->cid, 0);
    check("not written past it", (r->slice == ~0u) * 10 + (r->rest[0] == 0xff), 11);
    check("again", rq(r, len, 0, SIG), -EBUSY);
    check("again: another signature", rq(r, len, 0, SIG + 1), -EPERM);
    check("again: another place", rq(area + 1, len, 0, SIG), -EINVAL);
    check("again: another length", rq(r, len + 1, 0, SIG), -EINVAL);
    check("unregister: another signature", rq(r, len, UNREG, SIG + 1), -EPERM);
    check("unregister: another place", rq(area + 1, len, UNREG, SIG), -EINVAL);
    check("unregister: another length", rq(r, len + 1, UNREG, SIG), -EINVAL);
    check("unregister: flags", rq(r, len, UNREG | 2, SIG), -EINVAL);
    r->cs = 12;
    check("unregister", rq(r, len, UNREG, SIG), 0);
    check("after: cpu_id_start", r->cpu_start, 0);
    check("after: cpu_id", r->cpu, ~0u);
    check("after: cs", r->cs, 12);
    check("after: unregister", rq(r, len, UNREG, SIG), -EINVAL);
  }
}

static int len_;  // いまの形 (32 か 64)

// 走る CPU を変えるたびに、cpu_id がついてくる
static int follow(long n) {
  int bad = 0;
  for (int i = 0; i < n; i++) {
    pin(i % ncpu);
    bad += area[0].cpu != (unsigned)(i % ncpu) || area[0].cpu_start != area[0].cpu || area[0].cid != 0;
  }
  return bad > 99 ? 99 : bad;
}
static int again(long a) { (void)a; return -rq(area, len_, 0, SIG); }
static void *in_thread(void *a) { (void)a; return (void *)(rq(area + 1, len_, 0, SIG) * 100 + rq(area + 1, len_, UNREG, SIG)); }

static void ids(char *self) {
  check("follows the CPU", follow(400), 0);
  check("fork: registered", in_child(again, 0), EBUSY);
  check("fork: follows the CPU", in_child(follow, 100), 0);
  pid_t v = vfork();
  if (!v) _exit(-rq(area, len_, UNREG, SIG));
  int st;
  waitpid(v, &st, 0);
  check("vfork: not registered", WEXITSTATUS(st), EINVAL);
  pthread_t t;
  void *r;
  pthread_create(&t, NULL, in_thread, NULL);
  pthread_join(t, &r);
  check("thread: not registered", (long)r, 0);
  fflush(stdout);
  if (!(v = fork())) execl(self, self, "probe", (char *)NULL), _exit(99);
  waitpid(v, &st, 0);
  check("exec: not registered", WEXITSTATUS(st), 0);
}

static volatile sig_atomic_t got;
static volatile uint64_t at_pc, at_cs;
static void handler(int s, siginfo_t *i, void *u) {
  (void)s, (void)i;
  at_pc = PC((ucontext_t *)u);
  at_cs = area[0].cs;
  got++;
}

static int bad_cs(long how) {
  static int in;
  struct R *r = area;
  prctl(PR_SET_DUMPABLE, 0);
  pin(0);
  pid_t c = rival(0);
  switch (how) {
  case 0: spin_bad(r, &in); break;                        // 飛ぶ先の前に、ちがう印
  case 1: r->cs = 1UL << 63; break;                       // カーネルの番地
  case 2: r->cs = 64; break;                              // 何もない番地
  case 3: r->cpu_start = 77; break;                       // 書きかえてはいけないところ
  case 4: munmap((void *)((uintptr_t)r & ~4095UL), 4096); break;
  }
  for (long t = ms(); ms() - t < 300;);
  if (how == 3) {
    long seen = r->cpu_start;
    pin(1);
    sched_yield();
    stop(c);
    return seen == 77 ? 7 : r->cpu_start == 1 && r->cpu == 1 ? 6 : 5;
  }
  stop(c);
  return 8;
}

extern struct cs __start___rseq_cs[], __stop___rseq_cs[];
#ifdef __aarch64__
// ひと続きの命令の途中に来たシグナルで止まっているあいだに、tracer がシステムコールの番号 (NT_ARM_SYSTEM_CALL) を書いても、
// 割り込みで入ったことは変わらない: ハンドラのもどる先は、やりなおしの場所
static int renumbered(long a) {
  (void)a;
  static volatile int in;
  volatile int *seen = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  pid_t c = fork();
  if (!c) {
    got = at_pc = 0;
    signal(SIGALRM, SIG_DFL);
    alarm(5);
    struct sigaction s = {.sa_sigaction = handler, .sa_flags = SA_SIGINFO};
    sigaction(SIGUSR1, &s, NULL);
    ptrace(PTRACE_TRACEME, 0, 0, 0);
    raise(SIGSTOP);
    while (!got) {
      in = 0;
      *seen = 1;
      spin(area, &in);
    }
    for (struct cs *x = __start___rseq_cs; x < __stop___rseq_cs; x++) if (x->abort == at_pc) _exit(0);
    _exit(3);
  }
  int st;
  waitpid(c, &st, 0);
  ptrace(PTRACE_CONT, c, 0, 0);
  for (long t = ms(); !*seen && ms() - t < 5000;);
  usleep(50000);
  kill(c, SIGUSR1);
  while (waitpid(c, &st, 0) == c && WIFSTOPPED(st)) {
    int s = WSTOPSIG(st), nr = SYS_getppid;
    struct iovec v = {&nr, sizeof nr};
    if (s == SIGUSR1 && ptrace(PTRACE_SETREGSET, c, NT_ARM_SYSTEM_CALL, &v)) return 4;
    ptrace(PTRACE_CONT, c, 0, s);
  }
  return WIFEXITED(st) ? WEXITSTATUS(st) : 5;
}
#endif
static void restarts(void) {
  struct R *r = area;
  static volatile int in;
  pin(0);
  // 切りかえ
  pid_t c = rival(0);
  int n = 0;
  for (int i = 0; i < 20; i++) n += spin(r, &in);
  check("preempted: starts again", n, 20);
  check("preempted: cs is cleared", r->cs, 0);
  // 外にいれば、消すだけ
  r->cs = (uintptr_t)__start___rseq_cs;
  long t = ms();
  while (r->cs && ms() - t < 5000);
  check("outside: cs is cleared", r->cs, 0);
  stop(c);
  // シグナル: ハンドラから見て、もどる先はもう中ではない
  struct sigaction a = {.sa_sigaction = handler, .sa_flags = SA_SIGINFO};
  sigaction(SIGALRM, &a, NULL);
  struct itimerval it = {{0, 3000}, {0, 3000}};
  setitimer(ITIMER_REAL, &it, NULL);
  int where = 0;
  for (n = 0; n < 10; n++) {
    int g = got;
    spin(r, &in);
    if (got == g) { n--; continue; }  // 切りかえのほうが先
    for (struct cs *x = __start___rseq_cs; x < __stop___rseq_cs; x++) where += x->abort == at_pc;
  }
  memset(&it, 0, sizeof it);
  setitimer(ITIMER_REAL, &it, NULL);
  check("signal: returns to the abort handler", where > 0, 1);
  check("signal: cs is cleared", at_cs, 0);
  pin(-1);
#ifdef __aarch64__
  check("signal: a tracer writes the syscall number", in_child(renumbered, 0), 0);
#endif
  check("wrong signature", in_child(bad_cs, 0), 1000 + SIGSEGV);
  check("cs in the kernel", in_child(bad_cs, 1), 1000 + SIGSEGV);
  check("cs at nothing", in_child(bad_cs, 2), 1000 + SIGSEGV);
  if (ncpu > 1) check("cpu_id_start overwritten", in_child(bad_cs, 3), len_ == 32 ? 6 : 1000 + SIGSEGV);
  check("unmapped", in_child(bad_cs, 4), 1000 + SIGSEGV);
}

// ---- 番号ごとの表に、atomic なしで ----
#define ROUNDS 200000
static struct { volatile long n; char pad[120]; } by_cpu[1024], by_cid[1024];
static volatile int big_cid, limit_;
static int threads_;
static void *counter(void *a) {
  (void)a;
  struct R r __attribute__((aligned(64)));
  memset(&r, 0, sizeof r);
  if (rq(&r, len_, 0, SIG)) return (void *)1;
  for (int i = 0; i < ROUNDS; i++) {
    uint32_t c;
    do c = r.cpu_start; while (!add(&r, 0, c, &by_cpu[c].n));
    do c = r.cid; while (!add(&r, offsetof(struct R, cid), c, &by_cid[c].n));
    if ((int)c >= limit_) big_cid = c + 1;
    if (i % 5000 == 0) sched_yield();
  }
  return (void *)rq(&r, len_, UNREG, SIG);
}
static void counts(void) {
  threads_ = ncpu * 2 > 32 ? 32 : ncpu * 2 + 1;
  // はじめのスレッドの分も (頼んだまま、join で眠っている)
  limit_ = threads_ < ncpu ? threads_ + 1 : ncpu;
  memset((void *)by_cpu, 0, sizeof by_cpu);
  memset((void *)by_cid, 0, sizeof by_cid);
  big_cid = 0;
  pthread_t t[33];
  long bad = 0, a = 0, b = 0;
  for (int i = 0; i < threads_; i++) pthread_create(&t[i], NULL, counter, NULL);
  for (int i = 0; i < threads_; i++) {
    void *r;
    pthread_join(t[i], &r);
    bad += (long)r;
  }
  for (int i = 0; i < 1024; i++) a += by_cpu[i].n, b += by_cid[i].n;
  check("threads", bad, 0);
  check("counts by cpu_id: lost", (long)threads_ * ROUNDS - a, 0);
  check("counts by mm_cid: lost", (long)threads_ * ROUNDS - b, 0);
  check("mm_cid: too big", big_cid, 0);
}

// ---- membarrier ----
enum { REG_RSEQ = 256, RSEQ = 128, REG_PRIVATE = 16, PRIVATE = 8 };
static volatile int inside, aborts, quit;
static void *spinner(void *a) {
  struct R r __attribute__((aligned(64)));
  memset(&r, 0, sizeof r);
  pin((long)a);
  if (rq(&r, len_, 0, SIG)) return (void *)1;
  while (!quit) {
    spin(&r, &inside);
    __atomic_add_fetch(&aborts, 1, __ATOMIC_SEQ_CST);
    // 次の inside より先に見えるように
    __atomic_thread_fence(__ATOMIC_SEQ_CST);
  }
  return (void *)rq(&r, len_, UNREG, SIG);
}
// ほかのスレッドも、ひっきりなしに (やりなおしのいらない) membarrier を呼んでいるとき。頼みが追いこされても、答えが返ったら、前からの
// ひと続きの命令はもう 1 つも進まない: 返ったあとに inside が書かれ、そのときまだ aborts が b のままなら、書いたのは前からのもの
static void *caller(void *a) {
  pin((long)a);
  while (!quit) mb(PRIVATE, 0, 0);
  return NULL;
}
static void overtaken(void) {
  pthread_t s, t[4];
  int n = ncpu - 2 > 4 ? 4 : ncpu - 2, on = 0;
  quit = aborts = inside = 0;
  check("membarrier: register the plain one", mb(REG_PRIVATE, 0, 0), 0);
  // 頼む相手は番号の順なので、ひと続きの命令は、おしまいの CPU で
  pthread_create(&s, NULL, spinner, (void *)(long)(ncpu - 1));
  for (long i = 0; i < n; i++) pthread_create(&t[i], NULL, caller, (void *)(i + 1));
  long calls = 0;
  for (long e = ms(); ms() - e < 3000; calls++) {
    int b = __atomic_load_n(&aborts, __ATOMIC_SEQ_CST);
    __atomic_store_n(&inside, 0, __ATOMIC_SEQ_CST);
    while (!__atomic_load_n(&inside, __ATOMIC_SEQ_CST));
    mb(RSEQ, 0, 0);
    __atomic_store_n(&inside, 0, __ATOMIC_SEQ_CST);
    while (!__atomic_load_n(&inside, __ATOMIC_SEQ_CST));
    on += __atomic_load_n(&aborts, __ATOMIC_SEQ_CST) == b;
  }
  check("membarrier: went on after the answer, while others ask too", on, 0);
  if (on) printf("  (%d of %ld calls)\n", on, calls);
  quit = 1;
  mb(RSEQ, 0, 0);
  pthread_join(s, NULL);
  for (int i = 0; i < n; i++) pthread_join(t[i], NULL);
}
static int unasked(long a) { (void)a; return -mb(RSEQ, 0, 0); }
static void barriers(char *self) {
  (void)self;
  check("membarrier: query", mb(0, 0, 0) & (RSEQ | REG_RSEQ), RSEQ | REG_RSEQ);
  if (len_ == 32) check("membarrier: not registered", in_child(unasked, 0), EPERM);
  check("membarrier: register", mb(REG_RSEQ, 0, 0), 0);
  check("membarrier: register, flags", mb(REG_RSEQ, 1, 0), -EINVAL);
  check("membarrier: flags 2", mb(RSEQ, 2, 0), -EINVAL);
  check("membarrier: registrations", mb(512, 0, 0), REG_RSEQ | 16);
  check("membarrier: no such CPU", mb(RSEQ, 1, 100000), 0);
  if (ncpu < 2) return;
  pthread_t t;
  quit = aborts = inside = 0;
  pin(0);
  pthread_create(&t, NULL, spinner, (void *)1);
  int missed = 0;
  for (int i = 0; i < 200; i++) {
    inside = 0;
    while (!inside);
    int b = aborts;
    mb(RSEQ, i & 1, i & 1 ? 1 : 0);
    long s = ms();
    while (aborts == b && ms() - s < 2000);
    missed += aborts == b;
  }
  check("membarrier: not started again", missed, 0);
  quit = 1;
  mb(RSEQ, 0, 0);
  pthread_join(t, NULL);
  if (ncpu > 2) overtaken();
  pin(-1);
}

// ---- CPU を移りつづけるスレッドと、ほかのスレッドの fork ----
// 番号を書いているとちゅうで、fork がそのページを写しにしても、落とされない (カーネルが、自分の書いた番号を、書きかえられたと見ない)
static void *mover(void *a) {
  struct R r __attribute__((aligned(64)));
  memset(&r, 0, sizeof r);
  if (rq(&r, len_, 0, SIG)) return (void *)1;
  long wrong = 0;
  for (int i = (long)a; !quit; i++) {
    pin(i % ncpu);
    wrong += r.cpu != (uint32_t)(i % ncpu) || r.cpu_start != r.cpu;
  }
  return (void *)(wrong + rq(&r, len_, UNREG, SIG));
}
static int forks(long a) {
  (void)a;
  pthread_t t[4];
  long bad = 0;
  quit = 0;
  for (long i = 0; i < 4; i++) pthread_create(&t[i], NULL, mover, (void *)i);
  for (long s = ms(); ms() - s < 2000;) {
    pid_t p = fork();
    if (!p) _exit(0);
    int st;
    bad += p < 0 || waitpid(p, &st, 0) != p || st;
  }
  quit = 1;
  for (int i = 0; i < 4; i++) {
    void *r;
    pthread_join(t[i], &r);
    bad += (long)r;
  }
  return bad != 0;
}

// 番地 0 への頼みは、頼んでいないのと同じ: 何度でもでき、mm_cid を使わない
static int at_null(void) {
  if (mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0)) {
    printf("rseq null: cannot map address 0: %s\n", strerror(errno));
    return 0;
  }
  int done = 0;
  for (int i = 0; i < 20; i++) done += rq(NULL, 32, 0, SIG) == 0;
  check("address 0: again and again", done, 20);
  check("address 0: then a real one", rq(area, 32, 0, SIG), 0);
  check("address 0: takes no mm_cid", ((struct R *)area)->cid, 0);
  printf("rseq null: %d failed\n", fails);
  return fails != 0;
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IOLBF, 0);
  if (argc > 1 && !strcmp(argv[1], "probe")) return rq(area, 32, 0, SIG) || rq(area, 32, UNREG, SIG);
  const char *e = getenv("GLIBC_TUNABLES");
  if (!e || !strstr(e, "rseq=0")) {
    setenv("GLIBC_TUNABLES", "glibc.pthread.rseq=0", 1);
    execv("/proc/self/exe", argv);
    return 2;
  }
  if (argc > 1 && !strcmp(argv[1], "null")) return at_null();
  alarm(200);
  ncpu = sysconf(_SC_NPROCESSORS_ONLN);
  errors();
  check("prctl: slice extension", (errno = 0, prctl(79, 1, 0, 0, 0) == -1 ? errno : 0), 524);
  for (len_ = 32; len_ <= 64; len_ += 32) {
    printf("length %d\n", len_);
    memset(area, 0, sizeof area);
    int r = rq(area, len_, 0, SIG);
    check("register", r, 0);
    if (r) break;
    ids("/proc/self/exe");
    restarts();
    counts();
    barriers(argv[0]);
    check("threads that change CPUs while another forks", in_child(forks, 0), 0);
    check("unregister", rq(area, len_, UNREG, SIG), 0);
  }
  printf("rseq: %d failed\n", fails);
  return fails != 0;
}
