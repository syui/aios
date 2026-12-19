// ちぎれずに書く (RWF_ATOMIC。Linux の block/fops.c の blkdev_write_iter と generic_atomic_write_valid、
// blk-core.c の blk_validate_atomic_write_op_size、bdev.c の bdev_statx、ext4 の ext4_getattr): ディスクの statx
// (STATX_WRITE_ATOMIC と STATX_DIOALIGN)、pwritev2 の RWF_ATOMIC のしくじりの順 (読むだけの口 EBADF、読むのは
// EOPNOTSUPP、O_DIRECT でない EOPNOTSUPP、入れ物 2 つ・2 のべきでない・位置がそろわない・unit_max をこえる・論理
// ブロックにそろわない・メモリがそろわない EINVAL、終わりから先 ENOSPC、さわれない EFAULT) と、書いて読みもどすこと
// (位置を -1 にすると、いまの位置に書いて進める)。ext4 のファイルの statx と RWF_ATOMIC も
//   atomicw DIR DEV...   DIR は ext4 のディレクトリ、DEV ははじめに開けたもの (aios は使っていない /dev/nvme0n1p3、
//                        Linux は足したディスクの /dev/nvme0n1。1 MiB と 2 MiB のところを書きかえる)
// root で。aios は AIOS_DISK_BUS=nvme、Linux は LINUX_QEMU_ARGS で NVMe のディスクを足して (doc/hw.md)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <unistd.h>
#include <linux/fs.h>

#ifndef RWF_ATOMIC
#define RWF_ATOMIC 0x40
#endif
#define X_DIOALIGN 0x2000u
#define X_ATOMIC 0x10000u
#define X_ATTR_ATOMIC 0x400000ull

static uint32_t u32at(const unsigned char *b, int o) { return *(const uint32_t *)(b + o); }
static uint64_t u64at(const unsigned char *b, int o) { return *(const uint64_t *)(b + o); }

// statx を mask で、知らせる印と中身を (path があればパスで、なければ fd で)
static void sxp(const char *what, int fd, const char *path, unsigned mask) {
  unsigned char b[256];
  memset(b, 0xaa, sizeof b);
  if (syscall(SYS_statx, path ? AT_FDCWD : fd, path ? path : "", path ? 0 : AT_EMPTY_PATH, mask, b) < 0) {
    printf("%s statx %s\n", what, strerror(errno));
    return;
  }
  uint32_t got = u32at(b, 0);
  printf("%s statx mask %#x:", what, mask);
  printf(" dioalign %d", !!(got & X_DIOALIGN));
  if (got & X_DIOALIGN)
    printf(" (mem %u offset %u)", u32at(b, 152), u32at(b, 156));
  printf(" atomic %d known %d attr %d", !!(got & X_ATOMIC), !!(u64at(b, 56) & X_ATTR_ATOMIC), !!(u64at(b, 8) & X_ATTR_ATOMIC));
  if (got & X_ATOMIC)
    printf(" (unit_min %u unit_max %u segments %u)", u32at(b, 168), u32at(b, 172), u32at(b, 176));
  printf("\n");
}

static void sx(const char *what, int fd, unsigned mask) { sxp(what, fd, 0, mask); }

static void wr(const char *what, int fd, void *p, size_t len, off_t pos, int flags) {
  struct iovec v = {p, len};
  ssize_t n = pwritev2(fd, &v, 1, pos, flags);
  if (n < 0)
    printf("%s: %s\n", what, strerror(errno));
  else
    printf("%s: ok %zd\n", what, n);
}

