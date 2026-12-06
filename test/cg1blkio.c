// cgroup v1 の blkio controller (Linux の block/blk-throttle.c の throtl_legacy_files と blk-cgroup.c の
// blkcg_legacy_files) が Linux と同じか。ファイルは引数のディレクトリ (ext4) に作る:
//   files     根と子のファイル、はじめの中身
//   conf      blkio.throttle.read_bps_device ほかの読み書き (書きかたのまちがい、0 は上限なし、根にも)。上限を決めると、
//             そのディスクの数をとりはじめる (Linux の blk_throtl_init のあとの blk_should_throtl)
//   stat      blkio.throttle.io_service_bytes と io_serviced (Read、Write、Sync、Async、Discard、Total) と _recursive:
//             中のプロセスが 4 MiB 書いて fsync し、キャッシュを落として読みなおす。blkio.reset_stats で 0 に
//   throttle  read_bps_device 2 MiB/s で 4 MiB 読むと 2 秒ほど。親の上限は子に効かない (v1 は平ら)
// root で動かす (test/ldiff.sh --root cg1blkio @home)。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MiB (1024LL * 1024)

static const char *M = "/tmp/cg1io";
static char F[256];
static char D[32];
static int bad;

static const char *en(int e) {
  switch (e) {
  case 0: return "ok";
  case EPERM: return "EPERM";
  case ENOENT: return "ENOENT";
  case EINVAL: return "EINVAL";
  case ENODEV: return "ENODEV";
  case ERANGE: return "ERANGE";
  case EBUSY: return "EBUSY";
  default: {
    static char b[32];
    snprintf(b, sizeof b, "errno %d", e);
    return b;
  }
  }
}

static char *path(const char *rel) {
  static char b[4][256];
  static int k;
  k = (k + 1) % 4;
  snprintf(b[k], sizeof b[k], "%s%s%s", M, *rel ? "/" : "", rel);
  return b[k];
}

static const char *rd(const char *p) {
  static char b[4][4096];
  static int k;
  k = (k + 1) % 4;
  int fd = open(p, O_RDONLY);
  if (fd < 0) {
    snprintf(b[k], sizeof b[k], "<%s>", en(errno));
    return b[k];
  }
  ssize_t n = read(fd, b[k], sizeof b[k] - 1);
  close(fd);
  b[k][n < 0 ? 0 : n] = 0;
  return b[k];
}

static int wr_raw(const char *p, const char *s, size_t n) {
  int fd = open(p, O_WRONLY);
  if (fd < 0)
    return errno;
  int e = write(fd, s, n) < 0 ? errno : 0;
  close(fd);
  return e;
}

// 書いて、どうなったかを出す (ディスクの番号は DISK と書く)
static int wr(const char *rel, const char *s) {
  int e = wr_raw(path(rel), s, strlen(s));
  char shown[256];
  const char *d = strstr(s, D);
  if (*D && d)
    snprintf(shown, sizeof shown, "%.*sDISK%s", (int)(d - s), s, d + strlen(D));
  else
    snprintf(shown, sizeof shown, "%s", s);
  for (char *c = shown; *c; c++)
    if (*c == '\n')
      *c = '|';
  char h[256];
  snprintf(h, sizeof h, "write %s '%s'", rel, shown);
  printf("%-52s %s\n", h, en(e));
  return e;
}

// ファイルの中身を、ディスクの番号を DISK にして 1 行に
static void cat(const char *rel) {
  const char *s = rd(path(rel));
  char out[4096] = "";
  size_t o = 0;
  for (const char *c = s; *c && o < sizeof out - 8;) {
    if (*D && !strncmp(c, D, strlen(D))) {
      o += snprintf(out + o, sizeof out - o, "DISK");
      c += strlen(D);
    } else {
      out[o++] = *c == '\n' ? '|' : *c;
      c++;
    }
  }
  out[o] = 0;
  printf("%-52s %s\n", rel, *out ? out : "(empty)");
}

