// cgroup v2 の io controller (Linux の block/blk-cgroup.c と blk-throttle.c: BLK_CGROUP と BLK_DEV_THROTTLING) が Linux と
// 同じか。ファイルは引数のディレクトリ (ext4) に作り、ディスクは /sys/block から (区画ならその親のディスク) 探す:
//   stat      子の io.stat: 中のプロセスが 4 MiB 書いて fsync し、キャッシュを落として読みなおすと、ディスクの行に rbytes と
//             wbytes (4 MiB と少し)、rios と wios、dbytes=0 と dios=0。親の行は子と同じ、読み書きしていない兄弟は行がない。
//             +memory もあるので、書き出しは書いたプロセスの入れもののもの (Linux の cgroup writeback)
//   max       io.max の読み書き: 根にはない、はじめは空、"MAJ:MIN key=val ..." で決めて (書かないものはそのまま)、みな max
//             なら消える。まちがった書きかたの errno と、決めただけの入れものの io.stat
//   throttle  rbps 2 MiB/s で 4 MiB 読むと 2 秒ほど、wbps 2 MiB/s で 4 MiB 書いて fsync すると 2 秒ほど、親の上限も子に効く
// root で動かす (test/ldiff.sh --root iocg @home)。終わりの番号は思ったものでなかった数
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

static const char *M = "/tmp/cgio";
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

// io.stat のディスクの行の key の値 (-1: 行がない、-2: 行はあるが key がない)
static long long st(const char *rel, const char *key) {
  const char *s = rd(path(rel));
  size_t n = strlen(D);
  for (const char *l = s; *l;) {
    const char *nl = strchr(l, '\n');
    size_t len = nl ? (size_t)(nl - l) : strlen(l);
    if (!strncmp(l, D, n) && l[n] == ' ') {
      char line[512];
      snprintf(line, sizeof line, "%.*s", (int)len, l);
      char k[64];
      snprintf(k, sizeof k, " %s=", key);
      char *p = strstr(line, k);
      return p ? atoll(p + strlen(k)) : -2;
    }
    if (!nl)
      break;
    l = nl + 1;
  }
  return -1;
}

