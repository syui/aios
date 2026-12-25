// 共有メモリ (Linux と同じ答え): MAP_SHARED の無名と /dev/zero の写し (名前のない tmpfs のファイル: さわったページだけを取る。
// fork の前にも後にもさわっていないページも、親と子で同じもの)、tmpfs の fallocate (場所をほんとうに取る: とれないなら ENOSPC で、
// とりかけたものは返す。PostgreSQL は /dev/shm をこう作り、できたと言われれば、あとは SIGBUS にならないと信じる)
// gcc -O2 -static -o shmem test/shmem.c (tmpfs の大きさのところは root で)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/futex.h>
#include <setjmp.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define RW (PROT_READ | PROT_WRITE)
#define SHANON (MAP_SHARED | MAP_ANONYMOUS)
#define MB (1L << 20)
static long P;
static int n, bad;

static void ok(int good, const char *f, ...) {
  va_list ap;
  va_start(ap, f);
  n++;
  if (!good) {
    bad++;
    printf("FAIL ");
    vprintf(f, ap);
    printf(" (errno %d)\n", errno);
  }
  va_end(ap);
}

// ファイル f の name の行の数 (kB)
static long num(const char *f, const char *name) {
  char l[256];
  long v = -1;
  FILE *h = fopen(f, "r");
  while (h && fgets(l, sizeof l, h))
    if (!strncmp(l, name, strlen(name)) && l[strlen(name)] == ':') v = atol(l + strlen(name) + 1);
  if (h) fclose(h);
  return v;
}
static long mine(const char *name) { return num("/proc/self/status", name); }

static sigjmp_buf jb;
static void onfault(int s) { siglongjmp(jb, s); }
// p を読む (w なら書く): 0 か、来たシグナル
static int touch(volatile char *p, int w) {
  signal(SIGBUS, onfault);
  signal(SIGSEGV, onfault);
  int s = sigsetjmp(jb, 1);
  if (!s) {
    char c = *p;
    if (w) *p = c + 1;
  }
  signal(SIGBUS, SIG_DFL);
  signal(SIGSEGV, SIG_DFL);
  return s;
}

static int status_of(pid_t p) {
  int st = -1;
  waitpid(p, &st, 0);
  return st;
}

// さわったページだけ
static void lazy(void) {
  long len = 256 * MB, shmem = num("/proc/meminfo", "Shmem"), rss = mine("RssShmem");
  char *a = mmap(0, len, RW, SHANON, -1, 0);
  ok(a != MAP_FAILED, "map 256 MB");
  if (a == MAP_FAILED) return;
  long d = num("/proc/meminfo", "Shmem") - shmem;
  ok(d < 8 * 1024, "nothing is taken before a touch: Shmem %+ld kB", d);
  for (long i = 0; i < 16 * MB; i += P) a[i] = 1;
  d = num("/proc/meminfo", "Shmem") - shmem;
  ok(d >= 15 * 1024 && d < 24 * 1024, "16 MB touched: Shmem %+ld kB", d);
  d = mine("RssShmem") - rss;
  ok(d >= 16 * 1024 && d < 17 * 1024, "RssShmem %+ld kB", d);
  d = num("/proc/self/smaps_rollup", "Pss_Shmem");
  ok(d >= 16 * 1024 && d < 18 * 1024, "Pss_Shmem %ld kB", d);
  unsigned char v[3];
  ok(!mincore(a + 16 * MB - P, 3 * P, v) && v[0] == 1 && v[1] == 0 && v[2] == 0, "mincore %d %d %d", v[0], v[1], v[2]);

  // 子は写しを受けつがなくても、同じものを見る
  pid_t p = fork();
  if (!p) _exit(a[0] != 1 || a[16 * MB - P] != 1 || a[128 * MB] != 0);
  ok(status_of(p) == 0, "the child sees them");

  // MADV_DONTNEED は、中身を残す
  ok(!madvise(a, 16 * MB, MADV_DONTNEED), "DONTNEED");
  d = mine("RssShmem") - rss;
  ok(d < 1024, "DONTNEED takes them out of this process: RssShmem %+ld kB", d);
  ok(a[0] == 1 && a[8 * MB] == 1, "and keeps the data");
  // MADV_REMOVE は、捨てる
  ok(!madvise(a, 8 * MB, MADV_REMOVE), "REMOVE");
  ok(a[0] == 0 && a[8 * MB - P] == 0 && a[8 * MB] == 1, "REMOVE makes a hole: %d %d %d", a[0], a[8 * MB - P], a[8 * MB]);
  munmap(a, len);
  d = num("/proc/meminfo", "Shmem") - shmem;
  ok(d < 8 * 1024, "all given back: Shmem %+ld kB", d);
}

