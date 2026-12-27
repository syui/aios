// おそいディスクに、たくさんの人が書きつづけても、ほかの人は止まらないか (test/slowdisk.py が、書きこみをしぼった QEMU の中で動かす)
//   slowdisk DIR SECS [N [MS]]   SECS 秒、N 人 (既定 64、待ってよいのは MS ミリ秒まで: 既定 1000): 書く人たち (飛び飛びの 4 KiB、小さなファイルを作って消す、大きな write) と、時計の人
//   slowdisk DIR SECS N MS wide  書く人は、大きなファイル (256 MiB) を上から書きつづける人と、小さなファイルを作って消す人だけ
//   slowdisk DIR SECS 1 MS map FILE   書く人は、できているファイル FILE の写し (MAP_SHARED) に書きつづける人だけ。ログの人は、1 行ごとに
//                                新しいファイルに書いて、名前を変える
//   slowdisk DIR SECS 1 MS msync FILE   map と同じで、4 MiB 書くごとに msync(MS_SYNC)
//   slowdisk DIR SECS N MS again   書く人は、10 MiB のファイルを 0 に切りつめて書きなおして閉じる人だけ。ログの人は、1 行ごとに fsync
// 時計の人は、大きなロックの要る小さなシステムコール (ディスクはさわらない) を 1 ms ごとにして、いちばん長くかかった時間を言う
// (Linux: 書く人だけが balance_dirty_pages で待つ)。ログの人は、同じディスクに 0.1 秒ごとに 1 行だけ足す: たくさん書く人のせいで
// 長く待たないこと (Linux は書いた量に合わせて待たせる。wide ではいちばん長い待ち、ほかでは平均)。書いたものは、さいごに読んで
// 合っていること
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { B = 4096, MB = 1 << 20, SPAN = 40000, MAXW = 256 };
// ログの人の待ち。since は、いま待っていれば、その始まり
static struct { double worst, sum, since; unsigned long n; } *line;
static int wide, syncs, again;
static const char *map;
static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}
static uint32_t *seen;
static unsigned long *ops;
static void die(const char *w) {
  printf("slowdisk: %s: %s\n", w, strerror(errno));
  fflush(stdout);
  _exit(1);
}

static void scatter(int me) {
  char n[32];
  snprintf(n, sizeof n, "s%d", me);
  int fd = open(n, O_RDWR | O_CREAT | O_TRUNC, 0644);
  if (fd < 0) die("open");
  uint32_t b[B / 4];
  for (uint32_t i = 1, r = me * 7919 + 1;; i++) {
    r = r * 1103515245 + 12345;
    uint32_t at = (r >> 8) % SPAN;
    for (int k = 0; k < B / 4; k++) b[k] = i;
    if (pwrite(fd, b, B, (off_t)at * B) != B) die("pwrite");
    seen[me * SPAN + at] = i;
    ops[me]++;
  }
}

static void churn(int me) {
  char n[64];
  for (int i = 0;; i++) {
    if (i % 100 == 0) {
      snprintf(n, sizeof n, "c%d-%d", me, i / 100);
      mkdir(n, 0755);
    }
    snprintf(n, sizeof n, "c%d-%d/%d", me, i / 100, i % 100);
    int fd = open(n, O_RDWR | O_CREAT, 0644);
    if (fd < 0 || write(fd, n, sizeof n) != sizeof n) die("create");
    close(fd);
    if (i % 3 == 0) unlink(n);
    ops[me]++;
  }
}

static void big(int me) {
  size_t n = 16 * MB;
  char *b = malloc(n), name[32];
  memset(b, me, n);
  snprintf(name, sizeof name, "b%d", me);
  int fd = open(name, O_RDWR | O_CREAT | O_TRUNC, 0644);
  for (;; ops[me]++)
    if (pwrite(fd, b, n, wide ? ops[me] % 16 * n : 0) != (ssize_t)n) die("big");
}

