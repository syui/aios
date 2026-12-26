// 大きな fallocate: とるだけで書かない (Linux の ext4 の未初期化の extent)。だから
//   メモリは使わない。前はとったブロックの数だけ 0 のページをキャッシュに作り、メモリより大きいもの 1 回で、だれでも機械を落とせた
//   ほかの人は、そのあいだ長く待たない
//   中身は 0。前にそのブロックを使っていたファイルの中身は、どう読んでも見えない (一部だけ書いて、キャッシュから外して読んでも)
//   もう書いてあるところは、そのまま
// bigfalloc [DIR (既定 .)] [すきまの MiB]: DIR は ext4。すきまがあれば、4 KiB おきに空いたところから、それだけとる。1 行に ok、おしまいに
// N failed
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/falloc.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MiB (1L << 20)
static int bad;
static char name[2][300], buf[MiB], zero[MiB];
static volatile double *worst;

static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static void check(int ok, const char *what, double got) { printf("%s %s (%.1f)\n", ok ? "ok  " : "FAIL", what, got), bad += !ok; }
static double freemem(void) {
  char l[100];
  long v = 0;
  FILE *f = fopen("/proc/meminfo", "r");
  while (f && fgets(l, sizeof l, f)) if (sscanf(l, "MemFree: %ld", &v) == 1) break;
  if (f) fclose(f);
  return v / 1024.;
}
static int zeros(int fd, off_t at, size_t n) {
  for (; n; at += MiB, n -= MiB) if (pread(fd, buf, MiB, at) != MiB || memcmp(buf, zero, MiB)) return 0;
  return 1;
}

int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IOLBF, 0);
  for (int i = 0; i < 2; i++) snprintf(name[i], sizeof name[i], "%s/bigfalloc.%d", argc > 1 ? argv[1] : ".", i);
  int fd = open(name[0], O_RDWR | O_CREAT | O_TRUNC, 0600), old = open(name[1], O_RDWR | O_CREAT | O_TRUNC, 0600);
  if (fd < 0 || old < 0) return perror(name[0]), 2;
  worst = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  pid_t other = fork();
  if (!other) for (;;) {
    double t = now();
    usleep(500), kill(getppid(), 0);
    if (now() - t > *worst) *worst = now() - t;
  }
  struct statvfs v;
  fstatvfs(fd, &v);
  long size = v.f_bavail * (long)v.f_frsize / 2 / MiB * MiB;
  if (size > 1024 * MiB) size = 1024 * MiB;

  // 前の持ち主の中身
  memset(buf, 'S', sizeof buf);
  for (int i = 0; i < 64; i++) if (write(old, buf, MiB) != MiB) return perror("write"), 2;
  fsync(old), close(old), unlink(name[1]), sync();

  double m = freemem(), t = now();
  *worst = 0;
  int r = fallocate(fd, 0, 0, size);
  t = now() - t, m -= freemem();
  if (r && errno == EOPNOTSUPP) { printf("ok   skipped: no fallocate here\n0 failed\n"), kill(other, 9), unlink(name[0]); return 0; }
  printf("     fallocate %ld MiB: %.1f ms\n", size / MiB, t);
  struct stat s;
  fstat(fd, &s);
  check(!r && s.st_size == size && s.st_blocks * 512L >= size, "it is all there (MiB)", s.st_blocks / 2048.);
  check(m < size / MiB / 8. + 8, "and took no memory (MiB)", m);
  check(*worst < 50, "nobody else waits (ms)", *worst);
  check(lseek(fd, 0, SEEK_DATA) < 0 && errno == ENXIO, "a hole to SEEK_DATA", 0);
  int ok = 1;
  for (long at = 0; at < size; at += size / 8 / MiB * MiB + MiB) ok &= zeros(fd, at, MiB);
  check(ok, "it reads as zeros", 0);

  // 一部だけ書いたブロックの、のこりも 0
  ok = 1;
  for (int i = 0; i < 2000; i++) ok &= pwrite(fd, "w", 1, i * 7919L % 16384 * 4096 + 1234) == 1;
  fsync(fd), posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
  long wrote = 0, other_bytes = 0;
  for (int i = 0; i < 64; i++) {
    ok &= pread(fd, buf, MiB, i * MiB) == MiB;
    for (long j = 0; j < MiB; j++) if (buf[j]) wrote += buf[j] == 'w' && j % 4096 == 1234, other_bytes += buf[j] != 'w';
  }
  check(ok && wrote == 2000 && !other_bytes, "written here and there: the rest stays zero, old bytes seen", other_bytes);

  // もうあるところのまわりにとる: 書いてあるものはそのまま
  ftruncate(fd, 0), ok = 1;
  memset(buf, 'k', 4096);
  for (int i = 0; i < 500; i++) ok &= pwrite(fd, buf, 4096, i * 97L * 4096) == 4096;
  ok &= !fallocate(fd, 0, 0, 500 * 97L * 4096), fsync(fd), posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
  fstat(fd, &s), ok &= s.st_blocks * 512L >= 500 * 97L * 4096;
  for (int i = 0; i < 500 * 97; i++) {
    char p[4096];
    ok &= pread(fd, p, 4096, i * 4096L) == 4096;
    for (int j = 0; j < 4096; j += 511) ok &= p[j] == (i % 97 ? 0 : 'k');
  }
  check(ok, "around what is written already", 0);
  // ZERO_RANGE: 書いてあっても 0 で、場所はある
  ok = !fallocate(fd, FALLOC_FL_ZERO_RANGE, 4096, 97L * 4096 * 499), fstat(fd, &s);
  ok &= s.st_blocks * 512L >= 500 * 97L * 4096 && pread(fd, buf, MiB, 0) == MiB && buf[0] == 'k' && !memcmp(buf + 4096, zero, MiB - 4096);
  check(ok, "FALLOC_FL_ZERO_RANGE", 0);

  // すきまだらけのディスク: 4 KiB おきに空ける
  long gaps = argc > 2 ? atol(argv[2]) : 0;
  if (gaps) {
    ftruncate(fd, 0), sync(), fstatvfs(fd, &v);
    old = open(name[1], O_RDWR | O_CREAT | O_TRUNC, 0600);
    long all = (geteuid() ? v.f_bavail : v.f_bfree) * (long)v.f_frsize / 4096 - 512;
    ok = !posix_fallocate(old, 0, all * 4096);
    for (long i = 0; i < all && i < gaps * 512; i++) ok &= !fallocate(old, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, i * 8192, 4096);
    sync();
    *worst = 0, t = now();
    ok &= !fallocate(fd, 0, 0, gaps * MiB);
    printf("     fallocate %ld MiB in 4 KiB gaps: %.1f ms\n", gaps, now() - t);
    check(ok, "in the gaps", errno), check(*worst < 50, "nobody else waits (ms)", *worst);
    unlink(name[1]);
  }
  *worst = 0, unlink(name[0]), close(fd);
  check(*worst < 50, "nor for the unlink (ms)", *worst);
  kill(other, SIGKILL), waitpid(other, 0, 0);
  printf("%d failed\n", bad);
  return bad != 0;
}
