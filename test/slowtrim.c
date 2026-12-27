// fstrim (FITRIM) が、捨てるのに時間のかかるディスクを待つあいだ、ほかの人は止まらず、書いたものもそのまま残るか
// (test/slowtrim.py が、捨てるのだけが遅いディスクで動かす)
//   slowtrim DIR MS N   MS は、ほかの人が待ってよいミリ秒。N は、捨て終わる前に書きたせるはずの数 (12 のうち)
// はじめに、ファイルの終わりのすぐ先の空きを捨てているとちゅうに、そのファイルに書きたす: そこには置かず、書いたものが残るか。
// それから、空きをこまかく分けて、1 人が FITRIM をし、そのあいだ、時計の人は 1 ms ごとに大きなロックの要る小さなシステムコールを、書く
// 2 人はファイルを作って (4 つに 1 つは消して) fsync する。終わったら、残したファイルをディスクから読んで合っているか。それから、
// もう 1 度 FITRIM をする人を途中で殺して、すぐ終わるか (Linux の ext4_trim_interrupted)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fiemap.h>
#include <linux/fs.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { B = 4096, PIECES = 160, WRITERS = 2, FILES = 500, EDGES = 12 };
static volatile struct { int stop, made[WRITERS]; uint64_t len; int err; double took; } *shared;

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static void die(const char *w) {
  printf("slowtrim: %s: %s\n", w, strerror(errno));
  fflush(stdout);
  _exit(1);
}

// ファイル n の大きさ (ブロック)
static int blocks(int me, int n) { return 1 + (n * 37 + me * 11) % 96; }

static void name(char *b, int me, int n) { sprintf(b, "w%d-%d", me, n); }

static void put(const char *path, int me, int n, int blocks, int sync) {
  static uint32_t b[96 * B / 4];
  for (int i = 0; i < blocks * B / 4; i++) b[i] = me << 28 | n << 12 | i / (B / 4);
  int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0644);
  if (fd < 0 || write(fd, b, blocks * B) != blocks * B || (sync && fsync(fd))) die(path);
  close(fd);
}

static void writer(int me) {
  char p[32];
  // (多すぎると、消したあとの空きが、捨てるより速くふえる)
  for (int n = 0; !shared->stop && n < FILES; n++) {
    name(p, me, n);
    put(p, me, n, blocks(me, n), 1);
    if (n % 4 == 3 && unlink(p)) die("unlink");
    shared->made[me] = n + 1;
  }
  _exit(0);
}

static void trim(uint64_t start, uint64_t len) {
  struct fstrim_range r = {start, len, 0};
  int fd = open(".", O_RDONLY | O_DIRECTORY);
  double t = now();
  shared->err = ioctl(fd, FITRIM, &r) ? errno : 0;
  shared->took = now() - t, shared->len = r.len;
  _exit(0);
}

// path の終わりの、ディスクの中の番地
static uint64_t end_of(const char *path) {
  struct { struct fiemap m; struct fiemap_extent e[8]; } f = {.m = {.fm_length = ~0ULL, .fm_flags = FIEMAP_FLAG_SYNC, .fm_extent_count = 8}};
  int fd = open(path, O_RDONLY);
  if (fd < 0 || ioctl(fd, FS_IOC_FIEMAP, &f) || !f.m.fm_mapped_extents) die("fiemap");
  close(fd);
  struct fiemap_extent *e = &f.e[f.m.fm_mapped_extents - 1];
  return e->fe_physical + e->fe_length;
}

// 終わりのすぐ先を捨てているとちゅうに書きたす。捨て終わる前に書けた数
static int edges(uint64_t *trimmed) {
  static char b[64 * B];
  int during = 0;
  for (int i = 0; i < EDGES; i++) {
    char p[32];
    sprintf(p, "edge%d", i);
    memset(b, 'a' + i, sizeof b);
    for (int k = 0; k < 2; k++) {
      pid_t t = k ? fork() : 0;
      if (k && !t) trim(end_of(p), B);
      if (k) usleep(30000);
      int fd = open(p, O_WRONLY | O_CREAT | O_APPEND, 0644);
      if (fd < 0 || write(fd, b, sizeof b) != sizeof b || fsync(fd)) die(p);
      close(fd);
      if (!k) continue;
      during += waitpid(t, 0, WNOHANG) == 0;
      waitpid(t, 0, 0);
      if ((errno = shared->err)) die("FITRIM");
      *trimmed += shared->len;
    }
  }
  return during;
}

