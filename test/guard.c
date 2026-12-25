// 見張りのところ (MADV_GUARD_INSTALL と REMOVE。無名のものは Linux 6.13、ファイルのものは 6.15 から。カーネル: vm.rs の
// Guards): 領域を分けずに、さわれば SIGSEGV (SEGV_MAPERR) になるところをおく。glibc 2.42 がスレッドのスタックの端に使う
//   置くと中身を捨てて、外せば 0 (ファイルならその中身) から。DONTNEED と FREE と mprotect では外れない。munmap して写し
//   なおせばない。mremap ではいっしょに移り、fork の子にもある (WIPEONFORK の子にはない)。システムコールは EFAULT
//   mlock をかけたところには置けない (EINVAL)。封じた読むだけの無名の領域には置けない (EPERM)。領域の数はふえない
// test/ldiff.sh guard で Linux とくらべる。CI (vm-ctests) では、want とちがえば 1
// gcc -O2 -static -o guard test/guard.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

#define PG 4096
#define INSTALL 102
#define REMOVE 103
#define RW (PROT_READ | PROT_WRITE)
#define ANON (MAP_PRIVATE | MAP_ANONYMOUS)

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
static const char *E(long r) { return r < 0 ? strerrorname_np(errno) : "ok"; }

static sigjmp_buf jb;
static volatile int code;
static void *volatile at;
static void segv(int sig, siginfo_t *si, void *u) {
  (void)sig, (void)u;
  code = si->si_code;
  at = si->si_addr;
  siglongjmp(jb, 1);
}
// さわってみて: 読めれば中身の字 (0 は .)、書けなければ小さい字のまま。SEGV_MAPERR は X、ACCERR は A、ほかは ?
static char rd(volatile char *p) {
  if (sigsetjmp(jb, 1)) return at != (void *)p ? '?' : code == SEGV_MAPERR ? 'X' : code == SEGV_ACCERR ? 'A' : '?';
  char c = *p;
  return c ? c : '.';
}
static char wr(volatile char *p, char c) {
  if (sigsetjmp(jb, 1)) return at != (void *)p ? '?' : code == SEGV_MAPERR ? 'X' : code == SEGV_ACCERR ? 'A' : '?';
  *p = c;
  return c;
}
static char buf[8][80];
static char *S(char *p, int n) {
  static int k;
  char *b = buf[k++ % 8];
  for (int i = 0; i < n; i++) b[i] = rd(p + (size_t)i * PG);
  b[n] = 0;
  return b;
}
static char *W(char *p, int n, char c) {
  static int k;
  static char w[4][80];
  char *b = w[k++ % 4];
  for (int i = 0; i < n; i++) b[i] = wr(p + (size_t)i * PG, c);
  b[n] = 0;
  return b;
}
static char *map(int n) {
  char *p = mmap(NULL, (size_t)n * PG, RW, ANON, -1, 0);
  for (int i = 0; i < n; i++) p[(size_t)i * PG] = 'a' + i;
  return p;
}
static int ma(void *p, int n, int adv) { return madvise(p, (size_t)n * PG, adv); }

// p をふくむ領域の数え: VmFlags の gu (なければ -)、Rss の kB、p から n ページにかかる領域の数
static char *sm(char *p, int n) {
  static char o[80];
  FILE *f = fopen("/proc/self/smaps", "r");
  char l[512];
  unsigned long s = 0, e = 0;
  int in = 0, areas = 0, gu = 0, rss = 0;
  while (fgets(l, sizeof l, f)) {
    if (sscanf(l, "%lx-%lx ", &s, &e) == 2 && strchr("0123456789abcdef", l[0])) {
      in = s < (unsigned long)p + (size_t)n * PG && e > (unsigned long)p;
      areas += in;
    }
    if (in && !strncmp(l, "VmFlags:", 8)) gu |= strstr(l, " gu") != NULL;
    if (in && !strncmp(l, "Rss:", 4)) rss += atoi(l + 4);
  }
  fclose(f);
  snprintf(o, sizeof o, "areas %d rss %d%s", areas, rss, gu ? " gu" : "");
  return o;
}
// pagemap の印: p present、f file、g guard、- なし
static char *pm(char *p, int n) {
  static char o[80];
  int fd = open("/proc/self/pagemap", O_RDONLY);
  for (int i = 0; i < n; i++) {
    uint64_t v = 0;
    if (pread(fd, &v, 8, ((uintptr_t)p / PG + i) * 8) != 8) v = 0;
    o[i] = v >> 58 & 1 ? v >> 63 ? '!' : 'g' : v >> 63 & 1 ? (v >> 61 & 1 ? 'f' : 'p') : '-';
  }
  o[n] = 0;
  close(fd);
  return o;
}

