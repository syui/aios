// 見張り (inotify) のあったファイルを消して、まだ開いているものが残っているあいだに、スレッドが別のファイルを開いて閉じる
// (aios の大きなロックなしの open が、消えるのを待つものの表に触る)。知らせ (IN_DELETE_SELF) が、最後の口を閉じたときに
// ちょうど 1 度来ることと、カーネルが「touched without the big lock」と言わないことを見る
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#define N 4
static volatile int stop;
static char dir[200];
static void *opener(void *p) {
  char f[256];
  snprintf(f, sizeof f, "%s/t%ld", dir, (long)p);
  long n = 0;
  while (!stop) {
    int w = open(f, O_WRONLY | O_CREAT, 0644);
    if (w < 0 || write(w, "x", 1) != 1) return (void *)-1;
    close(w);
    for (int i = 0; i < 20; i++) {
      int fd = open(f, O_RDONLY);
      if (fd < 0) return (void *)-1;
      close(fd);
      n++;
    }
  }
  unlink(f);
  return (void *)n;
}
static int events(int in) {
  char b[4096];
  int n = 0;
  long k;
  while ((k = read(in, b, sizeof b)) > 0)
    for (char *p = b; p < b + k; p += sizeof(struct inotify_event) + ((struct inotify_event *)p)->len)
      if (((struct inotify_event *)p)->mask & IN_DELETE_SELF) n++;
  return n;
}
static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}
// aios だけ (root で): 大きなロックの要るものに、ロックなしで触ったと、カーネルが t0 から後に言った行の数 (前の行は、
// 起動のときの bkl selftest がわざと触ったものなど)
static int unlocked(double t0) {
  if (access("/proc/ai/ctl", F_OK)) return 0;
  FILE *k = fopen("/proc/kmsg", "r");
  if (!k) return perror("/proc/kmsg"), 1;
  char l[1024];
  int n = 0;
  while (fgets(l, sizeof l, k))
    if (strstr(l, "touched without") && strchr(l, '[') && strtod(strchr(l, '[') + 1, 0) >= t0) n++, fputs(l, stdout);
  fclose(k);
  return n;
}
int main(int argc, char **argv) {
  double t0 = now();
  snprintf(dir, sizeof dir, "%s/goneopen.%d", argc > 1 ? argv[1] : "/tmp", getpid());
  if (mkdir(dir, 0755)) return perror("mkdir"), 1;
  pthread_t t[N];
  for (long i = 0; i < N; i++) pthread_create(&t[i], 0, opener, (void *)i);
  int bad = 0;
  char f[256];
  snprintf(f, sizeof f, "%s/gone", dir);
  for (int r = 0; r < 200; r++) {
    int in = inotify_init1(IN_NONBLOCK);
    int a = open(f, O_RDWR | O_CREAT, 0644), b = open(f, O_RDONLY);
    if (in < 0 || a < 0 || b < 0 || inotify_add_watch(in, f, IN_DELETE_SELF) < 0) return perror("open"), 1;
    unlink(f);
    usleep(1000);
    if (r % 2) {  // 見張りだけ先にやめる: 消えるのを待つものは残る
      close(in);
      usleep(2000);
      close(a);
      close(b);
      continue;
    }
    int early = events(in);
    close(a);
    early += events(in);
    close(b);
    int last = events(in);
    if (early != 0 || last != 1) {
      if (!bad++) printf("round %d: %d events before the last close, %d after\n", r, early, last);
    }
    close(in);
  }
  stop = 1;
  for (int i = 0; i < N; i++) {
    void *n;
    pthread_join(t[i], &n);
    if ((long)n <= 0) bad++, printf("thread %d: %ld opens\n", i, (long)n);
  }
  rmdir(dir);
  bad += unlocked(t0);
  printf("goneopen: %d failed\n", bad);
  return bad != 0;
}
