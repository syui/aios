// メモリを分けあうプロセスと OOM killer (Linux の mm/oom_kill.c と fs/proc/base.c の __set_oom_adj):
//   親のメモリを借りているだけの vfork の子は選ばない (/proc/PID/oom_score が 0) で、oom_score_adj も自分のもの。親が先に
//   殺されても、ほかの持ち主がいるあいだは 0 で、みな終われば、ふつうに数える (Linux 7.5 から。前の Linux では "old" と出す)
//   CLONE_VM だけで作ったプロセスは、oom_score_adj を分けあい、memory.max で殺すときはみないっしょ
//   memory.oom.group で入れものごと殺すとき、中の vfork の子は、それだけが終わる (外の持ち主はのこる。Linux 7.5 から)
// test/ldiff.sh --root oomshare で Linux とくらべる。CI (vm-ctests) では、want とちがえば 1
// gcc -O2 -static -o oomshare test/oomshare.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <unistd.h>

#define CG "/tmp/oomshare"
static int bad, old;
__attribute__((format(printf, 4, 5))) static void T(const char *at, const char *want, const char *was, const char *f, ...) {
  char g[400];
  va_list a;
  va_start(a, f);
  vsnprintf(g, sizeof g, f, a);
  va_end(a);
  if (!strcmp(g, want)) printf("%s: %s\n", at, g);
  else if (old && was && !strcmp(g, was)) printf("%s: old (%s)\n", at, g);
  else printf("%s: %s  <- want %s\n", at, g, want), bad++;
  fflush(stdout);
}
static int num(int pid, const char *f) {
  char p[64], b[32];
  if (pid) snprintf(p, sizeof p, "/proc/%d/%s", pid, f);
  else snprintf(p, sizeof p, "/proc/self/%s", f);
  int fd = open(p, O_RDONLY), n = fd < 0 ? -1 : read(fd, b, 31);
  if (fd >= 0) close(fd);
  return n <= 0 ? -99999 : (b[n] = 0, atoi(b));
}
static int put(const char *p, const char *s) {
  int fd = open(p, O_WRONLY), r = fd < 0 || write(fd, s, strlen(s)) < 0 ? -errno : 0;
  if (fd >= 0) close(fd);
  return r;
}
static int adj(int pid, int v) {
  char p[64], s[16];
  if (pid) snprintf(p, sizeof p, "/proc/%d/oom_score_adj", pid);
  else snprintf(p, sizeof p, "/proc/self/oom_score_adj");
  snprintf(s, sizeof s, "%d", v);
  return put(p, s);
}

// 親とメモリを分けあう子が書くところ
static volatile struct { int score, padj, adj, pscore, kid, other, go; } x;
static char stacks[4][65536] __attribute__((aligned(16)));
static int parent;
static char *self;

static int vchild(void *a) {
  x.score = num(0, "oom_score");
  x.pscore = num(parent, "oom_score");
  adj(0, 500);
  x.adj = num(0, "oom_score_adj");
  x.padj = num(parent, "oom_score_adj");
  execl(self, self, "--score", (char *)0);
  _exit(1);
}
static int sharer(void *a) {
  x.score = num(0, "oom_score");
  adj(0, 300);
  x.adj = num(0, "oom_score_adj");
  x.padj = num(parent, "oom_score_adj");
  while (!x.go) usleep(1000);
  x.adj = num(0, "oom_score_adj");
  _exit(0);
}
static int waiter(void *a) {
  prctl(PR_SET_PDEATHSIG, 0);
  *(volatile int *)a = getpid();
  for (;;) pause();
  return 0;
}
static int wait_for(volatile int *p) {
  for (int i = 0; i < 5000 && !*p; i++) usleep(1000);
  return *p;
}
static const char *how(int st) {
  static char b[4][16];
  static int k;
  char *o = b[k = (k + 1) % 4];
  snprintf(o, 16, "%s %d", WIFSIGNALED(st) ? "signal" : "exit", WIFSIGNALED(st) ? WTERMSIG(st) : WEXITSTATUS(st));
  return o;
}
#define TOP(i) (stacks[i] + sizeof stacks[i])

