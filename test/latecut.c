// 書いているとちゅうで電源が切れても、ext4 のファイルが約束どおりか (test/latecut.py が QEMU の中で動かす)
//   latecut run DIR     いろいろな書き方をつづける (電源が切れるまで)。fsync できたものは 1 行ずつ標準出力に
//   latecut race DIR    同じく、sync のとちゅうに fsync (ほかの人が書いている途中のファイル)
//   latecut check DIR LIST [OFF]   起こしなおしたあと: LIST (run の出力) のものがみなあり、ほかのものも約束どおりか
// 約束 (Linux の ext4 の data=ordered、delalloc、auto_da_alloc と同じ):
//   fsync と fdatasync ができたものは、中身も大きさもそのまま。どのファイルにも、前の持ち主の中身 (ごみ: 0xee) は見えない。
//   終わりに足していくだけのファイルは、短くなっても、あるところは正しい。rename で置きかえたものは、古いのか新しいのの
//   どちらかがまるごと。ほかは、書いたものか 0
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

enum { B = 4096, MB = 1 << 20 };
static char buf[4 * MB], want[4 * MB];
static int bad;

static uint64_t mix(uint64_t x) {
  x ^= x >> 33, x *= 0xff51afd7ed558ccdull, x ^= x >> 33, x *= 0xc4ceb9fe1a85ec53ull;
  return x ^ x >> 33;
}

static uint64_t rng;
static uint32_t rnd(uint32_t n) { return (rng = mix(rng + 0x9e3779b97f4a7c15ull)) % n; }

// ファイル id の第 ver 版の [off, off + n)。どのブロックも、頭の 8 バイトが版
static void pat(char *p, uint32_t id, uint32_t ver, off_t off, size_t n) {
  uint64_t v = (uint64_t)id << 32 | ver, seed = 0, last = ~0ull;
  while (n) {
    uint64_t block = off / B, at = off % B;
    if (block != last) seed = mix(mix(v) + block), last = block;
    uint64_t w = at < 8 ? v : seed + at / 8 * 0x9e3779b97f4a7c15ull;
    size_t k = 8 - at % 8;
    if (k > n) k = n;
    if (k == 8) memcpy(p, &w, 8);
    else memcpy(p, (char *)&w + at % 8, k);
    p += k, off += k, n -= k;
  }
}

static void die(const char *w) {
  printf("latecut: %s: %s\n", w, strerror(errno));
  fflush(stdout);
  exit(1);
}

static void put(int fd, uint32_t id, uint32_t ver, off_t off, size_t n) {
  pat(buf, id, ver, off, n);
  if (pwrite(fd, buf, n, off) != (ssize_t)n) die("pwrite");
}

static int make(const char *name, int flags) {
  int fd = open(name, O_RDWR | O_CREAT | flags, 0644);
  if (fd < 0) die(name);
  return fd;
}

static void say(const char *f, long a, long b) {
  char l[80];
  int n = snprintf(l, sizeof l, f, a, b);
  if (write(1, l, n) != n) exit(1);
}

// ---- 書く ----

static void synced(int from, int step) {
  for (int i = from;; i += step) {
    char name[32];
    long len = rnd(20) && !from ? 1 + rnd(20000) : 1 + rnd((step > 3 ? 2 : 6) * MB);
    snprintf(name, sizeof name, "s%d", i);
    int fd = make(name, O_EXCL);
    for (long o = 0; o < len; o += MB) put(fd, 1000 + i, 1, o, len - o < MB ? len - o : MB);
    if (from) usleep(rnd(step > 3 ? 300000 : 2500000)); // 書き出しのスレッドが、このファイルを書いている途中に
    if (fsync(fd)) die("fsync");
    close(fd);
    say(from ? "SYNC f %ld %ld\n" : "SYNC s %ld %ld\n", i, len);
    usleep(rnd(60000));
  }
}

static void small(void) { synced(0, 3); } // 小さいファイルを作って fsync、たまに大きいのも
static void late1(void) { synced(1, 3); } // 大きめのものを、書いてからしばらくして fsync
static void late2(void) { synced(2, 3); }

