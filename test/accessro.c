// access(2) の W_OK と読むだけのもの、変えられないもの (Linux の do_faccessat と inode_permission の順):
// 読むだけのファイルシステム → EROFS、chattr +i → EPERM (root も)、mode → EACCES、読むだけのマウント → EROFS (特別なファイルは
// よい)。実行の X_OK は、noexec のマウントのふつうのファイルなら EACCES。O_TMPFILE も chattr +i のディレクトリは EPERM。root でだけ
// test/ldiff.sh --root accessro (chattr を見るには accessro @home: ext4 のところ) で Linux とくらべる。CI (vm-ctests) では、want とちがえば 1
// gcc -O2 -static -o accessro test/accessro.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <sched.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
__attribute__((format(printf, 3, 4))) static void T(const char *at, const char *want, const char *f, ...) {
  char g[400];
  va_list a;
  va_start(a, f);
  vsnprintf(g, sizeof g, f, a);
  va_end(a);
  int ok = !strcmp(g, want);
  printf("%s: %s", at, g);
  if (!ok) printf("  <- want %s", want), bad++;
  puts("");
  fflush(stdout);
}
static const char *E(long r) { return r >= 0 ? "ok" : strerrorname_np(errno); }
// ディレクトリ、ファイル (0644)、書けないファイル (0444)、パイプ、装置に W_OK
static const char *w(void) {
  static char b[300];
  static const char *n[] = {"m", "m/f", "m/r", "m/p", "m/z", "m/none"};
  *b = 0;
  for (int i = 0; i < 6; i++) snprintf(b + strlen(b), sizeof b - strlen(b), "%s%s", i ? " " : "", E(access(n[i], W_OK)));
  return b;
}
static const char *x(void) {
  static char b[100];
  *b = 0;
  snprintf(b, sizeof b, "%s ", E(access("m", X_OK)));
  strcat(b, E(access("m/x", X_OK)));
  strcat(b, " "), strcat(b, E(access("m/x", X_OK | W_OK)));
  strcat(b, " "), strcat(b, E(access("m/f", X_OK)));
  return b;
}
static void as_nobody(const char *at, const char *want, const char *(*f)(void)) {
  int p[2];
  char b[300] = "";
  if (pipe(p)) return;
  if (!fork()) {
    if (setresgid(65534, 65534, 65534) || setresuid(65534, 65534, 65534)) _exit(1);
    const char *s = f();
    if (write(p[1], s, strlen(s)) < 0) _exit(1);
    _exit(0);
  }
  close(p[1]);
  if (read(p[0], b, sizeof b - 1) < 0) *b = 0;
  close(p[0]);
  wait(0);
  T(at, want, "%s", b);
}
static int attr(const char *p, int on) {
  int fd = open(p, O_RDONLY | O_NONBLOCK), f = 0;
  int r = ioctl(fd, FS_IOC_GETFLAGS, &f);
  f = on ? f | FS_IMMUTABLE_FL : f & ~FS_IMMUTABLE_FL;
  if (!r) r = ioctl(fd, FS_IOC_SETFLAGS, &f);
  close(fd);
  return r;
}

