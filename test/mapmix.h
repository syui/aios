// 1 つのファイルを、write、pwrite、共有の写し、私有の写し、切りつめ、穴あけ、書き出しでまぜて変えても、read にも写しにも、いつも
// 同じ中身が見えるか (Linux と同じ答え)。mapmix.c のほか、mapmix.c を動かせない小さな VM の badext.c と fatfull.c も使う
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define MIX_MAX (64 << 10)
#define MIX_PG 4096

struct mix {
  unsigned char want[MIX_MAX], got[MIX_MAX], *map;
  int fd, app, size, op;
  unsigned rnd;
  const char *path, *what;
};

static unsigned mix_rand(struct mix *m, unsigned n) {
  m->rnd = m->rnd * 1103515245u + 12345u;
  return (m->rnd >> 8) % n;
}

static int mix_same(struct mix *m, const char *who, const unsigned char *p, int from, int n) {
  for (int i = 0; i < n; i++)
    if (p[i] != m->want[from + i]) {
      printf("FAIL mapmix %s: op %d (%s), size %d: %s has %d at %d, not %d\n", m->path, m->op, m->what, m->size, who, p[i], from + i, m->want[from + i]);
      return 0;
    }
  return 1;
}

static int mix_look(struct mix *m) {
  int n = pread(m->fd, m->got, MIX_MAX, 0);
  if (n != m->size) {
    printf("FAIL mapmix %s: op %d (%s): read %d of %d (%s)\n", m->path, m->op, m->what, n, m->size, n < 0 ? strerror(errno) : "short");
    return 0;
  }
  if (!mix_same(m, "read", m->got, 0, n) || !mix_same(m, "the shared mapping", m->map, 0, n)) return 0;
  int at = mix_rand(m, MIX_MAX / MIX_PG) * MIX_PG;
  if (at >= n) return 1;
  unsigned char *p = mmap(NULL, MIX_PG, PROT_READ, MAP_PRIVATE, m->fd, at);
  if (p == MAP_FAILED) return printf("FAIL mapmix %s: mmap: %s\n", m->path, strerror(errno)), 0;
  int ok = mix_same(m, "a private mapping", p, at, n - at < MIX_PG ? n - at : MIX_PG);
  munmap(p, MIX_PG);
  return ok;
}

static volatile int mix_spin;
static void *mix_late(void *forever) {
  while (forever) mix_spin = 1;
  usleep(20000);
  syscall(SYS_exit, 0);
  return 0;
}

// 写しに書いたまま、はじめのスレッドが先に終わり、ほかのスレッドが最後に終わる: 書いたものがファイルに残るか
static int mix_last(const char *path, int forever) {
  int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0600), st = 0;
  static unsigned char b[3 * MIX_PG];
  memset(b, 'a', sizeof b);
  if (fd < 0 || write(fd, b, sizeof b) != sizeof b) return printf("FAIL mapmix %s: %s\n", path, strerror(errno)), 1;
  pid_t k = fork();
  if (!k) {
    pthread_t t;
    unsigned char *m = mmap(NULL, sizeof b, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (m == MAP_FAILED) _exit(1);
    m[1] = 'y', m[2 * MIX_PG + 5] = 'z';
    close(fd);
    if (pthread_create(&t, 0, mix_late, forever ? "" : 0)) _exit(2);
    while (forever && !mix_spin) usleep(100);
    if (forever) _exit(0);
    syscall(SYS_exit, 0);
  }
  waitpid(k, &st, 0);
  fsync(fd);
  int ok = !st && pread(fd, b, sizeof b, 0) == sizeof b && b[0] == 'a' && b[1] == 'y' && b[2 * MIX_PG + 5] == 'z';
  if (!ok) printf("FAIL mapmix %s: the last thread left: status %x, %c %c %c\n", path, st, b[0], b[1], b[2 * MIX_PG + 5]);
  close(fd), unlink(path);
  return !ok;
}