static void together(void) {
  char *a = mmap(0, 8 * P, RW, SHANON, -1, 0);
  a[0] = 1;
  int up[2], down[2];
  char c;
  ok(!pipe(up) && !pipe(down), "pipe");
  pid_t p = fork();
  if (!p) {
    // 前にさわったもの、親が fork のあとではじめてさわったもの、子がはじめてさわるもの
    if (read(down[0], &c, 1) != 1 || a[0] != 5 || a[2 * P] != 6 || a[7 * P] != 0) _exit(1);
    a[P] = 7;
    a[3 * P] = 8;
    _exit(write(up[1], "x", 1) != 1);
  }
  a[0] = 5, a[2 * P] = 6;
  ok(write(down[1], "x", 1) == 1 && read(up[0], &c, 1) == 1, "the child answers");
  ok(status_of(p) == 0 && a[P] == 7 && a[3 * P] == 8, "first touched after fork, by either: %d %d", a[P], a[3 * P]);

  // 共有の futex: さわっていないページの語で待つ
  int *w = (int *)(a + 4 * P);
  p = fork();
  if (!p) {
    struct timespec t = {10, 0};
    while (__atomic_load_n(w, __ATOMIC_SEQ_CST) == 0)
      if (syscall(SYS_futex, w, FUTEX_WAIT, 0, &t, 0, 0) && errno != EAGAIN && errno != EINTR) _exit(2);
    _exit(0);
  }
  usleep(50000);
  __atomic_store_n(w, 1, __ATOMIC_SEQ_CST);
  syscall(SYS_futex, w, FUTEX_WAKE, 1, 0, 0, 0);
  ok(status_of(p) == 0, "a shared futex");

  // 親が外しても、子のものは残る
  p = fork();
  if (!p) {
    usleep(50000);
    _exit(a[0] != 5 || a[3 * P] != 8 || a[6 * P] != 0);
  }
  munmap(a, 8 * P);
  ok(status_of(p) == 0, "it lives in the child");
}

static void shape(void) {
  char *a = mmap(0, 4 * P, RW, SHANON, -1, 0), l[512], want[64], *line = 0;
  a[P] = 3;
  // 読むだけにして、もどす
  ok(!mprotect(a, 4 * P, PROT_READ) && a[P] == 3 && touch(a + P, 1) == SIGSEGV, "read only");
  ok(!mprotect(a, 4 * P, PROT_NONE) && touch(a + P, 0) == SIGSEGV, "none");
  ok(!mprotect(a, 4 * P, RW) && touch(a + P, 1) == 0 && a[P] == 4 && a[2 * P] == 0, "and back");
  // 名前
  snprintf(want, sizeof want, "%lx-%lx rw-s 00000000 ", (long)a, (long)a + 4 * P);
  FILE *h = fopen("/proc/self/maps", "r");
  while (h && fgets(l, sizeof l, h))
    if (!strncmp(l, want, strlen(want))) {
      line = l;
      break;
    }
  if (h) fclose(h);
  ok(line && strstr(l, " /dev/zero (deleted)\n"), "maps: %s", line ? l : "no such line\n");
  // 伸ばしても、中身のファイルは伸びない
  char *b = mremap(a, 4 * P, 8 * P, MREMAP_MAYMOVE);
  ok(b != MAP_FAILED && b[P] == 4, "grow");
  if (b != MAP_FAILED) ok(touch(b + 3 * P, 1) == 0 && touch(b + 4 * P, 0) == SIGBUS, "SIGBUS past the first size");
  char *c = mmap(0, 4 * P, RW, SHANON | MAP_POPULATE, -1, 0);
  unsigned char v[4] = {0};
  ok(c != MAP_FAILED && !mincore(c, 4 * P, v) && v[0] && v[1] && v[2] && v[3], "MAP_POPULATE");
  errno = 0;
  ok(mmap(0, 1L << 46, RW, SHANON, -1, 0) == MAP_FAILED && errno == ENOMEM, "64 TB");
}

