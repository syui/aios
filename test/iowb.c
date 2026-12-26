// ふつうの write (fsync なし) も、書いた cgroup の io.stat に数え、io.max の wbps で止まるか (Linux の cgroup writeback)。
//
//   ./iowb [DIR]   (root で。DIR は ext4 の上)
// ディスクへ書くのは書き出しのスレッドなので、前の aios は根に数えた: 上限のある箱も、fsync をしなければ、いくらでも速く書けた。
//   1  上限なし: 16 MiB 書いて (箱の中)、外から sync すると、箱の io.stat の wbytes に 16 MiB。2 重には数えない
//   2  wbps 8 MiB/s で 24 MiB 書いて外から sync: 2 秒より長くかかる (Linux は書き出しを、aios は書く人を待たせる)
//   3  そのあいだ、箱の外の人の 4 KiB の write は待たない
//   4  箱の中で fsync しても、数えるのは 1 度 (wbytes は 1.5 倍より下)
//   5  おなじところの書きなおし (大きなロックなしの pwrite) も、MAP_SHARED の写しに書いたものも数え、写しに書く人も待たせる
//   6  memory.max 16 MiB と rbps 32 MiB/s の箱が readahead(2) で 64 MiB を頼んでも、持つのは 16 MiB ほどまで。みな読めば、その速さで
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MiB (1 << 20)
static const char *cg = "/tmp/iowb.cg";
static char dir[200], box[64], disk[32];
static int bad;

