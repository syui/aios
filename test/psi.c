// 待ちの目もり (PSI: /proc/pressure と cgroup の *.pressure) が Linux (CONFIG_PSI=y) と同じか:
//   files     /proc/pressure の名前と許可、中身の形 (数は N に)、cgroup の根と子にあるファイル
//   cpu       CPU の数より多く回すと cpu の some が増え、機械ぜんたいの full は 0。1 つも待たなければ増えない
//   io        fsync をくりかえすと io の some と full が増える
//   memory    memory.max の小さい cgroup でファイルを読みつづけると、その cgroup と機械ぜんたいの memory が増え、ほかの cgroup は 0
//   write     しらせの書きかた: 数のまちがい、2 つめ (EBUSY)、CAP_SYS_RESOURCE のない人の窓、pwrite
//   poll      しらせのないとき、待ちが来たとき (POLLPRI は 1 度だけ、窓ごとに 1 度まで)、epoll
//   off       cgroup.pressure: 0 でファイルが消え、開いていた口は終わる。1 でもどる
//   rmdir     cgroup を消すと、待っていた poll が起きる
//   avg       待ちがつづくと avg10 が上がり、終わると下がる
// root で動かす (test/linux-vm.sh rootexec)。長さは幅で見て、合えば ok。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const char *M = "/tmp/psicg";
static int bad;

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static const char *en(int e) {
  return e == 0 ? "ok" : e == EBADF ? "EBADF" : e == EINVAL ? "EINVAL" : e == EBUSY ? "EBUSY" : e == ENODEV ? "ENODEV" : e == ENOENT ? "ENOENT" : e == ESPIPE ? "ESPIPE" : e == ERANGE ? "ERANGE" : e == EACCES ? "EACCES" : e == EPERM ? "EPERM" : strerror(e);
}

static int loud;

static void check(const char *what, int ok, const char *fmt, double a, double b) {
  printf("%-34s %s", what, ok ? "ok" : "BAD ");
  if (loud && ok)
    putchar(' ');
  if (loud || !ok)
    printf(fmt, a, b);
  bad += !ok;
  putchar('\n');
  fflush(stdout);
}

static char *path(const char *dir, const char *f) {
  static char b[64][256];
  static int k;
  k = (k + 1) % 64;
  snprintf(b[k], sizeof b[k], "%s/%s", dir, f);
  return b[k];
}

static int rd(const char *p, char *b, size_t n) {
  int fd = open(p, O_RDONLY);
  if (fd < 0)
    return -errno;
  ssize_t r = read(fd, b, n - 1);
  int e = errno;
  close(fd);
  b[r > 0 ? r : 0] = 0;
  return r < 0 ? -e : (int)r;
}

static int wr(const char *p, const char *s) {
  int fd = open(p, O_WRONLY);
  if (fd < 0)
    return errno;
  int r = write(fd, s, strlen(s)) < 0 ? errno : 0;
  close(fd);
  return r;
}

// p の some (full なら full) の行の total (秒)
static double total(const char *p, int full) {
  char b[512], *l;
  if (rd(p, b, sizeof b) <= 0 || !(l = strstr(b, full ? "full " : "some ")) || !(l = strstr(l, "total=")))
    return -1;
  return atof(l + 6) / 1e6;
}

// total を読んだときの値と、読む前とあとの時刻 (読む人も CPU を待つので、長さは幅で)
struct at {
  double v, t0, t1;
};

static struct at take(const char *p, int full) {
  struct at a;
  a.t0 = now();
  a.v = total(p, full);
  a.t1 = now();
  return a;
}

// a から b のあいだに増えた割合が lo から hi の間にありうるか。*r はおよその割合
static int grew(struct at a, struct at b, double lo, double hi, double *r) {
  double d = b.v - a.v;
  *r = d / (b.t1 - a.t1);
  return d >= lo * (b.t0 - a.t1) && d <= hi * (b.t1 - a.t0);
}

static double avg10(const char *p) {
  char b[512];
  if (rd(p, b, sizeof b) <= 0)
    return -1;
  return atof(strstr(b, "avg10=") + 6);
}

static void shape(const char *what, const char *p) {
  char b[512], o[512], *w = o;
  int n = rd(p, b, sizeof b);
  if (n < 0) {
    printf("%-34s %s\n", what, en(-n));
    return;
  }
  for (char *r = b; *r;) {
    if (*r >= '0' && *r <= '9' && r > b && (r[-1] == '=' || r[-1] == '.')) {
      int two = r[-1] == '.', k = 0;
      for (; *r >= '0' && *r <= '9'; r++, k++)
        ;
      *w++ = two && k != 2 ? '?' : 'N';
    } else
      *w++ = *r == '\n' ? '|' : *r, r++;
  }
  *w = 0;
  printf("%-34s %s\n", what, o);
}

