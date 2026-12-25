// /dev/full (読めば 0、書けば ENOSPC) と、O_DIRECT で開けるもの (Linux の do_dentry_open と setfl)
//   full    番号と許可、read / write / pread / pwrite / writev / splice / sendfile / lseek / poll / mmap
//   direct  O_DIRECT の open と F_SETFL: ふつうのファイル (ext4、tmpfs) だけ。ほかは EINVAL (F_SETFL はパイプも:
//           小包モード test/pipepacket.c)
// test/ldiff.sh devfull で Linux とくらべる。CI (vm-ctests) では、下の want とちがえば 1
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/sendfile.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/uio.h>
#include <unistd.h>

static int bad;
static void T(const char *want, const char *f, ...) {
  char b[512];
  va_list a;
  va_start(a, f);
  vsnprintf(b, sizeof b, f, a);
  va_end(a);
  printf("%s", b);
  if (strcmp(b, want)) { printf("   <- want %s", want); bad++; }
  printf("\n");
}
// 答え: 数か、エラーの名前
static const char *R(long r) {
  static char o[8][32];
  static int k;
  char *b = o[k++ & 7];
  if (r < 0) snprintf(b, 32, "%s", strerrorname_np(errno));
  else snprintf(b, 32, "%ld", r);
  return b;
}

static void t_full(void) {
  struct stat st;
  int f = open("/dev/full", O_RDWR), p[2];
  if (f < 0) { T("open: ok", "open: %s", R(-1)); return; }
  fstat(f, &st);
  T("1:7 20666", "%u:%u %o", major(st.st_rdev), minor(st.st_rdev), st.st_mode);
  char b[8192], l[64] = {0};
  snprintf(b, sizeof b, "/proc/self/fd/%d", f);
  readlink(b, l, 63);
  T("/dev/full", "%s", l);
  memset(b, 'x', sizeof b);
  long r = read(f, b, 5000);
  int nz = 0;
  for (int i = 0; i < 5000; i++) nz += b[i] != 0;
  T("read: 5000, 0 not zero, next x", "read: %ld, %d not zero, next %c", r, nz, b[5000]);
  struct iovec v[2] = {{b, 10}, {b, 20}};
  T("pread 10, readv 30", "pread %s, readv %s", R(pread(f, b, 10, 1L << 40)), R(readv(f, v, 2)));
  T("write: ENOSPC", "write: %s", R(write(f, b, 1)));
  T("write of 0: ENOSPC", "write of 0: %s", R(write(f, b, 0)));
  T("write from nowhere: ENOSPC", "write from nowhere: %s", R(write(f, (void *)8, 1)));
  T("pwrite: ENOSPC", "pwrite: %s", R(pwrite(f, b, 1, 5)));
  T("writev: ENOSPC", "writev: %s", R(writev(f, v, 2)));
  T("lseek: 0", "lseek: %s", R(lseek(f, 100, SEEK_SET)));
  T("lseek to the end: 0", "lseek to the end: %s", R(lseek(f, 100, SEEK_END)));
  struct pollfd q = {f, POLLIN | POLLOUT | POLLPRI, 0};
  r = poll(&q, 1, 0);
  T("poll: 1 5", "poll: %ld %x", r, q.revents);
  struct epoll_event ev = {EPOLLIN, {0}};
  int ep = epoll_create1(0);
  T("epoll: EPERM", "epoll: %s", R(epoll_ctl(ep, EPOLL_CTL_ADD, f, &ev)));
  close(ep);
  int z = open("/dev/null", O_RDWR), y = open("/dev/zero", O_RDWR), x = open("/dev/urandom", O_RDONLY);
  read(y, b, 100), read(x, b, 100);
  T("lseek of null, zero, urandom: 0 0 0", "lseek of null, zero, urandom: %s %s %s", R(lseek(z, 7, SEEK_SET)), R(lseek(y, 9, SEEK_CUR)), R(lseek(x, 8, SEEK_SET)));
  T("lseek back: 0 0", "lseek back: %s %s", R(lseek(z, -7, SEEK_SET)), R(lseek(f, -9, SEEK_CUR)));
  close(z), close(y), close(x);
  T("mmap: ENODEV", "mmap: %s", mmap(0, 4096, PROT_READ, MAP_PRIVATE, f, 0) == MAP_FAILED ? R(-1) : "ok");
  T("ftruncate: EINVAL", "ftruncate: %s", R(ftruncate(f, 0)));
  T("fsync: EINVAL", "fsync: %s", R(fsync(f)));
  pipe2(p, O_NONBLOCK);
  T("splice from it: 100", "splice from it: %s", R(splice(f, 0, p[1], 0, 100, 0)));
  T("splice to it: EINVAL", "splice to it: %s", R(splice(p[0], 0, f, 0, 100, 0)));
  int n = 0;
  ioctl(p[0], FIONREAD, &n);
  T("left in the pipe: 100", "left in the pipe: %d", n);
  int m = memfd_create("m", 0);
  write(m, b, 100);
  loff_t o = 0;
  T("sendfile to it: EINVAL", "sendfile to it: %s", R(sendfile(f, m, &o, 100)));
  close(m);
  close(f);
  f = open("/dev/full", O_WRONLY | O_APPEND | O_TRUNC);
  T("append: ENOSPC, read EBADF", "append: %s, read %s", R(write(f, b, 5)), R(read(f, b, 5)));
  close(f);
  close(p[0]);
  close(p[1]);
}

