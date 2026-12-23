// 大きい木 (statc の表に入りきらない数のファイル) をたどるときの、大きなロックなしの道のたしかめ。Linux と同じ答えになるか:
//   deep      だれも stat していない深いパスを、いきなり stat、stat (ない名前)、open: 途中のディレクトリを 1 段ずつ引く道
//             (statc::learn_dirs)。途中がファイルなら ENOTDIR、シンボリックリンクならその先、通れないディレクトリなら EACCES
//             (uid 65534 で)、マウントがかぶさっていればその中 (root のときだけ)
//   swap      途中のディレクトリを RENAME_EXCHANGE で入れかえるたびに、別のプロセスが、まだたずねていない名前を stat する:
//             入れかえが済んだあとの答えは、いつも新しいほう
//   storm     入れかえつづけるあいだに stat と open + fstat: どちらかの木のもので、混ざらない
//   fstat     書く、切る、chmod、リンク、消す のすぐあとの fstat と fstatat(AT_EMPTY_PATH)。ディレクトリ、パイプ、ない fd、
//             書けない番地。スレッドで分けた表でも
//   grow      ほかのプロセスが書きたすあいだの fstat の大きさは、へらない
//   closedir  opendir と closedir をくりかえして、fd はいちばん小さい空き、2 度目の close は EBADF、dup したほうは生きている、
//             flock は最後の close で外れる、F_NOTIFY は閉じるまで届いて閉じたら届かない、消したディレクトリも閉じられる
//   dents     小さなバッファで分けて読んでも、大きなバッファで 1 度に読んだのと同じ並び。終わりのあとは 0、lseek で頭から。
//             消したディレクトリは、読み終えていても ENOENT
//   dents-reopen  getdents64 の途中で、別のスレッドが同じ番号を閉じて別のディレクトリを開く: 前の口で読んだぶんが、新しい口の
//             位置を進めない
//   gone      開いたまま消したファイルとディレクトリを閉じるのと、開いているものへの rename を、別のプロセスで同時に (カーネルが落ちない)
//   statfs    f_blocks、f_bfree、f_bavail が、スーパーブロックの数 (使えないぶんと root のぶん) と合う (ext4 で root のときだけ)
// 1 行に ok NAME か FAIL NAME (わけ)、おしまいに bigtree: N failed
//   bigtree [DIR [gone]]   DIR (既定 /tmp) の下に bt-PID を作って。gone なら、それだけを
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/statfs.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef RENAME_EXCHANGE
#define RENAME_EXCHANGE 2
#endif

static int fails;
static char base[256], why[256];

static void check(const char *name, int ok) {
  if (ok) printf("ok %s\n", name);
  else printf("FAIL %s (%s)\n", name, why), fails++;
  why[0] = 0;
  fflush(stdout);
}

// ちがったら、はじめのわけだけを残して 0
static int want(int ok, const char *fmt, ...) {
  if (!ok && !why[0]) {
    va_list a;
    va_start(a, fmt);
    vsnprintf(why, sizeof why, fmt, a);
    va_end(a);
  }
  return ok;
}

static char *at(const char *fmt, ...) {
  static char b[8][512];
  static int n;
  char *p = b[n++ % 8];
  int l = snprintf(p, 512, "%s/", base);
  va_list a;
  va_start(a, fmt);
  vsnprintf(p + l, 512 - l, fmt, a);
  va_end(a);
  return p;
}

static void put(const char *p, int size) {
  int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
  if (fd < 0 || ftruncate(fd, size) != 0) perror(p), exit(2);
  close(fd);
}

static long size_of(const char *p) {
  struct stat s;
  return stat(p, &s) == 0 ? (long)s.st_size : -errno;
}

static long open_size(const char *p) {
  struct stat s;
  int fd = open(p, O_RDONLY | O_CLOEXEC);
  if (fd < 0) return -errno;
  long r = fstat(fd, &s) == 0 ? (long)s.st_size : -errno;
  close(fd);
  return r;
}

static void wipe(const char *name) {
  char cmd[600];
  snprintf(cmd, sizeof cmd, "rm -rf %s", at("%s", name));
  if (system(cmd) != 0) want(0, "rm");
}

