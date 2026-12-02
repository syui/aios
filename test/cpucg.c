// cgroup v2 の cpu controller (手本の test/linux.config の CGROUP_SCHED、FAIR_GROUP_SCHED、CFS_BANDWIDTH) が Linux と
// 同じか:
//   root      /proc/cgroups の cpu の行、根の cgroup.controllers、cpu.stat と cpu.stat.local の言葉、+cpu / -cpu の
//             書きかた (ないものは EINVAL、子が渡していれば -cpu は EBUSY)
//   files     子の cpu.weight / weight.nice / idle / max / max.burst (許可と既定)、cpu.stat の上限の数、cgroup.stat の
//             nr_subsys_cpu
//   weight    cpu.weight (1〜10000、ほかは ERANGE、数でなければ EINVAL)、weight.nice (-20〜19) とのまるめ、idle (0 か 1。
//             idle のあいだは重みを書けない、もどすと 100)
//   max       cpu.max ("max" か数と期間。1 ms より短いもの、1 秒より長い期間、MAX_BW をこえるものは EINVAL、期間を
//             書かなければ前のまま)、cpu.max.burst (quota より大きいものは EINVAL)
//   throttle  cpu.max の 20% で回しつづけるプロセスの使う時間、nr_periods、nr_throttled、throttled_usec、子の
//             cpu.stat.local (祖先の上限で止められた時間)。時間はおおまかに出す
//   share     cpu.weight 100 と 300 の取り分 (おおよそ 3 倍)、idle の取り分 (ほとんどない)
// root で動かす (test/ldiff.sh --root cpucg)。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <errno.h>
#include <dirent.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const char *M = "/tmp/cgc";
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

static void cat(const char *rel) {
  char w[128];
  snprintf(w, sizeof w, "cat %s", *rel ? rel : ".");
  show(w, rd(path(rel)));
}

