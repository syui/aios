// 捨てると 0 にするのなかみ (Linux の block/ioctl.c の blk_ioctl_zeroout と blk_ioctl_discard、ドライバは NVMe の
// Write Zeroes と Dataset Management、virtio-blk の WRITE_ZEROES と DISCARD): ディスクのはじめの 6 MiB に模様を書いて、
// 1 MiB から 3 MiB + 64 KiB を BLKZEROOUT して読みもどし、まえ・なか・あとが模様か 0 か (write_zeroes_max_bytes を
// こえる長さなので、いくつにも分けて出す)。また模様を書いて同じところを BLKDISCARD して読みもどす。捨てたところは
// 0 になるとはかぎらない (ディスクしだい) が、まえとあとは模様のまま。さいごに 4 KiB だけ捨てる (discard_granularity
// より小さい) と、まわりが模様のままか
//   blkzero DEV...   はじめに開けたもの (aios は使っていない /dev/nvme0n1p3、Linux は足したディスクの /dev/nvme0n1)
// ディスクを書きかえる。root で、-snapshot の VM か、使っていないディスクで
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#define MIB (1024 * 1024)
#define SPAN (6 * MIB)

static unsigned char *buf;
static int fd;

static unsigned char pat(size_t i) { return (unsigned char)(i * 7 + i / 4096 + 1) | 1; }

static int fill(void) {
  for (size_t i = 0; i < SPAN; i++)
    buf[i] = pat(i);
  if (pwrite(fd, buf, SPAN, 0) != SPAN || fsync(fd) < 0) {
    printf("write %s\n", strerror(errno));
    return -1;
  }
  return 0;
}

// [a, b) が模様か 0 か、まじりか
static const char *kind(size_t a, size_t b) {
  int z = 1, p = 1;
  for (size_t i = a; i < b; i++) {
    z &= buf[i] == 0;
    p &= buf[i] == pat(i);
  }
  return z ? "zero" : p ? "pattern" : "mixed";
}

static void check(const char *what, uint64_t off, uint64_t len) {
  if (pread(fd, buf, SPAN, 0) != SPAN) {
    printf("%s read %s\n", what, strerror(errno));
    return;
  }
  printf("%s before %s in %s after %s\n", what, kind(0, off), kind(off, off + len), kind(off + len, SPAN));
}

static void op(const char *what, unsigned long req, uint64_t off, uint64_t len) {
  if (fill() < 0)
    return;
  uint64_t r[2] = {off, len};
  if (ioctl(fd, req, r) < 0) {
    printf("%s %s\n", what, strerror(errno));
    return;
  }
  check(what, off, len);
}

int main(int argc, char **argv) {
  for (int i = 1; i < argc && (fd = open(argv[i], O_RDWR)) < 0; i++)
    ;
  if (argc < 2 || fd < 0) {
    printf("open %s\n", strerror(errno));
    return 1;
  }
  buf = malloc(SPAN);
  op("zeroout", BLKZEROOUT, MIB, 3 * MIB + 64 * 1024);
  op("discard", BLKDISCARD, MIB, 3 * MIB + 64 * 1024);
  // 4 KiB を捨てる: なかはディスクしだいなので、まわりだけ
  if (fill() == 0) {
    uint64_t r[2] = {2 * MIB + 4096, 4096};
    if (ioctl(fd, BLKDISCARD, r) < 0)
      printf("discard4k %s\n", strerror(errno));
    else if (pread(fd, buf, SPAN, 0) == SPAN)
      printf("discard4k before %s after %s\n", kind(0, r[0]), kind(r[0] + r[1], SPAN));
  }
  return 0;
}
