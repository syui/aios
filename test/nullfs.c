// nullfs (Linux 7.0 から。fs/nullfs.c): からっぽのマウントの namespace (UNSHARE_EMPTY_MNTNS) の根。ずっとからっぽで、作る・
// 消す・変えるはみな断り、ロックも見はりも置けず、読んでも atime は変わらない。その上に tmpfs をかぶせて、中へ入る (Linux の
// selftests の empty_mntns と同じ使いかた)。root でだけ
// test/ldiff.sh --root nullfs で Linux とくらべる。CI (vm-ctests) では、want とちがえば 1
// gcc -O2 -static -o nullfs test/nullfs.c
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/fanotify.h>
#include <sys/file.h>
#include <sys/inotify.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/vfs.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

#define UNSHARE_EMPTY 0x00100000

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
// errno の名前 (r が負なら)
static const char *E(long r) {
  static char b[4][24];
  static int k;
  char *p = b[k = (k + 1) % 4];
  if (r >= 0) return snprintf(p, 24, "%ld", r), p;
  return snprintf(p, 24, "%s", strerrorname_np(errno)), p;
}

struct req {
  uint32_t size, fd;
  uint64_t id, param, ns;
};
static uint64_t ids[16];
static long list(void) {
  struct req q = {32, 0, ~0ull, 0, 0};
  return syscall(458, &q, ids, 16, 0);
}
static uint64_t mnt_id(const char *p) {
  struct statx x;
  return statx(AT_FDCWD, p, 0, 0x4000, &x) ? 0 : x.stx_mnt_id;
}
// statmount: 種類、もと、オプション、根、マウント先、印、親が自分か
static const char *mnt(uint64_t id) {
  static char out[300];
  static struct {
    uint32_t size, mnt_opts;
    uint64_t mask;
    uint32_t major, minor;
    uint64_t magic;
    uint32_t sb_flags, fs_type;
    uint64_t id, parent;
    uint32_t id_old, parent_old;
    uint64_t attr, prop, peer, master, from;
    uint32_t root, point;
    uint64_t ns;
    uint32_t subtype, source;
    uint32_t more[60];
    char pad[4096];
  } s;
  struct req q = {32, 0, id, 0x1 | 0x2 | 0x8 | 0x10 | 0x20 | 0x80 | 0x200, 0};
  if (syscall(457, &q, &s, sizeof s, 0)) return E(-1);
  const char *str = (char *)&s + 512;
#define F(bit, off) (s.mask & (bit) ? str + (off) : "none")
  snprintf(out, sizeof out, "%s %s [%s] %s %s attr %lx sb %x magic %lx %s", F(0x20, s.fs_type), F(0x200, s.source), F(0x80, s.mnt_opts), F(8, s.root), F(0x10, s.point), (long)s.attr,
           s.sb_flags, (long)s.magic, s.id == s.parent ? "top" : "below");
  return out;
}
static const char *names(const char *p) {
  static char b[600];
  *b = 0;
  DIR *d = opendir(p);
  if (!d) return E(-1);
  for (struct dirent *e; (e = readdir(d));) snprintf(b + strlen(b), sizeof b - strlen(b), "%s ", e->d_name);
  closedir(d);
  return b;
}

