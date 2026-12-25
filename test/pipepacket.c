// パイプの小包モード (pipe2 の O_DIRECT。Linux 3.4 から): write 1 回が 1 つの小包 (4096 バイトまで) になり、read 1 回は小包を
// 1 つだけ受けて、入りきらない残りは捨てる。F_SETFL でもつけ外しできる。pipe2 の知らないフラグは EINVAL
//   flags     pipe2 のフラグと F_GETFL
//   packets   小包ごとの read、残りは捨てる、4096 より大きい write は分かれる、FIONREAD は合計、箱が 16 でいっぱい
//   vectors   writev はみなで 1 つの小包、readv は 1 つの小包を入れ物に分けて
//   mixed     O_DIRECT をつけたり外したり: ふつうの箱と小包のならび
//   splice    tee と splice で写しても小包のまま。splice で一部だけ取ったら、残りは次の read で
//   fifo      名前つきのパイプでも
//   block     待っている read も 1 つずつ。いっぱいで待つ write も
//   records   ふつうのパイプの writev も、PIPE_BUF までは分かれない: 6 つのプロセスが [長さ][中身] を writev で書き、ほかの
//             2 つが write で書く。読む人はどれもこわれずに受ける
//   broken    とちゅうまで書いて読み手がいなくなったら、SIGPIPE と、書けた数
// test/ldiff.sh pipepacket で Linux とくらべる。CI (vm-ctests) では、下の want とちがえば 1
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <signal.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
static void T(const char *want, const char *f, ...) {
  char b[4096];
  va_list a;
  va_start(a, f);
  vsnprintf(b, sizeof b, f, a);
  va_end(a);
  printf("%s", b);
  if (strcmp(b, want)) { printf("   <- want %s", want); bad++; }
  printf("\n");
}
static const char *en(long r) { return r < 0 ? strerrorname_np(errno) : "ok"; }

static char big[70000], in[70000];
// read を 1 回: 中身を文字で
static const char *rd(int f, int n) {
  static char o[8][256];
  static int k;
  char *b = o[k++ & 7];
  memset(in, 0, sizeof in);
  long r = read(f, in, n);
  if (r < 0) snprintf(b, 256, "%s", strerrorname_np(errno));
  else if (r <= 40) snprintf(b, 256, "%ld:%s", r, in);
  else snprintf(b, 256, "%ld", r);
  return b;
}
static void mk(int p[2], int fl) {
  if (pipe2(p, fl)) { printf("pipe2: %s\n", strerrorname_np(errno)); exit(1); }
}
static void cl(int p[2]) { close(p[0]); close(p[1]); }

static void t_flags(void) {
  int p[2];
  mk(p, O_DIRECT | O_NONBLOCK | O_CLOEXEC);
  int r = fcntl(p[0], F_GETFL), w = fcntl(p[1], F_GETFL);
  T("reader: direct 0 nonblock 1, writer: direct 1 nonblock 1", "reader: direct %d nonblock %d, writer: direct %d nonblock %d",
    !!(r & O_DIRECT), !!(r & O_NONBLOCK), !!(w & O_DIRECT), !!(w & O_NONBLOCK));
  cl(p);
  int f[] = {O_APPEND, O_SYNC, O_CREAT, O_RDWR, 1 << 30};
  for (int i = 0; i < 5; i++) {
    int x = pipe2(p, f[i]);
    char want[64];
    snprintf(want, sizeof want, "pipe2 with a wrong flag %d: EINVAL", i);
    T(want, "pipe2 with a wrong flag %d: %s", i, en(x));
    if (x == 0) cl(p);
  }
}