static void basic(void) {
  char *p = map(8);
  int r = ma(p + 2 * PG, 3, INSTALL);
  T("install 2..5", "ok", "%s", E(r));
  T("  read", "abXXXfgh", "%s", S(p, 8));
  T("  write", "zzXXXzzz", "%s", W(p, 8, 'z'));
  T("  pagemap", "ppgggppp", "%s", pm(p, 8));
  T("  smaps", "areas 1 rss 20 gu", "%s", sm(p, 8));
  r = ma(p + PG, 2, INSTALL);
  T("install 1..3 (over the edge)", "ok", "%s", E(r));
  T("  read", "zXXXXzzz", "%s", S(p, 8));
  r = ma(p, 8, MADV_DONTNEED);
  T("DONTNEED keeps the guards", "ok", "%s", E(r));
  T("  read", ".XXXX...", "%s", S(p, 8));
  W(p, 8, 'y');
  r = ma(p, 8, MADV_FREE);
  T("FREE keeps the guards", "ok", "%s", E(r));
  T("  write", "yXXXXyyy", "%s", W(p, 8, 'y'));
  r = mprotect(p + PG, 2 * PG, PROT_READ);
  T("mprotect r-- 1..3 (the area says no first)", "ok", "%s", E(r));
  T("  write", "xAAXXxxx", "%s", W(p, 8, 'x'));
  r = mprotect(p + PG, 3 * PG, PROT_NONE);
  T("mprotect --- 1..4", "ok", "%s", E(r));
  T("  read", "xAAAXxxx", "%s", S(p, 8));
  r = mprotect(p, 8 * PG, RW);
  T("mprotect rw-", "xXXXXxxx", "%s", S(p, 8));
  r = ma(p + 2 * PG, 1, REMOVE);
  T("remove 2", "ok", "%s", E(r));
  T("  read", "xX.XXxxx", "%s", S(p, 8));
  r = ma(p, 8, REMOVE);
  T("remove all", "ok", "%s", E(r));
  T("  read", "x....xxx", "%s", S(p, 8));
  T("  smaps (the flag stays)", " gu", "%s", strstr(sm(p, 8), " gu") ?: "none");
  r = ma(p, 8, REMOVE);
  T("remove again", "ok", "%s", E(r));
  ma(p + 3 * PG, 1, INSTALL);
  munmap(p + 2 * PG, 3 * PG);
  char *q = mmap(p + 2 * PG, 3 * PG, RW, ANON | MAP_FIXED, -1, 0);
  T("munmap and map again", "same x....x", "%s %.6s", q == p + 2 * PG ? "same" : "other", S(p, 6));
  ma(p, 8, INSTALL);
  T("over 3 areas", "XXXXXXXX", "%s", S(p, 8));
  ma(p, 8, REMOVE);
  T("  removed", "........", "%s", S(p, 8));
  munmap(p, 8 * PG);
}

