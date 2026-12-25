// ユーザーの namespace の入れ子 (コンテナの中のコンテナ、bwrap の中の Chromium のサンドボックス)。カーネル: ns.rs。Linux の
// kernel/user_namespace.c と kernel/ucount.c。root でだけ (中で uid 1000 になる)
//   地図: 外の番号はひとつ外の namespace のもの (そこに写っていなければ EPERM)。見る人の namespace の番号で見せる
//   力: ひとつ外で作った人と、外の namespace で力を持つ人は、中のものに力を持つ。中からは、外のものにはない
//   NS_GET_USERNS、NS_GET_PARENT、NS_GET_OWNER_UID、listns、setns、深さの限り (33)、setgroups の deny と CAP_SETFCAP
//   地図の口は、開いた人の力でも見る (書く人が root でも)。まえに開いた口は、まえの namespace のもの
//   user.max_user_namespaces など (bwrap --disable-userns): namespace ごとの数の限り。こえると ENOSPC
// test/ldiff.sh --root nestns で Linux とくらべる。gcc -O2 -static -o nestns test/nestns.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <linux/capability.h>
#include <net/if.h>
#include <sched.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define NS_GET_USERNS 0xb701
#define NS_GET_PARENT 0xb702
#define NS_GET_OWNER_UID 0xb704

static int *bad;
static char out[1024];
__attribute__((format(printf, 1, 2))) static void add(const char *f, ...) {
  va_list a;
  va_start(a, f);
  size_t n = strlen(out);
  if (n) out[n++] = ' ';
  vsnprintf(out + n, sizeof out - n, f, a);
  va_end(a);
}
static const char *e(long r) { return r >= 0 ? "ok" : strerrorname_np(errno); }
// ためた答えを want とくらべて、空にする
static void T(const char *at, const char *want) {
  int ok = !strcmp(out, want);
  printf(ok ? "%s: %s\n" : "%s: %s  <- want %s\n", at, out, want);
  *bad += !ok;
  *out = 0;
  fflush(stdout);
}
static int put(const char *f, const char *s) {
  int fd = open(f, O_WRONLY);
  if (fd < 0) return -1;
  int r = write(fd, s, strlen(s)), k = errno;
  close(fd);
  errno = k;
  return r < 0 ? -1 : 0;
}
static int putp(int p, const char *f, const char *s) {
  char b[64];
  snprintf(b, sizeof b, "/proc/%d/%s", p, f);
  return put(b, s);
}
// 中身 (空白をまとめて)
static const char *get(int p, const char *f) {
  static char b[4][256];
  static int k;
  char n[64], l[256], *o = b[k = (k + 1) % 4], *t;
  p ? snprintf(n, sizeof n, "/proc/%d/%s", p, f) : snprintf(n, sizeof n, "%s", f);
  int fd = open(n, O_RDONLY), r = fd < 0 ? -1 : read(fd, l, sizeof l - 1);
  if (r < 0) return e(-1);
  close(fd);
  l[r] = *o = 0;
  for (char *s = l; (t = strtok(s, " \n\t")); s = 0) *o ? strcat(o, " ") : 0, strcat(o, t);
  return *o ? o : "(empty)";
}
static long ino(int p, const char *ns) {
  char n[64];
  struct stat s;
  snprintf(n, sizeof n, "/proc/%d/ns/%s", p, ns);
  return stat(n, &s) ? -1 : (long)s.st_ino;
}
static int nsfd(int p, const char *ns) {
  char n[64];
  snprintf(n, sizeof n, "/proc/%d/ns/%s", p, ns);
  return open(n, O_RDONLY | O_CLOEXEC);
}
static void be(int uid) {
  if (setgroups(0, 0) || setresgid(uid, uid, uid) || setresuid(uid, uid, uid)) add("cannot be %d", uid);
  prctl(PR_SET_DUMPABLE, 1);
}
static void drop(int cap) {
  struct __user_cap_header_struct h = {_LINUX_CAPABILITY_VERSION_3, 0};
  struct __user_cap_data_struct d[2];
  syscall(SYS_capget, &h, d);
  d[cap / 32].effective &= ~(1u << cap % 32);
  syscall(SYS_capset, &h, d);
}
// いまの人 (uid) だけを in に写した、新しいユーザーの namespace に入る
static int enter(int in, unsigned more) {
  char m[64];
  int u = getuid(), g = getgid();
  if (unshare(CLONE_NEWUSER | more)) return -1;
  snprintf(m, sizeof m, "%d %d 1", in, u);
  if (put("/proc/self/uid_map", m)) return -1;
  if (put("/proc/self/setgroups", "deny") && errno != EPERM) return -1;
  snprintf(m, sizeof m, "%d %d 1", in, g);
  return put("/proc/self/gid_map", m);
}

