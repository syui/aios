// リース (F_SETLEASE) と open がすれちがわないか: 片方のプロセスがリースを置くのと同時に、もう片方が同じファイルを開く。
// どちらが先でもよいが、「リースが置けた」のに、こわす知らせもなく「開けた」ことはあってはならない (Linux 7.4 の
// generic_add_lease と do_dentry_open の smp_mb。aios では、大きなロックなしの open (file::fast_open と fastdir) が、リースが
// ないのを見てから fd を置くまでのすきま)。
//   write-lease/read-open   F_WRLCK と O_RDONLY (閉じたものを棚から出すもの)
//   write-lease/write-open  F_WRLCK と O_WRONLY (新しく開くもの)
//   read-lease/write-open   F_RDLCK と O_WRONLY
//   write-lease/trunc-open  F_WRLCK と O_WRONLY | O_TRUNC (切りつめるので、ふつうの道で開く)
//   write-lease/create-open F_WRLCK と O_WRONLY | O_CREAT (もうあるファイル)
//   closed                  リースを置いた fd を閉じたら、リースもなくなる (棚にのこらない): 書く口がすぐ開く
// 1 行ずつ出す (test/ldiff.sh leaserace @home でくらべる)。終わりの番号はしくじった数。leaserace DIR [SECONDS]
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static struct shared {
  atomic_int go, opened, done, closed, stop;
  int flags;
} *s;
static char path[4200];

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static void relax(void) {
#if defined(__aarch64__)
  __asm__ volatile("yield");
#elif defined(__x86_64__)
  __asm__ volatile("pause");
#endif
}

// 相手を待つ: 少し回ってから、CPU をゆずる (CPU が 1 つの手本の Linux でも進む)
static void wait_for(atomic_int *p, int v) {
  for (int i = 0; atomic_load(p) != v; i++) {
    if (i > 2000) sched_yield();
    else relax();
  }
}

static void jitter(unsigned *seed) {
  for (int n = rand_r(seed) % 3000; n > 0; n--) relax();
}

static void opener(void) {
  unsigned seed = 7;
  for (int r = 1;; r++) {
    for (int i = 0; atomic_load(&s->go) != r; i++) {
      if (atomic_load(&s->stop)) _exit(0);
      if (i > 2000) sched_yield();
      else relax();
    }
    jitter(&seed);
    int fd = open(path, s->flags, 0644);
    atomic_store(&s->opened, fd < 0 ? -1 : r);
    wait_for(&s->done, r);
    if (fd >= 0) close(fd);
    atomic_store(&s->closed, r);
  }
}

static int race(const char *name, int type, int flags, double secs) {
  memset(s, 0, sizeof *s);
  s->flags = flags;
  pid_t kid = fork();
  if (kid == 0) opener();
  unsigned seed = 11;
  long bad = 0, held = 0, busy = 0, other = 0;
  int r = 0;
  double end = now() + secs;
  while (now() < end) {
    // 切りつめるもの: 中身があるほど、開くのに時間がかかる
    if (flags & O_TRUNC && r % 8 == 0) {
      int w = open(path, O_WRONLY);
      static char big[65536];
      if (write(w, big, sizeof big) < 0) other++;
      close(w);
    }
    int fd = open(path, O_RDONLY);
    r++;
    atomic_store(&s->go, r);
    jitter(&seed);
    int got = fcntl(fd, F_SETLEASE, type) == 0;
    if (!got && errno != EAGAIN) other++;
    if (got) {
      held++;
      // 開けた (まちがい) か、こわすのを待っている (F_GETLEASE が変わる) まで
      while (atomic_load(&s->opened) != r && fcntl(fd, F_GETLEASE) == type) sched_yield();
      if (atomic_load(&s->opened) == r) bad++;
      fcntl(fd, F_SETLEASE, F_UNLCK);
    } else {
      busy++;
    }
    while (atomic_load(&s->opened) != r) {
      if (atomic_load(&s->opened) == -1) {
        other++;
        break;
      }
      sched_yield();
    }
    atomic_store(&s->done, r);
    wait_for(&s->closed, r);
    close(fd);
  }
  atomic_store(&s->stop, 1);
  waitpid(kid, 0, 0);
  printf("%s: %s\n", name, bad || other ? "BAD" : "ok");
  fprintf(stderr, "%s: rounds %d leased %ld busy %ld both %ld other %ld\n", name, r, held, busy, bad, other);
  return bad || other;
}

static int closed(void) {
  int bad = 0;
  for (int i = 0; i < 200; i++) {
    int fd = open(path, O_RDONLY);
    int l = fcntl(fd, F_SETLEASE, F_RDLCK);
    close(fd);
    int w = open(path, O_WRONLY | O_NONBLOCK);
    if (l != 0 || w < 0) bad++;
    if (w >= 0) close(w);
  }
  printf("closed: %s\n", bad ? "BAD" : "ok");
  if (bad) fprintf(stderr, "closed: %d of 200 (%s)\n", bad, strerror(errno));
  return bad != 0;
}

int main(int argc, char **argv) {
  double secs = argc > 2 ? atof(argv[2]) : 3;
  if (argc < 2) return 2;
  signal(SIGIO, SIG_IGN);
  snprintf(path, sizeof path, "%s/leaserace.%d", argv[1], (int)getpid());
  int fd = open(path, O_CREAT | O_RDWR | O_TRUNC, 0644);
  if (fd < 0 || write(fd, "lease\n", 6) != 6) {
    perror(path);
    return 2;
  }
  close(fd);
  s = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  setvbuf(stdout, 0, _IONBF, 0);
  int n = closed();
  n += race("write-lease/read-open", F_WRLCK, O_RDONLY, secs);
  n += race("write-lease/write-open", F_WRLCK, O_WRONLY, secs);
  n += race("read-lease/write-open", F_RDLCK, O_WRONLY, secs);
  n += race("write-lease/trunc-open", F_WRLCK, O_WRONLY | O_TRUNC, secs);
  n += race("write-lease/create-open", F_WRLCK, O_WRONLY | O_CREAT, secs);
  unlink(path);
  printf("leaserace: %d bad\n", n);
  return n;
}
