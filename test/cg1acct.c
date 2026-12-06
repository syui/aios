// cgroup v1 の cpuacct controller (mount -t cgroup -o cpuacct / cpu,cpuacct: v1 の木にだけある) が Linux と同じか (Linux の
// kernel/sched/cpuacct.c と kernel/cgroup/cgroup-v1.c):
//   bind      v2 の cgroup.controllers に出ず (+cpuacct は EINVAL)、いつでも v1 へ移せる。/proc/cgroups、/proc/PID/cgroup、
//             mountinfo。cpu といっしょの木、同じ組は同じ木、ちがう組は EBUSY
//   files     cpuacct.usage、usage_user、usage_sys、usage_percpu (_user、_sys)、usage_all、stat。usage に書けるのは 0 だけ
//             (根は 0 にならない)、ほかは EINVAL
//   usage     走った時間は、いる cgroup と祖先に (ns)。CPU ごとの和、user と system、stat (USER_HZ)
//   reset     usage に 0 を書くと自分の数だけ 0 に (親はそのまま)。stat は前に見せたものより減らない
//   move      移ったあとの時間は、移った先に
// root で動かす (test/ldiff.sh --root cg1acct)。時間はおおまかな幅で。木の番号ははじめの cpuacct の木からの差。終わりの
// 番号は思ったものでなかった数
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const char *M = "/tmp/cg1acct", *M2 = "/tmp/cg1acct2", *V2 = "/tmp/cg1acctv2";
static int bad;
static long base = -1;
static const long MS = 1000000;