// 子: 用意ができたら step を 1 つずつ進めあう
struct kid { int pid, to, from; };
static struct kid start(void (*f)(int, int)) {
  int a[2], b[2];
  struct kid k = {-1, -1, -1};
  if (pipe2(a, O_CLOEXEC) || pipe2(b, O_CLOEXEC)) return k;
  fflush(stdout);
  if (!(k.pid = fork())) {
    prctl(PR_SET_PDEATHSIG, SIGKILL);
    close(a[1]), close(b[0]);
    f(b[1], a[0]);
    exit(0);
  }
  close(a[0]), close(b[1]);
  k.to = a[1], k.from = b[0];
  return k;
}
static void tell(int fd) { if (write(fd, "x", 1) < 0) _exit(99); }
static int hear(int fd) { char c; return read(fd, &c, 1) == 1; }
static void end(struct kid k) { close(k.to), kill(k.pid, SIGKILL), waitpid(k.pid, 0, 0), close(k.from); }
// f を子で (uid が 0 でなければ、その人で)
static void in(int uid, void (*f)(void)) {
  int p = fork();
  if (!p) {
    if (uid) be(uid);
    f();
    if (*out) T("left", "");
    exit(0);
  }
  int st;
  waitpid(p, &st, 0);
  if (!WIFEXITED(st) || WEXITSTATUS(st)) printf("died: %x\n", st), ++*bad;
}