int main(int c, char **v) {
  alarm(60);
  if (getuid()) return puts("accessro: only as root"), 0;
  umask(0);
  if (unshare(CLONE_NEWNS) || mount(0, "/", 0, MS_REC | MS_PRIVATE, 0)) return perror("unshare"), 1;
  if (chdir(c > 1 ? v[1] : ".")) return perror(v[1]), 1;
  mkdir("accessro.d", 0777);
  if (chdir("accessro.d")) return perror("accessro.d"), 1;
  mkdir("m", 0777);
  if (mount("t", "m", "tmpfs", 0, "mode=0777")) return perror("tmpfs"), 1;
  close(open("m/f", O_CREAT | O_RDWR, 0644));
  close(open("m/r", O_CREAT | O_RDWR, 0444));
  close(open("m/x", O_CREAT | O_RDWR, 0755));
  mkfifo("m/p", 0666);
  mknod("m/z", S_IFCHR | 0666, makedev(1, 3));
  T("rw", "ok ok ok ok ok ENOENT", "%s", w());
  as_nobody("rw, nobody", "ok EACCES EACCES ok ok ENOENT", w);
  T("rw, x", "ok ok ok EACCES", "%s", x());
  mount(0, "m", 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0);
  T("a read-only mount", "EROFS EROFS EROFS ok ok ENOENT", "%s", w());
  as_nobody("a read-only mount, nobody", "EROFS EACCES EACCES ok ok ENOENT", w);
  T("a read-only mount, x", "ok ok EROFS EACCES", "%s", x());
  int fd = open("m/f", O_PATH), pd = open("m", O_PATH | O_DIRECTORY);
#define A(d, p, mode, fl) E(syscall(439, d, p, mode, fl))
  T("a read-only mount, AT_EMPTY_PATH", "ok EROFS EROFS ENOENT", "%s %s %s %s", A(fd, "", R_OK, AT_EMPTY_PATH), A(fd, "", W_OK, AT_EMPTY_PATH), A(pd, "", W_OK, AT_EMPTY_PATH), A(fd, "", R_OK, 0));
  T("a read-only mount, from a directory", "ok EROFS ok", "%s %s %s", A(pd, "f", R_OK, 0), A(pd, "f", W_OK, 0), A(pd, "p", W_OK, 0));
  close(fd), close(pd);
  symlink("/", "l");
  T("flags", "EINVAL EINVAL EINVAL ok ok ok", "%s %s %s %s %s %s", A(AT_FDCWD, "none", 8, 0), A(AT_FDCWD, "none", 0, 1), A(-1, "x", 0, AT_NO_AUTOMOUNT), A(-1, "/", 7, AT_EACCESS), A(AT_FDCWD, "l", 2, AT_SYMLINK_NOFOLLOW),
    A(AT_FDCWD, "", 7, AT_EMPTY_PATH));
  unlink("l");
  mount(0, "m", 0, MS_REMOUNT | MS_BIND, 0);
  T("rw again", "ok ok ok ok ok ENOENT", "%s", w());
  mount(0, "m", 0, MS_REMOUNT | MS_BIND | MS_NOEXEC, 0);
  T("noexec, x", "ok EACCES EACCES EACCES", "%s", x());
  mount(0, "m", 0, MS_REMOUNT | MS_RDONLY, 0);
  T("a read-only filesystem", "EROFS EROFS EROFS ok ok ENOENT", "%s", w());
  as_nobody("a read-only filesystem, nobody", "EROFS EROFS EROFS ok ok ENOENT", w);
  mount(0, "m", 0, MS_REMOUNT, 0);
  umount2("m", MNT_DETACH);

  // 変えられないもの: ルートのファイルシステム (ext4) で
  close(open("m/f", O_CREAT | O_RDWR, 0644));
  close(open("m/r", O_CREAT | O_RDWR, 0444));
  mkfifo("m/p", 0666);
  mknod("m/z", S_IFCHR | 0666, makedev(1, 3));
  if (attr("m/f", 1) || attr("m/r", 1) || attr("m", 1)) puts("no chattr here");
  else {
    T("immutable", "EPERM EPERM EPERM ok ok ENOENT", "%s", w());
    as_nobody("immutable, nobody", "EPERM EPERM EPERM ok ok ENOENT", w);
    T("immutable, r", "ok ok", "%s %s", E(access("m", R_OK | X_OK)), E(access("m/f", R_OK)));
    T("immutable, O_TMPFILE", "EPERM", "%s", E(open("m", O_TMPFILE | O_RDWR, 0600)));
    attr("m/f", 0), attr("m/r", 0), attr("m", 0);
    T("not any more", "ok ok ok ok ok ENOENT", "%s", w());
  }
  unlink("m/f"), unlink("m/r"), unlink("m/p"), unlink("m/z"), rmdir("m"), rmdir("../accessro.d");
  printf("accessro: %d failed\n", bad);
  return !!bad;
}