static void mk(const char *rel) {
  int e = mkdir(path(rel), 0755) ? errno : 0;
  char h[256];
  snprintf(h, sizeof h, "mkdir %s", rel);
  printf("%-52s %s\n", h, en(e));
}

static void rm(const char *rel) {
  int e = rmdir(path(rel)) ? errno : 0;
  char h[256];
  snprintf(h, sizeof h, "rmdir %s", rel);
  printf("%-52s %s\n", h, en(e));
}

static void range(const char *what, long long v, long long lo, long long hi) {
  int ok = v >= lo && v <= hi;
  bad += !ok;
  printf("%-52s %s", what, ok ? "in range" : v < lo ? "low" : "high");
  if (!ok)
    printf(" (%lld not in [%lld, %lld])", v, lo, hi);
  printf("\n");
}

static void same(const char *what, long long a, long long b) {
  bad += a != b;
  printf("%-52s %s", what, a == b ? "same" : "differ");
  if (a != b)
    printf(" (%lld, %lld)", a, b);
  printf("\n");
}

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static int dev_at(const char *p, unsigned *ma, unsigned *mi) {
  const char *s = rd(p);
  return sscanf(s, "%u:%u", ma, mi) == 2 ? 0 : -1;
}

// st_dev d のディスク (区画なら、それを持つディスク) の "MAJ:MIN" を D に
static void find_disk(dev_t d) {
  DIR *b = opendir("/sys/block");
  if (!b)
    return;
  struct dirent *e;
  while (!*D && (e = readdir(b))) {
    if (e->d_name[0] == '.')
      continue;
    char p[512];
    unsigned ma, mi, pma, pmi;
    snprintf(p, sizeof p, "/sys/block/%s/dev", e->d_name);
    if (dev_at(p, &ma, &mi))
      continue;
    int hit = makedev(ma, mi) == d;
    snprintf(p, sizeof p, "/sys/block/%s", e->d_name);
    DIR *s = hit ? 0 : opendir(p);
    struct dirent *x;
    while (s && !hit && (x = readdir(s))) {
      if (strncmp(x->d_name, e->d_name, strlen(e->d_name)))
        continue;
      snprintf(p, sizeof p, "/sys/block/%s/%s/dev", e->d_name, x->d_name);
      hit = !dev_at(p, &pma, &pmi) && makedev(pma, pmi) == d;
    }
    if (s)
      closedir(s);
    if (hit)
      snprintf(D, sizeof D, "%u:%u", ma, mi);
  }
  closedir(b);
}

static void drop(void) {
  int fd = open(F, O_RDONLY);
  if (fd >= 0) {
    posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
    close(fd);
  }
  wr_raw("/proc/sys/vm/drop_caches", "3", 1);
}

static char *buf;

// 子を rel に入れて、what (w: 4 MiB 書いて fsync、r: キャッシュを落としてから 4 MiB 読む、b: 両方) をさせて、かかった秒
static double run(const char *rel, char what) {
  if (what == 'r')
    drop();
  int pf[2];
  pipe(pf);
  pid_t k = fork();
  if (k == 0) {
    close(pf[0]);
    char procs[256];
    snprintf(procs, sizeof procs, "%s/cgroup.procs", path(rel));
    wr_raw(procs, "0", 1);
    double t0 = now();
    int fd = open(F, O_RDWR);
    int ok = fd >= 0;
    if (what == 'w' || what == 'b') {
      for (int i = 0; i < 4 && ok; i++)
        ok = write(fd, buf, MiB) == MiB;
      ok = ok && !fsync(fd);
    }
    if (what == 'b') {
      posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
      wr_raw("/proc/sys/vm/drop_caches", "3", 1);
      lseek(fd, 0, SEEK_SET);
    }
    if (what == 'r' || what == 'b')
      for (int i = 0; i < 4 && ok; i++)
        ok = read(fd, buf, MiB) == MiB;
    double dt = now() - t0;
    if (!ok)
      dt = -1;
    write(pf[1], &dt, sizeof dt);
    _exit(0);
  }
  close(pf[1]);
  double dt = -1;
  if (read(pf[0], &dt, sizeof dt) != sizeof dt)
    dt = -1;
  close(pf[0]);
  waitpid(k, 0, 0);
  return dt;
}

