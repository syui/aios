// nsfs の口の ioctl で、つながりをたどるもの (Linux の fs/nsfs.c の ns_ioctl): NS_GET_PARENT (PID の namespace の外側。いまの自分の
// ところより外は EPERM、入れ子のない種類は EINVAL)、NS_GET_USERNS (持ち主のユーザーの namespace)、NS_GET_PID_FROM_PIDNS など
// 4 つ (その PID の namespace の番号と、自分のところの番号を読みかえる)、setns で入れるのは自分のところかその内だけ。
// 引数に名前をあげれば、その組だけ。ひとつずつ、別の子で動かす
// test/ldiff.sh nsget で Linux とくらべる。CI (vm-ctests) では、下の want とちがえば 1
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define GET_USERNS _IO(0xb7, 1)
#define GET_PARENT _IO(0xb7, 2)
#define PID_FROM _IOR(0xb7, 6, int)
#define TGID_FROM _IOR(0xb7, 7, int)
#define PID_IN _IOR(0xb7, 8, int)
#define TGID_IN _IOR(0xb7, 9, int)

static int bad;
static const char *e(long r) { return r < 0 ? strerrorname_np(errno) : "ok"; }

// 出したものが want とちがえば bad
#define T(want, ...) do { \
    char got_[256]; \
    snprintf(got_, sizeof got_, __VA_ARGS__); \
    printf("%s%s\n", got_, strcmp(got_, want) ? "   <- want " want : ""); \
    if (strcmp(got_, want)) bad = 1; \
  } while (0)

static int ns(int pid, const char *kind) {
  char b[64];
  if (pid) snprintf(b, sizeof b, "/proc/%d/ns/%s", pid, kind); else snprintf(b, sizeof b, "/proc/self/ns/%s", kind);
  return open(b, O_RDONLY | O_CLOEXEC);
}
static int same(int a, int b) {
  struct stat x, y;
  return !fstat(a, &x) && !fstat(b, &y) && x.st_ino == y.st_ino && x.st_dev == y.st_dev;
}

// root でなくてよいように、ユーザーの namespace も新しくする。外 (ここ) → 1 つめ (a が 1 番) → 2 つめ (b が 1 番、そのスレッドがわりの子 c)。shm に、それぞれの場所から見た番号
static volatile int *sh;
static int go[2];
static pid_t a;
static int inner(void *x) { (void)x; sh[1] = 1; char c; read(go[0], &c, 1); return 0; }
static char stack[2][65536];
static void put(const char *f, const char *s) {
  int fd = open(f, O_WRONLY);
  if (fd < 0 || write(fd, s, strlen(s)) < 0) printf("%s: %s\n", f, e(-1));
  close(fd);
}
static void build(void) {
  sh = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  if (pipe(go)) exit(3);
  char m[40];
  int u = getuid(), g = getgid();
  if (unshare(CLONE_NEWUSER | CLONE_NEWPID)) { printf("unshare: %s\n", e(-1)); exit(3); }
  put("/proc/self/setgroups", "deny");
  snprintf(m, sizeof m, "0 %d 1", u);
  put("/proc/self/uid_map", m);
  snprintf(m, sizeof m, "0 %d 1", g);
  put("/proc/self/gid_map", m);
  a = fork();
  if (!a) {
    close(go[1]);
    fork() || (pause(), 0);  // 1 つめの 2 番
    if (getpid() != 1) _exit(0);
    sh[0] = clone(inner, stack[1], CLONE_NEWPID | SIGCHLD, 0);  // 1 つめの 3 番が、2 つめの 1 番
    char c;
    read(go[0], &c, 1);
    _exit(0);
  }
  close(go[0]);
  while (!sh[0] || !sh[1]) usleep(1000);
}

static void t_parent(void) {
  int here = ns(0, "pid");
  build();
  int fa = ns(a, "pid"), kids = ns(0, "pid_for_children");
  T("the children's: 1, not mine 0", "the children's: %d, not mine %d", same(fa, kids), same(fa, here));
  int p = ioctl(fa, GET_PARENT);
  T("parent: ok, mine 1", "parent: %s, mine %d", e(p), same(p, here));
  T("close on exec: 1, mode 0", "close on exec: %d, mode %d", fcntl(p, F_GETFD), fcntl(p, F_GETFL) & O_ACCMODE);
  // 2 つめ: 1 つめの 3 番を外の番号に
  int in = ioctl(fa, PID_FROM, sh[0]);
  int fb = ns(in, "pid"), pb = ioctl(fb, GET_PARENT);
  T("the inner's parent: 1", "the inner's parent: %d", same(pb, fa));
  T("up again: 1", "up again: %d", same(ioctl(pb, GET_PARENT), here));
  // 中からは、自分より外は見えない
  if (setns(fa, CLONE_NEWPID)) T("ok", "%s", e(-1));
  pid_t c = fork();
  if (!c) {
    T("from inside, mine: EPERM", "from inside, mine: %s", e(ioctl(fa, GET_PARENT)));
    T("from inside, the inner's: ok 1", "from inside, the inner's: %s %d", e(0), same(ioctl(fb, GET_PARENT), fa));
    T("setns out: EPERM", "setns out: %s", e(setns(here, CLONE_NEWPID)));
    T("setns in: ok", "setns in: %s", e(setns(fb, CLONE_NEWPID)));
    int st = 1;
    pid_t d = fork();
    if (!d) {
      T("2, and out again: EINVAL", "%d, and out again: %s", getpid(), e(setns(fa, CLONE_NEWPID)));
      _exit(bad);
    }
    waitpid(d, &st, 0);
    T("status 0", "status %d", st);
    T("setns to mine: ok", "setns to mine: %s", e(setns(fa, CLONE_NEWPID)));
    _exit(bad);
  }
  int st = 1;
  waitpid(c, &st, 0);
  T("status 0", "status %d", st);
  char k[][8] = { "uts", "ipc", "net", "mnt", "cgroup" };
  for (int i = 0; i < 5; i++) T("no parent: EINVAL", "no parent: %s", e(ioctl(ns(0, k[i]), GET_PARENT)));
}

