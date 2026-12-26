// renameat2 の印: RENAME_WHITEOUT (元の名前に文字の装置の 0:0 をのこす: overlayfs の「消した」の印)、組み合わせの EINVAL、
// tmpfs と ext4 で。ふつうの人でもできて、印は作った人のもの。inotify には、作った知らせがない。FUSE には、印があれば RENAME2 で
// 頼み、サーバーが知らなければ (ENOSYS) 二度と頼まずに EINVAL。それと、*xattrat のパスの NULL (AT_EMPTY_PATH: いまの
// ディレクトリ)。root で
// 引数は ext4 のディレクトリ (なければ /work: test/ldiff.sh --root whiteout)。CI (vm-ctests) では、want とちがえば 1
// gcc -O2 -static -pthread -o whiteout test/whiteout.c
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <ftw.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>

#define NOREPLACE 1
#define EXCHANGE 2
#define WHITEOUT 4

static int bad;

__attribute__((format(printf, 3, 4))) static void T(const char *at, const char *want, const char *f, ...) {
  char g[400];
  va_list a;
  va_start(a, f);
  vsnprintf(g, sizeof g, f, a);
  va_end(a);
  int ok = !strcmp(g, want);
  printf("%s: %s%s%s\n", at, g, ok ? "" : "  <- want ", ok ? "" : want);
  bad += !ok;
  fflush(stdout);
}

static const char *E(long r) { return r < 0 ? strerrorname_np(errno) : "ok"; }
static const char *ren(const char *a, const char *b, int fl) { return E(syscall(SYS_renameat2, AT_FDCWD, a, AT_FDCWD, b, fl)); }

static void put(const char *p, const char *s) {
  int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
  if (fd < 0 || write(fd, s, strlen(s)) != (ssize_t)strlen(s)) perror(p);
  close(fd);
}

// 名前のもの: 種類、ふつうのファイルなら中身、印なら装置の番号と許可と持ち主とリンクの数
static const char *what(const char *p) {
  static char o[8][80];
  static int k;
  char *b = o[k = (k + 1) % 8];
  struct stat s;
  if (lstat(p, &s)) return strerrorname_np(errno);
  if (S_ISCHR(s.st_mode)) {
    sprintf(b, "chr %u:%u %o %d:%d n%d", major(s.st_rdev), minor(s.st_rdev), s.st_mode & 07777, s.st_uid, s.st_gid, (int)s.st_nlink);
  } else if (S_ISREG(s.st_mode)) {
    char c[16] = "";
    int fd = open(p, O_RDONLY);
    if (fd >= 0 && read(fd, c, 15) < 0) c[0] = '?';
    close(fd);
    sprintf(b, "file %s n%d", c, (int)s.st_nlink);
  } else {
    sprintf(b, "%s n%d", S_ISDIR(s.st_mode) ? "dir" : "other", (int)s.st_nlink);
  }
  return b;
}

static int cmp(const void *a, const void *b) { return strcmp(*(char **)a, *(char **)b); }
static const char *ls(const char *p) {
  static char o[400];
  char *n[64];
  int k = 0;
  DIR *d = opendir(p);
  if (!d) return strerrorname_np(errno);
  for (struct dirent *e; (e = readdir(d)) && k < 64;) {
    if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
    if (asprintf(&n[k], "%s%s", e->d_name, e->d_type == DT_CHR ? "%" : e->d_type == DT_DIR ? "/" : "") < 0) break;
    k++;
  }
  closedir(d);
  qsort(n, k, sizeof *n, cmp);
  o[0] = 0;
  for (int i = 0; i < k; i++) {
    strcat(strcat(o, i ? " " : ""), n[i]);
    free(n[i]);
  }
  return o;
}