// ---- 地図 ----
static void maps(void) {
  add("%s", e(enter(0, 0)));
  add("%d %d", getuid(), getgid());
  T("first", "ok 0 0");
  add("%s", e(unshare(CLONE_NEWUSER)));
  add("%d, %s, %s, %s", getuid(), get(getpid(), "uid_map"), get(getpid(), "gid_map"), get(getpid(), "setgroups"));
  T("second, before the maps", "ok 65534, (empty), (empty), deny");
  // 外にない番号は書けない。外の 0 は自分
  add("%s", e(put("/proc/self/uid_map", "5 1000 1"))), add("%s", e(put("/proc/self/uid_map", "5 0 2"))), add("%s", e(put("/proc/self/uid_map", "5 0 1"))), add("%s", e(put("/proc/self/uid_map", "5 0 1")));
  add("%s", e(put("/proc/self/setgroups", "allow"))), add("%s", e(put("/proc/self/gid_map", "6 0 1")));
  add("%d %d, %s, %s", getuid(), getgid(), get(getpid(), "uid_map"), get(getpid(), "gid_map"));
  T("second", "EPERM EPERM ok EPERM EPERM ok 5 6, 5 0 1, 6 0 1");
  char f[] = "/tmp/nestnsXXXXXX";
  struct stat s, r;
  int fd = mkstemp(f);
  fstat(fd, &s), stat("/", &r);
  add("%d %d, root's %d", s.st_uid, s.st_gid, r.st_uid);
  add("%s", e(chown(f, 5, 6))), add("%s", e(chown(f, 0, 0))), add("%s", e(chown("/", 5, 6)));
  T("files", "5 6, root's 65534 ok EINVAL EPERM");
  unlink(f);
}
// 340 行まで (5 行より多ければ、中の番号の順に並べて見せる)
static char big[8192];
static const char *rows(int n) {
  char *p = big;
  // 中の 3 i は外の 10000 + 7 (n - i)。1 つおきに 2 つぶん。並びはばらばら
  for (int k = 0, i = 0; k < n; k++, i = (i + 7) % n) p += sprintf(p, "%d %d %d\n", 3 * i, 10000 + 7 * (n - i), 1 + i % 2);
  return big;
}
static void idle(int to, int from) {
  if (unshare(CLONE_NEWUSER)) add("unshare %s", e(-1));
  tell(to), hear(from);
  // 339 (中の 1017) は 2 つぶん
  add("%s", e(setresgid(1018, 1018, 1018))), add("%s", e(setresuid(1018, 1018, 1018))), add("%d %d", getuid(), getgid());
  add("%s", e(setresuid(1019, -1, -1)));
  T("in the many", "ok ok 1018 1018 EINVAL");
  tell(to), hear(from);
}
static void many(void) {
  struct kid k = start(idle);
  hear(k.from);
  add("%s", e(putp(k.pid, "uid_map", rows(341)))), add("%s", e(putp(k.pid, "uid_map", "0 5 1\n\n1 6 1\n"))), add("%s", e(putp(k.pid, "uid_map", "0 5 1x\n")));
  add("%s", e(putp(k.pid, "uid_map", "0 5 10\n9 20 1\n"))), add("%s", e(putp(k.pid, "uid_map", "0 5 10\n10 14 1\n"))), add("%s", e(putp(k.pid, "uid_map", "0 5 4294967295\n")));
  T("bad maps", "EINVAL EINVAL EINVAL EINVAL EINVAL EINVAL");
  rows(340);
  add("%s", e(putp(k.pid, "uid_map", big))), add("%s", e(putp(k.pid, "gid_map", big)));
  char n[64], *l = 0;
  size_t z = 0;
  snprintf(n, sizeof n, "/proc/%d/uid_map", k.pid);
  FILE *f = fopen(n, "r");
  int c = 0, sorted = 1, was = -1;
  for (int a, o, m; getline(&l, &z, f) > 0; was = a, c++) sorted &= sscanf(l, "%d %d %d", &a, &o, &m) == 3 && a > was && a % 3 == 0 && o == 10000 + 7 * (340 - a / 3) && m == 1 + a / 3 % 2;
  fclose(f);
  add("%d lines %s", c, sorted ? "in order" : "wrong");
  tell(k.to), hear(k.from);
  // 外から見ると 10000 + 7 (340 - 339) + 1
  snprintf(n, sizeof n, "/proc/%d/status", k.pid);
  f = fopen(n, "r");
  for (int u; getline(&l, &z, f) > 0;) if (sscanf(l, "Uid: %d", &u) == 1) add("uid %d", u);
  fclose(f);
  T("many lines", "ok ok 340 lines in order uid 10008");
  end(k);
}
static void no_map(void) {
  // 作る人が写っていなければ、中には作れない
  add("%s", e(unshare(CLONE_NEWUSER))), add("%s", e(unshare(CLONE_NEWUSER)));
  T("not mapped", "ok EPERM");
}
static void deep(void) {
  int n = 0;
  while (n < 60 && enter(0, 0) == 0) n++;
  int k = errno;
  add("%d %s, uid %d", n, strerrorname_np(k), getuid());
  T("depth", "33 ENOSPC, uid 0");
}
static void chrooted(void) {
  add("%s", e(enter(0, 0))), add("%s", e(chroot("/proc"))), add("%s", e(unshare(CLONE_NEWUSER)));
  T("in a chroot", "ok ok EPERM");
}
static void setfcap(void) {
  // 外の 0 を写すには、作るときに CAP_SETFCAP がいる
  add("%s", e(enter(0, 0)));
  drop(CAP_SETFCAP);
  add("%s", e(unshare(CLONE_NEWUSER))), add("%s", e(put("/proc/self/uid_map", "0 0 1")));
  T("without CAP_SETFCAP", "ok ok EPERM");
}

