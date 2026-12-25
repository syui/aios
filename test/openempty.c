// 名前が空の open と、ふつうのファイルだけの openat2 (Linux 7.4 から。カーネル: sysfile.rs の open_empty と open_found):
//   O_EMPTYPATH: dirfd のファイルそのものを開きなおす (O_PATH の口から読む口を、読む口から書く口を。/proc がなくても)
//   OPENAT2_REGULAR: ふつうのファイルでなければ、開く前に EFTYPE (FIFO で止まらず、装置を動かさない)
// あわせて、openat が知らないフラグを捨てること。root でだけ
// test/ldiff.sh --root openempty で Linux とくらべる。CI (vm-ctests) では、want とちがえば 1
// gcc -O2 -static -o openempty test/openempty.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/mount.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

#define EMPTY (1 << 26)
#define REGULAR (1ull << 32)
#define BENEATH 0x08
#define NO_SYMLINKS 0x04
#define IN_ROOT 0x10
#ifdef __x86_64__
#define LARGE 0100000  // O_LARGEFILE (glibc のものは 0)
#else
#define LARGE 0400000
#endif

static int bad;
__attribute__((format(printf, 3, 4))) static void T(const char *at, const char *want, const char *f, ...) {
  char g[200];
  va_list a;
  va_start(a, f);
  vsnprintf(g, sizeof g, f, a);
  va_end(a);
  int ok = !strcmp(g, want);
  printf("%s: %s%s%s\n", at, g, ok ? "" : "  <- want ", ok ? "" : want);
  bad += !ok;
  fflush(stdout);
}
static const char *err(int e) {
  return e == 134 ? "EFTYPE" : strerrorname_np(e);
}
// 開けたら閉じて "ok"
static const char *O(long r) {
  if (r < 0) return err(errno);
  close((int)r);
  return "ok";
}
static long oa2(int dirfd, const char *path, uint64_t flags, uint64_t mode, uint64_t resolve) {
  return syscall(437, dirfd, path, &(uint64_t[3]){flags, mode, resolve}, 24);
}
// 同じ inode か
static int same(int a, int b) {
  struct stat x, y;
  return !fstat(a, &x) && !fstat(b, &y) && x.st_ino == y.st_ino && x.st_dev == y.st_dev;
}
// nobody になって
static const char *as_nobody(int fd, uint64_t flags, const char *path) {
  int p[2], e = 0;
  if (pipe(p)) return "pipe";
  if (!fork()) {
    if (setresgid(65534, 65534, 65534) || setresuid(65534, 65534, 65534)) _exit(1);
    int r = (int)oa2(fd, path, flags, 0, 0);
    e = r < 0 ? errno : 0;
    if (write(p[1], &e, 4) != 4) _exit(1);
    _exit(0);
  }
  wait(0);
  if (read(p[0], &e, 4) != 4) e = -1;
  close(p[0]), close(p[1]);
  return e ? err(e) : "ok";
}