int main(int c, char **v) {
  if (c > 1) return !(num(0, "oom_score") > 0 && num(0, "oom_score_adj") == 500);
  if (geteuid()) return puts("skip: not root"), 0;
  struct utsname u;
  int a = 0, b = 0, st;
  uname(&u);
  sscanf(u.release, "%d.%d", &a, &b);
  old = a < 7 || (a == 7 && b < 5);
  self = realpath("/proc/self/exe", 0);
  parent = getpid();
  adj(0, 0);

  // vfork の子
  int p = clone(vchild, TOP(0), CLONE_VM | CLONE_VFORK | SIGCHLD, 0);
  waitpid(p, &st, 0);
  T("vfork child", "score 0, parent's more, own adj 500, parent's 0, after exec exit 0", 0, "score %d, parent's %s, own adj %d, parent's %d, after exec %s", x.score, x.pscore > 0 ? "more" : "0", x.adj, x.padj, how(st));

  // CLONE_VM だけの子
  x.go = x.adj = 0;
  p = clone(sharer, TOP(0), CLONE_VM | SIGCHLD, 0);
  for (int i = 0; i < 5000 && !x.adj; i++) usleep(1000);
  usleep(20000);
  int sc = x.score, ca = x.adj, pa = num(0, "oom_score_adj");
  adj(0, 100);
  x.go = 1;
  waitpid(p, &st, 0);
  T("sharing child", "score more, its adj 300, parent's 300, then its 100", 0, "score %s, its adj %d, parent's %d, then its %d", sc > 0 ? "more" : "0", ca, pa, x.adj);
  adj(0, 0);

  // 親が先に殺される: 借りたメモリの、のこりの持ち主
  volatile int *sh = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  prctl(PR_SET_CHILD_SUBREAPER, 1);
  int mid = fork();
  if (!mid) {
    clone(waiter, TOP(1), CLONE_VM | SIGCHLD, (void *)&sh[0]);
    if (!wait_for(&sh[0])) _exit(1);
    clone(waiter, TOP(2), CLONE_VM | CLONE_VFORK | SIGCHLD, (void *)&sh[1]);
    _exit(0);
  }
  int other = wait_for(&sh[0]), kid = wait_for(&sh[1]);
  int s0 = num(kid, "oom_score"), s1 = num(other, "oom_score");
  kill(mid, SIGKILL);
  waitpid(mid, &st, 0);
  int s2 = num(kid, "oom_score");
  T("parent killed", "before 0, other more, signal 9, after 0", "before 0, other more, signal 9, after more", "before %s, other %s, %s, after %s", s0 > 0 ? "more" : "0", s1 > 0 ? "more" : "0", how(st), s2 > 0 ? "more" : "0");
  // のこりの持ち主の oom_score_adj は、借りている子に伝わらない (7.5)
  adj(other, 200);
  T("its adj stays", "200 0", "200 200", "%d %d", num(other, "oom_score_adj"), num(kid, "oom_score_adj"));
  kill(other, SIGKILL);
  waitpid(other, &st, 0);
  T("no owner left", "more", 0, "%s", num(kid, "oom_score") > 0 ? "more" : "0");
  kill(kid, SIGKILL);
  waitpid(kid, &st, 0);

  // memory.max: 入れものの中のものが選ばれて、外でメモリを分けあうものもいっしょに
  mkdir(CG, 0755);
  if (mount("none", CG, "cgroup2", 0, 0)) return perror("mount cgroup2"), 1;
  put(CG "/cgroup.subtree_control", "+memory");
  mkdir(CG "/oomshare", 0755);
  put(CG "/oomshare/memory.swap.max", "0");
  int r = put(CG "/oomshare/memory.max", "16777216");
  sh[0] = sh[1] = 0;
  mid = fork();
  if (!mid) {
    clone(waiter, TOP(1), CLONE_VM | SIGCHLD, (void *)&sh[0]);
    if (!wait_for(&sh[0])) _exit(1);
    if (put(CG "/oomshare/cgroup.procs", "0")) _exit(2);
    char *m = mmap(0, 64 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    for (int i = 0; i < 64 << 20; i += 4096) m[i] = 1;
    _exit(0);
  }
  waitpid(mid, &st, 0);
  char one[16], two[16];
  strcpy(one, how(st));
  other = sh[0];
  st = 0;
  int w = 0;
  for (int i = 0; i < 2000 && !(w = waitpid(other, &st, WNOHANG)); i++) usleep(1000);
  strcpy(two, w == other ? how(st) : "alive");
  if (w != other) kill(other, SIGKILL), waitpid(other, 0, 0);
  T("memory.max", "0, signal 9, signal 9", 0, "%d, %s, %s", r, one, two);

  // memory.oom.group: 入れものの中の vfork の子は、それだけが終わる (親は外で、つづける)
  sh[0] = 0;
  r = put(CG "/oomshare/memory.oom.group", "1");
  int owner = fork();
  if (!owner) {
    clone(waiter, TOP(1), CLONE_VM | CLONE_VFORK | SIGCHLD, (void *)&sh[0]);
    _exit(7);
  }
  snprintf(one, sizeof one, "%d", wait_for(&sh[0]));
  int in = put(CG "/oomshare/cgroup.procs", one);
  mid = fork();
  if (!mid) {
    if (put(CG "/oomshare/cgroup.procs", "0")) _exit(2);
    char *m = mmap(0, 64 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    for (int i = 0; i < 64 << 20; i += 4096) m[i] = 1;
    _exit(0);
  }
  waitpid(mid, &st, 0);
  strcpy(one, how(st));
  for (int i = 0; i < 5000 && !(w = waitpid(owner, &st, WNOHANG)); i++) usleep(1000);
  strcpy(two, w == owner ? how(st) : "alive");
  if (w != owner) kill(sh[0], SIGKILL), waitpid(owner, 0, 0);
  while (waitpid(-1, 0, 0) > 0) {}
  T("oom.group", "0 0, signal 9, owner exit 7", "0 0, signal 9, owner signal 9", "%d %d, %s, owner %s", r, in, one, two);
  rmdir(CG "/oomshare");
  put(CG "/cgroup.subtree_control", "-memory");
  umount(CG);
  rmdir(CG);
  printf("%d failed\n", bad);
  return bad != 0;
}
