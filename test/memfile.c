// cgroup v2 の memory controller のページキャッシュ (Linux の mm/filemap.c の charge と mm/vmscan.c の入れものの中の回収)
// が Linux と同じか。ext4 の上のファイル (引数のディレクトリ) を、memory の入れものの中のプロセスが読む・写す・書く:
//   cache     読んだファイルのページは読んだ入れものに (memory.current、memory.stat の file と inactive_file+active_file)。
//             プロセスが終わっても残る
//   reclaim   memory.reclaim で、写していないきれいなページを捨てる (pgsteal_proactive)。それより多くは EAGAIN
//   max       memory.max より大きなファイルを読んでも OOM にならず、ページを捨てて読みきる (memory.events の max、
//             pgsteal_direct)
//   high      memory.high より大きなファイルを読むと、こえたぶんを捨てる (memory.events の high)
//   mmap      MAP_SHARED で写して触ったページも file に。memory.reclaim は写しを外して捨て、触ればまた読む
//   write     書いたページも file に。memory.max より多く書いても OOM にならない
// root で動かす (test/ldiff.sh --root memfile @home)。数はおおまかな幅で (Linux は 64 ページずつ charge して先に
// とっておき、カーネルのもの (slab など) も数える)。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const char *M = "/tmp/cgf";
static int bad;

static const char *en(int e) {
  switch (e) {
  case 0: return "ok";
  case EPERM: return "EPERM";
  case ENOENT: return "ENOENT";
  case ESRCH: return "ESRCH";
  case EAGAIN: return "EAGAIN";
  case EACCES: return "EACCES";
  case EBUSY: return "EBUSY";
  case EINVAL: return "EINVAL";
  case ENODEV: return "ENODEV";
  case ENOSPC: return "ENOSPC";
  case EOPNOTSUPP: return "EOPNOTSUPP";
  case ERANGE: return "ERANGE";
  default: {
    static char b[32];
    snprintf(b, sizeof b, "errno %d", e);
    return b;
  }
  }
}

static const char *rc(int r) { return en(r < 0 ? errno : 0); }

static char *path(const char *rel) {
  static char b[4][256];
  static int k;
  k = (k + 1) % 4;
  snprintf(b[k], sizeof b[k], "%s%s%s", M, *rel ? "/" : "", rel);
  return b[k];
}

static const char *rd(const char *p) {
  static char b[4][8192];
  static int k;
  k = (k + 1) % 4;
  int fd = open(p, O_RDONLY);
  if (fd < 0) {
    snprintf(b[k], sizeof b[k], "<%s>", en(errno));
    return b[k];
  }
  ssize_t n = read(fd, b[k], sizeof b[k] - 1);
  int e = errno;
  close(fd);
  if (n < 0) {
    snprintf(b[k], sizeof b[k], "<read %s>", en(e));
    return b[k];
  }
  b[k][n] = 0;
  return b[k];
}

// key の値 (なければ -1)
static long long val(const char *rel, const char *key) {
  const char *s = rd(path(rel));
  size_t n = strlen(key);
  for (const char *l = s; *l;) {
    if (!strncmp(l, key, n) && l[n] == ' ')
      return atoll(l + n + 1);
    const char *nl = strchr(l, '\n');
    if (!nl)
      break;
    l = nl + 1;
  }
  return -1;
}

// 数だけのファイル (max は -2)
static long long num(const char *rel) {
  const char *s = rd(path(rel));
  if (!strncmp(s, "max", 3))
    return -2;
  if (*s == '<')
    return -1;
  return atoll(s);
}

static const char *wr_at(const char *p, const char *s) {
  int fd = open(p, O_WRONLY);
  if (fd < 0)
    return en(errno);
  ssize_t n = write(fd, s, strlen(s));
  int e = errno;
  close(fd);
  if (n < 0)
    return en(e);
  return (size_t)n == strlen(s) ? "ok" : "short";
}

static void wr(const char *rel, const char *s) {
  char w[160], v[64];
  int j = 0;
  for (const char *c = s; *c && j < 60; c++)
    v[j++] = *c == '\n' ? '|' : *c;
  v[j] = 0;
  snprintf(w, sizeof w, "write %s '%s'", rel, v);
  printf("%-44s %s\n", w, wr_at(path(rel), s));
}

static void mk(const char *rel) {
  char w[160];
  snprintf(w, sizeof w, "mkdir %s", rel);
  printf("%-44s %s\n", w, rc(mkdir(path(rel), 0755)));
}

