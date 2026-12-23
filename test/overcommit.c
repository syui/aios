// メモリの約束 (Linux の Committed_AS と vm.overcommit_*) が Linux と同じか。root なら、つまみも変えてためして、もとに戻す
//   meminfo   CommitLimit = RAM × ratio / 100 + スワップ。Committed_AS は、私有で書けるもの、共有の無名、brk、mremap で伸ばした
//             分、fork した子の分だけふえ、外すと戻る。読むだけのもの、PROT_NONE、MAP_NORESERVE、MAP_DROPPABLE は数えない。
//             mprotect で書けるようにするとふえ、書けなくすると、触れていない無名のものだけ戻る
//   0 (既定)  1 度に RAM とスワップの合計をこえるものだけ ENOMEM (MAP_NORESERVE と PROT_NONE はよい)
//   1         いくらでも   2  CommitLimit まで (MAP_NORESERVE も数える。fork も)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

// glibc のヘッダにはまだない
#ifndef MAP_DROPPABLE
#define MAP_DROPPABLE 0x08
#endif

#define MB (1L << 20)
#define RW (PROT_READ | PROT_WRITE)
#define PA (MAP_PRIVATE | MAP_ANONYMOUS)
#define VM "/proc/sys/vm/"
static int fails;
static void check(const char *name, int ok) {
  printf("%s %s\n", ok ? "ok" : "FAIL", name);
  if (!ok)
    fails++;
}

// /proc/meminfo の行 (kB)。なければ -1
static long mi(const char *key) {
  static char b[8192];
  int fd = open("/proc/meminfo", O_RDONLY);
  ssize_t n = read(fd, b, sizeof b - 1);
  close(fd);
  b[n > 0 ? n : 0] = 0;
  for (char *l = b; l && *l; l = strchr(l, '\n') ? strchr(l, '\n') + 1 : 0)
    if (!strncmp(l, key, strlen(key)) && l[strlen(key)] == ':')
      return atol(l + strlen(key) + 1);
  return -1;
}

static long knob(const char *p) {
  char b[64] = "";
  int fd = open(p, O_RDONLY);
  if (fd < 0)
    return -errno;
  ssize_t n = read(fd, b, 63);
  close(fd);
  return n > 0 ? atol(b) : -999;
}

static int set(const char *p, const char *v) {
  int fd = open(p, O_WRONLY);
  if (fd < 0)
    return -errno;
  int r = write(fd, v, strlen(v)) < 0 ? -errno : 0;
  close(fd);
  return r;
}

static long base;
// base から kB ふえたか (ほかのプロセスのゆれは 3 MB まで)
static void grew(const char *name, long kb) {
  long d = mi("Committed_AS") - base;
  int ok = labs(d - kb) < 3072;
  check(name, ok);
  if (!ok)
    printf("  %ld kB (want %ld)\n", d, kb);
}
static void mark(void) { base = mi("Committed_AS"); }

// brk (musl の sbrk は伸ばさないので、じかに)
static char *at(void *p) { return (char *)syscall(SYS_brk, p); }