static void t_packets(void) {
  int p[2], n;
  mk(p, O_DIRECT | O_NONBLOCK);
  write(p[1], "abc", 3);
  write(p[1], "defgh", 5);
  write(p[1], "ij", 2);
  ioctl(p[0], FIONREAD, &n);
  T("three packets: 10 bytes", "three packets: %d bytes", n);
  const char *a = rd(p[0], 100), *b = rd(p[0], 0), *c = rd(p[0], 2);
  ioctl(p[0], FIONREAD, &n);
  T("read: 3:abc, 0:, 2:de, left 2", "read: %s, %s, %s, left %d", a, b, c, n);
  a = rd(p[0], 100), b = rd(p[0], 100);
  T("read: 2:ij, EAGAIN", "read: %s, %s", a, b);
  long w = write(p[1], big, 10000);
  a = rd(p[0], 70000), b = rd(p[0], 100), c = rd(p[0], 70000);
  T("write 10000: 10000, read 4096 100 1808 EAGAIN", "write 10000: %ld, read %s %s %s %s", w, a, b, c, rd(p[0], 1));
  int k = 0;
  while (write(p[1], "x", 1) == 1) k++;
  int e = errno;
  struct pollfd pf = {p[1], POLLOUT, 0};
  int po = poll(&pf, 1, 0);
  T("full after 16 packets: EAGAIN, poll 0", "full after %d packets: %s, poll %d", k, strerrorname_np(e), po);
  read(p[0], in, 100);
  T("one more: 1", "one more: %ld", (long)write(p[1], "y", 1));
  w = write(p[1], big, 20);
  T("no room: EAGAIN", "no room: %s", w < 0 ? strerrorname_np(errno) : "?");
  read(p[0], in, 100);
  read(p[0], in, 100);
  w = write(p[1], big, 20000);
  T("a part of a big one: 8192", "a part of a big one: %ld", w);
  close(p[1]);
  for (k = 0; read(p[0], in, 100) > 0;) k++;
  T("then the end after 16 reads", "then the end after %d reads", k);
  close(p[0]);
}

static void t_vectors(void) {
  int p[2];
  mk(p, O_DIRECT | O_NONBLOCK);
  struct iovec w[3] = {{"abc", 3}, {"", 0}, {"defg", 4}};
  long r = writev(p[1], w, 3);
  write(p[1], "hi", 2);
  T("writev: 7, read 7:abcdefg", "writev: %ld, read %s", r, rd(p[0], 100));
  char x[3] = {0}, y[3] = {0}, z[11] = {0};
  struct iovec v[3] = {{x, 2}, {y, 2}, {z, 10}};
  r = writev(p[1], w, 3);
  read(p[0], in, 100);
  r = readv(p[0], v, 3);
  T("readv: 7 ab cd efg", "readv: %ld %s %s %s", r, x, y, z);
  writev(p[1], w, 3);
  write(p[1], "next", 4);
  r = readv(p[0], v, 2);
  T("readv into 4: 4 ab cd, then 4:next", "readv into 4: %ld %s %s, then %s", r, x, y, rd(p[0], 100));
  // 4096 をまたぐ入れ物
  struct iovec b[2] = {{big, 3000}, {big, 3000}};
  r = writev(p[1], b, 2);
  const char *s = rd(p[0], 70000);
  T("writev 3000 3000: 6000, read 4096 1904", "writev 3000 3000: %ld, read %s %s", r, s, rd(p[0], 70000));
  // さわれない入れ物の小包は捨てない
  write(p[1], "keep", 4);
  r = read(p[0], (void *)8, 4);
  T("read to nowhere: EFAULT, then 4:keep", "read to nowhere: %s, then %s", en(r), rd(p[0], 100));
  cl(p);
}

static void direct(int f, int on) {
  int fl = fcntl(f, F_GETFL);
  if (fcntl(f, F_SETFL, on ? fl | O_DIRECT : fl & ~O_DIRECT)) printf("F_SETFL: %s\n", strerrorname_np(errno));
}

