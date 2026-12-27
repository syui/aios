// 大きなメモリを持つプロセスの fork、mremap、munmap、MADV_DONTNEED。カーネルは、すこしずつ、あいだでほかの人にゆずりながらするので
// (vm.rs の PageTable::alone、Loose)、同じプロセスのほかのスレッドから見て、ひと息にしたのと同じかを見る
//   order      ほかのスレッドが前から後ろへ順に書いているときの fork: 子に、あとに書いたものだけが見えることはない
//   change     ほかのスレッドが領域を作ったり外したり守りを変えたりしているときの fork
//   cut        写したファイルを切りつめているときの fork: 切りおわれば、子にも、切ったところの前の中身はない (private に書いたものも)
//   move       mremap で動かしているあいだに行き先をさわる: まだないか、もう中身があるか。0 には見えない
//   drop       munmap、MADV_DONTNEED、上に重ねる mmap のあと: 中身は 0、持っているページの数ももどる
//   file       共有で写したファイルを外したあと: 書いたものはファイルにあり、切りつめればのこらない
//   swap       スワップへ出したページがまざっていても: fork した子と親の中身、動かしたあと、もどしたスワップ (スワップがなければ、root なら
//              DIR のファイルで。DIR もなければしない)
//   kill       fork のとちゅうで殺されても、終わる
// cc -O2 -pthread -o bigsteps test/bigsteps.c && ./bigsteps [DIR]   (Linux でも通る)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/swap.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MiB (1UL << 20)
#define RW (PROT_READ | PROT_WRITE)
#define ANON (MAP_PRIVATE | MAP_ANONYMOUS)
#define BIG (64 * MiB)
#define PG 4096UL

static int fail;
static volatile int stop;

static void ok(const char *what, int good) {
  if (!good) {
    fail++;
    printf("FAIL %s (errno %d)\n", what, errno);
  }
}

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

/// 2 MiB にそろえた len バイト (まわりは PROT_NONE)
static char *room(size_t len) {
  char *p = mmap(0, len + 4 * MiB, PROT_NONE, ANON | MAP_NORESERVE, -1, 0);
  return (char *)(((unsigned long)p + 2 * MiB - 1) & ~(2 * MiB - 1));
}

static char *big(size_t len) {
  char *p = mmap(room(len), len, RW, ANON | MAP_FIXED, -1, 0);
  if (p == MAP_FAILED) {
    perror("mmap");
    exit(1);
  }
  return p;
}

static void fill(char *p, size_t len) {
  for (size_t i = 0; i < len; i += PG) *(unsigned long *)(p + i) = i + 1;
}

/// はじめに中身のちがうページの番号 (なければ -1)
static long wrong(const char *p, size_t len, int zero) {
  for (size_t i = 0; i < len; i += PG)
    if (*(volatile unsigned long *)(p + i) != (zero ? 0 : i + 1)) return i / PG;
  return -1;
}

static int reap(pid_t c) {
  int st = -1;
  while (waitpid(c, &st, 0) < 0 && errno == EINTR) {}
  return WIFEXITED(st) ? WEXITSTATUS(st) : 256 + WTERMSIG(st);
}

/// 持っているページ (RssAnon + RssFile + RssShmem)
static long rss(void) {
  long a = 0, b = 0;
  FILE *f = fopen("/proc/self/statm", "r");
  if (!f || fscanf(f, "%ld %ld", &a, &b) != 2) b = -1;
  if (f) fclose(f);
  return b;
}

// ---- order ----

static char *seq;

/// 2 MiB ごとの 1 ページに、前から順に同じ数を
static void *in_order(void *x) {
  for (unsigned long n = 1; !stop; n++)
    for (size_t i = 0; i < BIG; i += 2 * MiB) *(volatile unsigned long *)(seq + i) = n;
  return x;
}

static void order(void) {
  seq = big(BIG);
  fill(seq, BIG);
  for (size_t i = 0; i < BIG; i += 2 * MiB) *(unsigned long *)(seq + i) = 0;
  pthread_t t;
  stop = 0;
  pthread_create(&t, 0, in_order, 0);
  int bad = 0;
  double end = now() + 3;
  for (int k = 0; k < 100 && now() < end; k++) {
    pid_t c = fork();
    if (!c) {
      // 前のところほど新しい。いちばん前とうしろの差は 1 まで
      unsigned long first = *(unsigned long *)seq, last = first;
      for (size_t i = 0; i < BIG; i += 2 * MiB) {
        unsigned long v = *(unsigned long *)(seq + i);
        if (v > last || first - v > 1) _exit(1);
        last = v;
      }
      _exit(0);
    }
    bad += c < 0 || reap(c) != 0;
  }
  stop = 1;
  pthread_join(t, 0);
  ok("order: a later write without the earlier one in the child", !bad);
  munmap(seq, BIG);
}

