// 1 つの開いたファイルを、長くかかる呼び出しのあいだに、ほかのスレッドも使う (Linux ではみな、そのまま動く)。前の aios は、
// memory.reclaim と memory.high の write と、pidfd の name_to_handle_at が、開いたファイルを借りたまま眠ったので、そのあいだの
// fcntl や lseek で、カーネルごと止まった。見張り (inotify) がいるときの read と write も: 知らせるのに親のディレクトリを
// たどり、覚えていなければ、開いたファイルを借りたままディスクを読んだ
//   ./sharedfd [DIR]   (root で。DIR は ext4 の上)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define MiB (1L << 20)
#define N (64 * MiB)
static const char *cg = "/tmp/sharedfd.cg";
static atomic_int fd, stop;
static atomic_long used;
static int bad;

static void check(const char *what, int ok, long got) {
  printf("  %s %s (%ld)\n", ok ? "ok  " : "FAIL", what, got);
  bad += !ok;
}
static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

// 同じ開いたファイルを、ずっと使う
static void *user(void *a) {
  while (!stop) {
    int f = fd, fl = fcntl(f, F_GETFL);
    struct stat st;
    if (fl >= 0 && !fcntl(f, F_SETFL, fl ^ O_NONBLOCK) && !fstat(f, &st)) used++;
    if (a) lseek(f, 0, SEEK_CUR);
  }
  return 0;
}

static void put(const char *p, const char *v) {
  int f = open(p, O_WRONLY);
  if (f < 0 || write(f, v, strlen(v)) < 0) perror(p);
  close(f);
}

// 見張りのある木の深いところのファイルを読み書きする。ディスクの覚えも、たどったパスの覚えも、毎回捨てる
static void watched(const char *dir) {
  char d[400], from[300], to[300], b[100] = {0}, ev[8192];
  snprintf(d, sizeof d, "%s/sharedfd.d", dir), mkdir(d, 0755);
  for (int i = 0; i < 6; i++) snprintf(d + strlen(d), sizeof d - strlen(d), "/d%d", i), mkdir(d, 0755);
  int n = inotify_init1(IN_NONBLOCK), w = inotify_add_watch(n, d, IN_MODIFY | IN_ACCESS);
  snprintf(from, sizeof from, "%s/sharedfd.d/x", dir), snprintf(to, sizeof to, "%s/sharedfd.d/y", dir), mkdir(from, 0755);
  strcat(d, "/f");
  fd = open(d, O_RDWR | O_CREAT | O_TRUNC, 0600), stop = 0, used = 0;
  if (n < 0 || w < 0 || fd < 0 || pwrite(fd, b, sizeof b, 0) != sizeof b || fsync(fd)) perror(d), bad++;
  pthread_t th[2];
  for (int i = 0; i < 2; i++) pthread_create(&th[i], 0, user, 0);
  long good = 0, all = 0, told = 0;
  for (double t0 = now(); now() - t0 < 4; all++) {
    rename(all & 1 ? to : from, all & 1 ? from : to), sync(), put("/proc/sys/vm/drop_caches", "3");
    good += lseek(fd, 0, SEEK_SET) == 0 && (all & 2 ? read(fd, b, 10) : write(fd, b, 10)) == 10 && lseek(fd, 0, SEEK_CUR) == 10;
    for (ssize_t g; (g = read(n, ev, sizeof ev)) > 0;)
      for (char *q = ev; q < ev + g; q += sizeof(struct inotify_event) + ((struct inotify_event *)q)->len) told += !strcmp(((struct inotify_event *)q)->name, "f");
  }
  stop = 1;
  for (int i = 0; i < 2; i++) pthread_join(th[i], 0);
  check("a watched file is read and written with nothing cached", good == all && all > 0 && used > 0, all);
  check("  and every one is told", told >= all, told);
  close(fd), close(n), unlink(d);
  for (int i = 0; i < 7; i++) *strrchr(d, '/') = 0, rmdir(d);
  rmdir(from), rmdir(to), *strrchr(from, '/') = 0, rmdir(from);
}