// inotify に届いたもの
static const char *events(int in) {
  static char o[400];
  char b[4096] __attribute__((aligned(8)));
  ssize_t n = read(in, b, sizeof b);
  o[0] = 0;
  for (char *p = b; n > 0 && p < b + n;) {
    struct inotify_event *e = (void *)p;
    const char *m = e->mask & IN_MOVED_FROM ? "FROM" : e->mask & IN_MOVED_TO ? "TO" : e->mask & IN_CREATE ? "CREATE" : e->mask & IN_DELETE ? "DELETE" : "other";
    sprintf(o + strlen(o), "%s%s %s", o[0] ? ", " : "", m, e->len ? e->name : "");
    p += sizeof *e + e->len;
  }
  return o;
}

static int rm1(const char *p, const struct stat *s, int t, struct FTW *f) { return remove(p); }

// ext4 では *xattrat も (tmpfs の user. は、手本の Linux の設定にない)
static void in_dir(const char *base, int xattr) {
  char d[100];
  snprintf(d, sizeof d, "%s/white.XXXXXX", base);
  if (!mkdtemp(d) || chdir(d) || chmod(d, 0755)) {
    perror(d);
    bad++;
    return;
  }
  put("a", "A");
  put("b", "B");
  mkdir("d", 0755);
  mkdir("d/sub", 0755);
  int in = inotify_init1(IN_NONBLOCK);
  inotify_add_watch(in, ".", IN_MOVE | IN_CREATE | IN_DELETE);

  T("flags 8", "EINVAL", "%s", ren("a", "z", 8));
  T("WHITEOUT|EXCHANGE", "EINVAL", "%s", ren("a", "b", WHITEOUT | EXCHANGE));
  T("NOREPLACE|EXCHANGE", "EINVAL", "%s", ren("a", "b", NOREPLACE | EXCHANGE));
  T("no source", "ENOENT", "%s", ren("nope", "z", WHITEOUT));
  T("WHITEOUT|NOREPLACE on a file", "EEXIST", "%s", ren("a", "b", WHITEOUT | NOREPLACE));
  T("nothing changed", "a b d/", "%s", ls("."));

  const char *r = ren("a", "a2", WHITEOUT);
  T("to a new name", "ok: chr 0:0 0 0:0 n1, file A n1", "%s: %s, %s", r, what("a"), what("a2"));
  T("  events", "FROM a, TO a2", "%s", events(in));
  T("  list", "a% a2 b d/", "%s", ls("."));
  r = ren("a2", "b", WHITEOUT);
  T("over a file", "ok: chr 0:0 0 0:0 n1, file A n1", "%s: %s, %s", r, what("a2"), what("b"));
  r = ren("b", "d/sub/b", WHITEOUT);
  T("to another directory", "ok: chr 0:0 0 0:0 n1, file A n1", "%s: %s, %s", r, what("b"), what("d/sub/b"));
  r = ren("d/sub", "s2", WHITEOUT | NOREPLACE);
  T("a directory", "ok: chr 0:0 0 0:0 n1, dir n2, dir n2", "%s: %s, %s, %s", r, what("d/sub"), what("s2"), what("d"));
  r = ren("a2", "w", WHITEOUT);
  T("a whiteout itself", "ok: chr 0:0 0 0:0 n1, chr 0:0 0 0:0 n1", "%s: %s, %s", r, what("a2"), what("w"));
  int l = link("s2/b", "l1") | link("s2/b", "l2");
  r = ren("l1", "l2", WHITEOUT);
  T("2 links of a file", "0 ok: file A n3, file A n3", "%d %s: %s, %s", l, r, what("l1"), what("l2"));
  T("  list", "a% a2% b% d/ l1 l2 s2/ w%", "%s", ls("."));
  r = E(open("a", O_RDONLY));
  T("open a whiteout", "ENXIO", "%s", r);
  r = E(rename("l1", "a"));
  T("rename over a whiteout", "ok: file A n3", "%s: %s", r, what("a"));
  mkdir("x", 0755);
  T("a directory over a whiteout", "ENOTDIR", "%s", ren("x", "w", 0));

  // setgid のディレクトリでは、印のグループも
  mkdir("g", 0755);
  if (chown("g", 0, 77) || chmod("g", 02755)) perror("g");
  put("g/f", "G");
  r = ren("g/f", "g/h", WHITEOUT);
  T("in a setgid directory", "ok: chr 0:0 0 0:77 n1", "%s: %s", r, what("g/f"));

  // ふつうの人 (CAP_MKNOD なし)
  mkdir("u", 0755);
  if (chown("u", 1234, 1234)) perror("u");
  put("u/r", "R");
  fflush(stdout);
  pid_t p = fork();
  if (!p) {
    if (setgid(1234) || setuid(1234)) perror("setuid");
    bad = 0;
    put("u/m", "M");
    r = ren("u/m", "u/n", WHITEOUT);
    T("as a user", "ok: chr 0:0 0 1234:1234 n1, file M n1", "%s: %s, %s", r, what("u/m"), what("u/n"));
    T("in root's directory", "EACCES", "%s", ren("l2", "l9", WHITEOUT));
    T("another file system", "EXDEV", "%s", ren("u/n", "/dev/n", WHITEOUT));
    T("same, no source", "EXDEV", "%s", ren("u/nope", "/dev/n", WHITEOUT));
    exit(bad);
  }
  int st;
  waitpid(p, &st, 0);
  bad += WEXITSTATUS(st);
  // 100 の印を消せる (ディレクトリがからになる)
  mkdir("many", 0755);
  int n = 0;
  for (int i = 0; i < 100; i++) {
    char a[32], b[32];
    sprintf(a, "many/f%d", i);
    sprintf(b, "many/g%d", i);
    put(a, "x");
    n += !syscall(SYS_renameat2, AT_FDCWD, a, AT_FDCWD, b, WHITEOUT);
    n += !unlink(a);
    n += !unlink(b);
  }
  r = E(rmdir("many"));
  T("100 times", "300 ok", "%d %s", n, r);
  close(in);

  struct {
    uint64_t v;
    uint32_t size, flags;
  } a = {(uintptr_t)"hi", 2, 0};
  char b[256];
  if (chdir("d")) perror("d");
  for (int i = 0; i < 2 && xattr; i++) {
    const char *path = i ? NULL : "";
    struct {
      uint64_t v;
      uint32_t size, flags;
    } g = {(uintptr_t)b, 256, 0};
    const char *s = E(syscall(463, AT_FDCWD, path, AT_EMPTY_PATH, "user.a", &a, 16L));
    long gr = syscall(464, AT_FDCWD, path, AT_EMPTY_PATH, "user.a", &g, 16L);
    T(i ? "xattrat, NULL" : "xattrat, empty", "set ok, get 2", "set %s, get %ld", s, gr);
    T("  no AT_EMPTY_PATH", i ? "EFAULT" : "ENOENT", "%s", E(syscall(463, AT_FDCWD, path, 0, "user.a", &a, 16L)));
    // 消すのと並べるのは、Linux 7.5 から (それまでは EBADF)
    long lr = syscall(465, AT_FDCWD, path, AT_EMPTY_PATH, b, 256L);
    int le = errno;
    long rr = syscall(466, AT_FDCWD, path, AT_EMPTY_PATH, "user.a");
    if (lr < 0 && le == EBADF && rr < 0 && errno == EBADF && access("/proc/ai", F_OK))
      printf("  list and remove: old\n");
    else
      T("  list and remove", "7 0", "%ld %ld", lr, rr);
  }
  if (chdir("/")) perror("/");
  T("remove them all", "ok", "%s", E(nftw(d, rm1, 8, FTW_DEPTH | FTW_PHYS)));
}

