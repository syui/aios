// すきまだらけのファイル (extent が何万も) の、切りつめ、穴あけ、0 うめ、消したあとの片づけ: すこしずつ、ほかの人にゆずりながら。
// 前は 1 回の呼び出しがカーネルを 20 〜 50 ms (extent の数だけ) ひとりで持ち、ふつうの人がほかの人を待たせられた
//   どれも、ほかの人の待ちは、その呼び出しの長さよりずっと短い
//   のこるところの中身と大きさは正しく、終わりの先は 0。終わりの先にとってあった場所も返る
//   切りつめのとちゅうに見える大きさは、前か後の 2 つだけ。そのあいだに終わりの先へ書いたものは、消えない
//   unlink、close、exit、ftruncate が返ったときには、場所は空いている
//   ブロックの表のファイルも、穴あけはできる
// longcut [DIR (既定 .)] [extent の数]: DIR は ext4。1 行に ok、おしまいに N failed
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/falloc.h>
#include <linux/fs.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MiB (1L << 20)
#define BLK 4096L
static int bad, fd;
static long n = 30000;
static const char *dir = ".";
static char name[300], page[BLK], zero[BLK];
static struct shared { double worst; long from, to, between; } *sh;

static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static void check(int ok, const char *what, double got) { printf("%s %s (%.1f)\n", ok ? "ok  " : "FAIL", what, got), bad += !ok; }
static double room(void) { struct statvfs v; sync(); statvfs(dir, &v); return v.f_bfree * (double)v.f_frsize / MiB; }
static long blocks(void) { struct stat s; fstat(fd, &s); return s.st_blocks / 8; }

// 偶数番めのページだけ書く: 1 つおきなので、extent は n こ
static void holes(void) {
  int ok = 1;
  for (long i = 0; i < n; i++) memset(page, 'a' + i % 26, BLK), ok &= pwrite(fd, page, BLK, i * 2 * BLK) == BLK;
  if (!ok || fsync(fd)) perror("write"), exit(2);
}
// ページ [from, to) は、書いたとおりか (in なら、[a, b) バイトは 0)。答えは、ちがうはじめのページ (なければ -1)
static long differs(long from, long to, long a, long b) {
  static char got[BLK];
  for (long p = from; p < to; p++) {
    memset(page, p % 2 ? 0 : 'a' + p / 2 % 26, BLK);
    for (long i = p * BLK > a ? 0 : a - p * BLK; i < BLK && p * BLK + i < b; i++) page[i] = 0;
    if (pread(fd, got, BLK, p * BLK) != BLK || memcmp(got, page, BLK)) return p;
  }
  return -1;
}
static void again(void) { fd = open(name, O_RDWR | O_CREAT | O_TRUNC, 0600), holes(); }
// fd の写しだけを持ちつづける人
static pid_t mapper(void) {
  pid_t p = fork();
  if (p) return usleep(300000), p;
  mmap(0, 64 * MiB, PROT_READ, MAP_SHARED | MAP_POPULATE, fd, 0), close(fd);
  for (;;) pause();
}
// setup をしてから op を測る。機械が忙しくて VM ごと止まることもあるので、3 回までに 1 度、ほかの人の待ちが短ければよい
#define TIMED(what, setup, op) do { \
  double t0, w; \
  int r, tries = 0; \
  do { \
    setup; \
    sh->worst = 0, t0 = now(), r = (op), t0 = now() - t0, w = sh->worst; \
  } while (!r && w >= 10 && w >= t0 / 2 && ++tries < 3); \
  char s[200]; \
  snprintf(s, sizeof s, "%s: %.1f ms, and nobody else waits long (ms)", what, t0); \
  check(!r && tries < 3, s, w); \
} while (0)

// ほかの人: いちばん長い待ちと、look なら fd の大きさが from でも to でもなかった回数を見つづける
static pid_t watch(int look) {
  pid_t p = fork();
  if (p) return p;
  if (!look) close(fd);
  struct stat s = {0};
  for (;;) {
    double t = now();
    usleep(300), kill(getppid(), 0);
    if (look) fstat(fd, &s);
    if (now() - t > sh->worst) sh->worst = now() - t;
    if (sh->to && s.st_size != sh->from && s.st_size != sh->to) sh->between++;
  }
}