static void zero(void) {
  int fd = open("/dev/zero", O_RDWR), ro = open("/dev/zero", O_RDONLY);
  if (fd < 0 && !mknod("/tmp/shmem-zero", S_IFCHR | 0666, 0x105)) {
    fd = open("/tmp/shmem-zero", O_RDWR), ro = open("/tmp/shmem-zero", O_RDONLY);
    unlink("/tmp/shmem-zero");
  }
  ok(fd >= 0 && ro >= 0, "open /dev/zero");
  char *a = mmap(0, 4 * P, RW, MAP_PRIVATE, fd, 0), *s = mmap(0, 4 * P, RW, MAP_SHARED, fd, 0);
  ok(a != MAP_FAILED && a[0] == 0 && touch(a, 1) == 0 && a[0] == 1, "/dev/zero, private");
  ok(s != MAP_FAILED && s[P] == 0, "/dev/zero, shared");
  if (a == MAP_FAILED || s == MAP_FAILED) return;
  char *t = mmap(0, 4 * P, RW, MAP_SHARED, fd, 0);
  pid_t p = fork();
  if (!p) {
    a[0] = 9, s[P] = 9;
    _exit(0);
  }
  ok(status_of(p) == 0 && a[0] == 1 && s[P] == 9 && t[P] == 0, "shared with the child only: %d %d %d", a[0], s[P], t[P]);
  ok(mmap(0, P, RW, MAP_PRIVATE, ro, 0) != MAP_FAILED, "opened to read, private");
  ok(mmap(0, P, RW, MAP_SHARED, ro, 0) == MAP_FAILED && errno == EACCES, "opened to read, shared and writable");
  char *r = mmap(0, P, PROT_READ, MAP_SHARED, ro, 0);
  ok(r != MAP_FAILED && r[0] == 0 && mprotect(r, P, RW) && errno == EACCES, "opened to read, made writable later");
}

static long blocks(int fd) {
  struct stat st;
  return fstat(fd, &st) ? -1 : st.st_blocks / (P / 512);
}
static long size(int fd) {
  struct stat st;
  return fstat(fd, &st) ? -1 : st.st_size;
}