static void empty(void) {
  int cwd = open(".", O_PATH);
  int r = open("", O_RDONLY | EMPTY);
  T("cwd", "1", "%d", same(cwd, r));
  close(r);
  T("no flag", "ENOENT", "%s", O(open("", O_RDONLY)));
  T("bad fd", "EBADF", "%s", O(openat(77, "", O_RDONLY | EMPTY)));
  T("NULL", "EFAULT", "%s", O(syscall(SYS_openat, cwd, 0, EMPTY)));

  int f = open("f", O_RDWR | O_CREAT, 0600);
  if (write(f, "hello", 5) != 5) perror("write");
  int pf = open("f", O_PATH);
  char b[16] = "";
  r = openat(pf, "", O_RDONLY | EMPTY);
  long n = read(r, b, sizeof b);
  T("from O_PATH", "5 hello", "%ld %s", n, b);
  // べつの口: 位置も flags もべつ
  int w = openat(r, "", O_WRONLY | O_APPEND | EMPTY);
  n = write(w, "!", 1);
  T("read to write", "1 5 6", "%ld %ld %ld", n, (long)lseek(r, 0, SEEK_CUR), (long)lseek(w, 0, SEEK_CUR));
  T("F_GETFL", "0x4000401", "%#x", fcntl(w, F_GETFL) & ~LARGE);
  T("cloexec", "0", "%d", fcntl(w, F_GETFD));
  close(w);
  w = openat(r, "", O_RDONLY | O_CLOEXEC | EMPTY);
  T("cloexec", "1", "%d", fcntl(w, F_GETFD));
  close(w);
  T("name from a file", "ENOTDIR", "%s", O(openat(pf, "f", O_RDONLY | EMPTY)));
  w = openat(cwd, "f", O_RDONLY | EMPTY);
  T("name from a dir", "1", "%d", same(w, f));
  close(w);
  T("O_DIRECTORY", "ENOTDIR", "%s", O(openat(pf, "", O_DIRECTORY | EMPTY)));
  T("O_DIRECTORY of a dir", "ok", "%s", O(openat(cwd, "", O_DIRECTORY | EMPTY)));
  T("dir to write", "EISDIR", "%s", O(openat(cwd, "", O_RDWR | EMPTY)));
  T("O_CREAT", "ok", "%s", O(openat(pf, "", O_RDWR | O_CREAT | EMPTY, 0600)));
  T("O_CREAT O_EXCL", "EEXIST", "%s", O(openat(pf, "", O_RDWR | O_CREAT | O_EXCL | EMPTY, 0600)));
  T("O_CREAT of a dir", "EISDIR", "%s", O(openat(cwd, "", O_CREAT | EMPTY, 0600)));
  T("O_TMPFILE", "ok", "%s", O(openat(cwd, "", O_RDWR | O_TMPFILE | EMPTY, 0600)));
  T("O_TMPFILE in a file", "ENOTDIR", "%s", O(openat(pf, "", O_RDWR | O_TMPFILE | EMPTY, 0600)));
  T("nobody", "EACCES", "%s", as_nobody(f, EMPTY, ""));
  T("nobody O_PATH", "ok", "%s", as_nobody(f, O_PATH | EMPTY, ""));
  w = openat(cwd, "", O_PATH | EMPTY);
  T("O_PATH", "1 0x4200000", "%d %#x", same(w, cwd), fcntl(w, F_GETFL) & ~LARGE);
  close(w);

  // 名前がなくなっても
  rename("f", "g");
  T("renamed", "ok", "%s", O(openat(pf, "", O_RDONLY | EMPTY)));
  unlink("g");
  w = openat(pf, "", O_RDWR | O_TRUNC | EMPTY);
  struct stat st = {0};
  fstat(w, &st);
  T("unlinked O_TRUNC", "1 0 0", "%d %ld %d", same(w, f), (long)st.st_size, (int)st.st_nlink);
  close(w);
  mkdir("gone", 0755);
  int gone = open("gone", O_PATH);
  rmdir("gone");
  T("removed dir", "ok", "%s", O(openat(gone, "", O_RDONLY | EMPTY)));
  close(gone);

  // リンクそのものの口
  if (symlink("nowhere", "l")) perror("symlink");
  int l = open("l", O_PATH | O_NOFOLLOW);
  T("symlink", "ELOOP", "%s", O(openat(l, "", O_RDONLY | EMPTY)));
  w = openat(l, "", O_PATH | EMPTY);
  memset(b, 0, sizeof b);
  n = readlinkat(w, "", b, sizeof b);
  T("symlink O_PATH", "7 nowhere", "%ld %s", n, b);
  close(w), close(l);

  // 名前のないもの
  int p[2];
  if (pipe(p)) perror("pipe");
  w = openat(p[1], "", O_WRONLY | EMPTY);
  n = write(w, "pipe", 4);
  memset(b, 0, sizeof b);
  long m = read(p[0], b, sizeof b);
  T("pipe", "4 4 pipe", "%ld %ld %s", n, m, b);
  close(w);
  T("pipe O_DIRECTORY", "ENOTDIR", "%s", O(openat(p[0], "", O_DIRECTORY | EMPTY)));
  int so = socket(AF_UNIX, SOCK_STREAM, 0), ev = eventfd(0, 0), nu = open("/dev/null", O_PATH);
  T("socket", "ENXIO", "%s", O(openat(so, "", O_RDONLY | EMPTY)));
  T("eventfd", "ENXIO", "%s", O(openat(ev, "", O_RDONLY | EMPTY)));
  T("device", "ok", "%s", O(openat(nu, "", O_RDWR | EMPTY)));
  close(so), close(ev), close(nu), close(p[0]), close(p[1]);

  // openat2 でも
  T("openat2", "ok", "%s", O(oa2(pf, "", O_RDWR | EMPTY, 0, 0)));
  T("openat2 no flag", "ENOENT", "%s", O(oa2(pf, "", O_RDWR, 0, 0)));
  T("openat2 BENEATH", "ok", "%s", O(oa2(pf, "", O_RDWR | EMPTY, 0, BENEATH)));
  T("openat2 IN_ROOT", "ok", "%s", O(oa2(cwd, "", EMPTY, 0, IN_ROOT)));
  T("openat2 NO_SYMLINKS", "ok", "%s", O(oa2(AT_FDCWD, "", EMPTY, 0, NO_SYMLINKS)));
  T("openat2 BENEATH no flag", "ENOENT", "%s", O(oa2(cwd, "", 0, 0, BENEATH)));
  T("openat2 O_PATH", "ok", "%s", O(oa2(pf, "", O_PATH | EMPTY, 0, 0)));
  close(r), close(pf), close(f), close(cwd);

  // 知らないフラグ: openat は捨て、openat2 は EINVAL
  r = open(".", O_RDONLY | 1 << 27 | 1 << 29);
  T("unknown flags", "0", "%#x", fcntl(r, F_GETFL) & ~LARGE);
  close(r);
  T("unknown openat2", "EINVAL", "%s", O(oa2(AT_FDCWD, ".", 1 << 27, 0, 0)));
  T("unknown high", "EINVAL", "%s", O(oa2(AT_FDCWD, ".", 1ull << 33, 0, 0)));
}

