// fd の表を分けているスレッドが、同じときに、大きなロックなしで開く・閉じる・fstat するのと、べつのプロセスがふつうの道で
// ext4 のロックをひとりで持つのがぶつかっても、カーネルが止まらないか。前は、開く人 (ext4 のロックをいっしょに持って、表の
// 門を待つ)、閉じる人 (門の中の人が出るのを待つ)、fstat の人 (門の中で ext4 のロックを待つ)、ひとりで持とうとする人
// (いっしょに持つ人が出るのを待つ) が輪になって、4 つの CPU がみな回りつづけた。Linux でも動く
//   gcc -O2 -static -pthread -o gaterace test/gaterace.c      ./gaterace DIR [秒 (既定 5)]
// 開いた fd がたしかにそのファイルのものかも見る。失敗した数を返す (止まったら、まわりが時間切れにする)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { FILES = 24 };
static char dir[256];
static ino_t inos[FILES];
static atomic_int stop, bad;
static atomic_long done[2];

static void fail(const char *what, int e) {
  if (atomic_fetch_add(&bad, 1) < 5) printf("FAIL %s: %s\n", what, e ? strerror(e) : "wrong file");
}

static void name(char *p, const char *kind, long i) { snprintf(p, 300, "%s/%s%ld", dir, kind, i); }

// 開いて、読んで、fstat して、閉じる。名前の stat も
static void *opener(void *a) {
  unsigned r = (unsigned)(long)a * 2654435761u + 1;
  long n = 0;
  for (; !atomic_load(&stop); n++) {
    char p[16], b[32];
    int i = rand_r(&r) % FILES;
    snprintf(p, sizeof p, "f%d", i);
    int fd = open(p, O_RDONLY | O_CLOEXEC);
    struct stat st;
    if (fd < 0) {
      fail("open", errno);
      continue;
    }
    if (read(fd, b, sizeof b) != 20) fail("read", 0);
    if (fstat(fd, &st) || st.st_ino != inos[i]) fail("fstat", 0);
    if (close(fd)) fail("close", errno);
    if (stat(p, &st) || st.st_ino != inos[i]) fail("stat", 0);
  }
  atomic_fetch_add(&done[0], n);
  return NULL;
}

// 表をふつうの道で変える (chdir、dup2、close)
static void *mover(void *a) {
  long n = 0;
  for (; !atomic_load(&stop); n++) {
    int hi = 200 + n % 8;
    if (chdir(".") || dup2(0, hi) != hi || close(hi)) fail("chdir, dup2, close", errno);
  }
  atomic_fetch_add(&done[1], n);
  return a;
}

// べつのプロセス: ふつうの道の open と fchmod (ext4 のロックをひとりで)
static void changer(double sec) {
  char q[64];
  int fd = open("c", O_CREAT | O_RDWR, 0644);
  struct timespec t0, t;
  snprintf(q, sizeof q, "/proc/self/fd/%d", fd);
  clock_gettime(CLOCK_MONOTONIC, &t0);
  do {
    for (int i = 0; i < 20; i++) {
      int f = open(q, O_RDONLY);
      if (f < 0 || close(f) || fchmod(fd, 0600 + (i & 7))) _exit(1);
    }
    clock_gettime(CLOCK_MONOTONIC, &t);
  } while (t.tv_sec - t0.tv_sec + (t.tv_nsec - t0.tv_nsec) / 1e9 < sec);
  _exit(unlink("c") != 0);
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  snprintf(dir, sizeof dir, "%s/gaterace.%d", argc > 1 ? argv[1] : ".", getpid());
  double sec = argc > 2 ? atof(argv[2]) : 5;
  if (mkdir(dir, 0755)) {
    printf("FAIL mkdir %s: %s\n", dir, strerror(errno));
    return 1;
  }
  for (int i = 0; i < FILES; i++) {
    char p[300];
    struct stat st;
    name(p, "f", i);
    int fd = open(p, O_CREAT | O_RDWR, 0644);
    if (fd < 0 || write(fd, p, 20) != 20 || fstat(fd, &st)) return printf("FAIL make %s\n", p), 1;
    inos[i] = st.st_ino;
    close(fd);
  }
  if (chdir(dir)) return printf("FAIL chdir %s\n", dir), 1;
  pid_t c = fork();
  if (c == 0) changer(sec);
  pthread_t t[5];
  for (long i = 0; i < 5; i++) pthread_create(&t[i], NULL, i < 4 ? opener : mover, (void *)i);
  int st = -1;
  waitpid(c, &st, 0);
  if (st) fail("the other process", 0);
  atomic_store(&stop, 1);
  for (int i = 0; i < 5; i++) pthread_join(t[i], NULL);
  for (int i = 0; i < FILES; i++) {
    char p[300];
    name(p, "f", i);
    unlink(p);
  }
  if (rmdir(dir)) fail("rmdir", errno);
  printf("gaterace: %ld opens, %ld moves\n", atomic_load(&done[0]), atomic_load(&done[1]));
  printf("gaterace: %d failed\n", atomic_load(&bad));
  return atomic_load(&bad) != 0;
}
