// 区画の表 (Linux の block/partitions の efi.c と msdos.c) と、その読みなおし (BLKRRPART) と、区画を 1 つずつ変える口 (BLKPG):
//   ptable DISK     DISK の中身は消える (64 MiB より大きいもの)。表を書いて、読みなおさせて、/sys の区画とくらべる
// GPT は CRC とディスクの終わりの予備の表、こわれた項目。MBR は拡張区画の鎖、ディスクより長いもの、表のない FAT。区画を使って
// いれば EBUSY、ひとりじめ (O_EXCL)。aios は test/ptable.py (QEMU の SATA のディスク)、Linux は losetup -P のディスクに
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/blkpg.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>

enum { S = 512, HEAD = 64 };
static int fd, bad, done;
static uint64_t last;
static char disk[64];
static const char *sep;

static void check(int ok, const char *what) {
  done++;
  if (!ok)
    bad++;
  printf("%s %s\n", ok ? "ok  " : "FAIL", what);
}

static void result(long r, int want, const char *what) {
  int e = r < 0 ? errno : 0;
  char s[200];
  snprintf(s, sizeof s, "%s: %s", what, e ? strerror(e) : "ok");
  if (e != want)
    printf("     wanted %s\n", want ? strerror(want) : "ok");
  check(e == want, s);
}

static uint32_t crc32(const uint8_t *p, size_t n) {
  uint32_t c = ~0u;
  while (n--) {
    c ^= *p++;
    for (int i = 0; i < 8; i++)
      c = c >> 1 ^ (0xedb88320u & -(c & 1));
  }
  return ~c;
}

static void put(void *p, uint64_t v, int n) { memcpy(p, &v, n); }

static void at(uint64_t lba, const void *b, size_t n) {
  if (pwrite(fd, b, n, lba * S) != (ssize_t)n) {
    perror("write");
    exit(1);
  }
}

// 表のあったところを消す
static void wipe(void) {
  static uint8_t z[HEAD * S];
  at(0, z, sizeof z);
  at(last + 1 - HEAD, z, sizeof z);
}

// ---- GPT ----
struct gent {
  int num;
  uint64_t first, end;
  const char *name;
};
static uint8_t table[128 * 128];

static void header(uint64_t me, uint64_t other, uint64_t tab, uint64_t end) {
  uint8_t h[S] = "EFI PART";
  put(h + 8, 0x10000, 4), put(h + 12, 92, 4);
  put(h + 24, me, 8), put(h + 32, other, 8), put(h + 40, 34, 8), put(h + 48, end - 33, 8);
  memset(h + 56, 0xd1, 16);
  put(h + 72, tab, 8), put(h + 80, 128, 4), put(h + 84, 128, 4), put(h + 88, crc32(table, sizeof table), 4);
  put(h + 16, crc32(h, 92), 4);
  at(me, h, S);
}

// end はその表の思うディスクの終わり
static void gpt(const struct gent *g, int n, uint64_t end) {
  uint8_t m[S] = {0};
  wipe();
  m[446 + 4] = 0xee, put(m + 446 + 8, 1, 4), put(m + 446 + 12, end, 4);
  m[510] = 0x55, m[511] = 0xaa;
  at(0, m, S);
  memset(table, 0, sizeof table);
  for (int i = 0; i < n; i++) {
    uint8_t *e = table + (g[i].num - 1) * 128;
    static const uint8_t lin[16] = {0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4};
    memcpy(e, lin, 16);
    for (int k = 0; k < 16; k++)
      e[16 + k] = k ? k : g[i].num;
    put(e + 32, g[i].first, 8), put(e + 40, g[i].end, 8);
    for (int k = 0; g[i].name[k]; k++)
      e[56 + k * 2] = g[i].name[k];
  }
  at(2, table, sizeof table);
  at(end - 32, table, sizeof table);
  header(1, end, 2, end);
  header(end, 1, end - 32, end);
}

static void spoil(uint64_t lba, int off) {
  uint8_t b[S];
  if (pread(fd, b, S, lba * S) != S)
    exit(1);
  b[off] ^= 0x20;
  at(lba, b, S);
}

// ---- MBR ----
static void entry(uint8_t *b, int i, int boot, int type, uint32_t start, uint32_t len) {
  uint8_t *e = b + 446 + i * 16;
  e[0] = boot, e[4] = type;
  put(e + 8, start, 4), put(e + 12, len, 4);
  b[510] = 0x55, b[511] = 0xaa;
}