static void rm(const char *rel) {
  char w[160];
  snprintf(w, sizeof w, "rmdir %s", rel);
  printf("%-44s %s\n", w, rc(rmdir(path(rel))));
}

static const long long MiB = 1 << 20;

// 数を、だいたいの幅で
static int verbose;

static void range(const char *what, long long v, long long lo, long long hi) {
  printf("%-44s %s", what, v < lo ? "low" : v > hi ? "high" : "in range");
  if (verbose)
    printf(" (%lld KiB)", v / 1024);
  putchar('\n');
}

static void positive(const char *what, long long v) { printf("%-44s %s\n", what, v > 0 ? "> 0" : v == 0 ? "0" : "missing"); }

// ---- 中で読む子 (命令はパイプで: 'r' N でファイル N を読む、'm' N で写して触る、'w' N で 32 MiB 書いて fsync、
// 'f' で写しを外す、'q' で終わる) ----

struct kid {
  pid_t pid;
  int cmd, ack;
};

static char files[3][300];
// 子が読み書きに使う (はかる前に触っておく: memory.current の増えにまざらないように)
static char buf[1 << 20];

static void kid_loop(int cmd, int ack) {
  char *p = 0;
  size_t len = 0;
  for (;;) {
    char c;
    int f;
    if (read(cmd, &c, 1) != 1)
      _exit(0);
    if (c == 'r' || c == 'm' || c == 'w') {
      if (read(cmd, &f, sizeof f) != sizeof f)
        _exit(1);
    }
    if (c == 'r') {
      int fd = open(files[f], O_RDONLY);
      if (fd < 0)
        _exit(2);
      while (read(fd, buf, sizeof buf) > 0) {
      }
      close(fd);
    } else if (c == 'm') {
      int fd = open(files[f], O_RDONLY);
      struct stat st;
      if (fd < 0 || fstat(fd, &st) < 0)
        _exit(2);
      char *q = mmap(0, st.st_size, PROT_READ, MAP_SHARED, fd, 0);
      close(fd);
      if (q == MAP_FAILED)
        _exit(2);
      volatile char s = 0;
      for (off_t i = 0; i < st.st_size; i += 4096)
        s += q[i];
      if (p)
        munmap(p, len);
      p = q;
      len = st.st_size;
    } else if (c == 'w') {
      int fd = open(files[f], O_WRONLY | O_CREAT | O_TRUNC, 0644);
      if (fd < 0)
        _exit(2);
      memset(buf, 'w', sizeof buf);
      for (int i = 0; i < 32; i++)
        if (write(fd, buf, sizeof buf) != sizeof buf)
          _exit(4);
      if (fsync(fd) < 0)
        _exit(5);
      close(fd);
    } else if (c == 'v') {
      // 写したところを読みなおして、中身がファイルのとおりか ('x')
      char a = 'k';
      for (size_t i = 0; i < len; i += 4096)
        if (p[i] != 'x')
          a = 'b';
      if (write(ack, &a, 1) != 1)
        _exit(3);
      continue;
    } else if (c == 'f') {
      if (p)
        munmap(p, len);
      p = 0;
      len = 0;
    } else if (c == 'q') {
      _exit(0);
    }
    char a = 'k';
    if (write(ack, &a, 1) != 1)
      _exit(3);
  }
}

// rel の cgroup に入った子 (入れなければ終わる)
static struct kid spawn(const char *rel) {
  int c[2], a[2];
  if (pipe(c) < 0 || pipe(a) < 0)
    exit(1);
  fflush(stdout);
  pid_t p = fork();
  if (p == 0) {
    close(c[1]);
    close(a[0]);
    char cp[300];
    snprintf(cp, sizeof cp, "%s/cgroup.procs", path(rel));
    if (strcmp(wr_at(cp, "0"), "ok"))
      _exit(9);
    memset(buf, 0, sizeof buf);
    char k = 'k';
    if (write(a[1], &k, 1) != 1)
      _exit(3);
    kid_loop(c[0], a[1]);
  }
  close(c[0]);
  close(a[1]);
  struct kid k = {p, c[1], a[0]};
  char x;
  if (read(k.ack, &x, 1) != 1)
    printf("%-44s %s\n", "spawn", "the child did not start");
  return k;
}

// 子に命令して、答えを待つ (答えなければ false: 終わった)
static int ask(struct kid *k, char c, int f) {
  if (write(k->cmd, &c, 1) != 1)
    return 0;
  if ((c == 'r' || c == 'm' || c == 'w') && write(k->cmd, &f, sizeof f) != sizeof f)
    return 0;
  char x;
  if (read(k->ack, &x, 1) != 1)
    return 0;
  return x == 'k' ? 1 : 2;
}

