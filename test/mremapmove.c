// mremap で動かしたあとの中身と種類 (カーネル: syscall.rs の sys_mremap と vm.rs の move_area)。
//   私有のファイルの写し  動いても、まだ触れていないところと伸びたところはファイルの中身、書いたところは書いたもの
//   共有のファイルの写し  動いてもファイルと同じページ (伸びたところも)。共有の無名のものは fork した子と同じページのまま
//   old_len が 0          共有の写しをもう 1 つ (私有なら EINVAL)
//   MREMAP_DONTUNMAP      古いところは残って空 (無名なら 0) に。大きさを変えれば EINVAL
//   MREMAP_FIXED          行き先を外してから。番地と重なりのたしかめ、縮めながら動かす、いくつもの領域 (Linux 6.17 から)
//   fork したあと         親が動かしても、子のものは変わらない (COW)
// cc -O2 -o mremapmove test/mremapmove.c && ./mremapmove [DIR]   (Linux でも通る)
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

#ifndef MREMAP_DONTUNMAP
#define MREMAP_DONTUNMAP 4
#endif

static int n, fail;
static size_t P;

static void ok(const char *what, int good) {
  n++;
  if (!good) {
    fail++;
    printf("FAIL %s (errno %d)\n", what, errno);
  }
}

static char *mr(void *old, size_t a, size_t b, int flags, void *to) {
  errno = 0;
  return (char *)syscall(SYS_mremap, old, a, b, flags, to);
}

static void no(const char *what, char *r, int err) {
  ok(what, r == MAP_FAILED && errno == err);
}

/// k ページのファイル: i ページ目はみな 'a' + i
static int file(const char *dir, int k) {
  char path[256], buf[65536];
  snprintf(path, sizeof path, "%s/mremapmove.XXXXXX", dir);
  int fd = mkstemp(path);
  if (fd < 0) {
    perror(path);
    exit(1);
  }
  unlink(path);
  for (int i = 0; i < k; i++) {
    memset(buf, 'a' + i, P);
    if (write(fd, buf, P) != (ssize_t)P) exit(1);
  }
  return fd;
}