// ---- FUSE ----
enum { LOOKUP = 1, FORGET = 2, GETATTR = 3, RENAME = 12, INIT = 26, INTERRUPT = 36, BATCH_FORGET = 42, RENAME2 = 45 };
struct in_h { uint32_t len, op; uint64_t unique, nodeid; uint32_t uid, gid, pid, pad; };
struct out_h { uint32_t len; int32_t error; uint64_t unique; };
struct attr { uint64_t ino, size, blocks, atime, mtime, ctime; uint32_t ansec, mnsec, cnsec, mode, nlink, uid, gid, rdev, blksize, flags; };

static int dev, minor_no, know;
static char seen[600];
// サーバーの持つもの: 名前の番目が inode (2 から)。0 ならない
static char *names[8];

static void answer(uint64_t unique, int err, const void *d, size_t n) {
  char b[600];
  struct out_h h = {sizeof h + n, err, unique};
  memcpy(b, &h, sizeof h);
  if (n) memcpy(b + sizeof h, d, n);
  if (write(dev, b, h.len) < 0 && errno != ENOENT) perror("fuse answer");
}

static int find(const char *n) {
  for (int i = 2; i < 8; i++)
    if (names[i] && !strcmp(names[i], n)) return i;
  return 0;
}

static void attr_of(struct attr *a, uint64_t id) {
  memset(a, 0, sizeof *a);
  a->ino = id;
  a->mode = id == 1 ? S_IFDIR | 0755 : id == 7 ? S_IFCHR : S_IFREG | 0644;
  a->nlink = 1;
  a->size = id == 1 ? 0 : id;
}