// ---- 外から見る ----
// L1 (0 が外の 1000、1..99 が 2000..) の中に L2。L2 は UTS も作る
static void l2(int to, int from) {
  if (unshare(CLONE_NEWUSER | CLONE_NEWUTS)) add("unshare 2 %s", e(-1));
  tell(to);
  while (hear(from)) {}
}
static struct kid two;
static int *share;
static void l1(int to, int from) {
  be(1000);
  if (unshare(CLONE_NEWUSER | CLONE_NEWUTS | CLONE_NEWNET)) add("unshare 1 %s", e(-1));
  tell(to), hear(from);
  if (setresuid(0, 0, 0) || setresgid(0, 0, 0)) add("setuid %s", e(-1));
  prctl(PR_SET_DUMPABLE, 1);
  two = start(l2);
  hear(two.from);
  share[1] = two.pid;
  // はじめの root からは、ひとつ外でないので書けない
  tell(to), hear(from);
  add("%s", e(putp(two.pid, "uid_map", "0 0 1\n5 50 200\n"))), add("%s", e(putp(two.pid, "uid_map", "0 0 1\n5 50 2\n")));
  add("%s", e(putp(two.pid, "gid_map", "0 0 1\n5 50 2\n"))), add("%s", e(putp(two.pid, "gid_map", "0 0 1\n")));
  add("%s", get(two.pid, "uid_map"));
  T("written from the first", "EPERM ok ok EPERM 0 0 1 5 50 2");
  // 中のものの持ち主と親
  long me = ino(getpid(), "user"), kid = ino(two.pid, "user");
  int u = nsfd(two.pid, "user"), t = nsfd(two.pid, "uts"), mine = nsfd(getpid(), "user");
  struct stat s;
  unsigned id = 9;
  int a = ioctl(u, NS_GET_PARENT);
  fstat(a, &s), add("parent %s", (long)s.st_ino == me ? "me" : "other");
  a = ioctl(u, NS_GET_USERNS);
  fstat(a, &s), add("userns %s", (long)s.st_ino == me ? "me" : "other");
  a = ioctl(t, NS_GET_USERNS);
  fstat(a, &s), add("of uts %s", (long)s.st_ino == kid ? "second" : "other");
  ioctl(u, NS_GET_OWNER_UID, &id), add("owner %u", id);
  add("my parent %s", e(ioctl(mine, NS_GET_PARENT)));
  ioctl(mine, NS_GET_OWNER_UID, &id), add("owner %u", id);
  T("from the first", "parent me userns me of uts second owner 0 my parent EPERM owner 0");
  tell(to);
  while (hear(from)) {}
  end(two);
}
static void hostname(void) {
  add("%s", e(sethostname("nest", 4)));
}
static void into_two(void) {
  // L1 を作った人は、L2 にも入れる
  int u = nsfd(share[1], "user"), t = nsfd(share[1], "uts"), first = nsfd(share[0], "user");
  add("%s", e(setns(u, 0))), add("%d", getuid());
  add("%s", e(setns(t, 0)));
  hostname();
  add("%s", e(setns(first, 0)));
  T("the maker enters the second", "ok 0 ok ok EPERM");
}
static void other(void) {
  add("%s", e(setns(nsfd(share[1], "user"), 0))), add("%s", e(setns(nsfd(share[0], "user"), 0)));
  T("someone else", "EBADF EBADF");
}
static void one_two(void) {
  // L1 に入って、L2 のものを使う
  add("%s", e(setns(nsfd(share[0], "user"), 0)));
  add("%s", e(setns(nsfd(share[1], "uts"), 0)));
  hostname();
  add("%s", e(kill(share[1], 0))), add("%s", e(ptrace(PTRACE_ATTACH, share[1], 0, 0)));
  waitpid(share[1], 0, __WALL);
  ptrace(PTRACE_DETACH, share[1], 0, 0);
  T("the first uses the second's", "ok ok ok ok ok");
}
static void two_one(void) {
  int o = nsfd(share[0], "uts"), n = nsfd(share[0], "net"), p = nsfd(share[0], "user");
  add("%s", e(setns(n, 0)));
  add("%s", e(setns(p, 0)));
  add("%s", e(setns(n, 0))), add("%s", e(setns(nsfd(share[1], "user"), 0)));
  // L2 の中から L1 のもの: 入れない。いまいる L1 の net の lo も変えられない
  add("%s", e(setns(o, 0)));
  hostname();
  struct ifreq r = {.ifr_name = "lo", .ifr_flags = IFF_UP};
  int s = socket(AF_INET, SOCK_DGRAM, 0);
  add("%s", e(ioctl(s, SIOCSIFFLAGS, &r)));
  add("%s", e(mount("none", "/tmp", "tmpfs", 0, 0)));
  add("%s", e(kill(share[0], 0))), add("%s", e(ptrace(PTRACE_ATTACH, share[0], 0, 0)));
  add("%s", e(unshare(CLONE_NEWUTS | CLONE_NEWNS)));
  hostname();
  add("%s", e(mount("none", "/tmp", "tmpfs", 0, 0)));
  T("the second and the first's", "EPERM ok ok ok EPERM EPERM EPERM EPERM ok EPERM ok ok ok");
}
struct nsreq {
  uint32_t size, spare;
  uint64_t last;
  uint32_t type, spare2;
  uint64_t user;
};
static void views(void) {
  int p = share[0], q = share[1];
  add("%s, %s", get(p, "uid_map"), get(q, "uid_map"));
  T("maps from outside", "0 1000 1 1 2000 99, 0 1000 1 5 2049 2");
  struct stat s;
  unsigned id = 9;
  int u = nsfd(q, "user"), a = ioctl(u, NS_GET_PARENT);
  fstat(a, &s), add("parent %s", (long)s.st_ino == ino(p, "user") ? "first" : "other");
  int b = ioctl(a, NS_GET_PARENT);
  fstat(b, &s), add("its parent %s", (long)s.st_ino == ino(getpid(), "user") ? "me" : "other");
  add("%s", e(ioctl(b, NS_GET_PARENT)));
  ioctl(u, NS_GET_OWNER_UID, &id), add("owner %u", id);
  T("from outside", "parent first its parent me EPERM owner 1000");
  uint64_t ids[32], f1 = 0, f2 = 0;
  ioctl(nsfd(p, "user"), 0x8008b70d, &f1), ioctl(u, 0x8008b70d, &f2);
  int n = syscall(470, &(struct nsreq){32, 0, 0, CLONE_NEWUSER, 0, f1}, ids, 32, 0);
  add("users in the first %d %s", n, n == 1 && ids[0] == f2 ? "the second" : "other");
  n = syscall(470, &(struct nsreq){32, 0, 0, 0, 0, f1}, ids, 32, 0), add("all in the first %d", n);
  n = syscall(470, &(struct nsreq){32, 0, 0, 0, 0, f2}, ids, 32, 0), add("in the second %d", n);
  T("listns", "users in the first 1 the second all in the first 3 in the second 1");
}