static pid_t spin(double secs) {
  pid_t p = fork();
  if (p == 0) {
    for (double e = now() + secs; now() < e;)
      for (volatile int i = 0; i < 10000; i++)
        ;
    _exit(0);
  }
  return p;
}

static void reap(int n) {
  while (n-- > 0)
    wait(NULL);
}

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

static void ls(const char *what, const char *dir, const char *part) {
  char *v[128];
  int n = 0;
  DIR *d = opendir(dir);
  for (struct dirent *e; d && (e = readdir(d)) && n < 128;)
    if (e->d_name[0] != '.' && strstr(e->d_name, part) && !strstr(e->d_name, "irq"))
      v[n++] = strdup(e->d_name);
  if (d)
    closedir(d);
  qsort(v, n, sizeof *v, cmp);
  printf("%-34s", what);
  for (int i = 0; i < n; i++) {
    struct stat st = {0};
    stat(path(dir, v[i]), &st);
    printf(" %s:%o", v[i], st.st_mode & 07777);
  }
  putchar('\n');
}

static void files(void) {
  struct stat st = {0};
  stat("/proc/pressure", &st);
  printf("%-34s %o\n", "/proc/pressure", st.st_mode);
  ls("/proc/pressure/", "/proc/pressure", "");
  shape("cpu", "/proc/pressure/cpu");
  shape("io", "/proc/pressure/io");
  shape("memory", "/proc/pressure/memory");
  ls("cgroup root", M, "pressure");
  mkdir(path(M, "a"), 0755);
  ls("cgroup a", path(M, "a"), "pressure");
  shape("a/cpu.pressure", path(M, "a/cpu.pressure"));
  shape("a/io.pressure", path(M, "a/io.pressure"));
  shape("a/memory.pressure", path(M, "a/memory.pressure"));
  shape("a/cgroup.pressure", path(M, "a/cgroup.pressure"));
}

static int ncpu(void) {
  cpu_set_t s;
  sched_getaffinity(0, sizeof s, &s);
  return CPU_COUNT(&s);
}

static void cpu(void) {
  const char *P = "/proc/pressure/cpu", *A = path(M, "a/cpu.pressure");
  int n = ncpu() * 2, ok;
  double d, e;
  sleep(1);
  struct at s = take(P, 0);
  sleep(1);
  ok = grew(s, take(P, 0), 0, 0.2, &d);
  check("cpu: idle", ok, "some %.3f", d, 0);
  // a の中で、CPU の数の 2 倍
  pid_t p = fork();
  if (p == 0) {
    wr(path(M, "a/cgroup.procs"), "0");
    for (int i = 0; i < n; i++)
      spin(2);
    reap(n);
    _exit(0);
  }
  usleep(300000);
  s = take(P, 0);
  struct at a = take(A, 0), f = take(A, 1);
  sleep(1);
  ok = grew(s, take(P, 0), 0.7, 1.01, &d);
  check("cpu: 2 for each", ok, "some %.3f", d, 0);
  ok = grew(a, take(A, 0), 0.7, 1.01, &d);
  check("cpu: 2 for each, a", ok, "some %.3f", d, 0);
  check("cpu: full is 0", total(P, 1) == 0, "full %.3f", total(P, 1), 0);
  // (a のもののほかに走るものは、ほとんどない)
  grew(f, take(A, 1), 0, 1, &e);
  check("cpu: a full", e < 0.6 * d, "full %.3f of some %.3f", e, d);
  waitpid(p, NULL, 0);
}

static void io(const char *work) {
  const char *P = "/proc/pressure/io";
  char f[256], b[4096];
  snprintf(f, sizeof f, "%s/.psi", work);
  memset(b, 1, sizeof b);
  double s = total(P, 0), g = total(P, 1), t = now();
  int fd = open(f, O_RDWR | O_CREAT | O_TRUNC, 0644), n = 0;
  if (fd < 0) {
    printf("io: %s: %s\n", f, strerror(errno));
    bad++;
    return;
  }
  while (now() < t + 1) {
    if (pwrite(fd, b, sizeof b, (off_t)n++ * 4096) < 0)
      break;
    fsync(fd);
  }
  double w = now() - t, d = total(P, 0) - s, e = total(P, 1) - g;
  close(fd);
  unlink(f);
  check("io: fsync, some", d > 0.05 * w && d < 1.1 * w, "%.3f of %.3f s", d, w);
  check("io: fsync, full", e > 0.03 * w && e <= d + 0.01, "%.3f of some %.3f s", e, d);
}

