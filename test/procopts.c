// /proc のオプション (hidepid、gid、subset、pidns) と、見せる PID の namespace が proc をマウントしたところのものであること
// (Linux の fs/proc/root.c と base.c)。マウントするので root で
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef FSCONFIG_SET_STRING
#define FSCONFIG_SET_STRING 1
#define FSCONFIG_SET_FD 5
#define FSCONFIG_CMD_CREATE 6
#endif
#define P "/tmp/procopts"

static int fails;
static void ck(int ok, const char *what) {
  if (!ok) fails++;
  printf("  %s %s\n", ok ? "ok  " : "FAIL", what);
}

static const char *en(int r) {
  return r < 0 ? strerror(errno) : "0";
}

// uid 1000、グループ gid (0 はなし) で f を。答えは 0 から 255
static int as_user(int gid, int (*f)(void)) {
  pid_t c = fork();
  if (!c) {
    gid_t g = gid;
    if (setgroups(gid != 0, &g) || setresgid(1000, 1000, 1000) || setresuid(1000, 1000, 1000)) _exit(200);
    prctl(PR_SET_DUMPABLE, 1);
    _exit(f());
  }
  int st = 0;
  while (waitpid(c, &st, 0) != c) {}
  return WIFEXITED(st) ? WEXITSTATUS(st) : 201;
}

static int dir_has(const char *d, const char *name) {
  DIR *o = opendir(d);
  if (!o) return -1;
  int has = 0;
  for (struct dirent *e; (e = readdir(o));) has |= !strcmp(e->d_name, name);
  closedir(o);
  return has;
}

// 1 番 (root のもの) がどう見えるか: ビット 0 一覧に、1 stat、2 中の status が開ける、3 access(X)、4 自分は見える
static int look_err;
static int look(void) {
  struct stat s;
  int r = dir_has(P, "1") == 1 ? 1 : 0;
  if (!stat(P "/1", &s)) r |= 2;
  int fd = open(P "/1/status", O_RDONLY);
  if (fd >= 0) r |= 4, close(fd);
  else look_err = errno;
  if (!access(P "/1", X_OK)) r |= 8;
  if (!stat(P "/self/status", &s)) r |= 16;
  return r;
}
static int look_errno(void) {
  look();
  return look_err;
}

static int remount(const char *o) {
  return mount("proc", P, "proc", MS_REMOUNT, o);
}

static char line[4096];
static const char *opts(void) {
  FILE *f = fopen("/proc/self/mounts", "r");
  static char b[4096];
  line[0] = 0;
  while (fgets(b, sizeof b, f))
    if (strstr(b, " " P " ")) strcpy(line, b);
  fclose(f);
  line[strcspn(line, "\n")] = 0;
  return line;
}

static char *slurp(const char *p) {
  static char b[8192];
  int fd = open(p, O_RDONLY);
  int n = fd < 0 ? -1 : (int)read(fd, b, sizeof b - 1);
  if (fd >= 0) close(fd);
  b[n > 0 ? n : 0] = 0;
  return b;
}

static void hiding(void) {
  char w[200];
  int e = 0;
#define SEE(o, g, want, text) \
  e = remount(o) ? errno : 0; \
  { int r = as_user(g, look); snprintf(w, sizeof w, "%s: %s (%s, %#x)", o, text, strerror(e), r); ck(!e && r == (want), w); }
  SEE("hidepid=0", 0, 31, "everything is seen");
  SEE("hidepid=1", 0, 19, "listed, but not to be entered");
  ck(as_user(0, look_errno) == EPERM, "hidepid=1: EPERM inside");
  SEE("hidepid=2", 0, 16, "not listed, not found");
  ck(as_user(0, look_errno) == ENOENT, "hidepid=2: ENOENT inside");
  SEE("hidepid=2,gid=2000", 2000, 31, "the group sees all");
  SEE("hidepid=2,gid=2000", 0, 16, "others do not");
  SEE("hidepid=4,gid=2000", 2000, 16, "ptraceable: not even the group");
  SEE("hidepid=invisible,gid=0", 0, 16, "by name");
  SEE("hidepid=noaccess", 0, 19, "by name");
  ck(look() == 31, "root sees all");
  remount("hidepid=ptraceable,gid=2000");
  ck(strstr(opts(), ",gid=2000,hidepid=ptraceable ") != 0, line);
  remount("gid=0,hidepid=2");
  ck(strstr(opts(), ",hidepid=invisible ") && !strstr(line, "gid="), line);
  remount("");
  ck(strstr(opts(), "hidepid=invisible") != 0, "a remount without it leaves it");
  static const char *const BAD[] = {"hidepid=3", "hidepid=5", "hidepid=-1", "hidepid=x", "hidepid=", "hidepid", "gid=x", "gid", "gid=-1", "subset=net", "subset", "nothing", "nothing=1"};
  for (int i = 0; i < (int)(sizeof BAD / sizeof *BAD); i++) {
    int r = remount(BAD[i]);
    snprintf(w, sizeof w, "%s: %s", BAD[i], en(r));
    ck(r < 0 && errno == EINVAL, w);
  }
  ck(!remount("hidepid=0x2") && !remount("hidepid=off"), "0x2 and off");
  ck(!strstr(opts(), "hidepid"), line);
}

