// robust な futex を放すのと、放しているところの印 (robust list の list_op_pending) を消すのを、まとめてする
// (Linux 7.4 から。カーネル: futex.rs の wake と clear_pending と fixup_unlock、x86_64 の vdso.rs):
//   FUTEX_ROBUST_UNLOCK (WAKE、WAKE_BITSET、UNLOCK_PI): 語を 0 にし、uaddr2 の番地に 0 を書いてから起こす
//   FUTEX_ROBUST_LIST32: その番地は 4 バイト
//   __vdso_futex_robust_list64_try_unlock と 32 (x86_64): 待つものがいなければ、カーネルに入らずに。あいだで止められたら、
//     カーネルがかわりに印を消す (1 命令ずつ進めて見る)
// これがないと、放してから印を消すまでに殺されたスレッドのために、カーネルがもうほかの人のものになった語を書きかえうる
// あわせて、取りかけで死んだスレッドのかわりに、つぎを起こすこと (持ち主がほかの人で WAITERS の印がないときも)
// test/ldiff.sh robustunlock で Linux とくらべる。CI (vm-ctests) では、want とちがえば 1
// gcc -O2 -static -pthread -o robustunlock test/robustunlock.c
#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/mman.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define WAIT 0
#define WAKE 1
#define REQUEUE 3
#define WAKE_OP 5
#define LOCK_PI 6
#define UNLOCK_PI 7
#define WAIT_BITSET 9
#define WAKE_BITSET 10
#define PRIVATE 128
#define UNLOCK 512
#define LIST32 1024
#define WAITERS 0x80000000u
#define FULL 0x1122334455667788ull

static int bad;
__attribute__((format(printf, 3, 4))) static void T(const char *at, const char *want, const char *f, ...) {
  char g[300];
  va_list a;
  va_start(a, f);
  vsnprintf(g, sizeof g, f, a);
  va_end(a);
  int ok = !strcmp(g, want);
  printf("%s: %s%s%s\n", at, g, ok ? "" : "  <- want ", ok ? "" : want);
  bad += !ok;
  fflush(stdout);
}
static uint32_t word;
static uint64_t pop;
// 語と印を見せて、もとに戻す: "答え word pop"
static const char *show(long r) {
  static char b[4][80];
  static int k;
  char *s = b[k++ % 4], n[24];
  snprintf(n, sizeof n, "%ld", r);
  snprintf(s, 80, "%s word %x pop %llx", r < 0 ? strerrorname_np(errno) : n, word, (unsigned long long)pop);
  return s;
}
static long fu(uint32_t *u, int op, uint32_t val, const struct timespec *ts, void *u2, uint32_t v3) {
  return syscall(SYS_futex, u, op, val, ts, u2, v3);
}
static long un(uint32_t w, int op, uint32_t val, void *p, uint32_t v3) {
  word = w;
  pop = FULL;
  return fu(&word, op, val, NULL, p, v3);
}

struct waiter {
  pthread_t t;
  volatile pid_t tid;
  uint32_t *u, val;
  int op;
  volatile int r;
};
static void *waiting(void *a) {
  struct waiter *w = a;
  struct timespec ts;
  w->tid = gettid();
  if ((w->op & 127) == WAIT) {
    ts = (struct timespec){3, 0};
    w->r = fu(w->u, w->op, w->val, &ts, NULL, 0) ? errno : 0;
  } else {
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_sec += 3;
    w->r = fu(w->u, w->op, 0, &ts, NULL, 0) ? errno : 0;
    if (!w->r) fu(w->u, UNLOCK_PI, 0, NULL, NULL, 0);
  }
  return NULL;
}
// 眠るまで待つ
static void begin(struct waiter *w, uint32_t *u, uint32_t val, int op) {
  char p[64], l[256];
  *w = (struct waiter){.u = u, .val = val, .op = op, .r = -1};
  pthread_create(&w->t, NULL, waiting, w);
  for (int i = 0; i < 2000; i++) {
    usleep(1000);
    if (!w->tid) continue;
    snprintf(p, sizeof p, "/proc/self/task/%d/stat", w->tid);
    FILE *f = fopen(p, "r");
    char *s = f && fgets(l, sizeof l, f) ? strrchr(l, ')') : NULL;
    if (f) fclose(f);
    if (s && s[2] == 'S' && i > 5) break;
  }
}
static const char *end(struct waiter *w) {
  pthread_join(w->t, NULL);
  return w->r < 0 ? "?" : w->r ? strerrorname_np(w->r) : "woken";
}