// しくじった数
static int mapmix(const char *dir, unsigned seed, int ops) {
  static struct mix mix;
  struct mix *m = &mix;
  static unsigned char buf[MIX_MAX];
  char path[300];
  snprintf(path, sizeof path, "%s/mapmix.%u", dir, seed);
  memset(m, 0, sizeof *m);
  m->path = path, m->rnd = seed, m->what = "start";
  m->fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0600), m->app = open(path, O_WRONLY | O_APPEND);
  m->map = mmap(NULL, MIX_MAX, PROT_READ | PROT_WRITE, MAP_SHARED, m->fd, 0);
  if (m->fd < 0 || m->app < 0 || m->map == MAP_FAILED) return printf("FAIL mapmix %s: %s\n", path, strerror(errno)), 1;
  int ok = 1;
  for (m->op = 1; ok && m->op <= ops; m->op++) {
    // 小さいもの (ブロックやページのとちゅうで終わる) が多め
    int len = 1 + mix_rand(m, mix_rand(m, 4) ? 700 : 9000), off = mix_rand(m, MIX_MAX), r;
    unsigned char c = 1 + mix_rand(m, 255);
    for (int i = 0; i < len; i++) buf[i] = c + i % 7;
    switch (mix_rand(m, 10)) {
    case 0: case 1: // 終わりの先から書けば、あいだは 0
      m->what = "pwrite";
      if (len > MIX_MAX - off) len = MIX_MAX - off;
      ok = pwrite(m->fd, buf, len, off) == len;
      memcpy(m->want + off, buf, len);
      if (off + len > m->size) m->size = off + len;
      break;
    case 2: case 3:
      m->what = "append";
      if (len > MIX_MAX - m->size) len = MIX_MAX - m->size;
      if (len) ok = write(m->app, buf, len) == len;
      memcpy(m->want + m->size, buf, len);
      m->size += len;
      break;
    case 4: case 5: case 6:
      m->what = "a write to the shared mapping";
      if (!m->size) break;
      off %= m->size;
      if (len > m->size - off) len = m->size - off;
      memcpy(m->map + off, buf, len);
      memcpy(m->want + off, buf, len);
      break;
    case 7:
      m->what = "ftruncate";
      ok = !ftruncate(m->fd, off);
      if (off < m->size) memset(m->want + off, 0, m->size - off);
      m->size = off;
      break;
    case 8: // FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE
      m->what = "a hole";
      r = fallocate(m->fd, 3, off, len);
      ok = !r || errno == EOPNOTSUPP;
      if (!r) memset(m->want + off, 0, len < MIX_MAX - off ? len : MIX_MAX - off);
      break;
    case 9:
      m->what = "writing out";
      r = mix_rand(m, 3);
      ok = !(r == 0 ? msync(m->map, MIX_MAX, MS_SYNC) : r == 1 ? fsync(m->fd) : fdatasync(m->fd));
      if (r == 0) posix_fadvise(m->fd, 0, 0, POSIX_FADV_DONTNEED);
    }
    if (!ok) printf("FAIL mapmix %s: op %d (%s at %d, %d bytes): %s\n", path, m->op, m->what, off, len, strerror(errno));
    ok = ok && mix_look(m);
  }
  // 写しを外して、開きなおしても
  munmap(m->map, MIX_MAX);
  close(m->fd), close(m->app);
  m->fd = open(path, O_RDONLY);
  m->what = "opening again";
  int n = pread(m->fd, m->got, MIX_MAX, 0);
  if (ok && n != m->size) ok = 0, printf("FAIL mapmix %s: %d of %d bytes after opening again\n", path, n, m->size);
  ok = ok && mix_same(m, "read", m->got, 0, n);
  close(m->fd);
  unlink(path);
  for (int i = 0; ok && i < 4; i++) ok = !mix_last(path, i & 1);
  return !ok;
}