int main(int argc, char **argv) {
  if (argc < 3)
    return 2;
  int i, fd = -1;
  const char *dev = 0;
  for (i = 2; i < argc && fd < 0; i++)
    if ((fd = open(argv[i], O_RDWR | O_DIRECT)) >= 0)
      dev = argv[i];
  if (fd < 0) {
    printf("open %s\n", strerror(errno));
    return 1;
  }
  uint64_t size = 0;
  ioctl(fd, BLKGETSIZE64, &size);
  unsigned char st[256];
  syscall(SYS_statx, fd, "", AT_EMPTY_PATH, X_ATOMIC, st);
  unsigned umin = u32at(st, 168), umax = u32at(st, 172);
  sx("disk", fd, X_ATOMIC | X_DIOALIGN);
  sx("disk", fd, 0x7ff);
  sxp("disk path", -1, dev, X_ATOMIC | X_DIOALIGN);
  if (!umin) {
    printf("no atomic write\n");
    umin = umax = 512;
  }
  unsigned char *buf;
  if (posix_memalign((void **)&buf, 4096, 1 << 20))
    return 1;
  for (int k = 0; k < 1 << 20; k++)
    buf[k] = k * 7 + 1;

  int ro = open(dev, O_RDONLY | O_DIRECT), bf = open(dev, O_RDWR);
  wr("read-only", ro, buf, umin, 0, RWF_ATOMIC);
  struct iovec v = {buf, umin};
  printf("preadv2: %s\n", preadv2(fd, &v, 1, 0, RWF_ATOMIC) < 0 ? strerror(errno) : "ok");
  wr("buffered", bf, buf, umin, 1 << 20, RWF_ATOMIC);
  wr("buffered nowait", bf, buf, umin, 1 << 20, RWF_ATOMIC | RWF_NOWAIT);
  struct iovec two[2] = {{buf, umin / 2}, {buf + umin / 2, umin / 2}};
  printf("two iovecs: %s\n", pwritev2(fd, two, 2, 1 << 20, RWF_ATOMIC) < 0 ? strerror(errno) : "ok");
  wr("3 blocks", fd, buf, 3 * umin, 1 << 20, RWF_ATOMIC);
  wr("pos not aligned to len", fd, buf, 2 * umin, (1 << 20) + umin, RWF_ATOMIC);
  wr("over unit_max", fd, buf, 2 * umax, 1 << 20, RWF_ATOMIC);
  wr("half a block", fd, buf, umin / 2, 1 << 20, RWF_ATOMIC);
  wr("unaligned memory", fd, buf + 1, umin, 1 << 20, RWF_ATOMIC);
  wr("at the end", fd, buf, umin, size, RWF_ATOMIC);
  wr("past the end", fd, buf, umin, size + umin, RWF_ATOMIC);
  wr("bad pointer", fd, (void *)4096, umin, 1 << 20, RWF_ATOMIC);
  wr("atomic", fd, buf, umin, 1 << 20, RWF_ATOMIC);
  wr("atomic sync", fd, buf + umin, umin, (1 << 20) + umin, RWF_ATOMIC | RWF_SYNC);
  // いまの位置に (pwritev2 の -1)
  lseek(fd, 2 << 20, SEEK_SET);
  wr("atomic at the position", fd, buf + 2 * umin, umax, -1, RWF_ATOMIC);
  printf("position moved %lld\n", (long long)(lseek(fd, 0, SEEK_CUR) - (2 << 20)));
  // 読みもどす (書いた 3 つ)
  unsigned char *back;
  if (posix_memalign((void **)&back, 4096, 4096))
    return 1;
  int same = pread(fd, back, 2 * umin, 1 << 20) == 2 * umin && !memcmp(back, buf, 2 * umin);
  same &= pread(fd, back, umax, 2 << 20) == umax && !memcmp(back, buf + 2 * umin, umax);
  printf("read back %s\n", same ? "same" : "differs");

  // ext4 のファイル: STATX_WRITE_ATOMIC の印は知っていて、できない (0)。RWF_ATOMIC は EOPNOTSUPP (ブロックをちぎれずに
  // 書けないディスクの ext4。4 KiB の LBA の NVMe でできるときは test/ext4atomic.c)
  char path[512];
  snprintf(path, sizeof path, "%s/atomicw.tmp", argv[1]);
  int ff = open(path, O_RDWR | O_CREAT | O_TRUNC | O_DIRECT, 0600);
  if (ff < 0) {
    printf("ext4 open %s\n", strerror(errno));
  } else {
    sx("ext4 file", ff, X_ATOMIC);
    sx("ext4 file", ff, 0x7ff);
    // パスで 2 度 (aios は 2 度めから大きなロックなしの覚えで答える)
    sxp("ext4 path", -1, path, 0x7ff);
    sxp("ext4 path", -1, path, X_ATOMIC);
    sxp("ext4 path", -1, path, X_ATOMIC);
    wr("ext4 file", ff, buf, 4096, 0, RWF_ATOMIC);
    close(ff);
    unlink(path);
  }
  int nul = open("/dev/null", O_RDWR);
  wr("/dev/null", nul, buf, umin, 0, RWF_ATOMIC);
  return 0;
}
