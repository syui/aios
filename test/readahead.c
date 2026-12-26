// キャッシュにないファイルを読むとき、ディスクからどれだけ読むか (/proc/self/io の read_bytes と、/proc/diskstats の要求の数)。
//   とびとびの 4 KiB の read は、頼んだ分だけ (前は 30 倍読んだ)。POSIX_FADV_RANDOM と MADV_RANDOM も
//   つづけて読むなら、まとめて大きく (前は 64 KiB ずつ)。余分はすこし
//   readahead(2)、POSIX_FADV_WILLNEED、MADV_WILLNEED は読んでおく (そのあと mincore が、あると言う)
// 読んだ中身もみな確かめる。readahead [DIR (既定 .)]: DIR はディスクのファイルシステム。1 行に ok、おしまいに N failed
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

enum { P = 4096, N = 8192 }; // 32 MiB
static int bad, fd;
static char name[300];
static unsigned rnd = 1;
static unsigned any(void) { return rnd = rnd * 1103515245 + 12345, (rnd >> 8) % N; }

static void check(int ok, const char *what, double got) {
  printf("%s %s (%.2f)\n", ok ? "ok  " : "FAIL", what, got);
  bad += !ok;
}
static long io(void) {
  char l[100];
  long v = -1;
  FILE *f = fopen("/proc/self/io", "r");
  while (f && fgets(l, sizeof l, f)) sscanf(l, "read_bytes: %ld", &v);
  if (f) fclose(f);
  return v;
}
// DIR のディスクの、読みの要求の数
static long reqs(void) {
  struct stat st;
  fstat(fd, &st);
  char l[300];
  unsigned a, b;
  long n, v = 0;
  FILE *f = fopen("/proc/diskstats", "r");
  while (f && fgets(l, sizeof l, f)) if (sscanf(l, "%u %u %*s %ld", &a, &b, &n) == 3 && a == major(st.st_dev) && b == minor(st.st_dev)) v = n;
  if (f) fclose(f);
  return v;
}
static int right(const char *p, int page, int n) {
  for (int i = 0; i < n; i++) if (((const unsigned *)p)[i * P / 4] != 0x10000u + page + i || ((const unsigned *)p)[i * P / 4 + 1023] != ~(page + i)) return 0;
  return 1;
}
// 開きなおして (口の先読みの覚えを新しく)、キャッシュから外す
static void cold(void) {
  close(fd);
  fd = open(name, O_RDONLY);
  posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
}
// (Linux は読むのを頼むだけなので、来るまですこし待つ)
static int in(int page, int n) {
  static unsigned char v[N];
  char *m = mmap(0, (long)n * P, PROT_READ, MAP_SHARED, fd, (long)page * P);
  int k = 0;
  for (int t = 0; k < n && t < 200; t++, usleep(10000)) {
    mincore(m, (long)n * P, v), k = 0;
    while (k < n && v[k] & 1) k++;
  }
  int ok = k == n;
  for (int i = 0; ok && i < n; i++) ok = right(m + (long)i * P, page + i, 1);
  return munmap(m, (long)n * P), ok;
}

int main(int argc, char **argv) {
  static char b[1 << 20];
  snprintf(name, sizeof name, "%s/readahead.tmp", argc > 1 ? argv[1] : ".");
  fd = open(name, O_RDWR | O_CREAT | O_TRUNC, 0600);
  if (fd < 0) return perror(name), 2;
  for (int i = 0; i < N; i++) {
    unsigned *p = (unsigned *)(b + i % 256 * P);
    p[0] = 0x10000u + i, p[1023] = ~i;
    if (i % 256 == 255 && write(fd, b, sizeof b) != sizeof b) return perror("write"), unlink(name), 2;
  }
  fsync(fd);
  int ok = 1;
  long r, q;

  cold(), r = io();
  for (int i = 0; i < 300; i++) { int k = any(); ok &= pread(fd, b, P, (long)k * P) == P && right(b, k, 1); }
  double x = (io() - r) / (300.0 * P);
  if (io() <= 0) { printf("ok   skipped: %s is not on a disk\n0 failed\n", name); unlink(name); return 0; }
  // (つづくところに当たったものは、すこし先まで)
  check(ok && x < 3, "4 KiB here and there reads this many times what was asked", x);

  cold(), posix_fadvise(fd, 0, 0, POSIX_FADV_RANDOM), r = io(), ok = 1;
  for (int k = 100; k < 300; k++) ok &= pread(fd, b, P, (long)k * P) == P && right(b, k, 1);
  x = (io() - r) / (200.0 * P);
  check(ok && x < 1.1, "with POSIX_FADV_RANDOM, one after the other", x);

  cold(), r = io(), q = reqs(), ok = 1;
  for (int k = 0; k < N; k++) ok &= read(fd, b, P) == P && right(b, k, 1);
  x = (io() - r) / ((double)N * P);
  check(ok && x < 1.1, "the whole file, 4 KiB at a time", x);
  x = (double)N * P / 1024 / (reqs() - q + !(reqs() - q));
  check(x >= 100, "  KiB in each request", x);

  cold(), r = io(), ok = 1;
  for (int k = 256; k < N; k += 1024) ok &= pread(fd, b, sizeof b, (long)k * P) == sizeof b && right(b, k, 256);
  x = (io() - r) / 8.0 / sizeof b;
  check(ok && x < 1.6, "1 MiB here and there", x);

  cold();
  char *m = mmap(0, (long)N * P, PROT_READ, MAP_SHARED, fd, 0);
  madvise(m, (long)N * P, MADV_RANDOM), r = io(), ok = 1;
  for (int i = 0; i < 100; i++) { int k = any(); ok &= right(m + (long)k * P, k, 1); }
  x = (io() - r) / (100.0 * P);
  check(ok && x < 1.1, "faults with MADV_RANDOM", x);
  munmap(m, (long)N * P);

  cold(), m = mmap(0, (long)N * P, PROT_READ, MAP_PRIVATE, fd, 0), r = io(), ok = 1;
  for (int k = 0; k < N; k++) ok &= right(m + (long)k * P, k, 1);
  x = (io() - r) / ((double)N * P);
  check(ok && x < 1.1, "faults one after the other", x);
  munmap(m, (long)N * P);

  cold();
  check(readahead(fd, 1000L * P, 500 * P) == 0 && in(1000, 500), "readahead(2) has read it", 0);
  cold(), posix_fadvise(fd, 3000L * P, 500 * P, POSIX_FADV_WILLNEED);
  check(in(3000, 500), "POSIX_FADV_WILLNEED has read it", 0);
  cold(), m = mmap(0, (long)N * P, PROT_READ, MAP_SHARED, fd, 0), madvise(m + 5000L * P, 500 * P, MADV_WILLNEED);
  check(in(5000, 500), "MADV_WILLNEED has read it", 0);
  munmap(m, (long)N * P);

  unlink(name);
  printf("%d failed\n", bad);
  return bad != 0;
}
