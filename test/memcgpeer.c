// memory の上限に当たりつづける入れものが 1 つあっても、ほかのものは止まらない (Linux は入れものごとの LRU だけを見て回収し、
// あいまに cond_resched する)。前の aios は、回収のたびに機械ぜんぶのキャッシュをめぐり、大きなロックを持ったまま、キャッシュが
// 大きいほど長く (実際に 7 秒) 全部の CPU を止めた。
//   キャッシュを 192 MiB ためてから、memory.high 4 MiB、memory.max 8 MiB の入れものの中で 16 MiB を書き、32 MiB のファイルを読んで
//   写すのをくりかえす。
//   そのあいだ、外で 10 ms ずつ眠るものがいちばん長く待った時間が 0.5 秒より短いこと
//   memcgpeer [ファイルを置くところ [秒]]
// root で動かす (test/ldiff.sh --root memcgpeer @home)。しくじれば 1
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
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MIB (1 << 20)
static const char *M = "/tmp/cgpeer";
static char buf[MIB];

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static int put(const char *name, const char *s) {
  char p[128];
  snprintf(p, sizeof p, "%s/%s", M, name);
  int fd = open(p, O_WRONLY);
  if (fd < 0) return -errno;
  int r = write(fd, s, strlen(s)) < 0 ? -errno : 0;
  close(fd);
  return r;
}

static void need(const char *what, int r) {
  if (r < 0) {
    printf("%s: %s\n", what, strerror(-r));
    exit(2);
  }
}

static void fill(const char *f, int mib) {
  int fd = open(f, O_RDWR | O_CREAT | O_TRUNC, 0600);
  need(f, fd < 0 ? -errno : 0);
  for (int i = 0; i < mib; i++) {
    memset(buf, i, sizeof buf);
    if (write(fd, buf, sizeof buf) != sizeof buf) need("write", -errno);
  }
  fsync(fd);
  close(fd);
}

static void inside(double until) {
  need("cgroup.procs", put("g/cgroup.procs", "0"));
  int fd = open("peer.small", O_RDONLY);
  int w = open("peer.new", O_RDWR | O_CREAT, 0600);
  while (now() < until) {
    // 書き出すまで捨てられないページで上限をこえると、回収しても空かず、何度もやりなおす
    for (off_t o = 0; o < 16 * MIB; o += sizeof buf) (void)!pwrite(w, buf, sizeof buf, o);
    for (off_t o = 0; o < 32 * MIB; o += sizeof buf) (void)!pread(fd, buf, sizeof buf, o);
    volatile char *m = mmap(0, 32 * MIB, PROT_READ, MAP_SHARED, fd, 0);
    if (m == MAP_FAILED) _exit(3);
    for (int o = 0; o < 32 * MIB; o += 4096) (void)m[o];
    munmap((void *)m, 32 * MIB);
  }
  _exit(0);
}

int main(int argc, char **argv) {
  double secs = argc > 2 ? atof(argv[2]) : 4;
  if (getuid() != 0) {
    puts("run as root (test/ldiff.sh --root memcgpeer @home)");
    return 2;
  }
  if (argc > 1) need(argv[1], chdir(argv[1]) ? -errno : 0);
  fill("peer.big", 192);
  fill("peer.small", 32);
  int fd = open("peer.big", O_RDONLY);
  while (read(fd, buf, sizeof buf) > 0) {}
  // 読んで列に入れなおす (入れもののもの) ように、小さいほうは捨てておく
  int sm = open("peer.small", O_RDONLY);
  posix_fadvise(sm, 0, 0, POSIX_FADV_DONTNEED);
  mkdir(M, 0755);
  need("mount cgroup2", mount("none", M, "cgroup2", 0, 0) ? -errno : 0);
  need("+memory", put("cgroup.subtree_control", "+memory"));
  char g[64];
  snprintf(g, sizeof g, "%s/g", M);
  need("mkdir", mkdir(g, 0755) ? -errno : 0);
  need("memory.high", put("g/memory.high", "4M"));
  need("memory.max", put("g/memory.max", "8M"));
  double end = now() + secs, last = now(), worst = 0;
  pid_t p = fork();
  if (p == 0) inside(end);
  while (last < end) {
    struct timespec t = {0, 10000000};
    nanosleep(&t, 0);
    double n = now();
    if (n - last > worst) worst = n - last;
    last = n;
  }
  kill(p, SIGKILL);
  int st;
  waitpid(p, &st, 0);
  if (WIFEXITED(st) && WEXITSTATUS(st)) printf("inside: exit %d\n", WEXITSTATUS(st));
  if (argc > 2) printf("worst %.3f s\n", worst);
  for (int i = 0; i < 200 && rmdir(g); i++) usleep(10000);
  umount(M);
  rmdir(M);
  unlink("peer.big");
  unlink("peer.small");
  unlink("peer.new");
  int ok = worst < 0.5 && !(WIFEXITED(st) && WEXITSTATUS(st));
  printf("the others keep running: %s\n", ok ? "yes" : "NO");
  printf("memcgpeer: %d failed\n", !ok);
  return !ok;
}
