// cgroup v1 の cgroup.event_control (Linux の mm/memcontrol-v1.c の memcg_write_event_control: eventfd で知らせる) が
// Linux と同じか:
//   parse      "EFD CFD ARGS" の形 (ちがえば EINVAL)、開いていない fd (EBADF)、eventfd でない (EINVAL)、cgroup v1 の
//              ファイルでない・知らせのない名前・ほかの cgroup のもの (EINVAL)、ARGS (しきい値の数、pressure_level の
//              level と mode)。しらべる順も
//   threshold  memory.usage_in_bytes と memory.memsw.usage_in_bytes のしきい値: 上へも下へも、こえたときに 1 つ (祖先の
//              ものも)。同じ eventfd を 2 度なら 2 つ。もうこえているときに足したものは、下へこえるときに
//   oom        memory.oom_control: OOM になった入れものとその子孫に知らせる (親には知らせない)。oom_kill_disable で
//              待っているあいだに足すと、すぐ知らせる。OOM で殺すときも知らせる
//   pressure   memory.pressure_level: ファイルのページを捨てて回収したら low。祖先へは hierarchy のものだけ (default
//              は子のものが知らせたら知らせない、local は知らせない)。子に知らせるものがなければ祖先の default にも
//   rmdir      消した cgroup の知らせは、みな 1 つ知らせて消える
//   root       根のしきい値 (根の usage はシステムぜんたいのファイルと無名のページ): 根の子が触ると上へこえて知らせる。
//              外しても知らせず (Linux は根のページを返すときにはしきい値を見ない)、次に根で触ったときに下へを知らせる
// root で動かす (test/ldiff.sh --root cg1evt @home: ファイルのページは ext4 の上に)。上限のところは swappiness を 0 に
// (aios の VM にはスワップがある。手本の Linux にはない)。知らせの数は、いくつ来てもよいところは some / none で。
// 終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *M = "/tmp/cg1evt", *V2 = "/tmp/cg1evtv2";
static char data[300];
static int bad;
static const long long MB = 1024 * 1024;

