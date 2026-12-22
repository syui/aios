// みなの置き場 (/tmp のような、だれでも書けて sticky なディレクトリ) で、先にまわって置いたものにだまされないか:
// fs.protected_symlinks、protected_hardlinks、protected_regular、protected_fifos (Linux の fs/namei.c)。それぞれ 1 (か 2) のときと
// 0 のとき。そして、ふつうの人にカーネルのログが見えないこと (kernel.dmesg_restrict)。root で、ext4 か tmpfs の上で
//   ./stickylink [DIR]      Linux でも同じ答え (値はテストのあいだ変えて、もどす)
// gcc -O2 -static -pthread -o stickylink test/stickylink.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/klog.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define A 1000
#define B 1001

static int fails, n;

static void is(const char *what, int got, int want) {
  n++;
  if (got == want)
    return;
  printf("FAIL %s: %s (want %s)\n", what, got ? strerror(got) : "ok", want ? strerror(want) : "ok");
  fails++;
}

// uid の人として f(p, q) を。答えは errno (0 はうまくいった)
static int as(int uid, int (*f)(const char *, const char *), const char *p, const char *q) {
  fflush(stdout);
  pid_t c = fork();
  if (!c) {
    if (uid && (setgroups(0, NULL) || setresgid(uid, uid, uid) || setresuid(uid, uid, uid)))
      _exit(250);
    _exit(f(p, q));
  }
  int st;
  waitpid(c, &st, 0);
  return WIFEXITED(st) ? WEXITSTATUS(st) : 255;
}

static int fd_ok(int fd) {
  if (fd < 0)
    return errno;
  close(fd);
  return 0;
}
static int do_read(const char *p, const char *q) { return fd_ok(open(p, O_RDONLY | O_NONBLOCK)); }
static int do_creat(const char *p, const char *q) { return fd_ok(open(p, O_RDWR | O_CREAT | O_NONBLOCK, 0600)); }
static int do_excl(const char *p, const char *q) { return fd_ok(open(p, O_WRONLY | O_CREAT | O_EXCL, 0600)); }
static int do_nofollow(const char *p, const char *q) { return fd_ok(open(p, O_PATH | O_NOFOLLOW)); }
static int do_stat(const char *p, const char *q) {
  struct stat st;
  return stat(p, &st) ? errno : 0;
}
static int do_lstat(const char *p, const char *q) {
  struct stat st;
  return lstat(p, &st) ? errno : 0;
}
static int do_openat2(const char *p, const char *q) {
  unsigned long long how[3] = {O_RDONLY, 0, 0x02 /* RESOLVE_NO_MAGICLINKS */};
  return fd_ok(syscall(437, AT_FDCWD, p, how, sizeof how));
}
static int do_symlink(const char *p, const char *q) { return symlink(p, q) ? errno : 0; }
static int do_link(const char *p, const char *q) {
  int r = link(p, q) ? errno : 0;
  if (!r)
    unlink(q);
  return r;
}
static int do_file(const char *p, const char *q) {
  int fd = open(p, O_WRONLY | O_CREAT | O_EXCL, 0666);
  if (fd < 0)
    return errno;
  fchmod(fd, 0666);
  close(fd);
  return 0;
}
static int do_fifo(const char *p, const char *q) { return mkfifo(p, 0666) || chmod(p, 0666) ? errno : 0; }
static int do_exec(const char *p, const char *q) {
  execl(p, p, (char *)0);
  return errno;
}

static int get(const char *f) {
  char b[32] = "";
  int fd = open(f, O_RDONLY);
  if (fd < 0)
    return -1;
  read(fd, b, sizeof b - 1);
  close(fd);
  return atoi(b);
}
static void put(const char *f, int v) {
  char b[16];
  int fd = open(f, O_WRONLY), l = snprintf(b, sizeof b, "%d\n", v);
  if (fd < 0 || write(fd, b, l) != l)
    printf("FAIL write %s: %s\n", f, strerror(errno)), fails++;
  close(fd);
}

static const char *K[4] = {"/proc/sys/fs/protected_symlinks", "/proc/sys/fs/protected_hardlinks", "/proc/sys/fs/protected_regular", "/proc/sys/fs/protected_fifos"};

static int syslog_read(const char *p, const char *q) {
  char b[256];
  return klogctl(3, b, sizeof b) < 0 ? errno : 0;
}
static int kmsg_read(const char *p, const char *q) {
  char b[256];
  int fd = open("/proc/kmsg", O_RDONLY | O_NONBLOCK);
  if (fd < 0)
    return errno;
  return read(fd, b, sizeof b) < 0 ? errno : 0;
}

