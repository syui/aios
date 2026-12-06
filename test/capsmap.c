// root が多くの uid を写したユーザーの namespace (uid_map と gid_map は "0 100000 1000" と "1000 1000 1") の中の
// setuid のビット、ファイルの capability、chown が Linux と同じか (root で。引数は書けるディレクトリ: @home)
//   map      root (外) が子の uid_map と gid_map を書き、子は中の root (100000) になる
//   setuid   中の uid 1000 が exec する setuid / setgid のビット (Linux の bprm_fill_uid): 持ち主と組がどちらも中に
//            写っていれば euid / egid に (setgid は組の x もいる)。どちらかが写っていなければどちらも見ない。中の root
//            (100000) の setuid なら中の root の capability (bounding)。外の uid 1000 の exec は外の番号で
//   fcaps    security.capability (Linux の cap_convert_nscap、cap_inode_getsecurity、get_vfs_caps_from_disk): 中で書くと
//            版 3 で rootid は中の root (版 3 の rootid は中の番号を外に)。読むと、rootid が中に写っていて 0 でなければ
//            版 3 (中の番号)、中か上の namespace の root なら版 2、ほかは EOVERFLOW。exec で見るのは rootid が中か上の
//            root のものだけ。持ち主が写っていなければ書けない (EPERM)
//   chown    中の root は、持ち主と組が写っているファイルを写した別の番号へ (capable_wrt_inode_uidgid の CAP_CHOWN)。
//            写していないファイルは EPERM、写していない番号へは EINVAL
// 1 行ずつ出す (aios と Linux で同じか、test/ldiff.sh --root でくらべる)。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/capability.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <grp.h>
#include <sys/auxv.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

static int bad;
static char dir[400];

static const char *en(long r) {
  static char b[32];
  if (r >= 0)
    return "0";
  switch (errno) {
  case EPERM:
    return "EPERM";
  case EACCES:
    return "EACCES";
  case EINVAL:
    return "EINVAL";
  case ENOENT:
    return "ENOENT";
  case ENODATA:
    return "ENODATA";
  case EOVERFLOW:
    return "EOVERFLOW";
  }
  snprintf(b, sizeof b, "errno%d", errno);
  return b;
}

static const char *at(const char *name) {
  static char p[2][512];
  static int i;
  i ^= 1;
  snprintf(p[i], sizeof p[i], "%s/%s", dir, name);
  return p[i];
}

// /proc/self/status の CapPrm と CapEff
static unsigned long long capline(const char *key) {
  FILE *f = fopen("/proc/self/status", "r");
  char l[256];
  unsigned long long v = ~0ULL;
  while (f && fgets(l, sizeof l, f))
    if (strncmp(l, key, strlen(key)) == 0)
      sscanf(l + strlen(key), ":%llx", &v);
  if (f)
    fclose(f);
  return v;
}

// exec のあと: id と capability を出して終わる
static int show(const char *what) {
  uid_t r, e, s;
  gid_t gr, ge, gs;
  getresuid(&r, &e, &s);
  getresgid(&gr, &ge, &gs);
  printf("  %s: uid %u %u %u gid %u %u %u secure %lu prm %llx eff %llx\n", what, r, e, s, gr, ge, gs, getauxval(AT_SECURE),
         capline("CapPrm"), capline("CapEff"));
  return 0;
}

// /proc/self/exe を写したファイルを、持ち主 uid:gid と mode で作る
static void mkexe(const char *name, uid_t uid, gid_t gid, mode_t mode) {
  static char buf[1 << 20];
  static ssize_t len = -1;
  if (len < 0) {
    int in = open("/proc/self/exe", O_RDONLY);
    len = 0;
    for (ssize_t n; in >= 0 && (n = read(in, buf + len, sizeof buf - len)) > 0;)
      len += n;
    close(in);
  }
  unlink(at(name));
  int fd = open(at(name), O_CREAT | O_WRONLY | O_TRUNC, 0700);
  if (fd < 0 || write(fd, buf, len) != len || fchown(fd, uid, gid) || fchmod(fd, mode)) {
    printf("mkexe %s: %s\n", name, en(-1));
    bad++;
  }
  close(fd);
}

static void mkfile(const char *name, uid_t uid, gid_t gid) {
  unlink(at(name));
  int fd = open(at(name), O_CREAT | O_WRONLY, 0644);
  if (fd < 0 || fchown(fd, uid, gid)) {
    printf("mkfile %s: %s\n", name, en(-1));
    bad++;
  }
  close(fd);
}

