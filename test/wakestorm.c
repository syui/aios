// wakestorm.c: 眠っては起こしあう人がいても、眠っている CPU が割り込みに閉じこめられないか。
//
// 2 組が socketpair に 1 MiB ずつ読み書きしつづけると、眠っている CPU を 1 秒に何万回も起こす。前の aios は、起こした CPU がまだ
// 起きてこないうちに、また同じ CPU (番号の若いもの) に割り込みを送ったので、cpu0 は割り込みを片づけてはまた受けて、眠りの輪から
// 出られなかった (ふつうのユーザーが、タイマもネットも止められる)。cpu0 でしか走れないスレッドが 200 us ずつ眠り、3 ms より多く
// 寝すごした時間の割合を見る: Linux と直した aios ではほとんど 0、前の aios では 99% (いちばん長くて 0.6 秒)。遅い機械では、ほかの
// 用でも寝すごすので、8 度のうち 1 度、9 割より少なければよい (まちがいのあるカーネルは 98% から)
#define _GNU_SOURCE
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static char buf[1 << 20];

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static void pump(void) {
  int p[2];
  if (socketpair(AF_UNIX, SOCK_STREAM, 0, p)) _exit(1);
  if (!fork()) for (;;) if (read(p[0], buf, sizeof buf) <= 0) _exit(1);
  for (;;) if (write(p[1], buf, sizeof buf) <= 0) _exit(1);
}

// 1 秒のあいだに寝すごした割合
static double late(void) {
  double t0 = now(), t = t0, sum = 0, worst = 0;
  int n = 0;
  while (t - t0 < 1) {
    struct timespec s = {0, 200000};
    nanosleep(&s, 0);
    double e = now(), d = e - t - 0.0002;
    if (d > 0.003) sum += d;
    if (d > worst) worst = d;
    t = e, n++;
  }
  printf("  %d naps, worst %.1f ms, late %.0f%% of the time\n", n, worst * 1e3, sum / (t - t0) * 100);
  return sum / (t - t0);
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  pid_t p[2];
  for (int i = 0; i < 2; i++) {
    p[i] = fork();
    if (p[i] < 0) { printf("FAIL fork\n"); return 1; }
    if (!p[i]) { setsid(); pump(); }
  }
  cpu_set_t c;
  CPU_ZERO(&c);
  CPU_SET(0, &c);
  if (sched_setaffinity(0, sizeof c, &c)) printf("  cannot stay on cpu0\n");
  usleep(300000);
  int ok = 0;
  for (int i = 0; i < 8 && !ok; i++) ok = late() < 0.9;
  int alive = 1;
  for (int i = 0; i < 2; i++) {
    alive &= waitpid(p[i], 0, WNOHANG) == 0;
    kill(-p[i], SIGKILL);
    waitpid(p[i], 0, 0);
  }
  printf("%s a thread on cpu0 runs while others wake each other\n", ok ? "ok  " : "FAIL");
  printf("%s the others kept running\n", alive ? "ok  " : "FAIL");
  int bad = !ok + !alive;
  printf("%d failed\n", bad);
  return bad != 0;
}