// ファイルの中身を、ディスクの番号を DISK にし、0 でない数を N にして 1 行に
static void nz(const char *rel) {
  const char *s = rd(path(rel));
  char out[4096] = "";
  size_t o = 0;
  for (const char *c = s; *c && o < sizeof out - 16;) {
    if (*D && !strncmp(c, D, strlen(D))) {
      o += snprintf(out + o, sizeof out - o, "DISK");
      c += strlen(D);
    } else if (*c >= '0' && *c <= '9') {
      int n = 0, zero = 1;
      for (; c[n] >= '0' && c[n] <= '9'; n++)
        zero &= c[n] == '0';
      o += snprintf(out + o, sizeof out - o, "%s", zero ? "0" : "N");
      c += n;
    } else {
      out[o++] = *c == '\n' ? '|' : *c;
      c++;
    }
  }
  out[o] = 0;
  printf("%-52s %s\n", rel, *out ? out : "(empty)");
}

// blkio.throttle.io_service_bytes / io_serviced のディスクの行の key の値 (-1: ない)
static long long rw(const char *rel, const char *key) {
  const char *s = rd(path(rel));
  char k[80];
  snprintf(k, sizeof k, "%s %s ", D, key);
  const char *p = strstr(s, k);
  return p ? atoll(p + strlen(k)) : -1;
}

// 数があっているか: Sync = Read + Write (aios の読み書きはみな同期)、Total = Read + Write + Discard、終わりの Total も同じ
static void sums(const char *rel) {
  long long r = rw(rel, "Read"), w = rw(rel, "Write"), y = rw(rel, "Sync"), d = rw(rel, "Discard"), t = rw(rel, "Total");
  const char *g = strstr(rd(path(rel)), "\nTotal ");
  long long all = g ? atoll(g + 7) : -1;
  char h[256];
  snprintf(h, sizeof h, "%s sums", rel);
  same(h, (y == r + w) + 2 * (t == r + w + d) + 4 * (all == t), 7);
}

static void ls(const char *rel) {
  DIR *d = opendir(path(rel));
  if (!d) {
    printf("ls %s <%s>\n", rel, en(errno));
    return;
  }
  char names[64][64];
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < 64)
    if (e->d_name[0] != '.' && !strncmp(e->d_name, "blkio.", 6))
      snprintf(names[n++], 64, "%s", e->d_name);
  closedir(d);
  qsort(names, n, 64, (int (*)(const void *, const void *))strcmp);
  printf("ls %s blkio.* (%d)\n", *rel ? rel : ".", n);
  for (int i = 0; i < n; i++) {
    char p[300];
    snprintf(p, sizeof p, "%s/%s", path(rel), names[i]);
    struct stat st;
    stat(p, &st);
    printf("  %-48s %04o\n", names[i], st.st_mode & 07777);
  }
}

static void sec_files(void) {
  puts("== files");
  ls("");
  ls("a/b");
  cat("a/b/blkio.throttle.read_bps_device");
  cat("a/b/blkio.throttle.io_service_bytes");
  cat("a/b/blkio.throttle.io_serviced");
  cat("a/b/blkio.throttle.io_service_bytes_recursive");
  cat("blkio.throttle.read_bps_device");
}