static void memory(const char *work) {
  char f[256], e[64];
  static char b[1 << 16];
  snprintf(f, sizeof f, "%s/.psi", work);
  int fd = open(f, O_RDWR | O_CREAT | O_TRUNC, 0644);
  for (int i = 0; i < 48 * 16; i++)
    if (write(fd, b, sizeof b) < 0)
      printf("write: %s\n", strerror(errno));
  fsync(fd);
  posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
  mkdir(path(M, "m"), 0755);
  snprintf(e, sizeof e, "%s", en(wr(path(M, "m/memory.max"), "16777216")));
  printf("%-34s %s\n", "memory: memory.max", e);
  double s = total("/proc/pressure/memory", 0), m = total(path(M, "m/memory.pressure"), 0), a = total(path(M, "a/memory.pressure"), 0), t = now();
  pid_t p = fork();
  if (p == 0) {
    wr(path(M, "m/cgroup.procs"), "0");
    for (double z = now() + 1.5; now() < z;) {
      lseek(fd, 0, SEEK_SET);
      while (now() < z && read(fd, b, sizeof b) > 0)
        ;
    }
    _exit(0);
  }
  waitpid(p, NULL, 0);
  double w = now() - t, d = total(path(M, "m/memory.pressure"), 0) - m, g = total("/proc/pressure/memory", 0) - s;
  close(fd);
  unlink(f);
  check("memory: m", d > 0.002 * w && d < 1.1 * w, "%.4f of %.3f s", d, w);
  check("memory: all", g > 0.5 * d && g < 1.1 * w, "%.4f, m %.4f s", g, d);
  d = total(path(M, "a/memory.pressure"), 0) - a;
  check("memory: a", d == 0, "%.4f s", d, 0);
}

static void put(const char *what, const char *p, const void *s, size_t n) {
  int fd = open(p, O_RDWR);
  if (fd < 0) {
    printf("%-34s open %s\n", what, en(errno));
    return;
  }
  ssize_t r = write(fd, s, n);
  printf("%-34s %s\n", what, r < 0 ? en(errno) : (size_t)r == n ? "ok" : "short");
  close(fd);
}

static void writes(const char *p) {
  static const char *const T[] = {
    "some 150000 1000000\n", "full 150000 1000000\n", "some 1 1000000\n", "some 1000000 1000000\n", "some 1000001 1000000\n", "some 0 1000000\n",
    "some 150000 0\n",       "some 150000 10000000\n", "some 150000 10000001\n", "some 150000\n", "some\n", "all 150000 1000000\n", "some150000 1000000\n",
    "some  150000   1000000 5\n", " some 150000 1000000\n", "some -1 1000000\n", "some 0x10 1000000\n", "Some 150000 1000000\n", "some 100 1000\n",
    "some 4295117296 1000000\n",
  };
  char w[80];
  for (size_t i = 0; i < sizeof T / sizeof *T; i++) {
    snprintf(w, sizeof w, "%s", T[i]);
    w[strcspn(w, "\n")] = 0;
    put(w, p, T[i], strlen(T[i]));
  }
  put("(empty)", p, "", 0);
  put("(NUL at the end)", p, "some 150000 1000000", 20);
  put("(junk behind a NUL)", p, "some 150000 1000000\0xxxxxxxxxxxxxxxxxxxxxxxxxxx", 45);
  // 7.4 は /proc のものだけ、終わりの 1 字を落とした (7.5 でなおった)
  put("(no newline)", p, "some 100000 1000000", 19);
  int fd = open(p, O_RDWR);
  printf("%-34s", "twice, then read");
  for (int i = 0; i < 2; i++)
    printf(" %s", write(fd, "some 150000 1000000\n", 20) < 0 ? en(errno) : "ok");
  char b[256];
  printf(" %s", read(fd, b, sizeof b) > 0 ? "text" : en(errno));
  printf(" %s\n", write(fd, "bad\n", 4) < 0 ? en(errno) : "ok");
  close(fd);
  fd = open(p, O_RDWR);
  printf("%-34s %s\n", "pwrite", pwrite(fd, "some 150000 1000000\n", 20, 0) < 0 ? en(errno) : "ok");
  close(fd);
  fd = open(p, O_RDONLY);
  printf("%-34s %s\n", "read only", write(fd, "some 150000 1000000\n", 20) < 0 ? en(errno) : "ok");
  close(fd);
}

