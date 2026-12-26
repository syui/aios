// Linux 7.5 で変わる、小さな答え (7.4 までの Linux では、前の答えのまま "old" と出す):
//   listns の spare2 が 0 でなければ EINVAL、mremap で伸ばした先がファイルにありえない位置なら EINVAL、
//   まだどこにもつけていないマウント (fsmount、open_tree の OPEN_TREE_CLONE) の口の statmount (STATMOUNT_BY_FD)、
//   からっぽのマウントの namespace をほかの namespace から見る statmount と listmount、
//   ソケットの拡張属性が 128 こか 128 KiB のときの書きかえ (ENOSPC だった)、
//   open の O_CREAT | O_DIRECTORY | O_EXCL (ディレクトリを作ってそのまま開く: EINVAL だった)、
//   入っていない送り元の MCAST_LEAVE_SOURCE_GROUP のあとも組のものが届く (何も届かなくなった)、
//   sched_setattr の SCHED_FLAG_KEEP_PARAMS でほかの決まりにするのは EINVAL (変えないで 0 だった)
// それと、はなれたマウントの中のもののマウントの番号 (statx)、もとの名前へのリンク (EXDEV: これは前からおなじ)。root でだけ
// test/ldiff.sh --root linux75 で Linux とくらべる。CI (vm-ctests) では、want とちがえば 1
// gcc -O2 -static -o linux75 test/linux75.c
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <net/if.h>
#include <netinet/in.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/utsname.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

static int bad, old;
__attribute__((format(printf, 4, 5))) static void T(const char *at, const char *want, const char *was, const char *f, ...) {
  char g[400];
  va_list a;
  va_start(a, f);
  vsnprintf(g, sizeof g, f, a);
  va_end(a);
  if (!strcmp(g, want)) printf("%s: %s\n", at, g);
  else if (old && was && !strcmp(g, was)) printf("%s: old (%s)\n", at, g);
  else printf("%s: %s  <- want %s\n", at, g, want), bad++;
  fflush(stdout);
}
static const char *E(long r) {
  static char b[4][24];
  static int k;
  char *p = b[k = (k + 1) % 4];
  if (r >= 0) return snprintf(p, 24, "%ld", r), p;
  return snprintf(p, 24, "%s", strerrorname_np(errno)), p;
}

struct nsreq {
  uint32_t size, spare;
  uint64_t last;
  uint32_t type, spare2;
  uint64_t user;
};
struct req {
  uint32_t size, fd;
  uint64_t id, param, ns;
};
static union {
  struct {
    uint32_t size, mnt_opts;
    uint64_t mask;
    uint32_t major, minor;
    uint64_t magic;
    uint32_t sb_flags, fs_type;
    uint64_t id, parent;
    uint32_t id_old, parent_old;
    uint64_t attr, propagation, peer, master, from;
    uint32_t root, point;
    uint64_t ns;
  };
  char b[4096];
} s;
#define STR(at) (s.b + 512 + (at))
// もとの名前 (種類、もとの中の根、マウント先、namespace、親は自分か)
#define MASK (0x2 | 0x8 | 0x10 | 0x20 | 0x40)
static const char *show(long r) {
  static char o[2][200];
  static int k;
  char *p = o[k ^= 1];
  if (r) return E(r);
  snprintf(p, 200, "%s root %s, point %s, ns %d, top %d", s.mask & 0x20 ? STR(s.fs_type) : "-", s.mask & 0x8 ? STR(s.root) : "-", s.mask & 0x10 ? STR(s.point) : "-", s.mask & 0x40 ? s.ns != 0 : -1, s.id == s.parent);
  return p;
}
static long byfd(int fd) {
  memset(&s, 0, sizeof s);
  return syscall(457, &(struct req){32, fd, 0, MASK, 0}, &s, sizeof s, 1);
}
static uint64_t mid(int fd, const char *n, int *root) {
  struct statx x;
  if (statx(fd, n, AT_EMPTY_PATH, 0x4000, &x)) return 0;
  if (root) *root = !!(x.stx_attributes & 0x2000);
  return x.stx_mnt_id;
}