// security.capability: 版 2 (rootid < 0) か版 3、permitted は NET_RAW、effective あり
static void setcap(const char *who, const char *name, long rootid) {
  uint32_t v[6] = {0};
  v[0] = (rootid < 0 ? 0x02000000 : 0x03000000) | 1;
  v[1] = 1u << CAP_NET_RAW;
  v[5] = rootid < 0 ? 0 : (uint32_t)rootid;
  size_t len = rootid < 0 ? 20 : 24;
  int r = setxattr(at(name), "security.capability", v, len, 0);
  if (rootid < 0)
    printf("%s: set %s v2: %s\n", who, name, en(r));
  else
    printf("%s: set %s v3 rootid %ld: %s\n", who, name, rootid, en(r));
}

static void getcap(const char *who, const char *name) {
  uint32_t v[8] = {0};
  ssize_t sz = getxattr(at(name), "security.capability", NULL, 0);
  ssize_t n = getxattr(at(name), "security.capability", v, sizeof v);
  printf("%s: get %s: size %s", who, name, sz < 0 ? en(sz) : "");
  if (sz >= 0)
    printf("%zd", sz);
  if (n < 0)
    printf(", %s\n", en(n));
  else if (n == 24)
    printf(", v%u eff %u prm %x rootid %u\n", v[0] >> 24, v[0] & 1, v[1], v[5]);
  else
    printf(", v%u eff %u prm %x len %zd\n", v[0] >> 24, v[0] & 1, v[1], n);
}

static void pstat(const char *who, const char *name) {
  struct stat st;
  if (stat(at(name), &st))
    printf("%s: stat %s: %s\n", who, name, en(-1));
  else
    printf("%s: stat %s: %u:%u %04o\n", who, name, st.st_uid, st.st_gid, st.st_mode & 07777);
}

// uid (外から見て 1000、中なら中の 1000) で exec する
static void run_as(uid_t uid, const char *name) {
  pid_t c = fork();
  if (c == 0) {
    if (setresgid(uid, uid, uid) || setresuid(uid, uid, uid)) {
      printf("  setresuid %u: %s\n", uid, en(-1));
      _exit(9);
    }
    execl(at(name), "capsmap", "--show", name, (char *)0);
    printf("  exec %s: %s\n", name, en(-1));
    _exit(9);
  }
  int st;
  waitpid(c, &st, 0);
}

static int put(const char *file, const char *s) {
  int fd = open(file, O_WRONLY);
  if (fd < 0)
    return -1;
  int r = write(fd, s, strlen(s)) == (ssize_t)strlen(s) ? 0 : -1;
  close(fd);
  return r;
}

