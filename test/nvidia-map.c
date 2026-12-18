// 装置のメモリ (BAR) のユーザーの写しと、装置に見せているユーザーのページ (Linux の io_remap_pfn_range と pin_user_pages)。
// AIOS_NVIDIA をつけたカーネルの aios.nvidia=test が置く /dev/nvidia-test と、QEMU の -device edu で (kernel/src/drivers/gpu/nvidia.rs の
// TestDev)。どちらもなければ、ためすものはない (ok)
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>
#define PG 4096
#define RW (PROT_READ | PROT_WRITE)
#define CHECK(name, cond) do { if (!(cond)) { printf("FAIL %s:%d %s (errno %d)\n", __func__, __LINE__, name, errno); bad++; } } while (0)
enum { PIN = 1, PUT, GET, UNPIN, DEVICE, PINNED };
enum { WC = 4, UC = 6, WRITE = 1 };

static int bad, fd;

static long op(int req, uint64_t a, uint64_t b, uint64_t c) {
  uint64_t v[3] = {a, b, c};
  return ioctl(fd, req, v);
}

// 装置のほうから見た、見せている i 枚目の 8 バイト
static uint64_t dev_get(int i, int off) {
  uint64_t v[3] = {i, off, 0};
  return ioctl(fd, GET, v) ? ~0ull : v[2];
}

static uint32_t *bar(int kind, int prot, size_t len, off_t at) {
  void *p = mmap(0, len, prot, MAP_SHARED, fd, ((off_t)kind << 28) + at);
  return p == MAP_FAILED ? NULL : p;
}

static long rss(void) {
  long a, b;
  FILE *f = fopen("/proc/self/statm", "r");
  if (fscanf(f, "%ld %ld", &a, &b) != 2) b = -1;
  fclose(f);
  return b;
}

static int status(pid_t p) {
  int st;
  waitpid(p, &st, 0);
  return WIFEXITED(st) ? WEXITSTATUS(st) : 100 + WTERMSIG(st);
}

// レジスタ: 0 は装置の名前、4 は書いた値を裏返して返す、8 は階乗
static int alive(volatile uint32_t *r, uint32_t v) {
  r[1] = v;
  return (r[0] & 0xff) == 0xed && r[1] == ~v;
}

static void registers(void) {
  volatile uint32_t *r = bar(UC | WRITE, RW, 1 << 20, 0);
  CHECK("mmap", r);
  if (!r) return;
  CHECK("alive", alive(r, 0x12345678));
  r[2] = 5;
  while (r[8] & 1) usleep(10);
  CHECK("factorial", r[2] == 120);
  CHECK("private", mmap(0, PG, PROT_READ, MAP_PRIVATE, fd, (off_t)UC << 28) == MAP_FAILED && errno == EINVAL);
  CHECK("past the end", !bar(UC, PROT_READ, 2 << 20, 0));
  CHECK("the physical address", op(DEVICE, (uint64_t)r + 3 * PG, 2, 0) == 3 * PG);
  int x;
  CHECK("not a device", op(DEVICE, (uint64_t)&x & -PG, 1, 0) == -1);
  // prot を変えても、装置のメモリのまま
  CHECK("mprotect", !mprotect((void *)r, PG, PROT_READ) && (r[0] & 0xff) == 0xed);
  pid_t p = fork();
  if (p == 0) r[1] = 1, _exit(0);
  CHECK("read only", status(p) == 100 + SIGSEGV);
  CHECK("mprotect none", !mprotect((void *)r, PG, PROT_NONE) && !mprotect((void *)r, PG, RW) && alive(r, 7));
  // 子も同じもの
  p = fork();
  if (p == 0) _exit(!alive(r, 8));
  CHECK("a child", status(p) == 0 && r[1] == ~8u);
  // カーネルの写し (read や write の番地) には使えない
  int z = open("/dev/zero", O_RDWR);
  int pipes[2];
  CHECK("pipe", !pipe(pipes));
  CHECK("read into it", read(z, (void *)(r + 1), 4) == -1 && errno == EFAULT);
  CHECK("write from it", write(pipes[1], (void *)r, 4) == -1 && errno == EFAULT);
  CHECK("pin", op(PIN, (uint64_t)r, 1, 0) == -1);
  // 半分外しても、のこりは動く
  CHECK("munmap", !munmap((char *)r + PG, (1 << 20) - PG) && alive(r, 9));
  CHECK("munmap", !munmap((void *)r, PG));
  p = fork();
  if (p == 0) alive(r, 1), _exit(0);
  CHECK("gone", status(p) == 100 + SIGSEGV);
  r = bar(UC, PROT_READ, PG, 0);
  CHECK("mapped read only", r && (r[0] & 0xff) == 0xed && mprotect((void *)r, PG, RW) == -1 && errno == EACCES);
  munmap((void *)r, PG);
}

