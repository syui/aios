// ディスクの queue/ のつまみに書く (Linux の block/blk-sysfs.c の queue_*_store、elevator.c の elv_iosched_store、
// mq-deadline と kyber の iosched/ のつまみ、mm/backing-dev.c の bdi の read_ahead_kb と、BLKRASET / BLKRAGET):
// 書けるものに正しい値とまちがった値を書き、答え (ok か errno) と読みなおした値を出す。ひとつのつまみを変えると
// ほかが変わるもの (scheduler で nr_requests と async_depth、limits を書くと先読みが少なくとも 128 KiB と回る
// ディスクの 2 倍の max_sectors_kb に、nr_requests で async_depth) も見る。終わりにみな元にもどす
//   blkqueue [DISK]   (既定 vda。NVMe は nvme0n1、USB のストレージは sda。root で: test/ldiff.sh --root blkqueue)
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

static char q[256], bdi[256], dev[64];

static const char *en(int e) {
  switch (e) {
  case EINVAL: return "EINVAL";
  case ERANGE: return "ERANGE";
  case EACCES: return "EACCES";
  case EBUSY: return "EBUSY";
  case ENOENT: return "ENOENT";
  case EOPNOTSUPP: return "EOPNOTSUPP";
  case EPERM: return "EPERM";
  case ENOTTY: return "ENOTTY";
  case EIO: return "EIO";
  }
  static char b[16];
  snprintf(b, sizeof b, "errno %d", e);
  return b;
}

// ファイルのはじめの行 (なければ -)
static char *rd(const char *dir, const char *f) {
  static char b[256];
  char p[512];
  snprintf(p, sizeof p, "%s/%s", dir, f);
  int fd = open(p, O_RDONLY);
  if (fd < 0) {
    snprintf(b, sizeof b, "- (%s)", en(errno));
    return b;
  }
  ssize_t n = read(fd, b, sizeof b - 1);
  close(fd);
  b[n > 0 ? n : 0] = 0;
  char *nl = strchr(b, '\n');
  if (nl)
    *nl = 0;
  return b;
}

// len バイトを書く (n < 0 なら文字列の長さ)。答えは書けた数か -errno
static long wrn(const char *dir, const char *f, const char *v, long n) {
  char p[512];
  snprintf(p, sizeof p, "%s/%s", dir, f);
  int fd = open(p, O_WRONLY);
  if (fd < 0)
    return -errno;
  long r = write(fd, v, n < 0 ? (long)strlen(v) : n);
  if (r < 0)
    r = -errno;
  close(fd);
  return r;
}

static void put_val(const char *v, long n) {
  putchar('\'');
  for (long i = 0; i < n; i++) {
    if (v[i] == '\n')
      printf("\\n");
    else if (v[i] == 0)
      printf("\\0");
    else
      putchar(v[i]);
  }
  putchar('\'');
}

// 書いて、答えと読みなおした値 (also があれば、それも)
static void wv(const char *dir, const char *f, const char *v, long n, const char *also) {
  if (n < 0)
    n = strlen(v);
  long r = wrn(dir, f, v, n);
  printf("  %s ", f);
  put_val(v, n);
  if (r < 0)
    printf(": %s", en(-r));
  else
    printf(": ok%s", r == n ? "" : " (short)");
  printf(" -> %s", rd(dir, f));
  if (also)
    printf(" (%s %s)", also, rd(dir, also));
  printf("\n");
}

static void w(const char *f, const char *v) { wv(q, f, v, -1, NULL); }
static void wa(const char *f, const char *v, const char *also) { wv(q, f, v, -1, also); }

static void ls(const char *dir) {
  DIR *d = opendir(dir);
  if (!d) {
    printf("  ls %s: %s\n", strrchr(dir, '/') + 1, en(errno));
    return;
  }
  char names[64][64];
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < 64)
    if (e->d_name[0] != '.')
      snprintf(names[n++], 64, "%s", e->d_name);
  closedir(d);
  qsort(names, n, 64, (int (*)(const void *, const void *))strcmp);
  printf("  ls %s:", strrchr(dir, '/') + 1);
  for (int i = 0; i < n; i++) {
    char p[512];
    struct stat s;
    snprintf(p, sizeof p, "%s/%s", dir, names[i]);
    lstat(p, &s);
    printf(" %s=%s", names[i], rd(dir, names[i]));
    if ((s.st_mode & 0777) != 0644)
      printf("(%o)", s.st_mode & 0777);
  }
  printf("\n");
}

static void sched_state(void) {
  char io[300];
  printf("  scheduler %s, nr_requests %s", rd(q, "scheduler"), rd(q, "nr_requests"));
  printf(", async_depth %s\n", rd(q, "async_depth"));
  snprintf(io, sizeof io, "%s/iosched", q);
  ls(io);
}

