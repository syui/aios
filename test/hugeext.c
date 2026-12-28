// 大きい ext4 (1 TB) で、まだ使っていないグループにはじめて書くとき、カーネルのヒープがふくらまないか。test/hugeext.py が
// init として起こす: /dev/vdb を付けて、DIRS 個のディレクトリに 1 つずつファイルを作り (場所は 200 MiB ずつ)、書いて、読みもどす
//   前は、グループを 1 つ使いはじめるたびに、ディスク全体の管理ブロックの番号をならべた (1 TB で 32 MB のつづいた場所)。ヒープが
//   細切れだと取れずに panic した
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <unistd.h>

#define DIRS 60
#define LEN (256 << 10)
#define ROOM (200L << 20)
#define MOST (4L << 20)

static int fails;
static void check(const char *what, long got, long want) {
  printf("%s: %s: %ld", got == want ? "ok" : "FAIL", what, got);
  printf(got == want ? "\n" : " (want %ld)\n", want);
  fails += got != want;
}

// /proc/ai/heap の数 (なければ 0: Linux)
static long heap(const char *key) {
  char b[4096], k[32];
  int fd = open("/proc/ai/heap", O_RDONLY);
  ssize_t n = fd < 0 ? 0 : read(fd, b, sizeof b - 1);
  if (fd >= 0) close(fd);
  b[n < 0 ? 0 : n] = 0;
  snprintf(k, sizeof k, "\"%s\":", key);
  char *p = strstr(b, k);
  return p ? atol(p + strlen(k)) : 0;
}

int main(void) {
  static char b[LEN], c[LEN];
  char name[64];
  mount("dev", "/dev", "devtmpfs", 0, 0);
  int con = open("/dev/console", O_RDWR);
  if (con >= 0) dup2(con, 0), dup2(con, 1), dup2(con, 2);
  setvbuf(stdout, 0, _IOLBF, 0);
  mount("proc", "/proc", "proc", 0, 0);
  check("mount", mount("/dev/vdb", "/mnt", "ext4", 0, 0) ? errno : 0, 0);
  long peak = heap("peak"), bad = 0;
  for (int i = 0; i < DIRS; i++) {
    snprintf(name, sizeof name, "/mnt/d%d", i);
    bad += mkdir(name, 0755) != 0;
    strcat(name, "/f");
    memset(b, 'a' + i % 26, LEN);
    int fd = open(name, O_CREAT | O_EXCL | O_WRONLY, 0644);
    // 場所だけは大きくとる (グループは 128 MiB)
    bad += fd < 0 || fallocate(fd, 0, 0, ROOM) || write(fd, b, LEN) != LEN || fsync(fd);
    close(fd);
  }
  check("files that could not be written", bad, 0);
  long grew = heap("peak") - peak;
  printf("the heap's peak grew by %ld KiB\n", grew >> 10);
  check("the heap grew too much", grew > MOST, 0);
  check("umount", umount("/mnt") ? errno : 0, 0);
  check("mount again", mount("/dev/vdb", "/mnt", "ext4", 0, 0) ? errno : 0, 0);
  bad = 0;
  for (int i = 0; i < DIRS; i++) {
    snprintf(name, sizeof name, "/mnt/d%d/f", i);
    memset(b, 'a' + i % 26, LEN);
    int fd = open(name, O_RDONLY);
    bad += fd < 0 || read(fd, c, LEN) != LEN || memcmp(b, c, LEN);
    close(fd);
  }
  check("files that changed", bad, 0);
  check("umount again", umount("/mnt") ? errno : 0, 0);
  printf("hugeext: done, %d failed\n", fails);
  sync();
  reboot(RB_POWER_OFF);
  for (;;) pause();
}