// 何度も写して外して、数が合うか (RSS には入らない)
static void *churn(void *arg) {
  for (int i = 0; i < 300; i++) {
    volatile uint32_t *r = bar((i & 1 ? WC : UC) | WRITE, RW, 1 << 20, 0);
    if (!r || (r[0] & 0xff) != 0xed || munmap((void *)r, 1 << 20)) return (void *)1;
  }
  return arg;
}

static void many(void) {
  long before = rss();
  volatile uint32_t *r = bar(UC | WRITE, RW, 1 << 20, 0);
  CHECK("rss", r && (r[0] & 0xff) == 0xed && rss() - before < 64);
  pthread_t t[4];
  void *ret;
  for (int i = 0; i < 4; i++) pthread_create(&t[i], 0, churn, 0);
  for (int i = 0; i < 4; i++) {
    pthread_join(t[i], &ret);
    CHECK("churn", ret == 0);
  }
  CHECK("still there", alive(r, 10));
  CHECK("rss after", rss() - before < 300);
  munmap((void *)r, 1 << 20);
}

static volatile uint64_t *anon(int pages, int prot) {
  return mmap(0, pages * PG, prot, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
}

// 装置とユーザーが同じページを見つづけるか
static int same(volatile uint64_t *p, int i, uint64_t v) {
  p[i * 512] = v;
  if (dev_get(i, 0) != v) return 0;
  op(PUT, i, 8, v + 1);
  return p[i * 512 + 1] == v + 1;
}

static void pins(void) {
  long none = op(PINNED, 0, 0, 0);
  volatile uint64_t *p = anon(8, RW);
  p[0] = 1;
  CHECK("pin", !op(PIN, (uint64_t)p, 8, 1));
  CHECK("pinned", op(PINNED, 0, 0, 0) == none + 8);
  for (int i = 0; i < 8; i++) CHECK("same", same(p, i, 100 + i));
  // fork: 子は、今の中身の自分のページ。親は、装置と同じページのまま
  int go[2], back[2];
  char c = 0;
  if (pipe(go) || pipe(back)) return;
  pid_t k = fork();
  if (k == 0) {
    // 親が書いたあとも、fork したときのもの。子が書いても親には見えない
    if (read(go[0], &c, 1) != 1 || p[0] != 100 || p[7 * 512] != 107) _exit(1);
    p[0] = 5;
    if (write(back[1], &c, 1) != 1) _exit(2);
    _exit(p[0] == 5 ? 0 : 3);
  }
  for (int i = 0; i < 8; i++) CHECK("the parent after fork", same(p, i, 200 + i));
  CHECK("pipe", write(go[1], &c, 1) == 1 && read(back[0], &c, 1) == 1);
  CHECK("the child's write", p[0] == 200 && dev_get(0, 0) == 200);
  CHECK("the child", status(k) == 0);
  // 大きなロックの外の fork (スレッドのない、速い道) をくり返しても
  for (int i = 0; i < 50; i++) {
    k = fork();
    if (k == 0) _exit(p[512] != 201 + (i ? i + 1000 - 202 : 0));
    CHECK("the parent", same(p, 1, 1000 + i) && status(k) == 0);
  }
  // prot を変えて戻しても
  CHECK("mprotect", !mprotect((void *)p, 8 * PG, PROT_READ) && !mprotect((void *)p, 8 * PG, RW));
  for (int i = 0; i < 8; i++) CHECK("after mprotect", same(p, i, 300 + i));
  // 2 度見せても
  CHECK("pin again", !op(PIN, (uint64_t)p, 8, 1) && same(p, 0, 400) && dev_get(8, 0) == 400);
  // 外しても、装置の見ているページは空かない
  munmap((void *)p, 8 * PG);
  volatile uint64_t *q = anon(64, RW);
  for (int i = 0; i < 64; i++) q[i * 512] = 9;
  CHECK("after munmap", dev_get(0, 0) == 400 && dev_get(7, 0) == 307);
  CHECK("unpin", !op(UNPIN, 0, 0, 0) && op(PINNED, 0, 0, 0) == none);
  munmap((void *)q, 64 * PG);

  // fork したあとに見せる: 分けてから
  p = anon(1, RW);
  p[0] = 7;
  k = fork();
  if (k == 0) _exit(read(go[0], &c, 1) == 1 && p[0] == 7 ? 0 : 1);
  CHECK("pin a shared page", !op(PIN, (uint64_t)p, 1, 1) && same(p, 0, 8));
  CHECK("the other one", write(go[1], &c, 1) == 1 && status(k) == 0);
  op(UNPIN, 0, 0, 0);
  // 見せ終わったら、ふつうの fork
  k = fork();
  if (k == 0) _exit(p[0] == 8 ? 0 : 1);
  p[0] = 9;
  CHECK("after unpin", status(k) == 0 && p[0] == 9);
  munmap((void *)p, PG);

  // 読むだけのところ
  p = anon(1, PROT_READ);
  CHECK("write to a read only page", op(PIN, (uint64_t)p, 1, 1) == -1);
  CHECK("read a read only page", !op(PIN, (uint64_t)p, 1, 0) && dev_get(0, 0) == 0);
  CHECK("then write", !mprotect((void *)p, PG, RW) && same(p, 0, 3));
  op(UNPIN, 0, 0, 0);
  munmap((void *)p, PG);
  CHECK("nothing there", op(PIN, (uint64_t)p, 1, 0) == -1);
  p = anon(2, RW);
  munmap((void *)(p + 512), PG);
  CHECK("half", op(PIN, (uint64_t)p, 2, 1) == -1 && op(PINNED, 0, 0, 0) == none);
  munmap((void *)p, PG);

  // 共有のもの: memfd はよい。書きもどす先のあるファイルに書くのはだめ (Linux の FOLL_LONGTERM)
  int m = memfd_create("pin", 0);
  CHECK("memfd", m >= 0 && !ftruncate(m, PG));
  p = mmap(0, PG, RW, MAP_SHARED, m, 0);
  uint64_t v;
  CHECK("pin a memfd", !op(PIN, (uint64_t)p, 1, 1) && same(p, 0, 11) && pread(m, &v, 8, 8) == 8 && v == 12);
  op(UNPIN, 0, 0, 0);
  munmap((void *)p, PG);
  int h = open("/dev/shm/.nvidia-map", O_CREAT | O_RDWR, 0600);
  CHECK("tmpfs", h >= 0 && !unlink("/dev/shm/.nvidia-map") && !ftruncate(h, PG));
  p = mmap(0, PG, RW, MAP_SHARED, h, 0);
  CHECK("pin a file on tmpfs", !op(PIN, (uint64_t)p, 1, 1) && same(p, 0, 21) && pread(h, &v, 8, 8) == 8 && v == 22);
  op(UNPIN, 0, 0, 0);
  munmap((void *)p, PG);
  char name[200];
  snprintf(name, sizeof name, "%s/.nvidia-map", getenv("HOME") ? getenv("HOME") : ".");
  int f = open(name, O_CREAT | O_RDWR, 0600);
  CHECK("a file", f >= 0 && write(f, "file", 4) == 4);
  p = mmap(0, PG, RW, MAP_SHARED, f, 0);
  CHECK("pin a file", op(PIN, (uint64_t)p, 1, 1) == -1 && !op(PIN, (uint64_t)p, 1, 0) && (uint32_t)dev_get(0, 0) == 0x656c6966);
  op(UNPIN, 0, 0, 0);
  munmap((void *)p, PG);
  // 自分だけの写しは、ファイルのページから分けてから
  p = mmap(0, PG, RW, MAP_PRIVATE, f, 0);
  CHECK("pin a private file", !op(PIN, (uint64_t)p, 1, 1) && same(p, 0, 13) && pread(f, &v, 4, 0) == 4 && (uint32_t)v == 0x656c6966);
  munmap((void *)p, PG);
  unlink(name);
  op(UNPIN, 0, 0, 0);
  // たくさん (カーネルは少しずつする): 終わりの 1 枚がなければ、みな返る
  p = anon(5000, RW);
  CHECK("pin 5000", !op(PIN, (uint64_t)p, 5000, 1) && op(PINNED, 0, 0, 0) == none + 5000 && same(p, 4999, 31) && same(p, 1024, 41));
  op(UNPIN, 0, 0, 0);
  munmap((void *)(p + 4999 * 512), PG);
  CHECK("pin 4999 of 5000", op(PIN, (uint64_t)p, 5000, 1) == -1 && op(PINNED, 0, 0, 0) == none);
  munmap((void *)p, 4999 * PG);
  // 見せたまま終わっても返る
  k = fork();
  if (k == 0) {
    fd = open("/dev/nvidia-test", O_RDWR);
    p = anon(16, RW);
    _exit(op(PIN, (uint64_t)p, 16, 1) ? 1 : 0);
  }
  CHECK("exit with pins", status(k) == 0 && !op(UNPIN, 0, 0, 0) && op(PINNED, 0, 0, 0) == none);
}

static int has(const char *path, const char *want) {
  static char b[8192];
  int f = open(path, O_RDONLY);
  int n = f < 0 ? -1 : read(f, b, sizeof b - 1);
  close(f);
  b[n < 0 ? 0 : n] = 0;
  if (strstr(b, want)) return 1;
  printf("%s: %s\n", path, b);
  return 0;
}

// ユーザーの側のライブラリが読むもの
static void files(void) {
  struct stat a, b;
  char to[100] = "";
  CHECK("params", has("/proc/driver/nvidia/params", "\nDeviceFileMode: 438\n"));
  CHECK("params", has("/proc/driver/nvidia/params", "\nExcludedGpus: \"\"\n"));
  CHECK("version", has("/proc/driver/nvidia/version", "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  "));
  CHECK("version", has("/proc/driver/nvidia/version", "\nGCC version:  "));
  CHECK("directories", !stat("/proc/driver", &a) && S_ISDIR(a.st_mode) && !stat("/proc/driver/nvidia", &b) && S_ISDIR(b.st_mode) && a.st_ino != b.st_ino);
  CHECK("not there", stat("/proc/driver/nvidia/para", &a) && errno == ENOENT && stat("/proc/driver/nvidia/params/x", &a) && errno == ENOTDIR);
  DIR *d = opendir("/proc/driver/nvidia");
  int n = 0;
  for (struct dirent *e; d && (e = readdir(d));) n += !strcmp(e->d_name, "params") || !strcmp(e->d_name, "version");
  closedir(d);
  CHECK("list", n == 2);
  CHECK("the link", readlink("/dev/char/195:253", to, sizeof to - 1) == 14 && !strcmp(to, "../nvidia-test") && !stat("/dev/char/195:253", &a) && a.st_rdev == 0xc3fd);
}

// 仕事のないドライバーのスレッドは、ふつうに眠る (ps の S)。D (ディスク待ち) だと、aios health が 60 秒で「ディスクを長く待っている」と知らせる
static void idle(void) {
  int all = 0, d = 0;
  for (int i = 0; i < 100; i++) {
    if (i) usleep(100000);
    all = d = 0;
    DIR *p = opendir("/proc");
    for (struct dirent *e; p && (e = readdir(p));) {
      char path[300], st[512] = "", *end;
      snprintf(path, sizeof path, "/proc/%s/stat", e->d_name);
      int f = e->d_name[0] >= '0' && e->d_name[0] <= '9' ? open(path, O_RDONLY) : -1;
      if (f < 0) continue;
      if (read(f, st, sizeof st - 1) > 0 && strstr(st, "(nvidia") && (end = strrchr(st, ')')) && end[1]) all++, d += end[2] == 'D';
      close(f);
    }
    if (p) closedir(p);
    if (all && !d) break;
  }
  if (d) printf("  %d of %d threads in D\n", d, all);
  CHECK("idle threads sleep", all >= 9 && !d);
}

int main(void) {
  setvbuf(stdout, 0, _IONBF, 0);
  // 起動のときのたしかめ (aios.nvidia=test) が進んでから現れる
  char line[4096] = "";
  int c = open("/proc/cmdline", O_RDONLY);
  if (read(c, line, sizeof line - 1) < 0) return 2;
  int test = strstr(line, "aios.nvidia=test") != NULL;
  for (int i = 0; (fd = open("/dev/nvidia-test", O_RDWR)) < 0 && test && i < 1200; i++) usleep(100000);
  if (fd < 0 && test) {
    printf("FAIL /dev/nvidia-test does not appear\n");
    return 1;
  }
  if (fd < 0) {
    printf("nvidia-map: no /dev/nvidia-test\n");
    return 0;
  }
  if (bar(UC, PROT_READ, PG, 0)) {
    registers();
    many();
  } else {
    printf("FAIL no edu\n");
    bad++;
  }
  pins();
  for (int i = 0; access("/dev/char/195:253", F_OK) && i < 1200; i++) usleep(100000);
  files();
  idle();
  printf(bad ? "nvidia-map: %d FAILED\n" : "nvidia-map: ok\n", bad);
  return bad != 0;
}
