// cgroup v2 の io controller の重み、レイテンシ、優先度のファイル (Linux の block/blk-iocost.c、blk-iolatency.c、
// blk-ioprio.c: BLK_CGROUP_IOCOST、BLK_CGROUP_IOLATENCY、BLK_CGROUP_IOPRIO) が Linux と同じか。ディスクは引数の
// ディレクトリ (ext4) のもの (区画ならその親のディスク):
//   files     根と子の io.* のファイル (io.weight と io.latency は子だけ、io.cost.qos と io.cost.model は根だけ、
//             io.prio.class はどちらにも)
//   weight    io.weight: "default 100"、"default N" か "N" で既定を (1..10000)、"MAJ:MIN N" でディスクごとに
//             ("MAJ:MIN default" で消す)。ディスクごとのものは io.cost.qos か io.cost.model を書く前は EOPNOTSUPP
//   qos       根の io.cost.qos: はじめは空、書くとディスクの行ができる (enable、ctrl、rpct、rlat、wpct、wlat、min、max)。
//             まちがった書きかたの errno。enable=1 の io.stat の cost.vrate と cost.usage
//   model     根の io.cost.model (ctrl、model=linear、rbps、rseqiops、rrandiops、wbps、wseqiops、wrandiops、flushiops)
//   latency   io.latency: はじめは空、"MAJ:MIN target=US" (max で消す)
//   prio      io.prio.class: no-change、promote-to-rt、restrict-to-be、idle、none-to-rt (ほかは EINVAL)
// root で動かす (test/ldiff.sh --root iocost @home)。終わりの番号は思ったものでなかった数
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
#include <unistd.h>

static const char *M = "/tmp/cgiocost";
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
  case EOPNOTSUPP: return "EOPNOTSUPP";
  case EIO: return "EIO";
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

// s のディスクの番号を DISK に、改行を | にする
static void shown(const char *s, char *out, size_t sz) {
  size_t o = 0;
  for (const char *c = s; *c && o < sz - 8;) {
    if (*D && !strncmp(c, D, strlen(D))) {
      o += snprintf(out + o, sz - o, "DISK");
      c += strlen(D);
    } else {
      out[o++] = *c == '\n' ? '|' : *c;
      c++;
    }
  }
  out[o] = 0;
}

// 書いて、どうなったかを出す (DISK はディスクの番号に)
static int wr(const char *rel, const char *s) {
  char real[512];
  size_t o = 0;
  for (const char *c = s; *c && o < sizeof real - 32;) {
    if (!strncmp(c, "DISK", 4)) {
      o += snprintf(real + o, sizeof real - o, "%s", D);
      c += 4;
    } else
      real[o++] = *c++;
  }
  real[o] = 0;
  int e = wr_raw(path(rel), real, strlen(real));
  char sh[512];
  shown(s, sh, sizeof sh);
  char h[600];
  snprintf(h, sizeof h, "write %s '%s'", rel, sh);
  printf("%-60s %s\n", h, en(e));
  return e;
}

static void want(const char *rel, const char *s, int e) {
  if (wr(rel, s) != e)
    bad++;
}

static void cat(const char *rel) {
  char out[4096];
  shown(rd(path(rel)), out, sizeof out);
  printf("%-60s %s\n", rel, *out ? out : "(empty)");
}

static void mk(const char *rel) {
  int e = mkdir(path(rel), 0755) ? errno : 0;
  char h[256];
  snprintf(h, sizeof h, "mkdir %s", rel);
  printf("%-60s %s\n", h, en(e));
}

