// inode の中の extent の根がいっぱい (4 つ) のファイルへの、いっしょの書きたし (ExtFs::fast_append)。最後の extent を伸ばすだけ
// なので新しいノードはいらない: ノードのブロックを、ブロックをとるロック (ALLOC) の外でとって返すと、ほかの CPU の書きたしと
// ビットマップと空きの数がこわれる
//   4 人の子が、とびとびに 4 ブロック書いたファイルの終わりに 1 ブロックずつ書きたし、読んで確かめて消す、を秒数だけ。
//   どのファイルの中身も自分の書いたもので、みな消したら空きブロックの数がはじめとぴったり同じ。空きの数はディスクぜんたいのものなので、
//   そのあいだにほかのプログラムがログなどを書いてもずれる: ずれたら、またはじめから (3 回まで)。もれているなら、毎回ずれる
//   ./fullroot [秒] [DIR]    Linux でも同じ答え。おしまいに fullroot: N failed
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { P = 4, B = 4096, MORE = 48 };

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static void fill(unsigned *b, unsigned id, unsigned round, unsigned block) {
  for (unsigned i = 0; i < B / 4; i++)
    b[i] = (id << 28 | round << 12 | block) ^ i * 2654435761u;
}

static int writer(unsigned id, double end) {
  static unsigned b[B / 4], w[B / 4];
  char name[32];
  snprintf(name, sizeof name, "f%u", id);
  for (unsigned round = 0; now() < end; round++) {
    int fd = open(name, O_RDWR | O_CREAT | O_EXCL, 0644);
    if (fd < 0)
      return printf("FAIL open: %s\n", strerror(errno)), 1;
    unsigned last = 0;
    for (unsigned i = 0; i < 4 + MORE; i++) {
      last = i < 4 ? i * 2 : 6 + i - 3;
      fill(b, id, round, last);
      if (pwrite(fd, b, B, (off_t)last * B) != B)
        return printf("FAIL pwrite: %s\n", strerror(errno)), 1;
    }
    for (unsigned i = 0; i <= last; i++) {
      int hole = i < 6 && i % 2;
      if (hole)
        memset(w, 0, B);
      else
        fill(w, id, round, i);
      if (pread(fd, b, B, (off_t)i * B) != B || memcmp(b, w, B))
        return printf("FAIL the block %u of round %u is not what was written\n", i, round), 1;
    }
    close(fd);
    if (unlink(name))
      return printf("FAIL unlink: %s\n", strerror(errno)), 1;
  }
  return 0;
}

static long long room(void) {
  struct statvfs s;
  sync();
  return statvfs(".", &s) ? -1 : (long long)s.f_bfree;
}

int main(int c, char **v) {
  int secs = c > 1 ? atoi(v[1]) : 5, fails = 0;
  setvbuf(stdout, NULL, _IONBF, 0);
  char dir[300];
  snprintf(dir, sizeof dir, "%s/fullroot.%d", c > 2 ? v[2] : getenv("HOME") ? getenv("HOME") : "/root", getpid());
  if (mkdir(dir, 0755) || chdir(dir))
    return perror(dir), 1;
  // 出したものを受けるファイルのブロックは、数える前にとっておく
  printf("fullroot: %d writers, %d s\n", P, secs);
  int bad = 0, same = 0;
  for (int k = 1; k <= 3 && !same && !bad; k++) {
    long long before = room();
    double end = now() + secs;
    for (unsigned i = 0; i < P; i++)
      if (fork() == 0)
        _exit(writer(i, end));
    int st;
    while (wait(&st) > 0)
      bad += st != 0;
    long long after = room();
    same = before >= 0 && before == after;
    if (!same)
      printf("time %d: %lld free blocks before, %lld after\n", k, before, after);
  }
  printf("%s every file held what was written\n", bad ? "FAIL" : "ok");
  printf("%s the free blocks came back\n", same ? "ok" : "FAIL");
  fails = (bad != 0) + !same;
  if (chdir("/") || rmdir(dir))
    fails += !bad;
  printf("fullroot: %d failed\n", fails);
  return fails;
}