static void reserve(void) {
  int fd = memfd_create("reserve", 0);
  ok(!fallocate(fd, 0, 0, 16 * P) && size(fd) == 16 * P && blocks(fd) == 16, "fallocate: %ld pages", blocks(fd));
  ok(lseek(fd, 0, SEEK_DATA) == -1 && errno == ENXIO, "still a hole");
  char *m = mmap(0, 16 * P, RW, MAP_SHARED, fd, 0);
  unsigned char v[16] = {0};
  ok(!mincore(m, 16 * P, v) && !v[0] && !v[15], "not in core until used: %d %d", v[0], v[15]);
  ok(pwrite(fd, "x", 1, 3 * P + 5) == 1 && lseek(fd, 0, SEEK_DATA) == 3 * P && lseek(fd, 3 * P, SEEK_HOLE) == 4 * P, "a write makes data");
  m[8 * P] = 1;
  ok(lseek(fd, 4 * P, SEEK_DATA) == 8 * P && blocks(fd) == 16, "so does a mapping");
  ok(!fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 0, 4 * P) && blocks(fd) == 12, "punch: %ld pages", blocks(fd));
  ok(m[3 * P + 5] == 0 && blocks(fd) == 13 && lseek(fd, 0, SEEK_DATA) == 3 * P, "reading a mapped hole takes a page: %ld pages", blocks(fd));
  // 大きさの先の場所。同じ大きさに切りつめると返す
  ok(!fallocate(fd, FALLOC_FL_KEEP_SIZE, 16 * P, 8 * P) && size(fd) == 16 * P && blocks(fd) == 21, "KEEP_SIZE: %ld pages", blocks(fd));
  ok(!ftruncate(fd, 16 * P) && blocks(fd) == 13, "truncate to the same size: %ld pages", blocks(fd));
  // 写しで書いたときの更新時刻: ページをはじめて書くときだけ進む
  struct stat a, b, c;
  fstat(fd, &a);
  usleep(30000);
  m[9 * P] = 1;
  fstat(fd, &b);
  usleep(30000);
  m[9 * P] = 2;
  fstat(fd, &c);
  ok(a.st_mtim.tv_sec != b.st_mtim.tv_sec || a.st_mtim.tv_nsec != b.st_mtim.tv_nsec, "the first write to a mapped page changes mtime");
  ok(b.st_mtim.tv_sec == c.st_mtim.tv_sec && b.st_mtim.tv_nsec == c.st_mtim.tv_nsec, "the next does not");
  close(fd);

  const char *d = "/tmp/shmem-dir";
  mkdir(d, 0755);
  if (mount("tmpfs", d, "tmpfs", 0, "size=1m")) return;
  fd = open("/tmp/shmem-dir/f", O_RDWR | O_CREAT, 0600);
  ok(pwrite(fd, "abc", 3, 0) == 3, "write");
  ok(fallocate(fd, 0, 0, 2 * MB) == -1 && errno == ENOSPC, "more than the tmpfs");
  int g = open("/tmp/shmem-dir/g", O_RDWR | O_CREAT, 0600);
  ok(!fallocate(g, 0, 0, MB / 2) && blocks(g) == 128, "half of it");
  ok(fallocate(fd, 0, 0, MB - 64 * 1024) == -1 && errno == ENOSPC && size(fd) == 3 && blocks(fd) == 1, "too much together: size %ld, %ld pages", size(fd), blocks(fd));
  char s3[4] = {0};
  ok(pread(fd, s3, 3, 0) == 3 && !strcmp(s3, "abc"), "the data stays");
  ok(!fallocate(fd, 0, 0, MB / 2) && blocks(fd) == 128, "the other half");
  m = mmap(0, MB / 2, RW, MAP_SHARED, fd, 0);
  int s = 0;
  for (long i = 0; i < MB / 2 && !s; i += P) s = touch(m + i, 1);
  ok(!s, "every page of it is there: signal %d", s);
  int h = open("/tmp/shmem-dir/h", O_RDWR | O_CREAT, 0600);
  ok(h >= 0 && write(h, "x", 1) == -1 && errno == ENOSPC, "full");
  ok(!ftruncate(h, P), "a hole is free");
  m = mmap(0, P, RW, MAP_SHARED, h, 0);
  ok(touch(m, 1) == SIGBUS, "SIGBUS when it cannot be had");
  umount2(d, MNT_DETACH);
  rmdir(d);
}

int main(void) {
  P = sysconf(_SC_PAGESIZE);
  setvbuf(stdout, 0, _IOLBF, 0);
  lazy();
  together();
  shape();
  zero();
  reserve();
  printf("shmem: %d checks, %d bad\n", n, bad);
  return bad != 0;
}
