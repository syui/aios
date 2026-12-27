// スワップへ追い出すとき、いくつも並べて書くか (kernel/src/swap.rs の kswapd)。外のディスク (test/widewrite.py swap) は、書きに 1 回 3 ms かかる。
// memory.max が 48 MiB の入れものの中で、8 人が、分けあった 192 MiB の無名のページに、番号と回から決まる中身を、はじめの 2 回は
// 順に、あとは飛び飛びに書き、書くたびに前の中身を見る。1 回ごとの時間と、合わなかった数。root で
//   swapwide DIR (スワップファイルを作るところ)
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/swap.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { PG = 4096, PAGES = 192 << 8, SWAP = 288 << 8, ROUNDS = 4, MEN = 8 };

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}
// /proc/vmstat の数
static long stat_of(const char *name) {
  char b[8192] = "", *p;
  int d = open("/proc/vmstat", O_RDONLY);
  if (read(d, b, sizeof b - 1) < 0) b[0] = 0;
  close(d), p = strstr(b, name);
  return p ? atol(p + strlen(name)) : 0;
}
static void put(const char *f, const char *s) {
  int d = open(f, O_WRONLY);
  if (d < 0 || write(d, s, strlen(s)) != (ssize_t)strlen(s)) perror(f), exit(1);
  close(d);
}

int main(int argc, char **argv) {
  char f[300];
  static char b[1 << 20];
  snprintf(f, sizeof f, "%s/swapwide.swp", argc > 1 ? argv[1] : ".");
  int d = open(f, O_CREAT | O_TRUNC | O_RDWR, 0600);
  for (int i = 0; i < SWAP / 256; i++) {
    memset(b, 0, sizeof b);
    if (!i) ((uint32_t *)b)[256] = 1, ((uint32_t *)b)[257] = SWAP - 1, memcpy(b + PG - 10, "SWAPSPACE2", 10);
    if (write(d, b, sizeof b) != sizeof b) return perror("write"), 1;
  }
  fsync(d), close(d);
  if (swapon(f, 0)) return perror("swapon"), 1;
  mkdir("/tmp/sw", 0755);
  if (mount("none", "/tmp/sw", "cgroup2", 0, 0)) return perror("cgroup2"), 1;
  put("/tmp/sw/cgroup.subtree_control", "+memory");
  mkdir("/tmp/sw/a", 0755);
  put("/tmp/sw/a/memory.max", "50331648");
  put("/tmp/sw/a/cgroup.procs", "0");

  uint64_t *m = mmap(0, (size_t)PAGES * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  long *bads = mmap(0, PG, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0), bad = 0;
  madvise(m, (size_t)PAGES * PG, MADV_NOHUGEPAGE);
  printf("WIDE begin\n"), fflush(stdout);
  int go[2], end[2];
  if (pipe(go) || pipe(end)) return 1;
  for (uint64_t w = 0; w < MEN; w++)
    if (!fork()) {
      enum { MINE = PAGES / MEN };
      char c;
      close(go[1]);
      for (uint64_t r = 0; r < ROUNDS && read(go[0], &c, 1) == 1; r++) {
        for (uint64_t i = 0; i < MINE; i++) {
          uint64_t k = r > 1 ? (i * 7919 + r * 31) % MINE : i, *p = m + (w * MINE + k) * (PG / 8), v = w << 40 | k << 8;
          if (r) bads[w] += p[0] != (v | (r - 1)) || p[PG / 8 - 1] != ~p[0];
          p[0] = v | r, p[PG / 8 - 1] = ~p[0];
        }
        if (write(end[1], &c, 1) != 1) _exit(1);
        while (bads[MEN] <= (long)r) usleep(1000);
      }
      _exit(0);
    }
  for (int r = 0; r < ROUNDS; r++) {
    long in = stat_of("pswpin "), ra = stat_of("swap_ra "), hit = stat_of("swap_ra_hit ");
    double t = now();
    char c[MEN] = "";
    if (write(go[1], c, MEN) != MEN) return 1;
    for (int k = 0; k < MEN; k++)
      if (read(end[0], c, 1) != 1) return 1;
    bads[MEN]++;
    printf("round %d: %.0f ms, pswpin %ld, swap_ra %ld, swap_ra_hit %ld\n", r, now() - t, stat_of("pswpin ") - in, stat_of("swap_ra ") - ra, stat_of("swap_ra_hit ") - hit), fflush(stdout);
  }
  for (int w = 0; w < MEN; w++) bad += bads[w];
  while (wait(0) > 0) ;
  printf("WIDE end\n");
  munmap(m, (size_t)PAGES * PG);
  put("/tmp/sw/cgroup.procs", "0");
  if (swapoff(f)) perror("swapoff"), bad++;
  unlink(f);
  printf("swapwide: %ld bad\n", bad);
  return bad != 0;
}