/// 先に、ちょうど空いていない (となりに見張りがある) k ページの写し
static char *guarded(int k, int prot, int flags, int fd, off_t off) {
  char *r = mmap(0, (k + 1) * P, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  return mmap(r, k * P, prot, flags | MAP_FIXED, fd, off);
}

static char *hole(int k) {
  return mmap(0, k * P, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
}

static int faults(char *p, int write) {
  pid_t c = fork();
  if (!c) {
    if (write) *(volatile char *)p = 1;
    else (void)*(volatile char *)p;
    _exit(0);
  }
  int st;
  waitpid(c, &st, 0);
  return WIFSIGNALED(st) ? WTERMSIG(st) : 0;
}

int main(int argc, char **argv) {
  const char *dir = argc > 1 ? argv[1] : "/tmp";
  P = sysconf(_SC_PAGESIZE);
  int fd = file(dir, 6);
  const int RW = PROT_READ | PROT_WRITE;

  // 私有のファイル: ファイルの 1 ページ目から 2 ページ。はじめだけ書いて、伸ばして動かす
  char *p = guarded(2, RW, MAP_PRIVATE, fd, P);
  p[0] = 'X';
  char *q = mr(p, 2 * P, 4 * P, MREMAP_MAYMOVE, 0);
  ok("private file moves", q != MAP_FAILED && q != p);
  ok("private file: written page", q[0] == 'X' && q[1] == 'b');
  ok("private file: untouched page", q[P] == 'c');
  ok("private file: grown pages", q[2 * P] == 'd' && q[4 * P - 1] == 'e');
  ok("private file: old place is gone", faults(p, 0) == 11);
  munmap(q, 4 * P);

  // ファイルの終わりより先まで伸ばす: そこは SIGBUS
  p = guarded(1, RW, MAP_PRIVATE, fd, 5 * P);
  q = mr(p, P, 3 * P, MREMAP_MAYMOVE, 0);
  ok("past the end of the file", q != MAP_FAILED && q[0] == 'f' && faults(q + P, 0) == 7);
  munmap(q, 3 * P);

  // 共有のファイル
  p = guarded(2, RW, MAP_SHARED, fd, 0);
  p[P] = 'Y';
  no("shared file, not allowed to move", mr(p, 2 * P, 4 * P, 0, 0), ENOMEM);
  q = mr(p, 2 * P, 4 * P, MREMAP_MAYMOVE, 0);
  ok("shared file moves", q != MAP_FAILED && q[0] == 'a' && q[P] == 'Y');
  char c = 0;
  if (q != MAP_FAILED) {
    q[3 * P] = 'Z';
    ok("shared file: grown page reaches the file", pread(fd, &c, 1, 3 * P) == 1 && c == 'Z');
    ok("shared file: write to the file is seen", pwrite(fd, "W", 1, 0) == 1 && q[0] == 'W');
    // もう 1 つ (old_len 0)
    char *d = mr(q + P, 0, 2 * P, MREMAP_MAYMOVE, 0);
    ok("second mapping of a shared file", d != MAP_FAILED && d != q && d[0] == 'Y' && q[P] == 'Y');
    if (d != MAP_FAILED) {
      d[1] = 'V';
      ok("second mapping is the same page", q[P + 1] == 'V');
      munmap(d, 2 * P);
    }
    // 書いたものは、動かしたあとも msync と閉じたあとに残る
    ok("msync after a move", msync(q, 4 * P, MS_SYNC) == 0);
    munmap(q, 4 * P);
  }
  p = guarded(1, RW, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  no("second mapping of a private area", mr(p, 0, P, MREMAP_MAYMOVE, 0), EINVAL);

  // 共有の無名: 子と同じページのまま動く
  p = guarded(2, RW, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  p[0] = 1;
  int go[2], back[2];
  if (pipe(go) || pipe(back)) return 1;
  pid_t k = fork();
  if (!k) {
    char b;
    if (read(go[0], &b, 1) != 1) _exit(1);
    b = p[0] == 7 && p[P] == 8;
    p[1] = 9;
    if (write(back[1], &b, 1) != 1) _exit(1);
    _exit(0);
  }
  q = mr(p, 2 * P, 2 * P, MREMAP_MAYMOVE | MREMAP_FIXED, hole(2));
  ok("shared anonymous moves", q != MAP_FAILED && q[0] == 1);
  if (q != MAP_FAILED) q[0] = 7, q[P] = 8;
  char b = 0;
  ok("go", write(go[1], "g", 1) == 1 && read(back[0], &b, 1) == 1);
  ok("shared anonymous: the child sees it", b == 1);
  ok("shared anonymous: we see the child's", q != MAP_FAILED && q[1] == 9);
  waitpid(k, 0, 0);
  if (q != MAP_FAILED) {
    char *d = mr(q, 0, 2 * P, MREMAP_MAYMOVE, 0);
    ok("second mapping of shared memory", d != MAP_FAILED && d[0] == 7 && d[P] == 8);
    if (d != MAP_FAILED) {
      d[2] = 5;
      ok("second mapping of shared memory is the same", q[2] == 5);
      munmap(d, 2 * P);
    }
    munmap(q, 2 * P);
  }

  // MREMAP_DONTUNMAP
  p = mmap(0, 2 * P, RW, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  p[0] = 1, p[P] = 2;
  q = mr(p, 2 * P, 2 * P, MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0);
  ok("dontunmap", q != MAP_FAILED && q != p && q[0] == 1 && q[P] == 2);
  ok("dontunmap: old place is empty", p[0] == 0 && p[P] == 0);
  p[0] = 3;
  ok("dontunmap: old place is apart", q[0] == 1);
  no("dontunmap without maymove", mr(p, P, P, MREMAP_DONTUNMAP, 0), EINVAL);
  no("dontunmap and another size", mr(p, P, 2 * P, MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0), EINVAL);
  char *h = hole(2);
  ok("dontunmap at a fixed place", mr(q, 2 * P, 2 * P, MREMAP_MAYMOVE | MREMAP_DONTUNMAP | MREMAP_FIXED, h) == h && h[P] == 2 && q[P] == 0);
  munmap(h, 2 * P), munmap(p, 2 * P), munmap(q, 2 * P);

  // MREMAP_FIXED のたしかめ
  p = mmap(0, 4 * P, RW, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  for (int i = 0; i < 4; i++) p[i * P] = i + 1;
  h = hole(8);
  no("fixed without maymove", mr(p, P, P, MREMAP_FIXED, h), EINVAL);
  no("fixed, unaligned", mr(p, P, P, MREMAP_MAYMOVE | MREMAP_FIXED, h + 1), EINVAL);
  no("fixed, overlapping", mr(p, 2 * P, 2 * P, MREMAP_MAYMOVE | MREMAP_FIXED, p + P), EINVAL);
  no("fixed, past the end of the addresses", mr(p, P, P, MREMAP_MAYMOVE | MREMAP_FIXED, (void *)-P), EINVAL);
  no("too long", mr(p, P, (size_t)1 << 60, MREMAP_MAYMOVE, 0), EINVAL);
  no("fixed, nothing there", mr(h + 8 * P - P, P, P, MREMAP_MAYMOVE | MREMAP_FIXED, (munmap(h + 7 * P, P), h)), EFAULT);
  h = mmap(h, 8 * P, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
  q = mr(p + P, 3 * P, 2 * P, MREMAP_MAYMOVE | MREMAP_FIXED, h);
  ok("fixed and smaller", q == h && q[0] == 2 && q[P] == 3 && p[0] == 1);
  ok("fixed and smaller: the rest is gone", faults(p + P, 0) == 11 && faults(p + 3 * P, 0) == 11);
  q = mr(h, 2 * P, 4 * P, MREMAP_MAYMOVE | MREMAP_FIXED, h + 4 * P);
  ok("fixed and larger", q == h + 4 * P && q[0] == 2 && q[P] == 3 && q[2 * P] == 0 && q[3 * P] == 0);
  munmap(p, P), munmap(h, 8 * P);

  // いくつもの領域 (ちがう許し) を、大きさを変えずに (Linux 6.17 から。前は EFAULT)
  p = mmap(0, 3 * P, RW, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  for (int i = 0; i < 3; i++) p[i * P] = i + 1;
  mprotect(p + P, P, PROT_READ);
  h = hole(3);
  q = mr(p, 3 * P, 3 * P, MREMAP_MAYMOVE | MREMAP_FIXED, h);
  ok("many areas", q == h && q[0] == 1 && q[P] == 2 && q[2 * P] == 3);
  if (q == h) ok("many areas keep their protection", faults(q + P, 1) == 11 && faults(q, 1) == 0 && faults(q + 2 * P, 1) == 0);
  no("many areas, another size", mr(q == h ? q : p, 3 * P, 4 * P, MREMAP_MAYMOVE, 0), EFAULT);
  munmap(h, 3 * P), munmap(p, 3 * P);

  // fork のあと、親が動かして書いても子は前のまま
  p = mmap(0, 2 * P, RW, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  p[0] = 1, p[P] = 2;
  k = fork();
  if (!k) {
    char x;
    if (read(go[0], &x, 1) != 1) _exit(1);
    _exit(p[0] == 1 && p[P] == 2 ? 0 : 1);
  }
  q = mr(p, 2 * P, 2 * P, MREMAP_MAYMOVE | MREMAP_FIXED, hole(2));
  q[0] = 5;
  int st;
  ok("go", write(go[1], "g", 1) == 1);
  waitpid(k, &st, 0);
  ok("the child keeps its own", st == 0 && q[0] == 5 && q[P] == 2);
  munmap(q, 2 * P);

  // 名前と位置 (/proc/self/maps) もついていく
  p = guarded(2, PROT_READ, MAP_PRIVATE, fd, 2 * P);
  q = mr(p, 2 * P, 2 * P, MREMAP_MAYMOVE | MREMAP_FIXED, hole(2));
  char want[64], line[512];
  snprintf(want, sizeof want, "%lx-%lx r--p %08lx", (long)q, (long)(q + 2 * P), (long)(2 * P));
  int seen = 0;
  FILE *f = fopen("/proc/self/maps", "r");
  while (fgets(line, sizeof line, f))
    if (!strncmp(line, want, strlen(want)) && strstr(line, "mremapmove")) seen = 1;
  fclose(f);
  ok("maps shows the file and its offset", seen);
  // mlock をかけたものは、動いてもかかったまま、残した古いところは外れる
  printf("mremapmove: %d checks, %d failed\n", n, fail);
  return fail != 0;
}
