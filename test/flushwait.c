// fsync と fdatasync が、ディスクの FLUSH を待ってから返るか (test/flushwait.py が、FLUSH の遅いディスクで動かす)
//   flushwait DIR N   8 人が、自分のファイルの 1 ブロックに「FLUSHWAIT 人 回」と書いては fdatasync を N 回。返るたびに
//   「SYNC 人 回 ms」と言う。そのときまでに、そのブロックを書いたあとの FLUSH が終わっているかは、ディスクの側で見る
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

int main(int c, char **v) {
  if (c < 3 || chdir(v[1])) return 2;
  for (int i = 0; i < 8; i++)
    if (fork() == 0) {
      char b[4096] = "", l[64];
      sprintf(l, "flush%d", i);
      int fd = open(l, O_CREAT | O_RDWR, 0644);
      if (write(fd, b, sizeof b) != sizeof b || fsync(fd)) _exit(1);
      for (int k = 0; k < atoi(v[2]); k++) {
        usleep(rand() % 5000);
        sprintf(b, "FLUSHWAIT %d %d\n", i, k);
        if (pwrite(fd, b, sizeof b, 0) != sizeof b) _exit(1);
        double t = now();
        if (fdatasync(fd)) _exit(1);
        int n = sprintf(l, "SYNC %d %d %.0f\n", i, k, now() - t);
        if (write(1, l, n) != n) _exit(1);
      }
      _exit(0);
    }
  int bad = 0, s;
  while (wait(&s) > 0) bad += s != 0;
  printf("flushwait: %d writers failed\n", bad);
  return bad > 0;
}