static int edges_wrong(void) {
  static char b[129 * B];
  int wrong = 0;
  for (int i = 0; i < EDGES; i++) {
    char p[32];
    sprintf(p, "edge%d", i);
    int fd = open(p, O_RDONLY), bad = read(fd, b, sizeof b) != 128 * B;
    for (int k = 0; k < 128 * B && !bad; k++) bad = b[k] != 'a' + i;
    close(fd);
    wrong += bad;
  }
  return wrong;
}

static void drop_caches(void) {
  sync();
  int fd = open("/proc/sys/vm/drop_caches", O_WRONLY);
  if (write(fd, "3", 1) != 1) die("drop_caches");
  close(fd);
}

int main(int argc, char **argv) {
  if (argc < 4 || chdir(argv[1])) die("chdir");
  double limit = atof(argv[2]);
  shared = mmap(0, B, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  uint64_t beyond = 0;
  int during = edges(&beyond);
  drop_caches();
  int torn = edges_wrong(), blind = during < atoi(argv[3]) || !beyond;
  printf("%s %d of %d files grew while the space right behind them was trimmed (%llu MiB), %d wrong\n", torn || blind ? "FAIL" : "ok", during, EDGES, (unsigned long long)beyond >> 20, torn);
  char p[32];
  for (int i = 0; i < PIECES; i++) {
    sprintf(p, "piece%d", i);
    put(p, 7, i, 64, 0);
  }
  sync();
  for (int i = 0; i < PIECES; i += 2) {
    sprintf(p, "piece%d", i);
    unlink(p);
  }
  sync();
  pid_t w[WRITERS], t;
  for (int i = 0; i < WRITERS; i++)
    if (!(w[i] = fork())) writer(i);
  if (!(t = fork())) trim(0, ~0ULL);
  double worst = 0;
  while (waitpid(t, 0, WNOHANG) == 0) {
    double a = now();
    umask(022);
    int fd = open("/proc/self/status", O_RDONLY);
    char b[256];
    if (read(fd, b, sizeof b) <= 0) die("status");
    close(fd);
    usleep(1000);
    if (now() - a > worst) worst = now() - a;
  }
  shared->stop = 1;
  for (int i = 0; i < WRITERS; i++) waitpid(w[i], 0, 0);
  drop_caches();
  int fd, files = 0, wrong = 0;
  for (int me = 0; me < WRITERS; me++)
    for (int n = 0; n < shared->made[me]; n++) {
      if (n % 4 == 3) continue;
      static uint32_t b[97 * B / 4];
      name(p, me, n);
      int k = blocks(me, n) * B, bad = (fd = open(p, O_RDONLY)) < 0 || read(fd, b, sizeof b) != k;
      for (int i = 0; !bad && i < k / 4; i++) bad = b[i] != (uint32_t)(me << 28 | n << 12 | i / (B / 4));
      close(fd);
      files++, wrong += bad;
    }
  int ok = !shared->err && shared->len > 0, bad = !ok + (torn || blind) + !!wrong + (worst >= limit) + (files < 10);
  printf("%s FITRIM: %s, %llu MiB in %.0f ms\n", ok ? "ok" : "FAIL", strerror(shared->err), (unsigned long long)shared->len >> 20, shared->took);
  printf("%s the others wait %.0f ms at most\n", worst < limit ? "ok" : "FAIL", worst);
  printf("%s %d files written meanwhile, %d wrong\n", wrong || files < 10 ? "FAIL" : "ok", files, wrong);
  // 残りを消してコミットすると、また捨てるところができる。その途中で殺す
  for (int i = 1; i < PIECES; i += 2) {
    sprintf(p, "piece%d", i);
    unlink(p);
  }
  sync();
  if (!(t = fork())) trim(0, ~0ULL);
  usleep(300000);
  int early = waitpid(t, 0, WNOHANG) != 0;
  double a = now();
  kill(t, SIGKILL);
  if (!early) waitpid(t, 0, 0);
  a = now() - a;
  bad += early || a > limit;
  printf("%s a killed FITRIM ends in %.0f ms%s\n", early || a > limit ? "FAIL" : "ok", a, early ? " (it ended before that)" : "");
  printf("slowtrim: %d failed\n", bad);
  return bad;
}