static const char *en(int e) {
  switch (e) {
  case 0: return "ok";
  case EPERM: return "EPERM";
  case ENOENT: return "ENOENT";
  case EACCES: return "EACCES";
  case EBUSY: return "EBUSY";
  case EINVAL: return "EINVAL";
  case EBADF: return "EBADF";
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
  char w[160];
  snprintf(w, sizeof w, "write %s %s", rel, s);
  printf("%-52s %s\n", w, wr_at(at(M, rel), s));
}

static void mk(const char *rel) {
  char w[160];
  snprintf(w, sizeof w, "mkdir %s", rel);
  printf("%-52s %s\n", w, rc(mkdir(at(M, rel), 0755)));
}

static void rm(const char *rel) {
  char w[160];
  snprintf(w, sizeof w, "rmdir %s", rel);
  printf("%-52s %s\n", w, rc(rmdir(at(M, rel))));
}

static void settle(void) { usleep(300000); }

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

// M/rel を読むために開く (しくじれば終わり)
static int op(const char *rel) {
  int fd = open(at(M, rel), O_RDONLY | O_CLOEXEC);
  if (fd < 0) {
    printf("open %s: %s\n", rel, en(errno));
    exit(1);
  }
  return fd;
}

static int efd_new(void) {
  int e = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
  if (e < 0) {
    printf("eventfd: %s\n", en(errno));
    exit(1);
  }
  return e;
}

// rel の cgroup.event_control に s を書く (label で出す)
static const char *regs(const char *rel, const char *label, const char *s) {
  char p[300], w[160];
  snprintf(p, sizeof p, "%s/cgroup.event_control", at(M, rel));
  const char *r = wr_at(p, s);
  snprintf(w, sizeof w, "event_control %s %s", *rel ? rel : ".", label);
  printf("%-52s %s\n", w, r);
  return r;
}

// "e c args" (args がなければ "e c")
static const char *reg(const char *rel, const char *label, int e, int c, const char *args) {
  char s[128];
  if (args)
    snprintf(s, sizeof s, "%d %d %s", e, c, args);
  else
    snprintf(s, sizeof s, "%d %d", e, c);
  return regs(rel, label, s);
}

// eventfd の数を読んで 0 に (来ていなければ 0)
static long long take(int e) {
  uint64_t v;
  return read(e, &v, 8) == 8 ? (long long)v : 0;
}

// ms まで来るのを待ってから (Linux は rmdir や pressure の知らせを workqueue で)、少しおいて読む
static long long wait_take(int e, int ms) {
  struct pollfd p = {e, POLLIN, 0};
  if (poll(&p, 1, ms) > 0)
    usleep(100000);
  return take(e);
}

static void count(const char *what, long long v, long long want) {
  printf("%-52s %lld\n", what, v);
  if (v != want)
    bad++;
}

// 1 つより多く来てもよいもの
static void some(const char *what, long long v, int want) {
  printf("%-52s %s\n", what, v > 0 ? "some" : "none");
  if ((v > 0) != want)
    bad++;
}

// ---- 子 ----

// 子: procs に入り、親の合図ごとにして 1 バイト答える。'a' N: N MiB の無名のページに触る、'f': それを外す、
// 'r': data のファイルを読みきる、'q': 終わる
struct kid {
  pid_t pid;
  int up, down;
};

static struct kid spawn(const char *procs) {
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
    long long len = 0;
    for (;;) {
      char cmd[2];
      if (read(d[0], cmd, 2) != 2 || cmd[0] == 'q')
        _exit(0);
      if (cmd[0] == 'a') {
        len = cmd[1] * MB;
        p = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED)
          _exit(8);
        for (long long i = 0; i < len; i += 4096)
          p[i] = 1;
      } else if (cmd[0] == 'f') {
        munmap(p, len);
        p = NULL;
      } else if (cmd[0] == 'r') {
        static char buf[65536];
        int fd = open(data, O_RDONLY);
        if (fd < 0)
          _exit(7);
        while (read(fd, buf, sizeof buf) > 0) {
        }
        close(fd);
      }
      if (write(u[1], "t", 1) != 1)
        _exit(6);
    }
  }
  close(u[1]);
  close(d[0]);
  k.pid = c;
  k.up = u[0];
  k.down = d[1];
  return k;
}

static void send(struct kid *k, char c, int n) {
  char cmd[2] = {c, (char)n};
  if (write(k->down, cmd, 2) != 2) {
  }
}

// 子の答え: 1 (した)、0 (ms のあいだまだ)、-1 (終わった)
static int reply(struct kid *k, int ms) {
  struct pollfd p = {k->up, POLLIN, 0};
  if (poll(&p, 1, ms) <= 0)
    return 0;
  char x;
  return read(k->up, &x, 1) == 1 ? 1 : -1;
}

static const char *said(int r) { return r > 0 ? "done" : r == 0 ? "waiting" : "gone"; }

static void ask(struct kid *k, const char *what, char c, int n) {
  send(k, c, n);
  printf("%-52s %s\n", what, said(reply(k, 20000)));
}

