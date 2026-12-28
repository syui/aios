// 数の多いものをカーネルが並べかえるとき、16 KiB のカーネルスタックがあふれないか (kernel/src/sort.rs): ばらばらの順に書いた
// 4096 ページ (ext4 の、大きなロックなしの書きこみの列)、ばらばらの順の 65536 個のグループ (setgroups)。Linux でも通る
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGES 4096
#define GROUPS 65536
#define PG 4096

static int fails;
static void check(const char *what, long got, long want) {
  printf(got == want ? "ok   %s\n" : "FAIL %s: %ld (want %ld, errno %d)\n", what, got, want, errno);
  fails += got != want;
}

static unsigned seed = 1;
static unsigned rnd(void) { return seed = seed * 1103515245u + 12345u, seed >> 8; }

static void mix(unsigned *v, int n) {
  for (int i = 0; i < n; i++) v[i] = i;
  for (int i = n - 1; i > 0; i--) {
    int j = rnd() % (i + 1);
    unsigned t = v[i];
    v[i] = v[j], v[j] = t;
  }
}

int main(int argc, char **argv) {
  static unsigned v[GROUPS], back[GROUPS];
  static char b[PG], c[PG];
  char name[] = "manysort.XXXXXX";
  setvbuf(stdout, 0, _IOLBF, 0);
  if (argc > 1 && chdir(argv[1])) return perror(argv[1]), 1;
  int fd = mkstemp(name);
  unlink(name);
  long bad = 0;
  for (int i = 0; i < PAGES; i++) bad += write(fd, b, PG) != PG;
  bad += fsync(fd) != 0;
  for (int round = 1; round <= 4; round++) {
    mix(v, PAGES);
    for (int i = 0; i < PAGES; i++) {
      memset(b, v[i] * 7 + round, PG);
      bad += pwrite(fd, b, PG, (off_t)v[i] * PG) != PG;
    }
    bad += fsync(fd) != 0;
    posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
    for (int i = 0; i < PAGES; i++) {
      memset(b, i * 7 + round, PG);
      bad += pread(fd, c, PG, (off_t)i * PG) != PG || memcmp(b, c, PG);
    }
  }
  check("pages written in a random order", bad, 0);

  if (geteuid() == 0) {
    pid_t p = fork();
    if (!p) {
      mix(v, GROUPS);
      if (setgroups(GROUPS, v)) _exit(1);
      if (getgroups(GROUPS, back) != GROUPS) _exit(2);
      for (int i = 0; i < GROUPS; i++)
        if (back[i] != (unsigned)i) _exit(3);
      _exit(0);
    }
    int st = -1;
    waitpid(p, &st, 0);
    check("65536 groups in a random order", st, 0);
  } else {
    printf("skip the groups (needs root)\n");
  }
  printf("manysort: %d failed\n", fails);
  return fails;
}
