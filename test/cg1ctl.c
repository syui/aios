// cgroup v1 の controller の木 (mount -t cgroup -o pids / cpu / blkio: v2 で使っていなければ v1 へ移す) が Linux と
// 同じか (Linux の kernel/cgroup/cgroup-v1.c の rebind_subsystems と、pids.c、kernel/sched/core.c の cpu_legacy_files、
// block/blk-throttle.c の throtl_legacy_files):
//   bind      v2 の子が使っている controller は EBUSY、使っていなければ v1 へ移る (v2 の cgroup.controllers から消え、
//             +NAME は ENOENT)。/proc/cgroups の木の番号、/proc/PID/cgroup の行、mountinfo。同じ組は同じ木、ちがう組は
//             EBUSY、none といっしょは EINVAL。外すと v2 へ戻る
//   pids      v1 の pids.max、pids.current、pids.events。fork の上限は v1 の木の cgroup で
//   cpu       v1 の cpu.shares、cpu.cfs_period_us、cpu.cfs_quota_us、cpu.cfs_burst_us、cpu.stat、cpu.idle (根は変え
//             られない)。子の上限は祖先をこえない。上限で待たされる
// root で動かす (test/ldiff.sh --root cg1ctl)。木の番号ははじめの pids の木からの差で出す (Linux は idr_alloc_cyclic)。
// 終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const char *M = "/tmp/cg1a", *M2 = "/tmp/cg1b", *V2 = "/tmp/cg1v2";
static int bad;
static long base = -1;

static const char *en(int e) {
  switch (e) {
  case 0: return "ok";
  case EPERM: return "EPERM";
  case ENOENT: return "ENOENT";
  case ESRCH: return "ESRCH";
  case EACCES: return "EACCES";
  case EBUSY: return "EBUSY";
  case EEXIST: return "EEXIST";
  case ENOTDIR: return "ENOTDIR";
  case EISDIR: return "EISDIR";
  case EINVAL: return "EINVAL";
  case EAGAIN: return "EAGAIN";
  case ERANGE: return "ERANGE";
  case ENODEV: return "ENODEV";
  case ENOTEMPTY: return "ENOTEMPTY";
  default: {
    static char b[32];
    snprintf(b, sizeof b, "errno %d", e);
    return b;
  }
  }
}

static const char *rc(int r) { return en(r < 0 ? errno : 0); }

static char *at(const char *m, const char *rel) {
  static char b[4][256];
  static int k;
  k = (k + 1) % 4;
  snprintf(b[k], sizeof b[k], "%s%s%s", m, *rel ? "/" : "", rel);
  return b[k];
}

