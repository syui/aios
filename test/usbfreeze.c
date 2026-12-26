// メモリが少なく、root のディスクが遅くて、ときどき何秒も黙るとき、ディスクにさわらない人まで止まらないか (test/usbfreeze.py)。
// 書く人、小さなファイルを作っては名前を変えて消す人、exec する人、大きなファイルを mmap で読む人、メモリを食う人を同時に動かして、
// 1 ms ずつ眠るだけの 2 人が、どれだけ遅れて起きたかを測る。大きなロックを持ったままディスクを待つと、
// 機械がまるごと固まって見える。aios なら、/proc/bkl の「ディスクを眠らずに待った」も
//   カーネルの引数: secs=秒  hog=食うメモリの MB  swap=1 なら /swapfile を使い、中身が入れかわらないかを、印を書いて見る
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/swap.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile struct {
  double worst[2], top[2];
  long hog, files, execs, maps, wrote, swaps;
} *S;

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static long arg(const char *name, long def) {
  static char b[1024];
  int f = open("/proc/cmdline", O_RDONLY);
  read(f, b, sizeof b - 1);
  close(f);
  char *p = strstr(b, name);
  return p ? atol(p + strlen(name)) : def;
}

static void put(const char *path, const char *s) {
  int f = open(path, O_WRONLY);
  if (f < 0) return;
  write(f, s, strlen(s));
  close(f);
}

static pid_t go(void (*f)(int), int k) {
  pid_t p = fork();
  if (p) return p;
  f(k);
  _exit(0);
}

// ディスクもメモリも使わない人 (/proc を読むと、足りないページを待つ): ここが止まれば、みなが止まっている
static void beat(int k) {
  cpu_set_t c;
  CPU_ZERO(&c);
  CPU_SET(k, &c);
  sched_setaffinity(0, sizeof c, &c);
  mlockall(MCL_CURRENT | MCL_FUTURE);
  sched_setscheduler(0, SCHED_FIFO, &(struct sched_param){10});
  for (;;) {
    double t = now();
    usleep(1000);
    t = now() - t - 1;
    if (t > S->worst[k]) S->worst[k] = t;
    if (t > S->top[k]) S->top[k] = t;
  }
}

static void writer(int k) {
  static char b[65536];
  char n[32];
  sprintf(n, "/big%d", k);
  for (;;) {
    int f = open(n, O_CREAT | O_RDWR | O_TRUNC, 0644);
    for (int i = 0; i < 384; i++) {
      memset(b, i, 512);
      if (write(f, b, sizeof b) > 0) S->wrote += 64;
    }
    close(f);
  }
}

static void files(int k) {
  static char b[20000];
  char n[64], m[64];
  unsigned s = k;
  for (int i = 0;; i++) {
    int d = rand_r(&s) % 40, x = rand_r(&s) % 60;
    sprintf(n, "/d%d/s%d-%d", d, k, x);
    sprintf(m, "/d%d/t%d-%d", rand_r(&s) % 40, k, x);
    int f = open(n, O_CREAT | O_RDWR | (i & 1 ? O_TRUNC : O_APPEND), 0644);
    if (f >= 0) {
      read(f, b, sizeof b);
      write(f, b, rand_r(&s) % sizeof b);
      close(f);
    }
    if (i % 3 == 0) rename(n, m);
    if (i % 5 == 0) unlink(m);
    S->files++;
  }
}

static void execs(int k) {
  for (;;) {
    pid_t p = fork();
    if (p == 0) {
      execl("/init", "init", "true", (char *)0);
      _exit(1);
    }
    waitpid(p, 0, 0);
    S->execs++;
  }
}

static void maps(int k) {
  int f = open("/W", O_RDONLY);
  struct stat st;
  fstat(f, &st);
  char *p = mmap(0, st.st_size, PROT_READ, MAP_SHARED, f, 0);
  unsigned s = k;
  volatile int sum = 0;
  for (;;) {
    sum += p[(size_t)(rand_r(&s) % (st.st_size >> 12)) << 12];
    S->maps++;
  }
}