static void one(const char *what, const char *path, int fl, const char *wopen, const char *wset) {
  char w[128];
  int f = open(path, fl | O_DIRECT | O_NONBLOCK | O_NOCTTY, 0600), e = errno, g = open(path, fl | O_NONBLOCK | O_NOCTTY, 0600);
  int s = g < 0 ? -2 : fcntl(g, F_SETFL, O_DIRECT), se = errno;
  snprintf(w, sizeof w, "%s: open %s, F_SETFL %s", what, wopen, wset);
  T(w, "%s: open %s, F_SETFL %s", what, f >= 0 ? "ok" : strerrorname_np(e), s == 0 ? "ok" : strerrorname_np(se));
  if (f >= 0) close(f);
  if (g >= 0) close(g);
}
static void set(const char *what, int f, const char *want) {
  char w[128];
  snprintf(w, sizeof w, "%s: F_SETFL %s", what, want);
  int s = fcntl(f, F_SETFL, O_DIRECT);
  T(w, "%s: F_SETFL %s", what, s == 0 ? "ok" : strerrorname_np(errno));
}

static void t_direct(void) {
  char a[64], b[64], c[64];
  snprintf(a, sizeof a, "/tmp/devfull.%d", getpid());
  snprintf(b, sizeof b, "devfull.%d", getpid());
  snprintf(c, sizeof c, "/tmp/devfull.%d.fifo", getpid());
  mkfifo(c, 0600);
  one("a file in /tmp", a, O_RDWR | O_CREAT, "ok", "ok");
  one("a file here", b, O_RDWR | O_CREAT, "ok", "ok");
  one("a directory", "/tmp", O_RDONLY, "EINVAL", "EINVAL");
  one("a fifo", c, O_RDWR, "EINVAL", "ok");
  one("/dev/null", "/dev/null", O_RDWR, "EINVAL", "EINVAL");
  one("/dev/zero", "/dev/zero", O_RDWR, "EINVAL", "EINVAL");
  one("/dev/full", "/dev/full", O_RDWR, "EINVAL", "EINVAL");
  one("/dev/urandom", "/dev/urandom", O_RDONLY, "EINVAL", "EINVAL");
  one("/dev/ptmx", "/dev/ptmx", O_RDWR, "EINVAL", "EINVAL");
  one("/proc/self/status", "/proc/self/status", O_RDONLY, "EINVAL", "EINVAL");
  one("/proc", "/proc", O_RDONLY, "EINVAL", "EINVAL");
  one("a namespace", "/proc/self/ns/uts", O_RDONLY, "EINVAL", "EINVAL");
  one("/sys/kernel", "/sys/kernel", O_RDONLY, "EINVAL", "EINVAL");
  int f = open("/tmp", O_PATH | O_DIRECT);
  T("O_PATH: ok, the flag 0", "O_PATH: %s, the flag %d", f >= 0 ? "ok" : R(-1), !!(fcntl(f, F_GETFL) & O_DIRECT));
  close(f);
  // 切りつめるのは、しらべたあと
  f = open(a, O_WRONLY);
  write(f, "abc", 3);
  close(f);
  f = open(c, O_RDWR | O_DIRECT | O_TRUNC | O_NONBLOCK);
  T("a fifo with O_TRUNC: EINVAL", "a fifo with O_TRUNC: %s", R(f));
  f = open(a, O_RDONLY | O_DIRECT);
  T("F_GETFL: 1", "F_GETFL: %d", !!(fcntl(f, F_GETFL) & O_DIRECT));
  close(f);
  f = memfd_create("m", 0);
  set("a memfd", f, "EINVAL");
  snprintf(a + 32, 32, "/proc/self/fd/%d", f);
  int g = open(a + 32, O_RDWR | O_DIRECT);
  T("a memfd opened again: ok", "a memfd opened again: %s", g >= 0 ? "ok" : R(-1));
  close(g);
  close(f);
  set("an eventfd", f = eventfd(0, 0), "EINVAL");
  close(f);
  set("a socket", f = socket(AF_UNIX, SOCK_STREAM, 0), "EINVAL");
  close(f);
  unlink(a);
  unlink(b);
  unlink(c);
}

int main(int c, char **v) {
  setvbuf(stdout, 0, _IONBF, 0);
  if (c < 2 || !strcmp(v[1], "full")) t_full();
  if (c < 2 || !strcmp(v[1], "direct")) t_direct();
  printf("devfull: %d failed\n", bad);
  return bad != 0;
}