static void t_mixed(void) {
  int p[2];
  mk(p, O_NONBLOCK);
  write(p[1], "ab", 2);
  direct(p[1], 1);
  write(p[1], "cd", 2);  // 前の箱に足される (足してよい箱なので)
  T("a packet joins the open slot: 4:abcd", "a packet joins the open slot: %s", rd(p[0], 100));
  write(p[1], "pk", 2);
  direct(p[1], 0);
  write(p[1], "xy", 2);  // 小包には足されない
  write(p[1], "zz", 2);
  const char *a = rd(p[0], 100);
  T("packet then stream: 2:pk 4:xyzz", "packet then stream: %s %s", a, rd(p[0], 100));
  write(p[1], big, 4096);
  direct(p[1], 1);
  write(p[1], "pk", 2);
  direct(p[1], 0);
  write(p[1], "q", 1);
  a = rd(p[0], 70000);
  T("stream then packet: 4098 1:q", "stream then packet: %s %s", a, rd(p[0], 100));
  // 読む口の O_DIRECT は、何も変えない
  direct(p[0], 1);
  write(p[1], "one", 3);
  write(p[1], "two", 3);
  T("the reader's flag: 6:onetwo", "the reader's flag: %s", rd(p[0], 100));
  cl(p);
}

static void t_splice(void) {
  int p[2], q[2], n;
  mk(p, O_DIRECT | O_NONBLOCK);
  mk(q, O_NONBLOCK);
  write(p[1], "abc", 3);
  write(p[1], "defgh", 5);
  long r = tee(p[0], q[1], 100, 0);
  const char *a = rd(q[0], 100), *b = rd(q[0], 100);
  T("tee: 8, 3:abc 5:defgh", "tee: %ld, %s %s", r, a, b);
  r = splice(p[0], 0, q[1], 0, 100, 0);
  a = rd(q[0], 100), b = rd(q[0], 100);
  T("splice: 8, 3:abc 5:defgh", "splice: %ld, %s %s", r, a, b);
  write(p[1], "abcde", 5);
  r = splice(p[0], 0, q[1], 0, 2, 0);
  a = rd(q[0], 100), b = rd(p[0], 100);
  T("splice 2 of 5: 2, 2:ab 3:cde", "splice 2 of 5: %ld, %s %s", r, a, b);
  int f = memfd_create("x", 0);
  write(p[1], "abcde", 5);
  write(p[1], "fgh", 3);
  r = splice(p[0], 0, f, 0, 2, 0);
  ioctl(p[0], FIONREAD, &n);
  T("to a file, 2: 2, left 6", "to a file, 2: %ld, left %d", r, n);
  r = splice(p[0], 0, f, 0, 4, 0);
  a = rd(p[0], 100);
  T("to a file, 4: 4, then 2:gh", "to a file, 4: %ld, then %s", r, a);
  // splice で入れたものは小包ではない
  loff_t o = 0;
  splice(f, &o, p[1], 0, 6, 0);
  a = rd(p[0], 2);
  T("from a file: 2:ab, 4:cdef", "from a file: %s, %s", a, rd(p[0], 100));
  close(f);
  cl(p);
  cl(q);
}

static void t_fifo(void) {
  char n[64];
  snprintf(n, sizeof n, "/tmp/pipepacket.%d", getpid());
  mkfifo(n, 0600);
  int d = open(n, O_RDWR | O_NONBLOCK | O_DIRECT);
  T("open O_DIRECT: EINVAL", "open O_DIRECT: %s", en(d));
  if (d >= 0) close(d);
  int f = open(n, O_RDWR | O_NONBLOCK);
  direct(f, 1);
  write(f, "abc", 3);
  write(f, "de", 2);
  const char *a = rd(f, 2), *b = rd(f, 100);
  T("fifo: 2:ab 2:de EAGAIN", "fifo: %s %s %s", a, b, rd(f, 100));
  close(f);
  unlink(n);
}