static const char *rd(const char *p) {
  static char b[4][4096];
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

static void cat(const char *m, const char *rel) {
  char w[128];
  snprintf(w, sizeof w, "cat %s", rel);
  show(w, rd(at(m, rel)));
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

static void wr(const char *m, const char *rel, const char *s, const char *label) {
  char w[160];
  snprintf(w, sizeof w, "write %s %s", rel, label ? label : s);
  printf("%-44s %s\n", w, wr_at(at(m, rel), s));
}

static void wrpid(const char *m, const char *rel, pid_t p, const char *label) {
  char b[32];
  snprintf(b, sizeof b, "%d", p);
  wr(m, rel, b, label);
}

static int cmpstr(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

static void ls(const char *m, const char *rel) {
  DIR *d = opendir(at(m, rel));
  if (!d) {
    printf("ls %-41s <%s>\n", *rel ? rel : ".", en(errno));
    return;
  }
  char *names[64];
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < 64)
    if (strcmp(e->d_name, ".") && strcmp(e->d_name, ".."))
      names[n++] = strdup(e->d_name);
  closedir(d);
  qsort(names, n, sizeof *names, cmpstr);
  printf("ls %s (%d)\n", *rel ? rel : ".", n);
  for (int i = 0; i < n; i++) {
    char p[300];
    snprintf(p, sizeof p, "%s/%s", at(m, rel), names[i]);
    struct stat st;
    if (lstat(p, &st) < 0)
      printf("  %-40s <%s>\n", names[i], en(errno));
    else
      printf("  %-40s %c %04o size=%ld uid=%u\n", names[i], S_ISDIR(st.st_mode) ? 'd' : S_ISREG(st.st_mode) ? 'f' : '?', st.st_mode & 07777,
             (long)st.st_size, st.st_uid);
    free(names[i]);
  }
}

// /proc/PID/cgroup の v1 の行 (0:: はのぞく)。木の番号は、はじめに見た pids の木からの差
static void cg_of(const char *what, pid_t pid) {
  char p[64];
  if (pid)
    snprintf(p, sizeof p, "/proc/%d/cgroup", pid);
  else
    snprintf(p, sizeof p, "/proc/self/cgroup");
  const char *s = rd(p);
  char out[1024] = "";
  for (const char *l = s; *l;) {
    const char *nl = strchr(l, '\n');
    size_t len = nl ? (size_t)(nl - l) : strlen(l);
    if (strncmp(l, "0::", 3)) {
      char line[256];
      snprintf(line, sizeof line, "%.*s", (int)len, l);
      long id = strtol(line, NULL, 10);
      char *rest = strchr(line, ':');
      if (base < 0 && rest && strstr(rest, ":pids:"))
        base = id;
      char one[300];
      snprintf(one, sizeof one, "%+ld%s|", id - base, rest ? rest : line);
      strncat(out, one, sizeof out - strlen(out) - 1);
    }
    if (!nl)
      break;
    l = nl + 1;
  }
  show(what, out);
}

// mountinfo の m の行の、マウントのオプションと " - " のあと (型、source、super のオプション)
static void mountinfo(const char *m) {
  FILE *f = fopen("/proc/self/mountinfo", "r");
  char l[1024];
  int found = 0;
  while (f && fgets(l, sizeof l, f)) {
    char mp[256], opts[256];
    if (sscanf(l, "%*d %*d %*s %*s %255s %255s", mp, opts) != 2 || strcmp(mp, m))
      continue;
    char *dash = strstr(l, " - ");
    char *nl = strchr(l, '\n');
    if (nl)
      *nl = 0;
    printf("mountinfo %-34s %s -%s\n", m, opts, dash ? dash + 2 : "?");
    found = 1;
  }
  if (f)
    fclose(f);
  if (!found)
    printf("mountinfo %-34s (none)\n", m);
}

static void mk(const char *m, const char *rel) {
  char w[160];
  snprintf(w, sizeof w, "mkdir %s", rel);
  printf("%-44s %s\n", w, rc(mkdir(at(m, rel), 0755)));
}

static void rm(const char *m, const char *rel) {
  char w[160];
  snprintf(w, sizeof w, "rmdir %s", rel);
  printf("%-44s %s\n", w, rc(rmdir(at(m, rel))));
}

static pid_t sleeper(void) {
  pid_t p = fork();
  if (p == 0) {
    for (;;)
      pause();
  }
  return p;
}

static void reap(pid_t p) {
  kill(p, SIGKILL);
  waitpid(p, NULL, 0);
}

// Linux は rmdir した cgroup と外した木をうしろで消すので、少し待つ
static void settle(void) { usleep(300000); }

// /proc/cgroups の NAME の行 (木の番号は base からの差。0 は v2)
static void proc_cgroups(const char *name) {
  const char *s = rd("/proc/cgroups");
  for (const char *l = s; *l;) {
    char n[32];
    long h, c, e;
    if (sscanf(l, "%31s %ld %ld %ld", n, &h, &c, &e) == 4 && !strcmp(n, name)) {
      char w[64], v[64];
      snprintf(w, sizeof w, "/proc/cgroups %s", name);
      if (h == 0 || base < 0)
        snprintf(v, sizeof v, "hier=%ld num=%ld enabled=%ld", h, c, e);
      else
        snprintf(v, sizeof v, "hier=%+ld num=%ld enabled=%ld", h - base, c, e);
      show(w, v);
      return;
    }
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
  printf("/proc/cgroups %-30s (none)\n", name);
}

static void mnt2(const char *m, const char *opts) {
  char w[160];
  snprintf(w, sizeof w, "mount %s %s", m == M ? "M" : "M2", opts);
  printf("%-44s %s\n", w, rc(mount("cgroup", m, "cgroup", 0, opts)));
}

// pids の木の番号を覚える (mount のあとに /proc/self/cgroup から)
static void learn_base(void) {
  const char *s = rd("/proc/self/cgroup");
  for (const char *l = s; *l;) {
    long id = strtol(l, NULL, 10);
    const char *c = strchr(l, ':');
    if (c && !strncmp(c, ":pids:", 6))
      base = id;
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
}

static void sec_bind(void) {
  puts("== bind");
  printf("%-44s %s\n", "mount cgroup2", rc(mount("none", V2, "cgroup2", 0, 0)));
  cat(V2, "cgroup.controllers");
  proc_cgroups("pids");
  wr(V2, "cgroup.subtree_control", "+pids", NULL);
  mk(V2, "x");
  mnt2(M, "pids");
  mnt2(M, "pids,none");
  mnt2(M, "none,pids");
  rm(V2, "x");
  settle();
  cat(V2, "cgroup.subtree_control");
  mnt2(M, "pids");
  learn_base();
  cat(V2, "cgroup.controllers");
  cat(V2, "cgroup.subtree_control");
  wr(V2, "cgroup.subtree_control", "+pids", NULL);
  wr(V2, "cgroup.subtree_control", "-pids", NULL);
  cat(V2, "cgroup.stat");
  proc_cgroups("pids");
  proc_cgroups("cpu");
  cg_of("self cgroup", 0);
  mountinfo(M);
  ls(M, "");
  mnt2(M2, "pids");
  mountinfo(M2);
  umount2(M2, 0);
  mnt2(M2, "pids,cpu");
  mnt2(M2, "cpu,name=x1");
  mountinfo(M2);
  cg_of("self cgroup", 0);
  umount2(M2, 0);
  settle();
  mnt2(M2, "pids,name=x2");
  mnt2(M2, "");
  mnt2(M2, "all");
  umount2(M, 0);
  settle();
  cat(V2, "cgroup.controllers");
  proc_cgroups("pids");
  cg_of("self cgroup", 0);
}

static pid_t forker(const char *rel, int *ok) {
  // rel に入ってから 3 つ fork する。ok に通ったものの数
  int p[2];
  if (pipe(p))
    return -1;
  pid_t c = fork();
  if (c == 0) {
    char b[32];
    snprintf(b, sizeof b, "%d", getpid());
    if (strcmp(wr_at(at(M, rel), b), "ok"))
      _exit(9);
    int n = 0;
    pid_t kids[3];
    for (int i = 0; i < 3; i++) {
      kids[i] = fork();
      if (kids[i] == 0) {
        pause();
        _exit(0);
      }
      if (kids[i] > 0)
        n++;
    }
    if (write(p[1], &n, sizeof n) != sizeof n)
      _exit(1);
    for (int i = 0; i < 3; i++)
      if (kids[i] > 0)
        kill(kids[i], SIGKILL);
    while (wait(NULL) > 0)
      ;
    _exit(0);
  }
  close(p[1]);
  if (read(p[0], ok, sizeof *ok) != sizeof *ok)
    *ok = -1;
  close(p[0]);
  waitpid(c, NULL, 0);
  return c;
}

static void sec_pids(void) {
  puts("== pids");
  mnt2(M, "pids");
  learn_base();
  mk(M, "a");
  mk(M, "a/b");
  ls(M, "a");
  cat(M, "a/pids.max");
  cat(M, "a/pids.current");
  cat(M, "a/pids.events");
  pid_t c = sleeper();
  wrpid(M, "a/cgroup.procs", c, "<child>");
  cat(M, "a/pids.current");
  cg_of("child cgroup", c);
  wr(M, "a/pids.max", "3", NULL);
  cat(M, "a/pids.max");
  wr(M, "a/pids.max", "-1", NULL);
  wr(M, "a/pids.max", "abc", NULL);
  wr(M, "a/pids.max", "max", NULL);
  wr(M, "a/pids.max", "3", NULL);
  int ok;
  forker("a/b/cgroup.procs", &ok);
  printf("%-44s %d\n", "forks in a/b (a's max 3, 1 in a)", ok);
  cat(M, "a/pids.events");
  cat(M, "a/b/pids.events");
  cat(M, "a/pids.peak");
  cat(M, "a/pids.current");
  rm(M, "a");
  reap(c);
  cat(M, "a/pids.current");
  rm(M, "a/b");
  rm(M, "a");
  settle();
  umount2(M, 0);
  settle();
}

static long cputime_in(const char *rel, int ms) {
  // rel に入って ms ミリ秒まわり、使った CPU の時間 (ms) を返す
  int p[2];
  if (pipe(p))
    return -1;
  pid_t c = fork();
  if (c == 0) {
    char b[32];
    snprintf(b, sizeof b, "%d", getpid());
    if (strcmp(wr_at(at(M, rel), b), "ok"))
      _exit(9);
    struct timespec t0, t, u;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    do {
      clock_gettime(CLOCK_MONOTONIC, &t);
    } while ((t.tv_sec - t0.tv_sec) * 1000 + (t.tv_nsec - t0.tv_nsec) / 1000000 < ms);
    clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &u);
    long v = u.tv_sec * 1000 + u.tv_nsec / 1000000;
    if (write(p[1], &v, sizeof v) != sizeof v)
      _exit(1);
    _exit(0);
  }
  close(p[1]);
  long v = -1;
  if (read(p[0], &v, sizeof v) != sizeof v)
    v = -1;
  close(p[0]);
  waitpid(c, NULL, 0);
  return v;
}

static void stat_keys(const char *m, const char *rel) {
  // cpu.stat の言葉 (数は見ない)
  const char *s = rd(at(m, rel));
  char out[512] = "";
  for (const char *l = s; *l;) {
    char k[64];
    if (sscanf(l, "%63s", k) == 1) {
      strncat(out, k, sizeof out - strlen(out) - 1);
      strncat(out, " ", sizeof out - strlen(out) - 1);
    }
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
  char w[128];
  snprintf(w, sizeof w, "keys %s", rel);
  show(w, out);
}

static long stat_val(const char *m, const char *rel, const char *key) {
  const char *s = rd(at(m, rel));
  for (const char *l = s; *l;) {
    char k[64];
    long v;
    if (sscanf(l, "%63s %ld", k, &v) == 2 && !strcmp(k, key))
      return v;
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
  return -1;
}

static void sec_cpu(void) {
  puts("== cpu");
  mnt2(M, "cpu");
  ls(M, "");
  cat(M, "cpu.shares");
  cat(M, "cpu.cfs_period_us");
  cat(M, "cpu.cfs_quota_us");
  cat(M, "cpu.idle");
  cat(M, "cpu.stat");
  cat(M, "cpu.stat.local");
  wr(M, "cpu.shares", "512", NULL);
  wr(M, "cpu.cfs_quota_us", "50000", NULL);
  wr(M, "cpu.cfs_period_us", "50000", NULL);
  wr(M, "cpu.idle", "1", NULL);
  mk(M, "a");
  ls(M, "a");
  cat(M, "a/cpu.shares");
  cat(M, "a/cpu.cfs_period_us");
  cat(M, "a/cpu.cfs_quota_us");
  cat(M, "a/cpu.cfs_burst_us");
  cat(M, "a/cpu.idle");
  stat_keys(M, "a/cpu.stat");
  stat_keys(M, "cpu.stat");
  wr(M, "a/cpu.shares", "1", NULL);
  cat(M, "a/cpu.shares");
  wr(M, "a/cpu.shares", "300000", NULL);
  cat(M, "a/cpu.shares");
  wr(M, "a/cpu.shares", "abc", NULL);
  wr(M, "a/cpu.shares", "-5", NULL);
  wr(M, "a/cpu.shares", "512", NULL);
  cat(M, "a/cpu.shares");
  wr(M, "a/cpu.cfs_quota_us", "500", NULL);
  wr(M, "a/cpu.cfs_quota_us", "-5", NULL);
  cat(M, "a/cpu.cfs_quota_us");
  wr(M, "a/cpu.cfs_period_us", "500", NULL);
  wr(M, "a/cpu.cfs_period_us", "2000000", NULL);
  wr(M, "a/cpu.cfs_period_us", "50000", NULL);
  cat(M, "a/cpu.cfs_period_us");
  wr(M, "a/cpu.cfs_quota_us", "10000", NULL);
  cat(M, "a/cpu.cfs_quota_us");
  wr(M, "a/cpu.cfs_burst_us", "20000", NULL);
  cat(M, "a/cpu.cfs_burst_us");
  wr(M, "a/cpu.cfs_burst_us", "0", NULL);
  wr(M, "a/cpu.idle", "2", NULL);
  wr(M, "a/cpu.idle", "1", NULL);
  cat(M, "a/cpu.idle");
  wr(M, "a/cpu.idle", "0", NULL);
  long t = cputime_in("a/cgroup.procs", 1000);
  printf("%-44s %s\n", "cpu time in 1 s with quota 20%", t >= 120 && t <= 300 ? "in range" : "out of range");
  if (t < 120 || t > 300)
    printf("  (%ld ms)\n", t);
  long np = stat_val(M, "a/cpu.stat", "nr_periods"), nt = stat_val(M, "a/cpu.stat", "nr_throttled");
  printf("%-44s %s\n", "a/cpu.stat nr_periods", np >= 10 ? ">= 10" : "less");
  printf("%-44s %s\n", "a/cpu.stat nr_throttled", nt >= 5 ? ">= 5" : "less");
  // 子の上限は、上限のある祖先をこえない (cgroup1 だけ: quota / period の比で)
  mk(M, "a/b");
  wr(M, "a/b/cpu.cfs_quota_us", "50000", NULL);
  wr(M, "a/b/cpu.cfs_quota_us", "20000", NULL);
  wr(M, "a/b/cpu.cfs_quota_us", "10000", NULL);
  wr(M, "a/b/cpu.cfs_period_us", "100000", NULL);
  wr(M, "a/cpu.cfs_quota_us", "5000", NULL);
  wr(M, "a/cpu.cfs_period_us", "100000", NULL);
  wr(M, "a/cpu.cfs_quota_us", "-1", NULL);
  wr(M, "a/b/cpu.cfs_quota_us", "50000", NULL);
  wr(M, "a/cpu.cfs_quota_us", "10000", NULL);
  wr(M, "a/b/cpu.cfs_quota_us", "-1", NULL);
  cat(M, "a/cpu.cfs_quota_us");
  rm(M, "a/b");
  rm(M, "a");
  settle();
  umount2(M, 0);
  settle();
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  mkdir(M, 0755);
  mkdir(M2, 0755);
  mkdir(V2, 0755);
  sec_bind();
  sec_pids();
  sec_cpu();
  umount2(V2, 0);
  printf("cg1ctl: %d bad\n", bad);
  return bad != 0;
}
