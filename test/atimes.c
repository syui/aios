// たくさんのファイルを読んだだけのとき: 読んだ時刻がディスクにのこるか、書く量が inode の表の大きさくらいですむか。
// aios の中で、Linux でも動く (zig cc -target aarch64-linux-musl -O2 -static -o atimes test/atimes.c)。root で。
//   前の aios は、変わった inode の表のブロックが 512 たまるたびに、ジャーナルと本当の場所へ書いた: 25 万のファイルを読むと 2 GB。
//   いまは 5 秒ごと (か sync) に、1 つのコミットを大きくしないで分けて書く (extfs.rs の Times)
//   inode の表のブロックが、ジャーナルの 1/4 より少ないこと (多ければ、そこでも書く。Linux も): 16 MiB のジャーナルなら 1 万 6000 まで
//   atimes [-n FILES] [DIR]   DIR (既定はいまのところ) の下に FILES (既定 12000) 作り、おわりに消す
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <time.h>
#include <unistd.h>

static int failed;

static void check(const char *what, int ok, long got, long want) {
  printf("%s %s: %ld (%ld)\n", ok ? "ok  " : "FAIL", what, got, want);
  failed += !ok;
}

/// dir ののっているディスクの、書いたセクタの数
static long written(dev_t dev) {
  FILE *f = fopen("/proc/diskstats", "r");
  char line[512];
  long w = -1;
  while (f && fgets(line, sizeof line, f)) {
    unsigned ma, mi;
    long v[8];
    if (sscanf(line, "%u %u %*s %ld %ld %ld %ld %ld %ld %ld", &ma, &mi, v, v + 1, v + 2, v + 3, v + 4, v + 5, v + 6) == 9 && ma == major(dev) && mi == minor(dev)) w = v[6];
  }
  if (f) fclose(f);
  return w;
}

int main(int argc, char **argv) {
  int n = 12000, c;
  while ((c = getopt(argc, argv, "n:")) != -1) {
    if (c != 'n') return 2;
    n = atoi(optarg);
  }
  const char *base = argv[optind] ? argv[optind] : ".";
  char dir[512], p[600], b[64];
  if (geteuid() != 0) return puts("atimes: needs root"), printf("atimes: 0 failed\n"), 0;
  snprintf(dir, sizeof dir, "%s/atimes.d", base);
  if (mkdir(dir, 0700) < 0 && errno != EEXIST) return perror(dir), 2;
  struct stat st;
  if (stat(dir, &st) < 0) return perror(dir), 2;
  dev_t dev = st.st_dev;
  // 読んだ時刻を昔に (relatime が、つぎの読みで直す)
  struct timespec old[2] = {{1000000000, 0}, {1100000000, 0}};
  for (int i = 0; i < n; i++) {
    snprintf(p, sizeof p, "%s/%d", dir, i);
    int f = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (f < 0 || write(f, "hello", 5) != 5 || futimens(f, old) < 0) return perror(p), 2;
    close(f);
  }
  sync();
  long w0 = written(dev);
  time_t t0 = time(0);
  // 表の中で飛び飛びの順に
  for (int i = 0; i < n; i++) {
    snprintf(p, sizeof p, "%s/%d", dir, (int)((long)i * 7919 % n));
    int f = open(p, O_RDONLY);
    if (f < 0 || read(f, b, sizeof b) != 5) return perror(p), 2;
    close(f);
  }
  // 1 つのファイルの fsync は、そのファイルの時刻も
  snprintf(p, sizeof p, "%s/1", dir);
  int f = open(p, O_WRONLY);
  struct timespec mine[2] = {{1200000000, 0}, {1300000000, 0}};
  if (f < 0 || futimens(f, mine) < 0 || fsync(f) < 0) return perror(p), 2;
  close(f);
  sync();
  long w1 = written(dev);
  // inode の表 (256 バイトの inode) を、ジャーナルと本当の場所に。読んでいるあいだに 5 秒ごとのものが入るかもしれない: 3 回ぶん
  long table = (long)n * 256 / 512, limit = 2 * table * (3 + (time(0) - t0) / 5) + 4096;
  if (w0 >= 0) check("sectors written for the reads", w1 - w0 <= limit, w1 - w0, limit);
  // ディスクから読みなおす
  int d = open("/proc/sys/vm/drop_caches", O_WRONLY);
  if (d >= 0) {
    if (write(d, "3", 1) != 1) perror("drop_caches");
    close(d);
  }
  long stale = 0, wrong = 0;
  for (int i = 0; i < n; i++) {
    snprintf(p, sizeof p, "%s/%d", dir, i);
    if (stat(p, &st) < 0) return perror(p), 2;
    if (i == 1) {
      wrong += st.st_atim.tv_sec != 1200000000 || st.st_mtim.tv_sec != 1300000000;
      continue;
    }
    stale += st.st_atim.tv_sec < t0;
    wrong += st.st_mtim.tv_sec != 1100000000 || st.st_size != 5;
  }
  check("files with an old access time", stale == 0, stale, 0);
  check("files with a wrong time or size", wrong == 0, wrong, 0);
  for (int i = 0; i < n; i++) {
    snprintf(p, sizeof p, "%s/%d", dir, i);
    unlink(p);
  }
  rmdir(dir);
  printf("atimes: %d failed\n", failed);
  return failed ? 1 : 0;
}