static void sec_stat(void) {
  puts("== stat");
  double dt = run("a/b", 'b');
  printf("%-52s %s\n", "write 4 MiB, fsync, drop caches, read 4 MiB", dt >= 0 ? "ok" : "failed");
  nz("a/b/blkio.throttle.io_service_bytes");
  nz("a/b/blkio.throttle.io_serviced");
  range("a/b Read bytes", rw("a/b/blkio.throttle.io_service_bytes", "Read"), 4 * MiB, 4 * MiB + 256 * 1024);
  range("a/b Write bytes", rw("a/b/blkio.throttle.io_service_bytes", "Write"), 4 * MiB, 4 * MiB + 256 * 1024);
  range("a/b Read ios", rw("a/b/blkio.throttle.io_serviced", "Read"), 1, 1024);
  range("a/b Write ios", rw("a/b/blkio.throttle.io_serviced", "Write"), 1, 1024);
  sums("a/b/blkio.throttle.io_service_bytes");
  sums("a/b/blkio.throttle.io_serviced");
  same("a/b recursive bytes (= a/b)", rw("a/b/blkio.throttle.io_service_bytes_recursive", "Total"), rw("a/b/blkio.throttle.io_service_bytes", "Total"));
  same("a/b recursive ios (= a/b)", rw("a/b/blkio.throttle.io_serviced_recursive", "Total"), rw("a/b/blkio.throttle.io_serviced", "Total"));
  cat("a/blkio.throttle.io_service_bytes");
  same("a recursive bytes (= a/b)", rw("a/blkio.throttle.io_service_bytes_recursive", "Total"), rw("a/b/blkio.throttle.io_service_bytes", "Total"));
  same("a recursive ios (= a/b)", rw("a/blkio.throttle.io_serviced_recursive", "Total"), rw("a/b/blkio.throttle.io_serviced", "Total"));
  cat("a/c/blkio.throttle.io_service_bytes");
  wr("a/b/blkio.reset_stats", "1");
  cat("a/b/blkio.throttle.io_service_bytes");
  cat("a/blkio.throttle.io_service_bytes_recursive");
  cat("a/c/blkio.throttle.io_service_bytes_recursive");
}

static void sec_conf(void) {
  puts("== conf");
  char s[128];
  snprintf(s, sizeof s, "%s 2097152\n", D);
  wr("a/b/blkio.throttle.read_bps_device", s);
  cat("a/b/blkio.throttle.read_bps_device");
  cat("a/b/blkio.throttle.write_bps_device");
  snprintf(s, sizeof s, "%s 100\n", D);
  wr("a/b/blkio.throttle.write_iops_device", s);
  cat("a/b/blkio.throttle.write_iops_device");
  snprintf(s, sizeof s, "%s 0\n", D);
  wr("a/b/blkio.throttle.write_iops_device", s);
  cat("a/b/blkio.throttle.write_iops_device");
  const char *badv[] = {"", "abc", "-1", "12x", "max", " 5", "5 6", 0};
  for (int i = 0; badv[i]; i++) {
    snprintf(s, sizeof s, "%s %s\n", D, badv[i]);
    wr("a/b/blkio.throttle.read_iops_device", s);
  }
  wr("a/b/blkio.throttle.read_iops_device", D);
  cat("a/b/blkio.throttle.read_iops_device");
  wr("a/b/blkio.throttle.read_iops_device", "1:3 100\n");
  wr("a/b/blkio.throttle.read_iops_device", "254:99 100\n");
  wr("a/b/blkio.throttle.read_iops_device", "abc 100\n");
  snprintf(s, sizeof s, "%s 4294967296\n", D);
  wr("a/b/blkio.throttle.read_iops_device", s);
  cat("a/b/blkio.throttle.read_iops_device");
  snprintf(s, sizeof s, "%s 4294967295\n", D);
  wr("a/b/blkio.throttle.read_iops_device", s);
  cat("a/b/blkio.throttle.read_iops_device");
  snprintf(s, sizeof s, "%s 0\n", D);
  wr("a/b/blkio.throttle.read_iops_device", s);
  wr("a/b/blkio.throttle.read_bps_device", s);
  cat("a/b/blkio.throttle.read_bps_device");
  snprintf(s, sizeof s, "%s 1000\n", D);
  wr("blkio.throttle.read_bps_device", s);
  cat("blkio.throttle.read_bps_device");
  snprintf(s, sizeof s, "%s 0\n", D);
  wr("blkio.throttle.read_bps_device", s);
  cat("a/c/blkio.throttle.io_service_bytes");
}