// ---- change ----

static void *changes(void *x) {
  for (unsigned k = 0; !stop; k++) {
    char *p = mmap(0, 3 * MiB, RW, ANON, -1, 0);
    if (p == MAP_FAILED) continue;
    for (size_t i = 0; i < 3 * MiB; i += 16 * PG) p[i] = 1;
    mprotect(p + MiB, MiB, PROT_READ);
    if (k % 2) {
      char *q = mremap(p, MiB, 2 * MiB, MREMAP_MAYMOVE);
      munmap(q == MAP_FAILED ? p : q, 2 * MiB);
      munmap(p + MiB, 2 * MiB);
    } else {
      madvise(p, MiB, MADV_DONTNEED);
      munmap(p, 3 * MiB);
    }
  }
  return x;
}

static void change(void) {
  char *a = big(BIG);
  fill(a, BIG);
  pthread_t t[2];
  stop = 0;
  for (int i = 0; i < 2; i++) pthread_create(&t[i], 0, changes, 0);
  int bad = 0;
  double end = now() + 3;
  for (int k = 0; k < 40 && now() < end; k++) {
    pid_t c = fork();
    if (!c) {
      if (wrong(a, BIG, 0) >= 0) _exit(1);
      a[k * PG] = 0;
      _exit(0);
    }
    bad += c < 0 || reap(c) != 0;
  }
  stop = 1;
  for (int i = 0; i < 2; i++) pthread_join(t[i], 0);
  ok("change: the child's copy", !bad);
  ok("change: the parent's own", wrong(a, BIG, 0) < 0);
  munmap(a, BIG);
}

// ---- cut ----

static int cutfd;

static void *cutter(void *x) {
  usleep((long)x);
  if (ftruncate(cutfd, 0) || ftruncate(cutfd, BIG)) return (void *)1;
  return 0;
}

static void cut(void) {
  char *pad = big(BIG);
  fill(pad, BIG);
  int old = 0, bad = 0;
  double end = now() + 4;
  for (int k = 0; k < 24 && now() < end; k++) {
    cutfd = memfd_create("cut", 0);
    if (cutfd < 0 || ftruncate(cutfd, BIG)) return ok("cut: a file", 0);
    char *f = mmap(0, BIG, RW, MAP_PRIVATE, cutfd, 0), *s = mmap(0, BIG, RW, MAP_SHARED, cutfd, 0);
    for (size_t i = 0; i < BIG; i += 8 * PG) {
      s[i] = 1;
      if (i % (64 * PG)) (void)*(volatile char *)(f + i);
      else f[i] = 2;
    }
    pthread_t t;
    int p[2];
    void *r = 0;
    if (pipe(p)) return ok("cut: a pipe", 0);
    pthread_create(&t, 0, cutter, (void *)(long)(k * 150));
    pid_t c = fork();
    if (!c) {
      char x;
      close(p[1]);
      if (read(p[0], &x, 1) != 1) _exit(2);
      for (size_t i = 0; i < BIG; i += 8 * PG)
        if (f[i] || s[i]) _exit(1);
      _exit(0);
    }
    pthread_join(t, &r);
    for (size_t i = 0; i < BIG; i += 8 * PG) old |= f[i] | s[i];
    if (write(p[1], "x", 1) != 1) bad++;
    bad += r || c < 0 || reap(c) != 0;
    close(p[0]), close(p[1]), close(cutfd);
    munmap(f, BIG), munmap(s, BIG);
  }
  ok("cut: what was cut is gone in the parent", !old);
  ok("cut: what was cut is gone in the child", !bad);
  munmap(pad, BIG);
}

// ---- move ----

static char *volatile to;
static volatile long zeros, seen_in;
static __thread sigjmp_buf back;

static void segv(int s) {
  (void)s;
  siglongjmp(back, 1);
}