static void nobody(void) {
  fflush(stdout);
  pid_t p = fork();
  if (p == 0) {
    if (setgid(65534) || setuid(65534))
      _exit(1);
    put("nobody: 1 s", "/proc/pressure/cpu", "some 150000 1000000\n", 20);
    put("nobody: 2 s", "/proc/pressure/cpu", "some 150000 2000000\n", 20);
    put("nobody: 3 s", "/proc/pressure/cpu", "some 150000 3000000\n", 20);
    put("nobody: 10 s", "/proc/pressure/cpu", "some 150000 10000000\n", 21);
    put("nobody: a", path(M, "a/cpu.pressure"), "some 150000 2000000\n", 20);
    fflush(stdout);
    _exit(0);
  }
  waitpid(p, NULL, 0);
}

static int ask(int fd, short ev, int ms) {
  struct pollfd f = {fd, ev, 0};
  return poll(&f, 1, ms) < 0 ? -1 : f.revents;
}

static void events(const char *what, const char *p) {
  char l[64];
  int fd = open(p, O_RDWR);
  snprintf(l, sizeof l, "%s: no trigger", what);
  printf("%-34s %x %x\n", l, ask(fd, POLLPRI, 0), ask(fd, POLLPRI | POLLIN | POLLOUT, 0));
  if (write(fd, "some 100000 1000000\n", 20) < 0)
    printf("%s: %s\n", p, strerror(errno));
  snprintf(l, sizeof l, "%s: quiet", what);
  printf("%-34s %x %x\n", l, ask(fd, POLLPRI, 0), ask(fd, POLLPRI | POLLIN | POLLOUT, 0));
  int n = ncpu() * 2, k = 0;
  pid_t c = fork();
  if (c == 0) {
    wr(path(M, "a/cgroup.procs"), "0");
    for (int i = 0; i < n; i++)
      spin(3.5);
    reap(n);
    _exit(0);
  }
  double t = now(), at[16];
  for (double e = t + 3.5; now() < e && k < 16;) {
    int r = ask(fd, POLLPRI, (int)((e - now()) * 1000) + 1);
    if (r != POLLPRI)
      break;
    at[k++] = now() - t;
    r = ask(fd, POLLPRI, 0);
    if (r != 0) {
      printf("%s: again: %x\n", what, r);
      bad++;
    }
  }
  waitpid(c, NULL, 0);
  snprintf(l, sizeof l, "%s: first", what);
  check(l, k > 0 && at[0] > 0.05 && at[0] < 1.3, "%.3f s", k ? at[0] : -1, 0);
  snprintf(l, sizeof l, "%s: one for each window", what);
  double gap = 9;
  for (int i = 1; i < k; i++)
    gap = at[i] - at[i - 1] < gap ? at[i] - at[i - 1] : gap;
  check(l, k >= 2 && k <= 4 && gap > 0.8, "%.0f events, %.3f s apart", k, gap);
  close(fd);
}

static void epolls(void) {
  int ep = epoll_create1(0);
  for (int et = 0; et < 2; et++) {
    int fd = open("/proc/pressure/cpu", O_RDWR);
    struct epoll_event e = {.events = EPOLLPRI | (et ? EPOLLET : 0)}, o;
    if (write(fd, "some 100000 1000000\n", 20) < 0 || epoll_ctl(ep, EPOLL_CTL_ADD, fd, &e) < 0) {
      printf("epoll: %s\n", strerror(errno));
      bad++;
    }
    int q = epoll_wait(ep, &o, 1, 0), n = ncpu() * 2, k = 0;
    for (int i = 0; i < n; i++)
      spin(2.5);
    double t = now();
    while (now() < t + 2.5) {
      int r = epoll_wait(ep, &o, 1, 2500);
      if (r != 1 || o.events != EPOLLPRI)
        break;
      k++;
      if (epoll_wait(ep, &o, 1, 0) != 0) {
        printf("epoll: again: %x\n", o.events);
        bad++;
      }
      if (k == 2)
        break;
    }
    reap(n);
    check(et ? "epoll, EPOLLET" : "epoll", q == 0 && k == 2, "%.0f before, %.0f events", q, k);
    close(fd);
  }
  close(ep);
}

