// cgroup v1 の memory controller (mount -t cgroup -o memory: CONFIG_MEMCG_V1) が Linux と同じか (Linux の mm/memcontrol-v1.c
// と kernel/cgroup/cgroup-v1.c):
//   bind      v2 の cgroup.controllers から消え (+memory は ENOENT)、/proc/cgroups、/proc/PID/cgroup、mountinfo
//   files     memory.* の名前と許し (根にもみなある)。limit_in_bytes は数と K / M / G、-1 (ページにきりすて)、根は EINVAL。
//             memsw.limit_in_bytes は limit_in_bytes より小さくできない (逆も)。soft_limit と kmem.limit は書いても
//             変わらない。use_hierarchy は 1 だけ、swappiness は 200 まで (子は親のもの)、oom_control は 0 か 1 (根は
//             EINVAL)、move_charge_at_immigrate は 0 だけ、force_empty は根で EINVAL。max_usage と failcnt は書くと 0 から
//   charge    子が触った無名のページと tmpfs のページは、いる cgroup と祖先の usage に (stat の rss と cache と shmem)。
//             max_usage は減らない。出たあと usage はもどる
//   limit     上限をこえると (swappiness 0 なので) 回収できず OOM で殺され (failcnt と oom_control の oom_kill)、memsw の
//             上限が先に当たる。
//             oom_kill_disable なら殺さずに待たせ (under_oom 1)、上限を上げるとつづく
//   stat      hierarchical_memory_limit と hierarchical_memsw_limit (祖先の上限の小さいほう)、total_ のついたもの
// root で動かす (test/ldiff.sh --root cg1mem)。上限のところは swappiness を 0 にしてスワップへ追い出さない (aios の VM には
// スワップがある。手本の Linux にはない)。数はおおまかな幅で (Linux は CPU ごとに 64 ページまとめて charge する)。木の番号は
// はじめの memory の木からの差。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *M = "/tmp/cg1mem", *V2 = "/tmp/cg1memv2", *T = "/tmp/cg1memtmp";
static int bad;
static long base = -1;
static const long long MB = 1024 * 1024;
static const long long MAXB = 9223372036854771712LL;

