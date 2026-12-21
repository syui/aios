// fsync と fdatasync が、ディスクの FLUSH を待ってから返るか (test/flushwait.py が、FLUSH の遅いディスクで動かす)
//   flushwait DIR N   8 人が、自分のファイルの 1 ブロックに「FLUSHWAIT 人 回」と書いては fdatasync を N 回。返るたびに
//   「SYNC 人 回 ms」と言う。そのときまでに、そのブロックを書いたあとの FLUSH が終わっているかは、ディスクの側で見る
//   flushwait DIR reap   子のスレッドが fdatasync で FLUSH を待っているうちに、子の代表が exit_group する。親の waitpid は、
//   そのスレッドが終わるまで返らないか (Linux の delay_group_leader: 待っているスレッドは、まだファイルとアドレス空間を
//   持っている)。「REAP ms」(exit_group から waitpid が返るまで)
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <sys/mman.h>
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

static int pp[2];

static void *syncer(void *a) {
  (void)a;
  static char b[1 << 16];
  memset(b, 'r', sizeof b);
  int fd = open("reap", O_CREAT | O_RDWR | O_TRUNC, 0644);
  for (int i = 0; i < 64; i++)
    if (write(fd, b, sizeof b) != sizeof b) _exit(1);
  char x = 1;
  if (write(pp[1], &x, 1) != 1) _exit(1);
  fdatasync(fd);
  return 0;
}

static int reap(void) {
  double *t = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  if (t == MAP_FAILED) return 1;
  pid_t c = fork();
  if (c == 0) {
    pthread_t th;
    char x;
    if (pipe(pp) || pthread_create(&th, 0, syncer, 0) || read(pp[0], &x, 1) != 1) _exit(1);
    usleep(5000);
    t[0] = now();
    _exit(0);
  }
  int s;
  if (waitpid(c, &s, 0) != c) return 1;
  printf("REAP %.0f\n", now() - t[0]);
  return 0;
}

int main(int c, char **v) {
  if (c < 3 || chdir(v[1])) return 2;
  if (!strcmp(v[2], "reap")) return reap();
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