static const char *en(int e) {
  switch (e) {
  case 0: return "ok";
  case EPERM: return "EPERM";
  case ENOENT: return "ENOENT";
  case EACCES: return "EACCES";
  case EBUSY: return "EBUSY";
  case EINVAL: return "EINVAL";
  case ENODEV: return "ENODEV";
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

static int cmpstr(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

// m/rel の cpuacct.* と cpu.* の名前と許し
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
    if (!strncmp(e->d_name, "cpu", 3))
      names[n++] = strdup(e->d_name);
  closedir(d);
  qsort(names, n, sizeof *names, cmpstr);
  printf("ls %s cpu* (%d)\n", *rel ? rel : ".", n);
  for (int i = 0; i < n; i++) {
    char p[300];
    struct stat st;
    snprintf(p, sizeof p, "%s/%s", at(m, rel), names[i]);
    if (lstat(p, &st) < 0)
      printf("  %-40s <%s>\n", names[i], en(errno));
    else
      printf("  %-40s %04o\n", names[i], st.st_mode & 07777);
    free(names[i]);
  }
}

// /proc/self/cgroup の v1 の行 (木の番号は base からの差)
static void cg_self(void) {
  const char *s = rd("/proc/self/cgroup");
  char out[512] = "";
  for (const char *l = s; *l;) {
    const char *nl = strchr(l, '\n');
    size_t len = nl ? (size_t)(nl - l) : strlen(l);
    if (strncmp(l, "0::", 3)) {
      char line[256], one[300];
      snprintf(line, sizeof line, "%.*s", (int)len, l);
      char *rest = strchr(line, ':');
      snprintf(one, sizeof one, "%+ld%s|", strtol(line, NULL, 10) - base, rest ? rest : line);
      strncat(out, one, sizeof out - strlen(out) - 1);
    }
    if (!nl)
      break;
    l = nl + 1;
  }
  show("self cgroup", out);
}

static void learn_base(void) {
  const char *s = rd("/proc/self/cgroup");
  for (const char *l = s; *l;) {
    const char *c = strchr(l, ':');
    if (c && strstr(c, "cpuacct") && strstr(c, "cpuacct") < strchr(c + 1, ':'))
      base = strtol(l, NULL, 10);
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
}

static void mountinfo(const char *m) {
  FILE *f = fopen("/proc/self/mountinfo", "r");
  char l[1024];
  int found = 0;
  while (f && fgets(l, sizeof l, f)) {
    char mp[256], opts[256];
    if (sscanf(l, "%*d %*d %*s %*s %255s %255s", mp, opts) != 2 || strcmp(mp, m))
      continue;
    char *dash = strstr(l, " - "), *nl = strchr(l, '\n');
    if (nl)
      *nl = 0;
    printf("mountinfo %-34s %s -%s\n", m == M ? "M" : "M2", opts, dash ? dash + 2 : "?");
    found = 1;
  }
  if (f)
    fclose(f);
  if (!found)
    printf("mountinfo %-34s (none)\n", m == M ? "M" : "M2");
}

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

static void mnt(const char *m, const char *opts) {
  char w[160];
  snprintf(w, sizeof w, "mount %s %s", m == M ? "M" : "M2", opts);
  printf("%-44s %s\n", w, rc(mount("cgroup", m, "cgroup", 0, opts)));
}

static void mk(const char *rel) {
  char w[160];
  snprintf(w, sizeof w, "mkdir %s", rel);
  printf("%-44s %s\n", w, rc(mkdir(at(M, rel), 0755)));
}

static void rm(const char *rel) {
  char w[160];
  snprintf(w, sizeof w, "rmdir %s", rel);
  printf("%-44s %s\n", w, rc(rmdir(at(M, rel))));
}

static void settle(void) { usleep(300000); }

// 数を読む (cpuacct.usage など)
static long long num(const char *rel) { return strtoll(rd(at(M, rel)), NULL, 10); }

// 空白で分けた数の個数と和 (usage_percpu)
static int fields(const char *rel, long long *sum) {
  const char *s = rd(at(M, rel));
  int n = 0;
  *sum = 0;
  for (char *e; *s && *s != '\n';) {
    long long v = strtoll(s, &e, 10);
    if (e == s)
      break;
    n++;
    *sum += v;
    s = e;
    while (*s == ' ')
      s++;
  }
  return n;
}

// usage_all: 見出しと、CPU ごとの行の数と、user と system の和
static void usage_all(const char *rel, long long *u, long long *s, int quiet) {
  const char *t = rd(at(M, rel));
  const char *nl = strchr(t, '\n');
  int n = 0;
  *u = *s = 0;
  for (const char *l = nl ? nl + 1 : ""; *l;) {
    long long c, a, b;
    if (sscanf(l, "%lld %lld %lld", &c, &a, &b) == 3 && c == n) {
      n++;
      *u += a;
      *s += b;
    }
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
  if (!quiet) {
    char w[128], v[160];
    snprintf(w, sizeof w, "%s", rel);
    snprintf(v, sizeof v, "head '%.*s' cpus %s", nl ? (int)(nl - t) : 0, t, n == sysconf(_SC_NPROCESSORS_CONF) ? "= nproc" : "differ");
    show(w, v);
  }
}

static long long stat_of(const char *rel, const char *key) {
  const char *s = rd(at(M, rel));
  for (const char *l = s; *l;) {
    char k[32];
    long long v;
    if (sscanf(l, "%31s %lld", k, &v) == 2 && !strcmp(k, key))
      return v;
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
  return -1;
}

static void judge(const char *what, int ok, const char *yes, long long v) {
  printf("%-44s %s\n", what, ok ? yes : "no");
  if (!ok) {
    printf("  (%lld)\n", v);
    bad++;
  }
}

static void range(const char *what, long long v, long long lo, long long hi) { judge(what, v >= lo && v <= hi, "in range", v); }

// CPU の時間が ms になるまで、ほとんどユーザーモードでまわる (時計を読むのはときどき)
static void cpu_spin(long ms) {
  struct timespec u;
  do {
    for (volatile int i = 0; i < 200000; i++)
      ;
    clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &u);
  } while (u.tv_sec * 1000 + u.tv_nsec / 1000000 < ms);
}

// 子が rel1 に入って CPU の時間 ms1 まわり、rel2 があればそこへ移って ms2 まわる。子の CPU の時間 (ns) を返す
static long long child(const char *rel1, long ms1, const char *rel2, long ms2) {
  int p[2];
  if (pipe(p))
    return -1;
  pid_t c = fork();
  if (c == 0) {
    char b[32];
    snprintf(b, sizeof b, "%d", getpid());
    if (strcmp(wr_at(at(M, rel1), b), "ok"))
      _exit(9);
    cpu_spin(ms1);
    if (rel2) {
      if (strcmp(wr_at(at(M, rel2), b), "ok"))
        _exit(9);
      cpu_spin(ms1 + ms2);
    }
    struct timespec u;
    clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &u);
    long long v = u.tv_sec * 1000000000LL + u.tv_nsec;
    if (write(p[1], &v, sizeof v) != sizeof v)
      _exit(1);
    _exit(0);
  }
  close(p[1]);
  long long v = -1;
  if (read(p[0], &v, sizeof v) != sizeof v)
    v = -1;
  close(p[0]);
  waitpid(c, NULL, 0);
  return v;
}

static void sec_bind(void) {
  puts("== bind");
  printf("%-44s %s\n", "mount cgroup2", rc(mount("none", V2, "cgroup2", 0, 0)));
  show("cat cgroup.controllers", rd(at(V2, "cgroup.controllers")));
  printf("%-44s %s\n", "write cgroup.subtree_control +cpuacct", wr_at(at(V2, "cgroup.subtree_control"), "+cpuacct"));
  proc_cgroups("cpuacct");
  mnt(M, "cpuacct");
  learn_base();
  mountinfo(M);
  cg_self();
  proc_cgroups("cpuacct");
  proc_cgroups("cpu");
  show("cat cgroup.controllers", rd(at(V2, "cgroup.controllers")));
  printf("%-44s %s\n", "write cgroup.subtree_control +cpuacct", wr_at(at(V2, "cgroup.subtree_control"), "+cpuacct"));
  mnt(M2, "cpuacct");
  mountinfo(M2);
  umount2(M2, 0);
  mnt(M2, "cpu,cpuacct");
  umount2(M, 0);
  settle();
  proc_cgroups("cpuacct");
  mnt(M, "cpu,cpuacct");
  mountinfo(M);
  cg_self();
  mnt(M2, "cpuacct,cpu");
  mountinfo(M2);
  umount2(M2, 0);
  mnt(M2, "cpuacct");
  proc_cgroups("cpuacct");
  proc_cgroups("cpu");
  ls(M, "");
}

static void sec_files(void) {
  puts("== files");
  mk("a");
  mk("a/b");
  mk("a/c");
  ls(M, "a/b");
  const char *names[] = {"usage", "usage_user", "usage_sys", "usage_percpu", "usage_percpu_user", "usage_percpu_sys", "stat"};
  for (int i = 0; i < 7; i++) {
    char rel[64], w[96], v[96];
    long long sum;
    snprintf(rel, sizeof rel, "a/b/cpuacct.%s", names[i]);
    if (strstr(names[i], "percpu")) {
      int n = fields(rel, &sum);
      snprintf(w, sizeof w, "%s", rel);
      snprintf(v, sizeof v, "cpus %s sum %lld", n == sysconf(_SC_NPROCESSORS_CONF) ? "= nproc" : "differ", sum);
      show(w, v);
    } else
      cat(M, rel);
  }
  long long u, s;
  usage_all("a/b/cpuacct.usage_all", &u, &s, 0);
  printf("%-44s user %lld system %lld\n", "a/b/cpuacct.usage_all sums", u, s);
  usage_all("cpuacct.usage_all", &u, &s, 0);
  judge("cpuacct.usage (root)", num("cpuacct.usage") > 0, "> 0", 0);
  long long sum;
  int n = fields("cpuacct.usage_percpu", &sum);
  judge("cpuacct.usage_percpu (root) cpus", n == sysconf(_SC_NPROCESSORS_CONF), "= nproc", n);
  show("keys cpuacct.stat", stat_of("cpuacct.stat", "user") >= 0 && stat_of("cpuacct.stat", "system") >= 0 ? "user system" : rd(at(M, "cpuacct.stat")));
  wr(M, "a/b/cpuacct.usage", "0", NULL);
  wr(M, "a/b/cpuacct.usage", "1", NULL);
  wr(M, "a/b/cpuacct.usage", "abc", NULL);
  wr(M, "a/b/cpuacct.usage", "-1", NULL);
  wr(M, "a/b/cpuacct.usage", " 0", NULL);
  wr(M, "a/b/cpuacct.usage", "0x0", NULL);
  wr(M, "a/b/cpuacct.usage", "0\n", "0\\n");
  wr(M, "a/b/cpuacct.usage_user", "0", NULL);
  wr(M, "a/b/cpuacct.usage_percpu", "0", NULL);
  wr(M, "a/b/cpuacct.stat", "0", NULL);
  wr(M, "cpuacct.usage", "1", NULL);
  wr(M, "cpuacct.usage", "0", NULL);
  judge("cpuacct.usage (root) after 0", num("cpuacct.usage") > 0, "> 0", 0);
}

static long long b_user, b_sys;

static void sec_usage(void) {
  puts("== usage");
  long long t = child("a/b/cgroup.procs", 300, NULL, 0);
  range("child cpu time (ms)", t / MS, 300, 400);
  long long ab = num("a/b/cpuacct.usage"), a = num("a/cpuacct.usage");
  range("a/b usage (ms)", ab / MS, 290, 450);
  range("a/b usage - child cpu time (ms)", (ab - t) / MS, -20, 40);
  judge("a usage (= a/b)", a == ab, "same", a - ab);
  judge("a/c usage", num("a/c/cpuacct.usage") == 0, "0", num("a/c/cpuacct.usage"));
  judge("root usage >= a", num("cpuacct.usage") >= a, "yes", num("cpuacct.usage"));
  long long su, ss, sum, u = num("a/b/cpuacct.usage_user"), s = num("a/b/cpuacct.usage_sys");
  fields("a/b/cpuacct.usage_percpu", &sum);
  judge("a/b usage_percpu sum (= usage)", sum == ab, "same", sum - ab);
  fields("a/b/cpuacct.usage_percpu_user", &sum);
  judge("a/b usage_percpu_user sum (= usage_user)", sum == u, "same", sum - u);
  fields("a/b/cpuacct.usage_percpu_sys", &sum);
  judge("a/b usage_percpu_sys sum (= usage_sys)", sum == s, "same", sum - s);
  usage_all("a/b/cpuacct.usage_all", &su, &ss, 1);
  judge("a/b usage_all sums (= usage_user, _sys)", su == u && ss == s, "same", su - u);
  range("a/b usage_user (ms)", u / MS, 200, 450);
  range("a/b usage_user + _sys - usage (ms)", (u + s - ab) / MS, -40, 40);
  b_user = stat_of("a/b/cpuacct.stat", "user");
  b_sys = stat_of("a/b/cpuacct.stat", "system");
  range("a/b stat user (ticks)", b_user, 20, 45);
  range("a/b stat user + system - usage (ms)", (b_user + b_sys) * 10 - ab / MS, -30, 30);
  judge("a stat user >= a/b", stat_of("a/cpuacct.stat", "user") >= b_user, "yes", stat_of("a/cpuacct.stat", "user"));
}

static void sec_reset(void) {
  puts("== reset");
  long long a = num("a/cpuacct.usage");
  wr(M, "a/b/cpuacct.usage", "0", NULL);
  cat(M, "a/b/cpuacct.usage");
  cat(M, "a/b/cpuacct.usage_user");
  cat(M, "a/b/cpuacct.usage_sys");
  long long sum;
  fields("a/b/cpuacct.usage_percpu", &sum);
  judge("a/b usage_percpu sum", sum == 0, "0", sum);
  judge("a usage (kept)", num("a/cpuacct.usage") == a, "same", num("a/cpuacct.usage") - a);
  judge("a/b stat (= before reset)", stat_of("a/b/cpuacct.stat", "user") == b_user && stat_of("a/b/cpuacct.stat", "system") == b_sys, "same",
        stat_of("a/b/cpuacct.stat", "user"));
  child("a/b/cgroup.procs", 50, NULL, 0);
  long long ab = num("a/b/cpuacct.usage");
  range("a/b usage after 50 ms (ms)", ab / MS, 35, 150);
  judge("a usage growth (= a/b)", num("a/cpuacct.usage") - a == ab, "same", num("a/cpuacct.usage") - a - ab);
  judge("a/b stat (= before reset)", stat_of("a/b/cpuacct.stat", "user") == b_user && stat_of("a/b/cpuacct.stat", "system") == b_sys, "same",
        stat_of("a/b/cpuacct.stat", "user"));
}

static void sec_move(void) {
  puts("== move");
  wr(M, "a/b/cpuacct.usage", "0", NULL);
  wr(M, "a/c/cpuacct.usage", "0", NULL);
  long long a = num("a/cpuacct.usage");
  child("a/b/cgroup.procs", 100, "a/c/cgroup.procs", 100);
  long long ab = num("a/b/cpuacct.usage"), ac = num("a/c/cpuacct.usage");
  range("a/b usage, 100 ms then moved (ms)", ab / MS, 70, 180);
  range("a/c usage, moved in then 100 ms (ms)", ac / MS, 70, 180);
  judge("a usage growth (= a/b + a/c)", num("a/cpuacct.usage") - a == ab + ac, "same", num("a/cpuacct.usage") - a - ab - ac);
  rm("a");
  rm("a/b");
  rm("a/c");
  rm("a");
  settle();
  printf("%-44s %s\n", "umount", rc(umount2(M, 0)));
  settle();
  proc_cgroups("cpuacct");
  show("cat cgroup.controllers", rd(at(V2, "cgroup.controllers")));
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  mkdir(M, 0755);
  mkdir(M2, 0755);
  mkdir(V2, 0755);
  sec_bind();
  sec_files();
  sec_usage();
  sec_reset();
  sec_move();
  umount2(V2, 0);
  printf("cg1acct: %d bad\n", bad);
  return bad != 0;
}