int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IOLBF, 0);
  if (argc > 1) dir = argv[1];
  snprintf(name, sizeof name, "%s/longcut", dir);
  if (argc > 2) n = atol(argv[2]);
  sh = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  fd = open(name, O_RDWR | O_CREAT | O_TRUNC, 0600);
  if (fd < 0) return perror(name), 2;
  if (fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 0, BLK)) { printf("ok   skipped: no holes here\n0 failed\n"), unlink(name); return 0; }
  // (ext2 と ext3 のディスクのファイルは、はじめからブロックの表)
  int ext = !fallocate(fd, FALLOC_FL_KEEP_SIZE, 0, BLK);
  ftruncate(fd, 0);
  double was = room(), left;
  pid_t p;
  long end = n * 2 * BLK;
  pid_t other = watch(1);

  // 切りつめ: まん中のページの、まん中まで
  long half = n / 2 * 2, len = half * BLK + 1234;
  TIMED("ftruncate to the middle", (sh->to = 0, holes(), sh->from = end - BLK, sh->to = len), ftruncate(fd, len));
  struct stat s;
  fstat(fd, &s);
  check(s.st_size == len && s.st_blocks / 8 >= n / 2 + 1 && s.st_blocks / 8 < n / 2 + n / 100 + 20, "the rest is given back, the start is kept (blocks)", s.st_blocks / 8);
  check(sh->between == 0, "seen from outside, it has the old size or the new one", sh->between);
  sh->to = 0;
  ftruncate(fd, end);
  check(differs(0, half + 1, len, end) < 0, "what stays is right", differs(0, half + 1, len, end));
  int ok = 1;
  for (long p = half + 1; p < n * 2; p += 7) ok &= pread(fd, page, BLK, p * BLK) == BLK && !memcmp(page, zero, BLK);
  check(ok, "past it there is nothing", 0);

  // 切りつめが見えたらすぐ、前の終わりの手前に書く: 切りつめに消されず、あいだは 0
  holes();
  pid_t w = fork();
  if (!w) {
    while (fstat(fd, &s), s.st_size != len) sched_yield();
    _exit(pwrite(fd, "new", 3, end - 3 * BLK) != 3);
  }
  usleep(20000);
  int st, cut = ftruncate(fd, len);
  waitpid(w, &st, 0), fstat(fd, &s);
  char got[4] = "";
  check(!cut && !st && s.st_size == end - 3 * BLK + 3 && pread(fd, got, 3, end - 3 * BLK) == 3 && !strcmp(got, "new"), "what another one writes meanwhile stays (size)", s.st_size);
  check(s.st_blocks / 8 < n / 2 + n / 100 + 20 && differs(0, n * 2 - 3, len, end) < 0, "and nothing of the old is before it (blocks)", s.st_blocks / 8);
  ftruncate(fd, 0), ftruncate(fd, end);

  // 穴: どちらのはしも、ページのまん中
  long a = n / 8 * 2 * BLK + 100, b = n / 8 * 14 * BLK + 3000;
  TIMED("PUNCH_HOLE", holes(), fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, a, b - a));
  check(differs(0, n * 2, a, b) < 0, "a hole there, the rest as it was", differs(0, n * 2, a, b));
  check(blocks() < n / 4 + n / 100 + 40, "the hole has no blocks", blocks());

  // 0 に: ブロックは持ったまま
  if (ext) {
    TIMED("ZERO_RANGE", holes(), fallocate(fd, FALLOC_FL_ZERO_RANGE | FALLOC_FL_KEEP_SIZE, a, b - a));
    check(differs(0, n * 2, a, b) < 0, "zeros there, the rest as it was", differs(0, n * 2, a, b));
    check(blocks() >= n / 8 * 12, "and it keeps its place", blocks());

    // 大きさの先にとった場所は、同じ大きさに切りつめても返る
    ftruncate(fd, 0), pwrite(fd, "x", 1, 0), fallocate(fd, FALLOC_FL_KEEP_SIZE, 0, 64 * MiB);
    long had = blocks();
    check(had >= 64 * MiB / BLK && !ftruncate(fd, 1) && blocks() <= 4, "ftruncate to the same size gives back what is past the end (blocks)", blocks());
  }

  // ブロックの表のファイル (ext2 / 3 の形): できるのは、穴あけだけ
  int fl = 0, tab = ioctl(fd, FS_IOC_GETFLAGS, &fl) || ftruncate(fd, 0);
  fl &= ~FS_EXTENT_FL, tab = !tab && !ioctl(fd, FS_IOC_SETFLAGS, &fl) && !ioctl(fd, FS_IOC_GETFLAGS, &fl) && !(fl & FS_EXTENT_FL);
  if (!tab) printf("ok   skipped: no block tables here\n");
  for (int k = 0; tab && k < 4; k++) {
    // (はし: 直接のブロックの中、間接ブロックのまん中、2 段めの表、終わりの先まで)
    long at[][2] = {{5 * BLK + 100, 9 * BLK + 7}, {11 * BLK, 700 * BLK + 5}, {900 * BLK + 1, 5000 * BLK}, {12 * BLK, end + 100 * BLK}}, from = at[k][0], to = at[k][1];
    long all = (holes(), blocks()), gone = ((to < end ? to : end) / BLK + 1) / 2 - (from / BLK + 2) / 2;
    char what[100];
    snprintf(what, sizeof what, "a block table, a hole of %ld KiB: the rest as it was", (to - from) >> 10);
    check(!fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, from, to - from) && differs(0, n * 2 - 1, from, to) < 0, what, differs(0, n * 2 - 1, from, to));
    check(blocks() <= all - gone + 1 && blocks() >= all - gone - gone / 100 - 4, "it has no blocks there", all - blocks());
  }
  if (tab) check(fallocate(fd, FALLOC_FL_ZERO_RANGE, 0, BLK) && errno == EOPNOTSUPP && fallocate(fd, 0, 0, BLK) && errno == EOPNOTSUPP, "nothing else of fallocate", errno);
  close(fd), unlink(name);

  // 消したものを最後に手放す
  kill(other, 9), waitpid(other, 0, 0), fd = -1, other = watch(0);
  TIMED("close of a deleted file", (again(), unlink(name)), close(fd));
  left = room(), check(left > was - 8, "it is free when close returns (MiB)", was - left);
  TIMED("unlink", (again(), close(fd)), unlink(name));
  left = room(), check(left > was - 8, "it is free when unlink returns (MiB)", was - left);
  TIMED("exit of the last one who maps it", (again(), unlink(name), p = mapper(), close(fd)), kill(p, 9) || waitpid(p, &st, 0) != p);
  left = room(), check(left > was - 8, "it is free when the process is gone (MiB)", was - left);
  kill(other, 9), waitpid(other, 0, 0);
  printf("%d failed\n", bad);
  return bad != 0;
}