static long blkra(int fd) {
  long v = -1;
  if (ioctl(fd, BLKRAGET, &v) < 0)
    return -errno;
  return v;
}

// 元にもどすために、はじめの値を覚えておくもの
static const char *keep[] = {"read_ahead_kb", "rotational", "add_random", "iostats", "iostats_passthrough", "stable_writes",
                             "nomerges", "rq_affinity", "write_cache", "io_timeout", "discard_max_bytes",
                             "write_zeroes_unmap_max_bytes"};
#define NKEEP (sizeof keep / sizeof keep[0])
static char old[NKEEP][128];

int main(int argc, char **argv) {
  const char *disk = argc > 1 ? argv[1] : "vda";
  snprintf(q, sizeof q, "/sys/block/%s/queue", disk);
  snprintf(bdi, sizeof bdi, "/sys/block/%s/bdi", disk);
  snprintf(dev, sizeof dev, "/dev/%s", disk);
  // USB のストレージは、つないでから見えるまでに少しかかる (Linux の usb-storage の delay_use は 1 秒): 15 秒まで待つ
  for (int i = 0; i < 150 && (access(q, F_OK) || access(dev, F_OK)); i++)
    usleep(100000);
  for (unsigned i = 0; i < NKEEP; i++)
    snprintf(old[i], sizeof old[i], "%s", rd(q, keep[i]));
  int fd = open(dev, O_RDONLY);
  if (fd < 0) {
    printf("open %s: %s\n", dev, en(errno));
    return 1;
  }

  printf("read_ahead_kb (queue と bdi と BLKRAGET のセクタ数は同じもの。ページ (4 KiB) に切りすてる)\n");
  const char *ra[] = {"0", "1", "5", "4095", "+12", "12\n", "-1", " 12", "0x10", "", "abc", "4294967295", "4294967296", "128"};
  for (unsigned i = 0; i < sizeof ra / sizeof ra[0]; i++)
    wa("read_ahead_kb", ra[i], NULL);
  printf("  bdi %s, BLKRAGET %ld\n", rd(bdi, "read_ahead_kb"), blkra(fd));
  wv(bdi, "read_ahead_kb", "64", -1, NULL);
  wv(bdi, "read_ahead_kb", "4294967296", -1, NULL);
  wv(bdi, "read_ahead_kb", "99999999999999999999", -1, NULL);
  wv(bdi, "read_ahead_kb", "-1", -1, NULL);
  printf("  queue %s, BLKRAGET %ld\n", rd(q, "read_ahead_kb"), blkra(fd));
  long sec = 1000;
  printf("  BLKRASET 1000: %s", ioctl(fd, BLKRASET, sec) < 0 ? en(errno) : "ok");
  printf(" -> queue %s, BLKRAGET %ld\n", rd(q, "read_ahead_kb"), blkra(fd));
  // limits を書くと、先読みは減らずに max3 (いまのもの、io_opt の 2 倍か回るディスクなら max_sectors の 2 倍、128 KiB)
  w("read_ahead_kb", "0");
  wa("rotational", old[1], "read_ahead_kb");
  w("read_ahead_kb", "0");
  wa("nomerges", "0", "read_ahead_kb");

  printf("bools (0 でなければ 1)\n");
  const char *bools[] = {"rotational", "add_random", "iostats", "iostats_passthrough", "stable_writes"};
  for (unsigned i = 0; i < 5; i++) {
    w(bools[i], "7");
    w(bools[i], "0");
    w(bools[i], "x");
    w(bools[i], "1\n");
  }
  w("read_ahead_kb", "0");
  wa("rotational", "1", "read_ahead_kb");
  wa("max_sectors_kb", "64", "read_ahead_kb");
  w("max_sectors_kb", "0");

  printf("nomerges と rq_affinity\n");
  const char *nm[] = {"0", "1", "2", "3", "5", "x", "-1"};
  for (unsigned i = 0; i < 7; i++)
    w("nomerges", nm[i]);
  const char *rq[] = {"2", "0", "3", "7", "1", "x"};
  for (unsigned i = 0; i < 6; i++)
    w("rq_affinity", rq[i]);

  printf("write_cache (はじめの文字だけを見る。書きこみのキャッシュのないディスクは write back にならない)\n");
  const char *wc[] = {"write through", "write back", "none", "write backxx", "write", "bogus", "write through\n"};
  for (unsigned i = 0; i < 7; i++)
    wa("write_cache", wc[i], "fua");

  printf("max_sectors_kb (0 は既定。4 KiB より小さいと EINVAL、max_hw_sectors_kb まで)\n");
  const char *ms[] = {"3", "4", "5", "64", "999999999", "4294967295", "4294967296", "2147483648", "0"};
  for (unsigned i = 0; i < 9; i++)
    w("max_sectors_kb", ms[i]);

  printf("discard_max_bytes と write_zeroes_unmap_max_bytes\n");
  char hw[64];
  snprintf(hw, sizeof hw, "%s", rd(q, "discard_max_hw_bytes"));
  const char *dm[] = {"0", "512", "4096", "1", "x"};
  for (unsigned i = 0; i < 5; i++)
    w("discard_max_bytes", dm[i]);
  w("discard_max_bytes", hw);
  snprintf(hw, sizeof hw, "%s", rd(q, "write_zeroes_unmap_max_hw_bytes"));
  w("write_zeroes_unmap_max_bytes", "512");
  w("write_zeroes_unmap_max_bytes", "0");
  w("write_zeroes_unmap_max_bytes", hw);

  printf("io_poll、io_poll_delay、io_timeout\n");
  w("io_poll", "1");
  w("io_poll", "0");
  w("io_poll_delay", "5");
  w("io_poll_delay", "x");
  const char *to[] = {"1", "1001", "0", "x", "2147483647", "2147483648", "4294967295", "4294967296"};
  for (unsigned i = 0; i < 8; i++)
    w("io_timeout", to[i]);

  printf("scheduler (名前は 15 文字まで、前後の空白をとる。none ではじまれば none)\n");
  sched_state();
  const char *sc[] = {"none", "kyber", " mq-deadline \n", "deadline", "bfq", "", "nonsense", "deadline", "mq-deadlinexxxxxxx",
                      "mq-deadline"};
  for (unsigned i = 0; i < sizeof sc / sizeof sc[0]; i++) {
    w("scheduler", sc[i]);
    sched_state();
  }

  printf("nr_requests と async_depth (mq-deadline)\n");
  const char *nr[] = {"1", "0", "2048", "2049", "x", "256", "7"};
  for (unsigned i = 0; i < sizeof nr / sizeof nr[0]; i++)
    wa("nr_requests", nr[i], "async_depth");
  const char *ad[] = {"0", "1", "3", "100000", "x"};
  for (unsigned i = 0; i < sizeof ad / sizeof ad[0]; i++)
    wa("async_depth", ad[i], "nr_requests");
  w("scheduler", "none");
  wa("async_depth", "1", "nr_requests");
  char depth[64];
  snprintf(depth, sizeof depth, "%s", rd(q, "nr_requests"));
  char more[64];
  snprintf(more, sizeof more, "%ld", atol(depth) + 1);
  wa("nr_requests", more, "async_depth");
  wa("nr_requests", "4", "async_depth");
  wa("nr_requests", depth, "async_depth");
  w("scheduler", "mq-deadline");
  sched_state();

  printf("iosched (mq-deadline: kstrtoint の 0 の基数、範囲にまるめる。時間は jiffies にして ms で見せる)\n");
  char io[300];
  snprintf(io, sizeof io, "%s/iosched", q);
  const char *ex[] = {"1", "1001", "-5", "0x10", "010", "2147483647", "2147483648", "x", "500"};
  for (unsigned i = 0; i < sizeof ex / sizeof ex[0]; i++)
    wv(io, "read_expire", ex[i], -1, NULL);
  wv(io, "writes_starved", "-3", -1, NULL);
  wv(io, "front_merges", "5", -1, NULL);
  wv(io, "fifo_batch", "-1", -1, NULL);
  wv(io, "prio_aging_expire", "3", -1, NULL);
  wv(io, "write_expire", "12345", -1, NULL);
  ls(io);
  // つけかえると、つまみは既定にもどる
  w("scheduler", "kyber");
  w("scheduler", "mq-deadline");
  ls(io);
  w("scheduler", "kyber");
  const char *ky[] = {"5", "x", "-1", "18446744073709551615", "18446744073709551616"};
  for (unsigned i = 0; i < sizeof ky / sizeof ky[0]; i++)
    wv(io, "read_lat_nsec", ky[i], -1, NULL);
  wv(io, "write_lat_nsec", "0", -1, NULL);
  ls(io);
  w("scheduler", "mq-deadline");

  printf("NUL のあとは見ない\n");
  wv(q, "nomerges", "2\0junk", 6, NULL);
  wv(q, "scheduler", "kyber\0junk", 10, NULL);
  w("scheduler", "mq-deadline");

  printf("もどす\n");
  for (int i = NKEEP - 1; i >= 0; i--)
    if (old[i][0] != '-')
      w(keep[i], old[i]);
  ls(q);
  close(fd);
  return 0;
}