static void rm(const char *rel) {
  int e = rmdir(path(rel)) ? errno : 0;
  char h[256];
  snprintf(h, sizeof h, "rmdir %s", rel);
  printf("%-60s %s\n", h, en(e));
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

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

// rel の io. で始まるファイル (名前の順)
static void files(const char *rel) {
  DIR *d = opendir(path(rel));
  char *n[64];
  int k = 0;
  struct dirent *e;
  while (d && k < 64 && (e = readdir(d)))
    if (!strncmp(e->d_name, "io.", 3))
      n[k++] = strdup(e->d_name);
  if (d)
    closedir(d);
  qsort(n, k, sizeof *n, cmp);
  char out[1024] = "";
  for (int i = 0; i < k; i++) {
    strcat(out, i ? " " : "");
    strcat(out, n[i]);
    free(n[i]);
  }
  printf("%-60s %s\n", *rel ? rel : "(root)", out);
}

// io.stat のディスクの行に key があるか
static void has(const char *rel, const char *key) {
  const char *s = rd(path(rel));
  size_t n = strlen(D);
  int found = 0;
  for (const char *l = s; *l;) {
    const char *nl = strchr(l, '\n');
    size_t len = nl ? (size_t)(nl - l) : strlen(l);
    if (!strncmp(l, D, n) && l[n] == ' ') {
      char line[1024], k[64];
      snprintf(line, sizeof line, "%.*s", (int)len, l);
      snprintf(k, sizeof k, " %s=", key);
      found = strstr(line, k) != NULL;
    }
    if (!nl)
      break;
    l = nl + 1;
  }
  char h[256];
  snprintf(h, sizeof h, "%s: %s", rel, key);
  printf("%-60s %s\n", h, found ? "yes" : "no");
}

static void sec_files(void) {
  puts("== files");
  files("");
  files("a");
  files("a/b");
}

static void sec_weight(void) {
  puts("== weight");
  cat("a/io.weight");
  want("a/io.weight", "default 200", 0);
  cat("a/io.weight");
  want("a/io.weight", "50", 0);
  cat("a/io.weight");
  want("a/io.weight", " 60\n", 0);
  cat("a/io.weight");
  want("a/io.weight", "default 70x", 0);
  cat("a/io.weight");
  want("a/io.weight", "1", 0);
  want("a/io.weight", "10000", 0);
  cat("a/io.weight");
  want("a/io.weight", "0", EINVAL);
  want("a/io.weight", "10001", EINVAL);
  want("a/io.weight", "default 0", EINVAL);
  want("a/io.weight", "-5", EINVAL);
  want("a/io.weight", "abc", EINVAL);
  want("a/io.weight", "default", EINVAL);
  want("a/io.weight", "\n", EINVAL);
  want("a/io.weight", "default 100", 0);
  cat("a/io.weight");
  cat("a/b/io.weight");
  // ディスクごとのものは、iocost をそのディスクで始める (io.cost.qos か io.cost.model を書く) まで EOPNOTSUPP
  want("a/io.weight", "DISK 300", EOPNOTSUPP);
  want("a/io.weight", "0:0 300", ENODEV);
  want("a/io.weight", "DISK", EINVAL);
  cat("a/io.weight");
}

static void sec_qos(void) {
  puts("== qos");
  cat("io.cost.qos");
  cat("io.cost.model");
  want("io.cost.qos", "0:0 enable=1", ENODEV);
  want("io.cost.qos", "DISK", EINVAL);
  cat("io.cost.qos");
  cat("io.cost.model");
  want("io.cost.qos", "DISK enable=1", 0);
  cat("io.cost.qos");
  has("io.stat", "cost.vrate");
  has("io.stat", "cost.usage");
  has("a/io.stat", "cost.vrate");
  want("io.cost.qos", "DISK rpct=95.5 rlat=5000", 0);
  cat("io.cost.qos");
  want("io.cost.qos", "DISK wpct=90 wlat=10000 min=50 max=150.25", 0);
  cat("io.cost.qos");
  want("io.cost.qos", "DISK min=0.5 max=20000", 0);
  cat("io.cost.qos");
  want("io.cost.qos", "DISK rpct=100.001", 0);
  cat("io.cost.qos");
  want("io.cost.qos", "DISK rpct=101", EINVAL);
  want("io.cost.qos", "DISK rpct=-1", EINVAL);
  want("io.cost.qos", "DISK rpct=abc", EINVAL);
  want("io.cost.qos", "DISK rlat=-1", EINVAL);
  want("io.cost.qos", "DISK rlat=abc", EINVAL);
  want("io.cost.qos", "DISK min=200 max=100", EINVAL);
  want("io.cost.qos", "DISK foo=1", EINVAL);
  want("io.cost.qos", "DISK ctrl=bogus", EINVAL);
  want("io.cost.qos", "DISK enable=x", EINVAL);
  want("io.cost.qos", "DISK enable", EINVAL);
  want("io.cost.qos", "DISK  enable=2\t ctrl=user\n", 0);
  cat("io.cost.qos");
  want("io.cost.qos", "DISK ctrl=auto", 0);
  cat("io.cost.qos");
  want("io.cost.qos", "DISK rlat=7000 ctrl=auto", 0);
  cat("io.cost.qos");
  want("io.cost.qos", "DISK ctrl=auto rlat=7000", 0);
  cat("io.cost.qos");
  want("io.cost.qos", "DISK ctrl=auto", 0);
  want("io.cost.qos", "DISK enable=0", 0);
  cat("io.cost.qos");
  has("io.stat", "cost.vrate");
}

static void sec_model(void) {
  puts("== model");
  cat("io.cost.model");
  want("io.cost.model", "DISK rbps=1000000 rseqiops=2000", 0);
  cat("io.cost.model");
  want("io.cost.model", "DISK model=linear wbps=3000000 wseqiops=4000 wrandiops=5000 rrandiops=6000 flushiops=7", 0);
  cat("io.cost.model");
  want("io.cost.model", "DISK model=quad", EINVAL);
  want("io.cost.model", "DISK ctrl=bogus", EINVAL);
  want("io.cost.model", "DISK rbps=-1", EINVAL);
  want("io.cost.model", "DISK rbps=x", EINVAL);
  want("io.cost.model", "DISK foo=1", EINVAL);
  want("io.cost.model", "DISK rbps", EINVAL);
  want("io.cost.model", "DISK ctrl=auto", 0);
  cat("io.cost.model");
}

static void sec_weight_disk(void) {
  puts("== weight per disk");
  want("a/io.weight", "DISK 300", 0);
  cat("a/io.weight");
  want("a/b/io.weight", "DISK 20", 0);
  cat("a/b/io.weight");
  want("a/io.weight", "DISK 0", EINVAL);
  want("a/io.weight", "DISK 10001", EINVAL);
  want("a/io.weight", "DISK abc", EINVAL);
  want("a/io.weight", "DISK  400", 0);
  cat("a/io.weight");
  want("a/io.weight", "DISK default", 0);
  cat("a/io.weight");
  want("a/io.weight", "DISK defaultx", 0);
  cat("a/io.weight");
  want("a/io.weight", "default 150", 0);
  cat("a/io.weight");
  cat("a/b/io.weight");
}

static void sec_latency(void) {
  puts("== latency");
  cat("a/io.latency");
  want("a/io.latency", "DISK target=1000", 0);
  cat("a/io.latency");
  want("a/b/io.latency", "DISK target=250", 0);
  cat("a/b/io.latency");
  want("a/io.latency", "DISK target=max", 0);
  cat("a/io.latency");
  want("a/io.latency", "DISK target=0", 0);
  cat("a/io.latency");
  want("a/io.latency", "DISK target=500 target=600", 0);
  cat("a/io.latency");
  want("a/io.latency", "DISK target=abc", EINVAL);
  want("a/io.latency", "DISK foo=1", EINVAL);
  want("a/io.latency", "DISK target", EINVAL);
  want("a/io.latency", "DISK", EINVAL);
  want("a/io.latency", "DISK  target=700", 0);
  want("a/io.latency", "0:0 target=1", ENODEV);
  want("a/io.latency", "target=1", EINVAL);
  cat("a/io.latency");
  want("a/io.latency", "DISK target=max", 0);
  want("a/b/io.latency", "DISK target=max", 0);
  cat("a/b/io.latency");
}

static void sec_prio(void) {
  puts("== prio");
  cat("io.prio.class");
  cat("a/io.prio.class");
  const char *v[] = {"promote-to-rt", "restrict-to-be", "idle", "none-to-rt", "no-change", "idle\n", "rt-to-be", "be", "", "\n", "IDLE", "idle ", "1"};
  for (unsigned i = 0; i < sizeof v / sizeof *v; i++) {
    wr("a/io.prio.class", v[i]);
    cat("a/io.prio.class");
  }
  want("a/io.prio.class", "no-change", 0);
  cat("a/b/io.prio.class");
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  const char *dir = argc > 1 ? argv[1] : "/tmp";
  struct stat sb;
  if (stat(dir, &sb)) {
    printf("stat %s: %s\n", dir, strerror(errno));
    return 1;
  }
  find_disk(sb.st_dev);
  printf("%-60s %s\n", "the directory's disk in /sys/block", *D ? "found" : "not found");
  if (!*D)
    return 1;
  mkdir(M, 0755);
  if (mount("cgroup2", M, "cgroup2", 0, 0) && errno != EBUSY) {
    printf("mount cgroup2: %s\n", strerror(errno));
    return 1;
  }
  want("cgroup.subtree_control", "+io", 0);
  mk("a");
  want("a/cgroup.subtree_control", "+io", 0);
  mk("a/b");
  sec_files();
  sec_weight();
  sec_qos();
  sec_model();
  sec_weight_disk();
  sec_latency();
  sec_prio();
  rm("a/b");
  rm("a");
  wr_raw(path("cgroup.subtree_control"), "-io", 3);
  umount(M);
  rmdir(M);
  printf("iocost: %d bad\n", bad);
  return bad;
}