static const char *said(int r) { return r == 1 ? "ok" : r == 2 ? "bad data" : "died"; }

// 子の終わり方
static const char *ended(pid_t p) {
  int st;
  static char b[32];
  if (waitpid(p, &st, 0) < 0)
    return en(errno);
  if (WIFSIGNALED(st))
    snprintf(b, sizeof b, "signal %d", WTERMSIG(st));
  else
    snprintf(b, sizeof b, "exit %d", WEXITSTATUS(st));
  return b;
}

static void finish(struct kid *k, const char *what) {
  char c = 'q';
  if (write(k->cmd, &c, 1) != 1) {
  }
  close(k->cmd);
  close(k->ack);
  printf("%-44s %s\n", what, ended(k->pid));
}

// ---- ファイル ----

// n MiB のファイルを作る (外の入れもので書いて fsync)
static void make_file(const char *p, int n) {
  static char b[1 << 20];
  memset(b, 'x', sizeof b);
  int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
  if (fd < 0) {
    printf("create %s: %s\n", p, en(errno));
    exit(1);
  }
  for (int i = 0; i < n; i++)
    if (write(fd, b, sizeof b) != sizeof b)
      exit(1);
  if (fsync(fd) < 0)
    exit(1);
  close(fd);
}

// ファイルのページをキャッシュから落とす (fadvise の DONTNEED と drop_caches)
static void drop(const char *p) {
  int fd = open(p, O_RDONLY);
  if (fd >= 0) {
    posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
    close(fd);
  }
  sync();
  wr_at("/proc/sys/vm/drop_caches", "1");
}

// 入れものの中を空ける (memory.reclaim を大きく。答えは見ない) 
static void empty(const char *rel) {
  char p[300];
  snprintf(p, sizeof p, "%s/memory.reclaim", rel);
  wr_at(path(p), "1G");
}

static void sec_cache(void) {
  puts("== cache");
  drop(files[0]);
  struct kid k = spawn("m");
  long long c0 = num("m/memory.current");
  printf("%-44s %s\n", "read 16 MiB file", said(ask(&k, 'r', 0)));
  long long c1 = num("m/memory.current");
  range("memory.current grew by", c1 - c0, 15 * MiB, 17 * MiB);
  range("memory.stat file", val("m/memory.stat", "file"), 15 * MiB, 17 * MiB);
  range("memory.stat inactive_file+active_file", val("m/memory.stat", "inactive_file") + val("m/memory.stat", "active_file"), 15 * MiB, 17 * MiB);
  range("memory.stat file_mapped", val("m/memory.stat", "file_mapped"), 0, 0);
  range("memory.stat anon", val("m/memory.stat", "anon"), 0, 2 * MiB);
  range("root memory.stat file", val("memory.stat", "file"), 15 * MiB, 1LL << 40);
  // もう一度読んでも増えない (キャッシュにある)
  printf("%-44s %s\n", "read it again", said(ask(&k, 'r', 0)));
  range("memory.current after the second read", num("m/memory.current") - c1, -MiB, MiB);
  finish(&k, "child");
  range("memory.stat file (child gone)", val("m/memory.stat", "file"), 15 * MiB, 17 * MiB);
}

static void sec_reclaim(void) {
  puts("== reclaim");
  long long f0 = val("m/memory.stat", "file");
  long long s0 = val("m/memory.stat", "pgsteal_proactive");
  wr("m/memory.reclaim", "8M");
  long long f1 = val("m/memory.stat", "file");
  range("memory.stat file dropped by", f0 - f1, 8 * MiB, 17 * MiB);
  positive("memory.stat pgsteal_proactive", val("m/memory.stat", "pgsteal_proactive") - s0);
  wr("m/memory.reclaim", "64M");
  range("memory.stat file (all dropped)", val("m/memory.stat", "file"), 0, MiB);
  range("memory.current", num("m/memory.current"), 0, MiB);
}