// ---- 開いた口 ----
// 地図の口は、書く人でなく開いた人の力でも見る (setuid のプログラムに書かせられない: CVE-2013-1959)
static void fresh(int to, int from) {
  be(1000);
  if (unshare(CLONE_NEWUSER)) add("unshare %s", e(-1));
  tell(to), hear(from);
}
static int wr(int fd, const char *s) { return lseek(fd, 0, SEEK_SET) || write(fd, s, strlen(s)) < 0 ? -1 : 0; }
static int open_as(int uid, int p, const char *f) {
  char n[64];
  snprintf(n, sizeof n, "/proc/%d/%s", p, f);
  if (setresuid(-1, uid, -1)) return -1;
  int fd = open(n, O_RDWR), k = errno;
  if (setresuid(-1, getuid(), -1)) add("cannot come back");
  errno = k;
  return fd;
}
static void opener(void) {
  // 1000 が開いて、root が書く
  struct kid k = start(fresh);
  hear(k.from);
  int fd = open_as(1000, k.pid, "uid_map");
  add("%s", e(fd)), add("%s", e(wr(fd, "0 1000 2"))), add("%s", e(wr(fd, "0 0 1"))), add("%s", e(wr(fd, "0 1001 1"))), add("%s", e(wr(fd, "0 1000 1")));
  T("opened by the maker, written by root", "ok EPERM EPERM EPERM ok");
  end(k);
  // root が開いて、1000 が書く
  k = start(fresh);
  hear(k.from);
  fd = open_as(0, k.pid, "uid_map");
  int st, p = fork();
  if (!p) {
    be(1000);
    add("%s", e(wr(fd, "0 1000 1"))), add("%s", e(wr(fd, "0 1000 2"))), add("%s", e(putp(k.pid, "uid_map", "0 1000 1")));
    T("opened by root, written by the maker", "EPERM EPERM ok");
    exit(0);
  }
  waitpid(p, &st, 0);
  close(fd);
  // だれでもない人は、setgroups を書くためには開けない
  fd = open_as(1234, k.pid, "setgroups"), add("%s", e(fd));
  fd = open_as(1000, k.pid, "setgroups"), add("%s", e(fd)), add("%s", e(wr(fd, "deny"))), add("%s", e(wr(fd, "allow"))), add("%s", e(wr(fd, "deny \n")));
  add("%s", e(write(fd, "deny", 4))), add("%s", e(pwrite(fd, "deny", 4, 0)));
  T("setgroups", "EACCES ok ok EPERM ok EINVAL ESPIPE");
  end(k);
  // 入るまえに開いた口は、まえの namespace のもの
  p = fork();
  if (!p) {
    be(1000);
    int f = open("/proc/self/uid_map", O_RDWR), g = open("/proc/self/setgroups", O_RDONLY);
    char b[64] = "";
    add("%s", e(f)), add("%s", e(unshare(CLONE_NEWUSER))), add("%s", e(wr(f, "0 1000 1"))), add("%s", e(putp(getpid(), "setgroups", "deny")));
    add("%s", e(putp(getpid(), "projid_map", "0 5 9"))), add("%s", get(getpid(), "projid_map"));
    lseek(f, 0, SEEK_SET), add("%s", e(read(f, b, sizeof b - 1))), add("%s", strstr(b, "4294967295") ? "all" : b);
    add("%s", e(read(g, b, 5))), add("%.5s", b);
    T("opened before", "ok ok EPERM ok ok 0 5 9 ok all ok allow");
    // 内の projid_map も、外にあるものだけ
    add("%s", e(put("/proc/self/uid_map", "0 1000 1"))), add("%s", e(put("/proc/self/gid_map", "0 1000 1")));
    add("%s", e(unshare(CLONE_NEWUSER))), add("%s", e(put("/proc/self/projid_map", "0 9 1"))), add("%s", e(put("/proc/self/projid_map", "7 8 1")));
    add("%s", get(getpid(), "projid_map"));
    T("projid", "ok ok ok EPERM ok 7 8 1");
    exit(0);
  }
  waitpid(p, &st, 0);
}

