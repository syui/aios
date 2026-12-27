// 終わりに足す人と、終わりのページを写す人 (mmap の終わりの先は 0) が重なっても、足したものは消えない (Linux でも)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PG 4096

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static sigjmp_buf back;
static void bus(int s) {
  (void)s;
  siglongjmp(back, 1);
}

// 写す人: いまの終わりのページを写しては外す。dirty なら、ずっと写したまま書いて msync (書き出しも終わりの先を 0 にする)
static void mapper(const char *path, int dirty, double end) {
  int fd = open(path, O_RDWR);
  if (fd < 0)
    _exit(2);
  // 写したあとで短くなったところに触れれば SIGBUS (そのまま次へ)
  signal(SIGBUS, bus);
  char *volatile was = NULL;
  if (sigsetjmp(back, 1))
    munmap(was, PG);
  while (now() < end) {
    struct stat st;
    if (fstat(fd, &st) || st.st_size < 1)
      continue;
    off_t at = (st.st_size - 1) & ~(off_t)(PG - 1);
    char *m = mmap(NULL, PG, dirty ? PROT_READ | PROT_WRITE : PROT_READ, MAP_SHARED, fd, at);
    if (m == MAP_FAILED)
      _exit(3);
    was = m;
    if (dirty) {
      // はじめの 1 バイトを、同じ値で書く (書いた印がつく)
      __atomic_fetch_or(m, 0, __ATOMIC_RELAXED);
      msync(m, PG, MS_SYNC);
    } else {
      (void)*(volatile char *)m;
      // 触れて表にあるうちに、もう 1 つ写す
      char *k = mmap(NULL, PG, PROT_READ, MAP_SHARED, fd, at);
      if (k != MAP_FAILED)
        munmap(k, PG);
    }
    munmap(m, PG);
  }
  _exit(0);
}

static int run(const char *dir, double secs) {
  char path[256];
  snprintf(path, sizeof path, "%s/.eofzero.%d", dir, getpid());
  int fd = open(path, O_RDWR | O_CREAT | O_TRUNC | O_APPEND, 0600);
  if (fd < 0) {
    printf("FAIL eofzero: open %s: %s\n", path, strerror(errno));
    return 1;
  }
  close(fd);
  double end = now() + secs;
  pid_t kid[3];
  for (int i = 0; i < 3; i++)
    if ((kid[i] = fork()) == 0)
      mapper(path, i == 2, end);
  // 足す口は自分だけのもの (fork のあとで開く: aios の大きなロックなしの書きたしの道)
  fd = open(path, O_RDWR | O_APPEND);
  // 0 でないものだけを足す。大きくなったら、みな読んで確かめて、はじめから
  static unsigned char rec[97], buf[1 << 20];
  long wrote = 0;
  off_t size = 0;
  int fails = 0;
  for (int last = 0; !last && !fails;) {
    last = now() >= end;
    if (!last) {
      memset(rec, 1 + wrote % 255, sizeof rec);
      if (write(fd, rec, sizeof rec) != sizeof rec) {
        printf("FAIL eofzero: write: %s\n", strerror(errno));
        fails = 1;
      }
      wrote++;
      size += sizeof rec;
      if (size + (off_t)sizeof rec <= (off_t)sizeof buf)
        continue;
    }
    ssize_t n = pread(fd, buf, sizeof buf, 0);
    if (n != size) {
      printf("FAIL eofzero: size %ld, read %ld\n", (long)size, (long)n);
      fails = 1;
    }
    long lost = 0;
    for (ssize_t i = 0; i < n; i++)
      lost += buf[i] == 0;
    if (lost) {
      printf("FAIL eofzero: %ld bytes of %ld turned into zeros in %s\n", lost, (long)n, dir);
      fails = 1;
    }
    if (ftruncate(fd, 0))
      fails = 1;
    size = 0;
  }
  for (int i = 0; i < 3; i++) {
    int st;
    kill(kid[i], SIGKILL);
    waitpid(kid[i], &st, 0);
    if (WIFEXITED(st) && WEXITSTATUS(st)) {
      printf("FAIL eofzero: a mapper ended with %d\n", WEXITSTATUS(st));
      fails = 1;
    }
  }
  close(fd);
  unlink(path);
  printf("eofzero %s: %ld records\n", dir, wrote);
  return fails;
}

int main(int argc, char **argv) {
  double secs = argc > 2 ? atof(argv[2]) : 3;
  setvbuf(stdout, NULL, _IOLBF, 0);
  int fails = run(argc > 1 ? argv[1] : ".", secs);
  if (!fails)
    printf("ok\n");
  return fails;
}