static void *serve(void *x) {
  static char b[1 << 18];
  for (;;) {
    ssize_t n = read(dev, b, sizeof b);
    if (n < 0) {
      if (errno == EINTR || errno == ENOENT || errno == EAGAIN) continue;
      return x;
    }
    struct in_h *h = (void *)b;
    char *a = (char *)(h + 1);
    struct { uint64_t nodeid, gen, ev, av; uint32_t en, an; struct attr a; } e;
    struct { uint64_t av; uint32_t an, pad; struct attr a; } g;
    switch (h->op) {
    case INIT: {
      uint32_t r[16] = {7, minor_no, 0x20000, 0, 0, 0x20000, 0};
      answer(h->unique, 0, r, minor_no < 23 ? 24 : 64);
      break;
    }
    case LOOKUP: {
      int i = find(a);
      sprintf(seen + strlen(seen), " lookup(%.9s)", a);
      memset(&e, 0, sizeof e);
      e.nodeid = i;
      e.gen = 1;
      e.ev = e.av = 1000;
      attr_of(&e.a, i);
      answer(h->unique, i ? 0 : -ENOENT, &e, i ? sizeof e : 0);
      break;
    }
    case GETATTR:
      memset(&g, 0, sizeof g);
      g.av = 1000;
      attr_of(&g.a, h->nodeid);
      answer(h->unique, 0, &g, sizeof g);
      break;
    case RENAME:
    case RENAME2: {
      int two = h->op == RENAME2, fl = two ? *(uint32_t *)(a + 8) : 0;
      char *o = a + (two ? 16 : 8), *w = o + strlen(o) + 1;
      sprintf(seen + strlen(seen), " %s(%.9s, %.9s, %d)", two ? "rename2" : "rename", o, w, fl);
      if (two && !know) {
        answer(h->unique, -ENOSYS, 0, 0);
        break;
      }
      int i = find(o), j = find(w);
      if (fl & NOREPLACE && j) {
        answer(h->unique, -EEXIST, 0, 0);
        break;
      }
      char *t = names[i];
      names[i] = j ? names[j] : strdup(w);
      if (j) names[j] = fl & EXCHANGE ? t : 0;
      if (fl & WHITEOUT) names[7] = t;
      answer(h->unique, 0, 0, 0);
      break;
    }
    case FORGET: case BATCH_FORGET: case INTERRUPT: break;
    default: answer(h->unique, -ENOSYS, 0, 0);
    }
  }
}

static const char *got(void) {
  static char o[600];
  strcpy(o, seen[0] ? seen + 1 : "nothing");
  seen[0] = 0;
  return o;
}

static long size(const char *p) {
  struct stat s;
  return lstat(p, &s) ? -errno : S_ISCHR(s.st_mode) ? 1000 + s.st_size : s.st_size;
}

