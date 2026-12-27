// 粗い時計 (CLOCK_REALTIME_COARSE、CLOCK_MONOTONIC_COARSE、x86_64 の time(2)) は、さいごの tick の時刻。ファイルの時刻も tick の時刻なので
// (Linux の current_time)、粗い時計を読んだあとに作った・書いた・読んだファイルの時刻は、読んだ時刻より前にならない。
// 前の aios は細かい時計で答えたので、time() のすぐあとに作ったファイルが、秒のかわりめに 1 秒前のものになることがあった
// (test/atimes.c が、読んだ時刻ののこらないファイルが 28 あると、まちがえた)
//   files   粗い時計を読んで、作って、書いて、時刻を見る (引数のディレクトリごとに。既定は /tmp と .)。0.6 秒ずつ
//   second  秒のかわりめをまたいで、time() と。3 回
//   order   粗い時計は戻らず、すぐあとに読んだ細かい時計より先に行かず、60 ms より遅れない (ホストに止められたときのほかは)。
//           vDSO (libc) とシステムコールをまぜて、スレッド 3 つで
// Linux でも通る。1 行に ok NAME か FAIL NAME、おしまいに coarseclock: N failed
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static int failed;
static void say(const char *name, int ok, const char *why, long a, long b) {
  if (ok) printf("ok %s\n", name);
  else printf("FAIL %s: %s (%ld, %ld)\n", name, why, a, b), failed++;
}
static long long ns(struct timespec t) { return t.tv_sec * 1000000000LL + t.tv_nsec; }
static long long at(int clk, int raw) {
  struct timespec t = {0};
  raw ? syscall(SYS_clock_gettime, clk, &t) : clock_gettime(clk, &t);
  return ns(t);
}
static time_t secs(void) {
#ifdef SYS_time
  static int turn;
  if (turn++ % 2) return syscall(SYS_time, 0);
  return time(0);
#else
  return at(CLOCK_REALTIME_COARSE, 0) / 1000000000; // musl の time() は細かい時計
#endif
}

static void files(const char *dir) {
  char p[256], name[300], b[8];
  snprintf(p, sizeof p, "%s/coarseclock.%d", dir, getpid());
  long long end = at(CLOCK_MONOTONIC, 0) + 600000000, late = 0;
  int n = 0, err = 0;
  for (; at(CLOCK_MONOTONIC, 0) < end && !err; n++) {
    struct stat st;
    long long t = at(CLOCK_REALTIME_COARSE, n % 2);
    int f = open(p, O_RDWR | O_CREAT | O_EXCL, 0600);
    if (f < 0 || fstat(f, &st)) { err = errno; break; }
    if (t - ns(st.st_mtim) > late) late = t - ns(st.st_mtim);
    t = at(CLOCK_REALTIME_COARSE, n % 2);
    if (write(f, "x", 1) != 1 || fstat(f, &st)) err = errno;
    if (t - ns(st.st_mtim) > late) late = t - ns(st.st_mtim);
    t = at(CLOCK_REALTIME_COARSE, n % 2);
    if (pread(f, b, 1, 0) != 1 || fchmod(f, 0644) || fstat(f, &st)) err = errno;
    if (t - ns(st.st_ctim) > late) late = t - ns(st.st_ctim);
    close(f), unlink(p);
  }
  snprintf(name, sizeof name, "files %s", strcmp(dir, "/tmp") ? "." : dir);
  say(name, !err && !late && n > 10, err ? strerror(err) : "a file is older than the clock read before it (ns, rounds)", late, n);
}

static void second(const char *dir) {
  char p[256];
  snprintf(p, sizeof p, "%s/coarseclock.%d", dir, getpid());
  long old = 0, n = 0;
  for (int i = 0; i < 3; i++) {
    long long now = at(CLOCK_REALTIME, 0), left = 1000000000 - now % 1000000000 - 20000000;
    if (left > 0) nanosleep(&(struct timespec){0, left}, 0);
    for (long long end = at(CLOCK_MONOTONIC, 0) + 60000000; at(CLOCK_MONOTONIC, 0) < end; n++) {
      struct stat st;
      time_t t = secs();
      int f = open(p, O_RDWR | O_CREAT | O_EXCL, 0600);
      if (f < 0 || fstat(f, &st)) return say("second", 0, strerror(errno), 0, 0);
      old += st.st_mtim.tv_sec < t;
      close(f), unlink(p);
    }
  }
  say("second", !old, "files a second older than time() (of)", old, n);
}

static long back, ahead, far;
static void *order(void *a) {
  long long last[2] = {0, 0}, end = at(CLOCK_MONOTONIC, 0) + 500000000;
  long slow = 0;
  for (long n = (long)a; at(CLOCK_MONOTONIC, 0) < end; n++) {
    for (int k = 0; k < 2; k++) {
      long long was = at(k ? CLOCK_MONOTONIC : CLOCK_REALTIME, 0), t = at(k ? CLOCK_MONOTONIC_COARSE : CLOCK_REALTIME_COARSE, n & 1);
      long long now = at(k ? CLOCK_MONOTONIC : CLOCK_REALTIME, n >> 1 & 1);
      if (t < last[k]) __atomic_add_fetch(&back, 1, __ATOMIC_RELAXED);
      if (t > now) __atomic_add_fetch(&ahead, 1, __ATOMIC_RELAXED);
      slow = was - t > 60000000 ? slow + 1 : 0;
      if (slow > 200) __atomic_add_fetch(&far, 1, __ATOMIC_RELAXED);
      last[k] = t;
    }
  }
  return 0;
}

int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IONBF, 0);
  static char *def[] = {"", "/tmp", ".", 0};
  char **d = argc > 1 ? argv : def;
  for (int i = 1; d[i]; i++) files(d[i]);
  second(argc > 1 ? argv[1] : ".");
  pthread_t t[3];
  for (long i = 0; i < 3; i++) pthread_create(&t[i], 0, order, (void *)i);
  for (int i = 0; i < 3; i++) pthread_join(t[i], 0);
  say("order", !back && !ahead && !far, back ? "it went back (times)" : ahead ? "it is ahead of the fine clock (times)" : "it stays behind (times)", back ? back : ahead ? ahead : far, 0);
  printf("coarseclock: %d failed\n", failed);
  return failed != 0;
}
