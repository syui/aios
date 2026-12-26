// 大きな mprotect と mremap (kernel/src/vm.rs の resync と move_area): 途中でほかのスレッドが fork、mremap、munmap しても、
// さいごはどのページも領域の許しのとおり。2 MiB の中の位置が同じものと、ちがうもの。Linux と同じ答え
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#define MB (1ul << 20)
#define PG 4096ul
static int bad;
static void ck(int ok, const char *what, long v) {
  printf("  %s %s (%ld)\n", ok ? "ok  " : "FAIL", what, v);
  bad += !ok;
}
static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}
static __thread sigjmp_buf env;
static void segv(int s) { siglongjmp(env, s); }
// p に書けるか (読めるなら中身は変えない)
static int can_write(volatile char *p) {
  if (sigsetjmp(env, 1))
    return 0;
  *p = *p;
  return 1;
}
static int can_read(volatile char *p) {
  if (sigsetjmp(env, 1))
    return 0;
  (void)*p;
  return 1;
}
static void fill(char *p, size_t n, unsigned k) {
  for (size_t i = 0; i < n; i += PG)
    *(unsigned *)(p + i) = k + i / PG;
}
// ちがっているページの数
static long differ(char *p, size_t n, unsigned k) {
  long d = 0;
  for (size_t i = 0; i < n; i += PG)
    d += *(unsigned *)(p + i) != k + i / PG;
  return d;
}
static long rss(void) {
  long a, b = -1;
  FILE *f = fopen("/proc/self/statm", "r");
  if (f && fscanf(f, "%ld %ld", &a, &b) != 2)
    b = -1;
  if (f)
    fclose(f);
  return b;
}

static char *zone;
static volatile int stop;
static size_t N = 128 * MB;
// zone の許しを変えつづける
static void *flip(void *a) {
  while (!stop) {
    mprotect(zone, N, PROT_READ);
    mprotect(zone, N, PROT_READ | PROT_WRITE);
  }
  return a;
}