static int threads_read(const char *p, const char *q) {
  char b[256];
  int fd = open("/proc/threads", O_RDONLY);
  if (fd < 0)
    return errno;
  return read(fd, b, sizeof b) < 0 ? errno : 0;
}

int main(int argc, char **argv) {
  if (geteuid()) {
    printf("stickylink: run as root\n");
    return 2;
  }
  umask(022);
  char top[4096], root[256], pub[300], grp[300], own[300], t[8][340];
  if (!realpath(argc > 1 ? argv[1] : ".", top) || snprintf(root, sizeof root, "%s/stickylinkXXXXXX", top) >= (int)sizeof root) {
    perror("stickylink");
    return 2;
  }
  if (!mkdtemp(root)) {
    perror(root);
    return 2;
  }
  chmod(root, 0755);
  snprintf(pub, sizeof pub, "%s/pub", root);   // root の、だれでも書ける sticky
  snprintf(grp, sizeof grp, "%s/grp", root);   // B のグループが書ける sticky
  snprintf(own, sizeof own, "%s/own", root);   // だれでも書けるが sticky でない
  mkdir(pub, 0), chmod(pub, 01777);
  mkdir(grp, 0), chown(grp, 0, A), chmod(grp, 01775);
  mkdir(own, 0), chmod(own, 0777);
#define P(i, fmt, ...) (snprintf(t[i], sizeof t[i], fmt, ##__VA_ARGS__), t[i])
  // 的: root のだれでも読めるファイルと、だれでも書けるもの
  const char *aim = P(0, "%s/aim", root);
  close(open(aim, O_WRONLY | O_CREAT, 0644));
  int old[4];
  for (int i = 0; i < 4; i++)
    old[i] = get(K[i]);
  // aios は、設定がなくても 1 (Linux は、systemd などの sysctl.d で 1 になる)
  for (int i = 0; i < 4 && access("/proc/bkl", F_OK) == 0; i++)
    is(K[i], old[i], 1);
  for (int on = 1; on >= 0; on--) {
    int deny = on ? EACCES : 0;
    for (int i = 0; i < 4; i++)
      put(K[i], on);
    printf("protected_* = %d\n", on);
    char w[128];
#define S(s) (snprintf(w, sizeof w, "%d: %s", on, s), w)
    // ---- リンク ----
    char *evil = P(1, "%s/evil%d", pub, on), *mine = P(2, "%s/mine%d", pub, on), *deep = P(3, "%s/deep%d", pub, on), *free_ = P(4, "%s/free%d", own, on);
    is(S("A makes a link in the sticky directory"), as(A, do_symlink, aim, evil), 0);
    is(S("root's own link there"), as(0, do_symlink, aim, mine), 0);
    is(S("A's link in a directory that is not sticky"), as(A, do_symlink, aim, free_), 0);
    // 1 度目と 2 度目 (覚えたあと) で同じ答えか
    for (int i = 0; i < 3; i++) {
      is(S("root opens A's link"), as(0, do_read, evil, 0), deny);
      is(S("root O_CREATs through A's link"), as(0, do_creat, evil, 0), deny);
      is(S("root stats A's link"), as(0, do_stat, evil, 0), deny);
      is(S("B opens A's link"), as(B, do_read, evil, 0), deny);
      is(S("A opens A's link"), as(A, do_read, evil, 0), 0);
      is(S("openat2 on A's link"), as(0, do_openat2, evil, 0), deny);
      is(S("root lstats A's link"), as(0, do_lstat, evil, 0), 0);
      is(S("O_NOFOLLOW O_PATH on A's link"), as(0, do_nofollow, evil, 0), 0);
      is(S("O_EXCL on A's link"), as(0, do_excl, evil, 0), EEXIST);
      is(S("B opens root's link (the owner of the directory)"), as(B, do_read, mine, 0), 0);
      is(S("root opens A's link in the other directory"), as(0, do_read, free_, 0), 0);
    }
    // パスの途中のリンクは見ない (Linux も最後の名前だけ)
    is(S("A links to the directory"), as(A, do_symlink, root, deep), 0);
    char *through = P(5, "%s/aim", deep);
    is(S("root opens a file through A's link in the middle"), as(0, do_read, through, 0), 0);
    is(S("root execs A's link"), as(0, do_exec, evil, 0), EACCES);
    // ほかのところにある root のリンクの、その先が A のリンク
    char *outer = P(6, "%s/outer%d", root, on);
    is(S("a link outside"), as(0, do_symlink, evil, outer), 0);
    is(S("root opens it (the second link is A's)"), as(0, do_read, outer, 0), deny);
    is(S("root O_CREATs through it"), as(0, do_creat, outer, 0), deny);
    unlink(evil), unlink(mine), unlink(deep), unlink(free_), unlink(outer);

    // ---- 先に作ったファイルと FIFO ----
    char *f = P(1, "%s/file%d", pub, on), *p = P(2, "%s/fifo%d", pub, on), *g = P(3, "%s/file%d", grp, on);
    is(S("A makes a file"), as(A, do_file, f, 0), 0);
    is(S("A makes a FIFO"), as(A, do_fifo, p, 0), 0);
    is(S("A makes a file where only the group can"), as(A, do_file, g, 0), 0);
    for (int i = 0; i < 2; i++) {
      is(S("root O_CREATs A's file"), as(0, do_creat, f, 0), deny);
      is(S("B O_CREATs A's file"), as(B, do_creat, f, 0), deny);
      is(S("A O_CREATs A's file"), as(A, do_creat, f, 0), 0);
      is(S("root opens A's file without O_CREAT"), as(0, do_read, f, 0), 0);
      is(S("O_EXCL on A's file"), as(0, do_excl, f, 0), EEXIST);
      is(S("root O_CREATs A's FIFO"), as(0, do_creat, p, 0), deny);
      is(S("A O_CREATs A's FIFO"), as(A, do_creat, p, 0), 0);
      is(S("root opens A's FIFO without O_CREAT"), as(0, do_read, p, 0), 0);
      is(S("root O_CREATs A's file in the group's directory"), as(0, do_creat, g, 0), 0);
    }
    if (on) {
      put(K[2], 2);
      is("2: root O_CREATs A's file in the group's directory", as(0, do_creat, g, 0), EACCES);
    }
    unlink(f), unlink(p), unlink(g);

    // ---- ハードリンク ----
    char *sec = P(1, "%s/secret%d", root, on), *rw = P(2, "%s/rw%d", root, on), *suid = P(3, "%s/suid%d", root, on), *to = P(4, "%s/hard%d", own, on), *his = P(5, "%s/his%d", own, on);
    close(open(sec, O_WRONLY | O_CREAT, 0600));
    close(open(rw, O_WRONLY | O_CREAT, 0600)), chmod(rw, 0666);
    close(open(suid, O_WRONLY | O_CREAT, 0600)), chmod(suid, 04777);
    is(S("A makes a file of their own"), as(A, do_file, his, 0), 0);
    int no = on ? EPERM : 0;
    is(S("A links root's private file"), as(A, do_link, sec, to), no);
    is(S("A links a readable file"), as(A, do_link, aim, to), no);
    is(S("A links a setuid file"), as(A, do_link, suid, to), no);
    is(S("A links a file they can read and write"), as(A, do_link, rw, to), 0);
    is(S("A links their own file"), as(A, do_link, his, to), 0);
    is(S("root links A's file"), as(0, do_link, his, to), 0);
    unlink(sec), unlink(rw), unlink(suid), unlink(his);
  }
  for (int i = 0; i < 4; i++)
    if (old[i] >= 0)
      put(K[i], old[i]);
  unlink(aim), rmdir(pub), rmdir(grp), rmdir(own), rmdir(root);

  // ---- カーネルのログ ----
  const char *d = "/proc/sys/kernel/dmesg_restrict";
  int was = get(d);
  put(d, 1);
  is("dmesg_restrict 1: A reads the log", as(A, syslog_read, 0, 0), EPERM);
  is("dmesg_restrict 1: root reads the log", as(0, syslog_read, 0, 0), 0);
  int k = as(A, kmsg_read, 0, 0);
  is("dmesg_restrict 1: A cannot read /proc/kmsg", k == EACCES || k == EPERM, 1);
  put(d, 0);
  is("dmesg_restrict 0: A reads the log", as(A, syslog_read, 0, 0), 0);
  put(d, was);
  // aios の /proc/threads (眠っているところはカーネルの番地) と /proc/kmsg の、はじめの値
  if (access("/proc/bkl", F_OK) == 0) {
    is("dmesg_restrict at the start", was, 1);
    is("A opens /proc/threads", as(A, threads_read, 0, 0), EACCES);
    is("root opens /proc/threads", as(0, threads_read, 0, 0), 0);
  }
  printf("stickylink: %d checks, %d failed\n", n, fails);
  return fails != 0;
}
