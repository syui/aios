// cgroup v1 の名前つきの木 (controller のない v1 の階層: mount -t cgroup -o none,name=NAME。systemd の name=systemd や
// 古いコンテナの道具が使う) が Linux と同じか (Linux の kernel/cgroup/cgroup-v1.c):
//   opts      オプションのまちがい (none だけ、name の字、長さ、二度、知らない言葉、none なしの新しい名前) は EINVAL
//   mount     statfs の型、mountinfo (rw,name=NAME)、根のファイルの名前と許可と中身、/proc/PID/cgroup の行
//   mkdir     子の cgroup (ファイル 4 つ)、tasks と cgroup.procs に書いて移す (0 は自分、ないものは ESRCH、字は EINVAL)、
//             fork の子は同じ cgroup、rmdir は中にタスクか子がいれば EBUSY
//   files     notify_on_release、cgroup.clone_children、release_agent (mountinfo にも出る)
//   again     同じ名前をもう一度かぶせると同じ木、none で同じ名前なら同じ木、二つめの木は /proc/PID/cgroup の上に
//   perm      ふつうの人 (nobody) は書けない
//   umount    子の cgroup があれば外しても木は残り (名前だけでかぶせなおせる)、なければ消える。同じところに同じ木を
//             もう一度かぶせると EBUSY
// root で動かす (test/ldiff.sh --root cgroup1)。木の番号ははじめの木からの差で出す (Linux は idr_alloc_cyclic なので、
// 同じ VM でくりかえすと番号は進む)。終わりの番号は思ったものでなかった数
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
#include <unistd.h>

static const char *M = "/tmp/cg1a", *M2 = "/tmp/cg1b", *M3 = "/tmp/cg1c";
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

// pid の並び (cgroup.procs と tasks) に p があるか、いくつあるか
static void has(const char *m, const char *rel, pid_t p, const char *who) {
  const char *s = rd(at(m, rel));
  if (*s == '<') {
    printf("%-44s %s\n", rel, s);
    return;
  }
  int n = 0, found = 0, sorted = 1;
  long last = -1;
  for (const char *l = s; *l;) {
    long v = atol(l);
    n++;
    found |= v == p;
    sorted &= v > last;
    last = v;
    l = strchr(l, '\n');
    if (!l)
      break;
    l++;
  }
  char w[160];
  snprintf(w, sizeof w, "%s has %s", rel, who);
  printf("%-44s %s%s%s\n", w, found ? "yes" : "no", n ? "" : " (empty)", sorted ? "" : " (unsorted)");
}

// /proc/PID/cgroup の v1 の行 (0:: はのぞく)。木の番号は、はじめに見た name=t1 の木からの差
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
      if (base < 0 && rest && strstr(rest, "name=t1:"))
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

static void mnt(const char *m, const char *opts) {
  char w[160];
  snprintf(w, sizeof w, "mount %s", opts);
  printf("%-44s %s\n", w, rc(mount("cgroup", m, "cgroup", 0, opts)));
}