static void deep(void) {
  int ok = 1;
  mkdir(at("deep"), 0755);
  for (int i = 0; i < 40; i++) {
    mkdir(at("deep/a%d", i), 0755), mkdir(at("deep/a%d/b", i), 0755), mkdir(at("deep/a%d/b/c", i), 0755), mkdir(at("deep/a%d/b/c/d", i), 0755);
    put(at("deep/a%d/b/c/d/f", i), 1000 + i);
    put(at("deep/a%d/b/c/d/g", i), 2000 + i);
  }
  for (int i = 0; i < 40; i++) {
    long r;
    // それぞれの木へ、はじめてのたずねかたを変えて
    if (i % 3 == 0) ok &= (r = size_of(at("deep/a%d/b/c/d/f", i)), want(r == 1000 + i, "stat %d: %ld", i, r));
    if (i % 3 == 1) ok &= (r = size_of(at("deep/a%d/b/c/d/none", i)), want(r == -ENOENT, "missing %d: %ld", i, r));
    if (i % 3 == 2) ok &= (r = open_size(at("deep/a%d/b/c/d/f", i)), want(r == 1000 + i, "open %d: %ld", i, r));
    ok &= (r = size_of(at("deep/a%d/b/c/d/g", i)), want(r == 2000 + i, "second %d: %ld", i, r));
    ok &= (r = size_of(at("deep/a%d/b/none/d/g", i)), want(r == -ENOENT, "missing dir %d: %ld", i, r));
    ok &= (r = size_of(at("deep/a%d/b/c/d/f/x/y", i)), want(r == -ENOTDIR, "through a file %d: %ld", i, r));
    ok &= (r = size_of(at("deep//a%d/./b/c//d/g", i)), want(r == 2000 + i, "// and . %d: %ld", i, r));
    ok &= (r = size_of(at("deep/a%d/b/../b/c/d/g", i)), want(r == 2000 + i, ".. %d: %ld", i, r));
  }
  check("deep", ok);

  // 途中のシンボリックリンク
  ok = 1;
  symlink("a1/b", at("deep/l"));
  symlink("nowhere", at("deep/dead"));
  long r;
  ok &= (r = size_of(at("deep/l/c/d/f")), want(r == 1001, "through a link: %ld", r));
  ok &= (r = open_size(at("deep/l/c/d/g")), want(r == 2001, "open through a link: %ld", r));
  ok &= (r = size_of(at("deep/dead/c/d/g")), want(r == -ENOENT, "through a dead link: %ld", r));
  unlink(at("deep/l"));
  symlink("a2/b", at("deep/l"));
  ok &= (r = size_of(at("deep/l/c/d/f")), want(r == 1002, "link replaced: %ld", r));
  check("deep-link", ok);

  // 通れないディレクトリ: root でない人は EACCES (通れる人が先に覚えさせても)
  ok = 1;
  chmod(at("deep/a3/b"), 0700);
  chmod(at("deep/a4/b/c"), 0644);
  if (getuid() == 0) {
    size_of(at("deep/a3/b/c/d/f"));
    pid_t p = fork();
    if (p == 0) {
      if (setgid(65534) || setuid(65534)) _exit(9);
      if (size_of(at("deep/a3/b/c/d/f")) != -EACCES) _exit(1);
      if (size_of(at("deep/a3/b/c/d/none")) != -EACCES) _exit(2);
      if (open_size(at("deep/a4/b/c/d/f")) != -EACCES) _exit(3);
      if (size_of(at("deep/a5/b/c/d/f")) != 1005) _exit(4);
      _exit(0);
    }
    int st;
    waitpid(p, &st, 0);
    ok &= want(st == 0, "as nobody: %#x", st);
    ok &= (r = size_of(at("deep/a4/b/c/d/f")), want(r == 1004, "root goes in: %ld", r));
  } else {
    ok &= (r = size_of(at("deep/a4/b/c/d/f")), want(r == -EACCES, "0644 dir: %ld", r));
    chmod(at("deep/a4/b/c"), 0755);
    ok &= (r = size_of(at("deep/a4/b/c/d/f")), want(r == 1004, "0755 again: %ld", r));
  }
  check("deep-perm", ok);

  // 途中のマウント
  if (getuid() == 0 && mount("bt", at("deep/a6/b"), "tmpfs", 0, "") == 0) {
    ok = 1;
    ok &= (r = size_of(at("deep/a6/b/c/d/f")), want(r == -ENOENT, "under a mount: %ld", r));
    mkdir(at("deep/a6/b/c"), 0755), mkdir(at("deep/a6/b/c/d"), 0755);
    put(at("deep/a6/b/c/d/f"), 7);
    ok &= (r = size_of(at("deep/a6/b/c/d/f")), want(r == 7, "in the mount: %ld", r));
    ok &= (r = open_size(at("deep/a6/b/c/d/f")), want(r == 7, "open in the mount: %ld", r));
    ok &= want(umount(at("deep/a6/b")) == 0, "umount: %d", errno);
    ok &= (r = size_of(at("deep/a6/b/c/d/f")), want(r == 1006, "after umount: %ld", r));
    check("deep-mount", ok);
  }
}