int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IOLBF, 0);
  if (geteuid()) { printf("ok   needs root\n"); return 0; }
  char src[256], box[100], p[256];
  snprintf(src, sizeof src, "%s/sharedfd.src", argc > 1 ? argv[1] : "."), snprintf(box, sizeof box, "%s/box", cg);
  mkdir(cg, 0755);
  if (mount("cgroup2", cg, "cgroup2", 0, 0)) { perror("cgroup2"); return 1; }
  snprintf(p, sizeof p, "%s/cgroup.subtree_control", cg);
  int c = open(p, O_WRONLY);
  if (write(c, "+memory", 7) != 7) perror("+memory");
  close(c), mkdir(box, 0755);
  snprintf(p, sizeof p, "%s/cgroup.procs", box);
  c = open(p, O_WRONLY);
  if (write(c, "0", 1) != 1) { perror(p); return 1; }
  close(c);
  char *b = mmap(0, N, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  int s = open(src, O_RDWR | O_CREAT | O_TRUNC, 0600);
  if (write(s, b, N) != N || fsync(s)) { perror(src); return 1; }

  static const struct { const char *f, *v; } t[] = {{"memory.reclaim", "60M"}, {"memory.high", "8M"}};
  for (int k = 0; k < 2; k++) {
    pthread_t th[2];
    snprintf(p, sizeof p, "%s/%s", box, t[k].f);
    fd = open(p, O_RDWR), stop = 0, used = 0;
    if (fd < 0) { perror(p); return 1; }
    for (int i = 0; i < 2; i++) pthread_create(&th[i], 0, user, &th);
    long done = 0;
    for (double t0 = now(); now() - t0 < 2;) {
      if (pread(s, b, N, 0) != N) break;
      // 足りなければ EAGAIN (memory.reclaim)
      done += write(fd, t[k].v, 3 - k) > 0 || errno == EAGAIN;
      if (k && write(fd, "max", 3) != 3) break;
    }
    stop = 1;
    for (int i = 0; i < 2; i++) pthread_join(th[i], 0);
    snprintf(p, sizeof p, "%s: the same open file is used while it is written", t[k].f);
    check(p, done > 0 && used > 0, used);
    // 書いたあとに読むと、いまの値 (memory.reclaim は読めない)
    char v[32] = "";
    if (k) check("  and it reads back", pread(fd, v, 31, 0) == 4 && !strcmp(v, "max\n"), strlen(v));
    close(fd);
  }

  watched(argc > 1 ? argv[1] : ".");

  // ハンドルの入れ物が、まだディスクにあるページ
  pthread_t th;
  fd = syscall(SYS_pidfd_open, getpid(), 0), stop = 0, used = 0;
  pthread_create(&th, 0, user, 0);
  long good = 0, all = 0;
  for (double t0 = now(); now() - t0 < 2; all++) {
    posix_fadvise(s, 0, 0, POSIX_FADV_DONTNEED);
    char *m = mmap(0, N, PROT_READ | PROT_WRITE, MAP_PRIVATE, s, 0), *q = m + all * 37 % 1000 * 65536 % N;
    int mid;
    // ディスクの中身は 0 なので、はじめは入れ物が小さい
    struct file_handle *h = (void *)q;
    int r = name_to_handle_at(fd, "", h, &mid, AT_EMPTY_PATH), e = errno;
    good += r == -1 && e == EOVERFLOW && h->handle_bytes == 8 && !name_to_handle_at(fd, "", h, (void *)(m + (q - m + N / 2) % N), AT_EMPTY_PATH);
    munmap(m, N);
  }
  stop = 1, pthread_join(th, 0);
  check("a pidfd's handle, into pages still on the disk", good == all && all > 0 && used > 0, all);
  close(fd);

  snprintf(p, sizeof p, "%s/cgroup.procs", cg);
  c = open(p, O_WRONLY);
  if (write(c, "0", 1) != 1) perror(p);
  close(c), unlink(src);
  for (int i = 0; i < 100 && rmdir(box); i++) usleep(20000);
  umount(cg), rmdir(cg);
  printf("  sharedfd: %d failed\n", bad);
  return bad != 0;
}