static void umnt(const char *m) {
  char w[160];
  snprintf(w, sizeof w, "umount %s", m);
  printf("%-44s %s\n", w, rc(umount2(m, 0)));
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

static void sec_opts(void) {
  puts("== opts");
  mnt(M, "none");
  mnt(M, "none,name=a/b");
  mnt(M, "none,name=");
  mnt(M, "none,name=0123456789012345678901234567890123456789012345678901234567890123");
  mnt(M, "none,name=t1,name=t2");
  mnt(M, "none,name=t1,bogus");
  mnt(M, "name=t1");
}

static void sec_mount(void) {
  puts("== mount");
  mnt(M, "none,name=t1");
  struct statfs sf;
  if (statfs(M, &sf) == 0)
    printf("%-44s %#lx\n", "statfs type", (unsigned long)sf.f_type);
  mountinfo(M);
  cg_of("self cgroup", 0);
  ls(M, "");
  cat(M, "notify_on_release");
  cat(M, "cgroup.clone_children");
  cat(M, "cgroup.sane_behavior");
  cat(M, "release_agent");
  has(M, "cgroup.procs", getpid(), "self");
  has(M, "tasks", getpid(), "self");
  has(M, "cgroup.procs", 1, "init");
}

static void sec_mkdir(void) {
  puts("== mkdir");
  mk(M, "a");
  mk(M, "a");
  mk(M, "a/b");
  ls(M, "a");
  cat(M, "a/notify_on_release");
  has(M, "a/cgroup.procs", getpid(), "self");
  pid_t c = sleeper();
  wrpid(M, "a/cgroup.procs", c, "<child>");
  has(M, "a/cgroup.procs", c, "child");
  has(M, "a/tasks", c, "child");
  has(M, "cgroup.procs", c, "child");
  cg_of("child cgroup", c);
  // 子の子は同じ cgroup に (fork)
  int pp[2], go[2];
  if (pipe(pp) || pipe(go))
    return;
  pid_t c2 = fork();
  if (c2 == 0) {
    char x;
    if (read(go[0], &x, 1) != 1)
      _exit(1);
    pid_t g = fork();
    if (g == 0) {
      for (;;)
        pause();
    }
    if (write(pp[1], &g, sizeof g) != sizeof g)
      _exit(1);
    waitpid(g, NULL, 0);
    _exit(0);
  }
  wrpid(M, "a/b/tasks", c2, "<child2>");
  if (write(go[1], "g", 1) != 1)
    return;
  pid_t g;
  if (read(pp[0], &g, sizeof g) != sizeof g)
    g = 0;
  cg_of("grandchild cgroup", g);
  has(M, "a/b/cgroup.procs", g, "grandchild");
  wr(M, "a/cgroup.procs", "999999", NULL);
  wr(M, "a/cgroup.procs", "abc", NULL);
  wr(M, "a/cgroup.procs", "-1", NULL);
  rm(M, "a");
  rm(M, "a/b");
  // g は c2 の子なので c2 が待つ (init にまかせるとゾンビが a/b を持ったままになり、木が消えない)
  kill(g, SIGKILL);
  waitpid(c2, NULL, 0);
  has(M, "a/b/tasks", c2, "child2");
  rm(M, "a/b");
  rm(M, "a/notify_on_release");
  // 0 は自分
  pid_t s = fork();
  if (s == 0) {
    printf("%-44s %s\n", "child: write a/cgroup.procs 0", wr_at(at(M, "a/cgroup.procs"), "0"));
    cg_of("child: self cgroup", 0);
    printf("%-44s %s\n", "child: write cgroup.procs 0", wr_at(at(M, "cgroup.procs"), "0"));
    cg_of("child: self cgroup", 0);
    _exit(0);
  }
  waitpid(s, NULL, 0);
  reap(c);
  has(M, "a/tasks", c, "child");
  close(pp[0]);
  close(pp[1]);
  close(go[0]);
  close(go[1]);
}

static void sec_files(void) {
  puts("== files");
  wr(M, "a/notify_on_release", "1", NULL);
  cat(M, "a/notify_on_release");
  wr(M, "a/notify_on_release", "abc", NULL);
  wr(M, "a/notify_on_release", "0", NULL);
  cat(M, "a/notify_on_release");
  wr(M, "cgroup.clone_children", "1", NULL);
  cat(M, "cgroup.clone_children");
  mk(M, "c");
  cat(M, "c/cgroup.clone_children");
  rm(M, "c");
  wr(M, "cgroup.clone_children", "0", NULL);
  wr(M, "release_agent", "/bin/true", NULL);
  cat(M, "release_agent");
  mountinfo(M);
  wr(M, "release_agent", "", NULL);
  cat(M, "release_agent");
  wr(M, "release_agent", "\n", "\\n");
  cat(M, "release_agent");
  mountinfo(M);
  wr(M, "cgroup.sane_behavior", "1", NULL);
}

// Linux は rmdir した cgroup と外した木をうしろで (RCU と workqueue で) 消すので、すぐに外すと子がまだいるとみなされて
// 木が残る。rmdir のあとは少し待ってから外し、外したあとは /proc/self/cgroup から name の行が消えるまで (2 秒まで) 待つ
static void settle(void) { usleep(300000); }

static void gone(const char *name) {
  char key[64];
  snprintf(key, sizeof key, ":name=%s:", name);
  for (int i = 0; i < 200 && strstr(rd("/proc/self/cgroup"), key); i++)
    usleep(10000);
}

static void sec_again(void) {
  puts("== again");
  mnt(M2, "name=t1");
  ls(M2, "");
  mnt(M3, "none,name=t1");
  ls(M3, "a");
  umnt(M3);
  mnt(M3, "none,name=t2");
  mountinfo(M3);
  cg_of("self cgroup", 0);
  pid_t c = sleeper();
  mk(M3, "x");
  wrpid(M3, "x/tasks", c, "<child>");
  wrpid(M, "a/tasks", c, "<child>");
  cg_of("child cgroup", c);
  reap(c);
  rm(M3, "x");
  settle();
  umnt(M3);
  gone("t2");
  cg_of("self cgroup (t2 gone)", 0);
}

static void sec_perm(void) {
  puts("== perm");
  pid_t c = sleeper();
  pid_t n = fork();
  if (n == 0) {
    if (setgid(65534) || setuid(65534))
      _exit(9);
    char b[32];
    snprintf(b, sizeof b, "%d", c);
    printf("%-44s %s\n", "nobody: write a/cgroup.procs", wr_at(at(M, "a/cgroup.procs"), b));
    printf("%-44s %s\n", "nobody: mkdir n", rc(mkdir(at(M, "n"), 0755)));
    _exit(0);
  }
  waitpid(n, NULL, 0);
  reap(c);
}

static void sec_umount(void) {
  puts("== umount");
  umnt(M2);
  umnt(M);
  cg_of("self cgroup (a left)", 0);
  mnt(M, "name=t1");
  ls(M, "");
  rm(M, "a");
  settle();
  umnt(M);
  gone("t1");
  cg_of("self cgroup (t1 gone)", 0);
  mnt(M, "name=t1");
  mnt(M, "none,name=t1");
  mnt(M, "none,name=t1");
  umnt(M);
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  if (geteuid() != 0) {
    printf("cgroup1: needs root\n");
    return 1;
  }
  mkdir(M, 0755);
  mkdir(M2, 0755);
  mkdir(M3, 0755);
  sec_opts();
  sec_mount();
  sec_mkdir();
  sec_files();
  sec_again();
  sec_perm();
  sec_umount();
  rmdir(M);
  rmdir(M2);
  rmdir(M3);
  printf("cgroup1: %d bad\n", bad);
  return bad;
}
