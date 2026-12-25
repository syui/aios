// 途中からさわれない入れ物の read / write (Linux の copy_from_user と copy_to_user は、さわれないところの前まで写す):
// ふつうのファイルは、さわれる分を読み書きしてその数を返し、位置もその分だけ進む。1 バイトもさわれなければ EFAULT。
// /dev/null は入れ物を見ない。/dev/zero、/dev/urandom、/proc のファイルも、さわれる分まで。パイプは、まるごとさわれる箱
// (1 ページ) まで (readv / writev は test/chosen.c の pipe-fault)
//   ./partio [DIR...]   DIR (なければ /tmp) にファイルを作る
// とても長い読み書き: 1 回は MAX_RW_COUNT (0x7ffff000) まで、ユーザーの番地からはみ出せば中身より先に EFAULT、シグナルが来たら
// そこまで (/dev/zero は 1 ページごとに見る)
// test/ldiff.sh partio で Linux とくらべる。CI (vm-ctests) では、下の want とちがえば 1
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

#define P 4096L
static int bad;
static char *m, *end;  // 2 ページあって、その先はさわれない
static char buf[64 * P];

static void t(const char *what, long want, long r) {
  long got = r < 0 ? -errno : r;
  printf("%s: %ld%s\n", what, got, got < 0 ? strerrorname_np(-got) : "");
  if (got != want) { printf("  <- want %ld\n", want); bad++; }
}