static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }
static void ck(int ok, const char *what, double v) { printf("%s %s (%.2f)\n", ok ? "ok  " : "FAIL", what, v); bad += !ok; }
static int put(const char *d, const char *f, const char *v) {
  char p[256];
  snprintf(p, sizeof p, "%s/%s", d, f);
  int fd = open(p, O_WRONLY), r = fd < 0 || write(fd, v, strlen(v)) < 0 ? -errno : 0;
  if (fd >= 0) close(fd);
  return r;
}
// 箱の io.stat の key
static double stat_of(const char *key) {
  char p[256], b[4096], k[32];
  snprintf(p, sizeof p, "%s/io.stat", box), snprintf(k, sizeof k, " %s=", key);
  int fd = open(p, O_RDONLY);
  ssize_t n = read(fd, b, sizeof b - 1);
  close(fd);
  b[n < 0 ? 0 : n] = 0;
  char *l = strstr(b, disk), *v = l ? strstr(l, k) : 0;
  return v ? atof(v + strlen(k)) : 0;
}
static void wr(const char *name, int mib, int sync, int again) {
  if (again < 0) { // 写しに書く
    char q[256];
    snprintf(q, sizeof q, "%s/%s", dir, name);
    int fd = open(q, O_RDWR);
    char *m = mmap(0, (size_t)mib * MiB, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (m == MAP_FAILED) _exit(3);
    for (size_t i = 0; i < (size_t)mib * MiB; i += 4096) m[i]++;
    return;
  }
  static char buf[MiB];
  char p[256];
  memset(buf, 'x', sizeof buf);
  snprintf(p, sizeof p, "%s/%s", dir, name);
  int fd = open(p, O_RDWR | O_CREAT, 0644);
  for (int r = 0; r <= again; r++)
    for (int i = 0; i < mib * 16; i++)
      if (pwrite(fd, buf, 65536, (off_t)i * 65536) != 65536) _exit(1);
  if (sync && fsync(fd)) _exit(2);
  close(fd);
}
// 箱の中で f(...) をして、外から sync。かかった秒
static double run(const char *name, int mib, int fs, int again) {
  double t = now();
  pid_t c = fork();
  if (!c) {
    if (put(box, "cgroup.procs", "0")) _exit(9);
    wr(name, mib, fs, again);
    _exit(0);
  }
  int st;
  waitpid(c, &st, 0);
  if (st) printf("     child status %#x\n", st);
  sync();
  return now() - t;
}

int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IOLBF, 0);
  if (geteuid()) { printf("ok   needs root\n"); return 0; }
  // ディスクの上のところ (tmpfs などは major が 0)
  const char *at[] = {argc > 1 ? argv[1] : ".", "/var/tmp", "/home", "/"};
  struct stat s;
  for (int i = 0; i < 4; i++) {
    snprintf(dir, sizeof dir, "%s/iowb.d", at[i]);
    if (!stat(at[i], &s) && major(s.st_dev)) break;
  }
  mkdir(dir, 0755), mkdir(cg, 0755);
  if (mount("cgroup2", cg, "cgroup2", 0, 0)) { perror("cgroup2"); return 1; }
  // 区画なら、そのディスク
  char p[128], b[32] = "";
  unsigned ma = major(s.st_dev), mi = minor(s.st_dev);
  snprintf(p, sizeof p, "/sys/dev/block/%u:%u/partition", ma, mi);
  if (!access(p, F_OK)) {
    snprintf(p, sizeof p, "/sys/dev/block/%u:%u/../dev", ma, mi);
    int fd = open(p, O_RDONLY);
    if (fd >= 0 && read(fd, b, sizeof b - 1) > 0) sscanf(b, "%u:%u", &ma, &mi);
  }
  snprintf(disk, sizeof disk, "%u:%u", ma, mi);
  put(cg, "cgroup.subtree_control", "+io +memory");
  snprintf(box, sizeof box, "%s/iowb", cg);
  if (mkdir(box, 0755) && errno != EEXIST) { perror(box); return 1; }

  run("a", 16, 0, 0);
  double w = stat_of("wbytes") / MiB;
  ck(w >= 15.9 && w < 24, "a plain write counts for its cgroup (MiB)", w);
  double io = stat_of("wios");
  ck(io >= 1 && io < 4096, "  and its requests", io);

  double w0 = w;
  run("b", 16, 1, 0);
  w = stat_of("wbytes") / MiB - w0;
  ck(w >= 15.9 && w < 24, "with an fsync, once (MiB)", w);

  w0 = stat_of("wbytes") / MiB;
  run("a", 8, 0, 3);
  w = stat_of("wbytes") / MiB - w0;
  ck(w >= 7.9 && w <= 33, "written over (MiB)", w);

  run("a", 16, 0, 0);
  w0 = stat_of("wbytes") / MiB;
  run("a", 16, 0, -1);
  w = stat_of("wbytes") / MiB - w0;
  ck(w >= 15.9 && w < 24, "written through a shared mapping (MiB)", w);

  char lim[64];
  snprintf(lim, sizeof lim, "%s wbps=%d", disk, 8 * MiB);
  int r = put(box, "io.max", lim);
  ck(!r, "io.max", r);
  double *worst = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  pid_t other = fork();
  if (!other) {
    char q[256], x[4096] = "";
    snprintf(q, sizeof q, "%s/other", dir);
    int fd = open(q, O_RDWR | O_CREAT, 0644);
    for (int i = 0;; i++) {
      double t = now();
      if (pwrite(fd, x, sizeof x, (off_t)(i % 256) * 4096) < 0) _exit(1);
      if (now() - t > *worst) *worst = now() - t;
      usleep(2000);
    }
  }
  double t = run("c", 24, 0, 0);
  kill(other, SIGKILL), waitpid(other, 0, 0);
  ck(t >= 2 && t < 20, "24 MiB at 8 MiB/s takes (s)", t);
  printf("     another cgroup's 4 KiB write took %.1f ms at most\n", *worst * 1000);
  ck(*worst < 1, "  and nobody else waits", *worst);

  w0 = stat_of("wbytes") / MiB;
  t = run("c", 24, 0, -1);
  w = stat_of("wbytes") / MiB - w0;
  ck(w >= 23.9 && w < 32, "24 MiB through a mapping (MiB)", w);
  ck(t >= 2 && t < 20, "24 MiB through a mapping takes (s)", t);

  // 先読みは、上限を見ずに読めた (1 つのシステムコールで、払うのはさいご)
  snprintf(lim, sizeof lim, "%s wbps=max rbps=%d", disk, 32 * MiB);
  put(box, "io.max", lim);
  wr("d", 64, 1, 0);
  snprintf(p, sizeof p, "%s/d", dir);
  int fd = open(p, O_RDONLY);
  posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
  char box2[80];
  snprintf(box2, sizeof box2, "%s/ahead", cg), mkdir(box2, 0755);
  put(box2, "memory.max", "16M"), put(box2, "io.max", lim);
  t = now();
  if (!(other = fork())) {
    static char x[MiB];
    if (put(box2, "cgroup.procs", "0")) _exit(9);
    if (readahead(fd, 0, 64 * MiB)) _exit(8);
    while ((r = read(fd, x, sizeof x)) > 0);
    _exit(r < 0);
  }
  waitpid(other, &r, 0), close(fd), t = now() - t;
  char q[128], v[32] = "";
  snprintf(q, sizeof q, "%s/memory.peak", box2);
  fd = open(q, O_RDONLY);
  if (read(fd, v, sizeof v - 1) < 0) *v = 0;
  close(fd);
  w = atof(v) / MiB;
  ck(!r && w > 1 && w < 18, "readahead(2) of 64 MiB in 16 MiB of memory.max: memory.peak (MiB)", w);
  ck(t >= 1.5 && t < 20, "  and reading it all at 32 MiB/s takes (s)", t);
  rmdir(box2);

  sync();
  rmdir(box);
  umount(cg), rmdir(cg);
  char cmd[300];
  snprintf(cmd, sizeof cmd, "rm -rf %s", dir);
  const char *n[] = {"a", "b", "c", "other", "d"};
  for (int i = 0; i < 5; i++) snprintf(p, sizeof p, "%s/%s", dir, n[i]), unlink(p);
  rmdir(dir);
  printf("%d failed\n", bad);
  return bad != 0;
}