// 中身のうち、行のはじめの言葉 (key) だけ
static void keys(const char *rel) {
  const char *s = rd(path(rel));
  char b[1024] = "";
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

static void mv(const char *rel, pid_t pid, const char *who) {
  char b[32], w[160], p[300];
  snprintf(b, sizeof b, "%d", pid);
  snprintf(w, sizeof w, "move %s to %s", who, *rel ? rel : ".");
  snprintf(p, sizeof p, "%s/cgroup.procs", path(rel));
  printf("%-44s %s\n", w, wr_at(p, b));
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

// cpu. で始まるファイルの名前と許可 (名前の順)
static void ls_cpu(const char *rel) {
  DIR *d = opendir(path(rel));
  if (!d) {
    printf("ls %-41s <%s>\n", rel, en(errno));
    return;
  }
  char *names[128];
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < 128)
    if (!strncmp(e->d_name, "cpu.", 4))
      names[n++] = strdup(e->d_name);
  closedir(d);
  qsort(names, n, sizeof *names, cmpstr);
  printf("ls %s cpu.* (%d)\n", *rel ? rel : ".", n);
  for (int i = 0; i < n; i++) {
    char p[300];
    snprintf(p, sizeof p, "%s/%s", path(rel), names[i]);
    struct stat st;
    if (stat(p, &st) < 0)
      printf("  %-40s <%s>\n", names[i], en(errno));
    else
      printf("  %-40s %04o uid=%u\n", names[i], st.st_mode & 07777, st.st_uid);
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
    if (strstr(s, "nr_dying_descendants 0") && !strstr(s, "nr_dying_subsys_cpu 1") && !strstr(s, "nr_dying_subsys_pids 1"))
      break;
    usleep(20000);
  }
  cat(p);
}

// CPU 0 で回しつづける子 (SIGKILL で終わる)
static pid_t spinner(void) {
  fflush(stdout);
  pid_t p = fork();
  if (p == 0) {
    cpu_set_t s;
    CPU_ZERO(&s);
    CPU_SET(0, &s);
    sched_setaffinity(0, sizeof s, &s);
    for (volatile unsigned long i = 0;; i++)
      ;
  }
  return p;
}

static void reap(pid_t p) {
  int st;
  kill(p, SIGKILL);
  waitpid(p, &st, 0);
}

static long long now_us(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1000000LL + t.tv_nsec / 1000;
}

static void nap(long long us) {
  struct timespec t = {us / 1000000, (us % 1000000) * 1000};
  while (nanosleep(&t, &t) < 0 && errno == EINTR)
    ;
}

static long long usage(const char *rel) {
  char p[300];
  snprintf(p, sizeof p, "%s/cpu.stat", rel);
  return val(p, "usage_usec");
}

// 数を、だいたいの幅で
static void range(const char *what, long long v, long long lo, long long hi) {
  printf("%-44s %s\n", what, v < lo ? "low" : v > hi ? "high" : "in range");
}

static void sec_root(void) {
  puts("== root");
  {
    const char *s = rd("/proc/cgroups");
    for (const char *l = s; *l;) {
      const char *nl = strchr(l, '\n');
      if (!nl)
        nl = l + strlen(l);
      if (!strncmp(l, "cpu\t", 4) || !strncmp(l, "pids\t", 5)) {
        // num_cgroups (3 つめ) は VM でちがうので出さない
        char line[128];
        snprintf(line, sizeof line, "%.*s", (int)(nl - l), l);
        char *t1 = strchr(line, '\t');
        char *t2 = t1 ? strchr(t1 + 1, '\t') : 0;
        char *t3 = t2 ? strchr(t2 + 1, '\t') : 0;
        if (t2 && t3) {
          *t2 = 0;
          printf("%-44s %s N %s\n", "/proc/cgroups", line, t3 + 1);
        }
      }
      l = *nl ? nl + 1 : nl;
    }
  }
  cat("cgroup.controllers");
  cat("cgroup.subtree_control");
  keys("cpu.stat");
  cat("cpu.stat.local");
  ls_cpu("");
  wr("cgroup.subtree_control", "+memory");
  wr("cgroup.subtree_control", "cpu");
  wr("cgroup.subtree_control", "+cpu");
  cat("cgroup.subtree_control");
  wr("cgroup.subtree_control", "-cpu +pids +cpu");
  cat("cgroup.subtree_control");
  wr("cgroup.subtree_control", "-pids");
  cat("cgroup.subtree_control");
}

static void sec_files(void) {
  puts("== files");
  mk("c");
  ls_cpu("c");
  cat("c/cgroup.controllers");
  cat("c/cpu.weight");
  cat("c/cpu.weight.nice");
  cat("c/cpu.idle");
  cat("c/cpu.max");
  cat("c/cpu.max.burst");
  keys("c/cpu.stat");
  cat("c/cpu.stat.local");
  // 子に cpu を渡していない孫: cpu.stat は使った時間だけ、cpu.stat.local は空
  mk("c/n");
  ls_cpu("c/n");
  keys("c/n/cpu.stat");
  cat("c/n/cpu.stat.local");
  cat("c/n/cgroup.controllers");
  // 孫に渡す。子が渡しているので、根の -cpu は EBUSY
  wr("c/cgroup.subtree_control", "+cpu");
  ls_cpu("c/n");
  wr("cgroup.subtree_control", "-cpu");
  stat_settled("");
  stat_settled("c");
  // -cpu で消える (開いていた fd は ENODEV)
  int fd = open(path("c/n/cpu.weight"), O_RDONLY);
  wr("c/cgroup.subtree_control", "-cpu");
  ls_cpu("c/n");
  {
    char b[64];
    ssize_t n = fd < 0 ? -1 : read(fd, b, sizeof b);
    printf("%-44s %s\n", "read old cpu.weight fd", n < 0 ? en(errno) : "ok");
    if (fd >= 0)
      close(fd);
  }
  rm("c/n");
  stat_settled("c");
}

static void sec_weight(void) {
  puts("== weight");
  const char *ws[] = {"0", "10001", "-1", "abc", " 50", "0x64", "10000", "1", "37", "50\n", "+20", "99999999999999999999", 0};
  for (int i = 0; ws[i]; i++) {
    wr("c/cpu.weight", ws[i]);
    cat("c/cpu.weight");
    cat("c/cpu.weight.nice");
  }
  const char *ns[] = {"-21", "20", "abc", "19", "-20", "5", "-3", "0", 0};
  for (int i = 0; ns[i]; i++) {
    wr("c/cpu.weight.nice", ns[i]);
    cat("c/cpu.weight");
    cat("c/cpu.weight.nice");
  }
  puts("== idle");
  wr("c/cpu.weight", "500");
  wr("c/cpu.idle", "2");
  wr("c/cpu.idle", "-1");
  wr("c/cpu.idle", "x");
  wr("c/cpu.idle", "1");
  cat("c/cpu.idle");
  cat("c/cpu.weight");
  cat("c/cpu.weight.nice");
  wr("c/cpu.weight", "100");
  wr("c/cpu.weight", "0");
  wr("c/cpu.weight.nice", "0");
  wr("c/cpu.idle", "1");
  wr("c/cpu.idle", "0");
  cat("c/cpu.idle");
  cat("c/cpu.weight");
}

static void sec_max(void) {
  puts("== max");
  const char *ms[] = {"50000", "max", "50000 1000", "999 100000", "1000 999", "1000 1000001", "1000 1000000", "abc", "max 50000",
                      "max abc", "50000x", "100000 0", "", "  \n", "17592186044416 100000", "17592186044415 100000", "20000 100000 7", "max 100000", 0};
  for (int i = 0; ms[i]; i++) {
    wr("c/cpu.max", ms[i]);
    cat("c/cpu.max");
  }
  puts("== burst");
  wr("c/cpu.max.burst", "1000");
  cat("c/cpu.max.burst");
  wr("c/cpu.max.burst", "-1");
  wr("c/cpu.max.burst", "999999999999999999");
  wr("c/cpu.max", "20000 100000");
  cat("c/cpu.max");
  wr("c/cpu.max.burst", "30000");
  wr("c/cpu.max.burst", "20000");
  cat("c/cpu.max.burst");
  wr("c/cpu.max", "10000");
  cat("c/cpu.max");
  wr("c/cpu.max", "max");
  wr("c/cpu.max.burst", "0");
  cat("c/cpu.max");
  cat("c/cpu.max.burst");
}

static void sec_throttle(void) {
  puts("== throttle");
  // q に 20% の上限、spinner は子の q/r に
  mk("q");
  wr("q/cgroup.subtree_control", "+cpu");
  mk("q/r");
  wr("q/cpu.max", "20000 100000");
  pid_t s = spinner();
  mv("q/r", s, "spinner");
  nap(300000);
  long long u0 = usage("q"), t0 = now_us();
  nap(1000000);
  long long u1 = usage("q"), t1 = now_us();
  range("usage % (20)", (u1 - u0) * 100 / (t1 - t0), 12, 28);
  range("q nr_periods (about 13)", val("q/cpu.stat", "nr_periods"), 8, 20);
  range("q nr_throttled (about 13)", val("q/cpu.stat", "nr_throttled"), 6, 20);
  range("q throttled_usec (about 1 s)", val("q/cpu.stat", "throttled_usec"), 600000, 1500000);
  range("q/r nr_throttled (own limit only)", val("q/r/cpu.stat", "nr_throttled"), 0, 0);
  range("q/r cpu.stat.local (about 1 s)", val("q/r/cpu.stat.local", "throttled_usec"), 600000, 1500000);
  range("q nr_bursts", val("q/cpu.stat", "nr_bursts"), 0, 0);
  // 上限を外すと、すぐ回りだす
  wr("q/cpu.max", "max");
  nap(100000);
  u0 = usage("q");
  t0 = now_us();
  nap(500000);
  u1 = usage("q");
  t1 = now_us();
  range("usage % (no limit)", (u1 - u0) * 100 / (t1 - t0), 70, 110);
  reap(s);
}

static void sec_share(void) {
  puts("== share");
  mk("a");
  mk("b");
  wr("a/cpu.weight", "100");
  wr("b/cpu.weight", "300");
  pid_t s1 = spinner(), s2 = spinner();
  mv("a", s1, "spinner1");
  mv("b", s2, "spinner2");
  nap(300000);
  long long a0 = usage("a"), b0 = usage("b");
  nap(1500000);
  long long a1 = usage("a"), b1 = usage("b");
  long long da = a1 - a0, db = b1 - b0;
  range("b / a x10 (about 30)", da > 0 ? db * 10 / da : 9999, 20, 40);
  // a を idle に: ほとんど回らない
  wr("a/cpu.idle", "1");
  nap(300000);
  a0 = usage("a");
  b0 = usage("b");
  nap(1500000);
  a1 = usage("a");
  b1 = usage("b");
  da = a1 - a0;
  db = b1 - b0;
  range("idle a % of both", da + db > 0 ? da * 100 / (da + db) : 9999, 0, 5);
  reap(s1);
  reap(s2);
}

static void sec_cleanup(void) {
  puts("== cleanup");
  rm("q/r");
  rm("q");
  rm("a");
  rm("b");
  rm("c");
  wr("cgroup.subtree_control", "-cpu");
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
    puts("run as root (test/ldiff.sh --root cpucg)");
    return 2;
  }
  mkdir(M, 0755);
  printf("%-44s %s\n", "mount cgroup2", rc(mount("none", M, "cgroup2", 0, 0)));
  sec_root();
  sec_files();
  sec_weight();
  sec_max();
  sec_throttle();
  sec_share();
  sec_cleanup();
  printf("%-44s %s\n", "umount", rc(umount(M)));
  rmdir(M);
  return bad;
}