static void sec_max(void) {
  puts("== max");
  drop(files[1]);
  wr("m/memory.max", "8M");
  long long e0 = val("m/memory.events", "max"), s0 = val("m/memory.stat", "pgsteal_direct");
  struct kid k = spawn("m");
  printf("%-44s %s\n", "read 32 MiB file", said(ask(&k, 'r', 1)));
  range("memory.current", num("m/memory.current"), 0, 8 * MiB);
  positive("memory.events max", val("m/memory.events", "max") - e0);
  printf("%-44s %lld\n", "memory.events oom", val("m/memory.events", "oom"));
  printf("%-44s %lld\n", "memory.events oom_kill", val("m/memory.events", "oom_kill"));
  positive("memory.stat pgsteal_direct", val("m/memory.stat", "pgsteal_direct") - s0);
  finish(&k, "child");
  wr("m/memory.max", "max");
  empty("m");
}

static void sec_high(void) {
  puts("== high");
  drop(files[1]);
  wr("m/memory.high", "8M");
  long long e0 = val("m/memory.events", "high");
  struct kid k = spawn("m");
  printf("%-44s %s\n", "read 32 MiB file", said(ask(&k, 'r', 1)));
  range("memory.current", num("m/memory.current"), 0, 9 * MiB);
  positive("memory.events high", val("m/memory.events", "high") - e0);
  finish(&k, "child");
  wr("m/memory.high", "max");
  empty("m");
}

static void sec_mmap(void) {
  puts("== mmap");
  drop(files[0]);
  struct kid k = spawn("m");
  printf("%-44s %s\n", "map and touch 16 MiB file", said(ask(&k, 'm', 0)));
  range("memory.stat file", val("m/memory.stat", "file"), 15 * MiB, 17 * MiB);
  // 写しているページも、写しを外して捨てる (Linux の shrink_folio_list の try_to_unmap)。触れば読みなおす
  wr("m/memory.reclaim", "64M");
  range("memory.stat file (mapped, after reclaim)", val("m/memory.stat", "file"), 0, 8 * MiB);
  printf("%-44s %s\n", "read the mapping again", said(ask(&k, 'v', 0)));
  range("memory.stat file (touched again)", val("m/memory.stat", "file"), 15 * MiB, 17 * MiB);
  printf("%-44s %s\n", "unmap", said(ask(&k, 'f', 0)));
  finish(&k, "child");
  empty("m");
  range("memory.stat file (unmapped, after reclaim)", val("m/memory.stat", "file"), 0, MiB);
}

static void sec_write(void) {
  puts("== write");
  wr("m/memory.max", "8M");
  long long o0 = val("m/memory.events", "oom_kill");
  struct kid k = spawn("m");
  printf("%-44s %s\n", "write 32 MiB and fsync", said(ask(&k, 'w', 2)));
  range("memory.current", num("m/memory.current"), 0, 8 * MiB);
  printf("%-44s %lld\n", "memory.events oom_kill", val("m/memory.events", "oom_kill") - o0);
  finish(&k, "child");
  wr("m/memory.max", "max");
  struct stat st;
  printf("%-44s %lld\n", "size of the written file", stat(files[2], &st) < 0 ? -1LL : (long long)st.st_size);
  wr("m/memory.max", "max");
  // 外で書いた (charge した) ページは、中では数えない
  empty("m");
  long long c0 = num("m/memory.current");
  make_file(files[2], 8);
  range("memory.current after writing outside", num("m/memory.current") - c0, -MiB, MiB);
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  if (geteuid() != 0) {
    printf("memfile: needs root\n");
    return 1;
  }
  const char *dir = argc > 1 ? argv[1] : "/tmp";
  // 2 つめの引数 -v: 幅で見る数も出す (しらべるとき)
  verbose = argc > 2 && strcmp(argv[2], "-v") == 0;
  snprintf(files[0], sizeof files[0], "%s/.memfile16", dir);
  snprintf(files[1], sizeof files[1], "%s/.memfile32", dir);
  snprintf(files[2], sizeof files[2], "%s/.memfilew", dir);
  make_file(files[0], 16);
  make_file(files[1], 32);
  mkdir(M, 0755);
  if (mount("cgroup2", M, "cgroup2", 0, NULL) < 0) {
    printf("mount cgroup2: %s\n", en(errno));
    return 1;
  }
  wr("cgroup.subtree_control", "+memory");
  mk("m");
  sec_cache();
  sec_reclaim();
  sec_max();
  sec_high();
  sec_mmap();
  sec_write();
  empty("m");
  usleep(100000);
  rm("m");
  // 根の +memory を戻す (同じ VM で次に動くテストのために。出さない)
  wr_at(path("cgroup.subtree_control"), "-memory");
  umount(M);
  rmdir(M);
  unlink(files[0]);
  unlink(files[1]);
  unlink(files[2]);
  printf("memfile: %d bad\n", bad);
  return bad;
}
