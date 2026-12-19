// ext4 のファイルをちぎれずに書く (RWF_ATOMIC。Linux の ext4_atomic_write_init、ext4_file_write_iter、
// ext4_dio_write_checks、generic_write_checks と generic_write_check_limits、generic_atomic_write_valid、iomap の
// dma_alignment、ext4_getattr の STATX_WRITE_ATOMIC): ファイルとディレクトリの statx (unit_min、unit_max、
// segments_max、unit_max_opt)、pwritev2 の RWF_ATOMIC のしくじりの順 (読むだけの口 EBADF、読むのは EOPNOTSUPP、
// O_DIRECT でない EOPNOTSUPP、半ブロック・2 ブロック・入れ物 2 つ・位置がそろわない・メモリがそろわない EINVAL、
// さわれない EFAULT、大きさの上限 EFBIG、RLIMIT_FSIZE で短くなる EINVAL とその先 EFBIG、変えられないファイル EPERM)
// と、書いて読みもどすこと (のばす、書きかえ、穴、未初期化のブロック、いまの位置 -1、RWF_APPEND と O_APPEND の口、
// RWF_DSYNC、mmap から見える)
//   ext4atomic DIR [DEV]   DEV を ext4 としてマウントできればそこ (Linux は 4 KiB の LBA の NVMe の区画
//                          /dev/nvme0n1p1)、できなければ DIR (aios は 4 KiB の LBA の NVMe の root の @home)
// root で。aios は AIOS_DISK_BUS=nvme で 4 KiB の LBA の NVMe から起こし、Linux は LINUX_QEMU_ARGS でそれを足して
// (doc/hw.md の「ちぎれずに書く」)。ディスクがちぎれずに書けなければ "no atomic write" と EOPNOTSUPP の並び
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <unistd.h>
#include <linux/falloc.h>
#include <linux/fs.h>

#ifndef RWF_ATOMIC
#define RWF_ATOMIC 0x40
#endif
#define X_ATOMIC 0x10000u
#define X_ATTR_ATOMIC 0x400000ull
#define MNT "/tmp/ext4atomic.mnt"

static uint32_t u32at(const unsigned char *b, int o) { return *(const uint32_t *)(b + o); }
static uint64_t u64at(const unsigned char *b, int o) { return *(const uint64_t *)(b + o); }

static unsigned umin, umax;

// statx を mask で (path があればパスで、なければ fd で): 知らせる印と中身
static void sxp(const char *what, int fd, const char *path, unsigned mask) {
  unsigned char b[256];
  memset(b, 0xaa, sizeof b);
  if (syscall(SYS_statx, path ? AT_FDCWD : fd, path ? path : "", path ? 0 : AT_EMPTY_PATH, mask, b) < 0) {
    printf("%s statx %s\n", what, strerror(errno));
    return;
  }
  uint32_t got = u32at(b, 0);
  printf("%s statx mask %#x: atomic %d known %d attr %d", what, mask, !!(got & X_ATOMIC), !!(u64at(b, 56) & X_ATTR_ATOMIC),
         !!(u64at(b, 8) & X_ATTR_ATOMIC));
  if (got & X_ATOMIC)
    printf(" (unit_min %u unit_max %u segments %u unit_max_opt %u)", u32at(b, 168), u32at(b, 172), u32at(b, 176), u32at(b, 184));
  printf("\n");
  if (!path && (got & X_ATOMIC) && (u64at(b, 8) & X_ATTR_ATOMIC)) {
    umin = u32at(b, 168);
    umax = u32at(b, 172);
  }
}

static void wrv(const char *what, int fd, struct iovec *v, int n, off_t pos, int flags) {
  ssize_t r = pwritev2(fd, v, n, pos, flags);
  if (r < 0)
    printf("%s: %s\n", what, strerror(errno));
  else
    printf("%s: ok %zd\n", what, r);
}

static void wr(const char *what, int fd, void *p, size_t len, off_t pos, int flags) {
  struct iovec v = {p, len};
  wrv(what, fd, &v, 1, pos, flags);
}