static void hog(int k) {
  long mb = arg("hog=", 160);
  char *p = mmap(0, mb << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  put("/proc/self/oom_score_adj", "1000");
  for (;;)
    for (long i = 0; i < mb; i++) {
      for (int j = 0; j < 256; j++) p[(i << 20) + (j << 12)]++;
      if (i >= S->hog) S->hog = i + 1;
      if (i % 8 == 0) usleep(1000);
    }
}

// 4 つのスレッドで、大きな無名のメモリに、ページの番号の入った印を書いては見る
#define PAGES (40L * 256)
static unsigned long *V;

static void *marks(void *a) {
  unsigned s = (long)a * 77 + getpid();
  for (int i = 0; i < 40000; i++) {
    unsigned long p = ((unsigned long)rand_r(&s) << 15 ^ rand_r(&s)) % PAGES, *w = V + p * 512, v = __atomic_load_n(w, __ATOMIC_ACQUIRE);
    if (v && v >> 20 != p + 1) printf("usbfreeze: WRONG: page %lu holds %lx\n", p, v);
    __atomic_store_n(w, (p + 1) << 20 | i, __ATOMIC_RELEASE);
  }
  return 0;
}

static void swapper(int k) {
  for (;;) {
    pid_t p = fork();
    if (p == 0) {
      pthread_t t[4];
      V = mmap(0, PAGES << 12, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
      for (long i = 0; i < 4; i++) pthread_create(t + i, 0, marks, (void *)(i + 1));
      for (int i = 0; i < 4; i++) pthread_join(t[i], 0);
      _exit(0);
    }
    int st;
    waitpid(p, &st, 0);
    if (st) printf("usbfreeze: WRONG: the one with the marks ended with %x\n", st);
    S->swaps++;
  }
}

int main(int argc, char **argv) {
  if (argc > 1) return 0;
  static char b[8192];
  setvbuf(stdout, 0, _IOLBF, 0);
  mount("proc", "/proc", "proc", 0, 0);
  mount("dev", "/dev", "devtmpfs", 0, 0);
  put("/proc/self/oom_score_adj", "-1000");
  mlockall(MCL_CURRENT);
  S = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  for (int i = 0; i < 40; i++) {
    sprintf(b, "/d%d", i);
    mkdir(b, 0755);
  }
  put("/proc/bkl", "0\n");
  if (arg("swap=", 0)) {
    if (swapon("/swapfile", 0)) printf("usbfreeze: WRONG: swapon: %s\n", strerror(errno));
    for (int i = 0; i < 3; i++) go(swapper, i);
  }
  for (int i = 0; i < 2; i++) go(beat, i), go(writer, i), go(execs, i), go(maps, i);
  for (int i = 0; i < 3; i++) go(files, i);
  pid_t h = go(hog, 0);
  double end = now() + arg("secs=", 60) * 1000;
  while (now() < end) {
    S->worst[0] = S->worst[1] = 0;
    sleep(5);
    double w = S->worst[0] > S->worst[1] ? S->worst[0] : S->worst[1];
    printf("usbfreeze: waited %.0f ms (hog %ld MB, files %ld, execs %ld, maps %ld, wrote %ld MB, swappers %ld)\n", w, S->hog, S->files, S->execs, S->maps, S->wrote >> 10, S->swaps);
    if (waitpid(h, 0, WNOHANG) == h) S->hog = 0, h = go(hog, 0);  // OOM で殺された
  }
  int f = open("/proc/bkl", O_RDONLY);
  if (f >= 0) {
    read(f, b, sizeof b - 1);
    char *p = strstr(b, "ディスクを眠らずに待った");
    if (p) printf("usbfreeze: %.*s\n", (int)strcspn(p, "\n"), p);
  }
  printf("usbfreeze: the longest wait %.0f ms\n", S->top[0] > S->top[1] ? S->top[0] : S->top[1]);
  printf("usbfreeze: done\n");
  usleep(200000);
  reboot(RB_POWER_OFF);
}