static void timed(const char *what, double dt, double lo, double hi) {
  if (dt < 0) {
    bad++;
    printf("%-52s failed\n", what);
    return;
  }
  range(what, (long long)(dt * 1000), (long long)(lo * 1000), (long long)(hi * 1000));
}

static void sec_throttle(void) {
  puts("== throttle");
  timed("write 4 MiB and fsync, no limit (ms)", run("a/b", 'w'), 0, 1.4);
  timed("read 4 MiB, no limit (ms)", run("a/b", 'r'), 0, 1.4);
  char s[128];
  snprintf(s, sizeof s, "%s 2097152\n", D);
  wr("a/b/blkio.throttle.read_bps_device", s);
  timed("read 4 MiB, read_bps 2 MiB/s (ms)", run("a/b", 'r'), 1.5, 3.2);
  snprintf(s, sizeof s, "%s 0\n", D);
  wr("a/b/blkio.throttle.read_bps_device", s);
  snprintf(s, sizeof s, "%s 2097152\n", D);
  wr("a/b/blkio.throttle.write_bps_device", s);
  timed("write 4 MiB and fsync, write_bps 2 MiB/s (ms)", run("a/b", 'w'), 1.5, 3.2);
  snprintf(s, sizeof s, "%s 0\n", D);
  wr("a/b/blkio.throttle.write_bps_device", s);
  // v1 は平ら: 親の上限は子に効かない (Linux の throtl_pd_init)
  snprintf(s, sizeof s, "%s 2097152\n", D);
  wr("a/blkio.throttle.read_bps_device", s);
  timed("read 4 MiB in a/b, a's read_bps 2 MiB/s (ms)", run("a/b", 'r'), 0, 1.4);
  timed("read 4 MiB in a, a's read_bps 2 MiB/s (ms)", run("a", 'r'), 1.5, 3.2);
  snprintf(s, sizeof s, "%s 0\n", D);
  wr("a/blkio.throttle.read_bps_device", s);
}

int main(int argc, char **argv) {
  const char *dir = argc > 1 ? argv[1] : "/tmp";
  snprintf(F, sizeof F, "%s/.cg1blkio", dir);
  buf = aligned_alloc(4096, MiB);
  memset(buf, 7, MiB);
  int fd = open(F, O_CREAT | O_RDWR | O_TRUNC, 0644);
  struct stat sb;
  if (fd < 0 || fstat(fd, &sb)) {
    printf("open %s: %s\n", F, strerror(errno));
    return 1;
  }
  close(fd);
  find_disk(sb.st_dev);
  printf("%-52s %s\n", "the file's disk in /sys/block", *D ? "found" : "not found");
  if (!*D)
    return 1;
  mkdir(M, 0755);
  int e = mount("cgroup", M, "cgroup", 0, "blkio") ? errno : 0;
  printf("%-52s %s\n", "mount -o blkio", en(e));
  if (e)
    return 1;
  mk("a");
  mk("a/b");
  mk("a/c");
  sec_files();
  sec_conf();
  sec_stat();
  sec_throttle();
  unlink(F);
  wr_raw("/proc/sys/vm/drop_caches", "3", 1);
  rm("a/b");
  rm("a/c");
  rm("a");
  usleep(300000);
  printf("%-52s %s\n", "umount", en(umount(M) ? errno : 0));
  printf("cg1blkio: %d bad\n", bad);
  return bad;
}