static void errors(void) {
  char *p = map(6);
  T("unaligned", "EINVAL", "%s", E(madvise(p + 1, PG, INSTALL)));
  T("length 0", "ok", "%s", E(madvise(p, 0, INSTALL)));
  T("length 1", "ok", "%s", E(madvise(p, 1, INSTALL)));
  T("  read", "Xbcdef", "%s", S(p, 6));
  munmap(p + 2 * PG, PG);
  T("a hole: ENOMEM, but both sides get it", "ENOMEM", "%s", E(ma(p, 6, INSTALL)));
  T("  read", "XXXXXX", "%s", S(p, 6));
  T("remove over the hole", "ENOMEM", "%s", E(ma(p, 6, REMOVE)));
  T("  read", "..X...", "%s", S(p, 6));
  munmap(p, 6 * PG);
  p = map(4);
  mlock(p, 2 * PG);
  T("mlocked", "EINVAL", "%s", E(ma(p, 1, INSTALL)));
  T("not mlocked", "ok", "%s", E(ma(p + 2 * PG, 1, INSTALL)));
  T("mlock over a guard", "ENOMEM", "%s", E(mlock(p + 2 * PG, 2 * PG)));
  T("remove in an mlocked area", "ok", "%s", E(ma(p, 4, REMOVE)));
  T("  read", "ab.d", "%s", S(p, 4));
  munmap(p, 4 * PG);
  // 封じた領域: 読むだけの無名のものは EPERM、書けるものと、外すのはよい
  p = map(4);
  mprotect(p, 2 * PG, PROT_READ);
  ma(p + PG, 1, INSTALL);
  if (syscall(462, p, 4 * PG, 0) == 0) {
    T("sealed r--", "EPERM", "%s", E(ma(p, 1, INSTALL)));
    T("sealed r-- remove", "ok", "%s", E(ma(p, 2, REMOVE)));
    T("sealed rw-", "ok", "%s", E(ma(p + 3 * PG, 1, INSTALL)));
    T("  read", "a.cX", "%s", S(p, 4));
  }
  // カーネルの置いたページ (vDSO)
  FILE *f = fopen("/proc/self/maps", "r");
  char l[512];
  unsigned long s = 0;
  while (fgets(l, sizeof l, f))
    if (strstr(l, "[vdso]")) sscanf(l, "%lx", &s);
  fclose(f);
  T("vdso", "EINVAL EINVAL", "%s %s", E(ma((void *)s, 1, INSTALL)), E(ma((void *)s, 1, REMOVE)));
}

static void syscalls(void) {
  char *p = map(4), c[2 * PG];
  int fd[2];
  if (pipe(fd)) return;
  ma(p + PG, 1, INSTALL);
  T("write from a guard", "EFAULT", "%s", E(write(fd[1], p + PG, 1)));
  T("write into a guard", "EFAULT", "%s", E(write(fd[1], p + PG - 10, 20)));
  T("write up to a guard", "10", "%ld", (long)write(fd[1], p + PG - 10, 10));
  T("read to a guard", "EFAULT", "%s", E(read(fd[0], p + PG, 1)));
  struct iovec a = {c, 2 * PG}, b = {p, 2 * PG};
  long n = process_vm_readv(getpid(), &a, 1, &b, 1, 0);
  // 手本の arm64 の Linux には、ない (CONFIG_CROSS_MEMORY_ATTACH)
  T("process_vm_readv", "4096", "%ld", n < 0 && errno == ENOSYS ? PG : n);
  T("POPULATE_WRITE", "EFAULT", "%s", E(ma(p, 4, MADV_POPULATE_WRITE)));
  T("POPULATE_READ", "EFAULT", "%s", E(ma(p + PG, 1, MADV_POPULATE_READ)));
  unsigned char v[4];
  int r = mincore(p, 4 * PG, v);
  T("mincore", "ok 1011", "%s %d%d%d%d", E(r), v[0] & 1, v[1] & 1, v[2] & 1, v[3] & 1);
  int me = syscall(434, getpid(), 0);
  struct iovec io[2] = {{p, PG}, {p + 2 * PG, 2 * PG}};
  T("process_madvise (self)", "12288", "%ld", (long)syscall(440, me, io, 2, INSTALL, 0));
  T("  read", "XXXX", "%s", S(p, 4));
  T("process_madvise remove", "12288", "%ld", (long)syscall(440, me, io, 2, REMOVE, 0));
  T("  read", ".X..", "%s", S(p, 4));
  pid_t k = fork();
  if (!k) pause(), _exit(0);
  int kf = syscall(434, k, 0);
  T("process_madvise (a child)", "EINVAL", "%s", E(syscall(440, kf, io, 1, INSTALL, 0)));
  long w = ptrace(PTRACE_SEIZE, k, 0, 0);
  int st;
  ptrace(PTRACE_INTERRUPT, k, 0, 0);
  waitpid(k, &st, 0);
  errno = 0;
  ptrace(PTRACE_PEEKDATA, k, p + PG, 0);
  T("PEEKDATA in the child", "ok EIO", "%s %s", w ? "?" : "ok", strerrorname_np(errno));
  kill(k, SIGKILL);
  waitpid(k, &st, 0);
  close(kf), close(me), close(fd[0]), close(fd[1]);
  munmap(p, 4 * PG);
}

