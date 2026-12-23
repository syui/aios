// とても大きな写し: 1 つのプロセスの番地の広さが Linux と同じか (arm64 は 48 ビット、x86_64 は 47 ビット)。
// UE のビルドの道具 (UBA) は、はじめに 1 TB の memfd をまるごと共有で写す (使ったところだけがメモリになる)。
//   memfd        2^32 から 2^46 まで: ftruncate、共有の写し、両はしとまん中に書く、fork した子から見える、別の写しから
//                見える、使ったメモリは触れたページだけ、外す
//   PROT_NONE    予約だけの写し (JIT や GC がする) も同じ広さ。その中の 1 ページだけを使えるように
//   MAP_FIXED    番地の上のほうに置ける。広さをこえる番地は ENOMEM
#define _GNU_SOURCE
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef MAP_FIXED_NOREPLACE
#define MAP_FIXED_NOREPLACE 0x100000
#endif
#ifdef __aarch64__
#define BITS 48
#else
#define BITS 47
#endif

static int fails;
static void check(const char *name, int ok) {
  printf("%s %s\n", ok ? "ok" : "FAIL", name);
  if (!ok)
    fails++;
}

static int shared(int bits) {
  size_t n = 1ul << bits, half = n / 2;
  int fd = memfd_create("big", MFD_CLOEXEC);
  if (fd < 0 || ftruncate(fd, n))
    return printf("  2^%d: ftruncate: %s\n", bits, strerror(errno)), 0;
  char *p = mmap(0, n, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  if (p == MAP_FAILED)
    return printf("  2^%d: mmap: %s\n", bits, strerror(errno)), close(fd), 0;
  p[0] = 1, p[half] = 2, p[n - 1] = 3;
  pid_t c = fork();
  if (!c) {
    p[half + 4096] = 4;
    _exit(p[0] == 1 && p[half] == 2 && p[n - 1] == 3 ? 0 : 1);
  }
  int w = -1;
  waitpid(c, &w, 0);
  struct stat st;
  fstat(fd, &st);
  char *q = mmap(0, 4096, PROT_READ, MAP_SHARED, fd, n - 4096);
  int ok = w == 0 && p[half + 4096] == 4 && q != MAP_FAILED && q[4095] == 3 && st.st_size == (off_t)n && st.st_blocks == 4 * 8;
  if (!ok)
    printf("  2^%d: child %d, sees %d, blocks %ld\n", bits, w, p[half + 4096], (long)st.st_blocks);
  if (q != MAP_FAILED)
    munmap(q, 4096);
  ok &= munmap(p, n) == 0;
  close(fd);
  return ok;
}

int main(void) {
  char name[64];
  for (int b = 32; b < 47; b += 2) {
    snprintf(name, sizeof name, "memfd of 2^%d bytes, all mapped shared", b);
    check(name, shared(b));
  }
  size_t n = 1ul << 46;
  char *p = mmap(0, n, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
  check("reserve 2^46 bytes", p != MAP_FAILED);
  if (p != MAP_FAILED) {
    char *m = p + n / 3 / 4096 * 4096;
    check("use one page in the middle", mprotect(m, 4096, PROT_READ | PROT_WRITE) == 0 && (*m = 7) == 7);
    check("unmap", munmap(p, n) == 0);
  }
  char *at = (char *)(1ul << (BITS - 1)) + (5ul << 30);
  p = mmap(at, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
  check("a page high in the address space", p == at && (p[0] = 1, p[8191] = 2, p[0] + p[8191]) == 3);
  pid_t c = fork();
  if (!c)
    _exit(p == at && (p[1] = 5, p[0] + p[8191]) == 3 ? 0 : 1);
  int w = -1;
  waitpid(c, &w, 0);
  check("and copied by fork", w == 0 && p[1] == 0);
  errno = 0;
  void *q = mmap((void *)(1ul << BITS), 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
  check("beyond the end: ENOMEM", q == MAP_FAILED && errno == ENOMEM);
  int pfd[2];
  check("a pointer beyond the end: EFAULT", pipe(pfd) == 0 && write(pfd[1], (void *)(1ul << BITS), 1) == -1 && errno == EFAULT);
  printf("widemap: %d failed\n", fails);
  return fails != 0;
}