// ---- 数の限り ----
#define MAX(k) "/proc/sys/user/max_" k "_namespaces"
static void hold(int to, int from) {
  *share = unshare(CLONE_NEWUSER) ? errno : 0;
  tell(to), hear(from);
}
static void limits(void) {
  add("%s", e(put(MAX("user"), "5")));
  T("limit from outside", "EACCES");
  add("%s", e(enter(0, 0)));
  add("%s %s %s", get(0, MAX("user")), get(0, MAX("net")), get(0, MAX("mnt")));
  T("limits inside", "ok 2147483647 2147483647 2147483647");
  // 2 つまで: 3 人めは ENOSPC。1 人が終われば、また作れる。中の中で作ったものも数える
  add("%s", e(put(MAX("user"), "2"))), add("%s", get(0, MAX("user")));
  struct kid a = start(hold);
  hear(a.from), add("%d", *share);
  struct kid b = start(hold);
  hear(b.from), add("%d", *share);
  struct kid c = start(hold);
  hear(c.from), add("%s", strerrorname_np(*share));
  end(c), end(a);
  usleep(100000);
  c = start(hold);
  hear(c.from), add("%d", *share);
  end(b), end(c);
  usleep(100000);
  T("two at most", "ok 2 0 0 ENOSPC 0");
  int p = fork();
  if (!p) {
    add("%s", e(enter(0, 0))), add("%s", get(0, MAX("user"))), add("%s", e(enter(0, 0)));
    add("%s", e(unshare(CLONE_NEWUSER)));
    T("two deep", "ok 2147483647 ok ENOSPC");
    exit(0);
  }
  waitpid(p, 0, 0);
  usleep(100000);
  // ほかの種類も
  const char *k[] = {MAX("uts"), MAX("ipc"), MAX("net"), MAX("mnt"), MAX("pid"), MAX("cgroup")};
  int f[] = {CLONE_NEWUTS, CLONE_NEWIPC, CLONE_NEWNET, CLONE_NEWNS, CLONE_NEWPID, CLONE_NEWCGROUP};
  for (int i = 0; i < 6; i++) add("%s", e(put(k[i], "0"))), add("%s", e(unshare(f[i])));
  T("none of the others", "ok ENOSPC ok ENOSPC ok ENOSPC ok ENOSPC ok ENOSPC ok ENOSPC");
  add("%s", e(put(k[0], "-1"))), add("%s", e(put(k[0], "2147483648"))), add("%s", e(put(k[0], "1"))), add("%s", e(unshare(CLONE_NEWUTS)));
  add("%s", e(unshare(CLONE_NEWUTS)));
  T("values", "EINVAL EINVAL ok ok ENOSPC");
  // bwrap --disable-userns: 1 にして、もう 1 度入ると、中ではもう作れない
  add("%s", e(put(MAX("user"), "1"))), add("%s", e(enter(0, 0))), add("%s", e(unshare(CLONE_NEWUSER)));
  add("%s", e(put(MAX("user"), "9"))), add("%s", e(unshare(CLONE_NEWUSER)));
  T("disable-userns", "ok ok ENOSPC ok ENOSPC");
}

int main(void) {
  if (geteuid()) return puts("skip: not root"), 0;
  bad = mmap(0, 4096, 3, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  share = bad + 8;
  in(1000, maps);
  in(0, many);
  in(1000, no_map);
  in(1000, deep);
  in(1000, chrooted);
  in(1000, setfcap);
  struct kid one = start(l1);
  hear(one.from);
  share[0] = one.pid;
  add("%s", e(putp(one.pid, "uid_map", "0 1000 1\n1 2000 99\n"))), add("%s", e(putp(one.pid, "gid_map", "0 1000 1\n1 2000 99\n")));
  tell(one.to), hear(one.from);
  add("%s", e(putp(share[1], "uid_map", "0 0 1\n"))), add("%s", e(putp(share[1], "gid_map", "0 0 1\n")));
  T("the root outside writes", "ok ok EPERM EPERM");
  tell(one.to);
  if (!hear(one.from)) puts("died: first"), ++*bad;
  views();
  in(1000, into_two);
  in(1234, other);
  in(1000, one_two);
  in(1000, two_one);
  end(one);
  in(0, opener);
  in(1000, limits);
  printf("%d failed\n", *bad);
  return *bad != 0;
}