static void logger(void) { // 1 つのファイルに足しては fdatasync
  int fd = make("log", 0);
  for (long i = 0, at = 0;; i++) {
    int n = 20 + rnd(3000);
    put(fd, 2, 1, at, n);
    at += n;
    if (fdatasync(fd)) die("fdatasync");
    say("SYNC l %ld %ld\n", i, at);
    usleep(rnd(50000));
  }
}

static void append(void) { // 大きいファイルをブロックの大きさで足していく (fsync なし)
  for (int i = 0;; i++) {
    char name[32];
    snprintf(name, sizeof name, "a%d", i % 6);
    unlink(name);
    int fd = make(name, O_EXCL);
    long len = (1 + rnd(96)) * MB, n;
    for (long o = 0; o < len; o += n) put(fd, 3, i + 1, o, n = B * (long)(1 + rnd(rnd(4) ? 16 : 256)));
    close(fd);
  }
}

static void replace(void) { // 書いてから rename で置きかえる (fsync なし)
  for (int v = 1;; v++) {
    int fd = make("r.tmp", O_TRUNC);
    for (int o = 0; o < 5; o++) put(fd, 4, v, (long)o * MB, MB);
    close(fd);
    if (rename("r.tmp", "r")) die("rename");
    usleep(rnd(400000));
  }
}

static void rewrite(void) { // 0 に切りつめて書きなおす、途中まで切って足す
  for (int v = 1;; v++) {
    int fd = make("w", O_TRUNC);
    long len = (1 + rnd(12)) * MB;
    for (long o = 0; o < len; o += MB / 4) put(fd, 5, v, o, MB / 4);
    if (rnd(2)) {
      long cut = rnd(len);
      if (ftruncate(fd, cut) || ftruncate(fd, cut + rnd(MB))) die("ftruncate");
    }
    close(fd);
    usleep(rnd(200000));
  }
}

static void holes(void) { // 先に場所をとって、飛び飛びに。fallocate、穴、写し
  for (int v = 1;; v++) {
    char name[32];
    int way = v % 3;
    snprintf(name, sizeof name, "h%d", way);
    unlink(name);
    int fd = make(name, O_EXCL);
    long n = 4096; // 16 MiB
    if (way == 0 ? posix_fallocate(fd, 0, n * B) : ftruncate(fd, n * B)) die("holes");
    char *m = way == 2 ? mmap(0, n * B, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) : 0;
    if (m == MAP_FAILED) die("mmap");
    for (int k = 0; k < 600; k++) {
      long b = rnd(n - 16), c = 1 + rnd(16);
      if (m) pat(m + b * B, 6, v, b * B, c * B);
      else put(fd, 6, v, b * B, c * B);
      if (rnd(50) == 0 && fallocate(fd, FALLOC_FL_KEEP_SIZE | FALLOC_FL_PUNCH_HOLE, (long)rnd(n) * B, 8 * B)) die("punch");
    }
    if (m) munmap(m, n * B);
    close(fd);
    usleep(rnd(100000));
  }
}

static void churn(void) { // 小さいファイルを作る・消す・付けかえる (メタデータの動き)
  for (int i = 0;; i++) {
    char a[32], b[32];
    snprintf(a, sizeof a, "d/c%d", (int)rnd(400));
    snprintf(b, sizeof b, "d/c%d", (int)rnd(400));
    if (rnd(3) == 0) unlink(a);
    else if (rnd(4) == 0) rename(a, b);
    else {
      int fd = make(a, O_TRUNC);
      put(fd, 7, i + 1, 0, 1 + rnd(30000));
      close(fd);
    }
    usleep(rnd(8000));
  }
}

static void flush(void) { // ずっと sync
  for (;;) sync(), usleep(rnd(20000));
}

// sync のとちゅうに fsync: 8 人が書いてはしばらくして fsync、よこで sync をくりかえす
static int race(void) {
  for (int i = 0; i < 10; i++)
    if (fork() == 0) {
      rng = getpid() * 7919u + i;
      if (i < 8) synced(1 + i, 9);
      flush();
    }
  say("latecut: running\n", 0, 0);
  while (wait(0) > 0) say("latecut: a writer died\n", 0, 0);
  return 1;
}