/// 行き先を、じかに (x が 0) か、カーネルに読んでもらう
static void *peek(void *x) {
  unsigned long at = 7;
  while (!stop) {
    at = at * 6364136223846793005UL + 1442695040888963407UL;
    size_t i = at % (BIG / PG) * PG;
    unsigned long v = 0;
    if (x) {
      struct iovec me = {&v, sizeof v}, it = {to + i, sizeof v};
      if (process_vm_readv(getpid(), &me, 1, &it, 1, 0) != sizeof v) continue;
    } else {
      if (sigsetjmp(back, 1)) continue;
      v = *(volatile unsigned long *)(to + i);
    }
    __atomic_add_fetch(v == i + 1 ? &seen_in : &zeros, 1, __ATOMIC_RELAXED);
  }
  return 0;
}

static void move(void) {
  struct sigaction sa = {.sa_handler = segv, .sa_flags = SA_NODEFER}, was;
  sigaction(SIGSEGV, &sa, &was);
  char *a = big(BIG), *two = room(BIG + 2 * MiB);
  // 2 MiB の中の位置がちがうところへ: 1 ページずつ動く
  char *b = two + 5 * PG;
  fill(a, BIG);
  to = b;
  stop = 0;
  pthread_t t[2];
  for (long i = 0; i < 2; i++) pthread_create(&t[i], 0, peek, (void *)i);
  int bad = 0;
  double end = now() + 4;
  for (int k = 0; k < 40 && now() < end; k++) {
    bad += mremap(a, BIG, BIG, MREMAP_MAYMOVE | MREMAP_FIXED, b) != b;
    usleep(500);
    if (k % 8 == 0) bad += wrong(b, BIG, 0) >= 0;
    bad += mremap(b, BIG, BIG, MREMAP_MAYMOVE | MREMAP_FIXED, a) != a;
    bad += mmap(b, BIG, PROT_NONE, ANON | MAP_FIXED | MAP_NORESERVE, -1, 0) != b;
  }
  stop = 1;
  for (int i = 0; i < 2; i++) pthread_join(t[i], 0);
  sigaction(SIGSEGV, &was, 0);
  ok("move: the calls and what is there", !bad && wrong(a, BIG, 0) < 0);
  ok("move: an empty page where one was being moved", !zeros);
  ok("move: the other threads saw the new place", seen_in > 0);
  // 動かしたのを、大きさも変えて、ひとりでえらんだところへ
  char *c = mremap(a, BIG, BIG + 4 * MiB, MREMAP_MAYMOVE);
  ok("move: growing", c != MAP_FAILED && wrong(c, BIG, 0) < 0 && wrong(c + BIG, 4 * MiB, 1) < 0);
  // 古いところをのこす
  char *d = mremap(c, BIG, BIG, MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0);
  ok("move: MREMAP_DONTUNMAP", d != MAP_FAILED && wrong(d, BIG, 0) < 0 && wrong(c, BIG, 1) < 0);
  munmap(c, BIG + 4 * MiB);
  munmap(d, BIG);
  munmap(two, BIG + 2 * MiB);
}

// ---- drop ----

static void drop(void) {
  long base = rss(), full = BIG / PG;
  char *a = big(BIG);
  fill(a, BIG);
  ok("drop: rss when full", rss() - base > full - 64);
  // はしは 2 MiB にそろわないように
  char *s = a + 3 * PG;
  size_t len = BIG - 9 * PG;
  ok("drop: MADV_DONTNEED", !madvise(s, len, MADV_DONTNEED) && rss() - base < 300 && wrong(s, len, 1) < 0 && *(unsigned long *)(a + 2 * PG) == 2 * PG + 1);
  fill(a, BIG);
  ok("drop: mmap over it", mmap(s, len, RW, ANON | MAP_FIXED, -1, 0) == s && rss() - base < 300 && wrong(s, len, 1) < 0);
  fill(a, BIG);
  ok("drop: munmap", !munmap(a, BIG) && rss() - base < 300 && rss() - base > -300);
}

// ---- file ----

