// いっしょに fsync するスレッドが、人数ぶん待たされないか (Linux の jbd2 は、待っている fsync をまとめて 1 回のコミットで
// すませる。前の aios は 1 人ずつ書き出したので、おそいディスクでは、20 人なら 20 倍待った)。時間を測るので、おそいディスクで
// くらべる: aios の VM なら AIOS_DISK_OPTS=throttling.iops-write=100 (bin/run.sh)。
//   aarch64-linux-gnu-gcc -O2 -static -pthread -o test/bin/fsyncmany test/fsyncmany.c
//   fsyncmany [-n THREADS] [-r ROUNDS] [DIR]   はじめに 1 人で、つぎに THREADS (既定 16) 人で、めいめいのファイルに 4 KiB を
//   書き足して fsync を ROUNDS (既定 4) 回。1 回の fsync の平均とさいごまでの時間を JSON で
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static const char *dir = ".";
static int rounds = 4;

static double now_ms(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static void *one(void *a) {
  char p[512], b[4096];
  snprintf(p, sizeof p, "%s/fsyncmany.%ld", dir, (long)a);
  memset(b, 'a' + (long)a % 26, sizeof b);
  double *ms = calloc(1, sizeof *ms);
  int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0600);
  if (fd < 0) return perror(p), ms;
  for (int i = 0; i < rounds; i++) {
    double t = now_ms();
    if (write(fd, b, sizeof b) != sizeof b || fsync(fd)) perror("fsync");
    *ms += now_ms() - t;
  }
  close(fd);
  unlink(p);
  return ms;
}

static void run(const char *name, int n) {
  pthread_t t[256];
  double t0 = now_ms(), sum = 0;
  for (long i = 0; i < n; i++) pthread_create(&t[i], 0, one, (void *)i);
  for (int i = 0; i < n; i++) {
    void *r;
    pthread_join(t[i], &r);
    sum += *(double *)r;
  }
  printf("\"%s\":{\"threads\":%d,\"fsync_ms\":%.1f,\"total_ms\":%.1f}", name, n, sum / n / rounds, now_ms() - t0);
}

int main(int c, char **v) {
  int n = 16;
  for (int o; (o = getopt(c, v, "n:r:")) != -1;)
    if (o == 'n') n = atoi(optarg);
    else if (o == 'r') rounds = atoi(optarg);
    else return 2;
  if (optind < c) dir = v[optind];
  if (n < 1 || n > 256 || rounds < 1) return 2;
  printf("{");
  run("alone", 1);
  printf(",");
  run("many", n);
  printf("}\n");
  return 0;
}
