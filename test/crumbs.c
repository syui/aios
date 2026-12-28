// メモリがこま切れ (空きは多いのに、続いた空きがない) のとき、ページキャッシュを捨てても、大きなものを取っても、カーネルが止まらないか。
// 前は、捨てるページの一覧を 1 本の並びにしたので、RAM の多いマシンでは続いた 3 MB がいり、長く動かしたあとに panic した
// (kernel/src/vm.rs の shrink_cache_look、heap.rs の ASIDE)。
//   root で。RAM は 2 GiB から (ページの表に 7 万枚入れる: 表の大きさは RAM で決まる)。ext4 の書けるところに 300 MB の
//   ./crumbs DIR
// 1 行に ok か FAIL、おしまいに crumbs: N failed
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

static int bad;
static void ok(int good, const char *name, const char *fmt, long a, long b) {
  printf("%s %s: ", good ? "ok  " : "FAIL", name), printf(fmt, a, b), puts(""), fflush(stdout);
  bad += !good;
}
static long num(const char *file, const char *key) {
  static char b[1 << 16];
  int f = open(file, O_RDONLY), n = read(f, b, sizeof b - 1);
  close(f), b[n > 0 ? n : 0] = 0;
  char *p = strstr(b, key);
  return p ? strtol(p + strcspn(p, "0123456789"), 0, 10) : -1;
}
static long heap(const char *key) { return num("/proc/ai/heap", key); }
static long avail(void) { return num("/proc/meminfo", "MemFree:") / 1024; }
static int put(const char *file, const char *s) {
  int f = open(file, O_WRONLY), n = write(f, s, strlen(s));
  return close(f), n > 0;
}
static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

int main(int c, char **v) {
  enum { FILE_MB = 300, MB = 1 << 20 };
  char path[256], *buf = malloc(MB);
  if (num("/proc/meminfo", "MemTotal:") < 1800 * 1024) return puts("ok   (skipped: less than 2 GiB of memory)\ncrumbs: 0 failed"), 0;
  snprintf(path, sizeof path, "%s/crumbs", c > 1 ? v[1] : ".");
  memset(buf, 7, MB);
  int f = open(path, O_CREAT | O_TRUNC | O_RDWR, 0600);
  for (int i = 0; i < FILE_MB; i++)
    if (write(f, buf, MB) != MB) return perror("write"), 1;
  fsync(f);
  // 表に入れる (大きなロックなしの read が読む写し)
  for (int k = 0; k < 2; k++) {
    lseek(f, 0, SEEK_SET);
    while (read(f, buf, MB) > 0);
  }
  // 用意のあいだに捨てられないように、写しておく
  volatile char *hold = mmap(0, FILE_MB * (size_t)MB, PROT_READ, MAP_PRIVATE, f, 0), x;
  for (size_t i = 0; i < FILE_MB * (size_t)MB; i += 4096) x = hold[i];
  printf("     cached %ld MiB, free %ld MiB\n", num("/proc/meminfo", "\nCached:") / 1024, avail());
  // RAM をほとんど使って、1 枚おきに返す
  size_t len = 0, max = (size_t)64 << 30;
  char *m = mmap(0, max, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
  madvise(m, max, MADV_NOHUGEPAGE);
  while (avail() > 64)
    for (size_t e = len + 16 * MB; len < e; len += 4096) m[len] = 1;
  for (size_t i = 0; i < len; i += 8192) madvise(m + i, 4096, MADV_DONTNEED);
  // のこった続いた空きは、ヒープに
  char s[64];
  long hog = 0, was = -1;
  for (long n = 16; n < 4096 && heap("\"used\"") != was; n += 16) {
    was = heap("\"used\"");
    snprintf(s, sizeof s, "heap hog %ld", n), put("/proc/ai/ctl", s), hog = n;
  }
  long big = heap("\"largest_free\"");
  ok(avail() > 256 && big < 3 * MB, "crumbs", "%ld MiB free, but the heap's longest run is %ld bytes", avail(), big);

  munmap((void *)hold, FILE_MB * (size_t)MB);
  long fails = heap("\"fails\""), before = num("/proc/meminfo", "\nCached:") / 1024;
  double t = now();
  put("/proc/sys/vm/drop_caches", "1");
  long after = num("/proc/meminfo", "\nCached:") / 1024;
  ok(after < before / 2, "drop", "the page cache went from %ld to %ld MiB", before, after);
  ok(heap("\"fails\"") == fails, "small", "%ld allocations failed while dropping it (%ld ms)", heap("\"fails\"") - fails, (now() - t) * 1000);

  // 大きなものを 1 つ: 地図の多いプロセスの maps
  long maps = 0, got = 0;
  char *a = mmap(0, 60000 * 4096l, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  for (long i = 0; i < 60000; i += 2) maps += !mprotect(a + i * 4096, 4096, PROT_NONE);
  int g = open("/proc/self/maps", O_RDONLY);
  for (long r; (r = read(g, buf, MB)) > 0; got += r);
  close(g);
  ok(got > maps * 40, "maps", "read %ld bytes of maps for %ld holes", got, maps);
  put("/proc/ai/ctl", "heap hog 0");
  munmap(m, max), close(f), unlink(path);
  ok(put("/proc/ai/ctl", "heap check"), "check", "(the kernel says heap: check ok)%.0ld%.0ld", 0, 0);
  g = open("/proc/ai/heap", O_RDONLY), memset(buf, 0, 1024), read(g, buf, 1000);
  printf("     %s", buf);
  printf("crumbs: %d failed\n", bad);
  return bad != 0;
}