static void moves(void) {
  char *p = map(6);
  ma(p + PG, 1, INSTALL);
  ma(p + 4 * PG, 1, INSTALL);
  char *to = mmap(NULL, 16 * PG, PROT_NONE, ANON, -1, 0);
  char *q = mremap(p, 6 * PG, 6 * PG, MREMAP_MAYMOVE | MREMAP_FIXED, to);
  T("mremap moves them", "aXcdXf", "%s", q == to ? S(q, 6) : "?");
  q = mremap(q + 4 * PG, 2 * PG, 4 * PG, MREMAP_MAYMOVE | MREMAP_FIXED, to + 10 * PG);
  T("  a part, larger", "Xf..", "%s", q == to + 10 * PG ? S(q, 4) : "?");
  T("  what stays", "aXcd", "%s", S(to, 4));
  q = mremap(to, 4 * PG, 2 * PG, 0);
  T("  shrink", "aX", "%s", q == to ? S(q, 2) : "?");
  q = mremap(q, 2 * PG, 4 * PG, 0);
  T("  grow in place", "aX..", "%s", q == to ? S(q, 4) : E(-1));
  munmap(to, 16 * PG);
  p = map(4);
  ma(p + PG, 1, INSTALL);
  q = mremap(p, 4 * PG, 4 * PG, MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0);
  T("DONTUNMAP: the new and the old", "aXcd ....", "%s %s", q == MAP_FAILED ? E(-1) : S(q, 4), S(p, 4));
  munmap(p, 4 * PG);
  munmap(q, 4 * PG);
}

static void forks(void) {
  int fd[2];
  char b[40] = "";
  char *p = map(4), *w = map(4);
  if (pipe(fd)) return;
  ma(p + PG, 1, INSTALL);
  ma(w + PG, 1, INSTALL);
  ma(w, 4, MADV_WIPEONFORK);
  pid_t k = fork();
  if (!k) {
    char *a = S(p, 4), *c = S(w, 4);
    ma(p, 4, REMOVE);
    snprintf(b, sizeof b, "%s %s %s", a, c, S(p, 4));
    if (write(fd[1], b, sizeof b)) _exit(0);
  }
  if (read(fd[0], b, sizeof b) < 0) return;
  waitpid(k, NULL, 0);
  T("in a child (shared, wiped, removed there)", "aXcd .... a.cd", "%s", b);
  T("  the parent keeps them", "aXcd aXcd", "%s %s", S(p, 4), S(w, 4));
  close(fd[0]), close(fd[1]);
  munmap(p, 4 * PG), munmap(w, 4 * PG);
}