#define ROUNDS 400
struct shared {
  int round, ack, stop, bad;
  char msg[160];
};

static void swap_dirs(void) {
  syscall(SYS_renameat2, AT_FDCWD, at("sw/p/x"), AT_FDCWD, at("sw/p/y"), RENAME_EXCHANGE);
}

static void swap(void) {
  // 木が 2 つ (x、y)。中のファイルの名前は同じで、大きさは 1 と 2。名前は round ごとに新しい (答えの覚えにない)
  mkdir(at("sw"), 0755), mkdir(at("sw/p"), 0755);
  for (int t = 0; t < 2; t++) {
    mkdir(at("sw/p/%c", "xy"[t]), 0755), mkdir(at("sw/p/%c/m", "xy"[t]), 0755), mkdir(at("sw/p/%c/m/n", "xy"[t]), 0755);
    for (int i = 0; i < ROUNDS; i++) put(at("sw/p/%c/m/n/f%d", "xy"[t], i), t + 1);
  }
  struct shared *s = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  pid_t p = fork();
  if (p == 0) {
    for (int i = 1; i <= ROUNDS; i++) {
      while (__atomic_load_n(&s->round, __ATOMIC_ACQUIRE) < i) sched_yield();
      int w = i % 2 ? 2 : 1;
      long a = size_of(at("sw/p/x/m/n/f%d", i - 1)), b = open_size(at("sw/p/x/m/n/f%d", (i + 7) % ROUNDS)), c = size_of(at("sw/p/y/m/n/f%d", i - 1));
      if ((a != w || b != w || c != 3 - w) && !s->bad++) snprintf(s->msg, sizeof s->msg, "round %d: stat %ld open %ld other %ld, want %d", i, a, b, c, w);
      __atomic_store_n(&s->ack, i, __ATOMIC_RELEASE);
    }
    _exit(0);
  }
  for (int i = 1; i <= ROUNDS; i++) {
    swap_dirs();
    __atomic_store_n(&s->round, i, __ATOMIC_RELEASE);
    while (__atomic_load_n(&s->ack, __ATOMIC_ACQUIRE) < i) sched_yield();
  }
  waitpid(p, 0, 0);
  check("swap", want(s->bad == 0, "%d bad, %s", s->bad, s->msg));

  s->bad = 0;
  pid_t q[3];
  for (int k = 0; k < 3; k++) {
    q[k] = fork();
    if (q[k] == 0) {
      for (int i = k; !__atomic_load_n(&s->stop, __ATOMIC_RELAXED); i += 7) {
        long a = size_of(at("sw/p/x/m/n/f%d", i % ROUNDS)), b = open_size(at("sw/p/x/m/n/f%d", (i + 3) % ROUNDS)), c = size_of(at("sw/p/x/m/n/none%d", i));
        if ((a != 1 && a != 2) || (b != 1 && b != 2) || c != -ENOENT)
          if (!__atomic_fetch_add(&s->bad, 1, __ATOMIC_RELAXED)) snprintf(s->msg, sizeof s->msg, "stat %ld open %ld missing %ld", a, b, c);
      }
      _exit(0);
    }
  }
  for (int i = 0; i < 4000; i++) swap_dirs();
  __atomic_store_n(&s->stop, 1, __ATOMIC_RELAXED);
  for (int k = 0; k < 3; k++) waitpid(q[k], 0, 0);
  check("storm", want(s->bad == 0, "%d bad, %s", s->bad, s->msg));
  munmap(s, 4096);
}