// open でディレクトリを作る
#define MKDIR (O_CREAT | O_DIRECTORY | O_EXCL)
static const char *O(long r) {
  const char *s = E(r);
  if (r >= 0) close((int)r), s = "ok";
  return s;
}
static long oa2(int dirfd, const char *path, uint64_t flags, uint64_t mode, uint64_t resolve) {
  return syscall(437, dirfd, path, &(uint64_t[3]){flags, mode, resolve}, 24);
}
static void mkdir_open(void) {
  char top[] = "/tmp/linux75dXXXXXX";
  if (!mkdtemp(top) || chdir(top)) {
    perror("mkdtemp");
    return;
  }
  mode_t um = umask(022);
  // どの版でも EINVAL
  T("mkdir no O_EXCL", "EINVAL", 0, "%s", O(open("d", O_CREAT | O_DIRECTORY, 0755)));
  T("mkdir O_RDWR", "EINVAL", 0, "%s", O(open("d", MKDIR | O_RDWR, 0755)));
  T("mkdir O_WRONLY", "EINVAL", 0, "%s", O(open("d", MKDIR | O_WRONLY, 0755)));
  T("mkdir O_TRUNC", "EINVAL", 0, "%s", O(open("d", MKDIR | O_TRUNC, 0755)));
  T("mkdir O_TMPFILE", "EINVAL", 0, "%s", O(open("d", MKDIR | O_TMPFILE | O_RDWR, 0755)));
  T("mkdir none", "ENOENT", 0, "%s", E(access("d", F_OK)));

  int in = inotify_init1(IN_NONBLOCK);
  inotify_add_watch(in, ".", IN_CREATE | IN_OPEN | IN_CLOSE);
  int fd = open("d", MKDIR | O_CLOEXEC, 07777);
  T("mkdir", "ok", "EINVAL", "%s", fd < 0 ? E(-1) : "ok");
  if (fd >= 0) {
    struct stat a = {0}, b = {0};
    fstat(fd, &a), stat("d", &b);
    T("mkdir stat", "1 41755", 0, "%d %o", a.st_ino == b.st_ino && a.st_dev == b.st_dev, a.st_mode);
    T("mkdir flags", "1 1", 0, "%d %d", fcntl(fd, F_GETFD), (fcntl(fd, F_GETFL) & (O_CREAT | O_EXCL | O_DIRECTORY)) == O_DIRECTORY);
    char ev[400] __attribute__((aligned(8))), got[80] = "";
    long n = read(in, ev, sizeof ev);
    for (long i = 0; i < n; i += sizeof(struct inotify_event) + ((struct inotify_event *)(ev + i))->len)
      snprintf(got + strlen(got), sizeof got - strlen(got), "%s%x", i ? " " : "", ((struct inotify_event *)(ev + i))->mask);
    T("mkdir events", "40000100 40000020", 0, "%s", got);
    const char *in1 = O(openat(fd, "f", O_CREAT | O_RDWR, 0600)), *in2 = O(openat(fd, "e/", MKDIR, 0700));
    T("mkdir inside", "ok ok 1", 0, "%s %s %d", in1, in2, !access("d/e/.", F_OK));
    fchmod(fd, 02775);
    close(openat(fd, "g", MKDIR, 0750));
    stat("d/g", &a);
    T("mkdir in setgid", "42750", 0, "%o", a.st_mode);
    close(fd);

    if (symlink("nowhere", "l") || symlink("d", "ld")) perror("symlink");
    close(open("f", O_CREAT, 0600));
    static const char *const there[] = {"d", "d/", "f", "l", "ld", "ld/", ".", "..", "/", "d/."};
    for (unsigned i = 0; i < sizeof there / sizeof *there; i++) {
      char at[40];
      snprintf(at, sizeof at, "mkdir over %s", there[i]);
      const char *r1 = O(open(there[i], MKDIR, 0755)), *r2 = O(oa2(AT_FDCWD, there[i], MKDIR, 0755, 0x10 /* RESOLVE_IN_ROOT */));
      T(at, "EEXIST EEXIST", 0, "%s %s", r1, r2);
    }
    const char *r1 = O(open("no/x", MKDIR, 0755)), *r2 = O(open("f/x", MKDIR, 0755));
    T("mkdir in none", "ENOENT ENOTDIR", 0, "%s %s", r1, r2);
    r1 = O(oa2(AT_FDCWD, "d/b///", MKDIR, 0755, 0x8 /* RESOLVE_BENEATH */)), r2 = O(oa2(AT_FDCWD, "../x", MKDIR, 0755, 0x8));
    T("mkdir BENEATH", "ok EXDEV 0", 0, "%s %s %d", r1, r2, access("d/b/.", F_OK));
    r1 = O(oa2(AT_FDCWD, "o", MKDIR | O_PATH, 0, 0)), r2 = O(open("o", MKDIR | O_PATH, 0755));
    T("mkdir O_PATH", "EINVAL ENOENT", 0, "%s %s", r1, r2);
    r1 = O(oa2(AT_FDCWD, "o", MKDIR | 1ull << 32, 0755, 0)), r2 = O(openat(AT_FDCWD, "", MKDIR | 1 << 26, 0755));
    T("mkdir regular, empty", "EINVAL EEXIST", 0, "%s %s", r1, r2);
    r1 = O(open("direct", MKDIR | O_DIRECT, 0755));
    T("mkdir O_DIRECT", "EINVAL 0", 0, "%s %d", r1, access("direct", F_OK));
    fflush(stdout);
    int k = fork(), st = 0;
    if (!k) {
      if (chmod(".", 0755) || setresuid(65534, 65534, 65534)) _exit(100);
      _exit(open("n", MKDIR, 0755) < 0 ? errno : 0);
    }
    waitpid(k, &st, 0);
    T("mkdir nobody", "13", 0, "%d", WEXITSTATUS(st));
    if (!mount("linux75", "d", "tmpfs", MS_RDONLY, 0)) {
      r1 = O(open("d/x", MKDIR, 0755));
      T("mkdir read-only", "EROFS", 0, "%s", r1);
      umount2("d", MNT_DETACH);
    }
  }
  close(in);
  umask(um);
  static const char *const all[] = {"d/f", "f", "l", "ld"}, *const dirs[] = {"d/e", "d/g", "d/b", "d", "direct"};
  for (unsigned i = 0; i < 4; i++) unlink(all[i]);
  for (unsigned i = 0; i < 5; i++) rmdir(dirs[i]);
  if (chdir("/")) perror("chdir");
  T("mkdir cleaned", "0", 0, "%s", E(rmdir(top)));
}