static const char *const names[] = {"su1", "suU", "suG", "suR", "sg1", "sgN", "fcA", "fcB", "fcC", "fcD", "fcE", "fcF", "fcG", "fcH", "ch1", "chU", "chG", "chO", 0};

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  if (argc == 3 && strcmp(argv[1], "--show") == 0)
    return show(argv[2]);
  if (geteuid() != 0) {
    printf("capsmap: needs root\n");
    return 1;
  }
  snprintf(dir, sizeof dir, "%s/capsmap", argc > 1 ? argv[1] : ".");
  for (int i = 0; names[i]; i++)
    unlink(at(names[i]));
  rmdir(dir);
  // 中の root (100000) が書けるディレクトリ
  if (mkdir(dir, 0755) || chown(dir, 100000, 100000)) {
    printf("mkdir: %s\n", en(-1));
    return 1;
  }
  // setuid / setgid
  mkexe("su1", 100001, 100001, 06755);
  mkexe("suU", 200000, 100001, 06755);
  mkexe("suG", 100001, 200000, 06755);
  mkexe("suR", 100000, 100000, 04755);
  mkexe("sg1", 100001, 100002, 02755);
  mkexe("sgN", 100001, 100002, 02745);
  // ファイルの capability (fcD〜fcF は外で書く)
  for (const char *const *n = (const char *const[]){"fcA", "fcB", "fcC", "fcD", "fcE", "fcF", "fcH", 0}; *n; n++)
    mkexe(*n, 100000, 100000, 0755);
  mkexe("fcG", 200000, 200000, 0755);
  setcap("outside", "fcD", -1);
  setcap("outside", "fcE", 300000);
  setcap("outside", "fcF", 0);
  // chown
  mkfile("ch1", 100001, 100001);
  mkfile("chU", 200000, 200000);
  mkfile("chG", 100001, 200000);
  mkfile("chO", 1000, 1000);

  int p1[2], p2[2];
  if (pipe(p1) || pipe(p2))
    return 1;
  pid_t c = fork();
  if (c == 0) {
    char x;
    int r = unshare(CLONE_NEWUSER);
    if (write(p1[1], "u", 1) != 1 || read(p2[0], &x, 1) != 1)
      _exit(9);
    printf("unshare: %s, uid %u gid %u\n", en(r), getuid(), getgid());
    int g = setgroups(0, NULL);
    int sg = setresgid(0, 0, 0);
    int su = setresuid(0, 0, 0);
    printf("map: setgroups %s setresgid 0 %s setresuid 0 %s, uid %u gid %u prm %llx\n", en(g), en(sg), en(su), getuid(), getgid(),
           capline("CapPrm"));
    printf("== setuid\n");
    for (const char *const *n = (const char *const[]){"su1", "suU", "suG", "suR", "sg1", "sgN", 0}; *n; n++) {
      pstat("inside", *n);
      run_as(1000, *n);
    }
    printf("== fcaps\n");
    setcap("inside", "fcA", -1);
    setcap("inside", "fcB", 1);
    setcap("inside", "fcC", 5000);
    setcap("inside", "fcG", -1);
    setcap("inside", "fcH", -1);
    printf("inside: remove fcH: %s\n", en(removexattr(at("fcH"), "security.capability")));
    for (const char *const *n = (const char *const[]){"fcA", "fcB", "fcC", "fcD", "fcE", "fcF", "fcG", "fcH", 0}; *n; n++)
      getcap("inside", *n);
    for (const char *const *n = (const char *const[]){"fcA", "fcB", "fcD", "fcE", "fcF", 0}; *n; n++)
      run_as(1000, *n);
    printf("== chown\n");
    printf("inside: chown ch1 2:2: %s\n", en(chown(at("ch1"), 2, 2)));
    pstat("inside", "ch1");
    printf("inside: chown ch1 5000:-1: %s\n", en(chown(at("ch1"), 5000, -1)));
    printf("inside: chown ch1 -1:5000: %s\n", en(chown(at("ch1"), -1, 5000)));
    printf("inside: chown ch1 1000:3: %s\n", en(chown(at("ch1"), 1000, 3)));
    pstat("inside", "ch1");
    printf("inside: chown chU 2:-1: %s\n", en(chown(at("chU"), 2, -1)));
    printf("inside: chown chU -1:2: %s\n", en(chown(at("chU"), -1, 2)));
    printf("inside: chown chG 2:-1: %s\n", en(chown(at("chG"), 2, -1)));
    pstat("inside", "chU");
    pstat("inside", "chG");
    pid_t u = fork();
    if (u == 0) {
      if (setresgid(1000, 1000, 1000) || setresuid(1000, 1000, 1000))
        _exit(9);
      printf("inside uid 1000: chown chO 2:-1: %s\n", en(chown(at("chO"), 2, -1)));
      printf("inside uid 1000: chown chO -1:1000: %s\n", en(chown(at("chO"), -1, 1000)));
      printf("inside uid 1000: chown chO -1:2: %s\n", en(chown(at("chO"), -1, 2)));
      _exit(0);
    }
    waitpid(u, NULL, 0);
    _exit(0);
  }
  char x;
  if (read(p1[0], &x, 1) != 1)
    return 1;
  char path[64];
  snprintf(path, sizeof path, "/proc/%d/uid_map", c);
  int a = put(path, "0 100000 1000\n1000 1000 1\n");
  snprintf(path, sizeof path, "/proc/%d/gid_map", c);
  int b = put(path, "0 100000 1000\n1000 1000 1\n");
  printf("outside: uid_map %s gid_map %s\n", en(a), en(b));
  if (write(p2[1], "m", 1) != 1)
    return 1;
  int st;
  waitpid(c, &st, 0);
  printf("== outside\n");
  run_as(1000, "su1");
  for (const char *const *n = (const char *const[]){"fcA", "fcB", "fcD", "fcE", "fcF", 0}; *n; n++) {
    getcap("outside", *n);
    run_as(1000, *n);
  }
  pstat("outside", "ch1");
  pstat("outside", "chO");
  for (int i = 0; names[i]; i++)
    unlink(at(names[i]));
  rmdir(dir);
  printf("capsmap: %d bad\n", bad);
  return bad;
}
