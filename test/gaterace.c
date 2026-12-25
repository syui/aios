// fd の表をスレッドで分けているときの、大きなロックなしの open、fstat、close と、ほかのプロセスのパスをたどる道 (ext4 の
// ロックをひとりで持つ) が、同時に動いても止まらないか: aios の中で動かす
// (aarch64-linux-gnu-gcc -O2 -static -pthread -o gaterace test/gaterace.c)。
// 前は、open が ext4 のロックを持って fd の表の門を待ち、fstat が門の中で ext4 のロックを待った。そこへ close (門を閉めて、
// 中の人が出るのを待つ) と、ext4 のロックをひとりで持とうとする人が来ると、4 つの CPU が輪になって、aios がまるごと
// 止まった (kernel/src/proc.rs の Gate。2026-12-25 に CI の cwdrace で)。
//   2 つのスレッドがちがうファイルを次々に開いて閉じ (棚からでなく、新しく開く道を通るように、棚の 8 つより多く)、
//   もう 1 つが開いたままの fd を fstat し、ほかのプロセスが chdir で行き来する
// 止まれば、このテストは終わらない (外が時間切れにする)。1 行に ok NAME か FAIL NAME、おしまいに gaterace: N failed
//   gaterace [DIR] [SECONDS]   DIR (既定 /tmp。ext4 のところで) の下に .gaterace.PID を作って
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define NF 64

static volatile int stop;
static long opens, stats, bad;
static ino_t ino[NF];

static void *opener(void *a) {
  char name[16];
  for (int i = (int)(long)a; !stop; i = (i + 7) % NF) {
    snprintf(name, sizeof name, "f%d", i);
    int fd = open(name, O_RDONLY | O_CLOEXEC);
    struct stat st;
    if (fd < 0 || fstat(fd, &st) || st.st_ino != ino[i] || close(fd))
      __atomic_fetch_add(&bad, 1, __ATOMIC_RELAXED);
    __atomic_fetch_add(&opens, 1, __ATOMIC_RELAXED);
  }
  return NULL;
}

static void *stater(void *a) {
  int fd = *(int *)a;
  struct stat st;
  while (!stop) {
    if (fstat(fd, &st) || st.st_ino != ino[0])
      __atomic_fetch_add(&bad, 1, __ATOMIC_RELAXED);
    stats++;
  }
  return NULL;
}

int main(int argc, char **argv) {
  int secs = argc > 2 ? atoi(argv[2]) : 5;
  char base[512], name[16];
  snprintf(base, sizeof base, "%s/.gaterace.%d", argc > 1 ? argv[1] : "/tmp", getpid());
  if (mkdir(base, 0755) || chdir(base)) {
    perror(base);
    return 1;
  }
  for (int i = 0; i < NF; i++) {
    struct stat st;
    snprintf(name, sizeof name, "f%d", i);
    int fd = open(name, O_WRONLY | O_CREAT, 0644);
    if (fd < 0 || fstat(fd, &st)) {
      perror(name);
      return 1;
    }
    ino[i] = st.st_ino;
    close(fd);
  }
  pid_t walker = fork();
  if (walker == 0) {
    for (;;)
      if (chdir(base) || chdir("/"))
        _exit(1);
  }
  int fd0 = open("f0", O_RDONLY);
  pthread_t t[3];
  pthread_create(&t[0], NULL, opener, (void *)0L);
  pthread_create(&t[1], NULL, opener, (void *)3L);
  pthread_create(&t[2], NULL, stater, &fd0);
  struct timespec ts = {secs, 0};
  nanosleep(&ts, NULL);
  stop = 1;
  for (int i = 0; i < 3; i++)
    pthread_join(t[i], NULL);
  kill(walker, SIGKILL);
  int st, walked = waitpid(walker, &st, 0) == walker && WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL;
  int ok = bad == 0 && opens > 0 && stats > 0 && walked;
  printf("%s open, close, fstat and chdir together (%ld opens, %ld fstats, %ld bad)\n", ok ? "ok" : "FAIL", opens, stats, bad);
  for (int i = 0; i < NF; i++) {
    snprintf(name, sizeof name, "f%d", i);
    unlink(name);
  }
  if (chdir("/") == 0)
    rmdir(base);
  printf("gaterace: %d failed\n", !ok);
  return !ok;
}