static const char *en(int e) {
  switch (e) {
  case 0: return "ok";
  case EPERM: return "EPERM";
  case ENOENT: return "ENOENT";
  case EACCES: return "EACCES";
  case EBUSY: return "EBUSY";
  case EINVAL: return "EINVAL";
  case ENODEV: return "ENODEV";
  case EBADF: return "EBADF";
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

static void cat(const char *rel) {
  char w[128];
  snprintf(w, sizeof w, "cat %s", rel);
  show(w, rd(at(M, rel)));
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

static void wr(const char *rel, const char *s, const char *label) {
  char w[160];
  snprintf(w, sizeof w, "write %s %s", rel, label ? label : s);
  printf("%-44s %s\n", w, wr_at(at(M, rel), s));
}

// 書いて、読みなおす
static void wrcat(const char *rel, const char *s, const char *label) {
  char w[160];
  snprintf(w, sizeof w, "write %s %s", rel, label ? label : s);
  const char *r = wr_at(at(M, rel), s);
  char v[256];
  snprintf(v, sizeof v, "%s -> %s", r, rd(at(M, rel)));
  show(w, v);
}

static int cmpstr(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

// m/rel の memory.* と cgroup.event_control の名前と許し
static void ls(const char *rel) {
  DIR *d = opendir(at(M, rel));
  if (!d) {
    printf("ls %-41s <%s>\n", *rel ? rel : ".", en(errno));
    return;
  }
  char *names[64];
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < 64)
    if (!strncmp(e->d_name, "memory.", 7) || !strcmp(e->d_name, "cgroup.event_control"))
      names[n++] = strdup(e->d_name);
  closedir(d);
  qsort(names, n, sizeof *names, cmpstr);
  printf("ls %s memory.* (%d)\n", *rel ? rel : ".", n);
  for (int i = 0; i < n; i++) {
    char p[300];
    struct stat st;
    snprintf(p, sizeof p, "%s/%s", at(M, rel), names[i]);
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
    if (c && strstr(c, ":memory:"))
      base = strtol(l, NULL, 10);
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
}

static void mountinfo(void) {
  FILE *f = fopen("/proc/self/mountinfo", "r");
  char l[1024];
  int found = 0;
  while (f && fgets(l, sizeof l, f)) {
    char mp[256], opts[256];
    if (sscanf(l, "%*d %*d %*s %*s %255s %255s", mp, opts) != 2 || strcmp(mp, M))
      continue;
    char *dash = strstr(l, " - "), *nl = strchr(l, '\n');
    if (nl)
      *nl = 0;
    printf("mountinfo %-34s %s -%s\n", "M", opts, dash ? dash + 2 : "?");
    found = 1;
  }
  if (f)
    fclose(f);
  if (!found)
    printf("mountinfo %-34s (none)\n", "M");
}

static void proc_cgroups(void) {
  const char *s = rd("/proc/cgroups");
  for (const char *l = s; *l;) {
    char n[32];
    long h, c, e;
    if (sscanf(l, "%31s %ld %ld %ld", n, &h, &c, &e) == 4 && !strcmp(n, "memory")) {
      char v[64];
      if (h == 0 || base < 0)
        snprintf(v, sizeof v, "hier=%ld num=%ld enabled=%ld", h, c, e);
      else
        snprintf(v, sizeof v, "hier=%+ld num=%ld enabled=%ld", h - base, c, e);
      show("/proc/cgroups memory", v);
      return;
    }
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
  printf("/proc/cgroups %-30s (none)\n", "memory");
}

// /proc/cgroups の memory の cgroup の数
static long cgroups_num(void) {
  const char *s = rd("/proc/cgroups");
  for (const char *l = s; *l;) {
    char n[32];
    long h, c, e;
    if (sscanf(l, "%31s %ld %ld %ld", n, &h, &c, &e) == 4 && !strcmp(n, "memory"))
      return c;
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
  return -1;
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

static long long num(const char *rel) { return strtoll(rd(at(M, rel)), NULL, 10); }

// "KEY N" の行の N (なければ -1)
static long long key_of(const char *text, const char *key) {
  for (const char *l = text; *l;) {
    char k[64];
    long long v;
    if (sscanf(l, "%63s %lld", k, &v) == 2 && !strcmp(k, key))
      return v;
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
  return -1;
}

static long long stat_of(const char *rel, const char *key) { return key_of(rd(at(M, rel)), key); }

static void judge(const char *what, int ok, const char *yes, long long v) {
  printf("%-44s %s\n", what, ok ? yes : "no");
  if (!ok) {
    printf("  (%lld)\n", v);
    bad++;
  }
}

static void range(const char *what, long long v, long long lo, long long hi) { judge(what, v >= lo && v <= hi, "in range", v); }

// 子: procs に入り、anon MiB の無名のページと shm MiB の tmpfs (T/NAME) のページに触る。触りおえたら知らせ (1 バイト)、
// 親の合図を待ってから外して終わる
struct kid {
  pid_t pid;
  int up, down;
};

static struct kid spawn(const char *procs, int anon, int shm) {
  int u[2], d[2];
  struct kid k = {-1, -1, -1};
  if (pipe(u) || pipe(d))
    return k;
  pid_t c = fork();
  if (c == 0) {
    close(u[0]);
    close(d[1]);
    char b[32];
    snprintf(b, sizeof b, "%d", getpid());
    if (strcmp(wr_at(at(M, procs), b), "ok"))
      _exit(9);
    char *p = NULL;
    if (anon) {
      p = mmap(NULL, anon * MB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
      if (p == MAP_FAILED)
        _exit(8);
      for (long long i = 0; i < anon * MB; i += 4096)
        p[i] = 1;
    }
    if (shm) {
      char f[300];
      snprintf(f, sizeof f, "%s/shm", T);
      int fd = open(f, O_CREAT | O_TRUNC | O_WRONLY, 0600);
      static char page[65536];
      memset(page, 7, sizeof page);
      for (int i = 0; fd >= 0 && i < shm * 16; i++)
        if (write(fd, page, sizeof page) != sizeof page)
          _exit(7);
      close(fd);
    }
    if (write(u[1], "t", 1) != 1)
      _exit(6);
    char x;
    if (read(d[0], &x, 1) != 1)
      _exit(5);
    if (p)
      munmap(p, anon * MB);
    _exit(0);
  }
  close(u[1]);
  close(d[0]);
  k.pid = c;
  k.up = u[0];
  k.down = d[1];
  return k;
}

// 子が触りおえたか: 1 (おえた)、0 (ms のあいだまだ)、-1 (終わった)
static int touched(struct kid *k, int ms) {
  struct pollfd p = {k->up, POLLIN, 0};
  if (poll(&p, 1, ms) <= 0)
    return 0;
  char x;
  return read(k->up, &x, 1) == 1 ? 1 : -1;
}

// 子を終わらせて、どう終わったか
static const char *finish(struct kid *k) {
  static char b[32];
  if (write(k->down, "g", 1) != 1) {
  }
  int st = 0;
  waitpid(k->pid, &st, 0);
  close(k->up);
  close(k->down);
  if (WIFSIGNALED(st))
    snprintf(b, sizeof b, "killed %d", WTERMSIG(st));
  else
    snprintf(b, sizeof b, "exit %d", WEXITSTATUS(st));
  return b;
}

static void sec_bind(void) {
  puts("== bind");
  printf("%-44s %s\n", "mount cgroup2", rc(mount("none", V2, "cgroup2", 0, 0)));
  show("cat cgroup.controllers", rd(at(V2, "cgroup.controllers")));
  proc_cgroups();
  printf("%-44s %s\n", "mount M memory", rc(mount("cgroup", M, "cgroup", 0, "memory")));
  learn_base();
  mountinfo();
  cg_self();
  proc_cgroups();
  show("cat cgroup.controllers", rd(at(V2, "cgroup.controllers")));
  printf("%-44s %s\n", "write cgroup.subtree_control +memory", wr_at(at(V2, "cgroup.subtree_control"), "+memory"));
  ls("");
}

static void sec_files(void) {
  puts("== files");
  mk("a");
  mk("a/b");
  ls("a/b");
  const char *names[] = {"limit_in_bytes", "soft_limit_in_bytes", "usage_in_bytes", "max_usage_in_bytes", "failcnt", "use_hierarchy",
                         "swappiness", "move_charge_at_immigrate", "oom_control", "memsw.limit_in_bytes", "memsw.usage_in_bytes",
                         "memsw.max_usage_in_bytes", "memsw.failcnt", "kmem.limit_in_bytes", "kmem.usage_in_bytes",
                         "kmem.max_usage_in_bytes", "kmem.failcnt", "kmem.tcp.limit_in_bytes", "kmem.tcp.usage_in_bytes",
                         "kmem.tcp.max_usage_in_bytes", "kmem.tcp.failcnt", "pressure_level", "force_empty"};
  for (int i = 0; i < (int)(sizeof names / sizeof *names); i++) {
    char rel[64];
    snprintf(rel, sizeof rel, "a/b/memory.%s", names[i]);
    cat(rel);
  }
  cat("a/b/cgroup.event_control");
  // stat: 名前の並び (数は charge で見る)
  char keys[2048] = "";
  const char *s = rd(at(M, "a/b/memory.stat"));
  for (const char *l = s; *l;) {
    char k[64];
    if (sscanf(l, "%63s", k) == 1) {
      strncat(keys, k, sizeof keys - strlen(keys) - 2);
      strcat(keys, " ");
    }
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
  show("keys a/b/memory.stat", keys);
  judge("a/b memory.stat rss", stat_of("a/b/memory.stat", "rss") == 0, "0", stat_of("a/b/memory.stat", "rss"));
  // 根: 上限は max、使っているものはある
  cat("memory.limit_in_bytes");
  cat("memory.memsw.limit_in_bytes");
  cat("memory.use_hierarchy");
  cat("memory.oom_control");
  judge("root usage_in_bytes", num("memory.usage_in_bytes") > 0, "> 0", num("memory.usage_in_bytes"));
  judge("root memsw.usage >= usage", num("memory.memsw.usage_in_bytes") >= num("memory.usage_in_bytes"), "yes", 0);
  judge("root swappiness = vm.swappiness", num("memory.swappiness") == strtoll(rd("/proc/sys/vm/swappiness"), NULL, 10), "same",
        num("memory.swappiness"));
}

static void sec_write(void) {
  puts("== write");
  wrcat("a/b/memory.limit_in_bytes", "1M", NULL);
  wrcat("a/b/memory.limit_in_bytes", "1000000", NULL);
  wrcat("a/b/memory.limit_in_bytes", "4096k", NULL);
  wrcat("a/b/memory.limit_in_bytes", " 2M", NULL);
  wrcat("a/b/memory.limit_in_bytes", "3M\n", "3M\\n");
  wrcat("a/b/memory.limit_in_bytes", "1G", NULL);
  wrcat("a/b/memory.limit_in_bytes", "abc", NULL);
  wrcat("a/b/memory.limit_in_bytes", "-2", NULL);
  wrcat("a/b/memory.limit_in_bytes", "", "(empty)");
  wrcat("a/b/memory.limit_in_bytes", "max", NULL);
  wrcat("a/b/memory.limit_in_bytes", "0", NULL);
  wrcat("a/b/memory.limit_in_bytes", "-1", NULL);
  wrcat("memory.limit_in_bytes", "1G", NULL);
  wrcat("memory.limit_in_bytes", "-1", NULL);
  // memsw は limit 以上、limit は memsw 以下
  wrcat("a/b/memory.memsw.limit_in_bytes", "1M", NULL);
  wrcat("a/b/memory.limit_in_bytes", "2M", NULL);
  wrcat("a/b/memory.memsw.limit_in_bytes", "4M", NULL);
  wrcat("a/b/memory.memsw.limit_in_bytes", "1M", NULL);
  wrcat("a/b/memory.limit_in_bytes", "8M", NULL);
  wrcat("a/b/memory.limit_in_bytes", "4M", NULL);
  wrcat("a/b/memory.memsw.limit_in_bytes", "4M", NULL);
  wrcat("a/b/memory.memsw.limit_in_bytes", "-1", NULL);
  wrcat("a/b/memory.limit_in_bytes", "-1", NULL);
  wrcat("memory.memsw.limit_in_bytes", "1G", NULL);
  // 書いても変わらないもの
  wrcat("a/b/memory.soft_limit_in_bytes", "1M", NULL);
  wrcat("a/b/memory.soft_limit_in_bytes", "abc", NULL);
  wrcat("a/b/memory.kmem.limit_in_bytes", "1M", NULL);
  wrcat("a/b/memory.kmem.limit_in_bytes", "abc", NULL);
  wrcat("a/b/memory.kmem.tcp.limit_in_bytes", "1M", NULL);
  wrcat("a/b/memory.kmem.tcp.limit_in_bytes", "-1", NULL);
  wrcat("a/b/memory.use_hierarchy", "1", NULL);
  wrcat("a/b/memory.use_hierarchy", "0", NULL);
  wrcat("a/b/memory.move_charge_at_immigrate", "0", NULL);
  wrcat("a/b/memory.move_charge_at_immigrate", "1", NULL);
  wrcat("a/b/memory.move_charge_at_immigrate", "3", NULL);
  // swappiness: 200 まで、子は親のもの、根は vm.swappiness
  wrcat("a/memory.swappiness", "30", NULL);
  wrcat("a/memory.swappiness", "200", NULL);
  wrcat("a/memory.swappiness", "201", NULL);
  wrcat("a/memory.swappiness", "-1", NULL);
  wrcat("a/memory.swappiness", "abc", NULL);
  wrcat("a/memory.swappiness", "30", NULL);
  mk("a/c");
  cat("a/c/memory.swappiness");
  cat("a/b/memory.swappiness");
  char vm[32];
  snprintf(vm, sizeof vm, "%lld", strtoll(rd("/proc/sys/vm/swappiness"), NULL, 10));
  wr("memory.swappiness", "33", NULL);
  show("cat /proc/sys/vm/swappiness", rd("/proc/sys/vm/swappiness"));
  wr("memory.swappiness", vm, "(back)");
  // oom_control: 0 か 1、子は親のもの、根は EINVAL
  wrcat("a/memory.oom_control", "1", NULL);
  mk("a/d");
  cat("a/d/memory.oom_control");
  wrcat("a/memory.oom_control", "2", NULL);
  wrcat("a/memory.oom_control", "0", NULL);
  wrcat("memory.oom_control", "1", NULL);
  wrcat("memory.oom_control", "0", NULL);
  rm("a/c");
  rm("a/d");
  // 読むだけ・書くだけ
  wr("a/b/memory.usage_in_bytes", "0", NULL);
  wr("a/b/memory.stat", "0", NULL);
  wr("a/b/memory.pressure_level", "0", NULL);
  wr("a/b/memory.force_empty", "0", NULL);
  wr("a/b/memory.force_empty", "", "(empty)");
  wr("memory.force_empty", "0", NULL);
  wr("a/b/memory.failcnt", "abc", NULL);
  wr("a/b/memory.max_usage_in_bytes", "abc", NULL);
  wr("a/b/memory.kmem.failcnt", "0", NULL);
  wr("a/b/cgroup.event_control", "abc", NULL);
}

static void sec_charge(void) {
  puts("== charge");
  printf("%-44s %s\n", "mount tmpfs", rc(mount("tmpfs", T, "tmpfs", 0, 0)));
  long long a0 = num("a/memory.usage_in_bytes");
  struct kid k = spawn("a/b/cgroup.procs", 8, 2);
  printf("%-44s %d\n", "child touched 8M anon and 2M tmpfs", touched(&k, 20000));
  long long u = num("a/b/memory.usage_in_bytes");
  range("a/b usage (MiB)", u / MB, 10, 13);
  range("a usage - a/b usage (KiB)", (num("a/memory.usage_in_bytes") - a0 - u) / 1024, -1024, 1024);
  range("a/b stat rss (MiB)", stat_of("a/b/memory.stat", "rss") / MB, 8, 9);
  range("a/b stat cache (KiB)", stat_of("a/b/memory.stat", "cache") / 1024, 2048, 2048 + 512);
  range("a/b stat shmem (KiB)", stat_of("a/b/memory.stat", "shmem") / 1024, 2048, 2048 + 512);
  range("a/b stat total_rss - rss", stat_of("a/b/memory.stat", "total_rss") - stat_of("a/b/memory.stat", "rss"), 0, 0);
  range("a stat total_rss - a/b rss (KiB)", (stat_of("a/memory.stat", "total_rss") - stat_of("a/b/memory.stat", "rss")) / 1024, 0, 256);
  range("a stat rss (local)", stat_of("a/memory.stat", "rss") / 1024, 0, 256);
  // (大きなページと、まわりのまとめての写しで、フォルトはページの数よりずっと少ない)
  range("a/b stat pgfault", stat_of("a/b/memory.stat", "pgfault"), 4, 1000000);
  range("a/b stat pgpgin", stat_of("a/b/memory.stat", "pgpgin"), 2560, 1000000);
  range("a/b stat active_anon + inactive_anon (MiB)",
        (stat_of("a/b/memory.stat", "active_anon") + stat_of("a/b/memory.stat", "inactive_anon")) / MB, 10, 11);
  judge("a/b memsw.usage = usage", num("a/b/memory.memsw.usage_in_bytes") == num("a/b/memory.usage_in_bytes"), "same",
        num("a/b/memory.memsw.usage_in_bytes") - num("a/b/memory.usage_in_bytes"));
  range("a/b kmem.usage (KiB)", num("a/b/memory.kmem.usage_in_bytes") / 1024, 4, 1024);
  printf("%-44s %s\n", "child", finish(&k));
  settle();
  long long mx = num("a/b/memory.max_usage_in_bytes");
  range("a/b max_usage (MiB)", mx / MB, 10, 13);
  range("a/b usage after exit (MiB, tmpfs stays)", num("a/b/memory.usage_in_bytes") / MB, 2, 3);
  char f[300];
  snprintf(f, sizeof f, "%s/shm", T);
  unlink(f);
  settle();
  range("a/b usage after unlink (KiB)", num("a/b/memory.usage_in_bytes") / 1024, 0, 512);
  judge("a/b max_usage kept", num("a/b/memory.max_usage_in_bytes") == mx, "same", num("a/b/memory.max_usage_in_bytes") - mx);
  wr("a/b/memory.max_usage_in_bytes", "0", NULL);
  judge("a/b max_usage = usage", num("a/b/memory.max_usage_in_bytes") == num("a/b/memory.usage_in_bytes"), "same",
        num("a/b/memory.max_usage_in_bytes") - num("a/b/memory.usage_in_bytes"));
  cat("a/b/memory.failcnt");
}

static void sec_limit(void) {
  puts("== limit");
  // 無名のページをスワップへ追い出さない (Linux の get_scan_count: cgroup の回収で swappiness が 0 なら SCAN_FILE)
  wrcat("a/memory.swappiness", "0", NULL);
  wrcat("a/b/memory.swappiness", "0", NULL);
  // 上限をこえる: 回収できず、OOM で殺される
  wrcat("a/b/memory.limit_in_bytes", "4M", NULL);
  struct kid k = spawn("a/b/cgroup.procs", 8, 0);
  printf("%-44s %d\n", "child touched 8M anon (limit 4M)", touched(&k, 20000));
  printf("%-44s %s\n", "child", finish(&k));
  judge("a/b failcnt", num("a/b/memory.failcnt") > 0, "> 0", num("a/b/memory.failcnt"));
  cat("a/b/memory.memsw.failcnt");
  long long kills = stat_of("a/b/memory.oom_control", "oom_kill");
  show("a/b oom_control", rd(at(M, "a/b/memory.oom_control")));
  // aios は、ページ表やカーネルのもののページを上限を見ずに足すので、1 枚か 2 枚こえることがある
  range("a/b max_usage (KiB)", num("a/b/memory.max_usage_in_bytes") / 1024, 3072, 4096 + 16);
  wr("a/b/memory.failcnt", "0", NULL);
  cat("a/b/memory.failcnt");
  // memsw の上限が先に当たる
  wrcat("a/b/memory.memsw.limit_in_bytes", "4M", NULL);
  k = spawn("a/b/cgroup.procs", 8, 0);
  printf("%-44s %d\n", "child touched 8M anon (memsw 4M)", touched(&k, 20000));
  printf("%-44s %s\n", "child", finish(&k));
  judge("a/b memsw.failcnt", num("a/b/memory.memsw.failcnt") > 0, "> 0", num("a/b/memory.memsw.failcnt"));
  cat("a/b/memory.failcnt");
  judge("a/b oom_kill + 1", stat_of("a/b/memory.oom_control", "oom_kill") == kills + 1, "yes", stat_of("a/b/memory.oom_control", "oom_kill"));
  wr("a/b/memory.memsw.failcnt", "0", NULL);
  cat("a/b/memory.memsw.failcnt");
  wrcat("a/b/memory.memsw.limit_in_bytes", "-1", NULL);
  // 使っているより小さな上限: 回収できなければ EBUSY
  k = spawn("a/b/cgroup.procs", 2, 0);
  printf("%-44s %d\n", "child touched 2M anon", touched(&k, 20000));
  wrcat("a/b/memory.limit_in_bytes", "1M", NULL);
  wrcat("a/b/memory.limit_in_bytes", "4M", NULL);
  printf("%-44s %s\n", "child", finish(&k));
  // oom_kill_disable: 殺さずに待たせ、上限を上げるとつづく
  wrcat("a/b/memory.oom_control", "1", NULL);
  k = spawn("a/b/cgroup.procs", 8, 0);
  printf("%-44s %d\n", "child touched 8M anon (oom_kill_disable)", touched(&k, 1500));
  show("a/b oom_control (waiting)", rd(at(M, "a/b/memory.oom_control")));
  judge("child alive", waitpid(k.pid, NULL, WNOHANG) == 0, "yes", 0);
  wrcat("a/b/memory.limit_in_bytes", "16M", NULL);
  printf("%-44s %d\n", "child touched after raise", touched(&k, 20000));
  show("a/b oom_control", rd(at(M, "a/b/memory.oom_control")));
  printf("%-44s %s\n", "child", finish(&k));
  wrcat("a/b/memory.oom_control", "0", NULL);
  wrcat("a/b/memory.limit_in_bytes", "-1", NULL);
}

static void sec_stat(void) {
  puts("== stat");
  wrcat("a/memory.limit_in_bytes", "16M", NULL);
  judge("a/b hierarchical_memory_limit", stat_of("a/b/memory.stat", "hierarchical_memory_limit") == 16 * MB, "16M",
        stat_of("a/b/memory.stat", "hierarchical_memory_limit"));
  judge("a/b hierarchical_memsw_limit", stat_of("a/b/memory.stat", "hierarchical_memsw_limit") == MAXB, "max",
        stat_of("a/b/memory.stat", "hierarchical_memsw_limit"));
  wrcat("a/b/memory.limit_in_bytes", "8M", NULL);
  wrcat("a/b/memory.memsw.limit_in_bytes", "12M", NULL);
  wrcat("a/memory.memsw.limit_in_bytes", "20M", NULL);
  judge("a/b hierarchical_memory_limit", stat_of("a/b/memory.stat", "hierarchical_memory_limit") == 8 * MB, "8M",
        stat_of("a/b/memory.stat", "hierarchical_memory_limit"));
  judge("a/b hierarchical_memsw_limit", stat_of("a/b/memory.stat", "hierarchical_memsw_limit") == 12 * MB, "12M",
        stat_of("a/b/memory.stat", "hierarchical_memsw_limit"));
  judge("a hierarchical_memsw_limit", stat_of("a/memory.stat", "hierarchical_memsw_limit") == 20 * MB, "20M",
        stat_of("a/memory.stat", "hierarchical_memsw_limit"));
  judge("root hierarchical_memory_limit", stat_of("memory.stat", "hierarchical_memory_limit") == MAXB, "max",
        stat_of("memory.stat", "hierarchical_memory_limit"));
  // 親の上限に当たる (子の failcnt は数えず、親のものを)
  wr("a/memory.failcnt", "0", NULL);
  wrcat("a/b/memory.memsw.limit_in_bytes", "-1", NULL);
  wrcat("a/b/memory.limit_in_bytes", "-1", NULL);
  wrcat("a/memory.memsw.limit_in_bytes", "-1", NULL);
  wrcat("a/memory.limit_in_bytes", "4M", NULL);
  struct kid k = spawn("a/b/cgroup.procs", 8, 0);
  printf("%-44s %d\n", "child touched 8M anon (a limit 4M)", touched(&k, 20000));
  printf("%-44s %s\n", "child", finish(&k));
  judge("a failcnt", num("a/memory.failcnt") > 0, "> 0", num("a/memory.failcnt"));
  wr("a/b/memory.failcnt", "0", NULL);
  wrcat("a/memory.limit_in_bytes", "-1", NULL);
  // force_empty: 中にタスクがいなければ、tmpfs でないページを返す
  wr("a/b/memory.force_empty", "0", NULL);
  range("a/b usage after force_empty (KiB)", num("a/b/memory.usage_in_bytes") / 1024, 0, 512);
}

static void sec_end(void) {
  puts("== end");
  rm("a");
  rm("a/b");
  rm("a");
  // 消した cgroup がなくなるのを待つ (Linux は css をあとで RCU とワークキューから放すので、すぐには数が減らない。
  // 残っているうちに外すと、木も残る)
  long n = -1;
  for (int i = 0; i < 100 && (n = cgroups_num()) != 1; i++)
    usleep(100000);
  printf("%-44s %ld\n", "/proc/cgroups memory num (after rmdir)", n);
  printf("%-44s %s\n", "umount tmpfs", rc(umount2(T, 0)));
  printf("%-44s %s\n", "umount", rc(umount2(M, 0)));
  settle();
  proc_cgroups();
  show("cat cgroup.controllers", rd(at(V2, "cgroup.controllers")));
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  // OOM で殺された子へ合図を書いても、こちらが SIGPIPE で終わらないように
  signal(SIGPIPE, SIG_IGN);
  mkdir(M, 0755);
  mkdir(V2, 0755);
  mkdir(T, 0755);
  sec_bind();
  sec_files();
  sec_write();
  sec_charge();
  sec_limit();
  sec_stat();
  sec_end();
  umount2(V2, 0);
  printf("cg1mem: %d bad\n", bad);
  return bad != 0;
}