// ---- いまの区画 ----
static char *slurp(const char *p, char *b, size_t n) {
  int f = open(p, O_RDONLY);
  ssize_t r = f < 0 ? -1 : read(f, b, n - 1);
  if (f >= 0)
    close(f);
  b[r < 0 ? 0 : r] = 0;
  return b;
}

static long num(const char *p) {
  char b[64];
  return *slurp(p, b, sizeof b) ? atol(b) : -1;
}

static int cmp(const void *a, const void *b) { return *(const int *)a - *(const int *)b; }

// "番号:始まり+長さ ..." にならべる
static char *now(void) {
  static char out[4096];
  char p[300];
  int n = 0, v[256];
  snprintf(p, sizeof p, "/sys/block/%s", disk);
  DIR *d = opendir(p);
  for (struct dirent *e; d && (e = readdir(d));) {
    size_t k = strlen(disk) + strlen(sep);
    if (!strncmp(e->d_name, disk, strlen(disk)) && strlen(e->d_name) > k && n < 256)
      v[n++] = atoi(e->d_name + k);
  }
  if (d)
    closedir(d);
  qsort(v, n, sizeof *v, cmp);
  *out = 0;
  for (int i = 0; i < n; i++) {
    char s[400];
    snprintf(s, sizeof s, "%s/%s%s%d/start", p, disk, sep, v[i]);
    long a = num(s);
    snprintf(s, sizeof s, "%s/%s%s%d/size", p, disk, sep, v[i]);
    snprintf(out + strlen(out), sizeof out - strlen(out), "%s%d:%ld+%ld", i ? " " : "", v[i], a, num(s));
  }
  return out;
}

static void same(const char *want, const char *what) {
  char *n = now(), s[300];
  snprintf(s, sizeof s, "%s [%.100s%s]", what, n, strlen(n) > 100 ? " ..." : "");
  if (strcmp(n, want))
    printf("     wanted [%s]\n     got    [%s]\n", want, n);
  check(!strcmp(n, want), s);
}

static void reread(const char *want, const char *what) {
  fsync(fd);
  if (ioctl(fd, BLKRRPART) < 0)
    printf("     BLKRRPART: %s\n", strerror(errno));
  same(want, what);
}

static int part(int n, int flags) {
  char p[300], b[64];
  static int k;
  snprintf(p, sizeof p, "/sys/block/%s/%s%s%d/dev", disk, disk, sep, n);
  int ma, mi;
  if (sscanf(slurp(p, b, sizeof b), "%d:%d", &ma, &mi) != 2) {
    errno = ENOENT;
    return -1;
  }
  snprintf(p, sizeof p, "/tmp/ptable-%d-%d", getpid(), k++);
  if (mknod(p, S_IFBLK | 0600, makedev(ma, mi)) < 0)
    return -1;
  int f = open(p, flags);
  int e = errno;
  unlink(p);
  errno = e;
  return f;
}

static long blkpg(int f, int op, int n, long long start, long long len) {
  struct blkpg_partition p = {.start = start * S, .length = len * S, .pno = n};
  struct blkpg_ioctl_arg a = {.op = op, .datalen = sizeof p, .data = &p};
  return ioctl(f, BLKPG, &a);
}

static uint64_t size_of(int f) {
  uint64_t n = 0;
  ioctl(f, BLKGETSIZE64, &n);
  return n / S;
}