static void calls(void) {
  uint32_t me = gettid();
  struct waiter w, x;
  char *ro = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  char *none = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  T("wake, nobody", "0 word 0 pop 0", "%s", show(un(me, WAKE | UNLOCK, 1, &pop, 0)));
  // 手本の arm64 の Linux (CONFIG_COMPAT なし) には、4 バイトの印がない (放してから EFAULT)
  long l32 = un(me, WAKE | UNLOCK | LIST32, 1, &pop, 0);
  int compat = !(l32 < 0 && errno == EFAULT && !word && access("/proc/ai", F_OK));
  if (compat) T("wake, 32 bit pop", "0 word 0 pop 1122334400000000", "%s", show(l32));
  T("wake_bitset", "0 word 0 pop 0", "%s", show(un(me, WAKE_BITSET | UNLOCK, 1, &pop, ~0u)));
  T("private", "0 word 0 pop 0", "%s", show(un(me, WAKE | UNLOCK | PRIVATE, 1, &pop, 0)));
  // 持ち主は見ない
  T("another owner", "0 word 0 pop 0", "%s", show(un(me + 1, WAKE | UNLOCK, 1, &pop, 0)));
  T("LIST32 alone", "0 word 5 pop 1122334455667788", "%s", show(un(5, WAKE | LIST32, 1, &pop, 0)));
  T("bitset 0", "EINVAL word 5 pop 1122334455667788", "%s", show(un(5, WAKE_BITSET | UNLOCK, 1, &pop, 0)));
  T("no pop", "EFAULT word 0 pop 1122334455667788", "%s", show(un(5, WAKE | UNLOCK, 1, NULL, 0)));
  T("read-only pop", "EFAULT word 0 pop 1122334455667788", "%s", show(un(5, WAKE | UNLOCK, 1, ro, 0)));
  word = 5, pop = FULL;
  T("unaligned word", "EINVAL word 5 pop 1122334455667788", "%s", show(fu((uint32_t *)((char *)&word + 1), WAKE | UNLOCK, 1, NULL, &pop, 0)));
  T("read-only word (private)", "EFAULT word 5 pop 1122334455667788", "%s", show(fu((uint32_t *)ro, WAKE | UNLOCK | PRIVATE, 1, NULL, &pop, 0)));
  T("no word", "EFAULT word 5 pop 1122334455667788", "%s", show(fu((uint32_t *)none, WAKE | UNLOCK, 1, NULL, &pop, 0)));
  struct timespec z = {0, 0};
  word = 5;
  T("wait", "ENOSYS word 5 pop 1122334455667788", "%s", show(fu(&word, WAIT | UNLOCK, 5, &z, &pop, 0)));
  T("wait_bitset", "ENOSYS word 5 pop 1122334455667788", "%s", show(fu(&word, WAIT_BITSET | UNLOCK, 5, &z, &pop, ~0u)));
  T("requeue", "ENOSYS word 5 pop 1122334455667788", "%s", show(fu(&word, REQUEUE | UNLOCK, 1, NULL, &pop, 0)));
  T("wake_op", "ENOSYS word 5 pop 1122334455667788", "%s", show(fu(&word, WAKE_OP | UNLOCK, 1, NULL, &pop, 0)));
  T("lock_pi", "ENOSYS word 5 pop 1122334455667788", "%s", show(fu(&word, LOCK_PI | UNLOCK, 1, NULL, &pop, 0)));
  T("an unknown command", "ENOSYS word 5 pop 1122334455667788", "%s", show(fu(&word, 20 | UNLOCK, 1, NULL, &pop, 0)));
  T("wait with LIST32", "EAGAIN word 5 pop 1122334455667788", "%s", show(fu(&word, WAIT | LIST32, 4, NULL, NULL, 0)));

  word = me | WAITERS, pop = FULL;
  begin(&w, &word, me | WAITERS, WAIT);
  begin(&x, &word, me | WAITERS, WAIT);
  long r = fu(&word, WAKE | UNLOCK, 1, NULL, &pop, 0);
  T("wake 1 of 2", "1 word 0 pop 0", "%s", show(r));
  T("  the first", "woken", "%s", end(&w));
  r = fu(&word, WAKE | UNLOCK, 1, NULL, &pop, 0);
  T("  the other", "1 woken", "%ld %s", r, end(&x));
  // 印を消せなければ、放すだけで起こさない
  word = 7;
  begin(&w, &word, 7, WAIT);
  T("no pop, 1 waiting", "EFAULT word 0 pop 0", "%s", show(fu(&word, WAKE | UNLOCK, 1, NULL, NULL, 0)));
  r = fu(&word, WAKE, 1, NULL, NULL, 0);
  T("  still waiting", "1 woken", "%ld %s", r, end(&w));

  T("unlock_pi", "0 word 0 pop 0", "%s", show(un(me, UNLOCK_PI | UNLOCK, 0, &pop, 0)));
  if (compat) T("unlock_pi, 32 bit pop", "0 word 0 pop 1122334400000000", "%s", show(un(me, UNLOCK_PI | UNLOCK | LIST32, 0, &pop, 0)));
  T("unlock_pi, not mine", "EPERM word 5 pop 1122334455667788", "%s", show(un(5, UNLOCK_PI | UNLOCK, 0, &pop, 0)));
  T("unlock_pi, no pop", "EFAULT word 0 pop 1122334455667788", "%s", show(un(me, UNLOCK_PI | UNLOCK, 0, NULL, 0)));
  word = 0, pop = FULL;
  fu(&word, LOCK_PI, 0, NULL, NULL, 0);
  begin(&w, &word, 0, LOCK_PI);
  int waiters = !!(word & WAITERS);
  r = fu(&word, UNLOCK_PI | UNLOCK, 0, NULL, &pop, 0);
  const char *how = end(&w);
  T("unlock_pi, 1 waiting", "waiters 1: 0 pop 0 woken word 0", "waiters %d: %ld pop %llx %s word %x", waiters, r, (unsigned long long)pop, how, word);
}

