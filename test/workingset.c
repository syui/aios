// 捨てたファイルのページの影 (workingset: memory.stat と /proc/vmstat の workingset_refault_file、cachestat の nr_evicted) と、
// 小さな入れもの (memory.max) の中の回収が Linux と同じか:
//   fits      入れものに入るファイルは、何度読んでも読みなおさない
//   read      入りきらないファイルを頭からくり返し読む (read): 捨てたものを読みなおした数、memory.pressure
//   evicted   cachestat: 捨てたものが nr_evicted に。POSIX_FADV_DONTNEED のあとは 0 で、読んでも読みなおしに数えない
//   mmap      写してくり返しさわる: 1 周に読むのは、ファイルの大きさの 2 倍まで (先読みしたばかりのものから捨てない)
//   hot       いつもさわっている 4 MB を写しておき、となりで入りきらないファイルを読む: 4 MB のほうは、ほとんど読みなおさない
// root で動かす (test/linux-vm.sh rootexec): ./workingset DIR [-v]。DIR は ext4。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define MB (1L << 20)
#define PAGES(mb) ((mb) * MB / 4096)

static const char *M = "/tmp/wscg", *G = "/tmp/wscg/w";
static int bad, loud;
static char buf[1 << 20];

static void check(const char *what, int ok, const char *fmt, double a, double b) {
  printf("%-46s %s", what, ok ? "ok" : "BAD ");
  if (loud && ok) putchar(' ');
  if (loud || !ok) printf(fmt, a, b);
  putchar('\n');
  fflush(stdout);
  bad += !ok;
}

static void die(const char *what) {
  printf("workingset: %s: %s\n", what, strerror(errno));
  exit(100);
}

static void put(const char *dir, const char *f, const char *s) {
  char p[256];
  snprintf(p, sizeof p, "%s/%s", dir, f);
  int d = open(p, O_WRONLY);
  if (d < 0 || write(d, s, strlen(s)) < 0) die(p);
  close(d);
}

// ファイル dir/f の "key 数" の数 (key が空なら、はじめの total= の数)
static double num(const char *dir, const char *f, const char *key) {
  static char b[16384];
  char p[256], *l;
  snprintf(p, sizeof p, "%s/%s", dir, f);
  int d = open(p, O_RDONLY);
  ssize_t n = d < 0 ? -1 : read(d, b, sizeof b - 1);
  if (n < 0) return -1;
  close(d);
  b[n] = 0;
  if (!*key) return (l = strstr(b, "total=")) ? atof(l + 6) : -1;
  size_t k = strlen(key);
  for (l = b; l && *l; l = strchr(l, '\n'), l += l != 0)
    if (!strncmp(l, key, k) && l[k] == ' ') return atof(l + k);
  return -1;
}

static double refaults(void) {
  return num(G, "memory.stat", "workingset_refault_file");
}