static void off(void) {
  const char *P = path(M, "o/cgroup.pressure");
  char b[256];
  mkdir(path(M, "o"), 0755);
  mkdir(path(M, "o/k"), 0755);
  printf("%-34s %s", "cgroup.pressure: 2 x -1 (empty)", en(wr(P, "2")));
  printf(" %s", en(wr(P, "x")));
  printf(" %s", en(wr(P, "-1")));
  printf(" %s\n", en(wr(P, "")));
  int fd = open(path(M, "o/cpu.pressure"), O_RDWR), g = open(path(M, "o/cpu.pressure"), O_RDWR);
  if (write(fd, "some 100000 1000000\n", 20) < 0)
    printf("%s\n", strerror(errno));
  pid_t p = fork();
  if (p == 0)
    _exit(ask(fd, POLLPRI, 3000) == (POLLPRI | POLLERR) ? 0 : 1);
  usleep(200000);
  double t = now();
  int r = wr(P, "0"), st;
  waitpid(p, &st, 0);
  check("off: wakes poll", r == 0 && st == 0 && now() - t < 1, "status %.0f, %.3f s", st, now() - t);
  ls("off: files", path(M, "o"), "pressure");
  ls("off: files of the child", path(M, "o/k"), "pressure");
  r = rd(path(M, "o/cpu.pressure"), b, sizeof b);
  printf("%-34s %s\n", "off: open", en(-r));
  r = read(g, b, sizeof b) < 0 ? errno : 0;
  printf("%-34s %s", "off: the open file", en(r));
  r = write(g, "some 100000 1000000\n", 20) < 0 ? errno : 0;
  printf(" %s %x %x\n", en(r), ask(g, POLLPRI, 0), ask(fd, POLLPRI, 0));
  rd(P, b, sizeof b);
  printf("%-34s %s", "off: cgroup.pressure", b);
  r = wr(P, "1\n");
  ls("on: files", path(M, "o"), "pressure");
  r = read(g, b, sizeof b) < 0 ? errno : 0;
  printf("%-34s %s\n", "on: the file opened before", en(r));
  r = rd(path(M, "o/cpu.pressure"), b, sizeof b);
  printf("%-34s %s\n", "on: open", r > 0 ? "text" : en(-r));
  close(fd);
  close(g);
  rmdir(path(M, "o/k"));
  rmdir(path(M, "o"));
}

static void gone(void) {
  char b[256];
  mkdir(path(M, "r"), 0755);
  int fd = open(path(M, "r/memory.pressure"), O_RDWR);
  if (write(fd, "some 100000 1000000\n", 20) < 0)
    printf("%s\n", strerror(errno));
  pid_t p = fork();
  if (p == 0)
    _exit(ask(fd, POLLPRI, 3000) == (POLLPRI | POLLERR) ? 0 : 1);
  usleep(200000);
  double t = now();
  int st, r = rmdir(path(M, "r"));
  waitpid(p, &st, 0);
  check("rmdir: wakes poll", r == 0 && st == 0 && now() - t < 1, "status %.0f, %.3f s", st, now() - t);
  r = read(fd, b, sizeof b) < 0 ? errno : 0;
  printf("%-34s %s", "rmdir: the open file", en(r));
  r = write(fd, "some 100000 1000000\n", 20) < 0 ? errno : 0;
  printf(" %s\n", en(r));
  close(fd);
}

static void avg(void) {
  const char *P = "/proc/pressure/cpu";
  int n = ncpu() * 2;
  double a = avg10(P);
  for (int i = 0; i < n; i++)
    spin(6);
  reap(n);
  double b = avg10(P);
  check("avg10: up", b > 30 && b <= 100, "%.2f to %.2f", a, b);
  sleep(7);
  a = avg10(P);
  check("avg10: down", a < b * 0.75, "%.2f to %.2f", b, a);
}

int main(int argc, char **argv) {
  const char *work = argc > 1 ? argv[1] : ".";
  loud = argc > 2;
  alarm(170);
  mkdir(M, 0755);
  if (mount("none", M, "cgroup2", 0, NULL) < 0) {
    printf("mount: %s\n", strerror(errno));
    return 1;
  }
  wr(path(M, "cgroup.subtree_control"), "+memory");
  files();
  cpu();
  io(work);
  memory(work);
  writes("/proc/pressure/memory");
  writes(path(M, "a/memory.pressure"));
  nobody();
  events("poll", "/proc/pressure/cpu");
  events("poll a", path(M, "a/cpu.pressure"));
  epolls();
  off();
  gone();
  avg();
  rmdir(path(M, "a"));
  rmdir(path(M, "m"));
  umount(M);
  rmdir(M);
  printf("psi: %d bad\n", bad);
  return bad != 0;
}
