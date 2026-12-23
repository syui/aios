// ディスクへの要求がいくつも並んでいるとき、中身がまざらないか、前の書きより古いものを読まないか。aios の中で、Linux でも動く
// (zig cc -target aarch64-linux-musl -O2 -static -o diskmix test/diskmix.c)。
//   前の aios のドライバは要求を 1 度に 1 つずつ出したので、来た順にしか終わらなかった。並べて出す (blkq.rs) と、同じところの
//   読みと書きを、ドライバが順にしなければならない。
//   diskmix [-t THREADS] [-s SECONDS] [-e SECTOR] [-o MB] [FILE]
//     FILE はディスク (/dev/vdb など。はじめの 32 MiB をこわす) かファイル。なければ、いまのところに作って、おわりに消す
//     -o は、FILE のその MB から先を使う (ファイルシステムのうしろのあいているところなど)
//     -e は、読めないセクタ (QEMU の blkdebug の inject-error): 使うところのはじめから数えて。そこを読むものだけが EIO になること
// 32 MiB を 64 KiB の組に分け、組ごとに書くスレッドは 1 つ。どのセクタにも (セクタの番号, 何回めの書きか) を入れる。読むほうは、
// どこからでも 1 MiB まで: 番号が合うこと、読みはじめる前に終わっていた書きより古くないこと、まだ出していないものでないこと
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

#define SEC 512
#define PAGE 4096
#define GROUP 65536
#define GROUPS 512
#define SIZE ((size_t)GROUP * GROUPS)
#define MAXIO (1 << 20)

static int fd, threads = 8, seconds = 5;
static long bad_sector = -1;
static off_t base;
static atomic_uint issued[SIZE / SEC], landed[SIZE / SEC];
static atomic_long reads, writes, syncs, wrong, errors, expected;
static atomic_int stop;

static void fail(const char *what, long sector, unsigned got, unsigned lo, unsigned hi) {
  if (atomic_fetch_add(&wrong, 1) < 10) printf("diskmix: %s at sector %ld: %u, want %u to %u\n", what, sector, got, lo, hi);
}

static unsigned rnd(unsigned *s) {
  *s ^= *s << 13;
  *s ^= *s >> 17;
  return *s ^= *s << 5;
}

static void fill(char *b, long sector, int n, unsigned gen) {
  for (int i = 0; i < n; i++) {
    uint32_t *w = (uint32_t *)(b + i * SEC);
    for (int k = 0; k < SEC / 4; k += 2) w[k] = sector + i, w[k + 1] = gen;
  }
}

static void put(int me, char *b, unsigned *s) {
  // 自分の組の中の、ページにそろった 1 から 16 ページ
  long g = (long)(rnd(s) % (GROUPS / threads)) * threads + me;
  int first = rnd(s) % 16, n = 1 + rnd(s) % (16 - first);
  long sector = g * (GROUP / SEC) + first * (PAGE / SEC);
  int secs = n * (PAGE / SEC);
  if (bad_sector >= sector && bad_sector < sector + secs) return;
  unsigned gen = 0;
  for (int i = 0; i < secs; i++) {
    unsigned x = atomic_load(&issued[sector + i]);
    if (x > gen) gen = x;
  }
  gen++;
  for (int i = 0; i < secs; i++) atomic_store(&issued[sector + i], gen);
  fill(b, sector, secs, gen);
  ssize_t r;
  if (rnd(s) & 1) {
    // ばらばらのメモリから (いくつものかたまりの要求)
    struct iovec v[16];
    for (int i = 0; i < n; i++) v[i] = (struct iovec){b + i * PAGE, PAGE};
    r = pwritev(fd, v, n, base + sector * SEC);
  } else {
    r = pwrite(fd, b, n * PAGE, base + sector * SEC);
  }
  int e = errno;
  if (r != n * PAGE) {
    if (atomic_fetch_add(&errors, 1) < 10) printf("diskmix: write at sector %ld: %zd (%s)\n", sector, r, r < 0 ? strerror(e) : "short");
    return;
  }
  for (int i = 0; i < secs; i++) atomic_store(&landed[sector + i], gen);
  atomic_fetch_add(&writes, 1);
}

