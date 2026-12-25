// PR_SET_MDWE (Memory-Deny-Write-Execute: 書けて実行もできるメモリを作らせない約束。systemd の MemoryDenyWriteExecute):
// 印の答え、mmap と mprotect と shmat、いくつかの領域にまたがる mprotect、スレッド、fork と exec の受けつぎ (NO_INHERIT)、
// 書けて実行もできるセグメントのプログラム。それと PR_SET_THP_DISABLE の PR_THP_DISABLE_EXCEPT_ADVISED (Linux 6.18 から)
// test/ldiff.sh mdwe で Linux とくらべる。CI (vm-ctests) では、want とちがえば 1
// gcc -O2 -static -pthread -o mdwe test/mdwe.c
#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/shm.h>
#include <sys/wait.h>
#include <unistd.h>

#define SET 65
#define GET 66
#define REFUSE 1
#define NOINH 2
#define R PROT_READ
#define W PROT_WRITE
#define X PROT_EXEC
#define PG 4096

static int bad;
__attribute__((format(printf, 3, 4))) static void T(const char *at, const char *want, const char *f, ...) {
  char g[400];
  va_list a;
  va_start(a, f);
  vsnprintf(g, sizeof g, f, a);
  va_end(a);
  int ok = !strcmp(g, want);
  printf("%s: %s", at, g);
  if (!ok) printf("  <- want %s", want), bad++;
  puts("");
  fflush(stdout);
}
// errno の名前 (r が負なら)
static const char *E(long r) {
  static char b[12][24];
  static int k;
  char *p = b[k = (k + 1) % 12];
  if (r >= 0) return snprintf(p, 24, "%ld", r), p;
  return snprintf(p, 24, "%s", strerrorname_np(errno)), p;
}
static const char *P(int op, long a, long b, long c, long d) { return E(prctl(op, a, b, c, d)); }
// 印を順に: 数なら op に入れた答えと、そのあとの get の答え (引数の中で並べると、呼ぶ順が決まらない)
static const char *sets(int op, int get, int n, const int (*v)[2]) {
  static char o[200];
  *o = 0;
  for (int i = 0; i < n; i++) {
    const char *a = P(op, v[i][0], v[i][1], 0, 0);
    sprintf(o + strlen(o), "%s%s %s", i ? ", " : "", a, P(get, 0, 0, 0, 0));
  }
  return o;
}
#define SETS(op, get, ...) sets(op, get, sizeof((int[][2]){__VA_ARGS__}) / 8, (const int[][2]){__VA_ARGS__})
// 子で動かして、終わりかたを返す
static int child(void (*f)(void)) {
  fflush(stdout);
  pid_t p = fork();
  if (!p) bad = 0, f(), fflush(stdout), _exit(bad);
  int st = -1;
  waitpid(p, &st, 0);
  if (WIFEXITED(st)) bad += WEXITSTATUS(st);
  else bad++, printf("child: signal %d\n", WTERMSIG(st));
  return st;
}
static void *map(int prot, int flags) { return mmap(0, PG, prot, flags | MAP_ANONYMOUS, -1, 0); }
static const char *M(void *p) { return p == MAP_FAILED ? E(-1) : "ok"; }

static void args(void) {
  T("bad args", "EINVAL EINVAL EINVAL EINVAL EINVAL", "%s %s %s %s %s", P(SET, NOINH, 0, 0, 0), P(SET, 7, 0, 0, 0), P(SET, 0, 7, 0, 0), P(SET, 0, 0, 7, 0), P(SET, 0, 0, 0, 7));
  T("bad get", "EINVAL EINVAL EINVAL EINVAL", "%s %s %s %s", P(GET, 7, 0, 0, 0), P(GET, 0, 7, 0, 0), P(GET, 0, 0, 7, 0), P(GET, 0, 0, 0, 7));
  T("none", "0 0", "%s", SETS(SET, GET, {0, 0}));
}
static void set1(void) {
  T("refuse", "0 1, 0 1, EPERM 1, EPERM 1", "%s", SETS(SET, GET, {REFUSE, 0}, {REFUSE, 0}, {0, 0}, {REFUSE | NOINH, 0}));
}
static void set3(void) {
  T("both", "0 3, 0 3, EPERM 3, EPERM 3", "%s", SETS(SET, GET, {REFUSE | NOINH, 0}, {REFUSE | NOINH, 0}, {0, 0}, {REFUSE, 0}));
}

// 1 つのメモリに順に mprotect して、答えを並べる
static const char *seq(int prot, int flags, int n, const int *to) {
  static char out[8][80];
  static int k;
  char *o = out[k = (k + 1) % 8];
  *o = 0;
  void *p = map(prot, flags);
  if (p == MAP_FAILED) return E(-1);
  for (int i = 0; i < n; i++) sprintf(o + strlen(o), "%s%s", i ? " " : "", E(mprotect(p, PG, to[i])));
  munmap(p, PG);
  return o;
}
#define SEQ(prot, flags, ...) seq(prot, flags, sizeof((int[]){__VA_ARGS__}) / sizeof(int), (int[]){__VA_ARGS__})