static int run(void) {
  static void (*const f[])(void) = {small, logger, append, append, replace, rewrite, holes, churn, late1, late2};
  mkdir("d", 0755);
  for (unsigned i = 0; i < sizeof f / sizeof *f; i++)
    if (fork() == 0) {
      rng = getpid() * 7919u + i;
      if (i == 3) { // 2 人めの append は、べつの場所で
        mkdir("2", 0755);
        if (chdir("2")) die("2");
      }
      f[i]();
    }
  say("latecut: running\n", 0, 0);
  while (wait(0) > 0) say("latecut: a writer died\n", 0, 0);
  return 1;
}

// ---- くらべる ----

static void fail(const char *name, const char *what, long at) {
  printf("FAIL %s: %s at %ld\n", name, what, at);
  bad++;
}

static long nzero;
// id のファイル name の中身。zero なら、書いたものでないブロックも 0 ならよい。len >= 0 なら、その大きさ以上あること。大きさを答える
static long check(const char *name, uint32_t id, int zero, long len) {
  int fd = open(name, O_RDONLY);
  struct stat st;
  if (fd < 0) {
    if (len >= 0) fail(name, strerror(errno), 0);
    return -1;
  }
  fstat(fd, &st);
  if (st.st_size < len) fail(name, "too short", st.st_size);
  uint32_t ver = 0;
  for (long o = 0; o < st.st_size; o += B) {
    ssize_t n = pread(fd, buf, B, o);
    if (n != (st.st_size - o < B ? st.st_size - o : B)) {
      fail(name, "short read", o);
      break;
    }
    uint64_t head = 0;
    memcpy(&head, buf, n < 8 ? n : 8);
    int z = 1;
    for (ssize_t i = 0; i < n; i++) z &= !buf[i];
    if (z && zero) {
      nzero++;
      continue;
    }
    if (n >= 8 && !ver) ver = (uint32_t)head;
    pat(want, id, n >= 8 ? (uint32_t)head : ver ? ver : 1, o, n);
    if (n >= 8 && (head >> 32 != id || (!zero && (uint32_t)head != ver))) {
      fail(name, (head & 0xff) == 0xee ? "junk of another file" : z ? "zeros" : "another version", o);
      break;
    }
    ssize_t i = 0;
    while (i < n && buf[i] == want[i]) i++;
    while (zero && i < n && !buf[i]) i++; // 切りつめたあとの 0
    if (i < n && (n >= 8 || ver)) {
      fail(name, (buf[i] & 0xff) == 0xee ? "junk of another file" : buf[i] ? "wrong bytes" : "zeros", o + i);
      break;
    }
  }
  close(fd);
  return st.st_size;
}

static int verify(const char *list, long off) {
  FILE *f = fopen(list, "r");
  if (!f || fseek(f, off, SEEK_SET)) die(list);
  char l[256], name[32], kind;
  long a, b, n = 0, logged = -1;
  while (fgets(l, sizeof l, f) && *l) {
    if (sscanf(l, "SYNC %c %ld %ld", &kind, &a, &b) != 3) continue;
    n++;
    if (kind == 'l') {
      logged = b;
      continue;
    }
    snprintf(name, sizeof name, "s%ld", a);
    long got = check(name, 1000 + a, 0, b);
    if (got > b) fail(name, "too long", got);
  }
  check("log", 2, 0, logged);
  long sizes = 0;
  for (int i = 0; i < 12; i++) {
    snprintf(name, sizeof name, "%sa%d", i < 6 ? "" : "2/", i % 6);
    long s = check(name, 3, 0, -1);
    sizes += s > 0 ? s : 0;
  }
  long r = check("r", 4, 0, -1);
  if (r >= 0 && r != 5 * MB) fail("r", "not whole", r);
  nzero = 0;
  check("r.tmp", 4, 1, -1);
  check("w", 5, 1, -1);
  for (int i = 0; i < 3; i++) {
    snprintf(name, sizeof name, "h%d", i);
    check(name, 6, 1, -1);
  }
  for (int i = 0; i < 400; i++) {
    snprintf(name, sizeof name, "d/c%d", i);
    check(name, 7, 1, -1);
  }
  printf("latecut: %ld synced, %ld MB appended, %d failed\n", n, sizes / MB, bad);
  return bad > 0;
}

int main(int c, char **v) {
  if (c < 3 || chdir(v[2])) return 2;
  return !strcmp(v[1], "run") ? run() : !strcmp(v[1], "race") ? race() : c > 3 ? verify(v[3], c > 4 ? atol(v[4]) : 0) : 2;
}