static int nomem(void *p, size_t len) {
  if (p == MAP_FAILED)
    return errno == ENOMEM;
  munmap(p, len);
  return 0;
}
static int fine(void *p, size_t len) {
  if (p == MAP_FAILED)
    return 0;
  munmap(p, len);
  return 1;
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  long len = 64 * MB, kb = len / 1024;
  check("defaults", knob(VM "overcommit_memory") == 0 && knob(VM "overcommit_ratio") == 50 && knob(VM "overcommit_kbytes") == 0);
  check("CommitLimit", labs(mi("CommitLimit") - (mi("MemTotal") / 2 + mi("SwapTotal"))) <= 8);
  check("Committed_AS", mi("Committed_AS") > 0);

  mark();
  char *p = mmap(0, len, RW, PA, -1, 0);
  grew("private rw", kb);
  munmap(p + len / 2, len / 2);
  grew("half unmapped", kb / 2);
  mmap(p, len / 2, PROT_READ, PA | MAP_FIXED, -1, 0);
  grew("read only over it", 0);
  munmap(p, len / 2);
  p = mmap(0, len, PROT_NONE, PA, -1, 0);
  grew("PROT_NONE", 0);
  mprotect(p, len / 2, RW);
  grew("mprotect rw", kb / 2);
  mprotect(p, len / 2, PROT_NONE);
  grew("back to none, not touched", 0);
  mprotect(p, len, RW);
  memset(p, 1, len);
  mprotect(p, len, PROT_READ);
  grew("read only, touched", kb);
  munmap(p, len);
  grew("unmapped", 0);
  p = mmap(0, len, RW, PA | MAP_NORESERVE, -1, 0);
  grew("MAP_NORESERVE", 0);
  mprotect(p, len, PROT_NONE);
  mprotect(p, len, RW);
  grew("MAP_NORESERVE, mprotect", 0);
  munmap(p, len);
  p = mmap(0, len, RW, MAP_DROPPABLE | MAP_ANONYMOUS, -1, 0);
  if (p != MAP_FAILED) {
    grew("MAP_DROPPABLE", 0);
    munmap(p, len);
  }
  p = mmap(0, len, RW, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  grew("shared anonymous", kb);
  // 触れても、二重に数えない
  memset(p, 1, len / 4);
  grew("shared touched", kb);
  munmap(p, len);
  grew("shared unmapped", 0);
  p = mmap(0, len / 2, RW, PA, -1, 0);
  p = mremap(p, len / 2, len, MREMAP_MAYMOVE);
  grew("mremap", kb);
  int go[2], up[2];
  char c;
  pipe(go);
  pipe(up);
  pid_t k = fork();
  if (!k) {
    write(up[1], "", 1);
    read(go[0], &c, 1);
    _exit(0);
  }
  read(up[0], &c, 1);
  grew("fork", 2 * kb);
  write(go[1], "", 1);
  waitpid(k, 0, 0);
  munmap(p, len);
  grew("child gone", 0);
  char *b = at(0);
  at(b + len);
  grew("brk", kb);
  at(b);
  grew("brk back", 0);

  // 0: 1 度に RAM とスワップの合計をこえるもの
  size_t huge = (size_t)(mi("MemTotal") + mi("SwapTotal")) * 1024 + 256 * MB;
  check("0: huge rw", nomem(mmap(0, huge, RW, PA, -1, 0), huge));
  check("0: huge shared", nomem(mmap(0, huge, RW, MAP_SHARED | MAP_ANONYMOUS, -1, 0), huge));
  check("0: huge noreserve", fine(mmap(0, huge, RW, PA | MAP_NORESERVE, -1, 0), huge));
  check("0: huge read only", fine(mmap(0, huge, PROT_READ, PA, -1, 0), huge));
  p = mmap(0, huge, PROT_NONE, PA, -1, 0);
  check("0: huge PROT_NONE", p != MAP_FAILED);
  check("0: huge mprotect", mprotect(p, huge, RW) == -1 && errno == ENOMEM);
  check("0: part of it", mprotect(p, len, RW) == 0);
  munmap(p, huge);
  p = mmap(0, len, RW, PA, -1, 0);
  check("0: huge mremap", mremap(p, len, huge, MREMAP_MAYMOVE) == MAP_FAILED && errno == ENOMEM);
  munmap(p, len);
  if (geteuid()) {
    check("not root", set(VM "overcommit_memory", "1") == -EACCES);
    printf("%d failed\n", fails);
    return fails;
  }

  // root でない人は書けない
  int ks = -1;
  pid_t kid = fork();
  if (!kid) _exit(setgid(1000) || setuid(1000) || set(VM "overcommit_memory", "1") != -EACCES || set(VM "overcommit_ratio", "60") != -EACCES);
  check("not root", waitpid(kid, &ks, 0) == kid && ks == 0);
  check("bad values", set(VM "overcommit_memory", "3") == -EINVAL && set(VM "overcommit_memory", "-1") == -EINVAL && set(VM "overcommit_memory", "x") == -EINVAL);
  check("1", set(VM "overcommit_memory", "1") == 0 && knob(VM "overcommit_memory") == 1);
  check("1: huge rw", fine(mmap(0, huge, RW, PA, -1, 0), huge));
  check("ratio", set(VM "overcommit_ratio", "80") == 0 && labs(mi("CommitLimit") - (mi("MemTotal") * 80 / 100 + mi("SwapTotal"))) <= 8);
  check("kbytes", set(VM "overcommit_kbytes", "300000") == 0 && knob(VM "overcommit_ratio") == 0 && mi("CommitLimit") == 300000 + mi("SwapTotal"));
  check("ratio again", set(VM "overcommit_ratio", "50") == 0 && knob(VM "overcommit_kbytes") == 0);
  // 2 のあいだは、ほかのプロセスもこの決まりの中なので、いまの約束から 400 MB の余りを作っておく (スワップだけで
  // それより余るなら、スワップの分だけ。0 は「ratio で」になるので 1)
  char room[32];
  long kbytes = mi("Committed_AS") - mi("SwapTotal") + 400000;
  sprintf(room, "%ld", kbytes > 1 ? kbytes : 1);
  check("2", set(VM "overcommit_kbytes", room) == 0 && set(VM "overcommit_memory", "2") == 0);
  // 残りの 6 割: 1 つは入り、2 つめと fork は入らない
  size_t left = (size_t)(mi("CommitLimit") - mi("Committed_AS")) * 1024 / 10 * 6 & -4096UL;
  p = mmap(0, left, RW, PA, -1, 0);
  check("2: fits", p != MAP_FAILED);
  check("2: too much", nomem(mmap(0, left, RW, PA, -1, 0), left));
  check("2: noreserve too", nomem(mmap(0, left, RW, PA | MAP_NORESERVE, -1, 0), left));
  check("2: read only", fine(mmap(0, left, PROT_READ, PA, -1, 0), left));
  check("2: brk", at(b + left) == b);
  k = fork();
  if (!k)
    _exit(0);
  check("2: fork", k == -1 && errno == ENOMEM);
  if (k > 0)
    waitpid(k, 0, 0);
  munmap(p, left);
  k = fork();
  if (!k)
    _exit(7);
  int st = 0;
  waitpid(k, &st, 0);
  check("2: fork after unmap", WIFEXITED(st) && WEXITSTATUS(st) == 7);
  check("0 again", set(VM "overcommit_memory", "0") == 0 && set(VM "overcommit_ratio", "50") == 0);
  printf("%d failed\n", fails);
  return fails;
}