static void empty(void) {
  struct stat a = {0}, b = {0}, c = {0};
  struct statfs f = {0};
  T("mounts", "1", "%ld", list());
  T("the root", "nullfs nullfs [none] / / attr 20 sb 0 magic 4e554c4c top", "%s", mnt(ids[0]));
  T("the ids", "1 1", "%d %d", mnt_id("/") == ids[0], mnt_id(".") == ids[0]);
  stat("/", &a);
  T("stat", "40555 2 0 0 0 0 ino 1 blksize 4096", "%o %d %d %d %ld %ld ino %ld blksize %ld", a.st_mode, (int)a.st_nlink, a.st_uid, a.st_gid, (long)a.st_size, (long)a.st_blocks, (long)a.st_ino, (long)a.st_blksize);
  struct statx x;
  statx(AT_FDCWD, "/", 0, STATX_BASIC_STATS | STATX_BTIME, &x);
  T("statx", "mask 7ff attributes 2000", "mask %x attributes %lx", x.stx_mask & 0xfff, (long)x.stx_attributes);
  T("times", "1 1", "%d %d", a.st_atim.tv_sec == a.st_mtim.tv_sec, a.st_ctim.tv_sec == a.st_mtim.tv_sec);
  statfs("/", &f);
  T("statfs", "4e554c4c 4096 0 0 0 0 255", "%lx %ld %ld %ld %ld %ld %ld", (long)f.f_type, (long)f.f_bsize, (long)f.f_blocks, (long)f.f_bfree, (long)f.f_files, (long)f.f_ffree, (long)f.f_namelen);
  T("readdir", ". .. ", "%s", names("/"));
  stat("/", &b);
  T("atime after readdir", "0", "%d", memcmp(&a.st_atim, &b.st_atim, sizeof a.st_atim));
  T("..", "0 1", "%d %d", stat("/..", &c), c.st_ino == a.st_ino && c.st_dev == a.st_dev);

  T("open a name", "ENOENT ENOENT", "%s %s", E(open("/x", O_RDONLY)), E(open("/x", O_CREAT | O_RDWR, 0644)));
  T("mkdir", "ENOENT ENOENT", "%s %s", E(mkdir("/x", 0755)), E(mkdir("/x/y", 0755)));
  T("mknod, symlink, link", "ENOENT ENOENT ENOENT", "%s %s %s", E(mknod("/x", S_IFREG | 0644, 0)), E(symlink("/", "/x")), E(link("/", "/x")));
  T("unlink, rmdir, rename", "ENOENT ENOENT ENOENT", "%s %s %s", E(unlink("/x")), E(rmdir("/x")), E(rename("/x", "/y")));
  T("rmdir /", "EBUSY", "%s", E(rmdir("/")));
  T("O_TMPFILE", "EPERM", "%s", E(open("/", O_TMPFILE | O_RDWR, 0644)));
  T("access", "0 EPERM 0", "%s %s %s", E(access("/", R_OK)), E(access("/", W_OK)), E(access("/", X_OK)));
  T("chmod, chown", "EPERM EPERM", "%s %s", E(chmod("/", 0755)), E(chown("/", 1, 1)));
  struct timespec t[2] = {{1, 0}, {1, 0}};
  T("utimes", "EPERM EPERM", "%s %s", E(utimensat(AT_FDCWD, "/", 0, 0)), E(utimensat(AT_FDCWD, "/", t, 0)));
  char v[10];
  T("xattrs", "EOPNOTSUPP EPERM EOPNOTSUPP", "%s %s %s", E(getxattr("/", "user.a", v, 10)), E(setxattr("/", "user.a", "1", 1, 0)), E(listxattr("/", 0, 0)));

  int d = open("/", O_RDONLY | O_DIRECTORY);
  T("lseek", "2 EINVAL 2", "%s %s %s", E(lseek(d, 2, SEEK_SET)), E(lseek(d, -1, SEEK_SET)), E(lseek(d, 0, SEEK_END)));
  T("read, fsync", "EISDIR 0 0", "%s %s %s", E(read(d, v, 1)), E(fsync(d)), E(syncfs(d)));
  T("flock", "ENOLCK ENOLCK ENOLCK", "%s %s %s", E(flock(d, LOCK_SH)), E(flock(d, LOCK_EX | LOCK_NB)), E(flock(d, LOCK_UN)));
  struct flock l = {.l_type = F_RDLCK}, g = {.l_type = F_WRLCK}, u = {.l_type = F_UNLCK};
  T("record locks", "ENOLCK ENOLCK ENOLCK", "%s %s %s", E(fcntl(d, F_SETLK, &l)), E(fcntl(d, F_GETLK, &g)), E(fcntl(d, F_OFD_SETLK, &u)));
  int in = inotify_init();
  T("inotify", "EINVAL", "%s", E(inotify_add_watch(in, "/", IN_ALL_EVENTS)));
  int fan = fanotify_init(FAN_CLASS_NOTIF, O_RDONLY);
  T("fanotify", "EINVAL EINVAL EINVAL", "%s %s %s", E(fanotify_mark(fan, FAN_MARK_ADD, FAN_OPEN | FAN_ONDIR, AT_FDCWD, "/")), E(fanotify_mark(fan, FAN_MARK_ADD | FAN_MARK_MOUNT, FAN_OPEN, AT_FDCWD, "/")),
    E(fanotify_mark(fan, FAN_MARK_ADD | FAN_MARK_FILESYSTEM, FAN_OPEN, AT_FDCWD, "/")));
  close(in), close(fan), close(d);
  T("mount -t nullfs", "ENODEV", "%s", E(mount("n", "/", "nullfs", 0, 0)));
  T("pivot_root", "EBUSY", "%s", E(syscall(SYS_pivot_root, "/", "/") ? -1 : 0));
  T("umount /", "EINVAL", "%s", E(umount2("/", MNT_DETACH)));

  // もう 1 度からっぽに: 新しいマウントで、同じファイルシステム
  uint64_t was = ids[0];
  T("again", "0", "%s", E(unshare(UNSHARE_EMPTY)));
  T("again: mounts", "1 1", "%ld %d", list(), ids[0] != was);
  stat("/", &b);
  T("again: the same directory", "1 1", "%d %d", a.st_dev == b.st_dev, a.st_ino == b.st_ino);

  // 上に tmpfs をかぶせて、fd から中へ
  int fs = syscall(430, "tmpfs", 0);
  T("fsopen", "1", "%d", fs >= 0);
  T("fsconfig", "0", "%s", E(syscall(431, fs, 6, 0, 0, 0)));
  int m = syscall(432, fs, 0, 0);
  T("move_mount", "0", "%s", E(syscall(429, m, "", AT_FDCWD, "/", 4)));
  // ここではまだ、Linux の / は nullfs のまま (aios の / は、いつもいちばん上)。入ってしまえば同じ
  T("fchdir, chroot", "0 0", "%s %s", E(fchdir(m)), E(chroot(".")));
  T("mounts from inside", "1", "%ld", list());
  close(m), close(fs);
  statfs("/", &f);
  T("inside", "1021994", "%lx", (long)f.f_type);
  T("the tmpfs is below the root", "below", "%s", strrchr(mnt(mnt_id("/")), ' ') + 1);
  int w = open("/file", O_CREAT | O_RDWR, 0644);
  T("write", "4", "%s", E(write(w, "test", 4)));
  close(w);
  T("names", ". .. file ", "%s", names("/"));
  mkdir("/proc", 0555);
  T("proc", "0 0", "%s %s", E(mount("p", "/proc", "proc", 0, 0)), E(access("/proc/self/mountinfo", R_OK)));
  // 根の下にかくれた nullfs は見えない
  char l1[1000] = "";
  int q = open("/proc/self/mounts", O_RDONLY);
  if (read(q, l1, sizeof l1 - 1) < 0) bad++;
  close(q);
  for (char *c = l1; *c; c++) if (*c == '\n') *c = '|';
  T("/proc/self/mounts", "none / tmpfs rw,relatime 0 0|p /proc proc rw,relatime 0 0|", "%s", l1);
}

int main(void) {
  alarm(60);
  if (getuid()) return puts("nullfs: only as root"), 0;
  pid_t p = fork();
  if (!p) {
    int nofs = 1;
    FILE *f = fopen("/proc/filesystems", "r");
    for (char l[100]; f && fgets(l, sizeof l, f);) nofs &= !strstr(l, "nullfs");
    T("not in /proc/filesystems", "1", "%d", nofs);
    T("unshare", "0", "%s", E(unshare(UNSHARE_EMPTY)));
    empty();
    _exit(bad > 100 ? 100 : bad);
  }
  int st = 0;
  waitpid(p, &st, 0);
  bad = WIFEXITED(st) ? WEXITSTATUS(st) : 1;
  printf("nullfs: %d failed\n", bad);
  return !!bad;
}