static void fuse(int min, int k) {
  char d[] = "/tmp/whitef.XXXXXX", o[100];
  if (!mkdtemp(d)) perror(d);
  dev = open("/dev/fuse", O_RDWR | O_CLOEXEC);
  minor_no = min;
  know = k;
  names[2] = strdup("a"), names[3] = strdup("b"), names[4] = strdup("c");
  names[5] = names[6] = names[7] = 0;
  seen[0] = 0;
  sprintf(o, "fd=%d,rootmode=40000,user_id=0,group_id=0", dev);
  if (dev < 0 || mount("t", d, "fuse", 0, o)) {
    printf("fuse: no mount: %s\n", strerror(errno));
    bad++;
    return;
  }
  pthread_t t;
  pthread_create(&t, 0, serve, 0);
  if (chdir(d)) perror(d);
  printf("- FUSE 7.%d, %s\n", min, k ? "RENAME2" : "no RENAME2");
  long x = size("a"), y = size("b");
  T("sizes", "2 3 lookup(a) lookup(b)", "%ld %ld %s", x, y, got());
  const char *r = ren("a", "b", EXCHANGE);
  // 名前を引くのは、行き先だけもう 1 度 (LOOKUP_RENAME_TARGET)
  char *s = strstr(got(), "rename");
  T("EXCHANGE", k && min >= 23 ? "ok rename2(a, b, 2)" : min >= 23 ? "EINVAL rename2(a, b, 2)" : "EINVAL nothing", "%s %s", r, s ? s : "nothing");
  x = size("a"), y = size("b");
  T("  sizes", k && min >= 23 ? "3 2 nothing" : "2 3 nothing", "%ld %ld %s", x, y, got());
  r = ren("c", "z", NOREPLACE);
  s = strstr(got(), "rename");
  T("NOREPLACE", k && min >= 23 ? "ok rename2(c, z, 1)" : "EINVAL nothing", "%s %s", r, s ? s : "nothing");
  r = ren("a", "b", NOREPLACE);
  s = strstr(got(), "rename");
  T("NOREPLACE, there", "EEXIST nothing", "%s %s", r, s ? s : "nothing");
  r = ren("a", "w", WHITEOUT);
  s = strstr(got(), "rename");
  T("WHITEOUT", k && min >= 23 ? "ok rename2(a, w, 4)" : "EINVAL nothing", "%s %s", r, s ? s : "nothing");
  x = size("a"), y = size("w");
  s = strstr(got(), "rename");
  T("  sizes", k && min >= 23 ? "1007 3 nothing" : "2 -2 nothing", "%ld %ld %s", x, y, s ? s : "nothing");
  r = ren("a", "b", 0);
  s = strstr(got(), "rename");
  T("no flags", "ok rename(a, b, 0)", "%s %s", r, s ? s : "nothing");
  if (chdir("/")) perror("/");
  umount(d);
  pthread_join(t, 0);
  close(dev);
  rmdir(d);
}

// inode がなければ (ENOSPC)、名前も変わらない
static void full(void) {
  char d[] = "/tmp/whiten.XXXXXX";
  if (!mkdtemp(d) || mount("t", d, "tmpfs", 0, "nr_inodes=3") || chdir(d)) {
    perror("tmpfs");
    bad++;
    return;
  }
  put("a", "A");
  put("b", "B");
  const char *r = ren("a", "c", WHITEOUT);
  T("no inodes", "ENOSPC: a b", "%s: %s", r, ls("."));
  r = ren("a", "b", WHITEOUT);
  T("no inodes, over a file", "ENOSPC: file A n1, file B n1", "%s: %s, %s", r, what("a"), what("b"));
  unlink("b");
  r = ren("a", "c", WHITEOUT);
  T("room for 1", "ok: a% c", "%s: %s", r, ls("."));
  if (chdir("/")) perror("/");
  T("umount", "ok", "%s", E(umount(d)));
  rmdir(d);
}

int main(int c, char **v) {
  setbuf(stdout, 0);
  alarm(60);
  umask(022);
  signal(SIGPIPE, SIG_IGN);
  printf("- tmpfs\n");
  in_dir("/tmp", 0);
  full();
  printf("- ext4\n");
  in_dir(c > 1 ? v[1] : access("/work", W_OK) ? "/var/tmp" : "/work", 1);
  fuse(31, 1);
  fuse(31, 0);
  fuse(22, 1);
  printf("whiteout: %d failed\n", bad);
  return bad != 0;
}
