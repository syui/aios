// sysinfo(2) が /proc と同じことを言うか (Linux の do_sysinfo): 負荷の平均、起きてからの秒、スレッドの数、共有のメモリ
// (memfd に書いたもの)。どれも Linux で同じ出力になる。しくじった数を返す
#define _GNU_SOURCE
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/sysinfo.h>
#include <sys/types.h>
#include <unistd.h>

static int fails;
static const char *is(int ok, const char *yes, const char *no) {
  fails += !ok;
  return ok ? yes : no;
}
static void text(const char *p, char *b, int n) {
  int f = open(p, O_RDONLY), r = f < 0 ? 0 : read(f, b, n - 1);
  b[r < 0 ? 0 : r] = 0;
  if (f >= 0) close(f);
}
static long field(const char *name) {
  char b[4096], *p;
  text("/proc/meminfo", b, sizeof b);
  return (p = strstr(b, name)) ? atol(p + strlen(name)) : -1;
}
static struct sysinfo si(void) {
  struct sysinfo s;
  memset(&s, 0xff, sizeof s);
  if (sysinfo(&s)) perror("sysinfo");
  return s;
}
static void grew(const char *what, long mb, long shared0, long shmem0) {
  struct sysinfo s = si();
  long a = ((long)s.sharedram * s.mem_unit >> 20) - shared0, b = (field("Shmem:") >> 10) - shmem0;
  printf("%s: sharedram %s, Shmem %s\n", what, is(labs(a - mb) <= 2, "right", "wrong"), is(labs(b - mb) <= 2, "right", "wrong"));
}

int main(void) {
  char b[4096];
  double l[3], up;
  int run, total, ok = 1;
  // 2 つの CPU を使って、平均を 0 から離す
  pid_t k[2];
  for (int i = 0; i < 2; i++)
    if ((k[i] = fork()) == 0) for (;;) ;
  sleep(11);
  struct sysinfo s = si();
  text("/proc/loadavg", b, sizeof b);
  sscanf(b, "%lf %lf %lf %d/%d", &l[0], &l[1], &l[2], &run, &total);
  for (int i = 0; i < 3; i++) ok &= __builtin_fabs(s.loads[i] / 65536.0 - l[i]) < 0.011 + l[i] * 0.2;
  printf("loads: %s, the first is %s\n", is(ok, "same as /proc/loadavg", "not /proc/loadavg"), is(s.loads[0] > 0, "not 0", "0"));
  if (!ok) fprintf(stderr, "%.2f %.2f %.2f / %s", s.loads[0] / 65536.0, s.loads[1] / 65536.0, s.loads[2] / 65536.0, b);
  printf("procs: %s\n", is(abs(s.procs - total) <= 8, "the threads of /proc/loadavg", "another number"));
  for (int i = 0; i < 2; i++) kill(k[i], 9);
  // 秒は切りあげ (tv_nsec があれば 1 たす)
  int same = 0;
  for (int i = 0; i < 8; i++) {
    text("/proc/uptime", b, sizeof b);
    sscanf(b, "%lf", &up);
    same += si().uptime == (long)up + 1;
    usleep(130000);
  }
  printf("uptime: %s\n", is(same >= 6, "rounded up", "not rounded up"));
  printf("totalram: %s, totalswap: %s\n", is((long)(s.totalram * s.mem_unit >> 10) == field("MemTotal:"), "MemTotal", "not MemTotal"),
         is((long)(s.totalswap * s.mem_unit >> 10) == field("SwapTotal:"), "SwapTotal", "not SwapTotal"));
  // 共有のメモリ
  long shared0 = (long)si().sharedram >> 20, shmem0 = field("Shmem:") >> 10;
  int f = memfd_create("sysinfo", 0);
  char *m = malloc(24 << 20);
  memset(m, 1, 24 << 20);
  write(f, m, 24 << 20);
  grew("24 MB of a memfd", 24, shared0, shmem0);
  close(f);
  grew("after its close", 0, shared0, shmem0);
  return fails;
}