static void file(void) {
  int fd = memfd_create("file", 0);
  if (fd < 0 || ftruncate(fd, BIG)) return ok("file: a file", 0);
  for (int k = 0; k < 3; k++) {
    char *p = mmap(0, BIG, RW, MAP_SHARED, fd, 0);
    if (p == MAP_FAILED) return ok("file: mmap", 0);
    if (k == 0) fill(p, BIG);
    ok("file: what was written", wrong(p, BIG, k == 2) < 0);
    munmap(p, BIG);
    unsigned long v = 1;
    ok("file: read", pread(fd, &v, sizeof v, BIG - PG) == sizeof v && v == (k == 2 ? 0 : BIG - PG + 1));
    if (k == 1) ok("file: cut", !ftruncate(fd, 0) && !ftruncate(fd, BIG));
  }
  close(fd);
}

// ---- swap ----

static long swapfree(void) {
  char line[128];
  long n = 0;
  FILE *f = fopen("/proc/meminfo", "r");
  while (f && fgets(line, sizeof line, f))
    if (sscanf(line, "SwapFree: %ld", &n) == 1) break;
  if (f) fclose(f);
  return n;
}

#ifndef MADV_PAGEOUT
#define MADV_PAGEOUT 21
#endif

/// path に mib MiB の mkswap の形のファイル
static int make_swap(const char *path, int mib) {
  static char page[4096];
  int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0600), bad = fd < 0;
  unsigned pages = mib * 256, head[3] = {1, pages - 1, 0};
  for (unsigned i = 0; i < pages && !bad; i++) bad = write(fd, page, sizeof page) != sizeof page;
  memcpy(page + 1024, head, sizeof head);
  memcpy(page + sizeof page - 10, "SWAPSPACE2", 10);
  bad = bad || pwrite(fd, page, sizeof page, 0) != sizeof page || fsync(fd);
  if (fd >= 0) close(fd);
  return bad;
}

static void swapped(const char *dir) {
  char path[256] = "";
  if (!swapfree() && dir && !geteuid()) {
    snprintf(path, sizeof path, "%s/bigsteps.swap", dir);
    ok("swap: a file to swap to", !make_swap(path, 160) && !swapon(path, 0));
  }
  long had = swapfree();
  int bad = 0, n = had < (long)(BIG / 1024 * 2) ? 0 : 4;
  if (!n) printf("(no swap)\n");
  for (int k = 0; k < n; k++) {
    char *a = big(BIG);
    fill(a, BIG);
    // 2 MiB おきに半分を出す
    for (size_t i = 0; i < BIG; i += 2 * MiB) madvise(a + i, MiB, MADV_PAGEOUT);
    if (k == 0) ok("swap: written out", had - swapfree() > (long)(BIG / 1024 / 4));
    pid_t c = fork();
    if (!c) _exit(wrong(a, BIG, 0) >= 0);
    if (k % 2) bad += c < 0 || reap(c) != 0;
    char *two = room(BIG + 2 * MiB), *b = two + 5 * PG;
    bad += mremap(a, BIG, BIG, MREMAP_MAYMOVE | MREMAP_FIXED, b) != b;
    if (k < 2) bad += wrong(b, BIG, 0) >= 0;
    if (!(k % 2)) bad += c < 0 || reap(c) != 0;
    munmap(two, BIG + 2 * MiB);
  }
  ok("swap: the child, the parent and what was moved", !bad);
  ok("swap: the slots came back", had - swapfree() < 4096);
  if (*path) ok("swap: swapoff", !swapoff(path) && !unlink(path));
}

// ---- kill ----

static void killed(void) {
  int bad = 0;
  for (int k = 0; k < 20; k++) {
    int p[2];
    if (pipe(p)) return ok("kill: a pipe", 0);
    pid_t c = fork();
    if (!c) {
      char *a = big(BIG);
      fill(a, BIG);
      if (write(p[1], "x", 1) != 1) _exit(1);
      for (;;) {
        pid_t g = fork();
        if (!g) _exit(0);
        if (g > 0) reap(g);
      }
    }
    char x;
    close(p[1]);
    if (c < 0 || read(p[0], &x, 1) != 1) bad++;
    close(p[0]);
    usleep(k * 300);
    if (c > 0) {
      kill(c, SIGKILL);
      bad += reap(c) != 256 + SIGKILL;
    }
  }
  ok("kill: in the middle of a fork", !bad);
}

int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IOLBF, 0);
  order();
  change();
  cut();
  move();
  drop();
  file();
  swapped(argc > 1 ? argv[1] : 0);
  killed();
  printf("bigsteps: %d failed\n", fail);
  return fail != 0;
}
