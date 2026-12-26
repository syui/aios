// MAP_PRIVATE に書いたもの (自分だけの写し) は、だれかがファイルに穴をあけても (PUNCH_HOLE、ZERO_RANGE)、MADV_REMOVE でも残る
// (Linux の unmap_mapping_range の even_cows = 0)。切りつめたところは、その写しもなくなって SIGBUS (even_cows = 1)。
// 書いていないところは、穴が見える。引数にディレクトリ (なければ memfd と /tmp と、いまのディレクトリ)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#ifndef FALLOC_FL_ZERO_RANGE
#define FALLOC_FL_ZERO_RANGE 0x10
#endif
enum { PG = 4096, N = 16 };
static int bad;
static const char *on;
static void ck(int ok, const char *what, long v) {
  printf("  %s %s: %s (%ld)\n", ok ? "ok  " : "FAIL", on, what, v);
  bad += !ok;
}
static sigjmp_buf env;
static void bus(int s) { siglongjmp(env, 1); }
static int at(volatile char *p) {
  if (sigsetjmp(env, 1)) return -1;
  return *p;
}
static void fill(int fd) {
  char b[PG];
  memset(b, 'f', PG);
  for (int i = 0; i < N; i++)
    if (pwrite(fd, b, PG, i * PG) != PG) perror("pwrite");
}

static void run(int fd) {
  fill(fd);
  char *s = mmap(0, N * PG, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  char *p = mmap(0, N * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
  for (int i = 0; i < N; i++) (void)*(volatile char *)(s + i * PG), (void)*(volatile char *)(p + i * PG);
  for (int i = 0; i < N; i += 2) p[i * PG] = 'm';
  int r = fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 0, 8 * PG);
  ck(!r, "PUNCH_HOLE", errno);
  ck(p[0] == 'm' && p[2 * PG] == 'm' && p[2 * PG + 1] == 'f', "what I wrote to my private copy is still there", p[2 * PG]);
  ck(p[PG] == 0 && s[0] == 0 && s[PG] == 0, "the rest shows the hole", p[PG]);
  ck(p[8 * PG] == 'm' && p[9 * PG] == 'f' && s[9 * PG] == 'f', "outside the hole nothing changed", p[9 * PG]);
  if (!fallocate(fd, FALLOC_FL_ZERO_RANGE, 8 * PG, 2 * PG))
    ck(p[8 * PG] == 'm' && p[9 * PG] == 0 && s[8 * PG] == 0, "ZERO_RANGE too", p[8 * PG]);
  if (!madvise(s + 10 * PG, 2 * PG, MADV_REMOVE))
    ck(p[10 * PG] == 'm' && p[11 * PG] == 0 && s[10 * PG] == 0, "MADV_REMOVE too", p[10 * PG]);
  s[0] = 'n';
  ck(p[0] == 'm', "a later write to the file does not reach it", p[0]);
  r = ftruncate(fd, 12 * PG);
  ck(!r && at(p + 12 * PG) == -1 && at(p + 13 * PG) == -1 && at(s + 12 * PG) == -1, "cut off: also my copy is gone (SIGBUS)", at(p + 12 * PG));
  ck(at(p + 2 * PG) == 'm', "before the cut it stays", at(p + 2 * PG));
  r = ftruncate(fd, N * PG);
  ck(!r && at(p + 12 * PG) == 0, "grown again: zeros", at(p + 12 * PG));
  munmap(s, N * PG);
  munmap(p, N * PG);
  close(fd);
}

int main(int argc, char **argv) {
  signal(SIGBUS, bus);
  on = "memfd";
  run(memfd_create("h", 0));
  static char *const dirs[] = {"/tmp", "."};
  for (int i = 0; i < 2; i++) {
    char n[256];
    snprintf(n, sizeof n, "%s/holecow.tmp", argc > 1 ? argv[1] : dirs[i]);
    int fd = open(n, O_RDWR | O_CREAT | O_TRUNC, 0600);
    if (fd < 0) continue;
    on = argc > 1 ? argv[1] : i ? "here" : "/tmp";
    unlink(n);
    run(fd);
    if (argc > 1) break;
  }
  printf("holecow: %d failed\n", bad);
  return bad != 0;
}