static void file(const char *dir) {
  char n[4096];
  snprintf(n, sizeof n, "%s/partio.%d", dir, getpid());
  int f = open(n, O_RDWR | O_CREAT | O_TRUNC, 0600);
  if (f < 0) { t("open", 0, -1); return; }
  unlink(n);
  struct iovec a[3] = {{m, 50}, {end - 100, 200}, {m, 30}}, b[2] = {{m, 50}, {end, 200}};
  memset(m, 'x', 2 * P);
  // 書く
  t("write 100 of 200", 100, write(f, end - 100, 200));
  t("  the position", 100, lseek(f, 0, SEEK_CUR));
  t("write 4196 of 8192", 4196, write(f, end - P - 100, 2 * P));
  t("writev 50 100/200 30", 150, writev(f, a, 3));
  t("writev 50 0/200", 50, writev(f, b, 2));
  t("write of nothing", -EFAULT, write(f, end, 10));
  t("  the position", 100 + 4196 + 150 + 50, lseek(f, 0, SEEK_CUR));
  t("pwrite 100 of 200", 100, pwrite(f, end - 100, 200, 5000));
  t("pwritev 50 100/200 30", 150, pwritev(f, a, 3, 6000));
  t("pwrite of nothing", -EFAULT, pwrite(f, end, 10, 9000));
  struct stat st;
  fstat(f, &st);
  t("  the size", 6150, st.st_size);
  t("  what is there", 6150, pread(f, buf, sizeof buf, 0));
  long x = 0;
  for (int i = 0; i < 6150; i++) x += buf[i] == 'x';
  t("  written bytes", 100 + 4196 + 150 + 50 + 100 + 150, x);
  // 読む
  for (int i = 0; i < 6000; i++) buf[i] = 'a' + i % 26;
  pwrite(f, buf, 6000, 0);
  lseek(f, 0, SEEK_SET);
  t("read 100 of 200", 100, read(f, end - 100, 200));
  t("  the bytes", 0, memcmp(end - 100, buf, 100));
  t("  the position", 100, lseek(f, 0, SEEK_CUR));
  t("readv 50 100/200 30", 150, readv(f, a, 3));
  t("  the bytes", 0, memcmp(m, buf + 100, 50) || memcmp(end - 100, buf + 150, 100));
  t("readv 50 0/200", 50, readv(f, b, 2));
  t("read into nothing", -EFAULT, read(f, end, 10));
  t("  the position", 300, lseek(f, 0, SEEK_CUR));
  t("pread 4196 of 8192", 4196, pread(f, end - P - 100, 2 * P, 7));
  t("  the bytes", 0, memcmp(end - P - 100, buf + 7, P + 100));
  t("preadv 50 100/200 30", 150, preadv(f, a, 3, 0));
  t("pread into nothing", -EFAULT, pread(f, end, 10, 0));
  t("read at the end of the file", 0, pread(f, end, 10, 100000));
  // 大きな write (64 KiB より多い) も
  char *big = mmap(0, 65 * P, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  mprotect(big + 40 * P, 25 * P, PROT_NONE);
  t("write 40 pages of 65", 40 * P - 9, pwrite(f, big + 9, 65 * P - 9, 0));
  t("read 40 pages of 65", 40 * P - 9, pread(f, big + 9, 65 * P - 9, 0));
  munmap(big, 65 * P);
  close(f);
}

static void pipes(void) {
  int p[2];
  char *big = mmap(0, 4 * P, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  if (pipe2(p, O_NONBLOCK)) return t("pipe2", 0, -1);
  mprotect(big + 3 * P, P, PROT_NONE);
  char *at = big + 3 * P - 6000;  // 6000 バイトさわれる
  memset(big, 'p', 3 * P);
  t("a pipe: write 8192, 6000 of them there", P, write(p[1], at, 2 * P));
  t("  4 of 8", -EFAULT, write(p[1], big + 3 * P - 4, 8));
  t("  and more", 2 * P, write(p[1], big, 2 * P));
  t("  read 8192 into 6000", P, read(p[0], at, 2 * P));
  t("  into 100", -EFAULT, read(p[0], big + 3 * P - 100, 200));
  t("  100 of 100", 100, read(p[0], big + 3 * P - 100, 100));
  t("  the rest", 2 * P - 100, read(p[0], buf, sizeof buf));
  t("  small ones", 4, write(p[1], "abcd", 4));
  t("  into 2 of 8", -EFAULT, read(p[0], big + 3 * P - 2, 8));
  t("  into 5 of 8", 4, read(p[0], big + 3 * P - 5, 8));
  close(p[0]), close(p[1]);
  munmap(big, 4 * P);
}

static volatile int rang;
static void ring(int s) { rang = 1; }

static void huge(const char *dir) {
  const size_t T = 1L << 40, MAX = 0x7ffff000;
  char n[4096];
  snprintf(n, sizeof n, "%s/partio.%d", dir, getpid());
  // 1 TiB 先もユーザーの番地に入る低いところに (2 ページあって、その先はさわれない)
  char *m = mmap((void *)(1L << 40), 3 * P, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  mprotect(m + 2 * P, P, PROT_NONE);
  int f = open(n, O_RDWR | O_CREAT | O_TRUNC, 0600), nul = open("/dev/null", O_RDWR), z = open("/dev/zero", O_RDWR);
  unlink(n);
  struct iovec a[3] = {{m, T}, {m, T}, {m, 5}}, one = {m, T}, neg[2] = {{m, 1}, {m, -1}}, out[2] = {{m, 1}, {(void *)-4096L, 8192}};
  t("write 1 TiB to /dev/null", MAX, write(nul, m, T));
  t("pwrite 1 TiB to /dev/null", MAX, pwrite(nul, m, T, 7));
  t("writev 1 TiB twice to /dev/null", MAX, writev(nul, a, 3));
  t("pwritev 1 TiB to /dev/null", MAX, pwritev(nul, &one, 1, 7));
  t("pwrite 1 TiB to /dev/zero", MAX, pwrite(z, m, T, 7));
  t("write -1 to /dev/null", -EFAULT, write(nul, m, -1));
  t("pwrite -1 to /dev/null", -EFAULT, pwrite(nul, m, -1, 0));
  t("writev -1", -EINVAL, writev(nul, neg, 2));
  t("writev past the user addresses", -EFAULT, writev(nul, out, 2));
  t("write 1 TiB to a file", 2 * P, write(f, m, T));
  t("pwrite 1 TiB to a file", 2 * P, pwrite(f, m, T, 0));
  t("write -1 to a file", -EFAULT, write(f, m, -1));
  t("read 1 TiB from a file", 2 * P, pread(f, m, T, 0));
  t("read -1 from a file", -EFAULT, read(f, m, -1));
  t("pread -1 from a file", -EFAULT, pread(f, m, -1, 0));
  t("read past the user addresses", -EFAULT, read(f, (void *)-4096L, 1));
  t("pread, the position and the length overflow", -EINVAL, pread(f, m, 4096, INT64_MAX - 5));
  t("pwrite, the position and the length overflow", -EINVAL, pwrite(f, m, 4096, INT64_MAX - 5));
  t("read 1 TiB from /dev/zero", 2 * P, read(z, m, T));
  t("read -1 from /dev/zero", -EFAULT, read(z, m, -1));
  t("read -1 from /dev/null", -EFAULT, read(nul, m, -1));
  int u = open("/dev/urandom", O_RDWR);
  t("write to /dev/urandom", 2 * P, write(u, m, T));
  t("write nothing to /dev/urandom", -EFAULT, write(u, m + 2 * P, 10));
  close(u);
  // 2 MiB を 512 回写した 1 GiB へ読むとちゅうで SIGALRM
  const size_t B = 2 << 20, all = 512 * B;
  ftruncate(f, B);
  char *g = mmap(0, all, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
  for (size_t o = 0; o < all; o += B) mmap(g + o, B, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED | MAP_POPULATE, f, 0);
  struct sigaction s = {.sa_handler = ring, .sa_flags = SA_RESTART};
  sigaction(SIGALRM, &s, 0);
  for (int how = 0; how < 2; how++) {
    // いそがしいと、読みはじめる前や読みおわったあとに来るので、何度か
    int part = 0;
    for (int i = 0; i < 20 && !part; i++) {
      rang = 0;
      ualarm(3000, 0);
      long r = how ? pread(z, g, all, 0) : read(z, g, all);
      part = rang && r > 0 && r < (long)all && r % P == 0;
      while (!rang) usleep(100);
    }
    t(how ? "pread /dev/zero and a signal: a part" : "read /dev/zero and a signal: a part", 1, part);
  }
  munmap(g, all);
  munmap(m, 3 * P);
  close(f), close(nul), close(z);
}

int main(int c, char **v) {
  setvbuf(stdout, 0, _IONBF, 0);
  m = mmap(0, 3 * P, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  end = m + 2 * P;
  mprotect(end, P, PROT_NONE);
  if (c < 2) file("/tmp");
  for (int i = 1; i < c; i++) file(v[i]);
  pipes();
  huge(c < 2 ? "/tmp" : v[1]);
  struct iovec a[2] = {{m, 50}, {end, 200}};
  int f = open("/dev/null", O_RDWR);
  t("/dev/null write", 200, write(f, end - 100, 200));
  t("/dev/null writev", 250, writev(f, a, 2));
  close(f);
  f = open("/dev/zero", O_RDWR);
  t("/dev/zero write", 200, write(f, end, 200));
  t("/dev/zero read", 100, read(f, end - 100, 200));
  t("/dev/zero readv", 50, readv(f, a, 2));
  t("/dev/zero read into nothing", -EFAULT, read(f, end, 200));
  close(f);
  f = open("/dev/urandom", O_RDONLY);
  t("/dev/urandom read", 100, read(f, end - 100, 200));
  t("/dev/urandom read into nothing", -EFAULT, read(f, end, 200));
  close(f);
  f = open("/proc/self/status", O_RDONLY);
  t("/proc read", 100, read(f, end - 100, 200));
  t("/proc read into nothing", -EFAULT, read(f, end, 200));
  memcpy(buf, end - 100, 100);
  t("/proc read the rest", 1, read(f, buf + 100, 5) == 5);
  t("  it goes on", 0, pread(f, buf + 1000, 105, 0) != 105 || memcmp(buf, buf + 1000, 105));
  close(f);
  printf("partio: %d failed\n", bad);
  return bad != 0;
}