// ブロックのあるところへ写しから書くのは、フォルトだけ (場所をとらない)。FILE は、先に読んでキャッシュに入れておく (ディスクから
// 読みながらでは、たまるほど速く書けない)
static void mapped(int me) {
  int fd = open(map, O_RDWR);
  struct stat st;
  if (fd < 0 || fstat(fd, &st)) die(map);
  char *m = mmap(0, st.st_size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  if (m == MAP_FAILED) die("mmap");
  for (unsigned long i = 1;; i++)
    for (off_t at = 0; at < st.st_size; at += B) {
      *(volatile unsigned long *)(m + at) = i;
      if (at % (16 * MB) == 0) ops[me]++;
      if (syncs && (at + B) % (4 * MB) == 0 && msync(m + at + B - 4 * MB, 4 * MB, MS_SYNC)) die("msync");
    }
}

// 書きなおして閉じたものは、次のコミットより先にディスクへ (Linux の auto_da_alloc)。Linux は、閉じるときに出し (filemap_flush)、
// ディスクの列がいっぱいなら、閉じる人がそこで待つ (blk-wbt)
static void rewrite(int me) {
  char *b = malloc(MB), n[32];
  memset(b, me + 1, MB);
  for (;; ops[me]++) {
    snprintf(n, sizeof n, "w%d-%lu", me, ops[me] % 8);
    int fd = open(n, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    for (int i = 0; i < 10; i++)
      if (write(fd, b, MB) != MB) die("rewrite");
    close(fd);
  }
}

static void lines(void) {
  line->since = now();
  int fd = open("log", O_WRONLY | O_CREAT | O_APPEND, 0644);
  for (;; usleep(100000), line->since = now()) {
    if (map && (close(fd), fd = open("log.new", O_WRONLY | O_CREAT | O_TRUNC, 0644)) < 0) die("log.new");
    if (dprintf(fd, "one line of a log\n") < 0) die("log");
    if (map && rename("log.new", "log")) die("rename");
    if (again && fsync(fd)) die("fsync");
    double d = now() - line->since;
    line->since = 0;
    if (d > line->worst) line->worst = d;
    line->sum += d, line->n++;
  }
}

int main(int argc, char **argv) {
  int secs = argc > 2 ? atoi(argv[2]) : 30, W = argc > 3 ? atoi(argv[3]) : 64;
  if (W > MAXW) W = MAXW;
  if (argc < 2 || chdir(argv[1])) die("chdir");
  seen = mmap(0, (size_t)W * SPAN * 4, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  ops = mmap(0, B, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  line = mmap(0, B, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  static void (*const mix[])(int) = {scatter, scatter, scatter, churn, churn, churn, big, scatter};
  static void (*const large[])(int) = {big, big, big, churn, big, big, big, churn};
  static void (*const maps[])(int) = {mapped, mapped, mapped, mapped, mapped, mapped, mapped, mapped};
  static void (*const olds[])(int) = {rewrite, rewrite, rewrite, rewrite, rewrite, rewrite, rewrite, rewrite};
  again = argc > 5 && !strcmp(argv[5], "again");
  syncs = argc > 6 && !strcmp(argv[5], "msync");
  if (argc > 6 && (syncs || !strcmp(argv[5], "map"))) map = argv[6];
  wide = map || again || (argc > 5 && !strcmp(argv[5], "wide"));
  void (*const *f)(int) = map ? maps : again ? olds : wide ? large : mix;
  pid_t p[MAXW];
  for (int i = 0; i < W; i++)
    if (!(p[i] = fork())) f[i % 8](i);
  pid_t log = fork();
  if (!log) lines();
  double limit = (argc > 4 ? atoi(argv[4]) : 1000) / 1e3, t0 = now(), worst = 0, when = 0, last = t0;
  unsigned long rounds = 0, slow = 0;
  while (now() < t0 + secs) {
    double a = now();
    umask(022);
    int fd = open("/proc/self/status", O_RDONLY);
    char b[256];
    read(fd, b, sizeof b);
    close(fd);
    struct timespec ms = {0, 1000000};
    nanosleep(&ms, 0);
    double d = now() - a;
    if (d > worst) worst = d, when = a - t0;
    slow += d > 0.1;
    rounds++;
    if (now() - last > 5) {
      last = now();
      unsigned long s = 0, c = 0, g = 0;
      for (int i = 0; i < W; i++) *(f[i % 8] == scatter ? &s : f[i % 8] == churn ? &c : &g) += ops[i];
      printf("  %2.0f s: longest %.0f ms, %lu blocks, %lu files, %lu big\n", last - t0, worst * 1e3, s, c, g);
      fflush(stdout);
    }
  }
  double stuck = line->since ? now() - line->since : 0;
  if (stuck > line->worst) line->worst = stuck;
  line->sum += stuck;
  for (int i = 0; i < W; i++) kill(p[i], SIGKILL);
  kill(log, SIGKILL), waitpid(log, 0, 0);
  for (int i = 0; i < W; i++) waitpid(p[i], 0, 0);
  // 書いたものは、キャッシュから捨てられていても、ディスクからでも同じ
  unsigned long bad = 0, n = 0;
  for (int me = 0; me < W; me++) {
    if (f[me % 8] != scatter) continue;
    char name[32];
    snprintf(name, sizeof name, "s%d", me);
    int fd = open(name, O_RDONLY);
    for (int at = 0; at < SPAN; at++) {
      uint32_t b[B / 4];
      if (!seen[me * SPAN + at]) continue;
      n++;
      ssize_t k = pread(fd, b, B, (off_t)at * B);
      // さいごの 1 つは、書いて印をつける前に止められたかもしれない
      if (k != B || b[0] < seen[me * SPAN + at] || b[B / 4 - 1] != b[0]) bad++;
    }
    close(fd);
  }
  printf("%s %lu blocks read back, %lu wrong\n", bad ? "FAIL" : "ok", n, bad);
  printf("%s the others wait %.0f ms at most (at %.0f s; %lu of %lu longer than 100 ms)\n", worst < limit ? "ok" : "FAIL", worst * 1e3, when, slow, rounds);
  double mean = line->sum / (line->n ?: 1);
  int late = !line->n || (wide ? line->worst : mean) >= limit;
  printf("%s a line of a log waits %.0f ms at most (%.0f ms on the average of %lu)\n", late ? "FAIL" : "ok", line->worst * 1e3, mean * 1e3, line->n);
  printf("slowdisk: %d failed\n", (bad != 0) + (worst >= limit) + late);
  return bad || late || worst >= limit;
}
