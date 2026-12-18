// ディスクの数 (Linux の block/genhd.c の diskstats_show と part_stat_show、blk-mq.c の blk_account_io_done、
// blk-flush.c の blk_account_io_flush、blk-cgroup.c の blkcg_fill_root_iostats): /proc/diskstats (20 列) と
// /sys/block/DISK/stat、/sys/block/DISK/PART/stat (17 列) の列の数と、区画を捨てる (BLKDISCARD は捨てた回数と
// セクタ、区画とディスク全体に)、0 にする (BLKZEROOUT は書いた数に)、書いて fsync する (flush はディスク全体に
// だけ) と、どの列がふえるか。cgroup の根の io.stat の dbytes と dios と、子の cgroup で同じことをしたときの子の io.stat
// (Linux の blk_cgroup_bio_start: 捨てるのは dbytes と dios、0 にするのは wbytes と wios、fsync の flush は中身のない書きこみ)
//   diskstats PART...   はじめに開けた区画 (aios は使っていない /dev/nvme0n1p3、Linux は区画を 1 つ作った足した
//                       ディスクの /dev/nvme0n1p1。区画の 1 MiB から 8 MiB を捨て、16 MiB から 1 MiB を 0 にする)
// root で。aios は AIOS_DISK_BUS=nvme、Linux は LINUX_QEMU_ARGS で NVMe のディスクを足して (doc/hw.md)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

#define MIB (1024 * 1024)

static char disk[64], part[64];

// /sys/block の stat (n 列まで読み、列の数を返す)
static int sysstat(const char *path, unsigned long long *v, int n) {
  char b[512];
  FILE *f = fopen(path, "r");
  if (!f)
    return -1;
  int k = 0;
  if (fgets(b, sizeof b, f)) {
    char *s = b, *e;
    for (;;) {
      unsigned long long x = strtoull(s, &e, 10);
      if (e == s)
        break;
      if (k < n)
        v[k] = x;
      k++;
      s = e;
    }
  }
  fclose(f);
  return k;
}

// /proc/diskstats の name の行の列の数 (major minor name をふくめる)
static int procstat(const char *name) {
  char b[512], nm[64];
  FILE *f = fopen("/proc/diskstats", "r");
  if (!f)
    return -1;
  int k = -1;
  while (fgets(b, sizeof b, f)) {
    if (sscanf(b, "%*u %*u %63s", nm) == 1 && !strcmp(nm, name)) {
      k = 0;
      for (char *s = strtok(b, " \n"); s; s = strtok(0, " \n"))
        k++;
    }
  }
  fclose(f);
  return k;
}

struct snap {
  unsigned long long d[17], p[17];
};

static void take(struct snap *s) {
  char path[256];
  memset(s, 0, sizeof *s);
  snprintf(path, sizeof path, "/sys/block/%s/stat", disk);
  sysstat(path, s->d, 17);
  snprintf(path, sizeof path, "/sys/block/%s/%s/stat", disk, part);
  sysstat(path, s->p, 17);
}

// cgroup の根の io.stat の、このディスクの dbytes と dios (行がなければ -1)
static const char *cgstat = "/sys/fs/cgroup/io.stat";
// 子の cgroup の io.stat の、このディスクの行 (MAJ:MIN のあと)
static void childstat(const char *path, const char *want) {
  char b[512];
  FILE *f = fopen(path, "r");
  if (!f) {
    printf("child: open %s\n", strerror(errno));
    return;
  }
  int found = 0;
  while (fgets(b, sizeof b, f))
    if (!strncmp(b, want, strlen(want))) {
      printf("child: %s", b + strlen(want));
      found = 1;
    }
  if (!found)
    printf("child: no line\n");
  fclose(f);
}

static void iostat(const char *want, long long *db, long long *di) {
  char b[512];
  *db = *di = -1;
  FILE *f = fopen(cgstat, "r");
  if (!f)
    return;
  while (fgets(b, sizeof b, f)) {
    if (strncmp(b, want, strlen(want)))
      continue;
    char *s = strstr(b, "dbytes="), *t = strstr(b, "dios=");
    *db = s ? atoll(s + 7) : 0;
    *di = t ? atoll(t + 5) : 0;
  }
  fclose(f);
}