// 取りかけの印 (list_op_pending) をのこして死ぬスレッド
struct head {
  void *next;
  long off;
  void *pending;
};
static struct head h;
static uint32_t mine;
static void *dying(void *a) {
  h = (struct head){&h, 0, &mine};
  if (a) {
    mine = (uint32_t)gettid() | WAITERS;
    fu(&mine, WAKE | UNLOCK, 0, NULL, &h.pending, 0);
    mine = 0x1234;
  }
  syscall(SYS_set_robust_list, &h, sizeof h);
  return NULL;
}
static void deaths(void) {
  static const struct {
    const char *at;
    uint32_t v;
    const char *want;
  } c[] = {
      {"dies with a free lock pending", 0, "woken word 0"},
      {"dies, another owner, no WAITERS", 0x1234, "woken word 1234"},
      {"dies, another owner, WAITERS", 0x1234 | WAITERS, "ETIMEDOUT word 80001234"},
      {"dies, OWNER_DIED", 0x40000000, "woken word 40000000"},
  };
  for (unsigned i = 0; i < sizeof c / sizeof *c; i++) {
    struct waiter w;
    pthread_t t;
    mine = c[i].v;
    begin(&w, &mine, c[i].v, WAIT);
    pthread_create(&t, NULL, dying, NULL);
    pthread_join(t, NULL);
    const char *how = end(&w);
    T(c[i].at, c[i].want, "%s word %x", how, mine);
  }
  pthread_t t;
  mine = 0;
  pthread_create(&t, NULL, dying, &h);
  pthread_join(t, NULL);
  T("dies after FUTEX_ROBUST_UNLOCK", "word 1234 pending 0", "word %x pending %lx", mine, (long)h.pending);
}

