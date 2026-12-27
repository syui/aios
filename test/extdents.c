// ext4 の大きなディレクトリの getdents64 (カーネル: htree.rs の dir_from): 名前をみな 1 回ずつ、位置の順に読めるか、どの大きさの
// バッファでも、どの位置から読みついでも同じか、読みながら消しても飛ばさないか、読むあいだにヒープを使わないか。前は、読むたびに
// 名前ぜんぶの並びを作っていたので、15 万の名前で 14 MB のひとかたまりがいり、取れなければカーネルが止まった (dir-list-heap)。
// 置く所 (ext4) は引数か HOME。Linux でも通る (ヒープの検査は aios だけ)
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/vfs.h>
#include <unistd.h>

#define N 30000
#define NAME "a-name-as-long-as-most-%06d"
static int fails;
#define OK(c, ...) do { if (!(c)) { fails++; printf("FAIL " __VA_ARGS__); puts(""); } } while (0)

struct ent { unsigned long ino; long off; unsigned short len; unsigned char type; char name[]; };
static char dir[256], buf[4 << 20], seen[N];
static long at[N + 3];

static long dents(int fd, void *b, long n) { return syscall(SYS_getdents64, fd, b, n); }

// はじめから、size バイトずつ。読んだ数 (. と .. も)。位置は後もどりしない。ino に inode の足し算
static long all(long size, unsigned long *sum) {
  int fd = open(dir, O_RDONLY | O_DIRECTORY);
  long n = 0, k, last = -1;
  memset(seen, 0, sizeof seen);
  *sum = 0;
  while ((k = dents(fd, buf, size)) > 0)
    for (long o = 0; o < k; n++) {
      struct ent *e = (void *)(buf + o);
      int i = -1;
      if (e->off <= last && last != 0x7fffffffffffffff) OK(0, "position goes back: %lx after %lx", e->off, last);
      last = e->off;
      if (n < N + 3) at[n] = e->off;
      if (sscanf(e->name, NAME, &i) == 1 && i >= 0 && i < N) seen[i]++;
      *sum += e->ino * (e->type + 1);
      o += e->len;
    }
  OK(k == 0, "getdents64 of %ld bytes: %s", size, strerror(errno));
  OK(dents(fd, buf, size) == 0, "again after the end");
  close(fd);
  return n;
}

static long most(void) {
  char b[4096], *p;
  int fd = open("/proc/ai/mem", O_RDONLY);
  long n = fd < 0 ? 0 : read(fd, b, sizeof b - 1);
  if (fd >= 0) close(fd);
  b[n > 0 ? n : 0] = 0;
  return (p = strstr(b, "\"used\":")) ? atol(p + 7) : 0;
}

int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IONBF, 0);
  snprintf(dir, sizeof dir, "%s/extdents.XXXXXX", argc > 1 ? argv[1] : getenv("HOME") ?: "");
  if (!mkdtemp(dir)) return perror("mkdtemp"), 1;
  struct statfs fs;
  statfs(dir, &fs);
  if (fs.f_type != 0xef53) printf("  (not ext4: %lx)\n", (long)fs.f_type);
  int d = open(dir, O_RDONLY | O_DIRECTORY), made = 0;
  char p[300], first[300];
  unsigned long sum, sum2;
  // 1 ブロックのうち (索引がない)
  for (; made < 40; made++) snprintf(p, sizeof p, NAME, made), close(openat(d, p, O_CREAT | O_WRONLY, 0600));
  OK(all(65536, &sum) == 42, "42 names in one block");
  OK(all(300, &sum2) == 42 && sum == sum2, "and with a small buffer");
  // 6 万までのリンク: inode を使いすぎない
  snprintf(first, sizeof first, NAME, 0);
  for (; made < N; made++) {
    snprintf(p, sizeof p, NAME, made);
    if (linkat(d, first, d, p, 0)) { OK(0, "link %d: %s", made, strerror(errno)); break; }
  }
  long n = all(65536, &sum);
  int twice = 0, none = 0;
  for (int i = 0; i < made; i++) twice += seen[i] > 1, none += !seen[i];
  OK(n == made + 2 && !twice && !none, "%ld of %d names, %d twice, %d never", n, made + 2, twice, none);
  static long was[N + 3];
  memcpy(was, at, sizeof was);
  // 4 MiB は、みな入る大きさ (Linux は 1 回で、aios は 32 KiB ずつ: file::DENTS_MAX)
  for (int s = 0; s < 4; s++) {
    long size = (long[]){64, 2048, 9999, sizeof buf}[s];
    OK(all(size, &sum2) == n && sum == sum2 && !memcmp(was, at, n * sizeof *at), "the same with %ld bytes at a time", size);
  }
  // 入らない大きさは EINVAL で、位置は動かない
  int fd = open(dir, O_RDONLY | O_DIRECTORY);
  OK(dents(fd, buf, 20) == -1 && errno == EINVAL && lseek(fd, 0, SEEK_CUR) == 0, "a buffer too small");
  // どの位置からでも、つぎの名前から
  for (int i = 0; i + 1 < n; i += 997) {
    lseek(fd, was[i], SEEK_SET);
    long k = dents(fd, buf, 2048);
    OK(k > 0 && ((struct ent *)buf)->off == was[i + 1], "from position %d", i);
  }
  // 終わりまで読んだ口を開いたままにしても、並びを覚えておかない
  long before = most();
  int fds[20];
  for (int i = 0; i < 20; i++) {
    fds[i] = open(dir, O_RDONLY | O_DIRECTORY);
    while (dents(fds[i], buf, sizeof buf) > 0) {}
    lseek(fds[i], 0, SEEK_SET);
    dents(fds[i], buf, sizeof buf);
  }
  long used = most() - before;
  OK(used < 4 << 20, "20 open listings hold %ld bytes of the kernel heap", used);
  for (int i = 0; i < 20; i++) close(fds[i]);
  // 読みながら消す (rm -r): はじめからあって、まだ消していないものは飛ばさない
  lseek(fd, 0, SEEK_SET);
  long k, gone = 0;
  while ((k = dents(fd, buf, 4096)) > 0)
    for (long o = 0; o < k;) {
      struct ent *e = (void *)(buf + o);
      if (e->name[0] != '.') gone += !unlinkat(d, e->name, 0);
      o += e->len;
    }
  OK(gone == made, "removed %ld of %d while reading", gone, made);
  OK(all(65536, &sum) == 2, "empty again");
  OK(rmdir(dir) == 0, "rmdir: %s", strerror(errno));
  OK(dents(fd, buf, 4096) == -1 || lseek(fd, 0, SEEK_SET) == 0, "a removed directory");
  OK(dents(fd, buf, 4096) == -1 && errno == ENOENT, "a removed directory is ENOENT");
  printf("extdents: %d failed\n", fails);
  return fails != 0;
}