static void *thread_map(void *a) { return map(R | W | X, MAP_PRIVATE); }

static void maps(void) {
  int on = prctl(GET, 0, 0, 0, 0) & REFUSE;
  const char *no = on ? "EACCES" : "ok";
  char w[200];
  char path[] = "/tmp/mdweXXXXXX";
  int fd = mkstemp(path);
  unlink(path);
  if (ftruncate(fd, 8 * PG)) perror("ftruncate");
  // 新しく写す
  for (int sh = 1; sh <= 2; sh++) {
    int f = sh == 1 ? MAP_SHARED : MAP_PRIVATE;
    snprintf(w, sizeof w, "ok %s %s ok ok", no, no);
    T(sh == 1 ? "mmap shared" : "mmap private", w, "%s %s %s %s %s", M(map(R | X, f)), M(map(W | X, f)), M(map(R | W | X, f)), M(map(R | W, f)), M(map(X, f)));
    snprintf(w, sizeof w, "ok %s", no);
    T(" file", w, "%s %s", M(mmap(0, PG, R | X, f, fd, 0)), M(mmap(0, PG, R | W | X, f, fd, 0)));
  }
  // 決まった場所に: 断るときは、前の領域がのこる。EEXIST は先
  char *p = mmap(0, 4 * PG, R | W, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  p[0] = 5;
  void *q = mmap(p, PG, R | W | X, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
  int keep = p[0];
  snprintf(w, sizeof w, "%s %d, noreplace EEXIST, over EACCES", no, on ? 5 : 0);
  if (!on) strcpy(w + strlen(w) - 6, "ok");
  const char *a = M(q), *b = M(mmap(p, PG, R | W | X, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0));
  T("fixed", w, "%s %d, noreplace %s, over %s", a, keep, b, M(mmap(p, PG, W | X, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0)));
  T("fixed read exec", "ok", "%s", M(mmap(p, PG, R | X, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0)));
  // 変える
  T("exec stays", "0 0 0", "%s", SEQ(R | X, MAP_SHARED, R | X, X, R | X));
  T("add exec", on ? "EACCES EACCES 0" : "0 0 0", "%s", SEQ(R, MAP_SHARED, R | X, X, R));
  T("write exec", on ? "EACCES EACCES 0 EACCES" : "0 0 0 0", "%s", SEQ(W, MAP_PRIVATE, W | X, R | X, R, X));
  T("exec to write", on ? "EACCES 0 EACCES" : "0 0 0", "%s", SEQ(R | X, MAP_PRIVATE, R | W | X, R | W, R | X));
  T("exec to none", on ? "0 EACCES" : "0 0", "%s", SEQ(R | X, MAP_PRIVATE, PROT_NONE, R | X));
  // 実行できる・できる・できない・できる: はじめの 2 つは変わってから断る
  char *m = mmap(0, 4 * PG, R | X, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  mprotect(m + 2 * PG, PG, R);
  mprotect(m + PG, PG, X);
  const char *r = E(mprotect(m, 4 * PG, X));
  char got[8] = "";
  FILE *fp = fopen("/proc/self/maps", "r");
  char l[300];
  while (fgets(l, sizeof l, fp)) {
    unsigned long s, e;
    char pr[8];
    if (sscanf(l, "%lx-%lx %7s", &s, &e, pr) != 3) continue;
    for (int i = 0; i < 4; i++)
      if (s <= (unsigned long)m + i * PG && (unsigned long)m + i * PG < e) got[i] = pr[0] == 'r' ? (pr[2] == 'x' ? 'b' : 'r') : pr[2];
  }
  fclose(fp);
  T("across", on ? "EACCES xxrb" : "0 xxxx", "%s %s", r, got);
  // System V の共有メモリ
  int id = shmget(IPC_PRIVATE, PG, 0700 | IPC_CREAT);
  void *s1 = shmat(id, 0, SHM_EXEC), *s2;
  const char *e1 = s1 == (void *)-1 ? E(-1) : "ok";
  s2 = shmat(id, 0, SHM_EXEC | SHM_RDONLY);
  const char *e2 = s2 == (void *)-1 ? E(-1) : "ok";
  void *s3 = shmat(id, 0, 0);
  snprintf(w, sizeof w, "%s ok ok", no);
  T("shmat", w, "%s %s %s", e1, e2, s3 == (void *)-1 ? E(-1) : "ok");
  shmctl(id, IPC_RMID, 0);
  // ほかのスレッドも
  pthread_t t;
  void *tr = 0;
  pthread_create(&t, 0, thread_map, 0);
  pthread_join(t, &tr);
  T("thread", on ? "refused" : "mapped", "%s", tr == MAP_FAILED ? "refused" : "mapped");
  close(fd);
}
static void on1(void) {
  prctl(SET, REFUSE, 0, 0, 0);
  maps();
}

static char *self;
static int run(const char *path, char *arg) {
  fflush(stdout);
  pid_t p = fork();
  if (!p) execl(path, path, arg, (char *)0), _exit(111);
  int st = -1;
  waitpid(p, &st, 0);
  return WIFEXITED(st) ? WEXITSTATUS(st) : 1000 + WTERMSIG(st);
}
static void isset(void) { printf("mdwe %d\n", prctl(GET, 0, 0, 0, 0)), fflush(stdout); }
static int fork_get(void) {
  pid_t p = fork();
  if (!p) _exit(prctl(GET, 0, 0, 0, 0));
  int st = -1;
  waitpid(p, &st, 0);
  return WEXITSTATUS(st);
}

// 1 つのセグメントだけのプログラム (終わりの値は 7)
static const char *tiny(int flags) {
  static char path[2][40];
  static int k;
  char *o = path[k ^= 1];
  snprintf(o, 40, "/tmp/mdwe-tiny-%d-%d", getpid(), flags);
#ifdef __aarch64__
  static const unsigned code[] = {0xd28000e0, 0xd2800ba8, 0xd4000001};
  int mach = EM_AARCH64;
#else
  static const unsigned char code[] = {0xbf, 7, 0, 0, 0, 0xb8, 60, 0, 0, 0, 0x0f, 0x05};
  int mach = EM_X86_64;
#endif
  struct {
    Elf64_Ehdr e;
    Elf64_Phdr p;
    char c[sizeof code];
  } x = {.e = {.e_ident = {0x7f, 'E', 'L', 'F', 2, 1, 1}, .e_type = ET_EXEC, .e_machine = mach, .e_version = 1, .e_entry = 0x400000 + sizeof(Elf64_Ehdr) + sizeof(Elf64_Phdr), .e_phoff = sizeof(Elf64_Ehdr), .e_ehsize = sizeof(Elf64_Ehdr), .e_phentsize = sizeof(Elf64_Phdr), .e_phnum = 1},
         .p = {PT_LOAD, flags, 0, 0x400000, 0x400000, sizeof x, sizeof x, PG}};
  memcpy(x.c, code, sizeof code);
  int fd = open(o, O_CREAT | O_TRUNC | O_WRONLY, 0755);
  if (write(fd, &x, sizeof x) != sizeof x) perror("write");
  close(fd);
  return o;
}

static void inherit1(void) {
  const char *rx = tiny(PF_R | PF_X), *rwx = tiny(PF_R | PF_W | PF_X);
  T("exec plain", "7 7", "%d %d", run(rx, 0), run(rwx, 0));
  prctl(SET, REFUSE, 0, 0, 0);
  T("fork keeps", "1", "%d", fork_get());
  T("exec keeps", "1", "%d", run(self, "--get"));
  T("exec of a writable and executable segment", "7 1011", "%d %d", run(rx, 0), run(rwx, 0));
  unlink(rx), unlink(rwx);
}
static void inherit3(void) {
  prctl(SET, REFUSE | NOINH, 0, 0, 0);
  T("no inherit: self", "EACCES", "%s", M(map(R | W | X, MAP_PRIVATE)));
  T("no inherit: fork", "0", "%d", fork_get());
  T("no inherit: exec in a child", "0", "%d", run(self, "--get"));
  fflush(stdout);
  if (!bad) execl(self, self, "--last", (char *)0);
}
static void thp(void) {
#define TS 41
#define TG 42
  T("thp bad", "EINVAL EINVAL EINVAL EINVAL", "%s %s %s %s", P(TS, 1, 1, 0, 0), P(TS, 1, 4, 0, 0), P(TS, 0, 2, 0, 0), P(TS, 1, 2, 1, 0));
  T("thp flags", "0 3, 0 1, 0 3, 0 0", "%s", SETS(TS, TG, {1, 2}, {1, 0}, {1, 2}, {0, 0}));
  prctl(TS, 1, 2, 0, 0);
  T("thp exec", "3", "%d", run(self, "--thp"));
}

int main(int c, char **v) {
  if (c > 1 && !strcmp(v[1], "--get")) return prctl(GET, 0, 0, 0, 0);
  if (c > 1 && !strcmp(v[1], "--thp")) return prctl(TG, 0, 0, 0, 0);
  if (c > 1 && !strcmp(v[1], "--last")) {
    isset();
    return prctl(GET, 0, 0, 0, 0) != 0;
  }
  self = realpath("/proc/self/exe", 0);
  child(args);
  child(set1);
  child(set3);
  child(maps);
  child(on1);
  child(inherit1);
  child(inherit3);
  child(thp);
  printf("%d failed\n", bad);
  return bad != 0;
}
