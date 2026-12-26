// 1 回のシステムコールがたくさん扱うときも、cgroup の memory.max を守るか (Linux は 1 ページ足すたびに見る)。前の aios は、払うのが
// ユーザーへ戻る前だけだったので、memory.max 16 MiB の箱が、64 MiB の write 1 回で 80 MiB、sendfile 1 回で 130 MiB まで持てた。
//   ./memcgcall [DIR]   (root で。DIR は ext4 の上)
// 64 MiB を 1 回で扱って、memory.peak が 24 MiB より下。捨てられないもの (tmpfs、mlock) は OOM で殺される
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define MiB (1L << 20)
#define N (64 * MiB)
static const char *cg = "/tmp/memcgcall.cg";

static int put(const char *d, const char *f, const char *v) {
  char p[256];
  snprintf(p, sizeof p, "%s/%s", d, f);
  int fd = open(p, O_WRONLY), r = fd < 0 || write(fd, v, strlen(v)) < 0 ? -errno : 0;
  if (fd >= 0) close(fd);
  return r;
}
static double peak(const char *d) {
  char p[256], v[32] = "";
  snprintf(p, sizeof p, "%s/memory.peak", d);
  int fd = open(p, O_RDONLY);
  if (read(fd, v, sizeof v - 1) < 0) *v = 0;
  close(fd);
  return atof(v) / MiB;
}

int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IOLBF, 0);
  if (geteuid()) { printf("ok   needs root\n"); return 0; }
  char src[256], dst[256], box[100];
  snprintf(src, sizeof src, "%s/memcgcall.src", argc > 1 ? argv[1] : "."), snprintf(dst, sizeof dst, "%s/memcgcall.dst", argc > 1 ? argv[1] : ".");
  snprintf(box, sizeof box, "%s/box", cg);
  mkdir(cg, 0755);
  if (mount("cgroup2", cg, "cgroup2", 0, 0)) { perror("cgroup2"); return 1; }
  put(cg, "cgroup.subtree_control", "+memory");
  char *b = mmap(0, N, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  memset(b, 'x', N);
  int s = open(src, O_RDWR | O_CREAT | O_TRUNC, 0600), bad = 0;
  if (write(s, b, N) != N) { perror(src); return 1; }
  fsync(s);
  static const struct { const char *what; int dies; } t[] = {{"read", 0}, {"write", 0}, {"sendfile", 0}, {"copy_file_range", 0}, {"fallocate", 0}, {"MAP_POPULATE", 0}, {"MADV_POPULATE_READ", 0}, {"write to a memfd", 1}, {"mlock", 1}};
  for (int k = 0; k < 9; k++) {
    int d = k == 7 ? syscall(SYS_memfd_create, "m", 0) : open(dst, O_RDWR | O_CREAT | O_TRUNC, 0600);
    posix_fadvise(s, 0, 0, POSIX_FADV_DONTNEED);
    mkdir(box, 0755);
    int r = put(box, "memory.max", "16M"), st;
    put(box, "memory.swap.max", "0");
    pid_t c = fork();
    if (!c) {
      long n = 0;
      off_t o = 0, o2 = 0;
      if (put(box, "cgroup.procs", "0")) _exit(9);
      if (k == 0) n = pread(s, b, N, 0);
      if (k == 1 || k == 7) n = write(d, b, N);
      if (k == 2) n = sendfile(d, s, &o, N);
      if (k == 3) n = copy_file_range(s, &o, d, &o2, N, 0);
      if (k == 4) n = posix_fallocate(d, 0, N) ? 0 : N;
      if (k == 5) n = mmap(0, N, PROT_READ, MAP_SHARED | MAP_POPULATE, s, 0) == MAP_FAILED ? 0 : N;
      if (k == 6) n = madvise(mmap(0, N, PROT_READ, MAP_SHARED, s, 0), N, 22) ? 0 : N;
      if (k == 8) n = mlock(mmap(0, N, PROT_READ, MAP_PRIVATE, s, 0), N) ? 0 : N;
      _exit(n != N);
    }
    waitpid(c, &st, 0);
    double p = peak(box);
    int ok = !r && p < 24 && (t[k].dies ? st && (!WIFSIGNALED(st) || WTERMSIG(st) == SIGKILL) : !st);
    printf("%s %s: 64 MiB in one call, memory.peak %.1f MiB (status %#x)\n", ok ? "ok  " : "FAIL", t[k].what, p, st);
    bad += !ok;
    close(d), unlink(dst);
    for (int i = 0; i < 100 && rmdir(box); i++) usleep(20000);
  }
  unlink(src), umount(cg), rmdir(cg);
  printf("%d failed\n", bad);
  return bad != 0;
}