int main(int argc, char **argv) {
  int fd = -1, i;
  const char *dev = 0;
  for (i = 1; i < argc && fd < 0; i++)
    if ((fd = open(argv[i], O_RDWR)) >= 0)
      dev = argv[i];
  if (fd < 0) {
    printf("open %s\n", strerror(errno));
    return 1;
  }
  // 区画とディスクの名前 (nvme0n1p3 -> nvme0n1、vda3 -> vda)
  snprintf(part, sizeof part, "%s", strrchr(dev, '/') ? strrchr(dev, '/') + 1 : dev);
  snprintf(disk, sizeof disk, "%s", part);
  char *e = disk + strlen(disk);
  while (e > disk && e[-1] >= '0' && e[-1] <= '9')
    *--e = 0;
  if (e > disk && e[-1] == 'p' && (strstr(disk, "nvme") || strstr(disk, "mmcblk")))
    *--e = 0;

  // ディスクの major:minor (/sys/block/DISK/dev) を io.stat の行の頭に
  char path[256], want[40] = "-";
  FILE *df;
  snprintf(path, sizeof path, "/sys/block/%s/dev", disk);
  if ((df = fopen(path, "r"))) {
    unsigned maj, mi;
    if (fscanf(df, "%u:%u", &maj, &mi) == 2)
      snprintf(want, sizeof want, "%u:%u ", maj, mi);
    fclose(df);
  }

  // cgroup2 がなければ (Linux の initramfs)、ここで mount する
  if (access(cgstat, R_OK)) {
    mkdir("/tmp/diskstats-cg", 0755);
    mount("none", "/tmp/diskstats-cg", "cgroup2", 0, 0);
    if (!access("/tmp/diskstats-cg/io.stat", R_OK))
      cgstat = "/tmp/diskstats-cg/io.stat";
  }

  unsigned long long v[32];
  snprintf(path, sizeof path, "/sys/block/%s/stat", disk);
  int dn = sysstat(path, v, 32);
  snprintf(path, sizeof path, "/sys/block/%s/%s/stat", disk, part);
  int pn = sysstat(path, v, 32);
  printf("/proc/diskstats: disk %d fields, partition %d fields\n", procstat(disk), procstat(part));
  printf("stat: disk %d fields, partition %d fields\n", dn, pn);

  struct snap a, b;
  long long db0, di0, db1, di1;
  // 捨てる: 捨てた回数とセクタが区画とディスクにふえる
  take(&a);
  iostat(want, &db0, &di0);
  uint64_t r[2] = {1 * MIB, 8 * MIB};
  if (ioctl(fd, BLKDISCARD, r) < 0)
    printf("BLKDISCARD %s\n", strerror(errno));
  take(&b);
  iostat(want, &db1, &di1);
  printf("discard: partition ios +%llu merges +%llu sectors +%llu, disk ios +%llu sectors +%llu, partition reads +%llu writes +%llu\n",
         b.p[11] - a.p[11], b.p[12] - a.p[12], b.p[13] - a.p[13], b.d[11] - a.d[11], b.d[13] - a.d[13], b.p[0] - a.p[0], b.p[4] - a.p[4]);
  if (di0 < 0)
    printf("io.stat: none\n");
  else
    printf("io.stat: dios +%lld dbytes +%lld\n", di1 - di0, db1 - db0);

  // 0 にする: 書いた数に
  take(&a);
  uint64_t z[2] = {16 * MIB, 1 * MIB};
  if (ioctl(fd, BLKZEROOUT, z) < 0)
    printf("BLKZEROOUT %s\n", strerror(errno));
  take(&b);
  printf("zeroout: partition writes +%llu sectors +%llu, discards +%llu\n", b.p[4] - a.p[4], b.p[6] - a.p[6], b.p[11] - a.p[11]);

  // O_DIRECT で 4 KiB 書いて fsync: flush はディスクにだけ (区画の flush の列は 0 のまま)
  int dfd = open(dev, O_RDWR | O_DIRECT);
  void *buf = 0;
  if (dfd < 0 || posix_memalign(&buf, 4096, 4096)) {
    printf("O_DIRECT %s\n", strerror(errno));
    return 1;
  }
  memset(buf, 0x5a, 4096);
  take(&a);
  if (pwrite(dfd, buf, 4096, 20 * MIB) != 4096)
    printf("pwrite %s\n", strerror(errno));
  fsync(dfd);
  take(&b);
  printf("fsync: partition writes +%llu sectors +%llu, partition flushes %llu, disk flushes grew %d\n", b.p[4] - a.p[4], b.p[6] - a.p[6], b.p[15],
         b.d[15] > a.d[15]);

  // 子の cgroup に入って、捨てる・0 にする・書いて fsync する
  char dir[256], file[300], pid[32];
  snprintf(dir, sizeof dir, "%s", cgstat);
  *strrchr(dir, '/') = 0;
  snprintf(file, sizeof file, "%s/cgroup.subtree_control", dir);
  int c = open(file, O_WRONLY);
  if (c < 0 || write(c, "+io", 3) != 3)
    printf("+io %s\n", strerror(errno));
  close(c);
  snprintf(file, sizeof file, "%s/diskstats-t", dir);
  rmdir(file);
  if (mkdir(file, 0755) < 0)
    printf("mkdir %s\n", strerror(errno));
  snprintf(file, sizeof file, "%s/diskstats-t/cgroup.procs", dir);
  snprintf(pid, sizeof pid, "%d", getpid());
  if ((c = open(file, O_WRONLY)) < 0 || write(c, pid, strlen(pid)) < 0)
    printf("cgroup.procs %s\n", strerror(errno));
  close(c);
  if (ioctl(fd, BLKDISCARD, r) < 0)
    printf("BLKDISCARD %s\n", strerror(errno));
  if (ioctl(fd, BLKZEROOUT, z) < 0)
    printf("BLKZEROOUT %s\n", strerror(errno));
  if (pwrite(dfd, buf, 4096, 20 * MIB) != 4096)
    printf("pwrite %s\n", strerror(errno));
  fsync(dfd);
  snprintf(file, sizeof file, "%s/diskstats-t/io.stat", dir);
  childstat(file, want);
  // 根にもどって子を消す
  snprintf(file, sizeof file, "%s/cgroup.procs", dir);
  if ((c = open(file, O_WRONLY)) >= 0) {
    if (write(c, pid, strlen(pid)) < 0)
      printf("cgroup.procs %s\n", strerror(errno));
    close(c);
  }
  snprintf(file, sizeof file, "%s/diskstats-t", dir);
  rmdir(file);
  return 0;
}