static void line(const char *rel) {
  char f[256];
  snprintf(f, sizeof f, "%s/io.stat", rel);
  long long v = st(f, "rbytes");
  char h[256];
  snprintf(h, sizeof h, "%s io.stat: the disk's line", rel);
  printf("%-52s %s\n", h, v == -1 ? "none" : v == -2 ? "no numbers" : "numbers");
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

static void sec_stat(void) {
  puts("== stat");
  line("a/b");
  double dt = run("a/b", 'b');
  printf("%-52s %s\n", "write 4 MiB, fsync, drop caches, read 4 MiB", dt >= 0 ? "ok" : "failed");
  line("a/b");
  range("a/b rbytes", st("a/b/io.stat", "rbytes"), 4 * MiB, 4 * MiB + 256 * 1024);
  range("a/b wbytes", st("a/b/io.stat", "wbytes"), 4 * MiB, 4 * MiB + 256 * 1024);
  range("a/b rios", st("a/b/io.stat", "rios"), 1, 1024);
  range("a/b wios", st("a/b/io.stat", "wios"), 1, 1024);
  same("a/b dbytes", st("a/b/io.stat", "dbytes"), 0);
  same("a/b dios", st("a/b/io.stat", "dios"), 0);
  same("a rbytes (= a/b)", st("a/io.stat", "rbytes"), st("a/b/io.stat", "rbytes"));
  same("a wbytes (= a/b)", st("a/io.stat", "wbytes"), st("a/b/io.stat", "wbytes"));
  same("a rios (= a/b)", st("a/io.stat", "rios"), st("a/b/io.stat", "rios"));
  same("a wios (= a/b)", st("a/io.stat", "wios"), st("a/b/io.stat", "wios"));
  line("a/c");
}

static void sec_max(void) {
  puts("== max");
  cat("io.max");
  cat("a/b/io.max");
  char s[128];
  snprintf(s, sizeof s, "%s rbps=2097152\n", D);
  wr("a/b/io.max", s);
  cat("a/b/io.max");
  snprintf(s, sizeof s, "%s wiops=100\n", D);
  wr("a/b/io.max", s);
  cat("a/b/io.max");
  cat("a/io.max");
  snprintf(s, sizeof s, "%s riops=4294967295 wbps=1048576 rbps=3000 rbps=4000\n", D);
  wr("a/b/io.max", s);
  cat("a/b/io.max");
  snprintf(s, sizeof s, "%s rbps=max wbps=max riops=max wiops=max\n", D);
  wr("a/b/io.max", s);
  cat("a/b/io.max");
  // まちがった書きかた
  wr("a/b/io.max", D);
  snprintf(s, sizeof s, "%s\n", D);
  wr("a/b/io.max", s);
  const char *badv[] = {"rbps=0", "rbps=1", "rbps", "rbps=", "rbps=abc", "rbps=-5", "foo=1", "rbps=12x", "wbps=1 riops=0", 0};
  for (int i = 0; badv[i]; i++) {
    snprintf(s, sizeof s, "%s %s\n", D, badv[i]);
    wr("a/b/io.max", s);
  }
  cat("a/b/io.max");
  snprintf(s, sizeof s, "%s rbps=max\n", D);
  wr("a/b/io.max", s);
  wr("a/b/io.max", "1:3 rbps=1000\n");
  wr("a/b/io.max", "254:99 rbps=1000\n");
  wr("a/b/io.max", "abc rbps=1000\n");
  wr("a/b/io.max", "\n");
  // 決めただけ (読み書きしていない) の入れものの io.stat
  snprintf(s, sizeof s, "%s rbps=2097152\n", D);
  wr("a/c/io.max", s);
  line("a/c");
  snprintf(s, sizeof s, "%s rbps=max\n", D);
  wr("a/c/io.max", s);
  line("a/c");
  cat("a/c/io.max");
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
  // 先に書いておく (上限なし)
  timed("write 4 MiB and fsync, no limit (ms)", run("a/b", 'w'), 0, 1.4);
  timed("read 4 MiB, no limit (ms)", run("a/b", 'r'), 0, 1.4);
  char s[128];
  snprintf(s, sizeof s, "%s rbps=2097152\n", D);
  wr("a/b/io.max", s);
  timed("read 4 MiB, rbps 2 MiB/s (ms)", run("a/b", 'r'), 1.5, 3.2);
  timed("write 4 MiB and fsync, rbps 2 MiB/s (ms)", run("a/b", 'w'), 0, 1.4);
  snprintf(s, sizeof s, "%s rbps=max wbps=2097152\n", D);
  wr("a/b/io.max", s);
  timed("write 4 MiB and fsync, wbps 2 MiB/s (ms)", run("a/b", 'w'), 1.5, 3.2);
  timed("read 4 MiB, wbps 2 MiB/s (ms)", run("a/b", 'r'), 0, 1.4);
  snprintf(s, sizeof s, "%s wbps=max\n", D);
  wr("a/b/io.max", s);
  // 親の上限も子に効く
  snprintf(s, sizeof s, "%s rbps=2097152\n", D);
  wr("a/io.max", s);
  timed("read 4 MiB in a/b, a's rbps 2 MiB/s (ms)", run("a/b", 'r'), 1.5, 3.2);
  timed("read 4 MiB in a/c, a's rbps 2 MiB/s (ms)", run("a/c", 'r'), 1.5, 3.2);
  snprintf(s, sizeof s, "%s rbps=max\n", D);
  wr("a/io.max", s);
  cat("a/io.max");
  cat("a/b/io.max");
}

int main(int argc, char **argv) {
  const char *dir = argc > 1 ? argv[1] : "/tmp";
  snprintf(F, sizeof F, "%s/.iocg", dir);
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
  if (mount("cgroup2", M, "cgroup2", 0, 0) && errno != EBUSY) {
    printf("mount cgroup2: %s\n", strerror(errno));
    return 1;
  }
  wr("cgroup.subtree_control", "+io +memory");
  mk("a");
  wr("a/cgroup.subtree_control", "+io +memory");
  mk("a/b");
  mk("a/c");
  sec_stat();
  sec_max();
  sec_throttle();
  // ファイルとキャッシュを先に消す (charge したページがなくなってから rmdir: 消えかけの cgroup を残さない。同じ VM で
  // 次に動くテストのために)
  unlink(F);
  wr_raw("/proc/sys/vm/drop_caches", "3", 1);
  rm("a/b");
  rm("a/c");
  rm("a");
  wr_raw(path("cgroup.subtree_control"), "-io -memory", 11);
  printf("iocg: %d bad\n", bad);
  return bad;
}
