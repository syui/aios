// 根のディスク (virtio-blk の /dev/vda) の形 (Linux の drivers/block/virtio_blk.c が話しあう GEOMETRY、BLK_SIZE、
// TOPOLOGY、DISCARD、WRITE_ZEROES、FLUSH と CONFIG_WCE から決まるもの):
//   blkdev [DEV]   ioctl (大きさ、セクタ、BLKIOMIN / BLKIOOPT / BLKALIGNOFF / BLKDISCARDZEROES、BLKBSZGET、BLKRAGET、
//                  HDIO_GETGEO)、捨てると 0 にするのしくじり (BLKDISCARD / BLKZEROOUT / BLKSECDISCARD: 読むだけで開いた、
//                  そろっていない、0 の長さ、大きさの外。ディスクは書きかえない) と、/sys/block/NAME の
//                  alignment_offset、discard_alignment、cache_type (なければ -) と、queue/ のファイルみな (名前の順に、
//                  中身のはじめの行。ディレクトリは NAME/ とその中も)
// root で (ディスクを開く)。aios は test/ldiff.sh --root blkdev、Linux は test/linux-vm.sh rootexec (どちらも /dev/vda)
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <linux/hdreg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

static void show(const char *dir, const char *f) {
  char p[512], b[256];
  snprintf(p, sizeof p, "%s/%s", dir, f);
  int fd = open(p, O_RDONLY);
  if (fd < 0) {
    printf("  %s %s\n", f, errno == ENOENT ? "-" : strerror(errno));
    return;
  }
  ssize_t n = read(fd, b, sizeof b - 1);
  close(fd);
  b[n < 0 ? 0 : n] = 0;
  if (n > 0 && b[n - 1] == '\n')
    b[n - 1] = 0;
  printf("  %s %s\n", f, n < 0 ? strerror(errno) : b);
}

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

// dir のファイルみなを名前の順に (ディレクトリは NAME/ と、その中を 1 段だけ)
static void list(const char *dir, int depth) {
  DIR *d = opendir(dir);
  if (!d) {
    printf("  %s: %s\n", dir, strerror(errno));
    return;
  }
  char *names[256];
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < 256)
    if (e->d_name[0] != '.')
      names[n++] = strdup(e->d_name);
  closedir(d);
  qsort(names, n, sizeof *names, cmp);
  for (int i = 0; i < n; i++) {
    char p[512];
    snprintf(p, sizeof p, "%s/%s", dir, names[i]);
    DIR *sub = depth ? opendir(p) : NULL;
    if (sub) {
      closedir(sub);
      printf("  %s/\n", names[i]);
      list(p, depth - 1);
    } else {
      show(dir, names[i]);
    }
    free(names[i]);
  }
}

int main(int argc, char **argv) {
  const char *dev = argc > 1 ? argv[1] : "/dev/vda";
  const char *name = strrchr(dev, '/') ? strrchr(dev, '/') + 1 : dev;
  int fd = open(dev, O_RDONLY);
  if (fd < 0) {
    printf("open %s: %s\n", dev, strerror(errno));
    return 1;
  }
  printf("%s\n", dev);
  uint64_t size = 0;
  int ssz = 0, pbsz = 0, align = 0;
  unsigned io = 0, opt = 0, dz = 0;
  long r = ioctl(fd, BLKGETSIZE64, &size);
  printf("  BLKGETSIZE64 = %s %llu\n", r < 0 ? strerror(errno) : "ok", (unsigned long long)size);
  r = ioctl(fd, BLKSSZGET, &ssz);
  printf("  BLKSSZGET = %s %d\n", r < 0 ? strerror(errno) : "ok", ssz);
  r = ioctl(fd, BLKPBSZGET, &pbsz);
  printf("  BLKPBSZGET = %s %d\n", r < 0 ? strerror(errno) : "ok", pbsz);
  r = ioctl(fd, BLKIOMIN, &io);
  printf("  BLKIOMIN = %s %u\n", r < 0 ? strerror(errno) : "ok", io);
  r = ioctl(fd, BLKIOOPT, &opt);
  printf("  BLKIOOPT = %s %u\n", r < 0 ? strerror(errno) : "ok", opt);
  r = ioctl(fd, BLKALIGNOFF, &align);
  printf("  BLKALIGNOFF = %s %d\n", r < 0 ? strerror(errno) : "ok", align);
  r = ioctl(fd, BLKDISCARDZEROES, &dz);
  printf("  BLKDISCARDZEROES = %s %u\n", r < 0 ? strerror(errno) : "ok", dz);
  int bsz = 0;
  long ra = 0;
  r = ioctl(fd, BLKBSZGET, &bsz);
  printf("  BLKBSZGET = %s %d\n", r < 0 ? strerror(errno) : "ok", bsz);
  r = ioctl(fd, BLKRAGET, &ra);
  printf("  BLKRAGET = %s %ld\n", r < 0 ? strerror(errno) : "ok", ra);
  struct hd_geometry g = {0};
  r = ioctl(fd, HDIO_GETGEO, &g);
  printf("  HDIO_GETGEO = %s %u %u %u %lu\n", r < 0 ? strerror(errno) : "ok", g.heads, g.sectors, g.cylinders, g.start);
  close(fd);
  // 捨てると 0 にする: 読むだけで開いたら EBADF (BLKDISCARD は捨てられるかを先に見る)
  uint64_t rg[2] = {0, 4096};
  r = ioctl(open(dev, O_RDONLY), BLKDISCARD, rg);
  printf("  rdonly BLKDISCARD = %s\n", r < 0 ? strerror(errno) : "ok");
  r = ioctl(open(dev, O_RDONLY), BLKZEROOUT, rg);
  printf("  rdonly BLKZEROOUT = %s\n", r < 0 ? strerror(errno) : "ok");
  r = ioctl(open(dev, O_RDONLY), BLKSECDISCARD, rg);
  printf("  rdonly BLKSECDISCARD = %s\n", r < 0 ? strerror(errno) : "ok");
  // 書けるように開いて、ディスクに届かないもの (そろっていない、0 の長さ、大きさの外) と SECDISCARD
  int w = open(dev, O_RDWR);
  const struct {
    const char *what;
    uint64_t start, len;
  } bad[] = {{"unaligned start", 1, 4096}, {"unaligned len", 0, 100}, {"zero len", 0, 0}, {"past end", size, 4096},
             {"overflow", ~0ULL - 511, 1024}};
  for (unsigned i = 0; i < sizeof bad / sizeof *bad; i++) {
    uint64_t b[2] = {bad[i].start, bad[i].len};
    long d = ioctl(w, BLKDISCARD, b);
    int de = errno;
    long z = ioctl(w, BLKZEROOUT, b);
    printf("  %s: BLKDISCARD = %s, BLKZEROOUT = %s\n", bad[i].what, d < 0 ? strerror(de) : "ok", z < 0 ? strerror(errno) : "ok");
  }
  r = ioctl(w, BLKSECDISCARD, rg);
  printf("  BLKSECDISCARD = %s\n", r < 0 ? strerror(errno) : "ok");
  close(w);
  char dir[128];
  snprintf(dir, sizeof dir, "/sys/block/%s", name);
  printf("%s\n", dir);
  const char *disk[] = {"alignment_offset", "discard_alignment", "cache_type"};
  for (unsigned i = 0; i < sizeof disk / sizeof *disk; i++)
    show(dir, disk[i]);
  strcat(dir, "/queue");
  printf("%s\n", dir);
  list(dir, 1);
  return 0;
}
