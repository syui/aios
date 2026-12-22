// 同じページを何度も写す・領域の数の上限 (vm.max_map_count)。ふつうの利用者で:
//   - 1 枚の共有のページを 65536 より多く写して 1 つ外しても、残りの写しの中身が変わらない (参照の数が 16 ビットだったとき、
//     数が 1 周して、写っているページが返されていた)
//   - 印を変えない madvise は領域を分けない
//   - root なら: 上限まで写すと ENOMEM、まん中の munmap と mprotect も ENOMEM (Linux と同じ)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
static void ok(const char *what, int good) {
  printf("%s %s\n", good ? "ok  " : "FAIL", what);
  bad += !good;
}
static long knob(void) {
  char b[32] = "";
  int f = open("/proc/sys/vm/max_map_count", O_RDONLY);
  if (f < 0) return -1;
  read(f, b, sizeof b - 1);
  close(f);
  return atol(b);
}
static int set(long n) {
  char b[32];
  int f = open("/proc/sys/vm/max_map_count", O_WRONLY), l = snprintf(b, sizeof b, "%ld\n", n);
  int r = f < 0 ? -1 : write(f, b, l) == l ? 0 : -1;
  if (f >= 0) close(f);
  return r;
}
static int areas(void) {
  FILE *f = fopen("/proc/self/maps", "r");
  int n = 0, c;
  while ((c = getc(f)) != EOF) n += c == '\n';
  fclose(f);
  return n;
}
#define PG 4096

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  long max = knob();
  ok("vm.max_map_count is there", max > 0);
  if (geteuid() == 0 && set(300) == 0) {
    pid_t c = fork();
    if (c == 0) {
      char *mid = mmap(0, 16 * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
      int n = 0, e = 0;
      for (; n < 1000; n++) {
        // となりとまとまらないように、prot を交互に
        if (mmap(0, PG, n & 1 ? PROT_READ : PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0) == MAP_FAILED) {
          e = errno;
          break;
        }
      }
      ok("mmap stops with ENOMEM at the limit", n > 100 && n < 300 && e == ENOMEM);
      errno = 0;
      ok("munmap in the middle is ENOMEM", munmap(mid + 4 * PG, PG) == -1 && errno == ENOMEM);
      errno = 0;
      ok("mprotect in the middle is ENOMEM", mprotect(mid + 4 * PG, PG, PROT_READ) == -1 && errno == ENOMEM);
      mid[4 * PG] = 7;
      ok("and the area is still there", mid[4 * PG] == 7);
      ok("munmap of a whole area works", munmap(mid, 16 * PG) == 0);
      _exit(bad);
    }
    int st;
    waitpid(c, &st, 0);
    bad += WEXITSTATUS(st);
    ok("the limit is put back", set(max) == 0 && knob() == max);
  }

  int fd = memfd_create("mapcount", 0);
  ftruncate(fd, PG);
  uint64_t *first = mmap(0, PG, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  memset(first, 0xa5, PG);
  // Linux の既定 (65530) では 1 つのプロセスで 1 周しないので、2 つに分けて (数は合わせて 65536 をこえる)
  enum { EACH = 33000 };
  int p[2], q[2][2];
  pipe(p), pipe(q[0]), pipe(q[1]);
  pid_t kid[2];
  for (int k = 0; k < 2; k++) {
    kid[k] = fork();
    if (kid[k] == 0) {
      int n = 0;
      char *last = NULL;
      for (; n < EACH; n++) {
        char *m = mmap(0, PG, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (m == MAP_FAILED) break;
        *(volatile char *)m;
        last = m;
      }
      char c = n == EACH;
      write(p[1], &c, 1);
      read(q[k][0], &c, 1);
      if (last) munmap(last, PG);
      write(p[1], "u", 1);
      read(q[k][0], &c, 1);
      _exit(0);
    }
  }
  char a = 0, b = 0;
  read(p[0], &a, 1), read(p[0], &b, 1);
  ok("66000 mappings of one page", a == 1 && b == 1);
  write(q[0][1], "g", 1), write(q[1][1], "g", 1);
  read(p[0], &a, 1), read(p[0], &b, 1);
  // 返されていれば、だれかがすぐに使う
  for (int i = 0; i < 3000; i++) {
    char *m = mmap(0, PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memset(m, 0x5a, PG);
  }
  int same = 1;
  for (int i = 0; i < PG / 8; i++) same &= first[i] == 0xa5a5a5a5a5a5a5a5ull;
  ok("the page is still ours after one munmap", same);
  write(q[0][1], "g", 1), write(q[1][1], "g", 1);
  waitpid(kid[0], NULL, 0), waitpid(kid[1], NULL, 0);
  same = 1;
  for (int i = 0; i < PG / 8; i++) same &= first[i] == 0xa5a5a5a5a5a5a5a5ull;
  ok("and after all the others went away", same);

  // 印を変えない madvise は分けない
  char *big = mmap(0, 64 * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  memset(big, 1, 64 * PG);
  int before = areas();
  for (int i = 1; i < 64; i += 2) madvise(big + i * PG, PG, MADV_DONTNEED);
  ok("MADV_DONTNEED does not split areas", areas() == before);
  ok("and drops the page", big[PG] == 0 && big[2 * PG] == 1);

  printf("mapcount: %d failed\n", bad);
  return bad != 0;
}