// 子を終わらせて、どう終わったか
static const char *finish(struct kid *k) {
  static char b[32];
  send(k, 'q', 0);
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

// ---- しらべるところ ----

static void sec_parse(void) {
  puts("== parse");
  mk("a");
  int e = efd_new(), c = op("a/memory.usage_in_bytes"), sw = op("a/memory.memsw.usage_in_bytes"), oom = op("a/memory.oom_control"),
      pr = op("a/memory.pressure_level"), lim = op("a/memory.limit_in_bytes"), ctl = op("a/cgroup.event_control"),
      dir = open(at(M, "a"), O_RDONLY | O_DIRECTORY | O_CLOEXEC), null = open("/dev/null", O_RDONLY | O_CLOEXEC),
      v2 = open(at(V2, "cgroup.procs"), O_RDONLY | O_CLOEXEC), root = op("memory.usage_in_bytes"), rooom = op("memory.oom_control");
  mk("a/b");
  int cb = op("a/b/memory.usage_in_bytes");
  char s[128];
  regs("a", "(newline)", "\n");
  regs("a", "x", "x");
  snprintf(s, sizeof s, "%d", e);
  regs("a", "E", s);
  snprintf(s, sizeof s, "%d\t%d", e, c);
  regs("a", "E<tab>C", s);
  snprintf(s, sizeof s, "%d %dx", e, c);
  regs("a", "E Cx", s);
  snprintf(s, sizeof s, "+%d %d", e, c);
  regs("a", "+E C", s);
  snprintf(s, sizeof s, "0x%d %d", e, c);
  regs("a", "0xE C", s);
  regs("a", "-1 C", "-1 1");
  snprintf(s, sizeof s, "999 %d", c);
  regs("a", "999 C (no fd)", s);
  regs("a", "999 999", "999 999");
  snprintf(s, sizeof s, "%d 999", e);
  regs("a", "E 999", s);
  reg("a", "NULL C (not eventfd)", null, c, NULL);
  snprintf(s, sizeof s, "%d 999", null);
  regs("a", "NULL 999", s);
  reg("a", "E NULL (not cgroup)", e, null, NULL);
  reg("a", "E DIR", e, dir, NULL);
  reg("a", "E V2 (cgroup2 file)", e, v2, NULL);
  reg("a", "E LIMIT (no events)", e, lim, NULL);
  reg("a", "E CTL", e, ctl, NULL);
  reg("a", "E B_USAGE (other cgroup)", e, cb, NULL);
  reg("a", "E ROOT_USAGE (other cgroup)", e, root, NULL);
  reg("", "E ROOT_USAGE -1", e, root, "-1");
  reg("", "E ROOT_OOM", e, rooom, NULL);
  // しきい値
  reg("a", "E C", e, c, NULL);
  snprintf(s, sizeof s, "%d %d\n", e, c);
  regs("a", "E C<newline>", s);
  reg("a", "E C 4M", e, c, "4M");
  reg("a", "E C 4194304", e, c, "4194304");
  reg("a", "E C 0x100000", e, c, "0x100000");
  reg("a", "E C 1G", e, c, "1G");
  reg("a", "E C -1", e, c, "-1");
  reg("a", "E C max", e, c, "max");
  reg("a", "E C abc", e, c, "abc");
  reg("a", "E C 4M extra", e, c, "4M extra");
  reg("a", "E C 4M<space>", e, c, "4M ");
  reg("a", "E C <space>4M", e, c, " 4M");
  reg("a", "E C -2", e, c, "-2");
  snprintf(s, sizeof s, "  %d %d 1M  \n", e, c);
  regs("a", "<spaces>E C 1M<spaces>", s);
  reg("a", "E SW 4M", e, sw, "4M");
  reg("a", "E SW abc", e, sw, "abc");
  // OOM (ARGS は見ない)
  reg("a", "E OOM", e, oom, NULL);
  reg("a", "E OOM junk", e, oom, "junk");
  // pressure_level
  reg("a", "E PR", e, pr, NULL);
  const char *lv[] = {"low", "medium", "critical", "low,default", "low,hierarchy", "medium,local", "critical,hierarchy,local",
                      "critical,hierarchy,junk", "high", "LOW", "low,", "low,x", "low,hierarchyx", ",low", " low", "low "};
  for (int i = 0; i < (int)(sizeof lv / sizeof *lv); i++) {
    char l[64];
    snprintf(l, sizeof l, "E PR '%s'", lv[i]);
    reg("a", l, e, pr, lv[i]);
  }
  // 足しただけでは知らせない (a の usage は 0)
  count("E signals", wait_take(e, 300), 0);
  close(e);
  close(c);
  close(sw);
  close(oom);
  close(pr);
  close(lim);
  close(ctl);
  close(dir);
  close(null);
  close(v2);
  close(root);
  close(rooom);
  close(cb);
}

static void sec_threshold(void) {
  puts("== threshold");
  int ub = op("a/b/memory.usage_in_bytes"), wb = op("a/b/memory.memsw.usage_in_bytes"), ua = op("a/memory.usage_in_bytes");
  int e0 = efd_new(), e1 = efd_new(), e2 = efd_new(), e3 = efd_new(), e4 = efd_new(), e5 = efd_new(), e6 = efd_new();
  reg("a/b", "E0 usage 0", e0, ub, "0");
  reg("a/b", "E1 usage 4M", e1, ub, "4M");
  reg("a/b", "E2 usage 64M", e2, ub, "64M");
  reg("a/b", "E3 memsw 4M", e3, wb, "4M");
  reg("a", "E4 a usage 5M", e4, ua, "5M");
  reg("a", "E5 a usage 3M", e5, ua, "3M");
  reg("a", "E5 a usage 3M (again)", e5, ua, "3M");
  struct kid k = spawn("a/b/cgroup.procs");
  ask(&k, "a/b: touch 12 MiB", 'a', 12);
  count("E0 usage 0", take(e0), 0);
  count("E1 usage 4M", take(e1), 1);
  count("E2 usage 64M", take(e2), 0);
  count("E3 memsw 4M", take(e3), 1);
  count("E4 a usage 5M", take(e4), 1);
  count("E5 a usage 3M (x2)", take(e5), 2);
  // もうこえている: 下へこえたときに
  reg("a/b", "E6 usage 8M (above)", e6, ub, "8M");
  count("E6 usage 8M", wait_take(e6, 300), 0);
  ask(&k, "a/b: unmap 12 MiB", 'f', 0);
  count("E0 usage 0", take(e0), 0);
  count("E1 usage 4M", take(e1), 1);
  count("E2 usage 64M", take(e2), 0);
  count("E3 memsw 4M", take(e3), 1);
  count("E4 a usage 5M", take(e4), 1);
  count("E5 a usage 3M (x2)", take(e5), 2);
  count("E6 usage 8M", take(e6), 1);
  printf("%-52s %s\n", "a/b child", finish(&k));
  settle();
  long long all = take(e0) + take(e1) + take(e2) + take(e3) + take(e4) + take(e5) + take(e6);
  count("signals after exit", all, 0);
  int fds[] = {ub, wb, ua, e0, e1, e2, e3, e4, e5, e6};
  for (int i = 0; i < (int)(sizeof fds / sizeof *fds); i++)
    close(fds[i]);
}

// a/c の under_oom が want になるまで (5 秒まで) 待つ
static long long under_oom(long long want) {
  long long v = -1;
  for (int i = 0; i < 50; i++) {
    v = key_of(rd(at(M, "a/c/memory.oom_control")), "under_oom");
    if (v == want)
      break;
    usleep(100000);
  }
  return v;
}

static void sec_oom(void) {
  puts("== oom");
  mk("a/c");
  wr("a/c/memory.swappiness", "0");
  mk("a/c/d");
  wr("a/c/memory.limit_in_bytes", "8M");
  wr("a/c/memory.oom_control", "1");
  int oc = op("a/c/memory.oom_control"), od = op("a/c/d/memory.oom_control"), oa = op("a/memory.oom_control");
  int o1 = efd_new(), o2 = efd_new(), o3 = efd_new(), o4 = efd_new(), o5 = efd_new(), o6 = efd_new();
  reg("a/c", "O1 oom", o1, oc, NULL);
  reg("a", "O2 a oom", o2, oa, NULL);
  reg("a/c/d", "O3 d oom", o3, od, NULL);
  struct kid k = spawn("a/c/cgroup.procs");
  send(&k, 'a', 16);
  count("a/c under_oom", under_oom(1), 1);
  some("O1 oom", wait_take(o1, 1000), 1);
  count("O2 a oom (parent)", take(o2), 0);
  some("O3 d oom (child)", wait_take(o3, 1000), 1);
  // 待っているあいだに足したものは、すぐ知らせる
  reg("a/c", "O4 oom (under oom)", o4, oc, NULL);
  count("O4 oom", wait_take(o4, 300), 1);
  reg("a/c/d", "O5 d oom (under oom)", o5, od, NULL);
  count("O5 d oom", wait_take(o5, 300), 1);
  reg("a", "O6 a oom (under oom)", o6, oa, NULL);
  count("O6 a oom", wait_take(o6, 300), 0);
  wr("a/c/memory.limit_in_bytes", "32M");
  printf("%-52s %s\n", "a/c: touch 16 MiB", said(reply(&k, 20000)));
  count("a/c under_oom", under_oom(0), 0);
  ask(&k, "a/c: unmap 16 MiB", 'f', 0);
  printf("%-52s %s\n", "a/c child", finish(&k));
  take(o1);
  take(o3);
  take(o4);
  take(o5);
  // OOM で殺すときも
  wr("a/c/memory.oom_control", "0");
  wr("a/c/memory.limit_in_bytes", "8M");
  k = spawn("a/c/cgroup.procs");
  ask(&k, "a/c: touch 16 MiB", 'a', 16);
  printf("%-52s %s\n", "a/c child", finish(&k));
  some("O1 oom (killed)", wait_take(o1, 1000), 1);
  some("O3 d oom (killed)", wait_take(o3, 1000), 1);
  count("O2 a oom (parent)", take(o2), 0);
  count("O6 a oom (parent)", take(o6), 0);
  int fds[] = {oc, od, oa, o1, o2, o3, o4, o5, o6};
  for (int i = 0; i < (int)(sizeof fds / sizeof *fds); i++)
    close(fds[i]);
}

// rel (上限 8 MiB) の子が 32 MiB のファイルを読む
static void read_in(const char *rel) {
  char p[64], w[64];
  snprintf(p, sizeof p, "%s/cgroup.procs", rel);
  snprintf(w, sizeof w, "%s: read 32 MiB file", rel);
  drop(data);
  struct kid k = spawn(p);
  ask(&k, w, 'r', 0);
  snprintf(w, sizeof w, "%s child", rel);
  printf("%-52s %s\n", w, finish(&k));
}

static void sec_pressure(void) {
  puts("== pressure");
  mk("a/p");
  wr("a/p/memory.swappiness", "0");
  wr("a/p/memory.limit_in_bytes", "8M");
  int pp = op("a/p/memory.pressure_level"), pa = op("a/memory.pressure_level");
  int p1 = efd_new(), q1 = efd_new(), q2 = efd_new(), q3 = efd_new();
  reg("a/p", "P1 low", p1, pp, "low");
  reg("a", "Q1 a low", q1, pa, "low");
  reg("a", "Q2 a low,hierarchy", q2, pa, "low,hierarchy");
  reg("a", "Q3 a low,local", q3, pa, "low,local");
  read_in("a/p");
  some("P1 low", wait_take(p1, 1000), 1);
  some("Q1 a low (child signalled)", take(q1), 0);
  some("Q2 a low,hierarchy", take(q2), 1);
  some("Q3 a low,local", take(q3), 0);
  // 子に知らせるものがない: 祖先の default にも
  mk("a/q");
  wr("a/q/memory.swappiness", "0");
  wr("a/q/memory.limit_in_bytes", "8M");
  read_in("a/q");
  some("Q1 a low", wait_take(q1, 1000), 1);
  some("Q2 a low,hierarchy", take(q2), 1);
  some("Q3 a low,local", take(q3), 0);
  // 回収して空ける (消えかけの cgroup に残らないよう)
  wr("a/p/memory.force_empty", "0");
  wr("a/q/memory.force_empty", "0");
  settle();
  take(p1);
  take(q1);
  take(q2);
  take(q3);
  int fds[] = {pp, pa, p1, q1, q2, q3};
  for (int i = 0; i < (int)(sizeof fds / sizeof *fds); i++)
    close(fds[i]);
}

static void sec_rmdir(void) {
  puts("== rmdir");
  mk("a/r");
  int u = op("a/r/memory.usage_in_bytes"), o = op("a/r/memory.oom_control"), p = op("a/r/memory.pressure_level"),
      ua = op("a/memory.usage_in_bytes");
  int r1 = efd_new(), r2 = efd_new(), r3 = efd_new(), r4 = efd_new(), r5 = efd_new(), r6 = efd_new();
  reg("a/r", "R1 usage 4M", r1, u, "4M");
  reg("a/r", "R2 oom", r2, o, NULL);
  reg("a/r", "R3 pressure low", r3, p, "low");
  reg("a/r", "R4 usage 1M", r4, u, "1M");
  reg("a/r", "R4 oom", r4, o, NULL);
  reg("a/r", "R5 usage 1M (then closed)", r5, u, "1M");
  close(r5);
  reg("a", "R6 a usage 64M", r6, ua, "64M");
  close(u);
  close(o);
  close(p);
  rm("a/r");
  count("R1 usage 4M", wait_take(r1, 1000), 1);
  count("R2 oom", wait_take(r2, 1000), 1);
  count("R3 pressure low", wait_take(r3, 1000), 1);
  count("R4 usage 1M + oom", wait_take(r4, 1000), 2);
  count("R6 a usage 64M (parent)", wait_take(r6, 300), 0);
  settle();
  count("R1 after", take(r1), 0);
  close(r1);
  close(r2);
  close(r3);
  close(r4);
  close(r6);
  close(ua);
}

// 根: いまの usage (と memsw) より 16 MiB 上のしきい値を、根にいる子が 48 MiB 触ってこえ、外して戻り、1 MiB 触る
static void sec_root(void) {
  puts("== root");
  int u = op("memory.usage_in_bytes"), w = op("memory.memsw.usage_in_bytes");
  int r1 = efd_new(), r2 = efd_new();
  char t[64];
  snprintf(t, sizeof t, "%lld", strtoll(rd(at(M, "memory.usage_in_bytes")), NULL, 10) + 16 * MB);
  reg("", "R1 root usage +16M", r1, u, t);
  snprintf(t, sizeof t, "%lld", strtoll(rd(at(M, "memory.memsw.usage_in_bytes")), NULL, 10) + 16 * MB);
  reg("", "R2 root memsw +16M", r2, w, t);
  struct kid k = spawn("cgroup.procs");
  ask(&k, "root: touch 48 MiB", 'a', 48);
  count("R1 root usage +16M", wait_take(r1, 300), 1);
  count("R2 root memsw +16M", wait_take(r2, 300), 1);
  // 根のページを外すのは数えない (Linux の uncharge_folio) ので、下へこえたのは次にページを足したときに 1 つ (ほかの
  // プロセスが根で足しても見るので、外したすぐあとは見ない)
  ask(&k, "root: unmap 48 MiB", 'f', 0);
  ask(&k, "root: touch 1 MiB", 'a', 1);
  count("R1 root usage +16M", wait_take(r1, 300), 1);
  count("R2 root memsw +16M", wait_take(r2, 300), 1);
  printf("%-52s %s\n", "root child", finish(&k));
  close(r1);
  close(r2);
  close(u);
  close(w);
}

static void sec_end(void) {
  puts("== end");
  rm("a/c/d");
  rm("a/c");
  rm("a/b");
  rm("a/p");
  rm("a/q");
  rm("a");
  // 消えかけの cgroup が放されるのを待つ (Linux は rmdir のあと少しして)
  long n = -1;
  for (int i = 0; i < 100; i++) {
    n = cgroups_num();
    if (n == 1)
      break;
    usleep(100000);
  }
  printf("%-52s %ld\n", "/proc/cgroups memory num (after rmdir)", n);
  printf("%-52s %s\n", "umount", rc(umount(M)));
  printf("%-52s %s\n", "umount v2", rc(umount(V2)));
  unlink(data);
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  signal(SIGPIPE, SIG_IGN);
  if (geteuid() != 0) {
    printf("cg1evt: needs root\n");
    return 1;
  }
  const char *dir = argc > 1 ? argv[1] : "/tmp";
  snprintf(data, sizeof data, "%s/.cg1evt32", dir);
  make_file(data, 32);
  mkdir(M, 0755);
  mkdir(V2, 0755);
  puts("== bind");
  printf("%-52s %s\n", "mount cgroup2", rc(mount("none", V2, "cgroup2", 0, 0)));
  printf("%-52s %s\n", "mount M memory", rc(mount("cgroup", M, "cgroup", 0, "memory")));
  sec_parse();
  sec_threshold();
  sec_oom();
  sec_pressure();
  sec_rmdir();
  sec_root();
  sec_end();
  printf("cg1evt: %d bad\n", bad);
  return bad;
}