static void files(int shared, int memfd) {
  char name[] = "guard.tmp.XXXXXX", w[80];
  const char *k = memfd ? "memfd" : "file";
  int fd = memfd ? memfd_create("g", 0) : mkstemp(name), fl = shared ? MAP_SHARED : MAP_PRIVATE;
  if (!memfd) unlink(name);
  for (int i = 0; i < 10; i++)
    if (pwrite(fd, &(char){'a' + i}, 1, (off_t)i * PG) != 1) return;
  if (ftruncate(fd, 10 * PG)) return;
  char *p = mmap(NULL, 10 * PG, RW, fl, fd, 0);
  snprintf(w, sizeof w, "%s %s", k, shared ? "shared" : "private");
  T(w, "abcdefghij", "%s", S(p, 10));
  p[3 * PG] = 'D', p[6 * PG] = 'G';
  int r = ma(p + 3 * PG, 2, INSTALL);
  T("  install 3..5", "ok", "%s", E(r));
  T("  read", "abcXXfGhij", "%s", S(p, 10));
  // 書いたものは、共有ならファイルにある
  char c = 0;
  if (pread(fd, &c, 1, 3 * PG) != 1) c = '?';
  T("  the file", shared ? "D" : "d", "%c", c);
  r = ma(p + 3 * PG, 1, REMOVE);
  T("  remove 3", shared ? "abcDXfGhij" : "abcdXfGhij", "%s", S(p, 10));
  munmap(p, 10 * PG);
  // まわりを写すフォルト (fault-around) が、見張りの上に写さない
  p = mmap(NULL, 10 * PG, RW, fl, fd, 0);
  ma(p + PG, 1, INSTALL);
  ma(p + 5 * PG, 3, INSTALL);
  T("  around", shared ? "aXcDeXXXij" : "aXcdeXXXij", "%s", S(p, 10));
  T("  write", "zXzzzXXXzz", "%s", W(p, 10, 'z'));
  r = ma(p, 10, MADV_DONTNEED);
  T("  DONTNEED", shared ? "zXzzzXXXzz" : "aXcdeXXXij", "%s", S(p, 10));
  // 切りつめと穴あけでも外れない (見張りが先: 終わりより先でも SIGBUS でなく SIGSEGV)
  r = ftruncate(fd, 5 * PG);
  T("  after ftruncate", "XXX", "%s", S(p + 5 * PG, 3));
  r = ftruncate(fd, 10 * PG);
  T("  longer again", "XXX..", "%s", S(p + 5 * PG, 5));
  r = fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 0, 2 * PG);
  T("  a hole", ".X", "%s", S(p, 2));
  r = ma(p, 10, REMOVE);
  T("  removed", shared ? "..zzz....." : "..cde.....", "%s", S(p, 10));
  munmap(p, 10 * PG);
  p = mmap(NULL, 4 * PG, PROT_READ, fl, fd, 0);
  r = ma(p + PG, 1, INSTALL);
  T("  read only", shared ? "ok .Xzz" : "ok .Xcd", "%s %s", E(r), S(p, 4));
  munmap(p, 4 * PG);
  close(fd);
}

// たくさん置いて外す: 領域はふえない。スレッドがさわっているあいだも
static volatile int stop;
static char *area;
static void *toucher(void *a) {
  unsigned x = (unsigned)(long)a;
  long n = 0;
  while (!stop) {
    x = x * 1103515245 + 12345;
    // 偶数のページは、いつもさわれる
    size_t i = (x >> 16) % 512 & ~1ul;
    area[i * PG + 8 * (long)a] = 1;
    n++;
  }
  return (void *)n;
}
static void many(void) {
  area = mmap(NULL, 512 * PG, RW, ANON, -1, 0);
  pthread_t t[2];
  for (long i = 0; i < 2; i++) pthread_create(&t[i], NULL, toucher, (void *)(i + 1));
  int fail = 0, seen = 0;
  for (int k = 0; k < 20; k++) {
    for (int i = 1; i < 512; i += 2) fail += ma(area + (size_t)i * PG, 1, INSTALL) != 0;
    for (int i = 1; i < 512; i += 2) seen += rd(area + (size_t)i * PG) == 'X';
    for (int i = 1; i < 512; i += 2) fail += ma(area + (size_t)i * PG, 1, REMOVE) != 0;
    for (int i = 1; i < 512; i += 2) seen += wr(area + (size_t)i * PG, 'x') == 'x';
  }
  stop = 1;
  for (int i = 0; i < 2; i++) pthread_join(t[i], NULL);
  T("many (with 2 threads)", "0 failed 10240 right areas 1", "%d failed %d right %.7s", fail, seen, sm(area, 512));
  munmap(area, 512 * PG);
}

int main(void) {
  struct sigaction sa = {.sa_sigaction = segv, .sa_flags = SA_SIGINFO | SA_NODEFER};
  sigaction(SIGSEGV, &sa, NULL);
  sigaction(SIGBUS, &sa, NULL);
  char *p = map(1);
  if (ma(p, 1, INSTALL) && errno == EINVAL) {
    printf("no MADV_GUARD_INSTALL (Linux 6.13)\nguard: 0 failed\n");
    return 0;
  }
  basic();
  errors();
  syscalls();
  moves();
  forks();
  files(0, 0);
  files(1, 0);
  files(0, 1);
  files(1, 1);
  many();
  printf("guard: %d failed\n", bad);
  return bad != 0;
}