static int same(int fd, const char *path, const char *when) {
  struct stat a, b, c;
  memset(&a, 0, sizeof a), memset(&b, 0, sizeof b), memset(&c, 0, sizeof c);
  if (!want(syscall(SYS_fstat, fd, &a) == 0 && syscall(SYS_newfstatat, fd, "", &b, AT_EMPTY_PATH) == 0, "%s: fstat %d", when, errno)) return 0;
  if (!want(memcmp(&a, &b, sizeof a) == 0, "%s: fstat and AT_EMPTY_PATH differ", when)) return 0;
  if (!path) return 1;
  return want(stat(path, &c) == 0 && memcmp(&a, &c, sizeof a) == 0, "%s: fstat and stat differ (size %ld %ld, nlink %d %d, mode %o %o)", when, (long)a.st_size, (long)c.st_size, (int)a.st_nlink, (int)c.st_nlink, a.st_mode, c.st_mode);
}

static int fstat_all(const char *tag) {
  int ok = 1;
  char *f = at("fs-%s", tag), *g = at("fs2-%s", tag);
  struct stat s;
  int fd = open(f, O_RDWR | O_CREAT | O_TRUNC, 0644);
  ok &= same(fd, f, "new");
  for (int i = 1; i <= 200; i++) {
    if (write(fd, "0123456789", 10) != 10) return 0;
    ok &= want(fstat(fd, &s) == 0 && s.st_size == i * 10, "after write %d: %ld", i, (long)s.st_size);
  }
  ok &= same(fd, f, "written");
  ftruncate(fd, 5);
  ok &= want(fstat(fd, &s) == 0 && s.st_size == 5, "after truncate: %ld", (long)s.st_size);
  chmod(f, 0600);
  ok &= want(fstat(fd, &s) == 0 && (s.st_mode & 07777) == 0600, "after chmod: %o", s.st_mode);
  link(f, g);
  ok &= want(fstat(fd, &s) == 0 && s.st_nlink == 2, "after link: %d", (int)s.st_nlink);
  ok &= same(fd, g, "linked");
  unlink(f);
  ok &= want(fstat(fd, &s) == 0 && s.st_nlink == 1, "after unlink: %d", (int)s.st_nlink);
  unlink(g);
  ok &= want(fstat(fd, &s) == 0 && s.st_nlink == 0 && s.st_size == 5, "after the last unlink: %d", (int)s.st_nlink);
  close(fd);
  ok &= want(fstat(fd, &s) == -1 && errno == EBADF, "closed fd: %d", errno);
  ok &= want(syscall(SYS_newfstatat, fd, "", &s, AT_EMPTY_PATH) == -1 && errno == EBADF, "closed fd, AT_EMPTY_PATH: %d", errno);
  // ほかの種類
  int d = open(base, O_RDONLY | O_DIRECTORY), o = open(base, O_PATH), p[2], n = open("/dev/null", O_RDWR);
  pipe(p);
  ok &= same(d, base, "a directory") & same(o, base, "O_PATH") & same(p[0], 0, "a pipe") & same(n, "/dev/null", "/dev/null");
  ok &= want(fstat(p[0], &s) == 0 && S_ISFIFO(s.st_mode), "pipe mode %o", s.st_mode);
  // 書けない番地と読めないパス
  ok &= want(syscall(SYS_fstat, d, (void *)8) == -1 && errno == EFAULT, "bad buffer: %d", errno);
  ok &= want(syscall(SYS_newfstatat, d, "", (void *)8, AT_EMPTY_PATH) == -1 && errno == EFAULT, "bad buffer, AT_EMPTY_PATH: %d", errno);
  ok &= want(syscall(SYS_newfstatat, d, (void *)8, &s, AT_EMPTY_PATH) == -1 && errno == EFAULT, "bad path: %d", errno);
  ok &= want(syscall(SYS_newfstatat, d, "", &s, 0) == -1 && errno == ENOENT, "empty path without the flag: %d", errno);
  close(d), close(o), close(p[0]), close(p[1]), close(n);
  return ok;
}

static void *fstat_thread(void *a) { return (void *)(long)fstat_all(a); }

static volatile int idle_stop;
static void *idle(void *a) {
  while (!idle_stop) usleep(1000);
  return a;
}