// 組に入ってから、入っていない送り元をやめる (EADDRNOTAVAIL): しくじっただけなので、組のものはそのまま届く。7.4 までは、
// しぼりかたが INCLUDE {} に変わって、何も届かなくなった
static const char *heard(int rx, int tx, const void *to, socklen_t len) {
  char b[8] = "";
  if (sendto(tx, "hello", 6, 0, to, len) != 6) return E(-1);
  return recv(rx, b, sizeof b, 0) == 6 && !strcmp(b, "hello") ? "heard" : E(-1);
}

static void leave_source(void) {
  struct timeval tv = {0, 300000};
  int one = 1, lo = if_nametoindex("lo");
  struct sockaddr_in g = {.sin_family = AF_INET, .sin_port = htons(7505), .sin_addr.s_addr = htonl(0xef090909)};
  struct sockaddr_in src = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(0x7f000009)};
  struct ip_mreqn m = {.imr_multiaddr = g.sin_addr, .imr_ifindex = lo};
  struct group_source_req r = {.gsr_interface = lo};
  int rx = socket(AF_INET, SOCK_DGRAM, 0), tx = socket(AF_INET, SOCK_DGRAM, 0);
  setsockopt(rx, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  setsockopt(rx, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
  bind(rx, (void *)&g, sizeof g);
  setsockopt(tx, IPPROTO_IP, IP_MULTICAST_IF, &m, sizeof m);
  const char *in = E(setsockopt(rx, IPPROTO_IP, IP_ADD_MEMBERSHIP, &m, sizeof m));
  T("join", "0 heard", 0, "%s %s", in, heard(rx, tx, &g, sizeof g));
  memcpy(&r.gsr_group, &g, sizeof g);
  memcpy(&r.gsr_source, &src, sizeof src);
  T("leave a source", "EADDRNOTAVAIL", 0, "%s", E(setsockopt(rx, IPPROTO_IP, MCAST_LEAVE_SOURCE_GROUP, &r, sizeof r)));
  T(" and after it", "heard", "EAGAIN", "%s", heard(rx, tx, &g, sizeof g));
  close(rx), close(tx);

  // IPv6 は、しぼりかたを読む (lo には ff00::/8 への道がないので、送れない)
  struct sockaddr_in6 g6 = {.sin6_family = AF_INET6}, src6 = {.sin6_family = AF_INET6};
  inet_pton(AF_INET6, "ff12::7575", &g6.sin6_addr);
  inet_pton(AF_INET6, "fe80::9", &src6.sin6_addr);
  struct ipv6_mreq m6 = {.ipv6mr_multiaddr = g6.sin6_addr, .ipv6mr_interface = lo};
  rx = socket(AF_INET6, SOCK_DGRAM, 0);
  T("join v6", "0", 0, "%s", E(setsockopt(rx, IPPROTO_IPV6, IPV6_JOIN_GROUP, &m6, sizeof m6)));
  memcpy(&r.gsr_group, &g6, sizeof g6);
  memcpy(&r.gsr_source, &src6, sizeof src6);
  T("leave a source v6", "EADDRNOTAVAIL", 0, "%s", E(setsockopt(rx, IPPROTO_IPV6, MCAST_LEAVE_SOURCE_GROUP, &r, sizeof r)));
  struct group_filter gf = {.gf_interface = lo, .gf_fmode = 9};
  memcpy(&gf.gf_group, &g6, sizeof g6);
  socklen_t gl = GROUP_FILTER_SIZE(0);
  in = E(getsockopt(rx, IPPROTO_IPV6, MCAST_MSFILTER, &gf, &gl));
  T(" and after it v6", "0 exclude", "0 include", "%s %s", in, gf.gf_fmode == MCAST_EXCLUDE ? "exclude" : gf.gf_fmode == MCAST_INCLUDE ? "include" : "?");
  close(rx);
}

// KEEP_PARAMS (決まりはそのまま) で、ほかの決まりに
static void keep_params(void) {
  struct {
    uint32_t size, policy;
    uint64_t flags;
    int32_t nice;
    uint32_t prio;
    uint64_t runtime, deadline, period;
  } a = {48, SCHED_BATCH, 0x10, 0, 0, 0, 0, 0};
  const char *x1 = E(syscall(SYS_sched_setattr, 0, &a, 0));
  int now = sched_getscheduler(0);
  a.policy = SCHED_OTHER;
  const char *x2 = E(syscall(SYS_sched_setattr, 0, &a, 0));
  T("KEEP_PARAMS and another policy", "EINVAL, now 0, same 0", "0, now 0, same 0", "%s, now %d, same %s", x1, now, x2);
}

int main(void) {
  if (geteuid()) return puts("skip: not root"), 0;
  setvbuf(stdout, 0, _IOLBF, 0);
  struct utsname u;
  uname(&u);
  int a = 0, b = 0;
  sscanf(u.release, "%d.%d", &a, &b);
  old = a < 7 || (a == 7 && b < 5);
  uint64_t ids[64];

  long r = syscall(470, &(struct nsreq){32, 0, 0, 0x08000000, 0, 0}, ids, 8, 0);
  T("listns", "1", 0, "%d", r > 0);
  T("listns spare2", "EINVAL", "1", "%s", E((r = syscall(470, &(struct nsreq){32, 0, 0, 0x08000000, 1, 0}, ids, 8, 0)) > 0 ? 1 : r));

  // ファイルの、いちばん後ろの位置
  char f[] = "/tmp/linux75XXXXXX";
  int fd = mkstemp(f);
  off_t last = 0x7fffffffffff0000;  // MAX_LFS_FILESIZE の手前の 64 KiB
  void *p = mmap(0, 4096, PROT_READ, MAP_SHARED, fd, last);
  T("map near the end", "ok", 0, "%s", p == MAP_FAILED ? E(-1) : "ok");
  void *big = mmap(0, 0x20000, PROT_READ, MAP_SHARED, fd, last);
  T("map over the end", "EOVERFLOW", 0, "%s", big == MAP_FAILED ? E(-1) : "ok");
  void *q = mremap(p, 4096, 0x8000, MREMAP_MAYMOVE);
  T("grow", "ok", 0, "%s", q == MAP_FAILED ? E(-1) : "ok");
  void *v = mremap(q, 0x8000, 0x20000, MREMAP_MAYMOVE);
  T("grow over the end", "EINVAL", "ok", "%s", v == MAP_FAILED ? E(-1) : "ok");
  close(fd);

  mkdir_open();
  leave_source();
  keep_params();

  // ソケットの拡張属性: 限りは、書いたあとの数と大きさで
  int so = socket(AF_UNIX, SOCK_STREAM, 0), n = 0;
  char name[24];
  static char val[1 << 17];
  while (n < 200 && (snprintf(name, sizeof name, "user.n%d", n), fsetxattr(so, name, "v", 1, 0) == 0)) n++;
  T("socket xattrs", "128 ENOSPC", 0, "%d %s", n, E(-1));
  const char *x1 = E(fsetxattr(so, "user.n5", "w", 1, 0)), *x2 = E(fsetxattr(so, "user.n5", "ww", 2, XATTR_REPLACE)), *x3;
  T("replace at 128", "0 0", "ENOSPC ENOSPC", "%s %s", x1, x2);
  x1 = E(fsetxattr(so, "user.n5", "w", 1, XATTR_CREATE)), x2 = E(fsetxattr(so, "user.new", "w", 1, XATTR_REPLACE));
  T("create and replace at 128", "EEXIST ENODATA", "ENOSPC ENOSPC", "%s %s", x1, x2);
  close(so);
  so = socket(AF_UNIX, SOCK_STREAM, 0);
  x1 = E(fsetxattr(so, "user.a", val, 1 << 16, 0)), x2 = E(fsetxattr(so, "user.b", val, 1 << 16, 0)), x3 = E(fsetxattr(so, "user.c", "v", 1, 0));
  T("two of 64 KiB", "0 0 ENOSPC", 0, "%s %s %s", x1, x2, x3);
  x1 = E(fsetxattr(so, "user.a", val, 1 << 16, 0)), x2 = E(fsetxattr(so, "user.a", "v", 1, 0));
  T("replace at 128 KiB", "0 0", "ENOSPC ENOSPC", "%s %s", x1, x2);
  close(so);

  // まだつけていないマウント
  if (unshare(CLONE_NEWNS) || mount(0, "/", 0, MS_REC | MS_PRIVATE, 0)) return perror("unshare"), 1;
  int fs = syscall(SYS_fsopen, "tmpfs", 0);
  syscall(SYS_fsconfig, fs, 6 /* CREATE */, 0, 0, 0);
  int m = syscall(SYS_fsmount, fs, 0, 0);
  T("fsmount", "tmpfs root /, point /, ns 1, top 1", "ENOENT", "%s", show(byfd(m)));
  mkdirat(m, "d", 0755);
  close(openat(m, "f", O_CREAT | O_WRONLY, 0644));
  int root = -1, sub = -1;
  uint64_t in = mid(m, "", &root), deep = mid(m, "d", &sub);
  T("its mount id", "own 1, same below 1, mount root 1 0", 0, "own %d, same below %d, mount root %d %d", in > 0x80000000 && in != mid(AT_FDCWD, "/", 0), in == deep, root, sub);
  T("by id", "ENOENT", 0, "%s", E(syscall(457, &(struct req){32, 0, in, MASK, 0}, &s, sizeof s, 0)));
  // つけると、ふつうのマウントに
  mkdir("/tmp/linux75", 0755);
  if (mount("tmpfs", "/tmp/linux75", "tmpfs", 0, "")) perror("mount");
  mkdir("/tmp/linux75/m", 0755);
  mkdir("/tmp/linux75/e", 0755);
  close(open("/tmp/linux75/f", O_CREAT | O_WRONLY, 0644));
  T("move_mount", "0", 0, "%s", E(syscall(SYS_move_mount, m, "", AT_FDCWD, "/tmp/linux75/m", 4)));
  T("attached", "tmpfs root /, point /tmp/linux75/m, ns 1, top 0", 0, "%s", show(byfd(m)));
  // 写したもの: ひとつだけ、下のものといっしょに (根のすぐ下のものから見るので、根のマウント先は見えない)
  int c1 = syscall(SYS_open_tree, AT_FDCWD, "/tmp/linux75", 1), c2 = syscall(SYS_open_tree, AT_FDCWD, "/tmp/linux75", 1 | AT_RECURSIVE);
  T("clone", "tmpfs root /, point /, ns 1, top 1", "ENOENT", "%s", show(byfd(c1)));
  T("clone tree", "tmpfs root /, point -, ns 1, top 1", 0, "%s", show(byfd(c2)));
  int m2 = openat(c2, "m", O_PATH);
  T(" below", "tmpfs root /, point /, ns 1, top 0", 0, "%s", show(byfd(m2)));
  T(" parent", "1", 0, "%d", s.parent == mid(c2, "", 0));
  int c3 = syscall(SYS_open_tree, AT_FDCWD, "/tmp/linux75/e", 1);
  T("clone of a directory", "tmpfs root /e, point /, ns 1, top 1", "ENOENT", "%s", show(byfd(c3)));
  // ちがうマウントなので、もとの名前とのあいだではリンクも名前を変えるのもできない
  T("link out", "EXDEV", 0, "%s", E(linkat(c1, "f", AT_FDCWD, "/tmp/linux75/g", 0)));
  T("rename in", "EXDEV", 0, "%s", E(renameat(AT_FDCWD, "/tmp/linux75/f", c1, "g")));
  T("link inside", "0", 0, "%s", E(linkat(c1, "f", c1, "g", 0)));

  // からっぽの namespace を外から
  int go[2], done[2];
  if (pipe(go) || pipe(done)) return perror("pipe"), 1;
  pid_t k = fork();
  if (!k) {
    int e = syscall(SYS_unshare, 0x00100000 /* UNSHARE_EMPTY_MNTNS */) ? errno : 0;
    if (write(done[1], &e, 4) != 4) _exit(1);
    char x;
    if (read(go[0], &x, 1) != 1) _exit(1);
    _exit(0);
  }
  int e = -1;
  if (read(done[0], &e, 4) != 4) perror("read");
  char path[40];
  snprintf(path, sizeof path, "/proc/%d/ns/mnt", k);
  int nfd = open(path, O_RDONLY);
  uint64_t nsid = 0;
  long ge = ioctl(nfd, _IOR(0xb7, 0x5, uint64_t), &nsid);
  T("empty ns", "0 0 1", 0, "%d %s %d", e, E(ge), nsid != 0);
  r = syscall(458, &(struct req){32, 0, ~0ull, 0, nsid}, ids, 64, 0);
  T("listmount", "1", "ENOENT", "%s", E(r));
  if (r == 1) {
    memset(&s, 0, sizeof s);
    T("statmount", "nullfs root /, point /, ns 1, top 1", "ENOENT", "%s", show(syscall(457, &(struct req){32, 0, ids[0], MASK, nsid}, &s, sizeof s, 0)));
  }
  if (write(go[1], "x", 1) != 1) perror("write");
  waitpid(k, 0, 0);
  close(c1), close(c2), close(c3), close(m), close(m2);
  umount2("/tmp/linux75", MNT_DETACH);
  rmdir("/tmp/linux75");
  unlink(f);
  printf("%d failed\n", bad);
  return bad != 0;
}
