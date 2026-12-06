// cgroup v2 の memory controller (手本の test/linux.config の MEMCG。MEMCG は BLK_CGROUP を選ぶので io controller も)
// が Linux と同じか:
//   root      /proc/cgroups の blkio (io の v1 の名前) と memory の行 (memory は MEMCG_V1 があるので出る)、根の
//             cgroup.controllers、根の memory.* と io.* のファイル (memory.stat と memory.reclaim と io.stat)、memory.stat の
//             言葉、memory.reclaim の書きかた
//   files     子の memory.* (許可と既定)、cgroup.stat の nr_subsys_memory と nr_subsys_io、孫の cgroup.controllers
//   parse     memory.max / min / low / high / swap.max / swap.high の書きかた (Linux の page_counter_memparse: "max"、
//             数と K / M / G / T / P / E、0x と 0 の 16 進と 8 進、ページにまるめる、あふれは max) と memory.oom.group
//   charge    中のプロセスが 8 MiB 触ったときの memory.current、memory.stat の anon と pgfault、memory.peak (口ごとの
//             reset)、返したあと、終わったあと。数はおおまかに出す (Linux は 64 ページずつ charge して先にとっておく)
//   tmpfs     tmpfs に書いた 4 MiB (shmem と file)。プロセスが終わっても残り、消すと戻る
//   oom       memory.max の 8 MiB をこえて触ったプロセスが SIGKILL で終わること、memory.events と events.local
//             (親にも数える)、memory.max を中のものより小さくしたとき、memory.oom.group (中のみなを殺す)
//   high      memory.high をこえて触っても終わる (待たされる) こと、memory.events の high
//   threaded  memory と io は domain の controller: threaded の cgroup.controllers に出ない、thread root で +memory は
//             EOPNOTSUPP、中にプロセスがいる cgroup で +memory は EBUSY、+memory した子を threaded にできない
// root で動かす (test/ldiff.sh --root memcg)。終わりの番号は思ったものでなかった数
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

static const char *M = "/tmp/cgm";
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

static void show(const char *what, const char *s) {
  printf("%-44s ", what);
  for (; *s; s++)
    putchar(*s == '\n' ? '|' : *s);
  putchar('\n');
}

static void cat(const char *rel) {
  char w[128];
  snprintf(w, sizeof w, "cat %s", *rel ? rel : ".");
  show(w, rd(path(rel)));
}

