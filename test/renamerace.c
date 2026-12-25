// ふつうのファイルの rename (大きなロックの中) と、ほかの CPU の open / close (大きなロックなしの道) をいっしょに。
// rename は「このファイルをほかにだれか持っているか」を ext4 の inode の数の表 (ExtFs::users) で見る: ext4 のロックを持たずに
// 見ると、同じときに close が表を書きかえて、カーネルが panic する (Inode::others)
//   ./renamerace [秒] DIR...    Linux でも同じ答え。おしまいに renamerace: N failed
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { CLOSERS = 3, FILES = 64 };

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

// 読むだけの口で開いて閉じる。閉じたファイルは 8 つまで棚 (file::Shelf) に残って表を書きかえないので、もっとたくさんのものを
static int closer(unsigned i, double end) {
  char f[64];
  for (; now() < end; i++) {
    snprintf(f, sizeof f, "f%u", i % FILES);
    int fd = open(f, O_RDONLY);
    if (fd < 0 || close(fd))
      return printf("FAIL open %s: %s\n", f, strerror(errno)), 1;
  }
  return 0;
}

static int turn(const char *a, const char *b, unsigned i) {
  if (rename(i % 2 ? b : a, i % 2 ? a : b))
    return printf("FAIL rename: %s\n", strerror(errno)), 1;
  return 0;
}

// だれも開いていないファイルの名前を行ったり来たり。ときどき開いているほうも: /proc/self/fd が新しい名前になる
static int renamer(double end, const char *dir) {
  int fd = open("held", O_RDWR | O_CREAT, 0644), other = open("free", O_RDWR | O_CREAT, 0644);
  if (fd < 0 || other < 0 || close(other))
    return printf("FAIL open: %s\n", strerror(errno)), 1;
  char proc[64], want[400], got[400];
  snprintf(proc, sizeof proc, "/proc/self/fd/%d", fd);
  for (unsigned i = 0; now() < end; i++) {
    if (turn("free", "free2", i))
      return 1;
    if (i % 128)
      continue;
    if (turn("held", "held2", i / 128))
      return 1;
    snprintf(want, sizeof want, "%s/%s", dir, i / 128 % 2 ? "held" : "held2");
    ssize_t n = readlink(proc, got, sizeof got - 1);
    got[n < 0 ? 0 : n] = 0;
    if (strcmp(want, got))
      return printf("FAIL the open file is %s, want %s\n", got, want), 1;
  }
  return 0;
}

static int run(const char *top, int secs) {
  char dir[300], real[300];
  snprintf(dir, sizeof dir, "%s/renamerace.%d", top, getpid());
  if (mkdir(dir, 0755) || chdir(dir) || !getcwd(real, sizeof real))
    return perror(dir), 1;
  char f[64], cmd[400];
  for (int i = 0; i < FILES; i++) {
    snprintf(f, sizeof f, "f%d", i);
    close(open(f, O_WRONLY | O_CREAT, 0644));
  }
  double end = now() + secs;
  for (int i = 0; i <= CLOSERS; i++)
    if (fork() == 0)
      _exit(i ? closer(i * 16, end) : renamer(end, real));
  int st, bad = 0;
  while (wait(&st) > 0)
    bad += st != 0;
  printf("%s rename beside open and close in %s\n", bad ? "FAIL" : "ok", top);
  if (chdir("/"))
    return 1;
  snprintf(cmd, sizeof cmd, "rm -r '%s'", dir);
  return (bad != 0) + (system(cmd) != 0);
}

int main(int c, char **v) {
  setvbuf(stdout, NULL, _IONBF, 0);
  int secs = c > 1 ? atoi(v[1]) : 5, fails = 0;
  if (c < 3)
    fails = run(getenv("HOME") ? getenv("HOME") : "/root", secs);
  for (int i = 2; i < c; i++)
    fails += run(v[i], secs);
  printf("renamerace: %d failed\n", fails);
  return fails;
}