static void get(char *b, unsigned *s) {
  static _Thread_local unsigned lo[MAXIO / SEC];
  int n = rnd(s) % 4 ? 1 + rnd(s) % 8 : 1 + rnd(s) % (MAXIO / PAGE);
  long page = rnd(s) % (SIZE / PAGE - n + 1), sector = page * (PAGE / SEC);
  int secs = n * (PAGE / SEC);
  int poison = bad_sector >= sector && bad_sector < sector + secs;
  for (int i = 0; i < secs; i++) lo[i] = atomic_load(&landed[sector + i]);
  ssize_t r = pread(fd, b, n * PAGE, base + page * PAGE);
  int e = errno;
  if (poison) {
    if (r == n * PAGE) fail("a bad sector was read", bad_sector, 0, 0, 0);
    atomic_fetch_add(&expected, 1);
    return;
  }
  if (r != n * PAGE) {
    if (atomic_fetch_add(&errors, 1) < 10) printf("diskmix: read at sector %ld: %zd (%s)\n", sector, r, r < 0 ? strerror(e) : "short");
    return;
  }
  for (int i = 0; i < secs; i++) {
    uint32_t *w = (uint32_t *)(b + i * SEC);
    unsigned hi = atomic_load(&issued[sector + i]), gen = w[1];
    for (int k = 0; k < SEC / 4; k += 2) {
      if (w[k] != sector + i) {
        fail("another sector's data", sector + i, w[k], sector + i, sector + i);
        break;
      }
      // 書いているとちゅうのページは、前のものとまざってよい (セクタの中は、ディスクならまざらない。キャッシュはまざる)
      if (w[k + 1] < gen) gen = w[k + 1];
      if (w[k + 1] > hi) fail("a write that was not made", sector + i, w[k + 1], lo[i], hi);
    }
    if (gen < lo[i]) fail("old data", sector + i, gen, lo[i], hi);
  }
  atomic_fetch_add(&reads, 1);
}

static void *work(void *a) {
  int me = (int)(long)a;
  unsigned s = 0x9e3779b9u * (me + 1) + time(0);
  char *b;
  if (posix_memalign((void **)&b, PAGE, MAXIO)) return 0;
  while (!atomic_load(&stop)) {
    unsigned k = rnd(&s) % 64;
    if (k == 0) {
      if (fsync(fd) < 0) {
        if (atomic_fetch_add(&errors, 1) < 10) printf("diskmix: fsync: %s\n", strerror(errno));
      }
      atomic_fetch_add(&syncs, 1);
    } else if (k < 24) {
      put(me, b, &s);
    } else {
      get(b, &s);
    }
  }
  free(b);
  return 0;
}

int main(int argc, char **argv) {
  int c, made = 0;
  while ((c = getopt(argc, argv, "t:s:e:o:")) != -1) {
    if (c == 't') threads = atoi(optarg);
    else if (c == 's') seconds = atoi(optarg);
    else if (c == 'e') bad_sector = atol(optarg);
    else if (c == 'o') base = (off_t)atol(optarg) << 20;
    else return 2;
  }
  char name[64];
  const char *path = argv[optind];
  if (!path) {
    snprintf(name, sizeof name, "diskmix.%d", getpid());
    path = name;
    made = 1;
  }
  if (threads < 1 || threads > 64) return 2;
  fd = open(path, O_RDWR | (made ? O_CREAT : 0) | O_DIRECT, 0600);
  if (fd < 0) fd = open(path, O_RDWR | (made ? O_CREAT : 0), 0600);
  if (fd < 0) return perror(path), 2;
  // はじめの中身 (0 回め)
  char *b;
  if (posix_memalign((void **)&b, PAGE, MAXIO)) return 2;
  for (size_t at = 0; at < SIZE; at += MAXIO) {
    fill(b, at / SEC, MAXIO / SEC, 0);
    if (pwrite(fd, b, MAXIO, base + at) != MAXIO) return perror("diskmix: first write"), 2;
  }
  if (fsync(fd) < 0) return perror("diskmix: first fsync"), 2;
  pthread_t t[64];
  for (long i = 0; i < threads; i++) pthread_create(&t[i], 0, work, (void *)i);
  sleep(seconds);
  atomic_store(&stop, 1);
  for (int i = 0; i < threads; i++) pthread_join(t[i], 0);
  // おわりの中身: どのセクタも、さいごの書き
  bad_sector >= 0 ? (void)0 : (void)posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
  for (size_t at = 0; at < SIZE; at += PAGE) {
    long sector = at / SEC;
    if (bad_sector >= sector && bad_sector < sector + PAGE / SEC) continue;
    if (pread(fd, b, PAGE, base + at) != PAGE) {
      atomic_fetch_add(&errors, 1);
      continue;
    }
    for (int i = 0; i < PAGE / SEC; i++) {
      uint32_t *w = (uint32_t *)(b + i * SEC);
      unsigned want = atomic_load(&landed[sector + i]);
      if (w[0] != sector + i || w[1] != want) fail("the last data", sector + i, w[1], want, want);
    }
  }
  close(fd);
  if (made) unlink(path);
  printf("diskmix: %ld reads, %ld writes, %ld syncs in %d s, %ld bad sector reads, %ld errors, %ld wrong\n", reads, writes, syncs, seconds, expected, errors, wrong);
  printf("diskmix: %d failed\n", (errors || wrong) ? 1 : 0);
  return errors || wrong ? 1 : 0;
}