static void t_numbers(void) {
  build();
  int fa = ns(a, "pid"), mine = ns(0, "pid");
  int b = ioctl(fa, PID_FROM, sh[0]), fb = ns(b, "pid");
  T("1 is the init: 1", "1 is the init: %d", ioctl(fa, PID_FROM, 1) == a);
  T("tgid: 1", "tgid: %d", ioctl(fa, TGID_FROM, 1) == a);
  T("the init in it: 1", "the init in it: %d", ioctl(fa, PID_IN, a));
  T("the inner one: 3 in the first, 1 in the second", "the inner one: %d in the first, %d in the second", ioctl(fa, PID_IN, b), ioctl(fb, TGID_IN, b));
  T("me, from the outside: ESRCH", "me, from the outside: %s", e(ioctl(fa, PID_IN, getpid())));
  T("the first's init in the second: ESRCH", "the first's init in the second: %s", e(ioctl(fb, PID_IN, a)));
  T("no such: ESRCH ESRCH", "no such: %s %s", e(ioctl(fa, PID_FROM, 9999)), e(ioctl(fa, PID_FROM, 0)));
  T("mine: 1 1", "mine: %d %d", ioctl(mine, PID_FROM, getpid()) == getpid(), ioctl(mine, TGID_IN, getpid()) == getpid());
  T("not a pid namespace: EINVAL", "not a pid namespace: %s", e(ioctl(ns(0, "uts"), PID_FROM, 1)));
}

static void t_owner(void) {
  int me = ns(0, "user"), out = ns(0, "uts");
  int u = ioctl(out, GET_USERNS);
  T("the owner: ok, mine 1", "the owner: %s, mine %d", e(u), same(u, me));
  T("above the first: EPERM EPERM", "above the first: %s %s", e(ioctl(me, GET_PARENT)), e(ioctl(me, GET_USERNS)));
  int p[2], q[2];
  char x;
  if (pipe(p) || pipe(q)) exit(3);
  pid_t c = fork();
  if (!c) {
    if (unshare(CLONE_NEWUSER | CLONE_NEWUTS)) { T("ok", "unshare: %s", e(-1)); _exit(bad); }
    int f = ns(0, "user");
    T("inside: 1", "inside: %d", same(ioctl(ns(0, "uts"), GET_USERNS), f));
    T("the outer one's: EPERM", "the outer one's: %s", e(ioctl(out, GET_USERNS)));
    T("the parent of mine: EPERM", "the parent of mine: %s", e(ioctl(f, GET_PARENT)));
    write(p[1], "x", 1);
    read(q[0], &x, 1);
    _exit(bad);
  }
  read(p[0], &x, 1);
  int f = ns(c, "user"), t = ns(c, "uts");
  T("from outside: 1", "from outside: %d", same(ioctl(t, GET_USERNS), f));
  T("its parent: 1 1", "its parent: %d %d", same(ioctl(f, GET_PARENT), me), same(ioctl(f, GET_USERNS), me));
  write(q[1], "x", 1);
  int st = 1;
  waitpid(c, &st, 0);
  T("status 0", "status %d", st);
}

static struct { const char *name; void (*f)(void); } tests[] = { { "parent", t_parent }, { "numbers", t_numbers }, { "owner", t_owner } };

int main(int argc, char **argv) {
  int fails = 0;
  setvbuf(stdout, 0, _IONBF, 0);
  for (unsigned i = 0; i < sizeof tests / sizeof *tests; i++) {
    int run = argc < 2;
    for (int k = 1; k < argc; k++) run |= !strcmp(argv[k], tests[i].name);
    if (!run) continue;
    printf("-- %s\n", tests[i].name);
    pid_t p = fork();
    if (!p) { alarm(20); tests[i].f(); _exit(bad); }
    int st = 0;
    while (waitpid(p, &st, 0) != p);
    if (st) { printf("%s: status %d\n", tests[i].name, st); fails++; }
  }
  printf("nsget: %d failed\n", fails);
  return fails != 0;
}