static void subset(void) {
  char w[300];
  int r0 = remount("subset=pid");
  snprintf(w, sizeof w, "remount with subset=pid: %s", en(r0));
  ck(r0 < 0 && errno == EINVAL, w);
  umount(P);
  r0 = mount("proc", P, "proc", 0, "subset=pid");
  snprintf(w, sizeof w, "subset=pid: %s", en(r0));
  ck(!r0, w);
  r0 = remount("hidepid=0");
  snprintf(w, sizeof w, "a remount without it: %s", en(r0));
  ck(!r0, w);
  ck(strstr(opts(), ",subset=pid ") != 0, line);
  ck(dir_has(P, "1") == 1 && dir_has(P, "self") == 1 && dir_has(P, "thread-self") == 1, "processes, self and thread-self are there");
  static const char *const GONE[] = {"meminfo", "sys", "mounts", "net", "stat", "cpuinfo", "sysvipc", "uptime"};
  for (int i = 0; i < 8; i++) {
    char p[64];
    struct stat s;
    snprintf(p, sizeof p, P "/%s", GONE[i]);
    int r = lstat(p, &s);
    ck(dir_has(P, GONE[i]) == 0 && r < 0 && errno == ENOENT, GONE[i]);
  }
  struct stat s;
  ck(!stat(P "/self/status", &s) && !stat(P "/self/net/dev", &s) && !stat(P "/self/mounts", &s), "self/status, self/net/dev, self/mounts are there");
}

static int status_has(const char *p, const char *want) {
  return strstr(slurp(p), want) != 0;
}

// 中の namespace の 1 番: 自分の /proc を P にマウントして、合図を待つ
static int up[2], down[2];
static int inner(void *a) {
  (void)a;
  char c;
  mount("proc", P, "proc", 0, "");
  if (fork() == 0) {
    pause();
    _exit(0);
  }
  c = 1;
  if (write(up[1], &c, 1) != 1) _exit(1);
  if (read(down[0], &c, 1) != 1) _exit(1);
  // 外の proc を、中から: 自分は外の番号で見える
  c = 0;
  char b[64] = "";
  if (readlink(P "/../procopts-out/self", b, sizeof b - 1) > 0 && atoi(b) > 2) c |= 1;
  if (!strcmp(b[0] ? b : "x", "1")) c |= 2;
  if (write(up[1], &c, 1) != 1) _exit(1);
  pause();
  return 0;
}