// 中身のうち、行のはじめの言葉 (key) だけ
static void keys(const char *rel) {
  const char *s = rd(path(rel));
  char b[4096] = "";
  while (*s) {
    const char *sp = strchr(s, ' ');
    const char *nl = strchr(s, '\n');
    if (!nl)
      nl = s + strlen(s);
    strncat(b, s, (sp && sp < nl ? sp : nl) - s);
    strcat(b, " ");
    s = *nl ? nl + 1 : nl;
  }
  char w[128];
  snprintf(w, sizeof w, "keys %s", *rel ? rel : ".");
  show(w, b);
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

static int cmpstr(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

// pre で始まるファイルの名前と許可 (名前の順)
static void ls(const char *rel, const char *pre) {
  DIR *d = opendir(path(rel));
  if (!d) {
    printf("ls %-41s <%s>\n", rel, en(errno));
    return;
  }
  char *names[128];
  int n = 0;
  struct dirent *e;
  size_t pl = strlen(pre);
  while ((e = readdir(d)) && n < 128)
    if (!strncmp(e->d_name, pre, pl))
      names[n++] = strdup(e->d_name);
  closedir(d);
  qsort(names, n, sizeof *names, cmpstr);
  printf("ls %s %s* (%d)\n", *rel ? rel : ".", pre, n);
  for (int i = 0; i < n; i++) {
    char p[300];
    snprintf(p, sizeof p, "%s/%s", path(rel), names[i]);
    struct stat st;
    if (stat(p, &st) < 0)
      printf("  %-40s <%s>\n", names[i], en(errno));
    else
      printf("  %-40s %04o\n", names[i], st.st_mode & 07777);
    free(names[i]);
  }
}

// cgroup.stat を、消えかけ (dying) の css がいなくなってから (Linux は RCU のあとに片づける)
static void stat_settled(const char *rel) {
  char p[300];
  snprintf(p, sizeof p, "%s%scgroup.stat", rel, *rel ? "/" : "");
  usleep(100000);
  for (int i = 0; i < 100; i++) {
    const char *s = rd(path(p));
    if (strstr(s, "nr_dying_descendants 0") && !strstr(s, "nr_dying_subsys_memory 1") && !strstr(s, "nr_dying_subsys_io 1"))
      break;
    usleep(20000);
  }
  cat(p);
}

static const long long MiB = 1 << 20;

// 数を、だいたいの幅で
static void range(const char *what, long long v, long long lo, long long hi) {
  printf("%-44s %s\n", what, v < lo ? "low" : v > hi ? "high" : "in range");
}

static void positive(const char *what, long long v) { printf("%-44s %s\n", what, v > 0 ? "> 0" : v == 0 ? "0" : "missing"); }

// ---- 中で触る子 (命令はパイプで: 't' N で N MiB 触る、'f' で返す、'q' で終わる) ----

struct kid {
  pid_t pid;
  int cmd, ack;
};

static void kid_loop(int cmd, int ack) {
  char *p = 0;
  size_t len = 0;
  for (;;) {
    char c;
    int mib;
    if (read(cmd, &c, 1) != 1)
      _exit(0);
    if (c == 't') {
      if (read(cmd, &mib, sizeof mib) != sizeof mib)
        _exit(1);
      size_t n = (size_t)mib << 20;
      char *q = mmap(0, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
      if (q == MAP_FAILED)
        _exit(2);
      for (size_t i = 0; i < n; i += 4096)
        q[i] = 1;
      if (p)
        munmap(p, len);
      p = q;
      len = n;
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
static int ask(struct kid *k, char c, int mib) {
  if (write(k->cmd, &c, 1) != 1)
    return 0;
  if (c == 't' && write(k->cmd, &mib, sizeof mib) != sizeof mib)
    return 0;
  char x;
  return read(k->ack, &x, 1) == 1;
}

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

static long long now_us(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1000000LL + t.tv_nsec / 1000;
}

// /proc/cgroups の name の行 (num_cgroups は VM でちがうので出さない)
static void proc_cgroups(const char *name) {
  const char *s = rd("/proc/cgroups");
  size_t n = strlen(name);
  for (const char *l = s; *l;) {
    const char *nl = strchr(l, '\n');
    if (!nl)
      nl = l + strlen(l);
    if (!strncmp(l, name, n) && l[n] == '\t') {
      char line[128];
      snprintf(line, sizeof line, "%.*s", (int)(nl - l), l);
      char *t1 = strchr(line, '\t');
      char *t2 = t1 ? strchr(t1 + 1, '\t') : 0;
      char *t3 = t2 ? strchr(t2 + 1, '\t') : 0;
      if (t2 && t3) {
        *t2 = 0;
        printf("%-44s %s N %s\n", "/proc/cgroups", line, t3 + 1);
      }
      return;
    }
    l = *nl ? nl + 1 : nl;
  }
  printf("%-44s %s missing\n", "/proc/cgroups", name);
}

static void sec_root(void) {
  puts("== root");
  proc_cgroups("cpu");
  proc_cgroups("blkio");
  proc_cgroups("io");
  proc_cgroups("memory");
  proc_cgroups("pids");
  cat("cgroup.controllers");
  cat("cgroup.subtree_control");
  ls("", "memory.");
  ls("", "io.");
  keys("memory.stat");
  // io.stat は装置ごとの行 (数は VM でちがうので、行があるかだけ)
  printf("%-44s %s\n", "root io.stat has lines", *rd(path("io.stat")) ? "yes" : "no");
  wr("memory.reclaim", "0");
  wr("memory.reclaim", "");
  wr("memory.reclaim", "\n");
  wr("memory.reclaim", "abc");
  wr("memory.reclaim", "0 foo");
  wr("memory.reclaim", "0 swappiness=10");
  wr("memory.reclaim", "0 swappiness=201");
  wr("memory.reclaim", "0 swappiness=-1");
  wr("memory.reclaim", "0 swappiness=max");
  wr("memory.reclaim", "0  swappiness=0 ");
  wr("cgroup.subtree_control", "+memory");
  cat("cgroup.subtree_control");
  wr("cgroup.subtree_control", "+io -memory");
  cat("cgroup.subtree_control");
  wr("cgroup.subtree_control", "+memory");
  cat("cgroup.subtree_control");
}

static void sec_files(void) {
  puts("== files");
  mk("m");
  ls("m", "memory.");
  ls("m", "io.");
  cat("m/cgroup.controllers");
  cat("m/memory.min");
  cat("m/memory.low");
  cat("m/memory.high");
  cat("m/memory.max");
  cat("m/memory.events");
  cat("m/memory.events.local");
  cat("m/memory.oom.group");
  cat("m/memory.swap.current");
  cat("m/memory.swap.high");
  cat("m/memory.swap.max");
  cat("m/memory.swap.peak");
  cat("m/memory.swap.events");
  cat("m/io.stat");
  range("m/memory.current (empty)", num("m/memory.current"), 0, MiB - 1);
  range("m/memory.peak (empty)", num("m/memory.peak"), 0, MiB - 1);
  keys("m/memory.stat");
  wr("m/memory.current", "0");
  wr("m/memory.stat", "0");
  wr("m/memory.events", "0");
  wr("m/memory.reclaim", "0");
  wr("m/memory.reclaim", "1M");
  // 孫: m が渡していなければ memory.* はない
  mk("m/n");
  cat("m/n/cgroup.controllers");
  ls("m/n", "memory.");
  wr("m/cgroup.subtree_control", "+memory");
  ls("m/n", "memory.");
  cat("m/n/cgroup.controllers");
  stat_settled("");
  stat_settled("m");
  // 開いていた fd は -memory のあと ENODEV
  int fd = open(path("m/n/memory.max"), O_RDONLY);
  wr("m/cgroup.subtree_control", "-memory");
  ls("m/n", "memory.");
  {
    char b[64];
    ssize_t n = fd < 0 ? -1 : read(fd, b, sizeof b);
    printf("%-44s %s\n", "read old memory.max fd", n < 0 ? en(errno) : "ok");
    if (fd >= 0)
      close(fd);
  }
  rm("m/n");
  stat_settled("m");
}

static void sec_parse(void) {
  puts("== parse");
  static const char *vals[] = {"max", "1G", "1048577", "0x100000", "010", "4k", "4K", "1m", "2g", "1t", "1p", "1E", "1e",
                               "16E", "1.5M", "-1", " 2M ", "2M\n", "\n", "9223372036854775807", "18446744073709551615",
                               "99999999999999999999", "maxx", "MAX", "1 M", "1M2", "0", 0};
  for (int i = 0; vals[i]; i++) {
    wr("m/memory.max", vals[i]);
    cat("m/memory.max");
  }
  wr("m/memory.max", "max");
  static const char *files[] = {"m/memory.min", "m/memory.low", "m/memory.high", "m/memory.swap.max", "m/memory.swap.high", 0};
  for (int i = 0; files[i]; i++) {
    wr(files[i], "3M");
    cat(files[i]);
    wr(files[i], "x");
    wr(files[i], "max");
    cat(files[i]);
  }
  wr("m/memory.min", "0");
  wr("m/memory.low", "0");
  static const char *og[] = {"1", "0", "2", "-1", "0x1", "01", "", "\n", " 1 ", "1\n", "x", 0};
  for (int i = 0; og[i]; i++) {
    wr("m/memory.oom.group", og[i]);
    cat("m/memory.oom.group");
  }
  wr("m/memory.oom.group", "0");
  wr("m/memory.peak", "x");
  wr("m/memory.swap.peak", "reset");
}

static void sec_charge(void) {
  puts("== charge");
  struct kid k = spawn("m");
  long long base = num("m/memory.current");
  range("memory.current after moving in", base, 0, MiB);
  long long f0 = val("m/memory.stat", "pgfault");
  printf("%-44s %s\n", "touch 8 MiB", ask(&k, 't', 8) ? "ok" : "died");
  long long cur = num("m/memory.current");
  range("memory.current", cur, 8 * MiB, 9 * MiB);
  range("memory.stat anon", val("m/memory.stat", "anon"), 7 * MiB, 9 * MiB);
  range("memory.stat inactive_anon+active_anon", val("m/memory.stat", "inactive_anon") + val("m/memory.stat", "active_anon"), 7 * MiB, 9 * MiB);
  range("memory.stat pagetables", val("m/memory.stat", "pagetables"), 4096, 256 * 1024);
  range("memory.stat kernel", val("m/memory.stat", "kernel"), 4096, MiB);
  range("memory.stat file", val("m/memory.stat", "file"), 0, MiB);
  range("memory.stat pgfault", val("m/memory.stat", "pgfault") - f0, 2048, 2048 + 512);
  range("memory.peak", num("m/memory.peak"), 8 * MiB, 9 * MiB);
  // 根の memory.stat も子のぶんをふくむ
  range("root memory.stat anon", val("memory.stat", "anon"), 8 * MiB, 1LL << 40);
  printf("%-44s %s\n", "free", ask(&k, 'f', 0) ? "ok" : "died");
  range("memory.current after free", num("m/memory.current"), 0, MiB);
  range("memory.peak after free", num("m/memory.peak"), 8 * MiB, 9 * MiB);
  // memory.peak に書くと、その口だけ今の数から数えなおす (ほかの口と、あとで開いた口はいちばん多かったとき)
  int a = open(path("m/memory.peak"), O_RDWR);
  int b = open(path("m/memory.peak"), O_RDWR);
  printf("%-44s %s\n", "write reset to peak fd a", write(a, "reset", 5) == 5 ? "ok" : en(errno));
  char buf[64];
  ssize_t n = pread(a, buf, sizeof buf - 1, 0);
  buf[n > 0 ? n : 0] = 0;
  range("peak fd a after reset", atoll(buf), 0, MiB);
  n = pread(b, buf, sizeof buf - 1, 0);
  buf[n > 0 ? n : 0] = 0;
  range("peak fd b", atoll(buf), 8 * MiB, 9 * MiB);
  printf("%-44s %s\n", "touch 4 MiB", ask(&k, 't', 4) ? "ok" : "died");
  n = pread(a, buf, sizeof buf - 1, 0);
  buf[n > 0 ? n : 0] = 0;
  range("peak fd a after 4 MiB", atoll(buf), 4 * MiB, 5 * MiB);
  n = pread(b, buf, sizeof buf - 1, 0);
  buf[n > 0 ? n : 0] = 0;
  range("peak fd b after 4 MiB", atoll(buf), 8 * MiB, 9 * MiB);
  // b にも書く: a は、b が書く前の数 (4 MiB) を下回らない
  printf("%-44s %s\n", "free", ask(&k, 'f', 0) ? "ok" : "died");
  printf("%-44s %s\n", "write reset to peak fd b", write(b, "reset", 5) == 5 ? "ok" : en(errno));
  n = pread(a, buf, sizeof buf - 1, 0);
  buf[n > 0 ? n : 0] = 0;
  range("peak fd a after b reset", atoll(buf), 4 * MiB, 5 * MiB);
  n = pread(b, buf, sizeof buf - 1, 0);
  buf[n > 0 ? n : 0] = 0;
  range("peak fd b after reset", atoll(buf), 0, MiB);
  range("memory.peak (new fd)", num("m/memory.peak"), 8 * MiB, 9 * MiB);
  close(a);
  close(b);
  finish(&k, "kid");
  range("memory.current after exit", num("m/memory.current"), 0, MiB);
  cat("m/memory.events");
}

static void sec_tmpfs(void) {
  puts("== tmpfs");
  const char *f = "/tmp/memcg-shmem";
  fflush(stdout);
  pid_t p = fork();
  if (p == 0) {
    char cp[300];
    snprintf(cp, sizeof cp, "%s/cgroup.procs", path("m"));
    if (strcmp(wr_at(cp, "0"), "ok"))
      _exit(9);
    int fd = open(f, O_CREAT | O_WRONLY | O_TRUNC, 0600);
    if (fd < 0)
      _exit(1);
    static char blk[65536];
    memset(blk, 7, sizeof blk);
    for (int i = 0; i < 64; i++)
      if (write(fd, blk, sizeof blk) != sizeof blk)
        _exit(2);
    close(fd);
    _exit(0);
  }
  printf("%-44s %s\n", "write 4 MiB to tmpfs", ended(p));
  range("memory.current", num("m/memory.current"), 4 * MiB, 5 * MiB);
  range("memory.stat shmem", val("m/memory.stat", "shmem"), 4 * MiB - 256 * 1024, 5 * MiB);
  range("memory.stat file", val("m/memory.stat", "file"), 4 * MiB - 256 * 1024, 5 * MiB);
  range("memory.stat anon", val("m/memory.stat", "anon"), 0, MiB);
  printf("%-44s %s\n", "unlink", rc(unlink(f)));
  range("memory.current after unlink", num("m/memory.current"), 0, MiB);
}

static void sec_oom(void) {
  puts("== oom");
  wr("m/cgroup.subtree_control", "+memory");
  mk("m/a");
  wr("m/a/memory.max", "8M");
  wr("m/a/memory.swap.max", "0");
  struct kid k = spawn("m/a");
  printf("%-44s %s\n", "touch 32 MiB over memory.max 8M", ask(&k, 't', 32) ? "survived" : "died");
  close(k.cmd);
  close(k.ack);
  printf("%-44s %s\n", "kid", ended(k.pid));
  positive("m/a events max", val("m/a/memory.events", "max"));
  positive("m/a events oom", val("m/a/memory.events", "oom"));
  printf("%-44s %lld\n", "m/a events oom_kill", val("m/a/memory.events", "oom_kill"));
  printf("%-44s %lld\n", "m/a events oom_group_kill", val("m/a/memory.events", "oom_group_kill"));
  printf("%-44s %lld\n", "m/a events.local oom_kill", val("m/a/memory.events.local", "oom_kill"));
  printf("%-44s %lld\n", "m events oom_kill", val("m/memory.events", "oom_kill"));
  printf("%-44s %lld\n", "m events.local oom_kill", val("m/memory.events.local", "oom_kill"));
  positive("m events oom", val("m/memory.events", "oom"));
  printf("%-44s %lld\n", "m events.local oom", val("m/memory.events.local", "oom"));
  range("m/a memory.current after", num("m/a/memory.current"), 0, MiB);
  range("m/a memory.peak", num("m/a/memory.peak"), 7 * MiB, 8 * MiB);
  // memory.max を中のものより小さく: 回収できなければ中のものを殺してから戻る
  wr("m/a/memory.max", "max");
  k = spawn("m/a");
  printf("%-44s %s\n", "touch 8 MiB", ask(&k, 't', 8) ? "ok" : "died");
  wr("m/a/memory.max", "4M");
  close(k.cmd);
  close(k.ack);
  printf("%-44s %s\n", "kid", ended(k.pid));
  printf("%-44s %lld\n", "m/a events oom_kill", val("m/a/memory.events", "oom_kill"));
  range("m/a memory.current after", num("m/a/memory.current"), 0, MiB);
  cat("m/a/memory.max");
  // memory.oom.group: 中のみなを殺す
  wr("m/a/memory.max", "8M");
  wr("m/a/memory.oom.group", "1");
  struct kid s = spawn("m/a");
  printf("%-44s %s\n", "sleeper touches 2 MiB", ask(&s, 't', 2) ? "ok" : "died");
  k = spawn("m/a");
  printf("%-44s %s\n", "touch 32 MiB with oom.group", ask(&k, 't', 32) ? "survived" : "died");
  close(k.cmd);
  close(k.ack);
  printf("%-44s %s\n", "kid", ended(k.pid));
  close(s.cmd);
  close(s.ack);
  printf("%-44s %s\n", "sleeper", ended(s.pid));
  printf("%-44s %lld\n", "m/a events oom_kill", val("m/a/memory.events", "oom_kill"));
  printf("%-44s %lld\n", "m/a events oom_group_kill", val("m/a/memory.events", "oom_group_kill"));
  printf("%-44s %lld\n", "m events oom_group_kill", val("m/memory.events", "oom_group_kill"));
  printf("%-44s %lld\n", "m events.local oom_group_kill", val("m/memory.events.local", "oom_group_kill"));
  range("m/a memory.current after", num("m/a/memory.current"), 0, MiB);
  rm("m/a");
}

static void sec_high(void) {
  puts("== high");
  mk("m/h");
  // スワップがあると high より下まで追い出される。あるなしで変わらないように、ここではスワップを使わない
  wr("m/h/memory.swap.max", "0");
  wr("m/h/memory.high", "8M");
  struct kid k = spawn("m/h");
  long long t0 = now_us();
  printf("%-44s %s\n", "touch 9 MiB over memory.high 8M", ask(&k, 't', 9) ? "ok" : "died");
  long long dt = now_us() - t0;
  range("took (us)", dt, 0, 20000000);
  range("memory.current", num("m/h/memory.current"), 8 * MiB, 10 * MiB);
  positive("m/h events high", val("m/h/memory.events", "high"));
  printf("%-44s %lld\n", "m/h events max", val("m/h/memory.events", "max"));
  printf("%-44s %lld\n", "m/h events oom", val("m/h/memory.events", "oom"));
  positive("m events high", val("m/memory.events", "high"));
  printf("%-44s %lld\n", "m events.local high", val("m/memory.events.local", "high"));
  // high を上げれば待たない
  wr("m/h/memory.high", "max");
  finish(&k, "kid");
  rm("m/h");
}

static void sec_threaded(void) {
  puts("== threaded");
  // 前の子が終わって m が空になるまで (Linux は終わったタスクを cgroup から外すのが wait より遅れることがあり、そのあいだ
  // m の子は populated の domain なので threaded にできない)
  for (int i = 0; i < 100 && !strstr(rd(path("m/cgroup.events")), "populated 0"); i++)
    usleep(20000);
  // m は +memory をやめておく (threaded の子を作るため)
  wr("m/cgroup.subtree_control", "-memory");
  mk("m/t");
  wr("m/t/cgroup.type", "threaded");
  cat("m/t/cgroup.type");
  cat("m/t/cgroup.controllers");
  cat("m/cgroup.type");
  // thread root (domain threaded) では domain の controller を渡せない
  wr("m/cgroup.subtree_control", "+memory");
  wr("m/cgroup.subtree_control", "+io");
  wr("m/cgroup.subtree_control", "+pids");
  cat("m/cgroup.subtree_control");
  wr("m/t/cgroup.subtree_control", "+memory");
  wr("m/t/cgroup.subtree_control", "+pids");
  cat("m/t/cgroup.subtree_control");
  ls("m/t", "memory.");
  wr("m/t/cgroup.subtree_control", "-pids");
  wr("m/cgroup.subtree_control", "-pids");
  rm("m/t");
  // +memory した子は threaded にできない
  wr("m/cgroup.subtree_control", "+memory");
  mk("m/d");
  wr("m/d/cgroup.subtree_control", "+memory");
  wr("m/d/cgroup.type", "threaded");
  cat("m/d/cgroup.type");
  wr("m/d/cgroup.subtree_control", "-memory");
  // 根の子は threaded になれる (根は mixable)。そのとき memory.* は消える
  mk("r");
  ls("r", "memory.");
  wr("r/cgroup.type", "threaded");
  cat("r/cgroup.type");
  cat("r/cgroup.controllers");
  ls("r", "memory.");
  rm("r");
  // 中にプロセスがいる domain の cgroup では +memory は EBUSY
  fflush(stdout);
  pid_t p = fork();
  if (p == 0) {
    char cp[300];
    snprintf(cp, sizeof cp, "%s/cgroup.procs", path("m/d"));
    if (strcmp(wr_at(cp, "0"), "ok"))
      _exit(9);
    pause();
    _exit(0);
  }
  usleep(100000);
  wr("m/d/cgroup.subtree_control", "+memory");
  wr("m/d/cgroup.subtree_control", "+pids");
  cat("m/d/cgroup.subtree_control");
  wr("m/d/cgroup.subtree_control", "-pids");
  kill(p, SIGKILL);
  printf("%-44s %s\n", "kid", ended(p));
  rm("m/d");
}

static void sec_cleanup(void) {
  puts("== cleanup");
  wr("m/cgroup.subtree_control", "-memory");
  rm("m");
  wr("cgroup.subtree_control", "-memory -io");
  cat("cgroup.subtree_control");
  stat_settled("");
}

int main(int argc, char **argv) {
  if (argc > 1 && !strcmp(argv[1], "console")) {
    int c = open("/dev/console", O_WRONLY);
    if (c >= 0)
      dup2(c, 1);
  }
  setvbuf(stdout, 0, _IOLBF, 0);
  if (getuid() != 0) {
    puts("run as root (test/ldiff.sh --root memcg)");
    return 2;
  }
  mkdir(M, 0755);
  printf("%-44s %s\n", "mount cgroup2", rc(mount("none", M, "cgroup2", 0, 0)));
  sec_root();
  sec_files();
  sec_parse();
  sec_charge();
  sec_tmpfs();
  sec_oom();
  sec_high();
  sec_threaded();
  sec_cleanup();
  printf("%-44s %s\n", "umount", rc(umount(M)));
  rmdir(M);
  return bad;
}