static void grow(void) {
  char *f = at("grow");
  put(f, 0);
  int *stop = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0), ok = 1;
  pid_t p = fork();
  if (p == 0) {
    int fd = open(f, O_WRONLY | O_APPEND);
    for (int i = 0; i < 30000; i++) write(fd, "x", 1);
    __atomic_store_n(stop, 1, __ATOMIC_RELEASE);
    _exit(0);
  }
  int fd = open(f, O_RDONLY);
  long last = 0, n = 0;
  struct stat s;
  while (!__atomic_load_n(stop, __ATOMIC_ACQUIRE)) {
    fstat(fd, &s);
    ok &= want(s.st_size >= last, "went from %ld to %ld", last, (long)s.st_size);
    last = s.st_size, n++;
  }
  fstat(fd, &s);
  ok &= want(s.st_size == 30000, "at the end: %ld", (long)s.st_size);
  waitpid(p, 0, 0);
  close(fd);
  check("grow", ok);
}

static volatile int notified;
static void on_io(int s) { notified = s; }

static int dirs(void) {
  int ok = 1, first = -1;
  mkdir(at("cd"), 0755);
  for (int i = 0; i < 300; i++) mkdir(at("cd/%d", i), 0755);
  for (int r = 0; r < 20; r++)
    for (int i = 0; i < 300; i++) {
      DIR *d = opendir(at("cd/%d", i));
      if (!want(d != 0, "opendir: %d", errno)) return 0;
      if (first < 0) first = dirfd(d);
      ok &= want(dirfd(d) == first, "fd %d, first %d", dirfd(d), first);
      int n = 0;
      while (readdir(d)) n++;
      ok &= want(n == 2, "%d entries", n);
      closedir(d);
    }
  ok &= want(close(first) == -1 && errno == EBADF, "second close: %d", errno);
  int d = open(at("cd/1"), O_RDONLY | O_DIRECTORY), e = dup(d);
  struct stat s;
  close(d);
  ok &= want(fstat(e, &s) == 0 && S_ISDIR(s.st_mode), "dup: %d", errno);
  // flock は、同じ口を持つものがみな閉じたら外れる
  ok &= want(flock(e, LOCK_EX) == 0, "flock: %d", errno);
  int g = open(at("cd/1"), O_RDONLY | O_DIRECTORY);
  ok &= want(flock(g, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK, "second flock: %d", errno);
  close(e);
  ok &= want(flock(g, LOCK_EX | LOCK_NB) == 0, "flock after close: %d", errno);
  close(g);
  // F_NOTIFY (dnotify)
  signal(SIGIO, on_io);
  d = open(at("cd/2"), O_RDONLY | O_DIRECTORY);
  if (fcntl(d, F_NOTIFY, DN_CREATE | DN_MULTISHOT) == 0) {
    notified = 0;
    put(at("cd/2/a"), 1);
    for (int i = 0; i < 100 && !notified; i++) usleep(1000);
    ok &= want(notified == SIGIO, "no SIGIO");
    close(d);
    notified = 0;
    put(at("cd/2/b"), 1);
    usleep(20000);
    ok &= want(!notified, "SIGIO after close");
  } else {
    close(d);
  }
  // 消したディレクトリ
  d = open(at("cd/3"), O_RDONLY | O_DIRECTORY);
  rmdir(at("cd/3"));
  ok &= want(fstat(d, &s) == 0 && s.st_nlink == 0, "removed directory: nlink %d", (int)s.st_nlink);
  ok &= want(close(d) == 0, "close the removed directory: %d", errno);
  ok &= want(mkdir(at("cd/3"), 0755) == 0, "mkdir again: %d", errno);
  return ok;
}

// ---- getdents64

struct dent {
  unsigned long long ino;
  long long off;
  unsigned short len;
  unsigned char type;
  char name[];
};

// fd を cap ずつ終わりまで読んで、名前と d_off を out に並べる。足した数か -errno
static int slurp(int fd, int cap, char *out, int max) {
  long long store[4096];
  char *b = (char *)store;
  int n = 0, r;
  out[0] = 0;
  while ((r = syscall(SYS_getdents64, fd, b, cap)) > 0)
    for (int o = 0; o < r;) {
      struct dent *d = (struct dent *)(b + o);
      n += snprintf(out + n, max - n, "%s:%llx ", d->name, d->off);
      o += d->len;
    }
  return r < 0 ? -errno : n;
}

static int dents(void) {
  static char a[1 << 16], b[1 << 16];
  int ok = 1;
  mkdir(at("ls"), 0755);
  for (int i = 0; i < 300; i++) put(at("ls/file-%d", i), 0);
  int d = open(at("ls"), O_RDONLY | O_DIRECTORY);
  int n = slurp(d, 32768, a, sizeof a), m;
  ok &= want(n > 300, "first listing: %d", n);
  m = slurp(d, 32768, b, sizeof b);
  ok &= want(m == 0, "after the end: %d", m);
  m = slurp(d, 32768, b, sizeof b);
  ok &= want(m == 0, "after the end again: %d", m);
  for (int cap = 48; cap <= 4096; cap = cap * 3 + 1) {
    lseek(d, 0, SEEK_SET);
    m = slurp(d, cap, b, sizeof b);
    ok &= want(m == n && !strcmp(a, b), "buffer of %d: %d bytes, not %d", cap, m, n);
  }
  close(d);
  // 消したディレクトリ: 読み終えた口も、まだの口も
  mkdir(at("ls/gone"), 0755);
  int x = open(at("ls/gone"), O_RDONLY | O_DIRECTORY), y = open(at("ls/gone"), O_RDONLY | O_DIRECTORY);
  m = slurp(x, 4096, b, sizeof b);
  ok &= want(m > 0, "empty directory: %d", m);
  rmdir(at("ls/gone"));
  m = slurp(x, 4096, b, sizeof b);
  ok &= want(m == -ENOENT, "removed, read before: %d", m);
  m = slurp(y, 4096, b, sizeof b);
  ok &= want(m == -ENOENT, "removed, not read: %d", m);
  close(x), close(y);
  return ok;
}

static volatile int turn, done_turn, re_fd, re_got;
// 1 回の番に 1 度だけ読んで、だれの名前だったか (a、b、0 は終わり、負は -errno)
static void *re_reader(void *u) {
  static long long store[8192];
  for (int t = 1;; t++) {
    while (__atomic_load_n(&turn, __ATOMIC_ACQUIRE) < t) sched_yield();
    if (re_fd < 0) return 0;
    int r = syscall(SYS_getdents64, re_fd, store, sizeof store), who = r < 0 ? -errno : 0;
    for (int o = 0; o < r;) {
      struct dent *d = (struct dent *)((char *)store + o);
      if (d->name[0] != '.') {
        if (who && who != d->name[0]) who = '?';
        else who = d->name[0];
      }
      o += d->len;
    }
    re_got = who;
    __atomic_store_n(&done_turn, t, __ATOMIC_RELEASE);
  }
}

static int dents_reopen(void) {
  static char b[1 << 16];
  int ok = 1, old = 0, new = 0, none = 0;
  mkdir(at("re-a"), 0755), mkdir(at("re-b"), 0755);
  for (int i = 0; i < 200; i++) put(at("re-a/a%d", i), 0), put(at("re-b/b%d", i), 0);
  char *dir[2] = {strdup(at("re-a")), strdup(at("re-b"))};
  pthread_t t;
  pthread_create(&t, 0, re_reader, 0);
  int fd = open(dir[0], O_RDONLY | O_DIRECTORY);
  for (int k = 1; k <= 4000 && ok; k++) {
    int was = 'a' + (k - 1) % 2, now = 'a' + k % 2;
    re_fd = fd;
    lseek(fd, 0, SEEK_SET);
    __atomic_store_n(&turn, k, __ATOMIC_RELEASE);
    for (volatile int s = 0; s < (k % 64) * (k % 64) * 8; s++) {}
    close(fd);
    int f = open(dir[k % 2], O_RDONLY | O_DIRECTORY);
    ok &= want(f == fd, "another number: %d, not %d", f, fd);
    while (__atomic_load_n(&done_turn, __ATOMIC_ACQUIRE) < k) sched_yield();
    int got = re_got, m = slurp(f, 32768, b, sizeof b);
    if (got == was || got == -EBADF) {
      // 前の口で読んだか、閉じているあいだだった: 新しい口は頭から
      got == was ? old++ : none++;
      ok &= want(m > 0, "round %d: the new directory was already read to %d (reader got %d)", k, m, got);
    } else {
      new++;
      ok &= want(got == now && m == 0, "round %d: reader got %d, rest %d", k, got, m);
    }
  }
  close(fd);
  re_fd = -1;
  __atomic_store_n(&turn, 1 << 30, __ATOMIC_RELEASE);
  pthread_join(t, 0);
  printf("# dents-reopen: old %d, new %d, closed %d\n", old, new, none);
  return ok;
}

// 開いているあいだに消えたものを、2 人は閉じつづけ、2 人は rename で消しつづける
static int gone(void) {
  int ok = 1;
  pid_t p[4];
  for (int k = 0; k < 4; k++)
    if (!(p[k] = fork())) {
      char *a = strdup(at("gone-%d", k)), *b = strdup(at("gone-%d.new", k));
      struct stat s;
      for (int i = 0; i < 4000; i++) {
        // ふつうのファイルとディレクトリをかわりばんこに
        int dir = i % 2;
        if (dir ? mkdir(a, 0755) : close(open(a, O_CREAT | O_WRONLY, 0644))) _exit(1);
        int f = open(a, dir ? O_RDONLY | O_DIRECTORY : O_RDONLY);
        if (k % 2) {
          if (dir ? mkdir(b, 0755) : close(open(b, O_CREAT | O_WRONLY, 0644))) _exit(2);
          if (rename(b, a)) _exit(3);
        }
        int again = k % 2 ? open(a, O_RDONLY) : -1;
        if (dir ? rmdir(a) : unlink(a)) _exit(4);
        if (f < 0 || fstat(f, &s) || s.st_nlink != 0 || close(f)) _exit(5);
        if (again >= 0 && close(again)) _exit(6);
      }
      _exit(0);
    }
  for (int k = 0; k < 4; k++) {
    int st;
    waitpid(p[k], &st, 0);
    ok &= want(st == 0, "process %d: %#x", k, st);
  }
  return ok;
}

static void statfs_ext4(void) {
  struct statfs f;
  struct stat s;
  unsigned char b[1024];
  if (geteuid() || statfs(base, &f) || f.f_type != 0xef53 || stat(base, &s)) return;
  mknod(at("dev"), S_IFBLK | 0600, s.st_dev);
  sync();
  int d = open(at("dev"), O_RDONLY);
  if (d < 0 || pread(d, b, sizeof b, 1024) != sizeof b) return;
  close(d);
#define LE(o) (b[o] | b[o + 1] << 8 | b[o + 2] << 16 | (unsigned long long)b[o + 3] << 24)
  unsigned long long blocks = LE(4), root = LE(8), own = blocks / 50 < 4096 ? blocks / 50 : 4096;
  unsigned long long groups = (blocks + LE(32) - 1) / LE(32), itable = LE(40) * (b[88] | b[89] << 8) / f.f_bsize;
  int ok = want(f.f_blocks < blocks - groups * itable && f.f_blocks > blocks / 2, "f_blocks %llu of %llu", (unsigned long long)f.f_blocks, blocks);
  ok &= want(f.f_bfree <= f.f_blocks, "f_bfree %llu", (unsigned long long)f.f_bfree);
  ok &= want(f.f_bavail == f.f_bfree - root - own, "f_bavail %llu, f_bfree %llu, root %llu, own %llu", (unsigned long long)f.f_bavail, (unsigned long long)f.f_bfree, root, own);
  check("statfs", ok);
}

int main(int argc, char **argv) {
  snprintf(base, sizeof base, "%s/bt-%d", argc > 1 ? argv[1] : "/tmp", getpid());
  if (mkdir(base, 0755) != 0) return perror(base), 2;
  chmod(base, 0755);
  if (argc > 2) return check("gone", gone()), wipe(""), fails != 0;
  deep();
  swap();
  check("fstat", fstat_all("one"));
  grow();
  check("closedir", dirs());
  check("dents", dents());
  check("dents-reopen", dents_reopen());
  check("gone", gone());
  statfs_ext4();
  // 同じことを、fd の表をスレッドで分けて
  pthread_t t, u;
  pthread_create(&t, 0, idle, 0);
  check("closedir-shared", (wipe("cd"), dirs()));
  pthread_create(&u, 0, fstat_thread, "thread");
  void *r;
  pthread_join(u, &r);
  check("fstat-shared", (int)(long)r);
  idle_stop = 1;
  pthread_join(t, 0);
  wipe("");
  printf("bigtree: %d failed\n", fails);
  return fails != 0;
}