static void namespaces(void) {
  char c = 0, w[300], b[64] = "";
  static char stack[65536] __attribute__((aligned(16)));
  mkdir(P "-out", 0755);
  ck(!mount("proc", P "-out", "proc", 0, ""), "mount the outer one");
  if (pipe(up) || pipe(down)) return;
  pid_t p = clone(inner, stack + sizeof stack, CLONE_NEWPID | SIGCHLD, 0);
  if (p < 0 || read(up[0], &c, 1) != 1) return ck(0, "a namespace");
  // 外から、中の proc を
  struct stat s;
  snprintf(w, sizeof w, P "/%d", p);
  ck(!stat(P "/1", &s) && !stat(P "/2", &s) && stat(w, &s) < 0 && errno == ENOENT, "from outside: the inner numbers");
  int n = 0;
  DIR *d = opendir(P);
  for (struct dirent *e; (e = readdir(d));) n += e->d_name[0] >= '0' && e->d_name[0] <= '9';
  closedir(d);
  snprintf(w, sizeof w, "from outside: %d processes", n);
  ck(n == 2, w);
  ck(status_has(P "/2/status", "\nPid:\t2\nPPid:\t1\n") && status_has(P "/2/status", "\nNSpid:\t2\n"), "status: Pid 2, PPid 1, NSpid 2");
  ck(!strncmp(slurp(P "/2/stat"), "2 (", 3), "stat: 2");
  ck(!strncmp(slurp(P "/1/task/1/children"), "2 ", 2), "children: 2");
  int r = readlink(P "/self", b, sizeof b - 1);
  snprintf(w, sizeof w, "self: not in it (%s)", r < 0 ? strerror(errno) : b);
  ck(r < 0 && errno == ENOENT, w);
  r = readlink(P "/thread-self", b, sizeof b - 1);
  ck(r < 0 && errno == ENOENT, "thread-self too");
  // 中から、外の proc を
  c = 1;
  if (write(down[1], &c, 1) != 1 || read(up[0], &c, 1) != 1) return ck(0, "ask");
  snprintf(w, sizeof w, "from inside: the outer numbers (%d)", c);
  ck(c == 1, w);
  umount(P);
  // pidns= で
  snprintf(w, sizeof w, "pidns=/proc/%d/ns/pid", p);
  r = mount("proc", P, "proc", 0, w);
  ck(!r, "pidns=PATH");
  ck(!stat(P "/2", &s) && dir_has(P, "2") == 1 && !strncmp(slurp(P "/2/stat"), "2 (", 3), "it shows that namespace");
  r = remount(w);
  snprintf(w, sizeof w, "remount with pidns: %s", en(r));
  ck(r < 0 && errno == EBUSY, w);
  umount(P);
  r = mount("proc", P, "proc", 0, "pidns=/proc/self/ns/net");
  snprintf(w, sizeof w, "pidns of another kind: %s", en(r));
  ck(r < 0 && errno == EINVAL, w);
  r = mount("proc", P, "proc", 0, "pidns=/nowhere");
  snprintf(w, sizeof w, "pidns of nothing: %s", en(r));
  ck(r < 0 && errno == ENOENT, w);
  snprintf(w, sizeof w, "/proc/%d/ns/pid", p);
  int nf = open(w, O_RDONLY | O_CLOEXEC), fs = syscall(SYS_fsopen, "proc", 1);
  ck(!syscall(SYS_fsconfig, fs, FSCONFIG_SET_FD, "pidns", 0, nf) && !syscall(SYS_fsconfig, fs, FSCONFIG_SET_STRING, "hidepid", "2", 0) && !syscall(SYS_fsconfig, fs, FSCONFIG_CMD_CREATE, 0, 0, 0), "fsconfig: pidns by descriptor, hidepid");
  int m = syscall(SYS_fsmount, fs, 1, 0);
  ck(!fstatat(m, "2", &s, 0) && fstatat(m, "self", &s, 0) < 0, "it shows that namespace too");
  r = syscall(SYS_fsconfig, fs = syscall(SYS_fsopen, "proc", 1), FSCONFIG_SET_STRING, "hidepid", "9", 0);
  int e = errno;
  char l[200] = "";
  if (read(fs, l, sizeof l - 1) < 0) l[0] = 0;
  l[strcspn(l, "\n")] = 0;
  snprintf(w, sizeof w, "fsconfig: hidepid=9: %s, \"%s\"", strerror(e), l);
  ck(r < 0 && e == EINVAL && strstr(l, "hidepid"), w);
  kill(p, SIGKILL);
  waitpid(p, 0, 0);
  ck(fstatat(m, "2", &s, 0) < 0 && errno == ENOENT, "after the namespace is gone: nothing is there");
  umount(P "-out");
  rmdir(P "-out");
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  mkdir(P, 0755);
  if (unshare(CLONE_NEWNS) || mount("none", "/", 0, MS_REC | MS_PRIVATE, 0)) return perror("unshare"), 1;
  int r = mount("proc", P, "proc", 0, "");
  ck(!r, "mount");
  hiding();
  subset();
  umount(P);
  namespaces();
  rmdir(P);
  printf("procopts: %d failed\n", fails);
  return fails != 0;
}