static int bp[2];
static void *slow_reader(void *v) {
  (void)v;
  char b[100];
  long k = 0;
  while (read(bp[0], b, 1) == 1) { k += b[0] == 'p'; if (k < 5) usleep(3000); }
  return (void *)k;
}
static void t_block(void) {
  mk(bp, O_DIRECT);
  pthread_t t;
  pthread_create(&t, 0, slow_reader, 0);
  int ok = 0;
  for (int i = 0; i < 2000; i++) ok += write(bp[1], "packet", 6) == 6;
  close(bp[1]);
  void *k;
  pthread_join(t, &k);
  T("blocking: 2000 written, 2000 read", "blocking: %d written, %ld read", ok, (long)k);
  close(bp[0]);
}

// 記録: 長さ (2 バイト)、書いた人、中身 (書いた人の字)
static void t_records(void) {
  int p[2];
  mk(p, 0);
  for (int k = 0; k < 8; k++) {
    if (fork()) continue;
    close(p[0]);
    static unsigned char r[4096];
    unsigned x = k * 7919 + 1;
    for (int i = 0; i < 1500; i++) {
      x = x * 1103515245 + 12345;
      int n = 3 + (x >> 16) % 700;
      r[0] = n >> 8, r[1] = n, r[2] = 'A' + k;
      memset(r + 3, 'A' + k, n - 3);
      struct iovec v[4] = {{r, 2}, {r + 2, 1}, {r + 3, (n - 3) / 2}, {r + 3 + (n - 3) / 2, n - 3 - (n - 3) / 2}};
      long w = k < 6 ? writev(p[1], v, 4) : write(p[1], r, n);
      if (w != n) _exit(1);
    }
    _exit(0);
  }
  close(p[1]);
  FILE *f = fdopen(p[0], "r");
  int good = 0, torn = 0, h;
  while (!torn && (h = getc(f)) != EOF) {
    int n = h << 8 | getc(f), who = getc(f);
    for (int i = 3; i < n; i++) if (getc(f) != who) { torn = 1; break; }
    good += !torn;
  }
  fclose(f);
  int st, badst = 0;
  while (wait(&st) > 0) badst += st != 0;
  T("records: 12000 good, 0 torn", "records: %d good, %d torn", good, torn);
  T("writers: 0 failed", "writers: %d failed", badst);
}

static volatile int pipes;
static void onpipe(int s) { (void)s; pipes++; }
static void *closer(void *v) {
  int f = *(int *)v;
  usleep(50000);
  read(f, in, 4096);
  usleep(50000);
  close(f);
  return 0;
}
static void t_broken(void) {
  signal(SIGPIPE, onpipe);
  for (int k = 0; k < 2; k++) {
    int p[2];
    mk(p, 0);
    pthread_t t;
    pthread_create(&t, 0, closer, &p[0]);
    pipes = 0;
    struct iovec v[2] = {{big, 30000}, {big, 70000}};
    long r = k ? writev(p[1], v, 2) : write(p[1], big, 70000 - 1);
    pthread_join(t, 0);
    T(k ? "writev: 69632, SIGPIPE 1" : "write: 69632, SIGPIPE 1", "%s: %ld, SIGPIPE %d", k ? "writev" : "write", r, pipes);
    r = k ? writev(p[1], v, 2) : write(p[1], big, 5);
    T("again: EPIPE, SIGPIPE 2", "again: %s, SIGPIPE %d", en(r), pipes);
    close(p[1]);
  }
  signal(SIGPIPE, SIG_DFL);
}

int main(int c, char **v) {
  setvbuf(stdout, 0, _IONBF, 0);
  alarm(60);
  memset(big, '.', sizeof big);
  struct { const char *n; void (*f)(void); } g[] = {{"flags", t_flags}, {"packets", t_packets}, {"vectors", t_vectors},
    {"mixed", t_mixed}, {"splice", t_splice}, {"fifo", t_fifo}, {"block", t_block},
    {"records", t_records}, {"broken", t_broken}};
  for (unsigned i = 0; i < sizeof g / sizeof *g; i++) {
    if (c > 1 && strcmp(v[1], g[i].n)) continue;
    printf("-- %s\n", g[i].n);
    g[i].f();
  }
  printf("pipepacket: %d failed\n", bad);
  return bad != 0;
}