int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IOLBF, 0);
  struct sigaction sa = {.sa_handler = segv, .sa_flags = SA_NODEFER};
  sigaction(SIGSEGV, &sa, 0);
  sigaction(SIGBUS, &sa, 0);

  // mremap: 大きさ、2 MiB の中のずれ (元と先)
  static const size_t C[][3] = {{8 * MB, 0, 0}, {8 * MB, 5, 5}, {8 * MB, 5, 9}, {3 * MB, 511, 511}, {33 * MB, 100, 100}, {MB, 3, 3}, {2 * MB, 0, 0}, {2 * MB, 1, 1}};
  long wrong = 0, left = 0, grew = 0;
  for (unsigned i = 0; i < sizeof C / sizeof *C; i++) {
    size_t n = C[i][0];
    char *base = mmap(0, 128 * MB, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    char *al = (char *)(((unsigned long)base + 2 * MB - 1) & ~(2 * MB - 1));
    char *from = al + C[i][1] * PG, *to = al + 64 * MB + C[i][2] * PG;
    mmap(from, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    // となり (同じ 2 MiB の表の中) のものは動かない
    mprotect(from - PG * !!C[i][1], PG * !!C[i][1], PROT_READ | PROT_WRITE);
    mprotect(from + n, PG, PROT_READ | PROT_WRITE);
    if (C[i][1])
      from[-1] = 7;
    from[n] = 8;
    fill(from, n, i * 100000);
    // ところどころ、ないページ
    for (size_t j = 0; j < n; j += 37 * PG)
      madvise(from + j, PG, MADV_DONTNEED);
    long r0 = rss();
    char *q = mremap(from, n, n, MREMAP_MAYMOVE | MREMAP_FIXED, to);
    if (q != to) {
      wrong += 1000000;
      continue;
    }
    grew += labs(rss() - r0) > 64;
    for (size_t j = 0; j < n; j += PG)
      wrong += *(unsigned *)(to + j) != (j % (37 * PG) ? i * 100000 + j / PG : 0);
    left += can_read(from) + can_read(from + n - PG);
    wrong += (C[i][1] && from[-1] != 7) + (from[n] != 8);
    // 空いたところにまた写すと 0
    char *z = mmap(from, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    for (size_t j = 0; j < n; j += PG)
      wrong += *(unsigned *)(z + j) != 0;
    // 子にも見える、子が書いても変わらない
    pid_t p = fork();
    if (!p) {
      int ok = *(unsigned *)(to + PG) == i * 100000 + 1;
      memset(to, 1, n);
      _exit(!ok);
    }
    int st;
    waitpid(p, &st, 0);
    wrong += st != 0 || *(unsigned *)(to + PG) != i * 100000 + 1;
    munmap(base, 128 * MB);
  }
  ck(!wrong, "mremap keeps every page and its neighbours", wrong);
  ck(!left, "and leaves nothing behind", left);
  ck(!grew, "the same number of pages", grew);

  // 共有のものは、どちらからも見える
  int fd = memfd_create("x", 0);
  ck(!ftruncate(fd, 16 * MB), "memfd", fd);
  char *a = mmap(0, 16 * MB, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0), *b = mmap(0, 16 * MB, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  fill(a, 16 * MB, 5);
  char *room = mmap(0, 20 * MB, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  char *to = (char *)(((unsigned long)room + 2 * MB - 1) & ~(2 * MB - 1)) + ((unsigned long)a & (2 * MB - 1));
  a = mremap(a, 16 * MB, 16 * MB, MREMAP_MAYMOVE | MREMAP_FIXED, to);
  fill(a, 16 * MB, 6);
  ck(a == to && !differ(b, 16 * MB, 6), "a shared one still shows the same memory", differ(b, 16 * MB, 6));

  // 許し: ところどころちがう領域をまたいで
  zone = mmap(0, N, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  fill(zone, N, 9);
  for (size_t i = 0; i < N; i += 4 * MB)
    mprotect(zone + i, PG, PROT_NONE);
  ck(!mprotect(zone, N, PROT_READ), "read only over many areas", errno);
  long w = 0, r = 0;
  for (size_t i = 0; i < N; i += 64 * PG)
    w += can_write(zone + i), r += !can_read(zone + i);
  ck(!w && !r, "no page can be written, each can be read", w + r);
  ck(!mprotect(zone, N, PROT_READ | PROT_WRITE) && !differ(zone, N, 9), "and back", errno);
  w = 0;
  for (size_t i = 0; i < N; i += 64 * PG)
    w += !can_write(zone + i);
  ck(!w, "each can be written", w);
  munmap(zone + N / 2, PG);
  ck(mprotect(zone, N, PROT_READ) == -1 && errno == ENOMEM, "a hole: ENOMEM", errno);
  munmap(zone, N);

  // ほかのスレッドが変えているとちゅうに: 子は、領域が読むだけなら書けず、mremap と munmap もまざらない
  zone = mmap(0, N, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  fill(zone, N, 11);
  pthread_t t[2];
  for (int i = 0; i < 2; i++)
    pthread_create(&t[i], 0, flip, 0);
  long odd = 0, rounds = 0, lost = 0;
  for (double e = now() + (argc > 1 ? atof(argv[1]) : 1.5); now() < e || rounds < 4; rounds++) {
    pid_t p = fork();
    if (!p) {
      // 1 つの領域なので、書けるか書けないかは、どのページも同じ
      char *z = zone;
      int first = can_write(z);
      for (size_t i = 0; i < N; i += 128 * PG)
        if (can_write(z + i) != first)
          _exit(1);
      _exit(0);
    }
    int st;
    waitpid(p, &st, 0);
    odd += st != 0;
    // いっしょに、ほかの mremap と munmap
    size_t n = 8 * MB;
    char *x = mmap(0, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    fill(x, n, rounds);
    x = mremap(x, n, 2 * n, MREMAP_MAYMOVE);
    lost += x == MAP_FAILED || differ(x, n, rounds);
    munmap(x, 2 * n);
  }
  stop = 1;
  for (int i = 0; i < 2; i++)
    pthread_join(t[i], 0);
  printf("  %ld rounds\n", rounds);
  ck(!odd, "a child made in the middle has one answer for each page", odd);
  ck(!lost, "mremap in the middle", lost);
  mprotect(zone, N, PROT_READ | PROT_WRITE);
  ck(!differ(zone, N, 11), "nothing was lost", 0);
  printf("bigprot: %d failed\n", bad);
  return bad != 0;
}
