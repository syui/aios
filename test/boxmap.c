// memory.max の中で、それより大きいファイルを写して読めるか (Linux は、写しているファイルのページも捨てて、また読む)。
//   穴      すかすかのファイルを写して読む。穴の 0 のページも入れもののもので、捨てられる。前の aios は数えず、捨てもしなかったので、
//           16 MiB の箱が何百 MiB も持て、箱の外なら、機械のメモリを使いきって殺された
//   無名    写したファイルで上限まできてから、無名のページを触る。前は、捨てられるものがあるのに OOM で殺された
//   ./boxmap [DIR]   (root で。DIR は ext4 の上)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define MiB (1L << 20)
#define N (128 * MiB)
static const char *cg = "/tmp/boxmap.cg";

static int put(const char *d, const char *f, const char *v) {
  char p[256];
  snprintf(p, sizeof p, "%s/%s", d, f);
  int fd = open(p, O_WRONLY), r = fd < 0 || write(fd, v, strlen(v)) < 0 ? -errno : 0;
  if (fd >= 0) close(fd);
  return r;
}
static double num(const char *path, const char *key) {
  char l[100];
  double v = -1;
  FILE *f = fopen(path, "r");
  while (f && v < 0 && fgets(l, sizeof l, f)) if (!strncmp(l, key, strlen(key))) v = atof(l + strlen(key));
  if (f) fclose(f);
  return v;
}

int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IOLBF, 0);
  if (geteuid()) { printf("ok   needs root\n"); return 0; }
  static const struct { const char *what; int flags, prot, hole, anon; } t[] = {
      {"a hole, MAP_SHARED", MAP_SHARED, PROT_READ, 1, 0},
      {"a hole, MAP_PRIVATE", MAP_PRIVATE, PROT_READ, 1, 0},
      {"a hole, MAP_SHARED and writable, only read", MAP_SHARED, PROT_READ | PROT_WRITE, 1, 0},
      {"a file, MAP_SHARED, with 8 MiB of anonymous memory", MAP_SHARED, PROT_READ, 0, 1},
      {"a file, MAP_PRIVATE, with 8 MiB of anonymous memory", MAP_PRIVATE, PROT_READ, 0, 1},
      {"a hole, MAP_SHARED, with 8 MiB of anonymous memory", MAP_SHARED, PROT_READ, 1, 1}};
  char name[2][256], box[100], peak[120];
  int fd[2], bad = 0;
  for (int i = 0; i < 2; i++) {
    snprintf(name[i], sizeof name[i], "%s/boxmap.%d", argc > 1 ? argv[1] : ".", i);
    if ((fd[i] = open(name[i], O_RDWR | O_CREAT | O_TRUNC, 0600)) < 0) { perror(name[i]); return 1; }
  }
  char *b = malloc(MiB);
  memset(b, 'x', MiB);
  for (long i = 0; i < N; i += MiB) if (write(fd[0], b, MiB) != MiB) { perror("write"); return 1; }
  ftruncate(fd[1], N), fsync(fd[0]);
  mkdir(cg, 0755), snprintf(box, sizeof box, "%s/box", cg), snprintf(peak, sizeof peak, "%s/memory.peak", box);
  if (mount("cgroup2", cg, "cgroup2", 0, 0)) { perror("cgroup2"); return 1; }
  put(cg, "cgroup.subtree_control", "+memory");
  double *used = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  for (unsigned k = 0; k < sizeof t / sizeof *t; k++) {
    posix_fadvise(fd[0], 0, 0, POSIX_FADV_DONTNEED);
    mkdir(box, 0755);
    int r = put(box, "memory.max", "16M"), st;
    put(box, "memory.swap.max", "0");
    double had = num("/proc/meminfo", "MemFree:");
    pid_t c = fork();
    if (!c) {
      long wrong = 0;
      if (put(box, "cgroup.procs", "0")) _exit(9);
      char *m = mmap(0, N, t[k].prot, t[k].flags, fd[t[k].hole], 0), *a = mmap(0, 8 * MiB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
      for (long i = 0; i < N; i += 4096) {
        wrong += m[i] != (t[k].hole ? 0 : 'x');
        if (t[k].anon && i % (N / 2048) == 0) a[i / (N / 2048) * 4096] = 1;
      }
      *used = (had - num("/proc/meminfo", "MemFree:")) / 1024;
      _exit(wrong != 0);
    }
    waitpid(c, &st, 0);
    double p = num(peak, "") / MiB;
    int ok = !r && !st && p < 24 && *used < 64;
    printf("%s %s: 128 MiB in a 16 MiB box, memory.peak %.1f MiB, really %.0f MiB (status %#x)\n", ok ? "ok  " : "FAIL", t[k].what, p, *used, st);
    bad += !ok, *used = 0;
    for (int i = 0; i < 100 && rmdir(box); i++) usleep(20000);
  }
  unlink(name[0]), unlink(name[1]), umount(cg), rmdir(cg);
  printf("%d failed\n", bad);
  return bad != 0;
}