int main(int c, char **v) {
  setvbuf(stdout, 0, _IOLBF, 0);
  if (c < 2 || (fd = open(v[1], O_RDWR)) < 0) {
    perror("open");
    return 1;
  }
  snprintf(disk, sizeof disk, "%s", strrchr(v[1], '/') + 1);
  sep = disk[strlen(disk) - 1] >= '0' && disk[strlen(disk) - 1] <= '9' ? "p" : "";
  last = size_of(fd) - 1;
  char want[4096], b[400], p[300];

  wipe();
  reread("", "no table");

  // GPT
  struct gent g[] = {{1, 2048, 4095, "boot"}, {3, 8192, 16383, "my root\x01\xe9"}, {128, 4096, 8191, ""}};
  const char *three = "1:2048+2048 3:8192+8192 128:4096+4096";
  gpt(g, 3, last);
  reread(three, "GPT, with gaps in the numbers");
  snprintf(p, sizeof p, "/sys/block/%s/%s%s3/uevent", disk, disk, sep);
  slurp(p, b, sizeof b);
  check(strstr(b, "\nPARTN=3\nPARTNAME=my root!!\nPARTUUID=03020103-0405-0706-0809-0a0b0c0d0e0f\n") != 0 || strstr(b, "\nPARTN=3\nPARTNAME=my root!!\nPARTUUID=03020103-0504-0706-0809-0a0b0c0d0e0f\n") != 0,
        "PARTNAME and PARTUUID in uevent");
  if (bad)
    printf("%s\n", b);
  int f = part(128, O_RDWR);
  check(f >= 0 && size_of(f) == 4096, "open number 128, with its size");
  char w[S], r[S];
  memset(w, 0x5a, S);
  check(pwrite(f, w, S, 0) == S && !fsync(f) && pread(fd, r, S, 4096 * S) == S && !memcmp(w, r, S), "what is written there is at its place on the disk");
  result(ioctl(fd, BLKRRPART), EBUSY, "BLKRRPART with a partition open");
  result(ioctl(f, BLKRRPART), EINVAL, "BLKRRPART on a partition");
  close(f);
  result(ioctl(fd, BLKRRPART), 0, "BLKRRPART after closing it");
  spoil(1, 60);
  reread(three, "GPT, the first header broken");
  gpt(g, 3, last);
  spoil(2, 300);
  reread(three, "GPT, the first table broken");
  spoil(last, 60);
  reread("", "GPT, both broken");
  gpt(g, 3, last);
  spoil(last, 60);
  reread(three, "GPT, the last header broken");
  gpt(g, 3, last);
  spoil(0, 446 + 4);
  // 種類が 0xce の、ふつうの MBR に見える
  snprintf(want, sizeof want, "1:1+%lu", (unsigned long)last);
  reread(want, "a GPT without the protective MBR");
  gpt(g, 3, last);
  uint8_t m[S] = {0};
  at(0, m, S);
  reread("", "a GPT without any MBR");
  struct gent o[] = {{1, 2048, last + 100, "long"}, {2, last + 10, last + 20, "past"}, {4, 4096, 8191, "good"}};
  gpt(o, 3, last);
  reread("4:4096+4096", "GPT, entries over the end of the disk");
  gpt(g, 3, 32767);
  reread(three, "GPT of a smaller disk");
  gpt(g, 0, last);
  reread("", "GPT without partitions");

  // MBR
  wipe();
  memset(m, 0, S);
  entry(m, 0, 0x80, 0x0c, 2048, 2048), entry(m, 1, 0, 0x83, 4096, last), entry(m, 2, 0, 0x83, last + 5, 10), entry(m, 3, 0, 0, 100, 50);
  put(m + 440, 0x5e1f0001, 4);
  at(0, m, S);
  snprintf(want, sizeof want, "1:2048+2048 2:4096+%lu 4:100+50", (unsigned long)(last + 1 - 4096));
  reread(want, "MBR, one over the end of the disk");
  snprintf(p, sizeof p, "/sys/block/%s/%s%s1/uevent", disk, disk, sep);
  check(strstr(slurp(p, b, sizeof b), "\nPARTUUID=5e1f0001-01\n") && !strstr(b, "PARTNAME"), "PARTUUID of an MBR");
  // 拡張区画: 20 この鎖
  wipe();
  memset(m, 0, S);
  entry(m, 0, 0, 0x83, 2048, 2048), entry(m, 1, 0, 0x05, 8192, 40960);
  put(m + 440, 0x5e1f0002, 4);
  at(0, m, S);
  strcpy(want, "1:2048+2048 2:8192+2");
  for (int i = 0; i < 20; i++) {
    uint8_t e[S] = {0};
    entry(e, 0, 0, 0x83, 64, 1024 + i);
    if (i < 19)
      entry(e, 1, 0, 0x05, (i + 1) * 2048, 2048);
    at(8192 + i * 2048, e, S);
    sprintf(want + strlen(want), " %d:%d+%d", 5 + i, 8192 + i * 2048 + 64, 1024 + i);
  }
  reread(want, "MBR, 20 logical partitions");
  f = part(24, O_RDWR), memset(w, 0xa5, S);
  check(f >= 0 && size_of(f) == 1043 && pwrite(f, w, S, S) == S && !fsync(f) && pread(fd, r, S, (8192 + 19 * 2048 + 65) * S) == S && !memcmp(w, r, S), "read and write the last of them");
  close(f);
  // 自分を指す、中身のない鎖
  uint8_t e[S] = {0};
  entry(e, 1, 0, 0x05, 2048, 2048);
  at(8192, e, S), at(8192 + 2048, e, S);
  reread("1:2048+2048 2:8192+2", "MBR, a chain that never ends");
  // 表のない FAT の、はじめのセクタ (プログラムの字が、表のところにもある)
  wipe();
  memset(m, 0, S);
  memcpy(m, "\xeb\x58\x90mkfs.fat\0\2\1\40\0\2\0\0\0\0\xf8", 22);
  memcpy(m + 446, "Remove disks or other media, and press any key to restart. This is not a bootable", 64);
  m[510] = 0x55, m[511] = 0xaa;
  at(0, m, S);
  reread("", "a FAT without a table");

  // BLKPG
  gpt(g, 0, last);
  reread("", "no partitions again");
  result(blkpg(fd, BLKPG_ADD_PARTITION, 2, 4096, 4096), 0, "add partition 2");
  result(blkpg(fd, BLKPG_ADD_PARTITION, 1, 2048, 2048), 0, "add partition 1");
  same("1:2048+2048 2:4096+4096", "both are there");
  result(blkpg(fd, BLKPG_ADD_PARTITION, 3, 8191, 10), EBUSY, "add one over another");
  result(blkpg(fd, BLKPG_ADD_PARTITION, 2, 10240, 10), EBUSY, "add a number that exists");
  result(blkpg(fd, BLKPG_ADD_PARTITION, 3, last, 2), EINVAL, "add one over the end of the disk");
  result(blkpg(fd, BLKPG_ADD_PARTITION, 0, 10240, 2), EINVAL, "add number 0");
  result(blkpg(fd, BLKPG_ADD_PARTITION, 3, 10240, 0), EINVAL, "add an empty one");
  result(blkpg(fd, 9, 1, 2048, 2048), EINVAL, "an unknown request");
  f = part(2, O_RDONLY);
  result(blkpg(f, BLKPG_ADD_PARTITION, 3, 10240, 10), EINVAL, "BLKPG on a partition");
  result(blkpg(fd, BLKPG_RESIZE_PARTITION, 2, 4096, 8192), 0, "grow an open partition");
  check(size_of(f) == 8192 && pread(f, r, S, 8000 * S) == S, "the open one sees its new size");
  result(blkpg(fd, BLKPG_RESIZE_PARTITION, 2, 4097, 8192), EINVAL, "move a partition");
  result(blkpg(fd, BLKPG_RESIZE_PARTITION, 1, 2048, 2049), EBUSY, "grow one over another");
  result(blkpg(fd, BLKPG_RESIZE_PARTITION, 7, 2048, 2049), ENXIO, "grow a missing partition");
  result(blkpg(fd, BLKPG_DEL_PARTITION, 2, 0, 0), EBUSY, "remove an open partition");
  close(f);
  result(blkpg(fd, BLKPG_DEL_PARTITION, 2, 0, 0), 0, "remove it after closing it");
  result(blkpg(fd, BLKPG_DEL_PARTITION, 2, 0, 0), ENXIO, "remove it again");
  same("1:2048+2048", "one is left");

  // ひとりじめ (O_EXCL)
  blkpg(fd, BLKPG_ADD_PARTITION, 3, 8192, 8192);
  int a = part(1, O_RDWR | O_EXCL);
  check(a >= 0, "open a partition for one alone (O_EXCL)");
  result(part(1, O_RDWR | O_EXCL), EBUSY, "open it so once more");
  result(open(v[1], O_RDONLY | O_EXCL), EBUSY, "open the whole disk so");
  result(f = part(3, O_RDWR | O_EXCL), 0, "open another partition so");
  close(f);
  result(f = part(1, O_RDWR), 0, "open it for everyone");
  close(f);
  close(a);
  a = open(v[1], O_RDWR | O_EXCL);
  check(a >= 0, "open the whole disk for one alone");
  result(part(1, O_RDWR | O_EXCL), EBUSY, "then a partition so");
  result(ioctl(fd, BLKRRPART), EBUSY, "BLKRRPART from another");
  result(ioctl(a, BLKRRPART), 0, "BLKRRPART from the one");
  close(a);
  same("", "the table has none of them");
  blkpg(fd, BLKPG_ADD_PARTITION, 1, 2048, 2048);
  pid_t k = fork();
  if (!k) {
    int g2 = open(v[1], O_RDWR);
    if (setuid(65534))
      _exit(9);
    int x = ioctl(g2, BLKRRPART) < 0 && errno == EACCES, y = blkpg(g2, BLKPG_DEL_PARTITION, 1, 0, 0) < 0 && errno == EACCES;
    _exit((!x) | (!y) << 1);
  }
  int st;
  waitpid(k, &st, 0);
  check(!st, "neither without CAP_SYS_ADMIN");
  same("1:2048+2048", "and nothing changed");
  // うしろに、見くらべるための表を (test/ptable.py が sfdisk で読む)
  gpt(g, 3, last);
  fsync(fd);

  printf("ptable: %d bad of %d\n", bad, done);
  return bad;
}