static void regular(void) {
  close(open("r", O_RDWR | O_CREAT, 0644));
  mkdir("d", 0755);
  mkfifo("fifo", 0644);
  if (symlink("r", "lr") || symlink("d", "ld")) perror("symlink");
  int so = socket(AF_UNIX, SOCK_STREAM, 0);
  struct sockaddr_un un = {AF_UNIX, "sock"};
  if (bind(so, (void *)&un, sizeof un)) perror("bind");
  static const struct {
    const char *at, *path;
    uint64_t flags;
    const char *want;
  } t[] = {
      {"file", "r", O_RDONLY, "ok"},
      {"file to write", "r", O_RDWR | O_TRUNC, "ok"},
      {"link to a file", "lr", O_RDONLY, "ok"},
      {"link itself", "lr", O_NOFOLLOW, "EFTYPE"},
      {"dir", "d", O_RDONLY, "EFTYPE"},
      {"dir to write", "d", O_RDWR, "EFTYPE"},
      {"link to a dir", "ld", O_RDONLY, "EFTYPE"},
      {"fifo", "fifo", O_RDONLY, "EFTYPE"},
      {"socket", "sock", O_RDONLY, "EFTYPE"},
      {"device", "/dev/null", O_RDWR, "EFTYPE"},
      {"proc", "/proc/self/status", O_RDONLY, "ok"},
      {"no name", "nothing", O_RDONLY, "ENOENT"},
      {"create", "new", O_RDWR | O_CREAT, "ok"},
      {"create again", "new", O_RDWR | O_CREAT, "ok"},
      {"create O_EXCL", "new", O_RDWR | O_CREAT | O_EXCL, "EEXIST"},
      {"create dir", "d", O_RDWR | O_CREAT, "EISDIR"},
      {"create fifo", "fifo", O_RDWR | O_CREAT, "EFTYPE"},
      {"O_DIRECTORY", "d", O_DIRECTORY, "EINVAL"},
      {"O_PATH", "r", O_PATH, "EINVAL"},
      {"O_TMPFILE", ".", O_TMPFILE | O_RDWR, "EINVAL"},
      {"empty path", "", EMPTY, "EFTYPE"},
  };
  for (unsigned i = 0; i < sizeof t / sizeof *t; i++)
    for (int k = 0; k < 2; k++) {
      if (k && t[i].path[0] == '/') continue;
      char at[60];
      snprintf(at, sizeof at, "regular %s%s", t[i].at, k ? " BENEATH" : "");
      T(at, t[i].want, "%s", O(oa2(AT_FDCWD, t[i].path, t[i].flags | REGULAR, t[i].flags & O_CREAT ? 0644 : 0, k ? BENEATH : 0)));
      if (k && i == 12) unlink("new"), O(open("new", O_CREAT | O_RDWR, 0644));
    }
  int r = (int)oa2(AT_FDCWD, "r", O_RDONLY | REGULAR, 0, 0);
  T("regular F_GETFL", "0", "%#x", fcntl(r, F_GETFL) & ~LARGE);
  close(r);
  int p[2];
  if (pipe(p)) perror("pipe");
  char b[40];
  snprintf(b, sizeof b, "/proc/self/fd/%d", p[0]);
  T("regular pipe", "EFTYPE", "%s", O(oa2(AT_FDCWD, b, REGULAR, 0, 0)));
  T("regular empty pipe", "EFTYPE", "%s", O(oa2(p[0], "", EMPTY | REGULAR, 0, 0)));
  chmod("r", 0), chmod("d", 0);
  T("regular nobody", "EACCES", "%s", as_nobody(AT_FDCWD, REGULAR, "r"));
  T("regular nobody dir", "EFTYPE", "%s", as_nobody(AT_FDCWD, REGULAR, "d"));
}

int main(void) {
  if (geteuid()) return puts("skip: not root"), 0;
  setvbuf(stdout, 0, _IOLBF, 0);
  umask(022);
  mkdir("/tmp/openempty", 0755);
  if (mount("openempty", "/tmp/openempty", "tmpfs", 0, 0) || chdir("/tmp/openempty")) return perror("mount"), 1;
  int r = openat(AT_FDCWD, "", O_RDONLY | EMPTY);
  if (r < 0 && errno == ENOENT) puts("skip: no O_EMPTYPATH");
  else close(r), empty(), regular();
  if (chdir("/")) perror("chdir");
  umount2("/tmp/openempty", MNT_DETACH);
  rmdir("/tmp/openempty");
  printf("%d failed\n", bad);
  return bad != 0;
}