#ifdef __x86_64__
typedef uint32_t (*unlock_fn)(uint32_t *, uint32_t, void *);
static void *vsym(const char *name) {
  char *b = (char *)getauxval(AT_SYSINFO_EHDR);
  if (!b) return NULL;
  Elf64_Phdr *ph = (void *)(b + ((Elf64_Ehdr *)b)->e_phoff);
  Elf64_Dyn *d = NULL;
  for (int i = 0; i < ((Elf64_Ehdr *)b)->e_phnum; i++)
    if (ph[i].p_type == PT_DYNAMIC) d = (void *)(b + ph[i].p_offset);
  Elf64_Sym *sy = NULL;
  const char *st = NULL;
  uint32_t *hash = NULL, n = 0;
  uint32_t *gnu = NULL;
  for (; d && d->d_tag; d++) {
    char *p = b + d->d_un.d_ptr;
    if (d->d_tag == DT_SYMTAB) sy = (void *)p;
    if (d->d_tag == DT_STRTAB) st = p;
    if (d->d_tag == DT_HASH) hash = (void *)p;
    if (d->d_tag == DT_GNU_HASH) gnu = (void *)p;
  }
  if (!sy || !st) return NULL;
  if (hash) {
    n = hash[1];
  } else if (gnu) {
    uint32_t *bk = gnu + 4 + gnu[2] * 2, *ch = bk + gnu[0];
    for (uint32_t i = 0; i < gnu[0]; i++)
      for (uint32_t k = bk[i]; k; k++) {
        if (k >= n) n = k + 1;
        if (ch[k - gnu[1]] & 1) break;
      }
  }
  for (uint32_t i = 1; i < n; i++)
    if (sy[i].st_shndx && !strcmp(st + sy[i].st_name, name)) return b + sy[i].st_value;
  return NULL;
}

// f を子に 1 命令ずつ進ませ、語が 0 になったすぐあとに止まったとき、もう印が消えているか
static const char *step(unlock_fn f, uint32_t v, uint32_t tid) {
  static char b[80];
  word = v, pop = FULL;
  int st, steps = 0;
  uint64_t seen = 1, last = 0;
  pid_t k = fork();
  if (!k) {
    ptrace(PTRACE_TRACEME, 0, 0, 0);
    raise(SIGSTOP);
    f(&word, tid, &pop);
    _exit(0);
  }
  waitpid(k, &st, 0);
  while (steps++ < 100000) {
    if (ptrace(PTRACE_SINGLESTEP, k, 0, 0) || waitpid(k, &st, 0) != k || !WIFSTOPPED(st)) break;
    struct user_regs_struct r;
    ptrace(PTRACE_GETREGS, k, 0, &r);
    long w = ptrace(PTRACE_PEEKDATA, k, &word, 0);
    last = ptrace(PTRACE_PEEKDATA, k, &pop, 0);
    if (seen && (uint32_t)w == 0) seen = 0, snprintf(b, sizeof b, "word 0 pop %llx", (unsigned long long)last);
  }
  if (seen) snprintf(b, sizeof b, "word never 0, pop %llx", (unsigned long long)last);
  if (!WIFEXITED(st)) kill(k, SIGKILL), waitpid(k, &st, 0);
  return b;
}
static void vdso(void) {
  unlock_fn f = (unlock_fn)vsym("__vdso_futex_robust_list64_try_unlock"), g = (unlock_fn)vsym("__vdso_futex_robust_list32_try_unlock");
  T("vdso", "found found", "%s %s", f ? "found" : "none", g ? "found" : "none");
  if (!f || !g) return;
  word = 100, pop = FULL;
  T("try_unlock 64", "100 word 0 pop 0", "%s", show(f(&word, 100, &pop)));
  word = 100, pop = FULL;
  T("try_unlock 32", "100 word 0 pop 1122334400000000", "%s", show(g(&word, 100, &pop)));
  word = 101, pop = FULL;
  T("try_unlock 64, not mine", "101 word 65 pop 1122334455667788", "%s", show(f(&word, 100, &pop)));
  word = 100 | WAITERS, pop = FULL;
  T("try_unlock 32, waiters", "2147483748 word 80000064 pop 1122334455667788", "%s", show(g(&word, 100, &pop)));
  T("stopped in between, 64", "word 0 pop 0", "%s", step(f, 100, 100));
  T("stopped in between, 32", "word 0 pop 1122334400000000", "%s", step(g, 100, 100));
  T("stopped in between, not mine", "word never 0, pop 1122334455667788", "%s", step(f, 101, 100));
}
#endif

int main(void) {
  word = 5;
  if (fu(&word, WAKE | UNLOCK, 1, NULL, &pop, 0) < 0 && errno == ENOSYS) {
    printf("no FUTEX_ROBUST_UNLOCK (Linux 7.4)\nrobustunlock: 0 failed\n");
    return 0;
  }
  calls();
  deaths();
#ifdef __x86_64__
  vdso();
#endif
  printf("robustunlock: %d failed\n", bad);
  return bad != 0;
}