// 大きさと 512 バイトのブロックの数
static void size_of(const char *what, int fd) {
  struct stat st;
  fstat(fd, &st);
  printf("%s: size %lld blocks %lld\n", what, (long long)st.st_size, (long long)st.st_blocks);
}

static unsigned char *back;

// pos から n バイトを fd で読み、want と同じか (want がなければ 0 か)
static void same(const char *what, int fd, off_t pos, size_t n, const unsigned char *want) {
  memset(back, 0x55, n);
  ssize_t r = pread(fd, back, n, pos);
  int ok = r == (ssize_t)n;
  for (size_t k = 0; ok && k < n; k++)
    ok = back[k] == (want ? want[k] : 0);
  printf("%s: %s\n", what, r < 0 ? strerror(errno) : ok ? "same" : "differs");
}

int main(int argc, char **argv) {
  if (argc < 2)
    return 2;
  const char *dir = argv[1];
  int mounted = 0;
  if (argc > 2) {
    mkdir(MNT, 0755);
    if (mount(argv[2], MNT, "ext4", 0, 0) == 0) {
      dir = MNT;
      mounted = 1;
    }
  }
  char path[512];
  snprintf(path, sizeof path, "%s/ext4atomic.tmp", dir);
  unlink(path);
  int ff = open(path, O_RDWR | O_CREAT | O_TRUNC | O_DIRECT, 0644);
  if (ff < 0) {
    printf("open %s\n", strerror(errno));
    return 1;
  }
  sxp("file", ff, 0, X_ATOMIC);
  sxp("file", ff, 0, 0x7ff);
  // パスで 2 度 (aios は 2 度めから大きなロックなしの覚えで答える。STATX_WRITE_ATOMIC はそこを通らない)
  sxp("path", -1, path, X_ATOMIC);
  sxp("path", -1, path, X_ATOMIC);
  sxp("dir", -1, dir, X_ATOMIC);
  if (!umin) {
    printf("no atomic write\n");
    umin = umax = 4096;
  }
  unsigned B = umin;
  printf("unit %s\n", umin == umax ? "one size" : "range");

  unsigned char *buf;
  if (posix_memalign((void **)&buf, 4096, 8 * B) || posix_memalign((void **)&back, 4096, 8 * B))
    return 1;
  for (unsigned k = 0; k < 8 * B; k++)
    buf[k] = k * 7 + 1;

  // しくじり (ファイルは空のまま)
  int ro = open(path, O_RDONLY | O_DIRECT), bf = open(path, O_RDWR);
  wr("read-only", ro, buf, B, 0, RWF_ATOMIC);
  struct iovec v = {buf, B};
  printf("preadv2: %s\n", preadv2(ff, &v, 1, 0, RWF_ATOMIC) < 0 ? strerror(errno) : "ok");
  wr("buffered", bf, buf, B, 0, RWF_ATOMIC);
  wr("half a block", ff, buf, B / 2, 0, RWF_ATOMIC);
  wr("two blocks", ff, buf, 2 * B, 0, RWF_ATOMIC);
  struct iovec two[2] = {{buf, B / 2}, {buf + B / 2, B / 2}};
  wrv("two iovecs", ff, two, 2, 0, RWF_ATOMIC);
  wr("pos not aligned", ff, buf, B, B / 2, RWF_ATOMIC);
  wr("unaligned memory", ff, buf + 1, B, 0, RWF_ATOMIC);
  wr("bad pointer", ff, (void *)4096, B, 0, RWF_ATOMIC);
  wr("at the size limit", ff, buf, B, (1LL << 44) - B, RWF_ATOMIC);
  signal(SIGXFSZ, SIG_IGN);
  struct rlimit old, lim;
  getrlimit(RLIMIT_FSIZE, &old);
  lim = old;
  lim.rlim_cur = B + B / 2;
  setrlimit(RLIMIT_FSIZE, &lim);
  wr("shortened by RLIMIT_FSIZE", ff, buf, B, B, RWF_ATOMIC);
  wr("past RLIMIT_FSIZE", ff, buf, B, 2 * B, RWF_ATOMIC);
  setrlimit(RLIMIT_FSIZE, &old);
  int fl = 0;
  if (ioctl(ff, FS_IOC_GETFLAGS, &fl) == 0) {
    int imm = fl | FS_IMMUTABLE_FL;
    if (ioctl(ff, FS_IOC_SETFLAGS, &imm) == 0) {
      wr("immutable", ff, buf, B, 0, RWF_ATOMIC);
      ioctl(ff, FS_IOC_SETFLAGS, &fl);
    } else {
      printf("immutable: set %s\n", strerror(errno));
    }
  }
  size_of("after the failures", ff);

  // 書く
  wr("extend", ff, buf, B, 0, RWF_ATOMIC);
  size_of("extended", ff);
  same("read back buffered", bf, 0, B, buf);
  same("read back direct", ff, 0, B, buf);
  wr("overwrite", ff, buf + B, B, 0, RWF_ATOMIC);
  same("overwritten", bf, 0, B, buf + B);
  wr("4-byte aligned memory", ff, buf + 4, B, 0, RWF_ATOMIC);
  same("from 4-byte aligned memory", bf, 0, B, buf + 4);
  wr("into a hole", ff, buf + 2 * B, B, 3 * B, RWF_ATOMIC);
  size_of("with a hole", ff);
  same("the hole", bf, B, B, 0);
  same("past the hole", bf, 3 * B, B, buf + 2 * B);
  lseek(ff, B, SEEK_SET);
  wr("at the position", ff, buf + 3 * B, B, -1, RWF_ATOMIC);
  printf("position moved %lld\n", (long long)(lseek(ff, 0, SEEK_CUR) - B));
  same("hole filled", bf, B, B, buf + 3 * B);
  wr("dsync", ff, buf + 4 * B, B, 2 * B, RWF_ATOMIC | RWF_DSYNC);
  same("dsync written", bf, 2 * B, B, buf + 4 * B);
  // 未初期化のブロック (fallocate の KEEP_SIZE で終わりの先にとったもの) へ
  printf("fallocate: %s\n", fallocate(ff, FALLOC_FL_KEEP_SIZE, 4 * B, B) < 0 ? strerror(errno) : "ok");
  wr("into an unwritten block", ff, buf + 5 * B, B, 4 * B, RWF_ATOMIC);
  size_of("after the unwritten block", ff);
  same("unwritten block written", bf, 4 * B, B, buf + 5 * B);
  // 終わりに (RWF_APPEND は位置を見ない。O_APPEND の口の -1 も終わりに)
  wr("RWF_APPEND", ff, buf + 6 * B, B, 0, RWF_ATOMIC | RWF_APPEND);
  size_of("appended", ff);
  same("appended data", bf, 5 * B, B, buf + 6 * B);
  int af = open(path, O_WRONLY | O_APPEND | O_DIRECT);
  wr("O_APPEND at the position", af, buf + 7 * B, B, -1, RWF_ATOMIC);
  printf("O_APPEND position %lld blocks\n", (long long)lseek(af, 0, SEEK_CUR) / B);
  same("O_APPEND data", bf, 6 * B, B, buf + 7 * B);
  // mmap した中身も書いたものになる (書けていなければ空のファイル: 読むと SIGBUS なので見ない)
  struct stat sb;
  fstat(ff, &sb);
  unsigned char *m = sb.st_size >= B ? mmap(0, B, PROT_READ, MAP_SHARED, bf, 0) : MAP_FAILED;
  if (sb.st_size < B) {
    printf("mmap: nothing written\n");
  } else if (m == MAP_FAILED) {
    printf("mmap %s\n", strerror(errno));
  } else {
    unsigned char first = m[0];
    wr("under mmap", ff, buf + 8, B, 0, RWF_ATOMIC);
    printf("mmap sees it: %s (was %s)\n", memcmp(m, buf + 8, B) ? "no" : "yes", first == buf[4] ? "the old data" : "other");
    munmap(m, B);
  }
  sxp("file at the end", ff, 0, X_ATOMIC);
  size_of("at the end", ff);
  close(af);
  close(bf);
  close(ro);
  close(ff);
  unlink(path);
  if (mounted) {
    umount(MNT);
    rmdir(MNT);
  }
  return 0;
}