static int make(const char *dir, const char *name, long mb) {
  char p[256];
  snprintf(p, sizeof p, "%s/%s", dir, name);
  int d = open(p, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
  if (d < 0) die(p);
  unlink(p);
  memset(buf, 7, sizeof buf);
  for (long i = 0; i < mb; i++)
    if (write(d, buf, sizeof buf) != sizeof buf) die("write");
  if (fsync(d)) die("fsync");
  posix_fadvise(d, 0, 0, POSIX_FADV_DONTNEED);
  return d;
}

static void pass(int d, long mb) {
  for (long i = 0; i < mb; i++)
    if (pread(d, buf, sizeof buf, i * MB) != sizeof buf) die("pread");
}

static long touch(volatile char *m, long mb) {
  long s = 0;
  for (long i = 0; i < mb * MB; i += 4096) s += m[i];
  return s;
}

struct cs {
  uint64_t cache, dirty, writeback, evicted, recent;
};

static int cachestat_(int d, struct cs *s) {
  struct {
    uint64_t off, len;
  } r = {0, 0};
  return syscall(451, d, &r, s, 0);
}

// 入れものの中の子で f を。答えは子が思ったものでなかった数
static void inside(void (*f)(const char *), const char *dir) {
  fflush(stdout);
  pid_t p = fork();
  if (!p) {
    char me[16];
    snprintf(me, sizeof me, "%d", getpid());
    put(G, "cgroup.procs", me);
    bad = 0;
    f(dir);
    fflush(stdout);
    _exit(bad);
  }
  int st;
  waitpid(p, &st, 0);
  if (!WIFEXITED(st)) printf("workingset: the child died: %#x\n", st), bad++;
  else bad += WEXITSTATUS(st);
}

static void fits(const char *dir) {
  int d = make(dir, "ws-small", 8);
  double a = refaults();
  for (int k = 0; k < 4; k++) pass(d, 8);
  double n = refaults() - a;
  check("fits: read 8 MB in 32 MB 4 times", a >= 0 && n < 64, "%.0f refaults (from %.0f)", n, a);
}

static void again(const char *dir) {
  int d = make(dir, "ws-big", 48);
  double a = refaults(), g = num("/proc", "vmstat", "workingset_refault_file"), w = num(G, "memory.pressure", "");
  pass(d, 48);
  double n = refaults() - a;
  check("read: the first pass is not a refault", n < 64, "%.0f%.0s", n, 0);
  for (int k = 0; k < 3; k++) pass(d, 48);
  n = refaults() - a;
  check("read: 48 MB in 32 MB, the next 3 passes are", n > PAGES(48) * 1.5 && n < PAGES(48) * 3.2, "%.0f of %.0f", n, PAGES(48) * 3);
  n = num("/proc", "vmstat", "workingset_refault_file") - g;
  check("read: and in /proc/vmstat", n > PAGES(48) * 1.5, "%.0f%.0s", n, 0);
  double all = refaults(), act = num(G, "memory.stat", "workingset_activate_file"), res = num(G, "memory.stat", "workingset_restore_file");
  check("read: restore <= activate <= refault", res >= 0 && res <= act && act <= all, "%.0f %.0f", res, act);
  check("read: the wait is in memory.pressure", num(G, "memory.pressure", "") > w || w < 0, "%.0f from %.0f us", num(G, "memory.pressure", ""), w);

  struct cs s;
  if (cachestat_(d, &s)) {
    check("evicted: cachestat", errno == ENOSYS, "errno %.0f%.0s", errno, 0);
    return;
  }
  check("evicted: cached + evicted is the file", s.evicted > 0 && s.cache + s.evicted > PAGES(48) * .95 && s.cache + s.evicted <= PAGES(48), "%.0f + %.0f", s.cache, s.evicted);
  check("evicted: recent <= evicted", s.recent <= s.evicted, "%.0f of %.0f", s.recent, s.evicted);
  posix_fadvise(d, 0, 0, POSIX_FADV_DONTNEED);
  int e = cachestat_(d, &s);
  check("evicted: none after DONTNEED", !e && !s.evicted && s.cache < 64, "%.0f, cached %.0f", s.evicted, s.cache);
  a = refaults();
  pass(d, 16);
  n = refaults() - a;
  check("evicted: and reading is no refault", n < 64, "%.0f%.0s", n, 0);
}

static void mapped(const char *dir) {
  int d = make(dir, "ws-map", 48);
  char *m = mmap(0, 48 * MB, PROT_READ, MAP_SHARED, d, 0);
  if (m == MAP_FAILED) die("mmap");
  touch(m, 48);
  touch(m, 48);
  double a = refaults();
  for (int k = 0; k < 3; k++) touch(m, 48);
  double n = (refaults() - a) / PAGES(48) / 3;
  check("mmap: 48 MB in 32 MB, read back per round", n > .5 && n < 2, "%.2f times the file%.0s", n, 0);
}

static void hot(const char *dir) {
  int h = make(dir, "ws-hot", 4), d = make(dir, "ws-side", 64);
  char *m = mmap(0, 4 * MB, PROT_READ, MAP_PRIVATE, h, 0);
  if (m == MAP_FAILED) die("mmap");
  touch(m, 4);
  touch(m, 4);
  struct rusage a, b;
  getrusage(RUSAGE_SELF, &a);
  for (int k = 0; k < 3; k++)
    for (long i = 0; i < 64; i++) {
      if (pread(d, buf, sizeof buf, i * MB) != sizeof buf) die("pread");
      touch(m, 4);
    }
  getrusage(RUSAGE_SELF, &b);
  double n = b.ru_majflt - a.ru_majflt;
  check("hot: 4 MB in use beside a 64 MB read", n < 64, "%.0f major faults%.0s", n, 0);
}

int main(int argc, char **argv) {
  const char *dir = argc > 1 && argv[1][0] != '-' ? argv[1] : ".";
  loud = !strcmp(argv[argc - 1], "-v");
  if (mkdir(M, 0755) && errno != EEXIST) die(M);
  if (mount("none", M, "cgroup2", 0, 0)) die("mount cgroup2");
  put(M, "cgroup.subtree_control", "+memory");
  void (*all[])(const char *) = {fits, again, mapped, hot};
  for (unsigned i = 0; i < sizeof all / sizeof *all; i++) {
    if (mkdir(G, 0755)) die(G);
    put(G, "memory.max", "32M");
    inside(all[i], dir);
    if (rmdir(G)) die("rmdir");
  }
  umount(M);
  rmdir(M);
  printf("workingset: %d bad\n", bad);
  return bad;
}
